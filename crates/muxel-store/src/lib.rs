//! Persistence for muxel.
//!
//! The whole [`Workspace`] (projects, pane layouts, instance metadata) is saved
//! as a single JSON document under the platform data dir, written atomically
//! (temp file + rename). The dataset is small and loaded/saved wholesale, so a
//! file is simpler and just as durable as a database here; this module is the
//! seam to swap in SQLite later if querying/scale ever demands it.

use anyhow::{Context, Result};
use directories::ProjectDirs;
use muxel_core::{Settings, Uuid, WindowGeom, Workspace, WorkspaceMeta, WorkspacesIndex};
use std::cell::LazyCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub mod chats;
pub mod local_theme;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod web;
pub mod workflows;

/// Names a directory that holds muxel's settings and its own state in place of
/// the platform's config and data directories. `muxel --user-data-dir DIR` sets
/// it at startup, and panes inherit it, so `muxel ctl` run in one reaches the
/// muxel it runs in.
pub const USER_DATA_DIR_ENV: &str = "MUXEL_USER_DATA_DIR";

/// `kind` (`config` or `data`) under the user data dir, when one is set.
fn user_data_subdir(root: Option<std::ffi::OsString>, kind: &str) -> Option<PathBuf> {
    let root = root.filter(|root| !root.is_empty())?;
    Some(PathBuf::from(root).join(kind))
}

fn user_data_override(kind: &str) -> Option<PathBuf> {
    user_data_subdir(std::env::var_os(USER_DATA_DIR_ENV), kind)
}

/// The muxel config directory (e.g. `~/.config/muxel` on Linux), or `config`
/// under the user data dir.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(feature = "test-support")]
    if let Some(root) = test_support::root() {
        return Some(root.join("config"));
    }
    user_data_override("config").or_else(|| {
        ProjectDirs::from("dev", "muxel", "muxel").map(|d| d.config_dir().to_path_buf())
    })
}

/// Path to the hand-editable settings file.
pub fn settings_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("config.toml"))
}

/// Load settings from the default location (defaults if missing or invalid).
pub fn load_settings() -> Settings {
    settings_path()
        .map(|p| load_settings_from(&p))
        .unwrap_or_default()
}

/// Save settings to the default location as TOML ([`save_settings_to`]).
pub fn save_settings(settings: &Settings) -> Result<Option<PathBuf>> {
    let path = settings_path().context("could not determine config directory")?;
    save_settings_to(&path, settings)
}

/// Load settings from the default location: `Ok(None)` if missing or blank (or
/// the config dir can't be resolved), `Err` if unreadable or invalid. The error is
/// an [`std::io::Error`] only when the file couldn't be read at all.
pub fn try_load_settings() -> Result<Option<Settings>> {
    match settings_path() {
        Some(path) => try_load_settings_from(&path),
        None => Ok(None),
    }
}

/// [`try_load_settings`] from an explicit path.
pub fn try_load_settings_from(path: &Path) -> Result<Option<Settings>> {
    let bytes = match read_with_retry(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    if is_blank(&bytes) {
        return Ok(None);
    }
    let settings =
        parse_settings_bytes(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(settings))
}

fn parse_settings_bytes(bytes: &[u8]) -> Result<Settings> {
    parse_settings(std::str::from_utf8(bytes).context("it isn't saved as UTF-8 text")?)
}

/// Every read of `config.toml` ends up here.
pub fn parse_settings(text: &str) -> Result<Settings> {
    let mut settings: Settings =
        toml::from_str(text).map_err(|error| settings_error(text, &error))?;
    let file = LazyCell::new(|| {
        let mut file: serde_json::Value = toml::from_str(text).unwrap_or_default();
        file.sort_all_objects();
        file
    });
    let s = &mut settings;
    separate_ids(&mut s.presets, |p| &mut p.id, |i| &file["presets"][i]);
    separate_ids(&mut s.runners, |r| &mut r.id, |i| &file["runners"][i]);
    separate_ids(&mut s.snippets, |x| &mut x.id, |i| &file["snippets"][i]);
    separate_ids(&mut s.loops, |l| &mut l.id, |i| &file["loops"][i]);
    separate_ids(&mut s.remotes, |h| &mut h.id, |i| &file["remotes"][i]);
    separate_ids(&mut s.identities, |x| &mut x.id, |i| &file["identities"][i]);
    Ok(settings)
}

/// Copying an item in `config.toml` by hand copies its id too, and muxel goes by
/// ids. The first one keeps it, with the password saved under it and whatever
/// refers to it. A later one gets an id made from the old one and from what the file
/// has `written` for it. That is the same at every read, so where the file can't be
/// saved, muxel Cloud doesn't see a new item each time. And a new copy doesn't get
/// the id, and with it the password, of a different one that was deleted.
fn separate_ids<'a, T>(
    items: &mut [T],
    id_of: fn(&mut T) -> &mut Uuid,
    written: impl Fn(usize) -> &'a serde_json::Value,
) {
    let mut used: HashSet<Uuid> = items.iter_mut().map(|item| *id_of(item)).collect();
    if used.len() == items.len() {
        return;
    }
    let mut seen = HashSet::new();
    for (i, item) in items.iter_mut().enumerate() {
        let id = id_of(item);
        let shared = *id;
        if seen.insert(shared) {
            continue;
        }
        // Copies with the same contents still need an id each.
        let mut nth = 0;
        while !used.insert(*id) {
            *id = Uuid::new_v5(&shared, format!("{nth} {}", written(i)).as_bytes());
            nth += 1;
        }
    }
}

/// Where parsing `text` stopped, and why, without anything from the file. toml
/// prints the line, and a wrong value inside its message. Either can hold a key
/// that a preset passes on.
fn settings_error(text: &str, error: &toml::de::Error) -> anyhow::Error {
    // `toml::Table` won't do here: it also refuses TOML that is fine but holds a
    // number too big for it, and the message can then be about a value.
    let why = if toml::de::DeTable::parse(text).is_err() {
        // Not TOML at all, so there's no value to quote.
        error.message().to_string()
    } else {
        match error.message().rsplit_once(", expected ") {
            Some((_, expected)) => format!("expected {expected}"),
            None => "muxel can't use this value".to_string(),
        }
    };
    let Some(before) = error.span().and_then(|span| text.get(..span.start)) else {
        return anyhow::anyhow!(why);
    };
    let line = before.matches('\n').count() + 1;
    let column = before.chars().rev().take_while(|c| *c != '\n').count() + 1;
    anyhow::anyhow!("line {line}, column {column}: {why}")
}

/// Load settings from an explicit path (defaults on missing/invalid).
pub fn load_settings_from(path: &Path) -> Settings {
    match try_load_settings_from(path) {
        Ok(Some(settings)) => settings,
        Ok(None) => Settings::default(),
        Err(e) => {
            log::warn!("ignoring invalid config at {}: {e:#}", path.display());
            Settings::default()
        }
    }
}

/// Save settings to an explicit path as TOML, atomically: written and flushed
/// to a temporary sibling, then renamed over the target, so a reader never sees
/// a half-written file. A symlink (even broken) is written through to its real
/// file; on Unix the old permissions are kept. On failure the target is untouched.
///
/// A file there that can't be parsed, such as one with a typo, is copied beside
/// `path` first, and the copy is returned. It's a failure when that file can't be
/// read, or can't be copied.
pub fn save_settings_to(path: &Path, settings: &Settings) -> Result<Option<PathBuf>> {
    save_settings_over(path, settings, true)
}

/// Why [`save_settings_over`] saved nothing.
#[derive(Debug)]
pub struct NeverLoaded;

impl std::fmt::Display for NeverLoaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "this window didn't load the settings file: quit and start muxel again to use it",
        )
    }
}

impl std::error::Error for NeverLoaded {}

/// [`save_settings_to`], where `loaded` says whether `settings` came from the
/// file at `path`, at startup or by an earlier save. Without that they're the
/// defaults with a change or two, and a file that can be read is left alone: the
/// error is a [`NeverLoaded`].
pub fn save_settings_over(
    path: &Path,
    settings: &Settings,
    loaded: bool,
) -> Result<Option<PathBuf>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating config dir {}", parent.display()))?;
    }
    let text = toml::to_string_pretty(settings).context("serializing settings")?;
    let kept = match open_to_replace(path, parse_settings_bytes)? {
        Opened::Saved(_) if !loaded => return Err(NeverLoaded.into()),
        Opened::Unreadable { kept } => Some(kept),
        Opened::New | Opened::Saved(_) | Opened::Blank => None,
    };
    // Write through a symlink to its real file instead of replacing the link.
    let target = resolve_symlinks(path);
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Unique per save, so two processes saving at once never share it.
    let tmp = target.with_file_name(format!(".{file_name}.{}.tmp", Uuid::new_v4()));
    let written = write_synced(&tmp, text.as_bytes(), &target)
        .and_then(|()| rename_with_retry(&tmp, &target))
        .with_context(|| format!("writing {}", path.display()));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| kept)
}

/// Most links followed when resolving a broken symlink chain.
const MAX_SYMLINK_HOPS: u32 = 40;

/// The real file behind `path`. A broken chain is followed with `read_link`, so
/// the save creates the missing file instead of replacing the link.
fn resolve_symlinks(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        let is_link = std::fs::symlink_metadata(&current)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if !is_link {
            break;
        }
        let Ok(next) = std::fs::read_link(&current) else {
            break;
        };
        current = match current.parent() {
            Some(parent) if next.is_relative() => parent.join(next),
            _ => next,
        };
    }
    current
}

/// Write `bytes` to a new file at `tmp` and flush it. On Unix it takes `old`'s
/// permissions before any byte is written.
fn write_synced(tmp: &Path, bytes: &[u8], old: &Path) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::File::create(tmp)?;
    #[cfg(unix)]
    if let Ok(meta) = std::fs::metadata(old) {
        file.set_permissions(meta.permissions())?;
    }
    #[cfg(not(unix))]
    let _ = old;
    file.write_all(bytes)?;
    file.sync_all()
}

/// How many times a save retries a rename Windows refused because a file was in
/// use: an antivirus, an editor or another muxel had it open.
const RENAME_RETRIES: u32 = 3;
/// The same for a write nobody makes again if it fails: about two seconds.
const PATIENT_RENAME_RETRIES: u32 = 40;
/// Pause between those retries.
const RENAME_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    rename_retrying(from, to, RENAME_RETRIES, || {
        std::thread::sleep(RENAME_RETRY_DELAY);
        true
    })
    .map(drop)
}

/// Rename, trying up to `retries` times more while a file is in use and calling
/// `pause` before each. `Ok(false)`: `pause` said to stop, and nothing was renamed.
fn rename_retrying(
    from: &Path,
    to: &Path,
    retries: u32,
    mut pause: impl FnMut() -> bool,
) -> std::io::Result<bool> {
    let mut retried = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if may_be_in_use(&e) && retried < retries => {
                retried += 1;
                if !pause() {
                    return Ok(false);
                }
            }
            res => return res.map(|()| true),
        }
    }
}

/// Whether a rename may have failed only because a file was open: Windows says
/// `PermissionDenied` for the target and a sharing violation for the source.
fn may_be_in_use(error: &std::io::Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    error.kind() == std::io::ErrorKind::PermissionDenied
        || (cfg!(windows) && error.raw_os_error() == Some(SHARING_VIOLATION))
}

/// Write `bytes` to `path` atomically, creating its parent directory: written
/// and flushed to a uniquely named temporary sibling, then renamed over the
/// target, so a reader sees the old file or the new one and never half of
/// either. The temporary file is removed if the write fails.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_retrying(path, bytes, RENAME_RETRIES, || true).map(drop)
}

/// [`write_atomic`], waiting about two seconds for another program to let go of
/// the target. Before each further try it asks whether the write is `wanted`
/// still, and leaves the target alone if not. Says whether it wrote. Not for the
/// UI thread.
pub fn write_atomic_patiently(
    path: &Path,
    bytes: &[u8],
    wanted: impl Fn() -> bool,
) -> std::io::Result<bool> {
    write_atomic_retrying(path, bytes, PATIENT_RENAME_RETRIES, wanted)
}

fn write_atomic_retrying(
    path: &Path,
    bytes: &[u8],
    retries: u32,
    wanted: impl Fn() -> bool,
) -> std::io::Result<bool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Unique per write, so two processes writing at once never share it.
    let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", Uuid::new_v4()));
    let written = write_synced(&tmp, bytes, path).and_then(|()| {
        rename_retrying(&tmp, path, retries, || {
            std::thread::sleep(RENAME_RETRY_DELAY);
            wanted()
        })
    });
    if !matches!(written, Ok(true)) {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// The muxel data directory (e.g. `~/.local/share/muxel` on Linux), or `data`
/// under the user data dir.
pub fn data_dir() -> Option<PathBuf> {
    #[cfg(feature = "test-support")]
    if let Some(root) = test_support::root() {
        return Some(root.join("data"));
    }
    user_data_override("data")
        .or_else(|| ProjectDirs::from("dev", "muxel", "muxel").map(|d| d.data_dir().to_path_buf()))
}

/// `LIB_DIR` = `<data_dir>/libraries`; each library is cloned into
/// `LIB_DIR/<library id>`. Not created here.
pub fn libraries_dir() -> Option<PathBuf> {
    data_dir().map(|d| d.join("libraries"))
}

/// Path to the persisted workspace document.
pub fn workspace_path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("workspace.json"))
}

/// Try to take the single-instance lock for one **workspace** (keyed by its id).
/// Returns the locked file on success — **keep it alive while that workspace is
/// open** (the OS releases the advisory lock when the file is dropped or the
/// process exits, even on a crash, so no stale lock survives). `None` means
/// another muxel already has *this* workspace open, so the caller should refuse
/// to open it and not clobber its `workspace.json`. Locking is per-workspace, so
/// two muxel processes can run side by side on different workspaces. A lock the
/// platform can't support is treated as "available" rather than blocking the user.
pub fn try_lock_workspace(id: Uuid) -> Option<FileLock> {
    let dir = workspaces_dir()?.join(id.to_string());
    try_lock_dir(&dir)
}

/// Lock core, parameterized by the workspace dir for testability. Creates the dir
/// and takes an advisory lock on its `instance.lock`; `None` if another open file
/// handle already holds it.
fn try_lock_dir(dir: &Path) -> Option<FileLock> {
    let _ = std::fs::create_dir_all(dir);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(WORKSPACE_LOCK_FILE))
        .ok()?;
    FileLock::take(file).ok()
}

const WORKSPACE_LOCK_FILE: &str = "instance.lock";

/// An advisory lock on a file, until it is dropped.
#[derive(Debug)]
pub struct FileLock(std::fs::File);

impl FileLock {
    /// Lock `file`, or give it back while another handle has the lock. A lock the
    /// filesystem can't support counts as taken.
    fn take(file: std::fs::File) -> std::result::Result<Self, std::fs::File> {
        match file.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => Err(file),
            Ok(()) | Err(std::fs::TryLockError::Error(_)) => Ok(Self(file)),
        }
    }
}

impl Drop for FileLock {
    /// Closing the file is not enough: a process that is just being started, for
    /// anything at all, has a copy of it until it runs its program.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Wait until the old window releases this workspace, or return false at the
/// deadline. Workspace entry still acquires its own lock.
pub fn wait_for_workspace_lock(id: Uuid, limit: Duration) -> bool {
    workspaces_dir().is_none_or(|dir| wait_for_lock_dir(&dir.join(id.to_string()), limit))
}

fn wait_for_lock_dir(dir: &Path, limit: Duration) -> bool {
    // A workspace removed since the restart request has no lock to wait on.
    let path = dir.join(WORKSPACE_LOCK_FILE);
    let mut file = match std::fs::File::options().write(true).open(&path) {
        Ok(file) => file,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("could not check workspace lock {}: {e}", path.display());
            }
            return true;
        }
    };
    let start = Instant::now();
    while let Err(busy) = FileLock::take(file) {
        file = busy;
        let remaining = limit.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
    }
    true
}

/// Load the workspace from the default location, if present and valid.
pub fn load_workspace() -> Option<Workspace> {
    load_workspace_from(&workspace_path()?)
}

/// Save the workspace to the default location.
pub fn save_workspace(workspace: &Workspace) -> Result<()> {
    let path = workspace_path().context("could not determine data directory")?;
    save_workspace_to(&path, workspace)
}

/// Load a workspace from an explicit path (returns `None` on missing/invalid).
pub fn load_workspace_from(path: &Path) -> Option<Workspace> {
    let data = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&data) {
        Ok(workspace) => Some(workspace),
        Err(e) => {
            log::warn!("ignoring unreadable workspace at {}: {e}", path.display());
            None
        }
    }
}

/// What [`open_to_replace`] found.
#[derive(Debug)]
pub enum Opened<T> {
    /// No file: nothing has been saved yet.
    New,
    Saved(T),
    /// The file is there with nothing in it, as a power cut can leave it.
    Blank,
    /// The file isn't one this muxel can read: damaged, or written by a newer
    /// one. `kept` is a copy of it, which no save touches.
    Unreadable {
        kept: PathBuf,
    },
}

pub type OpenedWorkspace = Opened<Box<Workspace>>;

/// Read a workspace to open it, which means later saves will replace the file.
/// Don't open the workspace on an `Err`, because its next save would destroy the
/// only layout there is.
pub fn open_workspace_from(path: &Path) -> Result<OpenedWorkspace> {
    open_to_replace(path, |bytes| Ok(serde_json::from_slice(bytes)?))
}

/// Read the file at `path`, which a save is about to replace, now or later.
///
/// `Err` when the file is there but its contents can't be kept safe: it can't be
/// read, or it can't be parsed and the copy failed. Don't save over it then.
fn open_to_replace<T>(path: &Path, parse: impl FnOnce(&[u8]) -> Result<T>) -> Result<Opened<T>> {
    let bytes = match read_with_retry(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Opened::New),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    if is_blank(&bytes) {
        return Ok(Opened::Blank);
    }
    match parse(&bytes) {
        Ok(saved) => Ok(Opened::Saved(saved)),
        Err(e) => {
            log::warn!("can't parse {}: {e:#}", path.display());
            let kept = keep_unreadable(path, &bytes)
                .with_context(|| format!("copying {}", path.display()))?;
            Ok(Opened::Unreadable { kept })
        }
    }
}

/// Whether a file has nothing in it: caught before its contents are written, or
/// as a power cut can leave it.
fn is_blank(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| *b == 0 || b.is_ascii_whitespace())
}

/// Read a file another program may hold for a moment (on Windows, an antivirus
/// or a backup), waiting as long as a save does.
fn read_with_retry(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut retries = 0;
    loop {
        match std::fs::read(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound && retries < RENAME_RETRIES => {
                retries += 1;
                std::thread::sleep(RENAME_RETRY_DELAY);
            }
            res => return res,
        }
    }
}

/// Copy `bytes`, read from `path`, to a new file beside it, such as
/// `workspace.unreadable-<id>.json`. Opening the same file again finds the copy
/// already made.
fn keep_unreadable(path: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let part = |name: Option<&std::ffi::OsStr>| {
        name.map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let prefix = format!("{}.unreadable-", part(path.file_stem()));
    let dir = path.parent().unwrap_or(Path::new(""));
    let made = std::fs::read_dir(dir)?.flatten().find(|entry| {
        entry.file_name().to_string_lossy().starts_with(&prefix)
            && std::fs::read(entry.path()).is_ok_and(|kept| kept == bytes)
    });
    if let Some(made) = made {
        return Ok(made.path());
    }
    let kept = dir.join(format!(
        "{prefix}{}.{}",
        Uuid::new_v4(),
        part(path.extension())
    ));
    // Some volumes refuse the flush after taking every byte (macOS's full sync
    // on a network drive), so a copy that reads back whole is good.
    if let Err(e) = write_synced(&kept, bytes, path)
        && !std::fs::read(&kept).is_ok_and(|copy| copy == bytes)
    {
        let _ = std::fs::remove_file(&kept);
        return Err(e);
    }
    Ok(kept)
}

/// Save a workspace to an explicit path, atomically (temp file + rename).
pub fn save_workspace_to(path: &Path, workspace: &Workspace) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating data dir {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(workspace).context("serializing workspace")?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes()).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Path to the append-only event log (pane exits, closes, recoveries). The GUI
/// often runs with stderr discarded (AppImage/desktop launch), so lifecycle
/// events that matter after the fact are recorded here.
pub fn event_log_path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("muxel.log"))
}

/// Rotation threshold for the event log: past this size it is renamed to
/// `muxel.log.1` (replacing the previous rotation) and a fresh file starts.
const EVENT_LOG_MAX_BYTES: u64 = 1024 * 1024;

/// Append a timestamped line to the event log at the default location.
/// Best-effort by design: diagnostics must never break the app, so failures
/// are ignored (there is nowhere better to report them).
pub fn append_event_log(line: &str) {
    if let Some(path) = event_log_path() {
        let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z");
        let _ = append_event_log_to(&path, &format!("{stamp} {line}"));
    }
}

/// Append one line to the log at `path`, rotating first when it has grown past
/// [`EVENT_LOG_MAX_BYTES`].
pub fn append_event_log_to(path: &Path, line: &str) -> Result<()> {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating log dir {}", parent.display()))?;
    }
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() >= EVENT_LOG_MAX_BYTES
    {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        let _ = std::fs::rename(path, PathBuf::from(rotated));
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    writeln!(file, "{line}").with_context(|| format!("appending to {}", path.display()))?;
    Ok(())
}

/// Path to the persisted main-window geometry.
pub fn window_geom_path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("window.json"))
}

/// Load the saved window geometry, if present and valid.
pub fn load_window_geom() -> Option<WindowGeom> {
    let path = window_geom_path()?;
    let data = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&data).ok()
}

/// Save the window geometry (best-effort).
pub fn save_window_geom(geom: &WindowGeom) -> Result<()> {
    let path = window_geom_path().context("could not determine data directory")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating data dir {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(geom).context("serializing window geometry")?;
    // Not written in place: that can wait for the disk to finish the save before
    // it, and this runs on the UI thread. Every window saves this file, each
    // through a temporary file of its own.
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, json)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
        .with_context(|| format!("writing {}", path.display()))
}

// ---- Workspaces: each owns its own projects + layout; settings stay global. ----

/// The workspaces directory (`<data_dir>/workspaces`).
pub fn workspaces_dir() -> Option<PathBuf> {
    data_dir().map(|d| d.join("workspaces"))
}

/// Directory holding downloaded speech-to-text models (`<data_dir>/models`),
/// created on demand. `None` if the platform data dir can't be resolved.
pub fn models_dir() -> Option<PathBuf> {
    let dir = data_dir()?.join("models");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Path to a workspace's saved document.
pub fn workspace_doc_path(id: Uuid) -> Option<PathBuf> {
    workspaces_dir().map(|d| d.join(id.to_string()).join("workspace.json"))
}

/// Path to the workspaces index document.
pub fn workspaces_index_path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("workspaces.json"))
}

/// Load the workspaces index (empty if missing/invalid).
pub fn load_workspaces_index() -> WorkspacesIndex {
    workspaces_index_path()
        .map(|p| load_workspaces_index_from(&p))
        .unwrap_or_default()
}

/// Change the workspaces index as it is on disk now, and save the result.
///
/// Every muxel window is its own process, and they share one index. Applying the
/// change to a fresh read, under a lock, keeps one window's older copy from
/// dropping a workspace another window has just created. `fallback` is used when
/// the file is missing or damaged, so a damaged index is replaced by what this
/// window knows rather than by an empty one. The damaged file is copied first,
/// and the copy is returned with the index. One that can't be read or copied is
/// left as it is, and that is an error.
pub fn update_workspaces_index(
    fallback: &WorkspacesIndex,
    change: impl FnOnce(&mut WorkspacesIndex),
) -> Result<(WorkspacesIndex, Option<PathBuf>)> {
    let path = workspaces_index_path().context("could not determine data directory")?;
    update_workspaces_index_at(&path, fallback, change)
}

fn update_workspaces_index_at(
    path: &Path,
    fallback: &WorkspacesIndex,
    change: impl FnOnce(&mut WorkspacesIndex),
) -> Result<(WorkspacesIndex, Option<PathBuf>)> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating data dir {}", parent.display()))?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))
        .with_context(|| format!("opening the lock beside {}", path.display()))?;
    // Held until the save below is in place. A filesystem that can't lock still
    // gets the fresh read, which is most of the protection.
    let _ = lock.lock();
    let (mut index, kept) = match open_to_replace(path, |bytes| Ok(serde_json::from_slice(bytes)?))?
    {
        Opened::Saved(index) => (index, None),
        Opened::New | Opened::Blank => (fallback.clone(), None),
        Opened::Unreadable { kept } => (fallback.clone(), Some(kept)),
    };
    change(&mut index);
    save_workspaces_index_to(path, &index)?;
    Ok((index, kept))
}

/// Whether another muxel window has workspace `id` open right now. Takes and
/// releases the workspace's lock, so it's only a snapshot.
pub fn workspace_in_use(id: Uuid) -> bool {
    try_lock_workspace(id).is_none()
}

/// Load a workspaces index from an explicit path.
pub fn load_workspaces_index_from(path: &Path) -> WorkspacesIndex {
    match std::fs::read_to_string(path) {
        Ok(data) => serde_json::from_str(&data).unwrap_or_else(|e| {
            log::warn!(
                "ignoring invalid workspaces index at {}: {e}",
                path.display()
            );
            WorkspacesIndex::default()
        }),
        Err(_) => WorkspacesIndex::default(),
    }
}

/// Save the workspaces index to the default location.
pub fn save_workspaces_index(index: &WorkspacesIndex) -> Result<()> {
    let path = workspaces_index_path().context("could not determine data directory")?;
    save_workspaces_index_to(&path, index)
}

/// Save a workspaces index to an explicit path, atomically (temp file + rename).
pub fn save_workspaces_index_to(path: &Path, index: &WorkspacesIndex) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating data dir {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(index).context("serializing workspaces index")?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes()).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Ensure a workspaces index exists. On first run, migrate a legacy single
/// `workspace.json` into a "Default" workspace (or seed an empty one).
pub fn migrate_to_workspaces() -> WorkspacesIndex {
    match data_dir() {
        Some(base) => migrate_workspaces_at(&base),
        None => WorkspacesIndex::default(),
    }
}

/// Migration core, parameterized by the data dir for testability.
fn migrate_workspaces_at(base: &Path) -> WorkspacesIndex {
    // Carry the pre-rename on-disk layout (`profiles.json` + `profiles/`) over to
    // the new names, once, so existing setups aren't lost. Each is independent in
    // case only one moved last time.
    if base.join("profiles.json").exists() && !base.join("workspaces.json").exists() {
        let _ = std::fs::rename(base.join("profiles.json"), base.join("workspaces.json"));
    }
    if base.join("profiles").is_dir() && !base.join("workspaces").exists() {
        let _ = std::fs::rename(base.join("profiles"), base.join("workspaces"));
    }
    let index_path = base.join("workspaces.json");
    if index_path.exists() {
        return load_workspaces_index_from(&index_path);
    }
    let id = Uuid::new_v4();
    let index = WorkspacesIndex {
        workspaces: vec![WorkspaceMeta {
            id,
            name: "Default".to_string(),
        }],
        current: Some(id),
    };
    // Move the legacy single workspace.json into the new workspace, if present.
    let legacy = base.join("workspace.json");
    let dest = base
        .join("workspaces")
        .join(id.to_string())
        .join("workspace.json");
    if legacy.exists() {
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::rename(&legacy, &dest).is_err() && std::fs::copy(&legacy, &dest).is_ok() {
            let _ = std::fs::remove_file(&legacy);
        }
    }
    let _ = save_workspaces_index_to(&index_path, &index);
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxel_core::{
        AgentPreset, EnvVar, Identity, Instance, InstanceKind, Loop, PaneNode, Project, RemoteHost,
        Settings, Uuid, WindowGeom, WorkspaceMeta, WorkspacesIndex,
    };

    #[test]
    fn window_geom_round_trips() {
        let geom = WindowGeom {
            x: 10.0,
            y: 20.0,
            width: 800.0,
            height: 600.0,
            maximized: true,
        };
        let json = serde_json::to_string_pretty(&geom).expect("serialize");
        let loaded: WindowGeom = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(loaded.width, 800.0);
        assert_eq!(loaded.x, 10.0);
        assert!(loaded.maximized);
    }

    #[test]
    fn editor_instance_round_trips_through_disk() {
        let dir = std::env::temp_dir().join("muxel-store-test-editor");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("workspace.json");

        let mut workspace = Workspace::default();
        let mut project = Project::new("demo", "/tmp/demo");
        let editor = Instance::editor(project.id, Some("/tmp/demo/src/main.rs".into()));
        let iid = editor.id;
        project.layout = Some(PaneNode::leaf(iid));
        workspace.add_instance(editor);
        workspace.add_project(project);

        save_workspace_to(&path, &workspace).expect("save");
        let loaded = load_workspace_from(&path).expect("load");
        let inst = loaded.instance(iid).expect("editor instance present");
        assert_eq!(inst.kind, InstanceKind::Editor);
        assert_eq!(
            inst.editor_path.as_deref(),
            Some(std::path::Path::new("/tmp/demo/src/main.rs"))
        );
        // A diff instance round-trips with its target directory in editor_path.
        let diff = Instance::diff(loaded.projects[0].id, "/tmp/demo/.wt/agent".into());
        let did = diff.id;
        let mut ws2 = loaded;
        ws2.add_instance(diff);
        save_workspace_to(&path, &ws2).expect("save diff");
        let reloaded = load_workspace_from(&path).expect("load diff");
        let dinst = reloaded.instance(did).expect("diff instance present");
        assert_eq!(dinst.kind, InstanceKind::Diff);
        assert_eq!(
            dinst.editor_path.as_deref(),
            Some(std::path::Path::new("/tmp/demo/.wt/agent"))
        );

        // A legacy instance with no `kind` field defaults to Terminal.
        let legacy: Instance =
            serde_json::from_str(r#"{"id":"00000000-0000-0000-0000-000000000001","project_id":"00000000-0000-0000-0000-000000000002","title":"old"}"#)
                .expect("legacy deserialize");
        assert_eq!(legacy.kind, InstanceKind::Terminal);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copied_item_gets_an_id_of_its_own_that_stays() {
        fn ids(s: &Settings) -> [Vec<Uuid>; 6] {
            [
                s.presets.iter().map(|p| p.id).collect(),
                s.runners.iter().map(|r| r.id).collect(),
                s.snippets.iter().map(|x| x.id).collect(),
                s.loops.iter().map(|l| l.id).collect(),
                s.remotes.iter().map(|h| h.id).collect(),
                s.identities.iter().map(|i| i.id).collect(),
            ]
        }
        let text = |s: &Settings| toml::to_string_pretty(s).unwrap();
        let first = Settings::default();
        let copied = Settings {
            presets: vec![first.presets[0].clone(); 3],
            runners: vec![first.runners[0].clone(); 3],
            snippets: vec![first.snippets[0].clone(); 3],
            loops: vec![Loop::new("Tidy", Uuid::new_v4()); 3],
            remotes: vec![RemoteHost::new("box", "box.example"); 3],
            identities: vec![Identity::new("me"); 3],
            ..first
        };
        let read = parse_settings(&text(&copied)).unwrap();
        for (written, read) in ids(&copied).iter().zip(ids(&read)) {
            assert_eq!(read[0], written[0], "the first keeps its id");
            assert!(read[1] != read[0] && read[2] != read[0] && read[2] != read[1]);
        }
        // The same at the next read, whether or not it was saved in between.
        assert_eq!(ids(&parse_settings(&text(&copied)).unwrap()), ids(&read));
        assert_eq!(ids(&parse_settings(&text(&read)).unwrap()), ids(&read));

        // That copy of the host is deleted, and the first is copied again for another
        // address. It must not find the password saved for the deleted one.
        let mut again = copied.clone();
        again.remotes[1].hostname = "else.example".into();
        let again = parse_settings(&text(&again)).unwrap();
        assert_eq!(again.remotes[0].id, read.remotes[0].id);
        assert!(read.remotes.iter().all(|h| h.id != again.remotes[1].id));
    }

    #[test]
    fn the_id_of_a_copied_item_is_the_same_in_every_build() {
        // From Python: uuid5(UUID(first), '0 {"id":"<first>","name":"Go","text":"go"}')
        let first = "00000000-0000-0000-0000-000000000001";
        let item = |name| format!("[[snippets]]\nname = '{name}'\nid = '{first}'\ntext = 'go'\n");
        let read = parse_settings(&(item("First") + &item("Go"))).unwrap();
        assert_eq!(
            read.snippets[1].id.to_string(),
            "38438360-f85f-5fda-812f-0e5f1850a430"
        );
    }

    #[test]
    fn settings_with_populated_preset_round_trips() {
        let dir = std::env::temp_dir().join("muxel-store-test-preset-rt");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");

        let mut s = Settings::default();
        let mut p = AgentPreset::claude();
        p.model = Some("claude-opus-4-8".to_string());
        p.effort = Some("high".to_string());
        p.effort_flag = Some("--effort".to_string());
        p.system_prompt = Some("line one\nline two with \"quotes\" and = signs\ttab".to_string());
        p.env = vec![EnvVar {
            key: "FOO".to_string(),
            value: "bar = baz \"q\"".to_string(),
        }];
        s.presets.push(p);
        s.font_size = 18.0;
        s.zoom = 1.5;

        save_settings_to(&path, &s).expect("save populated settings");
        let loaded = load_settings_from(&path);
        assert_eq!(loaded.font_size, 18.0);
        assert_eq!(loaded.zoom, 1.5);
        let edited = loaded
            .presets
            .iter()
            .find(|p| p.model.as_deref() == Some("claude-opus-4-8"))
            .expect("custom preset present");
        assert_eq!(edited.env.len(), 1);
        assert_eq!(edited.effort.as_deref(), Some("high"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_round_trips_through_disk() {
        let dir = std::env::temp_dir().join("muxel-store-test-rt");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("workspace.json");

        let mut workspace = Workspace::default();
        let mut project = Project::new("demo", "/tmp/demo");
        let instance = Instance::shell(project.id);
        let iid = instance.id;
        project.layout = Some(PaneNode::leaf(iid));
        workspace.add_instance(instance);
        let pid = workspace.add_project(project);

        save_workspace_to(&path, &workspace).expect("save");
        let loaded = load_workspace_from(&path).expect("load");

        assert_eq!(loaded.projects.len(), 1);
        assert_eq!(loaded.active_project, Some(pid));
        assert_eq!(loaded.project(pid).unwrap().first_instance(), Some(iid));
        assert_eq!(loaded.instances.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// As on a full disk: the file can be read, but no copy can be made.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_workspace_that_cannot_be_copied_is_not_opened() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("muxel-store-uncopied-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workspace.json");
        std::fs::write(&path, "{").unwrap();
        let allow = |mode| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o555);
        // Root writes anywhere, so there is nothing to see.
        let root = std::fs::write(dir.join("probe"), "").is_ok();
        let opened = open_workspace_from(&path);
        allow(0o755);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(root || opened.is_err(), "{opened:?}");
    }

    #[test]
    fn legacy_workspace_with_instance_leaves_still_loads() {
        // A workspace.json written before tabs existed: leaves use the single
        // `"instance"` field, nested in a split. It must still deserialize, with
        // each legacy leaf becoming a one-tab group, so saved layouts survive the
        // upgrade. Mirrors the real on-disk shape: split[ leaf, split[leaf,leaf] ].
        let dir = std::env::temp_dir().join("muxel-store-test-legacy");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("workspace.json");

        let (pid, a, b, c) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let json = format!(
            r#"{{
              "projects": [{{
                "id": "{pid}", "name": "demo", "root_path": "/tmp/demo",
                "layout": {{
                  "kind": "split", "direction": "horizontal", "sizes": [1.0, 1.0],
                  "children": [
                    {{"kind": "leaf", "instance": "{a}"}},
                    {{"kind": "split", "direction": "vertical", "sizes": [1.0, 1.0],
                      "children": [
                        {{"kind": "leaf", "instance": "{b}"}},
                        {{"kind": "leaf", "instance": "{c}"}}]}}]}}
              }}],
              "active_project": "{pid}",
              "instances": [
                {{"id": "{a}", "project_id": "{pid}", "title": "one"}},
                {{"id": "{b}", "project_id": "{pid}", "title": "two"}},
                {{"id": "{c}", "project_id": "{pid}", "title": "three"}}]
            }}"#
        );
        std::fs::write(&path, json).expect("write legacy json");

        let loaded = load_workspace_from(&path).expect("legacy workspace loads");
        let project = loaded.project(pid).expect("project");
        let layout = project.layout.as_ref().expect("layout");
        // All three instances are present, in reading order, each its own tab.
        assert_eq!(layout.collect_instances(), vec![a, b, c]);
        // A legacy leaf is now a single-tab group with active index 0.
        let path_a = layout.find_path(a).unwrap();
        assert_eq!(
            layout.get_at_path(&path_a).unwrap().tabs(),
            Some((&[a][..], 0))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_is_none() {
        let path = std::env::temp_dir().join("muxel-store-test-does-not-exist.json");
        let _ = std::fs::remove_file(&path);
        assert!(load_workspace_from(&path).is_none());
    }

    #[test]
    fn settings_round_trip() {
        let dir = std::env::temp_dir().join("muxel-store-test-settings");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");
        let settings = Settings {
            default_use_tmux: true,
            notifications_enabled: false,
            default_preset: "Claude".to_string(),
            theme: "Tokyo Night".to_string(),
            theme_mode: "dark".to_string(),
            font_size: 16.0,
            ..Settings::default()
        };
        save_settings_to(&path, &settings).expect("save");
        let loaded = load_settings_from(&path);
        assert!(loaded.default_use_tmux);
        assert!(!loaded.notifications_enabled);
        assert_eq!(loaded.default_preset, "Claude");
        assert_eq!(loaded.theme, "Tokyo Night");
        assert_eq!(loaded.font_size, 16.0);
        // Presets default-seed and round-trip.
        assert!(!loaded.presets.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accepted_terms_version_round_trips() {
        let dir = std::env::temp_dir().join("muxel-store-test-terms");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");
        // Defaults to 0 (never accepted).
        assert_eq!(Settings::default().accepted_terms_version, 0);
        let settings = Settings {
            accepted_terms_version: 7,
            ..Settings::default()
        };
        save_settings_to(&path, &settings).expect("save");
        assert_eq!(load_settings_from(&path).accepted_terms_version, 7);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_settings_is_default() {
        let path = std::env::temp_dir().join("muxel-store-test-no-config.toml");
        let _ = std::fs::remove_file(&path);
        assert!(load_settings_from(&path).notifications_enabled);
    }

    #[test]
    fn outside_creation_policy_accepts_legacy_toml_and_saves_named_choices() {
        use muxel_core::control::CreationPolicy;
        // A development build's bool still loads, and never as Allow.
        for (text, expected) in [
            ("control_allow_new = false", CreationPolicy::Off),
            ("control_allow_new = true", CreationPolicy::Ask),
            ("control_allow_new = 'allow'", CreationPolicy::Allow),
            ("control_allow_new = 'ask'", CreationPolicy::Ask),
        ] {
            let settings = parse_settings(text).unwrap();
            assert_eq!(settings.control_allow_new, expected);
            let saved = toml::to_string_pretty(&settings).unwrap();
            assert_eq!(parse_settings(&saved).unwrap().control_allow_new, expected);
            assert!(!saved.contains("control_allow_new = true"));
            assert!(!saved.contains("control_allow_new = false"));
        }
    }

    #[test]
    fn workspaces_index_round_trips() {
        let dir = std::env::temp_dir().join("muxel-store-test-workspaces-rt");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("workspaces.json");
        let id = Uuid::new_v4();
        let index = WorkspacesIndex {
            workspaces: vec![WorkspaceMeta {
                id,
                name: "Work".to_string(),
            }],
            current: Some(id),
        };
        save_workspaces_index_to(&path, &index).expect("save");
        let loaded = load_workspaces_index_from(&path);
        assert_eq!(loaded.workspaces.len(), 1);
        assert_eq!(loaded.workspaces[0].name, "Work");
        assert_eq!(loaded.current, Some(id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_updates_apply_to_what_another_window_saved() {
        let dir = std::env::temp_dir().join(format!("muxel-store-index-{}", Uuid::new_v4()));
        let path = dir.join("workspaces.json");
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let meta = |id, name: &str| WorkspaceMeta {
            id,
            name: name.into(),
        };
        // This window loaded the index when only A existed.
        let stale = WorkspacesIndex {
            workspaces: vec![meta(a, "A")],
            current: Some(a),
        };
        save_workspaces_index_to(&path, &stale).unwrap();
        // Another window adds B.
        update_workspaces_index_at(&path, &stale, |index| index.workspaces.push(meta(b, "B")))
            .unwrap();
        // This window adds C from its stale copy: B survives.
        let (merged, _) =
            update_workspaces_index_at(&path, &stale, |index| index.workspaces.push(meta(c, "C")))
                .unwrap();
        let ids: Vec<Uuid> = merged.workspaces.iter().map(|w| w.id).collect();
        assert_eq!(ids, [a, b, c]);
        assert_eq!(load_workspaces_index_from(&path).workspaces.len(), 3);

        // A damaged file is replaced by what this window knows, not by nothing,
        // once a copy of it is safe.
        std::fs::write(&path, "{not json").unwrap();
        let (repaired, kept) =
            update_workspaces_index_at(&path, &stale, |index| index.current = None).unwrap();
        let kept = kept.expect("the damaged file is kept");
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "{not json");
        assert_eq!(repaired.workspaces.len(), 1);
        assert_eq!(repaired.current, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_waits_for_release_and_leaves_the_workspace_lock_free() {
        let dir = std::env::temp_dir().join(format!("muxel-lock-{}", Uuid::new_v4()));
        assert!(wait_for_lock_dir(&dir, Duration::ZERO));
        assert!(!dir.exists());
        let held = try_lock_dir(&dir).unwrap();
        assert!(!wait_for_lock_dir(&dir, Duration::ZERO));
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(held);
        });
        assert!(wait_for_lock_dir(&dir, Duration::from_secs(5)));
        assert!(try_lock_dir(&dir).is_some());
        release.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_workspace_lock_ends_even_if_a_process_being_started_has_a_copy() {
        let dir = std::env::temp_dir().join(format!("muxel-lock-copy-{}", Uuid::new_v4()));
        let held = try_lock_dir(&dir).unwrap();
        // What a process has of every open file until it runs its program.
        let copy = held.0.try_clone().unwrap();
        assert!(try_lock_dir(&dir).is_none());
        drop(held);
        assert!(try_lock_dir(&dir).is_some());
        drop(copy);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn workspace_lock_is_per_workspace() {
        let base = std::env::temp_dir().join("muxel-store-test-lock");
        let _ = std::fs::remove_dir_all(&base);
        let a = base.join("ws-a");
        let b = base.join("ws-b");

        // Hold workspace A's lock.
        let lock_a = try_lock_dir(&a).expect("first lock on A succeeds");
        // A second muxel can't take A while it's held...
        assert!(try_lock_dir(&a).is_none(), "A is already locked");
        // ...but a *different* workspace locks independently.
        let lock_b = try_lock_dir(&b).expect("B locks despite A being held");

        // Releasing A (process exit / workspace switch drops the handle) frees it.
        drop(lock_a);
        let lock_a2 = try_lock_dir(&a).expect("A is lockable again once released");

        drop(lock_b);
        drop(lock_a2);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn migration_renames_legacy_profiles_dir_and_index() {
        let base = std::env::temp_dir().join("muxel-store-test-migrate-rename");
        let _ = std::fs::remove_dir_all(&base);
        let id = Uuid::new_v4();
        // Lay down the pre-rename on-disk shape (profiles.json + profiles/<id>/).
        std::fs::create_dir_all(base.join("profiles").join(id.to_string())).unwrap();
        std::fs::write(
            base.join("profiles.json"),
            format!(r#"{{"profiles":[{{"id":"{id}","name":"Legacy"}}],"current":"{id}"}}"#),
        )
        .unwrap();
        std::fs::write(
            base.join("profiles")
                .join(id.to_string())
                .join("workspace.json"),
            "{}",
        )
        .unwrap();

        let index = migrate_workspaces_at(&base);

        // Renamed on disk; the old paths are gone.
        assert!(base.join("workspaces.json").exists());
        assert!(
            base.join("workspaces")
                .join(id.to_string())
                .join("workspace.json")
                .exists()
        );
        assert!(!base.join("profiles.json").exists());
        assert!(!base.join("profiles").exists());
        // The legacy "profiles" key was read through the alias — list preserved.
        assert_eq!(index.workspaces.len(), 1);
        assert_eq!(index.workspaces[0].name, "Legacy");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn migration_creates_default_from_legacy_workspace() {
        let base = std::env::temp_dir().join("muxel-store-test-migrate");
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::create_dir_all(&base);

        let mut ws = Workspace::default();
        ws.add_project(Project::new("legacy", "/tmp/legacy"));
        save_workspace_to(&base.join("workspace.json"), &ws).expect("seed legacy");

        let index = migrate_workspaces_at(&base);
        assert_eq!(index.workspaces.len(), 1);
        assert_eq!(index.workspaces[0].name, "Default");
        let id = index.workspaces[0].id;
        assert_eq!(index.current, Some(id));

        // Legacy file moved into the workspace directory.
        assert!(!base.join("workspace.json").exists());
        let moved = base
            .join("workspaces")
            .join(id.to_string())
            .join("workspace.json");
        assert_eq!(load_workspace_from(&moved).unwrap().projects.len(), 1);

        // Re-running is idempotent (index already exists).
        assert_eq!(migrate_workspaces_at(&base).workspaces[0].id, id);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A file called `workspaces` leaves nowhere to move or copy it to.
    #[test]
    fn migration_leaves_a_legacy_workspace_it_cannot_move() {
        let base = fresh_dir("muxel-store-test-migrate-blocked");
        std::fs::write(base.join("workspaces"), "").unwrap();
        let legacy = base.join("workspace.json");
        std::fs::write(&legacy, "a layout").unwrap();
        migrate_workspaces_at(&base);
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), "a layout");
        let _ = std::fs::remove_dir_all(&base);
    }

    use muxel_core::library::hub::LibraryHub;
    use muxel_core::library::{
        LibraryConfig, LoopContent, RunnerContent, SharedLoopState, SharedRunnerConfirmation,
    };
    use muxel_core::{LoopSchedule, PostRunAction};

    fn fresh_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn persist_roundtrip(hub: &LibraryHub, settings: &mut Settings, path: &Path) -> LibraryHub {
        hub.write_into(settings);
        save_settings_to(path, settings).expect("save settings");
        let mut loaded = try_load_settings_from(path)
            .expect("config parses")
            .expect("config exists");
        LibraryHub::take_from(&mut loaded)
    }

    /// A `config.toml` as written before team libraries existed.
    const PRE_LIBRARIES_CONFIG: &str = r#"
theme = "Tokyo Night"
font_size = 15.0

[[runners]]
id = "11111111-1111-1111-1111-111111111111"
name = "Review"
preset_id = "22222222-2222-2222-2222-222222222222"
auto_mode_presses = 2
prompt = "Review the diff\n\n{{input}}"

[[runners]]
id = "11111111-1111-1111-1111-111111111112"
name = "Plain"
auto_mode_presses = 0
prompt = "just do it"

[[snippets]]
id = "33333333-3333-3333-3333-333333333331"
name = "Continue"
text = "continue"
submit = true

[[snippets]]
id = "33333333-3333-3333-3333-333333333332"
name = "Plan"
text = "outline first"
submit = false

[[loops]]
id = "44444444-4444-4444-4444-444444444441"
name = "Nightly"
project_id = "55555555-5555-5555-5555-555555555555"
auto_mode_presses = 1
prompt = "run the nightly checks"
post_run = "exit"
enabled = false
last_run = 1700000000

[loops.schedule]
kind = "daily_at"
hour = 3
minute = 30
"#;

    fn assert_pre_libraries_contents(s: &Settings) {
        let uuid = |t: &str| Uuid::parse_str(t).unwrap();
        assert_eq!(s.runners.len(), 2);
        let r = &s.runners[0];
        assert_eq!(r.id, uuid("11111111-1111-1111-1111-111111111111"));
        assert_eq!(r.name, "Review");
        assert_eq!(
            r.preset_id,
            Some(uuid("22222222-2222-2222-2222-222222222222"))
        );
        assert_eq!(r.auto_mode_presses, 2);
        assert_eq!(r.prompt, "Review the diff\n\n{{input}}");
        let r = &s.runners[1];
        assert_eq!(r.id, uuid("11111111-1111-1111-1111-111111111112"));
        assert_eq!(r.name, "Plain");
        assert_eq!(r.preset_id, None);
        assert_eq!(r.auto_mode_presses, 0);
        assert_eq!(r.prompt, "just do it");
        assert_eq!(s.snippets.len(), 2);
        let sn = &s.snippets[0];
        assert_eq!(sn.id, uuid("33333333-3333-3333-3333-333333333331"));
        assert_eq!(sn.name, "Continue");
        assert_eq!(sn.text, "continue");
        assert!(sn.submit);
        let sn = &s.snippets[1];
        assert_eq!(sn.id, uuid("33333333-3333-3333-3333-333333333332"));
        assert_eq!(sn.name, "Plan");
        assert_eq!(sn.text, "outline first");
        assert!(!sn.submit);
        assert_eq!(s.loops.len(), 1);
        let l = &s.loops[0];
        assert_eq!(l.id, uuid("44444444-4444-4444-4444-444444444441"));
        assert_eq!(l.name, "Nightly");
        assert_eq!(l.preset_id, None);
        assert_eq!(l.project_id, uuid("55555555-5555-5555-5555-555555555555"));
        assert_eq!(l.auto_mode_presses, 1);
        assert_eq!(l.prompt, "run the nightly checks");
        assert_eq!(
            l.schedule,
            LoopSchedule::DailyAt {
                hour: 3,
                minute: 30
            }
        );
        assert_eq!(l.post_run, PostRunAction::Exit);
        assert!(!l.enabled);
        assert_eq!(l.last_run, Some(1_700_000_000));
        assert!(s.libraries.is_empty());
        assert!(s.shared_loops.is_empty());
        assert!(s.shared_runner_confirmations.is_empty());
    }

    #[test]
    fn pre_libraries_config_loads_with_load_settings_from() {
        let dir = fresh_dir("muxel-store-test-pre-libraries-load");
        let path = dir.join("config.toml");
        std::fs::write(&path, PRE_LIBRARIES_CONFIG).unwrap();
        let s = load_settings_from(&path);
        assert_eq!(s.theme, "Tokyo Night");
        assert_eq!(s.font_size, 15.0);
        assert_pre_libraries_contents(&s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pre_libraries_config_loads_with_try_load_settings_from() {
        let dir = fresh_dir("muxel-store-test-pre-libraries-try");
        let path = dir.join("config.toml");
        std::fs::write(&path, PRE_LIBRARIES_CONFIG).unwrap();
        let mut s = try_load_settings_from(&path)
            .expect("no error")
            .expect("file present");
        assert_pre_libraries_contents(&s);
        let hub = LibraryHub::take_from(&mut s);
        assert!(hub.configs.is_empty());
        assert!(hub.shared_loops.is_empty());
        assert!(hub.runner_confirmations.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A second hard link to the old file keeps the old contents, which an
    /// in-place write would change.
    #[test]
    fn save_settings_to_replaces_the_file_atomically() {
        let dir = fresh_dir("muxel-store-test-atomic-settings");
        let path = dir.join("config.toml");
        const OLD: &str = "theme = \"Old theme with a long name\"\nfont_size = 13.0\n";
        std::fs::write(&path, OLD).unwrap();
        let link = dir.join("old-link.toml");
        std::fs::hard_link(&path, &link).unwrap();

        let settings = Settings {
            theme: "New".to_string(),
            font_size: 19.0,
            snippets: vec![muxel_core::Snippet {
                id: Uuid::from_u128(7),
                name: "S".to_string(),
                text: "x".repeat(10_000),
                submit: false,
            }],
            ..Settings::default()
        };
        save_settings_to(&path, &settings).expect("save");

        let old_link = std::fs::read_to_string(&link).unwrap();
        assert!(old_link == OLD, "the old file was overwritten in place");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("theme = \"New\""), "{text}");
        let loaded = try_load_settings_from(&path).unwrap().unwrap();
        assert_eq!(loaded.theme, "New");
        assert_eq!(loaded.font_size, 19.0);
        assert_eq!(loaded.snippets.len(), 1);
        assert_eq!(loaded.snippets[0].text.len(), 10_000);
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["config.toml", "old-link.toml"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_settings_to_failure_is_err_and_leaves_no_temp_file() {
        let dir = fresh_dir("muxel-store-test-atomic-settings-err");
        let path = dir.join("config.toml");
        std::fs::create_dir_all(&path).unwrap();
        assert!(save_settings_to(&path, &Settings::default()).is_err());
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["config.toml"]);
        assert!(path.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_settings_to_writes_through_a_symlink() {
        let dir = fresh_dir("muxel-store-test-atomic-settings-symlink");
        let real_dir = dir.join("dotfiles");
        let link_dir = dir.join("config");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&link_dir).unwrap();
        let real = real_dir.join("muxel.toml");
        std::fs::write(&real, "theme = \"Old\"\n").unwrap();
        let link = link_dir.join("config.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let settings = Settings {
            theme: "New".to_string(),
            ..Settings::default()
        };
        save_settings_to(&link, &settings).expect("save");

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_link(&link).unwrap(), real);
        let loaded = try_load_settings_from(&real).unwrap().unwrap();
        assert_eq!(loaded.theme, "New");
        let names = |d: &Path| -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(&real_dir), vec!["muxel.toml"]);
        assert_eq!(names(&link_dir), vec!["config.toml"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_settings_to_keeps_the_old_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = fresh_dir("muxel-store-test-atomic-settings-perms");
        // The old mode is chosen to differ from a fresh save's, whatever the umask.
        let fresh = dir.join("fresh.toml");
        save_settings_to(&fresh, &Settings::default()).expect("save fresh");
        let fresh_mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        let old_mode = if fresh_mode == 0o600 { 0o640 } else { 0o600 };

        let path = dir.join("config.toml");
        std::fs::write(&path, "theme = \"Old\"\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(old_mode)).unwrap();

        save_settings_to(&path, &Settings::default()).expect("save");

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, old_mode);
        assert_ne!(mode, fresh_mode);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_settings_to_writes_through_a_broken_symlink() {
        let dir = fresh_dir("muxel-store-test-atomic-settings-broken-symlink");
        let real_dir = dir.join("dotfiles");
        let link_dir = dir.join("config");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&link_dir).unwrap();
        let link = link_dir.join("config.toml");
        let relative = Path::new("../dotfiles/muxel.toml");
        std::os::unix::fs::symlink(relative, &link).unwrap();
        let real = real_dir.join("muxel.toml");
        assert!(!real.exists());

        let settings = Settings {
            theme: "New".to_string(),
            ..Settings::default()
        };
        save_settings_to(&link, &settings).expect("save");

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_link(&link).unwrap(), relative);
        assert_eq!(try_load_settings_from(&real).unwrap().unwrap().theme, "New");
        let names = |d: &Path| -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(&real_dir), vec!["muxel.toml"]);
        assert_eq!(names(&link_dir), vec!["config.toml"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Open `path` with no sharing, so a rename over it fails while the handle lives.
    #[cfg(windows)]
    fn lock_exclusively(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }

    /// The lock is released at about 20 ms, well inside the retry window.
    #[cfg(windows)]
    #[test]
    fn save_settings_to_retries_a_briefly_locked_target() {
        let dir = fresh_dir("muxel-store-test-atomic-settings-locked-brief");
        let path = dir.join("config.toml");
        std::fs::write(&path, "theme = \"Old\"\n").unwrap();
        let lock = lock_exclusively(&path);
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            drop(lock);
        });
        let settings = Settings {
            theme: "New".to_string(),
            ..Settings::default()
        };
        let res = save_settings_to(&path, &settings);
        release.join().unwrap();
        res.expect("save after the lock is released");
        assert_eq!(try_load_settings_from(&path).unwrap().unwrap().theme, "New");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn save_settings_to_gives_up_on_a_locked_target() {
        let dir = fresh_dir("muxel-store-test-atomic-settings-locked");
        let path = dir.join("config.toml");
        const OLD: &str = "theme = \"Old\"\n";
        std::fs::write(&path, OLD).unwrap();
        let lock = lock_exclusively(&path);
        let res = save_settings_to(&path, &Settings::default());
        drop(lock);
        assert!(res.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OLD);
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["config.toml"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn try_load_settings_from_missing_is_ok_none() {
        let dir = fresh_dir("muxel-store-test-try-missing");
        let path = dir.join("config.toml");
        assert!(matches!(try_load_settings_from(&path), Ok(None)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn try_load_settings_from_blank_is_ok_none() {
        let dir = fresh_dir("muxel-store-test-try-blank");
        let path = dir.join("config.toml");
        for contents in ["", " \n", "\0\0"] {
            std::fs::write(&path, contents).unwrap();
            assert!(
                matches!(try_load_settings_from(&path), Ok(None)),
                "{contents:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn try_load_settings_from_invalid_is_err_and_load_still_defaults() {
        let dir = fresh_dir("muxel-store-test-try-invalid");
        let path = dir.join("config.toml");
        std::fs::write(&path, "font_size = [this is not toml").unwrap();
        assert!(try_load_settings_from(&path).is_err());
        let s = load_settings_from(&path);
        assert!(s.notifications_enabled);
        assert!(s.libraries.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Presets keep their environment in this file, so the line can hold a key.
    #[test]
    fn a_settings_error_says_where_and_quotes_nothing_from_the_file() {
        for line in [
            "theme = sk-key",
            "font_size = \"sk-key\"",
            "font_size = \", expected sk-key\"",
        ] {
            let error = parse_settings(&format!("zoom = 1.0\n{line}\n")).unwrap_err();
            let error = format!("{error:#}");
            assert!(error.contains("line 2"), "{error}");
            assert!(!error.contains("sk-key"), "{error}");
        }
        // Numbers too big for TOML's own types, which a key of digits can be.
        let big = "12345678901234567890";
        for text in [
            format!("theme = {big}\n"),
            format!("font_size = \"sk-key\"\nunknown = {big}\n"),
        ] {
            let error = format!("{:#}", parse_settings(&text).unwrap_err());
            assert!(error.contains("line 1"), "{error}");
            assert!(!error.contains(big) && !error.contains("sk-key"), "{error}");
        }
    }

    #[test]
    fn try_load_settings_from_valid_is_ok_some() {
        let dir = fresh_dir("muxel-store-test-try-valid");
        let path = dir.join("config.toml");
        std::fs::write(&path, "font_size = 21.0\n").unwrap();
        let s = try_load_settings_from(&path)
            .expect("valid")
            .expect("present");
        assert_eq!(s.font_size, 21.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn libraries_dir_is_data_dir_libraries() {
        let lib = libraries_dir().expect("platform data dir");
        assert_eq!(lib.file_name().and_then(|n| n.to_str()), Some("libraries"));
        assert_eq!(lib.parent().map(Path::to_path_buf), data_dir());
    }

    const APPROVED_LOOP_PROMPT: &str = "approved loop prompt 7f3a-unique";
    const CONFIRMED_RUNNER_PROMPT: &str = "confirmed runner prompt 9c1b-unique";

    #[test]
    fn shared_state_round_trips_through_config_not_workspace() {
        let dir = fresh_dir("muxel-store-test-shared-state");
        let path = dir.join("config.toml");

        let lib_id = Uuid::from_u128(0x11B);
        let project_p = Uuid::from_u128(0xBEEF);
        let run_id = Uuid::from_u128(0x5EED);
        const L: u64 = 1_750_000_123;
        const T: u64 = 1_760_000_456;

        let mut hub = LibraryHub::default();
        hub.configs.push(LibraryConfig {
            id: lib_id,
            url: "file:///tmp/R".to_string(),
            branch: "main".to_string(),
            name: "Team".to_string(),
            last_pull_ok: Some(T),
        });
        hub.shared_loops.push(SharedLoopState {
            library: lib_id,
            name: "Nightly".to_string(),
            run_id,
            project_id: project_p,
            last_run: Some(L),
            approved: LoopContent {
                prompt: APPROVED_LOOP_PROMPT.to_string(),
                preset: Some("Claude".to_string()),
                auto_mode_presses: 3,
                schedule: LoopSchedule::EveryMinutes { minutes: 15 },
                post_run: PostRunAction::Exit,
            },
            pinned_preset_id: None,
        });
        let pinned_c = Uuid::from_u128(0xC1);
        hub.shared_loops.push(SharedLoopState {
            library: lib_id,
            name: "Hourly".to_string(),
            run_id: Uuid::from_u128(0x5EEE),
            project_id: project_p,
            last_run: Some(L),
            approved: LoopContent {
                prompt: "hourly".to_string(),
                preset: None,
                auto_mode_presses: 0,
                schedule: LoopSchedule::EveryHours { hours: 1 },
                post_run: PostRunAction::Leave,
            },
            pinned_preset_id: Some(pinned_c),
        });
        hub.runner_confirmations.push(SharedRunnerConfirmation {
            library: lib_id,
            name: "Review".to_string(),
            confirmed: RunnerContent {
                prompt: CONFIRMED_RUNNER_PROMPT.to_string(),
                preset: None,
                auto_mode_presses: 1,
                placement: muxel_core::RunnerPlacement::default(),
                require_input: false,
            },
        });

        let mut settings = Settings::default();
        let loaded = persist_roundtrip(&hub, &mut settings, &path);

        assert_eq!(loaded.configs, hub.configs);
        assert_eq!(loaded.shared_loops, hub.shared_loops);
        assert_eq!(loaded.runner_confirmations, hub.runner_confirmations);
        assert_eq!(loaded.shared_loops.len(), 2);
        assert_eq!(loaded.shared_loops[0].pinned_preset_id, None);
        assert_eq!(loaded.shared_loops[1].pinned_preset_id, Some(pinned_c));
        let lp = &loaded.shared_loops[0];
        assert_eq!(lp.project_id, project_p);
        assert_eq!(lp.last_run, Some(L));
        assert_eq!(lp.approved.prompt, APPROVED_LOOP_PROMPT);
        assert_eq!(
            lp.approved.schedule,
            LoopSchedule::EveryMinutes { minutes: 15 }
        );
        assert_eq!(
            loaded.runner_confirmations[0].confirmed.prompt,
            CONFIRMED_RUNNER_PROMPT
        );
        assert_eq!(loaded.configs[0].last_pull_ok, Some(T));

        let toml_text = std::fs::read_to_string(&path).unwrap();
        assert!(toml_text.contains(APPROVED_LOOP_PROMPT));
        assert!(toml_text.contains(CONFIRMED_RUNNER_PROMPT));
        assert!(toml_text.contains(&format!("pinned_preset_id = \"{pinned_c}\"")));
        let mut workspace = Workspace::default();
        let mut project = Project::new("demo", "/tmp/demo");
        project.id = project_p;
        workspace.add_project(project);
        let ws_json = serde_json::to_string(&workspace).unwrap();
        assert!(!ws_json.contains(APPROVED_LOOP_PROMPT));
        assert!(!ws_json.contains(CONFIRMED_RUNNER_PROMPT));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_hub_overwrites_previous_shared_state() {
        // A previous `[[shared_loops]]` left in the settings does not survive.
        let dir = fresh_dir("muxel-store-test-shared-state-off");
        let path = dir.join("config.toml");
        let mut settings = Settings::default();
        settings.shared_loops.push(SharedLoopState {
            library: Uuid::from_u128(1),
            name: "Old".to_string(),
            run_id: Uuid::from_u128(2),
            project_id: Uuid::from_u128(3),
            last_run: None,
            approved: LoopContent {
                prompt: "old".to_string(),
                preset: None,
                auto_mode_presses: 0,
                schedule: LoopSchedule::EveryHours { hours: 1 },
                post_run: PostRunAction::Leave,
            },
            pinned_preset_id: None,
        });
        let loaded = persist_roundtrip(&LibraryHub::default(), &mut settings, &path);
        assert!(loaded.configs.is_empty());
        assert!(loaded.shared_loops.is_empty());
        assert!(loaded.runner_confirmations.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_log_appends_and_rotates() {
        let dir = std::env::temp_dir().join("muxel-store-test-eventlog");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("muxel.log");

        append_event_log_to(&path, "first").expect("append creates the file");
        append_event_log_to(&path, "second").expect("append");
        let text = std::fs::read_to_string(&path).expect("read log");
        assert_eq!(text, "first\nsecond\n");

        // Grow past the rotation threshold: the next append moves the old file
        // to `.1` and starts fresh.
        std::fs::write(&path, "x".repeat(EVENT_LOG_MAX_BYTES as usize)).expect("grow");
        append_event_log_to(&path, "fresh").expect("append after rotation");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "fresh\n");
        let rotated =
            std::fs::read_to_string(dir.join("muxel.log.1")).expect("rotated file exists");
        assert!(rotated.starts_with('x'));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_data_dir_holds_config_and_data_side_by_side() {
        let root = std::env::temp_dir().join("muxel-user-data");
        assert_eq!(
            user_data_subdir(Some(root.clone().into_os_string()), "config"),
            Some(root.join("config"))
        );
        assert_eq!(
            user_data_subdir(Some(root.clone().into_os_string()), "data"),
            Some(root.join("data"))
        );
    }

    #[test]
    fn unset_or_empty_user_data_dir_means_the_platform_dirs() {
        assert_eq!(user_data_subdir(None, "data"), None);
        assert_eq!(user_data_subdir(Some("".into()), "data"), None);
    }

    /// The names in `dir`, sorted.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into())
            .collect();
        names.sort();
        names
    }

    #[cfg(windows)]
    #[test]
    fn a_rename_waits_for_either_file_to_be_let_go() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 1;
        // Longer than an ordinary save waits.
        const LET_GO_AFTER: u32 = RENAME_RETRIES + 2;
        let dir = std::env::temp_dir().join(format!("muxel-store-in-use-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create dir");
        let [from, to] = ["new", "old"].map(|name| dir.join(name));
        for held in [&from, &to] {
            std::fs::write(&from, "new").expect("write");
            std::fs::write(&to, "old").expect("write");
            // Not to be renamed or replaced while it's open, unlike what
            // `File::open` allows.
            let mut reader = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(held)
                .ok();
            assert!(reader.is_some());
            let mut pauses = 0;
            let renamed = rename_retrying(&from, &to, PATIENT_RENAME_RETRIES, || {
                assert_eq!(std::fs::read_to_string(&to).expect("still there"), "old");
                pauses += 1;
                if pauses == LET_GO_AFTER {
                    reader = None;
                }
                true
            })
            .expect("it was let go");
            assert!(renamed);
            assert_eq!(pauses, LET_GO_AFTER, "{}", held.display());
            assert_eq!(std::fs::read_to_string(&to).expect("read"), "new");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder that can't be changed refuses the rename as a file in use does.
    #[cfg(unix)]
    #[test]
    fn a_refused_rename_stops_once_it_is_not_wanted() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("muxel-store-unwanted-{}", Uuid::new_v4()));
        let locked = dir.join("locked");
        std::fs::create_dir_all(&locked).expect("create dir");
        let (from, to) = (dir.join("new"), locked.join("old"));
        std::fs::write(&from, "new").expect("write");
        std::fs::write(&to, "old").expect("write");
        let mode = |mode| {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode))
                .expect("set permissions")
        };
        mode(0o555);
        // Root may write there all the same.
        if std::fs::write(locked.join("probe"), "").is_err() {
            let mut pauses = 0;
            let renamed = rename_retrying(&from, &to, PATIENT_RENAME_RETRIES, || {
                pauses += 1;
                pauses < 3
            });
            assert!(!renamed.expect("stopping is no error"));
            assert_eq!(pauses, 3);
            assert_eq!(std::fs::read_to_string(&to).expect("read"), "old");
            assert!(rename_retrying(&from, &to, 2, || true).is_err());
        }
        mode(0o755);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_creates_parents_replaces_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("muxel-store-atomic-{}", Uuid::new_v4()));
        let folder = dir.join("nested").join("deeper");
        let path = folder.join("file.txt");

        write_atomic(&path, b"first").expect("creates the missing parent directories");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "first");
        assert_eq!(names_in(&folder), ["file.txt"]);

        write_atomic(&path, b"second and longer").expect("replaces the content");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "second and longer"
        );
        write_atomic(&path, b"3").expect("replaces it with less");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "3");
        assert_eq!(names_in(&folder), ["file.txt"]);

        // A write that cannot replace its target fails and cleans up after itself.
        let blocked = folder.join("blocked");
        std::fs::create_dir_all(&blocked).expect("make a directory in the way");
        assert!(write_atomic(&blocked, b"nope").is_err());
        assert_eq!(names_in(&folder), ["blocked", "file.txt"]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
