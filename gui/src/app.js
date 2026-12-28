// The list window: the clips, what is to become of them, and the batch that
// writes them out.
//
// Arranged after TMPGEnc MPEG Smart Renderer 6, which splits the same job
// into 入力設定 → カット編集 → 出力設定 → 出力. Three of those four are screens
// of this window; カット編集 is a window of its own (`editor.html` /
// `main.js`), because cutting is done to one clip rather than settled once
// for the list, and it wants a moment that says "done with this one". That
// moment is its OK button.
//
// This window is the one that keeps working while you are not looking at it.
// Adding a clip queues a pass over it -- the same seek index the editor would
// otherwise build the moment you opened it -- and Ctrl+D queues a commercial
// detection on top. Both run against a recording opened straight off disc,
// sharing nothing with the editor, so a long pass over clip 12 costs the clip
// you are cutting nothing.
//
// Which is why none of it stops for the editor. An index, a commercial
// detection and a cut editor open on a third recording all run at once: two
// lanes here and a window of its own, and the passes hold themselves to part
// of the machine while that window is up.

import { fmt, clock, coarse, chLabel, cmNote, esc, size, blankKey, flatKey, noBrowserMenu, noNativeDrag, wireDrops, adoptDrop, dialogOver,
         playsFrom, unplayedOf, cutsBeyond }
  from "./shared.js";
import { t, engineSays, applyStatic, preference, currentLang, setLang, onLangChange, tellBackend, confirmWithOs }
  from "./i18n.js";
import * as prefs from "./prefs.js";

const T = window.__TAURI__ || {};
const invoke = T.core && T.core.invoke;
const listen = T.event && T.event.listen;
const emit = T.event && T.event.emit;
const dialog = dialogOver(T);
const jlog = (m) => invoke && invoke("log", { msg: String(m) });
const el = (id) => document.getElementById(id);

// A webview on a headless box has no console anyone can open, and this
// window's handlers are all event callbacks -- an exception in one leaves no
// trace at all otherwise, just a click that did nothing.
window.addEventListener("error", (e) => jlog(`error ${e.message} @${e.filename}:${e.lineno}`));
window.addEventListener("unhandledrejection", (e) => jlog(`reject ${e.reason}`));

const VIDEO_EXT = [
  "ts", "m2ts", "mts", "m2t", "mp4", "mkv", "mov", "m4v",
  // A program stream: what a DVD is written in, and what a `.mpg` from an
  // older recorder is. Read like any other file; written out as a transport
  // stream, for the reason `PS_LIKE` gives.
  "vob", "mpg", "mpeg", "m2p",
  // Matroska under another name, and the one shape VP9 and AV1 arrive in.
  // Written back as itself; which lists may be, and which may go into each
  // of the other containers, is the engine's answer. See `lockContainer`.
  "webm",
];
const extOf = (p) => (p.match(/\.([A-Za-z0-9]+)$/)?.[1] || "").toLowerCase();
const nameOf = (p) => p.split(/[/\\]/).pop();
const dirOf = (p) => p.slice(0, Math.max(p.lastIndexOf("/"), p.lastIndexOf("\\")) + 1);
const stemOf = (p) => nameOf(p).replace(/\.[^.]*$/, "");
const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));

/// Which copy of its recording a row is, counting from one, or "" when that
/// recording is in the list only once.
///
/// The one thing that tells two duplicates apart, so it goes in both places
/// it is needed: the name in the list, and the filename written out. Counted
/// off the list every time rather than stamped on at duplication, so removing
/// one copy gives the survivor its plain name back.
function copyNo(clip) {
  const same = clips.filter((c) => c.path === clip.path);
  return same.length > 1 ? String(same.indexOf(clip) + 1) : "";
}

/// The name a row goes by: the one somebody typed over it, or the one it
/// arrived with -- a filename, or what a disc's index called the programme.
///
/// A rename is held beside the arrival name rather than over it, which is what
/// lets an emptied field mean "back to what it was called" rather than "called
/// nothing". See `startRename`.
const clipName = (clip) => clip.renamed || clip.name;

/// What went wrong with a row, for the one short line the row has for it:
/// the reason where it can be seen.
///
/// The engine names a file by its whole path and most of its sentences begin
/// with it, so a line cut short at some twenty characters showed the path
/// and nothing of the reason. The row's own recording is left out at the
/// front -- the row is already called by it -- and every other file goes by
/// its name. The sentence in full, paths and all, is for the tooltip.
function rowSays(text, clip) {
  let said = engineSays(text);
  if (clip && said.startsWith(clip.path)) {
    // Only where the path ends there: of `a.ts.scix: Permission denied` it is
    // the front of another file's name, and cut off left `.scix: ...`.
    const rest = said.slice(clip.path.length);
    const bare = rest.replace(/^(?:: | には、?| は、?| )/, "");
    if (bare && bare !== rest) said = bare;
  }
  const dirs = new Set([...clips.map((c) => dirOf(c.path)), withSep(outDir() || "")]);
  // The deeper folder first: taken after the one it is in, its own name was
  // left standing in front of the file's. And only where a path begins and a
  // name follows: `/mnt/` taken out of the middle of `/media/mnt/x.ts` made a
  // file of another name of it.
  for (const dir of [...dirs].filter((d) => d.length > 1).sort((a, b) => b.length - a.length)) {
    const front = dir.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    said = said.replace(new RegExp(`(^|[\\s"'\`(（「『:：、=])${front}(?=[^\\s:：])`, "g"), "$1");
  }
  return said;
}

/// A folder as the front of a path in it.
const withSep = (dir) => (!dir || /[/\\]$/.test(dir) ? dir : dir + (dir.includes("\\") ? "\\" : "/"));

/// What to call a row anywhere it is named to the user. Two duplicates share
/// a filename, so the name alone stops identifying which one is meant the
/// moment there are two of them.
function clipLabel(clip) {
  const n = copyNo(clip);
  const name = clipName(clip);
  return n ? t("list.copyLabel", { name, n }) : name;
}

// --- the clip list ------------------------------------------------------

/// One row. `info` arrives when the index pass finishes; everything before
/// that is a filename and a progress bar, because a recording's length,
/// shape and frame rate are not knowable without the pass that reads it.
///
/// `edit` is what the editor handed back the last time this clip left it --
/// the cuts and the marks. Kept here rather than in the editor so that going
/// back to the list is not throwing the work away.
let nextId = 1;

/// `found` is a path, and for a recording on a disc the five things a path
/// cannot say -- what the programme is called, what to name a cut of it,
/// where that cut can be written, where the disc set its chapter points, and
/// which of its tracks were switched off in the chooser. None of those is
/// derivable from `…/Anime.iso/BDMV/STREAM/00014.m2ts`.
///
/// What a clip says about the crossing that follows it, before anybody has
/// said anything.
///
/// Held as the engine's own names rather than as numbers -- `dissolve`,
/// `wipe-left`, `sine`, `in-out` -- so that a project file written by one
/// version and read by another either knows a name or does not. A name this
/// build has never heard of is no transition at all, which is the right
/// answer for a file from a later version and costs nothing for one from an
/// earlier.
const NO_CROSSING = {
  kind: "none",
  seconds: 1,
  curve: "none",
  mode: "in",
  image: "",
  /// How long the sound takes to leave at the end of the clip before this
  /// join, and to come back at the start of the clip after it, in seconds.
  /// Nought for both: what a fade fades is the programme.
  fadeOut: 0,
  fadeIn: 0,
};

/// A crossing as read from a project file or handed back by the seam window,
/// held to the shape `NO_CROSSING` has. A hand-edited file can put anything
/// in these fields, and a number where a name belongs stops the seam window
/// and the joined export alike.
const crossingFrom = (after) => {
  if (!after || typeof after !== "object") return null;
  const out = { ...NO_CROSSING };
  for (const k of ["kind", "curve", "mode", "image"]) {
    if (typeof after[k] === "string") out[k] = after[k];
  }
  // Held to what the seam window's controls can say: past them, a project
  // written by hand previewed and wrote a fade of fifty seconds under a field
  // that read ten.
  const most = { seconds: 30, fadeOut: 10, fadeIn: 10 };
  for (const k of ["seconds", "fadeOut", "fadeIn"]) {
    const v = after[k];
    if (typeof v === "number" && Number.isFinite(v) && v >= 0) out[k] = Math.min(v, most[k]);
  }
  return out;
};

/// Whether a join carries a setting worth writing down.
///
/// Two things happen at a join and either of them on its own counts: what
/// the pictures do, and what the sound does. A fade under no crossing at all
/// is an ordinary thing to ask for -- most joins between two programmes want
/// exactly that -- and asking whether the *kind* was set would have thrown
/// it away on the way into the project file.
const crossingSet = (after) =>
  !!after && (after.kind !== "none" || after.fadeOut > 0 || after.fadeIn > 0);

/// A row's channel counts as read out of a project: the per-track table, or
/// the one count a project from before the tracks were told apart holds,
/// which answered for every track and still does.
function asAsked(saved) {
  if (saved && typeof saved === "object") {
    const table = Object.fromEntries(
      Object.entries(saved).map(([k, v]) => [k, Number(v)]).filter(([, v]) => v > 0),
    );
    return Object.keys(table).length ? table : null;
  }
  return Number(saved) > 0 ? { "*": Number(saved) } : null;
}

/// A path for a file, one of those for a recording on a disc, and a saved row
/// out of a project, which is the same shape written down.
function makeClip(found) {
  const { path, name, renamed, stem, home, chapters, dropPids, made, description,
          channel, channelNumber, programme, after, edited, audioChannels, ran,
          plays, playsOwed, cutEnd } =
    typeof found === "string" ? { path: found } : found;
  const played = playsFrom(plays);
  // A saved row can be a hand's work, and these go to the engine as strings
  // and numbers of one kind: a `5` where a text belongs failed the disc's
  // index at the end of an hour's run. Anything else is nobody having said.
  const text = (v) => (typeof v === "string" ? v : null);
  return {
    // A row's own identity, which its path is not: the same recording can be
    // in the list more than once, cut two different ways. Everything about a
    // *row* is addressed by this; the path addresses the file, and the two
    // stopped being the same thing when clips became duplicable.
    id: nextId++,
    path,
    /// Out of a project or a queued job: the length the row's last cut ran
    /// to the end of when it was saved (`cutEnd`), which the row's first walk
    /// measures against and then forgets; see `lastCutOn`.
    cutFrom: Number.isFinite(cutEnd) && cutEnd > 0 ? cutEnd : undefined,
    name: text(name) || nameOf(path),
    /// What somebody renamed this row to, or null for the name it arrived
    /// with.
    ///
    /// The row's answer and not the file's: two rows on one recording can be
    /// called two things, which is half of what duplicating one is for. It is
    /// what the row shows, what a cut of it is written as, and -- unless the
    /// output screen has been told otherwise -- what a disc's index calls the
    /// programme.
    renamed: text(renamed) || null,
    /// What a cut of it is called and where it goes, when the recording's own
    /// path cannot answer either. Null for an ordinary file.
    stem: typeof stem === "string" && stem ? stem : null,
    home: typeof home === "string" && home ? home : null,
    /// The chapter points the recording came with, on its own clock: the
    /// disc's index carried them, or -- for a file, once it has been read --
    /// its container did. Held here rather than turned into marks on the
    /// spot: only the editor knows where the container's clock begins, and it
    /// is the one that owns marks. Empty for a file with no chapter list.
    chapters: Array.isArray(chapters) ? chapters.filter((c) => Number.isFinite(c)) : [],
    /// What the disc's playlist plays of the recording: each play item's IN
    /// and OUT, `[a, b]`, on the stream's own clock like `chapters`. Empty
    /// for anything that did not come off a disc of recordings.
    plays: played,
    /// Whether what lies outside those is still to be cut. Cut once, as the
    /// row's first cuts, by whichever window first knows where the
    /// recording's clock begins -- `takePlays` here, `openPath` in
    /// `main.js` -- and from then on they are cuts like any other.
    playsOwed: playsOwed === true && played.length > 0,
    /// Streams switched off when the disc was read, by PID.
    ///
    /// A PID rather than a stream index because this answer was given before
    /// anything was opened -- the disc's index names a track by the PID it
    /// sits on, and a stream index is something libavformat makes up once it
    /// has read the recording. Resolved on the far side: by the editor when
    /// this row is opened in it, and by the backend when it is written out.
    ///
    /// It is the answer only until the editor gives one. The track menu
    /// there writes `edit.dropStreams`, and from that moment the edit is what
    /// speaks for this row -- otherwise a track switched back *on* in the
    /// editor would be switched off again on the way out by an answer given
    /// before anybody had seen the recording.
    dropPids: Array.isArray(dropPids) ? dropPids.filter((p) => Number.isInteger(p)) : [],
    /// What a disc's index will say about the recording besides its name:
    /// when it was made, as `2026-08-17 01:00:00`, what it was about, and the
    /// channel it came off with the three digits a viewer knows that channel
    /// by. What the disc this came off said, until somebody types over it on
    /// the output screen.
    ///
    /// Null is nobody having said, and falls through to what the recording
    /// says about itself -- the answer a file arrives with, asked for when it
    /// is needed. An empty string is an answer: leave the field blank on the
    /// disc. See `madeOf`.
    made: text(made),
    description: text(description),
    channel: text(channel),
    channelNumber:
      Number.isInteger(channelNumber) && channelNumber >= 0 && channelNumber <= 65535
        ? channelNumber
        : null,
    /// How long the programme ran on air, in seconds, as the disc it came
    /// off listed it. Null where nothing said; the stream is asked instead.
    ran: Number.isInteger(ran) && ran >= 0 ? ran : null,
    /// What to call this recording in a disc's index, when the name it
    /// arrived with is not the one wanted. Null until somebody types one,
    /// which is the difference between "no answer yet" and "called nothing".
    programme: text(programme),
    /// What happens where this clip gives way to the next one, when the list
    /// is being written as a single file.
    ///
    /// **On the clip that gives way**, which is where the reference tool
    /// puts it and the only place it reads in the order the file is written.
    /// Null is what every row starts as and what the list is full of:
    /// nothing between the clips, which is what a join has always been.
    after: crossingFrom(after),
    /// What the recording itself says about its programme: the name, the
    /// channel and when it went out. Null until asked, `{}` where the
    /// recording says nothing -- which is not the same question.
    said: null,
    info: null,
    /// What the container said about the recording, had for the cost of an
    /// open the moment the row was made. Everything the row's own line shows
    /// is in here, so the row is legible long before `info` exists; what is
    /// not in here is what only the walk can answer -- the lossless points,
    /// the pulldown, and a program stream's real length. Null until asked,
    /// and stays null for a file that would not open at all.
    ///
    /// Never replaces `info`. Once the walk has been over the recording its
    /// answer is the better one on every field the two share.
    outline: null,
    state: "queued", // queued | indexing | ready | error
    /// Where the clip's key pictures are: null before the walk has finished,
    /// then queued | running | done | error. Its own state because it is its
    /// own pass -- the row is Smart and can be cut and detected without it,
    /// and it runs behind every row's walk rather than behind each row's.
    pics: null,
    scenes: null,
    phase: t("phase.queued"),
    progress: 0,
    error: "",
    cm: null, // the last CmResult for this clip
    cmState: "none", // none | queued | running | done | error
    cmPhase: "",
    /// Who wrote `cmPhase`: this window off `cm` ("run"), this window off
    /// what an earlier session left on disc ("cache"), or the editor
    /// (`null`), whose sentence arrived already written. Only the first two
    /// can be written again in another language -- see `relocalise`.
    cmSource: null,
    /// Whether the finding behind a "done" row was asked to look for the
    /// short inserts too. This window's lane never is; the editor is when
    /// 環境設定 says so, and that is a different question. Null where nobody
    /// knows -- a sentence the editor brought back from a `.cm.json` beside
    /// the recording, or from an edit saved before this was kept. See
    /// `alreadyDetected`.
    cmInserts: false,
    cmProgress: 0,
    /// Blocks found by the list that the timeline has not been shown yet.
    /// Applied on the next visit to the editor, which is the only place that
    /// knows where the material begins and can turn them into marks.
    cmPending: false,
    /// A finding of nothing the editor has yet to be shown. See `runCm`.
    cmNothingOwed: false,
    /// The flat-picture detection and the quiet-sound one: how many stretches
    /// each found, and how far each has got. Two of everything because they
    /// are two lanes -- the pictures are read in a minute and the sound in
    /// seconds, and a row can be waiting for one while the other is done.
    ///
    /// Neither is carried across to the editor the way `cmPending` is. That
    /// window reads the same cache these lanes write, and it reads it on the
    /// way in -- so what the list found is on the timeline before anybody
    /// asks, without the two windows having to agree about whose answer is
    /// newer.
    blankState: "none", // none | queued | running | done | error
    blankPhase: "",
    blankProgress: 0,
    blankFound: null,
    /// "cache" where the count came out of an earlier session or the cut
    /// editor rather than from a pass this window made, which is the one
    /// thing the sentence says that the count does not -- and is why the
    /// sentence can be written again in another language. See `relocalise`.
    blankSource: null,
    quietState: "none",
    quietPhase: "",
    quietProgress: 0,
    quietFound: null,
    quietSource: null,
    edit: null,
    /// How many channels this row's sound is written with, where that is not
    /// what the output settings say: "1", "2", "6", or null to follow them.
    ///
    /// **The one output setting that belongs to a row rather than to the
    /// list.** Everything else on that screen describes the file being made
    /// -- where it goes, what it is called, what container it is -- and one
    /// answer for the list is the only answer those questions have. The
    /// channel count is not like them: a list holds a 5.1 film beside a
    /// stereo broadcast, and folding the film to stereo while leaving the
    /// broadcast alone is an ordinary evening's work that no single answer
    /// can state.
    ///
    /// Set in the quick properties, under the row it is about, and per
    /// track: a pressed disc's 5.1 main track beside its stereo commentary
    /// is the same question one level down. Kept by stream index, so that
    /// the answer stays with its track when another is switched off -- and
    /// under `*` for every track, which is what a project written before
    /// the tracks were told apart says. A count is only deliverable by
    /// writing the sound afresh, so a track that carries one is re-encoded
    /// whatever the screen's 音声 says -- see `audioChannelsOut`.
    audioChannels: asAsked(audioChannels),
    /// Whether the cut editor has ever been used on this row.
    ///
    /// **Not "has it anything on its timeline".** A list read for commercials
    /// comes back with marks on every row and blocks on most of them, and a
    /// detection is not something anybody decided: the question this answers
    /// is which rows have been looked at and settled, which on an evening's
    /// twenty recordings is the only thing separating the work that is done
    /// from the work that is waiting.
    ///
    /// So it is set where an edit arrives that the editor did not open with
    /// -- see the `editor-state` handler, which measures against the state
    /// the window was given -- and it is not set by a detection landing,
    /// whichever window ran it. Written into the project, because a list
    /// reopened next week is exactly when the question is asked.
    edited: !!edited,
    /// The row's picture, out of the thumbnail track and taken against
    /// whatever the cuts leave. Null until the picture pass has been over the
    /// clip; `glance` stands for it until then.
    poster: null,
    /// The ranges `poster` was taken for, so that a state arriving from the
    /// editor twice a second does not ask for the same picture again.
    posterSig: null,
    /// A picture taken the cheap way when the row was added, so that the row
    /// is not blank for as long as the queue in front of it takes. Null until
    /// it has been asked for, "" once it has been asked for and there was
    /// none. Second in `posterOf`: `poster` comes out of the thumbnail track
    /// and knows where the cuts are, and this does not.
    glance: null,
    selected: false,
    out: { state: "idle", progress: 0, note: "" }, // idle|waiting|running|done|error|skipped
    /// The plan's re-encoded segments and a frame out of each, worked out
    /// once per set of cuts for the output screen to show.
    reencode: null,
    row: null,
  };
}

let clips = [];

// Every row the list takes on, told to the backend as it arrives, so that the
// index cache's limits spare it before its own walk begins -- a row waiting
// its turn is still a row in the list. See `list_rows` in lib.rs. Nothing
// waits on it and nothing is lost if it fails: the walk tells it again.
function listRows(rows) {
  if (rows.length) invoke("list_rows", { paths: rows.map((c) => c.path) }).catch(() => {});
}
/// Where a range selection counts from -- the last row clicked without shift.
let anchor = -1;
const byId = (id) => clips.find((c) => c.id === id);
const byPath = (p) => clips.find((c) => c.path === p);
const selected = () => clips.filter((c) => c.selected);
const ready = () => clips.filter((c) => c.state === "ready");

// --- screens ------------------------------------------------------------

const SCREENS = {
  input: "screen-input",
  outset: "screen-outset",
  out: "screen-out",
  batch: "screen-batch",
};
let screen = "input";

function show(name) {
  if (!SCREENS[name]) return;
  screen = name;
  for (const [key, id] of Object.entries(SCREENS)) el(id).hidden = key !== name;
  for (const b of document.querySelectorAll(".screens .tab")) {
    b.classList.toggle("active", b.dataset.screen === name);
  }
  // The menu stands on all three screens: what hangs off it -- the project,
  // the preferences, the about box -- is about the program rather than about
  // whichever screen is up, and a project is as much the output settings as
  // it is the cuts. Shut on the way across, or a screen change under an open
  // menu would leave it to reappear later.
  showMenu(false);
  showBatchMenu(false);
  closeJobMenu();
  closeRowMenu();
  if (name === "outset") renderOutset();
  // Coming to the screen is asking it what it has to say, so it goes back to
  // speaking for the list. A run's last frame is held for whoever watched the
  // run end, not kept over the top of the next question.
  if (name === "out") {
    heldAfterRun = false;
    renderOutScreen();
  }
  if (name === "batch") renderBatch();
}

for (const b of document.querySelectorAll(".screens .tab")) {
  b.addEventListener("click", () => !b.disabled && show(b.dataset.screen));
}

// --- the cut editor, in its own window -----------------------------------
//
// The window is built in Rust (`open_editor`) and filled over the wire. The
// handshake is: it says `editor-ready` when its page is up, this window
// answers with `editor-open` naming the clip, and from then on the editor
// reports every change back as `editor-state` -- so what the list holds is
// never behind what is on screen in there, and closing that window by its
// title bar loses nothing.

/// The clip the editor is on, or is about to be.
let editing = null;
/// What that clip's edit looked like before the editor was opened on it, so
/// that キャンセル has something to put back.
let before = null;
/// ...and whether the row was already marked as edited then, for the same
/// reason. See `edited` on a clip.
let editedBefore = false;
/// ...and the end of the window's timeline the row held then (`seen`): put
/// back with the edit, or the cancelled visit's end -- a grown file's --
/// stayed on the row, and `lastCutOn` took a cut to the old end put back
/// with `before` for one made inside a longer timeline (`sawMore`) and did
/// not run it on: the run wrote the grown tail under a cut to the end.
let seenBefore;
/// The row's commercial answer as it stood before a finding landed on a
/// first visit that somebody had edited in, for キャンセル to hand back: with
/// nothing to go back to, the finding would go with the edit, and the row
/// would neither offer it again nor detect again. See `editor-state` and
/// `editor-cancel`.
let owedBack = null;
/// The end the row's last cut was to run on from (`cutFrom`, out of a
/// project or a queued job the list had not read yet) when the visit began,
/// which opening the row takes off it (`openEditor`): the visit's to hand
/// back where it ends with that cut still there (`cutFromBack`).
let cutBefore;
/// What `before`, `editedBefore`, `seenBefore`, `owedBack` and `cutBefore` were for each row the window
/// has left since it was opened, for an open that fails and leaves the row
/// before it on screen: the window goes back to that row (`editor-back`),
/// and so does what キャンセル puts back. Emptied when the window goes.
const leftVisits = new Map();

/// The row whose ✂ is still waiting on the editor's stage (`editor-cutting`),
/// or null. A run started or a list put down in that wait took the row
/// without the cut, which then landed in the editor and the list: the output
/// kept the pictures the window showed cut.
let cutPendingId = null;

/// The row taken out of the list whose window is still up for its last ✂
/// (`remove`), or null. Its visit is kept in `leftVisits` meanwhile: put back
/// by 削除を元に戻す and opened again, it is that visit going on (`edit`), and
/// with another row opened the ✂ still lands on it (`editor-state`). The row
/// before the one the list is on, where that is whose ✂ it is.
let closingOn = null;

/// Whether an editor window is being built right now.
///
/// Every `editor-closed` that lands while it is is about the window before
/// this one: the window being built cannot have closed yet. See the handler.
let opening = false;
/// How many times a window has been asked for, so that an `editor-closed`
/// can tell a window asked for while it was asking whether one is up -- the
/// same row again included, which `editing` alone cannot tell apart.
let editorAsks = 0;

/// Whether the editor has said it is closing (OK, キャンセル) and nothing has
/// been heard of a window staying since.
let editorGoing = false;
/// How many times it has said so.
let editorGoings = 0;
/// The row asked for after it said so, and when. The window stays for one it
/// hears of in time; one double-clicked in the moment it went -- some 10 ms,
/// a fifth of a second after OK -- was sent to a page already closing, and
/// nothing opened. Asked for once more as that window's going is heard
/// (`editor-closed`). Only within a second and a half: a window that stayed
/// for the row and was then closed on it by hand is not brought back.
let askedInto = null;
/// How many `editor-closed` were passed over because a window was being
/// opened. Its word can come before the answer to an `open_editor` that found
/// that very window, or to `editor_up` asked just before it went: believed,
/// the row was left wearing 編集中 with no window.
let closesPassed = 0;

async function edit(clip) {
  // A row that has left the list. Nothing here asks for one on purpose, but a
  // press can arrive after the row it was aimed at has gone -- the listeners
  // of a deleted row go with the row only when nothing is still holding the
  // event that reached it. Opening the editor on one would be a window about
  // a recording the list no longer has: it cannot be got back to from the
  // list, and what it says it is cancelling is an edit nothing is keeping.
  if (!clips.includes(clip)) {
    jlog(`edit ${clipName(clip)}: gone from the list`);
    return;
  }
  jlog(`edit ${clipName(clip)} (${clip.state})`);
  // A clip that could not be read has nothing to open. Anything else can be
  // opened whenever it is asked for -- the editor makes its own way through a
  // recording that has never been read, showing what it has got to as it
  // goes, so waiting for the list's turn buys nothing.
  //
  // Unless its file is back: a share away for a moment as the list read it
  // left the row in エラー for good, and out of every run after. One never
  // read goes to the lane. One that was has its walk and is ready again, with
  // its cuts: whether the file has moved since is asked where it always is
  // (`recheckLength`, `readAtTurn`, `restamp`). Queued, it was left out of
  // the run it was in, whose lanes stand aside, or of any under 解析を中止.
  if (clip.state === "error") {
    const gone = await invoke("clip_gone", { path: clip.path }).catch(() => true);
    if (!clips.includes(clip)) return;
    if (clip.state === "error") {
      if (gone) {
        sayNote("list.cannotRead", { clip: clipLabel(clip) });
        return;
      }
      clip.state = clip.info ? "ready" : "queued";
      clip.error = "";
      clip.progress = clip.info ? 1 : 0;
      if (clip.info) clip.phase = indexNote(clip);
      note("");
      paintRow(clip);
      paintButtons();
      pump();
      if (!clip.info) return;
    }
  }
  // And a recording that was there when the row was made and is not there
  // now. A name renamed in the file manager is the ordinary way into this,
  // and the list has no way of hearing about it: the row goes on holding the
  // name it was added with. Answered here rather than by opening the window
  // and letting the read fail, because a cut editor with nothing in it is a
  // window somebody has to work out how to get rid of.
  //
  // The row is marked with it. This is the same thing the walk says when it
  // cannot read a recording, it is about the file rather than about this
  // press, and a row that stays looking ready is a row somebody opens again.
  // A question that cannot be answered is not a missing file: the editor
  // opens and says for itself what it found.
  if (await invoke("clip_gone", { path: clip.path }).catch(() => false)) {
    clip.state = "error";
    clip.error = t("list.gone", { path: clip.path });
    clip.phase = "";
    // As when the walk cannot read it: a detection booked on the row would
    // otherwise wait for good for a lane that no longer takes it.
    dropBookings(clip);
    paintRow(clip);
    paintButtons();
    sayNote("list.goneNote", { clip: clipLabel(clip) });
    return;
  }
  // Asked again, because that question was answered on the other side of the
  // wire and the list went on taking presses while it was over there: the row
  // can have been deleted in the time the answer took.
  if (!clips.includes(clip)) return;
  // The row the window is already up on, asked for again -- a second
  // double-click is the ordinary way to bring that window forward. It is the
  // same visit: the window keeps its timeline and the mark of what it arrived
  // with, so what キャンセル goes back to stays what the visit began from.
  // Taken again here it was the visit's own work, and a cut thrown away with
  // Escape after the second press stayed on the row and was written.
  //
  // Whether the window is still up is `open_editor`'s answer below rather
  // than a question asked first: a window that closed in between -- OK, and
  // the row pressed again at once -- was built afresh as a new visit while
  // this kept the old one's mark, and キャンセル there took back what OK had
  // handed over.
  //
  // Nor a row taken out and put back while the window waited on its ✂
  // (`closingOn`): the window never left it.
  if (closingOn === clip && editing === null && leftVisits.has(clip.id)) {
    const visit = leftVisits.get(clip.id);
    ({ before, editedBefore, seenBefore, owedBack, cutFrom: cutBefore } = visit);
    if (visit.playsOwed) clip.playsOwed = true;
    editing = clip;
  }
  const again = clip === editing;
  const arrived = () => {
    before = clip.edit ? JSON.parse(JSON.stringify(clip.edit)) : null;
    editedBefore = clip.edited;
    seenBefore = clip.seen;
    owedBack = null;
    // A window built again for the row it was on keeps the visit's.
    if (!again) cutBefore = heldFrom;
  };
  if (starting) openedInRun.add(clip);
  const left = again ? null : editing;
  // With whether the playlist's cuts were still owed to it, which leaving it
  // settles below (`takePlays` on an edit the visit made): a visit put back
  // to no edit at all -- キャンセル over a next open that failed or had not
  // come up -- owes them again, or the row was written whole.
  if (left) leftVisits.set(left.id, { before, editedBefore, seenBefore, owedBack, playsOwed: !!left.playsOwed, cutFrom: cutBefore });
  editing = clip;
  // The end the row's last cut runs to as the list reads it (`cutEndOf`):
  // a project's `cutEnd` not walked yet, or the walk's, for the editor to run
  // that cut on to its own end where the recording has grown since -- so the
  // window shows what the run writes (`ranTo` in `tellEditor`).
  if (!again) clip.ranTo = cutEndOf(clip);
  // A row out of a project the editor opens before its walk: the window
  // runs its last cut on itself (`ranTo`), and what is on screen is the edit.
  // Kept for the visit (`cutBefore`): left with that cut where it was --
  // キャンセル, or OK before the window's walk has landed -- the row still
  // runs it on (`cutFromBack`).
  const heldFrom = clip.cutFrom;
  clip.cutFrom = undefined;
  // The window is told of the lane's newer answer now (`tellEditor`), and
  // what this visit finds is newer still: no longer passed by (`editor-state`).
  if (clip.cmTaken && clip.cmTaken.newer) delete clip.cmTaken;
  if (!again) arrived();
  // The row the window is leaving, where its last report came while it was
  // still this window's row and before that visit's walk had landed
  // (`playsDue`): nothing else is going to take the playlist's cuts for it.
  // `editor-state` takes them only for a row the window has already left,
  // and the walk landing only where it has not landed yet; a row read
  // through before the visit was written with everything the playlist
  // leaves out. A report still on its way is the newer word and takes
  // them again on top of it (`editor-state`).
  if (left && clips.includes(left)) takePlays(left);
  // And its last cut, where the visit left it at the end the row was saved
  // with; see `cutFromBack`.
  if (left && clips.includes(left)) cutFromBack(left, leftVisits.get(left.id).cutFrom);
  // And what that visit's flat passes found, as `editor-closed` reads it for
  // the row the window closes on: run in the window over an answer no longer
  // taken as answered (`staleAnswers`), which a report does not replace, the
  // row left for another went on offering the pass until a later visit of
  // it closed the window.
  if (left && clips.includes(left)) restoreFlat(left);
  // And whether its recording is still the one the row read; see `recheckLength`.
  if (left && clips.includes(left)) recheckLength(left);
  // A lane in flight on this very clip is left alone. It used to be stopped
  // here -- the editor is about to make the same pass, and reading one file
  // twice at once is the thing most worth avoiding -- but that traded a real
  // loss for a notional saving. What it threw away was however far the pass
  // had got: a row four minutes into a five-minute walk fell back to 解析待ち,
  // and the editor then started the same walk from zero. What it saved was
  // less than it looked, because the two reads are not two trips to the disc.
  // The editor's read follows the lane's through the page cache the lane is
  // filling, and the index writer has expected the pair since it was written
  // -- it renames a temporary named apart from every other one into place for
  // exactly this case, the list indexing a row while the editor opens that
  // same file.
  //
  // The pictures lane is the one this costs anything real: its pass and the
  // editor's decode the same key pictures at the same time, on a machine the
  // editor has already cut the lanes back to a share of. It is left running
  // all the same. What it has decoded stays decoded, the row keeps its own
  // picture and its scene marks rather than losing both to a window being
  // opened, and the track it writes is what the next open of this clip reads
  // instead of decoding again.
  //
  // What is still passed over is *starting* a pass on this clip; see
  // `nextFor`. Beginning work the editor is already doing duplicates it with
  // nothing part-finished to save.
  let leftAgain = false;
  try {
    opening = true;
    editorAsks += 1;
    const goings = editorGoings;
    if (editorGoing) askedInto = { id: clip.id, at: Date.now() };
    const title = t("editor.windowTitle", { clip: clipLabel(clip) });
    let passed = closesPassed;
    let up = await invoke("open_editor", { title });
    const gone = async () =>
      !(await invoke("editor_up").catch(() => true)) || closesPassed !== passed;
    // Found, but on its way out (`editor_up` is down from the moment it
    // begins to close): its `editor-closed` is passed over while this is
    // opening, and the row was left without a window. Built once it is gone.
    // Not one left again by OK or キャンセル since this press: that window's
    // going is said again below, now that nothing is opening.
    for (let k = 0; k < 40 && up === true && (await gone()); k++) {
      if (editorGoings !== goings) {
        leftAgain = true;
        break;
      }
      await new Promise((r) => setTimeout(r, 50));
      passed = closesPassed;
      up = await invoke("open_editor", { title });
    }
    if (up !== true) {
      editorGoing = false;
      askedInto = null;
    }
    // Built just now: a visit of its own after all. Not where another row
    // has been asked for meanwhile, which has taken the mark for itself.
    if (again && up !== true && editing === clip) arrived();
    // Lost if the window is still starting up, which is what `editor-ready`
    // is for; sent anyway for the case where it is already open on another
    // clip and there will be no `editor-ready` at all.
    tellEditor(true);
  } catch (e) {
    sayNote("list.cannotOpenEditor", { e });
    // With the end it was saved with handed back, as `editor-closed` does:
    // opening the row had taken it off, and it was lost with the window.
    const was = editing;
    const held = cutBefore;
    cutBefore = undefined;
    editing = null;
    before = null;
    cutFromBack(was, held);
  } finally {
    opening = false;
  }
  if (leftAgain && emit) emit("editor-closed", null);
  paintList();
  pump();
}

/// The channel count last told to the engine for the editor's row.
let toldFold = -1;

/// Tell the engine how many channels the editor's row is written in, so that
/// the editor plays and meters it that way -- a 5.1 recording this list is
/// folding into stereo is heard in stereo on two bars. 0 is the recording's
/// own. See `Folded` in the engine.
///
/// Said again whenever either of the two things that decide it moves: the
/// row's own choice in the quick properties, and the output settings. Only
/// when the answer changed, unless `always`: a new window has heard nothing.
function tellFold(always = false) {
  if (!editing || !invoke) return;
  const channels = audioChannelsOut(editing) || 0;
  if (!always && channels === toldFold) return;
  toldFold = channels;
  invoke("set_audio_fold", { channels }).catch((e) => jlog(`set_audio_fold: ${e}`));
  // The meter under a still playhead was read before; it is read again.
  if (emit) emit("editor-fold", { channels });
}

/// Say which clip, and hand over what is known about it.
///
/// Called twice for a window that had to be built: once as soon as it exists,
/// which the page is usually still starting up to hear, and again when it
/// says `editor-ready`. Both carry the same thing, and neither may *spend*
/// anything -- an emit that nobody was listening for must leave the state it
/// described exactly as it found it, or the second call describes less than
/// the first. `cmPending` is cleared where it is actually met: on the
/// `editor-state` that comes back with the detection's note on it.
/// `pressed` is true where somebody asked for the row (a double-click, or
/// the window that was built for it saying it is up), not where the list only
/// has something new for the row on screen: the editor waiting to close after
/// OK stays for the first and not for the second.
function tellEditor(pressed = false) {
  if (!editing || !emit) return;
  tellFold(true);
  // The end this edit's last cut runs to, as it is now and not only as the
  // visit began: an open that failed, pressed again, is sent the edit as the
  // visit has left it, and a cut to the end made since -- on the outline, the
  // walk having failed -- was not run on by the walk that landed then. Its
  // report said the longer end (`seen`), and the tail was written.
  // `savedCutEnd` and not `cutEndOf`: a project's end is the visit's meanwhile
  // (`cutBefore`).
  const end = savedCutEnd(editing);
  if (end !== undefined) editing.ranTo = end;
  emit("editor-open", {
    pressed,
    id: editing.id,
    path: editing.path,
    // What the row is called: what somebody renamed it to, and failing that
    // what it arrived as -- which for a recording on a disc is the programme
    // rather than `00001.m2ts`.
    name: clipName(editing),
    // Where a keyframe list beside the recording would be, without the
    // extension. Beside the disc for a recording on one -- inside an image
    // there is nothing to be beside -- and under the same name a cut of it
    // is written under, which is where the export writes one.
    side: sidecarBase(editing),
    // The disc's chapter points, which only the editor can turn into marks --
    // it is the one that knows where the recording's clock begins. Sent
    // whether or not this row has been in there before; the editor puts them
    // down on a first visit only, the same as the marks beside the file.
    chapters: editing.chapters,
    // What the disc's playlist plays, while what lies outside it is still to
    // be cut: the editor cuts it on this visit, where nothing here has yet
    // known where the recording's clock begins. Empty once it has been cut,
    // by either window. See `takePlays`.
    plays: editing.playsOwed ? editing.plays : [],
    // Tracks switched off in the chooser when the disc was read, by PID. The
    // editor turns them into its own answer on a first visit and owns it from
    // then on -- see `makeClip`.
    dropPids: editing.dropPids,
    saved: editing.edit,
    // Where the row's last cut ran to the end the list read: see `openEditor`.
    ranTo: Number.isFinite(editing.ranTo) ? editing.ranTo : undefined,
    // What the row has been detected with, so that window greys what would
    // only be asked again. Null where the row has no answer; see
    // `alreadyDetected` in both windows.
    detected: {
      cm:
        editing.cmState === "done" && typeof editing.cmInserts === "boolean"
          ? editing.cmInserts
          : null,
      blank: alreadyDetected(editing, "blank") ? prefs.flatAsked("blank") : null,
      quiet: alreadyDetected(editing, "quiet") ? prefs.flatAsked("quiet") : null,
    },
    // Blocks a batch detection found that the timeline has not been shown
    // yet. Only the editor can turn them into marks -- it is the one that
    // knows where the material begins.
    // The whole finding and not only its blocks: how the detection read the
    // recording is what lets that window say what was found in the language
    // that is up, and write it beside the recording if it is asked to.
    //
    // And a detection of the list's that found nothing, until the editor
    // has met it (`cmNothingOwed`; see `runCm`). Said as nothing, the editor
    // went on showing the band of an earlier finding -- another inserts
    // setting, a `.cm.json`, saved with the row's edit -- and its next state
    // put that finding back on the row over "none found".
    cm:
      editing.cmPending && editing.cm
        ? {
            blocks: editing.cm.blocks,
            logo_found: editing.cm.logo_found,
            resets: editing.cm.resets,
            note: editing.cmPhase,
          }
        : // Not over a booking, which is the newer question: the sentence
          // this would put up reads, in `editor-state`, as a detection run
          // in there and takes the booking back.
          editing.cmNothingOwed && editing.cm && editing.cmState === "done"
          ? {
              blocks: [],
              logo_found: editing.cm.logo_found,
              resets: editing.cm.resets,
              note: editing.cmPhase,
            }
          : null,
  });
}

if (listen) {
  // The last message taken from the editor about each row, by its number
  // (`tell` in main.js). One that comes in after a later one of the same
  // window is passed by: the editor sends the next where the one before has
  // not come back in a second, and a machine that had stood still handed the
  // two over in either order -- the cut made last was gone from the row, or
  // one that キャンセル had thrown away was back on it.
  const toldLast = new Map();
  const overtaken = (key, told) => {
    if (!told || !Number.isFinite(told.n)) return false;
    const last = toldLast.get(key);
    if (last && last.by === told.by && told.n < last.n) return true;
    toldLast.set(key, told);
    return false;
  };

  listen("editor-ready", () => {
    editorGoing = false;
    askedInto = null;
    // A window that has just come up has no ✂ waiting: one the window
    // before it said was (`editor-cutting`) went with it, and where that
    // window's going was passed over (`editor-closed`, a row opened in the
    // moment it closed) nothing else lets go of it.
    cutPendingId = null;
    paintButtons();
    tellEditor(true);
  });

  // The editor as it works, not only when it is done.
  listen("editor-state", (ev) => {
    const { shown, walkOwed, seen, outlineEnd, told, ...state } = ev.payload;
    if (overtaken(state.id, told)) return;
    // The window has stayed for the row asked for as it was closing.
    if (askedInto && askedInto.id === state.id && !shown) {
      editorGoing = false;
      askedInto = null;
    }
    // The length of the editor's timeline, kept beside the edit as
    // `walkOwed` is; see `lastCutOn`.
    const seenEnd = Number.isFinite(seen) && seen > 0 ? seen : undefined;
    // Before the walk, where a cut made by hand runs to the end of the
    // outline on screen (`outlineEnd`): that end, as the walk's would be.
    // Kept beside it, a cut to the end of a recording that has grown since
    // the list read it -- OK before the walk of a file that owes none, or
    // このまま渡す, or a walk that failed -- was at neither the list's end
    // nor `seen`, and the tail written after it went into the output.
    // Only by hand (the row's own cuts are on the timeline `seen` already
    // holds), and only where the outline is not shorter than the list's
    // read on a recording the list read with seams in it (`seenOn` would
    // run the cut on over pictures the list found past an outline that fell
    // short -- a cat read on another clock). One read as one clock and
    // longer than the outline was read after the window took its look: a
    // recording still being written (the window's own walk runs a cut to
    // the outline's end on as it lands, `atOldEnd` in main.js). Refused
    // there too, the cut stayed at the outline's end, and このまま渡す, a
    // walk that failed or a run under way wrote the grown tail under it.
    const outlineSeen = (row) => {
      if (seenEnd !== undefined || !state.touched || !Number.isFinite(outlineEnd) || !(outlineEnd > 0)) return undefined;
      if (!Array.isArray(state.cuts) || !state.cuts.length || /\.iso[\\/]|@\d+-\d+$/i.test(row.path)) return undefined;
      const last = state.cuts.reduce((m, r) => Math.max(m, r.b), -Infinity);
      const half = halfPictureOf(row);
      if (!(Math.abs(last - outlineEnd) <= half)) return undefined;
      const len = row.info ? row.info.duration : NaN;
      const seams = !!row.info && Array.isArray(row.info.seams) && row.info.seams.length > 0;
      if (Number.isFinite(len) && outlineEnd < len - half && seams) return undefined;
      return outlineEnd;
    };
    const clip = byId(state.id);
    if (!clip) {
      // A row taken out of the list while the editor waited on its walk
      // (the list had moved on to another row, `walkOwedRow`), whose report
      // that the walk has landed comes while it is out: taken by the row,
      // which 削除を元に戻す puts back as it went -- but with its cuts on
      // the clock the walk settled, and owing nothing. Dropped, it came back
      // owing the walk (保存 and 出力開始 refused until an editor window
      // was opened and closed again) and with the cuts on the outline's
      // clock, which the output then took other pictures for.
      const gone = removedRow(state.id);
      // Or whose ✂ landed while it was out (`editor-cutting`): taken out in
      // a row switch's wait for it, with no question (it owed no walk), and
      // put back without the Del the window had made on it.
      const cutOut = !!gone && !gone.walkOwed && state.id === cutPendingId;
      if (gone && (gone.walkOwed || cutOut) && !walkOwed) {
        const took = gone.cmTaken;
        // A finding run in the window while the row was out, as `fresh` is
        // for a row in the list: not the visit's finding the removal took,
        // nor the row's own (the lane's), nor what the edit already said.
        // Put back by the removal's answer (or kept under the lane's), the
        // newest answer was lost: the row said the older one over a
        // timeline that held this one's band.
        const fresh =
          !!took &&
          !!state.cmNote &&
          state.cmNote !== took.phase &&
          state.cmNote !== gone.cmPhase &&
          !(gone.edit && state.cmNote === gone.edit.cmNote);
        if (state.touched) gone.edited = true;
        gone.edit = state;
        // The end of its timeline only where the walk has given one: a
        // report that no longer owes the walk without it having landed
        // (このまま渡す, a walk that failed) carries no `seen`, and its cuts
        // are still on the timeline the visit began on, whose end the
        // removal put back (`seenBefore`, see `editor-state` below). Cleared,
        // a cut to the end of a grown recording came back from 削除を元に戻す
        // at neither end, and the tail was written under it.
        const ended = seenEnd !== undefined ? seenEnd : outlineSeen(gone);
        if (ended !== undefined) gone.seen = ended;
        gone.walkOwed = false;
        // And its last cut run on to the list's read, as a report for a row
        // in the list runs it (`seenOn`, `heldOn` below): one to the
        // outline's end of a recording the list read longer since, or to
        // the end the visit held. Left there, 削除を元に戻す put the row back
        // with the cut short of the list's end, nothing read it again, and
        // the run wrote the pictures past it.
        seenOn(gone);
        heldOn(gone);
        // With the commercial answer that edit took, where the removal put
        // the one from before the visit back (`cmTaken`, see `remove`): the
        // finding's marks are in this report, and the row came back still
        // owing them to the editor, which put them down again.
        if (fresh) {
          const known = state.detectedWith || {};
          gone.cmState = "done";
          gone.cmPhase = state.cmNote;
          gone.cmInserts = typeof known.cm === "boolean" ? known.cm : null;
          gone.cmPending = false;
          gone.cmNothingOwed = false;
          gone.cmSource = null;
        } else if (took && took.newer) {
          // The lane's answer landed on the row while it was back in the
          // list, and was kept over the visit's finding (`remove`): what this
          // report's band says is older. One of nothing still has that band
          // to take down, as `runCm` says for a row with one.
          if (!gone.cmPending && Array.isArray(state.cmBlocks) && state.cmBlocks.length) gone.cmNothingOwed = true;
        } else if (took) {
          gone.cmState = took.state;
          gone.cmPhase = took.phase;
          gone.cmInserts = took.inserts;
          gone.cmPending = took.pending;
          gone.cmNothingOwed = took.nothing;
          gone.cmSource = took.source;
        }
        delete gone.cmTaken;
      }
      return;
    }
    // Sent for the row on screen while the next row's open has yet to put
    // its own recording up (`showingLeft` in main.js) -- one that hangs
    // leaves the window there to be worked in. Not onto a row divided or put
    // back together since the window left it (`leftVisits` no longer holds
    // it): that edit is of the row as it was, and written over the first
    // part it made that part the whole recording again.
    //
    // Nor the report of a ✂ that landed after the window had left the row
    // (`cutSaid` in main.js: a row switch waiting on it, no `shown`): the
    // list was on the next row by then, and a division made in that wait
    // had the whole recording minus the Del written over the first part --
    // the second part's pictures twice in the output.
    if (clip !== editing && editing !== null && !leftVisits.has(clip.id)) return;
    // The visit of a row the window has just left, for a detection that
    // landed in there in the last moments of that visit and whose report
    // came after the next row was asked for (`sync` waits 150 ms): it is
    // taken onto what キャンセル puts that row back to (below), as it is for
    // the row being edited. Not for a report sent while the next row's open
    // has yet to come up (`shown`): nothing can land then -- the editor
    // refuses a detection while swapping and drops the answer of one asked
    // before (`editId !== asked`) -- so a "landing" seen there is a lane's
    // finding on the row, which the window has not been told of.
    const visit = !shown && clip !== editing && editing !== null ? leftVisits.get(clip.id) || null : null;
    // That, for what such a report says about the commercial answer: the row
    // keeps the lane's, still owed to the editor (`cmPending`).
    const unaware = !!shown && clip !== editing;
    // A detection landing on the timeline: either the marks this window
    // handed over at `editor-open` (`cmPending`), or one run from inside the
    // editor, which comes back with a note the clip did not have before.
    //
    // Against what the editor said last time rather than against the row
    // where the row has a detection booked or running: the line under the
    // name is then the lane's (empty, or a percentage), and every state the
    // editor sent -- it repeats its note each time -- read as a new
    // detection, took the booking back and moved what キャンセル returns to.
    const booked = clip.cmState === "queued" || clip.cmState === "running";
    // A row put back by 削除を元に戻す before its walk landed, on which the
    // lane has since landed an answer of its own (`cmTaken.newer`, see
    // `runCm`): the finding this report carries is the visit's, older than
    // the row's, and the window was never told of the newer one, which the
    // row keeps (still owed to the editor). Taken, the lane's answer was lost.
    // Except a finding run in the window AFTER that (`fresh`): not the
    // visit's finding the removal took (`cmTaken.phase`), nor the row's own
    // (the lane's, which the window may have been told of), nor what the
    // window's last report already said. Passed by, the newest answer was
    // lost and the next visit put the lane's back over it.
    const taken = clip.cmTaken;
    const fresh =
      !!taken &&
      !!state.cmNote &&
      state.cmNote !== taken.phase &&
      state.cmNote !== clip.cmPhase &&
      !(clip.edit && state.cmNote === clip.edit.cmNote);
    const newer = clip !== editing && !!(taken && taken.newer) && !fresh;
    const landed =
      !unaware &&
      !newer &&
      state.cmNote &&
      (clip.cmPending ||
        (clip.cmNothingOwed && !booked) ||
        state.cmNote !== (booked ? clip.edit && clip.edit.cmNote : clip.cmPhase));
    // Has somebody done something in there? The editor answers it, having
    // the one thing needed to: what the timeline held when the recording
    // finished arriving. The marks beside the file, a disc's chapters and
    // every detection are not edits, whichever window ran them.
    if (state.touched) clip.edited = true;
    clip.edit = state;
    // A report from before the window's walk has landed says no end (no
    // walk yet): its cuts are still on the timeline the visit opened on,
    // whose end the row already holds -- kept. Cleared, a cut to the end of
    // a recording the window had seen longer than the list had read it
    // (the list's read again still under way), handed back by OK before the
    // walk, was found at neither end when that read landed, and the grown
    // tail was written under it.
    //
    // Kept as the visit began, that is (`seenBefore`), and not as the last
    // report left it: an earlier report of the same visit whose last cut
    // ended at the outline's end set it to that end (`outlineSeen`), and one
    // after it with that cut undone -- or undone and an interior cut made --
    // kept it. Handed over before the walk (このまま渡す, a walk that failed),
    // the row's cut to the list's old end then met a `seen` past it
    // (`sawMore` in `lastCutOn`) and was not run on: the grown tail was
    // written. A report sent for the row on screen while the next row's open
    // hangs (`shown`) has its visit in `leftVisits` too.
    //
    // But not while its last cut still ends at the end it holds. The open
    // pressed again after a walk that failed is the same visit, reported as
    // untouched and before a walk: put back to the visit's start then, the
    // cut made to the outline's end in the first attempt was at no end the
    // row knew, and the tail written after OK went into the output.
    const ended = seenEnd !== undefined ? seenEnd : outlineSeen(clip);
    const lastEnd = Array.isArray(state.cuts) ? state.cuts.reduce((m, r) => Math.max(m, r.b), -Infinity) : -Infinity;
    if (ended !== undefined) clip.seen = ended;
    else if (Number.isFinite(clip.seen) && Math.abs(lastEnd - clip.seen) <= halfPictureOf(clip)) {
      // Kept.
    } else if (clip === editing) clip.seen = seenBefore;
    else {
      const began = visit || leftVisits.get(clip.id);
      if (began) clip.seen = began.seenBefore;
    }
    // The band of the older finding is in the edit now: a newer answer of
    // nothing owes the editor its taking down (see `runCm`).
    if (newer && !clip.cmPending && Array.isArray(state.cmBlocks) && state.cmBlocks.length) clip.cmNothingOwed = true;
    // Kept beside the edit, not in it: see `walkOwedRow`.
    clip.walkOwed = !!walkOwed;
    // A cut to the window's end, where the list has read the recording
    // longer since (`seenOn`): the list's copy runs on, as the run writes it.
    // Also while the walk is owed where that end is the outline's
    // (`outlineSeen`, a recording read as one clock): the cuts are on the
    // clock the list read, and a run already under way writes the row as
    // this report leaves it (as `heldOn` below).
    if (!walkOwed || (seenEnd === undefined && ended !== undefined)) seenOn(clip);
    // And one to the end the visit holds (`heldOn`): every report before
    // the window's walk puts the cut back there, the one sent while the
    // next row's open hangs (`shown`) included, which no visit end follows.
    // Also while the walk is owed (a cut by hand on a .ts before the walk):
    // a run already under way writes the row as this report leaves it.
    heldOn(clip);
    // The last report of a visit the window has left: its last cut, where
    // that visit left it at the end the row was saved with (`cutFromBack`).
    if (visit && !walkOwed) cutFromBack(clip, visit.cutFrom);
    // Settled by this report where the row was put back before its walk
    // landed (`landed` above answers for the finding); see `remove`. Kept
    // where the lane's answer is the newer: the window repeats the visit's
    // finding in every report it sends, and the next one, read as a landing
    // against the answer still owed (`cmPending`), put it back over the
    // lane's. Gone with the window (`editor-closed`); a visit of the row's
    // own is told of the lane's answer and passes `newer` by.
    if (!walkOwed && !newer) delete clip.cmTaken;
    // A visit that came before the list's walk and has not had its own walk
    // land: the playlist's cuts are not in what it sent, and still owed. A
    // row the window has already left -- the next row double-clicked while
    // this one was being read -- takes them here, as soon as the list knows
    // where its clock begins; left to the walk landing, that had already
    // happened and nothing took them, and the row was written whole.
    if (state.playsDue && Array.isArray(clip.plays) && clip.plays.length) {
      clip.playsOwed = true;
      if (clip !== editing) takePlays(clip);
    }
    const known = state.detectedWith || {};
    if (state.cmNote && (landed || !booked) && !unaware && !newer) {
      const had = clip.cmState === "done";
      // The row's answer as it stood before the first finding to land on
      // such a visit -- the list's, or one run in there, which went the
      // same way: the row went on saying "done" and greying the pass over
      // a timeline that had none of it. Not over a pass the lane is running,
      // which answers for itself when it ends. A booking still waiting is
      // kept, though: the finding took it back, and the lane never reached it
      // -- cancelled out of, the row said "done" and greyed the pass over a
      // timeline with nothing on it, and nothing was left to answer.
      // The same for the row on screen while the next row's open has yet to
      // come up (`shown`): what キャンセル puts back for it is its visit's,
      // kept in `leftVisits`.
      const back = clip === editing ? { before, owedBack } : visit;
      if (landed && back && state.touched && !back.before && clip.cmState !== "running" && !back.owedBack) {
        const owed = {
          id: clip.id,
          state: clip.cmState,
          phase: clip.cmPhase,
          inserts: clip.cmInserts,
          pending: clip.cmPending,
          nothing: clip.cmNothingOwed,
          source: clip.cmSource,
        };
        if (clip === editing) owedBack = owed;
        else visit.owedBack = owed;
      }
      clip.cmPhase = state.cmNote;
      clip.cmState = "done";
      clip.cmPending = false;
      clip.cmNothingOwed = false;
      clip.cmSource = null;
      // What the finding on the timeline was asked. Only the editor knows
      // for one it ran; for the list's own it says what it was told.
      // Where it cannot say -- the sentence came off a `.cm.json` beside the
      // recording, or out of an edit saved before this was kept -- the row
      // does not know what was asked either, and a row that had no answer
      // before must not take this one as the lane's: it would grey the
      // lane's detection here while the editor's own stayed live. Nor one
      // that had: a finding that has just landed from in there and whose
      // question the editor cannot say (a read a share cut short) is what
      // the timeline holds now, not the answer the row had before.
      if (typeof known.cm === "boolean") clip.cmInserts = known.cm;
      else if (!had || landed) clip.cmInserts = null;
      // That fresh finding is now the answer the visit's reports carry: what a
      // removal puts back for them (`editor-state` of a row taken out), and
      // no longer passed by as older than the lane's (`newer`) -- its band in
      // the next report read as a lane's answer of nothing still owed.
      if (fresh && landed && clip.cmTaken) {
        clip.cmTaken = {
          state: clip.cmState,
          phase: clip.cmPhase,
          inserts: clip.cmInserts,
          pending: clip.cmPending,
          nothing: clip.cmNothingOwed,
          source: clip.cmSource,
        };
      }
    }
    // A flat detection run in there, to the settings in force, is the row's
    // answer as much as one the lane made: the row says so, and does not
    // offer the same pass again. Not over a booking, which is the newer
    // question, nor over an answer the row already has.
    for (const which of ["blank", "quiet"]) {
      const owed = clip[`${which}State`];
      if (known[which] !== prefs.flatAsked(which) || (owed !== "none" && owed !== "error")) continue;
      const kinds = which === "blank" ? ["black", "white"] : ["quiet"];
      const n = (state.flatRuns || []).filter((r) => kinds.includes(r.kind)).length;
      clip[`${which}Found`] = n;
      clip[`${which}State`] = "done";
      clip[`${which}Source`] = null;
      clip[`${which}Short`] = false;
      clip[`${which}Phase`] = t(`${which}.rowNote`, { n });
    }
    // **A detection is not an edit, so キャンセル does not undo it.** It is
    // minutes of reading the recording, asked for by its own button and out
    // here as often as in there, and the marks it leaves are its answer
    // rather than something anybody did to the clip. So the state it landed
    // in becomes what cancelling goes back to. Without this, detecting from
    // the list and then opening the editor to look and backing out lost the
    // marks -- and lost them for good, since the finding had already been
    // handed over and would not be offered again.
    //
    // **Only the detection, though, where somebody has edited in there as
    // well.** The state it landed in also holds the cuts, the tracks and the
    // cover chosen before it arrived, and taken whole it made those what
    // キャンセル went back to: a cut made, then a detection, then Escape and
    // "discard" -- and the cut stayed on the row and was written. So the
    // finding and the marks are taken across onto what cancelling already
    // went back to, and nothing else. A row with nothing to go back to
    // (opened for the first time) keeps nothing; the marks go with the
    // rest, as they did before a detection could land at all.
    //
    // And onto that visit's, for the row on screen while the next row's open
    // has yet to come up: a detection landing then went with the visit's
    // edits on Escape+破棄.
    //
    // And the row asked for again while the next row's open still hung: that
    // press began a visit from the row's last report, and this one, of the
    // recording as it stood on screen before the press (`shown`), carries a ✂
    // that landed since. The window comes up on the row with it as what it
    // arrived with, so it is what キャンセル goes back to; left at the press,
    // Escape asked nothing and took the cut away.
    if (shown && clip === editing) {
      before = JSON.parse(JSON.stringify(state));
      editedBefore = clip.edited;
      seenBefore = clip.seen;
    } else if (landed && (clip === editing || visit)) {
      const now = JSON.parse(JSON.stringify(state));
      const was = clip === editing ? before : visit.before;
      let next = was;
      if (!state.touched) next = now;
      else if (was) {
        next = {
          ...was,
          keyframes: now.keyframes,
          activeKey: now.activeKey,
          cmBlocks: now.cmBlocks,
          cmNote: now.cmNote,
          cmFinding: now.cmFinding,
          detectedWith: now.detectedWith,
          flatRuns: now.flatRuns,
        };
      }
      if (clip === editing) before = next;
      else visit.before = next;
      // Taken whole (nothing done in there), it is the visit's timeline:
      // its last cut already run on to the window's end (`ranTo`), which
      // is the end it is to be judged by when put back (`seenBefore`).
      // Left at the visit's start, a recording grown on again before the
      // window went had that cut not reach either end, and the tail was
      // written under it. Not by a report from before the walk (no `seen`):
      // that state's cuts are still on the timeline the visit began on,
      // whose end the row holds (above); cleared, the cut to that end came
      // back at neither end and the grown tail was written.
      if (!state.touched) {
        if (clip === editing) seenBefore = clip.seen;
        else visit.seenBefore = clip.seen;
      }
    }
    paintRow(clip);
    // The detect buttons down the side are about the selection, which this
    // row may be in.
    paintButtons();
    // And the line over the list, whose length is the rows' cut lengths.
    paintTotals();
    // The row's picture is about the cuts as much as the line under the name
    // is. It repaints the row itself when it has one, and says nothing when
    // the cuts have not moved.
    refreshPoster(clip);
    // The other way a project changes: a cut made in the other window. It
    // repaints one row rather than the list, so it says so itself.
    touch();
    if (screen === "outset") renderOutset();
    if (screen === "out") renderOutScreen();
    // And 継ぎ目の編集, which previews the joins on these bounds: off the
    // output settings screen nothing else tells it until the visit ends.
    followCross();
  });

  // A row put back as a visit found it: its edit, its commercial answer where
  // a finding had taken it, and the mark that says it has been edited.
  const putBack = (clip, was, wasEdited, owed, plays, seen) => {
    clip.edit = was;
    // And the end of the timeline that edit was made on (`seenBefore`) --
    // none, where the visit began with none: a default here kept the
    // visit's own (a grown recording's) for a row first visited then, and
    // the cut to the old end put back met a `seen` past it (`sawMore`) and
    // was not run on.
    clip.seen = seen;
    // Nor the end the visit's last cut left held for the list's walk
    // (`cutFromBack`): saved before that walk, the row was written with it
    // over a cut ending elsewhere. The one the visit took off the row is
    // handed back after this.
    clip.cutFrom = undefined;
    // And the playlist's cuts, owed again where they were when the visit
    // began; see `leftVisits`.
    if (plays) clip.playsOwed = true;
    // Not over a detection booked since, which is the newer question.
    const rebooked = clip.cmState === "queued" || clip.cmState === "running";
    if (!was && owed && owed.id === clip.id && !rebooked) {
      clip.cmState = owed.state;
      clip.cmPhase = owed.phase;
      clip.cmInserts = owed.inserts;
      clip.cmPending = owed.pending;
      clip.cmNothingOwed = owed.nothing;
      clip.cmSource = owed.source;
      paintButtons();
      // The booking handed back, to the lane that was to answer it.
      if (clip.cmState === "queued") pump();
    }
    // Along with the mark that says the row has been edited: what is being
    // put back is the row as the window found it, and a row cancelled out of
    // has not been edited unless it had been before.
    clip.edited = wasEdited;
  };

  // A ✂ on a variable-rate row still asking the stage where OUT's picture
  // ends (`cutting` in main.js): the cut is not in the row's edit until it
  // lands, and the editor reports it just before it says it has.
  listen("editor-cutting", (ev) => {
    const { id, pending, told } = ev.payload || {};
    if (overtaken("cutting", told)) return;
    cutPendingId = pending && Number.isFinite(id) ? id : null;
    // 分割, which is not offered for that row meanwhile (`divisible`).
    paintButtons();
  });

  // OK pressed: what it handed over (the `editor-state` sent just before
  // this) is what a キャンセル in the close delay that follows -- the same
  // row opened again at once -- goes back to. Left on the visit's start, the
  // cut OK had just handed over was dropped with it. See `ok_then_reopen_fast`.
  listen("editor-ok", (ev) => {
    editorGoing = true;
    editorGoings += 1;
    askedInto = null;
    const clip = byId((ev.payload || {}).id);
    if (!clip || clip !== editing) return;
    before = clip.edit ? JSON.parse(JSON.stringify(clip.edit)) : null;
    editedBefore = clip.edited;
    seenBefore = clip.seen;
    owedBack = null;
  });

  // A flat (black/white, quiet) detection landed in there. Not an edit, so
  // キャンセル does not undo it -- as `editor-state` does for a commercial
  // finding that lands (`landed`): the whole state where nothing else was
  // done in there, else its marks and its runs onto what cancelling goes
  // back to, and nothing for a row with nothing to go back to.
  listen("editor-flat", (ev) => {
    const state = ev.payload;
    if (!state || typeof state !== "object") return;
    const clip = byId(state.id);
    if (!clip) return;
    const visit =
      !state.shown && clip !== editing && editing !== null ? leftVisits.get(clip.id) || null : null;
    if (clip !== editing && !visit) return;
    const now = JSON.parse(JSON.stringify(state));
    delete now.shown;
    // Kept beside the edit, not in it, as `editor-state` keeps it: put back
    // by キャンセル, it went into the row's edit and the project file.
    delete now.walkOwed;
    delete now.seen;
    delete now.outlineEnd;
    delete now.told;
    const was = clip === editing ? before : visit.before;
    let next = was;
    if (!state.touched) next = now;
    else if (was) {
      next = {
        ...was,
        keyframes: now.keyframes,
        activeKey: now.activeKey,
        detectedWith: now.detectedWith,
        flatRuns: now.flatRuns,
      };
    }
    if (clip === editing) before = next;
    else visit.before = next;
    // And, taken whole, the end of the timeline it was on (see the same
    // in `editor-state`), where the walk has given one.
    const seenEnd = Number.isFinite(state.seen) && state.seen > 0 ? state.seen : undefined;
    if (!state.touched && seenEnd !== undefined) {
      if (clip === editing) seenBefore = seenEnd;
      else visit.seenBefore = seenEnd;
    }
  });

  listen("editor-cancel", (ev) => {
    const said = ev.payload !== null && typeof ev.payload === "object" ? ev.payload : { id: ev.payload };
    editorGoing = true;
    editorGoings += 1;
    askedInto = null;
    // No report from before it is taken any more: see `overtaken`.
    for (const id of [said.id, said.shown]) if (id !== undefined && id !== null) overtaken(id, said.told);
    // What is put back is what the row being edited had: a cancel naming
    // another row -- the one the window was on before a double-click moved
    // it along -- would write this row's cuts over that one's.
    const named = byId(said.id);
    const clip = named && named !== editing ? null : named || editing;
    // And the row whose recording was on screen, where the next row's open
    // had not put its own up yet (an open that hangs): what was thrown away
    // is that row's visit, cut there or before. It goes back to how the
    // visit found it -- not where the list has divided it, put it back
    // together or taken it out since (`leftVisits` no longer holds it).
    const shown = said.shown !== undefined && said.shown !== null ? byId(said.shown) : null;
    const visit = shown && shown !== clip ? leftVisits.get(shown.id) : null;
    if (clip) putBack(clip, before, editedBefore, owedBack, false, seenBefore);
    owedBack = null;
    // Its last cut, run on where the visit began owing that, goes with the
    // window (`editor-closed`, `cutFromBack`); the row it was on before, here.
    if (visit) {
      putBack(shown, visit.before, visit.editedBefore, visit.owedBack, visit.playsOwed, visit.seenBefore);
      cutFromBack(shown, visit.cutFrom);
      leftVisits.delete(shown.id);
      // As `editor-closed` does for the row the window was on: the
      // playlist's cuts, where the visit is being let go of without them.
      takePlays(shown);
    }
    paintList();
    // Put back the picture the cuts being put back are of.
    if (clip) refreshPoster(clip);
    if (visit) refreshPoster(shown);
  });

  // The editor window has gone -- by OK, by キャンセル, or by its own cross.
  // Whichever it was, what it did is already here. What is left is the row
  // itself: it was passed over while the editor had it, and if it was never
  // read the lane can have it now -- cheaply, since the editor will have
  // written its seek index.
  //
  // **Not every one of these is about the window that is up.** Close the
  // editor and open another row straight away, and the news of the first
  // window going can be read after the second one has been asked for -- the
  // message and the double-click come to this window down different roads.
  // Acting on it then let go of the row that had just been opened, and the
  // new window sat there empty: it asks for its clip by name and the answer
  // to that is the row this holds, so a row let go of is a cut editor that
  // never loads anything and can only be closed. Reported as a window that
  // now and then came up blank and came up properly on the third try, which
  // is exactly what a race between two messages looks like from the outside.
  //
  // So the window is asked whether one is actually up, and a close that
  // arrives while another is being built is passed over on the spot -- the
  // window being built cannot be the one that has closed.
  listen("editor-closed", async () => {
    // An unanswerable question is taken as "no window", because the cost of
    // the two mistakes is not the same: a close passed over for good leaves
    // the list thinking it is still editing, with the row wearing 編集中 and
    // the lanes walking past it until the program is restarted.
    if (opening) {
      closesPassed += 1;
      return;
    }
    const was = editing;
    const gen = editorAsks;
    if (await invoke("editor_up").catch(() => false)) return;
    // Asked again after the answer: a row opened while it was on its way is
    // the window being built, and the question was about the one before it.
    if (opening || editing !== was) return;
    // And the same row pressed again, which `editing` does not show: the
    // window built for it is up by now, and letting go of the row left it
    // blank. Asked once more, because that press can as well have found the
    // old window on its way out, and then nothing is up.
    if (editorAsks !== gen) {
      if (await invoke("editor_up").catch(() => false)) return;
      if (opening || editing !== was) return;
    }
    // What that window found while it had the row. Its commercial detection
    // comes back inside the edit (`editor-state`); the two flat ones are in
    // the cache, and this is where the row goes and reads them.
    editing = null;
    before = null;
    const from = cutBefore;
    cutBefore = undefined;
    leftVisits.clear();
    cutPendingId = null;
    // Nothing is owed by a window that is not there: every row, not only
    // the last one it was on -- a row it waited on while the list had moved
    // on (`walkOwedRow`) may have had no word since.
    // And the rows taken out of the list meanwhile, which 削除を元に戻す
    // would otherwise put back owing a walk no window is left to report on.
    for (const c of clips) {
      c.walkOwed = false;
      delete c.cmTaken;
    }
    for (const c of removedRows()) {
      c.walkOwed = false;
      delete c.cmTaken;
    }
    // The playlist's cuts, where the visit ended without the editor having
    // its say (キャンセル) and the walk landed while it was up.
    if (was) takePlays(was);
    paintList();
    pump();
    if (was) restoreFlat(was);
    // Its last cut, where the visit left it at the end the row was saved
    // with: see `cutFromBack`.
    if (was) cutFromBack(was, from);
    // The recording the window had open, as it is now; see `recheckLength`.
    if (was && clips.includes(was)) recheckLength(was);
    // The row asked for in the moment that window went, which it never heard.
    const lost = askedInto;
    editorGoing = false;
    askedInto = null;
    if (lost && was && lost.id === was.id && Date.now() - lost.at < 1500) edit(was);
  });

  // An open that failed before its recording came up: the window is still
  // on the row before it, its recording and its cuts on screen, and goes on
  // as that row. So does this window -- which row is being edited, what
  // キャンセル puts back -- or OK and キャンセル there were about the row
  // that failed. Not where another row has been asked for since.
  //
  // Nor to a row the list has taken out, divided or put back together while
  // the open was on its way (`leftVisits` no longer holds it): what is on
  // screen is that row's edit from before, and handed back -- the window
  // reports as it goes -- it was written over the first part of the
  // division, which then held the whole recording again. The window goes
  // instead, as it does when the row it is on is taken out (`remove`).
  // The row the window is waiting on (the walk of a transport stream cut by
  // hand while it was walked, `walkOwedRow`), pressed again while the list
  // had moved on to another row: the window never left it, and drops the
  // switch it was waiting to make. The press took the row as a new visit
  // that began from its last report -- with the cut in it -- and キャンセル
  // then kept that cut. The visit is the one the window never left, as
  // `editor-back` puts it back.
  listen("editor-stay", (ev) => {
    const { id } = ev.payload || {};
    if (!editing || editing.id !== id) return;
    const visit = leftVisits.get(id);
    if (!visit) return;
    ({ before, editedBefore, seenBefore, owedBack, cutFrom: cutBefore } = visit);
    if (visit.playsOwed) editing.playsOwed = true;
  });

  listen("editor-back", async (ev) => {
    const { id, failed } = ev.payload || {};
    if (!editing || editing.id !== failed) return;
    const clip = byId(id);
    const visit = clip ? leftVisits.get(id) : null;
    const was = editing;
    // The end the row that failed was saved with, which opening it took off
    // it: handed back below, as `editor-closed` would (`cutFromBack`).
    const held = cutBefore;
    if (!visit) {
      editing = null;
      before = null;
      cutBefore = undefined;
      if (clips.includes(was)) takePlays(was);
      cutFromBack(was, held);
      paintList();
      await invoke("close_editor");
      pump();
      return;
    }
    editing = clip;
    ({ before, editedBefore, seenBefore, owedBack, cutFrom: cutBefore } = visit);
    // Owed again for as long as the window is back on it, as on the visit
    // before: leaving it for the row that failed took them as handed over,
    // and キャンセル now puts it back to what that visit found.
    if (visit.playsOwed) clip.playsOwed = true;
    // The title bar was given the failed row's name on the press.
    invoke("retitle_editor", { title: t("editor.windowTitle", { clip: clipLabel(clip) }) });
    // The row that failed is left as `editor-closed` would leave it.
    if (clips.includes(was)) takePlays(was);
    cutFromBack(was, held);
    tellFold();
    // A finding the list's pass made on this row while the window was on its
    // way to the other one: owed to the editor, and never told it -- `runCm`
    // tells only the row being edited, which this was not then. Untold, the
    // window's next report (its old sentence, with `cmPending` still set)
    // read as the finding landing, and the older sentence took its place.
    // Where the row up never finished arriving (`stalledId` in main.js) this
    // brings it up again, as a second double-click on it would.
    if (clip.cmPending || clip.cmNothingOwed) tellEditor();
    paintList();
    pump();
  });

  // 継ぎ目の編集's own three. It asks for the joins when its page is up, hands
  // the settings back on OK, and says nothing at all on キャンセル -- which is
  // what makes it a cancel: nothing in the list is touched until `cross-done`
  // arrives.
  listen("cross-ready", () => {
    crossUp = true;
    tellCross();
  });

  listen("cross-done", (ev) => {
    const said = (ev.payload && ev.payload.joins) || [];
    let changed = false;
    const list = ready();
    for (const answer of said) {
      const clip = byId(answer.id);
      if (!clip) continue;
      // Only onto the join the window was showing: the row is still followed
      // by the row it was followed by there. A row moved, taken out or added
      // since, the setting would land on another seam; `followCross` has sent
      // the window the new joins, and this answer was on its way before they
      // got there.
      const k = list.indexOf(clip);
      if (answer.afterId != null && (k < 0 || !list[k + 1] || list[k + 1].id !== answer.afterId)) {
        jlog(`cross-done: the join after row ${answer.id} has changed, not written`);
        continue;
      }
      const was = JSON.stringify(clip.after || null);
      // Written back as the window left it, including `null` for a join it
      // cleared: a crossing nobody has said anything about is absent rather
      // than present and switched off, which is what `NO_CROSSING` is the
      // shape of and what `makeClip` starts every row at.
      clip.after = crossingFrom(answer.after);
      if (JSON.stringify(clip.after || null) !== was) changed = true;
    }
    if (!changed) return;
    renderCrossing();
    renderOutScreen();
    touch();
  });

  listen("cross-closed", () => {
    if (crossOpening) return;
    crossUp = false;
    crossSent = "";
    // The plan and the line beside the button both describe what the
    // transitions cost, and either may have been changed in there.
    renderCrossing();
    renderOutScreen();
  });
}

// --- adding clips -------------------------------------------------------

async function addPaths(inputs) {
  // Everything the list is handed goes through the backend first: a share
  // named the way it is written down -- smb://nas/rec/a.ts, \\nas\rec\a.ts --
  // has to become the mount point it is under before anything can open it,
  // and a folder stands for the files in it, which is how a night's
  // recordings arrive as one line pasted from the NAS.
  const gen = listGen;
  let resolved;
  try {
    resolved = await invoke("resolve_paths", { paths: inputs });
  } catch (e) {
    sayRaw(String(e));
    return [];
  }
  // Another project was put up while the folder was being read.
  if (gen !== listGen) return [];
  const failed = resolved.filter((r) => r.error);
  const found = resolved.flatMap((r) => r.files);
  // Named by the person adding them, so a project naming them is theirs.
  trustShares(inputs);
  const taken = [];
  const skipped = [];
  for (const f of found) {
    // A disc is a question rather than a file: which of the sixty-two things
    // on it did you mean, and which of their tracks. Asked one disc at a
    // time, in the order the discs turned up, and the list is left alone
    // until it has been answered.
    if (f.what === "disc") {
      const picked = await chooseFromDisc(f);
      if (gen !== listGen) return [];
      for (const chosen of picked) {
        if (byPath(chosen.path)) continue;
        const clip = makeClip(chosen);
        clips.push(clip);
        taken.push(clip);
      }
      continue;
    }
    if (!VIDEO_EXT.includes(extOf(f.path))) {
      skipped.push(nameOf(f.path));
      continue;
    }
    if (byPath(f.path)) continue;
    const clip = makeClip(f);
    clips.push(clip);
    taken.push(clip);
  }
  // What has just arrived is what the next thing done to the list is about, so
  // it is what is selected -- and whatever was selected before is not. Three
  // recordings dropped onto a list of twenty are three rows to detect, move or
  // rename, and finding them again afterwards is work the drop already did.
  if (taken.length) {
    clips.forEach((c) => (c.selected = false));
    taken.forEach((c) => (c.selected = true));
    anchor = clips.indexOf(taken[0]);
  }
  renderList();
  if (taken.length) taken[0].row.scrollIntoView({ block: "nearest" });
  listRows(taken);
  // One at a time rather than a hundred at once: each is a stat on whatever
  // the recordings are on, and the answer is wanted before anyone looks at
  // the row rather than this instant.
  (async () => {
    for (const clip of taken) {
      await restoreCm(clip);
      await restoreFlat(clip);
    }
  })();
  fillFirstLook();
  // A path that could not be reached at all is the more useful thing to say,
  // so it wins the one line there is. What an earlier drop said is about that
  // drop, and goes with this one.
  if (sticky && sticky === dropSaid) sticky = "";
  dropSaid = "";
  dropAgain = null;
  if (failed.length) {
    dropAgain = () =>
      engineSays(failed[0].error) + (failed.length > 1 ? t("list.andMore", { n: failed.length - 1 }) : "");
  } else if (skipped.length) {
    dropAgain = () =>
      t("list.unsupported", { names: skipped.slice(0, 3).join(", ") }) +
      (skipped.length > 3 ? t("list.andMore", { n: skipped.length - 3 }) : "");
  }
  if (dropAgain) {
    dropSaid = dropAgain();
    note(dropSaid);
  }
  if (taken.length) pump();
  return taken;
}

// --- ディスクの読み込み --------------------------------------------------
//
// A file is one recording and needs no question asked about it. A disc is
// not: a pressed Blu-ray holds twelve episodes among fifty logos, warnings,
// menu loops and eight second transitions, and its own index calls all
// sixty-two of them `000NN`. Adding them all would make the list a thing to
// prune; adding the ones this program guessed at would be guessing.
//
// So the disc's index is laid out and the question is asked once, before
// anything is opened -- which is why every answer here is in terms the index
// can give: a length, a size, and a track named by the PID it sits on.

/// What the chooser is looking at, or null when it is not open.
let chooser = null;

/// Counts the lists this window has put up, so that recordings still being
/// added to the one before can tell. See `addPaths` and `dropPendingAdds`.
let listGen = 0;
/// The discs already waiting to be asked about. Two drops can be in flight at
/// once -- a folder being walked while a second is dropped on top of it -- and
/// there is one dialog, so they queue rather than the second one taking the
/// first one's window out from under it.
let asking = Promise.resolve();

/// Ask which of a disc's recordings to add, and which of their tracks.
///
/// Resolves to the rows that were ticked, ready for `makeClip`. Cancelling
/// resolves to none of them, which is the same as never having dropped the
/// disc.
function chooseFromDisc(disc) {
  // A disc still waiting its turn when the list was put down is not asked
  // about at all: `dropPendingAdds` closes only the chooser that is up, and
  // the one behind it came up over the other project and its answer was
  // thrown away by `addPaths`.
  const gen = listGen;
  const answered = asking.then(() => (gen === listGen ? askAboutDisc(disc) : []));
  // The queue only sequences; a failure in one dialog is not the next one's
  // business.
  asking = answered.catch(() => {});
  return answered;
}

function askAboutDisc(disc) {
  return new Promise((resolve) => {
    chooser = {
      disc,
      resolve,
      // Per clip, and beside the disc's own row rather than in it: whether it
      // is coming, which of its tracks are switched off, and whether its
      // tracks are on show.
      state: disc.clips.map((c) => ({ take: !!c.wanted, drop: [], open: false })),
      // A disc of recordings is a disc of things somebody chose to record, so
      // there is nothing to hide; a pressed disc -- Blu-ray or DVD -- is
      // mostly not the film, and opening on all sixty-two rows would bury the
      // twelve that were meant.
      showAll: disc.kind === "bdav",
    };
    // Said before anything is ticked rather than after: the index of such a
    // disc reads and every stream it names does not, so the list below is
    // complete and none of it can be opened.
    el("disc-protected-row").hidden = !disc.protected;
    el("disc-show-all").checked = chooser.showAll;
    el("disc-show-all-row").hidden = disc.kind === "bdav";
    el("disc-what").textContent = t("disc.what", {
      label: disc.label,
      kind: t(`disc.kind.${disc.kind}`),
      n: disc.clips.length,
    });
    renderChooser();
    el("disc").hidden = false;
    el("disc-ok").focus();
  });
}

/// Put the chooser away, answering what was ticked.
function closeChooser(take) {
  if (!chooser) return;
  const { disc, state, resolve } = chooser;
  chooser = null;
  el("disc").hidden = true;
  el("disc-list").innerHTML = "";
  if (!take) {
    resolve([]);
    return;
  }
  resolve(
    disc.clips
      .map((c, i) => ({ clip: c, st: state[i] }))
      .filter(({ st }) => st.take)
      .map(({ clip, st }) => ({
        path: clip.path,
        name: clip.label,
        stem: clip.stem,
        home: clip.home,
        chapters: clip.chapters,
        plays: clip.plays,
        playsOwed: true,
        made: clip.made,
        ran: clip.ran,
        description: clip.description,
        channel: clip.channel,
        // Nought is the disc's index saying it does not know, which is not
        // the same as a row with no number in it -- so it arrives as nobody
        // having said, and the stream is still asked. See `channelNumberOf`.
        channelNumber: clip.channel_number || null,
        dropPids: st.drop.slice(),
      }))
  );
}

/// Which rows are on show. A short clip nobody has ticked is out of the way
/// until it is asked for; one that *is* ticked stays visible however short it
/// is, because a row that vanished when it was chosen would be a row that
/// could not be unchosen.
function shownRows() {
  const { disc, state, showAll } = chooser;
  return disc.clips
    .map((_, i) => i)
    .filter((i) => showAll || disc.clips[i].wanted || state[i].take);
}

function renderChooser() {
  if (!chooser) return;
  const { disc, state } = chooser;
  const list = el("disc-list");
  list.innerHTML = "";
  const shown = shownRows();
  for (const i of shown) {
    const clip = disc.clips[i];
    const st = state[i];
    const li = document.createElement("li");
    const row = document.createElement("div");
    row.className = "disc-row";

    const box = document.createElement("input");
    box.type = "checkbox";
    box.checked = st.take;
    box.id = `disc-take-${i}`;
    box.addEventListener("change", () => {
      st.take = box.checked;
      paintChooserCount();
    });
    const label = document.createElement("label");
    label.className = "name";
    label.htmlFor = box.id;
    label.textContent = clip.label;
    // The path is the one thing the row cannot show and somebody will want:
    // which of the disc's streams this actually is.
    label.title = clip.path;
    const len = document.createElement("span");
    len.className = "num";
    len.textContent = clock(clip.duration);
    const bytes = document.createElement("span");
    bytes.className = "num";
    bytes.textContent = size(clip.bytes);
    row.append(box, label, len, bytes);

    if (clip.tracks.length) {
      const more = document.createElement("button");
      more.type = "button";
      more.className = "more";
      more.textContent = `${st.open ? "▾" : "▸"} ${t("disc.tracks", { n: clip.tracks.length })}`;
      more.addEventListener("click", () => {
        st.open = !st.open;
        renderChooser();
      });
      row.append(more);
    } else {
      const none = document.createElement("span");
      none.className = "dim";
      none.textContent = t("disc.noTracks");
      row.append(none);
    }
    li.append(row);
    if (st.open && clip.tracks.length) li.append(trackPanel(i));
    list.append(li);
  }

  const hidden = disc.clips.length - shown.length;
  if (hidden > 0) {
    const li = document.createElement("li");
    const row = document.createElement("div");
    row.className = "disc-row dim";
    row.textContent = t("disc.hidden", { n: hidden });
    li.append(row);
    list.append(li);
  }
  paintChooserCount();
}

/// The tracks under one row.
function trackPanel(at) {
  const { disc, state } = chooser;
  const clip = disc.clips[at];
  const st = state[at];
  const ul = document.createElement("ul");
  ul.className = "disc-tracks";

  clip.tracks.forEach((track, n) => {
    const li = document.createElement("li");
    const box = document.createElement("input");
    box.type = "checkbox";
    box.id = `disc-track-${at}-${n}`;
    // Three cases, and only one of them is a choice. The video is what a cut
    // is *of*; the graphics a Blu-ray's subtitles and menus are made of
    // cannot go on a cut timeline at all, and are listed to say they are
    // being left behind rather than to offer anything about them.
    const fixed = track.kind === "video" || !track.carried;
    box.checked = track.carried && !st.drop.includes(track.pid);
    box.disabled = fixed;
    if (!fixed) {
      box.addEventListener("change", () => {
        st.drop = box.checked
          ? st.drop.filter((pid) => pid !== track.pid)
          : st.drop.concat([track.pid]);
      });
    }
    const label = document.createElement("label");
    label.htmlFor = box.id;
    const bits = [t(`disc.${track.kind}`), track.detail];
    if (track.language) bits.push(track.language);
    bits.push(t("disc.pid", { pid: track.pid.toString(16).padStart(4, "0") }));
    if (!track.carried) bits.push(t("disc.gone"));
    else if (track.kind === "video") bits.push(t("disc.needed"));
    label.textContent = bits.join(t("sep"));
    if (fixed) label.className = "gone";
    li.append(box, label);
    ul.append(li);
  });

  // Every episode on a disc carries the same tracks, and answering the same
  // question twelve times is not answering it once. Offered only where there
  // is more than one row it would apply to and something on them to switch
  // off, so that a disc of one recording -- or one whose only tracks are the
  // video and the graphics beside it -- does not grow a button that does
  // nothing.
  const like = sameTracks(at);
  const choosable = clip.tracks.some((k) => k.carried && k.kind !== "video");
  if (like.length > 1 && choosable) {
    const apply = document.createElement("button");
    apply.type = "button";
    apply.className = "mini apply";
    apply.textContent = t("disc.apply");
    apply.addEventListener("click", () => {
      for (const other of like) state[other].drop = st.drop.slice();
      renderChooser();
      el("disc-count").textContent = t("disc.applied", { n: like.length });
    });
    ul.append(apply);
  }
  return ul;
}

/// Which rows carry the same tracks as this one, this one included.
///
/// The same by what the disc says about them -- the kind, the PID, the codec
/// and the language -- because that is the whole of what a track choice was
/// made against.
function sameTracks(at) {
  const { disc } = chooser;
  const shape = (c) =>
    c.tracks.map((k) => `${k.kind}:${k.pid}:${k.detail}:${k.language || ""}`).join("|");
  const want = shape(disc.clips[at]);
  return disc.clips.map((_, i) => i).filter((i) => shape(disc.clips[i]) === want);
}

function paintChooserCount() {
  if (!chooser) return;
  const n = chooser.state.filter((st) => st.take).length;
  el("disc-count").textContent = n ? t("disc.count", { n }) : t("disc.countNone");
  // Nothing ticked and 読み込む would mean the same as キャンセル, which is a
  // button that says one thing and does another.
  el("disc-ok").disabled = n === 0;
}

el("disc-all").addEventListener("click", () => {
  if (!chooser) return;
  // What is on show, and not the whole disc: ticking fifty rows nobody can
  // see is not what a button beside them says it does.
  for (const i of shownRows()) chooser.state[i].take = true;
  renderChooser();
});
el("disc-none").addEventListener("click", () => {
  if (!chooser) return;
  for (const st of chooser.state) st.take = false;
  renderChooser();
});
el("disc-show-all").addEventListener("change", () => {
  if (!chooser) return;
  chooser.showAll = el("disc-show-all").checked;
  renderChooser();
});
el("disc-ok").addEventListener("click", () => closeChooser(true));
el("disc-cancel").addEventListener("click", () => closeChooser(false));
window.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape" && chooser) closeChooser(false);
});

/// ファイルを追加: the picker, and whatever is picked put on the list.
async function pickFiles() {
  const picked = await dialog.open({
    multiple: true,
    filters: [
      { name: t("dialog.video"), extensions: VIDEO_EXT },
      // A disc image is one line in the picker and several in the list: what
      // is added is the recordings on it. A folder holding a disc is added
      // by dropping it, the same as a folder of recordings.
      { name: t("dialog.disc"), extensions: ["iso"] },
    ],
  });
  if (!picked) return;
  await addPaths(Array.isArray(picked) ? picked : [picked]);
}
el("add-files").addEventListener("click", pickFiles);

// Dropping files. Tauri intercepts the drag before the page sees it, so the
// window's own events are what carry the paths -- the HTML5 ones never fire
// with `dragDropEnabled`, which is the default and is what lets a drop
// anywhere in the window count.
// Heard for this window only. `listen` on its own hears an event whatever it
// was sent to, and the cut editor, 拡大表示 and 継ぎ目の編集 take drops as well:
// a recording dropped on the editor was added to the list behind it, and a
// project dropped there put the list down and closed the editor on its row.
const listenHere = (() => {
  const here = T.webviewWindow && T.webviewWindow.getCurrentWebviewWindow
    ? T.webviewWindow.getCurrentWebviewWindow()
    : null;
  return here ? (name, fn) => here.listen(name, fn) : listen;
})();

if (listen) {
  listenHere("tauri://drag-enter", () => !isTool() && el("droptarget").classList.add("over"));
  listenHere("tauri://drag-leave", () => el("droptarget").classList.remove("over"));
  listenHere("tauri://drag-drop", (ev) => {
    el("droptarget").classList.remove("over");
    // Not in the batch tool. What it has open is a job out of the queue, and
    // it has no list screen to come back from: a drop there put the tool on a
    // screen with no tabs, and one landing while a job's list was being read
    // was written out as part of that job -- or, a project, in place of it.
    if (isTool()) return;
    const paths = ev.payload?.paths || [];
    if (!paths.length) return;
    // A project dropped on the window is a project being opened. One at a
    // time and nothing else with it: two projects are two lists, and a
    // project alongside recordings does not say whether the recordings are
    // to be added to it or dropped instead of it.
    if (paths.length === 1 && extOf(paths[0]) === PROJECT_EXT) {
      openDroppedProject(paths[0]);
      return;
    }
    // A drop is a way of adding clips, so it lands on the list whichever
    // screen was up when it happened.
    show("input");
    addPaths(paths);
  });
}

// --- the queue ----------------------------------------------------------
//
// Three lanes, each working down the list in order, one pass at a time, all
// three running together:
//
//   walk  -- reads every packet and writes the seek index. This is what makes
//            a row real: its length, its lossless points, its Smart badge.
//   pics  -- decodes the key pictures of a clip the walk has been over: the
//            row's picture, the scenes, and the scrub track the editor would
//            otherwise build when it opened.
//   cm    -- looks for commercial breaks.
//
// Three because they are three different loads and the machine has room for
// all of them at once. The walk is the disc: one core reading a gigabyte a
// second and touching no decoder. The pictures are the cores: every key
// picture through libavcodec at around four seconds a gigabyte. A detection
// is one core and a great deal of waiting -- libavcodec threads none of what
// it reads.
//
// Running the walk and the pictures side by side rather than one after the
// other is what makes the list quick. Serially they added up: the walk read
// the whole recording, and then the picture pass read the whole recording
// again, and neither was doing what the other was waiting on. Side by side
// the walk runs ahead through the list while the pictures follow it clip by
// clip -- so every row is real at disc speed, and the decoding costs almost
// nothing on the clock because it happens during reads it is not waiting for.
//
// The pictures follow the walk *closely* on purpose. They read the same
// recording the walk has just been through, so the second read is served out
// of what the first one left in the page cache rather than off the disc
// again. Sweeping all the walks first and all the pictures afterwards lost
// that -- measured at 18% off the picture passes -- because by the time a
// clip's pictures came up, three other recordings had been through the cache.
//
// The lanes run whether or not the cut editor is open. What gives way to the
// editor is not the work but its share of the machine -- `background_threads`
// on the Rust side hands the passes part of it while that window is up.

/// Which lanes have a pass in flight, so none is started twice.
const lanes = { walk: false, pics: false, cm: false, blank: false, quiet: false };
const running = () => lanes.walk || lanes.pics || lanes.cm || lanes.blank || lanes.quiet;

/// Set between a press on 解析を中止 and the last pass giving up.
///
/// The stop is a counter the passes read as they go, so what is running
/// ends a moment after the press rather than at it -- and until 0.8.4 a
/// detection read on to the end of the recording first. The list said
/// 解析を止めました at once all the same, and the button went on offering
/// 解析を中止 until the pass came back: a press that looked as if it had done
/// nothing. So the button says 中止しています… for as long as that takes, and
/// the sentence waits for it. See `stopSettled`.
let stopping = false;

/// The last pass has come back since 解析を中止: say so, and say whether
/// there is anything left for 解析を再開 to pick up.
function stopSettled() {
  if (!stopping || running()) return;
  stopping = false;
  // A run started in the meantime has the line for what it is doing, and
  // this sentence would sit over it on the output screen.
  // Nor over a run turned back because 解析を中止 stopped a row it was
  // reading again (`out.notReadAgain`): said a moment before this, it is
  // the one sentence that says the run did not start, and written over it
  // nobody was told.
  const turnedBack = !!stickyAgain && stickyAgain.key === "out.notReadAgain" && sticky === stickyAgain.text;
  if (!exporting && !starting && !turnedBack) sayNote(queuedWork() ? "list.stopped" : "list.stoppedAll");
  paintButtons();
}

/// Whether any row is waiting for a pass.
const queuedWork = () =>
  clips.some(
    (c) =>
      c.state === "queued" ||
      c.pics === "queued" ||
      c.cmState === "queued" ||
      c.blankState === "queued" ||
      c.quietState === "queued"
  );

/// Raised by 解析を中止 and while an export is running. Not the same as an
/// empty queue: the work is still queued, it is just not being taken.
let paused = false;

/// Let the lanes go again -- except while a run is writing, which has them
/// stood aside until it ends. Asked for during one, it is remembered and the
/// run lets them go as it finishes, rather than the lanes starting to read
/// beside it.
function resumeLanes() {
  if (exporting || starting) {
    resumeAfterRun = true;
    return;
  }
  paused = false;
  // Going again before the stop had landed: nothing is stopping any more,
  // and the button left saying 中止しています… could not be pressed until
  // every pass started after it had finished.
  if (stopping) {
    stopping = false;
    paintButtons();
  }
}

/// Whether somebody asked for the lanes to go again while a run was writing.
let resumeAfterRun = false;

/// A run between the press and `exporting` being set: the lanes stopped, the
/// disc's names asked, the folder settled. A second press in those seconds
/// started a second run over the same list.
let starting = false;

/// The rows' re-reads a run waits for before it starts (`restamp`): what
/// 中止 pressed in those seconds stops.
let rereading = false;

/// The rows the editor was opened on since the run under way began: weighed
/// once more as their turn comes (`readAtTurn`).
const openedInRun = new Set();

/// The last thing worth saying that was not a lane saying it -- an error, or
/// what 中止 did. Shown when no lane has anything to report.
let sticky = "";
/// What the last drop said about what it could not take: a path that could
/// not be reached, or files of a kind the list does not open. Said once and
/// then left up, because the rows that did arrive start the lanes, and a lane
/// that cleared it the moment it began -- which is every drop that brought
/// anything else -- left nobody told why half of a folder was missing.
let dropSaid = "";
/// How `dropSaid` is made, for saying it again in another language.
let dropAgain = null;

/// The file the run under way is being written down in, or the last run's
/// once it is over -- which is what 実行ログを開く opens. "" before the first
/// run, and where the file could not be made. See `runlog.rs`.
let runLog = "";
/// Whether that file is still being written to.
let runLogging = false;

/// What `sticky` was made of, where it was one sentence of the catalogue:
/// the key, what was put into it, and the sentence it came to. Kept so that
/// a change of language says it again in the new one rather than leaving the
/// line in the old one until something else is said. Only while `sticky` is
/// still that sentence. See `relocalise`.
let stickyAgain = null;

function note(text) {
  sticky = text;
  stickyAgain = null;
  paintQueueNote();
  // What a run says goes into its log as well: the folder it branched to,
  // the disc it could not index, what the image came to. See `runLogLine`.
  if (text && runLog) runLogLine(text);
}

/// `note` of one sentence of the catalogue, which can be said again in
/// another language. See `stickyAgain`.
function sayNote(key, vars) {
  note(t(key, vars));
  stickyAgain = { key, vars, text: sticky };
}

/// `note` of an error as the backend put it, said in the language in force
/// where it is one of the engine's refusals (`engineSays`), and again after
/// a change of language.
function sayRaw(text) {
  note(engineSays(text));
  stickyAgain = { raw: text, text: sticky };
}

/// The note in the language now in force, where it is still the sentence it
/// was. What the last drop said is made again from what it was made of.
function relocaliseNote() {
  if (dropAgain) {
    const was = dropSaid;
    dropSaid = dropAgain();
    if (sticky === was) sticky = dropSaid;
  }
  if (stickyAgain && sticky === stickyAgain.text) {
    sticky = "raw" in stickyAgain ? engineSays(stickyAgain.raw) : t(stickyAgain.key, stickyAgain.vars);
    stickyAgain.text = sticky;
  }
}

/// One line, three lanes. Composed from what is running rather than written
/// by whichever pass spoke last, because all three want this line and none
/// may have it to itself.
///
/// And then the same sentence on the three screens that have no lanes to
/// share a line with. The lanes stay here: what they are doing is about the
/// list, and the list is this screen. What `sticky` holds is not -- a run is
/// started and watched on the output screen and says four or five things
/// while it goes, and a run that will not start sends somebody to the
/// settings screen to fix what stopped it. Both were being written onto a
/// line neither screen shows, and the batch tool, which is this same page
/// with the input screen never drawn, showed none of it at all. See `note`
/// and `sayHere`.
function paintQueueNote() {
  const bits = [];
  const ix = clips.find((c) => c.state === "indexing");
  const pic = clips.find((c) => c.pics === "running");
  const cm = clips.find((c) => c.cmState === "running");
  const blank = clips.find((c) => c.blankState === "running");
  const quiet = clips.find((c) => c.quietState === "running");
  if (ix) bits.push(t("queue.indexing", { clip: clipLabel(ix) }));
  if (pic) bits.push(t("queue.picturing", { clip: clipLabel(pic) }));
  if (cm) bits.push(t("queue.detecting", { clip: clipLabel(cm) }));
  if (blank) bits.push(t("queue.blank", { clip: clipLabel(blank) }));
  if (quiet) bits.push(t("queue.quiet", { clip: clipLabel(quiet) }));
  el("queue-note").textContent = bits.length ? bits.join(t("sep")) : sticky;
  el("out-note").textContent = sticky;
  el("row-out-note").hidden = !sticky;
  el("outset-note").textContent = sticky;
  el("batch-note").textContent = sticky;
  el("batch-note").title = sticky;
}

/// The next clip for a lane, or nothing. Each lane works down the list in
/// order and takes only its own kind of work.
///
/// A clip is owed its pictures the moment its walk is done, so the two index
/// lanes end up one clip apart: the walk runs ahead through the list, the
/// pictures follow it. That is both the fast order and the cheap one -- the
/// row is real as soon as the walk passes it, and the pictures read a
/// recording the walk has just pulled through the page cache.
///
/// The clip in the editor is passed over by both index lanes: the editor is
/// making those passes itself. The clip being cut is not passed over by the
/// detection lane -- it reads a different part of the file, and detecting the
/// commercials of the clip you are cutting while you cut it is the point of
/// Ctrl+D.
///
/// What the detection lane does pass over is a row the walk has not been
/// over. A detection reads the seek index, so it cannot start before there
/// is one -- but the walk is on its way down the list and will reach every
/// row, so the queued detection waits there rather than being refused. That
/// is what makes 全選択 → Ctrl+D on a list still being read mean "detect
/// them all, each as its own reading finishes". See `detectSelected`, and
/// the `pumpLane("cm")` at the end of a walk.
function nextFor(lane) {
  if (lane === "walk") return clips.find((c) => c.state === "queued" && c !== editing);
  if (lane === "pics") return clips.find((c) => c.pics === "queued" && c !== editing);
  if (lane === "cm") return clips.find((c) => c.cmState === "queued" && c.state === "ready");
  // The two flat detections wait for the walk as the commercial one does, and
  // for the same reason: all of them are reserved on a list that is still
  // being read, and a row the walk has not reached yet is a row they would be
  // reading at the same time as the walk.
  if (lane === "blank") return clips.find((c) => c.blankState === "queued" && c.state === "ready");
  return clips.find((c) => c.quietState === "queued" && c.state === "ready");
}

function pump() {
  pumpLane("walk");
  pumpLane("pics");
  pumpLane("cm");
  pumpLane("blank");
  pumpLane("quiet");
}

const RUN = { walk: runIndex, pics: runPictures, cm: runCm, blank: runBlank, quiet: runQuiet };

async function pumpLane(lane) {
  if (lanes[lane] || paused) return;
  lanes[lane] = true;
  try {
    for (;;) {
      if (paused) break;
      const next = nextFor(lane);
      if (!next) break;
      // Whatever the note last said, this lane is working now -- except what
      // the drop that gave it the work said it could not take. See `dropSaid`.
      if (sticky !== dropSaid) sticky = "";
      await RUN[lane](next);
    }
  } finally {
    lanes[lane] = false;
    paintButtons();
    paintQueueNote();
    stopSettled();
  }
}

/// The row's resting note: how its seek index was come by.
///
/// Written again after the picture pass as well as after the walk, because
/// what a pass leaves on the row while it runs is about the pass, and what
/// the row says when nothing is running should be about the clip.
const indexNote = (clip) =>
  clip.info.cached
    ? t("phase.indexReused")
    : t("phase.indexBuilt", { s: clip.info.seconds.toFixed(0) });

async function runIndex(clip) {
  clip.state = "indexing";
  clip.phase = t("phase.reading");
  clip.progress = 0;
  paintRow(clip);
  paintQueueNote();
  // Sent because this may turn out to be the pass that makes the pictures
  // too, in which case the poster is taken against what the cuts leave. See
  // `one_read` on the Rust side.
  //
  // Empty where nothing has been cut, which is nearly always: the ranges
  // would have to be worked out from the container's length and from a first
  // access point nothing has looked for yet, and the pass being asked is
  // about to know both exactly. Empty means "the whole of it, as you find
  // it", and the Rust side fills it in.
  const keeps = clip.edit && clip.edit.cuts.length ? rangesOf(clip) : [];
  const was = cutsSig(clip);
  // The length an earlier walk gave the row, where it had one: a row read
  // again here that was not read again through `walkAgain` -- a copy made,
  // or a row taken out and put back, while that re-read was under way,
  // which comes back to the lane on the old walk -- still runs its last cut
  // to that end on to the new one (`lastCutOn`). Left there, the grown tail
  // was written under a cut to the end.
  const had = clip.info && Number.isFinite(clip.info.duration) ? clip.info.duration : NaN;
  const hadStamp = clip.info && typeof clip.info.stamp === "string" ? clip.info.stamp : null;
  try {
    // And a disc title's play items, which come back as what the playlist
    // leaves out, put on the pictures the walk found (`unplayed`).
    clip.info = await invoke("index_clip", { path: clip.path, keeps, plays: clip.plays || [] });
    // A file's own chapter list, for a row that brought none off a disc: it
    // is held the way a disc's chapters are, so that the row counts them and
    // a cut of it nobody opened the editor on still writes them. See
    // `marksOf`, and `openPath` in `main.js` for the editor's side.
    if (!clip.chapters.length && Array.isArray(clip.info.chapters)) {
      clip.chapters = clip.info.chapters.filter((c) => Number.isFinite(c));
    }
    // And a disc title's playlist, which can be put on the recording's clock
    // now: what it leaves out becomes the row's first cuts.
    takePlays(clip);
    // And a part of a divided row nobody has opened, on the length found.
    partToEnd(clip);
    // And a row out of a project or a queued job whose last cut ran to the
    // end it had when saved (`cutEnd`): the end of a recording still being
    // written then, which the cut still runs to (`lastCutOn`).
    if (Number.isFinite(clip.cutFrom)) {
      const from = clip.cutFrom;
      clip.cutFrom = undefined;
      // Judged by the window's timeline where a visit has given one
      // (`seen`), as `cutFromBack` judged it when it held the end here.
      lastCutOn(clip, from, clip.info.duration, clip.seen);
    }
    if (Number.isFinite(had)) lastCutOn(clip, had, clip.info.duration, clip.seen);
    // And what a visit of the row puts back, and the end it holds.
    visitOn(clip, had, clip.info.duration);
    // A row read again because its file changed (grown, replaced in place):
    // a detection it already has is of the file as it was -- the commercials
    // and flat stretches of the old length only, or of another recording.
    // Still shown, but no longer the answer that greys the pass (as one a
    // share cut short is not; see `alreadyDetected`), so it can be asked
    // again of the file as it is now.
    const nowStamp = typeof clip.info.stamp === "string" ? clip.info.stamp : null;
    // Not again for a weight `recheckLength` has already found the file at
    // over this walk (`staleFrom`), the length the same: what was asked
    // since was asked of the file as it is now. Taken back here, a run's
    // read of a touched file (`restamp`) threw away the answers asked again
    // after the visit that found it moved.
    const staled = !!clip.staleFrom && clip.staleFrom.walk === hadStamp && clip.staleFrom.now === nowStamp;
    if (Number.isFinite(had) && ((hadStamp && nowStamp && hadStamp !== nowStamp && !staled) || Math.abs(clip.info.duration - had) > halfPictureOf(clip))) {
      staleAnswers(clip);
    }
    clip.state = "ready";
    // And one to the end of the editor's timeline, where this walk read the
    // recording longer than the window did; see `seenOn`.
    seenOn(clip);
    // And one to the end the visit holds for it (`heldOn`), where the window
    // is on it before its own walk: no report may come after this lands.
    heldOn(clip);
    clip.progress = 1;
    clip.phase = indexNote(clip);
    if (clip.info.pictures) {
      // A recording it would cost twice to read twice: the pictures came
      // back with the index, out of the one read, and the other lane has
      // nothing left to do for this row.
      takePictures(clip, clip.info.pictures, was);
    } else {
      // The ordinary case. The pictures are the other lane's work, and that
      // lane has usually run dry waiting for this -- the walk is a quarter of
      // what the pictures cost, so it gets ahead -- so it has to be started
      // again.
      clip.pics = "queued";
      pumpLane("pics");
    }
    // A detection asked for while this row was still unread. The lane looked
    // past it every time it came round, and this is the moment it can have
    // it -- so it is started again here, exactly as the pictures lane is.
    if (clip.cmState === "queued") pumpLane("cm");
    if (clip.blankState === "queued") pumpLane("blank");
    if (clip.quietState === "queued") pumpLane("quiet");
    // The sound's half of the cache, which a minimum typed in pictures could
    // not be asked for until now; see `restoreFlat`.
    if (prefs.get("quietRunUnit") === "frame" && clip.quietState === "none") {
      restoreFlat(clip, "quiet");
    }
  } catch (e) {
    if (String(e).includes("cancelled")) {
      // Put back, not failed: 中止 means "not now", and the pass left
      // nothing behind to be inconsistent about.
      clip.state = "queued";
      clip.phase = t("phase.stopped");
    } else {
      clip.state = "error";
      clip.error = String(e);
      // Not 読み込み中 for good beside エラー: the reading is over. As
      // `clip_gone` leaves a row it marks.
      clip.phase = "";
      dropBookings(clip);
    }
  }
  paintRow(clip);
  paintTotals();
  paintButtons();
  paintQueueNote();
  if (clip.selected) paintProps();
  // And the two screens that list the rows ready to be written, where one of
  // them is up: a row read while 出力 was on show stayed off its list --
  // the run wrote it all the same -- until something else drew the screen.
  if (screen === "outset") renderOutset();
  else followCross();
  if (screen === "out") renderOutScreen();
}

/// The weight the row's walk read its file at (`info.stamp`), or null.
const stampOf = (clip) => (clip.info && typeof clip.info.stamp === "string" ? clip.info.stamp : null);

/// A row's detections made before its file changed under it (`runIndex`):
/// kept on show, no longer taken as answered. See `alreadyDetected`.
function staleAnswers(clip) {
  if (clip.cmState === "done") clip.cmInserts = null;
  for (const which of ["blank", "quiet"]) {
    if (clip[`${which}State`] === "done") clip[`${which}Short`] = true;
  }
}

/// A detection reserved on a recording that cannot be read is not work
/// waiting to happen: the lanes take only rows that are ready, so the walk it
/// was waiting for is never coming, and a row left saying 解析後に CM 検出
/// would wait for it for good -- and keep 解析を再開 offering work there is
/// none of.
function dropBookings(clip) {
  for (const which of ["cm", "blank", "quiet"]) {
    if (clip[`${which}State`] !== "queued") continue;
    clip[`${which}State`] = "none";
    clip[`${which}Phase`] = "";
  }
}

/// What a clip's cuts are, for telling whether they moved while a pass that
/// depended on them was in flight.
///
/// The cuts and not the ranges they work out to. The ranges are the cuts
/// measured against the recording's length and first access point, and the
/// walk changes both of those -- so a range string taken before a walk and
/// one taken after it differ for a clip nobody has touched.
const cutsSig = (clip) => JSON.stringify(clip.edit ? clip.edit.cuts : []);

/// The reads `recheckLength` has under way, by row id: what a run waits for
/// before it takes the rows' lengths.
const rechecks = new Map();

/// A row the editor has just let go of, asked whether its recording is still
/// the one the walk read: a recording still being written when it was added
/// (追っかけ編集) has grown since, and one replaced in place is another file.
/// The row's length is the walk's (`keptRanges` takes `info.duration`), so a
/// run wrote such a row only up to the old length -- the tail, and any cut
/// made there in the editor, which had opened the file as it is now, lost.
///
/// Asked with the container's cheap look (`clip_outline`, one probe), against
/// the one the row was added with: the same file answers the same, so an
/// ordinary row costs one probe per visit and nothing else. Where it differs
/// the row is walked again, here and not through the lane, which may be
/// stopped -- a row put back to 解析待ち there was left out of the run.
function recheckLength(clip) {
  if (!invoke || !clip || clip.state !== "ready" || !clip.info || clip.walkOwed || clip === editing) return null;
  // Not a title read out of an image or a disc's playlist, which nobody
  // writes to while it is listed, and whose look is the dearer one.
  if (/\.iso[\\/]|@\d+-\d+$/i.test(clip.path)) return null;
  if (rechecks.has(clip.id)) return rechecks.get(clip.id);
  const job = (async () => {
    let now;
    try {
      now = await invoke("clip_outline", { path: clip.path });
    } catch {
      return;
    }
    const was = clip.outline;
    if (!now || !Number.isFinite(now.duration)) return;
    // No look to compare with: this one is the row's from now on. Still
    // weighed below, as the same look is: a walk again forgets the look
    // (`walkAgain`), and a recording replaced in place after that kept
    // its answers greyed as answered until the visit after this one.
    const first = !was || !Number.isFinite(was.duration);
    if (first) clip.outline = now;
    if (first || (Math.abs(now.duration - was.duration) < 1e-6 && now.frames === was.frames)) {
      // The same look over a file weighed otherwise now (`info.stamp`): a
      // recording replaced in place by another of the same length. Not read
      // again here -- the run reads every row whose weight moved
      // (`restamp`) -- but what was detected on the other recording is no
      // longer taken as answered (`staleAnswers`, as that read does): kept
      // so, the passes stayed greyed until the run over answers that were
      // not of this recording. One stat, not a read.
      const stamp = stampOf(clip);
      if (!stamp) return;
      // Against the weight it was last found at here (`staleFrom`), while
      // the walk's is still the one it read: compared with the walk's alone,
      // which only a read again renews, every later visit of a file that
      // has not moved since took back the answers asked again of it.
      const known = clip.staleFrom && clip.staleFrom.walk === stamp ? clip.staleFrom.now : stamp;
      let stamps = null;
      try {
        stamps = await invoke("clip_stamps", { paths: [clip.path] });
      } catch {
        return;
      }
      if (!Array.isArray(stamps) || typeof stamps[0] !== "string" || stamps[0] === known) return;
      if (!clips.includes(clip) || clip.state !== "ready" || clip === editing || stampOf(clip) !== stamp) return;
      // A container that states no length (a live .mkv, still being written)
      // looks the same however far it has grown: only the walk can say.
      if (!(now.duration > 0)) {
        await walkAgain(clip);
        return;
      }
      clip.staleFrom = { walk: stamp, now: stamps[0] };
      staleAnswers(clip);
      paintRow(clip);
      paintButtons();
      if (clip.selected) paintProps();
      return;
    }
    clip.outline = now;
    if (!clips.includes(clip) || clip.state !== "ready" || clip === editing) return;
    // And the file weighed, where the walk kept its stamp: a look that
    // differs over a file that did not change is the look's own -- a cat
    // only the walk found, which the next look reads on the joined clock --
    // and the row is not read whole again for it. Unweighable: read again.
    if (clip.info && typeof clip.info.stamp === "string") {
      let stamps = null;
      try {
        stamps = await invoke("clip_stamps", { paths: [clip.path] });
      } catch {
        stamps = null;
      }
      if (Array.isArray(stamps) && stamps[0] === clip.info.stamp) return;
      if (!clips.includes(clip) || clip.state !== "ready" || clip === editing) return;
    }
    await walkAgain(clip);
  })().finally(() => rechecks.delete(clip.id));
  rechecks.set(clip.id, job);
  return job;
}

/// A part of a divided row nobody has opened since (`divideRows`, `fresh`),
/// just walked: what it cuts away after itself -- the one of its own cuts
/// (`partCuts`) that does not start at 0 -- is everything after the part,
/// and runs to the length the walk found. Cut to the length the row had when
/// it was divided, a recording still being written then and read again since
/// (grown, `walkAgain`; or out of a project or a queued job opened later)
/// kept the new tail in every part but the last, as well as in the last one.
/// A cut made by hand is not one of these, and nor is a stretch a disc's
/// playlist leaves out (`unplayed`), which `takePlays` keeps among them too:
/// one inside the recording -- a recorder's title with a break in it -- does
/// not start at 0 either, and run on to the end it took everything after
/// that break out of a title nobody had opened.
function partToEnd(clip) {
  const e = clip.edit;
  const now = clip.info ? clip.info.duration : NaN;
  if (!e || !e.fresh || !Array.isArray(e.partCuts) || !Array.isArray(e.cuts) || !Number.isFinite(now)) return;
  // As they stand and as `partCuts` holds them (merged where two touch).
  const raw = Array.isArray(e.unplayed) ? e.unplayed.filter((u) => u && Number.isFinite(u.a) && Number.isFinite(u.b)) : [];
  const played = raw.concat(normalise(raw));
  const theirs = (r) => played.some((u) => u && Math.abs(u.a - r.a) < 1e-6 && Math.abs(u.b - r.b) < 1e-6);
  const short = (r) => r.a > 1e-9 && r.b < now - 1e-6 && !theirs(r);
  const ends = e.partCuts.filter(short).map((r) => r.b);
  if (!ends.length) return;
  e.partCuts = e.partCuts.map((r) => (short(r) ? { ...r, b: now } : r));
  e.cuts = e.cuts.map((r) => (ends.some((b) => Math.abs(r.b - b) < 1e-6) && r.b < now ? { ...r, b: now } : r));
}

/// A row walked again because its recording changed under it (`recheckLength`,
/// `restamp`): its last cut, where it ran to the end the row had, runs on to
/// the new end (`lastCutOn`). A part of a divided row nobody has opened since
/// is put right by the walk itself (`partToEnd`).
///
/// False where the re-read was stopped and the row kept its old walk (see
/// below), which a run about to write it must not take as read; true
/// otherwise.
async function walkAgain(clip) {
  const facts = factsOf(clip);
  const was = facts ? facts.duration : NaN;
  await runIndex(clip);
  // The container's look the row was added with is of the file as it was:
  // compared with the next visit's (`recheckLength`), the row was read whole
  // once more for a change this walk has already taken. Forgotten, the next
  // look is the row's from then on.
  if (clip.state === "ready") clip.outline = null;
  // A re-read stopped (中止, after a visit or in the moments before a run)
  // put the row back to 解析待ち, and a run, which takes only rows that are
  // ready, then left it out. It still has the walk it had: written to that
  // length, as it was before it was weighed, and weighed again by the next
  // run (its stamp is still the old one).
  if (clips.includes(clip) && clip.state === "queued" && clip.info) {
    clip.state = "ready";
    clip.progress = 1;
    clip.phase = indexNote(clip);
    paintRow(clip);
    paintButtons();
    paintQueueNote();
    return false;
  }
  const e = clip.edit;
  const now = clip.info ? clip.info.duration : NaN;
  if (!e || !Array.isArray(e.cuts)) return true;
  if (!Number.isFinite(was) || !Number.isFinite(now) || now <= was + 1e-6) return true;
  if (!lastCutOn(clip, was, now, clip.seen)) return true;
  paintRow(clip);
  paintTotals();
  return true;
}

/// What a visit holds of a row read again longer (`now`, `was` before it):
/// the edit it puts back, and the end it runs the last cut on from. Done by
/// the read itself (`runIndex`), whichever way it was asked for: a row taken
/// out and put back in its re-read (`walkAgain`) is read by the lane, and
/// キャンセル then put back a cut to the old end that nothing ran on.
function visitOn(clip, was, now) {
  if (!Number.isFinite(was) || !Number.isFinite(now) || now <= was + 1e-6) return;
  // A row the window is on (a run started with it up, `restamp`) or has
  // left: what キャンセル puts back is on the old length too, and its cut to
  // that end runs on with the row's. Left, キャンセル put back a cut to the
  // old end over a row read to the new one, and the tail was written.
  const visit = clip === editing ? null : leftVisits.get(clip.id);
  const back = clip === editing ? before : visit ? visit.before : null;
  // Judged by the end of the timeline it was made on, as the row is once it
  // is put back (`seenBefore`, `putBack`).
  const backSeen = clip === editing ? seenBefore : visit ? visit.seenBefore : undefined;
  if (back && Array.isArray(back.cuts)) lastCutOn({ edit: back, info: clip.info }, was, now, backSeen);
  // And the visit's own end to run on from (`cutBefore`, a left visit's
  // `cutFrom`), where it has none: the window, before its own walk, still
  // has the row's last cut at `was` (its `ranTo`), and its next report puts
  // it back there over the one this read ran on -- with no end of a walk
  // (`seen`) to run it on again from. Left so, the visit's end found the
  // cut at neither end, the run (the file weighed as read) wrote the grown
  // tail under a cut to the end, and a project saved then lost it for good.
  // Run on, as one out of a project is, when the visit ends (`cutFromBack`),
  // and written as `cutEnd` meanwhile (`savedCutEnd`).
  if (clip === editing) {
    if (!Number.isFinite(cutBefore)) cutBefore = was;
  } else if (visit && !Number.isFinite(visit.cutFrom)) visit.cutFrom = was;
}

/// A row's last cut, where it reaches `was` (the end the row had when it was
/// cut) or `seen` (the end of the editor's timeline it was cut on, read later
/// and longer), run on to `now`: a cut to the end of a recording still being
/// written takes what was written after it too, as 0.9.7 wrote it (the
/// maintainer's choice), and so does a part's cut of everything after it,
/// whether the editor has had its say on the part or not. The last cut only,
/// and only where it ends at one of those two ends (within half a picture):
/// one ending anywhere else is a cut inside the recording -- also one the
/// editor, open on the grown recording, saw end past the row's old length
/// and short of its own end, which run on lost every picture after it that
/// the editor showed kept. Whether anything moved.
function lastCutOn(clip, was, now, seen) {
  const e = clip ? clip.edit : null;
  if (!e || !Array.isArray(e.cuts) || !e.cuts.length || !Number.isFinite(was) || !Number.isFinite(now)) return false;
  if (now <= was + 1e-6) return false;
  const last = e.cuts.reduce((m, r) => Math.max(m, r.b), -Infinity);
  const half = halfPictureOf(clip);
  const at = (end) => Number.isFinite(end) && Math.abs(last - end) <= half;
  // A visit that saw the recording longer than `was` ran every cut to that
  // end on to its own as it opened (`ranTo`): a last cut still ending at
  // `was` after it is one made there -- a band of a detection of the old
  // length, ending at it, deleted -- and run on it took the grown part the
  // editor showed kept.
  const sawMore = Number.isFinite(seen) && seen > was + half;
  if (!(last < now) || !((at(was) && !sawMore) || at(seen))) return false;
  e.cuts = e.cuts.map((r) => (r.b >= last - 1e-9 ? { ...r, b: now } : r));
  // The row on screen: a window opened on it again (a failed or stalled
  // open pressed again) is sent this edit with `ranTo`, and runs the last
  // cut on from there as its walk lands. Left at the visit's first end, the
  // cut now at `now` ran on by neither `ranTo` nor the outline's end, and
  // the grown tail was written under it. And a row the window has left
  // (`leftVisits`): `editor-back` makes it the row on screen again without a
  // fresh press, and the window's open of it pressed again (a stalled walk)
  // is sent the same `ranTo`.
  if (clip === editing || (clip && Number.isFinite(clip.id) && leftVisits.has(clip.id))) clip.ranTo = now;
  return true;
}

/// Half a picture of the row's recording, in seconds: how near a cut's end
/// is to an end to be cut to it (`lastCutOn`, `cutEndOf`).
function halfPictureOf(clip) {
  const fps = clip && clip.info && clip.info.fps > 0 ? clip.info.fps : 30;
  return 0.5 / fps;
}

/// A visit of a row out of a project or a queued job the list had not read
/// yet (`cutBefore`), over: where the row's last cut still ends at the end
/// it was saved with (`from`) -- the visit put back by キャンセル, or OK'd
/// before the window's walk had run it on (`ranTo` in main.js) -- it runs on
/// as it would have had the row not been opened: now, against the list's
/// walk where that has landed, else when it does (`cutFrom`, `runIndex`).
/// Opening the row had taken it off, and the tail written after the save
/// went into the output under a cut the window had shown running to the end.
/// A last cut ending anywhere else is the visit's own.
///
/// And a last cut the visit left at the end of the window's timeline
/// (`seen`): a cut to the end as much as one to the end the row was saved
/// with. On a row the list has read, it runs on where the list read the
/// recording longer (`seenOn`); on one it has not, it is held as `cutFrom`
/// for the walk, as a project's is -- which is what a project saved now
/// would write (`cutEndOf`). Left to `seen`, the list's later walk of a
/// recording grown since wrote the tail under it, and so did one after a
/// キャンセル that put back a cut to an earlier visit's end. `gone`: a row
/// taken out of the list with the window on it, which 削除を元に戻す can
/// put back.
function cutFromBack(clip, from, gone = false) {
  if (!clip || clip === editing || (!gone && !clips.includes(clip))) return;
  const e = clip.edit;
  if (!e || !Array.isArray(e.cuts) || !e.cuts.length) return;
  const last = e.cuts.reduce((m, r) => Math.max(m, r.b), -Infinity);
  const at = (end) => Number.isFinite(end) && end > 0 && Math.abs(last - end) <= halfPictureOf(clip);
  if (clip.state === "ready" && clip.info) {
    if ((at(from) && lastCutOn(clip, from, clip.info.duration, clip.seen)) || seenOn(clip)) {
      paintRow(clip);
      paintTotals();
    }
    return;
  }
  // Not a cut to `from` where the window saw the recording longer (`seen`):
  // its walk ran a cut to that end on as it landed (`ranTo`), so one still
  // ending there is a cut made there, which the ready branch above keeps
  // (`sawMore` in `lastCutOn`). Held as `cutFrom`, the list's walk ran it on
  // to the end, over the grown part the window showed kept (and a project
  // saved meanwhile wrote it as `cutEnd`).
  const disc = /\.iso[\\/]|@\d+-\d+$/i.test(clip.path);
  const sawMore = Number.isFinite(clip.seen) && Number.isFinite(from) && clip.seen > from + halfPictureOf(clip) && !disc;
  if (at(from) && !sawMore) clip.cutFrom = from;
  else if (at(clip.seen) && !disc) clip.cutFrom = clip.seen;
}

/// A row the list has read longer than the editor's timeline ended
/// (`seen`) -- its walk landed after the recording grew on, during the
/// visit or after it, or a run read the row the window is on again
/// (`restamp`) -- whose last cut ends at the window's end: a cut to the end,
/// which runs on to the list's (`lastCutOn`). Not by a hair: the list and
/// the window read one recording to the same length. Not a title read out
/// of an image or a disc's playlist, which nobody writes to (and whose two
/// readings can stand a field apart). Whether it moved.
function seenOn(clip) {
  const i = clip.info;
  if (clip.state !== "ready" || !i || !Number.isFinite(clip.seen) || clip.seen <= 0) return false;
  if (/\.iso[\\/]|@\d+-\d+$/i.test(clip.path)) return false;
  if (!(i.duration > clip.seen + halfPictureOf(clip))) return false;
  return lastCutOn(clip, clip.seen, i.duration);
}

/// A row a visit holds an end to run its last cut on from (`cutBefore` for
/// the row on screen, a left visit's `cutFrom`: a project's `cutEnd` taken
/// at the open, or the list's old length where its read again landed during
/// the visit, `walkAgain`), whose last cut still ends there: the window,
/// before its own walk, reports it there, and only the visit's end
/// (`cutFromBack`) and a save (`savedCutEnd`) ran it on. A run during the
/// visit, and a report sent while the next row's open hangs (`shown`, no
/// visit end, and nothing for a save either), wrote the grown tail under a
/// cut to the end. Run on to the list's length now, as the visit's end
/// would; a cut made there in a window that saw more is kept (`sawMore`).
/// Whether it moved.
function heldOn(clip) {
  if (!clip || clip.state !== "ready" || !clip.info) return false;
  const held = clip === editing ? cutBefore : leftVisits.has(clip.id) ? leftVisits.get(clip.id).cutFrom : undefined;
  if (!Number.isFinite(held)) return false;
  return lastCutOn(clip, held, clip.info.duration, clip.seen);
}

/// The length a row's last cut is written down as running to the end of
/// (`cutEnd` in a project): the one it came back with and has not been
/// walked against yet, else the walk's -- or the editor's, longer and not
/// walked by the list yet (`seen`) -- where the last cut ends there, else
/// nothing: a row written as before.
function cutEndOf(c) {
  const from = Number.isFinite(c.cutFrom) ? c.cutFrom : undefined;
  if (!c.edit || !Array.isArray(c.edit.cuts) || !c.edit.cuts.length) return from;
  // The list's length, where it has read the row. Not read yet -- a row out
  // of a project opened in the editor before the list's walk -- the
  // editor's alone answers: left out, a project saved then lost the cut's
  // run to the end the window had shown it running to.
  const len = c.info ? c.info.duration : NaN;
  const last = c.edit.cuts.reduce((m, r) => Math.max(m, Number(r.b) || 0), 0);
  const half = halfPictureOf(c);
  const disc = /\.iso[\\/]|@\d+-\d+$/i.test(c.path);
  // The end it came back with, not where a window that saw the recording
  // longer (`seen`) has answered since: its walk ran the cut on to its own
  // end, on a row whose `cutFrom` was handed back before that report came
  // (taken out of the list, or its window's next open given up). Written as
  // the old end still, the project opened again found the cut nowhere near
  // it and did not run it on, and the tail written since went into the
  // output.
  const passed = from !== undefined && Number.isFinite(c.seen) && c.seen > from + half && !disc;
  if (from !== undefined && !passed) return from;
  // Not where the window saw the recording longer (`seen`): it ran a cut to
  // the list's end on to its own as it opened, so one still ending there is
  // a cut made there, which `lastCutOn` keeps (`sawMore`). Written as
  // `cutEnd`, a project saved during or just after that visit ran it on to
  // the end when opened again, over the grown part the window showed kept.
  // Not a title read out of an image or a disc's playlist, whose two
  // readings can stand a field apart (`seenOn`) and which nobody writes to.
  const sawMore = Number.isFinite(len) && Number.isFinite(c.seen) && c.seen > len + half && !disc;
  if (Number.isFinite(len) && len > 0 && Math.abs(last - len) <= half && !sawMore) return len;
  if (Number.isFinite(c.seen) && c.seen > 0 && !(c.seen <= len) && Math.abs(last - c.seen) <= half) return c.seen;
  return undefined;
}

/// `cutEndOf` as a project, a queued job or the recovery copy writes it: for
/// the row the editor is on, the end it was saved with (`cutBefore`) where
/// its last cut still ends there -- the window has not run it on yet (its
/// walk has not landed), and opening the row took `cutFrom` off it. Written
/// in that moment, the file kept the cut at the old end and nothing to run
/// it on from, and the next session wrote the tail.
function savedCutEnd(c) {
  if (c === editing && Number.isFinite(cutBefore) && c.edit && Array.isArray(c.edit.cuts) && c.edit.cuts.length) {
    const last = c.edit.cuts.reduce((m, r) => Math.max(m, Number(r.b) || 0), 0);
    const half = halfPictureOf(c);
    // Judged as the visit's end judges it (`cutFromBack` -> `lastCutOn`): a
    // window that saw the recording longer (`seen`) ran a cut to that end
    // on as it opened, so one still ending there is a cut made there. Kept
    // as `cutEnd`, the project opened again ran it on to the end -- a cut
    // the window had shown with everything after it kept took the grown part
    // (`cutBefore` set by a list's read again, `walkAgain`).
    const sawMore = Number.isFinite(c.seen) && c.seen > cutBefore + half && !/\.iso[\\/]|@\d+-\d+$/i.test(c.path);
    if (Math.abs(last - cutBefore) <= half && !sawMore) return cutBefore;
  }
  return cutEndOf(c);
}

/// The rows of `rows` whose file has moved since the walk read it (its size
/// or time against `info.stamp`), walked again, here and not through the
/// lane; see `recheckLength`. One stat a row, asked together.
///
/// The row the editor is on too: its visit has not ended, so nothing else
/// reads it again before the run, and a recording still being written that
/// the window shows whole was written up to the length the list had read.
///
/// The rows whose re-read was stopped before it landed (`walkAgain`): still
/// on the walk of the file as it was, which the run must not write them by.
/// The re-read shares the walk lane's stop, and taking out another row that
/// was being read, 分割を元に戻す, or 解析を中止 in those seconds stopped it
/// too: the run then wrote a grown recording to its old length, the tail and
/// the edits made there lost, with nothing said.
///
/// `settled` is the run's (see below), so that a second call -- for the rows
/// in `passed` -- weighs nothing the first one settled; `passed` collects the
/// rows passed by because they owed the editor its walk (`walkOwedRow`),
/// which the run weighs once that walk has landed (`startExport`).
async function restamp(rows, settled = new Set(), passed = null) {
  const stopped = [];
  // The rows settled here: weighed and found as walked, read again, or
  // found walked again since they were weighed. A row the list took ready
  // while this went on -- a copy made of a grown row (`copyRow` keeps its
  // walk and stamp), one put back by 削除を元に戻す or 分割を元に戻す, one
  // taken out while its turn came and put back after -- is weighed in a
  // round of its own: the run takes `ready()` the moment this returns, and
  // it wrote such a row to the length it had, its tail lost with nothing said.
  // Each row is settled once, so a recording still being written is not read
  // again and again.
  let round = rows;
  while (round.length && invoke && !abort) {
    for (const c of round) settled.add(c);
    if (passed) passed.push(...round.filter((c) => c.walkOwed));
    const due = round.filter(weighable);
    if (due.length) await restampRound(due, stopped, settled);
    round = ready().filter((c) => !settled.has(c));
  }
  return stopped;
}

/// `wait`, or nothing the moment 中止 is pressed. For what a run waits for
/// that 中止 may not reach: a share gone without failing answers no look and
/// no stat, the walk's stop is only seen between two reads, and the run
/// stood there under 中止します until the program was quit. What was waited
/// for goes on by itself, and the next run waits for it in turn. `grace` is
/// how long an answer has all the same, in milliseconds: for what follows a
/// file already written, which 中止 does not take back.
async function orStopped(wait, grace = 0) {
  let tick;
  const since = Date.now();
  const stop = new Promise((r) => {
    tick = setInterval(() => abort && Date.now() - since >= grace && r(), 50);
  });
  try {
    return await Promise.race([wait, stop]);
  } finally {
    clearInterval(tick);
  }
}

/// `work`, with what `text` answers on the state line once it is a second
/// long. The line is put back as it was, unless something else -- 中止します
/// -- is on it by then.
async function saidWhile(text, work) {
  const line = el("out-state");
  const was = line.textContent;
  let said = was;
  const say = (next) => {
    if (next !== said && line.textContent === said) line.textContent = said = next;
  };
  const since = Date.now();
  const tick = setInterval(() => !abort && Date.now() - since >= 1000 && say(text()), 200);
  try {
    return await work();
  } finally {
    clearInterval(tick);
    say(was);
  }
}

/// The row being read again (`rechecks`), as the state line says it; before
/// there is one, that the files are being looked at -- on a share that has
/// gone, the line went on about the row written before for as long as it hung.
function rereadSaid() {
  const clip = clips.find((c) => rechecks.has(c.id));
  return clip ? t("queue.indexing", { clip: clipLabel(clip) }) : t("out.weighing");
}

/// A question a run puts to the recordings' files, ended by 中止 and said on
/// the state line where the answer is long in coming.
const askedSaid = (wait) => saidWhile(() => t("out.weighing"), () => orStopped(wait));

/// Whether the run has something to settle before it writes `clip`: a ✂
/// waiting on the stage, cuts still on the outline's clock (a row on screen
/// since before the run as well as one opened in it), a visit begun since the
/// run began, or the look after one.
const owesTurn = (clip) =>
  clip.id === cutPendingId || clip.walkOwed || openedInRun.has(clip) || rechecks.has(clip.id);

/// That, settled: round again for a ✂ made or a visit ended in the waits. Why
/// the row cannot be written (`readAtTurn`), or null.
async function settledAtTurn(clip) {
  let why = null;
  while (!abort && !why && owesTurn(clip)) {
    if (clip.id === cutPendingId) await cutLandedSaid(() => abort || clip.id !== cutPendingId);
    else {
      openedInRun.delete(clip);
      why = await readAtTurn(clip);
    }
  }
  return why;
}

/// A row as it is to be written: what it owes settled, and where its cuts end
/// asked (`cutsOverHoles`), round again for what came up in either. Why it
/// cannot be written, or null.
async function rowSettled(clip) {
  let why;
  do {
    why = await settledAtTurn(clip);
    if (!abort && !why) await cutsOverHoles(clip);
  } while (!abort && !why && owesTurn(clip));
  return why;
}

/// The same of every row of a join: the first can be opened again while the
/// last is waited for, or asked, or cut in a window up since before the run,
/// which owes nothing for it (`owesTurn`): its ends were not asked again.
/// `{ clip, why }` of one that cannot be written, or null.
async function joinSettled(list) {
  const cutsNow = () => JSON.stringify(list.map(cutsSig));
  let asked;
  do {
    asked = cutsNow();
    for (const clip of list) {
      if (abort) return null;
      const why = await rowSettled(clip);
      if (why) return { clip, why };
    }
  } while (!abort && (list.some(owesTurn) || cutsNow() !== asked));
  return null;
}

/// Whether `restamp` can tell that a row's file has moved.
const weighable = (c) =>
  c.info && typeof c.info.stamp === "string" && !c.walkOwed && !/\.iso[\\/]|@\d+-\d+$/i.test(c.path);

/// A row whose turn in the run has come and which was opened in the editor
/// since the run began, or left by it a moment ago: what the run does with
/// every row as it starts, done again for this one. The window shows the file
/// as it is now; with the window still up, or the look after the visit still
/// out, a recording that had grown since was written to the length read
/// before the run, and said 完了. Any other row passes with nothing asked.
///
/// Why the row cannot be written, or null. 中止 stops it as it does at the
/// start (`rereading`); the caller asks `abort` after.
async function readAtTurn(clip) {
  const stopped = [];
  rereading = true;
  try {
    await saidWhile(
      () => (clip.walkOwed ? t("out.readOwed", { name: clipLabel(clip) }) : rereadSaid()),
      async () => {
        // Cut by hand while the window walks the file: on the outline's clock
        // until that walk lands (`walkOwedRow`). A window that has gone owes
        // nothing -- asked twice, as its last word may still be on its way.
        for (let i = 1, gone = 0; clip.walkOwed && !abort; i++) {
          await new Promise((r) => setTimeout(r, 50));
          if (i % 20) continue;
          gone = (await invoke("editor_up").catch(() => true)) ? 0 : gone + 1;
          if (gone > 1) clip.walkOwed = false;
        }
        if (!abort && rechecks.has(clip.id)) await orStopped(rechecks.get(clip.id));
        if (!abort && clip.state === "ready" && weighable(clip)) await restampRound([clip], stopped, new Set());
      }
    );
  } finally {
    rereading = false;
  }
  if (abort) return null;
  if (clip.state === "error") return clip.error || t("badge.error");
  // Stopped by something else, or put back to be read by a lane that stands
  // aside for the run.
  return stopped.length || clip.state !== "ready" ? t("out.rowNotReadAgain") : null;
}

/// One round of `restamp`: `due` weighed together, and each row moved read
/// again. A row not settled after all (out of the list, or not ready, when
/// its turn came) is taken off `settled`, to be weighed again if the list
/// holds it ready once this round is over.
async function restampRound(due, stopped, settled) {
  let now;
  try {
    now = await orStopped(invoke("clip_stamps", { paths: due.map((c) => c.path) }));
  } catch (e) {
    jlog(`clip_stamps: ${e}`);
    return;
  }
  const weighed = new Map();
  const moved = due.filter((c, k) => {
    if (!Array.isArray(now) || typeof now[k] !== "string" || now[k] === c.info.stamp) return false;
    weighed.set(c, now[k]);
    return true;
  });
  for (const c of moved) {
    // 中止 pressed while an earlier row was read again: that read stopped,
    // and the run turns back (`startExport`). The rows after it are not
    // read again for a run that is not coming -- each one was minutes on a
    // share, with the button greyed over 中止しています.
    if (abort) break;
    if (!clips.includes(c)) {
      settled.delete(c);
      continue;
    }
    // A re-read after a visit (`recheckLength`) begun since the run waited
    // for those: it answers nothing, and one that was stopped -- or that
    // found the container's look unchanged and read nothing -- left the row
    // on the walk with the stamp weighed as moved. Waited for, then read
    // here as any other row whose walk has not landed since it was weighed.
    // Nor one whose walk has landed on the file exactly as it was weighed --
    // a visit ended while an earlier row was read here.
    const stamp = c.info.stamp;
    if (rechecks.has(c.id)) await orStopped(rechecks.get(c.id));
    if (abort) break;
    if (!clips.includes(c) || c.state !== "ready" || !c.info) {
      settled.delete(c);
      continue;
    }
    if (c.info.stamp !== stamp || c.info.stamp === weighed.get(c)) continue;
    const job = walkAgain(c).finally(() => rechecks.delete(c.id));
    rechecks.set(c.id, job);
    if ((await orStopped(job)) === false && clips.includes(c)) stopped.push(c);
  }
}

/// Put a finished picture pass on the row, whichever pass produced it: the
/// pictures lane, or the walk itself where the recording was read only once.
///
/// `was` is what the cuts were when the pictures were asked for. They can
/// have moved on since -- the editor is open on this clip and somebody is
/// working in it -- and then this picture is of a clip that no longer exists.
/// Same test [`refreshPoster`] makes, for the same reason.
function takePictures(clip, got, was) {
  clip.pics = "done";
  clip.progress = 1;
  clip.scenes = got.scenes;
  clip.phase = indexNote(clip);
  if (got.poster && cutsSig(clip) === was) {
    clip.poster = got.poster;
    // The ranges as they are *now*, which is what `refreshPoster` compares
    // against -- and which the walk has just made exact.
    clip.posterSig = JSON.stringify(rangesOf(clip));
    clip.posterAt = Number.isFinite(got.poster_at) ? { t: got.poster_at, sig: clip.posterSig } : null;
  }
}

/// Decode the clip's key pictures: its own picture, and its scenes.
///
/// Nothing the row *says* waits on this -- the walk in front of it settled
/// all of that -- so it is the last thing the lane does and the first thing
/// it gives up when 中止 is pressed. What it buys is the row's picture taken
/// against the cuts rather than the cheap one from `glance`, the scene count,
/// and a scrub track the editor would otherwise build when it opened.
///
/// The ranges are sent because the picture is taken from what survives: a
/// clip out of a project file arrives already cut, and a tenth of the way
/// into a broadcast recording is as often as not inside a commercial break.
/// So the answer is a poster that is already cut-aware, and `posterSig` is
/// set to what it was taken for -- exactly as [`refreshPoster`] would.
///
/// Not run at all for a recording the walk already made the pictures of; see
/// `one_read` on the Rust side.
async function runPictures(clip) {
  clip.pics = "running";
  clip.phase = t("phase.pictures");
  clip.progress = 0;
  paintRow(clip);
  paintQueueNote();
  const keeps = rangesOf(clip);
  const was = cutsSig(clip);
  // The walk these pictures are of: a row walked again while they were made
  // (its recording grew or was replaced, `walkAgain`) has its own pictures
  // pass booked by that walk, and these are of the file as it was.
  const walk = clip.info;
  try {
    const got = await invoke("clip_pictures", { path: clip.path, keeps });
    if (clip.info === walk) takePictures(clip, got, was);
  } catch (e) {
    // Nor its failure: the file it failed on may be the one replaced since,
    // and "no pictures" put over the pass the new walk booked left the row
    // without them for good.
    if (clip.info !== walk) {
      jlog(`clip_pictures (of an earlier walk): ${e}`);
    } else if (String(e).includes("cancelled")) {
      clip.pics = "queued";
      clip.phase = t("phase.stopped");
    } else {
      // Not the row's state: the recording has been read and can be cut, and
      // a row that could not be decorated is not a row that failed. Said in
      // the line under the name and nowhere louder.
      clip.pics = "error";
      clip.phase = t("phase.noPictures");
      jlog(`clip_pictures: ${e}`);
    }
  }
  paintRow(clip);
  paintButtons();
  paintQueueNote();
  if (clip.selected) paintProps();
}

/// What has already been found about this recording's pictures and its sound,
/// out of the cache both windows write.
///
/// The badge answers "does this row still owe me an answer", so it has to
/// know about answers this window did not make: one from a session last night,
/// and one from the cut editor, which runs the same two passes on its own
/// buttons and writes the same files. So this is asked on the way in, as
/// `restoreCm` is, and again when the editor hands a row back.
///
/// Costs a stat and a page or two, and says nothing in the ordinary case
/// where nothing has been detected. A half that was found with a longer
/// minimum than the one in force now does not answer and is not counted --
/// the row would be claiming an answer to a question nobody asked. See
/// `flat_answers` on the Rust side.
///
/// `only` is "blank" or "quiet" to take one half and leave the other alone.
async function restoreFlat(clip, only = null) {
  if (!invoke) return;
  const ask = flatAsk();
  // Before the walk there is no frame rate to convert with, and 30 is what
  // the rest of this window falls back to. It only matters where somebody has
  // typed the silence minimum in pictures, which is not the default -- and
  // there the sound's half is not taken until the walk has the rate: asked
  // at 30 of a 59.94 recording it is an answer to twice the minimum, and a
  // row holding it greys the pass that would answer the real question, here
  // and in the editor alike. The walk asks again (`runIndex`).
  const guessed = !(clip.info && clip.info.fps > 0);
  const fps = guessed ? 30 : clip.info.fps;
  let got;
  try {
    got = await invoke("flat_cached", {
      path: clip.path,
      minSeconds: ask.minSeconds,
      minPictures: ask.minPictures,
      black: ask.black,
      white: ask.white,
      levels: ask.levels,
      thresholdDb: ask.thresholdDb,
      quietSeconds: ask.quietInPictures ? ask.quietRun / fps : ask.quietRun,
    });
  } catch {
    // Unreachable recordings are the index pass's news to break.
    return;
  }
  // 環境設定 moved while the cache was being read. `forgetFlat` passed this
  // row over -- it had no answer yet to forget -- so this one, to the old
  // question, would have stood as the answer to the new one.
  if (JSON.stringify(flatAsk()) !== JSON.stringify(ask)) return restoreFlat(clip, only);
  if (!got) return;
  let said = false;
  for (const [which, runs] of [
    ["blank", got.blank],
    ["quiet", got.quiet],
  ]) {
    if (only && which !== only) continue;
    if (which === "quiet" && ask.quietInPictures && guessed) continue;
    // A pass asked for or running in this window is the newer answer, and a
    // booked one must not be un-booked by what the cache used to hold.
    if (!runs || clip[`${which}State`] === "queued" || clip[`${which}State`] === "running") {
      continue;
    }
    clip[`${which}Found`] = runs.length;
    clip[`${which}State`] = "done";
    clip[`${which}Source`] = "cache";
    clip[`${which}Short`] = false;
    // Said as a detection that has already happened rather than as one that
    // just did, as a restored commercial detection is.
    clip[`${which}Phase`] = t("flat.previous", {
      note: t(`${which}.rowNote`, { n: runs.length }),
    });
    said = true;
  }
  if (!said) return;
  paintRow(clip);
  paintButtons();
  if (clip.selected) paintProps();
}

/// Put back what an earlier session detected in this recording, if it did.
///
/// A detection is minutes of reading the file and it is the same answer every
/// time, so the backend writes it down; this is the list picking it up again.
/// What comes back is the whole finding and not merely a mark that one was
/// made -- the blocks go to the editor on the next visit exactly as a fresh
/// detection's would, because they *are* that detection.
///
/// Nothing is said when there is nothing to say: the usual answer for a
/// recording added for the first time is `null`, and a row that has never
/// been detected should look like one.
///
/// `pending` is for rows that came out of a project file, which knows
/// something the cache cannot: whether those blocks have already been shown
/// to the timeline. The cache can only say that a detection was once run.
async function restoreCm(clip, pending = null) {
  if (!invoke) return false;
  let res;
  try {
    res = await invoke("cm_cached", { path: clip.path });
  } catch {
    // A recording that cannot be reached is the index pass's news to break,
    // and it is about to. Nothing here is worth a second line about it.
    return false;
  }
  // Detected while the answer was being fetched, which is a slow share and a
  // quick Ctrl+D. The pass that has just run is the newer answer.
  if (!res || clip.cmState !== "none") return false;
  clip.cm = res;
  clip.cmState = "done";
  clip.cmInserts = !!res.inserts;
  // Said as a detection that has already happened rather than as one that
  // just did: the difference matters to someone looking at a list they left
  // open overnight and wondering what it has been doing.
  clip.cmPhase = t("cm.previous", { note: cmNote(res) });
  clip.cmSource = "cache";
  clip.cmPending = pending === null ? res.blocks.length > 0 : pending;
  paintRow(clip);
  paintButtons();
  if (clip.selected) paintProps();
  return true;
}

async function runCm(clip) {
  clip.cmState = "running";
  clip.cmNothingOwed = false;
  clip.cmProgress = 0;
  clip.cmPhase = t("phase.detecting");
  paintRow(clip);
  paintQueueNote();
  // The file as the walk had weighed it when this began: read again since
  // (grown or replaced, `walkAgain`), the answer is of the file as it was.
  const weighed = stampOf(clip);
  try {
    const res = await invoke("detect_cm_at", { path: clip.path });
    clip.cm = res;
    clip.cmState = "done";
    // Null for a read a share cut short, or of a file read again since this
    // began: shown, but not an answer that greys the pass. See
    // `alreadyDetected` and `staleAnswers`.
    clip.cmInserts = res.partial || stampOf(clip) !== weighed ? null : !!res.inserts;
    clip.cmPhase = cmNote(res);
    clip.cmSource = "run";
    // Newer than the finding a removal took for the row (`cmTaken`, see
    // `remove`): neither that finding nor the answer from before the visit
    // is to be put back over this one.
    if (clip.cmTaken) clip.cmTaken.newer = true;
    // And over the finding of a visit the window has left while it waits for
    // the row's walk (`walkOwedRow`): its report as the walk lands carries
    // that visit's finding, older than this one, and taken as a landing it
    // put the visit's back over this answer. Passed by as `newer` is; a
    // finding run in the window after this still lands (`fresh`).
    else if (clip !== editing && clip.walkOwed && leftVisits.has(clip.id)) {
      clip.cmTaken = {
        state: clip.cmState,
        phase: clip.cmPhase,
        inserts: clip.cmInserts,
        pending: clip.cmPending,
        nothing: clip.cmNothingOwed,
        source: clip.cmSource,
        newer: true,
      };
    }
    // The marks themselves need to know where the material starts, which is
    // the editor's business; the list only carries the finding across.
    clip.cmPending = res.blocks.length > 0;
    // A finding of nothing is owed to the editor too, though there are no
    // blocks to carry: the band of an earlier finding saved with the row's
    // edit has to go, and the state that comes back has to be taken as this
    // answer landing (see `editor-state`) -- or キャンセル went back to the
    // old band, and the next visit put its finding back over "none found".
    // Owed until met, as `cmPending` is: a window still being built hears
    // only the second `editor-open`, and a row not open now is opened later.
    // Only where there is a band to take down, or a window to tell now.
    const banded = clip.edit && Array.isArray(clip.edit.cmBlocks) && clip.edit.cmBlocks.length > 0;
    clip.cmNothingOwed = !clip.cmPending && (clip === editing || !!banded);
    // And carries it across *now* if that window is already open on this
    // clip, which it can be: the lanes no longer stand aside for the editor,
    // so a detection can finish while its clip is being cut. `editor-open` is
    // the only way in, and the editor will not ask a second time.
    if (clip === editing) tellEditor();
  } catch (e) {
    if (String(e).includes("cancelled")) {
      clip.cmState = "queued";
      clip.cmPhase = t("phase.stopped");
    } else {
      clip.cmState = "error";
      clip.cmPhase = t("cm.failed", { e });
    }
  }
  paintRow(clip);
  paintButtons();
  paintQueueNote();
  if (clip.selected) paintProps();
}

/// What the two detections are to judge by, out of 環境設定.
///
/// The same answers the editor asks with -- both windows are the same origin
/// and read the one store -- so a stretch this lane wrote down is a stretch
/// that window will accept from the cache rather than read the recording
/// again. See `flatAsk` in `main.js`.
function flatAsk() {
  const pics = prefs.get("blankRunUnit") === "frame";
  const run = Math.max(0, Number(prefs.get("blankRun")) || 0);
  const quiet = Math.max(0, Number(prefs.get("quietRun")) || 0);
  const shades = prefs.get("blankShades") || "both";
  return {
    minSeconds: pics ? 0 : run,
    minPictures: pics ? Math.max(1, Math.round(run)) : 1,
    // Which shades that pass is to look for. The pass is told, rather than
    // its answer filtered: what goes in the cache is then the question that
    // was asked, and a detection made for black alone does not stand in for
    // one that was asked about white.
    black: shades !== "white",
    white: shades !== "black",
    // ...and what it is to call black, white and enough of the picture. Sent
    // together because they are answered together, and as fractions because
    // that is how the engine holds them: 環境設定 asks in percent.
    levels: prefs.blankLevels(),
    // In seconds whatever it was typed in: the sound has no pictures to
    // count. A list holds recordings of different frame rates, so the
    // conversion is per clip and is made below.
    quietRun: quiet,
    quietInPictures: prefs.get("quietRunUnit") === "frame",
    // Not `|| -50`: 0 dB is a level the field takes, and it is falsy.
    thresholdDb: Number.isFinite(Number(prefs.get("quietLevel")))
      ? Number(prefs.get("quietLevel"))
      : -50,
  };
}

/// The half of `flatAsk` one lane's answer depends on, as a string to
/// compare: the sound is not read again because the shades changed.
const flatQuestion = (ask, which) =>
  JSON.stringify(
    which === "blank"
      ? [ask.minSeconds, ask.minPictures, ask.black, ask.white, ask.levels]
      : [ask.quietRun, ask.quietInPictures, ask.thresholdDb]
  );

/// Read one clip for its flat pictures.
///
/// Every picture is decoded, which is the dearest pass this list makes -- a
/// minute and a quarter on half an hour of broadcast, where the walk is
/// seconds. So it is never started by the list on its own: a row gets here
/// because somebody asked for it, and what it finds is written to the cache
/// the editor reads on the way in.
async function runBlank(clip) {
  const ask = flatAsk();
  await runFlatLane(clip, "blank", ask, () =>
    invoke("detect_blank_at", {
      path: clip.path,
      minSeconds: ask.minSeconds,
      minPictures: ask.minPictures,
      black: ask.black,
      white: ask.white,
      levels: ask.levels,
    })
  );
}

/// ...and for its quiet sound, which is the other lane.
///
/// Its own lane because it is its own answer and its own cost: the sound of
/// half an hour is read in seconds off a local disc, and a list asked for the
/// silences alone should not be behind a pass that decodes every picture.
/// Over a share the two come out level -- both read the whole file -- which is
/// why they are allowed to run at once rather than made to take turns.
async function runQuiet(clip) {
  const ask = flatAsk();
  const fps = clip.info && clip.info.fps > 0 ? clip.info.fps : 30;
  await runFlatLane(clip, "quiet", ask, () =>
    invoke("detect_quiet_at", {
      path: clip.path,
      thresholdDb: ask.thresholdDb,
      minSeconds: ask.quietInPictures ? ask.quietRun / fps : ask.quietRun,
    })
  );
}

/// One of the two, on the row's own set of fields.
///
/// The same shape twice, so what a row says about the pictures and what it
/// says about the sound are written by the one piece of code: `blankState` and
/// `quietState` differ in nothing but which pass they are waiting for.
async function runFlatLane(clip, which, ask, call) {
  clip[`${which}State`] = "running";
  clip[`${which}Progress`] = 0;
  clip[`${which}Phase`] = t("phase.detecting");
  paintRow(clip);
  paintQueueNote();
  const weighed = stampOf(clip);
  try {
    const found = await call();
    const runs = found.runs;
    // 環境設定 moved while this was reading: the answer is to a question
    // nobody is asking now, and `forgetFlat` left this row to it. Back in
    // the queue, where the lane takes it again with the question in force.
    // Painted below like any other outcome: a lane stopped meanwhile does not
    // come round for it, and the panel would go on saying it was running.
    if (flatQuestion(flatAsk(), which) !== flatQuestion(ask, which)) {
      clip[`${which}State`] = "queued";
      clip[`${which}Phase`] = "";
    } else {
      clip[`${which}Found`] = runs.length;
      clip[`${which}State`] = "done";
      clip[`${which}Source`] = null;
      clip[`${which}Phase`] = t(`${which}.rowNote`, { n: runs.length });
      // Read short by a share that went away: shown, but not the answer that
      // greys the pass. See `alreadyDetected`.
      // Nor one of a file read again since this began (`runCm`).
      clip[`${which}Short`] = !!found.partial || stampOf(clip) !== weighed;
      // And onto the timeline now if that window is open on this row, which
      // it can be: the lanes do not stand aside for the editor, so a
      // detection can finish while its clip is being cut. That window reads
      // the cache on the way in and does not look again, so what lands
      // afterwards is handed over -- as `runCm` hands a commercial detection
      // over.
      if (clip === editing && emit) {
        emit("flat-found", { id: clip.id, which, runs, partial: !!found.partial });
      }
    }
  } catch (e) {
    if (String(e).includes("cancelled")) {
      clip[`${which}State`] = "queued";
      clip[`${which}Phase`] = t("phase.stopped");
    } else {
      clip[`${which}State`] = "error";
      clip[`${which}Phase`] = t("flat.failed", { e });
    }
  }
  paintRow(clip);
  paintButtons();
  paintQueueNote();
  if (clip.selected) paintProps();
}

if (listen) {
  listen("clip-progress", (ev) => {
    const [path, lane, phase, done] = ev.payload;
    // The row that lane is on, not merely the first one holding that path:
    // the same recording can be in the list twice, and the two index lanes
    // run at once on different rows.
    const on = lane === "walk" ? (c) => c.state === "indexing" : (c) => c.pics === "running";
    const clip = clips.find((c) => c.path === path && on(c));
    if (!clip) return;
    clip.phase = phase;
    clip.progress = done;
    paintRow(clip);
  });
  // One event each, the lane being all the row needs to be told: which pass
  // this is, is which listener heard it.
  listen("clip-blank-progress", (ev) => {
    const [path, done] = ev.payload;
    const clip = clips.find((c) => c.path === path && c.blankState === "running");
    if (!clip) return;
    clip.blankProgress = done;
    paintRow(clip);
  });
  listen("clip-quiet-progress", (ev) => {
    const [path, done] = ev.payload;
    const clip = clips.find((c) => c.path === path && c.quietState === "running");
    if (!clip) return;
    clip.quietProgress = done;
    paintRow(clip);
  });
  listen("clip-cm-progress", (ev) => {
    const [path, phase, done] = ev.payload;
    const clip = clips.find((c) => c.path === path && c.cmState === "running");
    if (!clip) return;
    clip.cmPhase = phase;
    clip.cmProgress = done;
    paintRow(clip);
  });
}

// --- drawing the list ---------------------------------------------------

/// Rebuild every row. Called when the set of clips changes -- and only then,
/// because a progress event arrives twice a second per clip and rebuilding
/// the list under the pointer would make it impossible to click anything.
function renderList() {
  // The rows a drag is holding are about to be thrown away, so it ends here
  // whether or not it had landed.
  clearDrag();
  // And so is the row the menu was opened over. Every structural change to
  // the list comes through here -- rows added, removed, reordered -- and a
  // menu still standing after one is a menu pointing at nothing.
  closeRowMenu();
  // The field a row was being renamed in is about to be thrown away with the
  // row it sits over, so what is in it is taken first: a name somebody has
  // typed is kept, never lost to a row arriving somewhere else in the list.
  endRename(true);
  const list = el("cliplist");
  list.innerHTML = "";
  for (const clip of clips) {
    const li = document.createElement("li");
    li.className = "clip";
    li.innerHTML = `
      <span class="n"></span>
      <img class="poster" alt="" />
      <div class="nm"></div>
      <div class="meta">
        <div class="sub dim"></div>
        <div class="cm dim"></div>
      </div>
      <div class="stat">
        <div class="badges">
          <span class="cmbadge dbadge" hidden></span>
          <span class="blankbadge dbadge" hidden></span>
          <span class="quietbadge dbadge" hidden></span>
          <span class="editbadge dbadge edited" hidden></span>
          <span class="badge"></span>
        </div>
        <div class="pbar"><span></span></div>
        <div class="ptext dim"></div>
      </div>
      <button class="kill" title="${esc(t("list.kill"))}">×</button>`;
    li.querySelector(".poster").draggable = false;
    li.addEventListener("mousedown", (ev) => {
      if (ev.target.closest(".kill")) return;
      pressRow(clip, ev);
    });
    // Anywhere but the cross. Deleting a run of rows is done by pressing the
    // cross where it is and leaving the pointer there, and the list closes up
    // under it: the next row comes up to meet the pointer and the next press
    // lands on *its* cross. Two of those presses inside the double-click time
    // are a `dblclick` as well as two `click`s, and it is dealt to the row the
    // second press landed on -- the row that press has just deleted, which is
    // out of the list and out of the page by then but still carries this
    // listener. The editor came up on a recording nothing was listed against,
    // and closing it with キャンセル looked like the cancel had deleted the row.
    li.addEventListener("dblclick", (ev) => {
      if (ev.target.closest(".kill")) return;
      edit(clip);
    });
    li.addEventListener("contextmenu", (ev) => {
      ev.preventDefault();
      // The menu is about the selection, and a row nobody had chosen becomes
      // the selection by being right-clicked. A row already in one is left
      // alone: collapsing five rows to the one under the pointer would leave
      // the menu doing its work to a row nobody asked it about.
      if (!clip.selected) pick(clip, {});
      openRowMenu(ev.clientX, ev.clientY);
    });
    li.querySelector(".kill").addEventListener("click", (ev) => {
      ev.stopPropagation();
      remove([clip]);
    });
    clip.row = li;
    list.appendChild(li);
  }
  el("drop-hint").hidden = clips.length > 0;
  paintList();
}

function paintList() {
  clips.forEach((c) => paintRow(c));
  paintTotals();
  paintButtons();
  paintProps();
  // Everything that adds, removes, reorders or duplicates a row ends here,
  // so this is where the title finds out whether there is work to save.
  touch();
  followCross();
}

/// Write `text` into `node` only when it is not already what is there.
///
/// Assigning `textContent` replaces the text node whether or not the text
/// changed, and a row is repainted on every progress event -- twice a second
/// per clip while the list is being read. Beyond the wasted work, a text node
/// swapped out from under the pointer between the two halves of a double
/// click leaves the two clicks with different targets, and WebKit then fires
/// no `dblclick` at all: the row stops opening the editor for as long as
/// anything is being read.
function setText(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

/// A line of a row, with the whole of it a hover away.
///
/// Every line in a row is one line whatever the window is: the name ends in
/// an ellipsis where the episode number should be, and the two lines under it
/// lose the tail of a list of facts -- the codec, what the detections found,
/// how much the edit takes out. All three are worth having in full, and the
/// only room for them is over the row.
///
/// The name alone carried one at first, on the grounds that the lines under
/// it were a list rather than the one thing telling two rows apart. That is
/// true of the *first* fact on each of those lines and not of the last, which
/// is the one being cut off.
function setLine(node, text) {
  setText(node, text);
  if (node.title !== text) node.title = text;
}

/// The picture standing for a clip: the one out of the thumbnail track,
/// taken against the clip's own cuts, and the cheap one from `glance` until
/// there is a track to take the other from.
///
/// On the row rather than in `info`, because `info` is the *file's* answer and
/// duplicates share it -- two cuts of one recording are two pictures.
const posterOf = (clip) => clip.poster || clip.glance || null;

/// What the row shows about the recording: the walk's answer where there is
/// one, and the container's own until then.
///
/// Never the other way round. The two agree on most fields, and where they
/// differ the walk is right: a program stream does not record its own length
/// and libavformat has been seen to work out eight seconds for an hour of
/// DVD, which is a number no row should keep once something better exists.
const factsOf = (clip) => clip.info || clip.outline || null;

/// Whether the editor has had its say about a row: its edit is the answer
/// about the tracks from then on. Not a part of a divided row that has not
/// been in there yet, whose edit is its cuts and nothing more -- what was
/// switched off when the disc was read still holds for it. See `divideRows`.
const opened = (clip) => !!clip.edit && !clip.edit.fresh;

/// Give the rows that were just added everything that can be had cheaply:
/// what the container says about each recording, and a picture out of it.
///
/// Both cost one open apiece -- a probe of the head of the file, and a seek
/// and a GOP -- so tens of milliseconds each however long the recording is.
/// The long passes cost a second a gigabyte and four again, and until this
/// existed a row had nothing at all until they had both been over it: a
/// folder of an evening's recordings was a screen of paths and blank
/// rectangles, and the last row stayed that way until the nineteen above it
/// had been read through twice.
///
/// One at a time and lowest row first, in front of nothing: the passes have
/// the cores and this is only worth having while they are still working.
/// Asked once per row -- a recording that will not answer is not asked again
/// every time another one is added.
let firstLooking = false;
async function fillFirstLook() {
  if (firstLooking) return;
  firstLooking = true;
  try {
    for (;;) {
      const clip = clips.find((c) => c.glance === null && !posterOf(c));
      if (!clip) break;
      // The text before the picture: it is what the row is mostly made of,
      // and it is the cheaper of the two.
      if (!clip.outline && !clip.info) {
        try {
          clip.outline = await invoke("clip_outline", { path: clip.path });
          paintRow(clip);
          paintTotals();
          if (clip.selected) paintProps();
        } catch (e) {
          // Not the row's error. A file that will not open is worth saying
          // so about, but the walk behind this says it better and says it in
          // the one place the row shows an error; this is only the first of
          // the two to find out.
          jlog(`clip_outline: ${e}`);
        }
      }
      let url = null;
      try {
        url = await invoke("clip_glance", { path: clip.path });
      } catch (e) {
        jlog(`clip_glance: ${e}`);
      }
      // "" and not null, so that a recording nothing could be decoded out of
      // is asked about once rather than on every pass through the list.
      clip.glance = url || "";
      if (url && !clip.poster) paintRow(clip);
    }
  } finally {
    firstLooking = false;
  }
}

/// Take the row's picture again, against what the cuts leave.
///
/// A tenth of the way into a broadcast recording is as often as not inside the
/// first commercial break, so a clip that has had its commercials cut and
/// still shows one of them is a row lying about what it holds. Nothing is
/// decoded -- the frame comes out of the thumbnail track, from the editor's
/// own copy of it while that window is open -- so this can follow a cut as it
/// is being made.
///
/// Keyed on the ranges it was taken for: `editor-state` arrives on every
/// playhead move, and the picture only changes when the cuts do.
async function refreshPoster(clip) {
  if (!clip.info) return;
  const keeps = rangesOf(clip);
  const sig = JSON.stringify(keeps);
  if (clip.posterSig === sig) return;
  clip.posterSig = sig;
  // Everything cut away: there is no frame of this clip left to show it with,
  // so the last one stands until there is.
  if (!keeps.length) return;
  try {
    const got = await invoke("clip_poster", { path: clip.path, keeps });
    // Nothing where there is no track to take it from, and the row keeps what
    // it had. And the cuts may have moved on while this was in flight, in
    // which case the later answer is the one that speaks for the row.
    if (got && clip.posterSig === sig) {
      const [url, at] = got;
      clip.poster = url;
      clip.posterAt = Number.isFinite(at) ? { t: at, sig } : null;
      paintRow(clip);
    }
  } catch (e) {
    jlog(`clip_poster: ${e}`);
    // Asked again at the editor's next report, but not at each of them: one
    // comes by with every mark and cut.
    setTimeout(() => clip.posterSig === sig && (clip.posterSig = ""), 5000);
  }
}

function paintRow(clip) {
  const li = clip.row;
  if (!li) return;
  li.classList.toggle("on", clip.selected);
  li.classList.toggle("bad", clip.state === "error");
  setText(li.querySelector(".n"), String(clips.indexOf(clip) + 1));
  const img = li.querySelector(".poster");
  const poster = posterOf(clip);
  if (poster && img.src !== poster) img.src = poster;
  img.classList.toggle("blank", !poster);
  setLine(li.querySelector(".nm"), clipLabel(clip));

  // Everything on this line is something the container itself knows, so it
  // is filled in from the cheap first look and corrected by the walk. See
  // [`factsOf`].
  //
  // Except on a row that has failed, where the line says why instead. The
  // facts are about a file that cannot be read any more -- a recording that
  // has been renamed keeps every one of them, read when it was still there
  // -- and a red row that goes on reciting its frame rate does not say what
  // is the matter with it.
  const i = factsOf(clip);
  const wrong = clip.state === "error" && clip.error;
  // The length is the *cut's* where there is one; see [`cutLength`]. The
  // frame count with it, since the two are one statement -- a length in
  // minutes and a count of the frames the file holds would be two different
  // clips described in one line.
  const cut = cutLength(clip);
  const holed = holedLength(clip);
  const runs = cut === null ? (holed !== null ? holed : i ? i.duration : 0) : cut;
  const sub = li.querySelector(".sub");
  if (wrong) {
    setText(sub, rowSays(clip.error, clip));
    sub.title = engineSays(clip.error);
  } else setLine(
    sub,
    i
      ? t(cut === null ? "row.sub" : "row.subCut", {
            len: coarse(runs),
            frames: cut === null && holed === null ? i.frames : Math.round(runs * i.fps),
            full: coarse(i.duration),
            end: fmt(cut === null ? i.duration : runs),
            w: i.width,
            h: i.height,
            fps: i.fps.toFixed(2),
            codec: i.codec,
            audio: i.has_audio ? "" : t("row.noAudio"),
          })
        : clip.path
  );

  // Two things worth saying about a clip below its name: what the edit has
  // put down on it, and what the detection found. Both are about the clip and
  // neither is about the file, which is what the line above is for.
  //
  // The edit's counts first. They are short and they are what is looked for
  // once the marks are down, and in front they stand at the same place on
  // every row -- after a detection's note, a long one pushed them past the
  // ellipsis on a narrow window, and a row with no detection had them where
  // the others had the note.
  const bits = [];
  // Every mark there is until the recording has been read far enough to
  // say where the cuts leave them, rather than no count at all.
  const marks = factsOf(clip) ? liveMarksOf(clip).length : marksOf(clip).length;
  if (marks) bits.push(t("row.keyframes", { n: marks }));
  const cutCount = clip.edit ? clip.edit.cuts.length : 0;
  // How many, and no longer what they leave: the line above is the length of
  // what they leave.
  if (cutCount && i) bits.push(t("row.cuts", { n: cutCount }));
  if (clip.cmState === "running") {
    bits.push(
      t("row.cmRunning", { pct: Math.round(clip.cmProgress * 100), phase: clip.cmPhase })
    );
  } else if (clip.cmState === "queued") {
    // Two different waits, and the difference is the whole of what somebody
    // wants to know from a list that is still being read: the lane is busy
    // with another row, or this row is not ready to be detected yet.
    bits.push(t(clip.state === "ready" ? "row.cmQueued" : "row.cmReserved"));
  } else if (clip.cmPhase) bits.push(t("row.cmNote", { note: clip.cmPhase }));
  // The two flat detections, a line each. Said apart because they are asked
  // for apart: a row can be part way through the pictures with the sound
  // already answered, and one line for both would have to pick which of the
  // two to be about.
  for (const which of ["blank", "quiet"]) {
    const state = clip[`${which}State`];
    if (state === "running") {
      bits.push(
        t(flatKey(which, `row.${which}Running`), {
          pct: Math.round(clip[`${which}Progress`] * 100),
        })
      );
    } else if (state === "queued") {
      const waiting = clip.state === "ready" ? "Queued" : "Reserved";
      bits.push(t(flatKey(which, `row.${which}${waiting}`)));
    } else if (clip[`${which}Phase`]) {
      bits.push(t(flatKey(which, `row.${which}Note`), { note: clip[`${which}Phase`] }));
    }
  }
  setLine(li.querySelector(".cm"), bits.join(t("sep")));

  // Being edited is worth saying over anything else the row could say: it
  // is the one state that is about where the clip is rather than what has
  // been worked out about it, and it is why the index lane has walked past.
  const badge = li.querySelector(".badge");
  const state = clip === editing ? "editing" : clip.state;
  setText(
    badge,
    {
      ready: t("badge.smart"),
      error: t("badge.error"),
      indexing: t("badge.indexing"),
      editing: t("badge.editing"),
    }[state] || t("badge.queued")
  );
  badge.className = `badge ${state}`;

  // And what each detection has to say, which the line under the name says
  // already but only to someone reading it. A list of twenty recordings is
  // scanned, not read, and the one thing being looked for in that scan is
  // which of them still owe an answer -- so it goes where the eye is already
  // going, beside the state badge.
  //
  // The commercials' count is the editor's where the clip has been through
  // it, because that is what the timeline actually holds; otherwise it is the
  // finding's own. The two flat detections have no such second copy: what
  // they found is in the cache both windows read, and a row comes back from
  // the editor by asking that cache again (`restoreFlat`).
  //
  // A detection that has been asked for and not yet made is a badge too.
  // Nothing was shown for one while the only way to ask was to ask a row the
  // walk had finished -- the bar underneath was already saying it, and it
  // was saying it about a pass that was about to start. A booked detection
  // on a list still being read is a different thing: it can sit there for a
  // quarter of an hour behind eighteen other recordings, and what somebody
  // scanning the list wants to know is which rows are spoken for.
  //
  // **A row goes on wearing it while its detection runs.** The badge answers
  // "does this row still owe me an answer", and a pass that is halfway
  // through has not given one. It was hidden there at first, on the grounds
  // that the bar underneath was saying it -- but the bar serves one pass and
  // there are three lanes. The pictures pass lands on a row the moment its
  // walk finishes, which is the same moment the detection lane can take it,
  // so the two are on the same row constantly and the bar goes to the
  // pictures. The badge would vanish exactly when the row got busy, which is
  // the one time a list is worth scanning.
  //
  // Three looks, then, and the eye can sort them without reading: dashed is
  // owed, solid is being worked on, filled is an answer. The percentage and
  // the phase stay in the line under the name, where there is room for them.
  //
  // One badge per detection, and the three are the same badge: the question
  // is the same question three times over, and an answer that had to be told
  // from the others by its colour would be an answer somebody has to read.
  const blocks =
    clip.edit && clip.edit.cmBlocks
      ? clip.edit.cmBlocks.length
      : clip.cm
        ? clip.cm.blocks.length
        : null;
  paintDetectBadge(li.querySelector(".cmbadge"), clip.cmState, blocks, "cm");
  paintDetectBadge(li.querySelector(".blankbadge"), clip.blankState, clip.blankFound, "blank");
  paintDetectBadge(li.querySelector(".quietbadge"), clip.quietState, clip.quietFound, "quiet");

  // And whether the row has been settled in the cut editor, which is the one
  // thing about it that nothing else on the row says. A list read overnight
  // comes back with marks and blocks on every row: what cannot be seen by
  // looking at it is which of them somebody has since been through.
  //
  // Not while that window is open on it -- the state badge beside this one is
  // saying 編集中, and a row cannot usefully be both.
  const done = li.querySelector(".editbadge");
  done.hidden = !clip.edited || clip === editing;
  if (!done.hidden) {
    setText(done, t("badge.edited"));
    const tip = t("badge.editedTitle");
    if (done.title !== tip) done.title = tip;
  }

  // The bar serves whichever of the three passes is on this row. The two in
  // the index lane share `progress` because only one of them can be running
  // -- they are the same lane -- and `phase` says which it is.
  //
  // More than one of them can be running on the one row -- the sound and the
  // pictures are separate lanes -- and there is one bar. It shows the pass
  // that is furthest from done, which is the one the row is still waiting for.
  const mine = clip.state === "indexing" || clip.pics === "running";
  const others = [
    ["blank", clip.blankState === "running", clip.blankProgress],
    ["quiet", clip.quietState === "running", clip.quietProgress],
    ["cm", clip.cmState === "running", clip.cmProgress],
  ].filter(([, on]) => on);
  others.sort((a, b) => a[2] - b[2]);
  const running = mine || others.length > 0;
  const pct = mine ? clip.progress : others.length ? others[0][2] : 0;
  li.querySelector(".pbar").hidden = !running;
  li.querySelector(".pbar span").style.width = `${Math.round(pct * 100)}%`;
  // Whose percentage the bar is showing, in the words of the lane it belongs
  // to. The row's own phase where the bar is the walk's or the pictures', and
  // the lane's name otherwise.
  const whose =
    mine && clip.phase ? clip.phase : others.length ? t(`ptext.${others[0][0]}`) : clip.phase;
  setText(
    li.querySelector(".ptext"),
    running
      ? t("ptext.running", { phase: whose, pct: Math.round(pct * 100) })
      : clip.state === "queued"
        ? t("phase.queued")
        : clip.phase
  );
}

function paintTotals() {
  // The container's own length counts here. It is right on everything but a
  // program stream and the walk corrects it there, and a total that waits
  // for every walk to finish says "未解析 20 本を除く" over a list whose
  // every row is already showing its length.
  const known = clips.filter((c) => factsOf(c));
  // What the rows add up to, which is what the rows say: the cut's length
  // where the clip has been cut, and the file's where it has not. The file's
  // total is still worth having beside it -- it is what was recorded, and the
  // difference between the two is the evening's work -- so it follows in
  // brackets, and only where something has actually been cut.
  const total = known.reduce((n, c) => n + (cutLength(c) ?? holedLength(c) ?? factsOf(c).duration), 0);
  const full = known.reduce((n, c) => n + factsOf(c).duration, 0);
  const pending = clips.length - known.length;
  el("clip-total").textContent =
    t(full - total > 0.5 ? "input.totalCut" : "input.total", {
      n: clips.length,
      t: coarse(total),
      full: coarse(full),
    }) + (pending ? t("input.totalPending", { n: pending }) : "");
}

/// One detection's badge on one row: booked, being made, or an answer.
///
/// `found` is how many it found, or null where this detection has never been
/// made against this recording -- which is not the same as zero, and is the
/// difference between no badge at all and a badge reading 黒白なし.
function paintDetectBadge(span, state, found, which) {
  const owed = state === "queued" || state === "running";
  const answered = state === "done" && found !== null && found !== undefined;
  span.hidden = !owed && !answered;
  if (owed) {
    const run = state === "running";
    setText(span, t(flatKey(which, `badge.${which}${run ? "Running" : "Queued"}`)));
    span.className = `${which}badge dbadge ${run ? "detecting" : "queued"}`;
  } else if (answered) {
    setText(
      span,
      found
        ? t(flatKey(which, `badge.${which}`), { n: found })
        : t(flatKey(which, `badge.${which}None`))
    );
    span.className = `${which}badge dbadge ${found ? "found" : "empty"}`;
  }
}

/// Whether a row already holds the answer a detection of this kind would give
/// it now. `which` is "cm", "blank" or "quiet".
///
/// A pass is minutes of reading the recording, and asked the same question
/// twice it comes back with the same answer. So a row that has one is not
/// offered another, on the menu, down the side or under Ctrl+D. What the
/// question is: for the flat passes, 環境設定 -- changing it withdraws every
/// row's answer (`forgetFlat`), so "done" is always an answer to the settings
/// in force. For the commercials, only whether the short inserts were looked
/// for, which this lane never does.
function alreadyDetected(c, which) {
  if (c[`${which}State`] !== "done") return false;
  if (which !== "cm") return !c[`${which}Short`];
  return c.cmInserts === false;
}

/// Whether a detection of this kind can be booked on a row: one that could
/// be read, is not already being detected, and has no answer to the same
/// question already.
const detectable = (c, which) =>
  c.state !== "error" && c[`${which}State`] !== "running" && !alreadyDetected(c, which);

/// What the clip commands could do to what is chosen right now.
///
/// One answer for the two places that ask -- the buttons down the side and
/// the menu on the right button -- because a command that is grey in one of
/// them and live in the other is the program disagreeing with itself about
/// what it is willing to do.
function clipActions() {
  const picked = selected();
  return {
    // Whatever state it is in: the editor makes its own way through one the
    // list has not got to yet, and one that could not be read is looked for
    // again, as a double click looks (`edit`).
    edit: picked.length === 1,
    // Any one row, whatever state it is in: what a row is called is the
    // list's own answer and does not wait on a pass over the recording.
    rename: picked.length === 1,
    duplicate: picked.length > 0,
    // Rows that have been read through, while nothing is being written; see
    // `divisible`.
    divide: !exporting && !starting && picked.some(divisible),
    // Anything the detection lane could take now or later, which is
    // everything but a recording that could not be read; see
    // `detectSelected`.
    detect: picked.some((c) => detectable(c, "cm")),
    // Only a detection that is still waiting. One the lane has already
    // started is 解析を中止's to stop.
    undetect: picked.some((c) => c.cmState === "queued"),
    undetectBlank: picked.some((c) => c.blankState === "queued"),
    undetectQuiet: picked.some((c) => c.quietState === "queued"),
    detectBlank: picked.some((c) => detectable(c, "blank")),
    detectQuiet: picked.some((c) => detectable(c, "quiet")),
    move: picked.length > 0,
    remove: picked.length > 0,
  };
}

/// A button's words, written only where they change: they are drawn again at
/// every report of a run or a pass, and the words replaced under a pointer
/// that is down, even by the same ones, cost the press its `click`.
function relabel(button, text) {
  if (button.textContent !== text) button.textContent = text;
}

function paintButtons() {
  const busy = running();
  const can = clipActions();
  el("edit-clip").disabled = !can.edit;
  el("rename-clip").disabled = !can.rename;
  el("duplicate-clip").disabled = !can.duplicate;
  el("divide-clip").disabled = !can.divide;
  el("detect-selected").disabled = !can.detect;
  el("detect-blank-selected").disabled = !can.detectBlank;
  el("detect-quiet-selected").disabled = !can.detectQuiet;
  const queued = queuedWork();
  el("stop-batch").disabled = stopping || (!busy && !(paused && queued));
  relabel(
    el("stop-batch"),
    t(stopping ? "list.stopping" : paused && queued && !busy ? "side.resumeBatch" : "side.stopBatch")
  );
  el("move-up").disabled = !can.move;
  el("move-down").disabled = !can.move;
  el("select-all").disabled = clips.length === 0;
  el("remove-clip").disabled = !can.remove;
  el("remove-all").disabled = clips.length === 0;
  el("undo-remove").disabled = removed.length === 0;
  // What it would put back: the last removal, or the last division.
  const last = removed[removed.length - 1];
  relabel(el("undo-remove"), t(last && last.divided ? "side.undoDivide" : "side.undoRemove"));
  paintExportButton();
  paintEnlistButton();
  // The queue drives this screen, so what it can do changes with it.
  if (el("batch-go")) paintBatchButtons();
}

function paintProps() {
  const box = el("props");
  const picked = selected();
  if (picked.length !== 1) {
    box.className = "props-body dim";
    if (!picked.length) {
      box.textContent = t("props.none");
      return;
    }
    // Many rows are still one question about their sound -- see
    // `soundChoice` -- so the lines are here for them too, and only the
    // lines: one per track, the first tracks of every row together.
    const most = Math.max(...picked.map((c) => keptAudio(c).length));
    const lines = Array.from({ length: most }, (_, k) =>
      "\n" + soundLine(most > 1 ? k + 1 : 0, SOUND_SLOT),
    );
    fillProps(box, t("props.many", { n: picked.length }) + lines.join(""));
    return;
  }
  const c = picked[0];
  box.className = "props-body";
  const i = factsOf(c);
  if (!i) {
    box.textContent =
      c.state === "error"
        ? t("props.error", { name: clipName(c), error: engineSays(c.error) })
        : t("props.queued", { name: clipName(c) });
    return;
  }
  // Three of the lines here are the walk's alone -- where the lossless points
  // are, how many cannot start a cut, which index the answer came from -- and
  // a fourth is the picture pass's. Shown as not yet known rather than as
  // zero: "無劣化点 0 個" about a recording that has plenty is worse than
  // saying nothing, and this panel is up while the passes are still running.
  const walked = !!c.info;
  const pending = t("props.pending");
  const flags = [
    t(i.interlaced ? "media.interlaced" : "media.progressive"),
    // Only the walk can see pulldown -- it is a flag on the pictures, not in
    // the container -- so before it has run this says nothing rather than
    // saying the recording is free of it.
    walked && i.pulldown ? t("media.pulldown") : null,
    walked && i.variable ? t("media.variable") : null,
  ]
    .filter(Boolean)
    .join(", ");
  const n = copyNo(c);
  const tracks = keptAudio(c);
  // The slot character out of everything the recording can name: a file
  // called with it split the text at the name, and every control after it
  // then stood on the line of the track before the one it sets.
  const plain = (s) => String(s).replaceAll(SOUND_SLOT, "\uFFFD");
  fillProps(box, t("props.body", {
    name: plain(clipName(c)),
    copy: n ? t("props.copyOf", { n }) : "",
    path: plain(c.path),
    codec: i.codec,
    w: i.width,
    h: i.height,
    fps: i.fps.toFixed(2),
    flags,
    // What each track is, and then what it will be written as -- the one
    // output setting that belongs to a row, asked where the row's sound is
    // described. A line per track the clip keeps, each with a control of its
    // own: a disc's 5.1 main track and the stereo commentary beside it are
    // two answers. See [`keptAudio`].
    audio: tracks.length
      ? tracks
          .map((a, k) =>
            soundLine(
              tracks.length > 1 ? k + 1 : 0,
              [a.codec, a.sample_rate ? `${a.sample_rate} Hz` : ""]
                .filter(Boolean)
                .concat(SOUND_SLOT)
                .join(", "),
            ),
          )
          .join("\n")
      : soundLine(0, t("media.audioNo")),
    len: coarse(i.duration),
    frames: i.frames,
    // The file's own length, and what the cut leaves where one has been
    // made. This panel is the one place that says both: the row says the
    // length the clip now has, which is the one being worked to.
    cut: cutLength(c) === null ? "" : t("props.cut", { len: coarse(cutLength(c)) }),
    points: walked ? i.points : pending,
    unusable:
      walked && i.unusable_points ? t("props.unusable", { n: i.unusable_points }) : "",
    scenes: c.scenes === null ? pending : c.scenes,
    index: walked ? plain(i.index_name) : pending,
    cm: c.cmPhase ? t("props.cm", { note: plain(c.cmPhase) }) : "",
    // A line each, and only where there is something to say: a row that has
    // never been asked for either of them says nothing about them, as it
    // says nothing about commercials.
    flat:
      (c.blankPhase ? t(blankKey("props.blank"), { note: plain(c.blankPhase) }) : "") +
      (c.quietPhase ? t("props.quiet", { note: plain(c.quietPhase) }) : ""),
    poster: coverAt(c) === null ? "" : t("props.poster", { t: coverLabel(c) }),
  }));
}

/// Where in the panel's text the sound control goes. A character no
/// translation will ever contain, so the text can be written whole by `t` and
/// cut at it afterwards.
const SOUND_SLOT = "\u0001";

/// One track's line in the panel: 音声 on its own where there is one track,
/// and 音声 1, 音声 2 where there are more. `n` is 0 for the first kind.
function soundLine(n, audio) {
  return n ? t("props.audioTrack", { n, audio }) : t("props.audio", { audio });
}

/// Write the panel's text, with a sound control standing in each slot -- the
/// first slot for the first track the cut keeps, and so on.
///
/// Not while the control's list is up. The panel is written again on every
/// step of a pass running on the row -- a percentage at a time -- and a list
/// written away from under the pointer is a choice that could not be made.
/// The next step after it closes brings the text up to date.
function fillProps(box, text) {
  if (box.querySelector(".drop-menu:not([hidden])")) return;
  const [before, ...rest] = text.split(SOUND_SLOT);
  box.replaceChildren(document.createTextNode(before));
  rest.forEach((after, k) => {
    const choice = soundChoice(k);
    box.append(choice, document.createTextNode(after));
    fitToAnswer(choice.querySelector("select"));
  });
}

// --- the quick properties' height -----------------------------------------
//
// Dragged by its top edge, and kept from one session to the next: how much of
// the window the panel is worth depends on what is being looked at, and on
// how many tracks the recordings in this list have, rather than on anything
// this window could work out for itself. Double-click the edge for the height
// it came with.

const PROPS_HEIGHT = "smartcut.propsHeight";
const propsGrip = el("props-grip");

/// Held between a few lines and most of the window -- the list above it has
/// to stay somewhere to click.
function setPropsHeight(px) {
  const most = Math.max(60, Math.round(window.innerHeight * 0.6));
  const h = clamp(Math.round(px), 40, most);
  el("props").style.height = `${h}px`;
  return h;
}

/// The height asked for -- kept or dragged to -- which a window made shorter
/// may hold the panel under for a while. Null for the height it came with.
let propsWant = null;

try {
  const kept = Number(localStorage.getItem(PROPS_HEIGHT));
  if (Number.isFinite(kept) && kept > 0) {
    propsWant = kept;
    setPropsHeight(kept);
  }
} catch {
  // No storage: the height it came with.
}

let propsDrag = null;
propsGrip.addEventListener("pointerdown", (ev) => {
  if (ev.button !== 0) return;
  ev.preventDefault();
  propsGrip.setPointerCapture(ev.pointerId);
  propsGrip.classList.add("held");
  propsDrag = { y: ev.clientY, h: parseFloat(getComputedStyle(el("props")).height) };
});
propsGrip.addEventListener("pointermove", (ev) => {
  if (!propsDrag) return;
  propsWant = setPropsHeight(propsDrag.h + (propsDrag.y - ev.clientY));
});
const dropGrip = () => {
  if (!propsDrag) return;
  propsDrag = null;
  propsGrip.classList.remove("held");
  try {
    if (propsWant) localStorage.setItem(PROPS_HEIGHT, String(propsWant));
  } catch {
    // Kept for this session only.
  }
};
propsGrip.addEventListener("pointerup", dropGrip);
propsGrip.addEventListener("pointercancel", dropGrip);
propsGrip.addEventListener("lostpointercapture", dropGrip);
propsGrip.addEventListener("dblclick", () => {
  propsWant = null;
  el("props").style.height = "";
  try {
    localStorage.removeItem(PROPS_HEIGHT);
  } catch {
    // Nothing kept to forget.
  }
});
// A window made shorter keeps the panel inside what it now allows, and one
// made taller again gives back the height that was asked for -- clamping what
// was on screen instead left the panel at its smallest for the rest of the
// session after the window had once been made short.
window.addEventListener("resize", () => {
  if (propsWant) setPropsHeight(propsWant);
});

/// Size a `<select>` to the words it is showing rather than to its longest
/// choice, which is what a select is otherwise as wide as -- a gap after
/// ステレオ the width of 選んだ行で設定が違います, in the middle of a line
/// of text.
function fitToAnswer(select) {
  const shown = select.options[select.selectedIndex];
  if (!shown) return;
  const pen = (fitToAnswer.canvas ??= document.createElement("canvas")).getContext("2d");
  // Put together from its parts: WebKit leaves the shorthand empty, and a
  // pen given nothing measures in its own 10px.
  const cs = getComputedStyle(select);
  pen.font = `${cs.fontStyle} ${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
  select.style.width = `${Math.ceil(pen.measureText(shown.textContent).width) + 2}px`;
}

/// A channel count by its name: モノラル, ステレオ, 5.1ch.
///
/// Dual mono is two channels as well and is named apart from stereo, because
/// what it holds is two programmes rather than two sides of one -- folding it
/// to one channel mixes the languages together.
function layoutLabel(channels, dual = false) {
  if (dual && channels === 2) return t("layout.dualMono");
  if (channels === 1) return t("layout.mono");
  if (channels === 2) return t("layout.stereo");
  return chLabel(channels);
}

/// How many channels a track is written with while it asks for nothing of
/// its own: the output settings' count where they are writing the sound and
/// it fits, and the recording's own otherwise. 0 where the recording has not
/// said.
function followedChannels(track) {
  const own = track.channels > 0 ? track.channels : 0;
  const asked = screenChannels();
  return asked && (!own || asked <= own) ? asked : own;
}

/// What a row's sound will be written as, named the way the reference tool
/// names it: ステレオ (初期値) for a row that follows the output settings,
/// and the other shapes the recording can be folded into as the choices.
///
/// One control per track, `k` being which: the first track each row keeps,
/// the second, and so on. A row with fewer tracks than that has no say.
///
/// On screen for any selection rather than for one row, and it answers for
/// all of them: a list of twelve episodes off one recorder wants the same
/// answer twelve times, and a control that could only be set one row at a
/// time would be eleven presses too many. Where the rows disagree the control
/// shows nothing, which is the honest reading of "these rows have different
/// answers" -- and choosing one then gives them all that answer.
///
/// Greyed while the sound is being copied: a copy carries the recording's own
/// frames and there is nowhere in that to put a different count. Asking for
/// one *is* asking for the sound to be written, so the note beside it says
/// the row will be re-encoded -- but a run that has been told そのままコピー
/// outright is that run, and this does not argue with it.
///
/// Only folds are offered. A count above what the narrowest of the chosen
/// rows carries would spread a recording into channels it was never sent
/// with, and dual mono is not folded at all: its two channels are two
/// languages, and one channel of it is both of them talking at once.
function soundChoice(k) {
  const pairs = () =>
    selected()
      .map((c) => [c, keptAudio(c)[k]])
      .filter(([, a]) => a);
  const sound = pairs();
  const holder = document.createElement("span");
  const drop = document.createElement("span");
  drop.className = "drop sound-drop";
  const select = document.createElement("select");
  drop.append(select);
  holder.append(drop);
  const own = sound.map(([, a]) => (a.channels > 0 ? a.channels : 0));
  const least = own.every((n) => n > 0) ? Math.min(...own) : 0;
  const dual = sound.some(([, a]) => a.dual_mono);
  const named = ([, a]) => {
    const n = followedChannels(a);
    return n ? layoutLabel(n, a.dual_mono && n === a.channels) : "";
  };
  const names = new Set(sound.map(named));
  const initial = names.size === 1 && [...names][0] ? [...names][0] : t("props.followOutput");
  const option = (value, label) => {
    const o = document.createElement("option");
    o.value = value;
    o.textContent = label;
    select.append(o);
  };
  option("", t("props.initial", { name: initial }));
  const answers = new Set(sound.map(([c, a]) => String(askedOf(c, a) || "")));
  const followed = new Set(sound.map(([, a]) => followedChannels(a)));
  for (const n of [8, 6, 2, 1]) {
    const chosen = answers.has(String(n));
    if (!chosen && (dual || (least && n > least))) continue;
    // Choosing what the row already gets would be the same answer twice.
    if (!chosen && followed.size === 1 && followed.has(n)) continue;
    option(String(n), layoutLabel(n));
  }
  // Rows that disagree are shown as disagreeing, in the words' place: an
  // empty underline is not an answer anybody can read.
  if (answers.size > 1) {
    const o = document.createElement("option");
    o.value = "-";
    o.disabled = true;
    o.textContent = t("props.audioMixed");
    select.prepend(o);
    select.value = "-";
  } else {
    select.value = [...answers][0];
  }
  const copying = settings.audio === "copy";
  select.disabled = copying || select.options.length < 2;
  const note = copying
    ? t("props.audioCopying")
    : answers.size === 1 && sound.some(([c, a]) => refolds(c, a))
      ? t("props.audioReencoded")
      : "";
  if (note) {
    const span = document.createElement("span");
    span.className = "dim";
    span.textContent = ` ${t("props.noteOpen")}${note}${t("props.noteClose")}`;
    holder.append(span);
  }
  adoptDrop(select);
  select.addEventListener("change", () => {
    // The list raises this before it shuts, and a list that is up keeps the
    // panel from being written. See `fillProps`.
    const menu = drop.querySelector(".drop-menu");
    if (menu) menu.hidden = true;
    const want = Number(select.value) || 0;
    for (const [clip, track] of pairs()) setAsked(clip, track, want);
    paintProps();
    paintList();
    if (screen === "outset") renderOutset();
    if (screen === "out") renderOutScreen();
    tellFold();
  });
  return holder;
}

// --- selection ----------------------------------------------------------

function pick(clip, ev) {
  const at = clips.indexOf(clip);
  if (ev.shiftKey && anchor >= 0) {
    const [lo, hi] = [Math.min(anchor, at), Math.max(anchor, at)];
    clips.forEach((c, k) => (c.selected = k >= lo && k <= hi));
  } else if (ev.ctrlKey || ev.metaKey) {
    clip.selected = !clip.selected;
    anchor = at;
  } else {
    clips.forEach((c) => (c.selected = c === clip));
    anchor = at;
  }
  paintList();
}

// A press on the list where there is no row is a press on nothing, and that
// is an answer rather than an accident: it lets twenty selected rows go
// without having to find one of them to click on. The right button is left
// out -- it opens the menu, and a menu about nothing is not worth clearing a
// selection for.
el("droptarget").addEventListener("mousedown", (ev) => {
  if (ev.button !== 0 || ev.target.closest(".clip")) return;
  if (!selected().length) return;
  clips.forEach((c) => (c.selected = false));
  anchor = -1;
  paintList();
});

// And a double click there is ファイルを追加: the place files are dropped is
// the place they are asked for. Not on a row, which it opens, and not on the
// scrollbar, whose presses land on the list as well -- two quick presses on
// its arrows are not a request for the picker.
//
// Both presses on the empty part, too. The count of a double click is the
// platform's, by time and place, not by what was under it: the × on the last
// row, pressed twice (the way a run of rows is deleted, see the row's own
// `dblclick`), takes the row out with the first press and leaves the second
// on the empty list -- and that was the picker coming up over a list somebody
// was emptying. Counted in the capture phase, ahead of anything a row does.
let emptyPresses = 0;
el("droptarget").addEventListener(
  "mousedown",
  (ev) => {
    emptyPresses = ev.button === 0 && !ev.target.closest(".clip") ? emptyPresses + 1 : 0;
  },
  true
);
el("droptarget").addEventListener("dblclick", (ev) => {
  if (ev.button !== 0 || ev.target.closest(".clip") || isTool() || emptyPresses < 2) return;
  const wrap = el("droptarget");
  const box = wrap.getBoundingClientRect();
  if (ev.clientX - box.left >= wrap.clientWidth || ev.clientY - box.top >= wrap.clientHeight) return;
  pickFiles();
});

/// Put a second row on the same recording, carrying everything already known
/// about it.
///
/// What a duplicate is *for* is two cuts of one recording -- a two-hour
/// capture holding two programmes, the same file written out twice at
/// different bounds. So it starts as an exact copy, cuts and marks included:
/// the second cut is nearly always the first one moved rather than one begun
/// from nothing, and a copy that dropped the edit would make the feature
/// useless for the thing it is for.
///
/// What it does *not* copy is the row's identity or its place in an output
/// run. Everything the recording itself answers for -- its index, its length,
/// what a commercial detection found in it -- is the same file's answer and
/// comes along, so a duplicate costs no pass over the disc.
async function duplicate(sources) {
  // Nor without a ✂ the editor is still waiting to make on one of them
  // (`cutPendingId`): the copy was made of the edit before it, and nothing
  // brought the cut to it afterwards. Waited for, which is a moment, and no
  // longer than a save waits (`putProject`): the editor gives such a cut up
  // after ten seconds.
  if (sources.some((c) => c.id === cutPendingId)) {
    const until = Date.now() + 11000;
    await cutLandedNow(() => Date.now() > until);
    sources = sources.filter((c) => clips.includes(c));
  }
  const made = [];
  // Not a row whose edit is still on the outline's clock, waiting for its
  // walk to land in the editor (`walkOwedRow`): the walk landing moves the
  // editor's row onto the joined clock and nothing moves the copy, which
  // was written with its cuts as far before the pictures cut as the overlap
  // of a cat of two reservations is long.
  const owed = sources.find((c) => c.walkOwed);
  if (owed) {
    sayNote("list.copyWalkOwed", { name: clipLabel(owed) });
    sources = sources.filter((c) => !c.walkOwed);
  }
  for (const src of sources) {
    const copy = copyRow(src);
    // Beside the one it came from, not at the end: a duplicate is read as
    // "this one again", and a list that puts it three screens away is a list
    // you have to go looking in.
    clips.splice(clips.indexOf(src) + 1, 0, copy);
    made.push(copy);
    // A copy of the row the editor is on, out of a project and not run on
    // yet by the window: opening the row took its `cutFrom`, which the copy
    // would have carried (`cutBefore`, `cutFromBack`).
    if (src === editing) cutFromBack(copy, cutBefore);
    // A copy of a disc row whose playlist's cuts are still owed, made of a
    // row the editor is on (which takes them for that row, not for this
    // one) and already read through: nothing else is coming to take them
    // for the copy.
    takePlays(copy);
  }
  if (!made.length) return;
  // Selected, and the sources not: the copy is what you are about to work on.
  clips.forEach((c) => (c.selected = false));
  made.forEach((c) => (c.selected = true));
  anchor = clips.indexOf(made[0]);
  renderList();
  made[0].row.scrollIntoView({ block: "nearest" });
  // Only a clip that was never read has anything left to do.
  pump();
}

/// A new row on the recording `src` is on, carrying everything known about
/// it; see `duplicate`. Not yet in the list.
function copyRow(src) {
  const copy = {
    ...src,
    id: nextId++,
    // A pass in flight belongs to the row it was started on. The copy has
    // none, so it takes its place in the queue rather than inheriting a
    // state that nothing is ever going to finish.
    state: src.state === "indexing" ? "queued" : src.state,
    pics: src.pics === "running" ? "queued" : src.pics,
    cmState: src.cmState === "running" ? "queued" : src.cmState,
    // And the two flat detections, which were copied as they stood: a
    // copy left "running" was taken by no lane, finished by nothing, and
    // taking it out of the list stopped the original's pass.
    blankState: src.blankState === "running" ? "queued" : src.blankState,
    quietState: src.quietState === "running" ? "queued" : src.quietState,
    edit: src.edit ? JSON.parse(JSON.stringify(src.edit)) : null,
    cm: src.cm ? JSON.parse(JSON.stringify(src.cm)) : null,
    out: { state: "idle", progress: 0, note: "" },
    // Worked out against this row's own cuts when the output screen asks.
    reencode: null,
    // Nor the question still out about its programme (`askProgramme`), whose
    // answer goes to the row it was asked for: taken for this one's own, it
    // was never asked again. The disc's index had the file's name for the copy
    // and nothing else of it, and 出力設定 with the copy picked redrew itself
    // for ever on the settled question (`renderOutset`).
    asking: null,
    row: null,
    selected: false,
    // Made here rather than added: see `restoreRemoved`, which keeps a
    // removed row out only where its recording was added to the list again.
    duplicated: true,
  };
  // The saved edit names the row it was taken from; this is a different row.
  if (copy.edit) copy.edit.id = copy.id;
  return copy;
}

// --- クリップを分割 ----------------------------------------------------------
//
// One row made into several, each the same recording with everything but its
// own part cut away: a number of equal parts, one every so long, or one every
// so many bytes. Rows rather than a setting on the output screen, because a
// part is then a row like any other -- it is written under the row's name
// with `_1`, `_2` behind it as a duplicate is (see `outputPath`), it can be
// opened and its ends moved, and a part not wanted is a row deleted.
//
// Where the divisions fall is the engine's to say, off the row's access
// points: see `smartcut_core::divide`.

/// Whether a row can be divided now. Read through, because the divisions are
/// put on its access points and only the walk finds those; and not the one
/// the editor is open on, whose cuts are that window's until it closes.
/// Nor one the window still waits on while the list has moved on to another
/// row (`walkOwedRow`): its cuts are on the outline's clock until the walk
/// lands there, and every part would have been given them (see `duplicate`).
/// Nor one whose ✂ the window still waits on (`cutPendingId`, a row switch
/// waiting for it): the parts went without that cut, and the first part
/// opened again in the wait was the window's visit of the whole row
/// (`editor-stay`), whose report made it the whole recording again.
const divisible = (c) => c.state === "ready" && c !== editing && !c.walkOwed && c.id !== cutPendingId;

/// The last way a row was divided, so that a folder of recordings is
/// divided alike without the box being filled in each time.
const DIVIDE_KEY = "smartcut.divide";
function divideSaved() {
  const d = { rule: "parts", parts: "2", every: "00:10:00", size: "1", unit: "GiB", onPoints: true };
  try {
    return { ...d, ...JSON.parse(localStorage.getItem(DIVIDE_KEY) || "{}") };
  } catch {
    return d;
  }
}

/// `1:30`, `90`, `1:00:00.5` -- as many seconds, or NaN.
function readSpan(text) {
  const parts = String(text).trim().split(":");
  if (parts.length > 3 || parts.some((p) => !/^\d+(\.\d+)?$/.test(p.trim()))) return NaN;
  return parts.reduce((n, p) => n * 60 + Number(p), 0);
}

/// What the box asks for, as the engine takes it, or `{ why }` saying what is
/// wrong with it.
function divideAsked() {
  const rule = el("divide-rule").value;
  const text = el("divide-value").value;
  const onPoints = el("divide-points").checked;
  if (rule === "parts") {
    const n = Number(text);
    if (!Number.isInteger(n) || n < 2 || n > 999) return { why: t("divide.badParts") };
    return { rule, value: n, onPoints };
  }
  if (rule === "every") {
    const secs = readSpan(text);
    // Finite too: four hundred digits read as Infinity, which goes across
    // the wire as `null` and came back as a parser's sentence.
    if (!(secs >= 1) || !Number.isFinite(secs)) return { why: t("divide.badEvery") };
    return { rule, value: secs, onPoints };
  }
  const n = Number(text);
  const unit = el("divide-unit").value === "MiB" ? 2 ** 20 : 2 ** 30;
  // The bytes, not only the number typed: 1e300 GiB is finite and its bytes
  // are not.
  const bytes = Math.round(n * unit);
  if (!(n > 0) || !Number.isFinite(bytes)) return { why: t("divide.badSize") };
  return { rule, value: bytes, onPoints };
}

/// Ask the engine where each row divides, for what the box says now.
/// `[clip, division]` for every row that divides into more than one part.
async function divideAll(rows, asked, token) {
  const out = [];
  for (const clip of rows) {
    // Overtaken by a later question, or the box closed: the rest of the rows
    // would only be asked for an answer nobody will show.
    if (token !== divideToken) break;
    const ranges = rangesOf(clip);
    const d = await invoke("divide_clip", {
      path: clip.path,
      ranges,
      rule: asked.rule,
      value: asked.value,
      onPoints: asked.onPoints,
    });
    out.push([clip, d, JSON.stringify(ranges)]);
  }
  return out;
}

/// Whether a row's ranges have moved since `found` was worked out for it --
/// the editor's OK on it, a walk landing -- so that the places it divides at
/// are about ranges the row no longer has. See `askDivide`'s `ok`.
const divideStale = (found) =>
  found.some(([clip, , ranges]) => clips.includes(clip) && JSON.stringify(rangesOf(clip)) !== ranges);

/// Bumped by every question put to the engine from the box, so an answer
/// that arrives after a later one has been asked is not shown over it.
let divideToken = 0;

/// Say under the fields what pressing 分割 would do.
async function paintDivide(rows) {
  const line = el("divide-preview");
  const go = el("divide-ok");
  const rule = el("divide-rule").value;
  el("divide-unit-box").hidden = rule !== "size";
  el("divide-unit-text").textContent = rule === "parts" ? t("divide.partsUnit") : t("divide.eachUnit");
  const asked = divideAsked();
  const token = ++divideToken;
  go.disabled = true;
  if (asked.why) {
    line.textContent = asked.why;
    return null;
  }
  let found;
  try {
    found = await divideAll(rows, asked, token);
  } catch (e) {
    if (token !== divideToken) return undefined;
    line.textContent = t("divide.failed", { why: engineSays(String(e)) });
    return null;
  }
  // `undefined` for an answer a later question has overtaken: it says
  // nothing about what the box holds now, and must not clear the answer
  // that does (the button was left enabled with nothing behind it).
  if (token !== divideToken) return undefined;
  const splitting = found.filter(([, d]) => d.at.length > 0);
  // The rows that divide, as `divideRows` counts them: one left whole is
  // not a part.
  const parts = splitting.reduce((n, [, d]) => n + d.at.length + 1, 0);
  if (!splitting.length) {
    line.textContent = t("divide.nothing");
    return null;
  }
  const off = found.reduce((n, [, d]) => n + d.off_point, 0);
  const lines = [];
  if (rows.length === 1) {
    const [, d] = found[0];
    lines.push(t("divide.into", { n: d.lengths.length }));
    const shown = d.lengths.slice(0, 8).map((l, i) => {
      const sz = d.sizes[i] > 0 ? t("divide.about", { size: size(d.sizes[i]) }) : "";
      return t("divide.part", { n: i + 1, len: clock(l), size: sz });
    });
    if (d.lengths.length > 8) shown.push("…");
    lines.push(shown.join("\n"));
  } else {
    lines.push(t("divide.intoMany", { m: splitting.length, n: parts }));
  }
  if (off) lines.push(t("divide.offPoint", { n: off }));
  line.textContent = lines.join("\n");
  go.disabled = false;
  return found;
}

/// Put the box up for `rows` and divide them if it is answered.
function askDivide(rows) {
  const box = el("divide");
  const saved = divideSaved();
  const rule = el("divide-rule");
  const field = el("divide-value");
  // Each way of dividing keeps its own number, so switching between them and
  // back does not lose what was typed.
  const typed = { parts: saved.parts, every: saved.every, size: saved.size };
  rule.value = ["parts", "every", "size"].includes(saved.rule) ? saved.rule : "parts";
  field.value = typed[rule.value];
  el("divide-unit").value = saved.unit === "MiB" ? "MiB" : "GiB";
  el("divide-points").checked = saved.onPoints !== false;
  el("divide-what").textContent =
    rows.length === 1 ? clipLabel(rows[0]) : t("divide.clips", { n: rows.length });
  box.hidden = false;
  field.focus();
  field.select();
  let latest = null;
  let timer = null;
  const repaint = (now) => {
    clearTimeout(timer);
    // An answer still on its way is about what the box held before: it must
    // not enable 分割 in the 200 ms before this question is put (a 3 typed
    // and pressed at once divided into the saved 2).
    divideToken++;
    el("divide-ok").disabled = true;
    timer = setTimeout(async () => {
      const found = await paintDivide(rows);
      if (found !== undefined) latest = found;
    }, now ? 0 : 200);
  };
  repaint(true);
  let pressedOut = false;
  const done = () => {
    clearTimeout(timer);
    divideToken++;
    // And a walk of a row with no index the last question set going: the
    // answer would be shown to nobody (`stop_divide`).
    invoke("stop_divide").catch(() => {});
    box.hidden = true;
    box.removeEventListener("mousedown", down);
    box.removeEventListener("click", click);
    box.removeEventListener("keydown", key);
    rule.removeEventListener("change", ruled);
    field.removeEventListener("input", typedIn);
    el("divide-unit").removeEventListener("change", changed);
    el("divide-points").removeEventListener("change", changed);
    el("divide-ok").removeEventListener("click", ok);
    el("divide-cancel").removeEventListener("click", cancel);
  };
  const ok = () => {
    if (!latest || el("divide-ok").disabled) return;
    // Asked again of the ranges the rows have now, and shown, rather than
    // divided by an answer about the ones they had.
    if (divideStale(latest)) {
      latest = null;
      repaint(true);
      return;
    }
    typed[rule.value] = field.value;
    try {
      localStorage.setItem(
        DIVIDE_KEY,
        JSON.stringify({
          rule: rule.value,
          ...typed,
          unit: el("divide-unit").value,
          onPoints: el("divide-points").checked,
        })
      );
    } catch {
      // Remembered or not, the rows are divided.
    }
    const found = latest;
    done();
    divideRows(found);
  };
  const cancel = () => done();
  const ruled = () => {
    field.value = typed[rule.value];
    repaint(true);
  };
  const typedIn = () => {
    typed[rule.value] = field.value;
    repaint(false);
  };
  const changed = () => repaint(true);
  // Closed from the ground only by a press that began there, as the other
  // boxes on this screen are.
  const down = (ev) => {
    pressedOut = ev.target === box;
  };
  const click = (ev) => {
    if (ev.target === box && pressedOut) cancel();
  };
  const key = (ev) => {
    // Not on a button, whose own press Enter is: on キャンセル it divided.
    if (ev.key === "Enter" && !ev.isComposing && !["SELECT", "BUTTON"].includes(ev.target.tagName)) {
      ev.preventDefault();
      ok();
    } else if (ev.key === "Escape") {
      ev.preventDefault();
      ev.stopPropagation();
      cancel();
    }
  };
  box.addEventListener("mousedown", down);
  box.addEventListener("click", click);
  box.addEventListener("keydown", key);
  rule.addEventListener("change", ruled);
  field.addEventListener("input", typedIn);
  el("divide-unit").addEventListener("change", changed);
  el("divide-points").addEventListener("change", changed);
  el("divide-ok").addEventListener("click", ok);
  el("divide-cancel").addEventListener("click", cancel);
}

/// Make each row of `found` into its parts: the row itself is the first, and
/// the rest go in behind it.
///
/// A part is its row's cuts and the rest of the recording cut away besides.
/// A row the editor has been open on keeps the rest of its edit -- its marks,
/// its tracks, its cover -- in every part. One it has not is given its cuts
/// and nothing else, marked as not yet visited (`fresh`), so that its first
/// visit still reads the files beside the recording and still takes the
/// disc's tracks and chapters; see `openPath` in main.js. What was cut away
/// to make the part is kept beside them (`partCuts`), because a Trim line
/// read on that visit replaces the cuts and the part has to stay a part.
///
/// Undone in one go by 分割を元に戻す: see `restoreRemoved`.
function divideRows(found) {
  const made = [];
  let parts = 0;
  let held = null;
  for (const [clip, d] of found) {
    if (!d.at.length || !clips.includes(clip)) continue;
    if (!divisible(clip)) {
      // Taken by the editor while the box was up: said below.
      if (clip.state === "ready") held = held || clip;
      continue;
    }
    const facts = factsOf(clip);
    if (!facts) continue;
    const dur = facts.duration;
    const was = clip.edit ? JSON.parse(JSON.stringify(clip.edit)) : null;
    const had = was ? normalise(was.cuts) : [];
    const fresh = !opened(clip);
    const owed = was && was.fresh && Array.isArray(was.partCuts) ? was.partCuts : [];
    const after = clip.after;
    const rows = [clip];
    for (let k = 1; k <= d.at.length; k++) rows.push(copyRow(clip));
    // Not a row the editor can go back to any more; see `editor-back`.
    leftVisits.delete(clip.id);
    // Everything after a part is cut away to the end: the list's, or the
    // editor's where a visit saw the recording longer than the list has read
    // it yet (`seen`, which every part carries). Cut to the list's alone,
    // that cut ended inside the timeline `seen` says the row was cut on, and
    // the run's read of the grown file did not run it on (`sawMore` in
    // `lastCutOn`): every part but the last was written with the grown tail.
    const seenMore = Number.isFinite(clip.seen) && clip.seen > dur + halfPictureOf(clip) ? clip.seen : -Infinity;
    rows.forEach((row, k) => {
      const away = [];
      if (k > 0) away.push({ a: 0, b: d.at[k - 1] });
      if (k < d.at.length) away.push({ a: d.at[k], b: Math.max(dur, d.at[k], seenMore) });
      const cuts = normalise(had.concat(away));
      if (fresh) {
        row.edit = {
          id: row.id,
          cuts,
          keyframes: [],
          chaptersDue: true,
          fresh: true,
          partCuts: normalise(owed.concat(away)),
          // Which of the cuts the disc's playlist made, which are no
          // chapters (`chaptersFor`) and are what 取消 takes back.
          unplayed: was && Array.isArray(was.unplayed) ? was.unplayed.map((r) => ({ a: r.a, b: r.b })) : undefined,
        };
      } else {
        row.edit = {
          ...JSON.parse(JSON.stringify(was)),
          id: row.id,
          cuts,
          // Opened at the start of the part, nothing selected: the instants
          // saved were the whole recording's.
          playhead: 0,
          selA: 0,
          selB: 0,
          selGone: true,
        };
      }
      row.reencode = null;
      row.posterSig = null;
      // What follows the row follows its last part: kept on every one, its
      // dissolve into the next recording was laid between the parts as well,
      // and a joined file lost that many seconds at each of them.
      if (k < d.at.length) row.after = null;
    });
    clips.splice(clips.indexOf(clip) + 1, 0, ...rows.slice(1));
    // With the length it had then, which 分割を元に戻す runs that edit's
    // last cut on from (`undivide`), and the end of the editor's timeline
    // that edit was made on (`seen`), which goes back with it.
    made.push({ clip, edit: was, rows: rows.slice(1), reencode: clip.reencode, length: dur, seen: clip.seen, after });
    parts += rows.length;
  }
  if (!made.length) {
    if (held) sayNote("list.divideHeld", { name: clipLabel(held) });
    return;
  }
  removed.push({ divided: made });
  if (removed.length > REMOVED_KEPT) removed.shift();
  clips.forEach((c) => (c.selected = false));
  for (const m of made) [m.clip, ...m.rows].forEach((c) => (c.selected = true));
  anchor = clips.indexOf(made[0].clip);
  renderList();
  made[0].clip.row.scrollIntoView({ block: "nearest" });
  posterInTurn(made.flatMap((m) => [m.clip, ...m.rows]));
  if (held) sayNote("list.divideHeld", { name: clipLabel(held) });
  else sayNote("list.divided", { m: made.length, n: parts });
  pump();
}

/// The pictures of `rows`, one after another rather than all at once.
///
/// Each one not open in the editor loads its recording's whole index off
/// the disc, thumbnails and all -- tens of megabytes for half an hour -- and
/// a division can make hundreds of parts of one recording: asked together,
/// that was hundreds of copies of the one index in memory at once.
async function posterInTurn(rows) {
  // Past a row that has left the list since, a division undone half way.
  for (const c of rows) if (clips.includes(c)) await refreshPoster(c);
}

/// Put a division back: the parts after the first go, and the first gets
/// the edit it had before.
///
/// Parts deleted since are simply not there to take out; a part the editor
/// is open on is the one thing that stops it, since that window holds the
/// part's cuts and would hand them back when it closes.
async function undivide(taken) {
  const all = taken.divided.flatMap((m) => [m.clip, ...m.rows]);
  // Nor one the window still waits on while the list has moved on to
  // another row (`walkOwedRow`): its report as the walk lands comes after,
  // and on the first part it was taken as that row's edit -- the part's
  // cuts over the edit put back, the row the first part again. Nor one
  // whose ✂ it waits on, for the same reason (`divisible`).
  if ((editing && all.includes(editing)) || all.some((c) => c.walkOwed || c.id === cutPendingId)) {
    removed.push(taken);
    sayNote("list.undivideEditing");
    return;
  }
  // Nor while a run is writing them: the run took the parts as they stood.
  if (exporting || starting) {
    removed.push(taken);
    sayNote("list.undivideBusy");
    return;
  }
  const gone = new Set(taken.divided.flatMap((m) => m.rows));
  // Nor are these; see `editor-back`.
  for (const c of all) leftVisits.delete(c.id);
  // A part being read or detected has a pass behind it that would go on
  // with nothing listed against it, holding its lane: stopped as `remove`
  // stops one.
  const stops = lanesOn(clips.filter((c) => gone.has(c)));
  clips = clips.filter((c) => !gone.has(c));
  for (const m of taken.divided) {
    m.clip.edit = m.edit;
    m.clip.after = m.after;
    // And the end of the timeline it was made on, as キャンセル puts a
    // visit's back (`putBack`): left at part 1's visit's -- longer, on a
    // recording grown since -- the read of that visit landing after this
    // took the edit's cut to the end the row had for one made inside a
    // longer timeline (`sawMore` in `lastCutOn`), and the grown tail was
    // written under it.
    m.clip.seen = m.seen;
    // Nor the end part 1's visit left on it for the list's walk
    // (`cutFromBack`): a project saved now wrote that as this edit's end.
    m.clip.cutFrom = undefined;
    m.clip.reencode = m.reencode;
    m.clip.posterSig = null;
    // Its last cut, where it ran to the end the row had when it was divided
    // and the row has been read again longer since (a recording still being
    // written, `walkAgain`): run on, as the parts' were and as the row's own
    // would have been (`lastCutOn`). Put back at the old end on a row read
    // to the new one, the grown tail was written under a cut to the end.
    if (m.clip.info && Number.isFinite(m.length)) {
      lastCutOn(m.clip, m.length, m.clip.info.duration, m.seen);
      // And, on a part nobody has opened (a row divided twice, put back
      // once), what it cuts away to stay a part (`partCuts`), which its
      // first visit merges a Trim line with: left at the old end, the merge
      // gave the part the grown tail too.
      const e = m.clip.edit;
      if (e && e.fresh && Array.isArray(e.partCuts)) {
        const part = { edit: { cuts: e.partCuts }, info: m.clip.info };
        if (lastCutOn(part, m.length, m.clip.info.duration)) e.partCuts = part.edit.cuts;
      }
    }
  }
  clips.forEach((c) => (c.selected = false));
  const back = taken.divided.map((m) => m.clip).filter((c) => clips.includes(c));
  back.forEach((c) => (c.selected = true));
  anchor = back.length ? clips.indexOf(back[0]) : -1;
  renderList();
  posterInTurn(back);
  sayNote("list.undivided", { n: back.length });
  paintQueueNote();
  for (const lane of stops) await invoke("stop_batch", { lane });
  pump();
}

function selectAll() {
  clips.forEach((c) => (c.selected = true));
  anchor = 0;
  paintList();
}

/// What 削除を元に戻す can put back, newest last: one entry per removal, each
/// the rows it took and where they stood.
///
/// Only removals from the list, and only as the list stood: a row comes back
/// with its cuts, its detections and its name, which is what somebody who
/// pressed Delete on the wrong row has lost. Nothing else here is undone --
/// that is what was asked for, and a list's other acts (a move, a rename, a
/// duplicate) are each one press to take back by hand. Emptied when the list
/// is replaced, because a row from the last project put back into this one
/// is not a mistake undone but a new one made.
let removed = [];
const REMOVED_KEPT = 20;

/// The lanes that have a pass running on one of `rows`.
const lanesOn = (rows) =>
  [
    ["walk", (c) => c.state === "indexing"],
    ["pics", (c) => c.pics === "running"],
    ["cm", (c) => c.cmState === "running"],
    ["blank", (c) => c.blankState === "running"],
    ["quiet", (c) => c.quietState === "running"],
  ]
    .filter(([, on]) => rows.some(on))
    .map(([lane]) => lane);

async function remove(doomed, { undoable = true } = {}) {
  // Asked first where a row still owes the editor its walk (`walkOwedRow`):
  // the one the window is on goes with the window, whose walk stops, so its
  // cuts never reach the clock the walk settles -- and 削除を元に戻す put
  // them back on the outline's, past every join as far before the pictures
  // cut as the overlap was long. Taken out anyway, it is kept for that as
  // the visit found it (what キャンセル gives back), which the question says.
  const owedOut = undoable ? walkOwedRow(doomed) : null;
  if (owedOut) {
    const go = await dialog.ask(t("list.removeWalkOwed", { name: clipLabel(owedOut) }), {
      title: t("list.removeWalkOwedTitle"),
      kind: "warning",
    });
    if (!go) return;
    doomed = doomed.filter((c) => clips.includes(c));
    // Every row of these that still owes it, not only the one the window
    // is on: a row the list has moved on from while the window waits on its
    // walk (`switchAsked` in main.js) holds its last report, cut on the
    // outline's clock, and its visit's start is in `leftVisits`. Kept as it
    // was, キャンセル in the window -- which no longer finds the row --
    // left that cut on the row, and 削除を元に戻す put it back on that clock.
    for (const c of doomed) {
      if (!c.walkOwed) continue;
      const visit = c === editing ? { before, editedBefore, seenBefore, owedBack } : leftVisits.get(c.id);
      if (!visit) continue;
      c.edit = visit.before;
      c.edited = visit.editedBefore;
      c.seen = visit.seenBefore;
      c.cutFrom = undefined;
      // And the end the visit took off it (`cutFrom`: a saved cut to the
      // end), handed back as for the row on screen (`cutFromBack(leaving)`
      // below): left with the visit, the row came back from 削除を元に戻す
      // with that cut at its old end and the grown tail was written.
      if (c !== editing) cutFromBack(c, visit.cutFrom, true);
      // And the commercial answer, where a finding landed on that visit
      // with nothing before it to go back to (`owedBack`), as キャンセル
      // puts it back (`putBack`): the finding went with the edit, and the
      // row came back saying "done" and greying the pass over a timeline
      // with none of its marks.
      const owed = visit.owedBack;
      const rebooked = c.cmState === "queued" || c.cmState === "running";
      // A row put back before the landing and taken out again, on which the
      // lane landed an answer in between (`runCm`): that answer is newer
      // than both the visit's finding and the one from before it, and is
      // kept -- over it, the landing put the visit's finding back and the
      // lane's was lost.
      if (c !== editing && c.cmTaken && c.cmTaken.newer) continue;
      if (!visit.before && owed && owed.id === c.id && !rebooked) {
        // A row the window still waits on (not the one it is on, which goes
        // with the window) reports once its walk lands, and that report is
        // the whole visit, the finding's marks in it: the answer it took is
        // kept for it (`editor-state`, the row taken out). Only the first
        // time: a row put back by 削除を元に戻す before the landing and
        // taken out again already holds that answer, and the row's is by now
        // the one from before the visit -- kept over it, the landing put the
        // finding's marks on a row saying they were still owed, as before.
        if (c !== editing && !c.cmTaken) {
          c.cmTaken = {
            state: c.cmState,
            phase: c.cmPhase,
            inserts: c.cmInserts,
            pending: c.cmPending,
            nothing: c.cmNothingOwed,
            source: c.cmSource,
          };
        }
        c.cmState = owed.state;
        c.cmPhase = owed.phase;
        c.cmInserts = owed.inserts;
        c.cmPending = owed.pending;
        c.cmNothingOwed = owed.nothing;
        c.cmSource = owed.source;
      }
    }
  }
  const gone = new Set(doomed.map((c) => c.id));
  // Which passes to stop and whether the editor goes, settled now, before the
  // first round trip. Asked after one, a Ctrl+Z that landed in the meantime
  // had already put the rows back as 待ち: the pass behind them was never
  // stopped and went on reading under a row that said it was waiting, and
  // the editor was closed on a row that was back in the list.
  const stops = lanesOn(doomed);
  const leaving = editing && gone.has(editing.id) ? editing : null;
  let taken = null;
  if (undoable) {
    const rows = clips.map((clip, at) => ({ clip, at })).filter((e) => gone.has(e.clip.id));
    if (rows.length) {
      // What else a row coming back has to be checked against: the question
      // its detections answered, the language its sentences are in, the
      // first id handed out after it went, and whether the lanes were
      // stopped by hand -- which emptying the list lets go of below.
      taken = {
        rows,
        asked: JSON.stringify(flatAsk()),
        lang: currentLang(),
        since: nextId,
        // Whether the lanes were to stay stopped once this settles: now,
        // or when the run that is writing ends.
        held: exporting || starting ? heldBeforeRun && !resumeAfterRun : paused,
      };
      // Not kept: the row is drawn afresh when it comes back, and the
      // re-encode shots and the glance are worked out again when asked for.
      // Held here they were megabytes a 全削除, twenty times over.
      for (const { clip } of rows) {
        clip.row = null;
        clip.reencode = null;
        if (clip.poster) clip.glance = null;
      }
      removed.push(taken);
      if (removed.length > REMOVED_KEPT) removed.shift();
    }
  } else {
    removed = [];
  }
  // Out of the list before anything is asked of the other side.
  //
  // The rows used to go after the passes had been told to stop, and every one
  // of those is a trip over the wire and back. They are answered as fast as
  // anything here is -- a counter is raised, and the pass reads it when it
  // next comes up for air -- but "as fast as anything here is" is not the same
  // as "before the next press", and while the list is reading a folder of
  // recordings it is not close. So a row being read stayed where it was for
  // as long as the round trip took, with the cross still under the pointer,
  // and a second press in that time was a press on the row that was already
  // going: it deleted nothing of its own, and the two presses together were a
  // `dblclick` on a row that then went. The editor came up on a recording the
  // list no longer had, and closing it with キャンセル looked like the cancel
  // had deleted the row. Nothing about the list's own bookkeeping needs the
  // passes to have heard first, so it does not wait for them: a press takes a
  // row out while the finger is still on the button, and every press after it
  // is about a row that is still there.
  clips = clips.filter((c) => !gone.has(c.id));
  // The rows keep their `leftVisits` entries. One put back by 削除を元に戻す
  // comes back as it went, so the visit still on screen -- the row before an
  // open that hangs -- is still its visit: a cut made there after the undo and
  // OK are kept, and Escape+破棄 puts it back as the visit found it. One not
  // put back is not found by `byId`, which is all `editor-back` and
  // `editor-cancel` need to pass over it.
  anchor = -1;
  renderList();
  // The line above the list named what the lanes were on, and a row taken
  // out is not being read whatever the pass behind it is still doing.
  paintQueueNote();
  // An empty list has nothing to stop or to resume. Left stood aside, the
  // next file added sat at 解析待ち with nothing on screen saying why, and
  // the sentence about 解析を再開 stayed up over a list with nothing in it.
  if (!clips.length) {
    // Including 中止しています…: `resumeLanes` lets go of the stop, so the
    // pass that comes back after it has no sentence left to replace it with.
    sticky = "";
    resumeLanes();
    paintQueueNote();
  }
  // Said after the line above has been cleared for an empty list, which is
  // where 全削除 leaves it and where the way back matters most.
  if (taken) sayNote("list.removed", { n: taken.rows.length });
  // And now the passes. A clip being read right now has one behind it that
  // has to be told to stop, or it would go on reading a file nothing is
  // listed against. Only the lanes that are on one of these clips: the others
  // are working on clips that are staying, and the lanes are stopped apart
  // for that reason. Before `pump`, which is what starts the next pass --
  // a stop raised after that would put the new one down with the old.
  for (const lane of stops) await invoke("stop_batch", { lane });
  // The editor is open on a recording that is no longer in the list, so the
  // window it is in has nothing left to be about -- unless it is back in the
  // list by now, or the window is on another row.
  if (leaving && editing === leaving && !clips.includes(leaving)) {
    // Except where the window never got there: it still waits on the walk
    // of the row before (cut by hand while walked, `walkOwedRow`), and this
    // row was only the one asked for next. Closed, the window took that
    // walk with it, and the row it waited on kept its cuts on the outline's
    // clock owing nothing -- an overlap cat was written without other
    // pictures than the ones cut. The window stays on that row instead, as
    // when it is double-clicked again in the wait (`editor-stay`).
    // And where it waits on a ✂ on that row (`editor-cutting`, a row switch
    // waiting for it): closed, the window took the Del with it.
    const stay = clips.find((c) => (c.walkOwed || c.id === cutPendingId) && leftVisits.has(c.id));
    // Its last cut, as the visit's end would leave it (`cutFromBack`), for
    // 削除を元に戻す to put back: taken out with the window, it came back
    // with the end it was saved with forgotten and its tail was written.
    const from = cutBefore;
    cutBefore = undefined;
    if (stay) {
      await edit(stay);
      cutFromBack(leaving, from, true);
    } else {
      const visit = { before, editedBefore, seenBefore, owedBack, playsOwed: !!leaving.playsOwed, cutFrom: from };
      editing = null;
      before = null;
      cutFromBack(leaving, from, true);
      // A ✂ on it still asking the stage (`editor-cutting`) lands first, onto
      // the row 削除を元に戻す holds (`editor-state`): the window closed at
      // once, the row came back without that Del. Within the bound a save
      // gives it, the lanes going on meanwhile, and not where the walk is
      // owed, whose cuts the question above has said are given up.
      //
      // Or one on the row before it, taken out with it or just before: the
      // window waits on that ✂ to come to this row, and has never been on
      // this one. That row's visit is in `leftVisits` already.
      const cut = !undoable ? null : cutPendingId === leaving.id ? leaving : removedRow(cutPendingId);
      if (cut && !cut.walkOwed && (cut === leaving || leftVisits.has(cut.id))) {
        if (cut === leaving) leftVisits.set(leaving.id, visit);
        const saved = leftVisits.get(cut.id).cutFrom;
        closingOn = cut;
        pump();
        const until = Date.now() + 11000;
        const was = cut.edit;
        await cutLandedNow(() => Date.now() > until);
        if (closingOn === cut) closingOn = null;
        // The end it was saved with, judged by the edit that landed.
        if (cut.edit !== was && cut !== editing) {
          cut.cutFrom = undefined;
          cutFromBack(cut, saved, true);
        }
      }
      // Unless a row was opened in it during that wait.
      if (editing === null) await invoke("close_editor");
    }
  }
  pump();
}

/// Put the last removal back, each row where it stood.
///
/// Where it stood is its place in the list as it was then, which the rows
/// that have come and gone since may have moved. Put back in the order they
/// were in, lowest first, each at the smaller of its old place and the end:
/// rows taken from the middle go back between the same neighbours when
/// nothing else has changed, and in the same order among themselves when
/// something has.
///
/// A pass that was reading one of them was stopped by the removal and
/// answered nothing, so a row that went while being read comes back waiting
/// to be read again, as a duplicate does. The editor was closed on it and
/// stays closed.
///
/// A row whose recording has been added to the list again since stays out:
/// two rows of one file that nobody duplicated is the recording written
/// twice. And a row comes back to the list as it is now rather than as it
/// was: a detection made under other settings is asked again, the sentences
/// are said in the language in force, and a stop that emptying the list let
/// go of is put back.
function restoreRemoved() {
  const taken = removed.pop();
  if (!taken) return;
  if (taken.divided) {
    undivide(taken);
    return;
  }
  const back = (state) => (state === "running" ? "queued" : state);
  const wasEmpty = !clips.length;
  const again = (clip) =>
    clips.some((c) => c.path === clip.path && c.id >= taken.since && !c.duplicated);
  const clash = taken.rows.filter((e) => again(e.clip));
  const rows = taken.rows.filter((e) => !again(e.clip));
  const asked = JSON.stringify(flatAsk()) !== taken.asked;
  const relang = currentLang() !== taken.lang;
  // Nothing coming back leaves the selection alone.
  if (rows.length) clips.forEach((c) => (c.selected = false));
  for (const { clip, at } of rows.slice().sort((a, b) => a.at - b.at)) {
    clip.state = clip.state === "indexing" ? "queued" : clip.state;
    clip.pics = back(clip.pics);
    clip.cmState = back(clip.cmState);
    clip.blankState = back(clip.blankState);
    clip.quietState = back(clip.quietState);
    if (asked) {
      for (const which of ["blank", "quiet"]) {
        if (clip[`${which}State`] === "done") forgetFlatRow(clip, which);
        if (clip[`${which}State`] === "queued") forgetBooked(clip, which);
      }
    }
    if (relang) relocaliseRow(clip);
    clip.selected = true;
    clips.splice(Math.min(at, clips.length), 0, clip);
    // A disc row taken out while the editor was on it, before that visit's
    // walk had cut what the playlist leaves out: the window went with it,
    // and nothing else comes back to cut them.
    takePlays(clip);
  }
  // Emptying the list let go of a 解析を中止, which is not something the
  // rows coming back asked for.
  //
  // Put back into whichever state holds it now: the run that is writing, if
  // there is one, since it is what lets the lanes go when it ends; the lanes
  // themselves otherwise -- still 中止しています… if a pass is winding down,
  // or the button read 解析を中止 over lanes it said were stopped.
  if (wasEmpty && taken.held && rows.length) {
    if (exporting || starting) resumeAfterRun = false;
    else {
      paused = true;
      stopping = running();
    }
  }
  anchor = rows.length ? clips.indexOf(rows[0].clip) : -1;
  if (clash.length) {
    sayNote("list.restoreClash", { names: clash.map((e) => clipLabel(e.clip)).join(t("sep")) });
  } else if (stopping) {
    sayNote("list.stopping");
  } else if (paused && !exporting && !starting) {
    sayNote(queuedWork() ? "list.stopped" : "list.stoppedAll");
  } else if (sticky === t("list.removed", { n: taken.rows.length })) {
    // The sentence the removal left, which is no longer true. Anything else
    // on the line -- an error from before -- is left standing.
    note("");
  }
  renderList();
  rows[0]?.clip.row?.scrollIntoView({ block: "nearest" });
  // What a detection in the editor left in the cache, and what one asked
  // again above finds there: a row the editor was open on went before the
  // editor's closing could read it for the row.
  for (const { clip } of rows) {
    if (clip.blankState !== "done" || clip.quietState !== "done") restoreFlat(clip);
  }
  // A row taken out before its first look came in -- a folder added and
  // emptied straight away -- would otherwise stand without a picture until
  // its lane came round to it.
  if (rows.length) fillFirstLook();
  pump();
}

el("select-all").addEventListener("click", selectAll);
el("undo-remove").addEventListener("click", restoreRemoved);
el("remove-clip").addEventListener("click", () => remove(selected()));
el("remove-all").addEventListener("click", () => remove(clips.slice()));
el("edit-clip").addEventListener("click", () => selected()[0] && edit(selected()[0]));
el("duplicate-clip").addEventListener("click", () => duplicate(selected()));
el("divide-clip").addEventListener("click", () => {
  const rows = selected().filter(divisible);
  if (rows.length && clipActions().divide) askDivide(rows);
});
el("detect-selected").addEventListener("click", () => detectSelected());
el("detect-blank-selected").addEventListener("click", () => detectFlatSelected("blank"));
el("detect-quiet-selected").addEventListener("click", () => detectFlatSelected("quiet"));
el("stop-batch").addEventListener("click", async () => {
  if (paused) {
    resumeLanes();
    note("");
    pump();
    return;
  }
  paused = true;
  stopping = true;
  sayNote("list.stopping");
  paintButtons();
  await invoke("stop_batch", { lane: null });
  // Said when the last pass has given up, which may be now.
  stopSettled();
});

function move(dir) {
  const anchored = clips[anchor];
  const order = dir < 0 ? clips.map((_, i) => i) : clips.map((_, i) => clips.length - 1 - i);
  for (const i of order) {
    const j = i + dir;
    if (!clips[i].selected || j < 0 || j >= clips.length || clips[j].selected) continue;
    [clips[i], clips[j]] = [clips[j], clips[i]];
  }
  followAnchor(anchored);
  renderList();
}

/// The instant the editor set as a clip's cover, or null. Not `posterOf`,
/// which is the row's own picture in the list.
const coverAt = (clip) =>
  clip.edit && Number.isFinite(clip.edit.poster) ? clip.edit.poster : null;

/// The cover's instant as the editor shows it: in the output, after the
/// cuts, or ✂ when a cut has taken that picture (it is still carried).
function coverLabel(clip) {
  const at = coverAt(clip);
  const keeps = keepsOf(clip);
  if (!keeps.length) return fmt(at);
  const o = srcToOut(keeps, at);
  return o === null ? "✂" : fmt(o);
}

/// Keep the Shift-click and arrow-key anchor on the row it was on, after the
/// rows have been moved about under it.
function followAnchor(row) {
  const at = row ? clips.indexOf(row) : -1;
  if (at >= 0) anchor = at;
}
el("move-up").addEventListener("click", () => move(-1));
el("move-down").addEventListener("click", () => move(1));

// --- 名前の変更 ----------------------------------------------------------
//
// A row is named after the file it came off, and for a broadcast recording
// that name carries the date, the channel and the episode -- everything you
// would need to find it again, which is why it is kept. It is not always the
// name the *cut* wants: twelve recordings that are about to be twelve episodes
// of one thing are a list whose useful names are 第1話 … 第12話, and nothing in
// any of the files says so.
//
// So the name can be typed over, in the row itself rather than in a dialog:
// F2 and a field where the name already is, which is what a file manager does
// and where the eye already is. What is typed is the row's name everywhere the
// row is named -- the list, the quick properties, the cut editor's header, the
// file a cut of it is written to, and the programme on a disc's index unless
// the output screen has been told otherwise.

/// The row being renamed and the field it is being renamed in, or null.
let renaming = null;

/// Put a field over a row's name, with the name in it.
///
/// The row's own `.nm` line is hidden rather than replaced: it is what
/// `paintRow` writes to, and a repaint arriving mid-rename -- the walk
/// finishes, a detection reports -- must not have to know this is going on.
function startRename(clip) {
  if (!clip.row) return;
  // Whatever was being renamed is settled first. Two fields open at once is
  // two answers, and the one being left is the one somebody has finished with.
  endRename(true);
  const line = clip.row.querySelector(".nm");
  if (!line) return;
  const field = document.createElement("input");
  field.type = "text";
  field.className = "rename";
  field.spellcheck = false;
  // The name alone. What the row *shows* can carry a copy number as well --
  // `録画.ts（2）` -- and that is the list telling two rows on one recording
  // apart, not part of what either of them is called.
  field.value = clipName(clip);
  line.hidden = true;
  line.parentNode.insertBefore(field, line);
  renaming = { clip, field };
  // The row may have been reached with the arrow keys, from off the screen.
  clip.row.scrollIntoView({ block: "nearest" });
  field.focus();
  field.select();
  // A press in the field is not a press on the row: the row would take it as
  // the beginning of a drag, and the double click that selects a word in it
  // would open the cut editor.
  for (const kind of ["mousedown", "dblclick", "click"]) {
    field.addEventListener(kind, (ev) => ev.stopPropagation());
  }
  field.addEventListener("keydown", (ev) => {
    // The input method's own keys, as in the editor's frame box: Enter
    // settles what is being converted and Esc throws the conversion away.
    // Taken here, a name typed in Japanese was ended at its first converted
    // word, and an Esc that only meant to drop a conversion dropped the
    // whole rename.
    if (ev.isComposing || ev.keyCode === 229) {
      ev.stopPropagation();
      return;
    }
    if (ev.key === "Enter") {
      ev.preventDefault();
      endRename(true);
    } else if (ev.key === "Escape") {
      ev.preventDefault();
      endRename(false);
    }
    // Everything else is typing, and it stops here: the list's own keys are on
    // the window, where Delete would take the row out from under the field.
    ev.stopPropagation();
  });
  // Clicking away keeps it. The other way round -- a name thrown away by a
  // click that landed somewhere else -- is the one outcome that loses work.
  field.addEventListener("blur", () => endRename(true));
}

/// Take the field away, keeping what is in it or not.
///
/// A name that is empty, or that is the one the row arrived with, is not a
/// rename: it is `renamed` being null again. So emptying the field undoes the
/// rename rather than settling on a row called nothing.
function endRename(keep) {
  if (!renaming) return;
  const { clip, field } = renaming;
  // Let go of before the field does, because taking a focused field out of the
  // page is a blur arriving straight back in here.
  renaming = null;
  const typed = keep ? field.value.trim() : null;
  field.remove();
  const line = clip.row && clip.row.querySelector(".nm");
  if (line) line.hidden = false;
  if (typed === null) return;
  const was = clip.renamed;
  clip.renamed = typed && typed !== clip.name ? typed : null;
  if (clip.renamed === was) return;
  paintRow(clip);
  paintProps();
  // A name is half of what a cut is written as, so both output screens were
  // showing the old one.
  renderOutset();
  renderOutScreen();
  // And the cut editor, if this row is open in it: the name is in its title
  // bar and on its own header, and neither is something that window can work
  // out for itself.
  if (clip === editing) {
    invoke("retitle_editor", { title: t("editor.windowTitle", { clip: clipLabel(clip) }) });
  }
  // Its header names the row whose recording is up, which while the next
  // row's open is still waiting (a hang over a share) is the row before it,
  // not `editing`: only the editor knows which (`shownId`), and it takes the
  // name for the row it shows or the one on its way in and nothing else.
  if (editing !== null && emit) emit("clip-renamed", { id: clip.id, name: clipName(clip) });
  touch();
}

/// Rename whatever single row is selected. What F2, the button down the side
/// and the item on the right button's menu all come to.
function renameSelected() {
  const one = selected();
  if (one.length === 1) startRename(one[0]);
}

el("rename-clip").addEventListener("click", renameSelected);

// --- the menu on the right button ---------------------------------------
//
// The clip commands again, under the pointer instead of down the side. Only
// the ones that are about a clip: ファイルを追加, 全選択, 全削除 and
// 解析を中止 are about the list or about the program, and a row is not what
// they would be answering.
//
// Each item does exactly what the button of the same name does, by calling
// the same function -- there is no second version of 複製 or of 削除 here to
// drift away from the first.

const rowMenu = el("row-menu");

// A declaration rather than a `const`, because `show` and `renderList` are
// above this and both put the menu away.
function closeRowMenu() {
  rowMenu.hidden = true;
}

/// Put the menu up at the pointer, greyed to what the selection allows.
function openRowMenu(x, y) {
  const can = clipActions();
  el("row-edit").disabled = !can.edit;
  el("row-rename").disabled = !can.rename;
  el("row-duplicate").disabled = !can.duplicate;
  el("row-divide").disabled = !can.divide;
  el("row-detect").disabled = !can.detect;
  el("row-undetect").disabled = !can.undetect;
  el("row-undetect-blank").disabled = !can.undetectBlank;
  el("row-undetect-quiet").disabled = !can.undetectQuiet;
  el("row-detect-blank").disabled = !can.detectBlank;
  el("row-detect-quiet").disabled = !can.detectQuiet;
  el("row-up").disabled = !can.move;
  el("row-down").disabled = !can.move;
  el("row-info").disabled = selected().length !== 1;
  el("row-remove").disabled = !can.remove;
  // The one in the corner is a menu too, and two menus standing at once is
  // one of them left over from a click that was meant for something else.
  showMenu(false);
  rowMenu.style.left = `${x}px`;
  rowMenu.style.top = `${y}px`;
  rowMenu.hidden = false;
  // Measured only now: a menu is as wide as its longest label, and the
  // labels are not in it until the language is. Held inside the window on
  // both axes, so a right click near the bottom edge does not open a menu
  // whose last item is off the screen.
  const box = rowMenu.getBoundingClientRect();
  const left = Math.max(0, Math.min(x, window.innerWidth - box.width - 2));
  const top = Math.max(0, Math.min(y, window.innerHeight - box.height - 2));
  rowMenu.style.left = `${left}px`;
  rowMenu.style.top = `${top}px`;
}

el("row-edit").addEventListener("click", () => {
  closeRowMenu();
  const one = selected();
  if (one.length === 1) edit(one[0]);
});
el("row-rename").addEventListener("click", () => {
  closeRowMenu();
  renameSelected();
});
el("row-duplicate").addEventListener("click", () => {
  closeRowMenu();
  duplicate(selected());
});
el("row-divide").addEventListener("click", () => {
  closeRowMenu();
  const rows = selected().filter(divisible);
  if (rows.length && clipActions().divide) askDivide(rows);
});
el("row-detect").addEventListener("click", () => {
  closeRowMenu();
  detectSelected();
});
el("row-undetect").addEventListener("click", () => {
  closeRowMenu();
  undetectSelected("cm");
});
el("row-undetect-blank").addEventListener("click", () => {
  closeRowMenu();
  undetectSelected("blank");
});
el("row-undetect-quiet").addEventListener("click", () => {
  closeRowMenu();
  undetectSelected("quiet");
});
el("row-detect-blank").addEventListener("click", () => {
  closeRowMenu();
  detectFlatSelected("blank");
});
el("row-detect-quiet").addEventListener("click", () => {
  closeRowMenu();
  detectFlatSelected("quiet");
});
el("row-up").addEventListener("click", () => {
  closeRowMenu();
  move(-1);
});
el("row-down").addEventListener("click", () => {
  closeRowMenu();
  move(1);
});
el("row-remove").addEventListener("click", () => {
  closeRowMenu();
  remove(selected());
});
el("row-info").addEventListener("click", () => {
  closeRowMenu();
  const one = selected();
  if (one.length === 1) showMediaInfo(one[0]);
});

// A press anywhere else shuts it -- `mousedown` rather than `click`, because
// the press that opened this one was a right button and a right button
// elsewhere is a click that never arrives. Not on the menu itself: hiding it
// under the finger would take the button out from under the click that was
// about to land on it.
window.addEventListener("mousedown", (ev) => {
  if (!ev.target.closest("#row-menu")) closeRowMenu();
});
window.addEventListener("wheel", closeRowMenu, true);
window.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") closeRowMenu();
});

// --- 並べ替え（ドラッグ） -----------------------------------------------
//
// Rows are carried with plain mouse events rather than with HTML5 drag and
// drop. Tauri takes the window's drags before the page sees them -- that is
// what carries the file drop above -- so a `dragstart` inside the page is not
// something to build on. It suits the two kinds of drop being different
// things anyway: files arrive from outside, rows only ever move about inside,
// and neither can be mistaken for the other.
//
// What is carried is the selection, so the press that would pick one row may
// also be the start of carrying five. That is why a press on a row that is
// already selected leaves the selection alone until the button comes up:
// collapsing to the one row on the way down would drop the other four out of
// the drag before it began.

/// The button is down on a row, and it is not (yet) a drag.
let press = null;
/// The drag proper: which rows are being carried, and where they would land.
let drag = null;
/// How far the pointer travels before a press becomes a drag. Enough that a
/// click is still a click under an unsteady hand.
const SLOP = 4;

function pressRow(clip, ev) {
  // The right button's selection belongs to the menu it is opening -- see the
  // `contextmenu` handler on the row -- and settling it here on the way down
  // would collapse the very selection that menu is about. A middle click is
  // not a selection at all.
  if (ev.button !== 0) return;
  const plain = !ev.shiftKey && !ev.ctrlKey && !ev.metaKey;
  press = { clip, x: ev.clientX, y: ev.clientY, collapse: clip.selected && plain };
  if (!press.collapse) pick(clip, ev);
}

/// Where the pointer would put the rows: an index into `clips` counted the
/// way an insertion is -- 0 above the first row, `clips.length` below the
/// last. The half-way line of a row is the point it changes at, so the rows
/// part where the pointer already is rather than where it has been.
function dropAt(y) {
  for (let i = 0; i < clips.length; i++) {
    const row = clips[i].row;
    if (!row) continue;
    const r = row.getBoundingClientRect();
    if (y < r.top + r.height / 2) return i;
  }
  return clips.length;
}

/// The carried rows dimmed, and a line where they would land. Drawn on the
/// rows themselves rather than as a floating marker: the line belongs to the
/// gap between two rows, and the gap is only ever a row's edge.
function paintDrag() {
  clips.forEach((c, i) => {
    if (!c.row) return;
    c.row.classList.toggle("dragging", !!drag && drag.ids.has(c.id));
    c.row.classList.toggle("dropbefore", !!drag && drag.at === i);
    c.row.classList.toggle(
      "dropafter",
      !!drag && drag.at === clips.length && i === clips.length - 1
    );
  });
}

function startDrag() {
  const held = press.clip.selected ? selected() : [press.clip];
  drag = { ids: new Set(held.map((c) => c.id)), at: clips.indexOf(press.clip), y: press.y };
  el("droptarget").classList.add("reordering");
  paintDrag();
  requestAnimationFrame(edgeScroll);
}

/// Reaching the ends of a long list without letting go: while the pointer is
/// held near the top or bottom of the list, the list comes to it.
function edgeScroll() {
  if (!drag) return;
  const wrap = el("droptarget");
  const r = wrap.getBoundingClientRect();
  const EDGE = 28;
  const over = Math.min(drag.y - (r.top + EDGE), 0) || Math.max(drag.y - (r.bottom - EDGE), 0);
  if (over) {
    const was = wrap.scrollTop;
    wrap.scrollTop += Math.max(-EDGE, Math.min(EDGE, over)) * 0.5;
    if (wrap.scrollTop !== was) {
      drag.at = dropAt(drag.y);
      paintDrag();
    }
  }
  requestAnimationFrame(edgeScroll);
}

/// Let go of the rows without moving them. Leaves the list as it was; the
/// classes go with the repaint.
function clearDrag() {
  press = null;
  if (!drag) return;
  drag = null;
  el("droptarget").classList.remove("reordering");
  paintDrag();
}

/// Take the carried rows out of the list and put them back in at the drop,
/// keeping the order they were in. The index counted rows that are being
/// carried, so what it means once they are out is however many of the rows
/// left were above it.
function endDrag() {
  const { ids, at } = drag;
  const held = clips.filter((c) => ids.has(c.id));
  const rest = clips.filter((c) => !ids.has(c.id));
  const above = clips.slice(0, at).filter((c) => !ids.has(c.id)).length;
  const anchored = clips[anchor];
  clips = [...rest.slice(0, above), ...held, ...rest.slice(above)];
  followAnchor(anchored);
  clearDrag();
  renderList();
}

window.addEventListener("mousemove", (ev) => {
  if (!press && !drag) return;
  if (!drag) {
    if (Math.abs(ev.clientX - press.x) + Math.abs(ev.clientY - press.y) < SLOP) return;
    startDrag();
  }
  drag.y = ev.clientY;
  drag.at = dropAt(ev.clientY);
  paintDrag();
});

window.addEventListener("mouseup", () => {
  if (drag) endDrag();
  // A press that never travelled: the selection it was holding open now
  // settles onto the one row, which is what a plain click has always meant.
  else if (press && press.collapse) pick(press.clip, {});
  press = null;
});

// Escape puts them back, and the pointer leaving the window with the button
// up is the same thing -- neither should land rows somewhere unasked.
window.addEventListener(
  "keydown",
  (ev) => {
    if (!drag || ev.key !== "Escape") return;
    ev.stopPropagation();
    clearDrag();
  },
  true
);
window.addEventListener("blur", () => clearDrag());

// The list can also be scrolled under a held drag -- with the wheel, or by
// the edge scroll above -- and the line has to follow it.
el("droptarget").addEventListener("scroll", () => {
  if (!drag) return;
  drag.at = dropAt(drag.y);
  paintDrag();
});

/// Reserve one of the two flat detections on every selected row, as
/// `detectSelected` does for the commercials. A row the walk has not reached
/// waits there rather than being refused: see `nextFor`.
///
/// One lane at a time, `which` being "blank" or "quiet". Asking for both is
/// two presses, which is the point of their being two buttons: the pictures
/// take a minute a recording and the sound does not.
function detectFlatSelected(which) {
  const want = selected().filter((c) => detectable(c, which));
  if (!want.length) return;
  want.forEach((c) => book(c, which));
  resumeLanes();
  paintList();
  pump();
}

/// Queue a commercial detection on every selected clip that can take one.
///
/// Queued rather than run: the passes are minutes each on a broadcast
/// recording, and the detection lane takes them one at a time. Selecting
/// eighteen clips and pressing Ctrl+D is a night's work asked for in one
/// keystroke, which is the point of it -- and the indexing of the ones still
/// unread carries on beside it.
///
/// Including the ones still being read. A detection cannot start on a row
/// the walk has not finished, so it is queued there and taken when the walk
/// hands the row over; the lane works down the list either way. This used to
/// take only the rows that were ready at the moment the key was pressed,
/// which on a list just dropped in is one or two of them -- and the other
/// sixteen were dropped without a word, so the thing 全選択 → Ctrl+D is for
/// only worked if you waited for the whole list to be read first.
function detectSelected() {
  const want = selected().filter((c) => detectable(c, "cm"));
  if (!want.length) return;
  want.forEach((c) => book(c, "cm"));
  resumeLanes();
  paintList();
  pump();
}

/// Reserve one detection on one row, keeping what the row said before so
/// that `undetectSelected` can put it back. A row already waiting keeps what
/// it had before its first reservation: a second press, or a pass stopped
/// and put back in the queue, is still the one booking.
///
/// The sentence has to be kept and not only the answer under it: the cut
/// editor writes its own (`cmSource` null) and never hands over the finding
/// it was said about, and a failed pass has no answer at all.
function book(c, which) {
  if (c[`${which}State`] !== "queued") {
    c[`${which}Was`] = {
      state: c[`${which}State`],
      phase: c[`${which}Phase`],
      source: c[`${which}Source`],
    };
  }
  c[`${which}State`] = "queued";
  c[`${which}Phase`] = "";
}

/// A booked flat detection's earlier answer, withdrawn because the question
/// it answered has just changed. The booking stands -- it will ask the new
/// question -- but taking it back must not bring the old answer back.
function forgetBooked(c, which) {
  c[`${which}Found`] = null;
  c[`${which}Source`] = null;
  c[`${which}Was`] = null;
}

/// Take back the detections of one kind still waiting on the selected rows,
/// `which` being "cm", "blank" or "quiet".
///
/// A row goes back to whatever it had before it was reserved: a row that
/// was detected once and reserved again keeps that answer -- `clip.cm`, or
/// the count in `blankFound` / `quietFound` -- because reserving only
/// cleared the line under the name. A detection already running is left
/// alone: stopping that is 解析を中止, and a pass half way through is not a
/// reservation.
function undetectSelected(which) {
  const want = selected().filter((c) => c[`${which}State`] === "queued");
  if (!want.length) return;
  want.forEach((c) => {
    // What `book` kept. Missing only on a row that was never booked from
    // here, and then the answer the row holds is all there is to go on.
    const was = c[`${which}Was`] || null;
    c[`${which}Was`] = null;
    const known = which === "cm" ? !!c.cm : c[`${which}Found`] != null;
    const state = was ? was.state : known ? "done" : "none";
    const source = was ? was.source : c[`${which}Source`];
    c[`${which}State`] = state;
    c[`${which}Source`] = source;
    // Said again from the answer where this window wrote the sentence, so
    // that it is in the language up now; the editor's sentence and a
    // failure's are put back as they were.
    if (state === "done" && known && (which !== "cm" || source)) {
      const note = which === "cm" ? cmNote(c.cm) : t(`${which}.rowNote`, { n: c[`${which}Found`] });
      const again = which === "cm" ? "cm.previous" : "flat.previous";
      c[`${which}Phase`] = source === "cache" ? t(again, { note }) : note;
    } else {
      c[`${which}Phase`] = was ? was.phase : "";
    }
    // Nothing to go back to -- or an answer withdrawn while this waited,
    // 環境設定 having changed the question. The cache may hold an answer
    // to the question as it is now, as it would for a row just added.
    if (which !== "cm" && state === "none") restoreFlat(c);
    // The same for a commercial answer: booked while the rows were having
    // theirs read back (one at a time, after a drop or a project), the read
    // passed this row over as booked, and taken back the row had nothing to
    // say, while the cache held an answer.
    if (which === "cm" && state === "none") {
      restoreCm(c).then((put) => {
        if (put && c === editing) tellEditor();
      });
    }
  });
  paintList();
  paintQueueNote();
  // Under 解析を中止 the line said the rest could be taken up again; with the
  // last of it taken back there is no rest, as `restoreRemoved` says too.
  if (paused && !exporting && !starting && !running() && !queuedWork()) sayNote("list.stoppedAll");
}

// --- the edited timeline, without the editor ----------------------------
//
// The output screens need to know what survives a clip's cuts, and the
// editor is a different window that may not even be open. Same arithmetic as
// `rebuildTimeline` in main.js, over the cuts the list was told about.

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

/// What survives, in source time, each piece carrying where it lands in the
/// output.
///
/// Starts at the first access point rather than at zero, as the editor's
/// timeline does: nothing before it can be decoded, the planner clamps to it,
/// and the output's own clock therefore starts there.
///
/// Empty for a clip nothing is known about at all. Before the walk the first
/// access point is not one of the things known -- only the walk finds those
/// -- so the ranges start at zero and are the container's length: near enough
/// for the one thing that asks this early, which is where to take the row's
/// picture from.
function keepsOf(clip) {
  const keeps = [];
  // Less what no cut of the recording writes: the clock a recorder's seam
  // holds no pictures at (`unwritten`). A piece that resumes past one is
  // `gap`: the same kept range, and no join anybody made.
  const holes = unwrittenOf(clip);
  for (const k of keptRanges(clip)) {
    let pos = k.a;
    const from = keeps.length;
    for (const [a, b] of holes) {
      if (b <= pos || a >= k.b) continue;
      if (a > pos + 1e-6) keeps.push({ a: pos, b: a, gap: keeps.length > from });
      pos = Math.max(pos, b);
    }
    if (pos < k.b - 1e-6) keeps.push({ a: pos, b: k.b, gap: keeps.length > from });
  }
  let at = 0;
  for (const k of keeps) {
    k.at = at;
    at += k.b - k.a;
  }
  return keeps;
}

/// The ranges kept, as they are asked of the engine: whole, seams and all.
/// What it then leaves out at a seam it leaves out the same way whichever
/// window asked; see `keepsOf` for where that is counted.
function keptRanges(clip) {
  const facts = factsOf(clip);
  if (!facts) return [];
  const dur = facts.duration;
  const keeps = [];
  let pos = clip.info ? clip.info.first_point : 0;
  for (const c of cutsWritten(clip)) {
    // A cut past the end -- a Trim line written for a longer file -- keeps
    // nothing, rather than a range that runs backwards.
    const a = Math.min(c.a, dur);
    if (a > pos + 1e-6) keeps.push({ a: pos, b: a });
    pos = Math.max(pos, c.b);
  }
  if (pos < dur - 1e-6) keeps.push({ a: pos, b: dur });
  return keeps;
}

/// The cuts a run found to end in a stretch with no pictures, run on to the
/// picture after it (`cutsOverHoles`), by the cuts they were asked for; and
/// `moved`, each end that moved with where it went.
const overHoles = new WeakMap();
const holesSig = (clip, cuts) => JSON.stringify([clip.info && clip.info.stamp, cuts]);

/// What was found for a row's cuts as they stand, or null.
function holesFound(clip) {
  const cuts = normalise(clip.edit ? clip.edit.cuts : []);
  const found = cuts.length ? overHoles.get(clip) : null;
  return found && found.sig === holesSig(clip, cuts) ? found : null;
}

/// A row's cuts, as they are written.
function cutsWritten(clip) {
  const found = holesFound(clip);
  return found ? found.cuts : normalise(clip.edit ? clip.edit.cuts : []);
}

/// Ask where a row's cuts end, as a run is about to write it, before anything
/// is counted from them: its chapters, its marks file and what the file is
/// checked against all follow the ranges.
///
/// ✂ in the editor runs a cut that ends in a broadcast's dropout on to the
/// picture after it (`lookForHole` in main.js). One saved by 0.9.20 or before,
/// or made by a Del quicker than that answer, ends inside it, and the picture
/// just cut away was written again and held for as long as the dropout lasts.
/// The row's own cuts stay as they are. Not the end of a cut that makes a
/// divided row a part: what is on screen there is the part's own.
///
/// Asked before the last look at what the row owes (`owesTurn`), not after:
/// a ✂ made while a slow share was asked was left out of the file.
async function cutsOverHoles(clip) {
  const cuts = normalise(clip.edit ? clip.edit.cuts : []);
  if (!cuts.length || !clip.info || clip.info.variable || holesFound(clip)) return;
  const sig = holesSig(clip, cuts);
  const part = clip.edit.fresh && Array.isArray(clip.edit.partCuts) ? clip.edit.partCuts : [];
  try {
    const ends = await askedSaid(invoke("cuts_over_holes", { path: clip.path, cuts: cuts.map((c) => [c.a, c.b]) }));
    if (!Array.isArray(ends) || ends.length !== cuts.length) return;
    // Cut again in the window meanwhile: these are not the row's ends now.
    if (!abort && holesSig(clip, normalise(clip.edit ? clip.edit.cuts : [])) !== sig) {
      await cutsOverHoles(clip);
      return;
    }
    const over = cuts.map((c, i) => (part.some((p) => p.b === c.b) ? c : { a: c.a, b: ends[i][1] }));
    overHoles.set(clip, {
      sig,
      cuts: normalise(over),
      moved: cuts.map((c, i) => [c.b, over[i].b]).filter(([from, to]) => to > from),
    });
  } catch (e) {
    // The run opens the recording itself, and says what is wrong with it.
    jlog(`cutsOverHoles: ${e}`);
  }
}

/// Where a recorder's clip, read as one, has clock and no pictures: at each
/// seam, from where the stretch before it stops to the first entry point of
/// the one after. The engine plans every range around them, so a range over
/// one comes out that much shorter, and every chapter after it that much
/// earlier, than the clock says. Empty for everything else, and until the
/// walk has been over the recording. See `Source::unwritten` in the engine.
function unwrittenOf(clip) {
  const u = clip.info && Array.isArray(clip.info.unwritten) ? clip.info.unwritten : [];
  return u.filter((r) => Array.isArray(r) && Number.isFinite(r[0]) && Number.isFinite(r[1]) && r[1] > r[0]);
}

/// The pieces the engine plans a clip's kept ranges as: `keepsOf`, cut again
/// at every seam a recorder left in the clip (`seams`, the joined clock's
/// seam times), as `at_the_seams` cuts them whether or not the seam leaves
/// any clock unwritten. Most seams leave none, so `keepsOf` does not split
/// there -- and a crossing is held to half the piece beside it, not half the
/// range (`takes_at`): a 10 s dissolve after a range that ran 5.6 s past a
/// seam took 2.8 s out of the file and 10 s here, and every chapter after it
/// was 7.2 s early. A piece behind a seam shorter than half a picture is no
/// piece, as the planner drops it. Only what a crossing is held to is asked
/// of this; lengths are `keepsOf`'s.
function crossingPieces(clip) {
  const s = clip.info && Array.isArray(clip.info.seams) ? clip.info.seams : [];
  const seams = s.filter(Number.isFinite).sort((a, b) => a - b);
  const keeps = keepsOf(clip);
  if (!seams.length) return keeps;
  const facts = factsOf(clip);
  const fps = facts && facts.fps > 0 ? facts.fps : 30;
  // A recording of stills (`comes_as_stills`: `least_gap` over half a
  // second; at a constant rate that is the frame, which a row read before
  // the list was sent it goes by), where the planner holds a bound to its
  // own slack (`seam_slack`), not to half a still: the piece behind a seam
  // is kept from its entry picture on however short, and the piece in front
  // of one dropped where it holds no picture and the cutter places no still
  // in it (`no_sliver_before_a_seam`, `still_up_from`): under half a field
  // at a constant rate, never at a varying one. Held to half a picture
  // here, a range ending 0.38 s past the join of a camera's 1 fps parts lost
  // its piece behind it, and a 2 s dissolve into the next row was laid over
  // 38-40 where the engine runs it 0.19 s from the join: that row's chapter
  // 1.81 s early. A varying one is judged by `least_gap` too: by half its
  // average, a range ending within it past the join lost the piece the same
  // way.
  const varies = !!(facts && facts.variable);
  const gap =
    facts && Number.isFinite(facts.least_gap) && facts.least_gap > 0
      ? facts.least_gap
      : facts && facts.fps > 0 && !varies
        ? 1 / facts.fps
        : 0;
  const stills = gap > 0.5;
  const half = stills ? 1e-3 : 0.5 / fps;
  const sliver = stills ? (varies ? 1e-3 : 0.25 / fps) : 0;
  const out = [];
  for (const k of keeps) {
    let a = k.a;
    for (const t of seams) {
      if (t <= a + 1e-3 || t >= k.b) continue;
      if (!(a === k.a && t - a < sliver)) out.push({ a, b: t });
      a = t;
    }
    if (a === k.a || k.b - a > half) out.push({ a, b: k.b });
  }
  return out;
}

const rangesOf = (clip) => keptRanges(clip).map((k) => [k.a, k.b]);

/// Cut what a disc title's playlist leaves out, once, as the row's first
/// cuts.
///
/// **A recorder's title is less than the clip it is opened as.** The clip
/// begins a second or so before the programme -- the end of the one before
/// it, a station's spot -- and runs on into the next, and where the recorder
/// was stopped to leave a break out it still holds the moment either side of
/// the stop. The playlist steps over all of it. Opened whole, a row written
/// out untouched carried every bit of it into the cut.
///
/// So they are cut here, as though somebody had cut them: the row's length,
/// the disc gauge, its chapters and its export all follow from its cuts, and
/// the editor opens on them and can take them back (取消). Left with the row
/// as a part not yet visited (`fresh`), the same as a division's cuts, so
/// that a first visit still reads the files beside the recording; what was
/// cut here goes in `unplayed`, which is the step 取消 takes back.
///
/// Needs where the recording's clock begins, which only the walk says (the
/// container's own length is not good enough for the end of the last item
/// either). The editor does the same on a visit that comes first; a row it
/// has had its say about owes nothing.
///
/// An edit the editor sent before its walk landed (`playsDue`) has not had
/// its say: the cuts in it are somebody's, made during the walk, and the
/// playlist's are still owed on top of them.
function takePlays(clip) {
  if (!clip.playsOwed || clip === editing) return;
  const due = !!(clip.edit && clip.edit.playsDue);
  if (opened(clip) && !due) {
    clip.playsOwed = false;
    return;
  }
  const i = clip.info;
  if (!i || !Number.isFinite(i.start_time)) return;
  clip.playsOwed = false;
  if (clip.edit) delete clip.edit.playsDue;
  // On the pictures, from the walk (`disc::unplayed_in`): worked out here
  // from the play items, the ends fell between two pictures and every count
  // of the row's frames was a picture off the cut's. The same answer the
  // command line cuts by.
  const u = Array.isArray(i.unplayed)
    ? i.unplayed.filter((r) => Array.isArray(r) && r[1] > r[0]).map(([a, b]) => ({ a, b }))
    : unplayedOf(clip.plays, i.start_time, i.first_point || 0, i.duration);
  // An edit sent before its visit's walk landed holds what that visit read
  // before it -- a Trim line, a `.keyframe` -- and a line written with these
  // cuts in it comes back up to half a frame off their ends past a
  // recorder's seam (it counts frames from the first picture). Merged as it
  // stood, the two together cut the more of either and a picture was lost
  // at the cut's end; and counted against it, these cuts were nobody's, so
  // their joins became chapters. Put onto their ends first and all of them
  // taken as the playlist's, as the editor does on a visit owing them
  // (`applyPlays` in main.js).
  const half = 0.5 / (i.fps > 0 ? i.fps : 30);
  const near = (t) => {
    const o = u.find((c) => Math.abs(c.a - t) < half) || u.find((c) => Math.abs(c.b - t) < half);
    if (!o) return t;
    return Math.abs(o.a - t) < half ? o.a : o.b;
  };
  const had = clip.edit
    ? normalise(due ? clip.edit.cuts.map((c) => ({ a: near(c.a), b: near(c.b) })) : clip.edit.cuts)
    : [];
  const fresh = due ? u : cutsBeyond(u, had);
  if (!fresh.length) return;
  if (clip.edit) {
    // IN and OUT, where that edit has them, as the pictures they stand on:
    // they are places on the output, and these cuts move the output under
    // them. Left as they were, the row came back to the editor with its
    // selection the length of the playlist's head cut further on, over other
    // pictures, and a Del there took those. See `selEnds` in main.js; read
    // here on the timeline that edit was made on, before the walk (no seam
    // holes yet), and put back on the one the cuts now leave.
    const sel = due && clip.edit.selGone !== true ? selPictures(clip, clip.edit) : null;
    clip.edit.cuts = normalise(had.concat(u));
    if (sel) Object.assign(clip.edit, selOnPictures(clip, sel, half * 2));
    if (due) {
      // A mark up to half a frame inside one of them onto its end, as
      // `readKeyframeFile` puts one read on top of them.
      const ontoEnd = (t) => {
        const c = clip.edit.cuts.find(
          (r) => t >= r.a && t < r.b && r.b - t < half && u.some((o) => Math.abs(o.b - r.b) < 1e-6)
        );
        return c ? c.b : t;
      };
      if (Array.isArray(clip.edit.keyframes)) {
        const all = clip.edit.keyframes.filter(Number.isFinite).map(ontoEnd).sort((x, y) => x - y);
        clip.edit.keyframes = all.filter((t, k) => k === 0 || t - all[k - 1] > half);
      }
      if (Number.isFinite(clip.edit.activeKey)) clip.edit.activeKey = ontoEnd(clip.edit.activeKey);
    }
    // A part of a division, not yet visited, keeps what makes it a part.
    if (clip.edit.fresh) clip.edit.partCuts = normalise((clip.edit.partCuts || []).concat(u));
    clip.edit.unplayed = normalise((clip.edit.unplayed || []).concat(fresh));
  } else {
    clip.edit = {
      id: clip.id,
      cuts: normalise(u),
      keyframes: [],
      chaptersDue: true,
      fresh: true,
      partCuts: normalise(u),
      unplayed: fresh,
    };
  }
  paintRow(clip);
  paintTotals();
}

/// An edit's IN and OUT (`selA`, `selB`, places on its output) as instants
/// of the recording, for its cuts about to move under them; `null` for the
/// start and the end, wherever those turn out to be. Read on the timeline an
/// edit sent before its visit's walk landed was made on: its cuts and the
/// recording's head, no seam holes (the walk had not found them). See
/// `selEnds` in main.js, and `selOnPictures` for the way back.
function selPictures(clip, edit) {
  if (!Number.isFinite(edit.selA) || !Number.isFinite(edit.selB)) return null;
  // The head IN and OUT were measured from, where the editor says it was an
  // outline's rather than the walk's first point (`selOutline` in main.js):
  // the output began there, not at `first_point`.
  const head = clip.info ? clip.info.first_point : 0;
  const outline = Number.isFinite(edit.selOutline) ? edit.selOutline : head;
  let at = 0;
  const keeps = keptRanges(clip).map((k, n) => {
    const r = { ...k, at };
    if (n === 0 && Math.abs(k.a - head) < 1e-9 && outline < k.b) r.a = outline;
    at += r.b - r.a;
    return r;
  });
  if (!keeps.length) return null;
  const toSrc = (o) => {
    for (const k of keeps) if (o < k.at + (k.b - k.a) - 1e-9) return k.a + Math.max(0, o - k.at);
    return keeps[keeps.length - 1].b;
  };
  return {
    a: edit.selA <= 1e-9 ? null : toSrc(edit.selA),
    b: edit.selB >= at - 1e-9 ? null : toSrc(edit.selB),
  };
}

/// `selPictures`'s instants as IN and OUT on the output the row's cuts leave
/// now (`keepsOf`), as `selOnto` in main.js puts them: OUT is the last
/// picture kept in the selection, so one a cut has taken goes back to the
/// picture before the cut; IN and OUT both inside one cut select nothing.
function selOnPictures(clip, sel, frame) {
  const keeps = keepsOf(clip);
  const total = keeps.reduce((n, k) => n + (k.b - k.a), 0);
  const toOut = (s) => {
    for (const k of keeps) {
      if (s < k.a + 1e-9) return k.at;
      if (s < k.b - 1e-9) return k.at + (s - k.a);
    }
    return total;
  };
  const clampOut = (o) => Math.min(Math.max(o, 0), total);
  const a = sel.a === null ? 0 : clampOut(toOut(sel.a));
  const b = sel.b === null ? total : clampOut(toOut(sel.b + frame) - frame);
  return b < a - 1e-9 ? { selA: a, selB: a, selGone: true } : { selA: a, selB: b };
}

/// How long the cut of a clip runs, or `null` where nothing has been cut out
/// of it.
///
/// What the row shows as the clip's length, because that is the length the
/// clip now has: a two-hour recording with the commercials taken out is an
/// hour and a half, and a list still reading 2 時間 8 分 against every row of
/// an evening's work says nothing about the evening. The file's own length is
/// still on the row, behind カット前, and in the properties panel.
///
/// `null` rather than the file's length, so that every caller has to decide
/// what to say about a clip nobody has cut -- which is not "the cut is the
/// same length", it is that there is no cut to be about.
function cutLength(clip) {
  if (!clip.edit || !clip.edit.cuts.length) return null;
  if (!factsOf(clip)) return null;
  return keepsOf(clip).reduce((n, k) => n + (k.b - k.a), 0);
}

/// What a row with no cuts writes, where that is less than the file's clock:
/// a clock no cut writes (`unwritten` -- a recorder's seam, or the copy before
/// the join of a cat of two overlapping reservations of one channel, which
/// the walk leaves out). Null for every other row, whose length is the
/// file's. The row of such a cat said the overlap twice over: 1分 15秒
/// (2260 フレーム) for a minute of 1800 pictures, written as the minute.
function holedLength(clip) {
  if (cutLength(clip) !== null || !factsOf(clip) || !unwrittenOf(clip).length) return null;
  return keepsOf(clip).reduce((n, k) => n + (k.b - k.a), 0);
}

function srcToOut(keeps, s) {
  for (const k of keeps) {
    if (s >= k.a - 1e-9 && s < k.b - 1e-9) return k.at + (s - k.a);
  }
  return null;
}

/// A mark on the picture a run's cut goes on to, from the stretch with none
/// it was saved ending in (`cutsOverHoles`): the return to the programme, by
/// the cut's end, is still the join. Any other mark is where it was. `ahead`
/// is how far in front of the cut's end a mark is still taken for on it.
function markOverHole(clip, m, ahead = 1e-6) {
  const found = holesFound(clip);
  const over = found && found.moved.find(([from, to]) => m >= from - ahead && m < to);
  return over ? over[1] : m;
}

/// The marks that are still there once the cuts are made, as instants in the
/// output: the ones the editor lists and counts (`liveKeyframes` in
/// `main.js`), and the ones a `.keyframe` beside the output holds.
///
/// Not `marksOf`, which is every mark ever put down. A cut takes the marks
/// inside it away, and the two either side of it -- the head of a commercial
/// break and the return to the programme, which is what a detection puts
/// down -- land on the one join: the list counted both where the editor
/// counted one, a mark more per break.
///
/// The end of the recording is the one place a range is closed, as it is in
/// the editor: a mark on the last instant is still on a picture.
function liveMarksOf(clip) {
  // Sorted here rather than trusted: a project file written by hand, or by
  // an older build, holds them in whatever order it was given.
  const marks = marksOf(clip).slice().sort((a, b) => a - b);
  const facts = factsOf(clip);
  if (!marks.length || !facts) return [];
  const keeps = keepsOf(clip);
  const last = keeps[keeps.length - 1];
  const out = [];
  for (const m of marks) {
    const t = markOverHole(clip, m);
    let o = srcToOut(keeps, t);
    if (o === null && last && last.b >= facts.duration - 1e-6 && Math.abs(t - last.b) <= 1e-9) {
      o = last.at + (last.b - last.a);
    }
    if (o !== null) out.push(o);
  }
  // Two marks on the one picture are one mark, and the later one stays.
  const fps = clip.info && clip.info.fps > 0 ? clip.info.fps : 30;
  return out.filter((o, k) => k === out.length - 1 || out[k + 1] - o > 0.5 / fps);
}

// --- output settings ----------------------------------------------------

const settings = {
  /// Which of the two things a run produces: files, or a disc of recordings.
  ///
  /// One answer for the whole list, like every other setting on the screen:
  /// a disc is one disc, and half a list written onto it and half beside it
  /// is not something anybody asked for.
  mode: "file",
  dir: "",
  /// A folder of its own under `dir`, or "" for none.
  ///
  /// `null` means nobody has settled it yet: the screen fills it in the
  /// first time it is drawn -- the disc's name, or the project's -- and
  /// leaves it a plain field afterwards. That is why "none" is an empty
  /// string rather than a null: a field somebody has emptied on purpose has
  /// been settled, and filling it back in would be arguing.
  subfolder: null,
  /// What the disc is called -- the name a recorder shows over the list of
  /// what is on it. Only means anything in `bdav` mode; empty is filled in
  /// from the first recording when the screen is drawn.
  discTitle: "",
  /// Whether the finished disc is wrapped in an image, and to which UDF
  /// revision: "" for a folder and nothing else, "2.50" or "2.60" for one.
  /// The folder is written either way -- the image is made of it.
  image: "",
  /// What the image says may be done to the disc it is burned onto:
  /// "read-only", which is what a burned disc is, or "overwritable", which is
  /// what a recorder writes on a BD-RE and what it wants to see before it
  /// will edit a disc. Only means anything where an image is being made.
  imageAccess: "read-only",
  /// And whether the folder goes once the image has been made of it. Only
  /// means anything where an image is being made at all, and only ever
  /// happens after one was written: the folder is what the image is made of.
  imageOnly: false,
  prefix: "cut_",
  /// Whether the row's place in the list goes into the name behind the
  /// prefix, and in how many digits.
  ///
  /// The order of a list is an answer somebody gave -- two halves of a film in
  /// the order they are played, twelve episodes in the order they are watched
  /// -- and a folder sorted by name is where that answer is otherwise lost.
  /// The digits are a string because that is what the control holding them
  /// hands back; `seqNo` is where it becomes a number again.
  ///
  /// On, the same as the preference it starts from: the order of a list is
  /// worth keeping more often than not.
  number: true,
  digits: "2",
  /// What kind of file comes out: "" for the kind each recording came out
  /// of, a container's name, or `sound` for the sound alone.
  ///
  /// `sound` is in this answer rather than beside it because it is the same
  /// question -- what kind of file is this -- and because a file with no
  /// pictures in it is not a variant of one that has them. What it writes is
  /// the audio file the cut would have had, ranges and joins and fades
  /// already in it, and the engine reads and writes nothing for frames that
  /// are not going anywhere. Its extension follows what the sound is; see
  /// `soundExt` and `crate::sound`.
  container: "",
  audio: "smart",
  /// Empty writes the recording's own codec back; anything else is a
  /// conversion, which like a downmix decides the mode instead of living
  /// under it -- there is no copying a frame into a codec it is not in.
  audioCodec: "",
  /// Empty follows the recording; anything else is a downmix, which is the
  /// one audio setting that decides the mode instead of living under it.
  audioChannels: "",
  /// Empty lets the engine derive one from the recording -- and bring it down
  /// with the channel count when there is a fold.
  audioBitrate: "",
  /// Empty follows the recording; anything else is a resample, which like a
  /// downmix decides the mode instead of living under it -- samples on a
  /// different grid are samples no frame of the recording's can be copied
  /// alongside.
  audioRate: "",
  /// Empty follows the recording. Only reaches the cut where リニア PCM is
  /// what is being written: a lossy encoder takes a float and spends a
  /// bitrate, and how many bits the sound had before it is not a number it
  /// has anywhere to put.
  audioBits: "",
  keyframes: false,
  // Where the subtitles a disc draws go. See `outset.subtitles`.
  subtitles: "pgs",
  /// Which disc the list is going onto, in bytes and as a string -- which is
  /// what the control holding it hands back. Only means anything in `bdav`
  /// mode. The four sizes are in `index.html` beside the control, and in
  /// `smartcut_core::fit::DISCS` where the arithmetic is done.
  disc: "25025314816",
  /// Whether a list that will not fit on that disc is made to fit, by writing
  /// every picture back at a share of its own size.
  ///
  /// Off. A run that quietly rewrote every picture of a night's recordings
  /// because they came to a hundred megabytes more than a disc holds would
  /// be doing something nobody asked for to something that cannot be undone
  /// -- and the alternative, which is a disc with one recording left off it,
  /// is a thing somebody might well prefer. So it is asked for.
  fit: false,
  /// Whether the list is written as one file rather than one per row.
  ///
  /// Off, and deliberately: the list has always been a list of *outputs*,
  /// and a program that quietly made one file out of twenty recordings
  /// because somebody added them in one sitting would be answering a
  /// question nobody asked. What it costs to turn on is one box.
  joinAll: false,
  /// Which clip the joined file takes its shape from, by row id.
  ///
  /// Null is the first row, which is the answer nobody has to think about
  /// and the one a list of recordings off one recorder wants. A row id
  /// rather than a position, because the list can be reordered under it and
  /// the answer is about a recording. See `smartcut_core::conform`.
  master: null,
};

/// The settings as the program starts with them, kept because 新規作成 has to
/// put them back. A project carries its output settings, so starting a new
/// one from the last one's folder and prefix would be starting it half open.
const SETTING_DEFAULTS = { ...settings };

/// The three of them 環境設定 answers for, put into force.
///
/// What a cut is called is the one output setting that is as much about the
/// person as about the work: somebody who writes `編集_` in front of every file
/// writes it in front of the next one too. So the prefix and the number behind
/// it have a standing answer in 環境設定 as well as the per-project one here,
/// and this is where the standing answer becomes the project's -- at the start,
/// on 新規作成, and on 既定に戻す, which is every moment the defaults are what
/// is in force.
///
/// A project saved with its own answer is not one of those moments:
/// `loadProject` writes what the file says over all three.
function applyNameDefaults(into = settings) {
  into.prefix = String(prefs.get("outPrefix") ?? SETTING_DEFAULTS.prefix);
  into.number = !!prefs.get("outNumber");
  into.digits = String(Number(prefs.get("outDigits")) || 2);
  return into;
}

/// Which of them are worth carrying from one session to the next.
///
/// Everything that describes the output rather than the recordings it is
/// made from. The two left out belong to whatever is in the list: the disc's
/// name is read off the first recording, and `subfolder` is null until the
/// screen has settled it. Restoring a stale answer to either would be
/// answering for a list this session has not seen.
const KEPT_SETTINGS = Object.keys(SETTING_DEFAULTS)
  .filter((key) => !["discTitle", "subfolder", "master"].includes(key));

/// The settings as they are now, put away for the next start.
///
/// Written on every change rather than at quit: a program that is killed, or
/// that falls over, has still been used, and the answers it was being used
/// with are the ones worth having back. Stored whatever the preference says
/// -- what it governs is whether they are read again -- so that turning it
/// on has something to restore without waiting for the next change.
function rememberOutput() {
  const kept = {};
  for (const key of KEPT_SETTINGS) kept[key] = settings[key];
  prefs.set("output", kept);
  paintKeptOutput();
}

/// Put a remembered set back, for the start of a session and for 新規作成.
///
/// Only names this build knows, and only where the stored value is the shape
/// this build expects: the store outlives a version, and a setting that has
/// since changed what it means is better left at its default than restored
/// into a control that cannot hold it. `showSettings` does the rest -- it is
/// the one that puts them on screen and reads them back off the controls.
function restoreOutput() {
  if (!prefs.get("keepOutput")) return false;
  const kept = prefs.get("output");
  if (!kept || typeof kept !== "object") return false;
  let any = false;
  for (const key of KEPT_SETTINGS) {
    const value = kept[key];
    if (value === undefined) continue;
    if (typeof value !== typeof SETTING_DEFAULTS[key] && SETTING_DEFAULTS[key] !== null) continue;
    settings[key] = value;
    any = true;
  }
  return any;
}

/// The path a sidecar of this clip has, without the extension.
function sidecarBase(clip) {
  const dir = clip.home ? `${clip.home.replace(/[/\\]*$/, "")}/` : dirOf(clip.path);
  // `fileSafe`, as `outStem` has it: the stem can arrive in a project.
  return `${dir}${fileSafe(clip.stem || "") || stemOf(clip.path)}`;
}

/// Bytes, which is what a filesystem counts a name in. One encoder rather
/// than one per character: this runs per character of every name on screen.
const utf8 = new TextEncoder();

/// The characters a filesystem will not take, and what they become.
const FULLWIDTH = {
  "\\": "＼", "/": "／", ":": "：", "*": "＊", "?": "？",
  '"': "＂", "<": "＜", ">": "＞", "|": "｜",
};

/// A name somebody typed, as a file name.
///
/// The same turn `filename` in `disc.rs` does to a programme name off a disc,
/// and for the same reason: the characters a filesystem will not take become
/// their full width forms rather than being dropped, because `第1話？` still
/// reads and `第1話` is a different name. A Japanese recorder does this with
/// the same problem.
///
/// Empty for a name that was nothing but those -- or that was too long to
/// have a first character, which cannot happen -- and the caller falls back
/// to what the recording is called. The limit is in bytes, because that is
/// what a filesystem counts, and a title in Japanese is three bytes a
/// character.
function fileSafe(name) {
  const LIMIT = 180;
  let out = "";
  let used = 0;
  for (const c of String(name)) {
    const put = FULLWIDTH[c] ?? (c.codePointAt(0) < 0x20 ? " " : c);
    const cost = utf8.encode(put).length;
    if (used + cost > LIMIT) break;
    out += put;
    used += cost;
  }
  // Windows will not have a name that ends in a dot or a space, and no
  // filesystem is improved by one.
  return notADevice(out.replace(/^[\s.\u3000]+|[\s.\u3000]+$/g, ""));
}

/// A name Windows keeps for a device, with or without an extension, given
/// a character in front: a row renamed `AUX` wrote its cut to no file at all.
function notADevice(name) {
  return /^(con|prn|aux|nul|com[1-9]|lpt[1-9])(\.|$)/i.test(name) ? `_${name}` : name;
}

/// Characters a file name will not take, out of a prefix. Not trimmed as a
/// name is: a prefix ends where the name begins, and a space there is meant.
/// A `:` left in one wrote the cut on NTFS into a stream beside a file named
/// after what came before it, and nothing appeared in the folder.
const prefixSafe = (p) =>
  String(p || "").replace(/[\\/:*?"<>|\x00-\x1f]/g, (c) => FULLWIDTH[c] ?? " ");

/// What a cut of this clip is called, before the prefix and the number.
///
/// What somebody renamed the row to, where they did: a rename is about the cut
/// as much as about the row, and a list renamed 第1話 … 第12話 that went on
/// writing twelve files named after the transponder would be a rename that
/// never reached the place it matters. Then the disc's answer, and then the
/// recording's own file name.
function outStem(clip) {
  // The stem too goes through `fileSafe`: it can arrive in a project, and a
  // `/` or a `..` in it would put the cut somewhere else entirely.
  return fileSafe(clip.renamed || "") || fileSafe(clip.stem || "") || stemOf(clip.path);
}

/// The row's place in the list, as a file name carries it -- `03_`, or "" where
/// nobody asked for one.
///
/// Counted off the list rather than stored, so it is the number on the row:
/// move a row and its file is renumbered with it. Every row counts, the ones
/// still being read included -- the number beside a row and the number in its
/// file name have to be the same number, and a list whose third row wrote
/// `02_` because the second would not open is a list to be checked against the
/// folder afterwards.
///
/// The underscore is the program's rather than a setting: a number run into the
/// name (`cut_03第1話`) is the one shape of this nobody wants, and the prefix
/// is where a different separator can be typed.
function seqNo(clip) {
  if (!settings.number) return "";
  const digits = clamp(Number(settings.digits) || 2, 1, 6);
  const order = runOrder || clips;
  return `${String(order.indexOf(clip) + 1).padStart(digits, "0")}_`;
}

/// The list as it stood when the run being written began, or null between
/// runs. See `startExport`.
let runOrder = null;

/// Every recording a run must not write over: the list it began with, and
/// any row added to the list while it goes. See `names_an_input`.
const runInputs = () => [...new Set([...(runOrder || []), ...clips].map((c) => c.path))];

/// Where a clip will be written, given the settings.
///
/// Named after the recording it came from, in the folder chosen or beside
/// it. A broadcast file's name carries the date, the channel and the episode
/// -- everything you would need to find it again -- so throwing it away for
/// "cut.ts" is a loss. The prefix is what says which one is the edit.
///
/// The number in front, where it was asked for, is the row's place in the list
/// -- what the order of the list means is not recoverable from a folder sorted
/// by name otherwise. See `seqNo`.
///
/// Duplicated clips are numbered `_1`, `_2` in list order, because they came
/// from one recording and would otherwise be one filename written twice --
/// the second cut landing on top of the first. Counted off the list rather
/// than fixed at the moment of duplication, so deleting one copy gives the
/// survivor its plain name back.
/// A `.m2ts` is a transport stream in Blu-ray's clothing: the same packets
/// with four bytes of arrival time in front of each, and Blu-ray's own PID
/// numbering. It carries everything a `.ts` carries, the recording's own
/// tables included -- it is what a recording written onto a disc is -- but
/// "the same as the input" still means a `.ts` for a recording that came off
/// a disc, which is the shape the rest of this program is about. Asking for
/// M2TS on the output settings screen still gets one.
const TS_LIKE = ["m2ts", "mts", "m2t"];

/// The other family that comes out as a transport stream, for a different
/// reason.
///
/// A program stream cannot be written back as one that is worth having. A
/// DVD's own shape is not simply MPEG-PS: it is VOBUs of a bounded size, a
/// navigation pack opening each of them, and an `.IFO` beside the stream
/// describing every cell in it -- and a cut whose stream no longer matches
/// the index beside it is a disc that will not play. Writing a plain program
/// stream instead would be writing a file that is neither a DVD nor the shape
/// the rest of this program is about. So a cut of one is a transport stream,
/// carrying the same pictures and the same sound. Asking for something else
/// on the output settings screen still gets it.
const PS_LIKE = ["vob", "mpg", "mpeg", "m2p"];

/// A DVD title's name carries the sectors it plays -- `VTS_01_1.VOB@0-2081904`
/// -- and what it is written in is the part in front of that.
const streamOf = (p) => p.replace(/@\d+-\d+$/, "");

/// What an audio-only run's file is called, by what is in it.
///
/// The codec's own name, because an audio file is its codec: a broadcast's
/// sound is AAC and goes into the ADTS a `.aac` means, AC-3 into a `.ac3`,
/// and linear PCM into a `.wav`, which is the one container everything
/// opens. A codec with no file of its own goes into an `.mka`, which holds
/// every one of them: the `.m4a` this used to be takes AAC and ALAC and
/// turned TrueHD, FLAC, Opus and Vorbis away. A 4K broadcast's LATM is a
/// framing of AAC, so it is a `.aac` (the run rewrites it as plain AAC).
///
/// Read off the setting where one was chosen, and off the recording where it
/// was left at 入力と同じ. `null` where neither answers, which is a list
/// nothing has been read out of yet.
function soundExt(clip) {
  // The codec the run will actually ask for: a choice left in a greyed-out
  // menu is not one, and naming the file after it gave an AC-3 track a
  // `.aac` the muxer then refused.
  const chosen = String(audioCodecOut() || "");
  const codec = chosen || (audioOf(clip) || {}).codec || "";
  return (
    {
      aac: "aac",
      aac_latm: "aac",
      ac3: "ac3",
      // The raw AC-3 muxer turns E-AC-3 away; its own `.eac3` takes it.
      eac3: "eac3",
      lpcm: "wav",
      pcm_s16le: "wav",
      pcm_s24le: "wav",
      pcm_bluray: "wav",
      pcm_dvd: "wav",
      mp2: "mp2",
      mp3: "mp3",
      dts: "dts",
    }[codec] || "mka"
  );
}

/// Whether the run writes the sound and no pictures. See `settings.container`.
/// Never on the disc tab, which keeps the file tab's container for when the
/// user goes back to it but writes recordings with pictures in them.
const soundOnly = () => settings.container === "sound" && !writesDisc();

function containerFor(clip) {
  // A disc's recordings are `.m2ts` whatever the recording arrived as, so
  // that is what the audio has to be writable into -- which is not the same
  // question as what an `.mp4` can hold.
  if (writesDisc()) return "m2ts";
  // The sound on its own is named by what the sound is; there is no
  // container to choose. See `soundExt`.
  if (soundOnly()) return soundExt(clip);
  if (settings.container) return settings.container;
  const ext = extOf(streamOf(clip.path));
  return TS_LIKE.includes(ext) || PS_LIKE.includes(ext) ? "ts" : ext || "mp4";
}

/// Where a clip would be written if it were the only one in the list.
function outputBase(clip) {
  const ext = containerFor(clip);
  // A recording on a disc has nowhere beside it to be written -- inside an
  // image there is no folder at all -- so the disc says where instead, and
  // what to call it: the programme's own name, not `00001`.
  const beside = clip.home ? `${clip.home.replace(/[/\\]*$/, "")}/` : dirOf(clip.path);
  // The folder of its own goes under whichever of the two was chosen -- the
  // one that was typed, or the one the recording came out of. A batch left
  // to write beside its inputs is exactly the case that wants it.
  // A root comes back from `beneath` with its separator on, and a second one
  // after it is `//name`, which reads as a network share.
  const dir = `${beneath(outDir() || beside)}/`.replace(/[/\\]\/$/, "/");
  // The prefix is a name, not a path: a separator typed into it would put
  // the cut in a folder the output screen never mentions.
  const prefix = prefixSafe(settings.prefix);
  return { dir, name: `${prefix}${seqNo(clip)}${outStem(clip)}`, ext };
}

/// Which of the rows that would be written to the same file this one is,
/// counting from one, or "" when no other row wants that name.
///
/// Two copies of one recording are the obvious case, and the one the list
/// itself numbers. They are not the only case: two recordings of the same
/// programme from different folders share a name, and every recording on a
/// disc is called `00001`. Left alone, the second of them would be written
/// over the first without a word -- the run would report two files written
/// and one would be gone.
///
/// Twins by folder and name, whatever their extension. `ep.ts` and `ep.mkv`
/// (two recordings cut under 入力と同じ), or `ep.aac` and `ep.ac3` as sound
/// alone, are two files, but what is written beside a cut is named after its
/// stem -- the `.sup`, the `.idx`/`.sub`, the `.keyframe` -- and the second
/// cut's were written over the first's.
///
/// Compared without case: on Windows `Ep` and `ep` are one file. And a
/// number is not given where another row's own name already is that name: a
/// list of `x`, `x` and `x_1` numbered the twins `x_1` and `x_2`, and the
/// third row was refused as written over by this run.
function outNo(clip) {
  const fold = (s) => s.toLowerCase();
  const mine = outputBase(clip);
  const bases = (runOrder || clips).map((c) => [c, outputBase(c)]);
  const here = bases.filter(([, it]) => fold(it.dir) === fold(mine.dir));
  const twins = here.filter(([, it]) => fold(it.name) === fold(mine.name)).map(([c]) => c);
  if (twins.length < 2) return "";
  const k = twins.indexOf(clip);
  if (k < 0) return "0";
  const taken = new Set(here.map(([, it]) => fold(it.name)));
  let n = 0;
  for (let seen = -1; seen < k; ) {
    n += 1;
    if (!taken.has(fold(`${mine.name}_${n}`))) seen += 1;
  }
  return String(n);
}

function outputPath(clip) {
  const { dir, name, ext } = outputBase(clip);
  const n = outNo(clip);
  return `${dir}${name}${n ? `_${n}` : ""}.${ext}`;
}

/// Where a run that writes the whole list as one file puts it.
///
/// The first row's own name, numbering and all -- which is what the list is
/// called on screen and what somebody would go looking for. Not a name of
/// its own: a joined file is the list, and the list already has a name at
/// the top of it. No subfolder either: one file needs no folder of its own,
/// so it lands where a single cut would. See `subfolderWanted`.
function joinedPath(list = ready()) {
  if (!list.length) return "";
  const { dir, name, ext } = outputBase(list[0]);
  // Sound alone is named by the sound written, which is the master's (a
  // reel unlike it is made over into it): named after the first row's, a
  // join of a broadcast's AAC onto a master carrying AC-3 was `.aac`, and
  // the engine refused the whole run -- "cannot hold AC3 sound".
  const kind = soundOnly() ? containerFor(masterClip(list) || list[0]) : ext;
  return `${dir}${name}.${kind}`;
}

/// Which control stands for which setting. Kept because the flow is
/// otherwise one-way -- the screen is where the settings are made, and the
/// only thing that ever makes them from the other side is a project opening.
const settingInputs = [];

function bindSetting(id, key, kind = "value") {
  const input = el(id);
  const read = () => {
    settings[key] = kind === "checked" ? input.checked : input.value;
    // Which is the whole of what settles the output: a control on this
    // screen used by a hand. See `outputSettled`.
    settleOutput();
    renderOutset();
    renderOutScreen();
    rememberOutput();
    touch();
    tellFold();
  };
  input.addEventListener(kind === "checked" ? "change" : "input", read);
  settingInputs.push([input, key, kind]);
  if (kind === "checked") input.checked = settings[key];
  else input.value = settings[key] ?? "";
}

/// Put `settings` back on screen, for when something other than the screen
/// has changed them.
function showSettings() {
  // The one list whose options follow the others: built for the codec now
  // in force before anything is read back off it. Built for the one before,
  // a rate the new codec offers and the old did not -- 640 kbps AC-3 over a
  // list drawn for LPCM, which has none -- came back as おまかせ, so a
  // preset or a project put in force a different file depending on what
  // was on screen when it was picked.
  fillBitrates();
  for (const [input, key, kind] of settingInputs) {
    // A setting nobody has settled yet is left alone. It has no value to
    // show and none to read back: the screen decides one when it draws, and
    // reading the empty control here would settle it as "none" instead.
    if (settings[key] === null) {
      input.value = "";
      continue;
    }
    if (kind === "checked") input.checked = !!settings[key];
    else input.value = settings[key];
    // A `<select>` handed a value it has no option for lands on nothing at
    // all, so it is put back on its first option -- and then the setting is
    // read back off the control in every case. What is on screen and what
    // will be written have to be one answer, and the control is the one that
    // can only hold an answer that exists.
    if (input.tagName === "SELECT" && input.selectedIndex < 0) input.selectedIndex = 0;
    settings[key] = kind === "checked" ? input.checked : input.value;
  }
  renderOutset();
  renderOutScreen();
  rememberOutput();
}
bindSetting("out-dir", "dir");
bindSetting("out-subfolder", "subfolder");
bindSetting("out-disc-title", "discTitle");
bindSetting("out-disc", "disc");
bindSetting("out-fit", "fit", "checked");
bindSetting("out-image", "image");
bindSetting("out-image-access", "imageAccess");
bindSetting("out-image-only", "imageOnly", "checked");
bindSetting("out-prefix", "prefix");
bindSetting("out-number", "number", "checked");
bindSetting("out-digits", "digits");
bindSetting("out-container", "container");
bindSetting("out-audio", "audio");
bindSetting("out-audio-codec", "audioCodec");
bindSetting("out-audio-channels", "audioChannels");
bindSetting("out-audio-bitrate", "audioBitrate");
bindSetting("out-audio-rate", "audioRate");
bindSetting("out-audio-bits", "audioBits");
bindSetting("out-subtitles", "subtitles");
bindSetting("out-keyframes", "keyframes", "checked");

// --- プリセット ---------------------------------------------------------------
//
// A set of output settings kept under a name -- "TS そのまま", "スマホ用 MP4",
// "AC-3 を AAC 2ch に" -- and put in force by picking it. Kept in 環境設定's
// store rather than in a project, because a preset is a standing answer that
// every project can use; what a project holds is the answer it was given,
// which a preset picked on it becomes.
//
// Everything on this screen goes in but the folder. Where a night's files
// land is a question about that night, and a preset that moved them would
// be one nobody could use for two lists.

/// The settings a preset holds.
const PRESET_KEYS = KEPT_SETTINGS.filter((key) => key !== "dir");

/// The presets, oldest first, less anything the store holds that is not one.
function presets() {
  const list = prefs.get("outputPresets");
  return Array.isArray(list)
    ? list.filter((p) => p && typeof p.name === "string" && p.name && p.settings && typeof p.settings === "object")
    : [];
}

/// What picking `p` puts in force, setting by setting.
///
/// Where the preset is silent -- one saved by a version that had fewer
/// things to settle -- or holds a value of a kind the control cannot, the
/// standing answer, as `loadProject` has it: never whatever the preset
/// picked before this one left there, or the same preset would write a
/// different file depending on what was picked first. Of the kind the
/// control holds because the store outlives a version, and a setting that
/// has since changed shape is not an answer the screen can show.
function presetValues(p) {
  const standing = applyNameDefaults({ ...SETTING_DEFAULTS });
  const out = {};
  for (const key of PRESET_KEYS) {
    const value = p.settings[key];
    const want = SETTING_DEFAULTS[key];
    const fits = key in p.settings &&
      (want === null ? value === null || typeof value === "string" : typeof value === typeof want);
    // A number where the control holds its text is the same answer, as
    // `loadProject` reads it: an older version's `digits`.
    if (fits) out[key] = value;
    else if (typeof want === "string" && typeof value === "number" && Number.isFinite(value)) out[key] = String(value);
    else out[key] = standing[key];
  }
  return out;
}

/// The preset last picked or saved on this screen, by name; `null` until
/// one is. The list shows nothing until then, whatever the settings happen
/// to match: a preset is something somebody chose, and a new list whose
/// defaults equal one that was saved from defaults has not chosen it.
let presetPicked = null;
/// The name last picked or saved, kept after the settings move away from it:
/// what the save box starts from, so saving a changed preset over itself is
/// Enter.
let presetNamed = "";

/// Whether the settings in force are what picking `p` puts in force.
function presetHolds(p) {
  const v = presetValues(p);
  return JSON.stringify(PRESET_KEYS.map((k) => v[k])) === JSON.stringify(PRESET_KEYS.map((k) => settings[k]));
}

function paintPresets() {
  const select = el("out-preset");
  const all = presets();
  select.innerHTML =
    `<option value="">${esc(all.length ? t("outset.presetPick") : t("outset.presetNone"))}</option>` +
    all.map((p) => `<option value="${esc(p.name)}">${esc(p.name)}</option>`).join("");
  // The one picked, while the settings are still what it put in force.
  const picked = presets().find((p) => p.name === presetPicked);
  const shown = picked && presetHolds(picked) ? picked.name : "";
  if (!shown) presetPicked = null;
  select.value = shown;
  el("preset-delete").disabled = !select.value;
}

el("out-preset").addEventListener("change", () => {
  const p = presets().find((x) => x.name === el("out-preset").value);
  if (!p) {
    presetPicked = null;
    paintPresets();
    return;
  }
  presetPicked = p.name;
  presetNamed = p.name;
  Object.assign(settings, presetValues(p));
  settings.prefix = prefixSafe(settings.prefix);
  const offered = [...el("out-container").options].map((o) => o.value);
  if (!offered.includes(settings.container)) settings.container = SETTING_DEFAULTS.container;
  settleOutput();
  showSettings();
  touch();
  tellFold();
  sayNote("outset.presetApplied", { name: p.name });
});

/// The name to save the settings on screen under, asked in a box of its own;
/// `null` when the box is closed without one. See `presetNamed`.
function askPresetName() {
  const box = el("preset-ask");
  const field = el("preset-ask-name");
  field.value = presets().some((p) => p.name === presetNamed) ? presetNamed : "";
  box.hidden = false;
  field.focus();
  field.select();
  return new Promise((resolve) => {
    let pressedOut = false;
    const done = (answer) => {
      box.hidden = true;
      box.removeEventListener("mousedown", down);
      box.removeEventListener("click", click);
      field.removeEventListener("keydown", key);
      el("preset-ask-ok").removeEventListener("click", ok);
      el("preset-ask-cancel").removeEventListener("click", cancel);
      resolve(answer);
    };
    const ok = () => {
      const name = field.value.trim();
      if (!name) {
        field.focus();
        return;
      }
      done(name);
    };
    const cancel = () => done(null);
    // Closed from the ground only by a press that began there, as the
    // media info box is: a selection dragged out of the field ends outside.
    const down = (ev) => { pressedOut = ev.target === box; };
    const click = (ev) => { if (ev.target === box && pressedOut) cancel(); };
    const key = (ev) => {
      // Esc as well as Enter belongs to the input method while it converts:
      // dropping a conversion closed the box with the name in it.
      if (ev.isComposing || ev.keyCode === 229) return;
      if (ev.key === "Enter") { ev.preventDefault(); ok(); }
      else if (ev.key === "Escape") { ev.preventDefault(); ev.stopPropagation(); cancel(); }
    };
    box.addEventListener("mousedown", down);
    box.addEventListener("click", click);
    field.addEventListener("keydown", key);
    el("preset-ask-ok").addEventListener("click", ok);
    el("preset-ask-cancel").addEventListener("click", cancel);
  });
}

el("preset-save").addEventListener("click", async () => {
  const name = await askPresetName();
  if (!name) return;
  const all = presets();
  const at = all.findIndex((p) => p.name === name);
  if (at >= 0 && !(await dialog.ask(t("outset.presetReplace", { name }), { title: t("outset.presetTitle"), kind: "warning" }))) {
    return;
  }
  const kept = {};
  for (const key of PRESET_KEYS) kept[key] = settings[key];
  if (at >= 0) all[at] = { name, settings: kept };
  else all.push({ name, settings: kept });
  prefs.set("outputPresets", all);
  presetPicked = name;
  presetNamed = name;
  paintPresets();
  sayNote("outset.presetSaved", { name });
});

el("preset-delete").addEventListener("click", async () => {
  const name = el("out-preset").value;
  if (!name) return;
  if (!(await dialog.ask(t("outset.presetDropAsk", { name }), { title: t("outset.presetTitle"), kind: "warning" }))) {
    return;
  }
  prefs.set("outputPresets", presets().filter((p) => p.name !== name));
  paintPresets();
  sayNote("outset.presetDropped", { name });
});
bindSetting("out-join", "joinAll", "checked");

// --- drop-downs that open upward -----------------------------------------
//
// Drawn here rather than by the platform, for both of this window's reasons:
// where a native popup opens is the platform's to decide -- the bitrate
// ladder at the foot of the file settings ran off the edge -- and what it is
// drawn in is the system's own light colours. The machinery is shared with
// the seam window, which has lists of its own. See `wireDrops`.
wireDrops();

/// Whether the audio is being rebuilt rather than carried through.
///
/// The controls under the mode -- codec, channels, rate, width, bitrate --
/// only describe an encode, and the other two modes do not run one over the
/// whole track:
/// `copy` runs none at all, and `smart` runs one on two frames per boundary,
/// where the whole point is that they come out the same shape as the frames
/// they are spliced between. So they answer to the mode.
function reencodingAudio() {
  return settings.audio === "reencode";
}

/// Whether what is being written has no bitrate to choose.
///
/// Linear PCM is not an encode but a transcription: its size is arithmetic
/// -- channels times bits times the sample rate -- and nothing about it is a
/// rate anyone can pick. The engine ignores the figure; the control says so
/// by going grey and showing the arithmetic instead.
///
/// The mode is part of the question. A codec left set to リニア PCM while
/// the mode is smart rendering is a setting the cut never reaches, and an
/// uncompressed size shown against a track that is being copied through
/// would be a number about a file nobody is writing.
function codecHasNoBitrate() {
  return reencodingAudio() && settings.audioCodec === "lpcm";
}

/// Put on screen what the chosen mode has a use for, and grey the rest.
///
/// The five rows under the mode all describe an encode, and two of the three
/// modes do not run one: kept on screen they would be five grey rows to read
/// past every time the panel is opened, so they are absent until すべて再エン
/// コード asks for them. They keep their values while away -- the settings
/// are the same fields either way, and nothing reads them into a cut that is
/// not re-encoding.
///
/// Inside the encode the last pair stays a matter of grey rather than
/// absence. Both rows belong to the encode being written and which of the two
/// is live moves with the codec, so hiding them would shuffle the panel under
/// the hand of whoever is choosing a codec.
function lockAudioDetail() {
  for (const row of document.querySelectorAll(".audio-detail")) {
    row.hidden = !reencodingAudio();
  }
  // The mirror image of the bitrate: a width belongs to the codec that
  // writes samples down, a bitrate to the codecs that describe them, and
  // each control is grey exactly where the other is not.
  el("out-audio-bits").disabled = !codecHasNoBitrate();
  el("out-audio-bitrate").disabled = codecHasNoBitrate();
}

/// The rates each codec is spoken in, and how high its ladder goes at a
/// given channel count.
///
/// The rungs are the rates the format itself has: AAC's are conventional and
/// the encoder will take anything, but AC-3 and DTS both carry the rate as a
/// number in a table, and a figure between two of them is one the encoder
/// rounds to whichever it pleases. Offering the table is offering what will
/// actually be written.
///
/// The ceilings are what the rate is worth at that many channels. 384 kbit/s
/// for stereo AAC and 640 for 5.1 is where a broadcast puts them with room
/// over the top; AC-3 is carried at 192 for stereo and 448 for 5.1 on a
/// disc, with 640 its own limit; DTS has two rates anyone uses, 768 and
/// 1536, and the ladder is the way between them.
///
/// Worth knowing, though it is not what sets these: an encoder has a ceiling
/// of its own and does not announce it. Asked for more than it can spend,
/// FFmpeg's AAC encoder writes less -- driven with noise at 48 kHz so that it
/// and not the material runs out first, mono walls near 218 kbit/s and stereo
/// near 250. So the top of the stereo ladder is headroom rather than a
/// promise: ask for 384 of stereo and what comes back is what the encoder
/// found worth spending.
///
/// 入力と同じ is not in the table: what the recording carries is not known
/// until each clip is read, and for a broadcast it is AAC, so AAC's ladder
/// is the one to show.
const AUDIO_LADDERS = {
  aac: {
    rungs: [64, 80, 96, 112, 128, 144, 160, 192, 224, 256, 320, 384, 448, 512, 640],
    ceiling: { 1: 192_000, 2: 384_000, 6: 640_000, 8: 640_000 },
  },
  ac3: {
    rungs: [64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640],
    ceiling: { 1: 192_000, 2: 384_000, 6: 640_000, 8: 640_000 },
  },
  dts: {
    rungs: [384, 512, 768, 960, 1024, 1152, 1280, 1408, 1536],
    ceiling: { 1: 768_000, 2: 1_536_000, 6: 1_536_000, 8: 1_536_000 },
  },
};
for (const l of Object.values(AUDIO_LADDERS)) {
  l.rungs = l.rungs.map((k) => k * 1000);
  l.max = l.rungs[l.rungs.length - 1];
}

/// The ladder the chosen codec is spoken in. LPCM has none: what it costs is
/// arithmetic rather than a choice, and `lpcmBitRate` does the sum.
function ladder() {
  return AUDIO_LADDERS[settings.audioCodec] || AUDIO_LADDERS.aac;
}

/// Every sound track a clip's cut will carry.
///
/// Which tracks are kept is answered in stream indices once the editor has
/// been in (`edit.dropStreams`) and in PIDs until then (`dropPids`) -- the
/// same two answers the export sends, resolved here the same way round.
///
/// Empty for a clip with no sound, and for one whose every sound track was
/// switched off: both come out of the cut the same way.
function keptAudio(clip) {
  // The container names the sound tracks, so this is answerable from the
  // cheap first look and does not wait for the walk. It matters: the
  // properties panel would otherwise say 音声: なし about a recording that
  // has sound, for as long as the walk in front of it takes.
  const i = factsOf(clip);
  if (!i || !i.has_audio) return [];
  const tracks = i.audio_tracks || [];
  // Read by a version that did not list the tracks: the main track is all
  // there is to go on, and it is the right answer wherever nothing was
  // switched off -- which is every recording that carries one track. Its
  // codec was not sent either, and an unnamed track is one nothing can be
  // decided about -- see `writableSound`.
  if (!tracks.length) {
    return [
      {
        codec: "",
        channels: i.audio_channels || 0,
        sample_rate: i.audio_sample_rate || 0,
        bits: i.audio_bits || 0,
      },
    ];
  }
  const dropped = opened(clip) ? clip.edit.dropStreams || [] : null;
  return dropped
    ? tracks.filter((a) => !dropped.includes(a.index))
    : tracks.filter((a) => !(clip.dropPids || []).includes(a.pid));
}

/// The sound track a clip's figures are to be taken from: the first one the
/// cut will keep.
///
/// Not the main track. libavformat calls the widest track the main one, and
/// on a pressed disc that is the English 5.1 sitting beside the Japanese
/// stereo -- so a clip that keeps only the second would still be shown as
/// 5.1, offered a downmix from it, and costed at six channels. The first
/// *kept* track is the one the output opens with, and that is what the one
/// figure these lines have room for should speak for.
///
/// Null for a clip with no sound, and for one whose every sound track was
/// switched off.
function audioOf(clip) {
  return keptAudio(clip)[0] || null;
}

/// What one clip's sound will cost per second written as linear PCM.
///
/// Channels times bit depth times the sample rate, and the only thing to
/// know beyond that is where each of the three comes from. The channels are
/// the output's, so a fold halves the figure. The depth is the recording's
/// -- 24 bits only where it has more than 16 in it, which off a broadcast it
/// never does -- and the engine settles it in `pcm_bits`.
///
/// The wrinkle is the container. Blu-ray's LPCM is the only shape a
/// transport stream can carry, and it writes its channels in pairs: an odd
/// count is padded with a silent one, so a mono track in a `.ts` costs two
/// channels' worth of bytes. Everywhere else the count is the count.
///
/// 0 for a clip with no sound, or one read by a version that did not say.
function lpcmBitRate(clip, container, sound = audioOf(clip)) {
  if (!sound) return 0;
  const channels = audioChannelsOut(clip, sound) || sound.channels || 0;
  // Except 32-bit samples, float or integer, written to a file of sound
  // alone with no width asked for: `plan_audio` keeps them at 32 there
  // (its `floats`), where `pcm_bits` -- and so `sound.bits` -- says 24.
  const kept32 =
    soundOnly() &&
    !isTsContainer(container) &&
    audioCodecOut() === "lpcm" &&
    !audioBitsOut() &&
    /^pcm_[sf]32[lb]e$/.test(sound.codec || "");
  const bits = audioBitsOut() || (kept32 ? 32 : sound.bits || 0);
  const rate = writableRate(audioRateOut() || sound.sample_rate || 0, container);
  if (!channels || !bits || !rate) return 0;
  const paid = isTsContainer(container) ? channels + (channels % 2) : channels;
  return paid * bits * rate;
}

function isTsContainer(container) {
  return container === "ts" || TS_LIKE.includes(container);
}

/// The rates Blu-ray LPCM -- the only linear PCM a transport stream can
/// declare -- is written at. Nothing between them, and nothing below 48.
const BLURAY_LPCM_RATES = [48000, 96000, 192000];

/// The rate a track will actually be written at, given the rate asked for
/// and where it is going.
///
/// Not every codec speaks every rate, and of the four this window offers one
/// codec falls short of the list: Blu-ray's LPCM has 48, 96 and 192 kHz and
/// nothing between, so 44.1 and 32 asked of a `.ts` come back as 48, while 96
/// -- which reaches here off a disc that was recorded at it, since that is
/// what the ceiling lets be chosen -- is written as asked, and so is a 96 kHz
/// recording carried through as 入力と同じ. AAC speaks all four; AC-3 and DTS
/// have neither 96 nor anything above 48, and there the window is told so by
/// the engine and greys the rate out rather than moving it. The plain
/// big-endian PCM every other container gets lists no rates at all and takes
/// anything.
///
/// The engine settles this in `audio::writable_rate` and the window has to
/// arrive at the same answer, because what this decides is the figure shown
/// in place of an uncompressed track's bitrate -- and a figure about a file
/// nobody is writing would be worse than no figure at all. The nearest rate
/// the encoder lists, and the higher of two equally near, which is the same
/// tie the engine breaks in `encoder_rate`.
function writableRate(hz, container) {
  if (!hz || settings.audioCodec !== "lpcm" || !isTsContainer(container)) return hz;
  return BLURAY_LPCM_RATES.reduce((best, r) => {
    const near = Math.abs(r - hz) - Math.abs(best - hz);
    return near < 0 || (near === 0 && r > best) ? r : best;
  });
}

/// What to write in the bitrate control for linear PCM, which is told rather
/// than asked.
///
/// The setting is one answer for a whole list, and the clips in it need not
/// cost the same -- a stereo recording beside a 5.1 one, read as 入力と同じ,
/// is two figures. Naming a range says that honestly; naming one of them
/// would be picking a clip at random and calling it the answer.
function lpcmLabel() {
  // Every track: each is written at its own count, so a disc's 5.1 track
  // folded to stereo beside one left alone is two figures in one row.
  const rates = ready()
    .flatMap((c) => keptAudio(c).map((a) => lpcmBitRate(c, containerFor(c), a)))
    .filter((b) => b > 0);
  const distinct = [...new Set(rates)].sort((a, b) => a - b);
  if (!distinct.length) return t("bitrate.none");
  const kbps = (b) => b / 1000;
  return distinct.length === 1
    ? t("bitrate.fixed", { rate: kbps(distinct[0]) })
    : t("bitrate.fixedRange", { from: kbps(distinct[0]), to: kbps(distinct[distinct.length - 1]) });
}

/// The ceiling for any channel count, named or not.
///
/// The counts the control offers are named. A recording read as 入力と同じ
/// can be any count at all, and one of those takes the ceiling of the next
/// count up -- a 4-channel recording is nearer 5.1 than it is stereo.
function bitrateCap(channels) {
  const l = ladder();
  if (!channels) return l.max;
  const key = Object.keys(l.ceiling)
    .map(Number)
    .find((n) => n >= channels);
  return key ? l.ceiling[key] : l.max;
}

/// How many channels the ceiling should be worked out for.
///
/// An explicit choice answers for itself. 入力と同じ does not, and the
/// setting is one answer for a whole list that may hold both a 5.1 recording
/// and a stereo one -- so it is the widest track in the list that decides,
/// which is the widest the ceiling could have to cover. An empty list decides
/// nothing and the whole ladder is offered.
function channelsForCap() {
  if (settings.audioChannels) return Number(settings.audioChannels);
  const counts = ready().map((c) => {
    const sound = audioOf(c);
    return (sound && sound.channels) || 0;
  });
  return counts.length ? Math.max(...counts) : 0;
}

// --- what may actually be written ----------------------------------------
//
// The five controls above offer what these formats are ordinarily asked for,
// and not every one of those can be written. Blu-ray LPCM -- the only linear
// PCM a transport stream can declare -- has 48, 96 and 192 kHz and nothing
// between, so 44.1 kHz asked of a `.ts` is a rate that will not come out.
// DTS is written mono, stereo, quad, 5.0 or 5.1 and in no other count, and
// its frame has to be long enough to describe every channel in it, which
// puts a floor under the bitrate that moves with the channels and with the
// rate: 5.1 at 48 kHz is not written under about 670 kbit/s, and 384 kbit/s
// asked of it is a cut that stops where the encoder is opened.
//
// So the window offers what can be written and greys the rest. What can be
// is not a table kept here: the answers are libav's encoders' own, the
// encoders are whatever FFmpeg the build was linked against, and a table
// here would go quietly out of date. The engine is asked instead, and
// answers by opening encoders and seeing.

/// Every sound track this list will write, as the engine wants it described.
///
/// Every track and not the first: the cut writes them all, each through an
/// encoder of its own, and a screen that answered for the first would offer
/// a codec the second cannot be written in.
function writtenTracks() {
  return ready().flatMap((c) =>
    keptAudio(c).map((a) => ({
      codec: a.codec || "",
      channels: a.channels || 0,
      rate: a.sample_rate || 0,
      bits: a.bits || 0,
      ts: isTsContainer(containerFor(c)),
    })),
  );
}

/// The recording's own codec, in the engine's spelling of it: an empty
/// control is the absence of a choice here and `source` there.
const asCodec = (v) => v || "source";

/// The lists being asked about, which are the controls' own.
///
/// Read off the controls rather than written out again, so that a codec
/// added to the window is a codec asked about. The bitrate control is the
/// exception: its options are built from the answer to this, so what is
/// asked about there is the ladder the answer will be drawn from.
function audioOffer() {
  const values = (id) => [...el(id).options].map((o) => o.value);
  return {
    // 入力と同じ is an empty control and a named codec in the engine.
    codecs: values("out-audio-codec").map(asCodec),
    channels: values("out-audio-channels").map(Number),
    rates: values("out-audio-rate").map(Number),
    bits: values("out-audio-bits").map(Number),
    bitrates: ladder().rungs.filter((b) => b <= bitrateCap(channelsForCap())),
  };
}

/// What the engine has said can be written, kept by the question it answers.
///
/// The answer takes a few dozen encoder opens, which is why it is asked for
/// off the UI thread and why it is kept: the panel is redrawn on every
/// keystroke in the prefix field, and none of those change the answer. Null
/// while there is no answer yet -- the first draw after a setting changes
/// offers everything, and the answer, when it lands, draws the panel again.
const soundLimits = new Map();
const soundAsked = new Set();

function writableSound() {
  // The controls are only on screen while the whole track is being rebuilt,
  // and only then does anything reach an encoder. There is nothing to refuse
  // in a mode that copies frames.
  if (!reencodingAudio()) return null;
  const tracks = writtenTracks();
  // A list with nothing in it yet, or nothing with sound in it: no track to
  // answer for, and no answer worth greying a control on.
  if (!tracks.length) return null;
  const held = {
    codec: asCodec(settings.audioCodec),
    channels: Number(settings.audioChannels) || 0,
    rate: Number(settings.audioRate) || 0,
    bits: Number(settings.audioBits) || 0,
    bitrate: Number(settings.audioBitrate) || 0,
  };
  const offer = audioOffer();
  const ask = { tracks, held, offer };
  const key = JSON.stringify(ask);
  if (soundLimits.has(key)) return soundLimits.get(key);
  if (invoke && !soundAsked.has(key)) {
    soundAsked.add(key);
    invoke("audio_limits", ask)
      .then((can) => {
        soundLimits.set(key, can);
        soundAsked.delete(key);
        renderOutset();
      })
      .catch((e) => {
        soundAsked.delete(key);
        jlog(`audio_limits: ${e}`);
      });
  }
  return null;
}

/// Where a control goes when what it was holding cannot be written.
///
/// 入力と同じ, which is not an answer but the absence of one, and so is
/// always somewhere to fall back to. The rate is the exception: a rate a
/// codec cannot speak is one the engine would write at the nearest it can,
/// so the control is put where the file would have gone rather than made to
/// forget the question was asked.
///
/// Except when the rate is over the ceiling, which is the other reason it
/// can be refused. A rate above what the recording was sampled at is not one
/// the engine would move -- it would write it, and that is the whole point
/// of refusing it -- so there is no place the file was going to fall to.
/// Nearest would be a resample of every other clip in the list, chosen by
/// nobody, so it goes to 入力と同じ with the other two.
function insteadOf(key, was, allowed, ceiling) {
  if (key === "audioRate" && was && !(ceiling && Number(was) > ceiling)) {
    const want = Number(was);
    const near = allowed
      .filter((v) => v)
      .map(Number)
      .sort((a, b) => Math.abs(a - want) - Math.abs(b - want) || b - a)[0];
    if (near) return String(near);
  }
  return allowed.includes("") ? "" : allowed[0] || "";
}

/// The most each of the three sample settings may be offered at: what the
/// recording already has in it.
///
/// A re-encode can write more channels than were sent, a faster grid than
/// was sampled, or wider samples than were recorded, and each of those is a
/// bigger file holding exactly the sound that went in. An upmix invents the
/// channels it spreads into; a resample upwards draws the same curve through
/// more points; a 16 bit recording written 24 bits wide pads every sample
/// with zeroes. None of the three is a thing to offer someone shortening a
/// broadcast, so these controls offer the way down and `入力と同じ`, and
/// nothing above what came in.
///
/// 96 kHz is on the rate's list for the recordings that have it -- a Blu-ray
/// carrying LPCM or lossless sound at 96 -- and is greyed out under a
/// broadcast for the same reason 24 bit is: 48 kHz sampled and written at 96
/// is the same curve drawn through more points.
///
/// The least of the tracks rather than the most. The setting is one answer
/// for the whole list and every track in it is written through it, so an
/// answer above the narrowest track's own would raise that one -- and a
/// pressed disc that carries English 5.1 beside Japanese stereo is a single
/// recording with both in it. A zero is a track that never said, which
/// decides nothing, and a list with nothing readable in it yet decides
/// nothing either: there the whole list is offered, as it was before there
/// was anything to ask.
function soundCeiling() {
  // The mode is part of the question, as it is everywhere else on this
  // panel: the rows are off the screen while frames are being copied, and
  // nothing reads what they hold into a cut that is not re-encoding.
  if (!reencodingAudio()) return { channels: 0, rate: 0, bits: 0 };
  const tracks = writtenTracks();
  const least = (of) => {
    const said = tracks.map(of).filter((v) => v > 0);
    return said.length ? Math.min(...said) : 0;
  };
  return {
    channels: least((t) => t.channels),
    rate: least((t) => t.rate),
    bits: least((t) => t.bits),
  };
}

/// What a control is holding, unless that is more than the recording has.
///
/// `lockUnwritable` takes a control off such an answer as soon as the panel
/// is drawn, and it is drawn again whenever a clip finishes being read. This
/// is the same arithmetic done where the answer is used, so that a count
/// chosen against a 5.1 recording cannot reach the cut of a stereo one that
/// joined the list after it. A ceiling of zero is a list that decides
/// nothing, and there what is held stands.
function under(want, ceiling) {
  if (!want) return null;
  return ceiling && want > ceiling ? null : want;
}

/// Which containers the engine has said this list can be written into, kept
/// by the question it answers.
///
/// The engine is asked rather than a table kept here, exactly as the audio
/// controls ask it: what a container holds belongs to the muxers this build
/// was linked against, and a copy of that kept on the screen would drift
/// from them. See `carry` in the engine.
///
/// Null while there is no answer yet, and null for a list nothing has been
/// read out of. Everything is offered then: a control greyed before there is
/// a recording to grey it for says the program cannot write something when
/// all it means is that it has not been asked.
const containerCan = new Map();
const containerAsked = new Set();

function writableContainers() {
  const list = ready();
  const facts = list.map(factsOf);
  if (!list.length || facts.some((i) => !i || !i.codec)) return null;
  const once = (names) => [...new Set(names.filter(Boolean))];
  const lower = (s) => String(s || "").toLowerCase();
  const ask = {
    // Read off the control rather than written out again, so a container
    // added to the window is a container asked about. Less 音声のみ, which
    // is not a container for pictures and is not a question the engine has
    // an answer to.
    want: [...el("out-container").options]
      .map((o) => o.value)
      .filter((v) => v && v !== "sound"),
    video: once(facts.map((i) => lower(i.codec))),
    // A whole track re-encoded goes out as the encoder's codec: a 4K
    // broadcast's LATM is written as plain AAC, which an MP4 holds, and the
    // engine declares it so (see `encoder_for` in the cut).
    audio: once(
      list.flatMap((c) =>
        keptAudio(c).map((a) => {
          const codec = lower(a.codec);
          return codec === "aac_latm" && reencodingAudio() ? "aac" : codec;
        })
      )
    ),
    // What the sound will be written as, which is what the cut is sent.
    asked: audioCodecOut() || "",
    // Uncompressed pictures, which a container takes or not by their layout
    // rather than by the codec's name: the engine reads it off the file, as
    // the cut does. Nothing to open for any other recording.
    raw: once(list.filter((c, i) => lower(facts[i].codec) === "rawvideo").map((c) => c.path)),
  };
  const key = JSON.stringify(ask);
  if (containerCan.has(key)) return containerCan.get(key);
  if (invoke && !containerAsked.has(key)) {
    containerAsked.add(key);
    invoke("containers_holding", ask)
      .then((can) => {
        containerCan.set(key, can);
        containerAsked.delete(key);
        renderOutset();
      })
      .catch((e) => {
        containerAsked.delete(key);
        jlog(`containers_holding: ${e}`);
      });
  }
  return null;
}

/// Grey the containers this list cannot be written into.
///
/// There used to be one answer here and it was WebM, on the grounds that
/// every other container takes whatever reaches it. That stopped being true
/// when VP8, VP9 and AV1 were taken as input: a transport stream has no
/// stream type for any of the three, declares them as private data of no
/// stated kind, and writes the file without complaint -- and every player
/// reads it back as no pictures at all. QuickTime turns the three away
/// outright, and lossless sound with them. So each container is asked about
/// now, and about the sound as well as the pictures.
///
/// 入力と同じ is never greyed. It is the absence of a choice rather than a
/// container: each recording goes back into the kind it came out of, which
/// held those codecs already.
function lockContainer() {
  const can = writableContainers();
  for (const opt of el("out-container").options) {
    // 音声のみ is never greyed and is never asked about: what it holds is
    // the sound, which every recording in the list has or has not, and a
    // recording with none is already answered for elsewhere. The engine's
    // list is about containers for pictures.
    opt.disabled = !!can && !!opt.value && opt.value !== "sound" && !can.includes(opt.value);
  }
  if (!can || !settings.container || settings.container === "sound") return;
  if (can.includes(settings.container)) return;
  // Held and no longer writable: back to 入力と同じ, which is always
  // somewhere to fall back to.
  settings.container = "";
  el("out-container").value = "";
}

/// Grey out every answer that cannot be written or would be more than the
/// recording has, and take a control off one it is already holding.
///
/// Greyed rather than dropped from the list. Which answers are missing is
/// the one thing a shortened list cannot say, and a codec that is absent
/// because of the recording in the list looks like a codec this program does
/// not have.
function lockUnwritable() {
  const can = writableSound();
  const cap = soundCeiling();
  // A zero and a `source` are the engine's way of saying the recording's
  // own, which is the empty option at the top of every one of these lists.
  const named = (v) => (!v || v === "source" ? "" : String(v));
  for (const [id, key, told, ceiling] of [
    ["out-audio-codec", "audioCodec", can && can.codecs.map(named), 0],
    ["out-audio-channels", "audioChannels", can && can.channels.map(named), cap.channels],
    ["out-audio-rate", "audioRate", can && can.rates.map(named), cap.rate],
    ["out-audio-bits", "audioBits", can && can.bits.map(named), cap.bits],
  ]) {
    const select = el(id);
    // Two questions asked of the same list, and an answer has to pass both:
    // whether an encoder will write it, which is null until the engine has
    // said, and whether it is more than the recording has, which is
    // arithmetic and needs nobody asked. 入力と同じ passes every ceiling --
    // it is the recording's own figure by definition.
    const offered = [...select.options].map((o) => o.value);
    const allowed =
      told || ceiling
        ? offered.filter((v) => (!told || told.includes(v)) && (!ceiling || Number(v) <= ceiling))
        : null;
    // No answer, or none yet: everything is on offer again rather than left
    // grey on the strength of a question that is no longer being asked.
    for (const opt of select.options) opt.disabled = !!allowed && !allowed.includes(opt.value);
    if (!allowed || allowed.includes(settings[key])) continue;
    settings[key] = insteadOf(key, settings[key], allowed, ceiling);
    select.value = settings[key];
  }
}

/// Put the rungs worth offering in the bitrate control, and bring the answer
/// it is holding inside them.
function fillBitrates() {
  const select = el("out-audio-bitrate");
  // A codec with no rate to choose gets a dash and nothing else, and the
  // setting goes with it: a figure left standing behind a greyed-out control
  // would come back the moment the codec changed, as an answer nobody gave.
  const none = codecHasNoBitrate();
  const cap = bitrateCap(channelsForCap());
  // Under the ceiling, and above whatever floor the codec has at this many
  // channels and this rate: DTS has one and it moves with both, so which
  // rungs are worth offering is the engine's answer rather than the
  // ladder's. No answer yet means the ladder, which is what was offered
  // before there was anything to ask.
  const can = writableSound();
  const rungs = none
    ? []
    : ladder().rungs.filter((b) => b <= cap && (!can || can.bitrates.includes(b)));
  if (none) settings.audioBitrate = "";
  // What a greyed-out LPCM control says: not a dash, which would leave the
  // one question it is there to answer unanswered, but the figure the file
  // will actually be written at.
  const told = none ? lpcmLabel() : "";
  // Rebuilt only when it would come out different -- which the language is
  // part of, since おまかせ is a word and not a number, the codec is, since
  // two of them count in different numbers, and the told figure is, since it
  // moves with the clips in the list and the channels asked of them.
  const sig = `${currentLang()}|${settings.audioCodec}|${rungs.join(",")}|${told}`;
  if (select.dataset.sig !== sig) {
    select.dataset.sig = sig;
    select.innerHTML = none
      ? `<option value="">${esc(told)}</option>`
      : `<option value="" data-i18n="bitrate.auto">${esc(t("bitrate.auto"))}</option>` +
        rungs.map((b) => `<option value="${b}">${b / 1000} kbps</option>`).join("");
  }
  // A rate the list no longer offers -- the channel count came down under it,
  // the codec changed to one that counts in other numbers, or a project was
  // written by a version whose ladder had other rungs -- is taken to the
  // nearest rung at or below it rather than thrown away.
  const want = Number(settings.audioBitrate) || 0;
  if (want && !rungs.includes(want)) {
    settings.audioBitrate = String(rungs.filter((b) => b <= want).pop() ?? rungs[0] ?? "");
  }
  select.value = settings.audioBitrate;
}

/// How many channels a row's sound is written with, as the engine is asked
/// for it.
///
/// The row's own answer where it has one, and the screen's where it has not.
/// A control that is greyed out still holds whatever it was last set to --
/// that is the point of greying it out rather than clearing it -- so the
/// screen's is read only while the sound is being written at all; a row's own
/// is not, because choosing one *is* asking for the sound to be written. See
/// `refolds`.
///
/// Held under what the recording actually carries either way: spreading a
/// stereo track into 5.1 adds a file's worth of size and not a sound.
///
/// About one track, the first the cut keeps unless another is named: the
/// lines that have room for one figure speak for that one. See `audioOf`.
function audioChannelsOut(clip, track = clip ? audioOf(clip) : null) {
  const mine = askedOf(clip, track);
  if (mine) return under(mine, track.channels > 0 ? track.channels : 0);
  return screenChannels();
}

/// The screen's channel count, which every track without an answer of its
/// own is written with. Null while the sound is not being written at all.
function screenChannels() {
  if (!reencodingAudio()) return null;
  return under(Number(settings.audioChannels), soundCeiling().channels);
}

/// What a track's own answer is kept under in `audioChannels`. A track read
/// by a version that did not list them has no index, and is every track.
const trackKey = (track) => String(track.index ?? "*");

/// The count a row asked of one of its tracks, or 0 where it asked nothing.
///
/// Nothing under そのままコピー, which carries every track as it is: the
/// quick properties grey the choice out then, and the answer kept for later
/// must not go on folding the track behind that.
function askedOf(clip, track) {
  if (settings.audio === "copy") return 0;
  const table = clip && track ? clip.audioChannels : null;
  if (!table) return 0;
  return Number(table[trackKey(track)] ?? table["*"]) || 0;
}

/// Give one of a row's tracks its own count, or take it away with 0.
///
/// A count that was every track's -- see `asAsked` -- is spelled out track
/// by track first, so that answering for one of them leaves the others
/// where they were rather than taking the old answer away from all of them.
function setAsked(clip, track, want) {
  const table = {};
  for (const [k, v] of Object.entries(clip.audioChannels || {})) {
    if (k !== "*") table[k] = v;
  }
  for (const a of keptAudio(clip)) {
    const n = askedOf(clip, a);
    if (n) table[trackKey(a)] = n;
  }
  if (want) table[trackKey(track)] = want;
  else delete table[trackKey(track)];
  clip.audioChannels = Object.keys(table).length ? table : null;
}

/// What the engine is told about a row's channels: the count every track
/// without an answer of its own takes, and each answer by stream index.
function channelsAsked(clip) {
  let every = screenChannels();
  const each = [];
  for (const a of keptAudio(clip)) {
    if (!askedOf(clip, a)) continue;
    const n = audioChannelsOut(clip, a) || 0;
    if (a.index == null) every = n || null;
    else if (n) each.push([a.index, n]);
  }
  return { audioChannels: every, audioTrackChannels: each };
}

/// Whether a track is written afresh rather than having its frames go
/// through: the screen asked for every track to be, or this one was asked
/// for a count it does not have.
///
/// Lossless sound is the exception, as it is in the cut: it is carried
/// whole whatever is asked of it, unless another codec was named. See
/// `carried_whole` in the engine.
function rewritten(clip, track) {
  const whole = ["dts", "truehd", "mlp"].includes(track.codec) && (audioCodecOut() || track.codec) === track.codec;
  return !whole && (reencodingAudio() || refolds(clip, track));
}

/// Whether a track's own answer changes how many channels it has -- which is
/// what makes the engine write it afresh. Stereo asked of a stereo track is
/// the track as it is, and it goes the way the screen says.
function refolds(clip, track) {
  if (!askedOf(clip, track)) return false;
  const n = audioChannelsOut(clip, track);
  return !!n && n !== track.channels;
}

function audioBitrateOut() {
  if (!reencodingAudio() || codecHasNoBitrate()) return null;
  return settings.audioBitrate ? Number(settings.audioBitrate) : null;
}

function audioRateOut() {
  if (!reencodingAudio()) return null;
  return under(Number(settings.audioRate), soundCeiling().rate);
}

/// Only where samples are what is being written. Everywhere else the control
/// is grey, and what a grey control is holding must not reach the cut behind
/// the screen's back.
function audioBitsOut() {
  if (!codecHasNoBitrate()) return null;
  return under(Number(settings.audioBits), soundCeiling().bits);
}

function audioCodecOut() {
  return reencodingAudio() && settings.audioCodec ? settings.audioCodec : null;
}

/// The screen's answers about the sound as the engine is sent them. Taken with
/// the file's name: a container changed in the seconds before the cut began
/// sent the new one's codec for a file named by the old one.
const audioAsked = () => ({
  audioCopy: settings.audio === "copy",
  audioReencode: reencodingAudio(),
  audioCodec: audioCodecOut(),
  audioBitrate: audioBitrateOut(),
  audioSampleRate: audioRateOut(),
  audioBits: audioBitsOut(),
});

/// What a chosen codec is called on screen. Empty for 入力と同じ, which is
/// not a codec but the absence of a choice.
function codecLabel() {
  const want = audioCodecOut();
  if (!want) return "";
  // The list's own names, except that リニア PCM（非圧縮） is a label for a
  // menu and too long for a line that also has to hold the channels and the
  // rate.
  return want === "lpcm" ? t("codec.lpcm.short") : t(`codec.${want}`);
}

/// What is happening to the audio, when it is not being copied.
///
/// The notes on the output screen are about pictures -- that is what it shows
/// -- and "the whole clip is copied losslessly" stops being true of the file
/// the moment the audio is re-encoded from end to end, which a downmix always
/// is. So the picture's own claim carries this after it.
///
/// `fit` is what a join has settled about this row -- a track that does not
/// match the master's is written afresh however the settings are set, because
/// a track is declared once and what the stream says has to describe every
/// frame on it. Said only where the settings have not already said it.
///
/// Said per track, since each track is answered for apart from the others:
/// the ones written afresh are named, and the ones whose frames go through
/// are left out. Where every track is written the same way the tracks are
/// not counted off one by one -- 音声は再エンコードします says it once.
function audioNote(clip, fit = null) {
  const all = soundOnly() ? keptAudio(clip).slice(0, 1) : keptAudio(clip);
  const tracks = all.filter((a) => rewritten(clip, a));
  if (!tracks.length) return fit && fit.audio ? " " + t("out.audioConformed") : "";
  const what = tracks.map((a) => {
    const from = a.channels || 0;
    const to = audioChannelsOut(clip, a) || from;
    // Which way it goes is the recording's to decide, not the setting's: one
    // list can hold a 5.1 recording and a stereo one, and 2ch asked of both
    // folds the first and spreads the second.
    if (from && to && to !== from) {
      return [to < from ? "out.soundDownmixed" : "out.soundUpmixed", { from: chLabel(from), to: chLabel(to) }];
    }
    const codec = codecLabel();
    return codec ? ["out.soundAsCodec", { codec }] : ["out.soundReencoded", {}];
  });
  const alike = tracks.length === all.length && what.every((w) => JSON.stringify(w) === JSON.stringify(what[0]));
  const said = alike
    ? [t(what[0][0], { ...what[0][1], who: t("out.soundWho") })]
    : tracks.map((a, k) =>
        t(what[k][0], {
          ...what[k][1],
          who: all.length > 1 ? t("out.soundWhoN", { n: all.indexOf(a) + 1 }) : t("out.soundWho"),
        }),
      );
  return " " + t("out.audioParen", { what: said.join(t("out.soundSep")) });
}

/// A sample rate as it is spoken: 48 kHz, 44.1 kHz.
function khzLabel(hz) {
  return `${hz % 1000 ? (hz / 1000).toFixed(1) : hz / 1000} kHz`;
}

/// What the output's audio will be, in the format panel.
///
/// A line per track the cut writes, the way the quick properties list them:
/// each track has its own count, so each can be folded, re-encoded or left
/// alone apart from the others. An audio file is written with the first
/// track only, and says only that.
///
/// `conformed` where the join writes the clip's one track afresh, whatever
/// the settings say (`fit.audio`).
function audioSummary(clip, container, conformed = false) {
  const tracks = soundOnly() ? keptAudio(clip).slice(0, 1) : keptAudio(clip);
  if (!tracks.length) return soundLine(0, t("media.audioNo"));
  return tracks
    .map((a, k) => soundLine(tracks.length > 1 ? k + 1 : 0, trackSummary(clip, a, container, conformed)))
    .join("\n");
}

/// What one track will be written as, for `audioSummary`.
function trackSummary(clip, sound, container, conformed = false) {
  const from = sound.channels || 0;
  const to = audioChannelsOut(clip, sound) || from;
  const down = !!(from && to && to !== from);
  // Here the figure can be exact, because here there is one clip: the
  // control above has a whole list to answer for and may only be able to
  // name a range.
  const rate = codecHasNoBitrate() ? lpcmBitRate(clip, container, sound) : audioBitrateOut();
  const detail = [];
  const codec = codecLabel();
  if (codec) detail.push(codec);
  if (from) detail.push(down ? `${chLabel(from)} → ${chLabel(to)}` : chLabel(from));
  // The rate only when it is changing. The line has room for what the
  // settings are doing to the sound, not for restating what the recording
  // already was -- the format panel above says that.
  const hzFrom = sound.sample_rate || 0;
  const hzTo = writableRate(audioRateOut() || hzFrom, container);
  if (hzFrom && hzTo !== hzFrom) detail.push(`${khzLabel(hzFrom)} → ${khzLabel(hzTo)}`);
  // The width, on the other hand, only exists as a choice: it is grey unless
  // linear PCM is what is being written, and then it is the whole story of
  // what the track will cost.
  const bits = audioBitsOut();
  if (bits) detail.push(`${bits} bit`);
  if (rate) detail.push(`${rate / 1000} kbps`);
  // How the track is produced, which is the screen's answer unless the row
  // has asked this track for a different count: nothing but an encoder
  // delivers one, so the track says re-encode however the screen is set.
  // See `refolds`.
  const mode = t(
    `audio.${conformed || reencodingAudio() || refolds(clip, sound) ? "reencode" : settings.audio}.short`
  );
  return detail.length ? t("outset.audioLine", { mode, detail: detail.join(", ") }) : mode;
}

// --- what a disc's index will say ----------------------------------------
//
// A file's name is the whole of what a cut of a recording is called: put
// `cut_2026年08月17日01時00分-BS11...ts` in a folder and everything about it
// is on the row. A disc is not like that. Its streams are called `00001.m2ts`
// and everything a person reads -- the programme, the night it went out, the
// name of the disc itself -- is in the index beside them, which is a place
// that has to be *filled in*.
//
// So the answer is gathered rather than derived. A recording read off a disc
// arrived with the name and the moment its own playlist carried; a broadcast
// recording carries them in its own tables and is asked. Either can be typed
// over, because a name nobody can correct is a name that is wrong forever.

/// Whether a disc is what this run will produce.
///
/// Written as a declaration rather than as a name bound to an arrow because
/// the screen is drawn once on the way past this point in the file, and a
/// name that is not bound yet is an error rather than a false.
function bdavMode() {
  return settings.mode === "bdav";
}

/// What the recording says about its own programme, asked once per clip.
///
/// Cheap -- it is a read of the first few megabytes -- but not free, and the
/// answer cannot change while the file does not. `{}` for a recording that
/// says nothing, so that "asked and it said nothing" is not asked again.
///
/// The ask itself is held, not just its answer: the screen and the disc's
/// own name both want this, and two callers arriving while the file is being
/// read should wait on the one read rather than start a second.
async function askProgramme(clip) {
  if (clip.said) return clip.said;
  clip.asking ??= readProgramme(clip);
  return clip.asking;
}

/// The read itself. Held on the clip while it is running and let go of when
/// the answer is on the clip instead.
async function readProgramme(clip) {
  try {
    clip.said = (await invoke("programme", { path: clip.path })) || {};
  } catch {
    clip.said = {};
  }
  clip.asking = null;
  return clip.said;
}

/// What a disc's index will call this recording.
///
/// In order: what somebody typed, what the disc it came off called it, what
/// the broadcast says it is, and -- for a recording that has been through
/// tools that kept none of that -- the name of the file, which is at least
/// something a person chose once.
function programmeOf(clip) {
  if (clip.programme) return clip.programme;
  // A row renamed in the list is a row somebody has named, which beats what
  // the recording or the disc it came off says about itself. The field on the
  // output screen still wins: that one is about the disc.
  if (clip.renamed) return clip.renamed;
  if (clip.stem) return clip.name;
  const said = clip.said || {};
  return said.name || stemOf(clip.path);
}

/// And when it says the recording was made. The disc's answer first: it is
/// the one a person has already seen in a list of recordings.
///
/// These three and the number below hold whatever will be written, which is
/// what the recording arrived with until somebody types over it -- so `null`
/// is "nobody has said" and falls through to what the recording says about
/// itself, while an empty string is an answer: leave the field on the disc
/// empty. Which is a thing a real disc does. The authoring tool's disc
/// writes the programme and the date and leaves the channel and the
/// description blank, because a file handed to it is not a broadcast.
///
/// The name is not like that -- see `programmeOf`, which fills an emptied
/// field back in. A nameless row in a recorder's list is the one outcome
/// nobody wants.
function madeOf(clip) {
  return clip.made ?? (clip.said || {}).made ?? null;
}

/// What the broadcaster said the programme was: the sentence a listing
/// carries, and the cast and staff under it. A recorder writes this into the
/// playlist beside the name, and shows it when the programme is selected.
function descriptionOf(clip) {
  return clip.description ?? (clip.said || {}).description ?? null;
}

/// The channel it came off, and the three digits a viewer knows that channel
/// by -- 0 for a terrestrial recording, whose three digits are in a table
/// this does not read. Field by field, so a disc that named the programme
/// and not the channel still takes the channel from the stream.
function channelOf(clip) {
  return clip.channel ?? (clip.said || {}).channel ?? null;
}

function channelNumberOf(clip) {
  return clip.channelNumber ?? (clip.said || {}).channel_number ?? 0;
}

/// How much room each of the index's texts has, in bytes of ARIB code.
///
/// The playlist gives the name a length byte and 255 bytes, the channel 20,
/// and the description everything between where it starts and where the play
/// items do. See `rpls` in `bdav.rs`, where these are the same four numbers.
const ROOM = { name: 255, channel: 20, about: 1200 };

/// What a text will cost in the field it is going into.
///
/// The index's texts are ARIB eight-unit code rather than UTF-8, and what
/// does not fit is cut off at the far end without anybody being told. So it
/// is counted here, where there is still somebody to tell.
///
/// The same arithmetic `arib::encode_within` does: an ASCII character is a
/// byte, anything else is a JIS pair, and the first character of a run costs
/// two bytes more for the shift into the set it is written against. A space
/// and a line break are in neither set and leave the state alone.
function aribBytes(text) {
  let n = 0;
  let mode = null;
  for (const c of text) {
    // `\` and `~` are the two cells JIS X 0201 spends on the money sign and
    // the overline, so they go through the wide set as themselves.
    const narrow =
      c === "¥" || c === "‾" || (c >= "!" && c <= "~" && c !== "\\" && c !== "~");
    const against = c === "\n" || c === " " ? null : narrow ? "alnum" : "kanji";
    if (against && against !== mode) {
      n += 2;
      mode = against;
    }
    n += against === "kanji" ? 2 : 1;
  }
  return n;
}

/// A moment as the playlist carries it: `2026-08-17 01:00:00`, or null for
/// anything that cannot be read as one.
///
/// The same bounds `si::Began::parse` holds to, because that is what will
/// read this back -- and a date it cannot read is written as no date at all.
/// What is looser here is only the typing: slashes for dashes, a `T` for the
/// space, a missing seconds field and single digits are all understood and
/// come back in the one shape the disc uses.
function madeParse(text) {
  const m = /^\s*(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})[ T](\d{1,2}):(\d{1,2})(?::(\d{1,2}))?\s*$/.exec(
    text
  );
  if (!m) return null;
  const [y, mo, d, h, mi, se] = m.slice(1).map((v) => Number(v || 0));
  if (y < 1970 || y > 2200 || mo < 1 || mo > 12 || d < 1 || d > 31) return null;
  if (h > 23 || mi > 59 || se > 59) return null;
  const pad = (n, w = 2) => String(n).padStart(w, "0");
  return `${pad(y, 4)}-${pad(mo)}-${pad(d)} ${pad(h)}:${pad(mi)}:${pad(se)}`;
}

/// The marks a recording has, on the timeline the editor draws.
///
/// The editor's, once it has been open on the row. Before that, a recording
/// off a disc still has the disc's own chapter points: the editor puts them
/// down as marks on a first visit, and a row written out without one had
/// nothing at all -- a disc read in and written straight back out lost every
/// chapter it had, and a file lost its `.keyframe`. So they are put down here
/// the way `applyDiscChapters` puts them down there: off the stream's clock
/// by the container's start, dropped where they fall outside the material,
/// and those just ahead of the first picture moved onto it.
function marksOf(clip) {
  // An edit left before the disc's chapters were put down (`chaptersDue` in
  // `main.js`) has not had its say about them yet, and they are still owed.
  const own = clip.edit ? clip.edit.keyframes : [];
  if (clip.edit && !clip.edit.chaptersDue) return own;
  const i = clip.info;
  if (!i || !Number.isFinite(i.start_time) || !clip.chapters || !clip.chapters.length) return own;
  const first = i.first_point || 0;
  const out = clip.chapters
    .map((t) => t - i.start_time)
    .filter((t) => t >= first - 0.5 && t <= i.duration + 1e-6)
    .map((t) => Math.max(t, first))
    .concat(own);
  out.sort((a, b) => a - b);
  // And one mark to a frame, as `addKeyframes` keeps them: two points moved
  // onto the first picture, or a playlist that marks one instant twice, were
  // two marks here -- counted twice on the row and written twice into the
  // `.keyframe`.
  const half = 0.5 / (i.fps > 0 ? i.fps : 30);
  return out.filter((t, k) => k === 0 || t - out[k - 1] > half);
}

/// The subtitles of a DVD the chooser switched off, out of everything it
/// switched off.
///
/// Sent for a row the editor has been open on as well, where its own track
/// menu is otherwise the whole answer: a DVD's subtitles are not on that
/// menu (they are not streams it can switch), so once the row had been
/// opened nothing carried the chooser's answer about them and a subtitle
/// switched off there was written all the same. The engine reads these as
/// subpicture ids only, so the editor's answer about the sound stands.
function subpictureDrops(clip) {
  const facts = factsOf(clip);
  const subs = facts && Array.isArray(facts.subtitles) ? facts.subtitles : [];
  const ids = new Set(subs.filter((s) => s && s.kind === "subpicture").map((s) => s.id));
  return (clip.dropPids || []).filter((p) => ids.has(p));
}

/// Where the chapter points of a recording go, written onto a disc or into a
/// file that has a chapter list.
///
/// Every kept range begins one. That is where the cuts are, and skipping to
/// the far side of a commercial break is the whole of what a chapter point on
/// a recording is for. The marks made in the editor go in beside them --
/// somebody put those down deliberately -- and a mark that lands on a range
/// boundary is one chapter and not two.
function chaptersFor(clip) {
  const keeps = keepsOf(clip);
  // A disc's own mark on the end of its playlist's cut goes with that end:
  // left behind in the dropout, the range had no chapter from either.
  const facts = factsOf(clip);
  const frame = 1 / (facts && facts.fps > 0 ? facts.fps : 30);
  const marks = marksOf(clip).map((m) => markOverHole(clip, m, frame));
  // Not where a range only resumes past a seam: nobody cut there. Nor where
  // the cut in front of it is one the disc's playlist made (`unplayed`):
  // the recorder stepped over that moment, and the disc's own marks are
  // where its chapters are. Unless one of them is on the range's start
  // (within a frame: a recorder sets one on an item's IN): that chapter is
  // the range's start, and wins over a mark half a second before it as a
  // range start does. The command line's rule too (`marks` in main.rs).
  // The first range opens the file whatever cut it.
  const cuts = keeps
    .filter(
      (k, n) =>
        !k.gap &&
        (n === 0 || !playlistCutBefore(clip, k.a) || marks.some((m) => m >= k.a - frame && m < k.a + frame))
    )
    .map((k) => k.at)
    .sort((a, b) => a - b);
  const out = cuts.filter((at, i) => i === 0 || at - cuts[i - 1] > 0.5);
  // Within half a second of one another is one chapter, and where one of
  // the two is a range boundary it is the boundary that stays: a mark a
  // moment ahead of it is the tail of the range before, and a chapter put
  // there opens on what was cut up to.
  for (const at of marks) {
    const mapped = srcToOut(keeps, at);
    if (mapped !== null && !out.some((o) => Math.abs(o - mapped) <= 0.5)) out.push(mapped);
  }
  return out.sort((a, b) => a - b);
}

/// Whether the cut a kept range resumes after, at `a`, is one the disc's
/// playlist made and nobody else: wholly inside what `takePlays` (or the
/// editor's `applyPlays`) cut. A cut of somebody's own that runs into one is
/// a cut of theirs, and its range starts a chapter.
function playlistCutBefore(clip, a) {
  const e = clip.edit;
  if (!e || !Array.isArray(e.unplayed) || !e.unplayed.length) return false;
  // By the end the playlist gave it, where a run has carried it on over a
  // stretch with no pictures (`cutsOverHoles`).
  const found = holesFound(clip);
  const over = found && found.moved.find(([, to]) => Math.abs(to - a) < 1e-6);
  const end = over ? over[0] : a;
  const cut = normalise(e.cuts || []).find((c) => Math.abs(c.b - end) < 1e-6);
  return !!cut && cutsBeyond([cut], e.unplayed).every((r) => r.b - r.a < 1e-3);
}

/// Where the chapter points of a file go: the disc's rule, where the
/// container has a chapter list of its own and 環境設定 has not said no.
///
/// Only an MP4 or a Matroska file -- the engine checks the container again,
/// and a `.ts` has nowhere to put them.
const fileChapters = (out) =>
  prefs.get("chapters") !== false && /\.(mp4|m4v|mov|mkv|webm)$/i.test(out);

/// How much of the file the crossing after clip `c` into `next` takes out:
/// none for a plain cut or a fade, and for a kind that has both clips up at
/// once its length, held to half the last piece the engine plans of `c` and
/// the first of `next` (`crossingPieces`): its plans are cut at the seams
/// (`plan_on`, `at_the_seams`), and `takes_at` holds a crossing to half the
/// last plan before it and the first after it. Not the whole kept range --
/// held to that, the crossing came out longer here than in the file, and
/// every chapter of the clips after it early.
function crossingOverlap(c, next) {
  if (!next || !c.after || !OVERLAPPING.includes(c.after.kind)) return 0;
  const half = (k) => (k ? Math.max(0, (k.b - k.a) / 2) : 0);
  const mine = crossingPieces(c);
  const theirs = crossingPieces(next);
  return Math.min(
    Math.min(30, Math.max(0, Number(c.after.seconds) || 0)),
    half(mine[mine.length - 1]),
    half(theirs[0])
  );
}

/// The chapter points of several clips written into one file.
///
/// Each clip's own, moved along by everything written before it, and one
/// where each clip begins: a join is a cut as much as a range boundary is.
/// A crossing that has both clips up at once takes its length out of the
/// output, held to half the shorter range beside it the way the engine holds
/// it, and a clip's own point inside the stretch the next one overlaps is
/// left out -- it would land in the clip after. See `CutOptions::chapters`.
function joinedChapters(list) {
  const out = [];
  let at = 0;
  list.forEach((c, n) => {
    const keeps = keepsOf(c);
    const length = keeps.reduce((s, k) => s + (k.b - k.a), 0);
    let ends = at + length;
    const next = list[n + 1];
    const overlap = crossingOverlap(c, next);
    ends -= overlap;
    for (const p of chaptersFor(c)) {
      const t = at + p;
      if (!next || t < ends - 0.5) out.push(t);
    }
    at = ends;
  });
  return out;
}

/// A name made safe to be a folder's, the way the engine makes one.
///
/// The same replacements `disc::row_filename` makes and the same 180 byte cut:
/// this is a title somebody typed for a disc, and a title is free to hold a
/// slash or a colon where a path is not. Full width stand-ins rather than
/// removals, because a title that reads the same is worth more than a name
/// that is a few characters shorter.
const FORBIDDEN = { "\\": "＼", "/": "／", ":": "：", "*": "＊", "?": "？", '"': "＂", "<": "＜", ">": "＞", "|": "｜" };
function filenameSafe(name) {
  let out = "";
  let bytes = 0;
  for (const c of name) {
    const safe = FORBIDDEN[c] || (c < " " ? " " : c);
    const n = new TextEncoder().encode(safe).length;
    if (bytes + n > 180) break;
    out += safe;
    bytes += n;
  }
  return notADevice(out.replace(/^[\s.\u3000]+|[\s.\u3000]+$/g, ""));
}

/// Whether anything in the list is a DVD title.
///
/// Which is either kind of disc: a DVD draws its subtitles and so does a
/// Blu-ray, and either can go inside the cut or beside it. A broadcast's are
/// not this kind at all, and the question is not asked of one.
///
/// `"dvd"`, `"bdmv"`, `"both"` where the list holds some of each, or null
/// where nothing in it draws its subtitles. Which of the two it is decides
/// how the choice is worded: see `paintSubtitleChoices`.
///
/// Asked of the name rather than of the tracks, because a title's name
/// carries the sectors it plays and nothing else does -- and the tracks are
/// read when a clip is opened, which is later than this row has to be right.
/// A name survives a project being saved and opened again, which is the
/// other reason.
function drawnSubtitles() {
  let dvd = false;
  let bdmv = false;
  for (const c of clips) {
    const path = c.path || "";
    if (/\.vob@\d+-\d+$/i.test(path)) dvd = true;
    else if (/[\\/]BDMV[\\/]STREAM[\\/][^\\/]+$/i.test(path)) bdmv = true;
  }
  if (dvd && bdmv) return "both";
  return dvd ? "dvd" : bdmv ? "bdmv" : null;
}


/// Word the three destinations for the disc the list came off.
///
/// The three are the same either way and what they mean is not. A DVD's
/// subtitles travel **untouched** in the pair beside the cut and are
/// converted into either of the other two; a Blu-ray's are untouched inside
/// the cut and in the `.sup` beside it, and converted into the pair. Which
/// one leaves them alone is the whole of what a person is choosing between,
/// so it is what the line says -- and it is a different line for each disc.
///
/// A list holding some of each gets the neutral wording, which is true of
/// both and says less. The default is the same one throughout: inside the
/// cut, whichever disc it came off.
///
/// Written as `data-i18n` and not only as text, so that the language picker
/// finds the right string here as it does everywhere else.
function paintSubtitleChoices(from) {
  const suffix = from === "both" ? "" : `.${from}`;
  const say = (node, key) => {
    if (!node) return;
    node.dataset.i18n = key;
    node.textContent = t(key);
  };
  say(el("label-subtitles"), `outset.subtitles${suffix}`);
  for (const option of el("out-subtitles").options) {
    say(option, `subtitles.${option.value}${suffix}`);
  }
}

/// Whether this run writes into a folder of its own.
///
/// Always for a disc, which is a dozen files with names it chose itself and
/// belongs nowhere near anything else. For files, only where there is more
/// than one of them: a single cut goes where it was told to go, and burying
/// it one level down is one more folder to open for no reason. A join is
/// one file however many rows went into it, so it goes where a single cut
/// would.
function subfolderWanted() {
  return writesDisc() || (ready().length > 1 && !joining());
}

/// What that folder is called when nobody has said.
///
/// The disc's own name where there is a disc, and the project's where there
/// is a project. An evening's work saved as `2026-09-08.scproj` names the
/// folder after itself; an unsaved list has only today to go on, which is
/// still better than the cuts landing loose in the folder above. Today by
/// the clock in the room -- see `today`, and the hour this kind of work is
/// done at.
function autoSubfolder(list) {
  const name = writesDisc()
    ? discTitleFor(list)
    : projectPath
      ? stemOf(projectPath)
      : today();
  return filenameSafe(name);
}

/// Where the run in progress is writing, or `null` between runs: the folder
/// it was told to write into, and the folder of its own it makes under it.
///
/// Both are frozen for the length of a run. The settings screen stays open
/// and editable while the work goes on, and a path typed into it half way
/// through would otherwise move the output out from under the recordings
/// already written -- fatal for a disc, whose streams would then be in one
/// folder and its index in another.
let runDir = null;
let runFolder = null;
/// And whether it is writing a disc, frozen with them: the two tabs are on
/// the screen that stays open, and a press on the other one half way through
/// a run is a look at its settings, not a new answer for the run. Read live,
/// a disc run went on writing its streams as 音声のみ, or became a join of
/// the list into the disc's folder, once ファイル出力 was shown; and a run of
/// files went on as `.m2ts`. `null` between runs. See `writesDisc`.
let runDisc = null;

/// Whether what is being written -- or would be, between runs -- is a disc.
function writesDisc() {
  return runDisc ?? bdavMode();
}

/// The folder the output goes in, as this run sees it.
function outDir() {
  return runDir ?? settings.dir;
}

/// The name the folder this run makes is asked to have, before anything is
/// done about one of that name already being there.
///
/// The one on the screen where somebody has settled one, and otherwise the
/// one the screen *would* fill in. Worked out here rather than read out of
/// the setting, because a run can be started from the output screen without
/// the settings screen ever having been drawn, and a folder that appears
/// only for people who went and looked at it is not a folder anybody can
/// rely on.
function subfolderAsked() {
  if (!subfolderWanted()) return "";
  const chosen = settings.subfolder === null ? autoSubfolder(ready()) : settings.subfolder;
  return filenameSafe(chosen || "");
}

/// The folders this run makes its own folder in.
///
/// The one that was typed where there is one, and otherwise one per folder
/// the recordings came out of: a list gathered from three evenings makes
/// three of these, each beside its own recordings. See `outputBase`.
function outParents() {
  const at = outDir();
  const bare = (p) => p.replace(/[/\\]*$/, "");
  if (at) return [bare(at)];
  const seen = new Set();
  for (const clip of ready()) {
    seen.add(bare(clip.home || dirOf(clip.path)));
  }
  return [...seen];
}

/// The 枝番 the folder has been given, and the half of the question it
/// answers that is cheap to ask again.
///
/// A folder of the name already being there is not something this side can
/// know, so it is asked of the backend -- see `free_folder` -- and the answer
/// is kept, because `subfolderNow` is read once per path on a screen that
/// draws a path per row.
let freeFolder = { dir: null, asked: null, name: "" };

/// The whole question as it was last put, the folders included. Kept apart
/// from the answer because the folders have to be read out of the list, and
/// that is worth doing where the asking happens rather than once per path.
let folderAsked = null;

/// Ask what the folder is really going to be called, where the answer on
/// hand is not about this question. `true` when the name moved, which is the
/// caller's cue to draw again.
///
/// `force` for the run itself: the answer on screen can be minutes old, and
/// a folder can appear in between -- another window, the queue, a hand.
async function askFreeFolder(force = false) {
  if (!invoke || writesDisc()) return false;
  const asked = subfolderAsked();
  if (!asked) return false;
  const dir = outDir();
  const dirs = outParents();
  const key = JSON.stringify([dir, asked, dirs]);
  if (!force && folderAsked === key) return false;
  folderAsked = key;
  let name = asked;
  try {
    name = await invoke("free_folder", { dirs, name: asked });
  } catch (e) {
    // The run's own ask is not answered with the plain name: the backend
    // fails only where every branch up to `-999` is taken (a share that is
    // not connected is left out there, not failed), and the plain name is
    // then a folder already holding a run's files, which this run's would be
    // laid over. The run stops on it instead; see `startExport`.
    if (force) {
      folderAsked = null;
      throw e;
    }
    // For the screen, the plain name, which is what there was before there
    // was a branch.
  }
  // Asked again since, about another folder or another name: that answer is
  // the one to keep, and this one landing after it would put the screen back
  // on the plain name with nothing left to ask again. Not for the run's own
  // ask, which the run is waiting on.
  if (!force && folderAsked !== key) return false;
  const moved = freeFolder.dir !== dir || freeFolder.asked !== asked || freeFolder.name !== name;
  freeFolder = { dir, asked, name };
  return moved;
}

/// The name of the folder this run makes, as it stands right now: what it was
/// asked to be called, with whatever 枝番 that name turned out to need.
///
/// The plain name until an answer is in, which is one redraw and is also the
/// answer in every case where nothing is in the way. A disc is never
/// branched: a second run onto one adds to it, so the folder already being
/// there is the point rather than the problem.
///
/// After a run this is the folder that run wrote, and it stays that until
/// the question is put again -- by the next run, or by a hand on the name or
/// the folder above. The folder the run just made is in the way of the next
/// one, but saying so the instant it is finished would move the path out
/// from under somebody still reading it.
function subfolderNow() {
  if (runFolder !== null) return runFolder;
  const asked = subfolderAsked();
  if (!asked || writesDisc()) return asked;
  return freeFolder.dir === outDir() && freeFolder.asked === asked ? freeFolder.name : asked;
}

/// The folder above, with the one this run makes under it. No trailing
/// separator: this is a folder's path, and the callers add their own.
function beneath(dir) {
  const at = dir.replace(/[/\\]*$/, "");
  const sub = subfolderNow();
  if (sub) return `${at}/${sub}`;
  // A drive or the root itself keeps its separator: taken off, `E:\` is `E:`,
  // which Windows reads as wherever that drive's current folder is, and `/`
  // is nothing at all -- the process's own folder.
  return !at || /^[A-Za-z]:$/.test(at) ? dir : at;
}

/// Where the disc itself is written: the folder that will hold `BDAV`.
function discDir() {
  return beneath(outDir());
}

/// Where the image will be written, for the panel to show under the disc.
/// Empty when none was asked for, which is most of the time: an image is
/// what you make when the disc is finished and about to be burnt.
function imageLine() {
  if (!settings.image || !outDir()) return "";
  return t(settings.imageOnly ? "outset.imageOnlyLine" : "outset.imageLine", {
    path: `${discDir()}.iso`,
    udf: settings.image,
  });
}

/// The name the engine read out of the programmes, and the list it read it
/// out of: asked once for a list rather than once for every redraw, and the
/// screen and the export then use the one answer.
/// `kept` where the title is the name of a disc already in the folder, which
/// stands even when it is empty: a disc nobody named keeps no name.
let discGuess = { of: null, title: "", kept: false };

/// The names of the programmes in the list, as one string: what the guess
/// above was made from, and what tells a stale guess from a good one.
function discGuessKey(list) {
  return list.map(programmeOf).join("\n") + "\n\0" + (keptDiscDir() || "");
}

/// The folder whose disc keeps its own name, where the disc is written into
/// a folder that is not named after the disc: `null` otherwise. A folder of
/// its own that follows the disc's name (the default, `filledIn`) holds a
/// disc of that name or a new one, and asking it would be asking a folder
/// named by the answer.
function keptDiscDir() {
  if (settings.subfolder === null || settings.subfolder === filledIn || !outDir()) return null;
  return discDir();
}

/// Ask the engine what a disc of these is called. Resolves to a name, and
/// never rejects: a disc wants a title whether or not the reading worked.
///
/// The engine answers with nothing where the recordings do not all name one
/// series, and the disc is then called after the moment it is being made --
/// see `stamp`. That moment is settled here, with the name, and not read off
/// the clock again afterwards: the field on the settings screen shows what
/// will be written, and a title that ticked over while somebody was reading
/// it would be a field that lied about the disc twice a minute.
async function guessDiscTitle(list) {
  // Every recording in the list and not only the one the screen is showing:
  // what the disc is called is a fact about all of them, and a list read half
  // way through looks like a mixture whatever it holds. Once per file -- see
  // `askProgramme` -- and the export would read them anyway.
  for (const clip of list) await askProgramme(clip);
  const key = discGuessKey(list);
  if (discGuess.of === key) return discGuess.title;
  let title = "";
  // A disc already there keeps its name -- typed here on an earlier run, or
  // into the recorder -- as the command line keeps it: the series of what
  // is added names only a new disc. Renamed after each run's recordings, a
  // disc of one evening's mixture lost the name somebody gave it.
  // A disc whose name is empty -- a recorder's disc nobody named -- keeps
  // that too (`null` is no disc there yet).
  const kept = keptDiscDir();
  const had = kept ? await invoke("bdav_title", { dir: kept }).catch(() => null) : null;
  if (typeof had === "string") {
    discGuess = { of: key, title: had, kept: true };
    return had;
  }
  try {
    title = await invoke("series_title", { names: list.map(programmeOf) });
  } catch {
    title = "";
  }
  discGuess = { of: key, title: title || stamp(), kept: false };
  return discGuess.title;
}

/// The guess put down and asked again of the folder, for a run that left
/// the disc there under a name it cannot be sure of -- see `keptDiscDir` and
/// the end of the disc run.
function rereadDiscName(list) {
  discGuess = { of: null, title: "", kept: false };
  guessDiscTitle(list).then(() => renderOutset());
}

/// Today, by the clock in the room: `2026-09-11`.
///
/// Put together out of the local parts rather than cut off the front of an
/// `toISOString`, whose date is the one in London. Editing a recording is
/// evening work that runs past midnight, and in Tokyo the two dates differ
/// for the whole of the morning: a folder named for yesterday is one
/// nobody goes looking in.
function today() {
  const now = new Date();
  const two = (n) => String(n).padStart(2, "0");
  return `${now.getFullYear()}-${two(now.getMonth() + 1)}-${two(now.getDate())}`;
}

/// Now, as a disc is willing to be called: `2026-09-11 00:15`.
///
/// Local time, because the moment meant is the one on the clock in the room.
/// To the minute: a disc is not made twice in one, and the seconds would be
/// noise in a recorder's list.
function stamp() {
  const now = new Date();
  const two = (n) => String(n).padStart(2, "0");
  return `${today()} ${two(now.getHours())}:${two(now.getMinutes())}`;
}

/// Now, as ISO 8601 writes a moment that knows where it was:
/// `2026-09-21T08:56:45+09:00`.
///
/// For what goes in a file rather than on the screen. The clock in the
/// room, with the room's distance from UTC beside it, so that the stamp
/// names one moment for anything that reads it and still carries the date
/// somebody would say it was saved on. `toISOString` names the same moment
/// in London: a project saved at one in the morning in Tokyo would be dated
/// the day before, which is the same trick `today` was written to stop.
function stampISO() {
  const now = new Date();
  const two = (n) => String(n).padStart(2, "0");
  // `getTimezoneOffset` counts the other way round -- minutes to add to get
  // to UTC -- and the offset written here is minutes ahead of it.
  const ahead = -now.getTimezoneOffset();
  const mins = Math.abs(ahead);
  const clock = `${two(now.getHours())}:${two(now.getMinutes())}:${two(now.getSeconds())}`;
  const off = `${ahead < 0 ? "-" : "+"}${two(Math.floor(mins / 60))}:${two(mins % 60)}`;
  return `${today()}T${clock}${off}`;
}

/// What to call the disc, when nobody has said.
///
/// The series the recordings are episodes of: six weeks of one programme
/// written onto one disc is the disc most people make, and naming it after
/// the channel they came off -- which is what this did until the engine
/// could take a name apart -- named it after the transponder. A disc of
/// several programmes, or of two seasons of one, has no such name, and is
/// called after the moment it was made.
///
/// The moment is also what stands here until the engine answers, which is a
/// matter of milliseconds. The first programme's name would read better for
/// those milliseconds and worse afterwards -- a disc of a mixture would flash
/// up named after one of them.
function discTitleFor(list) {
  if (settings.discTitle) return settings.discTitle;
  if (!list.length) return "";
  if (discGuess.of === discGuessKey(list) && (discGuess.title || discGuess.kept)) {
    return discGuess.title;
  }
  return stamp();
}

wireCrossing();

el("browse-dir").addEventListener("click", async (ev) => {
  ev.preventDefault();
  const picked = await dialog.open({ directory: true, multiple: false });
  if (!picked) return;
  settings.dir = picked;
  settleOutput();
  // Set rather than typed, so no input event carries it to the store.
  rememberOutput();
  el("out-dir").value = picked;
  renderOutset();
  renderOutScreen();
  touch();
});

/// Put the screen into the shape the output method asks for.
///
/// A disc names its own files, so a prefix and a container have nothing to
/// choose; its chapter points go into its playlist, so the sidecar has
/// nothing to write; and it has a title and a programme name, which a folder
/// of files has nowhere to put.
function paintMode() {
  const disc = bdavMode();
  for (const b of document.querySelectorAll(".modes .tab")) {
    b.classList.toggle("active", (b.dataset.mode === "bdav") === disc);
  }
  el("row-prefix").hidden = disc;
  el("row-container").hidden = disc;
  el("row-keyframes").hidden = disc;
  // Asked only of a recording that has any: every other one would be
  // answering a question about a kind of subtitle it does not carry. Worded
  // for the disc it came off, because the three answers do different things
  // to a DVD's subtitles than to a Blu-ray's.
  const drawn = drawnSubtitles();
  el("row-subtitles").hidden = !drawn;
  if (drawn) paintSubtitleChoices(drawn);
  // The same rule, for the stream only a receiver reads: asked about where
  // a recording in the list has one and the run is writing the one shape
  // that can hold one.
  // Only where a run would actually use one -- a single file has nothing to
  // be grouped with, and a row offering to make it a folder is a question
  // nobody asked.
  el("row-subfolder").hidden = !subfolderWanted();
  el("row-disc-title").hidden = !disc;
  el("row-disc").hidden = !disc;
  el("row-gauge").hidden = !disc;
  el("row-image").hidden = !disc;
  // The question after it only where there is an image to ask it about.
  el("row-image-access").hidden = !disc || !settings.image;
  el("row-image-only").hidden = !disc || !settings.image;
  el("row-programme").hidden = !disc;
  el("row-channel").hidden = !disc;
  el("row-made").hidden = !disc;
  el("row-about").hidden = !disc;
  el("outset-file-head").textContent = t(disc ? "outset.discHead" : "outset.fileHead");
  el("out-dir-label").textContent = t(disc ? "outset.discFolder" : "outset.outDir");
  el("out-dir").placeholder = t(disc ? "outset.discHere" : "outset.sameAsInput");
}

/// How many digits, only while there is a number to write them in. Greyed
/// rather than hidden: it sits inside the prefix row, and a control coming and
/// going would move the field beside it under the hand.
function paintNumbering() {
  el("out-digits").disabled = !settings.number;
  el("row-digits").classList.toggle("off", !settings.number);
}

// Chosen the way the screens themselves are chosen. The settings on either
// side of the switch are kept, not cleared: coming back to a tab should find
// what was left there.
for (const b of document.querySelectorAll(".modes .tab")) {
  b.addEventListener("click", () => {
    if (settings.mode === b.dataset.mode) return;
    settings.mode = b.dataset.mode;
    settleOutput();
    renderOutset();
    renderOutScreen();
    rememberOutput();
    touch();
  });
}

/// The last name this filled in by itself.
///
/// What tells an untouched field from one somebody typed the same thing
/// into. While the field still holds what was put there, it keeps following
/// what it was made from -- rename the disc and the folder is renamed with
/// it -- and the moment it holds anything else, including nothing, it is the
/// answer and this stops arguing with it.
let filledIn = null;

function settleSubfolder(list) {
  if (subfolderWanted()) {
    const auto = autoSubfolder(list);
    if (auto && (settings.subfolder === null || settings.subfolder === filledIn)) {
      settings.subfolder = auto;
      filledIn = auto;
    }
  }
  // Assigned only when it differs: setting `value` to what it already holds
  // still sends the caret to the end, and this runs on every keystroke.
  const box = el("out-subfolder");
  const want = settings.subfolder ?? "";
  if (box.value !== want) box.value = want;
}

/// Put a value in a field without moving the caret.
///
/// These are redrawn whenever anything about the row changes -- a walk
/// finishing, a lane reporting -- and assigning `value` what it already
/// holds still sends the caret to the end of it. Which, in a box somebody is
/// typing a programme description into, is the screen fighting the hand.
function fill(id, value) {
  const box = el(id);
  if (box.value !== value) box.value = value;
}

/// How much of each text field the disc has room for, said beside it.
///
/// Only the count: the fields are the answer, and this is the margin. Over
/// the limit it turns, because what is over is cut off on the way in and a
/// title that lost its last four characters between the screen and the disc
/// is a title nobody typed.
///
/// The date is here too, which is the same thing said about a different
/// shape: what cannot be read as a moment is written as no moment at all.
function paintIndexFields() {
  const count = (id, room) => {
    const n = aribBytes(el(id).value);
    const box = el(`${id}-bytes`);
    box.textContent = t("outset.bytes", { n, room });
    box.classList.toggle("over", n > room);
    el(id).classList.toggle("over", n > room);
  };
  count("out-programme", ROOM.name);
  count("out-channel", ROOM.channel);
  count("out-about", ROOM.about);
  const made = el("out-made").value.trim();
  const bad = made !== "" && !madeParse(made);
  el("out-made-note").textContent = bad ? t("outset.madeBad") : "";
  el("out-made-note").classList.toggle("over", bad);
  el("out-made").classList.toggle("over", bad);
}

// --- the disc gauge -------------------------------------------------------
//
// What a night's cuts do to a disc. The arithmetic is the engine's -- see
// `smartcut_core::fit` -- and everything it needs was read off each recording
// when it was indexed and travels with the row, so asking costs nothing and
// can be done every time a range moves.

/// The last answer, and what it was an answer about.
///
/// Kept so that the run can use the same share the screen showed. A run works
/// it out again from the list as it stands, because the list can be edited
/// between reading the screen and pressing the button -- this is for drawing.
let room = null;
let roomOf = "";

/// How much of a disc something takes, in gibibytes.
///
/// A disc sold as 25GB holds 25,025,314,816 bytes, and that is the number the
/// engine does its arithmetic against -- but 25.0 is the label on the box
/// rather than a size anything on either platform reports. Counted in 1024s
/// and named GiB, the gauge reads as the same kind of number as the file
/// manager beside it, and the unit says plainly that it is not the 25 on the
/// control above: one names the disc, the other says what is spoken for.
function discGiB(bytes, digits = 1) {
  return `${(bytes / 2 ** 30).toFixed(digits)} GiB`;
}

/// What the list costs the disc, as the engine works it out.
///
/// One entry per ready clip, in list order, so that the bar's segments and
/// the rows line up. A clip that has not been indexed yet has no rates to
/// give and is left out -- it has no cuts either, so there is nothing of it
/// to draw.
///
/// With each, the recording and the stretches of it kept (`keepsOf`), for the
/// engine to price the pictures from what those stretches hold rather than
/// from the recording's average: a busy stretch costs more than its seconds
/// at the average, and was said to fit when it did not (`disc_room`). The CLI's
/// --fit prices the same way, so the two give one answer for the same keeps.
function discCosts(list = ready()) {
  return list
    .filter((c) => c.info && c.info.video_rate > 0)
    .map((c) => {
      const keeps = keepsOf(c);
      return {
        clip: c,
        seconds: keeps.reduce((n, k) => n + (k.b - k.a), 0),
        video_rate: c.info.video_rate,
        audio_rate: soundRate(c),
        can_shrink: !!c.info.can_shrink,
        path: c.info.path,
        keeps: keeps.map((k) => [k.a, k.b]),
      };
    });
}

/// What a clip's sound costs the disc per second, the tracks it keeps each
/// counted as they will be written.
///
/// The recording's own figure is every track it carries as it came in, which
/// is two things this list may have changed: a track switched off costs
/// nothing, and one folded from 5.1 to stereo costs what the encoder spends
/// on stereo. A row read by a version that did not price its tracks one by
/// one has only the recording's figure to go on.
function soundRate(clip) {
  const tracks = keptAudio(clip);
  if (tracks.some((a) => !(a.rate > 0))) return clip.info.audio_rate;
  const container = containerFor(clip);
  return tracks.reduce((n, a) => n + trackRate(clip, a, container), 0);
}

/// What one track costs per second once written. The same arithmetic the
/// cut runs in `plan_audio`: the track's own figure where its frames go
/// through, the figure asked for where one was, and otherwise what the codec
/// is worth at the count being written -- or, for the recording's own codec,
/// its own figure taken down with the channels.
function trackRate(clip, track, container) {
  if (!rewritten(clip, track)) {
    // A DVD's linear PCM goes into a transport stream as Blu-ray's:
    // channels in pairs, 16 or 24 bits (fit.rs `written_rate`). A mono
    // title priced at the DVD's own figure came out past the disc.
    if (track.codec === "pcm_dvd" && isTsContainer(container)) {
      const ch = track.channels || 0;
      const rate = track.sample_rate || 0;
      if (ch && rate) return rate * (ch + (ch % 2)) * ((track.bits || 16) > 16 ? 24 : 16);
    }
    return track.rate;
  }
  const named = audioCodecOut();
  const target = named || track.codec;
  if (target === "lpcm" || target.startsWith("pcm_")) return lpcmBitRate(clip, container, track);
  const asked = audioBitrateOut();
  if (asked) return asked;
  const from = track.channels || 0;
  const to = audioChannelsOut(clip, track) || from;
  if (named && named !== track.codec) return plainRate(named, to);
  // A track that states no rate is priced at what its codec is ordinarily
  // carried at (fit.rs `audio_rate`), and written afresh at the stereo
  // figure at least, mono included.
  const own = track.rate_stated === false ? Math.max(track.rate, 192000) : track.rate;
  return from && to !== from ? Math.max((own * to) / from, 128000) : own;
}

/// What a codec is written at when nobody said, by channel count. The
/// engine's `derived_bit_rate`, which is the figure it actually spends.
function plainRate(codec, channels) {
  if (codec === "ac3") return channels <= 1 ? 96000 : channels === 2 ? 192000 : 448000;
  if (codec === "dts") return channels > 2 ? 1536000 : 768000;
  if (codec === "mp2" || codec === "mp3") return channels <= 1 ? 128000 : 256000;
  return channels <= 1 ? 96000 : channels === 2 ? 192000 : 64000 * channels;
}

/// What the disc in the folder being written into already holds, in bytes:
/// 0 for a folder with no disc in it (`bdav_used`).
///
/// A run onto a disc adds to it, so the room the list has is the disc less
/// this. Read afresh at every ask, since the folder can be changed on this
/// screen and another run can be adding to the disc meanwhile; a disc folder
/// is a few hundred files at most.
///
/// `run`: with what the run under way has put there so far, for the rows it
/// has still to write (`fitShare`), less the streams that failed (`run.lost`),
/// which are taken back once it ends.
async function discUsed(run = null) {
  if (!writesDisc() || !outDir()) return 0;
  const dir = discDir();
  if (!dir) return 0;
  const used = await invoke("bdav_used", { dir, lost: run ? run.lost : null }).catch(() => 0);
  return Number(used) > 0 ? Number(used) : 0;
}

/// What the disc chosen (`named`, in bytes) holds of a disc of recordings,
/// as the image this run makes lays it out: an overwritable image is a BD-RE
/// as a recorder formats it, which holds less than the disc is named by
/// (`disc_holds`). The gauge, 収める and the check after the run all price
/// against this, so that the three say the same thing about the same disc.
async function discHolds(named, access = settings.image ? settings.imageAccess : "") {
  if (!named) return 0;
  const held = await invoke("disc_holds", { disc: named, access }).catch(() => named);
  return Number(held) > 0 ? Number(held) : named;
}

/// Ask the engine, unless it has already been asked this exact question.
///
/// Priced against the room the disc has left (`discUsed`), not the whole
/// disc: the run's check afterwards measures the whole disc, the recordings
/// already on it included, and a list priced against all of it was said to
/// fit, had nothing taken off by 収める, and came out over the disc. The
/// answer is about the room left; `disc` and `used` say what it was left of.
async function askRoom(access = undefined, list = undefined, run = null) {
  const used = await discUsed(run);
  const costs = discCosts(list);
  const disc = await discHolds((run ? run.disc : Number(settings.disc)) || 25025314816, access);
  const capacity = Math.max(disc - used, 0);
  // The stretches kept are part of the question: a range moved without
  // changing how much is kept keeps its seconds and changes its price.
  const asked = costs.map((c) => [c.seconds, c.video_rate, c.audio_rate, c.can_shrink, c.path, c.keeps]);
  const key = JSON.stringify([disc, used, asked]);
  // The stored answer has to be about this list and not the one before it:
  // the key says so, and the count is checked as well because everything
  // drawn from it is drawn per clip.
  if (key === roomOf && room && room.clips.length === costs.length) return { costs, room, used, disc };
  const answer = await invoke("disc_room", {
    clips: costs.map(({ clip, ...rest }) => rest),
    capacity,
    margin: 0.01,
  });
  roomOf = key;
  room = answer;
  return { costs, room: answer, used, disc };
}

/// What share the pictures are to be written at for this list to fit, or
/// null where nothing is to be done to them.
///
/// Asked afresh rather than read off the gauge: the list can be edited
/// between looking at the screen and pressing the button.
///
/// `list` is the rows a run is writing, where a run asks: taken before the
/// waits that come ahead of this (the disc's names, the lanes stopping), the
/// list on screen can have gained a row whose walk landed in them or lost one
/// taken out, and the share was worked out for rows the run does not write.
///
/// `run`: asked by a run under way of the rows it has still to write, for the
/// disc it began with (`run.disc`) less what it has written.
async function fitShare(access = undefined, list = undefined, run = null) {
  if (!writesDisc() || !(run || settings.fit)) return null;
  const { room: r } = await askRoom(access, list, run);
  if (!r || r.fits) return null;
  // Nor where none of the pictures can be transcoded (no MPEG-2 among
  // them): there is no share to write anything at, and the floor handed on
  // was taken by the engine's seam re-encoder as a bit rate for H.264.
  if (!(r.video_bytes > 0)) return null;
  // A list that cannot be reached is still written -- as small as this goes,
  // which is the best answer available to somebody who has pressed the
  // button. The gauge said so before they pressed it, and the output screen
  // says so again when the disc turns out too large for the disc.
  return Math.max(r.share, r.floor);
}

/// Which drawing of the gauge is the latest: an older one whose answers come
/// in after a newer one's would draw the folder or the list as it was.
let gaugeDrawn = 0;

/// Draw it.
///
/// Against the whole disc, with what is already on it (`used`) as a first
/// segment that does not move: the answer `askRoom` gives is about the room
/// left, so every position on the bar is that answer's plus `used`, and with
/// nothing on the disc the bar is drawn exactly as it was before there was a
/// `used` at all.
async function renderGauge() {
  const box = el("disc-gauge");
  if (!box || el("row-gauge").hidden) return;
  const mine = ++gaugeDrawn;
  const { costs, room: r, used, disc } = await askRoom();
  // The screen may have moved on while that was in the air.
  if (el("row-gauge").hidden || mine !== gaugeDrawn) return;
  if (!costs.length || !r) {
    box.textContent = t("gauge.empty");
    return;
  }
  // Where the margin starts and where the disc ends, on the whole disc. A
  // disc already past its own margin has no room left, and the margin is
  // then where the disc's own would be.
  const usable = Math.min(used + r.usable, disc);
  const bytes = used + r.bytes;
  // The bar is as long as the larger of the two, so that a list which
  // overflows shows how far past the edge it goes.
  const scale = Math.max(bytes, disc, 1);
  const seconds = costs.reduce((n, c) => n + c.seconds, 0);
  const shrinking = settings.fit && !r.fits;
  // A before and an after only where there is something to transcode: a list
  // with no MPEG-2 in it drew two bars of one length, the second labelled as
  // what transcoding would come to, under a note saying nothing would be.
  const transcoding = shrinking && r.video_bytes > 0;

  // A share of the bar, handed to the flex algorithm rather than written as a
  // width. A thousandth of the bar is finer than a pixel at any width this
  // window has.
  const grow = (bytes) => ((Math.max(bytes, 0) / scale) * 1000).toFixed(4);
  const span = (cls, style) => {
    const e = document.createElement("span");
    if (cls) e.className = cls;
    // **Through the DOM, never through the markup.** This window's content
    // policy is `style-src 'self'`, which drops a `style` attribute that
    // arrives as text: the gauge drew as an empty outline with every share
    // sitting correctly in the HTML and every one of them computing to zero.
    // A property set here is not markup and is not dropped.
    if (style) Object.assign(e.style, style);
    return e;
  };

  // One segment per recording, and where a segment falls past the edge of the
  // disc it is drawn as the part that will not fit.
  const bar = (share) => {
    const box = span("gauge-bar");
    let at = 0;
    // The disc as it is, before this run adds to it: drawn the way a
    // recording that cannot be made smaller is, since 収める leaves it alone.
    if (used > 0) {
      const cls = used > disc ? "gauge-seg fixed over" : "gauge-seg fixed";
      const seg = span(cls, { flexGrow: grow(used) });
      seg.title = t("gauge.onDiscSeg", { size: discGiB(used) });
      box.appendChild(seg);
      at = used;
    }
    costs.forEach((c, i) => {
      const clipRoom = r.clips[i] || { bytes: 0, video_bytes: 0, can_shrink: false };
      const bytes = clipRoom.can_shrink
        ? clipRoom.bytes - clipRoom.video_bytes * (1 - share)
        : clipRoom.bytes;
      const over = at + bytes > disc;
      at += bytes;
      const cls = ["gauge-seg", clipRoom.can_shrink ? "" : "fixed", over ? "over" : ""];
      const seg = span(cls.filter(Boolean).join(" "), { flexGrow: grow(bytes) });
      seg.title = `${clipLabel(c.clip)} — ${discGiB(bytes)}`;
      box.appendChild(seg);
    });
    // What is left of the disc, so that the segments keep their share of the
    // whole bar rather than filling it between them.
    box.appendChild(span("gauge-rest", { flexGrow: grow(scale - at) }));
    // The disc's edge, and the margin kept back in front of it, laid over
    // whatever they land on.
    const mark = span("gauge-mark");
    mark.appendChild(span("", { flexGrow: grow(usable) }));
    mark.appendChild(span("gauge-edge soft"));
    mark.appendChild(span("", { flexGrow: grow(disc - usable) }));
    mark.appendChild(span("gauge-edge"));
    mark.appendChild(span("", { flexGrow: grow(scale - disc) }));
    box.appendChild(mark);
    return box;
  };
  const line = (what, share, bytes) => {
    const row = document.createElement("div");
    row.className = "gauge-line";
    const label = span("gauge-what");
    label.textContent = what;
    const size = span("gauge-size");
    size.textContent = discGiB(bytes);
    row.append(label, bar(share), size);
    return row;
  };

  const after = bytes - r.video_bytes * (1 - Math.max(r.share, r.floor));
  // The first bar is labelled as the "before" of a pair only while there is
  // an "after" beside it; on its own it is simply what the list comes to.
  const shown = [line(t(transcoding ? "gauge.asIs" : "gauge.total"), 1, bytes)];
  if (transcoding) shown.push(line(t("gauge.fitted"), Math.max(r.share, r.floor), after));

  const words = {
    used: discGiB(bytes),
    disc: discGiB(disc),
    pct: ((bytes / disc) * 100).toFixed(1),
    n: costs.length,
    dur: coarse(seconds),
    over: discGiB(Math.max(0, bytes - usable)),
    // Out of reach, what the pictures would have had to come to, not the
    // floor: "would have to come to 35%, and 35% is as far as this goes".
    share: ((r.reachable ? Math.max(r.share, r.floor) : r.share) * 100).toFixed(1),
    floor: (r.floor * 100).toFixed(0),
  };
  let note;
  let tone;
  if (r.fits) {
    [note, tone] = [t("gauge.fits", words), "good"];
  } else if (!settings.fit || !(r.video_bytes > 0)) {
    // Nothing to transcode is the same answer as not being asked to: what
    // it is over by, and (below) that what is not MPEG-2 stays as it is.
    [note, tone] = [t("gauge.over", words), "over"];
  } else if (r.reachable) {
    [note, tone] = [t("gauge.willFit", words), ""];
  } else {
    [note, tone] = [t("gauge.unreachable", words), "over"];
  }
  // And the one thing the bar cannot say: that some of what is on it will not
  // move whatever is asked of it.
  if (shrinking && costs.some((c) => !c.can_shrink)) note += t("gauge.notMpeg2");
  // And that the bar starts with a disc that is already there.
  if (used > 0) note += t("gauge.onDisc", { had: discGiB(used) });
  const say = document.createElement("div");
  say.className = `gauge-note ${tone}`;
  say.textContent = note;
  shown.push(say);
  box.replaceChildren(...shown);
}

/// Whether the list is being written as one file.
///
/// A disc is never that: what a disc holds is recordings, each with its own
/// entry in the index, and a disc of one recording made of twenty is a disc
/// that has lost nineteen names. So the box only means anything in file
/// mode, and this is where the two are asked together.
function joining() {
  return settings.joinAll && !writesDisc();
}

/// The row the joined file takes its shape from.
///
/// The one the setting names, while it is still in the list; the first row
/// otherwise. A list reordered or shortened under a chosen master is the
/// ordinary case -- rows are dragged about -- and a master that has gone is
/// not an error to stop a run over.
function masterClip(list = ready()) {
  return list.find((c) => c.id === settings.master) || list[0] || null;
}

/// What each row of a join has to have done to it to go in beside the master,
/// or null where the run is not a join.
///
/// **The output screen cannot work this out from a plan.** A plan is about
/// the seams a cut leaves -- the partial GOPs at the ends of each kept range
/// -- and it is the same plan whether the clip is written on its own or into
/// another recording's shape. In the second case there is no seam at all:
/// every picture is decoded and made again. So the question goes to the
/// engine, which answers it with the same function the cut itself uses. See
/// `smartcut_core::conform`.
///
/// Held as the promise rather than the answer, so that the half-dozen places
/// that want it while it is still outstanding share the one ask: the settings
/// screen repaints on every keystroke, and the stage asks again for each row
/// the writing head reaches.
let heldFits = null;

function joinFits() {
  const list = ready();
  if (!joining() || list.length < 2) {
    heldFits = null;
    return Promise.resolve(null);
  }
  const paths = list.map((c) => c.path);
  const master = Math.max(0, list.indexOf(masterClip(list)));
  // With what each file weighed when it was read: one replaced by another
  // recording in place, and read again, went on showing the old one's fit.
  const sig = JSON.stringify([paths, master, list.map(stampOf)]);
  if (!heldFits || heldFits.sig !== sig) {
    // A list that cannot be read is not a reason to stop the screen: it goes
    // back to saying what it said before this existed, which promises less
    // but nothing untrue. And is asked again at the next drawing.
    const held = { sig, at: null };
    held.at = invoke("join_fit", { paths, master }).catch(() => {
      if (heldFits === held) heldFits = null;
      return null;
    });
    heldFits = held;
  }
  return heldFits.at;
}

/// The same, for one clip. Matched on the path, because the answer is about a
/// recording: the same file twice in one list is the same answer twice.
async function fitFor(clip) {
  const all = await joinFits();
  if (!all || !clip) return null;
  return all.find((f) => f.path === clip.path) || null;
}

/// Whether a fit is one worth redrawing for, as a string to compare.
///
/// Part of what the stage is showing, beside the clip and its cuts: the same
/// clip with the same cuts says something different once the master under it
/// has changed.
function fitSig(fit) {
  return fit ? JSON.stringify([fit.video, fit.audio, fit.mismatches]) : null;
}

/// Which of a fit's differences are about the pictures.
///
/// Split because the two are said in different places: the pictures on the
/// line under the stage, the sound in the note the output settings put after
/// it. See `audioNote`.
const SOUND_MISMATCH = ["audioCodec", "audioRate", "audioChannels", "audioTracks"];

/// Why a clip does not match, in one phrase.
function whyOf(fit, video = true) {
  if (!fit) return "";
  return fit.mismatches
    .filter((m) => SOUND_MISMATCH.includes(m.what) !== video)
    // A reel conformed for its stream record (`record`: Ut Video / FFV1
    // slices, a Theora setup header) has no value to put either side of
    // the arrow: just what differs.
    .map((m) =>
      m.master || m.theirs
        ? t("fit.line", { what: t(`fit.${m.what}`), master: m.master, theirs: m.theirs })
        : t(`fit.${m.what}`),
    )
    .join(t("sep"));
}

/// What the crossings come to, beside the button that opens them.
///
/// The button alone would say nothing about what is already set: a list of
/// twelve episodes with a dissolve on every join looks exactly like one with
/// none. So the line says how many joins carry a transition and what that
/// costs the output, which is the one thing about a transition that cannot
/// be seen by looking at it.
function renderCrossing() {
  followCross();
  const row = el("row-cross");
  row.hidden = !joining();
  if (row.hidden) return;
  const list = ready();
  // Every row but the last. A transition belongs to the clip that gives way,
  // and the last one gives way to nothing.
  const joins = list.slice(0, -1);
  el("open-cross").disabled = joins.length === 0;
  if (joins.length === 0) {
    el("cross-note").textContent = t("outset.crossNoJoins");
    return;
  }
  // Either of the two things that happen at a join counts as one being set:
  // a join with no crossing over it and a second of fade under it is a join
  // somebody has settled. See `crossingSet`.
  const set = joins.filter((c) => crossingSet(c.after));
  if (set.length === 0) {
    el("cross-note").textContent = t("outset.crossNoneSet", { of: joins.length });
    return;
  }
  // What the output loses, which only the overlapping kinds take: both clips
  // are on screen at once for those seconds, so the file comes out that much
  // shorter. See `crate::transition`. What each runs, not what it was asked
  // to: a short piece beside it holds it to half of that.
  const lost = set.reduce((n, c) => n + crossingOverlap(c, list[list.indexOf(c) + 1]), 0);
  el("cross-note").textContent =
    lost >= 0.05
      ? t("outset.crossSetShort", { n: set.length, of: joins.length, secs: fmtSecs(lost) })
      : t("outset.crossSet", { n: set.length, of: joins.length });
}

/// The kinds that put both clips on screen at once, which are the ones that
/// take their own seconds off the output. The same split the engine makes;
/// see `Crossing::overlaps`.
const OVERLAPPING = ["dissolve", "wipe-left", "wipe-right", "wipe-top", "wipe-bottom",
                     "slide-left", "slide-right", "slide-top", "slide-bottom"];

const fmtSecs = (n) => (Math.round(Number(n) * 10) / 10).toFixed(1);

// --- 継ぎ目の編集, in its own window --------------------------------------
//
// The same handshake the cut editor has: the window is built in Rust
// (`open_cross`), it says `cross-ready` when its page is up, this window
// answers with `cross-open` naming every join, and OK comes back as
// `cross-done`. キャンセル sends nothing, which is what makes it a cancel --
// the list's own clips are never touched until the answer arrives.

/// Which join the window is to open on. Set by whatever asked for it.
let crossPick = 0;
/// Whether a seam window is being built right now, so that a `cross-closed`
/// landing meanwhile can be told to be about the window before this one.
let crossOpening = false;
/// Whether the seam window is up and has been told the joins (`cross-ready`
/// came, `cross-closed` has not), and what it was last told; see
/// `followCross`.
let crossUp = false;
let crossSent = "";

/// Which of each clip's sound tracks a join is heard on: where the first
/// track the master keeps sits among all of the master's. The cutter takes
/// that same place off every other clip (see `Threads` in the engine's
/// cut.rs), so the seam window plays it too rather than each clip's main
/// track -- a track switched off was otherwise heard at every seam. -1 where
/// the master keeps no sound, and so the joined file has none.
function joinHeard(list) {
  const master = masterClip(list);
  const facts = master ? factsOf(master) : null;
  if (!facts || !facts.has_audio) return -1;
  const tracks = facts.audio_tracks || [];
  // Read by a version that did not list the tracks: the main one.
  if (!tracks.length) return 0;
  const kept = keptAudio(master)[0];
  return kept ? tracks.findIndex((a) => a.index === kept.index) : -1;
}

/// Every join in the list, in the shape the seam window reads.
///
/// The bounds are what is *kept* at the seam: the last surviving range of
/// one clip and the first of the next. A recording is an hour long and what
/// is being joined may be four minutes of it, so the cuts are what say where
/// the join really falls. See `keepsOf`, and `crossingPieces` for the seams
/// of a recorder's title, which cut a range into pieces as the planner does.
function joinsForWindow() {
  const list = ready();
  const heard = joinHeard(list);
  // The shape the joined file is written in, which the window composites
  // the seam at: see `cross_load`.
  const master = masterClip(list);
  const out = [];
  for (let i = 0; i + 1 < list.length; i++) {
    const before = list[i];
    const after = list[i + 1];
    // The pieces the engine plans either side of the join, cut at a
    // recorder's seams as well (`crossingPieces`): the window holds the
    // crossing to half of them as the cut does (`Seam::takes`), and bounded
    // by the whole kept range it previewed a crossing longer than the one
    // written -- 10 s of dissolve where the file has 2.8 s.
    const bk = crossingPieces(before);
    const ak = crossingPieces(after);
    if (!bk.length || !ak.length) continue;
    const last = bk[bk.length - 1];
    const first = ak[0];
    out.push({
      id: before.id,
      afterId: after.id,
      beforePath: before.path,
      afterPath: after.path,
      beforeName: clipLabel(before),
      afterName: clipLabel(after),
      // The picture the row shows, which is the cut-aware one where the
      // pass has produced it and the container's own guess before that.
      beforePic: posterOf(before) || "",
      afterPic: posterOf(after) || "",
      beforeIn: last.a,
      beforeOut: last.b,
      afterIn: first.a,
      afterOut: first.b,
      after: before.after ? { ...before.after } : null,
      heard,
      masterPath: master ? master.path : null,
    });
  }
  return out;
}

/// What the seam window is shown of the joins, less the transitions, which
/// are the window's own until OK.
/// Nor the pictures, which arrive on their own and would start the preview
/// over each time one did.
const crossPrint = (joins) =>
  JSON.stringify(joins.map((j) => ({ ...j, after: null, beforePic: "", afterPic: "" })));

/// `follow` where the list says it on its own rather than for the button: the
/// window then stays on the join it is showing where that is still a join.
function tellCross(follow = false) {
  if (!emit) return;
  const joins = joinsForWindow();
  if (!joins.length) return;
  crossSent = crossPrint(joins);
  emit("cross-open", { joins, pick: Math.min(crossPick, joins.length - 1), follow });
}

/// Tell an open seam window the joins again when the list has changed under
/// it. Rows reordered, removed, added or cut again while it was up left it on
/// the old joins -- the old bounds in the preview -- and OK wrote each setting
/// by the row before the join, onto whatever row now followed it. The window
/// keeps what was changed in it on each join that is still the same two
/// rows, and stays on the join it shows while that is one of them (see
/// `cross-open` in cross.js). Where no join is left there is nothing for it
/// to set, and it is closed.
function followCross() {
  if (!crossUp || crossOpening) return;
  const joins = joinsForWindow();
  if (!joins.length) {
    crossUp = false;
    crossSent = "";
    invoke("close_cross").catch(() => {});
    return;
  }
  if (crossPrint(joins) !== crossSent) tellCross(true);
}

async function openCrossWindow(pick = 0) {
  const joins = joinsForWindow();
  if (!joins.length) {
    sayNote("outset.crossNoJoins");
    return;
  }
  crossPick = Math.min(Math.max(0, pick), joins.length - 1);
  try {
    crossOpening = true;
    await invoke("open_cross", {
      title: t("xw.windowTitle", {
        before: joins[crossPick].beforeName,
        after: joins[crossPick].afterName,
      }),
    });
    // Lost if the window is still starting up, which is what `cross-ready` is
    // for; sent anyway for the case where it is already open and there will
    // be no `cross-ready` at all.
    tellCross();
  } catch (e) {
    sayNote("xw.cannotOpen", { e });
  } finally {
    crossOpening = false;
  }
}

function wireCrossing() {
  el("open-cross").addEventListener("click", () => openCrossWindow(0));
  el("out-master").addEventListener("input", () => {
    const picked = Number(el("out-master").value);
    settings.master = Number.isFinite(picked) ? picked : null;
    settleOutput();
    renderOutset();
    renderOutScreen();
    touch();
  });
}

/// The master picker, and whether the join controls are live at all.
function renderJoin() {
  const list = ready();
  el("row-join").hidden = bdavMode();
  el("out-join").checked = settings.joinAll;
  // Nothing to join with one row, and nothing to be master of. The box is
  // left live all the same -- a list is built up a row at a time, and a box
  // that could only be ticked once the second row was in would be a box
  // nobody found. The picker under it is not: it is a question about a join,
  // and there is no join until the box is ticked and a second row is in.
  const pick = el("out-master");
  const chosen = masterClip(list);
  pick.innerHTML = list
    .map((c, i) => `<option value="${c.id}">${i + 1}: ${esc(clipLabel(c))}</option>`)
    .join("");
  if (chosen) pick.value = String(chosen.id);
  el("row-master").hidden = !joining() || list.length < 2;
  paintMasterNote();
  renderCrossing();
}

/// How much of the list the chosen master costs, beside the picker.
///
/// The picker on its own asks a question nobody can answer: twelve episodes
/// off one recorder are all the same shape and it makes no difference which
/// is picked, while one clip from a phone among them is an hour of encoding
/// that turns on this control. So the line says how many rows do not match,
/// before a run rather than during one.
///
/// Painted from the answer when it arrives. The ask is shared and cached --
/// this runs on every keystroke in the panel -- and a list still being
/// answered for leaves the line as it was rather than blinking through
/// "working it out" a dozen times a second.
let masterNoteToken = 0;
function paintMasterNote() {
  const note = el("master-note");
  const token = ++masterNoteToken;
  // The list under the row goes with it. It is painted only when an answer
  // arrives, so nothing else takes it down once the box is unticked -- and
  // the token above stops an answer still on its way from putting it back.
  if (el("row-master").hidden) {
    note.textContent = "";
    paintMasterWhy([]);
    return;
  }
  // Something in the gap where there is nothing yet. Only then: a list that
  // has already been answered for keeps its answer while a repaint goes
  // round, rather than blinking through this on every keystroke.
  if (!note.textContent) note.textContent = t("outset.masterLooking");
  const of = ready().length - 1;
  joinFits().then((fits) => {
    if (token !== masterNoteToken || !fits) return;
    // Paired with the row by position: the answer comes back one per row in
    // list order, and a recording put in twice is two rows that differ twice.
    const list = ready();
    const odd = fits
      .map((fit, i) => ({ fit, clip: list[i] && list[i].path === fit.path ? list[i] : null }))
      .filter((o) => o.fit.video);
    // The sound of a row whose pictures are copied can still be one the
    // master's record does not cover (another Vorbis or AAC setup), and is
    // then written afresh: not "copied", said of the row.
    const heard = fits.filter((fit, i) => fit.audio && list[i] && keptAudio(list[i]).length).length;
    note.textContent = odd.length
      ? t("outset.masterDiffer", { n: odd.length, of: fits.length })
      : heard
        ? t("outset.masterSound", { n: heard, of: fits.length })
        : t("outset.masterFits", { n: of });
    paintMasterWhy(odd);
  });
}

/// ...and which rows those are, and what about each of them differs.
///
/// The count on its own is the question rather than the answer. A list of
/// twelve episodes off one recorder with one row that does not match is an
/// hour of encoding, and what to do about it is a different thing in each of
/// the cases it can be: a recording made at another size is one to write out
/// on its own, a recording whose stream states a colour the others leave
/// unstated is one to make the master instead, and a recording with a second
/// sound track is neither -- that difference is in the sound and costs the
/// pictures nothing.
///
/// Said here and not only in the run's own log, which is where it was: the
/// log is read while an hour of encoding is already under way, and this is
/// the screen the hour is agreed to on.
///
/// Every one of them, with no ceiling on the list. A row that does not match
/// is a row somebody is about to spend an hour on; a list where twenty of
/// them differ is a list where the master is the odd one out, and a line
/// saying「ほか 17 件」would hide exactly the case worth seeing.
function paintMasterWhy(odd) {
  const box = el("master-why");
  box.innerHTML = "";
  box.hidden = !odd.length;
  for (const { fit, clip: at } of odd) {
    const clip = at || ready().find((c) => c.path === fit.path);
    const line = document.createElement("div");
    const why = whyOf(fit) || t("fit.unstated");
    line.textContent = t("outset.masterWhy", {
      n: clip ? ready().indexOf(clip) + 1 : "?",
      clip: clip ? clipLabel(clip) : nameOf(fit.path),
      why,
    });
    line.title = line.textContent;
    box.append(line);
  }
}

function renderOutset() {
  paintPresets();
  lockAudioDetail();
  lockUnwritable();
  lockContainer();
  fillBitrates();
  paintMode();
  paintNumbering();
  renderJoin();
  const list = ready();
  const select = el("outset-clip");
  const was = select.value;
  select.innerHTML = list
    .map((c, i) => `<option value="${c.id}">${i + 1}: ${esc(clipLabel(c))}</option>`)
    .join("");
  if (list.some((c) => String(c.id) === was)) select.value = was;
  const clip = byId(Number(select.value)) || list[0];
  settleSubfolder(list);
  // And what that folder is going to be called once the folders it goes in
  // have been looked at. Asked the way the disc's own name is: not waited
  // for, and it redraws when the answer is in, which the stored answer then
  // stops from asking again.
  askFreeFolder().then((moved) => moved && (renderOutset(), renderOutScreen()));
  // And what it is going to be called, where that is not what the field
  // says. The field keeps the name that was asked for: one that rewrote
  // itself would argue with the hand in it, and a 枝番 put back into the name
  // would be branched again the next time round. So the difference is said
  // beside it instead.
  const asked = subfolderAsked();
  const lands = subfolderNow();
  el("out-subfolder-note").textContent =
    lands && lands !== asked ? t("outset.branched", { name: lands }) : "";
  // Not waited for: it is arithmetic on numbers the window already has, and
  // the rest of the screen has no reason to stand still for it.
  renderGauge();
  const box = el("outset-format");
  if (!clip) {
    box.textContent = t("outset.noReady");
    return;
  }
  if (bdavMode()) {
    // What the recordings say about themselves, asked here rather than when
    // a row was added: it is only this screen that has anything to do with
    // the answer, and a list of forty recordings would otherwise read forty
    // files to draw a list nobody has reached yet. Neither ask is waited
    // for; each redraws the screen when it arrives, and stores its answer
    // before the redraw, which is what stops the redraw asking again.
    //
    // The row on screen first, because that is the half of this screen
    // somebody is looking at. Then the whole list, for the disc's own name,
    // which is worked out from all of them -- the same read per file either
    // way, and whichever gets there first pays for it.
    if (!clip.said) askProgramme(clip).then(() => renderOutset());
    if (discGuess.of !== discGuessKey(list)) guessDiscTitle(list).then(() => renderOutset());
    // Each field shows what will be written, whether that is what somebody
    // typed or what the recording says about itself -- so that reading the
    // screen is reading the disc, and typing is editing rather than
    // guessing. The same reason the disc's own title is filled in below.
    //
    // Except the field the hand is in, while it is still the same row's: this
    // screen is redrawn by things that land on their own -- a row read, a
    // recording's listing, the disc's name -- and each of those wrote what the
    // row keeps back over what was being typed: an emptied name came straight
    // back as the recording's, a space typed into a date was trimmed out from
    // under the caret, a leading 0 of a channel number went. What was typed
    // is put back into its one shape on the way out of the field, as above.
    const hand = document.activeElement;
    paintDiscFields(clip, list, was === select.value ? hand : null, hand);
  }
  const i = clip.info;
  const keeps = keepsOf(clip);
  const kept = keeps.reduce((n, k) => n + (k.b - k.a), 0);
  const say = (conformed) => (box.textContent = t(bdavMode() ? "outset.formatBdav" : "outset.format", {
    codec: i.codec,
    w: i.width,
    h: i.height,
    fps: i.fps.toFixed(2),
    scan: t(i.interlaced ? "outset.interlaced" : "media.progressive"),
    audio: audioSummary(clip, containerFor(clip), conformed),
    // The ranges cut, not the pieces a recorder's seams leave of them.
    keeps: keeps.filter((k) => !k.gap).length,
    kept: fmt(kept),
    dur: fmt(i.duration),
    cuts: clip.edit ? clip.edit.cuts.length : 0,
    // What the index will say about the recording is not repeated here: the
    // four fields above are it, and a panel saying the same thing again in
    // grey is a second place to have to keep in agreement with the first.
    marks: chaptersFor(clip).length,
    // Where this recording lands. A joined run has one output for the
    // whole list, so every clip's panel names the same file -- which is the
    // honest answer, and the one somebody would go looking for.
    out: bdavMode()
      ? outDir()
        ? t("outset.discPath", { dir: discDir() }) + imageLine()
        : t("outset.discHere")
      : joining() && ready().length > 1
        ? t("outset.joinedInto", { path: joinedPath(), n: ready().length })
        : outputPath(clip),
    // A joined run writes no sidecar: the marks of twenty recordings on one
    // clock is a list this window has no answer for, and one that named
    // only the first recording's would be worse than none.
    side:
      settings.keyframes
      && !(joining() && ready().length > 1)
      && liveMarksOf(clip).length
        ? t("outset.sidecar", {
            path: `${outputPath(clip).replace(/\.[^./\\]*$/, "")}.keyframe`,
          })
        : "",
  }));
  say(false);
  // What the join does to the sound, once the engine has said (`joinFits`,
  // held, so the same answer comes back at once on the next repaint). Only
  // for a recording of one track: the answer is about all of them together.
  const drawn = ++outsetDrawn;
  if ((i.audio_tracks || []).length === 1) {
    fitFor(clip).then((fit) => fit && fit.audio && drawn === outsetDrawn && say(true));
  }
}
/// Which drawing of 出力設定 is the last; see `renderOutset`.
let outsetDrawn = 0;
el("outset-clip").addEventListener("change", renderOutset);

/// The row's index fields and the disc's name, as `renderOutset` draws them,
/// leaving alone a row's field in `hand` and the disc's name where it is
/// `titleHand` (see there).
function paintDiscFields(clip, list, hand, titleHand) {
  const put = (id, value) => el(id) === hand || fill(id, value);
  put("out-programme", programmeOf(clip));
  put("out-channel", channelOf(clip) ?? "");
  put("out-channel-number", channelNumberOf(clip) ? String(channelNumberOf(clip)) : "");
  put("out-made", madeOf(clip) ?? "");
  put("out-about", descriptionOf(clip) ?? "");
  paintIndexFields();
  // The disc's name is the list's rather than the row's, so only the hand
  // in it counts.
  if (!settings.discTitle && el("out-disc-title") !== titleHand) {
    el("out-disc-title").value = discTitleFor(list);
  }
}

// The four things the index says about one recording, which are per clip and
// not per list unlike everything in the panel beside them: what a recording
// is called, which channel it came off, when it went out and what it was
// about are facts about that recording.
//
// The screen is not redrawn as they are typed -- the field is already
// showing what was typed, and redrawing it under the hand is how a caret
// ends up somewhere nobody put it. Only the counts beside them move.
const edits = (id, set) =>
  el(id).addEventListener("input", (ev) => {
    const clip = byId(Number(el("outset-clip").value));
    if (!clip) return;
    set(clip, ev.target.value);
    paintIndexFields();
    touch();
  });

// Emptied, the name goes back to what the recording says about itself rather
// than staying empty -- a nameless row in a recorder's list is the one
// outcome nobody wants. The other three stay empty, because a field a
// recorder leaves blank is a field a disc is allowed to have blank.
edits("out-programme", (clip, v) => (clip.programme = v.trim() ? v : null));
edits("out-channel", (clip, v) => (clip.channel = v));
edits("out-about", (clip, v) => (clip.description = v));
// The three digits and nothing else: 0 -- which is what an empty field
// means -- is the index saying it does not know, which is what a terrestrial
// recording writes there anyway.
edits("out-channel-number", (clip, v) => {
  const n = parseInt(v.replace(/[^0-9]/g, ""), 10);
  clip.channelNumber = Number.isFinite(n) ? Math.min(n, 65535) : 0;
});
edits("out-made", (clip, v) => (clip.made = v.trim()));
// And put back, once the typing has stopped, when what was typed was
// nothing. On the way out of the field rather than on the keystroke that
// emptied it: a name that reappears under a hand still deleting it is a
// field arguing with the person in it.
el("out-programme").addEventListener("change", () => {
  const clip = byId(Number(el("outset-clip").value));
  if (!clip || clip.programme) return;
  fill("out-programme", programmeOf(clip));
  paintIndexFields();
});
// Written back in the one shape the disc uses, once the typing has stopped:
// `2026/8/17 1:00` is a moment a person can type and not one a playlist can
// carry, and turning it into the other on the way past is friendlier than
// refusing it.
el("out-made").addEventListener("change", () => {
  const clip = byId(Number(el("outset-clip").value));
  if (!clip || !clip.made) return;
  const said = madeParse(clip.made);
  if (!said) return;
  clip.made = said;
  fill("out-made", said);
  paintIndexFields();
  touch();
});
// The number is only ever digits, and a field that quietly drops what is
// typed into it is a field that lies. So it is put back as it was kept.
el("out-channel-number").addEventListener("change", () => {
  const clip = byId(Number(el("outset-clip").value));
  if (!clip) return;
  fill("out-channel-number", clip.channelNumber ? String(clip.channelNumber) : "");
});
// And once the hand has left a field, it shows what the redraws it was
// spared would have put there: the disc's name worked out again where it was
// emptied, and a row's listing or the disc's name that landed while the field
// was in use and nothing had been typed (no `change` to put it back). After
// the `change` handlers above, which run first. Looked at once the focus has
// moved: a field also blurs when the whole window does (another program, a
// dialog), and the hand is still in it then -- a date half typed with its
// space was trimmed under it on the way back.
for (const id of ["out-programme", "out-channel", "out-channel-number", "out-made",
  "out-about", "out-disc-title"]) {
  el(id).addEventListener("blur", () => setTimeout(() => {
    if (document.activeElement === el(id) || !bdavMode()) return;
    const list = ready();
    const clip = byId(Number(el("outset-clip").value)) || list[0];
    if (clip) paintDiscFields(clip, list, document.activeElement, document.activeElement);
  }, 0));
}

// --- what will actually be re-encoded -------------------------------------
//
// The output screen's picture. A smart render copies the recording bit for
// bit apart from the part-GOPs a cut lands inside, so these few frames are
// the whole of what this program can be blamed for; showing them is showing
// the only thing on the screen worth looking at.
//
// One at a time, on the stage, following the write. There is no strip of
// them: this screen is watched while it works rather than worked in, and the
// frame the head is passing through is the one being asked about.

/// What a held plan was worked out for.
///
/// 環境設定 has a say in the plan as well as the cuts: a range that opens on
/// an open GOP is re-encoded further in when clean joins are asked for. Both
/// the stage and the line under it compare against this one shape; the line
/// once compared the ranges alone, matched nothing, and never said a word.
function reencodeSig(ranges) {
  return JSON.stringify([ranges, !!prefs.get("cleanJoins")]);
}

/// The plan's re-encoded segments for `clip`, with a frame out of each.
///
/// Cached against the cuts they were worked out for, because the plan is a
/// read of the recording's leading pictures and the frames are decodes --
/// neither worth repeating every time the screen is drawn.
async function reencodeOf(clip) {
  const ranges = rangesOf(clip);
  const sig = reencodeSig(ranges);
  const width = outStageWidth();
  const held = clip.reencode && clip.reencode.sig === sig ? clip.reencode : null;
  // Kept while its pictures are as wide as the stage now is. A window made
  // bigger since asks for the pictures again, and only them: the plan is the
  // same plan.
  if (held && held.width >= width) return held;
  const plan = held ? held.plan : await invoke("clip_plan", { path: clip.path, ranges });
  const segs = plan.segments.filter((g) => g.kind !== "copy");
  // The middle of the segment rather than its start: the start is the join
  // itself, and what you want to see is the picture the encoder had to make.
  const shots = segs.length
    ? await invoke("clip_thumbs", {
        path: clip.path,
        times: segs.map((g) => (g.start + g.end) / 2),
        width,
      })
    : [];
  // Where each one falls in the finished file. `out` is what the stage
  // prints -- this screen is about the file being written, so its clock is
  // the one to show -- and `at` the same thing as a fraction, which is what
  // the progress reports come in as.
  const keeps = keepsOf(clip);
  const outDur = keeps.reduce((n, k) => n + (k.b - k.a), 0) || 1;
  // By the keep the segment is in, read off its middle: the planner moves a
  // range's bound a few milliseconds ahead of its picture on a source whose
  // clock is that coarse (`plan::on_the_pictures`), so a head segment starts
  // just before the keep it opens, and its start alone mapped to nothing --
  // every range after the first printed 0:00 here, and the screen jumped
  // to it as soon as writing began.
  const out = segs.map((g) => {
    const mid = (g.start + g.end) / 2;
    const k = keeps.find((k) => mid >= k.a - 1e-9 && mid < k.b);
    return k ? k.at + clamp(g.start - k.a, 0, k.b - k.a) : srcToOut(keeps, g.start) ?? 0;
  });
  const at = out.map((o) => o / outDur);
  // And where the picture on the stage is. Not the segment's start, which is
  // what `out` is for: the picture is the middle of the segment, and the
  // number printed under it was the start's -- as many frames off as half
  // the segment is long, which is most of a GOP. The picture's own time,
  // as the decoder handed it back, is the frame the number has to name.
  const shown = segs.map((g, i) => {
    const t = shots[i] && isFinite(shots[i].time) ? shots[i].time : (g.start + g.end) / 2;
    return srcToOut(keeps, t) ?? out[i];
  });
  clip.reencode = { sig, width, plan, segs, shots, out, at, shown };
  holdPictures(clip);
  return clip.reencode;
}

/// The clips whose stage pictures are held, the latest first.
///
/// Since they are made at the stage's own width they are each a tenth of a
/// megabyte or more, and they were kept on every clip the screen had shown
/// for as long as the list lived: a run through thirty recordings of twenty
/// seams held a hundred and more megabytes of pictures nobody would see
/// again. Only the last few keep theirs; the plan stays with every clip, and
/// coming back to one asks for its pictures again, as a wider window does.
const PICTURED_KEEP = 4;
let pictured = [];
function holdPictures(clip) {
  pictured = [clip, ...pictured.filter((c) => c !== clip)];
  for (const c of pictured.splice(PICTURED_KEEP)) {
    // Not the one on the stage, whose pictures `stageShot` reads.
    if (onShow && onShow.clip === c) {
      pictured.push(c);
      continue;
    }
    if (c.reencode) {
      c.reencode.shots = [];
      c.reencode.width = 0;
    }
    c.stagePoster = null;
  }
}

/// How many device pixels wide the output screen's stage is, for the
/// pictures put up on it.
///
/// They were asked for at a fixed 480 and blown up by the browser to fill a
/// stage two or three times that, which is a soft picture of exactly the
/// frames this screen is there to show. Rounded to a step, as the editor's
/// stage is, so that a window edge dragged a little does not ask again. The
/// window's own width stands in while the screen is not laid out yet, which
/// is when the first clip of a run is looked at.
const OUT_STAGE_STEP = 64;
function outStageWidth() {
  const box = el("out-preview").parentElement.clientWidth || window.innerWidth - 16;
  const want = box * (window.devicePixelRatio || 1);
  return clamp(Math.ceil(want / OUT_STAGE_STEP) * OUT_STAGE_STEP, 480, 2560);
}

/// A picture of `clip` the size of the stage, at the instant its row's
/// poster is taken from; null where none can be had.
///
/// For the screens that put the clip itself on the stage rather than a
/// re-encoded segment of it -- nothing to re-encode, or every frame to be.
/// The row's own poster is what stood there before, and it is a strip cell:
/// 192 across, drawn four or five times its size. Taken where that one is (a
/// tenth of the way into what the cuts keep -- `poster_of` on the Rust side),
/// so the two show the same frame.
async function stagePosterOf(clip) {
  const ranges = rangesOf(clip);
  const kept = ranges.reduce((n, [a, b]) => n + Math.max(0, b - a), 0);
  if (kept <= 0) return null;
  let want = kept * 0.1;
  let at = ranges[0][0];
  for (const [a, b] of ranges) {
    const len = Math.max(0, b - a);
    at = a + Math.min(want, len);
    if (want < len) break;
    want -= len;
  }
  // The row's poster is the held picture nearest that instant, up to half a
  // strip cell's spacing away: asked at the instant itself, the sharp picture
  // that replaced it was of another frame. Its own time where it was taken
  // for the cuts as they are.
  const shown = clip.posterAt;
  if (clip.poster && shown && shown.sig === JSON.stringify(ranges)) at = shown.t;
  const width = outStageWidth();
  const key = JSON.stringify(at);
  // One as wide or wider of the same instant serves, as `reencodeOf` keeps
  // its pictures: a window made smaller is not a decode.
  const held = clip.stagePoster;
  if (held && held.key === key && held.width >= width) return held.url;
  try {
    const [shot] = await invoke("clip_thumbs", { path: clip.path, times: [at], width });
    const url = (shot && shot.url) || null;
    if (url) {
      clip.stagePoster = { key, width, url };
      holdPictures(clip);
    }
    return url;
  } catch (e) {
    jlog(`stagePosterOf: ${e}`);
    return null;
  }
}

/// What the stage is currently speaking for: the clip, its re-encoded
/// segments, and which of them is up. `note` is the picture half of the line
/// under it -- see `paintShotsNote`.
let onShow = null;

/// The picture that is on the stage at this moment, or null where there is
/// none.
///
/// Kept beside the element rather than read back off it, because the batch
/// tool puts this frame on the row of the queue it belongs to, and that row is
/// drawn from what is known rather than from the screen it is following. See
/// `followJob`.
let stageSrc = null;

/// Put the line under the stage up, picture half and audio half.
///
/// The picture half is worked out once and cached with the frames, because
/// getting it costs a plan and some decodes. The audio half is a reading of
/// the output settings, which can change while this screen is up -- and does,
/// since every settings change repaints it -- so it is composed here rather
/// than baked into what the cache holds. A note saying the audio is being
/// re-encoded when the mode has since gone back to smart rendering is a lie
/// about the file that is about to be written.
function paintShotsNote() {
  if (!onShow || !onShow.note) return;
  const box = el("out-shots-note");
  box.className = onShow.note.className;
  box.textContent = onShow.note.text + audioNote(onShow.clip, onShow.fit);
}
/// Keyed on the clip *and its cuts*, so coming back after changing one looks
/// at the new joins rather than the ones that were there before.
let shownReencode = null;
/// And what that showing was told about a disc run's share -- held beside the
/// key rather than in it, because `stillHeld` builds the key from the clip
/// alone and a run's share is not a fact about the clip.
let shownShare = null;
/// The same for what a join has settled about the clip, which changes under
/// it when somebody picks a different master.
let shownFit = null;
let shotsToken = 0;

/// Set when a run ends, to keep the stage where the writing head left it.
///
/// Idle, this screen speaks for the clip about to be written first -- and the
/// moment a run is over that is the top of the list again, so the frame
/// somebody had been watching the encoder make would be swapped, at the very
/// instant it was finished, for one from a clip written minutes ago. The last
/// frame of the run is what the run ended on, and it stays up.
let heldAfterRun = false;

/// Whether that held frame is still about something true. It stops standing
/// for the run the moment the clip leaves the list or its cuts move: the
/// picture was worked out for joins that would no longer be made, and this
/// screen would be showing a plan the program has already dropped.
function stillHeld() {
  if (!heldAfterRun || !onShow) return false;
  const clip = onShow.clip;
  return ready().includes(clip) && shownReencode === JSON.stringify([clip.id, rangesOf(clip), !!prefs.get("cleanJoins")]);
}

/// What share this clip's pictures are actually written at, or null where
/// they are written as they are.
///
/// The run's share is one number for the whole list, and it does not reach
/// every clip of it: the engine can write MPEG-2 back smaller without
/// decoding it and can do that to nothing else, so a recording in anything
/// else is copied at its own size and the disc has to take it. `can_shrink`
/// is the engine's own answer to that question -- see `fit.rs`.
function shrinkShare(clip, share) {
  if (share === null || share === undefined || share >= 1) return null;
  return clip && clip.info && clip.info.can_shrink ? share : null;
}

/// That share as a percentage, the way the gauge and the run's own notes
/// write it.
function sharePct(share) {
  return (share * 100).toFixed(1);
}

async function showReencode(clip, share = null) {
  const token = ++shotsToken;
  if (!clip) {
    onShow = shownReencode = null;
    el("out-shots-note").textContent = "";
    stageShot(null);
    return;
  }
  // The share counts as part of what is on show: the same clip with the same
  // cuts says something different once a run has been told to make the
  // pictures fit a disc, and going by the key alone would leave the line the
  // screen was showing before the button was pressed standing. What a join
  // has settled about the clip counts for the same reason, and counts for
  // more -- it decides whether the plan below describes the file at all --
  // so it is asked first.
  const fit = await fitFor(clip);
  if (token !== shotsToken) return;
  const key = JSON.stringify([clip.id, rangesOf(clip), !!prefs.get("cleanJoins")]);
  const smaller = shrinkShare(clip, share);
  const shape = fitSig(fit);
  if (shownReencode === key && shownShare === smaller && shownFit === shape) return;
  // Recorded once the answer is on screen, not here. Written before the
  // await, a call that was overtaken -- `renderOutScreen` draws twice when
  // the folder name it asks for comes back changed, which on a first visit
  // it always does -- left the key behind without painting anything, and
  // the call that overtook it found the key already shown and went home:
  // 調べています… for good, and every later visit went home the same way.
  const settle = () => {
    shownReencode = key;
    shownShare = smaller;
    shownFit = shape;
  };
  el("out-shots-note").className = "grow dim";
  el("out-shots-note").textContent = t("out.looking");
  // Nothing to repaint until there is an answer: this runs on into an await,
  // and a `paintShotsNote` in the meantime would put the last clip's line
  // back over "working it out".
  if (onShow) onShow.note = null;
  stageShot(null, t("out.lookingAt", { clip: clipLabel(clip) }));
  // Two answers that do not need a plan, and must not wait for one. A clip
  // with nothing left in it has no segments of any kind; a clip going into
  // another recording's shape has no copied picture for a segment to sit
  // among, so the plan is not about the file being written at all.
  const nothing = { segs: [], shots: [], at: [], out: [], plan: null };
  if (!rangesOf(clip).length) {
    onShow = { clip, r: nothing, fit, at: -1, note: {
      className: "grow dim",
      text: t("out.allCutNote", { clip: clipLabel(clip) }),
    } };
    settle();
    paintShotsNote();
    stageShot(null, t("out.allCutStage"));
    return;
  }
  if (fit && fit.video) {
    onShow = { clip, r: nothing, fit, at: -1, note: {
      className: "grow conform",
      text: t("out.conformNote", {
        clip: clipLabel(clip),
        master: clipLabel(masterClip()),
        why: whyOf(fit),
      }),
    } };
    settle();
    paintShotsNote();
    // The clip's own poster, as in the lossless case below: there is no seam
    // to show, and a frame out of the middle of the clip would be standing
    // for a re-encode that covers every other frame just as much.
    stageClip(clip, t("out.conformStage"), token);
    return;
  }
  try {
    const r = await reencodeOf(clip);
    if (token !== shotsToken) return;
    settle();
    onShow = { clip, r, fit, at: -1, note: null };
    const redone = r.segs.reduce((n, g) => n + g.frames, 0);
    if (!r.segs.length) {
      // Cuts that all landed on access points, or no cuts at all. Worth
      // saying rather than leaving it blank: it is the best outcome this
      // program has -- unless the run is also making the pictures smaller to
      // fit a disc, which rewrites every frame of it whatever the cuts did.
      onShow.note = {
        className: smaller === null ? "grow lossless" : "grow dim",
        text: smaller === null
          ? t("out.losslessNote", { clip: clipLabel(clip) })
          : t("out.shrinkNote", { clip: clipLabel(clip), share: sharePct(smaller) }),
      };
      paintShotsNote();
      // The clip's own poster rather than a black rectangle. It does not
      // contradict what this screen is for: the line under it says there is
      // nothing to re-encode, so the picture is standing for the clip about
      // to be written and not for a frame being made again.
      stageClip(
        clip,
        smaller === null ? t("out.losslessStage") : t("out.shrinkStage"),
        token
      );
      return;
    }
    // "everything else is copied byte for byte" is the whole point of the
    // line -- and it is false where the plan came back with no copy in it at
    // all, which is what a range too short to hold an access point comes to.
    const copies = r.plan.segments.some((g) => g.kind === "copy");
    onShow.note = {
      className: "grow dim",
      text: copies
        ? t("out.shots", { clip: clipLabel(clip), n: r.segs.length, frames: redone })
        : t("out.shotsAll", { clip: clipLabel(clip), frames: redone }),
    };
    paintShotsNote();
    stageShot(0);
  } catch (e) {
    if (token !== shotsToken) return;
    shownReencode = null;
    el("out-shots-note").className = "grow dim";
    el("out-shots-note").textContent = t("out.cannotLook", { e });
  }
}

/// What the line at the top of the output screen says while a clip is
/// written.
///
/// It used to say the same thing whatever was happening: that the video was
/// being copied losslessly. That is the best case and it is often the true
/// one -- cuts that land on access points cost nothing -- but a cut in the
/// middle of a group of pictures has a stretch either side of it that has to
/// be made again, and a range too short to hold one access point is made
/// again from end to end. Saying "losslessly" over the top of that describes
/// a run nobody is having.
///
/// So it is asked of the plan, which is already in hand by the time a clip
/// starts: the same plan the frames on the stage below came from. A plan that
/// could not be read leaves the plain line standing -- it promises nothing,
/// which is all that can be honestly said there.
/// `fit` is what a join has settled about the clip, and `row` says the line is
/// about one clip of a list being written into one file: it then carries the
/// clip's name, because "copying the video losslessly" over a join of twelve
/// recordings does not say which of the twelve it is true of.
function sayWhatIsWritten(clip, out, share, fit = null, row = false) {
  const name = nameOf(out);
  // Which family of words this line is drawn from. The two say the same
  // things about the same run; the join's carry the clip's name as well.
  const say = (base, said = {}) =>
    t(row ? `out.join${base}` : `out.writing${base}`, {
      name,
      ...(row ? { clip: clipLabel(clip) } : {}),
      ...said,
    });
  // A clip going into another recording's shape is decoded and written afresh
  // from end to end, and the plan below is not about it: it is about seams,
  // and such a clip has none. Asked before everything else for that reason.
  if (fit && fit.video) {
    el("out-state").textContent = say("Conform");
    return;
  }
  // A run that has to fit a disc writes every picture back smaller, and the
  // plan below has nothing to say about that either: the seams are the cheap
  // part of a cut whose whole length is being rewritten. So "losslessly" over
  // the top of a transcode describes a run nobody is having.
  const smaller = shrinkShare(clip, share);
  if (smaller !== null) {
    el("out-state").textContent = say("Shrink", { share: sharePct(smaller) });
    return;
  }
  // The plan this clip is being written to, and not one left over from the
  // ranges it had before somebody moved them.
  const held = clip.reencode;
  const plan =
    held && held.sig === reencodeSig(rangesOf(clip)) ? held.plan : null;
  const segs = (plan && plan.segments) || [];
  if (!segs.length) return;
  const redone = segs.filter((g) => g.kind !== "copy").length;
  const text = !segs.some((g) => g.kind === "copy")
    ? say("All")
    : redone === 0
      ? say("Copy")
      : say("Most", { n: redone });
  el("out-state").textContent = text;
}

/// The same line, for the row of a join the writing head has just reached.
///
/// Read off what the stage has already worked out for that row rather than
/// asked again: `showReencode` has just settled the plan and the fit, and
/// asking for either of them a second time is a second plan and a second set
/// of decodes for one line of text.
function sayJoinRow(clip) {
  if (!writingJoin || writingTables) return;
  if (!onShow || onShow.clip !== clip) return;
  sayWhatIsWritten(clip, writingJoin.out, writingJoin.share, onShow.fit, true);
}

/// Put segment `i` on the stage.
///
/// `note` stands in for the sub-line when there is no segment to show, and
/// `poster` for the picture -- the fully lossless case, which is worth saying
/// rather than leaving blank.
function stageShot(i, note = "", poster = null) {
  const img = el("out-preview");
  if (i === null || !onShow || !onShow.r.segs.length) {
    // Hidden rather than left with no `src`, which draws as a broken picture.
    if (poster) img.src = poster;
    else img.removeAttribute("src");
    img.hidden = !poster;
    stageSrc = poster || null;
    // No frame on the stage, so no frame number or timecode to put under it.
    el("out-ovl-main").hidden = true;
    el("out-ovl-frame").textContent = "—";
    el("out-ovl-time").textContent = "--:--:--.--";
    el("out-ovl-kind").textContent = note || "—";
    el("out-ovl-note").textContent = "";
    return;
  }
  el("out-ovl-main").hidden = false;
  const { r, clip } = onShow;
  i = clamp(i, 0, r.segs.length - 1);
  onShow.at = i;
  const g = r.segs[i];
  const shot = r.shots[i];
  img.hidden = !shot;
  if (shot) img.src = shot.url;
  else img.removeAttribute("src");
  stageSrc = shot ? shot.url : null;
  // In the file being written: a row of a join starts where the rows in
  // front of it end, and its own clock said the first row's numbers.
  const o = (r.shown ? r.shown[i] : r.out[i]) + joinOffset(clip);
  // Counted on the joined file's grid, which is the master's.
  const shape = joining() && ready().length > 1 ? masterClip() : null;
  const fps = (shape && shape.info && shape.info.fps) || clip.info.fps;
  el("out-ovl-frame").textContent = String(Math.round(o * fps));
  el("out-ovl-time").textContent = fmt(o);
  el("out-ovl-kind").textContent = t("out.ovlKind", { i: i + 1, n: r.segs.length });
  el("out-ovl-note").textContent = t("out.ovlNote", { n: g.frames });
}

/// Put `clip` itself on the stage, with `note` under it: the row's poster at
/// once, and the same frame at the stage's size over it when that arrives
/// (`stagePosterOf`) -- unless the stage has moved on to something else in
/// the meantime, which `token` is there to tell.
///
/// Told by what the stage still shows rather than by `token` alone: a second
/// `showReencode` of the same clip and cuts -- any repaint of the screen while
/// the picture is being made -- counts the token on and then finds the clip
/// already on show and goes home, and the sharp picture it would have put up
/// was thrown away for the soft one. `token` still lets a call that was not
/// overtaken through at once.
function stageClip(clip, note, token) {
  const poster = posterOf(clip);
  stageShot(null, note, poster);
  const mine = onShow;
  stagePosterOf(clip).then((url) => {
    if (!url || !onShow || onShow !== mine || onShow.clip !== clip || onShow.r.segs.length) return;
    const same =
      token === shotsToken ||
      (stageSrc === (poster || null) && el("out-ovl-kind").textContent === (note || "—"));
    if (same) stageShot(null, note, url);
  });
}

/// Where a row of a join begins in the one file, in seconds; nought for a
/// clip written on its own.
///
/// The rows in front of it, each as long as what its cuts keep, less what a
/// crossing between two rows shares: every kind but a fade shows both clips
/// at once and shortens the file by its length. See `outset.crossShortens`.
function joinOffset(clip) {
  const list = ready();
  if (!joining() || list.length < 2) return 0;
  let at = 0;
  for (let i = 0; i < list.length; i++) {
    const row = list[i];
    if (row === clip) return at;
    // What a crossing takes out, as the chapters count it: held to the
    // pieces beside it, as the engine holds it, not the length asked for.
    at += keepsOf(row).reduce((n, k) => n + (k.b - k.a), 0) - crossingOverlap(row, list[i + 1]);
  }
  return 0;
}

/// Follow the writing head: put the segment it is passing through on the
/// stage.
function followWrite(done) {
  if (!onShow || !onShow.r.segs.length) return;
  const { r } = onShow;
  let at = -1;
  for (let i = 0; i < r.at.length; i++) if (done >= r.at[i] - 0.001) at = i;
  if (at >= 0 && at !== onShow.at) stageShot(at);
}

/// Where each row of a join falls in the one file, as a pair of fractions.
///
/// By how long each row's kept ranges are, which is near enough what the
/// engine counts its pictures over. Near enough rather than exact: a crossing
/// is written out of the two rows it joins and belongs to neither of them, so
/// a list with dissolves in it moves a fraction of a second under the head.
/// Nothing that can be seen on a bar.
function joinParts(list) {
  const lens = list.map((c) => keepsOf(c).reduce((n, k) => n + (k.b - k.a), 0));
  const whole = lens.reduce((n, l) => n + l, 0) || 1;
  let at = 0;
  return list.map((clip, i) => {
    const start = at;
    at += lens[i] / whole;
    // The last row ends at the end of the file whatever the arithmetic came
    // to, so that a finished run leaves no row a hundredth short.
    return { clip, start, end: i === list.length - 1 ? 1 : at };
  });
}

/// Follow the head through a join: fill the rows it has passed, fill the one
/// it is in as far as it has got, and put that row on the stage.
///
/// `head` is how far through the writing the engine is, over the whole list.
/// Returns whether anything a row shows has changed, which is what decides
/// whether the screen is drawn again: the job's own percentage is too coarse
/// to decide it for a join, because a row is a twelfth of the job and moves
/// twelve times as fast as it does.
function followJoin(head) {
  let moved = false;
  for (const part of writingJoin.parts) {
    const span = Math.max(part.end - part.start, 1e-9);
    const at = clamp((head - part.start) / span, 0, 1);
    const was = part.clip.out;
    // The same three states a row goes through in any other run, so the list
    // reads the way it does when each row is a file of its own.
    const state = at >= 1 ? "done" : at > 0 ? "running" : "waiting";
    if (state !== was.state || Math.round(at * 100) !== Math.round(was.progress * 100)) {
      moved = true;
    }
    part.clip.out = {
      state,
      progress: at,
      note: at > 0 ? `${Math.round(at * 100)}%` : t("out.waiting"),
    };
  }
  // The row the head is in, which is the first one it has not finished.
  const parts = writingJoin.parts;
  const part = parts.find((p) => head < p.end) || parts[parts.length - 1];
  writingJoin.at = part;
  // The stage holds one recording's frames, and a join walks through every
  // recording in the list: a stage left on the first of them would be showing
  // a frame that was written minutes ago. Asked for once per row and not
  // awaited -- it is a plan and some decodes, and the reports keep coming
  // while they are made. Once per row rather than on every report even while
  // it is outstanding: a row the frames cannot be got out of would otherwise
  // be asked for twice a second for as long as it took to write.
  if (writingJoin.asked !== part.clip) {
    writingJoin.asked = part.clip;
    const row = part.clip;
    // And the line at the top with it, once the stage has an answer: what is
    // being done to the pictures is a different answer for every row of a
    // join -- one copied, the next written afresh to fit the master's shape
    // -- and the line used to be settled once, from the first row, and stand
    // through all of them.
    showReencode(row, writingJoin.share).then(() => {
      if (writingJoin && writingJoin.asked === row) sayJoinRow(row);
    });
  }
  if (!onShow || onShow.clip !== part.clip) return moved;
  const span = Math.max(part.end - part.start, 1e-9);
  followWrite(clamp((head - part.start) / span, 0, 1));
  return moved;
}

// --- output -------------------------------------------------------------

let exporting = false;
let abort = false;

/// Tell the backend whether files are being written, for the question the
/// window's cross asks. `starting` stands from the press to the end of a run,
/// and `batchRunning` over the opening of each job as well.
function sayRunning() {
  if (invoke) invoke("set_running", { running: starting || batchRunning }).catch(() => {});
}
/// The row being written, so a progress event can be told apart from a stale
/// one belonging to the row before it.
let writing = null;
/// The rows of a join, with the stretch of the one file each of them holds.
/// Null for every other run.
///
/// A list written a file apiece has one row under the head at a time, and the
/// engine's report is about that row: the report *is* the row's progress. A
/// join is one report over the whole list, because it is one file. Put onto
/// the first row alone it left the other eleven sitting at nought until the
/// run ended, and the run's own bar -- worked out as one row of twelve --
/// stopped at a twelfth and then jumped to full. So a join's report is read
/// as a position in the list here, and the rows are filled from where it
/// falls. See `joinParts`.
let writingJoin = null;
/// Whether the row being written is in a pass over the finished file, and
/// which: "tables" for the one that puts the broadcast's own tables back,
/// "arrivals" for the arrival times of a standalone `.m2ts`, false while it
/// is being written. Held so the sentence is written once, on the report
/// that crosses over, rather than on every one after it.
let writingTables = false;
/// What that row's output file is called, for the sentence the second pass
/// writes. Held because the report carries the recording's path and the
/// sentence is about the file being written.
let writingName = "";
let began = 0;
/// What a disc run does after the last cut: the index the recordings are
/// wrapped in, and the image the folder is wrapped in. Both are minutes of
/// work on a disc's worth of material, so they are rows in the list and turns
/// on the bar rather than a percentage in the status line -- a bar that sat
/// full while the disc was still being written was saying the run was over.
let discSteps = [];
/// When the stretch the bar is currently about began, which is the run for
/// the cuts and the step itself for each of those two. What is left is worked
/// out from it; what has gone is always the whole run.
let phaseBegan = 0;
/// Whether the last run was stopped before the disc's image was begun.
let imageLeft = false;

function discStep(key) {
  return discSteps.find((s) => s.key === key);
}

/// A step is over. Done fills its bar, because a pass that reports in
/// thousandths stops somewhere short of the end; failed leaves the bar where
/// it stopped, which is where it went wrong.
function finishStep(key, state) {
  const step = discStep(key);
  if (!step) return;
  step.state = state;
  if (state === "done") {
    step.progress = 1;
    step.note = "100%";
    paintOutProgress(1, phaseBegan);
  } else {
    step.note = t("out.stepFailed");
    // Whatever was to come after it is not coming.
    for (const s of discSteps) {
      if (s.state === "waiting") {
        s.state = "skipped";
        s.note = t("out.skipped");
      }
    }
  }
  renderOutScreen();
}

function renderOutScreen() {
  // The same ask the settings screen makes, because this screen shows the
  // path too and a run can be started from here without that one ever having
  // been drawn. See `askFreeFolder`.
  askFreeFolder().then((moved) => moved && renderOutScreen());
  // Where the files actually land, folder of their own included: this line
  // is read while the run is watched, and a path that is one level off the
  // one being written to is worse than no line at all. With no folder
  // chosen there is no one path to write -- the cuts go beside the
  // recordings they were made from, which can be three folders -- so the
  // folder of their own is named beside the phrase rather than left out of
  // it, which was this line saying the cuts land somewhere they do not.
  const sub = subfolderNow();
  // What the run in hand writes, not the tab last pressed: a look at the other
  // method's settings half way through is not where the files are going. See
  // `runDisc`.
  el("out-dir-shown").value = writesDisc()
    ? outDir()
      ? t("outset.discPath", { dir: discDir() })
      : t("outset.discHere")
    : outDir()
      ? beneath(outDir())
      : sub
        ? t("outset.sameAsInputSub", { name: sub })
        : t("outset.sameAsInput");
  const list = ready();
  // And a row the run could not write for want of its recording: a read of it
  // again at its turn that failed takes it out of `ready`, and with it went
  // the only place this screen said why -- 失敗 1 本, and no row in red.
  const drawn = clips.filter((c) => c.state === "ready" || (c.state === "error" && c.out.state === "error"));
  el("out-idle").hidden = drawn.length > 0;
  // Idle, the screen speaks for whichever clip is about to be written first;
  // running, `runExport` points it at the one under the head. Just finished,
  // it stays on the frame the head stopped at.
  if (!exporting && !stillHeld()) {
    const first = list[0] || null;
    // With the share the run would be given, where there is one to have: a
    // list that has to be made smaller to fit its disc is not going to be
    // copied losslessly, and saying so the moment before the button is
    // pressed is the same untruth as saying it while the run goes. The ask
    // is the gauge's own and its answer is cached, so it is put only when
    // the box that makes it matter is ticked.
    if (bdavMode() && settings.fit) {
      fitShare().then((share) => !exporting && showReencode(first, share));
    } else {
      showReencode(first);
    }
  }
  // The picture half of the note is cached against the clip and its cuts;
  // this puts the audio half back on it, which the settings can have changed
  // since.
  paintShotsNote();
  const rows = el("out-list");
  // The cuts, and then what the disc is wrapped in. The two come out of the
  // same shape as a cut because they are the same thing to whoever is
  // watching: a named piece of the run, with how far through it is.
  const shown = [
    ...drawn.map((c, i) => ({
      n: String(i + 1),
      name: clipLabel(c),
      len: fmt(keepsOf(c).reduce((n, k) => n + (k.b - k.a), 0)),
      out: c.out,
      clip: c,
    })),
    ...discSteps.map((s) => ({ n: "", name: s.label, len: "", out: s })),
  ];
  rows.innerHTML = shown
    .map(
      (s) => `<li class="${s.out.state}">
        <span class="n">${s.n}</span>
        <span class="nm">${esc(s.name)}</span>
        <span class="len dim">${s.len}</span>
        <span class="pbar"><span></span></span>
        <span class="note dim" title="${esc(engineSays(s.out.detail || s.out.note || ""))}">${esc(s.out.state === "error" ? rowSays(s.out.note || "", s.clip) : engineSays(s.out.note || ""))}</span>
      </li>`
    )
    .join("");
  // The bar is filled from here rather than written into the markup above: a
  // `style` attribute in markup is the one thing the window's content policy
  // turns off, and the property is not.
  shown.forEach((s, i) => {
    const bar = rows.children[i]?.querySelector(".pbar span");
    if (bar) bar.style.width = `${Math.round(s.out.progress * 100)}%`;
  });
  followRow(rows, shown.findIndex((s) => s.out.state === "running"));
  paintButtons();
}

/// Keep the row under the writing head where it can be seen.
///
/// The list shows three rows at a time and a disc's run is a dozen or twenty
/// long, so the row that is actually moving spends most of a run below the
/// fold -- and the markup above is rebuilt on every progress report, which
/// puts a scroll back at the top as fast as anybody could set it.
///
/// Middled rather than merely brought into view, so that what is around it
/// is readable too: the row above is what was just written and the row below
/// is what comes next, and those are the two things somebody looking at a
/// run wants beside the one in hand. `offsetTop` is the row's place in the
/// list because the list is positioned; see `#out-list` in the stylesheet.
function followRow(rows, at) {
  const row = at >= 0 ? rows.children[at] : null;
  if (!row) return;
  const middle = row.offsetTop - (rows.clientHeight - row.offsetHeight) / 2;
  rows.scrollTop = Math.max(0, Math.min(middle, rows.scrollHeight - rows.clientHeight));
}

/// Paint the bar for the stretch of the run it is currently about.
///
/// `since` is when that stretch began: the run itself while the cuts are
/// being written, and the step itself for each of the two a disc is finished
/// with. Time gone is always the whole run -- somebody watching wants to know
/// how long they have been waiting, not how long this pass has -- and time
/// left is worked out inside the stretch, because the rate of one says
/// nothing about the rate of the next.
function paintOutProgress(overall, since = began) {
  const pct = Math.round(overall * 100);
  el("progress-bar").style.width = `${pct}%`;
  el("out-pct").textContent = `${pct}%`;
  el("out-elapsed").textContent = t("out.elapsed", {
    t: clock((Date.now() - began) / 1000),
  });
  const spent = (Date.now() - since) / 1000;
  el("out-left").textContent =
    overall > 0.01
      ? t("out.left", { t: clock((spent / overall) * (1 - overall)) })
      : t("out.leftUnknown");
  // Every pass of a run reports through here -- the cuts, the index, the
  // image -- so this is where the row of the queue the run belongs to hears
  // about all three. See `paintJobProgress`.
  paintJobProgress(overall, since);
}

if (listen) {
  listen("export-progress", (ev) => {
    const [path, tables, done, within, arrivals] = ev.payload;
    if (!writing || writing.path !== path) return;
    const clip = writing;
    // Whether anything anybody can see has moved since the last report. What
    // it saves is the whole row list rebuilt from markup plus a layout read
    // to keep the moving row in view; the reports come in twice a second
    // either way.
    let moved;
    // Outside the guard below, both of them: this is what moves the stage on
    // to the next stretch of the cut, and a stretch can begin between two
    // whole percent.
    //
    // `within` rather than `done`, and only while the pictures are being
    // written. The two are the same number only for a cut with no second
    // pass: `done` is the whole job, so on a `.ts` the stage reached seven
    // tenths of the way through the cut while it was being written and then
    // walked the rest of it during the pass that puts the tables and the
    // data broadcast in, where there is nothing left to encode.
    if (writingJoin) {
      const was = Math.round(writingJoin.done * 100);
      writingJoin.done = done;
      // The head's place in the list. The second pass is over the finished
      // file rather than over any one row, so the rows stand full through it
      // -- which leaves the job's own figure as the only thing still moving,
      // so it is asked as well as the rows.
      moved = followJoin(tables ? 1 : within);
      if (Math.round(done * 100) !== was) moved = true;
    } else {
      const was = Math.round(clip.out.progress * 100);
      clip.out.progress = done;
      clip.out.note = `${Math.round(done * 100)}%`;
      if (!tables) followWrite(within);
      moved = Math.round(done * 100) !== was;
    }
    // The second pass over the file, which a `.ts` always has: the tables the
    // muxer cannot write, put back over the ones it did. It is a read and a
    // write of the whole finished file, so a window still saying 出力中
    // through it is saying the wrong thing for a third of the run.
    // And a `.m2ts` of its own has one more, last: its arrival times,
    // written again over the whole file.
    const stage = arrivals ? "arrivals" : tables ? "tables" : false;
    if (stage !== writingTables) {
      writingTables = stage;
      if (stage) {
        el("out-state").textContent = t(
          stage === "arrivals" ? "out.writingArrivals" : "out.writingTables",
          { name: writingName },
        );
      }
    } else if (!moved) {
      return;
    }
    renderOutScreen();
    const all = ready();
    const finished = all.filter((c) => c.out.state === "done").length;
    // A join's report already covers the whole list, because the list is one
    // file; every other run reports a row at a time, so the rows already
    // written are counted in beside it.
    const overall = writingJoin ? done : all.length ? (finished + done) / all.length : 0;
    paintOutProgress(overall);
  });
}

if (listen) {
  // The image says how far through it is once for every megabyte it copies,
  // which on a disc is twenty thousand times. Painting a whole list for each
  // of those is work nobody can see: the screen only changes when the
  // rounded percentage does.
  //
  // `said` is the line the status is to be left on, and it goes up before the
  // bars are painted rather than after: the batch tool's card reads that line
  // as the run moves -- see `followJob` -- and a card painted first would be a
  // card a step behind the step it is about.
  const stepped = (step, done, said) => {
    const was = Math.round(step.progress * 100);
    step.progress = done;
    step.note = `${Math.round(done * 100)}%`;
    if (Math.round(done * 100) === was) return;
    el("out-state").textContent = said;
    paintOutProgress(done, phaseBegan);
    renderOutScreen();
  };

  listen("image-progress", (ev) => {
    if (!exporting) return;
    const step = discStep("image");
    if (!step) return;
    stepped(
      step,
      ev.payload,
      t("out.imaging", { udf: settings.image, pct: Math.round(ev.payload * 100) })
    );
  });

  // The pass that writes the disc's index reads every stream back, which on
  // a disc's worth of recordings is minutes. It reports one recording at a
  // time; the bar is about the whole step, so the recordings before this one
  // are counted into it.
  listen("bdav-progress", (ev) => {
    const [clip, done] = ev.payload;
    if (!exporting) return;
    const step = discStep("index");
    if (!step) return;
    const k = step.clips.indexOf(clip);
    const overall = k < 0 ? done : (k + done) / step.clips.length;
    stepped(step, overall, `${t("out.bdavIndexing", { clip })} ${Math.round(done * 100)}%`);
  });
}

/// The one button on the 出力 screen, which says what pressing it now does.
///
/// 出力中止 while a run is on and 出力開始 the rest of the time. Greyed out
/// with nothing to write, while the queue is being written by the tool -- and
/// while a stop is already on its way, because 中止 twice is not twice as
/// stopped and the state line has just said so.
///
/// Hidden altogether in the batch tool, which has its own control on the bar
/// over a queue rather than over one list; see the startup code.
function paintExportButton() {
  const button = el("run-export");
  if (!button || button.hidden) return;
  // Starting is part of the run: the disc's names being read, the numbers
  // being taken. Still labelled 出力開始 then, a second press looked like
  // a start and stopped the run instead.
  const running = exporting || starting;
  relabel(button, t(running ? "out.abort" : "out.run"));
  button.disabled = running ? abort : ready().length === 0 || batchRunning;
}

/// The button beside it, which is about the queue rather than about now.
///
/// バッチに登録 in a window with a list of its own, バッチを上書き in one that
/// was opened on a job out of the queue -- the same act, said about the file
/// that window is holding. Written here rather than marked up for the reason
/// the button above it is: the label is what pressing it does, not what the
/// button is called.
function paintEnlistButton() {
  const button = el("enlist-export");
  if (!button || button.hidden) return;
  relabel(button, t(queuedJob ? "out.overwrite" : "out.enlist"));
  button.disabled = clips.length === 0 || exporting || batchRunning;
}

el("run-export").addEventListener("click", () => {
  if (!exporting && !starting) {
    runExport();
    return;
  }
  abort = true;
  // A check under way stops at once: it writes nothing, so there is nothing
  // for it to finish first.
  invoke("stop_verify").catch(() => {});
  // And a row being read again before the run starts (`restamp`), which the
  // run otherwise waited out -- minutes for a long recording on a share --
  // before it turned back. The walks of other rows stopped with it go back
  // to 解析待ち and are taken again (`walkAgain` puts a stopped re-read back
  // on its old walk).
  if (rereading) invoke("stop_batch", { lane: "walk" }).catch(() => {});
  el("out-state").textContent = t("out.aborting");
  paintExportButton();
});

// --- 実行ログ ---------------------------------------------------------------
//
// One file a run, in the program's log folder: what the run was asked to do,
// what became of each recording, and what the engine and libav said while
// it happened. The screen shows the same run while it goes and forgets it
// when the next one starts; the file is what is left to read afterwards,
// and what goes with a bug report. See `runlog.rs`.

/// The time of day in front of each of the window's own lines.
function logClock() {
  const d = new Date();
  const two = (n) => String(n).padStart(2, "0");
  return `${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}`;
}

/// Write lines of the window's into the run's log, each with the time.
function runLogLine(...lines) {
  if (!runLogging || !invoke) return;
  const at = logClock();
  invoke("run_log_line", { lines: lines.map((l) => `${at}  ${l}`) }).catch(() => {});
}

/// Start the file for a run, headed with what it was asked to do.
async function openRunLog(list, share) {
  if (!invoke) return;
  const d = new Date();
  const two = (n) => String(n).padStart(2, "0");
  const stamp =
    `${d.getFullYear()}${two(d.getMonth() + 1)}${two(d.getDate())}-` +
    `${two(d.getHours())}${two(d.getMinutes())}${two(d.getSeconds())}`;
  // The settings as the run has them, less what is about the rows rather
  // than the run: the folder of its own is named below with the rest of
  // where things go.
  const { master, ...asked } = settings;
  const head = [
    `${t("log.started")}: ${d.toLocaleString()}`,
    `${t("log.project")}: ${projectPath || t("project.untitled")}`,
    // With the check, which is 環境設定's now rather than one of these, and
    // is still part of what the run was asked to do.
    `${t("log.settings")}: ${JSON.stringify({ ...asked, subfolder: runFolder, verify: prefs.get("verify") === true })}`,
  ];
  if (share !== null) head.push(`${t("log.share")}: ${sharePct(share)}%`);
  head.push(`${t("log.clips")}: ${list.length}`);
  list.forEach((c, i) => {
    const kept = rangesOf(c)
      .map(([a, b]) => `${fmt(a)}-${fmt(b)}`)
      .join(", ");
    head.push(`  ${i + 1}. ${c.path}`, `     ${t("log.kept")}: ${kept || "-"}`);
  });
  try {
    // Nor is one whose folder does not answer, for longer than `inTime` gives
    // it or past 中止: the run stood at 待機中 with the button doing nothing.
    // Given up here, it is given up on the other side as well: opened after
    // all, it would take the lines of the run after this one.
    const asked = invoke("run_log_open", { stamp, head });
    if (!(await orStopped(inTime(asked)))) {
      invoke("run_log_close").catch(() => {});
      // Behind what the run has said of its rows, not over it.
      if (!abort) {
        if (sticky) note(`${sticky} ${t("out.logHangs")}`);
        else sayNote("out.logHangs");
      }
      throw new Error("no answer");
    }
    runLog = await asked;
    runLogging = true;
  } catch (e) {
    // A log that cannot be written is not a reason to stop a run that can.
    jlog(`run log: ${e}`);
    runLog = "";
    runLogging = false;
  }
  paintLogButton();
}

/// The run is over; the file stays for 実行ログを開く.
function closeRunLog() {
  if (!runLogging) return;
  runLogging = false;
  invoke("run_log_close").catch(() => {});
  paintLogButton();
}

function paintLogButton() {
  el("open-log").hidden = !runLog;
}

el("open-log").addEventListener("click", () => {
  if (!runLog) return;
  invoke("open_log", { path: runLog }).catch((e) => sayRaw(String(e)));
});

// --- 出力後の検証 -------------------------------------------------------------
//
// With 出力後に検証する on, each file is read back as soon as it is written
// and lined up against the recording it was cut from: as many pictures as
// were asked for, the copied ones the same bit for bit, the re-encoded ones
// the same pictures, nothing the decoder had to paper over, and sound that
// runs as long as the pictures. See `smartcut_core::verify`.

/// The row the check under way is about, for its progress reports.
let checking = null;

if (listen) {
  listen("verify-progress", (ev) => {
    const [path, f] = ev.payload;
    if (!checking || checking.path !== path) return;
    const was = Math.round(checking.out.progress * 100);
    checking.out.progress = f;
    if (Math.round(f * 100) === was) return;
    checking.out.note = t("out.verifyPct", { pct: Math.round(f * 100) });
    renderOutScreen();
  });
}

/// How closely a file can be lined up against its recordings.
///
/// A crossing's pictures belong to neither clip, so a join that has one is
/// read for damage and length only; pictures written back smaller to fit a
/// disc are counted but not compared, since none of them is the recording's
/// any more; and sound alone has no pictures to line up.
function compareFor(sent, share, sound) {
  if (sound) return "none";
  if (sent.length > 1 && sent.slice(0, -1).some((c) => c.after && c.after.kind !== "none")) return "none";
  return share !== null ? "count" : "pictures";
}

/// Read `out` back and check it. Answers what the row should say, and
/// whether the file failed the check.
///
/// `row` is the row whose bar the check moves: the clip, or the first clip
/// of a join. `sent` is each clip as the engine was sent it -- its path, its
/// ranges and what follows it -- and not the rows as they are now: the editor
/// stays open on the list while a run writes it, and a cut made there during
/// the minutes a file took to write would have the file checked against
/// ranges it was never written with, and failed. `sound` is whether it was
/// written as sound alone, as the engine was told then: the container on the
/// screen can have been changed since, and a file of pictures read as sound,
/// or one of sound lined up against pictures, was a check that said the wrong
/// thing about it.
async function verifyWritten(row, out, sent, share, master, sound) {
  checking = row;
  row.out = { state: "running", progress: 0, note: t("out.verifyPct", { pct: 0 }) };
  el("out-state").textContent = t("out.verifying", { name: nameOf(out) });
  renderOutScreen();
  runLogLine(t("out.verifying", { name: out }));
  try {
    const asked = invoke("verify_output", {
      output: out,
      // With what follows each clip, as `export_joined` was sent it: the
      // last clip's is not. See `CheckClip`.
      clips: sent.map((c, i) => ({
        path: c.path,
        ranges: c.ranges,
        after: sent.length > 1 && i < sent.length - 1 ? c.after ?? null : null,
        dropStreams: c.dropStreams ?? null,
        dropPids: c.dropPids ?? null,
      })),
      // A join's master and what it left out, as `export_joined` was sent
      // them: the other clips' tracks are paired with the master's by place
      // among all of its tracks, and the check has to pair them the same way.
      master: sent.length > 1 ? master : null,
      compare: compareFor(sent, share, sound),
    });
    let r = await orStopped(asked);
    if (!r) {
      // 中止, which the check sees between two reads. Given a moment to; a
      // recording whose share has stopped answering ends none, and the run,
      // its file whole, stood there until the share was back. Told once more,
      // for a press that came before the check had begun.
      invoke("stop_verify").catch(() => {});
      r = await Promise.race([asked, new Promise((_, no) => setTimeout(() => no("stopped"), 3000))]);
    }
    const said = verdict(r);
    runLogLine(said.detail);
    return said;
  } catch (e) {
    // Stopped, or the file could not be read back. Neither says the file is
    // wrong, so the row keeps its 完了 and says it was not checked.
    const why = abort ? t("out.verifyStopped") : t("out.verifyFailed", { e: String(e) });
    runLogLine(why);
    return { failed: false, note: t("out.verifySkipped", { why }), detail: why };
  } finally {
    checking = null;
  }
}

/// Which way the pictures do not run as the kept ranges do: a stretch of
/// them missing, or a length outside what the ranges hold (one figure, or
/// the two it may lie between).
function keptWrong(r) {
  const num = (x) => typeof x === "number" && Number.isFinite(x);
  const to = num(r.keptTo) ? r.keptTo : num(r.keptSeconds) ? r.keptSeconds : null;
  const from = num(r.keptFrom) ? r.keptFrom : to;
  const slack = num(r.keptSlack) ? r.keptSlack : 0;
  const s1 = (x) => x.toFixed(1);
  const fits = to !== null && num(r.seconds) && r.seconds >= from - slack && r.seconds <= to + slack;
  if (to !== null && num(r.seconds) && !fits) {
    return Math.abs(to - from) < 0.05
      ? t("out.verifyLength", { got: s1(r.seconds), want: s1(to) })
      : t("out.verifyLengthRange", { got: s1(r.seconds), from: s1(from), to: s1(to) });
  }
  if (num(r.gapSeconds) && num(r.gapInSource) && r.gapSeconds > r.gapInSource + slack) {
    return t("out.verifyGaps", { got: s1(r.gapSeconds), want: s1(r.gapInSource) });
  }
  return t("out.verifyRuns");
}

/// What the check found: `note` as the row puts it, after its 完了 or in
/// place of it, and `detail` in full, for the row's tooltip and the log.
function verdict(r) {
  const secs = (d) => Math.abs(d).toFixed(1);
  // Off by where it is laid (out of step) rather than by its length: to the
  // hundredth, since a tenth of a second is what it is about.
  const steps = r.soundStep || [];
  const sound = r.soundOff
    .map(([i, d]) =>
      steps.some(([j, e]) => j === i && e === d)
        ? t(d > 0 ? "out.verifySoundLate" : "out.verifySoundEarly", { i, secs: Math.abs(d).toFixed(2) })
        : t(d < 0 ? "out.verifySoundShort" : "out.verifySoundLong", { i, secs: secs(d) }))
    .join(t("sep"));
  if (!r.picturesOk) {
    let why;
    if (r.picturesLost) {
      why = t("out.verifyNoPictures");
    } else if (r.compared && r.produced !== r.expected) {
      why = t("out.verifyCount", { got: r.produced, want: r.expected });
    } else if (!r.copiesOk) {
      why = t("out.verifyCopies", { n: r.copyMisses, planned: r.plannedCopy });
    } else if (r.unlike > 0) {
      why = t("out.verifyUnlike", { n: r.unlike, at: fmt(r.firstUnlike || 0) });
    } else if (r.doubled > 0) {
      why = t("out.verifyDoubled", { n: r.doubled, at: fmt(r.firstDoubled || 0) });
    } else if (r.pictures && r.produced === 0) {
      why = t("out.verifyNoPictures");
    } else if (r.runsAsKept === false) {
      // Every count above right and the pictures still not as long as the
      // kept ranges hold, or a stretch of them missing: said as that, not
      // as "0 frames damaged". See `Report::runs_as_kept` in verify.rs.
      why = keptWrong(r);
    } else {
      why = t("out.verifyDamaged", { n: r.damaged });
    }
    const said = sound ? `${why}${t("sep")}${sound}` : why;
    return { failed: true, note: said, detail: said };
  }
  let ok;
  if (!r.pictures) ok = t("out.verifyOkSound", { secs: r.seconds.toFixed(1) });
  else if (r.compared && r.identical > 0) ok = t("out.verifyOkSame", { n: r.produced, same: r.identical });
  else ok = t("out.verifyOkCount", { n: r.produced });
  return {
    failed: false,
    note: t(sound ? "out.verifyOkMind" : "out.verifyOk"),
    detail: sound ? `${ok}${t("out.verifyMind", { what: sound })}` : ok,
  };
}

/// What `export` / `export_joined` answered: whether the engine wrote the
/// file by other plans than the plan line showed (`whole`), and the notes it
/// could say only once the file was written (`left`: an `.m2ts` whose
/// arrival times could not be stamped). A bare boolean is the answer of a
/// backend that had no notes to give.
function engineTold(told) {
  if (told && typeof told === "object") {
    return {
      whole: !!told.replanned,
      left: Array.isArray(told.notes) ? told.notes.filter((n) => typeof n === "string" && n) : [],
    };
  }
  return { whole: !!told, left: [] };
}

/// Said where the engine wrote `out` by other plans than it was handed
/// (`engineTold`'s `whole`), by the codec of `master` -- the row whose
/// stream the file is written as (the only row of a single cut): every
/// reason the engine has is that stream's. AV1: a cut into MP4 written again
/// with every picture re-encoded. Theora: a master whose setup header is not
/// the encoder's (a GStreamer-made .ogv: every picture written afresh), or a
/// joined recording's that is not the master's (that recording re-encoded).
/// Else a joined recording whose stream record is not the master's (Ut
/// Video, FFV1). Said as the AV1 one, a Theora or Ut Video file was told its
/// AV1 settings differed; asked of every row of a join, an AV1 master
/// joined with a Theora clip was told about Theora tables.
function sayReplanned(master, out) {
  const codec = String((master && master.info && master.info.codec) || "").toLowerCase();
  const key = codec === "theora" ? "out.theoraWhole" : codec === "av1" ? "out.av1Whole" : "out.joinedWhole";
  sayNote(key, { name: nameOf(out) });
}

/// A row's detail with those notes after it, each said in the language in
/// force where it is one the catalogue knows (`engineSays`).
function withLeft(detail, left) {
  if (!left.length) return detail;
  const said = left.map(engineSays).join("\n");
  return detail ? `${detail}\n${said}` : said;
}

/// A join given up for one of its rows, said on that row and in the log.
function sayUnjoined(list, { clip, why }) {
  for (const c of list) {
    c.out = c === clip
      ? { state: "error", progress: 0, note: why }
      : { state: "skipped", progress: 0, note: t("out.skipped") };
  }
  runLogLine(`${t("log.failed")}: ${clip.path}: ${why}`);
  renderOutScreen();
}

/// Write the whole list as one file.
///
/// Returns whether it landed. Every row carries the run's state, because
/// every row is in the file: a list of twelve that failed is twelve rows
/// that were not written, and one of them showing an error while the other
/// eleven said nothing would be eleven rows lying about what happened.
async function writeJoined(list) {
  // The cuts as they were settled for this file; see below.
  const cutsNow = () => JSON.stringify(list.map(cutsSig));
  let settled = cutsNow();
  // Named after the run's own first row: a walk that landed during the waits
  // before the run can have put a row above it that is not in this join.
  const out = joinedPath(list);
  // Taken with the name, which it names; see the same in `startExport`.
  const sound = soundOnly();
  const audio = audioAsked();
  // The engine refuses to write over a recording of the join itself; the
  // list's other rows -- one still unread, one that would not open -- are
  // recordings it does not know about, as they are for a file apiece.
  const same = list.some((c) => c.path === out);
  const clash = same || (await askedSaid(invoke("names_an_input", { output: out, inputs: runInputs() })));
  if (clash) {
    const why = t(same ? "out.sameName" : "out.overwritesInput");
    for (const c of list) c.out = { state: "error", progress: 0, note: why };
    renderOutScreen();
    return false;
  }
  if (abort) {
    for (const c of list) c.out = { state: "skipped", progress: 0, note: t("out.skipped") };
    renderOutScreen();
    return false;
  }
  const empty = list.find((c) => !rangesOf(c).length);
  if (empty) {
    for (const c of list) {
      c.out = c === empty
        ? { state: "error", progress: 0, note: t("out.allCut") }
        : { state: "skipped", progress: 0, note: t("out.skipped") };
    }
    renderOutScreen();
    return false;
  }
  const share = (await orStopped(fitShare())) ?? null;
  // The run is drawn on the first row, because the bar the engine reports
  // against is tagged with the first recording -- see `export_joined`.
  writing = list[0];
  // And every row of it is in the file the reports are about, at a known
  // place: see `writingJoin`. The share goes in beside them because the stage
  // is moved from row to row as the head passes, and what a recording's
  // pictures are written at is part of what the stage says about it.
  // `asked` starts at nothing rather than at the first row: the first report
  // is what puts that row's line up, and a row this already claimed to have
  // asked for would never get one. The ask itself costs nothing -- the stage
  // is showing that row already and `showReencode` sees as much.
  writingJoin = { parts: joinParts(list), at: null, asked: null, done: 0, share, out };
  writingTables = false;
  writingName = nameOf(out);
  for (const c of list) c.out = { state: "waiting", progress: 0, note: t("out.waiting") };
  el("out-state").textContent = t("out.writing", { name: writingName });
  renderOutScreen();
  await orStopped(showReencode(list[0], share));
  // Cut again or opened while the name, the room and the plan were asked for,
  // which a slow share makes seconds of: settled again, as before them. A ✂
  // still waiting on the stage was left out of the file, one just made was
  // not run over a dropout, and a row opened meanwhile was written on a clock
  // its walk had not settled.
  let unjoined = null;
  while (!abort && !unjoined && (list.some(owesTurn) || cutsNow() !== settled)) {
    unjoined = await joinSettled(list);
    settled = cutsNow();
    const gone = list.find((c) => !rangesOf(c).length);
    if (!abort && !unjoined && gone) unjoined = { clip: gone, why: t("out.allCut") };
    if (abort || unjoined) break;
    writingJoin.parts = joinParts(list);
    await orStopped(showReencode(list[0], share));
  }
  if (abort || unjoined) {
    writing = null;
    writingJoin = null;
    if (!abort) sayUnjoined(list, unjoined);
    else for (const c of list) c.out = { state: "skipped", progress: 0, note: t("out.skipped") };
    renderOutScreen();
    return false;
  }
  sayWhatIsWritten(list[0], out, share, onShow && onShow.fit, true);
  // And over the top of it, where there are crossings: a transition is
  // seconds of encoding that belong to no clip's ranges at all, so no row's
  // line will ever mention it. This is the run's own sentence and it stands
  // until the first report arrives -- which is not the instant it goes up:
  // every recording of the list is opened and planned before a byte is
  // written, and on a dozen of them that is the several seconds this is on
  // screen for. After that the line belongs to the row under the head, which
  // is the thing that is actually happening.
  const crossings = list.slice(0, -1).filter((c) => c.after && c.after.kind !== "none");
  if (crossings.length) {
    const secs = crossings.reduce((n, c) => n + Number(c.after.seconds || 0), 0);
    el("out-state").textContent = t("out.writingCrossings", {
      name: writingName,
      n: crossings.length,
      secs: fmtSecs(secs),
    });
  }
  if (onShow && onShow.r.segs.length) stageShot(0);
  const master = masterClip(list);
  // Kept for the check after it, which reads the file against what was sent.
  const sent = list.map((c) => ({
    path: c.path,
    // What the span notes call it: the row's label, not its file's name
    // (two rows of one recording, a disc title's clip number).
    name: clipLabel(c),
    ranges: rangesOf(c),
    dropStreams: opened(c) ? c.edit.dropStreams || [] : [],
    dropPids: opened(c) ? subpictureDrops(c) : c.dropPids,
    // The last row has nothing to give way to, so whatever it carries is
    // not sent: the engine would read it as a fade to black at the end
    // of the file, which is a thing to ask for rather than to inherit
    // from 一括適用.
    after: c === list[list.length - 1] ? null : c.after,
    poster: coverAt(c),
  }));
  try {
    const told = await invoke("export_joined", {
      clips: sent,
      master: Math.max(0, list.indexOf(master)),
      output: out,
      ...audio,
      // A joined file declares its sound once, so the counts are the
      // master's -- each track's own where that row has one, and the
      // screen's where it has not. The same rule every other question about
      // a join follows. A row that asked for a count and is not the master
      // has asked it of a file that cannot answer per row; `renderOutset`
      // says so beside the picker.
      ...channelsAsked(master),
      soundOnly: sound,
      subtitles: settings.subtitles,
      dataBroadcast: prefs.get("dataBroadcast") !== false,
      videoShare: share,
      chapters: fileChapters(out) ? joinedChapters(list) : [],
    });
    followWrite(1);
    let extra = "";
    let detail = "";
    const { whole, left } = engineTold(told);
    if (prefs.get("verify") === true && !abort) {
      const v = await verifyWritten(list[0], out, sent, share, Math.max(0, list.indexOf(master)), sound);
      if (v.failed) {
        for (const c of list) c.out = { state: "error", progress: 0, note: v.note, detail: withLeft(v.note, left) };
        for (const line of left) sayRaw(line);
        return false;
      }
      extra = v.note;
      detail = v.detail;
    }
    detail = withLeft(detail, left);
    for (const c of list) c.out = { state: "done", progress: 1, note: t("out.done", { extra }), detail };
    runLogLine(`${t("log.wrote")}: ${out}`);
    sayNote("out.joined", { n: list.length, name: nameOf(out) });
    // Said after the line above, which would otherwise take its place: the
    // engine wrote the file by other plans than the plan line showed.
    if (whole) sayReplanned(master, out);
    for (const line of left) sayRaw(line);
    return true;
  } catch (e) {
    for (const c of list) c.out = { state: "error", progress: 0, note: String(e) };
    runLogLine(`${t("log.failed")}: ${out}: ${e}`);
    return false;
  } finally {
    writing = null;
    writingJoin = null;
    renderOutScreen();
    paintOutProgress(1);
  }
}

async function runExport() {
  if (exporting || starting) return;
  // Before the button is painted (`startExport` clears it as well): after a
  // run stopped, 出力中止 came up greyed, and stayed so while this one waited
  // on a ✂ (`cutLandedNow`), with nothing left to press.
  abort = false;
  starting = true;
  // Here and not only where the lanes are stood aside: a throw before that
  // put them back as the run before this one had found them.
  heldBeforeRun = paused;
  resumeAfterRun = false;
  openedInRun.clear();
  sayRunning();
  paintExportButton();
  // What the state line says, for a 中止 that comes before anything is
  // written: no summary follows to replace 中止します, which stood there
  // over a run that had already turned back.
  const said = el("out-state").textContent;
  try {
    await startExport();
  } catch (e) {
    // A call that threw rather than said no, somewhere between the pieces of
    // the run that handle their own failures. What the run had taken is given
    // back the way a run that ends gives it back, so that the lanes are not
    // left stopped and the list does not go on reading as being written.
    jlog(`export: ${e}`);
    sayRaw(String(e));
    closeRunLog();
    exporting = false;
    writing = null;
    runDir = null;
    runDisc = null;
    runFolder = null;
    paused = heldBeforeRun && !resumeAfterRun;
    resumeAfterRun = false;
    pump();
    renderOutScreen();
  } finally {
    starting = false;
    sayRunning();
    runOrder = null;
    // Asked to go again during a run that turned back before it had stood
    // the lanes aside.
    if (resumeAfterRun) {
      resumeLanes();
      resumeAfterRun = false;
      pump();
    }
    if (abort && el("out-state").textContent === t("out.aborting")) el("out-state").textContent = said;
    paintExportButton();
  }
}

/// Whether the lanes were stood aside by somebody before this run began,
/// which is what they go back to when it ends. See `runExport`.
let heldBeforeRun = false;

/// Which of the names this run's image goes under -- `image` where the
/// backend gave one, and the folder typed with `.iso` on -- a row of the
/// list is read out of, or null: the row's
/// path is a file inside it (`x.iso/BDMV/STREAM/00001.m2ts`, a DVD title on
/// `x.iso/VIDEO_TS/...`) or the image itself. Every row, as `bdav_image`
/// takes every row. By name only, so a row reached under another spelling
/// (a share by its mount, a link) is not seen here -- `bdav_image` still
/// refuses it after the cut, by file.
function imageIsRead(image) {
  // One spelling of a path: `/` for `\`, no doubled separator past a share's
  // leading two, no `.` step, no trailing separator. The folder is typed, and
  // `bdav_image` reads `F/x/.` as `F/x` -- its image is `F/x.iso`, which a
  // `${typed}.iso` of `F/x/..iso` did not name, so a row read out of it was
  // refused only after the cut.
  const plain = (p) => {
    const s = String(p || "").replace(/\\/g, "/");
    const share = s.startsWith("//") ? "/" : "";
    return share + s.replace(/\/{2,}/g, "/").replace(/\/\.(?=\/|$)/g, "").replace(/\/+$/, "");
  };
  const fold = (p) => {
    const s = plain(p);
    // Names fold case where Windows writes them.
    return /^[A-Za-z]:\/|^\/\//.test(s) ? s.toLowerCase() : s;
  };
  const typed = plain(discDir());
  const named = [image, typed && `${typed}.iso`].filter(Boolean);
  return (
    named.find((i) =>
      clips.some((c) => {
        const path = fold(c.path);
        return path === fold(i) || path.startsWith(`${fold(i)}/`);
      })
    ) || null
  );
}

/// A run's wait on a ✂ (`cutLandedNow`), said on the state line once it is a
/// second long: which row it waits for, and that 出力中止 ends it. The line is
/// put back as it was, unless something else -- 中止します -- is on it by then.
async function cutLandedSaid(stop) {
  const line = el("out-state");
  const was = line.textContent;
  const since = Date.now();
  let said = was;
  const say = (text) => {
    if (text !== said && line.textContent === said) line.textContent = said = text;
  };
  try {
    await cutLandedNow(() => {
      if (stop()) return true;
      if (Date.now() - since < 1000) return false;
      const clip = byId(cutPendingId);
      say(clip ? t("out.cutOwed", { name: clipLabel(clip) }) : was);
      return false;
    });
  } finally {
    say(was);
  }
}

/// `rows` by name, the first three of them and how many more.
const namesOf = (rows) =>
  rows.slice(0, 3).map(clipLabel).join(t("sep")) +
  (rows.length > 3 ? t("list.andMore", { n: rows.length - 3 }) : "");

async function startExport() {
  // Cleared first, before any of the ways this can decline to start: a stop
  // left over from the run before -- a batch job stopped from its row --
  // reported the next job as stopped when it was in fact refused. And not
  // when the writing starts: a 中止 pressed while the disc's names are being
  // read is a stop for this run, and clearing it later threw it away.
  abort = false;
  // Nothing to collect from the editor first: it reports every change as it
  // makes it, so what the list holds is already what is on screen in there.
  // Except a ✂ still waiting on its stage (`cutLandedNow`), for as long as
  // 中止 is not pressed.
  await cutLandedSaid(() => abort);
  // 中止 in that wait, before there was a read for it to stop (`rereading`):
  // gone on from here, the run waited out a row being read again after its
  // visit (`rechecks`), minutes on a share, with the button greyed.
  if (abort) return;
  // Except a row's length, where its recording changed under it: read again
  // after a visit (`recheckLength`), which the run waits for.
  rereading = true;
  let stopped = [];
  const settled = new Set();
  const passed = [];
  try {
    await saidWhile(rereadSaid, async () => {
      // Of the rows still in the list: the look of one taken out, or of the
      // batch job before this one, stands for good on a share that went away.
      const looks = clips.filter((c) => rechecks.has(c.id)).map((c) => rechecks.get(c.id));
      if (looks.length) await orStopped(Promise.all(looks));
      // And a row nobody has opened since it was read: its file weighed again
      // (a stat each), and read afresh where it moved -- a recording still being
      // written when it was added, written now only up to the length it had then.
      stopped = await restamp(ready(), settled, passed);
    });
  } finally {
    rereading = false;
  }
  // 中止 pressed while they were read: nothing has been written, nothing
  // taken (the lanes are not stood aside yet).
  if (abort) return;
  // A re-read stopped before it landed: not written on the old walk. The
  // row is ready again, and the next 出力開始 weighs it and reads it again.
  if (stopped.length) {
    sayNote("out.notReadAgain", { name: clipLabel(stopped[0]) });
    return;
  }
  let list = ready();
  if (!list.length) return;
  // Nor while the row the editor is on was cut by hand before its walk
  // landed: see `walkOwedRow`.
  const owed = list.some((c) => c.walkOwed) ? await walkOwedNow(list) : null;
  if (owed) {
    sayNote("out.walkOwed", { name: clipLabel(owed) });
    return;
  }
  // A row `restamp` passed by because it owed the editor its walk, whose
  // walk has landed since -- in the moments `walkOwedNow` waits, or while
  // other rows were read again: weighed now, as every other row was. Taken
  // as it stood, a recording still being written, opened and cut during the
  // window's walk of the grown file, was written to the length the list had
  // read before it grew, the tail and every edit there lost.
  const late = passed.filter((c) => clips.includes(c) && c.state === "ready" && !c.walkOwed);
  if (late.length) {
    for (const c of late) settled.delete(c);
    rereading = true;
    try {
      await saidWhile(rereadSaid, async () => {
        stopped = await restamp(late, settled);
      });
    } finally {
      rereading = false;
    }
    if (abort) return;
    if (stopped.length) {
      sayNote("out.notReadAgain", { name: clipLabel(stopped[0]) });
      return;
    }
    list = ready();
    if (!list.length) return;
  }
  // The numbers in the names, held for the run. A row moved or taken out
  // while the list is being written would otherwise renumber the rows still
  // to come, and one of them could be given the name a row already written
  // has -- and be written over it. Taken with `list` rather than after the
  // waits below: a row taken out while the disc's names were being read left
  // a row of the run out of this, and it was written as `00_`.
  runOrder = clips.slice();
  // The rows this run leaves out because they are still to be read, or being
  // read (`ready`): the lanes stand aside while it writes, so they are not in
  // it at any point. Said here and in the summary: a run started a moment
  // after they were added wrote the others and called itself finished, and a
  // joined file came out without them, with nothing said.
  const unread = clips.filter((c) => c.state === "queued" || c.state === "indexing");
  // And the ones that could not be read (エラー), which are not in it either:
  // of three rows a joined file came out of two, and the summary said 2 / 2.
  const unopened = clips.filter((c) => c.state === "error");
  // The last run's sentence goes down before this one has anything to say.
  // It stands after a run ends -- which is what makes it readable at all --
  // and a folder the *previous* run was given a branch number for, left on
  // screen while this one writes, is a sentence about the wrong run.
  note("");
  // A disc is built somewhere. There is no "beside the input" for one: the
  // recordings in a list can come from four folders and a disc is one place.
  const disc = bdavMode();
  if (disc && !settings.dir) {
    sayNote("out.needDiscFolder");
    show("outset");
    el("out-dir").focus();
    return;
  }
  // A moment the playlist cannot carry is written as no moment at all, and a
  // recording that lost the night it went out somewhere between the field and
  // the disc is worth stopping for -- it is one keystroke to fix and an hour
  // of writing to find out about afterwards.
  const unreadable = disc && list.find((c) => madeOf(c) && !madeParse(madeOf(c)));
  if (unreadable) {
    sayNote("out.madeUnreadable", { name: programmeOf(unreadable) });
    show("outset");
    el("outset-clip").value = String(unreadable.id);
    renderOutset();
    el("out-made").focus();
    return;
  }
  // A codec a disc's index has no type for -- Opus, which a transport stream
  // takes -- was refused only once the cut was written, when the index was
  // made; and that failure takes every recording of the run after it off the
  // disc. So it is asked here, of each recording as it will be written,
  // before anything is cut.
  if (disc) {
    const lower = (s) => String(s || "").toLowerCase();
    for (const clip of list) {
      const facts = factsOf(clip) || {};
      let cannot = [];
      try {
        cannot = (await orStopped(invoke("disc_cannot_hold", {
          video: [lower(facts.codec)].filter(Boolean),
          // A track whose codec was not read is not one to refuse on.
          audio: keptAudio(clip).map((a) => lower(a.codec)).filter(Boolean),
          asked: audioCodecOut() || "",
        }))) || [];
      } catch (e) {
        jlog(`disc_cannot_hold: ${e}`);
      }
      if (abort) return;
      if (!cannot.length) continue;
      const pictures = cannot[0] === lower(facts.codec);
      sayNote(pictures ? "out.discNoVideo" : "out.discNoAudio", {
        name: clipLabel(clip),
        codec: cannot[0],
      });
      show("outset");
      el("outset-clip").value = String(clip.id);
      renderOutset();
      return;
    }
  }
  // A pass over another recording would be competing for the same disc, and
  // unlike the editor this is work with an end in sight that somebody is
  // watching. Both lanes stand aside until the list is written out.
  // Which of the two tabs this run writes, held from here to its end; see
  // `runDisc`. Every way out below puts it down with `runDir`.
  runDisc = disc;
  heldBeforeRun = paused;
  paused = true;
  // For 中止 before a byte is written: what was taken, given back.
  const turnBack = () => {
    runDir = null;
    runDisc = null;
    runFolder = null;
    paused = heldBeforeRun && !resumeAfterRun;
    pump();
  };
  await invoke("stop_batch", { lane: null });
  // What each recording will be called on the disc, and what the disc is
  // called. Asked before the folder below is settled, not after: the folder
  // a disc is written into is named after the disc, and a name worked out a
  // moment too late would leave the folder called something else.
  // And held: the guess is keyed by the programmes' names, and a row renamed
  // or a programme typed on the output screen while the run cut missed it
  // at the end, so a disc that keeps its name -- or the series the folder was
  // just named after -- was indexed under the moment the run ended instead.
  let runGuess = "";
  if (disc) {
    for (const clip of list) if (!abort) await askedSaid(askProgramme(clip));
    if (!abort) runGuess = (await askedSaid(guessDiscTitle(list))) || "";
    if (abort) return turnBack();
  }
  // Settled before the first byte and held until the last: see `runDir`.
  runDir = settings.dir;
  // Asked again here rather than taken off the screen: what is on screen can
  // be minutes old, and a folder of that name can have appeared in between
  // -- another window, the queue, a hand. A disc is not asked at all; a
  // second run onto one adds to it.
  const asked = subfolderAsked();
  if (!disc) {
    try {
      await askedSaid(askFreeFolder(true));
    } catch (e) {
      // Nothing written yet: a run that did not start, as below.
      sayNote("out.noFreeFolder", { e: String(e) });
      runDir = null;
      runDisc = null;
      runFolder = null;
      paused = heldBeforeRun && !resumeAfterRun;
      pump();
      return;
    }
    if (abort) return turnBack();
  }
  runFolder = subfolderNow();
  // Said rather than done quietly. A run that wrote somewhere other than
  // where the screen had been saying is a run somebody would go looking for
  // in the wrong folder.
  if (runFolder !== asked) sayNote("out.branched", { asked, name: runFolder });

  // And under which number. Settled before anything is written: the
  // numbering depends on what the disc already holds, and asking a recording
  // what programme it holds is a read of it that should not happen between
  // two cuts.
  let slots = null;
  // A run that takes the folder away once its image is made, into a folder
  // that holds no disc to add to, beside an image of that name already: that
  // image is a disc an earlier run left only as its image, and this run's
  // would replace it -- the same list again, or the next week's of a series
  // written under its own name. Refused before anything is cut; whether the
  // old image is still wanted is for whoever made it to say, by moving or
  // deleting it. See `bdav_image_in_way`.
  if (disc && settings.image) {
    const image = settings.imageOnly
      ? await askedSaid(invoke("bdav_image_in_way", { dir: discDir() }).catch(() => null))
      : null;
    if (abort) return turnBack();
    // Unless the image is the one a row of the list is read out of -- in
    // the way or not, image-only or not: then it is not an earlier run's
    // disc to move or delete but the source, and what is said is what
    // `bdav_image` says of it (in its own words, `out.imageIsRead`), which
    // it said only after the cut. Here, before anything is cut, as the
    // command line says it.
    const read = imageIsRead(image);
    if (read) {
      sayNote("out.imageIsRead", { image: read });
      runDir = null;
      runDisc = null;
      runFolder = null;
      paused = heldBeforeRun && !resumeAfterRun;
      pump();
      return;
    }
    if (image) {
      sayNote("out.imageInTheWay", { image, dir: discDir() });
      runDir = null;
      runDisc = null;
      runFolder = null;
      paused = heldBeforeRun && !resumeAfterRun;
      pump();
      return;
    }
  }
  if (disc) {
    try {
      // With whether an image is to be made of it, so that an image the run
      // could not write is refused now rather than after the cut and the
      // disc (`udfw::refused`).
      const dir = discDir();
      const taking = invoke("bdav_prepare", { dir, n: list.length, image: !!settings.image });
      slots = (await askedSaid(taking)) || null;
      if (!slots) {
        // Stopped before it answered. It takes the numbers all the same, as
        // empty streams, and they are given back once it has.
        taking
          .then((late) => invoke("bdav_discard", { dir, clips: late.map((s) => s.clip) }))
          .catch((e) => jlog(`bdav_prepare, after a stop: ${e}`));
        return turnBack();
      }
    } catch (e) {
      // Nothing has been written yet, so this is a run that did not start
      // rather than one that failed part way: the lanes get their turn back
      // and the list is as it was.
      sayNote("out.bdavFailed", { e: String(e) });
      runDir = null;
      runDisc = null;
      runFolder = null;
      paused = heldBeforeRun && !resumeAfterRun;
      pump();
      return;
    }
  }

  // What the pictures have to come to for this list to fit the disc, worked
  // out once for the whole run: the recordings share a disc, so they share
  // the answer. A run that asked per clip would give the long one a harder
  // time than the short one for no reason but its length.
  // The image's access is held from here as well: 収める prices the disc
  // with it (`discHolds`), and the check after the run and the image itself
  // must take the same one, not one changed on screen during the cutting.
  // Only where an image was asked for at the start: one turned on during the
  // run (see the image step) was priced without it, and its kind is the one
  // its control shows when the image is made.
  const runImaged = !!settings.image;
  const runAccess = runImaged ? settings.imageAccess : "";
  // What the pricing decided, for the check after a disc run to say why the
  // disc came out over (`sayDisc`): 収める as it was when the share below was
  // worked out, and whether any of the pictures can be transcoded at all (the
  // rows `discCosts` prices, by the same test).
  const runFit = !!settings.fit;
  const runShrinks = list.some((c) => c.info && c.info.video_rate > 0 && !!c.info.can_shrink);
  // And the disc it was priced for: the screen stays editable through the
  // run, and a disc chosen in the meantime measured the run against one it
  // was not priced for -- "would go no smaller" said of a disc it fits.
  const runNamed = Number(settings.disc) || 0;
  const costSig = (c) => JSON.stringify(discCosts([c]).map(({ clip, ...rest }) => rest));
  const priced = new Map(list.map((c) => [c, costSig(c)]));
  let share = (await askedSaid(fitShare(runAccess, list))) ?? null;
  // Asked again of the rows from `i` on where one of them has changed since: a
  // cut taken back while the run writes keeps more than was priced, and the
  // disc 収める was to fit came out over. Only ever less: a row cut shorter
  // leaves room, as it always has.
  const priceAgain = async (i) => {
    const left = list.slice(i);
    if (!disc || !runFit || left.every((c) => priced.get(c) === costSig(c))) return;
    for (const c of left) priced.set(c, costSig(c));
    const lost = slots.slice(0, i).filter((s, k) => list[k].out.state !== "done" && !list[k].out.kept);
    try {
      const now = await askedSaid(fitShare(runAccess, left, { disc: runNamed, lost: lost.map((s) => s.path) }));
      if (abort || !Number.isFinite(now) || now >= (share ?? 1)) return;
      share = now;
      runLogLine(`  ${t("log.share")}: ${sharePct(share)}%`);
    } catch (e) {
      jlog(`disc_room: ${e}`);
    }
  };
  // Not where none of the pictures can be transcoded: a list that cannot be
  // made to fit is still given the floor (`fitShare`), and "transcoded to
  // 35%" was said over H.264 that is copied as it is.
  if (share !== null && runShrinks) sayNote("out.shrinking", { share: sharePct(share) });
  // Stopped before a byte was written. The disc's numbers were taken, as
  // empty streams, and are given back.
  if (abort) {
    if (slots) {
      invoke("bdav_discard", { dir: discDir(), clips: slots.map((s) => s.clip) }).catch(() => {});
    }
    runDir = null;
    runDisc = null;
    runFolder = null;
    paused = heldBeforeRun && !resumeAfterRun;
    pump();
    return;
  }

  // At the start as well, while there is time to stop it and wait; not over
  // a sentence of the run's own.
  if (!sticky) {
    if (unread.length && unopened.length) {
      note(`${t("out.unopened", { names: namesOf(unopened) })} ${t("out.unread", { names: namesOf(unread) })}`);
    } else if (unopened.length) sayNote("out.unopened", { names: namesOf(unopened) });
    else if (unread.length) sayNote("out.unread", { names: namesOf(unread) });
  }
  exporting = true;
  began = Date.now();
  phaseBegan = began;
  discSteps = [];
  imageLeft = false;
  await openRunLog(list, share);
  heldAfterRun = false;
  list.forEach((c) => (c.out = { state: "waiting", progress: 0, note: t("out.waiting") }));
  // What an earlier run could not write is not this one's failure.
  clips.forEach((c) => !list.includes(c) && (c.out = { state: "idle", progress: 0, note: "" }));
  paintButtons();
  renderOutScreen();

  let done = 0;
  // Each row's chapter points as its stream was written; see below.
  const discMarks = new Map();
  // The files this run has written so far. A row is named at its turn, and
  // a row renamed while the run goes -- the one written as `ep` renamed `z`,
  // a later one renamed `ep` -- was given the name of a file this run had
  // just written, and was written over it.
  const writtenHere = [];
  // And the marks lists beside them; see the `.keyframe` below.
  const sidesHere = [];
  // **One file, written once.** Everything below this is the same run seen
  // from the other side: the disc pass is skipped -- a disc holds
  // recordings, and joining is the one thing it cannot do -- and the
  // summary, the bar and the folder are the run's either way.
  //
  // A ✂ made since the run began, still waiting on the stage: waited for
  // here as at the start (`cutLandedNow`), and at each row's turn below. And
  // a row opened since, as at its turn (`readAtTurn`).
  let unjoined = null;
  if (joining() && list.length > 1) {
    unjoined = await joinSettled(list);
  }
  if (abort) list.forEach((c) => (c.out = { state: "skipped", progress: 0, note: t("out.skipped") }));
  else if (unjoined) sayUnjoined(list, unjoined);
  else if (joining() && list.length > 1) {
    done = (await writeJoined(list)) ? list.length : 0;
  } else
  for (const [i, clip] of list.entries()) {
    // A row opened while the one before it was written, its ✂ still waiting
    // on the stage: written whole, it said 完了, and the cut landed after.
    // And its file, where it was opened since the run began (`readAtTurn`).
    // And where its cuts end, as they are written (`cutsOverHoles`).
    let unwritable = await rowSettled(clip);
    let settled = cutsSig(clip);
    if (abort) {
      clip.out = { state: "skipped", progress: 0, note: t("out.skipped") };
      continue;
    }
    if (unwritable) {
      clip.out = { state: "error", progress: 0, note: unwritable };
      runLogLine(`${t("log.failed")}: ${clip.path}: ${clip.out.note}`);
      renderOutScreen();
      continue;
    }
    // A recording on a disc is `BDAV/STREAM/00001.m2ts`; which number it is
    // was settled above. What it is *called* goes in the index, not here.
    const out = disc ? slots[i].path : outputPath(clip);
    // Taken with the name, which is named by it (`.m4a`, `.wav`): sent as
    // the screen stands after the waits below, a container changed in them
    // wrote pictures into an audio file's name, or sound alone into a `.ts`.
    const sound = soundOnly();
    const audio = audioAsked();
    if (out === clip.path) {
      clip.out = { state: "error", progress: 0, note: t("out.sameName") };
      runLogLine(`${t("log.failed")}: ${clip.path}: ${clip.out.note}`);
      renderOutScreen();
      continue;
    }
    // Nor over another row's recording, which the engine does not know is
    // in the list: its turn would come after its file had been cut short.
    const overInput = await askedSaid(invoke("names_an_input", { output: out, inputs: runInputs() }));
    if (abort) {
      clip.out = { state: "skipped", progress: 0, note: t("out.skipped") };
      continue;
    }
    if (overInput) {
      clip.out = { state: "error", progress: 0, note: t("out.overwritesInput") };
      runLogLine(`${t("log.failed")}: ${clip.path}: ${clip.out.note}`);
      renderOutScreen();
      continue;
    }
    // Nor over a file an earlier row of this run wrote. Asked of the
    // strings and of the files, as a share's mount or the case of a Windows
    // name can make two strings one file.
    const overWritten =
      writtenHere.includes(out) ||
      (writtenHere.length > 0 && (await askedSaid(invoke("names_an_input", { output: out, inputs: writtenHere }))));
    if (abort) {
      clip.out = { state: "skipped", progress: 0, note: t("out.skipped") };
      continue;
    }
    if (overWritten) {
      clip.out = { state: "error", progress: 0, note: t("out.writtenThisRun") };
      runLogLine(`${t("log.failed")}: ${clip.path}: ${clip.out.note}`);
      renderOutScreen();
      continue;
    }
    // A clip whose cuts cover the whole recording. The engine refuses it too
    // -- nothing is kept, so there is no file to write -- but it is said
    // here, in the words the editor used when the last cut closed the last
    // range, rather than handed back as an engine's sentence at the end of a
    // run that looked like it was going to write something.
    if (!rangesOf(clip).length) {
      clip.out = { state: "error", progress: 0, note: t("out.allCut") };
      runLogLine(`${t("log.failed")}: ${clip.path}: ${clip.out.note}`);
      renderOutScreen();
      continue;
    }
    writing = clip;
    // A fresh row is in its first pass, whatever the row before it ended in.
    writingTables = false;
    writingName = nameOf(out);
    clip.out = { state: "running", progress: 0, note: "0%" };
    el("out-state").textContent = t("out.writing", { name: writingName });
    runLogLine(`[${i + 1}/${list.length}] ${clip.path}`, `  -> ${out}`);
    renderOutScreen();
    // Before the cut starts, not during: the plan and the frames are reads of
    // the same recording the cut is about to stream off the disc.
    await priceAgain(i);
    await orStopped(showReencode(clip, share));
    // Settled again where it was cut or opened while the names and the plan
    // were asked for; see the same in `writeJoined`.
    while (!abort && !unwritable && (owesTurn(clip) || cutsSig(clip) !== settled)) {
      unwritable = await rowSettled(clip);
      settled = cutsSig(clip);
      if (!abort && !unwritable && !rangesOf(clip).length) unwritable = t("out.allCut");
      if (!abort && !unwritable) {
        await priceAgain(i);
        await orStopped(showReencode(clip, share));
      }
    }
    if (abort || unwritable) {
      clip.out = abort
        ? { state: "skipped", progress: 0, note: t("out.skipped") }
        : { state: "error", progress: 0, note: unwritable };
      if (!abort) runLogLine(`  ${t("log.failed")}: ${unwritable}`);
      writing = null;
      renderOutScreen();
      continue;
    }
    // And now that the plan is in, the line above can say what is actually
    // being written rather than the best case.
    sayWhatIsWritten(clip, out, share);
    // A second run over a clip already on show would otherwise start from
    // wherever the first one left the stage.
    if (onShow && onShow.r.segs.length) stageShot(0);
    // Kept for what follows the write -- the check and the marks file -- so
    // that both are about the file as it was written, not about the edit as
    // it stands once the minutes of writing are over. See `verifyWritten`.
    const ranges = rangesOf(clip);
    const keptSecs = keepsOf(clip).reduce((n, k) => n + (k.b - k.a), 0);
    // And which of its tracks go, which the check pairs the file's by: told of
    // none, it held a second track written alone to the length of the first.
    const dropStreams = opened(clip) ? clip.edit.dropStreams || [] : [];
    const dropPids = opened(clip) ? subpictureDrops(clip) : clip.dropPids;
    const marksSent = settings.keyframes && !disc ? liveMarksOf(clip) : [];
    // And a disc's chapter points, which go into the playlist only once
    // every stream is written: worked out then from the row as it stands,
    // a cut moved in the editor in the meantime put the marks of ranges
    // this stream was never written with into its playlist.
    if (disc) discMarks.set(clip, chaptersFor(clip));
    writtenHere.push(out);
    try {
      // True where the engine had to write the file again with all of its
      // pictures re-encoded, which the plan shown above did not say: an AV1
      // cut into MP4 whose copies need a second sample description.
      const told = await invoke("export", {
        path: clip.path,
        ranges,
        output: out,
        // Only the screen's answer. A track the row asked a count of has
        // asked for that track to be written, and the engine settles it
        // track by track -- sending it here would re-encode the others too.
        ...audio,
        ...channelsAsked(clip),
        soundOnly: sound,
        // What the editor's track menu switched off for this clip. Per clip
        // and not per list: the audio settings above are one answer for the
        // whole run, but which of a recording's own streams are wanted is a
        // fact about that recording.
        dropStreams,
        // And what the chooser switched off when the disc was read, for a row
        // nobody has opened the editor on. Only then: once there is an edit,
        // the track menu's answer is the answer, and sending both would let a
        // track switched back on in the editor be switched off again here.
        dropPids,
        subtitles: settings.subtitles,
        // A standing answer rather than one of this project's: the box is
        // in 環境設定. See `prefs.dataBroadcast`.
        dataBroadcast: prefs.get("dataBroadcast") !== false,
        // And what the disc has room for. The same number for every clip of
        // the run; null where the list fits as it is, which is every run
        // that is not going onto a disc.
        videoShare: share,
        // The picture the editor set as the file's cover, if it did. Only
        // .mp4 and .mkv have a place for it; see `poster_for`.
        poster: coverAt(clip),
        // Where a player can skip to: the disc's rule, written into the
        // file's own chapter list. A disc gets them in its playlist instead.
        chapters: !disc && fileChapters(out) ? chaptersFor(clip) : [],
      });
      // The head is past everything now, so the stage catches up with it: the
      // frame left standing is the last one the encoder made, rather than
      // whichever one the last progress report happened to fall short of.
      followWrite(1);
      const { whole, left } = engineTold(told);
      if (whole) sayReplanned(clip, out);
      let extra = "";
      // A disc carries its chapter points in its own playlist, which is
      // where a player looks for them; a file beside the stream would be the
      // same list written twice, in the one place nothing reads.
      if (settings.keyframes && !disc) {
        // Numbered against the file being written, not the recording.
        // A mark on the very end of the recording rounds onto the frame
        // after the last one, which is not in the file: it is the last one.
        const lastFrame = Math.max(0, Math.round(keptSecs * clip.info.fps) - 1);
        const frames = marksSent
          .map((o) => Math.min(Math.round(o * clip.info.fps), lastFrame))
          // Two marks more than half a frame apart can still round onto one
          // frame, and marks either side of a cut can land together in the
          // output: one line a frame, as `marksOf` keeps them.
          .filter((f, k, all) => k === 0 || f !== all[k - 1]);
        // A clip with no marks gets no sidecar. The setting is on for the
        // whole list, and most lists have clips nobody put a mark in; an
        // empty `.keyframe` beside them says "there are no marks here", which
        // is exactly what no file at all already says, and it is one more
        // file to notice and delete.
        const side = out.replace(/\.[^./\\]*$/, "") + ".keyframe";
        // Not over the list a recording of this run was opened with: with no
        // prefix and no number, `録画.m2ts` is cut to `録画.ts` beside it, and
        // its `録画.keyframe` -- somebody's marks, numbered against the
        // recording -- was written over with the cut's.
        // Every recording of the run, a row taken out of the list since
        // included, as `runInputs` has them.
        const theirs = [...new Set([...(runOrder || []), ...clips])].map((c) => `${sidecarBase(c)}.keyframe`);
        // Nor over the list an earlier row of this run wrote. Cuts that
        // differ only by extension are numbered as twins (see `outNo`); this
        // is for a row renamed during the run onto a name already written.
        //
        // Nor, stopped, where that could not be found out: the answer has a
        // moment all the same, the file it goes with being written.
        if (
          frames.length &&
          (sidesHere.includes(side) ||
            (await orStopped(invoke("names_an_input", { output: side, inputs: [...theirs, ...sidesHere] }), 5000)) !== false)
        ) {
          jlog(`keyframes: ${side} is a recording's own list or one this run wrote, not written`);
        } else if (frames.length) {
          sidesHere.push(side);
          const n = await invoke("write_keyframes", { path: side, frames, fps: clip.info.fps });
          extra = t("out.doneKeyframes", { n });
        }
      }
      // Read back, where that was asked for, before the row says 完了: a file
      // that does not match what was asked for is not done.
      let detail = "";
      if (prefs.get("verify") === true && !abort) {
        const v = await verifyWritten(clip, out, [{ path: clip.path, ranges, after: null, dropStreams, dropPids }], share, null, sound);
        if (v.failed) {
          // Still indexed on a disc, as a file that failed the check is
          // still kept: the stream is written whole, and a disc pass that
          // took it back would throw a recording away over what may be a
          // false alarm, where the same finding on a file only says so.
          //
          // With what the engine said of the file, which is still there: on
          // a row that failed the check it was said nowhere.
          clip.out = { state: "error", progress: 0, note: v.note, kept: disc, detail: withLeft(v.note, left) };
          for (const line of left) sayRaw(line);
          writing = null;
          renderOutScreen();
          paintOutProgress(done / list.length);
          continue;
        }
        extra += v.note;
        detail = v.detail;
      }
      clip.out = { state: "done", progress: 1, note: t("out.done", { extra }), detail: withLeft(detail, left) };
      runLogLine(`  ${t("log.wrote")}: ${out}`);
      for (const line of left) sayRaw(line);
      done++;
    } catch (e) {
      clip.out = { state: "error", progress: 0, note: String(e) };
      runLogLine(`  ${t("log.failed")}: ${e}`);
    }
    writing = null;
    renderOutScreen();
    paintOutProgress(done / list.length);
  }

  // The streams are written; a disc is what they are written *into*, and
  // that is this pass. Only the recordings that actually landed: a slot
  // whose cut failed has no stream to be a playlist about. And a run that
  // was stopped gets no index at all -- the pass reads every stream back and
  // is minutes of work nobody asked for once they have said stop.
  if (disc) {
    const pairs = list.map((clip, i) => ({ clip, slot: slots[i] }));
    const wrote = abort ? [] : pairs.filter(({ clip }) => clip.out.state === "done" || clip.out.kept);
    // Which leaves streams no playlist will ever name: gigabytes of a
    // recording the disc does not know it has, skipped by the next run's
    // numbering and carried into any image made of the disc afterwards.
    // They are taken back, so a disc holds what it says it holds.
    const dropped = pairs.filter((p) => !wrote.includes(p)).map(({ slot }) => slot.clip);
    if (dropped.length) {
      try {
        const gone = await invoke("bdav_discard", { dir: discDir(), clips: dropped });
        // And the rows are told. A recording whose stream has been taken
        // back is not one this run wrote, whatever it said a moment ago.
        for (const p of pairs) {
          if (!wrote.includes(p) && p.clip.out.state === "done") {
            p.clip.out = { state: "skipped", progress: 0, note: t("out.discarded") };
            done--;
          }
        }
        renderOutScreen();
        if (gone) sayNote("out.bdavDiscarded", { n: gone });
      } catch (e) {
        // Worth saying and not worth stopping for: the disc is written
        // either way, and what is left behind is a file somebody can delete.
        sayNote("out.bdavLeftover", { e: String(e) });
      }
    }
    if (wrote.length) {
      // The rest of the run, as rows, before the first of it is asked for:
      // what is still to come is part of what somebody is watching, and a
      // list that grew a row at a time would keep moving under them.
      discSteps = [
        {
          key: "index",
          label: t("out.stepIndex"),
          clips: wrote.map(({ slot }) => slot.clip),
          state: "running",
          progress: 0,
          note: "0%",
        },
      ];
      if (settings.image) {
        discSteps.push({
          key: "image",
          label: t("out.stepImage", { udf: settings.image }),
          state: "waiting",
          progress: 0,
          note: t("out.waiting"),
        });
      }
      phaseBegan = Date.now();
      paintOutProgress(0, phaseBegan);
      el("out-state").textContent = t("out.bdavIndexing", { clip: wrote[0].slot.clip });
      renderOutScreen();
      try {
        // A title typed during the run is still the one written; what the
        // field would otherwise fill in is the guess the run began with.
        const discName = settings.discTitle || runGuess;
        // Measured as the image will hold it, and against what that image
        // holds: see `discHolds`.
        // Held for the image as well: the screen stays editable through the
        // run, and an access changed in it made an image of one kind after
        // the disc had been shrunk and checked against the other's room.
        // Taken where 収める was priced (`runAccess`).
        const access = runImaged ? runAccess : settings.imageAccess;
        const overwritable = !!settings.image && access === "overwritable";
        const wroteBytes = await invoke("bdav_finish", {
          dir: discDir(),
          title: discName,
          overwritable,
          entries: wrote.map(({ clip, slot }) => ({
            clip: slot.clip,
            name: programmeOf(clip),
            // Each of the three in the one shape the playlist has for it, and
            // nothing where the field was left empty: a moment as the disc
            // spells it, whatever the field was typed in, and a text or no
            // text rather than a text of no length.
            made: madeParse(madeOf(clip) || ""),
            // Not one of the four anybody types: the length the listing gave
            // the programme, carried from wherever the recording knew it.
            ran: clip.ran ?? (clip.said || {}).ran ?? null,
            description: descriptionOf(clip) || null,
            channel: channelOf(clip) || null,
            // Named the way the engine names it: the fields of a payload go
            // across as they are written, unlike a command's own arguments.
            channel_number: channelNumberOf(clip),
            marks: discMarks.get(clip) || chaptersFor(clip),
          })),
        });
        finishStep("index", "done");
        // The disc in a folder that keeps its name is now called this. The
        // guess above was read before the run, off what the folder held then
        // -- nothing, or a name since typed over -- and left standing, a
        // field emptied for the next run of the same list showed, and wrote,
        // that older name in place of the one just given. See `keptDiscDir`.
        if (keptDiscDir()) discGuess = { of: discGuessKey(list), title: discName, kept: true };
        sayNote("out.bdavDone", {
            path: `${discDir()}/BDAV`,
            n: wrote.length,
          }
        );
        // And what it came to, against the disc it was meant for. The gauge
        // said what was expected before the run started; this is what
        // happened. They part company where the pictures would not shrink as
        // far as they were asked to -- which is a thing this program can only
        // find out by trying, and which is worth knowing before a disc is
        // burned rather than after.
        // Against the image the size above was measured for, not the access
        // on screen now: the screen stays editable through the minutes of
        // indexing, and a change of it in them priced the disc one way and
        // measured it the other.
        const capacity = await discHolds(runNamed, overwritable ? "overwritable" : "");
        // A read-only image is weighed as the image, once it is written, as
        // the CLI weighs it: its files each take whole extents and the image
        // has its own file system besides, so a folder under the size can
        // make an image over it. Said by the folder only where no image came
        // of it after all (turned off in the meantime, or it failed).
        const imageWeighed = !!settings.image && !overwritable;
        let discSaid = false;
        // Of the recordings this run put on the disc: an MPEG-2 row whose
        // cut failed is not one the sentence can point at, and "turn
        // トランスコードする on" over the H.264 left was no help.
        const wroteShrinks = runShrinks && wrote.some(({ clip }) => clip.info && clip.info.video_rate > 0 && !!clip.info.can_shrink);
        const sayDisc = (bytes, files = null) => {
          if (discSaid || !(bytes > 0) || !(capacity > 0)) return;
          discSaid = true;
          // A disc that came out too large says so either way, with the
          // reason the pricing gives it, as the CLI's `said_over_the_fit`
          // does: only a run that was asked to make the pictures smaller
          // can say they would go no smaller, one priced to fit was left as
          // it was, and pictures that are not MPEG-2 cannot be transcoded at
          // all. Where nothing was asked of pictures that could have been,
          // what is worth saying is that asking is there to be done. An
          // image whose files alone fit was taken over by its own file
          // system, which 収める does not price.
          let said = "out.discSize";
          if (bytes > capacity) {
            said =
              files !== null && files <= capacity
                ? "out.imageOver"
                : !wroteShrinks
                  ? "out.discNotMpeg2"
                  : share !== null
                    ? "out.discTooBig"
                    : runFit
                      ? "out.discPriced"
                      : "out.discOver";
          }
          sayNote(said, {
              used: discGiB(bytes, 2),
              disc: discGiB(capacity),
              over: discGiB(Math.max(bytes - capacity, 0), 2),
              files: discGiB(files || 0, 2),
            }
          );
        };
        if (!imageWeighed) sayDisc(wroteBytes);
        // The image, if one was asked for. After the index and not instead
        // of it: the image is made of the folder, which has to be finished
        // before there is anything to wrap.
        // Not begun after 中止: it is minutes of writing. The folder is the
        // disc, whole, and stays whatever was to become of it.
        imageLeft = abort && !!settings.image;
        if (imageLeft) {
          const step = discStep("image");
          if (step) Object.assign(step, { state: "skipped", note: t("out.skipped") });
          // Before the word on the image, which it wrote over.
          if (imageWeighed) sayDisc(wroteBytes);
          sayNote("out.imageFailed", { e: t("out.skipped") });
          renderOutScreen();
        } else if (settings.image) {
          try {
            // Asked for after the rows were made, if the setting was turned
            // on while the index was being written: a row it never got is
            // not worth failing the image over.
            if (discStep("image")) discStep("image").state = "running";
            phaseBegan = Date.now();
            paintOutProgress(0, phaseBegan);
            el("out-state").textContent = t("out.imaging", { udf: settings.image, pct: 0 });
            renderOutScreen();
            const made = await invoke("bdav_image", {
              dir: discDir(),
              // The name the index was just written under, not the field as
              // it stands now: the screen stays editable through the run,
              // and a title typed while the index was being written labelled
              // the image one thing and the disc inside it another.
              title: discName,
              revision: settings.image,
              access,
              // What the list was read from, which the image must not be
              // written over. Every row, not only the ones in this run: a
              // row left out of it can still be the image. See `bdav_image`.
              reading: clips.map((c) => c.path),
            });
            const path = made.path;
            finishStep("image", "done");
            sayNote("out.imageDone", { path });
            if (imageWeighed && access !== "overwritable") sayDisc(Number(made.bytes), wroteBytes);
            // And the folder, if that was asked for. After the image and
            // never instead of it -- the image is made of the folder, so a
            // folder taken away before there is an image is the disc lost --
            // and a removal that fails is a note rather than a failed step:
            // the image it was to make room for is written and whole.
            if (settings.imageOnly) {
              try {
                sayNote("out.folderGone", { path: await invoke("bdav_drop", { dir: discDir() }) });
                // The folder holds no disc now, and the next run's is a new
                // one: named by its series, not by the name just set above.
                if (keptDiscDir()) rereadDiscName(list);
              } catch (e) {
                sayNote("out.folderStays", { e: String(e) });
              }
            }
          } catch (e) {
            finishStep("image", "error");
            sayNote("out.imageFailed", { e: String(e) });
          }
        }
        if (imageWeighed) sayDisc(wroteBytes);
      } catch (e) {
        finishStep("index", "error");
        sayNote("out.bdavFailed", { e: String(e) });
        // And the rows whose recordings it took off the disc: the one that
        // could not be indexed and every one after it (`bdav::write`) -- all
        // of them where the first failed. Left as they were, they said they
        // were written and the summary counted them. Which ones, the folder
        // says (`bdav_indexed`); a folder that cannot be asked leaves the
        // rows as they are.
        const held = await invoke("bdav_indexed", {
          dir: discDir(),
          clips: wrote.map(({ slot }) => slot.clip),
        }).catch(() => null);
        if (Array.isArray(held)) {
          for (const { clip, slot } of wrote) {
            if (held.includes(slot.clip)) continue;
            if (clip.out.state === "done") done--;
            clip.out = { state: "error", progress: 0, note: t("out.notIndexed") };
          }
          renderOutScreen();
        }
        // A recording that could not be indexed still leaves the table
        // written, under the name given (`bdav::write`); a failure before it
        // leaves the old one. Which, only the folder knows.
        if (keptDiscDir()) rereadDiscName(list);
      }
    }
  }

  exporting = false;
  runDir = null;
  runDisc = null;
  runFolder = null;
  // The answer about the folder is left standing rather than thrown away.
  // The folder this run made is now a folder that is there, so asking again
  // here would answer with the branch the *next* run would be given -- and
  // the path on screen would turn into `night-2` the moment a run that
  // wrote into `night` finished, which reads as the output having gone
  // somewhere other than where it was being watched. So the screen goes on
  // naming the folder this run wrote. The next run puts the question again
  // itself, with `force`, and says out loud where the name moved to; and a
  // hand on the name or on the folder above asks again as it is typed. See
  // `askFreeFolder`.
  writing = null;
  paintExportButton();
  const failed = list.filter((c) => c.out.state === "error").length;
  el("out-state").textContent = t("out.summary", {
    done,
    all: list.length,
    failed: failed ? t("out.summaryFailed", { n: failed }) : "",
    // Only where the stop left something unwritten: a join finishes the
    // file it has started, and "stopped" over a list that is all written
    // said the opposite of what happened.
    aborted: abort && (imageLeft || list.some((c) => c.out.state !== "done")) ? t("out.summaryAborted") : "",
    unread:
      (unopened.length ? t("out.summaryUnopened", { n: unopened.length, names: namesOf(unopened) }) : "") +
      (unread.length ? t("out.summaryUnread", { n: unread.length, names: namesOf(unread) }) : ""),
    elapsed: clock((Date.now() - began) / 1000),
  });
  runLogLine(el("out-state").textContent);
  closeRunLog();
  // The batch tool runs a list per job and says so once, at the end of the
  // queue. See `runBatch`.
  if (!batchRunning) tellDone(t("notify.outTitle"), el("out-state").textContent);
  paintOutProgress(1);
  // Back to what they were before the run: a list somebody had stopped
  // reading stays stopped, unless they asked for it during the run.
  paused = heldBeforeRun && !resumeAfterRun;
  resumeAfterRun = false;
  pump();
  // Whatever is on the stage now is the last frame the run made: hold it.
  heldAfterRun = !!onShow;
  renderOutScreen();
}

// --- プロジェクト ---------------------------------------------------------
//
// An evening's work is a list of recordings, what has been cut out of each of
// them, and where the results are to go. None of that is on disc: close the
// program and it is gone. That is no loss for one clip in one sitting, and a
// real one for twenty over a weekend -- so it can be written down and picked
// up again.
//
// **Only what could not be worked out again is written.** A recording's
// length, shape and frame rate come back with its seek index; the index and
// the commercial detections are already cached beside the recording by the
// backend. So the file holds paths, cuts, marks and the output settings, and
// opening it re-reads the list exactly as adding the same files would --
// which also means a project opened on another machine, or after the caches
// have been cleared, is a project that still opens. It simply reads again.
//
// It does not hold the pictures, the plan or anything else the screens work
// out for themselves, and it never will: a project that carried a copy of
// what is on disc would be a project that could disagree with it.

const PROJECT_EXT = "scproj";

/// Whether a name would be opened as a protocol rather than as a file.
///
/// The engine hands a name it does not recognise straight to libavformat,
/// which opens a good deal more than files -- that is deliberate, and on the
/// command line it is the point. The window is another matter: its names come
/// from the picker, from a drop and from the command line, and a project file
/// is the one that can have been written by somebody else. A row naming
/// `http://…` would be fetched the moment the project was opened, because the
/// index lanes start on their own as soon as the list is up.
///
/// A drive letter is not a protocol, and neither is the one share spelling
/// the window resolves to a mount point itself.
function namesAProtocol(path) {
  return (
    /^[A-Za-z][A-Za-z0-9+.-]*:/.test(path) &&
    !/^[A-Za-z]:[\\/]/.test(path) &&
    !/^smb:/i.test(path)
  );
}

/// The host a path names a network share on, in lower case, or null.
///
/// `\\host\share\…`, `//host/share/…` and `smb://host/share/…`. A drive
/// letter is not a host, even one mapped to a share: Windows already holds
/// the credentials that mapping it took.
function shareHost(path) {
  if (typeof path !== "string") return null;
  const m = /^(?:[\\/]{2}|smb:\/\/)([^\\/]+)/i.exec(path);
  return m ? m[1].toLowerCase() : null;
}

/// Remember the shares of recordings somebody added themselves.
function trustShares(paths) {
  const known = new Set(prefs.get("trustedShares"));
  const before = known.size;
  for (const p of paths) {
    const host = shareHost(p);
    if (host) known.add(host);
  }
  if (known.size !== before) prefs.set("trustedShares", [...known]);
}

/// The hosts a project names shares on that nobody here has added from or
/// allowed, in lower case. See `sharesAsked`.
function unknownShares(doc) {
  const known = new Set(prefs.get("trustedShares"));
  const named = [];
  for (const c of doc && Array.isArray(doc.clips) ? doc.clips : []) {
    // And the still a crossing lays over the join, which the run and the
    // seam window both read.
    if (c) named.push(c.path, c.home, c.after && c.after.image);
  }
  if (doc && doc.settings && typeof doc.settings === "object") named.push(doc.settings.dir);
  return [...new Set(named.map(shareHost).filter((h) => h && !known.has(h)))];
}

/// Remember the shares the list on screen names, as it goes into the queue.
///
/// The run does not ask about a host (`runBatch`), and a job naming one not
/// allowed here fails. Every host in this window's list is this person's: a
/// recording added from it (`trustShares`), a project opened over the
/// question (`sharesAsked`), or a folder or a still picked here -- and an
/// output folder on a share, which nothing else remembers, failed the job
/// that the tool used to ask about and then write.
function trustListShares() {
  const hosts = unknownShares(captureProject(true, true));
  if (hosts.length) prefs.set("trustedShares", [...new Set(prefs.get("trustedShares")), ...hosts]);
}

/// Whether a project that names shares nobody here has added from may open.
///
/// Opening one reads every row at once, and on Windows reading a file on a
/// share is the machine signing in to it: a project somebody sent, naming
/// `\\their-host\…`, handed their host the user's sign-in the moment it
/// was opened. So a host is asked about once, and remembered when allowed.
async function sharesAsked(doc) {
  const known = new Set(prefs.get("trustedShares"));
  const hosts = unknownShares(doc);
  if (!hosts.length) return true;
  const go = await dialog.ask(t("project.sharesBody", { hosts: hosts.join(t("sep")) }), {
    title: t("project.sharesTitle"),
    kind: "warning",
  });
  if (go) prefs.set("trustedShares", [...known, ...hosts]);
  return go;
}

/// The format's own number, which is not the program's. It goes up when a
/// file written by an older version would be read *wrongly* rather than
/// merely incompletely -- a field added is not a new format, since a reader
/// that has never heard of it leaves it alone.
const PROJECT_VERSION = 1;

/// The file this list is currently in, or "" for work that has never been
/// saved. What 保存 writes over without asking.
let projectPath = "";

/// The copy of this list that the queue was given, for a list that had no
/// file of its own to give it -- see `projectForQueue`. Not the project this
/// window is about, and never shown as one: it is a file in the queue's own
/// folder that the queue will delete with the job. Held so that registering
/// the same list twice writes the one copy rather than a second.
///
/// Goes with the list it is a copy of: another project opened, or a new one
/// started, and this one is nobody's copy.
let tempProject = "";

/// The stamp the job this list put in the queue under `tempProject` was added
/// with: the copy is known by its job, not by its name or what it holds. See
/// `projectForQueue` and `newBorn`.
let tempBorn = "";

/// A stamp for a job about to be added to the queue, unlike any other job's:
/// see `BatchJob::born` in lib.rs.
const newBorn = () => `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;

/// The queued job this window was opened on, or "" for a window that is
/// nobody's job. Settled once at startup; see `queued_job`.
///
/// What it changes is one button: a window opened out of the queue is there
/// to put something back into it, so バッチに登録 reads バッチを上書き and
/// writes this file rather than making the queue a copy of its own.
let queuedJob = "";

/// The stamp that job had in the queue as this window opened on it, null
/// where the queue could not be read then, or `false` where the job was no
/// longer in it. See `holdingQueuedJob`.
let queuedBorn = null;

/// Whether the output settings are this list's answer, or merely what the
/// program happens to be holding.
///
/// A list saved from the 入力 screen has been given no output. What
/// `settings` holds at that moment is the program's own defaults, 環境設定's
/// standing answer for what a cut is called, and whatever the last session
/// was carrying -- none of which anybody has said about *this* work. Written
/// down they would stop being standing answers and become the project's own,
/// and the file would go on answering with them long after 環境設定 had been
/// told otherwise.
///
/// So they go in only once somebody has settled them, which is the moment a
/// control on the output settings screen is used. Until then the file says
/// nothing about the output at all, and opening it asks the standing answer
/// again -- the same three things 新規作成 puts back.
///
/// Being drawn is not settling. The output settings screen fills in a folder
/// name and a disc title by itself, from the recordings; those are what it
/// *would* write, worked out again as readily next time, and nobody has
/// chosen them by walking past them.
let outputSettled = false;

/// What the open project's file said that this version does not read: the
/// top level of it, and its output settings. Written back out under what
/// this version writes, so that a file from a later version that added a
/// field comes through being opened and saved here with that field still in
/// it. The number in `smartcut` stays put for exactly that reason: a field
/// added is not a new format *because* a reader that has never heard of it
/// leaves it alone. Rows carry their own; see `rowAsSaved`.
///
/// Whole rather than sifted for the keys this version does not know: every
/// key `captureProject` writes it writes every time, `undefined` included,
/// so a known one is always written over and only the unknown ones show
/// through. Null for a list that did not come from a file.
let projectAsSaved = null;
let settingsAsSaved = null;

/// What a saved row said that this version does not read, for
/// `captureProject` to write back out: the row less its edit, and of the
/// edit only the keys nothing here knows. The edit is sifted where the row is
/// not because the editor hands back an edit of its own making, with
/// `partCuts` and `fresh` gone once it has been opened, and the saved ones
/// shown through would bring a division's cuts back on a row that has since
/// been edited past it.
function rowAsSaved(saved) {
  const { edit, ...row } = saved;
  // Built by `fromEntries` rather than assigned key by key: a key called
  // `__proto__` assigned set the object's prototype instead of being kept.
  const unknown =
    edit && typeof edit === "object" ? Object.entries(edit).filter(([key]) => !EDIT_KEYS.has(key)) : [];
  // And of the crossing after the row, the same: `crossingFrom` keeps only
  // the fields this version has controls for, so a field a later version
  // added to a transition was otherwise dropped by the row's own `after`
  // written over the saved one.
  const after = saved.after;
  const beyond =
    after && typeof after === "object" && !Array.isArray(after)
      ? Object.entries(after).filter(([key]) => !Object.prototype.hasOwnProperty.call(NO_CROSSING, key))
      : [];
  return {
    row,
    edit: unknown.length ? Object.fromEntries(unknown) : null,
    after: beyond.length ? Object.fromEntries(beyond) : null,
  };
}

/// Every key an edit is written with, by the editor (`captureEdit` in
/// main.js) or by a division here. One added there belongs here too, or an
/// older file's value of it would be written back over the editor's answer.
const EDIT_KEYS = new Set([
  "id", "path", "cuts", "keyframes", "activeKey", "cmBlocks", "cmNote", "cmFinding",
  "detectedWith", "flatRuns", "markFileKind", "chaptersDue", "touched", "dropStreams",
  "poster", "playhead", "selA", "selB", "selGone", "fresh", "partCuts", "unplayed",
  "playsDue", "selOutline", "filesDue",
]);

/// Somebody has just answered for this project's output.
function settleOutput() {
  outputSettled = true;
}

/// Everything worth keeping, in the shape it goes on disc.
///
/// `settled` is whether the output settings are part of it, which for a
/// project somebody is saving is `outputSettled`. A queue copy passes `true`
/// whatever this window has been shown: the job is to be written the way the
/// window would write it now, and one that worked its output out again in
/// another process, hours later and from that process's preferences, would
/// not be the run that was asked for.
///
/// `forRun` says which of those two this is, for the one setting that is not
/// an answer until somebody makes it one. The folder of its own is filled in
/// from the project's name -- see `filledIn` -- and a name still holding
/// that fill is written down as "nobody has said", so that the file opened
/// tomorrow under another name is written into a folder of *that* name
/// rather than going on naming the project it was copied from. The queue
/// copy writes the name itself: its job is to run the way this window would
/// run it now, and the copy is a file in the queue's own folder whose name
/// nothing should be called after.
function captureProject(settled = outputSettled, forRun = false) {
  const kept = { ...settings };
  if (!forRun && kept.subfolder === filledIn) kept.subfolder = null;
  // Written down as a position rather than as the row id it is held as: an
  // id is this session's counting and means nothing in the next one. Null
  // where nobody has chosen, which is the first row either way.
  const at = clips.findIndex((c) => c.id === settings.master);
  kept.master = at < 0 ? null : at;
  // Under what this version writes, never over it: see `projectAsSaved`.
  return {
    ...projectAsSaved,
    smartcut: PROJECT_VERSION,
    saved: stampISO(),
    // Left out altogether rather than written empty: a reader has to be able
    // to tell "nobody has said" from "somebody said none of it".
    settings: settled ? { ...settingsAsSaved, ...kept } : undefined,
    clips: clips.map((c) => ({
      ...(c.asSaved && c.asSaved.row),
      path: c.path,
      // What somebody renamed the row to. The one name in the list that
      // nothing can work out again from the recording.
      renamed: c.renamed || undefined,
      // What a disc's index said about it. Written down because reopening the
      // project must not have to read the disc again -- it may not be in the
      // drive -- and because a row that came back called `00001.m2ts` would
      // not be the row that was saved.
      name: c.stem ? c.name : undefined,
      stem: c.stem || undefined,
      home: c.home || undefined,
      // Written for the same reason as the name: reopening the project must
      // not need the disc back in the drive to know where the chapters were.
      chapters: c.chapters.length ? c.chapters : undefined,
      // And what its playlist plays, while the rest is still to be cut.
      plays: c.plays.length ? c.plays : undefined,
      playsOwed: c.playsOwed || undefined,
      // And for the same reason again: the tracks switched off when the disc
      // was read are an answer given to a question the disc asked, and
      // asking it again would mean reading the disc again.
      dropPids: c.dropPids.length ? c.dropPids : undefined,
      // What a disc this program writes will say about the recording: what
      // the disc it came off said about it, and the name somebody typed over
      // the one it arrived with.
      // `??` and not `||`: an emptied field is an answer -- write nothing
      // there -- and a project that read it back as "nobody has said" would
      // fill it in again from the recording.
      made: c.made ?? undefined,
      description: c.description ?? undefined,
      channel: c.channel ?? undefined,
      channelNumber: c.channelNumber ?? undefined,
      // And how long the listing said it ran, for the same reason.
      ran: c.ran ?? undefined,
      // The length the row's last cut ran to the end of (`cutEndOf`): a
      // recording still being written, opened again grown, keeps that cut
      // running to the end (`lastCutOn`). Written every time, so a value an
      // older file brought back is not shown through on a row cut otherwise.
      cutEnd: savedCutEnd(c),
      programme: c.programme || undefined,
      // What the editor handed back the last time this row was in it: the
      // cuts, the marks, and where the playhead was left. Null for a row
      // nobody has opened yet, which is not the same as a row cut to nothing.
      // Not the head an unwalked IN and OUT were measured from
      // (`selOutline`): it is about this session's outline, and a project
      // opened again reads its selection afresh (`loadProject`).
      edit: c.edit && { ...(c.asSaved && c.asSaved.edit), ...c.edit, selOutline: undefined },
      // ...and whether any of it was somebody's doing rather than a
      // detection's. Left out on a row nobody has been through, which is what
      // a file written before this existed looks like. See `edited`.
      edited: c.edited || undefined,
      // How this row's sound is written, where the row has said. Left out
      // where it follows the output settings, which is every row of every
      // list nobody has answered for.
      audioChannels: c.audioChannels || undefined,
      // What happens where this row gives way to the next, when the list is
      // being written as one file. Left out where nobody has said, which is
      // every row of every list that is not being joined.
      after: crossingSet(c.after) ? { ...(c.asSaved && c.asSaved.after), ...c.after } : undefined,
      // Blocks a detection found that the timeline has not been shown yet.
      // The blocks are not written -- they are beside the recording -- but
      // whether they are still owed to the editor is this list's own
      // knowledge, and the cache cannot answer it.
      cmPending: c.cmPending,
    })),
  };
}

/// Where a list that has no name yet belongs: beside the output if one has
/// been chosen, and otherwise beside the recordings, because that is where
/// the work is. With its separator, so a name can be put straight after it.
function projectHome() {
  const first = clips[0];
  const beside = first && first.home
    ? `${first.home.replace(/[/\\]*$/, "")}/`
    : dirOf(first ? first.path : "");
  return settings.dir ? settings.dir.replace(/[/\\]*$/, "/") : beside;
}

/// Where the picker opens for such a list.
function defaultProjectPath() {
  return `${projectHome()}${t("project.untitled")}.${PROJECT_EXT}`;
}

/// And what it is called where nobody is asked -- see `enlistExport`.
///
/// The disc's name where a disc is being built, and otherwise the first
/// recording's, which is what the row at the top of the list says. A queue of
/// rows called 無題, 無題-2, 無題-3 would be a queue nobody could read, and
/// the name of the first recording is the one thing about a list that is
/// already on screen when the button is pressed.
function autoProjectStem() {
  const list = ready().length ? ready() : clips;
  const name = bdavMode() ? discTitleFor(list) : list[0] ? outStem(list[0]) : "";
  return filenameSafe(name) || t("project.untitled");
}

/// What the project would be if it were written this instant, as one string.
///
/// The saved timestamp is left out -- it changes every time and says nothing
/// about the work -- and so is `cmPending`, which is written to the file but
/// is not something that can be *lost*: a detection is cached beside the
/// recording, and opening the project again works the flag out from it.
function shapeOf() {
  return JSON.stringify(shapeBody(), shapeKeys);
}

/// Each object's keys in one order, whatever order it was built in. The same
/// edit arrives with its keys in the order the editor builds it, in the
/// order the event's way through the backend leaves them, or in the order
/// the file had them -- and compared as a string, a row of a project opened
/// and left with OK unchanged read as changed. Arrays keep their order.
/// Nothing is left out here; what the edit leaves out is `leanEdit`'s.
const shapeKeys = (_, v) => {
  if (!v || typeof v !== "object" || Array.isArray(v)) return v;
  // No prototype, so that a key a file names `__proto__` is a key.
  const o = Object.create(null);
  for (const k of Object.keys(v).sort()) o[k] = v[k];
  return o;
};

/// An edit less the keys in it that say nothing -- null, false, "", [], or
/// an object of nothing but those -- which read as keys that are not there.
/// Every key added to the edit since a project was written arrives from the
/// editor with such a value (`poster: null`, `detectedWith: {cm: null, ...}`,
/// `flatRuns: []` ...) and is absent from the file, so a row of a project
/// from an older version, opened and left with OK, read as changed. A key
/// that comes to say something, or stops saying it, is still a change.
/// Inside an array nothing is left out: a place there is a place.
///
/// Of the edit only. Beside it, nothing and empty are two answers: a
/// description, channel or date emptied on 出力設定 is "write nothing
/// there" where null is "what the recording says" (see `captureProject`),
/// and read as the same, emptying one put no `*` up and closing the window
/// lost it without asking.
function leanEdit(v) {
  if (Array.isArray(v)) return v.map(leanEdit);
  if (!v || typeof v !== "object") return v;
  const o = Object.create(null);
  for (const k of Object.keys(v)) if (!saysNothing(v[k])) o[k] = leanEdit(v[k]);
  return o;
}
const saysNothing = (v) =>
  v === undefined || v === null || v === false || v === "" ||
  (Array.isArray(v) ? !v.length : typeof v === "object" && Object.values(v).every(saysNothing));

function shapeBody() {
  return ({
    // The same question the file answers: an output nobody has settled is
    // not written, so it is not something the file can be behind on either.
    // Without this, walking onto the output settings screen -- which fills
    // the folder name in by itself -- would put a `*` in the title over a
    // change no save would record and no save could clear.
    settings: outputSettled ? settings : null,
    clips: clips.map((c) => ({
      path: c.path,
      renamed: c.renamed,
      dropPids: c.dropPids,
      programme: c.programme,
      // What the output screen lets somebody type about the programme. Saved
      // with the rest, and left out of this, so a change to one of them
      // closed without asking and was lost.
      made: c.made,
      description: c.description,
      channel: c.channel,
      channelNumber: c.channelNumber,
      // Less what a visit leaves behind without doing anything: `touched`
      // is per visit (true when something was changed, false on a later
      // visit that only looked), and where the playhead and the selection
      // were is not work -- `editSignature` in the editor says the same.
      // Compared whole, opening a saved row and pressing OK put a `*` up,
      // asked on close, and wrote a recovery copy of a project unchanged.
      // With what a later version wrote in it put back as `captureProject`
      // puts it back: the editor's edit has none of it, and a row from such
      // a file opened and left with OK read as changed.
      edit: c.edit && leanEdit({
        ...(c.asSaved && c.asSaved.edit),
        ...c.edit,
        touched: undefined, playhead: undefined, selA: undefined, selB: undefined, selGone: undefined,
        selOutline: undefined,
        // And the two the editor always sends, empty and false on every
        // recording that is not a disc title: a file written before they
        // were kept has neither, and a row from it opened and left with OK
        // read as changed. Compared where they say something.
        unplayed: c.edit.unplayed && c.edit.unplayed.length ? c.edit.unplayed : undefined,
        playsDue: c.edit.playsDue || undefined,
      }),
      edited: c.edited,
      audioChannels: c.audioChannels,
      after: c.after,
    })),
  });
}

/// The shape the file on disc has. Set when one is written or read, and
/// compared against rather than raised as a flag: a flag has to be lowered
/// again by everything that puts the work back where it was -- cancelling
/// out of the editor, a clip added and removed -- and the one place that
/// forgets leaves a program insisting there is something to lose when there
/// is not.
let savedShape = shapeOf();

/// Whether there is work here that is not on disc.
///
/// An empty list with no project open is nothing to lose, whatever it held
/// a moment ago: there is no work in an empty list, and there is no file it
/// belongs to. Without that, emptying a list left a `*` in the title that
/// nothing could clear -- there was nothing to save, so saving could not
/// clear it.
///
/// Except where what it held can still be put back. 全削除 says Ctrl+Z will
/// return the rows, and an empty list that asked nothing before 開く or
/// closing the window let that sentence be true for one keypress: the
/// history went with the list, and an unsaved evening's cuts with it. The
/// `*` clears the way it came -- Ctrl+Z, or a new project.
const dirty = () =>
  !clips.length && !projectPath ? removed.length > 0 : shapeOf() !== savedShape;

/// The last title and the last answer sent down, so that neither is sent
/// twice: this runs after every repaint, and most repaints change neither.
let shownTitle = null;
let shownDirty = null;

/// The list window's title bar. The only place the open project is readable
/// without opening a menu, and the reason the title bar is worth writing to
/// at all -- two SmartCut windows on a taskbar are otherwise the same word
/// twice. A `*` in front is work that is not on disc.
///
/// An empty list that has never been saved is not called 無題: there is
/// nothing there to be a draft of, and the program's own name is the honest
/// thing to have in the corner.
function retitleMain() {
  if (!invoke) return;
  const unsaved = dirty();
  // The batch tool is named for what it is, whatever project it happens to
  // have open: the list it is holding is one job of a queue, not the work.
  // Nor is there unsaved work in it to stop it closing -- a job it did not
  // finish is a job still in the queue.
  if (isTool()) {
    if (shownTitle !== t("batch.windowTitle")) {
      shownTitle = t("batch.windowTitle");
      invoke("retitle_main", { title: shownTitle });
    }
    return;
  }
  const title =
    !projectPath && !clips.length && !unsaved
      ? "SmartCut"
      : t("project.windowTitle", {
          mark: unsaved ? "*" : "",
          name: projectPath ? nameOf(projectPath) : t("project.untitled"),
        });
  if (title !== shownTitle) {
    shownTitle = title;
    invoke("retitle_main", { title });
  }
  // The window must not close on work that is not on disc, and stopping it
  // is the one thing this side cannot do for itself.
  // Nor on a list on its way into the queue: closed in that second or two, the
  // window went without a word and the job was never added.
  const held = unsaved || enlisting !== 0;
  if (held !== shownDirty) {
    shownDirty = held;
    invoke("set_dirty", { dirty: held });
  }
  keepSafe(unsaved);
}

// --- 自動保存 -----------------------------------------------------------------
//
// Work that is not on disc is written somewhere it can be found again, a few
// seconds after it changes: the same project a save would write, into the
// program's own folder rather than over the project's file. A window that
// crashes, or a machine that loses its power, leaves it there, and the next
// start offers it back. Saving, or closing the window normally, takes it
// away. See `recovery.rs`.

/// How long after a change the copy is written. Long enough that a drag
/// across the timeline is one write rather than fifty.
const KEEP_SAFE_AFTER = 3000;
let keepSafeTimer = null;
/// The shape last written, so that a repaint that changed nothing writes
/// nothing; "" for none written, or taken away since.
let keptShape = "";
/// Every write and removal of the copy, one after another: two commands sent
/// at once are not answered in order, and a write still on its way when the
/// list was saved landed after the removal, leaving a copy of saved work for
/// the next start to offer back.
let keptQueue = Promise.resolve();
function keptInOrder(job) {
  keptQueue = keptQueue.then(job, job);
  return keptQueue;
}

/// The queued job this window holds, written down with the copy: a window
/// opened on a job that crashed came back holding the job's file as a plain
/// project, and its 保存 and バッチに登録 wrote over that file by path -- the
/// list of whichever window had since been registered under the name.
/// Nothing for a window that holds no job.
const heldJob = () => (queuedJob ? { queued: queuedJob, born: queuedBorn } : {});

/// Whether `path` is in the folder the queue keeps its own copies in
/// (`queue_dir` in lib.rs: `queued` in the program's settings folder).
/// False where that cannot be told.
async function queuedCopy(path) {
  try {
    const conf = T.path && (await T.path.appConfigDir());
    if (typeof conf !== "string" || !conf) return false;
    const norm = (p) => p.replace(/\\/g, "/").replace(/\/+$/, "");
    const here = norm(dirOf(path));
    const there = `${norm(conf)}/queued`;
    // A Windows path is the same path in either case.
    return /^[A-Za-z]:/.test(there) ? here.toLowerCase() === there.toLowerCase() : here === there;
  } catch {
    return false;
  }
}

/// The stamp the job on `path` has in the queue this instant: `false` for no
/// such job (let go of at the first press), "" for a job with no stamp, null
/// where the queue cannot be read (the first stamp read later is taken). The
/// same answers the window opened on a job settles at startup.
async function bornInQueue(path) {
  try {
    const queue = await invoke("batch_read");
    const jobs = queue && Array.isArray(queue.jobs) ? queue.jobs : [];
    const job = jobs.find((j) => j && j.path === path);
    return job ? (typeof job.born === "string" ? job.born : "") : false;
  } catch {
    return null;
  }
}

function keepSafe(unsaved) {
  // The batch tool's jobs are files already, and a queue it did not finish
  // is a queue still on disc.
  if (!invoke || isTool()) return;
  if (!unsaved) {
    clearTimeout(keepSafeTimer);
    keepSafeTimer = null;
    if (keptShape) {
      keptShape = "";
      keptInOrder(() => invoke("recovery_drop")).catch(() => {});
    }
    return;
  }
  // Not put off again by the next change: a list being worked on steadily
  // would otherwise never be written at all.
  if (keepSafeTimer) return;
  keepSafeTimer = setTimeout(() => {
    keepSafeTimer = null;
    // Nor over the last copy with an empty list: 全削除 leaves the `*` up
    // because Ctrl+Z can still put the rows back, and a copy written now
    // would be the one thing a crash left of them -- a list of nothing,
    // which `offerRecovery` throws away without asking.
    if (!dirty() || !clips.length) return;
    const shape = shapeOf();
    if (shape === keptShape) return;
    keptShape = shape;
    const body = JSON.stringify({ recovered: 1, project: projectPath, ...heldJob(), doc: captureProject() });
    keptInOrder(() => invoke("recovery_put", { body })).catch((e) => {
      // Not "": an earlier write may still be on disc, and "" is what tells
      // a save there is nothing to take away -- a crash after that save
      // offered the older work back. Never equal to a shape, so the next
      // change writes again.
      keptShape = "?";
      jlog(`autosave: ${e}`);
    });
  }, KEEP_SAFE_AFTER);
}

/// Offer back what a window that is gone left unsaved. At startup, in a
/// window that opened on nothing: one that was handed files or a project has
/// its work already.
///
/// The newest is offered. Any others stay where they are, held by nobody
/// once this window closes, and are offered at the next start.
async function offerRecovery() {
  if (!invoke || isTool()) return;
  let found;
  try {
    found = await invoke("recovery_orphans");
  } catch (e) {
    jlog(`recovery: ${e}`);
    return;
  }
  let newest = null;
  let kept = null;
  for (const o of Array.isArray(found) ? found : []) {
    try {
      kept = JSON.parse(o.body);
    } catch {
      kept = null;
    }
    const d = kept && kept.doc;
    // Left where it is: work a later version put down, which this one
    // cannot open (`loadProject` refuses it) and must not throw away either.
    if (d && typeof d.smartcut === "number" && d.smartcut > PROJECT_VERSION) continue;
    newest = o;
    break;
  }
  if (!newest) return;
  const doc = kept && kept.doc;
  const n = doc && Array.isArray(doc.clips) ? doc.clips.length : 0;
  if (!n) {
    invoke("recovery_forget", { id: newest.id }).catch(() => {});
    return;
  }
  const project = typeof kept.project === "string" ? kept.project : "";
  const when = new Date(newest.saved).toLocaleString();
  const yes = await dialog.ask(
    t("recover.body", { when, n, name: project ? nameOf(project) : t("project.untitled") }),
    { title: t("recover.title"), kind: "warning" },
  );
  if (yes && !(await loadProject(project || "", doc))) {
    // Asked for and not put back -- a share it names that was not let in,
    // a file it could not read: kept for the next start rather than thrown
    // away on an answer that was "yes". `loadProject` has said why.
    return;
  }
  if (yes) {
    // The file on disc, if there is one, is not what is on screen: the `*`
    // stays up until the work is saved over it.
    projectPath = project;
    savedShape = "";
    // And the job it was holding, known by the stamp it had: the first
    // press asks the queue whether it is still that job (`holdingQueuedJob`).
    // A stamp that was not known (`null`) is not taken from the queue now:
    // the crash may be days back, and the first stamp read would be that of
    // whichever job has since been registered under the name. Let go of at
    // the first press, as a job that had left is.
    if (typeof kept.queued === "string" && kept.queued) {
      queuedJob = kept.queued;
      queuedBorn = typeof kept.born === "string" ? kept.born : false;
      paintEnlistButton();
    } else if (project && (await queuedCopy(project))) {
      // A copy written before it said which job it held (0.8.49), naming
      // one of the queue's own files: held the same way, under no stamp, so
      // that 保存 and バッチに登録 ask the queue before writing that file
      // rather than writing it by path over whatever job now has the name.
      queuedJob = project;
      queuedBorn = false;
      paintEnlistButton();
    }
    retitleMain();
    sayNote("recover.done", { n });
    // This window's own copy before the old one goes, rather than at the
    // first change: until then the work restored would be in memory only,
    // and a crash in those seconds would lose what the offer just saved.
    // If it cannot be written, the old copy stays, held by nobody once this
    // window closes, and is offered again.
    try {
      keptShape = shapeOf();
      const body = JSON.stringify({ recovered: 1, project: projectPath, ...heldJob(), doc: captureProject() });
      await keptInOrder(() => invoke("recovery_put", { body }));
    } catch (e) {
      keptShape = "";
      jlog(`recovery: ${e}`);
      return;
    }
  }
  invoke("recovery_forget", { id: newest.id }).catch(() => {});
}

/// Say that something that goes into a project may have changed.
///
/// Called from the two places everything funnels through -- the repaint of
/// the whole list, and the editor reporting a cut -- rather than from each
/// of the dozen things that can change it. Working the answer out is a
/// `JSON.stringify` of a few hundred bytes; remembering to raise a flag in
/// twelve places is a bug waiting for the thirteenth.
function touch() {
  retitleMain();
}

/// The row the editor is on, while what it last sent was cut by hand before
/// the walk of a transport stream landed (`owesWalk` in main.js): those cuts
/// are on the clock the outline reads, and where the walk finds recordings
/// joined end to end (one channel's two reservations put together with
/// `cat`) the output took other pictures than the ones cut. The editor's OK
/// waits for that walk; a run started, or a project or job written, from
/// here meanwhile is refused with a word until the walk has landed and the
/// editor has said so.
///
/// Any row, not only the one the list is on: a row double-clicked while the
/// editor waits on the walk of the row before it has the list on the new
/// row, and the window -- and the outline-clock cuts -- still on the old one
/// (`switchAsked` in main.js). Cleared for every row when the window goes.
function walkOwedRow(among = clips) {
  return among.find((c) => c.walkOwed) || null;
}

/// The rows 削除を元に戻す can still put back (not a division's parts,
/// which its own undo takes out rather than puts back).
function removedRows() {
  return removed.flatMap((r) => (Array.isArray(r.rows) ? r.rows.map((e) => e.clip) : []));
}

/// The row of `id` among `removedRows`, or null.
function removedRow(id) {
  return removedRows().find((c) => c.id === id) || null;
}

/// `walkOwedRow`, given the editor a moment to say its walk has landed: the
/// row turns ready as the walk lands, and the editor's report that it no
/// longer owes it follows within half a second (`tellHold` in main.js). A
/// press in between waits for it rather than being refused.
async function walkOwedNow(among = clips) {
  for (let i = 0; i < 40 && walkOwedRow(among); i++) await new Promise((r) => setTimeout(r, 50));
  return walkOwedRow(among);
}

/// Until that ✂ has landed -- or the window has gone, or `stop` says so.
/// A run waits as OK in the editor waits for it, until it lands or 中止 is
/// pressed: the 10 s `cutLanded` in main.js gives is only how long a row
/// switch or the cross waits, and the ✂ itself still lands after it on the
/// row it was made on. Bounded at 11 s, a stage slower than that (14 s) had
/// the run write the row without the cut, which then landed in the editor
/// and the list. A save, which has no 中止, keeps the bound: a cut landing
/// after it puts the `*` back up over the list (`took.shape`).
///
/// And not on a window that is no longer up: its going clears the flag
/// (`editor-closed`), but a close passed over because a row was opened in
/// that moment, with no window coming up after it (`editor-ready`), left
/// the flag standing and every run waiting on it until 中止. A window
/// holding a ✂ stays up until it lands or is given up on (the cross waits
/// for it, `hold_editor_close`), so "not up" never drops a cut still coming.
async function cutLandedNow(stop = () => false) {
  let asked = Date.now();
  while (cutPendingId !== null && !stop()) {
    await new Promise((r) => setTimeout(r, 50));
    if (cutPendingId === null || !invoke || Date.now() - asked < 1000) continue;
    asked = Date.now();
    const was = cutPendingId;
    if (!(await invoke("editor_up").catch(() => true)) && cutPendingId === was) {
      cutPendingId = null;
      // 分割, greyed for that row (`divisible`).
      paintButtons();
    }
  }
}

/// Each project file's last write on its way: see `writeInOrder`.
const writesOut = new Map();

/// A project's file written after the write of the same file before it.
///
/// Two sent at once end in either order. On a share that took seconds to
/// answer (a NAS waking its disks), Ctrl+S, one more cut and Ctrl+S again
/// could leave the first over the second, and the window closed on the second
/// one's 「保存しました」 lost that cut without a question.
///
/// One still waiting its turn takes the newer body, rather than a third
/// going behind it: Ctrl+S held down is one write more, not thirty. And the
/// turn is waited for no longer than a save is (`inTime`).
function writeInOrder(path, body, shape) {
  const last = writesOut.get(path);
  if (last && !last.sent) {
    Object.assign(last, { body, shape });
    return last.done;
  }
  const mine = { body, shape, sent: !last, late: false };
  mine.done = (async () => {
    try {
      if (last && !(await inTime(last.done.catch(() => {})))) last.late = true;
      mine.sent = true;
      lastSent.set(path, mine);
      await invoke("write_project", { path, body: mine.body });
      if (mine.late) writeAgain(path);
      return mine.shape;
    } finally {
      if (writesOut.get(path) === mine) writesOut.delete(path);
    }
  })();
  writesOut.set(path, mine);
  return mine.done;
}

/// What was last sent to each project's file: see `writeAgain`.
const lastSent = new Map();

/// After a write that was given up on and came back after all, over the newer
/// one that had not waited for it: the newer one once more. Not where one is
/// still to be sent, which is newer yet.
function writeAgain(path) {
  const next = writesOut.get(path);
  if (next && !next.sent) return;
  const { body, shape } = lastSent.get(path);
  // The `*` is up until then: the save that came back late has put down the
  // shape it wrote (`writeProjectNow`), which is what the file holds.
  const holds = (what) => {
    if (path !== projectPath) return;
    savedShape = what;
    retitleMain();
  };
  // The shape of the body that went in, not of one sent after it: that one
  // may yet fail.
  writeInOrder(path, body, shape).then(
    holds,
    (e) => {
      jlog(`write_project, again: ${e}`);
      holds("");
    },
  );
}

/// Put the list down as a file, and say nothing about it.
///
/// The writing half of 保存, without the part that says this is now the
/// project the window is about -- which is not true of the copy the queue is
/// given; see `projectForQueue`. That copy is also the one caller that asks
/// for the output settings whether or not they have been settled.
async function putProject(path, settled = outputSettled, forRun = false, took = null) {
  // Nor with a ✂ in the editor still waiting on its stage: see `cutLandedNow`.
  const until = Date.now() + 11000;
  const gen = listGen;
  await cutLandedNow(() => Date.now() > until);
  // Nor with the row the editor is on cut by hand before its walk landed:
  // see `walkOwedRow`.
  const owed = await walkOwedNow();
  // The list put down in those waits (`askReplace` outwaits them, within a
  // bound): what is on screen now is another list, and not this file's.
  if (gen !== listGen) return false;
  if (owed) {
    sayNote("project.walkOwed", { name: clipLabel(owed) });
    return false;
  }
  // The shape of what is written, for a caller that puts it down as saved:
  // taken in the tick the body is, after the wait above. Taken by the
  // caller before it, the edit the editor sent as its walk landed in that
  // wait was in the file and not in the shape, and a `*` stood over a list
  // that was saved.
  const shape = shapeOf();
  if (took) took.shape = shape;
  try {
    // Indented, and with the paths first in every row: a project is a plain
    // file about files, and someone who opens one in an editor to see which
    // recordings it names should be able to read it.
    await writeInOrder(path, JSON.stringify(captureProject(settled, forRun), null, 2), shape);
  } catch (e) {
    sayRaw(String(e));
    return false;
  }
  return true;
}

/// The saves on their way, which `askReplace` waits for: when each began.
const savesOut = new Set();

/// How long a save is waited for, in milliseconds: a little more than the
/// ones it waits for itself take (`putProject`). One out longer is on a share
/// that has gone, and may never come back.
const SAVE_LOST = 15000;
// Either way round: the clock can be set back under one.
const savingNow = (begun) => [...begun].some((at) => Math.abs(Date.now() - at) < SAVE_LOST);

async function writeProject(path) {
  // An object of its own: two can begin in one millisecond.
  const mine = new Date();
  savesOut.add(mine);
  try {
    return await writeProjectNow(path);
  } finally {
    savesOut.delete(mine);
  }
}

/// Which save each was, and the latest one that came back written.
let saveTurn = 0;
let savedTurn = 0;

async function writeProjectNow(path) {
  const gen = listGen;
  const turn = ++saveTurn;
  // What is being written, taken in the same tick `putProject` captures it.
  // A cut the editor reports while the file is on its way (a share can take
  // seconds) is not in the file, and taking the shape only after the write
  // put no `*` up over it: closing the window then lost it without asking.
  const took = {};
  if (!(await putProject(path, outputSettled, false, took))) return false;
  // Written, and the list on screen is another by now (新規作成, another
  // project opened, while the disc took its time): the file is not that
  // one's. Named after it, the new list was saved over the old project by
  // the next Ctrl+S, without a word.
  if (gen !== listGen) return true;
  // The list has been saved under another name since, while this one was on a
  // share that had gone: that is the project now, and the next Ctrl+S must not
  // go back to this file.
  if (turn < savedTurn && path !== projectPath) {
    await touchQueuedJob(path);
    return true;
  }
  savedTurn = Math.max(savedTurn, turn);
  const sent = took.shape;
  const moved = shapeOf() !== sent;
  // Saved somewhere else while バッチに登録 waits for its own save, on a share
  // that has gone: the next press has nothing left to wait for.
  if (enlisting && enlistSave && path !== enlistSave) enlisting = 0;
  projectPath = path;
  // The folder of its own is named after the project, and the project has
  // just been given a name -- its first, or another one under 名前を付けて
  // 保存. Settled here rather than at whatever redraw comes next, so that
  // the field agrees with the title bar from this moment on; and before the
  // shape is put down, because a name that moved afterwards would raise a
  // `*` over a change nobody made and no save could clear. See
  // `settleSubfolder`.
  renderOutset();
  renderOutScreen();
  // Where something moved during the write, the file is behind it, and the
  // shape put down is the one written.
  savedShape = moved ? sent : shapeOf();
  retitleMain();
  sayNote("project.saved", { name: nameOf(path) });
  // 保存 over the job this window was opened on is バッチを上書き by another
  // name, and the tool has to hear about it either way.
  await touchQueuedJob(path);
  return true;
}

/// 保存 and 名前を付けて保存, which differ only in whether the name is
/// already settled.
///
/// An empty list that has never been saved has nothing to write down. An
/// empty list that *is* a project is another matter -- emptying one is a
/// change like any other, and it has to be recordable or the `*` it puts in
/// the title could never be cleared.
async function saveProject(rename = false) {
  if (!clips.length && !projectPath) {
    sayNote("project.nothingToSave");
    return false;
  }
  // Over the job this window was opened on only while it is still that job:
  // see `holdingQueuedJob`. Let go of, the list is asked a name for below.
  const gen = listGen;
  if (!rename && projectPath && (projectPath !== queuedJob || (await holdingQueuedJob()))) {
    if (gen !== listGen) return false;
    return writeProject(projectPath);
  }
  const picked = await dialog.save({
    defaultPath: projectPath || defaultProjectPath(),
    filters: [{ name: t("dialog.project"), extensions: [PROJECT_EXT] }],
  });
  if (!picked) return false;
  // The list the name was asked for has been put down since (the picker holds
  // no window behind it): written, the other project now on screen went over
  // the first one's file, which is the name the picker offers. Asked again,
  // of the list that is up.
  if (gen !== listGen) return saveProject(true);
  // The picker hands back what was typed, and what was typed is often a name
  // without an extension -- which would make a file its own filter would not
  // show again. So it is put on here rather than trusted to the dialog.
  if (extOf(picked) === PROJECT_EXT) return writeProject(picked);
  const to = `${picked}.${PROJECT_EXT}`;
  // And the dialog asked about the name as typed, not the one with the
  // extension put on: a project already there under that name is asked
  // about here, as the dialog would have. Anything there that cannot be read
  // is asked about too -- only "not there" goes ahead without a word.
  let there = true;
  try {
    there = (await invoke("read_sidecar", { path: to })) !== null;
  } catch {
    there = true;
  }
  if (there && to !== projectPath) {
    const go = await dialog.ask(t("marks.overwriteBody", { file: nameOf(to) }), {
      title: t("marks.overwriteTitle"),
      kind: "warning",
    });
    if (!go) return false;
    // As after the picker, which this question holds no better.
    if (gen !== listGen) return saveProject(true);
  }
  return writeProject(to);
}

/// Whether `askReplace` is waiting on a ✂.
let replaceWaits = false;

/// Whether it is all right to put the current list down.
///
/// Only over work that is not on disc. A project opened, looked at and
/// closed again has nothing to lose, and a dialog that comes up anyway is a
/// dialog that gets dismissed without being read.
///
/// The wording is the caller's because the two things that put a list down
/// are not the same question: one is replacing this work with another
/// project's, the other is throwing it away for an empty list.
async function askReplace(title = t("project.replaceTitle"), body = t("project.replaceBody")) {
  // Not while a run is writing this list: the clips still to come would be
  // written with the other project's settings -- its container, its prefix,
  // its disc title -- into the folder this one chose.
  if (exporting || starting) {
    sayNote("project.busyWriting");
    return false;
  }
  // Nor before a ✂ in the editor has landed (`cutLandedNow`): the list read
  // as saved until it did, and was put down without the question, the cut
  // going with the window. Within the bound a save gives it. Once for two
  // presses in that wait, which put the question up twice; and not over a run
  // started in it, which has taken this list by now.
  //
  // Nor before a save (or バッチに登録) on its way has come back, which is
  // waiting on the same things or on a slow disc: asked about work that was
  // being saved, and answered, the list went while its file was written. A
  // little longer than a save waits, and then the question as before.
  const saving = () => savingNow(savesOut) || savingNow([enlisting]);
  if (cutPendingId !== null || saving()) {
    if (replaceWaits) return false;
    replaceWaits = true;
    // Said where it takes long: a save onto a share that has gone was waited
    // for without a word, and the question came 13 s after the key.
    let said = null;
    const slow = setTimeout(() => {
      if (!saving()) return;
      sayNote("project.savingFirst", { name: nameOf(projectPath || t("project.untitled")) });
      said = sticky;
    }, 1000);
    const until = Date.now() + 11000;
    try {
      await cutLandedNow(() => Date.now() > until);
      while (saving() && Date.now() < until + 3000) await new Promise((r) => setTimeout(r, 50));
    } finally {
      clearTimeout(slow);
      replaceWaits = false;
      // Not left standing over a wait that is over and said nothing itself.
      if (said && sticky === said && !saving()) note("");
    }
    if (exporting || starting) {
      sayNote("project.busyWriting");
      return false;
    }
  }
  if (!dirty()) return true;
  if (!(await dialog.ask(body, { title, kind: "warning" }))) return false;
  // Nor over a run started with the question still up.
  if (exporting || starting) {
    sayNote("project.busyWriting");
    return false;
  }
  return true;
}

/// Let go of anything still on its way into the list being put down: a
/// disc's chooser still up, a folder still being read off a share. Answered
/// after the other project was open, they went into it.
function dropPendingAdds() {
  listGen += 1;
  closeChooser(false);
  // And the 分割 box, which Ctrl+N and Ctrl+O reach past: left up, it went
  // on describing the rows of the list just put down, and its 分割 then
  // did nothing at all.
  if (!el("divide").hidden) el("divide-cancel").click();
}

/// An empty list with nothing behind it: the state the program opens in,
/// reached without closing it.
///
/// What `loadProject` does, with nothing to put back afterwards: the list
/// emptied properly rather than merely dropped, the output settings back
/// where they started, and no file behind the work -- so that the first 保存
/// asks for a name instead of writing over the project this one was started
/// from.
async function newProject() {
  if (!(await askReplace(t("project.newTitle"), t("project.newBody")))) return;
  dropPendingAdds();
  // Before the wait in `remove`, which empties the list first: a Ctrl+S in it
  // wrote that empty list over the project just put down.
  projectPath = "";
  await remove(clips.slice(), { undoable: false });
  // Back to the defaults -- unless the settings are being carried, in which
  // case the answer to "what should a new list be written as" is the one
  // being carried. That is what the preference is for: a new project then
  // starts where the last one left off rather than at the program's idea of
  // a first run.
  for (const key of Object.keys(SETTING_DEFAULTS)) settings[key] = SETTING_DEFAULTS[key];
  presetPicked = null;
  applyNameDefaults();
  restoreOutput();
  // And nobody has answered for this list's output, whatever is in force.
  outputSettled = false;
  filledIn = null;
  projectAsSaved = null;
  settingsAsSaved = null;
  showSettings();
  tempProject = "";
  // An empty list is nobody's job, whatever this window was opened on.
  queuedJob = "";
  savedShape = shapeOf();
  retitleMain();
  show("input");
  renderList();
  sayNote("project.newDone");
}

async function openProject() {
  // Asked before the picker rather than after it: the question is whether to
  // put this list down, and someone who answers no has been spared choosing
  // a file for nothing.
  if (!(await askReplace())) return;
  const was = shapeOf();
  const picked = await dialog.open({
    multiple: false,
    filters: [{ name: t("dialog.project"), extensions: [PROJECT_EXT] }],
  });
  if (!picked) return;
  // Asked again where the list has moved since: the picker does not hold the
  // windows behind it. A cut made in the editor with it up went with the list
  // unasked, and a run started then wrote its later rows with the other
  // project's settings.
  if ((shapeOf() !== was || cutPendingId !== null || exporting || starting) && !(await askReplace())) return;
  await loadProject(Array.isArray(picked) ? picked[0] : picked, null, true);
}

/// How many projects have been picked by hand, and which of them was the last
/// to go up: see `loadProject`.
let projectsPicked = 0;
let projectShown = 0;

/// Put a project file's list up, in place of whatever is there. `false` where
/// the file could not be read, or is from a later version of the program.
///
/// A recording the file names that is no longer where it was is not stopped
/// on: the row goes up like any other and the index pass says what happened
/// to it, in the row itself, where it can be looked at next to the ones that
/// were fine. Refusing the whole project over one moved file would be the
/// worse trade -- the other nineteen rows are still exactly right.
async function loadProject(path, given = null, picked = false) {
  const was = shapeOf();
  const turn = picked ? ++projectsPicked : 0;
  let doc = given;
  if (!doc) {
    try {
      doc = JSON.parse(await invoke("read_project", { path }));
    } catch (e) {
      sayNote("project.cannotOpen", { name: nameOf(path), e });
      return false;
    }
  }
  // A number this program has never heard of is a file from a later one, and
  // what it would lose on the way in is exactly the part it does not
  // recognise. Dropping somebody's cuts quietly is worse than not opening.
  if (!doc || typeof doc.smartcut !== "number" || doc.smartcut > PROJECT_VERSION) {
    sayNote("project.wrongFormat", { name: nameOf(path) });
    return false;
  }
  if (!(await sharesAsked(doc))) return false;
  // Asked before anything is taken down, so that the list is put up without
  // a wait in the middle of it. See where `byHand` is used below.
  // Picked by hand (`picked`: プロジェクトを開く, a drop) it is asked even
  // where it is the job this window already holds: the job may have been
  // taken out and another list registered under the name since, and the list
  // now coming up is that one's, so it is held under the stamp it has now.
  const byHand =
    path && (picked || path !== queuedJob) && !isTool() && (await queuedCopy(path))
      ? { born: await bornInQueue(path) }
      : null;
  // One picked after this is up already: this file was the slower to read (a
  // share waking), and its list is not the one asked for last. Nothing below
  // would have asked, the later one being just as its file has it.
  if (picked && turn < projectShown) return false;
  // Asked again where the list has moved while the file was read or that
  // question stood, as after the picker (`openProject`).
  if (
    picked && (shapeOf() !== was || cutPendingId !== null || exporting || starting) &&
    !(await askReplace())
  ) return false;
  // Nor where the later one went up while that was asked.
  if (picked && turn < projectShown) return false;
  if (picked) projectShown = turn;
  // Not merely emptied: a lane reading a row has to be told to stop, and the
  // editor open on one has nothing left to be about. All of which `remove`
  // already knows how to do.
  dropPendingAdds();
  // The old list's file is let go of first; see `newProject`.
  projectPath = "";
  await remove(clips.slice(), { undoable: false });
  // Whether this project has an output of its own. One saved from the 入力
  // screen has not been given one and says nothing about it; see
  // `outputSettled`.
  const said = doc.settings && typeof doc.settings === "object" ? doc.settings : null;
  outputSettled = !!said;
  {
    const { clips: _rows, settings: _settings, ...top } = doc;
    projectAsSaved = top;
  }
  settingsAsSaved = said ? { ...said } : null;
  // Which row the file says the joined output takes its shape from. See
  // `captureProject`, which writes it down as a position.
  let masterAt = null;
  // **Whatever the file does not answer for is the standing answer, never the
  // last project's.** Put back before the file is read rather than only where
  // there is nothing to read: a project holds an output settled by a version
  // of this program that had fewer things to settle -- or was written by
  // hand -- and every key it is silent about would otherwise keep whatever
  // the list opened before it was carrying. In the batch tool, which opens
  // one project after another in the same window with nobody watching, that
  // is a job that writes a BDAV disc because the job in front of it did,
  // under the disc title that job was given.
  //
  // 環境設定's names go on top, because those three are as much about the
  // person as about the work: somebody who writes `編集_` in front of every
  // file writes it in front of a project that never said.
  for (const key of Object.keys(SETTING_DEFAULTS)) settings[key] = SETTING_DEFAULTS[key];
  presetPicked = null;
  applyNameDefaults();
  if (said) {
    // Key by key rather than wholesale, so that a file cannot put anything in
    // `settings` that the output screen has no control for. What it leaves
    // out keeps the answer put back above -- which for `subfolder` is null,
    // so a project written before there were folders of their own opens
    // unsettled and the name follows the project just opened.
    //
    // And of the kind the control holds: a number where a string belongs is
    // not an answer the screen can show, and `null` only where the default is.
    for (const key of Object.keys(settings)) {
      if (!(key in said)) continue;
      const want = SETTING_DEFAULTS[key];
      const got = said[key];
      // `null` defaults are the master row's position and the subfolder's
      // name; only the first of those is ever a number.
      const fits =
        want === null
          ? got === null || typeof got === "string" || (key === "master" && typeof got === "number")
          : typeof got === typeof want;
      if (fits) settings[key] = got;
      // A number written where the control holds its text -- an older
      // version's `digits`, say -- is the same answer.
      else if (typeof want === "string" && typeof got === "number") settings[key] = String(got);
    }
    // Where the output goes is the one answer in a project that can reach
    // outside the list: a folder that is a URL would have libavformat send
    // the cut there, and a prefix with a separator in it writes beside some
    // other folder. See `namesAProtocol`.
    if (namesAProtocol(settings.dir)) settings.dir = SETTING_DEFAULTS.dir;
    settings.prefix = prefixSafe(settings.prefix);
    // The container becomes the extension as it stands, so only one the
    // screen offers: anything else could carry a separator into the name.
    const offered = [...el("out-container").options].map((o) => o.value);
    if (!offered.includes(settings.container)) settings.container = SETTING_DEFAULTS.container;
    // Held as a position in the file and as a row id here; the rows do not
    // exist yet, so the position is kept and turned into an id below.
    masterAt = Number.isInteger(said.master) ? said.master : null;
    settings.master = null;
  } else {
    // Nothing to put back, so what this list is written with is the standing
    // answer -- the three above, and whatever is being carried from the last
    // session. What 新規作成 puts back, for the same reason: the project that
    // was open a moment ago has nothing to say about this one.
    restoreOutput();
  }
  // Whether the folder name that came in is this program's own fill or
  // somebody's answer, which is what decides whether it goes on following
  // the project. The file does not say in so many words -- and a build
  // before this one wrote the fill down as though it were an answer -- so a
  // name that is the project's own, or the disc's, is taken to be one of
  // those: `foo.scproj` saved again as `bar.scproj` writes into `bar`, and a
  // name somebody typed is left exactly as they typed it. See `filledIn`.
  const ours = filenameSafe((bdavMode() ? settings.discTitle : stemOf(path)) || "");
  filledIn = ours && settings.subfolder === ours ? ours : null;
  showSettings();
  const taken = [];
  let refused = 0;
  // The row the file's master position names, found by its place in the
  // file rather than in the list: a row refused below would otherwise move
  // the master onto the row after it.
  let masterRow = null;
  for (const [at, saved] of (Array.isArray(doc.clips) ? doc.clips : []).entries()) {
    if (!saved || typeof saved.path !== "string") continue;
    // A project is the one thing in the list that can arrive from somebody
    // else, and every row in it is opened without being asked for -- the
    // index lanes start as soon as the list is up. See `namesAProtocol`.
    if (namesAProtocol(saved.path) || (typeof saved.home === "string" && namesAProtocol(saved.home))) {
      refused += 1;
      continue;
    }
    const clip = makeClip(saved);
    clip.asSaved = rowAsSaved(saved);
    // The row's id is this session's counting, so the saved edit is
    // readdressed to the row it has just become. Everything else in it is
    // source time and travels unchanged.
    //
    // The two lists an edit is read for are filled in where the file leaves
    // them out. A project is the one thing in the list that can arrive from
    // somebody else -- from an older version of this program, or from a hand
    // that wrote it -- and everything downstream asks an edit for its cuts
    // and its keyframes without asking first whether it has any. One missing
    // field would otherwise be a row that cannot be drawn at all, which in
    // the batch tool is a job that cannot be run and a queue that stops on
    // it.
    if (saved.edit) {
      clip.edit = {
        ...saved.edit,
        // Ranges of two numbers each; anything else in the list is dropped
        // rather than left to stop every drawing of the row.
        cuts: Array.isArray(saved.edit.cuts)
          ? saved.edit.cuts.filter((r) => r && Number.isFinite(r.a) && Number.isFinite(r.b))
          : [],
        keyframes: Array.isArray(saved.edit.keyframes)
          ? saved.edit.keyframes.filter((k) => Number.isFinite(k))
          : [],
        // What a division cut away from a part not yet opened, which the
        // editor and a second division put through `normalise`: a `null` in
        // it threw there, and the part could not be opened.
        partCuts: Array.isArray(saved.edit.partCuts)
          ? saved.edit.partCuts.filter((r) => r && Number.isFinite(r.a) && Number.isFinite(r.b))
          : undefined,
        // And what of those cuts the disc's playlist left out (`takePlays`).
        unplayed: Array.isArray(saved.edit.unplayed)
          ? saved.edit.unplayed.filter((r) => r && Number.isFinite(r.a) && Number.isFinite(r.b))
          : undefined,
        // The other two lists read without asking: the row's sound tracks
        // and the editor's timeline both iterate them, and a number there
        // threw before either was drawn.
        dropStreams: Array.isArray(saved.edit.dropStreams)
          ? saved.edit.dropStreams.filter((i) => Number.isInteger(i) && i >= 0)
          : [],
        // The cover's instant: a number of seconds or nothing.
        poster: Number.isFinite(saved.edit.poster) && saved.edit.poster >= 0 ? saved.edit.poster : null,
        cmBlocks: Array.isArray(saved.edit.cmBlocks)
          ? saved.edit.cmBlocks.filter((b) => b && Number.isFinite(b.start) && Number.isFinite(b.end))
          : [],
        // The flat detections' stretches, which the editor walks for its
        // corners on every frame: a `null` in the list threw there, and the
        // picture stopped being drawn.
        flatRuns: Array.isArray(saved.edit.flatRuns)
          ? saved.edit.flatRuns.filter(
              (r) => r && typeof r.kind === "string" && Number.isFinite(r.start) && Number.isFinite(r.end),
            )
            // `last` stands in for `end` wherever it is there (`flatEnd`), so
            // it is held to a number the same way.
            .map((r) => (r.last == null || Number.isFinite(r.last) ? r : { ...r, last: null }))
          : [],
        // And the instants the editor opens on, which it clamps with
        // `Math.min` and so takes as NaN from anything but a number.
        playhead: Number.isFinite(saved.edit.playhead) ? saved.edit.playhead : 0,
        selA: Number.isFinite(saved.edit.selA) ? saved.edit.selA : 0,
        selB: Number.isFinite(saved.edit.selB) ? saved.edit.selB : Number.MAX_VALUE,
        // Nothing selected, as a cut leaves it. Dropped, a row saved straight
        // after a cut came back with the frame on the join selected.
        selGone: saved.edit.selGone === true,
        activeKey: Number.isFinite(saved.edit.activeKey) ? saved.edit.activeKey : null,
        id: clip.id,
        path: clip.path,
      };
    }
    clips.push(clip);
    taken.push([clip, !!saved.cmPending]);
    if (at === masterAt) masterRow = clip;
  }
  // The rows exist now, so the position the file gave can become the row it
  // names. A list shorter than the file said -- a recording that has moved
  // away -- falls through to the first row, which is what no answer means.
  settings.master = masterRow ? masterRow.id : null;
  listRows(taken.map(([clip]) => clip));
  projectPath = path;
  tempProject = "";
  // A window opened on a job that has since been pointed at another project
  // is not holding that job any more, and バッチを上書き would write this
  // list into a file it is no longer about. Unless it is the same file --
  // which is how the window opens in the first place.
  if (path !== queuedJob) queuedJob = "";
  // One of the queue's own copies opened by hand -- through プロジェクトを開く
  // or from a file manager, rather than by the batch tool -- is held as the
  // job it is, known by the stamp it has in the queue now, just as a window
  // the tool opens on it is. Opened as a plain project, its 保存 wrote that
  // file by path: once the job had left the queue and another list had been
  // registered under the name, over that list's job. A copy whose job has
  // already left is let go of at the first press (no stamp is `false`), and
  // 保存 asks for a name. Not in the batch tool, which opens its own jobs.
  // A job already held and picked again keeps the stamp it was known by where
  // the queue cannot be read this instant.
  if (byHand && !(byHand.born === null && path === queuedJob)) {
    queuedJob = path;
    queuedBorn = byHand.born;
  }
  savedShape = shapeOf();
  retitleMain();
  // Onto the screen the list is on -- except in the batch tool, which has no
  // such screen on its bar and is never looking at anything but its queue.
  if (!isTool()) show("input");
  renderList();
  note(
    refused
      ? t("project.refused", { name: nameOf(path), n: taken.length, bad: refused })
      : t("project.opened", { name: nameOf(path), n: taken.length })
  );
  (async () => {
    for (const [clip, pending] of taken) {
      await restoreCm(clip, pending);
      await restoreFlat(clip);
    }
  })();
  fillFirstLook();
  pump();
  // Whether the list is up, for the one caller that has something to do
  // about it: バッチ出力 runs the job after this one rather than writing out
  // whatever was on screen when the file turned out to be missing.
  return true;
}

// The window's cross, over work that is not on disc. Rust holds the close
// while this is asked -- a page cannot stop its own window from going away --
// and lets it through only when `quit` is called. Cancelling answers it by
// doing nothing at all, which is why nothing here is remembered about having
// been asked.
if (listen) {
  listen("close-requested", async (ev) => {
    const { dirty: unsaved, over, running } = ev.payload;
    // The list saved, it is the cut editor or the seam window that is still
    // open. A run is said first, over either of them.
    const body = [
      running ? t("project.quitRunBody") : "",
      unsaved ? t("project.quitBody") : over ? t("project.quitOverBody") : t("project.quitAsk"),
    ].filter(Boolean).join("\n\n");
    const go = await dialog.ask(body, {
      title: t("project.quitTitle"),
      kind: "warning",
      okLabel: t("project.quitOk"),
      cancelLabel: t("project.quitCancel"),
    });
    if (go) invoke("quit");
    // Not now after all: the next close is an ordinary one.
    else if (restartAsked) {
      restartAsked = false;
      invoke("update_restart", { on: false }).catch(() => {});
    }
  });
}

/// A project arriving by drag and drop, which skips the picker but not the
/// question the picker's caller asks first.
async function openDroppedProject(path) {
  if (!(await askReplace())) return;
  await loadProject(path, null, true);
}

// The four items the menu carries about the work rather than about the
// program. `showMenu(false)` first in each: the file picker is a window of
// its own, and a menu left standing behind it is still there when it closes.
el("menu-new").addEventListener("click", () => {
  showMenu(false);
  newProject();
});
el("menu-open").addEventListener("click", () => {
  showMenu(false);
  openProject();
});
el("menu-save").addEventListener("click", () => {
  showMenu(false);
  saveProject();
});
el("menu-save-as").addEventListener("click", () => {
  showMenu(false);
  saveProject(true);
});

// Ctrl+N, Ctrl+S, Ctrl+Shift+S and Ctrl+O, on every screen rather than only
// on the list: they are about the program's work as a whole, and the output
// settings are as much a part of a project as the cuts are. Kept out of the
// list's own key handler for that reason.
window.addEventListener("keydown", (ev) => {
  if (!(ev.ctrlKey || ev.metaKey) || ev.altKey) return;
  // Not in the batch tool, for the reason the items are off its menu: what it
  // has open is a job out of the queue, and Ctrl+S over that file is a queue
  // editing its own work.
  if (isTool()) return;
  const key = ev.key.toLowerCase();
  if (key === "s") {
    ev.preventDefault();
    saveProject(ev.shiftKey);
  } else if (key === "o" && !ev.shiftKey) {
    ev.preventDefault();
    openProject();
  } else if (key === "n" && !ev.shiftKey) {
    // Taken off the webview, which would otherwise answer it with a browser
    // window of its own.
    ev.preventDefault();
    newProject();
  }
});

// --- バッチ出力 -----------------------------------------------------------
//
// A queue of saved projects, written out one after another without anybody in
// the room. The 出力 screen already writes a whole list in one pass; what this
// adds is the other axis -- six lists, settled on six different evenings, each
// with its own output folder and its own idea of what the disc is called.
//
// **A job is a `.scproj` and nothing else.** A project already holds the
// recordings, the cuts and the output settings, which is the whole of what a
// job is, so a queue that held a second copy of any of it would be a queue
// that could disagree with the file. What the queue keeps is the path, a name
// to show it under, and whether it has been written yet.
//
// **The queue belongs to a program of its own** -- this same executable
// started with `--batch`, which opens this screen and the 出力 screen and
// nothing else. That is the point of it: a queue lined up at midnight has to
// go on being written when the window it was lined up in is closed. See
// `open_batch_tool`.
//
// So the list window never shows this screen. What it does with the queue is
// put a list into it -- `enlistList`, from the button under 出力開始 -- and
// open the tool, from the menu. An append is a write that cannot disturb the
// row the tool is working on, so it needs no turn-taking with it; everything
// else about the queue is the tool's, which is why it is all on this screen.
//
// Running a job is exactly what a person does by hand: open the project, wait
// for the list to be read, press 出力開始. So that is what this does -- the
// same `loadProject` and the same `runExport`, in a loop -- rather than a
// second engine that would have to be kept in step with the first. A job gets
// the disc pass, the image, the sidecars and the failures of the screen it is
// driving, because it *is* the screen it is driving.

/// Which window this is: "main" for the list window, "batch" for the tool.
let batchRole = "main";
/// The jobs, in the order they will run.
let batchJobs = [];
/// The paths of every job read off the queue's file by this window. See
/// `saveQueue`.
let batchKnown = new Set();
/// Which rows the ↑↓ and 削除 buttons are about, by path. A set rather than
/// one path, and picked the way the clip list picks rows: a queue lined up
/// for the night is a queue whose middle five rows are sometimes all wrong,
/// and taking them out one at a time is the work this saves.
let batchPicked = new Set();
/// Where a shift-range is measured from: an index into `batchJobs`, or -1.
/// The clip list's `anchor`, and for the same reason.
let batchAnchor = -1;
/// What to do when the queue empties. The tool's answer; the list window
/// shows the queue but never runs it, so it never acts on this.
let batchAfter = "nothing";
let batchRunning = false;
/// Set by すべて中止, read between jobs and in the wait for the list.
let batchStopped = false;
/// The job the walk is on, until it has left it: one called off from its row
/// reads 中止 at once, and is written on to the end of the recording in hand.
let jobInHand = null;
/// The jobs the last run of the queue left behind, as `jobKey` names them.
/// See `startAfter`.
let queueWalked = new Set();
/// A job by its file and the stamp it was added under: the file's name can be
/// a later job's.
const jobKey = (j) => `${j.path}\n${j.born || ""}`;
/// The countdown to sleeping or shutting down, while there is one.
let afterTimer = null;
/// The button is down on a row of the queue, and it is not (yet) a drag.
let jobPress = null;
/// The drag proper: which rows are being carried, and where they would land.
let jobDrag = null;
/// The button is down on a row, or on its 中止 or ×: the list is not rebuilt
/// until it is up and its click has been, or the press landed on nothing. A
/// double click is lost the same way, and under a run, whose every report
/// draws the list again, nearly always was.
let jobHeld = false;

const isTool = () => batchRole === "batch";

/// The picked rows, in queue order.
const pickedJobs = () => batchJobs.filter((j) => batchPicked.has(j.path));
/// The one picked row, for the things that are about a file rather than about
/// a stretch of the queue -- opening the project, opening the folder it writes
/// into. Null where five rows are picked, the way the clip list's カット編集
/// goes out when five clips are.
const onePicked = () => (batchPicked.size === 1 ? pickedJobs()[0] || null : null);
/// The ends of the picked stretch, for the four that move it.
const firstPicked = () => batchJobs.findIndex((j) => batchPicked.has(j.path));
const lastPicked = () => {
  for (let i = batchJobs.length - 1; i >= 0; i -= 1) {
    if (batchPicked.has(batchJobs[i].path)) return i;
  }
  return -1;
};

/// Say something where whoever asked for it is looking.
///
/// The note line the rest of this window uses is on the input screen, and
/// somebody who pressed a button on the output screen is not looking at it.
const sayHere = (text) =>
  screen === "out" ? (el("out-state").textContent = text) : note(text);

/// How many times this window has put the queue down. A read of the file that
/// was on its way while one of those happened is a read of the queue before
/// it: see `refreshQueue`.
let queueSaves = 0;
/// The last of those on its way. The next goes after it, and a read of the
/// file waits for it: read while it was out, the file still held the row it
/// was taking away, which came back to the list and was run.
let queueWriting = Promise.resolve();

/// Whether `what` was over within `SAVE_LOST`. A folder of settings that has
/// stopped answering (a home on a share that has gone) never gives one: every
/// write and read after it waited behind it for good, and a run stood at
/// 「プロジェクトを開いています」 with すべて中止 doing nothing.
function inTime(what) {
  let timer;
  return Promise.race([
    what.then(() => true),
    new Promise((r) => (timer = setTimeout(() => r(false), SAVE_LOST))),
  ]).finally(() => clearTimeout(timer));
}

/// Whether a write of it is out that `inTime` has given up on. The ones behind
/// it are not waited for as well: each wait of a job was as long again, and
/// すべて中止 took a minute to end a queue whose folder had gone.
let queueLost = false;

/// `false` where one is out that does not come back.
async function queueWritten() {
  let last;
  if (queueLost) return false;
  do if (!(await inTime((last = queueWriting)))) return false;
  while (last !== queueWriting);
  return true;
}

/// The queue off its file; an error where that does not come back either.
async function readQueue() {
  const asked = invoke("batch_read");
  if (!(await inTime(asked))) throw new Error("no answer");
  return asked;
}

/// Put the queue down whole. Only ever called where this window owns it: the
/// tool always, and the list window while no tool is running.
///
/// Waited for no longer than `inTime` gives it, and said then. What comes
/// after goes on with the rows in hand; the write itself keeps its place, and
/// the ones behind it theirs.
async function saveQueue() {
  queueSaves += 1;
  const put = (queueWriting = queueWriting.then(putQueueDown));
  if (!queueLost && (await inTime(put))) return;
  queueLost = true;
  // At every one: a job's own lines have gone over the last by then.
  sayNote("batch.queueHangs");
  const said = sticky;
  put.then(() => {
    queueLost = false;
    if (sticky === said) note("");
  });
}

async function putQueueDown() {
  if (!invoke) return;
  const kept = new Set(batchJobs.map((j) => j.path));
  try {
    await invoke("batch_write", {
      queue: {
        jobs: batchJobs.map((j) => ({
          path: j.path,
          label: j.label,
          // Not this side's to set -- the window that wrote the project sets
          // it -- but this side's to carry, or saving the queue would tell
          // the next poll that every project had gone back to its first
          // version. See `batch_touch`.
          edited: j.edited || 0,
          // Nor this one: set once, as the job is added. See `BatchJob::born`.
          born: j.born || "",
          // 待機 for a job called off in this run: calling one off is about
          // the run rather than about the job, and the queue reopened
          // tomorrow is a queue of work still to do.
          //
          // **中 stays 中.** It is what the other window reads to see that
          // the tool is working, and it is the one mark left on the file by a
          // tool that went away with a job open -- which is what
          // `takeBackInterrupted` mends. A row written 待機 there would be a
          // row nothing could tell from one nobody had started.
          state: ["done", "error", "running"].includes(j.state) ? j.state : "waiting",
          note: j.note || "",
        })),
        after: batchAfter,
      },
      // Every job this window has read off the file. One on the file that
      // is not among them was added by the other window since, and is kept.
      // See `batch_write`.
      known: [...batchKnown],
    });
    // A job taken out here is off the file now. Still counted as read, it
    // was one the next save took out again -- the same path added back from
    // the other window in between went with it. By the rows as they were
    // sent: one taken out since is on the file until the next save.
    for (const p of [...batchKnown]) if (!kept.has(p)) batchKnown.delete(p);
  } catch (e) {
    sayNote("batch.queueFailed", { e: String(e) });
  }
}


/// Read the queue back off the file.
///
/// On a timer in both windows: it is how the list window watches the tool get
/// on with it, and how the tool notices a job added while it runs. The row
/// somebody had picked is kept by path rather than by place, because the
/// place can have moved.
async function refreshQueue() {
  if (!invoke || !(await queueWritten())) return;
  const saves = queueSaves;
  let queue;
  try {
    queue = await readQueue();
  } catch {
    return;
  }
  // The rows were changed and written here while the file was being read, so
  // what came back is the queue from before that. Taken, it put a row just
  // taken out back into the list, or -- landing after バッチ開始 had marked the
  // jobs -- swapped the rows the walk holds for copies it never updates, and
  // a job it had written was saved as still to do. The next poll reads the
  // file as it now is.
  //
  // Nor while the walk is on: it holds the rows, and takes what is added
  // itself (`takeAdded`).
  if (saves !== queueSaves || batchRunning) return;
  // Of this read alone: two on their way can land in the other order, and a
  // job known from the newer and not in the rows of the older was written
  // away by the next save.
  batchKnown.clear();
  for (const j of (queue && Array.isArray(queue.jobs) ? queue.jobs : [])) {
    if (j && typeof j.path === "string") batchKnown.add(j.path);
  }
  // What the file holds, plus what this session has watched happen to it: how
  // far a job got and how long it took are not in the file -- they are about
  // a run rather than about a job -- and a poll that dropped them would empty
  // the bars two seconds after the queue finished.
  const watched = new Map(batchJobs.map((j) => [j.path, j]));
  // The anchor is a place, and the rows under it are about to be new ones.
  const anchorPath = batchJobs[batchAnchor]?.path;
  batchJobs = (queue && Array.isArray(queue.jobs) ? queue.jobs : [])
    .filter((j) => j && typeof j.path === "string" && j.path)
    .map((j) => {
      const was = watched.get(j.path) || {};
      // The project behind this row has been written over since it was last
      // looked at, so what was kept about it -- the count, the picture, where
      // it writes -- is a version out of date. See `batch_touch`.
      if (was.path && (was.edited || 0) !== (j.edited || 0)) jobLook.delete(j.path);
      return {
        path: j.path,
        label: j.label || stemOf(j.path),
        state: ["done", "error", "running"].includes(j.state) ? j.state : "waiting",
        note: typeof j.note === "string" ? j.note : "",
        edited: j.edited || 0,
        // Which job this is, for `projectForQueue`: the path alone can be a
        // later job's after this one has left. See `BatchJob::born`.
        born: typeof j.born === "string" ? j.born : "",
        // What it was picked from; the backend carries it over `saveQueue`
        // (`carry_rest`). See `addPickedProject`.
        from: typeof j.from === "string" ? j.from : "",
        began: was.began,
        spent: was.spent,
        done: was.done,
        since: was.since,
        // The frame the job was last seen on and the recording it came out
        // of: watched rather than written down, like the two above, and a
        // poll that dropped them would take the picture off the card a
        // second after the queue finished with it.
        shot: was.shot,
        now: was.now,
      };
    });
  batchAfter = queue && ["sleep", "shutdown"].includes(queue.after) ? queue.after : "nothing";
  // Kept on the job it was on, where a row above it has come or gone.
  if (anchorPath) batchAnchor = batchJobs.findIndex((j) => j.path === anchorPath);
  // A row that has left the queue -- written out of it by the tool, taken out
  // of it in the other window -- takes its pick with it.
  for (const path of [...batchPicked]) {
    if (!batchJobs.some((j) => j.path === path)) batchPicked.delete(path);
  }
  if (isTool()) paintAfterMenu();
  renderBatch();
  // What the rows show about each project, for any job not looked at yet.
  // Not awaited: the list is already up, and the rows fill in behind it.
  if (isTool()) lookAtJobs();
}

/// Take back a job left saying it was running, which is a job whose tool went
/// away under it -- closed with the cross, or killed, part way through.
///
/// Only the tool calls this, and only as it opens. Nothing else could leave
/// such a row: there is never a second tool over the queue (see `batch_live`),
/// so a row that says it is running when this window opens is running nowhere.
///
/// Back to 待機 rather than to 失敗, because nothing about the job failed --
/// it is where 出力開始 would put it anyway, which is what makes the queue
/// pick it up again. The note is the one thing left to say, and it is gone
/// the moment the queue is started.
async function takeBackInterrupted() {
  let any = false;
  for (const job of batchJobs) {
    if (job.state !== "running") continue;
    job.state = "waiting";
    job.note = t("batch.interrupted");
    job.began = undefined;
    job.done = undefined;
    any = true;
  }
  if (!any) return;
  renderBatch();
  await saveQueue();
}

/// The tool's timer. While it is running a job the queue in hand is the truth
/// and the file is a copy of it, so reading it back would put a row the loop
/// has just moved on from back on the screen.
async function watchQueue() {
  if (batchRunning) return;
  await refreshQueue();
}

/// Whether this job is one a row's own 中止 can still be about: the one being
/// written, or one whose turn has not come. A queue that is not running has
/// nothing to call off, and a job that is finished -- written, failed or
/// already called off -- is past being stopped.
const canStop = (job) => batchRunning && (job.state === "running" || job.state === "waiting");

/// And whether もう一度出力する has anything to put back on it: a job that is
/// finished with this run. The one being written is not finished with it, and
/// one still waiting was never taken out.
///
/// Nor one called off and still stopping: put back then, it was taken for the
/// job called off as the walk came back to it, and the queue ended without
/// it. Nor any while すべて中止 is ending the run, which calls off whatever
/// waits.
const canRequeue = (job) =>
  job !== jobInHand && !(batchRunning && batchStopped) && job.state !== "waiting" && job.state !== "running";

/// What a project says about itself, for the rows to show: where it writes,
/// how many recordings it holds, and a picture off the first of them.
///
/// Read once per job per session and kept here rather than in the queue file,
/// which holds what a job *is*. This is what it currently looks like, and a
/// project edited between two runs should look like what it now says.
const jobLook = new Map();

/// Fill that in for any job that has not been looked at yet.
///
/// One at a time, and after the list is already on screen: a picture costs a
/// seek and a GOP -- see `clip_glance` -- and twenty of them at once would be
/// twenty recordings opened before the window had drawn anything. The list is
/// repainted as each answer lands, so the rows fill in the way the clip list's
/// own do.
async function lookAtJobs() {
  for (const job of batchJobs) {
    if (jobLook.has(job.path)) continue;
    // Claimed before the first await, or the next pass would read it again.
    jobLook.set(job.path, {});
    let doc = null;
    try {
      doc = JSON.parse(await invoke("read_project", { path: job.path }));
    } catch {
      doc = null;
    }
    const settings = (doc && doc.settings) || {};
    // Read here without `loadProject`'s checks, from a file that can be
    // anybody's: a number where a folder belongs threw in `jobPath` on every
    // drawing of the queue, and in `filenameSafe` before the rest of the
    // jobs were looked at.
    const text = (v) => (typeof v === "string" ? v : "");
    const held = doc && Array.isArray(doc.clips) ? doc.clips : [];
    // Where a project with no folder of its own writes: beside each recording,
    // which is `home` for one read off a disc and the recording's own folder
    // otherwise -- the same answer `outputBase` arrives at. Kept as the
    // distinct ones, because a list drawn from three folders has three.
    const beside = [];
    for (const c of held) {
      if (!c || typeof c.path !== "string") continue;
      const home = typeof c.home === "string" ? c.home : "";
      const at = (home || dirOf(c.path)).replace(/[/\\]+$/, "");
      if (at && !beside.includes(at)) beside.push(at);
    }
    // The recording the row leads with, named the way the list window would
    // name that row: what somebody typed over it, else what the disc it came
    // off called it, else the file. See `makeClip`.
    const lead = held.find((c) => c && typeof c.path === "string" && c.path);
    const look = {
      dir: text(settings.dir),
      beside,
      // "" is a folder somebody emptied on purpose, which is no folder at
      // all. One nobody has settled is one the run will name itself -- after
      // the disc, or after the project file -- so the card names it the same
      // way, rather than showing a job that writes loose into the folder
      // above and then making a folder anyway. See `settings.subfolder` and
      // `autoSubfolder`. A join makes none whatever the setting says: it is
      // one file, the same as a single cut. See `subfolderWanted`.
      sub:
        settings.mode !== "bdav" && settings.joinAll
          ? ""
          : typeof settings.subfolder === "string"
            ? settings.subfolder
            : (settings.mode === "bdav"
              ? filenameSafe(text(settings.discTitle))
              : held.length > 1
                ? filenameSafe(stemOf(job.path))
                : ""),
      disc: settings.mode === "bdav",
      image: text(settings.image),
      clips: held.length,
      lead: lead ? lead.renamed || lead.name || nameOf(lead.path) : "",
      poster: "",
    };
    jobLook.set(job.path, look);
    renderBatch();
    const first = held.length && held[0] && typeof held[0].path === "string" ? held[0].path : "";
    // The same refusal a project meets when it is opened: a queue is drawn
    // the moment a job is added, and a job is a file from anywhere.
    if (!first || namesAProtocol(first)) continue;
    // Nor a share nobody here has said yes to: reading one is signing in to
    // it, and the question `sharesAsked` puts is put when the job runs, which
    // is after this.
    const host = shareHost(first);
    if (host && !new Set(prefs.get("trustedShares")).has(host)) continue;
    try {
      look.poster = (await invoke("clip_glance", { path: first })) || "";
    } catch {
      look.poster = "";
    }
    renderBatch();
  }
}

/// Where the job writes, which is the line a card leads with.
///
/// The folder the project names, and the folder of its own under that where
/// it has settled one. A disc goes into `BDAV` beneath it, said the way the
/// output settings screen says it. A project that writes beside its
/// recordings names no folder at all, and there is no one folder to name for
/// it: three recordings off three disks are three answers.
function jobPath(job) {
  const look = jobLook.get(job.path) || {};
  const beside = look.beside || [];
  // A project with no folder of its own writes beside its recordings, so that
  // is the folder to name -- and where the recordings came from more than one
  // folder, the first of them with a word for the rest. There is no one
  // answer there, and `/somewhere` alone would be the wrong half of it.
  const root = look.dir || beside[0] || "";
  if (!root) return t("outset.sameAsInput");
  const at = look.sub ? `${root.replace(/[/\\]+$/, "")}/${look.sub}` : root;
  if (look.disc) return t("outset.discPath", { dir: at });
  return look.dir || beside.length < 2 ? at : t("batch.andElsewhere", { dir: at, n: beside.length - 1 });
}

/// The line under it: the recordings, and what is to become of them.
///
/// **Recordings, whatever the job is doing.** While it runs, the one the pass
/// has open -- a queue at work is watched to see how far it has got, and the
/// recording being read is the answer. Before and after, the first of them,
/// with a word for how many more there are.
///
/// The project's own file is not named here, and this is the one place it
/// could have been. A job runs a copy the queue made for itself, in a folder
/// of the queue's own (see `queue_copy`), so the name on that file is a fact
/// about this program's scratch space rather than about the evening's work --
/// and it would be the one thing on the card that was neither a recording nor
/// a folder anybody chose. What the job was registered under stands in for a
/// project that cannot be read to say anything else, which is a name somebody
/// gave it rather than a file.
///
/// See `followJob` for where the running name comes from and when it goes.
function jobLine(job) {
  const look = jobLook.get(job.path) || {};
  const bits = [];
  if (job.state === "running" && job.now) {
    // The count stays beside it: the name no longer says which recording of
    // the job this is, and how many there are is how big the job is. Not for
    // a job of one, where it says nothing the name has not -- the same reason
    // the resting line folds the count into "ほか n 本" and leaves it out
    // where there is no other recording to be among.
    bits.push(job.now);
    if (look.clips > 1) bits.push(t("batch.clips", { n: look.clips }));
  } else if (look.lead) {
    bits.push(
      look.clips > 1 ? t("batch.andMore", { name: look.lead, n: look.clips - 1 }) : look.lead
    );
  } else {
    bits.push(job.label);
  }
  if (look.disc) bits.push(look.image ? t("batch.toImage", { udf: look.image }) : t("batch.toDisc"));
  return bits.join(t("sep"));
}

/// How far a job has got, as the bar and the percentage both read it.
///
/// A written job is full whatever else is known about it -- a queue reopened
/// tomorrow has only the states, and a job that reached the end should look
/// as though it did. Everything else is as far as it actually got, which for
/// one called off part way through is where it stopped.
const jobHow = (job) => (job.state === "done" ? 1 : job.done || 0);

/// What stands in the bar: the numbers.
///
/// Everything a row has to say in words -- what is being written, or that it
/// is waiting, written, failed or called off -- is said on the line above, at
/// the right. The bar is left the three numbers, one at each end and one in
/// the middle, so that none of them is read past to find another.
///
/// The percentage is always there, so that the box is always a line high and
/// the bars down the list are all the same bar. The two clocks appear once the
/// job has actually run -- a queue reopened tomorrow cannot say how long
/// yesterday's jobs took -- and stay once it has stopped: what is left of a
/// job that has ended is none of it, which is worth saying rather than
/// leaving the row to be read with a gap where the answer was.
function jobSaid(job) {
  const how = jobHow(job);
  const spent = job.spent ?? (job.began ? (Date.now() - job.began) / 1000 : null);
  // Time gone is the whole job; time left is worked out inside the stretch
  // the bar is currently about, which for a disc is the index or the image
  // rather than the job. The output screen's clock is read the same way and
  // for the same reason: the rate of the cuts says nothing about the rate of
  // the pass that wraps them. See `paintOutProgress`.
  const inHand = job.state === "running" ? (Date.now() - (job.since || job.began)) / 1000 : spent;
  const left =
    spent === null
      ? null
      : job.state !== "running"
        ? 0
        : how > 0.01
          ? (inHand / how) * (1 - how)
          : null;
  return `<span class="ela">${
    spent === null ? "" : esc(t("batch.elapsed", { t: clock(spent) }))
  }</span>
      <span class="grow"></span>
      <span class="pct">${Math.round(how * 100)}%</span>
      <span class="grow"></span>
      <span class="rest">${left === null ? "" : esc(t("batch.left", { t: clock(left) }))}</span>`;
}

function renderBatch() {
  // Not while a row is being carried: the list is rebuilt whole, and rebuilt
  // rows are not the ones the drag is holding on to. The poll that would have
  // repainted it comes round again the moment the row lands.
  // Nor while the button is down on a row: see `jobHeld`.
  if (jobDrag || jobHeld) return;
  const count = (state) => batchJobs.filter((j) => j.state === state).length;
  el("batch-total").textContent = t("batch.counts", {
    all: batchJobs.length,
    run: count("running"),
    wait: count("waiting"),
    done: count("done"),
    bad: count("error"),
    off: count("skipped"),
  });
  // Where the queue is scrolled to, kept over the rebuild below: this runs
  // off the poll as well as off anything anybody does, and a long queue that
  // jumped back to the top twice a second would be one nobody could read the
  // bottom of.
  const listAt = el("batch-list").scrollTop;
  el("batch-list").innerHTML = batchJobs
    .map((j, i) => {
      const look = jobLook.get(j.path) || {};
      // The frame the run is on, where the run has reached this row; the
      // first recording's own picture until then. A picture either way, or
      // the hatching the clip list shows where there is not one yet -- the
      // same box in all three, so the rows line up while they fill in.
      const shot = j.shot || look.poster;
      const poster = shot
        ? `<img class="poster" src="${esc(shot)}" alt="" draggable="false">`
        : `<span class="poster blank"></span>`;
      return `<li class="${esc(j.state)}${batchPicked.has(j.path) ? " picked" : ""}" data-i="${i}">
        <span class="n">${i + 1}</span>
        ${poster}
        <div class="meta">
          <div class="nm">${esc(jobPath(j))}</div>
          <div class="sub">
            <span class="who dim">${esc(jobLine(j))}</span>
            <span class="doingnow ${esc(j.state)}">${esc(j.note || "")}</span>
          </div>
          <div class="say">
            <span class="fill"></span>
            <span class="what">${jobSaid(j)}</span>
          </div>
          <button class="jobstop mini" data-stop="${esc(j.path)}"${
            canStop(j) ? "" : " disabled"
          }>${esc(t("batch.stopJob"))}</button>
        </div>
        ${
          batchRunning
            ? ""
            : `<button class="kill" data-kill="${esc(j.path)}" title="${esc(t("batch.drop"))}">×</button>`
        }
      </li>`;
    })
    .join("");
  // The fill behind each sentence is set from here rather than written into
  // the markup: a `style` attribute in markup is the one thing the window's
  // content policy turns off, and the property is not.
  batchJobs.forEach((j, i) => {
    const fill = el("batch-list").children[i]?.querySelector(".say .fill");
    if (fill) fill.style.width = `${Math.round(jobHow(j) * 100)}%`;
  });
  el("batch-list").scrollTop = listAt;
  paintBatchButtons();
}

/// The job this window is writing at this moment. Null between jobs, and in
/// the list window, where the queue is watched rather than run.
const runningJob = () =>
  batchRunning && exporting ? batchJobs.find((j) => j.state === "running") || null : null;

/// Carry what the 出力 screen is showing onto the card of the job it is
/// showing it for. True where any of it changed, which is when the card has
/// to be drawn again.
///
/// The tool drives that screen with nobody looking at it -- the queue is what
/// is on screen while it runs -- so everything the screen says about the job
/// in hand has to reach the one row that is about that job.
function followJob(job) {
  const was = [job.note, job.shot, job.now];
  // What the pass itself says it is writing, which is the sentence the output
  // screen would be showing. Said on the card rather than invented again
  // here: there is one true answer to "what is being written" and it is that
  // one -- and it is the answer for the passes that wrap a disc as much as
  // for the cuts.
  const said = el("out-state").textContent;
  if (said) job.note = said;
  // The frame on the stage, which through the cuts is the picture the encoder
  // is making. It is the one thing about the output this program is answerable
  // for -- every other frame is copied -- and there is no reason for somebody
  // watching a queue to see less of it than somebody watching one list. Held
  // on the row rather than read off the screen as the row is drawn, so that a
  // job that has run goes on showing the frame it ended on, the way the stage
  // itself holds that frame.
  if (stageSrc) job.shot = stageSrc;
  // And the recording that frame came out of. Left standing between two
  // recordings, because the gap is the width of one `await`; taken away when
  // the disc passes begin, because those read the written streams back rather
  // than anybody's recording, and a card still naming one would be naming a
  // file nothing is reading.
  // The row under the head rather than the row the reports are tagged with:
  // a join's reports all carry the first recording, and the head is in the
  // ninth of twelve. See `writingJoin`.
  if (writing) job.now = clipLabel(writingJoin && writingJoin.at ? writingJoin.at.clip : writing);
  else if (discSteps.some((s) => s.state === "running")) job.now = "";
  return job.note !== was[0] || job.shot !== was[1] || job.now !== was[2];
}

/// How far the run has got, onto the row whose job it is.
///
/// `since` is when the stretch that number is about began: the run itself
/// while the cuts are written, and each of the two passes a disc is finished
/// with while it is the one working. The bar starts again for each of them,
/// the way the output screen's own bar does -- a bar that sat full while the
/// image was still being written was saying the job was over.
function paintJobProgress(done, since) {
  const job = runningJob();
  if (!job) return;
  const moved = Math.round((job.done || 0) * 100) !== Math.round(done * 100);
  job.done = done;
  job.since = since;
  const changed = followJob(job);
  if (changed || moved) renderBatch();
}

function paintBatchButtons() {
  // A queue that is being written is not one to rearrange: the row order is
  // what the loop is walking. Adding is the exception, and is not on this
  // screen anyway -- see `batch_append`.
  const left = batchJobs.some((j) => j.state !== "done");
  el("batch-go").disabled = batchRunning || !left || exporting;
  // Never disabled while the queue runs: a stop has to be there the moment it
  // is wanted.
  el("batch-stop-all").disabled = !batchRunning;
  el("batch-add").disabled = batchRunning;
  el("batch-drop").disabled = batchRunning || !batchPicked.size;
  el("batch-more").disabled = batchRunning || !batchJobs.length;
  el("batch-clear-done").disabled = batchRunning || !batchJobs.some((j) => j.state === "done");
}

/// The little menu on 削除, which holds the two ways of doing it in bulk.
///
/// A `function` rather than a `const`, because `show` closes it and `show` is
/// declared a long way above this.
function showBatchMenu(on) {
  const menu = el("batch-menu");
  if (!menu) return;
  menu.hidden = !on;
  el("batch-more").setAttribute("aria-expanded", String(!!on));
  el("batch-more").classList.toggle("open", !!on);
}

/// Put a project in the queue, under the name its own file gives it.
///
/// The file is read here only to count the recordings: a row that said nothing
/// but a path would be a row nobody could tell from the one under it. Read
/// again when the job runs, so a project edited in between is written out as
/// it now stands.
async function addBatchJob(path, label = stemOf(path), born = newBorn(), from = "") {
  if (batchJobs.some((j) => j.path === path)) {
    sayHere(t("batch.already", { name: label }));
    return false;
  }
  let clipsIn = 0;
  try {
    const doc = JSON.parse(await invoke("read_project", { path }));
    clipsIn = Array.isArray(doc.clips) ? doc.clips.length : 0;
  } catch (e) {
    sayHere(t("project.cannotOpen", { name: nameOf(path), e }));
    return false;
  }
  // Appended by the backend rather than written from here: the tool may be
  // partway down the queue, and everything it has written about the rows
  // above has to survive a job being added below them.
  try {
    await invoke("batch_append", {
      jobs: [{ path, label, state: "waiting", note: t("batch.clips", { n: clipsIn }), born, ...(from && { from }) }],
    });
  } catch (e) {
    sayHere(t("batch.queueFailed", { e: String(e) }));
    return false;
  }
  // バッチ開始 can have been pressed since ジョブ追加 was (its picker holds no
  // window behind it, and several projects are added one after another): read
  // back whole then, the queue swapped the rows the walk holds for copies.
  // The job being written read 実行中 for good, and was written again by the
  // next run.
  if (batchRunning) await takeAdded();
  else await refreshQueue();
  return true;
}

const jobAt = (ev) => {
  const li = ev.target.closest("li[data-i]");
  return li ? batchJobs[Number(li.dataset.i)] : null;
};

/// Which rows are picked, settled the way the clip list settles it: plain for
/// this row alone, Ctrl for one more or one fewer, Shift for everything
/// between here and where the last plain press was.
/// Mark the picked rows on the rows that are already on screen.
///
/// Not a repaint of the list. A press that rebuilt the markup would be a press
/// that threw away the row it was on, and the second half of a double click
/// would land on a row that had not been there for the first half -- no
/// double click at all, as far as the window is concerned.
function paintPicked() {
  const rows = el("batch-list").children;
  for (let i = 0; i < rows.length; i += 1) {
    const job = batchJobs[i];
    rows[i].classList.toggle("picked", !!job && batchPicked.has(job.path));
  }
  // What can be done to the queue is mostly what can be done to the picking.
  paintBatchButtons();
}

function pickJob(job, ev) {
  const at = batchJobs.indexOf(job);
  if (ev.shiftKey && batchAnchor >= 0) {
    const [lo, hi] = [Math.min(batchAnchor, at), Math.max(batchAnchor, at)];
    batchPicked = new Set(batchJobs.slice(lo, hi + 1).map((j) => j.path));
  } else if (ev.ctrlKey || ev.metaKey) {
    if (batchPicked.has(job.path)) batchPicked.delete(job.path);
    else batchPicked.add(job.path);
    batchAnchor = at;
  } else {
    batchPicked = new Set([job.path]);
    batchAnchor = at;
  }
  paintPicked();
}

/// Picking rows and starting to carry them are the same press: which of the
/// two it was is settled by whether the pointer travels. A press on a row
/// that is already picked leaves the picking alone until the button comes
/// up -- collapsing to the one row on the way down would drop the other four
/// out of the drag before it began, which is the clip list's reason too.
el("batch-list").addEventListener("mousedown", (ev) => {
  if (ev.button !== 0) return;
  const job = jobAt(ev);
  // A press on the list where there is no row is a press on nothing, and
  // that is an answer rather than an accident -- the same answer the clip
  // list gives it, for the same reason: it is how twenty picked rows are let
  // go of without having to find one of them to click on. The right button is
  // left out here as it is there, since it opens a menu and a menu about
  // nothing is not worth unpicking rows for.
  if (!job) {
    if (!batchPicked.size) return;
    batchPicked.clear();
    batchAnchor = -1;
    paintPicked();
    return;
  }
  if (ev.target.closest("[data-stop]") || ev.target.closest("[data-kill]")) {
    jobHeld = true;
    return;
  }
  jobHeld = true;
  const plain = !ev.shiftKey && !ev.ctrlKey && !ev.metaKey;
  jobPress = {
    path: job.path,
    x: ev.clientX,
    y: ev.clientY,
    collapse: batchPicked.has(job.path) && plain,
  };
  if (!jobPress.collapse) pickJob(job, ev);
});

/// Let the queue be drawn again. After the click the release makes, which is
/// sent straight behind it.
function letJobGo() {
  if (!jobHeld) return;
  jobHeld = false;
  renderBatch();
}
window.addEventListener("mouseup", () => jobHeld && setTimeout(letJobGo, 0));
window.addEventListener("blur", letJobGo);

/// What a double click does to a clip is open it; what it does to a job is
/// open the project the job is, which is the same act one window further out.
/// Enter does it too, as it does there.
el("batch-list").addEventListener("dblclick", (ev) => {
  const job = jobAt(ev);
  if (!job) return;
  if (ev.target.closest("[data-stop]") || ev.target.closest("[data-kill]")) return;
  openJobProject();
});

el("batch-list").addEventListener("contextmenu", (ev) => {
  const job = jobAt(ev);
  if (!job) return;
  ev.preventDefault();
  // The menu is about what is picked, and a row nobody had picked becomes the
  // picking by being right-clicked. A row already in one is left alone:
  // collapsing five rows to the one under the pointer would leave the menu
  // doing its work to rows nobody asked it about.
  if (!batchPicked.has(job.path)) pickJob(job, {});
  openJobMenu(ev.clientX, ev.clientY);
});

/// ジョブ追加: the queue takes a copy of what was picked and runs the copy.
///
/// Same answer as バッチに登録's, and for the same reasons: a row pointing at
/// somebody's own file is a row that changes when they edit it and breaks
/// when they move it, and the file could not then be thrown away with the
/// row. What they picked is left exactly as it was.
///
/// The row is named after the file it was made from, which is also what a
/// second helping of the same project is recognised by where the job does not
/// say what file it was made from (`from`: one added by 0.9.21 or before, or
/// by the list window) -- the copy has a name of the queue's choosing and no
/// two copies ever share one, so the path cannot answer that question.
async function addPickedProject(path) {
  const label = stemOf(path);
  if (batchJobs.some((j) => (j.from ? j.from === path : j.label === label))) {
    sayHere(t("batch.already", { name: label }));
    return;
  }
  // The shares it names, asked about now, while somebody is at the window:
  // the run does not ask (see `runBatch`), and a question put up there held
  // a queue left to run overnight at that job until morning. A file that
  // cannot be read is left to `addBatchJob` to say so.
  let doc = null;
  try {
    doc = JSON.parse(await invoke("read_project", { path }));
  } catch {
    doc = null;
  }
  if (doc && !(await sharesAsked(doc))) return;
  let copy;
  try {
    copy = await invoke("queue_copy", { path });
  } catch (e) {
    sayHere(engineSays(String(e)));
    return;
  }
  // A copy of a file that turns out not to be a project is a copy of nothing:
  // `addBatchJob` has already said so, and the queue should not be left
  // holding it.
  if (!(await addBatchJob(copy, label, undefined, path))) await dropQueuedCopies([{ path: copy }]);
}

el("batch-add").addEventListener("click", async () => {
  const picked = await dialog.open({
    multiple: true,
    filters: [{ name: t("dialog.project"), extensions: [PROJECT_EXT] }],
  });
  if (!picked) return;
  for (const path of Array.isArray(picked) ? picked : [picked]) await addPickedProject(path);
});

/// The file the queue is to be given, written if it is not already there.
///
/// A job is a file: an unsaved list put in the queue would be a job that ran
/// whatever the file said at midnight rather than what is on screen now. So
/// the list becomes one -- written over its own file where it has one, and
/// otherwise written under a name worked out here.
///
/// Without a picker. The one question a save dialog asks is where, and at
/// this press there is only one answer worth having: with the output, or with
/// the recordings -- which is where the picker would have opened anyway. A
/// dialog whose answer is already known is a dialog that stands between the
/// button and the thing it is named after. Somebody who wants the project
/// somewhere else has 名前を付けて保存 for that, and it can be moved after.
///
/// Empty for a file that could not be written, which `writeProject` has
/// already said its own sentence about.
async function projectForQueue(still) {
  // Always a copy, in the queue's own folder. Never the project this window
  // has open, and never a file in the output folder.
  //
  // The queue owns what it runs. A row pointing at somebody's own project is
  // a row whose job changes when they edit that project and breaks when they
  // move it, and it could not be thrown away with the row; a `.scproj` nobody
  // asked for, left in the output folder after the job has run, is litter
  // with nothing to say when it should go. In the queue's folder the file is
  // the queue's, and goes when the job goes -- see `drop_temp_project`.
  //
  // Which is also why the copy does not become the project this window is
  // about. The title bar would then name a file in a folder nobody can find,
  // and 保存 would write there instead of over the project that is open, or
  // instead of asking for a name.
  //
  // **Registering counts as saving all the same.** The list goes on disc
  // either way, so a window still saying there is work to lose would be
  // wrong -- and it would be wrong about work somebody has just put where
  // they meant it to go. So the project that is open is written first where
  // there is one, the way 保存 writes it; and where there is none, the copy
  // is what there is to have been saved, and the `*` comes off for it.
  const gen = listGen;
  if (projectPath && dirty()) {
    enlistSave = projectPath;
    const wrote = await writeProject(projectPath);
    if (still()) enlistSave = "";
    if (!wrote) return "";
  }
  // Another list by now: it is not the one that was to go in the queue. Nor
  // is a press given up for a later one (`enlisting`).
  if (gen !== listGen || !still()) return "";
  const stem = projectPath ? stemOf(projectPath) : autoProjectStem();
  // The copy is this list's only while the queue still holds it. A job taken
  // out of the queue -- by hand, or by 出力済みのジョブを削除 -- deletes its
  // file, and the name is then free for the next one asked for: another list
  // window's, or a project added with ジョブ追加, of the same name. Written
  // over by this list, that job ran this list instead, and an unsaved list
  // that went into the queue under it (and whose window was then closed) was
  // gone.
  //
  // Nor is a name the queue holds proof of it: the name freed, and taken
  // again by the other window before this press, is in the queue as that
  // window's job. So the copy is this list's only while the queue still holds
  // the job this list added under it -- known by the stamp it was added with,
  // which nothing but adding a job gives. Not by what the file holds: a window
  // opened on the job with プロジェクトを開く and written back with
  // バッチを上書き leaves the same job, and this list registered again writes
  // over it as it always did (the list on screen is the one that goes in).
  if (tempProject) {
    await refreshQueue();
    if (!tempBorn || !batchJobs.some((j) => j.path === tempProject && j.born === tempBorn)) {
      tempProject = "";
    }
  }
  let path = tempProject;
  if (!path) {
    try {
      path = await invoke("queue_temp_path", { stem, ext: PROJECT_EXT });
    } catch (e) {
      sayHere(engineSays(String(e)));
      return "";
    }
  }
  // Told apart here: a list put down in the waits below takes `tempProject`
  // with it, and the copy of a job in the queue is not one to be thrown away.
  const taken = path !== tempProject;
  // What the copy holds, in the tick it is captured: see `writeProject`.
  const took = {};
  const n = clips.length;
  if (!(await putProject(path, true, true, took))) {
    // A name just taken (`queue_temp_path` makes the file to take it) goes
    // back: an empty project in the queue's folder is nobody's.
    if (taken) await dropQueuedCopies([{ path }]);
    return "";
  }
  // Given up for a later press in the waits of that write (`enlisting`).
  if (!still()) {
    if (taken) await dropQueuedCopies([{ path }]);
    return "";
  }
  // Written over a copy the queue may already hold: the tool keeps what its
  // card shows about a project until it hears the file has changed, and a
  // list registered again after more editing went on showing the recordings
  // it had the first time. See `touchQueuedJob`; nothing where it is not in
  // the queue.
  if (!taken) {
    await invoke("batch_touch", {
      path,
      note: t("batch.clips", { n: gen === listGen ? clips.length : n }),
    }).catch(() => {});
  }
  // Kept, so that a list registered twice is written to the one file and
  // refused as the duplicate it is, rather than piling up copies of itself.
  // A name just taken is a job still to be added, under a stamp of its own:
  // see `enlistList`.
  if (taken) tempBorn = newBorn();
  // Unless the list has been put down since: the job goes in, as pressed,
  // and neither the copy nor its being saved is the next list's.
  if (gen !== listGen) return path;
  tempProject = path;
  // An untitled list has no file of its own to have been written, and the
  // copy is what it now has instead. Where there was a project, `writeProject`
  // has already said as much.
  if (!projectPath) {
    savedShape = took.shape;
    retitleMain();
  }
  return path;
}

/// A press on バッチに登録 still on its way. A second one in that time -- a
/// double click -- found no copy made yet (`tempProject` is set only once the
/// file is written), made a second one under another name, and put the same
/// list in the queue twice.
///
/// When that press was, or 0. For `SAVE_LOST` at most: the project's own save
/// comes first, and on a share that has gone it never comes back, which left
/// the button dead for the session. The next press starts afresh, and the one
/// before it, should it come back after all, adds nothing (`still`).
let enlisting = 0;
/// The file that press is saving the project to first, while it is.
let enlistSave = "";

el("enlist-export").addEventListener("click", async () => {
  // What it is waiting for, where that is the project's own save: said to a
  // press in the wait, and once the wait is a second long.
  const line = el("out-state");
  const sayWait = () => {
    if (savingNow(savesOut)) line.textContent = t("batch.savingFirst", { name: nameOf(projectPath) });
  };
  if (savingNow([enlisting])) {
    sayWait();
    return;
  }
  const mine = (enlisting = Date.now());
  const was = line.textContent;
  const slow = setTimeout(() => enlisting === mine && sayWait(), 1000);
  const waiting = t("batch.savingFirst", { name: nameOf(projectPath) });
  retitleMain();
  try {
    await enlistList(() => enlisting === mine);
  } finally {
    clearTimeout(slow);
    if (enlisting === mine) {
      enlisting = 0;
      retitleMain();
      // Not left standing over a save that failed, which says so itself.
      if (line.textContent === waiting) line.textContent = was;
    }
  }
});

/// バッチに登録: put the list on screen into the queue, and open the tool
/// over it.
///
/// The tool is started because the press means the work is to be written this
/// way rather than now, and a queue with nothing over it is written by
/// nobody. One already running is the same request granted -- see
/// `open_batch_tool` -- and the tool picks the row up within a couple of
/// seconds of it landing; see `watchQueue`.
///
/// The queue is read back first because this window does not otherwise hold
/// it: without that, a list already in the queue would be reported as added
/// even though the backend refused it as a duplicate.
async function enlistList(still) {
  if (!clips.length) {
    sayHere(t("project.nothingToSave"));
    return;
  }
  // The same button, in a window that was opened out of the queue: what it
  // has open is a job, and the thing to do with an edited job is put it back.
  // While it is still that job: let go of, the list goes in as a job of its
  // own, as any other list does. See `holdingQueuedJob`.
  if (queuedJob && (await holdingQueuedJob())) {
    await overwriteQueuedJob();
    return;
  }
  const label = projectPath ? stemOf(projectPath) : autoProjectStem();
  trustListShares();
  const path = await projectForQueue(still);
  if (!path) return;
  await refreshQueue();
  // A copy made by this press, not one the queue already holds: see below.
  const fresh = !batchJobs.some((j) => j.path === path);
  // Under the stamp the copy will be known by on the next press. Not where
  // a later press has the list by now (`enlisting`).
  if (!still() || !(await addBatchJob(path, label, tempBorn))) {
    // A copy no job was added for is nobody's: the next press takes another
    // name (see `projectForQueue`), and this one was left in the queue's
    // folder for good. And an untitled list is not saved by it, whatever
    // `projectForQueue` took the `*` off for.
    if (fresh) {
      await dropQueuedCopies([{ path }]);
      // Of this list still, that is, and not of one opened since.
      if (tempProject === path) {
        tempProject = "";
        if (!projectPath) {
          savedShape = "";
          retitleMain();
        }
      }
    }
    return;
  }
  sayHere(t("batch.added", { name: label }));
  try {
    await invoke("open_batch_tool");
  } catch (e) {
    sayHere(engineSays(String(e)));
  }
}

/// バッチを上書き: write this list back into the job the window was opened on.
///
/// No queue to add to and no copy to make: the file is already a row of the
/// queue, and this is the one window that is allowed to write it. The tool is
/// told, because what it shows about a project -- how many recordings, the
/// picture off the first of them -- it read once and kept.
///
/// The row keeps its place and its state. A job already written that is
/// edited here does not go back to 待機 on its own: whether it is to be
/// written again is もう一度出力する, on the row, where it was before.
async function overwriteQueuedJob() {
  trustListShares();
  // What the file holds, in the tick it is captured: see `writeProject`.
  const took = {};
  const path = queuedJob;
  const gen = listGen;
  if (!(await putProject(path, true, false, took))) return;
  const sent = took.shape;
  await touchQueuedJob(path);
  // This list is now what is on disc, wherever the title bar is pointed.
  if (gen === listGen && projectPath === path) {
    savedShape = sent;
    retitleMain();
  }
  sayHere(t("batch.overwritten", { name: stemOf(path) }));
}

/// Whether the job this window was opened on is still in the queue as that
/// job, asked before its file is written over (保存, バッチを上書き).
///
/// The file is the queue's copy, and a job taken out of the queue takes it
/// with it: the name is then free for the next list registered under it, by
/// another window or with ジョブ追加. Written over by path, that job ran this
/// list instead, and an unsaved list whose window had closed was gone -- the
/// 52nd's two-list case, through the window opened on a job. So the job is
/// known by the stamp it had as this window opened (see `BatchJob::born`).
///
/// One no longer in the queue, or in it under another stamp, is let go of:
/// the window is an untitled list from here on, with its `*` up (the file it
/// came from is not its own any more), and its button is バッチに登録 again.
/// A queue that cannot be read this instant is taken as still holding it,
/// as before there was a question.
async function holdingQueuedJob() {
  if (!queuedJob) return false;
  if (!invoke) return true;
  let queue;
  try {
    queue = await invoke("batch_read");
  } catch {
    return true;
  }
  const jobs = queue && Array.isArray(queue.jobs) ? queue.jobs : [];
  const job = jobs.find((j) => j && j.path === queuedJob);
  const born = job && typeof job.born === "string" ? job.born : "";
  // A window that could not read the queue as it opened knows the job by
  // the first stamp it does read, so that a job taken out and another added
  // under the name after that is told apart all the same.
  if (job && queuedBorn === null) queuedBorn = born;
  if (job && born === queuedBorn) return true;
  if (projectPath === queuedJob) {
    projectPath = "";
    savedShape = "";
  }
  queuedJob = "";
  paintEnlistButton();
  retitleMain();
  return false;
}

/// Say that a queued project has been written over, where it was this
/// window's own job. Quiet about failing: the file is written either way, and
/// the worst of a queue that did not hear is a row saying how many recordings
/// the job held an hour ago.
async function touchQueuedJob(path) {
  if (!invoke || path !== queuedJob) return;
  try {
    // With the sentence the row was given when the job was added, said again
    // about the list as it now stands: it counts the recordings, and this is
    // the window that has just changed how many there are.
    await invoke("batch_touch", { path, note: t("batch.clips", { n: clips.length }) });
  } catch {
    /* the file is written, which is what the press was about */
  }
}

/// Move the picked rows, which is what the right button's menu offers and
/// what a short drag comes to.
///
/// One place at a time is the clip list's step, and for the same reason it is
/// written the same way: each picked row moves into the gap beside it unless
/// the row it would swap with is picked as well, so five rows carried up
/// together arrive still five rows together. A step bigger than the queue is
/// 先頭へ移動 and 末尾へ移動 -- the picked rows out and put back at the end
/// they were sent to, in the order they were in.
async function moveBatch(by) {
  if (batchRunning || !batchPicked.size) return;
  // The Shift-click and arrow-key anchor stays on the job it was on, as the
  // clip list's does -- see `followAnchor`. Moved with Ctrl+↑ a few times, it
  // was left on the place instead, and Shift+↓ then picked from a stranger.
  const anchored = batchJobs[batchAnchor];
  if (Math.abs(by) === 1) {
    const order = by < 0
      ? batchJobs.map((_, i) => i)
      : batchJobs.map((_, i) => batchJobs.length - 1 - i);
    let moved = false;
    for (const i of order) {
      const j = i + by;
      if (!batchPicked.has(batchJobs[i].path)) continue;
      if (j < 0 || j >= batchJobs.length || batchPicked.has(batchJobs[j].path)) continue;
      [batchJobs[i], batchJobs[j]] = [batchJobs[j], batchJobs[i]];
      moved = true;
    }
    if (!moved) return;
  } else {
    const held = pickedJobs();
    const rest = batchJobs.filter((j) => !batchPicked.has(j.path));
    batchJobs = by < 0 ? [...held, ...rest] : [...rest, ...held];
  }
  if (anchored) batchAnchor = batchJobs.indexOf(anchored);
  await saveQueue();
  renderBatch();
}

// --- the menu on the right button, and carrying a row -------------------
//
// Where a job goes in the queue is the one thing that is about *that* job
// rather than about the queue: adding and removing are on the bar, where they
// are about the queue as a whole. So it is on the row -- under the right
// button, and under the pointer that drags it.
//
// Both follow the clip list, which does the same two things to the same kind
// of row; see 並べ替え（ドラッグ）there. Plain mouse events rather than HTML5
// drag and drop, because Tauri takes the window's drags before the page sees
// them. What is carried is the picking, so the press that would pick one row
// may also be the start of carrying five.

const jobMenu = el("job-menu");

/// A declaration rather than a `const`, because `show` is above this and puts
/// the menu away.
function closeJobMenu() {
  if (jobMenu) jobMenu.hidden = true;
}

function openJobMenu(x, y) {
  const top = firstPicked();
  const bottom = lastPicked();
  // The two that are about one file rather than about a stretch of the queue.
  const one = onePicked();
  const look = (one && jobLook.get(one.path)) || {};
  // Moving is the loop's business while it runs: it walks the rows by place.
  el("job-top").disabled = batchRunning || top <= 0;
  el("job-up").disabled = batchRunning || top <= 0;
  el("job-down").disabled = batchRunning || bottom < 0 || bottom >= batchJobs.length - 1;
  el("job-bottom").disabled = batchRunning || bottom < 0 || bottom >= batchJobs.length - 1;
  // Only a job that has finished with this run has anything to put back, and
  // the one being written is not finished with it. Live for a picking with
  // any such row in it, and it is those rows it puts back.
  el("job-requeue").disabled = !pickedJobs().some(canRequeue);
  el("job-open").disabled = !one;
  // A project that writes beside its recordings has no folder of its own to
  // be opened at.
  el("job-folder").disabled = !one || !look.dir;
  el("job-remove").disabled = batchRunning || !batchPicked.size;
  showBatchMenu(false);
  jobMenu.style.left = `${x}px`;
  jobMenu.style.top = `${y}px`;
  jobMenu.hidden = false;
  // Measured once it is up and its labels are in it, and held inside the
  // window, the way the clip list's own menu is.
  const box = jobMenu.getBoundingClientRect();
  jobMenu.style.left = `${Math.max(0, Math.min(x, window.innerWidth - box.width - 2))}px`;
  jobMenu.style.top = `${Math.max(0, Math.min(y, window.innerHeight - box.height - 2))}px`;
}

el("job-up").addEventListener("click", () => {
  closeJobMenu();
  moveBatch(-1);
});
el("job-down").addEventListener("click", () => {
  closeJobMenu();
  moveBatch(1);
});
el("job-top").addEventListener("click", () => {
  closeJobMenu();
  moveBatch(-batchJobs.length);
});
el("job-bottom").addEventListener("click", () => {
  closeJobMenu();
  moveBatch(batchJobs.length);
});

/// もう一度出力する: put a job that is finished with this run back in the
/// queue as one that is not.
///
/// The one thing a queue could not do at all. A job that has been written
/// stays written -- which is what keeps a second run from writing it twice --
/// and the only way back was to take it out and put it in again, losing its
/// place. What it was told about the last run goes with it: a row that says
/// it is waiting should not also be saying how long it took.
el("job-requeue").addEventListener("click", async () => {
  closeJobMenu();
  const back = pickedJobs().filter(canRequeue);
  if (!back.length) return;
  for (const job of back) {
    queueWalked.delete(jobKey(job));
    job.state = "waiting";
    job.note = t("batch.waiting");
    job.began = undefined;
    job.spent = undefined;
    job.done = 0;
    job.since = undefined;
    // Including the frame the last run left on it, which was a picture of
    // work this row is no longer saying it has done.
    job.shot = undefined;
    job.now = undefined;
  }
  await saveQueue();
  renderBatch();
});

/// プロジェクトを開く: hand the job's file to a list window of its own.
async function openJobProject() {
  const job = onePicked();
  if (!job) return;
  try {
    await invoke("open_project_window", { path: job.path, queued: true });
  } catch (e) {
    sayHere(engineSays(String(e)));
  }
}
el("job-open").addEventListener("click", () => {
  closeJobMenu();
  openJobProject();
});

/// 出力先フォルダーを開く: the one question a finished queue leaves.
el("job-folder").addEventListener("click", async () => {
  closeJobMenu();
  const job = onePicked();
  const look = (job && jobLook.get(job.path)) || {};
  if (!look.dir) return;
  try {
    await invoke("show_folder", { path: look.dir });
  } catch (e) {
    sayHere(engineSays(String(e)));
  }
});

/// ジョブ削除, from under the pointer rather than from the bar.
el("job-remove").addEventListener("click", () => {
  closeJobMenu();
  dropPicked();
});

// A press anywhere else shuts it -- `mousedown`, because the press that
// opened it was a right button and a right button elsewhere is a click that
// never arrives.
window.addEventListener("mousedown", (ev) => {
  if (!ev.target.closest("#job-menu")) closeJobMenu();
});
window.addEventListener("wheel", closeJobMenu, true);
window.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") closeJobMenu();
});

/// Where the pointer would put the row: an index into `batchJobs` counted the
/// way an insertion is -- 0 above the first, `length` below the last. The
/// half-way line of a row is where it changes.
function jobDropAt(y) {
  const rows = el("batch-list").children;
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i].getBoundingClientRect();
    if (y < r.top + r.height / 2) return i;
  }
  return rows.length;
}

/// The carried rows dimmed, and a line where they would land.
function paintJobDrag() {
  const rows = el("batch-list").children;
  for (let i = 0; i < rows.length; i++) {
    const job = batchJobs[i];
    rows[i].classList.toggle("dragging", !!jobDrag && !!job && jobDrag.paths.has(job.path));
    rows[i].classList.toggle("dropbefore", !!jobDrag && jobDrag.at === i);
    rows[i].classList.toggle(
      "dropafter",
      !!jobDrag && jobDrag.at === rows.length && i === rows.length - 1
    );
  }
}

function clearJobDrag() {
  jobPress = null;
  if (!jobDrag) return;
  jobDrag = null;
  el("batch-list").classList.remove("reordering");
  paintJobDrag();
}

/// Take the carried rows out and put them back in at the drop, keeping the
/// order they were in. The index counted rows that are being carried, so what
/// it means once they are out is however many of the rows left were above it.
async function endJobDrag() {
  const { paths, at } = jobDrag;
  const held = batchJobs.filter((j) => paths.has(j.path));
  const rest = batchJobs.filter((j) => !paths.has(j.path));
  const above = batchJobs.slice(0, at).filter((j) => !paths.has(j.path)).length;
  clearJobDrag();
  if (!held.length) return;
  const was = batchJobs;
  // The anchor with the job it was on, as `moveBatch` keeps it.
  const anchored = batchJobs[batchAnchor];
  batchJobs = [...rest.slice(0, above), ...held, ...rest.slice(above)];
  if (anchored) batchAnchor = batchJobs.indexOf(anchored);
  // Put down where they were picked up: nothing to write, and nothing to
  // repaint that the drag's own classes have not already taken off.
  if (batchJobs.every((j, i) => j === was[i])) {
    paintJobDrag();
    return;
  }
  await saveQueue();
  renderBatch();
}

window.addEventListener("mousemove", (ev) => {
  if (!jobPress && !jobDrag) return;
  if (!jobDrag) {
    // Far enough that a click under an unsteady hand is still a click.
    if (Math.abs(ev.clientX - jobPress.x) + Math.abs(ev.clientY - jobPress.y) < 4) return;
    if (batchRunning) return;
    // What is carried is the picking, unless the press was on a row outside
    // it -- which cannot happen from here, the press having picked that row
    // on the way down, but is what the row under the pointer means.
    const held = batchPicked.has(jobPress.path) ? pickedJobs() : batchJobs.filter((j) => j.path === jobPress.path);
    jobDrag = {
      paths: new Set(held.map((j) => j.path)),
      at: batchJobs.findIndex((j) => j.path === jobPress.path),
    };
    el("batch-list").classList.add("reordering");
  }
  jobDrag.y = ev.clientY;
  jobDrag.at = jobDropAt(ev.clientY);
  paintJobDrag();
  jobEdge();
});

window.addEventListener("mouseup", () => {
  if (jobDrag) endJobDrag();
  // A press that never travelled: the picking it was holding open now settles
  // onto the one row, which is what a plain click has always meant.
  else if (jobPress && jobPress.collapse) {
    const job = batchJobs.find((j) => j.path === jobPress.path);
    if (job) pickJob(job, {});
  }
  jobPress = null;
});

// Escape puts it back, and so does the pointer leaving the window: neither
// should land a row somewhere unasked.
window.addEventListener(
  "keydown",
  (ev) => {
    if (!jobDrag || ev.key !== "Escape") return;
    ev.stopPropagation();
    clearJobDrag();
  },
  true
);
window.addEventListener("blur", () => clearJobDrag());

/// Reaching the ends of a long queue without letting go: while the pointer is
/// held near the top or bottom of the list, the list comes to it.
function jobEdge() {
  if (!jobDrag) return;
  const wrap = el("batch-list");
  const r = wrap.getBoundingClientRect();
  const EDGE = 28;
  const over = Math.min(jobDrag.y - (r.top + EDGE), 0) || Math.max(jobDrag.y - (r.bottom - EDGE), 0);
  if (!over) return;
  const was = wrap.scrollTop;
  wrap.scrollTop += Math.max(-EDGE, Math.min(EDGE, over)) * 0.5;
  if (wrap.scrollTop !== was) {
    jobDrag.at = jobDropAt(jobDrag.y);
    paintJobDrag();
  }
}

/// ジョブ削除: the picked rows, from the bar or from the row's own menu.
///
/// Nothing is picked afterwards, as nothing is selected in the clip list once
/// what was selected has been removed: the rows that answered to the pick are
/// gone, and putting the pick onto whichever row moved up into the gap would
/// be the program choosing one nobody pointed at.
async function dropPicked() {
  if (batchRunning || !batchPicked.size) return;
  const gone = pickedJobs();
  batchJobs = batchJobs.filter((j) => !batchPicked.has(j.path));
  batchPicked.clear();
  batchAnchor = -1;
  await saveQueue();
  renderBatch();
  await dropQueuedCopies(gone);
}

/// Jobs have left the queue for good: throw away the projects that were the
/// queue's own copies, and leave every other project alone.
///
/// Which is which is the backend's to say -- it is the folder the file is in,
/// see `drop_temp_project` -- so this hands over every path and reads nothing
/// back. Last, after the queue is written and the rows are gone: the removal
/// is what was asked for, and a file that will not go is no reason to keep a
/// row nobody wants.
async function dropQueuedCopies(gone) {
  for (const job of gone) {
    try {
      await invoke("drop_temp_project", { path: job.path });
    } catch {
      /* the row is out, which is what the press was about */
    }
  }
}
el("batch-drop").addEventListener("click", dropPicked);

el("batch-more").addEventListener("click", (ev) => {
  ev.stopPropagation();
  showBatchMenu(el("batch-menu").hidden);
});
// Anywhere else, and Escape, the way the menu in the other corner goes away.
window.addEventListener("click", () => showBatchMenu(false));
window.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") showBatchMenu(false);
});

/// 出力済みのジョブを削除: the rows that have nothing left to do.
///
/// No question asked, unlike すべて削除. What this takes out is the part of
/// the queue that has already happened, and the rows it leaves are exactly
/// the ones somebody would have been picking out one at a time.
el("batch-clear-done").addEventListener("click", async () => {
  showBatchMenu(false);
  // Nor under a run, as below: its rows are the walk's.
  if (batchRunning) return;
  const gone = batchJobs.filter((j) => j.state === "done");
  if (!gone.length) return;
  const anchored = batchJobs[batchAnchor];
  batchJobs = batchJobs.filter((j) => j.state !== "done");
  // The anchor with its job, as the row's × keeps it.
  batchAnchor = anchored ? batchJobs.indexOf(anchored) : -1;
  for (const path of [...batchPicked]) {
    if (!batchJobs.some((j) => j.path === path)) batchPicked.delete(path);
  }
  await saveQueue();
  renderBatch();
  sayHere(t("batch.clearedDone", { n: gone.length }));
  await dropQueuedCopies(gone);
});

/// すべて削除, which is asked about: the rows still waiting are work somebody
/// lined up, and there is no putting them back.
el("batch-clear-all").addEventListener("click", async () => {
  showBatchMenu(false);
  if (!batchJobs.length) return;
  const asked = new Set(batchJobs.map((j) => j.path));
  const go = await dialog.ask(t("batch.clearBody", { n: batchJobs.length }), {
    title: t("batch.clearTitle"),
    kind: "warning",
  });
  // Nor under a run started with the question up, whose rows these are now.
  if (!go || batchRunning) return;
  // The rows the question counted, and not one the list window has registered
  // since: it went too, and its copy with it, which can be all there is of an
  // untitled list.
  const gone = batchJobs.filter((j) => asked.has(j.path));
  batchJobs = batchJobs.filter((j) => !asked.has(j.path));
  batchPicked.clear();
  batchAnchor = -1;
  await saveQueue();
  renderBatch();
  await dropQueuedCopies(gone);
});

/// Start the tool, which is a second process of this same program.
///
/// From the menu rather than from a screen, because that is what it is: a
/// window of its own, opened the way a program is opened. Never two over one
/// queue; asked for by name like this, a tool that was already up is worth
/// saying so about, which is the whole of the difference between this caller
/// and バッチに登録.
async function openBatchTool() {
  try {
    sayHere(t((await invoke("open_batch_tool")) ? "batch.opened" : "batch.alreadyUp"));
  } catch (e) {
    sayHere(engineSays(String(e)));
  }
}

/// The answer 完了後 currently holds, said on the row that opens it, and the
/// tick beside whichever of the three it is.
function paintAfterMenu() {
  const now = el("menu-after-now");
  if (now) now.textContent = t(`batch.after${batchAfter[0].toUpperCase()}${batchAfter.slice(1)}`);
  for (const which of ["nothing", "sleep", "shutdown"]) {
    const item = el(`menu-after-${which}`);
    if (item) item.classList.toggle("on", batchAfter === which);
  }
}

/// Fold the three away or out. A `function` because opening the menu closes
/// this, and that happens above here.
function showAfterFold(on) {
  const head = el("menu-after");
  if (!head) return;
  head.classList.toggle("open", !!on);
  head.setAttribute("aria-expanded", String(!!on));
  el("menu-after-body").hidden = !on;
}

el("menu-after").addEventListener("click", (ev) => {
  // An item that opens rather than does: the menu stays up.
  ev.stopPropagation();
  showAfterFold(el("menu-after-body").hidden);
});

for (const which of ["nothing", "sleep", "shutdown"]) {
  el(`menu-after-${which}`).addEventListener("click", async () => {
    showMenu(false);
    batchAfter = which;
    paintAfterMenu();
    // A choice made while the countdown is already running is about the next
    // run, not this one: the queue it was going to act on is already empty.
    // Before the save, which can take longer than what is left of it.
    cancelAfter();
    await saveQueue();
  });
}

el("batch-go").addEventListener("click", runBatch);

/// すべて中止: this job and every job behind it.
el("batch-stop-all").addEventListener("click", () => {
  if (!batchRunning) return;
  batchStopped = true;
  // And the job under the head. Stopping the queue and letting the disc it
  // is halfway through finish would be a stop nobody asked for.
  abort = true;
  invoke("stop_verify").catch(() => {});
  // And a grown row being read again before the job's run (`restamp`), as
  // 出力中止 stops it: the job turned back only once that read was over.
  if (rereading) invoke("stop_batch", { lane: "walk" }).catch(() => {});
  // Said on the row it is about. The one being written takes a moment to
  // stop -- it finishes the recording in hand -- and a row that went on
  // saying what it was writing would look like one that had not been told.
  const now = batchJobs.find((j) => j.state === "running");
  if (now) now.note = t("batch.stopping");
  if (exporting) el("out-state").textContent = t("out.aborting");
  renderBatch();
});

/// A job called off on its own, from the row it is on.
///
/// The one being written stops the way 出力中止 stops it -- the recording in
/// hand is finished first, so nothing half-written is left behind -- and the
/// queue goes on to the next job. One whose turn has not come is simply
/// passed over when the loop reaches it. Either way the row says so, and the
/// job is waiting again at the next バッチ開始: calling a job off is about
/// this run, and deleting it is what the bar is for.
/// The × in a row's corner: take that job out of the queue. Only while
/// nothing is running -- the loop is walking these by place, and a row pulled
/// out from under it would shift the ones behind. Calling a job off is what
/// there is for a queue in flight, and that is the 中止 on the row.
el("batch-list").addEventListener("click", async (ev) => {
  const at = ev.target.closest("[data-kill]");
  if (!at || batchRunning) return;
  ev.stopPropagation();
  // By path: the queue can have been read again while the button was down.
  const job = batchJobs.find((j) => j.path === at.dataset.kill);
  if (!job) return;
  const anchored = batchJobs[batchAnchor];
  batchJobs = batchJobs.filter((j) => j !== job);
  batchAnchor = anchored ? batchJobs.indexOf(anchored) : -1;
  batchPicked.delete(job.path);
  await saveQueue();
  renderBatch();
  await dropQueuedCopies([job]);
});

el("batch-list").addEventListener("click", (ev) => {
  const at = ev.target.closest("[data-stop]");
  if (!at) return;
  ev.stopPropagation();
  const job = batchJobs.find((j) => j.path === at.dataset.stop);
  if (!job || !canStop(job)) return;
  // The same mark either way, because the loop takes it the same way: at the
  // next moment control comes back to it. `abort` is the other half, and only
  // for a job whose cut is already running -- it is what stops that, and it
  // is read by the pass rather than by the loop.
  const running = job.state === "running";
  job.state = "skipped";
  // Stopping, until it has: the job being written finishes the recording in
  // hand first, and the loop writes the final word when it comes back to it.
  job.note = t(running ? "batch.stopping" : "batch.jobStopped");
  if (running) {
    abort = true;
    invoke("stop_verify").catch(() => {});
    if (rereading) invoke("stop_batch", { lane: "walk" }).catch(() => {});
    if (exporting) el("out-state").textContent = t("out.aborting");
  }
  renderBatch();
});

/// Wait until the index lane has finished with every row of the list it has
/// just been handed.
///
/// `ready()` is what the output pass writes, and a row is only in it once it
/// has been read. Pressing 出力開始 the instant a project opens would write
/// whichever rows happened to be done -- which by hand is impossible to do,
/// because by hand there is a person waiting for the list to settle.
///
/// Or until the job is called off (`calledOff`): the queue goes on to the
/// next one, whose list takes the lane over (`loadProject`).
function listSettled(calledOff) {
  return new Promise((done) => {
    const tick = () => {
      if (batchStopped || calledOff()) return done();
      if (!clips.some((c) => c.state === "queued" || c.state === "indexing")) return done();
      setTimeout(tick, 250);
    };
    tick();
  });
}

/// `wait`, or nothing once the job is called off. Not `orStopped`: `abort` is
/// the last run's until the next one starts, and this is before it does.
async function orCalledOff(wait, calledOff) {
  let tick;
  const off = new Promise((r) => {
    tick = setInterval(() => (batchStopped || calledOff()) && r(), 50);
  });
  try {
    return await Promise.race([wait, off]);
  } finally {
    clearInterval(tick);
  }
}

/// Walk the queue.
///
/// Every job is attempted. One that fails is recorded as failed and the next
/// one starts: a queue left overnight is left because nobody is there to
/// answer a question, and a run that stopped at job two because job two's
/// folder was full would have wasted the night on the four behind it. Only
/// すべて中止 stops the walk; a row's own 中止 stops only that job.
async function runBatch() {
  if (batchRunning || exporting) return;
  await refreshQueue();
  if (!batchJobs.some((j) => j.state !== "done")) return;
  // The list on screen is about to be replaced, once per job. Asked once,
  // here, and never again while the queue runs.
  if (!(await askReplace(t("batch.replaceTitle"), t("batch.replaceBody")))) return;
  // A second press in those waits: two walks went over the one queue.
  if (batchRunning || exporting) return;
  cancelAfter();
  batchRunning = true;
  sayRunning();
  batchStopped = false;
  // The clock on the running row moves between progress reports, and there
  // are none at all while a project is opening. The frame and the sentence
  // are taken at the same beat: the stage moves on at the head of each
  // recording, which is a moment no report falls on.
  const ticking = setInterval(() => {
    if (!batchRunning) return;
    const job = runningJob();
    if (job) followJob(job);
    renderBatch();
  }, 1000);
  // The jobs an earlier run wrote, which this one passes over -- and which
  // the desktop is not told this run did. Kept by path: the rows are new
  // objects after every poll. Jobs added while it runs are this run's.
  // A job of those put back while it runs is this run's too.
  const doneBefore = new Set(batchJobs.filter((j) => j.state === "done").map((j) => j.path));
  const from = Date.now();
  for (const j of batchJobs) {
    if (j.state === "done") continue;
    j.state = "waiting";
    j.note = t("batch.waiting");
  }
  renderBatch();
  await saveQueue();
  try {
    await walkQueue();
  } catch (e) {
    // The walk itself, rather than a job in it: each job already answers for
    // its own failures. Caught all the same, so that the three lines below
    // run and the queue is written down as it actually stands -- a file left
    // saying a job was running would be a row nothing is doing anything about.
    sayHere(t("batch.threw", { e: String(e) }));
    for (const job of batchJobs) {
      if (job.state !== "running") continue;
      job.state = "error";
      job.note = t("batch.threw", { e: String(e) });
    }
  } finally {
    // Whatever happened in there, this window is not writing any more. The
    // two are together because a queue that said it was running with nothing
    // running is a queue whose バッチ開始 is switched off for good.
    batchRunning = false;
    jobInHand = null;
    queueWalked = new Set(batchJobs.map(jobKey));
    sayRunning();
    clearInterval(ticking);
  }
  show("batch");
  renderBatch();
  await saveQueue();
  // The machine is only put down over a queue that ran to the end. A queue
  // somebody stopped is a queue somebody is standing at -- and is not told
  // on the desktop that it has stopped, either.
  if (!batchStopped) {
    const ran = batchJobs.filter((j) => !doneBefore.has(j.path) || j.began >= from);
    const count = (state) => ran.filter((j) => j.state === state).length;
    const bad = count("error");
    tellDone(
      t("notify.batchTitle"),
      t("notify.batchBody", {
        done: count("done"),
        all: ran.length,
        failed: bad ? t("notify.failed", { n: bad }) : "",
      })
    );
    startAfter();
  }
}

/// Say on the desktop that a run is over. The backend leaves it unsaid where
/// this window is the one being looked at; see `notify_done`. Off in
/// 環境設定 for whoever would rather not be told.
function tellDone(title, body) {
  if (prefs.get("notifyDone") === false) return;
  invoke("notify_done", { title, body }).catch((e) => jlog(`notify: ${e}`));
}

/// The walk itself, one job after another. Split from the press above so
/// that the two lines that say the queue has stopped running are written
/// once, in a `finally`, rather than at every way out of it.
async function walkQueue() {
  // The first job waiting, looked for afresh each time: the array is replaced
  // whenever a job is added from the other window (`takeAdded`), and a job
  // above the one just written may have been put back by もう一度出力する --
  // walked by index, that one was left 待機 as the queue ended, and 完了後 put
  // the machine down over it. One called off from its own row before its turn
  // is not waiting, and keeps the note that click left on it.
  for (;;) {
    const job = batchJobs.find((j) => j.state === "waiting");
    if (!job) break;
    if (batchStopped) {
      job.state = "skipped";
      job.note = t("batch.skipped");
      continue;
    }
    jobInHand = job;
    job.state = "running";
    job.note = t("batch.opening");
    job.began = Date.now();
    job.done = 0;
    renderBatch();
    await saveQueue();
    // Called off from its own row while this was going on. The click sets the
    // state and the note; all that is left here is to take the hint at the
    // next moment control comes back, which is why it is asked after each of
    // the three waits below rather than once.
    const calledOff = () => job.state === "skipped";
    // **A job that throws is a job that failed, and nothing more than that.**
    // Every await below is over code written for somebody standing at the
    // window, where a mistake is a message and the next press puts it right.
    // There is nobody here, and an error let out of this loop would stop the
    // walk where it stood -- leaving the queue saying it was running, with
    // its one way to start another run switched off, until the tool was
    // killed. Which is the one thing this screen is for: the queue goes on.
    try {
      // Not asked about here: nobody need be at the window (the queue runs
      // overnight), and a question put up stopped the whole queue at this
      // job until it was answered. A job whose shares were never allowed --
      // a queue written by hand, or a host taken back out of 環境設定 since --
      // fails, and says which. `addPickedProject` asks when a job is added.
      let doc = null;
      // Nor waited for past the job's being called off, or for good: a folder
      // that has stopped answering held the queue at this job, and すべて中止
      // with it.
      let came = true;
      try {
        const asked = invoke("read_project", { path: job.path });
        came = await orCalledOff(inTime(asked), calledOff);
        if (came) doc = JSON.parse(await asked);
      } catch {
        doc = null;
      }
      const strange = doc ? unknownShares(doc) : [];
      if (!came) {
        const off = batchStopped || calledOff();
        job.state = off ? "skipped" : "error";
        job.note = t(!off ? "batch.cannotOpen" : batchStopped ? "batch.stoppedHere" : "batch.jobStopped");
      } else if (strange.length) {
        job.state = "error";
        job.note = t("batch.sharesUnknown", { hosts: strange.join(t("sep")) });
      } else if (!(await loadProject(job.path, doc))) {
        job.state = "error";
        job.note = t("batch.cannotOpen");
      } else if (calledOff()) {
        // The click's note said it was stopping. It has.
        job.note = t(batchStopped ? "batch.stoppedHere" : "batch.jobStopped");
      } else {
        job.note = t("batch.reading");
        renderBatch();
        await listSettled(calledOff);
        const list = ready();
        // The rows of the project that could not be read (a file gone, one
        // refused at open): left out of the run, and so not "done" -- marked
        // done, the job was the one "出力済みのジョブを削除" takes away, with
        // the only copy of those rows' cuts.
        const unread = clips.filter((c) => c.state === "error").length;
        if (calledOff()) {
          job.note = t(batchStopped ? "batch.stoppedHere" : "batch.jobStopped");
        } else if (batchStopped) {
          job.state = "skipped";
          job.note = t("batch.skipped");
        } else if (!list.length) {
          job.state = "error";
          job.note = t("batch.nothingReadable");
        } else {
          job.note = t("batch.writing");
          renderBatch();
          await runExport();
          // `runExport` turns back at the door onto the settings screen when
          // a disc has nowhere to be written. There is nobody on that screen
          // here, and this window is its queue.
          show("batch");
          // Called off, unless everything was written anyway: a join is one
          // file and runs to its end once started, and a job whose whole list
          // is written is done, whatever was pressed while it was -- saved as
          // waiting, it was written again by the next run of the queue.
          const allWritten = list.every((c) => c.out.state === "done");
          if ((calledOff() || abort) && !allWritten) {
            // Either this job was called off or the whole queue was; which of
            // them decides whether there is a next job.
            job.state = "skipped";
            job.note = t(batchStopped ? "batch.stoppedHere" : "batch.jobStopped");
          } else if (list.every((c) => c.out.state === "idle")) {
            // A run that never started: the guard above sent it back without
            // writing anything.
            job.state = "error";
            job.note = t("batch.refused");
          } else {
            // And a row of the list that the run's own weighing found moved
            // and could not read again (`restamp`): left out of the run, not
            // written, and no more "done" than one that was never read.
            const lost = list.filter((c) => c.state === "error" && c.out.state !== "error").length;
            const bad = list.filter((c) => c.out.state === "error").length + unread + lost;
            const good = list.filter((c) => c.out.state === "done").length;
            job.state = bad ? "error" : "done";
            job.note = bad
              ? t("batch.someFailed", { n: bad, all: list.length + unread })
              : t("batch.wrote", { n: good }) +
                (imageLeft ? t("sep") + t("out.imageFailed", { e: t("out.skipped") }) : "");
          }
        }
      }
    } catch (e) {
      job.state = "error";
      job.note = t("batch.threw", { e: String(e) });
      // And the pass it was thrown out of, if it was in one: what `runExport`
      // sets on its way in it clears on its way out, and an error between the
      // two leaves this window saying it is still writing -- which is a
      // window that will not start the next job. Put down here rather than
      // left to the next caller, the way the end of the pass puts them down.
      // `abort` is not among them: `runExport` clears it as it starts.
      exporting = false;
      // Back to what they were before the run, as the end of a pass leaves
      // them: lanes somebody had stood aside stay aside.
      paused = heldBeforeRun && !resumeAfterRun;
      runDir = null;
      runDisc = null;
      runFolder = null;
      writing = null;
      paintExportButton();
      pump();
      show("batch");
    }
    // Where its clock stops. Read back by the row from here on, so that a
    // finished job goes on saying how long it took rather than how long ago
    // it started.
    if (job.began) job.spent = (Date.now() - job.began) / 1000;
    jobInHand = null;
    renderBatch();
    // Written down as each job ends, and the jobs added while it ran are
    // taken at the same moment. Both halves of that are the file: the list
    // window appends to it, and this is where what it appended is noticed.
    await takeAdded();
  }
}

/// Put the queue down, and pick up any job the other window added while this
/// one was busy.
///
/// The rows in hand win for everything they are about -- they are what has
/// just been written -- and anything in the file this loop has never seen is
/// added to the end, which is where the other window put it.
async function takeAdded() {
  let queue = null;
  // Read again where the rows were written here meanwhile, as `refreshQueue`
  // leaves such a read alone: a job taken out as the run ended was still on
  // the file read before, and went back in as one never seen.
  let saves;
  do {
    // One that does not come back: the rows in hand, and the file another time.
    if (!(await queueWritten())) {
      queue = null;
      break;
    }
    saves = queueSaves;
    try {
      queue = await readQueue();
    } catch {
      queue = null;
    }
  } while (saves !== queueSaves);
  for (const j of (queue && queue.jobs) || []) {
    if (j && typeof j.path === "string") batchKnown.add(j.path);
  }
  const added = ((queue && queue.jobs) || [])
    .filter((j) => j && j.path && !batchJobs.some((mine) => mine.path === j.path))
    .map((j) => ({
      path: j.path,
      label: j.label || stemOf(j.path),
      state: "waiting",
      note: j.note || t("batch.waiting"),
      born: typeof j.born === "string" ? j.born : "",
      from: typeof j.from === "string" ? j.from : "",
    }));
  batchJobs = batchJobs.concat(added);
  if (added.length) renderBatch();
  await saveQueue();
}

/// The countdown to sleeping or shutting down.
///
/// A minute, and a button. Failures do not cancel it: 完了後 is an answer
/// about the queue finishing rather than about it succeeding, and a run that
/// wrote nine discs and failed the tenth is still a run somebody went to bed
/// over. What the failures get is the list, which is on screen when the
/// machine comes back.
///
/// A job added or put back since the run ended does: the machine went down
/// with it 待機中. One the run left behind -- called off from its row, which
/// the file has as 待機 -- does not (`queueWalked`).
function startAfter() {
  if (batchAfter === "nothing" || !invoke) return;
  const what = batchAfter;
  let left = 60;
  el("batch-countdown-row").hidden = false;
  const calledFor = () => {
    if (!batchRunning && !batchJobs.some((j) => j.state === "waiting" && !queueWalked.has(jobKey(j)))) return true;
    cancelAfter();
    if (!batchRunning) sayNote("batch.afterCancelled");
    return false;
  };
  const tick = async () => {
    if (!calledFor()) return;
    el("batch-countdown").textContent = t(
      what === "sleep" ? "batch.sleepIn" : "batch.shutdownIn",
      { s: left }
    );
    if (left <= 0) {
      // The file once more, for a job added since the last poll. キャンセル
      // pressed meanwhile takes the timer away.
      await Promise.race([refreshQueue(), new Promise((r) => setTimeout(r, 2000))]);
      if (!afterTimer || !calledFor()) return;
      cancelAfter();
      invoke("after_batch", { what }).catch((e) => sayNote("batch.afterFailed", { e: String(e) }));
      return;
    }
    left -= 1;
    afterTimer = setTimeout(tick, 1000);
  };
  tick();
}

function cancelAfter() {
  if (afterTimer) clearTimeout(afterTimer);
  afterTimer = null;
  el("batch-countdown-row").hidden = true;
}

el("batch-after-cancel").addEventListener("click", () => {
  cancelAfter();
  sayNote("batch.afterCancelled");
});

/// Which window this is, and what that window shows.
///
/// The tool is the same page as the list window because it needs the list and
/// the output screen to do the work -- it opens a project per job, the way a
/// person would. What it does not need is the two screens where a list is
/// built and settled: the answers on them belong to the project being run,
/// and a tool offering to change them would be offering to change something
/// it is about to read off a file. So they come off the bar.
///
/// And the other way round: the queue is the tool's, so its tab is off the
/// bar in the list window, which never shows it. What the list window does
/// with the queue it does from the output screen and the menu.
async function settleRole() {
  if (!invoke) return;
  try {
    batchRole = (await invoke("window_role")) || "main";
  } catch {
    batchRole = "main";
  }
  // And whether the project on the command line is a job out of the queue,
  // which is what プロジェクトを開く opens a window for. Before the project
  // itself is opened, so the button is right the first time it is painted.
  try {
    queuedJob = (await invoke("queued_job")) || "";
  } catch {
    queuedJob = "";
  }
  if (!isTool()) {
    await refreshQueue();
    // Off the file itself rather than `batchJobs`, which is as empty for a
    // queue that did not read as for one the job has already left: taken as
    // "could not be read", a window opened on a job taken out in the second
    // it took to start held whatever job was later added under that name.
    // One that has left is let go of at the first press (no stamp is
    // `false`).
    if (queuedJob) {
      queuedBorn = null;
      try {
        const queue = await invoke("batch_read");
        const jobs = queue && Array.isArray(queue.jobs) ? queue.jobs : [];
        const job = jobs.find((j) => j && j.path === queuedJob);
        queuedBorn = job ? (typeof job.born === "string" ? job.born : "") : false;
      } catch {
        queuedBorn = null;
      }
    }
    return;
  }
  // No tabs at all. The tool has two screens and never a choice between
  // them: the queue while it is idle, and what is being written while it is
  // not, which `runBatch` moves between on its own.
  for (const tab of document.querySelectorAll(".screens .tab")) tab.hidden = true;
  el("batch-bar").hidden = false;
  // The three that are the tool's own answer about the machine, and the rule
  // and the label that group them.
  el("menu-after").hidden = false;
  paintAfterMenu();
  // And no way to start an export by hand. The list it is holding is a job
  // out of the queue; writing it again from underneath the queue is not
  // something the one control up on the bar should have a rival for.
  el("run-export").hidden = true;
  // Nor has it a list to put in the queue: what it has open is a job out of
  // the queue already. Nor another tool to open, being one.
  el("enlist-export").hidden = true;
  el("menu-batch").hidden = true;
  el("open-batch").hidden = true;
  // Nor is there a project to save: what the tool opens it opens to write
  // out, and 保存 over the file it was handed is not something a queue should
  // be able to do on its own. The rules that group them go with them, or the
  // menu opens on two lines and two items.
  // The rule above them goes too, or the menu opens on a line. The one below
  // stays: it is what now separates 完了後 from the program's own items.
  for (const id of ["menu-new", "menu-open", "menu-save", "menu-save-as", "menu-sep-work"]) {
    if (el(id)) el(id).hidden = true;
  }
  show("batch");
  // The window was painted before this answer arrived, so whatever it put in
  // the title bar was the answer for the other kind of window.
  shownTitle = "";
  retitleMain();
  invoke("center_window");
  // Saying it is here, so a second tool is refused while this one runs. See
  // `batch_live`.
  invoke("batch_beat");
  setInterval(() => invoke("batch_beat"), 10000);
  await watchQueue();
  // Before the timer, so that a row left over from a tool that went away mid
  // job is mended once rather than found again on every poll.
  await takeBackInterrupted();
  setInterval(watchQueue, 2000);
}

// --- the program's own menu ----------------------------------------------
//
// One button in the corner and one item under it. It is not a menu bar and
// should not grow into one: everything about the *clips* is on the screens,
// and this is for the few things that are about the program.

const brand = el("brand");
const brandMenu = el("brand-menu");

function showMenu(on) {
  // Folded back each time, so that the menu opens on the same six lines it
  // opened on last time rather than on however it was left.
  showAfterFold(false);
  brandMenu.hidden = !on;
  brand.setAttribute("aria-expanded", String(!!on));
  brand.classList.toggle("open", !!on);
}

brand.addEventListener("click", (ev) => {
  ev.stopPropagation();
  showMenu(brandMenu.hidden);
});
// Anywhere else, and Escape: a menu left standing over the list is a menu
// that has to be dismissed before anything can be clicked, and the button
// that opened it is not always the one the eye goes back to.
window.addEventListener("click", () => showMenu(false));
window.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") showMenu(false);
});

// --- 環境設定 -------------------------------------------------------------
//
// Every control here takes effect as it is changed: there is no OK, and the
// button at the foot only puts the panel away. A preferences screen with an
// Apply is a screen you can leave in a state that is neither what you had
// nor what you asked for, and this one is reachable while a list is being
// worked on.
//
// Three of them reach further than this window. The language and the two the
// cut editor reads are sent on as an event, because that window has its own
// copy of everything and does not read the store again while it is up; the
// four the engine acts on are sent to the backend, which is where a plan is
// made and where the scratch files are written. See `prefs.js` and
// `prefs.rs`.

const prefsPanel = el("prefs");

/// Which group is on screen. Kept for the life of the window rather than
/// stored: somebody who came back to the panel twice in a minute came back
/// for the same group, and somebody who starts the program again is starting
/// again.
let prefsPane = "view";

/// Put one group up and the rest away.
///
/// The list on the left is a tab list, so exactly one of its names is the
/// one that can be tabbed to -- the arrow keys are what walks the rest. See
/// the handler below.
function showPane(which) {
  prefsPane = which;
  for (const tab of document.querySelectorAll(".pref-tab")) {
    const on = tab.dataset.pane === which;
    tab.classList.toggle("active", on);
    tab.setAttribute("aria-selected", on ? "true" : "false");
    tab.tabIndex = on ? 0 : -1;
    el(`pref-pane-${tab.dataset.pane}`).hidden = !on;
  }
}

for (const tab of document.querySelectorAll(".pref-tab")) {
  tab.addEventListener("click", () => showPane(tab.dataset.pane));
}

/// The arrow keys walk the list, Home and End go to its ends. What a list of
/// tabs is expected to answer to, and the reason only the selected one is in
/// the tab order.
el("prefs").querySelector(".pref-tabs").addEventListener("keydown", (ev) => {
  const tabs = [...document.querySelectorAll(".pref-tab")];
  const at = tabs.findIndex((t) => t.dataset.pane === prefsPane);
  const to = {
    ArrowDown: at + 1,
    ArrowRight: at + 1,
    ArrowUp: at - 1,
    ArrowLeft: at - 1,
    Home: 0,
    End: tabs.length - 1,
  }[ev.key];
  if (to === undefined) return;
  ev.preventDefault();
  const next = tabs[clamp(to, 0, tabs.length - 1)];
  showPane(next.dataset.pane);
  next.focus();
});

/// Put the store on screen. Called on opening rather than once at startup:
/// nothing else writes these, but a panel that paints itself is a panel that
/// cannot be caught showing yesterday's answer.
function paintPrefs() {
  el("pref-lang").value = preference();
  el("pref-counter").checked = !!prefs.get("counter");
  el("pref-meter").checked = prefs.get("meter") !== false;
  el("pref-wave").checked = prefs.get("waveform") === true;
  el("pref-marks").checked = prefs.get("pictureMarks") !== false;
  el("pref-subs").checked = !!prefs.get("subsOn");
  for (const [id, name] of PAGE_STEPS.concat(RUN_LENGTHS)) {
    el(id).value = String(prefs.get(name));
    el(`${id}-unit`).value = String(prefs.get(`${name}Unit`));
    paintStepUnit(id, prefs.get(`${name}Unit`));
  }
  el("pref-quiet-level").value = String(prefs.get("quietLevel"));
  el("pref-sidecar").value = String(prefs.get("sidecarPriority"));
  el("pref-cm-keyframes").checked = prefs.get("cmKeyframes") !== false;
  el("pref-cm-inserts").checked = prefs.get("cmInserts") === true;
  el("pref-blank-shades").value = String(prefs.get("blankShades") || "both");
  el("pref-blank-unit").value = blankUnit();
  paintBlankLevels();
  el("pref-flat-mark-at").value = String(prefs.get("flatMarkAt") || "after");
  el("pref-blank-keyframes").checked = prefs.get("blankKeyframes") !== false;
  el("pref-quiet-keyframes").checked = prefs.get("quietKeyframes") !== false;
  el("pref-quiet-overwrite").checked = !!prefs.get("quietOverwrite");
  el("pref-prefix").value = String(prefs.get("outPrefix") ?? "");
  el("pref-number").checked = !!prefs.get("outNumber");
  el("pref-digits").value = String(Number(prefs.get("outDigits")) || 2);
  el("pref-data-broadcast").checked = prefs.get("dataBroadcast") !== false;
  el("pref-chapters").checked = prefs.get("chapters") !== false;
  el("pref-verify").checked = prefs.get("verify") === true;
  el("pref-notify-done").checked = prefs.get("notifyDone") !== false;
  paintUpdatePrefs();
  el("pref-keep-output").checked = !!prefs.get("keepOutput");
  el("pref-clean-joins").checked = !!prefs.get("cleanJoins");
  el("pref-proxy").checked = !!prefs.get("proxy");
  el("pref-proxy-width").value = String(Number(prefs.get("proxyWidth")) || 0);
  el("pref-ffmpeg-log").value = String(Number(prefs.get("ffmpegLog")) || 0);
  el("pref-audio-fade").value = String(Number(prefs.get("audioFade")) || 0);
  paintCacheDir();
  paintKeptOutput();
  paintProxyWidth();
  paintPrefDigits();
}

/// The digits, only while a number is being put on at all. Hidden rather than
/// greyed, which is what the proxy's width does one group along: these are
/// rows of their own here, and a row that is not an answer to anything is a
/// row to read past.
function paintPrefDigits() {
  el("row-pref-digits").hidden = !prefs.get("outNumber");
}

/// The width only means anything while a proxy is being built at all.
function paintProxyWidth() {
  el("row-pref-proxy-width").hidden = !prefs.get("proxy");
}

function paintCacheDir() {
  const dir = String(prefs.get("cacheDir") || "");
  const field = el("pref-cache-dir");
  field.value = dir;
  field.placeholder = cacheHome || t("prefs.cacheDirDefault");
}

/// What a restart would put back, for the line under the preference. The
/// folder alone: it is the setting somebody would be surprised to inherit,
/// and the rest of them are on the screen the panel is standing over.
function paintKeptOutput() {
  const kept = prefs.get("output");
  const line = el("pref-keep-what");
  if (!kept || typeof kept !== "object") {
    line.textContent = t("prefs.keepNone");
    return;
  }
  line.textContent = t("prefs.keepWhat", { what: kept.dir || t("prefs.keepBeside") });
}

function showPrefs(on) {
  prefsPanel.hidden = !on;
  if (!on) return;
  showPane(prefsPane);
  paintPrefs();
  // What is actually on disk, which only the other side can say. Asked on
  // every opening because a pass that ran while the panel was shut has added
  // to it.
  paintCacheUse();
}

el("menu-batch").addEventListener("click", () => {
  showMenu(false);
  openBatchTool();
});
el("open-batch").addEventListener("click", () => {
  showMenu(false);
  openBatchTool();
});
el("menu-prefs").addEventListener("click", () => {
  showMenu(false);
  showPrefs(true);
});
el("prefs-close").addEventListener("click", () => showPrefs(false));
// The dark ground behind the panel, but not the panel itself -- and a press
// that began on the ground too: text selected in one of the fields, the
// pointer let go past the panel's edge, is a click on the ground as well.
let prefsPressedOut = false;
prefsPanel.addEventListener("mousedown", (ev) => {
  prefsPressedOut = ev.target === prefsPanel;
});
prefsPanel.addEventListener("click", (ev) => {
  if (ev.target === prefsPanel && prefsPressedOut) showPrefs(false);
});
window.addEventListener("keydown", (ev) => {
  // Not the Esc that drops a conversion in the name prefix field.
  if (ev.isComposing || ev.keyCode === 229) return;
  if (ev.key === "Escape" && !prefsPanel.hidden) showPrefs(false);
});

el("pref-lang").addEventListener("change", async (ev) => {
  setLang(ev.target.value);
  // Going back to "follow the machine" has to ask the machine again, and the
  // webview's own answer is not it: WebKitGTK reports the browser's idea of
  // a preferred language, which on a Japanese desktop is still en-US. Same
  // correction as at startup, and for the same reason.
  await confirmWithOs(invoke);
  await tellBackend(invoke);
  // The cut editor is a window of its own with its own copy of the
  // catalogue, and it does not read the store again while it is up.
  // The language it resolved to, not the preference: "auto" is answered
  // from the webview's own idea of the machine, and this window may already
  // have been corrected by the backend's.
  if (emit) emit("lang-changed", currentLang());
  // The panel is standing open in the language it was opened in: the static
  // markup has been redrawn by `setLang`, and these are the lines that are
  // written rather than marked up.
  paintKeptOutput();
  paintCacheUse();
});

/// Tell the cut editor. It reads the store when it opens, so this is only
/// for one that is already up -- and the editor decides for itself what it
/// can act on without being reopened.
function tellEditorPrefs() {
  if (emit) {
    emit("prefs-changed", {
      counter: !!prefs.get("counter"),
      meter: prefs.get("meter") !== false,
      pictureMarks: prefs.get("pictureMarks") !== false,
      waveform: prefs.get("waveform") === true,
      subsOn: !!prefs.get("subsOn"),
      // Not for the editor to store -- both windows read the one store -- but
      // to tell it that the line in its menu is now naming the wrong pass.
      blankShades: String(prefs.get("blankShades") || "both"),
      // ...and that the band under its timeline now ends a picture earlier
      // or later than it was drawn.
      flatMarkAt: String(prefs.get("flatMarkAt") || "after"),
    });
  }
}

el("pref-counter").addEventListener("change", (ev) => {
  prefs.set("counter", ev.target.checked);
  tellEditorPrefs();
});
el("pref-meter").addEventListener("change", (ev) => {
  prefs.set("meter", ev.target.checked);
  tellEditorPrefs();
});
// The backend is told as well: it outlines the sound in the pictures pass
// only while this is on.
el("pref-wave").addEventListener("change", (ev) => {
  prefs.set("waveform", ev.target.checked);
  tellEditorPrefs();
  pushPrefs();
});
el("pref-marks").addEventListener("change", (ev) => {
  prefs.set("pictureMarks", ev.target.checked);
  tellEditorPrefs();
});
el("pref-subs").addEventListener("change", (ev) => {
  prefs.set("subsOn", ev.target.checked);
  tellEditorPrefs();
});

// How the cut editor answers to the keyboard, and what it does with the mark
// files beside a recording. Nothing to tell that window: both windows are the
// same origin, so it reads these out of the store at the keystroke that needs
// them, and a change here is in force at the next one.
//
// Each of the four is a number and the unit it is counted in, and the pair is
// one answer: 15 is half a second, or the whole timeline going past in seven,
// depending on what stands beside it.
const PAGE_STEPS = [
  ["pref-page-step", "pageStep"],
  ["pref-page-step-shift", "pageStepShift"],
  ["pref-page-step-ctrl", "pageStepCtrl"],
  ["pref-page-step-shift-ctrl", "pageStepShiftCtrl"],
];

/// The two lengths the flat detections judge by, which are the same kind of
/// answer as a step: a number and the unit it is counted in. Handled by the
/// same code below, and listed apart because they are not about the keyboard.
const RUN_LENGTHS = [
  ["pref-blank-run", "blankRun"],
  ["pref-quiet-run", "quietRun"],
];

/// Whether this unit is counted in whole things. Pictures are: half a picture
/// is not a step. A percent is not, being a speed rather than an amount --
/// half a percent a second is a crawl, and somebody watching for a join
/// wants it.
const wholeStep = (unit) => unit === "frame";

/// Fit the field to what it is now counting: whole numbers for pictures,
/// tenths for seconds and for a speed, and nothing over 100 where the number
/// is a share of something.
function paintStepUnit(id, unit) {
  const box = el(id);
  box.step = wholeStep(unit) ? "1" : "0.1";
  if (unit === "pct") box.max = "100";
  else box.removeAttribute("max");
}

/// What a typed number comes to for the unit beside it. Rounded where the
/// unit is counted in whole things, and held at nothing below zero.
const stepValue = (n, unit) => {
  const at = wholeStep(unit) ? Math.round(n) : n;
  return unit === "pct" ? Math.min(at, 100) : at;
};

// A field emptied or typed full of something that is not a number keeps the
// answer it had, and says so by putting it back: a step of NaN is a key that
// silently stops working.
for (const [id, name] of PAGE_STEPS.concat(RUN_LENGTHS)) {
  el(id).addEventListener("change", (ev) => {
    const typed = Number(ev.target.value);
    const kept =
      ev.target.value.trim() !== "" && isFinite(typed) && typed >= 0
        ? stepValue(typed, prefs.get(`${name}Unit`))
        : prefs.get(name);
    const moved = kept !== prefs.get(name);
    prefs.set(name, kept);
    ev.target.value = String(kept);
    if (moved) forgetRun(name);
  });
  // Changing the unit does not convert the number: 15 seconds is not 15
  // percent of anything, and a program that answered a unit change by
  // rewriting the number would be answering a question nobody asked. What it
  // does do is put the number into the shape the new unit is counted in.
  el(`${id}-unit`).addEventListener("change", (ev) => {
    const unit = ev.target.value;
    prefs.set(`${name}Unit`, unit);
    paintStepUnit(id, unit);
    const at = stepValue(Number(prefs.get(name)) || 0, unit);
    prefs.set(name, at);
    el(id).value = String(at);
    forgetRun(name);
  });
}

/// A detection's minimum length changed: the answers the rows hold were
/// found under the old one. The page steps are not answers to anything.
function forgetRun(name) {
  if (name === "blankRun") forgetBlank();
  else if (name === "quietRun") forgetQuiet();
}

el("pref-sidecar").addEventListener("change", (ev) => {
  prefs.set("sidecarPriority", ev.target.value);
});

// A level rather than a length, so it is one field and no unit. Held to the
// range the field says: a number typed outside it, or nothing at all, keeps
// the answer that was there.
el("pref-quiet-level").addEventListener("change", (ev) => {
  const typed = Number(ev.target.value);
  const kept =
    ev.target.value.trim() !== "" && isFinite(typed) && typed <= 0 && typed >= -90
      ? Math.round(typed)
      : prefs.get("quietLevel");
  const moved = kept !== prefs.get("quietLevel");
  prefs.set("quietLevel", kept);
  ev.target.value = String(kept);
  if (moved) forgetQuiet();
});

el("pref-cm-keyframes").addEventListener("change", (ev) => {
  prefs.set("cmKeyframes", ev.target.checked);
});

// Which shades the pictures pass looks for, and whether each of the two
// detections puts its marks down. The shades are a question for the pass
// itself -- a detection saved for black alone is a black detection -- so a
// row that has already been read is read again when this changes; that falls
// out of the cache being asked with the shades in it.
el("pref-cm-inserts").addEventListener("change", (ev) => {
  prefs.set("cmInserts", ev.target.checked);
  // Part of what the editor's 検出 asks, so its button may no longer be
  // asking something already answered.
  tellEditorPrefs();
});
el("pref-flat-mark-at").addEventListener("change", (ev) => {
  prefs.set("flatMarkAt", ev.target.value);
  tellEditorPrefs();
});
/// What the rows are showing about their flat pictures is an answer to a
/// question that has just been withdrawn.
///
/// Forgotten and asked again of the cache with what is now in force. Some of
/// those asks come back with the same answer -- a pass that looked for both
/// shades answers for either on its own -- and some read the recording again,
/// which is the honest outcome: a threshold changes where a fade is *called*
/// black, and that is the frame a mark goes on.
///
/// A row whose pass is booked or running is left where it is. That one is
/// about to write its own answer.
function forgetBlank() {
  forgetFlat("blank");
}

/// The same for the sound: its length and its level are the question its
/// answer was to.
function forgetQuiet() {
  forgetFlat("quiet");
}

function forgetFlat(which) {
  for (const c of clips) {
    const owed = c[`${which}State`];
    if (owed === "queued" || owed === "running") forgetBooked(c, which);
    // A row with no answer may have one now: settings put back to what they
    // were a change ago are a question the cache has answered, and a row
    // left saying nothing offered the pass again while the editor, reading
    // the same cache, greyed it.
    if (owed === "none") restoreFlat(c, which);
    if (c[`${which}State`] !== "done") continue;
    forgetFlatRow(c, which);
    paintRow(c);
    restoreFlat(c);
  }
  paintButtons();
  paintProps();
}

/// One row's half of that, for a row the list did not hold when the question
/// changed. See `restoreRemoved`.
function forgetFlatRow(c, which) {
  c[`${which}State`] = "none";
  c[`${which}Found`] = null;
  c[`${which}Phase`] = "";
  c[`${which}Source`] = null;
}

el("pref-blank-shades").addEventListener("change", (ev) => {
  prefs.set("blankShades", ev.target.value);
  // What this window offers, and what the editor's menu offers: both name
  // the pass, and the pass has just been told to look for something else.
  paintBlankLabels();
  tellEditorPrefs();
  forgetBlank();
});

/// How dark is black, how bright is white, and how much of the picture has to
/// be one of them. Percentages on screen and fractions in the engine.
///
/// Each has a floor and a ceiling it is held inside, and an empty field or a
/// word typed into one keeps the answer it had -- the same bargain the step
/// fields make, and for the same reason: a threshold of NaN is a detection
/// that silently finds nothing.
const BLANK_LEVELS = [
  ["pref-blank-black", "blankBlack", 0, 100],
  ["pref-blank-white", "blankWhite", 0, 100],
  ["pref-blank-coverage", "blankCoverage", 1, 100],
];

/// Whether the two levels are being typed as eight-bit luma rather than as
/// percent. The coverage is a share of the picture and stays in percent.
const blankUnit = () => (prefs.get("blankLevelUnit") === "value" ? "value" : "percent");
const LEVEL_UNIT = ["blankBlack", "blankWhite"];

/// Percent of the way from black to white, to the eight-bit value it comes
/// to, and back. Broadcast black is 16 and white 235, as the engine measures
/// every depth, and the engine drops the fraction the way this does
/// (`Luma::level`): 4% is 24 there and here, and 99% is 232.
const levelOf = (p) => Math.floor(16 + (p * 219) / 100 + 1e-6);
const percentOf = (v) => ((v - 16) * 100) / 219;

/// Fill the three fields, in the unit each is shown in.
function paintBlankLevels() {
  const value = blankUnit() === "value";
  for (const [id, name] of BLANK_LEVELS) {
    const p = Number(prefs.get(name));
    const level = LEVEL_UNIT.includes(name) && value;
    el(id).value = String(level ? levelOf(p) : Math.round(p * 10) / 10);
    el(id).min = level ? "16" : name === "blankCoverage" ? "1" : "0";
    el(id).max = level ? "235" : "100";
    const unit = el(`${id}-unit`);
    if (unit) unit.textContent = level ? "" : "%";
  }
}

el("pref-blank-unit").addEventListener("change", (ev) => {
  prefs.set("blankLevelUnit", ev.target.value === "value" ? "value" : "percent");
  // The same levels, shown the other way: nothing is detected differently,
  // so the saved detections still answer.
  paintBlankLevels();
});

for (const [id, name, lo, hi] of BLANK_LEVELS) {
  el(id).addEventListener("change", (ev) => {
    const typed = Number(ev.target.value);
    const level = LEVEL_UNIT.includes(name) && blankUnit() === "value";
    const ok = ev.target.value.trim() !== "" && isFinite(typed);
    const kept = !ok
      ? prefs.get(name)
      : level
        ? percentOf(Math.min(235, Math.max(16, Math.round(typed))))
        : Math.min(hi, Math.max(lo, Math.round(typed)));
    const moved = Math.abs(kept - Number(prefs.get(name))) > 1e-9;
    prefs.set(name, kept);
    paintBlankLevels();
    if (moved) forgetBlank();
  });
}

el("pref-blank-keyframes").addEventListener("change", (ev) => {
  prefs.set("blankKeyframes", ev.target.checked);
});

el("pref-quiet-keyframes").addEventListener("change", (ev) => {
  prefs.set("quietKeyframes", ev.target.checked);
});

el("pref-quiet-overwrite").addEventListener("change", (ev) => {
  prefs.set("quietOverwrite", ev.target.checked);
});

// What a cut is called. Written into the settings in force as well as into
// the store: this panel's answers take effect as they are given, and a default
// that would only be seen at the next start is no answer at all to "what is
// this run going to be called". The field on the output settings screen is
// still free to disagree afterwards -- that one is about this project.
el("pref-prefix").addEventListener("input", (ev) => {
  prefs.set("outPrefix", ev.target.value);
  settings.prefix = ev.target.value;
  showSettings();
  touch();
});
el("pref-number").addEventListener("change", (ev) => {
  prefs.set("outNumber", ev.target.checked);
  settings.number = ev.target.checked;
  paintPrefDigits();
  showSettings();
  touch();
});
el("pref-digits").addEventListener("change", (ev) => {
  const digits = Number(ev.target.value) || 2;
  prefs.set("outDigits", digits);
  settings.digits = String(digits);
  showSettings();
  touch();
});

// What a cut carries. Unlike the three above it has no second home on the
// output settings screen, so there is nothing to write it into: the next run
// reads it from here. See `prefs.dataBroadcast`.
el("pref-data-broadcast").addEventListener("change", (ev) => {
  prefs.set("dataBroadcast", ev.target.checked);
});

// The same: read by the next run. See `prefs.chapters`.
el("pref-chapters").addEventListener("change", (ev) => {
  prefs.set("chapters", ev.target.checked);
});

// Whether each file is read back once it is written. Here rather than among
// the output settings: it is not an answer about what a list becomes but
// about how far this machine's written files are to be trusted, and a check
// that had to be ticked again on every list would be one left unticked.
// The next run reads it from here. See `verifyWritten`.
el("pref-verify").addEventListener("change", (ev) => {
  prefs.set("verify", ev.target.checked);
});

el("pref-notify-done").addEventListener("change", (ev) => {
  prefs.set("notifyDone", ev.target.checked);
});

el("pref-keep-output").addEventListener("change", (ev) => {
  prefs.set("keepOutput", ev.target.checked);
  // Turning it on settles what is to be carried at the moment it is turned
  // on, rather than at the next change to a setting: the answer somebody has
  // in front of them is the one they mean.
  if (ev.target.checked) rememberOutput();
});

el("pref-forget-output").addEventListener("click", () => {
  for (const key of Object.keys(SETTING_DEFAULTS)) settings[key] = SETTING_DEFAULTS[key];
  presetPicked = null;
  // The program's defaults for everything except what a cut is named, where
  // 環境設定 is the default: it is on this very panel, and a button that put
  // `cut_` back over the answer two rows above it would be arguing.
  applyNameDefaults();
  // The defaults are what nobody has answered, here as at the start: a list
  // put back to them has no output of its own to write down.
  outputSettled = false;
  filledIn = null;
  // Nor are the file's settings this version does not read: they were part
  // of the answer just put back, and settling again brought them back.
  settingsAsSaved = null;
  // Which writes the defaults back over what was being carried: from here on
  // that is what a restart restores, because it is what is now in force.
  showSettings();
  touch();
  sayNote("prefs.forgetOutput");
});

/// The four the engine acts on. Sent as a set rather than one at a time --
/// there is one command and it takes all of them -- and the folder is the
/// only one that can be refused, so it is the only one with anything to say
/// back.
async function pushPrefs() {
  const failed = await prefs.tellBackend(invoke);
  if (failed) sayNote("prefs.cacheDirFailed", { e: failed });
  return !failed;
}

el("pref-clean-joins").addEventListener("change", async (ev) => {
  prefs.set("cleanJoins", ev.target.checked);
  await pushPrefs();
});
el("pref-proxy").addEventListener("change", async (ev) => {
  prefs.set("proxy", ev.target.checked);
  paintProxyWidth();
  await pushPrefs();
});
el("pref-proxy-width").addEventListener("change", async (ev) => {
  prefs.set("proxyWidth", Number(ev.target.value) || 0);
  await pushPrefs();
});
// Seconds, and the engine is told: it is the side that writes the sound.
// A field emptied or filled with something that is not a length keeps the
// answer it had and puts it back, the same as the step fields above.
el("pref-audio-fade").addEventListener("change", async (ev) => {
  const secs = Number(ev.target.value);
  const kept =
    ev.target.value.trim() !== "" && isFinite(secs) && secs >= 0 ? Math.min(secs, 10) : prefs.get("audioFade");
  prefs.set("audioFade", kept);
  ev.target.value = String(kept);
  await pushPrefs();
});

el("pref-ffmpeg-log").addEventListener("change", async (ev) => {
  prefs.set("ffmpegLog", Number(ev.target.value) || 0);
  await pushPrefs();
});

el("pref-logs-open").addEventListener("click", async () => {
  try {
    await invoke("show_folder", { path: await invoke("logs_folder") });
  } catch (e) {
    sayRaw(String(e));
  }
});

/// Where the backend would put the scratch files if nobody chose. Asked once
/// at startup and shown as the field's placeholder, so that "既定" is a place
/// with a name rather than an empty box.
let cacheHome = "";

el("pref-cache-pick").addEventListener("click", async () => {
  const picked = await dialog.open({ directory: true, multiple: false });
  if (!picked) return;
  const dir = Array.isArray(picked) ? picked[0] : picked;
  const was = prefs.get("cacheDir");
  prefs.set("cacheDir", dir);
  // A folder that cannot be written to is not a preference worth keeping:
  // it would be tried again at every start and fail there too, where there
  // is nobody looking at a panel to be told about it.
  if (!(await pushPrefs())) {
    prefs.set("cacheDir", was);
    await prefs.tellBackend(invoke);
  }
  paintCacheDir();
  paintCacheUse();
});

el("pref-cache-reset").addEventListener("click", async () => {
  prefs.set("cacheDir", "");
  await pushPrefs();
  paintCacheDir();
  paintCacheUse();
});

/// What is on disk, by kind. Three rows, because they do not cost the same
/// to lose: an index is a pass over the recording, a proxy is a whole
/// re-encode of it, and a detection is both.
let cacheTotal = 0;

async function paintCacheUse() {
  const list = el("pref-cache-list");
  const total = el("pref-cache-total");
  let use = null;
  try {
    use = invoke ? await invoke("cache_usage") : null;
  } catch (e) {
    void e;
  }
  list.innerHTML = "";
  cacheTotal = 0;
  if (!use) {
    total.textContent = "";
    el("pref-cache-clear").disabled = true;
    return;
  }
  for (const kind of ["index", "proxy", "cm", "flat"]) {
    const held = use[kind] || { files: 0, bytes: 0 };
    cacheTotal += held.bytes || 0;
    const li = document.createElement("li");
    const what = document.createElement("span");
    what.className = "what";
    what.textContent = t(`prefs.cacheKind.${kind}`);
    const n = document.createElement("span");
    n.className = "num";
    n.textContent = t("prefs.cacheFiles", { n: held.files || 0 });
    const b = document.createElement("span");
    b.className = "num";
    b.textContent = size(held.bytes || 0);
    li.append(what, n, b);
    list.appendChild(li);
  }
  total.textContent = cacheTotal
    ? t("prefs.cacheTotal", { size: size(cacheTotal) })
    : t("prefs.cacheEmpty");
  el("pref-cache-clear").disabled = cacheTotal === 0;
}

el("pref-cache-clear").addEventListener("click", async () => {
  // Asked with the number in it. What is lost is only ever a pass -- the
  // cuts are in the list and in the project file -- and saying so is what
  // makes the question answerable without going to look first.
  const go = await dialog.ask(t("prefs.cacheClearBody", { size: size(cacheTotal) }), {
    title: t("prefs.cacheClearTitle"),
    kind: "warning",
    okLabel: t("prefs.cacheClearOk"),
    cancelLabel: t("prefs.cacheClearCancel"),
  });
  if (!go) return;
  try {
    await invoke("clear_cache");
  } catch (e) {
    sayNote("prefs.cacheClearFailed", { e: String(e) });
  }
  // The black/white and silence answers of a row live in that cache and
  // nowhere else the editor reads them from: kept "done" here, the list
  // greyed a pass whose stretches the editor could no longer show.
  forgetBlank();
  forgetQuiet();
  paintCacheUse();
});

// --- バージョン情報 --------------------------------------------------------
//
// The other panel under the name in the corner. What it shows is asked of
// the backend, which is the only side that knows any of it: the version is
// stamped into the binary, and the libav numbers belong to the libraries
// this process loaded rather than the ones it was written against.
//
// Asked once and kept. None of it can change while the program is running,
// and a panel that has to wait for a round trip before it says anything is a
// panel that opens empty.

const about = el("about");

/// What the backend said, or nothing until it has been asked.
let versions = null;

/// Put the answer on the panel. Called again on a language change, because
/// three of these lines are sentences rather than values.
function paintAbout() {
  const unknown = t("about.unknown");
  const v = versions;
  el("about-version").textContent = t("about.version", { v: v ? v.app : unknown });
  el("about-core").textContent = v ? v.core : unknown;
  el("about-libav").textContent = v
    ? t("about.libav", { f: v.avformat, c: v.avcodec, u: v.avutil })
    : unknown;
  el("about-libav-license").textContent = v ? v.ffmpeg_license : unknown;
  el("about-platform").textContent = v ? v.platform : unknown;
}

async function showAbout(on) {
  about.hidden = !on;
  if (!on) return;
  // Whatever is known now, so the panel is never blank; then the answer,
  // which on every open after the first is already in hand.
  paintAbout();
  if (versions || !invoke) return;
  try {
    versions = await invoke("versions");
  } catch (e) {
    // An older backend without the command. 不明 on every line is a truthful
    // answer and a legible one; there is nothing here worth an error for.
    jlog(`versions ${e}`);
    return;
  }
  paintAbout();
}

el("menu-about").addEventListener("click", () => {
  showMenu(false);
  showAbout(true);
});
/// 終了: the same way out as the window's cross, question and all. In both
/// windows -- the tool is a program somebody leaves running and closes when
/// it is done, and reaching for a menu to do it is no stranger there.
el("menu-quit").addEventListener("click", () => {
  showMenu(false);
  if (invoke) invoke("close_main");
});
el("about-close").addEventListener("click", () => showAbout(false));
// Only a press that began on the ground, as with 環境設定.
let aboutPressedOut = false;
about.addEventListener("mousedown", (ev) => {
  aboutPressedOut = ev.target === about;
});
about.addEventListener("click", (ev) => {
  if (ev.target === about && aboutPressedOut) showAbout(false);
});
window.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape" && !about.hidden) showAbout(false);
});

// --- 自動更新 ------------------------------------------------------------
//
// The window's half of `update.rs`. A check a few seconds after the start
// (unless 環境設定 says not to), a dot on the name and a line in the menu
// when something newer is out, and one box that takes it from there:
// download, then start again into it.
//
// Nothing is offered by opening a box over the work. The start of a session
// is when somebody is dropping recordings on the window, and a question put
// in front of that is answered without being read.

const updatePanel = el("update");
/// What the backend says about this copy (`update_status`), what was found,
/// and where the box is: `idle`, `found`, `fetching`, `ready` or `failed`.
const upd = { status: null, found: null, phase: "idle", done: 0, total: 0, error: "", ready: "", stopping: false };
/// The packagings `update.rs` puts in place itself.
const UPDATE_KINDS = ["windows-setup", "windows-portable", "linux-tar", "appimage"];
/// Asked to start again into the update, and not yet answered by the close.
let restartAsked = false;

// Never in the batch tool, which is left running unattended and is never what
// gets updated: its 環境設定 reaches the 更新 group too, and 今すぐ確認 there
// fetched -- an AppImage replaced -- from a window that cannot restart into it.
const updateable = () =>
  !isTool() && !!upd.status && UPDATE_KINDS.includes(upd.status.kind) && !upd.status.blocked;

async function updateStatus() {
  if (!upd.status && invoke) upd.status = await invoke("update_status").catch(() => null);
  if (upd.status && upd.status.ready && upd.phase !== "fetching") {
    upd.phase = "ready";
    upd.ready = upd.status.ready;
  }
  return upd.status;
}

/// Ask whether there is something newer. Throws only when `byHand`: a check
/// nobody asked for that fails -- no network, GitHub down -- is a line in
/// the log and nothing on screen.
async function checkForUpdate(byHand) {
  await updateStatus();
  if (!updateable()) return null;
  try {
    const found = await invoke("update_check");
    // Not under a fetch: the box is about the file coming down, and with
    // nothing found it would put 閉じる on the button that stops it.
    if (upd.phase !== "fetching") upd.found = found || null;
    if (upd.phase === "idle" || upd.phase === "found" || upd.phase === "failed") {
      upd.phase = found ? "found" : "idle";
    }
    paintUpdate();
    return found;
  } catch (e) {
    jlog(`update_check: ${e}`);
    if (byHand) throw e;
    return null;
  }
}

/// The check at the start. Not in the batch tool, which is left running
/// unattended and is never what gets updated.
function scheduleUpdateCheck() {
  if (!invoke || isTool()) return;
  setTimeout(async () => {
    await updateStatus();
    paintUpdate();
    if (prefs.get("updateCheck") === false) return;
    const found = await checkForUpdate(false);
    if (found && prefs.get("updateSkip") !== found.version) {
      sayNote("update.foundNote", { v: found.version });
    }
  }, 8000);
}

/// The dot, the menu line, and the box if it is up.
function paintUpdate() {
  const v = upd.phase === "ready" ? upd.ready : upd.found && upd.found.version;
  // A fetch that failed or was stopped is still an offer: with the dot and
  // the menu line gone, the box could be got back only through 環境設定.
  const open = upd.phase === "found" || upd.phase === "failed";
  const skipped = open && prefs.get("updateSkip") === v;
  const offer = (open && !skipped) || upd.phase === "ready" || upd.phase === "fetching";
  el("brand").classList.toggle("has-update", offer);
  const item = el("menu-update");
  item.hidden = !offer;
  item.textContent = upd.phase === "ready" ? t("update.menuReady", { v }) : t("update.menuFound", { v });
  if (!updatePanel.hidden) paintUpdateBox();
}

function updateKindNote() {
  const kind = upd.status ? upd.status.kind : "other";
  return t(`update.how.${kind}`);
}

function paintUpdateBox() {
  const go = el("update-go");
  const bar = el("update-bar");
  const said = el("update-said");
  const cur = (upd.status && upd.status.current) || "";
  // A fetch that failed or was stopped is an offer as `paintUpdate` keeps it,
  // and one that can be put away the same way: without this the dot and the
  // menu line stood until the next start.
  el("update-skip").hidden = upd.phase !== "found" && upd.phase !== "failed";
  el("update-later").hidden = upd.phase === "fetching";
  el("update-notes").hidden = !(upd.found || upd.ready);
  bar.hidden = upd.phase !== "fetching";
  // Quiet once 中止 was pressed, through the progress and language repaints
  // that come before the fetch answers.
  go.disabled = upd.phase === "fetching" && upd.stopping;
  said.textContent = "";
  if (upd.phase === "ready") {
    el("update-head").textContent = t("update.readyHead", { v: upd.ready });
    el("update-what").textContent = t(`update.ready.${upd.status.kind}`, { v: upd.ready });
    relabel(go, t("update.restart"));
    return;
  }
  const f = upd.found;
  if (!f) {
    el("update-head").textContent = t("update.latest", { v: cur });
    el("update-what").textContent = "";
    relabel(go, t("update.close"));
    return;
  }
  el("update-head").textContent = t("update.foundHead", { v: f.version, cur });
  el("update-what").textContent = t("update.what", { size: size(f.size), how: updateKindNote() });
  if (upd.phase === "fetching") {
    const pct = upd.total ? Math.floor((upd.done / upd.total) * 100) : 0;
    el("update-fill").style.width = `${pct}%`;
    said.textContent = t("update.fetching", { done: size(upd.done), total: size(upd.total), pct });
    relabel(go, t("update.stop"));
  } else if (upd.phase === "failed") {
    said.textContent = t("update.failed", { e: upd.error });
    relabel(go, t("update.retry"));
  } else {
    relabel(go, t("update.download"));
  }
}

function showUpdate(on) {
  updatePanel.hidden = !on;
  if (on) paintUpdateBox();
}

async function fetchUpdate() {
  upd.phase = "fetching";
  upd.stopping = false;
  upd.done = 0;
  upd.total = upd.found ? upd.found.size : 0;
  paintUpdate();
  try {
    upd.ready = await invoke("update_fetch");
    upd.phase = "ready";
  } catch (e) {
    upd.error = engineSays(String(e));
    upd.phase = "failed";
  }
  paintUpdate();
}

/// A press of 再起動して更新 still being answered: a second press meanwhile
/// (a double click) sent a second close, and with unsaved work two quit
/// questions stood one over the other -- cancelling one turned the restart
/// off, and OK on the other then quit without starting again.
let restartAsking = false;

async function restartIntoUpdate() {
  if (restartAsking) return;
  // A run being written goes on writing until the window closes, and the
  // close would end it half done. And one being started, whose checks before
  // the first byte (the names, the disc's room) are awaits the menu is open
  // through.
  if (exporting || starting) {
    el("update-said").textContent = t("update.busy");
    return;
  }
  restartAsking = true;
  try {
    await invoke("update_restart", { on: true });
  } catch (e) {
    el("update-said").textContent = engineSays(String(e));
    return;
  } finally {
    restartAsking = false;
  }
  restartAsked = true;
  showUpdate(false);
  // The way 終了 goes, so unsaved work is asked about first.
  invoke("close_main");
}

if (listen) {
  listen("update-progress", (ev) => {
    const [done, total] = ev.payload;
    upd.done = done;
    upd.total = total;
    if (upd.phase === "fetching" && !updatePanel.hidden) paintUpdateBox();
  });
}

el("menu-update").addEventListener("click", () => {
  showMenu(false);
  showUpdate(true);
});
el("update-go").addEventListener("click", () => {
  // Stop takes effect between two reads, which a stalled line can make a
  // minute: the button goes quiet until the fetch answers.
  if (upd.phase === "fetching") {
    upd.stopping = true;
    el("update-go").disabled = true;
    invoke("update_cancel");
  } else if (upd.phase === "ready") restartIntoUpdate();
  else if (upd.found) fetchUpdate();
  else showUpdate(false);
});
el("update-later").addEventListener("click", () => showUpdate(false));
el("update-skip").addEventListener("click", () => {
  if (upd.found) prefs.set("updateSkip", upd.found.version);
  showUpdate(false);
  paintUpdate();
});
el("update-notes").addEventListener("click", () => {
  const v = upd.phase === "ready" ? upd.ready : upd.found && upd.found.version;
  if (v) invoke("update_page", { version: v }).catch((e) => jlog(`update_page: ${e}`));
});
let updatePressedOut = false;
updatePanel.addEventListener("mousedown", (ev) => {
  updatePressedOut = ev.target === updatePanel;
});
updatePanel.addEventListener("click", (ev) => {
  if (ev.target === updatePanel && updatePressedOut && upd.phase !== "fetching") showUpdate(false);
});
window.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape" && !updatePanel.hidden && upd.phase !== "fetching") showUpdate(false);
});

/// 環境設定's 更新 group: the box, the button, and what this copy is.
async function paintUpdatePrefs() {
  el("pref-update-check").checked = prefs.get("updateCheck") !== false;
  await updateStatus();
  const kind = upd.status ? upd.status.kind : "other";
  const can = updateable();
  el("pref-update-check").disabled = !can;
  el("pref-update-now").disabled = !can;
  // The batch tool never updates (see `updateable`): the list window does.
  el("pref-update-kind").textContent = isTool()
    ? t("update.kind.tool")
    : upd.status && upd.status.blocked
      ? engineSays(upd.status.blocked)
      : t(`update.kind.${kind}`);
}

el("pref-update-check").addEventListener("change", (ev) => {
  prefs.set("updateCheck", ev.target.checked);
});
el("pref-update-now").addEventListener("click", async () => {
  const said = el("pref-update-said");
  const button = el("pref-update-now");
  button.disabled = true;
  said.textContent = t("update.checking");
  try {
    const found = await checkForUpdate(true);
    said.textContent = found
      ? t("update.foundShort", { v: found.version })
      : t("update.latest", { v: upd.status.current });
    if (found) {
      showPrefs(false);
      showUpdate(true);
    }
  } catch (e) {
    said.textContent = t("update.checkFailed", { e: engineSays(String(e)) });
  } finally {
    button.disabled = !updateable();
  }
});

onLangChange(() => {
  paintUpdate();
  if (!prefsPanel.hidden) paintUpdatePrefs();
});

// --- メディア情報 ----------------------------------------------------------
//
// What a recording is, as the reader that cuts it reads it: the container and
// every stream, including the ones the cut drops. Quick properties says what
// the cut will make of the clip; this says what the file itself states, and is
// what somebody reaches for another tool to find out.

const mediaPanel = el("mediainfo");
/// The clip on show and what the backend said about it; `null` while asking.
let mediaShown = null;
/// Which asking is current: a second clip asked for before the first answer
/// came back is the one to show.
let mediaAsk = 0;

async function showMediaInfo(clip) {
  const ask = ++mediaAsk;
  // The answer goes into this asking's own record: written through
  // `mediaShown` after the window had been closed and opened on another
  // clip, the first clip's facts were left in the second's -- and shown
  // under its name if the second read then failed.
  const shown = { clip, info: null, error: null };
  mediaShown = shown;
  mediaPanel.hidden = false;
  paintMediaInfo();
  try {
    shown.info = await invoke("media_info", { path: clip.path });
  } catch (e) {
    if (ask !== mediaAsk) return;
    shown.error = String(e);
  }
  if (ask !== mediaAsk || mediaPanel.hidden) return;
  paintMediaInfo();
}

function closeMediaInfo() {
  mediaPanel.hidden = true;
  mediaShown = null;
  mediaAsk++;
}

/// The sections as [heading, [[label, value]…]], which both the table and
/// the copied text are made from.
function mediaSections() {
  const { clip, info } = mediaShown;
  // Three of them are words to translate rather than names to show as they are.
  const said = (f) =>
    f.key === "scan" || f.key === "range"
      ? t(`mi.${f.key}.${f.value}`)
      : f.key === "flags"
        ? f.value.split(",").map((w) => t(`mi.flag.${w}`)).join(", ")
        : f.value;
  const lines = (facts) => facts.map((f) => [t(`mi.${f.key}`), said(f)]);
  return [
    [t("mi.general"), [[t("mi.path"), clip.path], ...lines(info.general)]],
    ...info.streams.map((st) => [
      t("mi.stream", { n: st.index, kind: t(`mi.kind.${st.kind}`) }),
      lines(st.facts),
    ]),
  ];
}

function paintMediaInfo() {
  if (!mediaShown) return;
  const { clip, info, error } = mediaShown;
  el("mediainfo-title").textContent = t("mi.titleOf", { name: clipName(clip) });
  el("mediainfo-note").textContent = "";
  const body = el("mediainfo-body");
  el("mediainfo-copy").disabled = !info;
  if (!info) {
    const p = document.createElement("p");
    p.className = "dim";
    p.textContent = error ? t("mi.error", { error: engineSays(error) }) : t("mi.reading");
    body.replaceChildren(p);
    return;
  }
  const parts = [];
  for (const [head, rows] of mediaSections()) {
    const h = document.createElement("h3");
    h.textContent = head;
    const table = document.createElement("table");
    for (const [label, value] of rows) {
      const tr = table.insertRow();
      tr.insertCell().textContent = label;
      tr.insertCell().textContent = value;
    }
    parts.push(h, table);
  }
  body.replaceChildren(...parts);
  body.scrollTop = 0;
}
onLangChange(paintMediaInfo);

/// The same, as text to paste into a report or a forum post.
async function copyMediaInfo() {
  if (!mediaShown?.info) return;
  const text = [t("mi.titleOf", { name: clipName(mediaShown.clip) })]
    .concat(
      mediaSections().map(
        ([head, rows]) => `\n[${head}]\n` + rows.map(([l, v]) => `${l}: ${v}`).join("\n"),
      ),
    )
    .join("\n");
  const note = el("mediainfo-note");
  try {
    await navigator.clipboard.writeText(text);
    note.textContent = t("mi.copied");
  } catch (e) {
    // The webview may keep the clipboard from the page. The text is
    // selectable, so leave it selected for Ctrl+C.
    jlog(`clipboard ${e}`);
    const range = document.createRange();
    range.selectNodeContents(el("mediainfo-body"));
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
    note.textContent = t("mi.selected");
  }
}

el("mediainfo-copy").addEventListener("click", copyMediaInfo);
el("mediainfo-close").addEventListener("click", closeMediaInfo);
// Only a press that began on the ground as well. A selection dragged out past
// the edge of the box ends on the ground, and the click that follows it is
// dealt to what the two ends have in common -- the ground -- which closed the
// window on somebody selecting a line to copy out of it.
let mediaPressedOut = false;
mediaPanel.addEventListener("mousedown", (ev) => {
  mediaPressedOut = ev.target === mediaPanel;
});
mediaPanel.addEventListener("click", (ev) => {
  if (ev.target === mediaPanel && mediaPressedOut) closeMediaInfo();
});
window.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape" && !mediaPanel.hidden) closeMediaInfo();
});

/// The name of the pictures pass, wherever this window offers it: the button
/// under クリップ編集 and the line in a row's own menu.
///
/// Written over the markup's `data-i18n` rather than instead of it. That
/// attribute is what `applyStatic` redraws in a new language, and this is
/// what follows 環境設定 -- so this runs after it, here and at every point
/// either of the two answers can have changed.
function paintBlankLabels() {
  const label = t(blankKey("side.detectBlank"));
  setText(el("detect-blank-selected"), label);
  setText(el("row-detect-blank").querySelector("span"), t(blankKey("rowmenu.detectBlank")));
  setText(el("row-undetect-blank"), t(blankKey("rowmenu.undetectBlank")));
}

/// Say everything this window has already said, in the language now in
/// force.
///
/// `applyStatic` has done the markup by the time this runs; what is left is
/// everything built out of `t` at the moment it was shown. Most of it is
/// simply redrawn. The sentences that were *stored* rather than drawn --
/// what a commercial detection found, how a clip's index was come by -- are
/// worked out again from what they were worked out from, which is why the
/// row remembers where its note came from. A note the editor wrote is left
/// alone: this window does not hold what it was made of.
function relocalise() {
  for (const c of clips) relocaliseRow(c);
  relocaliseNote();
  renderList();
  renderOutset();
  renderOutScreen();
  renderBatch();
  paintQueueNote();
  paintBlankLabels();
  paintAbout();
  // The editor's window title is this window's doing -- it names the clip,
  // which only the list knows how to name -- so it is this window that has to
  // put it right.
  if (editing) {
    invoke("retitle_editor", { title: t("editor.windowTitle", { clip: clipLabel(editing) }) });
  }
}

/// One row's stored sentences, said again in the language in force. Apart,
/// for a row that was out of the list when the language changed; see
/// `restoreRemoved`.
function relocaliseRow(c) {
  // Not while the picture pass is on this row or has just failed on it:
  // the sentence there is that pass's and this one would talk over it.
  if (c.state === "ready" && c.info && c.pics !== "running" && c.pics !== "error") {
    c.phase = indexNote(c);
  }
  if (c.pics === "running") c.phase = t("phase.pictures");
  if (c.pics === "error") c.phase = t("phase.noPictures");
  if (c.cmState === "done" && c.cm && c.cmSource) {
    const note = cmNote(c.cm);
    c.cmPhase = c.cmSource === "cache" ? t("cm.previous", { note }) : note;
  }
  // The two flat detections say the same sentence in either language: a
  // count, and whether it was made in this session. Both are held as
  // numbers and a flag rather than as the sentence, for this.
  for (const which of ["blank", "quiet"]) {
    if (c[`${which}State`] !== "done" || c[`${which}Found`] === null) continue;
    const note = t(`${which}.rowNote`, { n: c[`${which}Found`] });
    c[`${which}Phase`] =
      c[`${which}Source`] === "cache" ? t("flat.previous", { note }) : note;
  }
}
onLangChange(relocalise);

// --- keys on the queue --------------------------------------------------
//
// The clip list's keys, on the rows they mean the same thing to. Only in the
// tool, the queue being the only screen it has and no screen the list window
// shows -- and only the four that a queue has an answer to: there is nothing
// here to rename, and nothing to detect.

/// 全選択, which the queue has no button for: the bar is about the queue as a
/// whole and this is about the rows.
function pickAllJobs() {
  batchPicked = new Set(batchJobs.map((j) => j.path));
  batchAnchor = batchJobs.length ? 0 : -1;
  paintPicked();
}

window.addEventListener("keydown", (ev) => {
  if (screen !== "batch") return;
  // A panel is over the queue: the ground behind it says the rest of the
  // program is not listening, and Delete taking a job out from under it would
  // be the queue listening anyway.
  if (!prefsPanel.hidden || !about.hidden || !updatePanel.hidden) return;
  if (ev.target.tagName === "INPUT" || ev.target.tagName === "SELECT") return;
  const key = ev.key.toLowerCase();
  if ((ev.ctrlKey || ev.metaKey) && key === "a") {
    ev.preventDefault();
    pickAllJobs();
    return;
  }
  // 上に移動 and 下に移動, the keys the clip list moves its rows with. Only
  // while the queue stands still, as the menu's items are.
  if ((ev.ctrlKey || ev.metaKey) && !ev.shiftKey && !ev.altKey &&
      (ev.key === "ArrowUp" || ev.key === "ArrowDown")) {
    ev.preventDefault();
    // Nor under a held drag, which would land by the order it picked up.
    if (batchRunning || !batchPicked.size || jobDrag) return;
    const up = ev.key === "ArrowUp";
    moveBatch(up ? -1 : 1).then(() => {
      const at = up ? firstPicked() : lastPicked();
      el("batch-list").children[at]?.scrollIntoView({ block: "nearest" });
    });
    return;
  }
  if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
  if (ev.key === "Delete" || ev.key === "Backspace") {
    ev.preventDefault();
    dropPicked();
    return;
  }
  // What Enter does to a clip is open it; what it does to a job is open the
  // project the job is, which is the same act one window further out.
  if (ev.key === "Enter") {
    ev.preventDefault();
    if (ev.repeat) return;
    openJobProject();
    return;
  }
  if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
    ev.preventDefault();
    if (!batchJobs.length) return;
    const step = ev.key === "ArrowDown" ? 1 : -1;
    const from = batchAnchor < 0 ? (step > 0 ? -1 : batchJobs.length) : batchAnchor;
    const at = clamp(from + step, 0, batchJobs.length - 1);
    pickJob(batchJobs[at], { shiftKey: ev.shiftKey });
    // After the repaint, which has just replaced the row this is about.
    el("batch-list").children[at]?.scrollIntoView({ block: "nearest" });
  }
});

// --- keys on the list ---------------------------------------------------
//
// Only while the list is the screen on show. The editor has its own key
// handler, and Ctrl+D means the same thing on both screens for one clip and
// for many.

window.addEventListener("keydown", (ev) => {
  if (screen !== "input") return;
  // A panel is over the list: the ground behind it says the rest of the
  // program is not listening, and Delete deleting a clip out from under it
  // would be the list listening anyway. The disc's chooser is one of them,
  // and it holds the keyboard on a button, which the check for a field
  // below lets through.
  if (!prefsPanel.hidden || !about.hidden || !mediaPanel.hidden || chooser) return;
  // And the update box, which is a panel like the others: Delete there took
  // the selected rows out behind it, Enter opened one in the editor.
  if (!updatePanel.hidden) return;
  if (!el("divide").hidden) return;
  if (ev.target.tagName === "INPUT" || ev.target.tagName === "SELECT") return;
  const key = ev.key.toLowerCase();
  if ((ev.ctrlKey || ev.metaKey) && key === "a") {
    ev.preventDefault();
    selectAll();
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && key === "d") {
    ev.preventDefault();
    detectSelected();
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && !ev.shiftKey && key === "z") {
    ev.preventDefault();
    restoreRemoved();
    return;
  }
  // The other two detections, on the keys the cut editor answers them with:
  // one act, one key, whichever window is in front. B for the black and white
  // pictures, Q for the quiet.
  if ((ev.ctrlKey || ev.metaKey) && key === "b") {
    ev.preventDefault();
    detectFlatSelected("blank");
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && key === "q") {
    ev.preventDefault();
    detectFlatSelected("quiet");
    return;
  }
  // 上に移動 and 下に移動. Ctrl because the arrows alone move the selection,
  // and this moves what is selected.
  if ((ev.ctrlKey || ev.metaKey) && !ev.shiftKey && !ev.altKey &&
      (ev.key === "ArrowUp" || ev.key === "ArrowDown")) {
    ev.preventDefault();
    // Nor under a held drag, as in the batch tool's queue: it lands by the
    // place it last worked out, in the order it picked up.
    if (!clipActions().move || drag) return;
    move(ev.key === "ArrowUp" ? -1 : 1);
    const lead = ev.key === "ArrowUp" ? clips.find((c) => c.selected) : clips.findLast((c) => c.selected);
    lead?.row?.scrollIntoView({ block: "nearest" });
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && !ev.shiftKey && key === "i") {
    ev.preventDefault();
    const one = selected();
    if (one.length === 1) showMediaInfo(one[0]);
    return;
  }
  if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
  if (ev.key === "Delete" || ev.key === "Backspace") {
    ev.preventDefault();
    remove(selected());
    return;
  }
  if (ev.key === "Enter") {
    ev.preventDefault();
    // Not a held key's repeats: an Enter that put a panel away (閉じる, あとで
    // on the update box) went on repeating into the list once it was gone,
    // and opened the selected row in the editor.
    if (ev.repeat) return;
    const one = selected();
    if (one.length === 1) edit(one[0]);
    return;
  }
  if (ev.key === "F2") {
    ev.preventDefault();
    renameSelected();
    return;
  }
  if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
    ev.preventDefault();
    if (!clips.length) return;
    const step = ev.key === "ArrowDown" ? 1 : -1;
    const at = clamp((anchor < 0 ? (step > 0 ? -1 : clips.length) : anchor) + step, 0, clips.length - 1);
    pick(clips[at], { shiftKey: ev.shiftKey });
    clips[at].row.scrollIntoView({ block: "nearest" });
  }
});

// --- start --------------------------------------------------------------

jlog("app wired");
noBrowserMenu();
noNativeDrag();
applyStatic();
// After `applyStatic`, which has just written the "both" wording into the
// markup: the two names that follow 環境設定 are written over it.
paintBlankLabels();
el("pref-lang").value = preference();
// What 環境設定 says a cut is named, and then the output settings as the last
// session left them where that is what was asked for -- the carried answer is
// the one this session was last used with, so it is the one that wins. Both
// before the first draw rather than after it: the settings screen is drawn from
// `settings`, and putting them back afterwards would show the defaults for as
// long as it takes to redraw.
applyNameDefaults();
restoreOutput();
showSettings();
// The three readouts on the output screen that stand at rest until something
// is written. Set here rather than marked up, so that a language change
// during a run does not blank a summary that has just been printed.
el("out-state").textContent = t("out.waiting");
el("out-elapsed").textContent = t("out.elapsed", { t: clock(0) });
el("out-left").textContent = t("out.leftUnknown");
renderList();
show("input");
// The backend writes its own sentences -- the phases under a progress bar,
// and what comes back when a recording will not open -- so it is told the
// language before anything is asked of it, and told again if the machine
// turns out to disagree with what the webview said it was set to.
tellBackend(invoke)
  .then(() => confirmWithOs(invoke))
  .then((changed) => (changed ? tellBackend(invoke) : null))
  // And the rest of 環境設定, which the other side acts on: where the scratch
  // files go, whether a proxy is built, how a join is planned. Asked for
  // first and told second -- the four of them also answer to an environment
  // variable, and what that came out as is the default for anything nobody
  // has settled here. Both before the list is touched: a pass queued by
  // `initial_paths` would otherwise run the way the backend was started
  // rather than the way it has been asked.
  .then(() => (invoke ? invoke("prefs_now").catch(() => null) : null))
  .then((now) => {
    if (!now) return null;
    cacheHome = now.cacheHome || "";
    prefs.seed(now);
    return null;
  })
  .then(() => prefs.tellBackend(invoke))
  // Which window this is, and the queue it is to show. Before the list: the
  // tool has no list to open and the two screens where one is built come off
  // its bar, so a window that painted them and took them away a tick later
  // would be a window that flickered into being the wrong program.
  // Handing on what `tellBackend` answered, which the step after this one
  // is about: dropped here, the folder that was refused went unsaid.
  .then((failed) =>
    settleRole().then(() => {
      scheduleUpdateCheck();
      return failed;
    })
  )
  // The one of them that can be refused is the folder for the scratch files,
  // and a folder that was there when it was chosen can be gone by the next
  // start -- an external disk, a share that is not mounted yet. Said on the
  // line the passes report on, because what happens instead is not nothing:
  // the scratch files go back to the place the platform gives.
  .then((failed) => (failed ? sayNote("prefs.cacheDirFailed", { e: failed }) : null))
  .then(() => invoke("initial_paths"))
  .then(async (paths) => {
    if (!paths || !paths.length) {
      await offerRecovery();
      return;
    }
    // Launched on files, from a file manager or the command line. They go
    // into the list like any others; a single one goes straight on into the
    // editor, which is what happened before there was a list. Several do
    // not -- being handed a batch is a reason to be shown the batch.
    jlog(`initial_paths -> ${paths.join(", ")}`);
    // Launched on a project rather than on recordings -- from the command
    // line, or from a file manager that has been told what a .scproj is.
    // Nothing to ask about: the list it is replacing is empty.
    if (paths.length === 1 && extOf(paths[0]) === PROJECT_EXT) {
      await loadProject(paths[0]);
      return;
    }
    const taken = await addPaths(paths);
    // The list as the command line handed it over is not work anybody did:
    // it is how the program was started, and starting it the same way again
    // would give the same list back. So it is what the title compares
    // against, and a program launched on a folder does not open with a `*`
    // over a list nobody has touched.
    savedShape = shapeOf();
    retitleMain();
    const one = taken.length === 1 && taken[0];
    if (!one) return;
    // Straight in, without waiting for the index: the editor builds what it
    // needs itself and shows the recording as it goes. Waiting was for when
    // the list had to have the disc to itself.
    edit(one);
  })
  .catch((e) => jlog(`initial_paths: ${e}`));
