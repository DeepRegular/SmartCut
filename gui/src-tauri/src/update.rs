//! 自動更新: finding a newer release, fetching it, and putting it in place.
//!
//! **Four of the six packagings, and only those.** The Windows installer, the
//! Windows portable zip, the Linux tar.gz and the AppImage are files somebody
//! put on their machine by hand, and nothing else will ever replace them. The
//! `.deb` comes from the APT repository and the Flatpak from its remote, and
//! each of those already has an updater the system runs -- a second one in
//! here would fight it. So those two are told where their updates come from
//! and are not checked at all; nor is a build run out of a source tree.
//!
//! **What is trusted is the signature, not the server.** Each file of a
//! release carries a minisign signature (`<file>.minisig`) made with a key
//! whose public half is built into this program (`update-key.pub`). The
//! manifest that says which release is newest is not signed -- it is a few
//! lines of JSON next to the files -- so the signature's trusted comment,
//! which is covered by it, names both the version and the file:
//! `SmartCut 0.9.1 SmartCut_0.9.1_amd64.AppImage`. A manifest that pointed at
//! an older signed release, or at one packaging's file for another, finds a
//! comment that does not match and nothing is installed. The addresses are
//! built here out of the version and the name, never read from the manifest,
//! and a name is a plain file name or it is refused.
//!
//! **When the files change.** Not under a running program where that can be
//! helped:
//!
//! | packaging | fetched to | put in place |
//! |---|---|---|
//! | AppImage | beside the image | at once: the running one is a mount of the old file, which stays open |
//! | tar.gz | beside the folder | on the way out: the folder is renamed aside and the new one put in its name |
//! | zip | inside the folder | on the way out: each file renamed aside (Windows lets a running `.exe` be renamed, not written) |
//! | installer | the cache | on 再起動して更新 only: the installer runs passive, with `/R` to start the program again |
//!
//! What is renamed aside is removed at the next start, by the new program
//! (`tidy`). The installer closes every SmartCut of this user before it
//! writes -- without asking, in passive mode -- so it is not started while
//! another is open, the batch tool included.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;

/// Where the newest release says what it is. `latest` is GitHub's own
/// redirect to the release marked Latest, which a pre-release or a draft
/// never is.
const MANIFEST_URL: &str =
    "https://github.com/DeepRegular/SmartCut/releases/latest/download/update.json";
/// The files of release `v{version}` are under here.
const DOWNLOAD_BASE: &str = "https://github.com/DeepRegular/SmartCut/releases/download";
/// The release's page, for the notes.
const PAGE_BASE: &str = "https://github.com/DeepRegular/SmartCut/releases/tag";

/// Somewhere else to read the manifest and the files from, for trying the
/// updater against a server of one's own: `$SMARTCUT_UPDATE_BASE/update.json`
/// and `$SMARTCUT_UPDATE_BASE/<file>`. The signatures are checked against the
/// same built-in key, so this moves where the files come from and nothing
/// about whether they are believed.
fn test_base() -> Option<String> {
    std::env::var("SMARTCUT_UPDATE_BASE")
        .ok()
        .map(|b| b.trim_end_matches('/').to_string())
        .filter(|b| !b.is_empty())
}

fn manifest_url() -> String {
    test_base().map_or_else(|| MANIFEST_URL.to_string(), |b| format!("{b}/update.json"))
}

fn file_url(version: &str, name: &str) -> String {
    test_base().map_or_else(|| format!("{DOWNLOAD_BASE}/v{version}/{name}"), |b| format!("{b}/{name}"))
}

/// The public half of the key the releases are signed with, as minisign
/// writes it. The private half is not in the repository.
const PUBLIC_KEY: &str = include_str!("../update-key.pub");

/// Nothing a release has ever shipped is near this; a manifest that says a
/// file is bigger than it is not believed.
const LARGEST: u64 = 2 << 30;

/// How this copy of the program was put on the machine.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// The NSIS installer's: `uninstall.exe` beside the program.
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsSetup,
    /// The portable zip, unpacked into `dir`.
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsPortable { dir: PathBuf },
    /// The tar.gz, unpacked into `root` (the folder holding `smartcut`,
    /// `smartcut-cli` and `app/`).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    LinuxTar { root: PathBuf },
    /// The AppImage at `image`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    AppImage { image: PathBuf },
    /// Updated by something else, or by nobody: `"deb"`, `"flatpak"`,
    /// `"other"`.
    Elsewhere(&'static str),
}

impl Kind {
    /// The key the manifest lists this packaging's file under.
    fn asset(&self) -> Option<&'static str> {
        Some(match self {
            Kind::WindowsSetup => "windows-setup",
            Kind::WindowsPortable { .. } => "windows-portable",
            Kind::LinuxTar { .. } => "linux-tar",
            Kind::AppImage { .. } => "appimage",
            Kind::Elsewhere(_) => return None,
        })
    }

    /// The folder files are fetched into, which for every packaging but the
    /// installer is on the same file system as what they replace, so that
    /// putting them in place is a rename.
    fn staging(&self, app: &tauri::AppHandle) -> Option<PathBuf> {
        use tauri::Manager;
        match self {
            Kind::WindowsSetup => app.path().app_cache_dir().ok().map(|d| d.join("update")),
            Kind::WindowsPortable { dir } => Some(dir.join(".update")),
            Kind::LinuxTar { root } => root.parent().map(|p| p.join(".smartcut-update")),
            Kind::AppImage { image } => image.parent().map(|p| p.join(".smartcut-update")),
            Kind::Elsewhere(_) => None,
        }
    }
}

/// Work out how this copy was installed. Read once: none of it changes while
/// the program runs.
pub fn kind() -> &'static Kind {
    static KIND: std::sync::OnceLock<Kind> = std::sync::OnceLock::new();
    KIND.get_or_init(detect)
}

#[cfg(windows)]
fn detect() -> Kind {
    let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf))
    else {
        return Kind::Elsewhere("other");
    };
    if dir.join("uninstall.exe").is_file() {
        Kind::WindowsSetup
    } else if dir.join("smartcut-cli.exe").is_file() {
        // The zip carries the cutter beside the program; a build out of a
        // source tree does not.
        Kind::WindowsPortable { dir }
    } else {
        Kind::Elsewhere("other")
    }
}

#[cfg(target_os = "linux")]
fn detect() -> Kind {
    if std::env::var_os("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").exists() {
        return Kind::Elsewhere("flatpak");
    }
    let Ok(exe) = std::env::current_exe() else {
        return Kind::Elsewhere("other");
    };
    // <root>/app/usr/bin/smartcut, with the two launchers in <root>. Before
    // the AppImage: the tar.gz's launcher sets `APPDIR` too. And before the
    // .deb's `/usr`: a tar.gz unpacked under `/usr/local` is still one.
    if let Some(root) = exe.ancestors().nth(4) {
        if exe.ends_with("app/usr/bin/smartcut")
            && root.join("smartcut").is_file()
            && root.join("smartcut-cli").is_file()
        {
            return Kind::LinuxTar { root: root.to_path_buf() };
        }
    }
    if exe.starts_with("/usr") {
        return Kind::Elsewhere("deb");
    }
    // Set by the AppImage runtime to the image itself, and `APPDIR` to where
    // it is mounted -- which this program runs out of only when it is that
    // image's. Both are handed down to everything started from inside any
    // AppImage (an editor's terminal, say), so a SmartCut started from there
    // would otherwise take the other program's image for its own, and an
    // update would be renamed over it.
    //
    // Not a tar.gz's program either, when one of its launchers is gone: its
    // `smartcut` launcher sets `APPDIR` to its own `app/` and leaves an
    // inherited `APPIMAGE` as it was, which would pass the test below. An
    // image's own mount is never laid out as `app/usr/bin`.
    if let Some(image) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
        if exe.ends_with("app/usr/bin/smartcut") {
            return Kind::Elsewhere("other");
        }
        let ours = std::env::var_os("APPDIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .is_some_and(|d| exe.starts_with(&d) || std::fs::canonicalize(&d).is_ok_and(|d| exe.starts_with(d)));
        if ours && image.is_file() {
            return Kind::AppImage { image };
        }
    }
    Kind::Elsewhere("other")
}

#[cfg(not(any(windows, target_os = "linux")))]
fn detect() -> Kind {
    Kind::Elsewhere("other")
}

/// This program's version, as three numbers. A pre-release build
/// (`1.0.0-rc1`) counts as just below its three numbers: read as nothing,
/// every release in the manifest -- an older one too -- was "newer" and
/// offered; read as its numbers, the release it comes before (`1.0.0`) was
/// not newer and never offered, and one already put in `new` was taken for
/// the tree this build had replaced. Build metadata (`+build.5`) changes
/// nothing.
fn current() -> (u64, u64, u64) {
    own_version(env!("CARGO_PKG_VERSION"))
}

fn own_version(text: &str) -> (u64, u64, u64) {
    let core = text.split('+').next().unwrap_or("");
    let (numbers, pre) = match core.split_once('-') {
        Some((n, _)) => (n, true),
        None => (core, false),
    };
    let Some(v) = parse_version(numbers) else { return (0, 0, 0) };
    if !pre {
        return v;
    }
    // The last three numbers before `v`: a release is newer than it exactly
    // where it is `v` or later.
    match v {
        (x, y, z) if z > 0 => (x, y, z - 1),
        (x, y, _) if y > 0 => (x, y - 1, u64::MAX),
        (x, _, _) if x > 0 => (x - 1, u64::MAX, u64::MAX),
        _ => (0, 0, 0),
    }
}

/// `0.9.1` as three numbers, and nothing else: a version with anything after
/// it (`-rc1`) is not one this updater offers.
fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.');
    let mut next = || parts.next().filter(|p| !p.is_empty() && p.len() <= 6)?.parse().ok();
    let v = (next()?, next()?, next()?);
    parts.next().is_none().then_some(v)
}

/// A name that can only be a file in the release: no folders, nothing
/// hidden, nothing a URL would read as more than a name.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether `name` is a file of the packaging the manifest lists it under.
/// The signature's comment names the file the manifest names, so it binds the
/// version but not the packaging: every file of a release is signed alike,
/// and without this a manifest could hand an AppImage the release's tar.gz
/// (or its installer) -- signed, checked, and renamed over the image.
fn fits(asset: &str, name: &str) -> bool {
    let tail = match asset {
        "windows-setup" => "-setup.exe",
        "windows-portable" => ".zip",
        "linux-tar" => ".tar.gz",
        "appimage" => ".AppImage",
        _ => return false,
    };
    name.len() > tail.len() && name.ends_with(tail)
}

/// Whether `name`, in a staging folder, is a release file `fetch` put there
/// to be unpacked or renamed into place (the installer's is kept on purpose,
/// and read by `tidy` on its own). Named as a release names its files: the
/// zip's staging folder is `.update` in the program's folder, a name another
/// program kept in the same folder may use for its own downloads.
fn left_fetched(name: &str) -> bool {
    plain_name(name)
        && name.get(..8).is_some_and(|head| head.eq_ignore_ascii_case("smartcut"))
        && ["windows-portable", "linux-tar", "appimage"].iter().any(|a| fits(a, name))
}

/// The manifest: `{"version": "0.9.1", "files": {"appimage": {"name": ...,
/// "size": ...}, ...}}`. Anything else in it is ignored, so a later release
/// can say more.
#[derive(serde::Deserialize)]
struct Manifest {
    version: String,
    files: std::collections::HashMap<String, ManifestFile>,
}

#[derive(serde::Deserialize, Clone)]
struct ManifestFile {
    name: String,
    size: u64,
}

/// A newer release, for this packaging.
#[derive(Clone, Serialize)]
pub struct Found {
    pub version: String,
    pub current: String,
    pub page: String,
    pub size: u64,
    #[serde(skip)]
    name: String,
}

/// What [`status`] says about this copy, for the window to decide what to
/// offer.
#[derive(Serialize)]
pub struct Status {
    /// `windows-setup`, `windows-portable`, `linux-tar`, `appimage`, or
    /// `deb`, `flatpak`, `other` for the ones this does not update.
    kind: String,
    current: String,
    /// Where the files would go cannot be written to: a portable folder under
    /// Program Files, an AppImage in `/opt`. Said before anything is fetched.
    blocked: Option<String>,
    /// A release already fetched and waiting to be put in place.
    ready: Option<String>,
}

/// One in force at a time: what was found, what has been fetched, whether to
/// start again on the way out.
#[derive(Default)]
struct State {
    found: Option<Found>,
    /// Fetched and checked, waiting for the way out (or, for an AppImage,
    /// already in place).
    staged: Option<Staged>,
    restart: bool,
}

#[derive(Clone)]
struct Staged {
    version: String,
    /// The installer, the unpacked folder, or for an AppImage nothing left
    /// to do but start it.
    path: PathBuf,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static STOP: AtomicBool = AtomicBool::new(false);
static FETCHING: AtomicBool = AtomicBool::new(false);

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(State::default))
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        // Between two reads, not for the whole file: a slow line takes
        // minutes over 200 MB and that is not a failure.
        .timeout_per_read(Some(Duration::from_secs(60)))
        .user_agent(concat!("SmartCut/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

pub fn status(app: &tauri::AppHandle) -> Status {
    let k = kind();
    let name = match k {
        Kind::Elsewhere(what) => what.to_string(),
        other => other.asset().unwrap_or("other").to_string(),
    };
    let blocked = still_there(k)
        .err()
        .or_else(|| k.staging(app).and_then(|dir| writable(&dir).err()))
        .or_else(|| swappable(k).err());
    // Nothing waiting can be put in place there: not offered as ready at
    // every start.
    let ready = with_state(|s| s.staged.as_ref().map(|st| st.version.clone())).filter(|_| blocked.is_none());
    Status { kind: name, current: env!("CARGO_PKG_VERSION").into(), blocked, ready }
}

/// What the window says of a folder an update cannot go into.
fn unwritable(at: &Path, e: &std::io::Error) -> String {
    trf!(
        "{} に書き込めないため、自動更新できません（{}）",
        "Cannot update automatically: {} cannot be written to ({})",
        at.display(),
        e
    )
}

/// Whether what is to be replaced is still where this program was started
/// from. Moved or renamed under the running program (an AppImage put away
/// while its update was coming down), the new one was made in the old place,
/// its folder made again for it where need be, and called ready, and the copy
/// the user keeps was as old as before. The tar.gz's is asked by the program
/// in it: another folder may have been given the name since. Not by the two
/// launchers, which the swap puts back where the user has deleted one.
fn still_there(k: &Kind) -> Result<(), String> {
    let (at, program) = match k {
        Kind::LinuxTar { root } => (root, root.join("app/usr/bin/smartcut")),
        Kind::AppImage { image } => (image, image.clone()),
        _ => return Ok(()),
    };
    std::fs::metadata(program).map(drop).map_err(|e| {
        trf!(
            "{} に SmartCut が見つからないため、自動更新できません（{}）。移動したときは、移動先から SmartCut を起動し直してください",
            "Cannot update automatically: SmartCut is no longer at {} ({}). If you moved it, start it again from its new place",
            at.display(),
            e
        )
    })
}

/// Whether the tar.gz's folder and the one it is in may still be written to,
/// which its renames need. Only looks: `writable` makes a folder to ask, which
/// a full disk refuses and the swap does not need.
#[cfg(target_os = "linux")]
fn may_swap(root: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
    }
    const W_OK_X_OK: i32 = 2 | 1;
    for at in [Some(root), root.parent()].into_iter().flatten() {
        let Ok(path) = std::ffi::CString::new(at.as_os_str().as_bytes()) else { continue };
        // SAFETY: a NUL-terminated path that lives across the call.
        if unsafe { access(path.as_ptr(), W_OK_X_OK) } != 0 {
            return Err(unwritable(at, &std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn may_swap(_: &Path) -> Result<(), String> {
    Ok(())
}

/// Whether files can be put in `dir` (made if it is not there), said as the
/// reason they cannot.
fn writable(dir: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| unwritable(dir.parent().unwrap_or(dir), &e);
    // Asked every time the window or 環境設定 looks: a folder made only to
    // ask is not left beside somebody's AppImage.
    //
    // Under a name of this asking's own: a fetch asks while the window does,
    // and another SmartCut beside this one asks at its start, and with one
    // name between them the one that had made the folder removed it, or the
    // file, under the other -- whose write failed, and that copy said
    // "cannot be written to" for the rest of its session. The folder removed
    // meanwhile by another asking that made it is made again once.
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let probe = dir.join(format!(".probe-{}-{}", std::process::id(), ASKED.fetch_add(1, Ordering::Relaxed)));
    let mut made = false;
    let mut wrote = Ok(());
    for _ in 0..2 {
        made |= !dir.is_dir();
        std::fs::create_dir_all(dir).map_err(fail)?;
        wrote = std::fs::write(&probe, b"").map_err(fail);
        if wrote.is_ok() || dir.is_dir() {
            break;
        }
    }
    let _ = std::fs::remove_file(&probe);
    if made {
        let _ = std::fs::remove_dir(dir);
    }
    wrote
}

/// Whether the tar.gz's folder itself can be swapped: a folder moved to
/// another folder needs its own write permission (its `..` changes), so one
/// made read-only refused the swap at every way out, and the window offered
/// the same update as ready at every start. Asked by making something in it.
/// So did the folder it is in, made read-only since the download: what was
/// fetched stands in a folder of its own there, which can still be written to.
///
/// Nor one with a mount in the way (see `no_mount`).
fn swappable(k: &Kind) -> Result<(), String> {
    no_mount(k)?;
    match k {
        Kind::LinuxTar { root } => {
            may_swap(root)?;
            static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = ASKED.fetch_add(1, Ordering::Relaxed);
            writable(&root.join(format!(".smartcut-probe-{}-{n}", std::process::id())))
        }
        _ => Ok(()),
    }
}

/// A folder that is a mount point of its own cannot be renamed, by anybody,
/// nor an image that is one be replaced: offered and refused as a read-only
/// one is. And not a folder with something mounted inside it (the user's disk
/// or share on a folder kept there): that goes along with the folder put aside
/// and cannot be moved back out of it. Only looks, and makes nothing: asked on
/// the way out too, where the folder may have been moved away or the disk be
/// full.
fn no_mount(k: &Kind) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if let Kind::LinuxTar { root: at } | Kind::AppImage { image: at } = k {
        if mounted_on(at) {
            return Err(trf!(
                "{} 自体がマウントポイントのため、自動更新できません。新しいバージョンをダウンロードして、手動で入れ替えてください",
                "Cannot update automatically: {} is itself a mount point. Download the new version and replace it by hand",
                at.display()
            ));
        }
        if let Some(inner) = mounted_in(at) {
            return Err(trf!(
                "SmartCut のフォルダーの中にディスクか共有フォルダーがマウントされているため、自動更新できません（{}）。マウントを解除してから、SmartCut を起動し直してください",
                "Cannot update automatically: a disk or a share is mounted inside SmartCut's folder ({}). Unmount it, then start SmartCut again",
                inner.display()
            ));
        }
    }
    #[cfg(target_os = "linux")]
    if let Kind::LinuxTar { root } = k {
        if theirs_apart(root) {
            return Err(trf!(
                "{} は独立したサブボリュームで、SmartCut 以外のファイルも入っているため、自動更新できません。それらのファイルをフォルダーの外へ移してから、SmartCut を起動し直してください",
                "Cannot update automatically: {} is a subvolume of its own and holds files that are not SmartCut's. Move those files out of the folder, then start SmartCut again",
                root.display()
            ));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = k;
    Ok(())
}

/// Whether `root` is a btrfs subvolume of its own, with things of the user's
/// at its top. The folder itself can be swapped, but nothing in it renamed
/// into the new one, which is an ordinary folder: what the user kept there
/// would stay in the folder put aside.
#[cfg(target_os = "linux")]
fn theirs_apart(root: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let device = |p: &Path| std::fs::metadata(p).ok().map(|m| m.dev());
    let above = root.parent().and_then(device);
    above.is_some()
        && device(root).is_some_and(|own| Some(own) != above)
        && std::fs::read_dir(root).is_ok_and(|mut all| all.any(|e| e.is_ok_and(|e| !is_release_name(&e.file_name()))))
}

/// Whether something is mounted on `at` itself: it is on another mount than
/// the folder it is in. Not the device's number, which a folder bound from
/// elsewhere on the same disk shares. `false` where that cannot be read.
#[cfg(target_os = "linux")]
fn mounted_on(at: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let mount = |p: &Path| {
        let open = std::fs::File::open(p).ok()?;
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", open.as_raw_fd())).ok()?;
        info.lines().find_map(|l| l.strip_prefix("mnt_id:")).map(|id| id.trim().to_string())
    };
    match (mount(at), at.parent().and_then(mount)) {
        (Some(own), Some(above)) => own != above,
        _ => false,
    }
}

/// What is mounted inside `root`, where anything is.
#[cfg(target_os = "linux")]
fn mounted_in(root: &Path) -> Option<PathBuf> {
    inside(&std::fs::read("/proc/self/mountinfo").ok()?, root)
}

/// The first mount point inside `root` that `mountinfo` lists: the fifth
/// field of a line, a space, tab, newline or backslash in it written as three
/// octal digits.
#[cfg(target_os = "linux")]
fn inside(mountinfo: &[u8], root: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    mountinfo.split(|b| *b == b'\n').find_map(|line| {
        let field = line.split(|b| *b == b' ').nth(4)?;
        let mut name = Vec::with_capacity(field.len());
        let mut at = 0;
        while at < field.len() {
            let octal = field.get(at + 1..at + 4).filter(|o| field[at] == b'\\' && o.iter().all(|c| (b'0'..=b'7').contains(c)));
            if let Some(o) = octal {
                name.push(o.iter().fold(0u8, |n, c| n.wrapping_mul(8).wrapping_add(c - b'0')));
                at += 4;
            } else {
                name.push(field[at]);
                at += 1;
            }
        }
        let point = PathBuf::from(std::ffi::OsString::from_vec(name));
        (point != root && point.starts_with(root)).then_some(point)
    })
}

/// Whether `path` was last written more than `secs` ago: a fetch or an
/// unpack of another SmartCut still going on keeps its own fresh.
fn stale(path: &Path, secs: u64) -> bool {
    std::fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age.as_secs() > secs)
}

/// Ask whether there is a newer release for this packaging. `None` where
/// there is not.
pub fn check() -> Result<Option<Found>, String> {
    let asset = kind().asset().ok_or_else(|| {
        tr!("この形式のパッケージは自動更新の対象外です", "This packaging is not updated from here")
            .to_string()
    })?;
    let body = agent()
        .get(&manifest_url())
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .map_err(|e| e.to_string())?;
    let found = read_manifest(&body, asset, current())?;
    with_state(|s| s.found = found.clone());
    Ok(found)
}

/// The manifest, read for `asset`, against version `now`.
fn read_manifest(body: &str, asset: &str, now: (u64, u64, u64)) -> Result<Option<Found>, String> {
    let manifest: Manifest = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let version = parse_version(&manifest.version)
        .ok_or_else(|| format!("version {:?}", manifest.version))?;
    if version <= now {
        return Ok(None);
    }
    // Newer, but nothing of this packaging in it: as good as no release, for
    // this copy.
    let Some(file) = manifest.files.get(asset) else {
        return Ok(None);
    };
    if !plain_name(&file.name) || !fits(asset, &file.name) || file.size == 0 || file.size > LARGEST {
        return Err(format!("file {:?}", file.name));
    }
    let v = format!("{}.{}.{}", version.0, version.1, version.2);
    Ok(Some(Found {
        page: format!("{PAGE_BASE}/v{v}"),
        current: env!("CARGO_PKG_VERSION").into(),
        size: file.size,
        name: file.name.clone(),
        version: v,
    }))
}

/// Ask a fetch under way to stop.
pub fn cancel() {
    STOP.store(true, Ordering::SeqCst);
}

/// Fetch what [`check`] found, check its signature, and make it ready to put
/// in place. `progress` hears `(done, total)` in bytes.
pub fn fetch(app: &tauri::AppHandle, progress: impl FnMut(u64, u64)) -> Result<String, String> {
    if FETCHING.swap(true, Ordering::SeqCst) {
        return Err(tr!("ダウンロードは実行中です", "Already downloading").into());
    }
    STOP.store(false, Ordering::SeqCst);
    let out = fetch_now(app, progress);
    FETCHING.store(false, Ordering::SeqCst);
    out
}

fn fetch_now(app: &tauri::AppHandle, mut progress: impl FnMut(u64, u64)) -> Result<String, String> {
    let found = with_state(|s| s.found.clone())
        .ok_or_else(|| tr!("先に更新を確認してください", "Check for updates first").to_string())?;
    if with_state(|s| s.staged.as_ref().is_some_and(|st| st.version == found.version)) {
        return Ok(found.version);
    }
    let k = kind();
    let dir = k.staging(app).ok_or("no staging folder")?;
    // First: the two after it make folders to ask in.
    still_there(k)?;
    writable(&dir)?;
    swappable(k)?;
    let url = file_url(&found.version, &found.name);
    let file = dir.join(&found.name);

    // The signature first: it is small, and a release without one is not
    // worth 200 MB of anybody's line.
    let sig_text = agent()
        .get(&format!("{url}.minisig"))
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .with_config()
        .limit(4096)
        .read_to_string()
        .map_err(|e| e.to_string())?;
    let key = minisign_verify::PublicKey::decode(PUBLIC_KEY.trim()).map_err(|e| e.to_string())?;
    let sig = minisign_verify::Signature::decode(sig_text.trim()).map_err(|e| e.to_string())?;
    let expect = format!("SmartCut {} {}", found.version, found.name);
    if sig.trusted_comment() != expect {
        return Err(trf!(
            "署名の内容がファイルと一致しません: {}",
            "The signature is for something else: {}",
            sig.trusted_comment()
        ));
    }
    let mut verifier = key.verify_stream(&sig).map_err(|e| e.to_string())?;

    // This process's own: another SmartCut fetching into the same folder
    // would otherwise write the same file, and the bytes checked as they came
    // would not be the bytes on the disk.
    let part = dir.join(format!("{}.{}.part", found.name, std::process::id()));
    let mut resp = agent().get(&url).call().map_err(|e| e.to_string())?;
    let mut reader = resp.body_mut().with_config().limit(found.size + 1).reader();
    // Made here, not before the signature was fetched: until a file is in
    // it, the start of another SmartCut removes it as left empty.
    // Made again once if an asking that had made it empty took it away
    // between the two (see `writable`).
    let mut made = Err(std::io::Error::other("not made"));
    for _ in 0..2 {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        made = std::fs::File::create(&part);
        if made.is_ok() || dir.is_dir() {
            break;
        }
    }
    let mut out = made.map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    let failed = |e: String| {
        let _ = std::fs::remove_file(&part);
        // Made for this file only, as a rule: not left empty beside the
        // install until the next start (a folder holding anything stays).
        let _ = std::fs::remove_dir(&dir);
        e
    };
    loop {
        if STOP.load(Ordering::SeqCst) {
            drop(out);
            return Err(failed(tr!("中止しました", "Stopped").into()));
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return Err(failed(e.to_string())),
        };
        verifier.update(&buf[..n]);
        if let Err(e) = out.write_all(&buf[..n]) {
            return Err(failed(e.to_string()));
        }
        done += n as u64;
        progress(done, found.size);
    }
    if let Err(e) = out.sync_all() {
        return Err(failed(e.to_string()));
    }
    drop(out);
    // The same wait for the disk as in `prepare`, and for an AppImage the last
    // moment before it replaces the program.
    if STOP.load(Ordering::SeqCst) {
        return Err(failed(tr!("中止しました", "Stopped").into()));
    }
    if done != found.size {
        return Err(failed(trf!(
            "ダウンロードしたファイルの大きさが違います（{} / {} バイト）",
            "The download is the wrong size ({} of {} bytes)",
            done,
            found.size
        )));
    }
    if verifier.finalize().is_err() {
        return Err(failed(
            tr!("署名を確認できませんでした。ファイルを破棄しました", "The signature did not verify; the file was discarded")
                .into(),
        ));
    }
    std::fs::rename(&part, &file).map_err(|e| failed(e.to_string()))?;

    if matches!(k, Kind::LinuxTar { .. } | Kind::WindowsPortable { .. }) {
        // Whatever was waiting in `new` is replaced by this one.
        with_state(|s| s.staged = None);
    }
    let path = prepare(k, &dir, &file, &found.version).inspect_err(|_| {
        let _ = std::fs::remove_file(&file);
        // As a failed fetch leaves it (see `failed`).
        let _ = std::fs::remove_dir(&dir);
    })?;
    // Which version the unpacked folder is, for a start after a way out that
    // could not put it in place (see `tidy`). The tar.gz's is there already
    // (see `make_new`), unless the start of another SmartCut took it away.
    if matches!(k, Kind::LinuxTar { .. } | Kind::WindowsPortable { .. })
        && waiting_version(&dir) != parse_version(&found.version)
    {
        std::fs::write(dir.join(NEW_VERSION), &found.version).map_err(|e| e.to_string())?;
    }
    with_state(|s| s.staged = Some(Staged { version: found.version.clone(), path }));
    smartcut_core::log::line(&format!("update: {} fetched and ready", found.version));
    Ok(found.version)
}

/// Beside the unpacked `new` folder: the version it holds.
const NEW_VERSION: &str = "new.version";

/// The version beside `new`, where there is one to read.
fn waiting_version(dir: &Path) -> Option<(u64, u64, u64)> {
    std::fs::read_to_string(dir.join(NEW_VERSION)).ok().and_then(|v| parse_version(v.trim()))
}

/// Make the fetched `file` ready to put in place, and say what is to be
/// started on the way out.
fn prepare(k: &Kind, dir: &Path, file: &Path, version: &str) -> Result<PathBuf, String> {
    match k {
        Kind::WindowsSetup => Ok(file.to_path_buf()),
        Kind::AppImage { image } => {
            // In place now: the running program is a mount of the file it was
            // started from, which keeps it open whatever its name comes to.
            // An ELF with the AppImage type-2 mark, or it does not replace
            // the program.
            let head = head_of(file);
            if !runs_here(&head) || &head[8..11] != b"AI\x02" {
                return Err("the file is not an AppImage".into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))
                    .map_err(|e| e.to_string())?;
            }
            still_there(k)?;
            std::fs::rename(file, image).map_err(|e| e.to_string())?;
            // Nothing else is kept there: not left lying beside the image.
            let _ = std::fs::remove_dir(dir);
            Ok(image.clone())
        }
        Kind::LinuxTar { .. } | Kind::WindowsPortable { .. } => {
            // Unpacked under a name of this process's own and only then made
            // `new`: the start of another SmartCut clears a `new` it finds
            // with no `new.version` beside it, which is what a `new` being
            // unpacked looks like.
            let unpacking = dir.join(format!("unpack-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&unpacking);
            let unpacked = if matches!(k, Kind::LinuxTar { .. }) {
                unpack_tar(file, &unpacking)
            } else {
                unpack_zip(file, &unpacking)
            };
            let _ = std::fs::remove_file(file);
            let checked = unpacked.and_then(|()| {
                let top = only_folder(&unpacking)?;
                if is_tree(k, &top) {
                    Ok(top)
                } else {
                    Err("the archive is not a SmartCut folder".to_string())
                }
            });
            // On the disk before it can be put in place: what was only just
            // written is in memory for half a minute, while the renames of
            // the swap, and the removal of the old folder at the next start,
            // reach the disk in seconds. A power cut in between would leave a
            // SmartCut of empty files and no old one.
            let checked = checked.and_then(|top| on_disk(&[&unpacking]).map(|()| top).map_err(|e| e.to_string()));
            // 中止 pressed since the last byte came: the disk can take a
            // while, and the update was then "ready" all the same.
            let checked = checked.and_then(|top| {
                if STOP.load(Ordering::SeqCst) {
                    return Err(tr!("中止しました", "Stopped").into());
                }
                Ok(top)
            });
            let top = match checked {
                Ok(top) => top,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&unpacking);
                    return Err(e);
                }
            };
            if let Err(e) = make_new(k, dir, &unpacking, version) {
                let _ = std::fs::remove_dir_all(&unpacking);
                return Err(e);
            }
            Ok(dir.join("new").join(top.file_name().ok_or("no name")?))
        }
        Kind::Elsewhere(_) => Err("nothing to update".into()),
    }
}

/// `unpacking`, which holds release `version` whole, made `new`.
fn make_new(k: &Kind, dir: &Path, unpacking: &Path, version: &str) -> Result<(), String> {
    let tar = matches!(k, Kind::LinuxTar { .. });
    let new = dir.join("new");
    let noted = dir.join(NEW_VERSION);
    // Not a release waiting there but the tree one replaced, with the user's
    // things in it (see `tidy`, which leaves one with no version for an
    // hour): put aside for the next start to take back. Where it cannot be
    // moved it is not thrown away either, and this update waits.
    if let (true, Ok(top)) = (tar, only_folder(&new)) {
        if waiting_version(dir).is_none_or(|v| v <= current()) {
            if let Err(e) = std::fs::rename(&top, aside(dir)) {
                if std::fs::symlink_metadata(&top).is_ok() {
                    return Err(unwritable(&top, &e));
                }
            }
        }
    }
    // What was waiting there (another version) is gone with it.
    let _ = std::fs::remove_file(&noted);
    // Out of its name in one step before it is deleted file by file: another
    // SmartCut on its way out may be about to put that very tree in place,
    // and is to find it whole or not at all.
    let going = dir.join(format!("unpack-{}-gone", std::process::id()));
    let _ = std::fs::remove_dir_all(&going);
    let _ = std::fs::rename(&new, &going);
    let _ = std::fs::remove_dir_all(&going);
    let _ = std::fs::remove_dir_all(&new);
    // Its version first, and on the disk: a kill or a power cut after the
    // rename left a newer release with no version beside it, which is what
    // the tree a swap replaced looks like. A version with no `new` is only
    // removed by the next start.
    if tar && std::fs::symlink_metadata(&new).is_err() {
        let wrote = std::fs::File::create(&noted).and_then(|mut f| {
            f.write_all(version.as_bytes())?;
            f.sync_all()
        });
        if let Err(e) = wrote {
            let _ = std::fs::remove_file(&noted);
            return Err(e.to_string());
        }
    }
    std::fs::rename(unpacking, &new).map_err(|e| {
        let _ = std::fs::remove_file(&noted);
        e.to_string()
    })
}

/// Whether `top` is a whole SmartCut of packaging `k`.
fn is_tree(k: &Kind, top: &Path) -> bool {
    match k {
        Kind::LinuxTar { .. } => {
            top.join("smartcut").is_file()
                && top.join("smartcut-cli").is_file()
                && runs_here(&head_of(&top.join("app/usr/bin/smartcut")))
        }
        Kind::WindowsPortable { .. } => top.join("smartcut.exe").is_file(),
        _ => false,
    }
}

/// The first bytes of `file`, zeros where it is shorter or unreadable.
fn head_of(file: &Path) -> [u8; 20] {
    let mut head = [0u8; 20];
    if let Ok(mut f) = std::fs::File::open(file) {
        let _ = f.read(&mut head);
    }
    head
}

/// The ELF machine this build runs on. Every file of a release is signed
/// alike, so a release with a build for another processor would hand this
/// one a program that does not start.
#[cfg(target_arch = "x86_64")]
const ELF_MACHINE: Option<u16> = Some(0x3E);
#[cfg(target_arch = "aarch64")]
const ELF_MACHINE: Option<u16> = Some(0xB7);
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const ELF_MACHINE: Option<u16> = None;

/// Whether `head` starts a little-endian ELF program for this processor.
fn runs_here(head: &[u8; 20]) -> bool {
    &head[..4] == b"\x7fELF"
        && head[5] == 1
        && ELF_MACHINE.is_none_or(|m| u16::from_le_bytes([head[18], head[19]]) == m)
}

/// The one folder an archive unpacked into `dir` holds.
fn only_folder(dir: &Path) -> Result<PathBuf, String> {
    let mut found = None;
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if found.replace(path).is_some() {
            return Err("the archive holds more than one folder".into());
        }
    }
    found.filter(|p| p.is_dir()).ok_or_else(|| "the archive is empty".into())
}

#[cfg(target_os = "linux")]
fn unpack_tar(file: &Path, into: &Path) -> Result<(), String> {
    let f = std::fs::File::open(file).map_err(|e| e.to_string())?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(f));
    archive.set_preserve_permissions(true);
    // `unpack` refuses an entry that would land outside `into`.
    // Its error names only the file it was writing: the reason (a full disk)
    // is underneath, and goes first.
    archive.unpack(into).map_err(|e| {
        let mut why: &dyn std::error::Error = &e;
        while let Some(under) = why.source() {
            why = under;
        }
        let (why, what) = (why.to_string(), e.to_string());
        if why == what { what } else { format!("{why}: {what}") }
    })
}

#[cfg(not(target_os = "linux"))]
fn unpack_tar(_: &Path, _: &Path) -> Result<(), String> {
    Err("tar.gz on Linux only".into())
}

#[cfg(windows)]
fn unpack_zip(file: &Path, into: &Path) -> Result<(), String> {
    let f = std::fs::File::open(file).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    // `extract` refuses an entry whose name would land outside `into`.
    archive.extract(into).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn unpack_zip(_: &Path, _: &Path) -> Result<(), String> {
    Err("zip on Windows only".into())
}

/// Everything written under `these`, all on one file system, put on the disk.
/// In one call for the whole file system: a commit for each of a tar.gz's 900
/// files takes far longer on a hard disk. That call also answers with an
/// error nobody has been told of yet about any other file there (a recording
/// that did not fit), so where it fails the files are asked one by one, each for
/// its own.
#[cfg(target_os = "linux")]
fn on_disk(these: &[&Path]) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn syncfs(fd: i32) -> i32;
    }
    let Some(first) = these.first() else { return Ok(()) };
    // SAFETY: a descriptor that is open across the call.
    if std::fs::File::open(first).is_ok_and(|at| unsafe { syncfs(at.as_raw_fd()) } == 0) {
        return Ok(());
    }
    these.iter().try_for_each(|p| each_on_disk(p))
}

/// `path`, or everything under it, one file at a time: the zip's dozen, or
/// the tar.gz's where the one call failed. Opened for writing on Windows,
/// which flushes no other handle; elsewhere a program that is running opens
/// only for reading. One that will not open -- a virus scanner is reading it
/// -- is passed over: it is whole, and only the wait for the disk is missed.
fn each_on_disk(path: &Path) -> std::io::Result<()> {
    let kind = std::fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        for entry in std::fs::read_dir(path)? {
            each_on_disk(&entry?.path())?;
        }
    } else if kind.is_file() {
        if let Ok(file) = std::fs::OpenOptions::new().read(true).write(cfg!(windows)).open(path) {
            file.sync_all()?;
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn on_disk(these: &[&Path]) -> std::io::Result<()> {
    these.iter().try_for_each(|p| each_on_disk(p))
}

/// Start again into the new version on the way out, once it has been put in
/// place. Refused while another SmartCut is open where putting it in place
/// would close it.
pub fn want_restart(app: &tauri::AppHandle) -> Result<(), String> {
    if with_state(|s| s.staged.is_none()) {
        return Err(tr!("更新はまだダウンロードされていません", "The update has not been downloaded").into());
    }
    if crate::batch_live(app.clone()) {
        return Err(tr!(
            "バッチ出力ツールが動いています。ツールを閉じてから更新してください",
            "The batch tool is running. Close it before updating"
        )
        .into());
    }
    // What is to be started is there by its name.
    still_there(kind())?;
    if let Kind::LinuxTar { root } = kind() {
        if tree_in_use(root) {
            return Err(tr!(
                "同じフォルダーからほかの SmartCut かコマンドライン版が動いています。閉じてから更新してください",
                "Another SmartCut or the command-line tool is running from the same folder. Close it before updating"
            )
            .into());
        }
        // Mounted, or made read-only, since the download: said now, not after
        // a restart into the same old version.
        no_mount(kind())?;
        may_swap(root)?;
    }
    if matches!(kind(), Kind::WindowsSetup | Kind::WindowsPortable { .. }) && others_running() {
        return Err(tr!(
            "ほかの SmartCut のウィンドウかコマンドライン版が動いています。閉じてから更新してください",
            "Another SmartCut window or the command-line tool is running. Close it before updating"
        )
        .into());
    }
    with_state(|s| s.restart = true);
    Ok(())
}

/// The close that was to start the new version was called off.
pub fn no_restart() {
    with_state(|s| s.restart = false);
}

/// Whether a SmartCut of this user other than this one is running, the
/// command line's cutter included: the installer closes the windows it finds
/// but not that, and cannot write over it or the libraries it has loaded.
#[cfg(windows)]
fn others_running() -> bool {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let user = std::env::var("USERNAME").unwrap_or_default();
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("USERNAME eq {user}"), "/FO", "CSV", "/NH"])
        .creation_flags(NO_WINDOW)
        .output();
    match out {
        Ok(o) => another_in(&String::from_utf8_lossy(&o.stdout)),
        // Not known: say so the safe way.
        Err(_) => true,
    }
}

/// Whether `tasklist`'s CSV lines (`"smartcut.exe","1234",...`) hold a second
/// SmartCut or a cutter.
#[cfg_attr(not(windows), allow(dead_code))]
fn another_in(list: &str) -> bool {
    let count = |name: &str| {
        let head = format!("\"{name}\",");
        list.lines().filter(|l| l.trim_start().to_ascii_lowercase().starts_with(&head)).count()
    };
    count("smartcut.exe") > 1 || count("smartcut-cli.exe") > 0
}

#[cfg(not(windows))]
fn others_running() -> bool {
    false
}

/// Whether a SmartCut other than this one runs out of `root`. The tar.gz is
/// put in place by renaming its folder, and a SmartCut still running out of
/// the old one goes on starting WebKit's helper processes by the path it was
/// given -- which would then be the new version's.
///
/// The program's own binary and nothing else: WebKit's helpers are in the
/// folder too, and this one's own are still running on the way out. Counted
/// as another SmartCut, they kept the folder from ever being replaced.
#[cfg(target_os = "linux")]
fn tree_in_use(root: &Path) -> bool {
    let me = std::process::id().to_string();
    let program = root.join("app/usr/bin/smartcut");
    // The cutter too: a cut it is writing into the folder by a relative name
    // would go on into the folder put aside.
    let cutter = root.join("app/usr/bin/smartcut-cli");
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return true;
    };
    procs.flatten().any(|p| {
        let name = p.file_name();
        let name = name.to_string_lossy();
        name.bytes().all(|b| b.is_ascii_digit())
            && name != me
            && std::fs::read_link(p.path().join("exe")).is_ok_and(|exe| exe == program || exe == cutter)
    })
}

#[cfg(not(target_os = "linux"))]
fn tree_in_use(_: &Path) -> bool {
    false
}

/// On the way out: put what was fetched in place, and start the new version
/// if that was asked for. Last of what the program does.
pub fn on_exit() {
    let (staged, restart) = with_state(|s| (s.staged.take(), s.restart));
    let Some(staged) = staged else { return };
    let started = match kind() {
        Kind::WindowsSetup => {
            // Only when asked: the installer is a window of its own, and one
            // turning up after the program was simply closed would be a
            // surprise. Left in the cache for the next start to offer again.
            if !restart {
                return;
            }
            let mut run = std::process::Command::new(&staged.path);
            run.args(["/P", "/R", "/UPDATE"]);
            run.spawn().map(drop)
        }
        Kind::AppImage { image } => {
            if !restart {
                return;
            }
            let mut run = crate::desktop_command(&image.to_string_lossy());
            // Where this one was unpacked rather than mounted
            // (`--appimage-extract-and-run`, on a machine without FUSE), the
            // new one is told to do the same: the option was on the command
            // line, and without it the image only says it cannot be mounted.
            if unpacked_image(std::env::var_os("APPDIR").as_deref()) {
                run.env("APPIMAGE_EXTRACT_AND_RUN", "1");
            }
            run.spawn().map(drop)
        }
        Kind::LinuxTar { root } => {
            // Left unpacked, for the next start to offer and the next way
            // out to put in place (see `tidy`). The folder is renamed only
            // over a whole tree: the start of another SmartCut may have
            // cleared `new` since it was made.
            let left = if tree_in_use(root) {
                Some("another SmartCut runs out of the folder; left for later".to_string())
            } else if let Err(e) = still_there(kind()) {
                // Moved, renamed or deleted since: a new one is not put where
                // the user no longer has any, nor over what stands there now.
                Some(e)
            } else if let Err(e) = no_mount(kind()) {
                // As it is now: a disk may have been mounted in it since.
                Some(e)
            } else if !is_tree(kind(), &staged.path) {
                Some(format!("{} is not a whole SmartCut; not put in place", staged.path.display()))
            } else {
                swap_folder(root, &staged.path).err()
            };
            if let Some(e) = &left {
                smartcut_core::log::line(&format!("update: {e}"));
            }
            // Asked to start again: the window said it would, so the one
            // there is is started, new or not.
            if !restart {
                return;
            }
            crate::desktop_command(&root.join("smartcut").to_string_lossy()).spawn().map(drop)
        }
        Kind::WindowsPortable { dir } => {
            // Another SmartCut would go on with the old program and the new
            // libraries. Which folder it runs from is not known here, so any
            // of this user's: left for a later way out, as the tar.gz is.
            let left = if others_running() {
                Some("another SmartCut is running; left for later".to_string())
            } else if !is_tree(kind(), &staged.path) {
                Some(format!("{} is not a whole SmartCut; not put in place", staged.path.display()))
            } else {
                swap_files(dir, &staged.path).err()
            };
            if let Some(e) = &left {
                smartcut_core::log::line(&format!("update: {e}"));
            }
            if !restart {
                return;
            }
            std::process::Command::new(dir.join("smartcut.exe")).spawn().map(drop)
        }
        Kind::Elsewhere(_) => return,
    };
    if let Err(e) = started {
        smartcut_core::log::line(&format!("update: could not start the new version: {e}"));
    }
}

/// Whether `appdir` is where the AppImage runtime unpacks an image it was
/// asked not to mount.
fn unpacked_image(appdir: Option<&std::ffi::OsStr>) -> bool {
    appdir
        .and_then(|d| Path::new(d).file_name())
        .is_some_and(|n| n.to_string_lossy().starts_with("appimage_extracted_"))
}

/// Where what is replaced goes, to be removed at the next start.
fn aside(staging: &Path) -> PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    staging.join(format!("old-{now}-{}", std::process::id()))
}

/// The tar.gz: `root` renamed aside and `new` put in its name. Put back as
/// it was if the second rename fails. What the user kept in the folder --
/// anything at its top the release does not have, a cut written there, a
/// project -- is moved into the new folder: what is aside is removed at the
/// next start.
fn swap_folder(root: &Path, new: &Path) -> Result<(), String> {
    let staging = root.parent().ok_or("no parent")?.join(".smartcut-update");
    let old = aside(&staging);
    open_as(root, new);
    if exchange(root, new) {
        // One step: there is no moment with nothing in `root`'s name. The old
        // folder is now where the new one was.
        if std::fs::rename(new, &old).is_err() {
            // Still in `new`, which goes with the next start's tidy all the
            // same; the user's files are taken from there.
            keep_theirs(new, root);
            return Ok(());
        }
    } else {
        std::fs::rename(root, &old).map_err(|e| format!("{}: {e}", root.display()))?;
        if let Err(e) = std::fs::rename(new, root) {
            let _ = std::fs::rename(&old, root);
            return Err(format!("{}: {e}", new.display()));
        }
    }
    keep_theirs(&old, root);
    let _ = std::fs::remove_dir_all(staging.join("new"));
    let _ = std::fs::remove_file(staging.join(NEW_VERSION));
    Ok(())
}

/// `new` given the group and the permissions `root` has. The archive's own let
/// everybody read, and a folder the user had closed to others (`0700`), with
/// their recordings and projects in it, was open to them after an update.
/// Where the group cannot be given -- one the user is not in -- the one it
/// has gets no more than everybody does. Left as unpacked where `root` is
/// read-only: that one is not swapped, and `new` has to stay removable.
#[cfg(unix)]
fn open_as(root: &Path, new: &Path) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (Ok(was), Ok(is)) = (std::fs::metadata(root), std::fs::metadata(new)) else { return };
    let mode = was.mode() & 0o7777;
    if mode & 0o700 != 0o700 {
        return;
    }
    let given = was.gid() == is.gid() || std::os::unix::fs::chown(new, None, Some(was.gid())).is_ok();
    let mode = if given && acl_as(root, new) {
        mode
    } else {
        (mode & 0o1707) | ((mode & 0o007) << 3)
    };
    let _ = std::fs::set_permissions(new, std::fs::Permissions::from_mode(mode));
}

/// `new` given the access list `root` has, if any (`setfacl`): with one, the
/// group's bits of the mode are the most anybody in the list has, and set on a
/// folder without it they were the group's own. `false` where it has one that
/// cannot be given.
#[cfg(target_os = "linux")]
fn acl_as(root: &Path, new: &Path) -> bool {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn getxattr(path: *const c_char, name: *const c_char, value: *mut c_void, size: usize) -> isize;
        fn setxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: usize, flags: c_int) -> c_int;
    }
    const ERANGE: i32 = 34;
    let at = |p: &Path| CString::new(p.as_os_str().as_bytes());
    let (Ok(from), Ok(to)) = (at(root), at(new)) else { return false };
    let mut list = [0u8; 4096];
    [c"system.posix_acl_access", c"system.posix_acl_default"].iter().all(|name| {
        // SAFETY: NUL-terminated paths and names, and `list` with its own size.
        let n = unsafe { getxattr(from.as_ptr(), name.as_ptr(), list.as_mut_ptr().cast(), list.len()) };
        if n < 0 {
            return std::io::Error::last_os_error().raw_os_error() != Some(ERANGE);
        }
        // SAFETY: as above; the call before wrote `n` bytes of `list`.
        unsafe { setxattr(to.as_ptr(), name.as_ptr(), list.as_ptr().cast(), n as usize, 0) == 0 }
    })
}

#[cfg(all(unix, not(target_os = "linux")))]
fn acl_as(_: &Path, _: &Path) -> bool {
    true
}

#[cfg(not(unix))]
fn open_as(_: &Path, _: &Path) {}

/// The names at the top of the tar.gz's folder, in every release so far: the
/// release's, never the user's. A release that adds a name at the top adds it
/// here too, or its old copy is left aside at every update (kept, not lost).
/// But a name added here is also removed from what an OLDER release's swap
/// left aside: a user's own file of that name in the old folder clashed with
/// the new release's and stayed aside (`keep_theirs`), and the first start of
/// the release that lists it would remove it. So the top of the folder does
/// not change between releases.
const TAR_TOP: [&str; 5] = ["LICENSE", "README.txt", "app", "smartcut", "smartcut-cli"];

fn is_release_name(name: &std::ffi::OsStr) -> bool {
    TAR_TOP.iter().any(|t| name == *t)
}

/// Move what is at the top of `old` and not of `new` into `new`: the user's,
/// so never one of the release's own names.
fn keep_theirs(old: &Path, new: &Path) {
    let Ok(entries) = std::fs::read_dir(old) else { return };
    for entry in entries.flatten() {
        if is_release_name(&entry.file_name()) {
            continue;
        }
        let to = new.join(entry.file_name());
        if std::fs::symlink_metadata(&to).is_err() {
            if let Err(e) = move_kept(&entry.path(), &to) {
                smartcut_core::log::line(&format!("update: {} not kept: {e}", entry.path().display()));
            }
        }
    }
}

/// `rename`, and for a folder that is read-only -- one copied off a disc keeps
/// the disc's `r-x` -- with its write permission lent for the move: a folder
/// moved into another folder needs it (its `..` changes), and without it the
/// user's folder stayed aside, where the next start's tidy removed it.
fn move_kept(from: &Path, to: &Path) -> std::io::Result<()> {
    let refused = match std::fs::rename(from, to) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => e,
        done => return done,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::symlink_metadata(from) else { return Err(refused) };
        let mode = meta.permissions().mode();
        if !meta.is_dir() || mode & 0o200 != 0 {
            return Err(refused);
        }
        if std::fs::set_permissions(from, std::fs::Permissions::from_mode(mode | 0o200)).is_err() {
            return Err(refused);
        }
        let moved = std::fs::rename(from, to);
        let _ = std::fs::set_permissions(if moved.is_ok() { to } else { from }, std::fs::Permissions::from_mode(mode));
        moved
    }
    #[cfg(not(unix))]
    Err(refused)
}

/// Clear `aside`, a tar.gz folder put aside by a swap: the user's things moved
/// into `root`, the release's removed, and whatever could be neither left
/// where it is -- only ever a release's own name is removed.
fn clear_aside(aside: &Path, root: &Path) {
    keep_theirs(aside, root);
    // The new one on the disk before the old one goes: a release up to 0.9.17
    // put it in place without waiting for that (see `prepare`).
    let release: Vec<PathBuf> = TAR_TOP.iter().map(|t| root.join(t)).filter(|p| p.exists()).collect();
    if let Err(e) = on_disk(&release.iter().map(PathBuf::as_path).collect::<Vec<_>>()) {
        smartcut_core::log::line(&format!("update: {} left where it is: {e}", aside.display()));
        return;
    }
    if let Ok(entries) = std::fs::read_dir(aside) {
        for entry in entries.flatten() {
            let path = entry.path();
            if is_release_name(&entry.file_name()) {
                let real_dir = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
                let _ = if real_dir { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            } else {
                smartcut_core::log::line(&format!("update: {} left where it is", path.display()));
            }
        }
    }
    let _ = std::fs::remove_dir(aside);
}

/// `a` and `b` swapped in one rename, where the file system can.
#[cfg(target_os = "linux")]
fn exchange(a: &Path, b: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn renameat2(
            olddirfd: i32,
            oldpath: *const std::ffi::c_char,
            newdirfd: i32,
            newpath: *const std::ffi::c_char,
            flags: u32,
        ) -> i32;
    }
    const AT_FDCWD: i32 = -100;
    const RENAME_EXCHANGE: u32 = 2;
    let (Ok(a), Ok(b)) = (
        std::ffi::CString::new(a.as_os_str().as_bytes()),
        std::ffi::CString::new(b.as_os_str().as_bytes()),
    ) else {
        return false;
    };
    // SAFETY: two NUL-terminated paths that live across the call.
    unsafe { renameat2(AT_FDCWD, a.as_ptr(), AT_FDCWD, b.as_ptr(), RENAME_EXCHANGE) == 0 }
}

#[cfg(not(target_os = "linux"))]
fn exchange(_: &Path, _: &Path) -> bool {
    false
}

/// What is at the top of the unpacked zip, the program itself last. Killed on
/// the way with the program moved and a library not, the next start was the
/// new version's: it saw its own version waiting, without a program in it, and
/// threw the rest away. Until the program has moved, the next start is the old
/// version's, which finds a whole one waiting and goes on with it.
fn program_last(new: &Path) -> std::io::Result<Vec<std::fs::DirEntry>> {
    let mut all = std::fs::read_dir(new)?.collect::<Result<Vec<_>, _>>()?;
    all.sort_by_key(|e| e.file_name().eq_ignore_ascii_case("smartcut.exe"));
    Ok(all)
}

/// The zip: each thing at the top of `new` put into `dir`, what it replaces
/// renamed aside first. Windows lets a running program and the libraries it
/// has loaded be renamed but not written. Everything moved is moved back if
/// any of it fails.
fn swap_files(dir: &Path, new: &Path) -> Result<(), String> {
    let staging = dir.join(".update");
    let old = aside(&staging);
    std::fs::create_dir_all(&old).map_err(|e| e.to_string())?;
    let mut done: Vec<(PathBuf, Option<PathBuf>, PathBuf)> = Vec::new();
    // Back into `new`, not thrown away: it stays waiting for the next way
    // out, and with a file missing from it that would put half a release
    // in place.
    let undo = |done: &[(PathBuf, Option<PathBuf>, PathBuf)]| {
        for (target, was, from) in done.iter().rev() {
            if std::fs::rename(target, from).is_err() {
                let _ = std::fs::remove_file(target);
            }
            if let Some(was) = was {
                let _ = std::fs::rename(was, target);
            }
        }
    };
    for entry in program_last(new).map_err(|e| e.to_string())? {
        let name = entry.file_name();
        let target = dir.join(&name);
        let mut was = None;
        if target.exists() {
            let to = old.join(&name);
            if let Err(e) = std::fs::rename(&target, &to) {
                undo(&done);
                return Err(format!("{}: {e}", target.display()));
            }
            was = Some(to);
        }
        if let Err(e) = std::fs::rename(entry.path(), &target) {
            if let Some(was) = &was {
                let _ = std::fs::rename(was, &target);
            }
            undo(&done);
            return Err(format!("{}: {e}", target.display()));
        }
        done.push((target, was, entry.path()));
    }
    let _ = std::fs::remove_dir_all(staging.join("new"));
    let _ = std::fs::remove_file(staging.join(NEW_VERSION));
    Ok(())
}

/// At the start: remove what an update renamed aside and anything a fetch
/// left half done. For the installer, offer what was fetched last time and
/// not yet installed.
pub fn tidy(app: &tauri::AppHandle) {
    let Some(dir) = kind().staging(app) else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    let mut old: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let swaps = matches!(kind(), Kind::LinuxTar { .. } | Kind::WindowsPortable { .. });
        if name.starts_with("old-") {
            // Made only by the two that swap, so not an AppImage's to clear:
            // a tar.gz's start does it, and takes back first what was written
            // into it after the swap -- a terminal whose folder was the one
            // put aside writes `./smartcut-cli ... -o cut.ts` there.
            if let Kind::LinuxTar { root } = kind() {
                keep_theirs(&path, root);
                old.push(path);
            } else if swaps {
                // The zip's: only the files the release replaced.
                let _ = std::fs::remove_dir_all(&path);
            }
        } else if name.starts_with("unpack-") {
            // Left by an unpack that never finished; one still going on is
            // younger than this.
            if stale(&path, 3600) {
                let _ = std::fs::remove_dir_all(&path);
            }
        } else if (name == "new" || name == NEW_VERSION) && !swaps {
            // The folder is shared by everything in the same parent folder:
            // a tar.gz unpacked beside this AppImage waits here for its own
            // way out.
        } else if name == "new" {
            // Unpacked by a session whose way out could not put it in place
            // -- another SmartCut was running out of the folder. Offered
            // again, as ready, if it is still newer than this one.
            let version = waiting_version(&dir);
            // No version yet beside a `new` just put there: another SmartCut's
            // fetch writes the version only after its `prepare` has made `new`
            // (the zip's, and the tar.gz's up to 0.9.18). Left for an hour, as
            // an unpack still going on is.
            if version.is_none() && !stale(&path, 3600) {
                continue;
            }
            let top = only_folder(&path).ok().filter(|top| is_tree(kind(), top));
            match (version, top) {
                (Some(v), Some(top)) if v > current() => {
                    with_state(|s| {
                        s.staged = Some(Staged { version: format!("{}.{}.{}", v.0, v.1, v.2), path: top })
                    })
                }
                (v, _) => {
                    // This very version waiting in `new`: a swap cut short
                    // between its two renames (a power cut) left there the
                    // tree it replaced, with the user's things still in it.
                    // Put aside as any old tree is, not thrown away. An older
                    // version too: a newer release may have been unpacked
                    // over the folder by hand since. And one with no version
                    // to read: the power cut can take that small file's few
                    // bytes with it.
                    if let (Kind::LinuxTar { root }, Ok(top)) = (kind(), only_folder(&path)) {
                        if v.is_none_or(|v| v <= current()) {
                            let put = aside(&dir);
                            if std::fs::rename(&top, &put).is_err() {
                                // Not thrown away with `new` either: tried
                                // again at the next start.
                                smartcut_core::log::line(&format!("update: {} left where it is", top.display()));
                                continue;
                            }
                            keep_theirs(&put, root);
                            old.push(put);
                        }
                    }
                    let _ = std::fs::remove_dir_all(&path);
                    let _ = std::fs::remove_file(dir.join(NEW_VERSION));
                }
            }
        } else if name == NEW_VERSION {
            // Read with `new`, above; gone with it when that is.
            if !dir.join("new").is_dir() {
                let _ = std::fs::remove_file(&path);
            }
        } else if name.ends_with(".part") {
            // Not one another SmartCut is still writing.
            if stale(&path, 600) {
                let _ = std::fs::remove_file(&path);
            }
        } else if left_fetched(&name) {
            // A whole file fetched and checked, whose unpacking never finished:
            // the program was closed (or killed) while it was being made
            // ready, and nothing else ever removes it. Not one another
            // SmartCut is unpacking now.
            if stale(&path, 3600) && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                let _ = std::fs::remove_file(&path);
            }
        } else if matches!(kind(), Kind::WindowsSetup) && name.ends_with("-setup.exe") {
            // A version this one already is or has passed is of no more use.
            let version = name.split('_').nth(1).and_then(parse_version);
            match version {
                Some(v) if v > current() => with_state(|s| {
                    s.staged = Some(Staged {
                        version: format!("{}.{}.{}", v.0, v.1, v.2),
                        path: path.clone(),
                    })
                }),
                _ => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
    // Off this thread, which has yet to put the window up: the disk may have
    // gigabytes of somebody else's to write first (a recording being copied),
    // and the program looked as if it had not started. Cut short by a quit,
    // it is taken up again at the next start.
    if let (false, Kind::LinuxTar { root }) = (old.is_empty(), kind()) {
        std::thread::spawn(move || {
            for path in &old {
                clear_aside(path, root);
            }
            let _ = std::fs::remove_dir(&dir);
        });
        return;
    }
    // Nothing left in it: not left lying about beside somebody's AppImage.
    let _ = std::fs::remove_dir(&dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_three_numbers() {
        assert_eq!(parse_version("0.9.1"), Some((0, 9, 1)));
        assert_eq!(parse_version("1.0.0"), Some((1, 0, 0)));
        assert_eq!(parse_version("1.0"), None);
        assert_eq!(parse_version("1.0.0-rc1"), None);
        assert_eq!(parse_version("1.0.0.0"), None);
        assert_eq!(parse_version("1..0"), None);
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
        // This build's own: a pre-release is never below every release, and
        // the release it comes before is newer than it; no older one is.
        assert_eq!(own_version("0.9.4"), (0, 9, 4));
        assert_eq!(own_version("1.0.0+build.5"), (1, 0, 0));
        let rc = own_version("1.0.0-rc1");
        assert!((1, 0, 0) > rc && rc > (0, 9, 99));
        assert_eq!(own_version("0.9.5-rc.1+x"), (0, 9, 4));
        assert_eq!(own_version("0.10.0-beta"), (0, 9, u64::MAX));
        assert_eq!(own_version("junk"), (0, 0, 0));
        let found = read_manifest(
            r#"{"version":"1.0.0","files":{"appimage":{"name":"SmartCut_1.0.0_amd64.AppImage","size":5}}}"#,
            "appimage",
            rc,
        );
        assert!(matches!(found, Ok(Some(_))));
    }

    #[test]
    fn names_are_plain() {
        assert!(plain_name("SmartCut_0.9.1_amd64.AppImage"));
        assert!(plain_name("smartcut-portable-x64-0.9.1.zip"));
        assert!(!plain_name("../x"));
        assert!(!plain_name("a/b"));
        assert!(!plain_name(".hidden"));
        assert!(!plain_name("a?b"));
        assert!(!plain_name(""));
    }

    #[test]
    fn manifest_is_read_for_one_packaging() {
        let body = r#"{"version":"0.9.1","files":{
            "appimage":{"name":"SmartCut_0.9.1_amd64.AppImage","size":10},
            "linux-tar":{"name":"../evil","size":10}}}"#;
        let found = read_manifest(body, "appimage", (0, 9, 0)).unwrap().unwrap();
        assert_eq!(found.version, "0.9.1");
        assert_eq!(found.name, "SmartCut_0.9.1_amd64.AppImage");
        assert_eq!(found.page, "https://github.com/DeepRegular/SmartCut/releases/tag/v0.9.1");
        // Not newer: nothing.
        assert!(read_manifest(body, "appimage", (0, 9, 1)).unwrap().is_none());
        // Newer, but not for this packaging.
        assert!(read_manifest(body, "windows-setup", (0, 9, 0)).unwrap().is_none());
        // A name that is not a file name is refused.
        assert!(read_manifest(body, "linux-tar", (0, 9, 0)).is_err());
        // Another packaging's file, signed alike, is refused.
        let other = r#"{"version":"0.9.1","files":{
            "appimage":{"name":"SmartCut-0.9.1-linux-x86_64.tar.gz","size":10},
            "linux-tar":{"name":"SmartCut_0.9.1_amd64.AppImage","size":10},
            "windows-setup":{"name":"smartcut-portable-x64-0.9.1.zip","size":10},
            "windows-portable":{"name":"SmartCut_0.9.1_x64-setup.exe","size":10}}}"#;
        for asset in ["appimage", "linux-tar", "windows-setup", "windows-portable"] {
            assert!(read_manifest(other, asset, (0, 9, 0)).is_err(), "{asset}");
        }
        assert!(fits("linux-tar", "SmartCut-0.9.1-linux-x86_64.tar.gz"));
        assert!(fits("windows-setup", "SmartCut_0.9.1_x64-setup.exe"));
        assert!(fits("windows-portable", "smartcut-portable-x64-0.9.1.zip"));
        // What tidy takes for a fetched file left unprepared: the three that
        // are unpacked or renamed, never the installer, a part or the rest.
        assert!(left_fetched("SmartCut-0.9.7-linux-x86_64.tar.gz"));
        assert!(left_fetched("SmartCut_0.9.7_amd64.AppImage"));
        assert!(left_fetched("smartcut-portable-x64-0.9.7.zip"));
        for other in ["SmartCut_0.9.7_x64-setup.exe", "SmartCut-0.9.7-linux-x86_64.tar.gz.12.part", "new", "new.version", ".tar.gz", "other-tool-2.1.zip", "Smart.zip"] {
            assert!(!left_fetched(other), "{other}");
        }
    }

    #[test]
    fn the_built_in_key_reads() {
        assert!(minisign_verify::PublicKey::decode(PUBLIC_KEY.trim()).is_ok());
    }

    #[test]
    fn folder_swap_puts_back_on_failure() {
        let base = std::env::temp_dir().join(format!("sc-upd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("SmartCut");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("v"), "old").unwrap();
        // No new folder: the second rename fails and the old one comes back.
        assert!(swap_folder(&root, &base.join("missing")).is_err());
        assert_eq!(std::fs::read_to_string(root.join("v")).unwrap(), "old");
        let new = base.join(".smartcut-update/new/SmartCut-x");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("v"), "new").unwrap();
        std::fs::write(root.join("mine.ts"), "cut").unwrap();
        std::fs::create_dir_all(root.join("projects")).unwrap();
        std::fs::write(root.join("projects/a.scproj"), "{}").unwrap();
        // Closed to others by the user, and so afterwards.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let set = |p: &Path, mode| std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
            set(&new, 0o755);
            set(&root, 0o555);
            open_as(&root, &new);
            assert_eq!(mode(&new), 0o755);
            // Its group too, another of the user's, with what goes with one.
            use std::os::unix::fs::MetadataExt;
            let gid = |p: &Path| std::fs::metadata(p).unwrap().gid();
            let own = gid(&root);
            let groups = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
            let others = groups.lines().find_map(|l| l.strip_prefix("Groups:")).unwrap_or("");
            if let Some(other) = others.split_whitespace().filter_map(|g| g.parse().ok()).find(|g| *g != own) {
                std::os::unix::fs::chown(&root, None, Some(other)).unwrap();
                set(&root, 0o2750);
                open_as(&root, &new);
                assert_eq!((gid(&new), mode(&new)), (other, 0o2750));
                std::os::unix::fs::chown(&root, None, Some(own)).unwrap();
            }
            // An access list: the group's own bits are not the mode's there.
            set(&root, 0o700);
            let acl = |args: &[&str], p: &Path| {
                std::process::Command::new(args[0]).args(&args[1..]).arg(p).output().ok().filter(|o| o.status.success())
            };
            if acl(&["setfacl", "-m", "u:65534:rwx"], &root).is_some() {
                open_as(&root, &new);
                let list = |p| acl(&["getfacl", "-cpn"], p).map(|o| o.stdout);
                assert_eq!(list(&new), list(&root));
                assert!(acl(&["setfacl", "-b"], &root).is_some() && acl(&["setfacl", "-b"], &new).is_some());
            }
            set(&root, 0o700);
        }
        swap_folder(&root, &new).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o7777, 0o700);
        }
        assert_eq!(std::fs::read_to_string(root.join("v")).unwrap(), "new");
        // What the user kept in the folder comes along; nothing of the old
        // release does.
        assert_eq!(std::fs::read_to_string(root.join("mine.ts")).unwrap(), "cut");
        assert_eq!(std::fs::read_to_string(root.join("projects/a.scproj")).unwrap(), "{}");
        assert!(!new.exists());
        let aside: Vec<_> = std::fs::read_dir(base.join(".smartcut-update"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(aside.len() == 1 && aside[0].starts_with("old-"), "{aside:?}");
        let old = base.join(".smartcut-update").join(&aside[0]);
        assert_eq!(std::fs::read_to_string(old.join("v")).unwrap(), "old");
        assert!(!old.join("mine.ts").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn aside_keeps_every_user_thing() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("sc-upd-a-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("SmartCut");
        let old = base.join(".smartcut-update/old-1-1");
        for d in [&root, &old] {
            std::fs::create_dir_all(d.join("app/usr")).unwrap();
            std::fs::write(d.join("smartcut"), d.to_string_lossy().as_bytes()).unwrap();
        }
        // The user's: a folder copied off a disc (read-only), one whose name
        // the new folder has too, and a file.
        std::fs::create_dir_all(old.join("VIDEO_TS")).unwrap();
        std::fs::write(old.join("VIDEO_TS/VTS_01_1.VOB"), "vob").unwrap();
        std::fs::set_permissions(old.join("VIDEO_TS"), std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::create_dir_all(old.join("docs")).unwrap();
        std::fs::write(old.join("docs/mine.txt"), "mine").unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(old.join("notes.txt"), "n").unwrap();
        clear_aside(&old, &root);
        assert_eq!(std::fs::read_to_string(root.join("VIDEO_TS/VTS_01_1.VOB")).unwrap(), "vob");
        let mode = std::fs::metadata(root.join("VIDEO_TS")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o555);
        assert_eq!(std::fs::read_to_string(root.join("notes.txt")).unwrap(), "n");
        // The release's own names are never carried over, and gone from aside.
        assert_eq!(std::fs::read_to_string(root.join("smartcut")).unwrap(), root.to_string_lossy());
        assert!(!old.join("smartcut").exists() && !old.join("app").exists());
        // What clashes is left aside, not removed.
        assert_eq!(std::fs::read_to_string(old.join("docs/mine.txt")).unwrap(), "mine");
        std::fs::set_permissions(root.join("VIDEO_TS"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_tree_in_new_is_never_thrown_away() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("sc-upd-n-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join(".smartcut-update");
        let k = Kind::LinuxTar { root: base.join("SmartCut") };
        let top = dir.join("new/SmartCut-x");
        let unpacking = dir.join("unpack-1");
        let lay = |version: Option<&str>| {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&top).unwrap();
            std::fs::write(top.join("mine.txt"), "user").unwrap();
            if let Some(v) = version {
                std::fs::write(dir.join(NEW_VERSION), v).unwrap();
            }
            std::fs::create_dir_all(unpacking.join("SmartCut-y")).unwrap();
        };
        let kept = || {
            std::fs::read_dir(&dir).unwrap().flatten().any(|e| {
                e.file_name().to_string_lossy().starts_with("old-") && e.path().join("mine.txt").is_file()
            })
        };
        // No version, one cut short by a power cut, and this build's own.
        for v in [None, Some(""), Some(env!("CARGO_PKG_VERSION"))] {
            lay(v);
            make_new(&k, &dir, &unpacking, "999.0.0").unwrap();
            assert!(kept(), "{v:?}");
            assert!(dir.join("new/SmartCut-y").is_dir() && !top.exists());
            assert_eq!(waiting_version(&dir), Some((999, 0, 0)));
        }
        // A newer release waiting there is no user's.
        lay(Some("998.0.0"));
        make_new(&k, &dir, &unpacking, "999.0.0").unwrap();
        assert!(!kept() && !top.exists());
        assert_eq!(waiting_version(&dir), Some((999, 0, 0)));
        // One that cannot be moved stays where it is (root can move it).
        lay(None);
        std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o555)).unwrap();
        if make_new(&k, &dir, &unpacking, "999.0.0").is_err() {
            assert_eq!(std::fs::read_to_string(top.join("mine.txt")).unwrap(), "user");
            assert_eq!(waiting_version(&dir), None);
            std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o755)).unwrap();
        } else {
            assert!(kept());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn moved_away_is_not_updated() {
        let base = std::env::temp_dir().join(format!("sc-upd-m-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (image, dir) = (base.join("SmartCut.AppImage"), base.join(".smartcut-update"));
        std::fs::create_dir_all(&dir).unwrap();
        // What an x86_64 or an aarch64 image starts with.
        let mut head = [0u8; 20];
        head[..4].copy_from_slice(b"\x7fELF");
        head[5] = 1;
        head[8..11].copy_from_slice(b"AI\x02");
        head[18] = ELF_MACHINE.unwrap_or(0) as u8;
        let file = dir.join("SmartCut_999.0.0_amd64.AppImage");
        std::fs::write(&file, head).unwrap();
        let k = Kind::AppImage { image: image.clone() };
        assert!(still_there(&k).is_err() && prepare(&k, &dir, &file, "999.0.0").is_err());
        assert!(!image.exists());
        std::fs::write(&image, "old").unwrap();
        assert!(still_there(&k).is_ok() && prepare(&k, &dir, &file, "999.0.0").is_ok());
        assert_eq!(std::fs::read(&image).unwrap(), head);
        // The tar.gz's by the program in it: not a folder of that name with
        // something else in it, but one whose launchers were deleted.
        let root = base.join("SmartCut");
        let tar = Kind::LinuxTar { root: root.clone() };
        assert!(still_there(&tar).is_err());
        std::fs::create_dir_all(root.join("app/usr/bin")).unwrap();
        assert!(still_there(&tar).is_err() && may_swap(&root).is_ok());
        std::fs::write(root.join("app/usr/bin/smartcut"), head).unwrap();
        assert!(still_there(&tar).is_ok() && !is_tree(&tar, &root));
        assert!(cfg!(not(target_os = "linux")) || may_swap(&base.join("gone")).is_err());
        assert!(still_there(&Kind::WindowsSetup).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn others_in_a_task_list() {
        let own = "\"SmartCut.exe\",\"4312\",\"Console\",\"1\",\"150,012 K\"\r\n";
        let other = "\"notsmartcut.exe\",\"5\",\"Console\",\"1\",\"1 K\"\r\n";
        assert!(!another_in("") && !another_in(own) && !another_in(&format!("{other}{own}{other}")));
        assert!(another_in(&format!("{own}{own}")));
        assert!(another_in(&format!("{own}\"smartcut-cli.exe\",\"9\",\"Console\",\"1\",\"9 K\"\r\n")));
    }

    #[test]
    fn an_unpacked_image_is_told_from_a_mounted_one() {
        let of = |d: &str| unpacked_image(Some(std::ffi::OsStr::new(d)));
        assert!(of("/tmp/appimage_extracted_9745cca4154346e9f27dfd30e4ed799f"));
        assert!(of("/tmp/appimage_extracted_9745cca4154346e9f27dfd30e4ed799f/"));
        assert!(!of("/tmp/.mount_SmartCAbCdEf") && !of("") && !unpacked_image(None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_mount_point_is_seen() {
        assert!(mounted_on(Path::new("/proc")));
        let dir = std::env::temp_dir().join(format!("sc-upd-p-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!mounted_on(&dir) && !mounted_on(&dir.join("gone")));
        assert!(mounted_in(&dir).is_none());
        // Another device than the folder above, with other names in it; and not.
        assert!(theirs_apart(Path::new("/proc")));
        std::fs::write(dir.join("mine.txt"), "").unwrap();
        assert!(!theirs_apart(&dir));
        // Asking on the way out makes nothing where the folder is gone.
        let gone = Kind::LinuxTar { root: dir.join("gone") };
        assert!(no_mount(&gone).is_ok() && !dir.join("gone").exists());
        let _ = std::fs::remove_file(dir.join("mine.txt"));
        let _ = std::fs::remove_dir(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_mount_inside_the_folder_is_seen() {
        let list = "22 1 8:2 / / rw - ext4 /dev/sda2 rw\n\
                    40 22 8:17 / /home/a/Smart\\040Cut/out\\134x rw shared:5 - ext4 /dev/sdb1 rw\n\
                    41 22 8:18 / /home/a/日本 rw - ext4 /dev/sdc1 rw\n";
        let of = |root: &str| inside(list.as_bytes(), Path::new(root));
        assert_eq!(of("/home/a/Smart Cut"), Some(PathBuf::from("/home/a/Smart Cut/out\\x")));
        // The folder's own mount is `mounted_on`'s, and a longer name is not inside.
        assert_eq!(of("/home/a/日本"), None);
        assert_eq!(of("/home/a/Smart"), None);
        assert!(inside(b"", Path::new("/")).is_none());
    }

    #[test]
    fn programs_for_this_processor() {
        let mut head = [0u8; 20];
        head[..4].copy_from_slice(b"\x7fELF");
        head[4] = 2;
        head[5] = 1;
        head[8..11].copy_from_slice(b"AI\x02");
        head[18] = 0x3E;
        assert_eq!(runs_here(&head), cfg!(target_arch = "x86_64"));
        head[18] = 0xB7;
        assert_eq!(runs_here(&head), cfg!(target_arch = "aarch64"));
        assert!(!runs_here(&[0u8; 20]));
    }

    #[test]
    fn file_swap_replaces_and_adds() {
        let base = std::env::temp_dir().join(format!("sc-upd-f-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("smartcut");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.dll"), "old").unwrap();
        std::fs::write(dir.join("keep.txt"), "mine").unwrap();
        let new = dir.join(".update/new/smartcut");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("a.dll"), "new").unwrap();
        std::fs::write(new.join("b.dll"), "added").unwrap();
        std::fs::write(new.join("SmartCut.exe"), "program").unwrap();
        std::fs::write(new.join("swscale-8.dll"), "after it by name").unwrap();
        on_disk(&[&new]).unwrap();
        each_on_disk(&dir).unwrap();
        let order = program_last(&new).unwrap();
        assert_eq!(order.len(), 4);
        assert_eq!(order[3].file_name(), "SmartCut.exe");
        swap_files(&dir, &new).unwrap();
        assert!(dir.join("SmartCut.exe").is_file() && dir.join("swscale-8.dll").is_file());
        assert_eq!(std::fs::read_to_string(dir.join("a.dll")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(dir.join("b.dll")).unwrap(), "added");
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "mine");
        let _ = std::fs::remove_dir_all(&base);
    }
}
