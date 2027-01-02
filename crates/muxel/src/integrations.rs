//! Side-effecting wrappers around the `git` and `tmux` CLIs — the I/O half of
//! muxel-core's pure tmux/worktree helpers.

use crate::editor::{ExternalChange, Unreadable, max_bytes, read_text_file};
use crate::i18n::{t, tf};
#[cfg(test)]
use crate::test_support::{GitStopReason, GitTimingReceipt, GitTimings};
use anyhow::{Context, Result, bail};
use muxel_core::accomplishments::{self, Accomplishment};
use muxel_core::file_watch::Untracked;
use muxel_core::library::GitFailure;
use muxel_core::library::resync::LocalChanges;
use muxel_core::memory::{self, MemoryEntry};
use muxel_core::reminders::{self, Reminder};
use muxel_core::remote_ops::TextReply;
use muxel_core::tmux::{ClaimWrite, ServerOrigin, SessionTarget, Socket};
use muxel_core::worktree::{NewWorktree, NoWorktree};
use muxel_core::{
    ACCOMPLISHMENTS_FILE, MEMORY_DIR, MEMORY_FILE, REMINDERS_FILE, RemoteHost, RemoteOs, SshAuth,
    accomplishments_header, memory_header, reminders_header, remote_ops, ssh,
};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// `std::process::Command` for `program`, with the console window suppressed on
/// Windows. muxel is a GUI app, so spawning a console child (git, ssh, gh, …)
/// would otherwise flash a cmd window on every call — extremely visible because
/// muxel polls git in the background. No-op off Windows.
pub(crate) fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = muxel_core::child_env::command(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW — don't allocate/attach a console for the child.
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(test)]
    crate::test_support::keep_git_here(&mut cmd);
    cmd
}

/// Reap stale muxel AppImage squashfuse mounts left in `$TMPDIR` by prior
/// instances that were SIGKILLed or crashed before the AppImage runtime could
/// unmount them. Once such a mount goes dead (`statfs` → `ENOTCONN`), any
/// filesystem scan — `df`, which some desktop system monitors run every ~60s —
/// stalls in the kernel FUSE layer on it, which on Wayland surfaces as a
/// periodic cursor stutter that worsens as more leftovers pile up. muxel can't
/// catch SIGKILL, so it cleans up on the next launch.
///
/// Best-effort and fully detached: runs on a background thread so a hung probe
/// can never block startup; unmounts only mounts that fail a liveness probe (a
/// live one belongs to another running muxel instance) and never our own.
#[cfg(target_os = "linux")]
pub fn reap_stale_appimage_mounts() {
    let _ = std::thread::Builder::new()
        .name("muxel-reap-mounts".into())
        .spawn(|| {
            let Ok(mounts) = std::fs::read_to_string("/proc/self/mounts") else {
                return;
            };
            let self_appdir = std::env::var("APPDIR").ok();
            let candidates =
                muxel_core::foreign_muxel_appimage_mounts(&mounts, self_appdir.as_deref());

            let mut reaped = 0usize;
            for mp in candidates {
                // A live mount lists instantly; only reap the dead ones.
                if fuse_mount_is_live(&mp) {
                    continue;
                }
                if lazy_unmount_fuse(&mp) {
                    reaped += 1;
                }
            }
            if reaped > 0 {
                muxel_store::append_event_log(&format!("reaped {reaped} stale AppImage mount(s)"));
            }
        });
}

/// Probe a FUSE mountpoint for liveness. A dead squashfuse mount fails to open
/// or list (`ENOTCONN`); a live one lists instantly. Any error counts as dead —
/// the mount is unusable either way, and the caller only lazy-unmounts, which is
/// safe even if the probe is wrong.
#[cfg(target_os = "linux")]
fn fuse_mount_is_live(mountpoint: &str) -> bool {
    match std::fs::read_dir(mountpoint) {
        // `opendir` succeeded but the first `readdir` may still surface ENOTCONN.
        Ok(mut entries) => !matches!(entries.next(), Some(Err(_))),
        Err(_) => false,
    }
}

/// Lazily unmount a FUSE mountpoint via the user-space `fusermount` helper: it
/// works without root for the mount's owner, and `-z` detaches even a busy or
/// unresponsive mount (a plain unmount fails `EBUSY` on a mount something still
/// references). Returns whether a helper reported success.
#[cfg(target_os = "linux")]
fn lazy_unmount_fuse(mountpoint: &str) -> bool {
    ["fusermount3", "fusermount"].into_iter().any(|bin| {
        command(bin)
            .args(["-u", "-z", mountpoint])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// A remote git location: the host + the repo path on it + the shared
/// ControlMaster socket + (optional) password for password auth.
pub struct RemoteConn {
    pub host: RemoteHost,
    pub remote_path: String,
    pub control_path: String,
    pub password: Option<String>,
}

/// Where a git command runs: a local working tree, or a remote one reached over
/// SSH (reusing the host's ControlMaster, so repeated calls are cheap). The
/// remote variant is boxed (it's much larger than the local one).
pub enum RepoLoc {
    Local(PathBuf),
    Remote(Box<RemoteConn>),
}

impl RepoLoc {
    pub fn uses_windows_paths(&self) -> bool {
        match self {
            Self::Local(_) => cfg!(windows),
            Self::Remote(c) => c.host.os.is_windows(),
        }
    }

    pub fn remote(
        host: RemoteHost,
        remote_path: String,
        control_path: String,
        password: Option<String>,
    ) -> Self {
        RepoLoc::Remote(Box::new(RemoteConn {
            host,
            remote_path,
            control_path,
            password,
        }))
    }
}

/// Build the local `ssh`/`sshpass` Command that runs `remote_cmd` (one shell
/// string) on the connection's host, reusing its ControlMaster.
pub(crate) fn remote_ssh_command(c: &RemoteConn, remote_cmd: String) -> Command {
    let mut argv = ssh::connection_args(&c.host, &c.control_path);
    // `ConnectTimeout` comes from `base_args`; `BatchMode` makes a key/agent
    // failure fail fast instead of blocking on a password prompt to a non-tty.
    if c.password.is_none() {
        argv.push("-o".into());
        argv.push("BatchMode=yes".into());
    }
    argv.push(ssh::target(&c.host));
    argv.push("--".into());
    argv.push(remote_cmd);
    if c.host.auth == SshAuth::Password {
        let mut cmd = command("sshpass");
        cmd.arg("-e").arg("ssh").args(&argv);
        if let Some(pw) = &c.password {
            cmd.env("SSHPASS", pw);
        }
        cmd
    } else {
        let mut cmd = command("ssh");
        cmd.args(&argv);
        cmd
    }
}

/// `Command::output` for git, also recorded by the UI profiler when it's on
/// (`ui_profile::git_launched`; the caller label comes from
/// `ui_profile::git_caller`).
trait ProfiledOutput {
    fn profiled_output(&mut self) -> std::io::Result<std::process::Output>;
}

#[cfg(test)]
thread_local! {
    /// Commands this thread ran through [`ProfiledOutput`], for tests that
    /// count git launches.
    static LAUNCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Commands this thread has run through [`ProfiledOutput`] so far. gpui's test
/// executor runs background tasks on the test's own thread, so an app test
/// sees its panes' git here too.
#[cfg(test)]
pub(crate) fn git_launches() -> usize {
    LAUNCHES.with(std::cell::Cell::get)
}

impl ProfiledOutput for Command {
    fn profiled_output(&mut self) -> std::io::Result<std::process::Output> {
        #[cfg(test)]
        LAUNCHES.with(|n| n.set(n.get() + 1));
        if !crate::ui_profile::is_enabled() {
            return self.output();
        }
        let started = Instant::now();
        let out = self.output();
        crate::ui_profile::git_launched(self, started.elapsed(), &out);
        out
    }
}

/// Run `git <args>` at a [`RepoLoc`]: locally (`git -C <path>`) or on the host
/// over SSH (`ssh … -- git -C <remote_path> …`, fed as one quoted command).
fn git_output(loc: &RepoLoc, args: &[&str]) -> std::io::Result<std::process::Output> {
    git_command_at(loc, args, true).profiled_output()
}

/// Mutations deliberately keep git's normal locking behavior.
fn git_write_output(loc: &RepoLoc, args: &[&str]) -> std::io::Result<std::process::Output> {
    git_command_at(loc, args, false).profiled_output()
}

const READ_ONLY_GIT_CONFIG: &str = "diff.autoRefreshIndex=false";

fn git_command_at(loc: &RepoLoc, args: &[&str], read_only: bool) -> Command {
    match loc {
        RepoLoc::Local(path) => {
            let mut cmd = if read_only {
                git_read_command()
            } else {
                command("git")
            };
            cmd.arg("-C").arg(path).args(args);
            cmd
        }
        RepoLoc::Remote(c) => {
            let remote = if read_only {
                remote_ops::git_read_only(c.host.os, &c.remote_path, args)
            } else {
                remote_ops::git(c.host.os, &c.remote_path, args)
            };
            remote_ssh_command(c, remote)
        }
    }
}

/// Whether git, run in `folder`, would work in a repository other than one that
/// a `.git` entry marks: a folder that is merely laid out as a repository
/// (`HEAD`, `objects`, `refs`), in `folder` or above it, which git takes as a bare
/// one and reads settings from, some of which name programs to run. A checkout or
/// a linked worktree always has a `.git` entry, and git refuses to store one in a
/// repository, while the files of such a layout come along with any clone. So a
/// folder that muxel didn't choose itself is looked at before git is run there.
///
/// The project's own folder `root` is its user's choice, also when it is a bare
/// repository with its worktrees inside. A path that can't be resolved and isn't
/// plain (`..`, or not absolute) is refused too: git would resolve it differently.
pub fn lands_in_stray_repository(root: &Path, folder: &Path) -> bool {
    let resolved = folder.canonicalize();
    // By its text: in a path written in full (`\\?\C:\…`) Windows takes neither
    // `/` nor `..` for what it is, and git does.
    let plain = folder.is_absolute()
        && !folder
            .to_string_lossy()
            .split(['/', '\\'])
            .any(|part| part == ".." || part == ".");
    let folder = match &resolved {
        Ok(folder) => folder.as_path(),
        // Nothing is there: git would fail, whatever lies above it.
        Err(_) if plain => folder,
        Err(_) => return true,
    };
    // Both ways of writing it: a folder that is gone is compared as written.
    let resolved_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    for level in folder.ancestors() {
        if level == resolved_root || level == root || level.join(".git").symlink_metadata().is_ok()
        {
            return false;
        }
        let laid_out = level.join("HEAD").is_file()
            && level.join("objects").is_dir()
            && level.join("refs").is_dir();
        if laid_out {
            return true;
        }
    }
    false
}

/// Shared default for background/display git reads.
fn git_read_command() -> Command {
    read_only_git(command("git"))
}

fn read_only_git(mut cmd: Command) -> Command {
    // Porcelain diff can run update-index --refresh even with optional locks
    // disabled, so suppress its automatic refresh explicitly as well.
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", READ_ONLY_GIT_CONFIG]);
    cmd
}

/// Cap on the size of a project file muxel reads for its own use, such as the
/// synced layout or `MEMORY.md` (2 MB). The editor has its own: [`read_remote_text`].
const MAX_REMOTE_BYTES: u64 = 2_000_000;

/// List files under a remote project root: gitignore-aware via `git ls-files`
/// (tracked + untracked) when it's a repo, else a bounded `find`. Returns
/// absolute remote paths (capped). Empty for a local loc or on failure.
pub fn list_remote_files(loc: &RepoLoc) -> Vec<String> {
    let RepoLoc::Remote(c) = loc else {
        return Vec::new();
    };
    let root = c.remote_path.trim_end_matches('/');
    // Same cap as the local walk: the old 10k quietly cut large trees off, and a
    // folder whose files all fell past the cut just vanished from the browser.
    let cap = crate::app::MAX_PROJECT_FILES;
    let cmd = remote_ops::list_files(c.host.os, root, cap);
    let Ok(out) = remote_ssh_command(c, cmd).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().trim_start_matches("./"))
        .filter(|l| !l.is_empty())
        .map(|rel| format!("{root}/{rel}"))
        .collect()
}

/// Read a remote text file's contents (capped at [`MAX_REMOTE_BYTES`]). `None` on
/// failure, a local loc, or if the file is too large.
pub fn read_remote_file(loc: &RepoLoc, abs_path: &str) -> Option<String> {
    read_remote_bytes(loc, abs_path, MAX_REMOTE_BYTES)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Whether `abs_path` exists as a regular file on the remote host.
/// `Some(true)` = regular file, `Some(false)` = missing or not a regular file,
/// `None` = SSH transport/auth error or local loc.
pub fn remote_file_exists(loc: &RepoLoc, abs_path: &str) -> Option<bool> {
    let RepoLoc::Remote(c) = loc else {
        return None;
    };
    let cmd = remote_ops::test_file(c.host.os, abs_path);
    let out = remote_ssh_command(c, cmd).output().ok()?;
    // `ssh` itself exits 255 on transport errors (and `sshpass` uses 1..6 for
    // its own failures; note sshpass exit 1 means invalid CLI which we never
    // send, while remote `test -f` / PowerShell `Test-Path` exit 0 or 1).
    match out.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Read a remote file's raw bytes of up to `max_bytes`, distinguishing missing
/// files, oversized files, and host/directory errors. `Ok(None)`: no such file.
pub(crate) fn read_remote_bytes_checked(
    loc: &RepoLoc,
    abs_path: &str,
    max_bytes: u64,
) -> std::result::Result<Option<Vec<u8>>, Unreadable> {
    let RepoLoc::Remote(c) = loc else {
        return Err(Unreadable::Failed("not a remote file".into()));
    };
    let cmd = remote_ops::read_text(c.host.os, abs_path, max_bytes);
    let out = remote_ssh_command(c, cmd)
        .output()
        .map_err(|e| Unreadable::Failed(format!("{:#}", ssh_spawn_error(c.host.auth, e))))?;
    editor_bytes(out)
}

/// Read a remote file of up to `max_bytes` for the editor. `Ok(None)`: there is
/// no such file.
pub(crate) fn read_remote_text(
    loc: &RepoLoc,
    abs_path: &str,
    max_bytes: u64,
) -> std::result::Result<Option<String>, Unreadable> {
    bytes_to_editor_text(read_remote_bytes_checked(loc, abs_path, max_bytes))
}

#[cfg(test)]
fn editor_text(out: std::process::Output) -> std::result::Result<Option<String>, Unreadable> {
    bytes_to_editor_text(editor_bytes(out))
}

fn bytes_to_editor_text(
    result: std::result::Result<Option<Vec<u8>>, Unreadable>,
) -> std::result::Result<Option<String>, Unreadable> {
    match result? {
        Some(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|error| Unreadable::not_text(error.as_bytes())),
        None => Ok(None),
    }
}

/// What [`remote_ops::read_text`] said of the file (raw bytes).
fn editor_bytes(out: std::process::Output) -> std::result::Result<Option<Vec<u8>>, Unreadable> {
    if !out.status.success() {
        return Err(Unreadable::Failed(ssh_error_message(&out)));
    }
    match remote_ops::parse_text_reply(out.stdout) {
        Some(TextReply::Missing) => Ok(None),
        Some(TextReply::TooLarge) => Err(Unreadable::TooLarge),
        Some(TextReply::Bytes(bytes)) => Ok(Some(bytes)),
        None => Err(Unreadable::Failed(
            "unexpected reply from the remote host".into(),
        )),
    }
}

/// A remote file's bytes, exactly as on disk. `None` on failure or a local loc;
/// a file over `max_bytes` reads as empty, since the host then prints nothing.
fn read_remote_bytes(loc: &RepoLoc, abs_path: &str, max_bytes: u64) -> Option<Vec<u8>> {
    let RepoLoc::Remote(c) = loc else {
        return None;
    };
    // Only read when it's a regular file within the size cap.
    let cmd = remote_ops::read_file(c.host.os, abs_path, max_bytes);
    let out = remote_ssh_command(c, cmd).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// Cap on a remote file copied down to be viewed locally, such as a PDF, HTML
/// preview, or image (64 MiB).
pub(crate) const MAX_REMOTE_COPY_BYTES: u64 = 64 * 1024 * 1024;

/// How long a remote file's copy is kept after its last fetch (a week).
const REMOTE_COPY_KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Copy project `pid`'s remote file to this machine to view it here, returning
/// the copy's path. `None` when it can't be read, is empty or over
/// [`MAX_REMOTE_COPY_BYTES`], or can't be written. Each fetch also clears out
/// copies not fetched for [`REMOTE_COPY_KEEP`], so a pane restored after that
/// needs its file opened again.
pub fn copy_remote_file(loc: &RepoLoc, pid: uuid::Uuid, abs_path: &str) -> Option<PathBuf> {
    let bytes =
        read_remote_bytes(loc, abs_path, MAX_REMOTE_COPY_BYTES).filter(|b| !b.is_empty())?;
    write_remote_copy(pid, abs_path, &bytes).ok()
}

/// Copy project `pid`'s remote file to this machine, distinguishing missing
/// files (`Ok(None)`), oversized files (`Err(Unreadable::TooLarge)`), and
/// non-file/SSH/local-write failures (`Err(Unreadable::Failed(_))`).
pub(crate) fn copy_remote_file_checked(
    loc: &RepoLoc,
    pid: uuid::Uuid,
    abs_path: &str,
) -> std::result::Result<Option<PathBuf>, Unreadable> {
    let Some(bytes) = read_remote_bytes_checked(loc, abs_path, MAX_REMOTE_COPY_BYTES)? else {
        return Ok(None);
    };
    write_remote_copy(pid, abs_path, &bytes)
        .map(Some)
        .map_err(Unreadable::Failed)
}

fn write_remote_copy(
    pid: uuid::Uuid,
    abs_path: &str,
    bytes: &[u8],
) -> std::result::Result<PathBuf, String> {
    let dir = remote_copies_dir().ok_or_else(|| "no local cache directory".to_string())?;
    let local = remote_copy_path(&dir, pid, abs_path);
    let parent = local
        .parent()
        .ok_or_else(|| "invalid cache path".to_string())?;
    prune_remote_copies(&dir, parent, SystemTime::now());
    replace_file(&local, bytes).map_err(|e| e.to_string())?;
    Ok(local)
}

/// Where [`copy_remote_file`] puts project `pid`'s remote file on this machine.
pub fn remote_copy_dest(pid: uuid::Uuid, abs_path: &str) -> Option<PathBuf> {
    Some(remote_copy_path(&remote_copies_dir()?, pid, abs_path))
}

/// The folder remote files are copied into: under muxel's data dir, which is
/// this user's own (and an isolated `--user-data-dir`'s), not the OS temp dir,
/// which on Linux every account on the machine can read and write into.
fn remote_copies_dir() -> Option<PathBuf> {
    muxel_store::data_dir().map(|dir| dir.join("remote-files"))
}

/// Write `bytes` to `path` through a temporary file beside it, so a page
/// showing the copy fetched before never reads a half-written one, and a
/// failed write (a full disk) leaves that copy whole. Falls back to writing in
/// place only where the rename is refused, as Windows does while another
/// process holds the file.
fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return std::fs::write(path, bytes);
    }
    Ok(())
}

/// Remove each copy folder under `dir` that no fetch has written to within
/// [`REMOTE_COPY_KEEP`] of `now`, except `keep`, the one being fetched.
fn prune_remote_copies(dir: &Path, keep: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let stale = entry.metadata().is_ok_and(|meta| {
            meta.is_dir()
                && meta.modified().is_ok_and(|written| {
                    now.duration_since(written)
                        .is_ok_and(|age| age > REMOTE_COPY_KEEP)
                })
        });
        if stale && path != keep {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Write `text` as a page beside `copy` (its name plus `.html`), for a pane to
/// show while the copy is on its way or once it couldn't be fetched. Returns
/// the page's path.
pub fn write_copy_notice(copy: &Path, text: &str) -> Option<PathBuf> {
    let mut page = copy.as_os_str().to_owned();
    page.push(".html");
    let page = PathBuf::from(page);
    std::fs::create_dir_all(page.parent()?).ok()?;
    std::fs::write(&page, notice_html(text)).ok()?;
    Some(page)
}

/// A page showing `text`, escaped, centred in the system's light or dark colours.
fn notice_html(text: &str) -> String {
    let text = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<!doctype html><meta charset=\"utf-8\">\
         <meta name=\"color-scheme\" content=\"light dark\">\
         <body style=\"font:14px system-ui,sans-serif;display:grid;\
         place-items:center;height:90vh;opacity:.7\"><p>{text}</p>"
    )
}

/// Where [`copy_remote_file`] puts a copy under `base`: a folder per project and
/// remote path, so same-named files never collide and a refetch overwrites the
/// copy a pane already shows, holding the file under its own name for the tab
/// title. Characters Windows forbids in a name become `_`.
fn remote_copy_path(base: &Path, pid: uuid::Uuid, remote: &str) -> PathBuf {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    (pid, remote).hash(&mut hasher);
    let name = remote.rsplit(['/', '\\']).next().unwrap_or(remote);
    let name = name.replace(|c: char| r#"<>:"|?*"#.contains(c), "_");
    base.join(format!("{:016x}", hasher.finish())).join(name)
}

/// Every tmux session on a remote host — the input to adopting the ones no instance
/// owns (see `muxel_core::tmux::orphan_sessions`) — from muxel's own server and the
/// default one alike: a pane from before muxel had its own server is still running
/// on the default one, as is the user's own tmux, which Import offers. `None` when
/// the host can't be reached or can't say; an empty list means "reached it, no
/// sessions", as where there is no tmux, and the two must not be confused — a blip
/// would otherwise read as "nothing running".
pub fn list_remote_tmux_sessions(loc: &RepoLoc) -> Option<Vec<muxel_core::tmux::RemoteSession>> {
    let RepoLoc::Remote(c) = loc else {
        return None;
    };
    if c.host.os.is_windows() {
        // No tmux on Windows, so there is nothing to adopt. `Some(empty)` rather
        // than `None`: the host is reachable and genuinely has no sessions, and
        // `None` would read as "couldn't reach it" and strand the UI in a retry.
        return Some(Vec::new());
    }
    // `tmux` is not on sshd's bare default PATH when it came from Homebrew — see
    // `ssh::tmux_path_prelude`. Unresolved, this reads as "no sessions on the host"
    // and every running agent there stays stranded.
    let sockets = local_tmux_sockets();
    let out = remote_ssh_command(c, ssh::list_sessions_command_on(&sockets))
        .output()
        .ok()?;
    ssh::parse_session_listings_on(&String::from_utf8_lossy(&out.stdout), &sockets)
}

/// Every tmux session on this machine, as [`list_remote_tmux_sessions`] reports a
/// host's: muxel's own server's, then the default one's. Isolated profiles list
/// only their own server. An empty list when no tmux server is running; `None`
/// when tmux couldn't be run at all.
pub fn list_local_tmux_sessions() -> Option<Vec<muxel_core::tmux::RemoteSession>> {
    let mut panes = Vec::new();
    for socket in local_tmux_sockets() {
        let out = tmux_on(&socket)
            .args(muxel_core::tmux::list_sessions_args())
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        // No server (or no socket yet) is a perfectly good answer: nothing running.
        if out.status.success() {
            panes.extend(muxel_core::tmux::parse_sessions_on(
                &String::from_utf8_lossy(&out.stdout),
                socket,
            ));
        } else if !muxel_core::tmux::no_server(&String::from_utf8_lossy(&out.stderr)) {
            return None;
        }
    }
    Some(panes)
}

/// Write `content` to a remote file (overwriting), piping it over SSH stdin.
pub fn write_remote_file(loc: &RepoLoc, abs_path: &str, content: impl AsRef<[u8]>) -> Result<()> {
    let content = content.as_ref();
    let RepoLoc::Remote(c) = loc else {
        bail!("not a remote file");
    };
    let cmd = remote_ops::write_file(c.host.os, abs_path, content.len());
    pipe_to_remote(c, cmd, content, "write failed")?;
    Ok(())
}

/// Put a new file with `content` at `path`, and any folder missing above it. Whatever
/// has that path stays.
pub(crate) fn add_file(loc: &RepoLoc, path: &Path, content: &[u8]) -> Result<()> {
    create_item(loc, path, false).map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => {
            anyhow::anyhow!(t("There is already a file or folder with that name.").to_string())
        }
        _ => error.into(),
    })?;
    match loc {
        RepoLoc::Local(_) => std::fs::write(path, content).inspect_err(|_| {
            // Half of it would look like all of it.
            let _ = std::fs::remove_file(path);
        })?,
        RepoLoc::Remote(_) => write_remote_file(loc, &path.to_string_lossy(), content)?,
    }
    Ok(())
}

/// Save an editor's `text` to its remote file, unless the file isn't what the
/// editor last read or wrote there (`known`): then nothing is written, and what
/// changed is returned. A file with no text to compare is replaced only where the
/// user chose to (`kept_over` says why it had none). The lock is held throughout,
/// so saves from one editor run one at a time and none takes the one before it for
/// someone else's change.
pub(crate) fn save_remote_text(
    loc: &RepoLoc,
    abs_path: &str,
    known: &Mutex<Option<String>>,
    kept_over: Option<&Unreadable>,
    text: &str,
) -> Result<Option<ExternalChange>> {
    let mut known = known.lock().unwrap_or_else(|e| e.into_inner());
    let host = match loc {
        RepoLoc::Remote(c) => Some(c.host.id),
        RepoLoc::Local(_) => None,
    };
    let read = |max_bytes| read_remote_text(loc, abs_path, max_bytes);
    let write = || write_remote_file(loc, abs_path, text);
    let file = (host, Path::new(abs_path));
    save_text(file, &mut known, kept_over, text, read, write)
}

/// [`save_remote_text`], for a file on this computer. The caller has the lock: the UI
/// thread saves too, and must not wait for it.
pub(crate) fn save_local_text(
    path: &Path,
    known: &mut Option<String>,
    kept_over: Option<&Unreadable>,
    text: &str,
) -> Result<Option<ExternalChange>> {
    let read = |max_bytes| read_text_file(path, max_bytes);
    let write = || std::fs::write(path, text).map_err(anyhow::Error::from);
    save_text((None, path), known, kept_over, text, read, write)
}

/// Compare `file`, on its host or on this computer, and write it. Two editors can have
/// the same file. Their saves run one at a time too, so the second finds what the first
/// one wrote. That's the only save the UI thread can wait for.
fn save_text(
    file: (Option<uuid::Uuid>, &Path),
    known: &mut Option<String>,
    kept_over: Option<&Unreadable>,
    text: &str,
    read: impl FnOnce(u64) -> std::result::Result<Option<String>, Unreadable>,
    write: impl FnOnce() -> Result<()>,
) -> Result<Option<ExternalChange>> {
    let lock = save_lock(file.0, file.1);
    let _saving = lock.lock().unwrap_or_else(|e| e.into_inner());
    let now = read(max_bytes(known.as_deref()));
    let change = change_since(now, known.as_deref(), kept_over, text)?;
    if change.is_none() {
        write()?;
        *known = Some(text.to_string());
    }
    Ok(change)
}

/// The lock for saves of the file at `path` on `host`, or on this computer.
fn save_lock(host: Option<uuid::Uuid>, path: &Path) -> Arc<Mutex<()>> {
    type Locks = std::collections::BTreeMap<(Option<uuid::Uuid>, PathBuf), Arc<Mutex<()>>>;
    static LOCKS: Mutex<Locks> = Mutex::new(Locks::new());
    let mut locks = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    // Those of files no save has any more.
    locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    locks.entry((host, path.to_path_buf())).or_default().clone()
}

/// What happened to a file since it held `known`, which saving `text` would
/// undo. Where nothing is known, that's whatever it holds, also if it's empty. A file
/// that's gone has nothing to lose; `Err` when that can't be told. An empty page is no
/// text to put in the place of a file that can't be shown.
fn change_since(
    now: std::result::Result<Option<String>, Unreadable>,
    known: Option<&str>,
    kept_over: Option<&Unreadable>,
    text: &str,
) -> Result<Option<ExternalChange>> {
    match now {
        Ok(Some(now)) if known != Some(now.as_str()) && now != text => {
            Ok(Some(ExternalChange::Modified(now)))
        }
        Ok(_) => Ok(None),
        Err(Unreadable::Failed(error)) => bail!(error),
        Err(reason) if Some(&reason) == kept_over && !text.is_empty() => Ok(None),
        Err(reason) => Ok(Some(ExternalChange::Unavailable(reason))),
    }
}

/// Copy a pasted file to the host — see [`remote_ops::upload_paste`] — and return
/// its path there, ready to paste into a pane on that host.
pub fn upload_paste(loc: &RepoLoc, name: &str, bytes: &[u8]) -> Result<String> {
    let RepoLoc::Remote(c) = loc else {
        bail!("not a remote project");
    };
    let cmd = remote_ops::upload_paste(c.host.os, name);
    let out = pipe_to_remote(c, cmd, bytes, "upload failed")?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        bail!("the host didn't say where it saved “{name}”");
    }
    Ok(path)
}

/// Make an empty file, or a folder, at `path` where `loc`'s files are, and any
/// folder missing above it. Whatever has that path stays: `AlreadyExists`.
pub(crate) fn create_item(loc: &RepoLoc, path: &Path, folder: bool) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let RepoLoc::Remote(c) = loc else {
        if let Some(parent) = path.parent() {
            // A file standing where a folder should be isn't `path` existing.
            std::fs::create_dir_all(parent).map_err(Error::other)?;
        }
        let made = if folder {
            std::fs::create_dir(path)
        } else {
            std::fs::File::create_new(path).map(drop)
        };
        // Windows answers a new file where a folder is with "access denied".
        return made.map_err(|e| match path.symlink_metadata() {
            Ok(_) => ErrorKind::AlreadyExists.into(),
            Err(_) => e,
        });
    };
    let cmd = remote_ops::create_item(c.host.os, &path.to_string_lossy(), folder);
    let out = ssh_output(c.host.auth, &mut remote_ssh_command(c, cmd))
        .map_err(|e| Error::other(ssh_spawn_error(c.host.auth, e)))?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(remote_ops::ITEM_EXISTS) => Err(ErrorKind::AlreadyExists.into()),
        _ => Err(Error::other(ssh_error_message(&out))),
    }
}

/// Run `cmd` on the host with `input` piped to its stdin. `Err` with ssh's stderr
/// (or `failed` when it said nothing) unless the command succeeds.
pub(crate) fn pipe_to_remote(
    c: &RemoteConn,
    cmd: String,
    input: &[u8],
    failed: &str,
) -> Result<std::process::Output> {
    use std::io::Write;
    let mut command = remote_ssh_command(c, cmd);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| ssh_spawn_error(c.host.auth, e))?;
    // Written from its own thread: ssh may block writing stdout/stderr while this
    // is still writing a large input, and both sides would wait on each other.
    let mut stdin = child.stdin.take().context("ssh stdin")?;
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().context("waiting for ssh")?;
    let written = writer
        .join()
        .map_err(|_| anyhow::anyhow!("writing to ssh panicked"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        let msg = msg.trim();
        bail!("{}", if msg.is_empty() { failed } else { msg });
    }
    written.context("sending to ssh")?;
    Ok(out)
}

/// Add `ignore_line` to `<root>/.gitignore` if not already present (the bare
/// `MEMORY_DIR` form counts too) and git does not already ignore it through
/// another source, such as `.git/info/exclude` or `core.excludesFile`.
/// Idempotent; shared by the memory-file and layout-sync writers.
fn ensure_gitignored(root: &Path, ignore_line: &str) -> Result<()> {
    let gitignore = root.join(".gitignore");
    let current = std::fs::read_to_string(&gitignore).unwrap_or_default();
    let ignored = current
        .lines()
        .any(|l| l.trim() == ignore_line || l.trim() == MEMORY_DIR);
    if ignored || git_ignores(root, ignore_line) {
        return Ok(());
    }
    let mut next = current;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(ignore_line);
    next.push('\n');
    std::fs::write(&gitignore, next).with_context(|| format!("updating {}", gitignore.display()))
}

/// Whether git at `root` ignores `path` from any ignore source. `false` when
/// git is missing or `root` is not in a repository.
fn git_ignores(root: &Path, path: &str) -> bool {
    git_read_command()
        .arg("-C")
        .arg(root)
        .args(["check-ignore", "-q", "--", path])
        .profiled_output()
        .is_ok_and(|o| o.status.success())
}

/// Ensure a project's shared memory file exists and is git-ignored, idempotently:
/// create `<root>/.muxel/`, seed `MEMORY.md` if absent, and add `.muxel/` to the
/// repo's `.gitignore` if not already there. Works for a local or remote `loc`.
pub fn ensure_memory_file(loc: &RepoLoc) -> Result<()> {
    ensure_muxel_file(loc, MEMORY_FILE, memory_header(), "ensure memory failed")
}

/// [`ensure_memory_file`] for the project's `.muxel/ACCOMPLISHMENTS.md`.
pub fn ensure_accomplishments_file(loc: &RepoLoc) -> Result<()> {
    ensure_muxel_file(
        loc,
        ACCOMPLISHMENTS_FILE,
        accomplishments_header(),
        "ensure accomplishments failed",
    )
}

/// [`ensure_memory_file`] for the project's `.muxel/REMINDERS.md`.
pub fn ensure_reminders_file(loc: &RepoLoc) -> Result<()> {
    ensure_muxel_file(
        loc,
        REMINDERS_FILE,
        reminders_header(),
        "ensure reminders failed",
    )
}

/// Create `<root>/.muxel/`, seed `<file>` in it with `header` if absent, and make
/// sure `.muxel/` is git-ignored. `failed` is the error when a remote host says
/// nothing about why it couldn't.
fn ensure_muxel_file(loc: &RepoLoc, file: &str, header: &str, failed: &str) -> Result<()> {
    let ignore_line = format!("{MEMORY_DIR}/");
    match loc {
        RepoLoc::Local(root) => {
            let dir = root.join(MEMORY_DIR);
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            let file = dir.join(file);
            if !file.exists() {
                std::fs::write(&file, header)
                    .with_context(|| format!("writing {}", file.display()))?;
            }
            ensure_gitignored(root, &ignore_line)
        }
        RepoLoc::Remote(c) => {
            let root = c.remote_path.trim_end_matches('/');
            let file = format!("{MEMORY_DIR}/{file}");
            let cmd = remote_ops::ensure_seeded_file(
                c.host.os,
                root,
                MEMORY_DIR,
                &file,
                header,
                &ignore_line,
            );
            let out = remote_ssh_command(c, cmd)
                .output()
                .map_err(|e| ssh_spawn_error(c.host.auth, e))?;
            if !out.status.success() {
                let msg = String::from_utf8_lossy(&out.stderr);
                let msg = msg.trim();
                bail!("{}", if msg.is_empty() { failed } else { msg });
            }
            Ok(())
        }
    }
}

/// Absolute path of a project's `.muxel/MEMORY.md`, local or remote.
fn memory_abs(loc: &RepoLoc) -> String {
    muxel_file_abs(loc, MEMORY_FILE)
}

/// Absolute path of `file` in a project's `.muxel/`, local or remote.
fn muxel_file_abs(loc: &RepoLoc, file: &str) -> String {
    match loc {
        RepoLoc::Local(root) => root.join(MEMORY_DIR).join(file).display().to_string(),
        RepoLoc::Remote(c) => format!(
            "{}/{MEMORY_DIR}/{file}",
            c.remote_path.trim_end_matches('/')
        ),
    }
}

/// Load a project's memory, maintained (new sections stamped, ordered, purged; see
/// [`memory::maintain`]). `now` is unix seconds. A missing file is an empty memory;
/// a file that can't be read — or a host that can't be reached — is an error, never
/// an empty list, so nothing is ever saved over entries that merely failed to load.
///
/// Agents add sections while muxel may be rewriting the file, so muxel writes only
/// when maintenance changes something, re-reading just before it writes so a
/// section added in between is kept.
pub fn maintain_memory(loc: &RepoLoc, now: i64) -> Result<Vec<MemoryEntry>> {
    let text = read_muxel_text(loc, MEMORY_FILE)?;
    let m = memory::maintain(memory::parse_document(&text), now);
    if !m.changed {
        return Ok(m.kept);
    }
    let fresh = read_muxel_text(loc, MEMORY_FILE)?;
    let m = if fresh == text {
        m
    } else {
        memory::maintain(memory::parse_document(&fresh), now)
    };
    if m.changed {
        write_memory_text(loc, &memory::render_document(&m.kept))?;
    }
    Ok(m.kept)
}

/// Apply a panel edit to the memory as it is on disk *now* — not to the copy the
/// panel showed, which may predate an agent's new section — then write the
/// maintained result and return it.
pub fn edit_memory(loc: &RepoLoc, now: i64, edit: &memory::Edit) -> Result<Vec<MemoryEntry>> {
    let text = read_muxel_text(loc, MEMORY_FILE)?;
    let mut entries = memory::maintain(memory::parse_document(&text), now).kept;
    edit.apply(&mut entries);
    let kept = memory::maintain(entries, now).kept;
    write_memory_text(loc, &memory::render_document(&kept))?;
    Ok(kept)
}

/// Whether the project already has a `.muxel/MEMORY.md` — i.e. shared memory is
/// plainly in use here, whoever switched it on. Local or remote.
///
/// The evidence of last resort for the shared-memory flag: a layout doc written
/// before that flag existed carries no opinion, and defaulting such a project to
/// "off" would show the toggle off for a project whose agents are demonstrably
/// sharing a memory file on the host.
pub fn memory_file_exists(loc: &RepoLoc) -> bool {
    match loc {
        RepoLoc::Local(root) => root.join(MEMORY_DIR).join(MEMORY_FILE).is_file(),
        RepoLoc::Remote(c) => {
            let cmd = remote_ops::test_file(c.host.os, &memory_abs(loc));
            remote_ssh_command(c, cmd)
                .output()
                .is_ok_and(|o| o.status.success())
        }
    }
}

/// Overwrite the project's `.muxel/MEMORY.md` with `text`, creating `.muxel/`
/// (git-ignored) first if needed. Works local or remote.
fn write_memory_text(loc: &RepoLoc, text: &str) -> Result<()> {
    ensure_memory_file(loc)?; // dir + .gitignore (+ seed if absent)
    let path = memory_abs(loc);
    match loc {
        RepoLoc::Local(_) => std::fs::write(&path, text).with_context(|| format!("writing {path}")),
        RepoLoc::Remote(_) => write_remote_file(loc, &path, text),
    }
}

/// A project's accomplishment log as text (see [`read_muxel_text`]).
fn read_accomplishments_text(loc: &RepoLoc) -> Result<String> {
    read_muxel_text(loc, ACCOMPLISHMENTS_FILE)
}

/// One of a project's `.muxel/` files as text. A missing file reads as empty (it
/// simply has nothing yet); an unreadable one, or a host that can't be reached, is
/// an error, so a caller can say it couldn't load rather than show — or save over
/// — nothing.
fn read_muxel_text(loc: &RepoLoc, file: &str) -> Result<String> {
    let path = muxel_file_abs(loc, file);
    match loc {
        RepoLoc::Local(_) => match std::fs::read(&path) {
            // Lossy: one badly encoded append must not hide the rest of the file.
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e).with_context(|| format!("reading {path}")),
        },
        RepoLoc::Remote(_) => {
            read_remote_file(loc, &path).with_context(|| format!("couldn't read {path}"))
        }
    }
}

/// Overwrite the accomplishment log with `text`, creating `.muxel/` (git-ignored)
/// first if needed.
fn write_accomplishments_text(loc: &RepoLoc, text: &str) -> Result<()> {
    ensure_accomplishments_file(loc)?;
    let path = muxel_file_abs(loc, ACCOMPLISHMENTS_FILE);
    match loc {
        RepoLoc::Local(_) => std::fs::write(&path, text).with_context(|| format!("writing {path}")),
        RepoLoc::Remote(_) => write_remote_file(loc, &path, text),
    }
}

/// Load a project's accomplishment log, maintained (stamped, deduped, pruned to
/// `retention_days`; `now` is local wall-clock seconds), oldest first.
///
/// Agents append to this file while muxel may be rewriting it, so muxel writes only
/// when maintenance changes something (about once a day, when an entry ages out),
/// and re-reads just before writing so a line appended in between is kept.
pub fn maintain_accomplishments(
    loc: &RepoLoc,
    now: i64,
    retention_days: u32,
) -> Result<Vec<Accomplishment>> {
    let text = read_accomplishments_text(loc)?;
    if accomplishments::plan_rewrite(&text, now, retention_days).is_none() {
        return Ok(accomplishments::parse_document(&text));
    }
    let fresh = read_accomplishments_text(loc)?;
    match accomplishments::plan_rewrite(&fresh, now, retention_days) {
        Some(doc) => {
            write_accomplishments_text(loc, &doc)?;
            Ok(accomplishments::parse_document(&doc))
        }
        None => Ok(accomplishments::parse_document(&fresh)),
    }
}

/// Apply a user edit (add/delete from the panel) to the log as it is on disk *now*
/// — not to the copy the panel showed, which may predate an agent's append — then
/// write the maintained result and return it.
pub fn edit_accomplishments(
    loc: &RepoLoc,
    now: i64,
    retention_days: u32,
    edit: impl FnOnce(&mut Vec<Accomplishment>),
) -> Result<Vec<Accomplishment>> {
    let text = read_accomplishments_text(loc)?;
    let mut entries =
        accomplishments::maintain(accomplishments::parse_document(&text), now, retention_days).kept;
    edit(&mut entries);
    let kept = accomplishments::maintain(entries, now, retention_days).kept;
    write_accomplishments_text(loc, &accomplishments::render_document(&kept))?;
    Ok(kept)
}

/// Overwrite a project's reminders with `text`, creating `.muxel/` (git-ignored)
/// first if needed.
fn write_reminders_text(loc: &RepoLoc, text: &str) -> Result<()> {
    ensure_reminders_file(loc)?;
    let path = muxel_file_abs(loc, REMINDERS_FILE);
    match loc {
        RepoLoc::Local(_) => std::fs::write(&path, text).with_context(|| format!("writing {path}")),
        RepoLoc::Remote(_) => write_remote_file(loc, &path, text),
    }
}

/// Load a project's reminders, maintained (keyed moves and cancels folded, sorted
/// soonest first), rewriting the file only when that changes it, and re-reading
/// just before the write so a line an agent appended in between is kept.
pub fn maintain_reminders(loc: &RepoLoc, zone: &impl reminders::Zone) -> Result<Vec<Reminder>> {
    let text = read_muxel_text(loc, REMINDERS_FILE)?;
    if reminders::plan_rewrite(&text, zone).is_none() {
        return Ok(reminders::reminders_in(&text, zone));
    }
    let fresh = read_muxel_text(loc, REMINDERS_FILE)?;
    match reminders::plan_rewrite(&fresh, zone) {
        Some(doc) => {
            write_reminders_text(loc, &doc)?;
            Ok(reminders::reminders_in(&doc, zone))
        }
        None => Ok(reminders::reminders_in(&fresh, zone)),
    }
}

/// Apply a user edit (dismiss, snooze, add, delete) to the reminders as they are on
/// disk *now*, then write the maintained result and return it.
pub fn edit_reminders(
    loc: &RepoLoc,
    zone: &impl reminders::Zone,
    edit: impl FnOnce(&mut Vec<Reminder>),
) -> Result<Vec<Reminder>> {
    let text = read_muxel_text(loc, REMINDERS_FILE)?;
    let mut list = reminders::reminders_in(&text, zone);
    edit(&mut list);
    let kept = reminders::maintain(list.into_iter().map(reminders::Line::Reminder).collect());
    write_reminders_text(loc, &reminders::render_document(&kept, zone))?;
    Ok(kept)
}

/// Filename of a remote project's synced pane layout, under `<root>/.muxel/`.
const REMOTE_LAYOUT_FILE: &str = "workspace.json";
/// One-level backup of the previous layout, written before each overwrite.
const REMOTE_LAYOUT_BAK: &str = "workspace.bak.json";

/// Absolute path of the synced layout file on the remote host.
pub fn remote_layout_abs(root: &str) -> String {
    format!(
        "{}/{MEMORY_DIR}/{REMOTE_LAYOUT_FILE}",
        root.trim_end_matches('/')
    )
}

/// Path of the synced layout file inside a local project root.
fn local_layout_abs(root: &Path) -> PathBuf {
    root.join(MEMORY_DIR).join(REMOTE_LAYOUT_FILE)
}

/// Write the layout JSON to `<root>/.muxel/workspace.json` on the local filesystem,
/// backing up any current copy to `workspace.bak.json` and git-ignoring `.muxel/`.
/// The local-project mirror of the remote push, so an SSH peer (the iOS app) can
/// read a local project's panes.
fn push_local_layout(root: &Path, json: &str) -> Result<()> {
    let dir = root.join(MEMORY_DIR);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let file = dir.join(REMOTE_LAYOUT_FILE);
    if file.exists() {
        let _ = std::fs::copy(&file, dir.join(REMOTE_LAYOUT_BAK));
    }
    let _ = ensure_gitignored(root, &format!("{MEMORY_DIR}/"));
    std::fs::write(&file, json).with_context(|| format!("writing {}", file.display()))
}

/// The shell command that prepares the remote for a layout push: ensure
/// `<root>/.muxel/` exists, back up any current `workspace.json` to
/// `workspace.bak.json`, and git-ignore `.muxel/`. Pure (no I/O) so its shape is
/// unit-testable; mirrors `ensure_memory_file`'s remote branch.
fn remote_push_prep_cmd(os: RemoteOs, root: &str) -> String {
    let rel = format!("{MEMORY_DIR}/{REMOTE_LAYOUT_FILE}");
    let bak = format!("{MEMORY_DIR}/{REMOTE_LAYOUT_BAK}");
    let ignore_line = format!("{MEMORY_DIR}/");
    remote_ops::push_prep(os, root, MEMORY_DIR, &rel, &bak, &ignore_line)
}

/// Read a project's synced layout JSON (`<root>/.muxel/workspace.json`) — over SSH
/// for a remote project, or from the local filesystem for a local one. `None` if
/// missing, oversized, or unreadable.
pub fn fetch_remote_layout(loc: &RepoLoc) -> Option<String> {
    match loc {
        RepoLoc::Remote(c) => read_remote_file(loc, &remote_layout_abs(&c.remote_path)),
        RepoLoc::Local(root) => {
            let path = local_layout_abs(root);
            if std::fs::metadata(&path).ok()?.len() > MAX_REMOTE_BYTES {
                return None;
            }
            std::fs::read_to_string(&path).ok()
        }
    }
}

/// A poll distinguishes a missing local layout from a failed/oversized read.
/// Only a successful read (or confirmed absence) may release a pending close.
pub fn fetch_layout_for_poll(loc: &RepoLoc) -> (bool, Option<String>) {
    if let RepoLoc::Local(root) = loc {
        let path = local_layout_abs(root);
        match std::fs::metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (true, None),
            Ok(metadata) if metadata.len() <= MAX_REMOTE_BYTES => {}
            _ => return (false, None),
        }
        return match std::fs::read_to_string(path) {
            Ok(json) => (true, Some(json)),
            Err(_) => (false, None),
        };
    }
    let json = fetch_remote_layout(loc);
    (json.is_some(), json)
}

/// Push the project's pane-layout JSON to `<root>/.muxel/workspace.json`, backing up
/// the previous copy to `workspace.bak.json` first and ensuring `.muxel/` is
/// git-ignored — over SSH for a remote project, on the local filesystem for a local
/// one. `json` is produced by `muxel_core::RemoteLayout::to_json`.
pub fn push_remote_layout(loc: &RepoLoc, json: &str) -> Result<()> {
    let c = match loc {
        RepoLoc::Remote(c) => c,
        RepoLoc::Local(root) => return push_local_layout(root, json),
    };
    let root = c.remote_path.trim_end_matches('/');
    let out = remote_ssh_command(c, remote_push_prep_cmd(c.host.os, root))
        .output()
        .map_err(|e| ssh_spawn_error(c.host.auth, e))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        let msg = msg.trim();
        bail!(
            "{}",
            if msg.is_empty() {
                "prepare remote layout failed"
            } else {
                msg
            }
        );
    }
    write_remote_file(loc, &remote_layout_abs(root), json)
}

/// `git <args>` at `loc`; trimmed single-line stdout on success, else `None`.
fn git_line_loc(loc: &RepoLoc, args: &[&str]) -> Option<String> {
    let out = git_output(loc, args).ok().filter(|o| o.status.success())?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// `git <args>` at `loc`; `bail!`s with stderr (a useful toast) on failure.
fn git_run_loc(loc: &RepoLoc, args: &[&str]) -> Result<String> {
    let out =
        git_write_output(loc, args).with_context(|| format!("running `git {}`", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    // git writes its human summary to stdout (pull / commit / stash) or stderr
    // (push / fetch) — return whichever is non-empty so callers can surface it.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let summary = stdout.trim();
    Ok(if summary.is_empty() {
        String::from_utf8_lossy(&out.stderr).trim().to_string()
    } else {
        summary.to_string()
    })
}

/// Run a one-off command on a remote host over SSH, reusing/establishing the
/// host's ControlMaster. `ConnectTimeout` + `BatchMode` (non-password) make it
/// fail fast instead of blocking on a prompt; password auth feeds `sshpass` via
/// `$SSHPASS`. `remote_cmd` is a single shell command string (already quoted).
fn ssh_exec(
    host: &RemoteHost,
    control_path: &str,
    password: Option<&str>,
    remote_cmd: &str,
) -> Result<()> {
    let out = ssh_run(host, control_path, password, remote_cmd)?;
    if out.status.success() {
        return Ok(());
    }
    bail!("{}", ssh_error_message(&out));
}

/// Run `remote_cmd` over ssh and return its raw output. Lower level than
/// [`ssh_exec`]: callers inspect the exit status themselves (e.g. to tell an ssh
/// transport failure apart from the remote command exiting non-zero).
fn ssh_run(
    host: &RemoteHost,
    control_path: &str,
    password: Option<&str>,
    remote_cmd: &str,
) -> Result<std::process::Output> {
    let mut argv = ssh::connection_args(host, control_path);
    // `ConnectTimeout` comes from `base_args`; `BatchMode` (non-password) fails
    // fast instead of blocking on a password prompt to a non-tty.
    if password.is_none() {
        argv.push("-o".into());
        argv.push("BatchMode=yes".into());
    }
    argv.push(ssh::target(host));
    argv.push("--".into());
    argv.push(remote_cmd.to_string());

    let mut cmd;
    if host.auth == SshAuth::Password {
        cmd = command("sshpass");
        cmd.arg("-e").arg("ssh").args(&argv);
        if let Some(pw) = password {
            cmd.env("SSHPASS", pw);
        }
    } else {
        cmd = command("ssh");
        cmd.args(&argv);
    }
    ssh_output(host.auth, &mut cmd).map_err(|e| ssh_spawn_error(host.auth, e))
}

/// Pauses before each rerun of an `sshpass` that couldn't open its local pty —
/// see [`ssh_output`]. About 1.5s in all, well inside a connect's timeout.
const SSHPASS_PTY_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(400),
    Duration::from_millis(1000),
];

/// `cmd.output()` for an ssh run built for `auth`. A password run goes through
/// `sshpass`, which first opens a local pty to type the password into; macOS
/// occasionally refuses that for a moment ("Failed to get a pseudo terminal:
/// Unknown error: -6") with ptys to spare, and a manual retry then works. sshpass
/// gives up before it starts ssh, so nothing reached the host and rerunning is
/// always safe: it's retried a few times, and the last output returned as-is.
fn ssh_output(auth: SshAuth, cmd: &mut Command) -> std::io::Result<std::process::Output> {
    let mut out = cmd.output()?;
    if auth != SshAuth::Password {
        return Ok(out);
    }
    for delay in SSHPASS_PTY_RETRY_DELAYS {
        if !is_sshpass_pty_failure(out.status.code(), &out.stderr) {
            break;
        }
        std::thread::sleep(delay);
        out = cmd.output()?;
    }
    Ok(out)
}

/// Whether an `sshpass` run failed setting up its local pty, before it ran ssh:
/// its runtime-error exit (3) after one of the lines it prints when
/// `posix_openpt`, `grantpt` or `unlockpt` fails.
fn is_sshpass_pty_failure(code: Option<i32>, stderr: &[u8]) -> bool {
    const PTY_SETUP: [&str; 3] = [
        "Failed to get a pseudo terminal",
        "Failed to change pseudo terminal's permission",
        "Failed to unlock pseudo terminal",
    ];
    code == Some(3) && {
        let err = String::from_utf8_lossy(stderr);
        let err = err.trim_start();
        PTY_SETUP.iter().any(|line| err.starts_with(line))
    }
}

/// A human message for an ssh transport/auth failure: ssh's stderr, or a generic
/// line when ssh said nothing.
fn ssh_error_message(out: &std::process::Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr);
    let msg = err.trim();
    if msg.is_empty() {
        "connection failed".to_string()
    } else {
        msg.to_string()
    }
}

/// Whether a non-zero ssh run was ssh's own *transport/auth* failure rather than
/// the remote command exiting non-zero. ssh uses exit code 255 for its own errors
/// and otherwise passes the remote command's status through; `sshpass` uses 2..=6
/// for its auth failures (a passed-through command status — e.g. 1 from `test` —
/// is the command's own code, so it must NOT be treated as a connection failure).
fn is_ssh_transport_failure(auth: SshAuth, code: Option<i32>) -> bool {
    match code {
        Some(255) => true,
        Some(c) if auth == SshAuth::Password && (2..=6).contains(&c) => true,
        _ => false,
    }
}

/// Whether `code` is that of the program ssh ran on the host. Not if ssh itself was killed
/// or its terminal couldn't be read (`cut_off`): a killed one has a code, too.
pub fn ended_on_host(auth: SshAuth, code: Option<i32>, cut_off: bool) -> bool {
    !cut_off && code.is_some() && !is_ssh_transport_failure(auth, code)
}

/// Scan a remote host for muxel projects: `find $HOME` for the
/// `.muxel/workspace.json` markers muxel writes on sync, returning the deduped,
/// sorted project roots. Depth-capped and heavy dirs pruned so it's quick over a
/// one-shot exec channel — the desktop port of the iOS `ProjectDiscovery` scan. A
/// non-zero `find` (unreadable dirs) is fine; only an ssh transport/auth failure is
/// surfaced as an error.
pub fn scan_remote_projects(
    host: &RemoteHost,
    control_path: &str,
    password: Option<&str>,
) -> Result<Vec<String>> {
    const MARKER: &str = "/.muxel/workspace.json";
    /// Directories never worth descending into, on either OS: big, and never a
    /// project root muxel put a marker in.
    const PRUNE: &[&str] = &[
        "node_modules",
        ".git",
        ".cache",
        ".cargo",
        ".rustup",
        ".npm",
        "target",
        "vendor",
        "Library",
        ".Trash",
    ];
    let cmd = remote_ops::scan_projects(host.os, MARKER, 7, PRUNE);
    let out = ssh_run(host, control_path, password, &cmd)?;
    if !out.status.success() && is_ssh_transport_failure(host.auth, out.status.code()) {
        bail!("{}", ssh_error_message(&out));
    }
    let mut roots: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| l.ends_with(MARKER))
        .map(|l| l[..l.len() - MARKER.len()].to_string())
        .filter(|r| !r.is_empty())
        .collect();
    roots.sort();
    roots.dedup();
    Ok(roots)
}

/// Map an ssh/sshpass spawn failure to an actionable message: a missing
/// `sshpass` (saved-password auth, Unix-only) or a missing `ssh`.
fn ssh_spawn_error(auth: SshAuth, e: std::io::Error) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        if auth == SshAuth::Password {
            anyhow::anyhow!(
                "`sshpass` not found — it's required for saved-password auth and is \
                 Linux/macOS only. Install it, or use a key file / ssh-agent instead."
            )
        } else {
            anyhow::anyhow!("`ssh` not found on PATH")
        }
    } else {
        anyhow::Error::new(e).context("running ssh")
    }
}

/// Verify a host's SSH config by opening a quick connection (an OS no-op).
/// Also establishes the master at `control_path`, so the panes that ride it
/// connect instantly.
pub fn ssh_check(host: &RemoteHost, control_path: &str, password: Option<&str>) -> Result<()> {
    ssh_exec(host, control_path, password, remote_ops::noop(host.os))
}

/// Verify a host's *credentials* with a **fresh** connection. Unlike [`ssh_check`]
/// it never reuses the ControlMaster (a warm socket would otherwise let any
/// password "succeed"), and for password auth it forces password authentication
/// so a working key can't mask a wrong password. Returns the ssh error (e.g.
/// "Permission denied") on failure.
pub fn ssh_verify(host: &RemoteHost, password: Option<&str>) -> Result<()> {
    let mut argv = ssh::base_args(host); // includes ConnectTimeout
    argv.push("-o".into());
    argv.push("ControlPath=none".into()); // never multiplex a credential test
    argv.push("-o".into());
    argv.push("NumberOfPasswordPrompts=1".into());
    if host.auth == SshAuth::Password {
        // Force password auth so a working key can't make a bad password pass.
        argv.push("-o".into());
        argv.push("PreferredAuthentications=password".into());
        argv.push("-o".into());
        argv.push("PubkeyAuthentication=no".into());
    } else {
        // No password to type → fail fast instead of blocking on a prompt.
        argv.push("-o".into());
        argv.push("BatchMode=yes".into());
    }
    argv.push(ssh::target(host));
    argv.push("--".into());
    argv.push(remote_ops::noop(host.os).into());

    let mut cmd;
    if host.auth == SshAuth::Password {
        cmd = command("sshpass");
        cmd.arg("-e").arg("ssh").args(&argv);
        if let Some(pw) = password {
            cmd.env("SSHPASS", pw);
        }
    } else {
        cmd = command("ssh");
        cmd.args(&argv);
    }
    let out = ssh_output(host.auth, &mut cmd).map_err(|e| ssh_spawn_error(host.auth, e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.trim();
        let msg = if msg.is_empty() {
            "connection failed"
        } else {
            msg
        };
        bail!("{msg}");
    }
    Ok(())
}

/// How long the remote agent lookup may take, the user's login shell included,
/// before it is abandoned (and then nothing is hidden).
const REMOTE_PROGRAMS_BUDGET: Duration = Duration::from_secs(20);

/// Which of `programs` the connection's host can launch (see
/// [`remote_ops::find_programs`]), or `None` when the lookup failed or ran out
/// of time, which says nothing about what is installed.
pub fn remote_installed_programs(
    conn: &RemoteConn,
    programs: &[String],
) -> Option<HashSet<String>> {
    let cmd = remote_ssh_command(conn, remote_ops::find_programs(conn.host.os, programs));
    let out = run_tmux_output_until(cmd, Instant::now() + REMOTE_PROGRAMS_BUDGET).ok()?;
    let found = remote_ops::parse_found_programs(&String::from_utf8_lossy(&out.stdout))?;
    Some(found.into_iter().collect())
}

/// Check that `dir` exists (and is a directory) on the remote host.
pub fn ssh_test_dir(
    host: &RemoteHost,
    control_path: &str,
    password: Option<&str>,
    dir: &str,
) -> Result<()> {
    let out = ssh_run(
        host,
        control_path,
        password,
        &remote_ops::test_dir(host.os, dir),
    )?;
    if out.status.success() {
        return Ok(());
    }
    // ssh connected fine but `test -d` failed → it's the PATH, not the link.
    // A genuine ssh transport/auth failure keeps the connection message instead.
    if is_ssh_transport_failure(host.auth, out.status.code()) {
        bail!("{}", ssh_error_message(&out));
    }
    bail!("directory not found: {dir}");
}

/// Remove a host's stale known_hosts entry (`ssh-keygen [-f <file>] -R <entry>`)
/// — the accept path of the changed-host-key dialog. `entry` is the token ssh
/// itself reported (`example.com`, `[example.com]:2222`, or a config alias);
/// ssh-keygen handles hashed entries itself and backs the file up to
/// `known_hosts.old`. The reconnect then re-pins the new key via `accept-new`.
pub fn forget_host_key(entry: &str, file: Option<&str>) -> Result<()> {
    let out = command("ssh-keygen")
        .args(ssh::keygen_remove_args(entry, file))
        .output()
        .context("run ssh-keygen")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.trim();
        bail!(
            "{}",
            if msg.is_empty() {
                "ssh-keygen -R failed"
            } else {
                msg
            }
        );
    }
    Ok(())
}

/// The stored known_hosts fingerprints for a host (`ssh-keygen -l -F <entry>`),
/// as `(key type, fingerprint)` pairs — shown as "Stored" in the changed-key
/// dialog. Best-effort: empty on any failure (the dialog says "not found").
pub fn stored_host_key_fingerprints(entry: &str, file: Option<&str>) -> Vec<(String, String)> {
    command("ssh-keygen")
        .args(ssh::keygen_find_args(entry, file))
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| ssh::parse_keygen_lookup(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// [`create_worktree`] for a new pane. `Ok(None)`: `repo` is in no repository, or there
/// is no git to say so.
pub fn new_worktree(
    repo: &Path,
    path: &Path,
    branch: &str,
) -> std::result::Result<Option<NewWorktree>, NoWorktree> {
    let looked = git_read_command()
        .env("LC_ALL", "C")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--git-dir"])
        .profiled_output();
    let Ok(looked) = looked else {
        return Ok(None);
    };
    if !looked.status.success() {
        let why = String::from_utf8_lossy(&looked.stderr);
        if !repo.is_dir() || why.contains(remote_ops::NOT_A_REPOSITORY) {
            return Ok(None);
        }
        return Err(NoWorktree::Failed(why.trim().into()));
    }
    if git_line(repo, &["rev-parse", "--verify", "HEAD^{commit}"]).is_none() {
        return Err(NoWorktree::NoCommit);
    }
    let base = create_worktree(repo, path, branch)
        .map_err(|error| NoWorktree::Failed(format!("{error:#}")))?;
    Ok(Some(NewWorktree {
        path: path.into(),
        branch: branch.into(),
        base,
    }))
}

/// Make the worktree `dir` on a new `branch` of the repository at `c`, on its host: see
/// [`remote_ops::create_worktree`]. `Ok(None)`: there is no repository.
pub fn create_worktree_on_host(
    c: &RemoteConn,
    dir: &str,
    branch: &str,
) -> std::result::Result<Option<NewWorktree>, NoWorktree> {
    let (os, auth) = (c.host.os, c.host.auth);
    let ask = if os.is_windows() {
        remote_ops::find_repository(&c.remote_path)
    } else {
        remote_ops::create_worktree(&c.remote_path, dir, branch)
    };
    let out = ssh_output(auth, &mut remote_ssh_command(c, ask))
        .map_err(|e| NoWorktree::Failed(format!("{:#}", ssh_spawn_error(auth, e))))?;
    let (said, error) = (
        String::from_utf8_lossy(&out.stdout),
        ssh_error_message(&out),
    );
    if !os.is_windows() {
        return remote_ops::worktree_reply(&said, branch, error);
    }
    if remote_ops::no_repository(&said) || remote_ops::no_repository(&error) {
        Ok(None)
    } else if out.status.success() {
        Err(NoWorktree::WindowsHost)
    } else {
        Err(NoWorktree::Failed(error))
    }
}

/// Create a worktree at `worktree_path` on a new `branch`, based on `repo`'s
/// HEAD. Returns what it was made from, for its diff to compare with: the
/// branch `repo` has checked out, or its commit when detached (`None` when git
/// can't say).
pub fn create_worktree(repo: &Path, worktree_path: &Path, branch: &str) -> Result<Option<String>> {
    let base = repo_current_branch(&RepoLoc::Local(repo.to_path_buf())).or_else(|| repo_head(repo));
    let output = command("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "add", "-b", branch])
        .arg(worktree_path)
        .profiled_output()
        .context("running `git worktree add`")?;
    if !output.status.success() {
        bail!(
            "git worktree add: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(base)
}

/// Count uncommitted changes in `worktree_path` (staged, unstaged, untracked).
/// 0 if the path is gone or git fails — callers treat that as "clean".
pub fn worktree_change_count(worktree_path: &Path) -> usize {
    if !worktree_path.exists() {
        return 0;
    }
    git_read_command()
        .arg("-C")
        .arg(worktree_path)
        .args(["status", "--porcelain"])
        .profiled_output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count()
        })
        .unwrap_or(0)
}

/// The repo's current HEAD commit SHA — the base a worktree branch is measured
/// against. `None` if git fails.
pub fn repo_head(repo: &Path) -> Option<String> {
    git_line(repo, &["rev-parse", "HEAD"])
}

/// The repo's current branch, including before its first commit, spelled so git
/// takes it for the branch (`heads/<name>` where a tag shares the name). `None`
/// when detached or git fails. A new worktree records it as its base; works for
/// local and remote repos. The branch poll reads a local project's branch with
/// its branch list instead (see [`read_branches`]).
pub fn repo_current_branch(loc: &RepoLoc) -> Option<String> {
    // `rev-parse --abbrev-ref` shortens a name as `git branch` does
    // (`heads/<name>` when a remote-tracking ref shares it, where
    // `symbolic-ref --short` doesn't), but has no answer before the first
    // commit, where it exits 128. Only then is `symbolic-ref` worth a second
    // launch: ssh failing to connect exits 255.
    let out = git_output(loc, &["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
    let head = String::from_utf8_lossy(&out.stdout)
        .trim_end_matches(['\r', '\n'])
        .to_string();
    if out.status.success() {
        return (!head.is_empty() && head != "HEAD").then_some(head);
    }
    // Where there's no repository git exits 128 too, printing nothing.
    if out.status.code() != Some(128) || head != "HEAD" {
        return None;
    }
    git_line_loc(loc, &["symbolic-ref", "--quiet", "--short", "HEAD"])
}

/// Environment variables that choose the repository or change how git looks
/// for it. Git children inherit muxel's environment, and [`git_ref_stamp`]
/// doesn't follow these, so with any of them set the stamp is unsettled (see
/// [`GitRefStamp`]). `GIT_CEILING_DIRECTORIES` needn't be: a ceiling can only
/// stop git short of the repository the stamp watches.
const GIT_DISCOVERY_ENV: [&str; 4] = [
    "GIT_DIR",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
];

/// Whether git accepts a ref name, whole or the part after `refs/heads/`, by
/// the rules of its `check_refname_format`: no empty component, none starting
/// with `.` or ending in `.lock`, no `..` or `@{`, no trailing `.`, and no
/// control character, DEL, space or any of `~ ^ : ? * [ \`. git reads a HEAD
/// naming anything else as no ref at all.
fn is_valid_ref_name(name: &str) -> bool {
    !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || br" ~^:?*[\".contains(&b))
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

/// HEAD's contents in `git_dir`, when git's answer for the current branch rests
/// only on files [`git_ref_stamp`] watches, so the stamp moves whenever that
/// answer can: HEAD is a file, not a symlink, and the ref it names, if any,
/// holds an object id itself (see [`ref_is_direct`]). `None` where git would
/// follow HEAD on through a file the stamp doesn't read. That folder's stamp
/// is then unsettled (see [`GitRefStamp`]).
fn settled_head(git_dir: &Path, common: &Path) -> Option<Vec<u8>> {
    let path = git_dir.join("HEAD");
    if std::fs::symlink_metadata(&path).ok()?.is_symlink() {
        return None;
    }
    let head = std::fs::read(&path).ok()?;
    // git trims the end and skips whitespace after `ref:`. Anything else is an
    // object id, a detached HEAD the stamp holds as it is.
    if let Some(target) = trim_git_space_end(&head).strip_prefix(b"ref:") {
        let at = target
            .iter()
            .position(|b| !is_git_space(b))
            .unwrap_or(target.len());
        let refname = std::str::from_utf8(&target[at..]).ok()?;
        if !ref_is_direct(git_dir, common, refname) {
            return None;
        }
    }
    Some(head)
}

/// Whether `refname` holds an object id itself rather than naming another ref:
/// a loose file of just an id, or no loose file (packed, where a ref can't name
/// another, or not created yet). A name git rejects counts too, since git reads
/// no file for it. Per-worktree refs (outside `refs/`, or under `refs/bisect/`,
/// `refs/worktree/` or `refs/rewritten/`) live in the worktree's own git dir,
/// the rest in the common one.
fn ref_is_direct(git_dir: &Path, common: &Path, refname: &str) -> bool {
    if !is_valid_ref_name(refname) {
        return true;
    }
    let per_worktree = !refname.starts_with("refs/")
        || ["refs/bisect/", "refs/worktree/", "refs/rewritten/"]
            .iter()
            .any(|prefix| refname.starts_with(prefix));
    let path = if per_worktree { git_dir } else { common }.join(refname);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            meta.is_file()
                && std::fs::read(&path).is_ok_and(|bytes| {
                    let id = trim_git_space_end(&bytes);
                    matches!(id.len(), 40 | 64) && id.iter().all(u8::is_ascii_hexdigit)
                })
        }
        Err(e) => matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
    }
}

/// Whitespace as git's `isspace` has it: space, tab, newline, carriage return.
fn is_git_space(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

/// `bytes` without trailing git whitespace, as git's `strbuf_rtrim` leaves a ref.
fn trim_git_space_end(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|b| !is_git_space(b))
        .map_or(0, |i| i + 1);
    &bytes[..end]
}

/// Where a git dir's shared refs live: the main repo's git dir for a linked
/// worktree (its `commondir` file), else the git dir itself.
fn common_git_dir(git_dir: &Path) -> PathBuf {
    std::fs::read_to_string(git_dir.join("commondir"))
        .map(|rel| git_dir.join(rel.trim()))
        .unwrap_or_else(|_| git_dir.to_path_buf())
}

/// A cheap stamp of the git metadata [`read_branches`] reads for a local
/// `dir`: the git dir found, HEAD's contents, the loose branch
/// names, and the size/mtime of `packed-refs` and reftable's `tables.list` (a
/// linked worktree's own as well, which holds its HEAD). It takes a few `stat`s
/// and no `git` subprocess, so the status poll re-runs git only when this
/// moves. Not a repo is a stamp too, so a `git init` there is noticed.
///
/// Where those files can't vouch for what git reads, the stamp is unsettled:
/// that is with a variable from [`GIT_DISCOVERY_ENV`] set, a folder that can't
/// be resolved, or a HEAD [`settled_head`] turns down. Unsettled is a state,
/// not a change: such stamps all compare equal, so only a move into or out of
/// it, or the shorter backstop [`GitRefStamp::backstop`] gives it, asks git.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitRefStamp {
    unsettled: bool,
    git_dir: Option<PathBuf>,
    head: Option<Vec<u8>>,
    branches: Vec<PathBuf>,
    packed_refs: Option<(std::time::SystemTime, u64)>,
    reftable: Option<(std::time::SystemTime, u64)>,
    worktree_reftable: Option<(std::time::SystemTime, u64)>,
}

impl GitRefStamp {
    /// How long the branch poll lets this stamp stand before asking git
    /// anyway. A settled stamp waits five minutes, for what it can't see (git
    /// config, `safe.directory`, git installed later). An unsettled one can't
    /// see the repository or ref git reads, so it gets the one minute the poll
    /// waited before the stamp could vouch for anything: a label there is at
    /// most that stale, at no more launches than then.
    pub fn backstop(&self) -> Duration {
        Duration::from_secs(if self.unsettled { 60 } else { 300 })
    }
}

pub fn git_ref_stamp(dir: &Path) -> GitRefStamp {
    git_ref_stamp_with(dir, |key| std::env::var_os(key))
}

/// [`git_ref_stamp`], reading git's environment from `env`.
fn git_ref_stamp_with(dir: &Path, env: impl Fn(&str) -> Option<OsString>) -> GitRefStamp {
    let unsettled = || GitRefStamp {
        unsettled: true,
        ..GitRefStamp::default()
    };
    if GIT_DISCOVERY_ENV.iter().any(|key| env(key).is_some()) {
        return unsettled();
    }
    // No ceilings: a ceiling can only stop git short of the repo this walk
    // finds, so watching that repo may cost a launch but never misses a change.
    let (git_dir, broken) = match find_git_dir(dir) {
        Ok(None) => return GitRefStamp::default(),
        Ok(Some(GitDir::Dot(git_dir) | GitDir::Bare(git_dir))) => (git_dir, false),
        Ok(Some(GitDir::Broken(dot))) => (dot, true),
        Err(_) => return unsettled(),
    };
    // A linked worktree's branches live in the main repo's git dir.
    let common = common_git_dir(&git_dir);
    // git stops at a broken `.git` with an error until the folder changes.
    let head = if broken {
        None
    } else {
        let Some(head) = settled_head(&git_dir, &common) else {
            return unsettled();
        };
        Some(head)
    };
    let file_stamp = |path: PathBuf| {
        let meta = std::fs::metadata(path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    };
    let heads = common.join("refs").join("heads");
    let mut branches = Vec::new();
    let mut dirs = vec![heads.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(path);
            } else if let Ok(name) = path.strip_prefix(&heads) {
                branches.push(name.to_path_buf());
            }
        }
    }
    branches.sort();
    let reftable = file_stamp(common.join("reftable").join("tables.list"));
    // Switching branches in a linked reftable worktree rewrites only its own
    // table: its HEAD file is the placeholder.
    let worktree_reftable = (reftable.is_some() && git_dir != common)
        .then(|| file_stamp(git_dir.join("reftable").join("tables.list")))
        .flatten();
    GitRefStamp {
        unsettled: false,
        head,
        branches,
        packed_refs: file_stamp(common.join("packed-refs")),
        reftable,
        worktree_reftable,
        git_dir: Some(git_dir),
    }
}

/// Where git finds the repository for a folder.
#[derive(Debug, PartialEq, Eq)]
enum GitDir {
    /// A `.git` directory that is a repository, or the repository a `.git`
    /// file's `gitdir:` names (a linked worktree, a submodule).
    Dot(PathBuf),
    /// A folder that is itself a repository: a bare repo, or the inside of a
    /// `.git`.
    Bare(PathBuf),
    /// A `.git` file that doesn't name a repository. git stops there with an
    /// error.
    Broken(PathBuf),
}

/// The git dir for `dir`, found as git finds it. git starts from the folder's
/// real path, since its `chdir` resolves symlinks and junctions, and walks up to
/// the nearest folder with a `.git` file, a `.git` directory that is a
/// repository, or that is a repository itself (see [`is_git_directory`]). On
/// Linux and macOS it stops at a filesystem boundary. Ceilings aren't followed
/// (see [`GIT_DISCOVERY_ENV`]). `Ok(None)` when there is none, or when `dir` is
/// missing or not a folder, where git can't start. `Err` when `dir` can't be
/// resolved or a `.git` file can't be read.
fn find_git_dir(dir: &Path) -> std::io::Result<Option<GitDir>> {
    let real = match real_dir(dir) {
        Ok(real) if real.is_dir() => real,
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    let elsewhere = {
        use std::os::unix::fs::MetadataExt as _;
        let device = std::fs::metadata(&real)?.dev();
        move |d: &Path| std::fs::metadata(d).map(|m| m.dev()).ok() != Some(device)
    };
    for d in real.ancestors() {
        #[cfg(unix)]
        if d != real && elsewhere(d) {
            return Ok(None);
        }
        let dot = d.join(".git");
        match std::fs::metadata(&dot) {
            Ok(meta) if meta.is_file() => {
                // git takes the rest of the file after `gitdir: `, less
                // trailing newlines, relative to the folder holding it.
                let text = String::from_utf8(std::fs::read(&dot)?)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                let target = text
                    .strip_prefix("gitdir: ")
                    .map(|rest| rest.trim_end_matches(['\n', '\r']))
                    .filter(|rest| !rest.is_empty())
                    .map(|rest| d.join(rest))
                    .filter(|target| is_git_directory(target));
                return Ok(Some(target.map_or(GitDir::Broken(dot), GitDir::Dot)));
            }
            Ok(_) if is_git_directory(&dot) => return Ok(Some(GitDir::Dot(dot))),
            // git passes over a `.git` directory that isn't a repository.
            Ok(_) | Err(_) => {}
        }
        if is_git_directory(d) {
            return Ok(Some(GitDir::Bare(d.to_path_buf())));
        }
    }
    Ok(None)
}

/// Whether git takes `dir` for a repository, by the test its discovery applies
/// (`is_git_directory` in git's `setup.c`): a HEAD git's `validate_headref`
/// accepts, and `objects` and `refs` in the common dir. On Linux and macOS git
/// also needs to be able to enter those two, which this doesn't check.
fn is_git_directory(dir: &Path) -> bool {
    if !head_is_valid(&dir.join("HEAD")) {
        return false;
    }
    let common = common_git_dir(dir);
    ["objects", "refs"]
        .iter()
        .all(|part| std::fs::metadata(common.join(part)).is_ok())
}

/// Whether git's `validate_headref` accepts the HEAD at `path`: a symlink into
/// `refs/`, or a file whose first 255 bytes are `ref:`, optional whitespace and
/// `refs/…`, or begin with an object id.
fn head_is_valid(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.is_symlink() {
        return std::fs::read_link(path)
            .is_ok_and(|target| target.as_os_str().as_encoded_bytes().starts_with(b"refs/"));
    }
    let mut start = Vec::with_capacity(255);
    if std::fs::File::open(path)
        .and_then(|file| file.take(255).read_to_end(&mut start))
        .is_err()
    {
        return false;
    }
    if let Some(rest) = start.strip_prefix(b"ref:") {
        let at = rest
            .iter()
            .position(|b| !is_git_space(b))
            .unwrap_or(rest.len());
        if rest[at..].starts_with(b"refs/") {
            return true;
        }
    }
    start.len() >= 40 && start[..40].iter().all(u8::is_ascii_hexdigit)
}

/// `dir` with symlinks and junctions resolved. On Windows, without the `\\?\`
/// prefix on a drive path, so a relative `gitdir:` joined onto it still
/// resolves `..`.
fn real_dir(dir: &Path) -> std::io::Result<PathBuf> {
    let real = std::fs::canonicalize(dir)?;
    #[cfg(windows)]
    if let Some(rest) = real.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return Ok(PathBuf::from(rest));
    }
    Ok(real)
}

/// Run a git command in `dir` and return its trimmed single-line stdout on
/// success, else `None`.
fn git_line(dir: &Path, args: &[&str]) -> Option<String> {
    let out = git_read_command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .profiled_output()
        .ok()
        .filter(|o| o.status.success())?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Work that would go with a worktree and its branch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnlandedWork {
    /// Files changed or never added, as `git status` lists them.
    pub files: usize,
    pub commits: usize,
    /// See [`LeftBehind::submodules`].
    pub submodules: bool,
}

impl UnlandedWork {
    /// Whether there is none that git knows of. Look at `submodules` too before
    /// removing anything.
    pub fn is_none(self) -> bool {
        self.files == 0 && self.commits == 0
    }
}

/// What the worktree at `path` and its `branch` hold that the project at `repo`
/// doesn't. The commits are those of the branch and of whatever is checked out in
/// the worktree: an agent can have left its branch for another, or for none. They
/// count unless they are in the branch the project has checked out. With none
/// checked out there, as while trying the worktree's own commit or in a paused
/// rebase, they count as in [`work_only_there`].
///
/// An error when git can't tell. That is not the same as nothing, and nothing may
/// be removed on it.
pub fn unlanded_work(
    repo: &Path,
    path: &Path,
    branch: Option<&str>,
    made_from: Option<&str>,
) -> Result<UnlandedWork> {
    let loc = RepoLoc::Local(repo.to_path_buf());
    match checked_out_branch(&loc) {
        Some(target) => work_outside(repo, path, branch, &[branch_ref(&target)]),
        None => work_only_there(repo, path, branch, made_from),
    }
}

/// [`unlanded_work`], but a commit counts only if no other branch, no tag and
/// nothing fetched has it: what would be on none once the worktree and its
/// `branch` are gone. Nor does it count if the worktree started with it.
/// `made_from` is [`muxel_core::Worktree::base`], a commit when the project was on
/// no branch then.
pub fn work_only_there(
    repo: &Path,
    path: &Path,
    branch: Option<&str>,
    made_from: Option<&str>,
) -> Result<UnlandedWork> {
    let mut others = Vec::new();
    if let Some(branch) = branch {
        // Where the file system ignores case, git can list it as `Topic/new` when `Topic/old`
        // was there first, and would take it for another one.
        let itself = branch_ref(branch).to_lowercase();
        let loc = RepoLoc::Local(repo.to_path_buf());
        let listed = git_read(
            &loc,
            &["for-each-ref", "--format=%(refname)", "refs/heads/"],
        )?;
        let spelled = listed.lines().filter(|name| name.to_lowercase() == itself);
        let names = spelled.filter_map(|name| name.strip_prefix("refs/heads/"));
        others.extend(names.map(|name| format!("--exclude={name}")));
    }
    others.extend(["--branches", "--remotes", "--tags"].map(String::from));
    if let Some(made_from) = made_from {
        let loc = RepoLoc::Local(repo.to_path_buf());
        let commit = format!("{made_from}^{{commit}}");
        others.extend(git_name(
            &loc,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &commit,
            ],
        ));
    }
    work_outside(repo, path, branch, &others)
}

/// The commits are those that `landed`, as `git rev-list` arguments, doesn't reach.
fn work_outside(
    repo: &Path,
    path: &Path,
    branch: Option<&str>,
    landed: &[String],
) -> Result<UnlandedWork> {
    let mut work = UnlandedWork::default();
    let mut tips = Vec::new();
    if worktree_folder_exists(path)? {
        let loc = RepoLoc::Local(path.to_path_buf());
        work.files = uncommitted_files(&loc)?;
        work.submodules = has_submodules(path)?;
        let head = git_read(&loc, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        tips.push(head.trim().to_string());
    } else if let Some(listed) = listed_worktree(repo, path)? {
        // Git still knows what was checked out in a folder that is gone.
        tips.extend(listed.head);
    }
    if let Some(branch) = branch.filter(|branch| branch_exists(repo, branch)) {
        tips.push(branch_ref(branch));
    }
    if !tips.is_empty() {
        let mut args = vec!["rev-list", "--count"];
        args.extend(tips.iter().map(String::as_str));
        args.push("--not");
        args.extend(landed.iter().map(String::as_str));
        let count = git_read(&RepoLoc::Local(repo.to_path_buf()), &args)?;
        work.commits = count.trim().parse()?;
    }
    Ok(work)
}

/// How many files at `loc` were changed or never added, whatever the config there
/// would hide. A new folder counts as one.
pub fn uncommitted_files(loc: &RepoLoc) -> Result<usize> {
    Ok(read_status(loc, "--untracked-files=normal")?
        .lines()
        .count())
}

/// With all untracked files listed, only a repository still appears as a
/// folder. Porcelain v2 also marks submodules in the third field of tracked
/// changes. Neither entry tells us which files changed inside during Undo.
pub(crate) fn status_lists_repository(path: PathBuf) -> Result<bool> {
    // A folder that was deleted during Undo holds no repository. Git would only
    // fail there, and the worktree would stay listed for no reason.
    if !worktree_folder_exists(&path)? {
        return Ok(false);
    }
    let out = git_output(
        &RepoLoc::Local(path),
        &[
            // A submodule's own status inherits config, not the outer flags.
            "-c",
            "status.showUntrackedFiles=all",
            "status",
            "--porcelain=v2",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?;
    // A warning about an unreadable folder can accompany a successful status.
    anyhow::ensure!(
        out.status.success() && out.stderr.is_empty(),
        "incomplete git status"
    );
    let status = String::from_utf8_lossy(&out.stdout);
    Ok(status.lines().any(|line| match line.strip_prefix("? ") {
        Some(path) => path.trim_end_matches('"').ends_with('/'),
        None => line
            .split_ascii_whitespace()
            .nth(2)
            .is_some_and(|kind| kind.starts_with('S')),
    }))
}

/// [`uncommitted_files`], with every file in a new folder, which can be a lot to read.
/// Also says whether another repository is among them. Git doesn't look into one, so it
/// stays a single folder.
pub fn every_uncommitted_file(loc: &RepoLoc) -> Result<(usize, bool)> {
    let status = read_status(loc, "--untracked-files=all")?;
    let is_folder =
        |line: &str| line.starts_with("?? ") && line.trim_end_matches('"').ends_with('/');
    Ok((status.lines().count(), status.lines().any(is_folder)))
}

fn read_status(loc: &RepoLoc, untracked: &str) -> Result<String> {
    let args = [
        "status",
        "--porcelain",
        untracked,
        "--ignore-submodules=none",
    ];
    git_read(loc, &args)
}

/// Whether a merge or rebase at `loc` left files in conflict that nobody has marked
/// resolved.
pub fn has_conflicts(loc: &RepoLoc) -> Result<bool> {
    Ok(!git_read(loc, &["diff", "--name-only", "--diff-filter=U"])?.is_empty())
}

/// Whether the folder of the worktree at `path` is there. An error when that can't
/// be said: with the folder around it gone too, as on a drive that is away, it may
/// still hold work.
fn worktree_folder_exists(path: &Path) -> Result<bool> {
    let there = path.try_exists()?;
    if !there && !path.parent().is_some_and(Path::exists) {
        bail!("its folder can't be reached");
    }
    Ok(there)
}

/// Delete `branch` from `repo` (force), and say whether it is gone. Git keeps a
/// branch a worktree still has checked out.
pub fn delete_branch(repo: &Path, branch: &str) -> bool {
    let loc = RepoLoc::Local(repo.to_path_buf());
    delete_branch_loc(&loc, branch).is_ok() || !branch_exists(repo, branch)
}

/// Whether `repo` has a local branch `branch`; yes when git can't say. A missing
/// ref exits 1, and a repository git can't read exits 128.
fn branch_exists(repo: &Path, branch: &str) -> bool {
    let missing = command("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}"))
        .profiled_output()
        .is_ok_and(|out| out.status.code() == Some(1));
    !missing
}

/// Stage **all** changes (tracked, untracked, and deletions) and commit them at
/// `loc`. Used where committing an entire worktree's work is the intent (e.g.
/// disposing a worktree). For a reviewed, file-by-file commit use
/// [`git_status_files`] + [`git_commit_paths`]. Errors on git failure. It takes in a
/// file in conflict as it stands, so look for one first.
pub fn git_commit(loc: &RepoLoc, msg: &str) -> Result<String> {
    git_run_loc(loc, &["add", "-A"])?;
    git_run_loc(loc, &["commit", "-m", msg])
}

/// [`git_commit`], unless a file still has conflict markers in it.
pub fn git_commit_all(loc: &RepoLoc, msg: &str) -> Result<String> {
    refuse_conflict_markers(loc, None)?;
    git_commit(loc, msg)
}

/// Fail if a file to be committed at `loc`, one of `paths` or any with no `paths`, is in
/// conflict and still has git's markers in it.
pub fn refuse_conflict_markers(loc: &RepoLoc, paths: Option<&[String]>) -> Result<()> {
    let unmerged = git_read(loc, &["ls-files", "-u", "-z", "--full-name", ":/"])?;
    if unmerged.is_empty() {
        return Ok(());
    }
    let check = ["-c", "diff.relative=false", "diff", "--check"];
    let out = git_output(loc, &check)?;
    // It exits with 2 for a marker, and for spaces at the end of a line.
    if !matches!(out.status.code(), Some(0 | 2)) {
        bail!("git diff: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let mut files = files_with_markers(&unmerged, &String::from_utf8_lossy(&out.stdout));
    files.retain(|file| paths.is_none_or(|paths| paths.iter().any(|path| path == file)));
    if !files.is_empty() {
        bail!(tf(
            "Nothing was committed, since there are still conflict markers in: {files}. If they belong there, stage the file first.",
            &[("files", &files.join(", "))],
        ));
    }
    Ok(())
}

/// The files in conflict that still have git's markers in them, going by what
/// `git ls-files -u -z` and `git diff --check` print. The first alone isn't enough: until
/// a file is staged, git counts it as in conflict, also once it's resolved in an editor.
pub(crate) fn files_with_markers<'a>(unmerged: &'a str, check: &str) -> Vec<&'a str> {
    // Git doesn't translate these words.
    let marked: HashSet<_> = check
        .lines()
        .filter_map(|line| line.strip_suffix(": leftover conflict marker"))
        .filter_map(|place| Some(place.rsplit_once(':')?.0))
        .collect();
    let mut files: Vec<_> = unmerged
        .split_terminator('\0')
        .filter_map(|entry| Some(entry.split_once('\t')?.1))
        .filter(|file| marked.contains(file))
        .collect();
    // It lists a file once for each side that has it.
    files.dedup();
    files
}

/// Stage `paths` (`git add -- <paths>`), relative to the repo root. A directory
/// stages everything under it. A name is taken as it's spelled: `[id].txt` alone is a
/// pattern to git, which `i.txt` fits too. Works local or remote.
pub fn git_add_paths(loc: &RepoLoc, paths: &[String]) -> Result<()> {
    let specs: Vec<String> = paths.iter().map(|p| format!(":(literal){p}")).collect();
    let mut args: Vec<&str> = vec!["add", "--"];
    args.extend(specs.iter().map(String::as_str));
    git_run_loc(loc, &args).map(|_| ())
}

/// One entry from `git status --porcelain` — i.e. a file a blanket `git add -A`
/// would stage. `status` is the two-char XY code (e.g. " M", "??", "A ", "D ",
/// "R "); `path` is the path to stage; `orig` is the source path for a
/// rename/copy (display only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitChange {
    pub status: String,
    pub path: String,
    pub orig: Option<String>,
}

/// List every changed/untracked file at `loc` — exactly what `git add -A` would
/// stage — from `git status --porcelain=v1 -z`. The `-z` (NUL-separated) form
/// sidesteps the path quoting `git status` otherwise applies to names with
/// spaces or non-ASCII characters. Paths are from the repository's root,
/// whatever folder of it `loc` is.
pub fn git_status(loc: &RepoLoc) -> Result<Vec<GitChange>> {
    let status = git_read(loc, &["status", "--porcelain=v1", "-z"])?;
    Ok(parse_status_z(status.as_bytes()))
}

/// [`git_status`]'s files, and what it said of the untracked ones, for a list
/// that is read again when a watch says so (see [`Untracked`]).
pub fn git_status_to_watch(loc: &RepoLoc) -> Result<(Vec<GitChange>, Untracked)> {
    let args = ["status", "--porcelain=v1", "-z", "--ignored=matching"];
    let status = git_read(loc, &args)?;
    let (ignored, files): (Vec<_>, Vec<_>) = parse_status_z(status.as_bytes())
        .into_iter()
        .partition(|entry| entry.status == "!!");
    let dirs = files
        .iter()
        .filter(|entry| entry.status == "??" && entry.path.ends_with('/'));
    let untracked = Untracked {
        ignored: ignored
            .iter()
            .map(|entry| entry.path.clone().into())
            .collect(),
        dirs: dirs.map(|entry| entry.path.clone().into()).collect(),
    };
    Ok((files, untracked))
}

/// [`git_status`]'s files, or none when git failed: for a list that can't say so.
pub fn git_status_files(loc: &RepoLoc) -> Vec<GitChange> {
    git_status(loc).unwrap_or_default()
}

/// Where a folder sits in its repository, as `git rev-parse` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoPlace {
    /// The repository's root, as git writes it (on the host, for a remote
    /// folder).
    pub top: String,
    /// The folder's path from the root: empty at the root, else ending in `/`.
    pub prefix: String,
}

impl RepoPlace {
    /// A path from the root, as [`git_status_files`] lists it, from the
    /// folder instead, or `None` when it lies outside the folder.
    pub fn in_folder<'a>(&self, path: &'a str) -> Option<&'a str> {
        path.strip_prefix(self.prefix.as_str())
    }

    /// The repository's root, for local `folder`: spelled as `folder` is when
    /// it's the root itself.
    pub fn root(&self, folder: &Path) -> PathBuf {
        if self.prefix.is_empty() {
            folder.to_path_buf()
        } else {
            PathBuf::from(&self.top)
        }
    }

    /// Whether the local folder, or one between it and the root, has a `.git` that git
    /// passes over: a repository that is still being made, or a broken one.
    pub fn has_unread_git(&self) -> bool {
        let below = Path::new(&self.prefix).ancestors();
        let mut below = below.filter(|folder| !folder.as_os_str().is_empty());
        below.any(|folder| Path::new(&self.top).join(folder).join(".git").exists())
    }
}

/// No option of git's, so `rev-parse` prints it as it is, in front of its answers. A host's shell
/// can print something of its own before that, as from its startup files.
const PLACE_MARK: &str = "--muxel-place";
const PLACE_ARGS: [&str; 4] = ["rev-parse", PLACE_MARK, "--show-toplevel", "--show-prefix"];

/// Where `loc`'s folder sits in its repository, or `None` outside one.
pub fn git_place(loc: &RepoLoc) -> Option<RepoPlace> {
    let out = git_output(loc, &PLACE_ARGS)
        .ok()
        .filter(|o| o.status.success())?;
    place_in(&String::from_utf8_lossy(&out.stdout))
}

/// The place in what [`PLACE_ARGS`] printed.
fn place_in(said: &str) -> Option<RepoPlace> {
    let mut lines = said
        .lines()
        .skip_while(|line| !line.ends_with(PLACE_MARK))
        .skip(1);
    let top = lines.next().filter(|top| !top.is_empty())?.to_string();
    // At the root this line is there too, and empty.
    let prefix = lines.next()?.to_string();
    Some(RepoPlace { top, prefix })
}

/// Fail unless `loc`'s folder is still where it was when its files were listed.
pub fn check_place(loc: &RepoLoc, listed_in: Option<&RepoPlace>) -> Result<()> {
    same_place(git_place(loc).as_ref(), listed_in)
}

fn same_place(now: Option<&RepoPlace>, listed_in: Option<&RepoPlace>) -> Result<()> {
    if listed_in.is_none() || now != listed_in {
        bail!(t("Nothing was discarded: this folder may be in another git repository than when the list was read.").to_string());
    }
    Ok(())
}

/// A path from the repository's root, as [`git_status_files`] lists it, as a
/// literal pathspec git reads from the root in any folder of the repository.
fn from_root(path: &str) -> String {
    format!(":(top,literal){path}")
}

/// Parse the NUL-separated records of `git status --porcelain -z`: each record is
/// `XY <path>`, and for a rename/copy (X or Y is 'R'/'C') the *next* NUL field is
/// the original path (the `-z` form lists the new path first, then the old).
fn parse_status_z(bytes: &[u8]) -> Vec<GitChange> {
    let text = String::from_utf8_lossy(bytes);
    let mut fields = text.split('\0').filter(|s| !s.is_empty());
    let mut out = Vec::new();
    while let Some(rec) = fields.next() {
        // Check the ASCII prefix and nonempty path before slicing the UTF-8 record.
        let [x, y, b' ', _, ..] = rec.as_bytes() else {
            continue;
        };
        if !x.is_ascii() || !y.is_ascii() {
            continue;
        }
        let status = rec[..2].to_string();
        let path = rec[3..].to_string();
        let orig = if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            fields.next().map(str::to_string)
        } else {
            None
        };
        out.push(GitChange { status, path, orig });
    }
    out
}

/// Unified diff for a single file at `loc`, vs HEAD (staged + unstaged combined).
/// `path` is the repo-relative path from [`git_status_files`]. For a brand-new
/// staged file (empty `diff HEAD`) it falls back to the staged (`--cached`) diff.
/// Returns display-ready diff text, truncated at [`MAX_DIFF_BYTES`], or a short
/// message when there's nothing to show or git failed. Works for local and
/// remote `loc`.
pub fn git_diff_for(loc: &RepoLoc, path: &str) -> String {
    let spec = from_root(path);
    let diff = |against: &str| {
        git_output(
            loc,
            &[
                "-c",
                "diff.relative=false",
                "diff",
                against,
                "--no-color",
                "--",
                &spec,
            ],
        )
    };
    let answer = diff("HEAD").and_then(|head| {
        // HEAD has nothing for a new, staged file, and there is no HEAD before
        // the first commit: the staged diff has it. Git refuses a missing HEAD
        // with 128, but also a file it can't read, where an empty staged diff
        // would pass for no changes. ssh's own failure is another code, so a
        // dead host isn't asked twice.
        let ask_staged = match head.status.code() {
            Some(0) => head.stdout.trim_ascii().is_empty(),
            Some(128) => {
                let first = git_output(loc, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
                first.status.code() == Some(1)
            }
            _ => false,
        };
        if ask_staged {
            diff("--cached")
        } else {
            Ok(head)
        }
    });
    match answer {
        Ok(out) if out.status.success() => {
            file_diff_display(String::from_utf8_lossy(&out.stdout).into_owned(), path)
        }
        Ok(out) => diff_failed(path, String::from_utf8_lossy(&out.stderr).trim()),
        Err(e) => diff_failed(path, &e.to_string()),
    }
}

/// What a file's diff window shows when git, or ssh on the way to it, failed.
fn diff_failed(path: &str, error: &str) -> String {
    tf(
        "# {path}\n\nGit couldn't read this diff.\n\n{error}\n",
        &[("path", path), ("error", error)],
    )
}

/// A file's diff as its window shows it: cut at [`MAX_DIFF_BYTES`], or a
/// short message when there's nothing to show.
fn file_diff_display(mut out: String, path: &str) -> String {
    cut_diff(&mut out);
    if out.trim().is_empty() {
        tf("# {path}\n\nNo diff available.\n", &[("path", path)])
    } else {
        out
    }
}

/// Cut `diff` at [`MAX_DIFF_BYTES`], between two characters, and say so.
fn cut_diff(diff: &mut String) {
    if diff.len() > MAX_DIFF_BYTES {
        let end = diff.floor_char_boundary(MAX_DIFF_BYTES);
        diff.truncate(end);
        diff.push_str(&t("\n… diff truncated …\n"));
    }
}

/// The commits HEAD made since it left `base`, as git's `base...HEAD` range
/// names them: a diff over it runs from where the two meet. `None` for a base
/// [`base_rev`] has none for.
fn since_base(base: &str) -> Option<String> {
    Some(format!("{}...HEAD", base_rev(base)?))
}

/// A diff's `base` as git takes it for the branch: a plain name in full, since a
/// tag may share it. `None` for a base starting with `-`, which git would read as
/// an option; no branch does.
fn base_rev(base: &str) -> Option<String> {
    if base.is_empty() || base.starts_with('-') {
        return None;
    }
    let full = base_branch_ref(base).filter(|_| !base.starts_with("heads/"));
    Some(full.unwrap_or_else(|| base.to_string()))
}

/// The files a worktree's commits changed since it left `base` (a
/// [`muxel_core::Worktree::base`]), renames found, with paths from the
/// repository's root as [`git_status_files`] lists them and each status a
/// letter padded to that list's two columns (`"M "`, `"R "`). Its uncommitted
/// edits are [`git_status`]'s. Empty when nothing was committed since; an error
/// when git can't find `base` or where HEAD left it.
pub fn git_committed_files(loc: &RepoLoc, base: &str) -> Result<Vec<GitChange>> {
    let range = since_base(base).with_context(|| format!("{base} isn't a branch"))?;
    let args = [
        "-c",
        "diff.relative=false",
        "diff",
        "--name-status",
        "-z",
        "-M",
        &range,
        "--",
    ];
    let out = git_output(loc, &args)?;
    if !out.status.success() {
        bail!("git diff: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(parse_name_status_z(&out.stdout))
}

/// Parse `git diff --name-status -z`: a status field (`M`, `A`, `D`, `T`, or
/// `R`/`C` with a score such as `R100`), then its path, which for a rename or
/// copy is the source and is followed by the new path.
fn parse_name_status_z(bytes: &[u8]) -> Vec<GitChange> {
    let text = String::from_utf8_lossy(bytes);
    let mut fields = text.split('\0');
    let mut out = Vec::new();
    while let Some(status) = fields.next() {
        let Some(letter) = status.chars().next().filter(char::is_ascii_uppercase) else {
            continue;
        };
        let Some(first) = fields.next().filter(|path| !path.is_empty()) else {
            break;
        };
        let (path, orig) = if matches!(letter, 'R' | 'C') {
            let Some(new) = fields.next().filter(|path| !path.is_empty()) else {
                break;
            };
            (new, Some(first.to_string()))
        } else {
            (first, None)
        };
        out.push(GitChange {
            status: format!("{letter} "),
            path: path.to_string(),
            orig,
        });
    }
    out
}

/// Unified diff of one file as a worktree's commits changed it since it left
/// `base`, from where the two meet to HEAD; its uncommitted edits are
/// [`git_diff_for`]'s. `path`, and a rename's `orig`, are as
/// [`git_committed_files`] lists them: naming both lets git show the rename.
pub fn git_committed_diff_for(loc: &RepoLoc, base: &str, path: &str, orig: Option<&str>) -> String {
    let Some(range) = since_base(base) else {
        return tf("# {path}\n\nNo diff available.\n", &[("path", path)]);
    };
    let specs: Vec<String> = orig.into_iter().chain([path]).map(from_root).collect();
    let mut args = vec![
        "-c",
        "diff.relative=false",
        "diff",
        "-M",
        "--no-color",
        &range,
        "--",
    ];
    args.extend(specs.iter().map(String::as_str));
    let out = git_output(loc, &args)
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    match out {
        Some(out) => file_diff_display(out, path),
        None => tf(
            "# {path}\n\nCan't compare with {base}.\n",
            &[("path", path), ("base", base)],
        ),
    }
}

/// Stage a single file at `loc` (`git add -- <path>`), `path` as
/// [`git_status_files`] lists it.
pub fn git_stage_path(loc: &RepoLoc, path: &str) -> Result<String> {
    git_run_loc(loc, &["add", "--", &from_root(path)])
}

/// Unstage a single file at `loc` (`git restore --staged -- <path>`), `path`
/// as [`git_status_files`] lists it. Fails for one in conflict: git would forget
/// the conflict and leave its markers in the file, where the next commit takes them.
pub fn git_unstage_path(loc: &RepoLoc, path: &str) -> Result<String> {
    let spec = from_root(path);
    if lists_a_conflict(&git_read(loc, &["ls-files", "-u", "--", &spec])?) {
        bail!(tf(
            "{path} is still in conflict, so nothing was changed. Resolve the conflict and stage the file, or discard your changes.",
            &[("path", path)],
        ));
    }
    git_run_loc(loc, &["restore", "--staged", "--", &spec])
}

/// Whether `listed`, what `git ls-files -u` printed, has a file in it. A host's shell can
/// print something of its own first, as from its startup files.
fn lists_a_conflict(listed: &str) -> bool {
    listed.lines().any(|line| {
        let entry = line.split_once('\t').map(|(entry, _)| entry);
        let stage = entry.and_then(|entry| entry.rsplit_once(' '));
        stage.is_some_and(|(_, stage)| matches!(stage, "1" | "2" | "3"))
    })
}

/// Discard all changes to a single file at `loc`, `path` as
/// [`git_status_files`] lists it: revert a tracked file's index and worktree to
/// HEAD, or delete it if untracked. DESTRUCTIVE — the caller must confirm first.
pub fn git_discard_path(loc: &RepoLoc, path: &str) -> Result<String> {
    let spec = from_root(path);
    git_run_loc(
        loc,
        &[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            &spec,
        ],
    )
    .or_else(|_| git_run_loc(loc, &["clean", "-fd", "--", &spec]))
}

/// Fail if `loc` is in the middle of a merge: `git merge --abort` would undo it,
/// with what somebody resolved by hand, and `git checkout` ends it unsaid, even
/// on the branch that is already checked out.
fn refuse_mid_merge(loc: &RepoLoc) -> Result<()> {
    if verified_ref(loc, &["MERGE_HEAD"])?.is_some() {
        bail!("the project is in the middle of a merge: commit it or abort it first");
    }
    Ok(())
}

/// What `git rev-parse --verify <args>` prints for a ref, or `None` where there is
/// no such ref, which is exit 1. Anything else is an error, with what was printed:
/// ssh failing to connect must not read as a missing branch, and its message is
/// how a changed host key is recognized.
fn verified_ref(loc: &RepoLoc, args: &[&str]) -> Result<Option<String>> {
    let args = [&["rev-parse", "--verify", "--quiet"], args].concat();
    let out = git_output(loc, &args)?;
    match out.status.code() {
        Some(0) => {
            // A name can end in a no-break space, so only the line's end comes off.
            let name = String::from_utf8_lossy(&out.stdout);
            Ok(Some(name.trim_end_matches(['\r', '\n']).to_string()))
        }
        Some(1) => Ok(None),
        _ => bail!(
            "git rev-parse: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

/// Merge local branch `branch` into whatever is checked out at `loc` (the base).
/// Undoes a failed merge, so the repo isn't left mid-merge (see [`undo_merge`]).
pub fn merge_branch(loc: &RepoLoc, branch: &str) -> Result<String> {
    refuse_mid_merge(loc)?;
    // Git's own spelling: `heads/<branch>` where a tag shares the name, since
    // git would merge the tag.
    let full = branch_ref(branch);
    let name = verified_ref(loc, &["--abbrev-ref", &full])?
        .with_context(|| format!("there is no branch called {branch}"))?;
    let out =
        git_write_output(loc, &["merge", "--no-edit", &name]).context("running `git merge`")?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let note = undo_merge(loc, &name).unwrap_or_else(|why| {
            Some(tf(
                "Git couldn't undo the merge, so the project may still be in the middle of it: {error}",
                &[("error", &format!("{why:#}"))],
            ))
        });
        let note = note.map(|note| format!("\n{note}")).unwrap_or_default();
        bail!("git merge: {said}{note}");
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Undo a merge of `branch` at `loc` that didn't go through, and return what else there
/// is to say. A hook can take minutes before it refuses one, and `git merge --abort`
/// drops what somebody has staged by then, up to that very moment. So git takes back
/// only the tree muxel has looked at, and where it can't, the merge stays open.
fn undo_merge(loc: &RepoLoc, branch: &str) -> Result<Option<String>> {
    // Git began none, or this is somebody else's.
    let Some(merged) = verified_ref(loc, &["MERGE_HEAD"])? else {
        return Ok(None);
    };
    let ours = git_output(loc, &["merge-base", "--is-ancestor", &merged, branch])?;
    if !ours.status.success() {
        return Ok(None);
    }
    let files = |args: &[&str]| -> Result<Vec<String>> {
        let list = [
            "-c",
            "diff.relative=false",
            "diff",
            "--name-only",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
        ];
        let out = git_read(loc, &[&list[..], args].concat())?;
        Ok(out.split_terminator('\0').map(str::to_string).collect())
    };
    let abort = || git_run_loc(loc, &["merge", "--abort"]);
    let auto_merge = verified_ref(loc, &["AUTO_MERGE"])?;
    // `rerere.autoUpdate` stages a conflict that was resolved before. The index still
    // tells that there was one. Where git keeps no tree, the copy below covers it.
    let resolved_again = || -> Result<bool> {
        let undo = git_read(loc, &["ls-files", "--resolve-undo", "--", ":/"])?;
        Ok(auto_merge.is_some() && !undo.is_empty())
    };
    // On a conflict no hook has run, so nobody had the time.
    if !files(&["--diff-filter=U"])?.is_empty() || resolved_again()? {
        abort()?;
        return Ok(None);
    }
    let mut note = None;
    let looked = match auto_merge {
        // The tree git staged for the merge. It keeps that since 2.33.
        Some(tree) => tree,
        // All that is staged, and nobody can say what of it the merge brought.
        None => {
            let tree = git_run_loc(loc, &["write-tree"])?;
            if !files(&["--cached", "HEAD"])?.is_empty() {
                let name = format!("muxel: before undoing the merge of {branch}");
                let copy = git_run_loc(loc, &["stash", "create", &name])?;
                git_run_loc(loc, &["stash", "store", "-m", &name, &copy])?;
                note = Some(tf(
                    "This version of git can't tell what else was staged in the project meanwhile, so a copy of all of it is in the stash: {name}",
                    &[("name", &name)],
                ));
            }
            tree
        }
    };
    let staged = files(&["--cached", &looked])?;
    if verified_ref(loc, &["MERGE_AUTOSTASH"])?.is_some() {
        // What `merge.autoStash` put aside only comes back when the merge ends in git.
        if staged.is_empty() {
            abort()?;
            return Ok(note);
        }
    } else {
        // A hook can have written a file again with the same text, which is no change.
        let _ = git_write_output(loc, &["update-index", "-q", "--refresh"]);
        match git_run_loc(loc, &["read-tree", "-m", "-u", &looked, "HEAD"]) {
            Ok(_) => {
                git_run_loc(loc, &["merge", "--quit"])?;
                return Ok(note);
            }
            Err(why) if staged.is_empty() => return Err(why),
            Err(_) => {}
        }
    }
    Ok(Some(tf(
        "The merge is still open in the project, since undoing it could lose what was staged meanwhile: {files}. Commit it, or unstage those and run git merge --abort.",
        &[("files", &staged.join(", "))],
    )))
}

/// What a worktree holds that the branch it was merged into doesn't.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeftBehind {
    /// Whether its own branch is checked out. With another, or none, as in a
    /// paused rebase, the commits there aren't counted.
    pub on_branch: bool,
    /// Files changed or never added, as `git status` lists them.
    pub files: usize,
    pub commits: usize,
    /// Whether a submodule is set up in it. One can hold commits of its own that
    /// nothing here counts, and git won't remove the worktree unless forced.
    pub submodules: bool,
}

/// What [`merge_into`] did.
pub struct MergedInto {
    /// Git's summary.
    pub summary: String,
    /// Whether the target has anything it didn't have before.
    pub moved: bool,
    /// What removing the worktree would still lose, for a local one.
    pub left: Option<Result<LeftBehind>>,
}

/// Check out `target` at `loc` and merge `branch` into it. `worktree` is the
/// folder `branch` is checked out in, when that is on this machine.
pub fn merge_into(
    loc: &RepoLoc,
    branch: &str,
    target: &str,
    worktree: Option<&Path>,
) -> Result<MergedInto> {
    checkout_branch(loc, target)?;
    let tip = || git_line_loc(loc, &["rev-parse", &branch_ref(target)]);
    let before = tip();
    let summary = merge_branch(loc, branch)?;
    Ok(MergedInto {
        summary,
        moved: tip() != before,
        left: worktree.map(|path| left_behind(loc, path, branch, target)),
    })
}

/// What the worktree at `path`, made for `branch` of `repo`, holds that `target`
/// doesn't. An error means git couldn't tell, never that there is nothing.
pub fn left_behind(repo: &RepoLoc, path: &Path, branch: &str, target: &str) -> Result<LeftBehind> {
    if let RepoLoc::Local(root) = repo
        && !worktree_folder_exists(path)?
    {
        // No files are left. Commits made on no branch can be.
        let listed = listed_worktree(root, path)?;
        return Ok(LeftBehind {
            on_branch: listed.is_none_or(|w| w.branch == Some(branch_ref(branch))),
            files: 0,
            commits: commits_not_in(repo, branch, target)?,
            submodules: false,
        });
    }
    let loc = RepoLoc::Local(path.to_path_buf());
    Ok(LeftBehind {
        on_branch: checked_out_branch(&loc).as_deref() == Some(branch),
        files: uncommitted_files(&loc)?,
        commits: commits_not_in(&loc, branch, target)?,
        submodules: has_submodules(path)?,
    })
}

/// Whether a submodule has been set up in the worktree at `path`, which is what
/// git looks at before it refuses to remove one: its repository is in the
/// worktree's own git directory.
fn has_submodules(path: &Path) -> Result<bool> {
    let loc = RepoLoc::Local(path.to_path_buf());
    let git_dir = git_read(&loc, &["rev-parse", "--git-dir"])?;
    let git_dir = path.join(git_dir.trim_end_matches(['\r', '\n']));
    Ok(git_dir.join("modules").is_dir())
}

/// How many commits local branch `branch` has that `target` doesn't.
fn commits_not_in(loc: &RepoLoc, branch: &str, target: &str) -> Result<usize> {
    let (branch, target) = (branch_ref(branch), branch_ref(target));
    let count = git_read(loc, &["rev-list", "--count", &branch, "--not", &target])?;
    Ok(count.trim().parse()?)
}

/// `git <args>` at `loc`, which changes nothing: its stdout, or its error.
fn git_read(loc: &RepoLoc, args: &[&str]) -> Result<String> {
    let out = git_output(loc, args)?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Delete `branch` unless it has commits `target` doesn't, and say whether it is
/// gone.
pub fn delete_landed_branch(repo: &Path, branch: &str, target: &str) -> bool {
    let loc = RepoLoc::Local(repo.to_path_buf());
    commits_not_in(&loc, branch, target).is_ok_and(|n| n == 0) && delete_branch(repo, branch)
}

/// The full name of local branch `branch`, which git takes for nothing else.
fn branch_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// Remove the worktree at `worktree_path` (force) at `loc`. `RepoLoc` (local +
/// remote) variant of [`remove_worktree`].
pub fn remove_worktree_loc(loc: &RepoLoc, worktree_path: &str) -> Result<String> {
    let out = git_write_output(loc, &["worktree", "remove", "--force", worktree_path])
        .context("running `git worktree remove`")?;
    if !out.status.success() {
        bail!(
            "git worktree remove: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Whether git at `loc` lists a worktree at `path`.
fn lists_worktree(loc: &RepoLoc, path: &Path) -> Result<bool> {
    if let RepoLoc::Local(repo) = loc {
        return Ok(listed_worktree(repo, path)?.is_some());
    }
    let list = git_read(loc, &["worktree", "list", "--porcelain"])?;
    Ok(host_may_list(&list, &path.to_string_lossy()))
}

/// Whether `list`, from `git worktree list` on a host, can have the worktree at `path`.
/// The host can spell its folder another way, as behind a link, so the folder's own name
/// decides. For one that it doesn't have after all, git refuses the removal.
fn host_may_list(list: &str, path: &str) -> bool {
    let name = |path: &str| {
        path.rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_lowercase()
    };
    let mut listed = list
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "));
    listed.any(|listed| name(listed) == name(path))
}

/// Whether a folder is at `path`, at `loc`.
fn folder_at(loc: &RepoLoc, path: &Path) -> Result<bool> {
    let RepoLoc::Remote(c) = loc else {
        return Ok(path.try_exists()?);
    };
    let ask = remote_ops::test_dir(c.host.os, &path.to_string_lossy());
    let out = remote_ssh_command(c, ask).profiled_output()?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("{}", ssh_error_message(&out)),
    }
}

/// Remove the worktree at `path` and its `branch`, whatever they hold. Returns what is
/// left of the worktree and whether the branch is gone, if git can say. That goes by what
/// git lists, before and after, and never by its words, which can be in any language. The
/// branch stays with a worktree that git keeps, and with a folder that it doesn't list.
/// When the worktree has gone already, it stays unless its commits are [`held_elsewhere`].
pub fn delete_worktree(
    loc: &RepoLoc,
    path: &Path,
    branch: &str,
) -> (Result<(), WorktreeLeft>, Result<bool>) {
    let left = |registered, error| {
        Err(WorktreeLeft {
            registered,
            forced: true,
            error,
        })
    };
    let branch_gone = || -> Result<bool> {
        let there = verified_ref(loc, &[&branch_ref(branch)])?;
        Ok(there.is_none())
    };
    // Whether git lists it, and whether there's a folder.
    let look = || -> Result<(bool, bool)> {
        let listed = lists_worktree(loc, path)?;
        Ok((listed, listed || folder_at(loc, path)?))
    };
    let removed = match look() {
        Err(why) => left(None, format!("{why:#}")),
        // Nobody can say whose folder that is.
        Ok((false, true)) => {
            let unknown = left(Some(true), "git lists no worktree there".to_string());
            return (unknown, branch_gone());
        }
        // It has gone already. That can be wrong, as behind a link to a drive that is away,
        // so here the branch goes only if nothing is lost with it.
        Ok((false, false)) => {
            let deleted = match held_elsewhere(loc, branch) {
                Ok(true) => delete_branch_loc(loc, branch).map(|_| true),
                stays => stays,
            };
            return (Ok(()), deleted.or_else(|_| branch_gone()));
        }
        Ok((true, _)) => match loc {
            RepoLoc::Local(repo) => remove_worktree(repo, path),
            RepoLoc::Remote(_) => remove_worktree_loc(loc, &path.to_string_lossy())
                .map(drop)
                .or_else(|why| match look() {
                    // Only the answer was lost.
                    Ok((false, false)) => Ok(()),
                    now => left(now.ok().map(|(listed, _)| listed), format!("{why:#}")),
                }),
        },
    };
    if removal_refused(&removed) {
        return (removed, Ok(false));
    }
    let deleted = delete_branch_loc(loc, branch).map(|_| true);
    (removed, deleted.or_else(|_| branch_gone()))
}

/// Whether another branch, a remote-tracking branch or a tag has all the commits of local
/// branch `branch`. `git branch -d` also takes what is checked out for an answer, and with
/// no branch there, the next switch leaves those commits on none.
fn held_elsewhere(loc: &RepoLoc, branch: &str) -> Result<bool> {
    let full = branch_ref(branch);
    Ok(names_another_ref(&git_read(loc, &refs_with(&full))?, &full))
}

/// Whether `listed`, git's answer to [`refs_with`], has a ref other than `full`. A host's
/// shell can print something of its own before it, and that is none.
fn names_another_ref(listed: &str, full: &str) -> bool {
    const KINDS: [&str; 3] = ["refs/heads/", "refs/remotes/", "refs/tags/"];
    // Where the file system ignores case, git can list the branch as `Topic/new` when
    // `Topic/old` was there first.
    let itself = full.to_lowercase();
    listed
        .lines()
        // A symbolic one holds nothing.
        .filter_map(|line| line.strip_suffix(':'))
        .filter(|name| KINDS.iter().any(|kind| name.starts_with(kind)))
        .any(|name| name.to_lowercase() != itself)
}

/// Lists the branches, remote-tracking branches and tags that have the commit `tip`, each
/// with a colon and what it points at if it is symbolic.
fn refs_with(tip: &str) -> [&str; 7] {
    [
        "for-each-ref",
        "--format=%(refname):%(symref)",
        "--contains",
        tip,
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ]
}

/// Delete `branch` (force, `git branch -D`) at `loc`. `RepoLoc` (local + remote)
/// variant of [`delete_branch`].
pub fn delete_branch_loc(loc: &RepoLoc, branch: &str) -> Result<String> {
    if let Some(folder) = checked_out_in(loc, branch)? {
        bail!("{branch} is checked out in {folder}");
    }
    git_run_loc(loc, &["branch", "-D", branch])
}

/// The folder that has `branch` checked out, of the project at `loc` or of a worktree. Git
/// looks before it deletes a branch too, but by the exact name. Where the file system
/// ignores case, `topic/new` can be checked out as `Topic/new`, and git would delete it.
pub fn checked_out_in(loc: &RepoLoc, branch: &str) -> Result<Option<String>> {
    let full = branch_ref(branch).to_lowercase();
    let listed = git_read(loc, &["worktree", "list", "--porcelain"])?;
    let mut folder = "";
    for line in listed.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            folder = path;
        } else if let Some(name) = line.strip_prefix("branch ")
            && name.to_lowercase() == full
        {
            return Ok(Some(folder.to_string()));
        }
    }
    Ok(None)
}

/// Stage exactly `paths` (their additions, modifications, and deletions, via
/// `git add -A -- <paths>`) and commit only those paths at `loc` (`git commit
/// --only`). Files outside `paths` are left untouched — even if already staged.
/// `paths` are as [`git_status_files`] lists them. Errors on an empty selection,
/// on conflict markers in them (see [`refuse_conflict_markers`]) or git failure.
pub fn git_commit_paths(loc: &RepoLoc, msg: &str, paths: &[String]) -> Result<String> {
    if paths.is_empty() {
        bail!("Select at least one file to commit");
    }
    refuse_conflict_markers(loc, Some(paths))?;
    let specs: Vec<String> = paths.iter().map(|path| from_root(path)).collect();
    let refs: Vec<&str> = specs.iter().map(String::as_str).collect();

    // Stage the selected paths first so untracked ones become known to git; then
    // commit only those paths, taking their working-tree state.
    let mut add = vec!["add", "-A", "--"];
    add.extend_from_slice(&refs);
    git_run_loc(loc, &add)?;

    let mut commit = vec!["commit", "--only", "-m", msg, "--"];
    commit.extend_from_slice(&refs);
    git_run_loc(loc, &commit)
}

/// Push the worktree's `branch` to `origin` (setting upstream). Errors on failure.
pub fn push_branch(worktree_path: &Path, branch: &str) -> Result<()> {
    let out = command("git")
        .arg("-C")
        .arg(worktree_path)
        .args(["push", "-u", "origin", branch])
        .profiled_output()
        .context("running `git push`")?;
    if !out.status.success() {
        bail!("git push: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Push the branch, then open the PR-create page in a browser via `gh`.
pub fn create_pr(worktree_path: &Path, branch: &str) -> Result<()> {
    push_branch(worktree_path, branch)?;
    gh(worktree_path, &["pr", "create", "--web"]).map(drop)
}

/// Open the worktree branch's existing PR in a browser via `gh`.
pub fn open_pr(worktree_path: &Path) -> Result<()> {
    gh(worktree_path, &["pr", "view", "--web"]).map(drop)
}

/// Where the worktree branch's existing PR is.
pub fn pr_url(worktree_path: &Path) -> Result<String> {
    gh(
        worktree_path,
        &["pr", "view", "--json", "url", "--jq", ".url"],
    )
}

/// The address of `origin`, which [`push_branch`] pushes to.
pub fn origin_url(repo: &Path) -> Result<String> {
    let url = git_read(
        &RepoLoc::Local(repo.to_path_buf()),
        &["remote", "get-url", "origin"],
    )?;
    Ok(url.trim().to_string())
}

/// Run `gh` in `dir` and return what it printed; bail with stderr on failure (e.g. not
/// installed/authed).
fn gh(dir: &Path, args: &[&str]) -> Result<String> {
    let out = command("gh")
        .current_dir(dir)
        .args(args)
        .output()
        .context("running `gh` (is the GitHub CLI installed + authenticated?)")?;
    if !out.status.success() {
        bail!(
            "gh {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Discard ALL changes in a worktree — uncommitted edits and its commits — by
/// hard-resetting to `base_ref` and removing untracked files. The worktree dir
/// stays (clean, at the base). Errors on git failure.
pub fn discard_worktree_changes(worktree_path: &Path, base_ref: &str) -> Result<()> {
    let run = |args: &[&str]| {
        command("git")
            .arg("-C")
            .arg(worktree_path)
            .args(args)
            .profiled_output()
            .context("running git")
    };
    let reset = run(&["reset", "--hard", base_ref])?;
    if !reset.status.success() {
        bail!(
            "git reset --hard: {}",
            String::from_utf8_lossy(&reset.stderr).trim()
        );
    }
    // Drop untracked files/dirs the agent created (best-effort).
    let _ = run(&["clean", "-fd"]);
    Ok(())
}

/// What a worktree removal left on disk, as git and the disk tell it afterwards.
#[derive(Debug)]
pub struct WorktreeLeft {
    /// Whether git still lists the worktree. `Some(true)`: git refused the
    /// removal (a locked worktree, a repository error, or, for [`delete_worktree`],
    /// a folder it doesn't list), so nothing was removed. `Some(false)`: git dropped
    /// the worktree and only its folder is left. `None`: git can't be asked,
    /// or the folder can't be checked, so neither is known.
    pub registered: Option<bool>,
    /// Whether git was to remove it whatever it holds.
    pub forced: bool,
    /// Git's error, or why the folder is still there.
    pub error: String,
}

/// Whether a removal left a worktree, as far as git can say: it refused, or can't be
/// asked. When only the folder is left, there is none.
pub fn removal_refused(left: &Result<(), WorktreeLeft>) -> bool {
    left.as_ref()
        .is_err_and(|left| left.registered != Some(false))
}

/// Remove a worktree (force). Fails when the folder is still on disk afterwards, or
/// can't be checked, with what git says of it. Without a `git worktree prune`: git
/// drops the entry of one whose folder was deleted by hand too, and a prune takes
/// those of all worktrees whose drive is away.
/// Git drops the worktree's registration even when it can't delete the folder
/// (on Windows, while a program has it as its current folder or holds a file in
/// it open), and then nothing can retry the removal through git. It keeps the
/// registration, and the folder whole, when it refuses the removal outright.
pub fn remove_worktree(repo: &Path, worktree_path: &Path) -> Result<(), WorktreeLeft> {
    remove_worktree_with(repo, worktree_path, &["worktree", "remove", "--force"])
}

/// [`remove_worktree`], unless a file in it was changed or never added: git then
/// refuses and keeps it whole. With `status.showUntrackedFiles=no` git wouldn't
/// look for new files, and would delete them.
pub fn remove_clean_worktree(repo: &Path, worktree_path: &Path) -> Result<(), WorktreeLeft> {
    let look = "status.showUntrackedFiles=normal";
    remove_worktree_with(repo, worktree_path, &["-c", look, "worktree", "remove"])
}

fn remove_worktree_with(
    repo: &Path,
    worktree_path: &Path,
    remove: &[&str],
) -> Result<(), WorktreeLeft> {
    let removed = command("git")
        .arg("-C")
        .arg(repo)
        .args(remove)
        .arg(worktree_path)
        .profiled_output();
    let done = removed.as_ref().is_ok_and(|out| out.status.success());
    // A folder that can't be read is not known to be gone.
    let exists = worktree_path.try_exists();
    let registered = match exists {
        Ok(false) if done => return Ok(()),
        Ok(_) => worktree_registered(repo, worktree_path),
        Err(_) => None,
    };
    // Git also refuses one whose folder is away, as when it's locked, and still lists it.
    if matches!(exists, Ok(false)) && registered == Some(false) {
        return Ok(());
    }
    let error = match (removed, &exists) {
        // Git wraps its advice onto a second line.
        (Ok(out), _) if !out.status.success() => String::from_utf8_lossy(&out.stderr)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        (Ok(_), Err(e)) => {
            format!("git removed the worktree, but its folder can't be checked: {e}")
        }
        (Ok(_), Ok(_)) => "git removed the worktree but its folder is still there".to_string(),
        (Err(e), _) => format!("running git worktree remove: {e}"),
    };
    Err(WorktreeLeft {
        registered,
        forced: remove.contains(&"--force"),
        error,
    })
}

/// Whether `git worktree list` still names `worktree_path`, or `None` when git
/// can't say.
fn worktree_registered(repo: &Path, worktree_path: &Path) -> Option<bool> {
    listed_worktree(repo, worktree_path)
        .ok()
        .map(|listed| listed.is_some())
}

/// What `git worktree list` says of a worktree, whether its folder is there or not.
#[derive(Debug, Default)]
struct ListedWorktree {
    /// The commit checked out. `None` on a branch without any.
    head: Option<String>,
    /// The full name of the branch checked out, if one is.
    branch: Option<String>,
}

/// The entry of the worktree at `worktree_path`, or `None` when there isn't one.
fn listed_worktree(repo: &Path, worktree_path: &Path) -> Result<Option<ListedWorktree>> {
    let list = git_read(
        &RepoLoc::Local(repo.to_path_buf()),
        &["worktree", "list", "--porcelain"],
    )?;
    let resolve = |path: &Path| {
        std::fs::canonicalize(path).ok().or_else(|| {
            // One that is gone, by the folder it was in.
            let parent = std::fs::canonicalize(path.parent()?).ok()?;
            Some(parent.join(path.file_name()?))
        })
    };
    let wanted = resolve(worktree_path);
    let mut lines = list.lines();
    while let Some(line) = lines.next() {
        let Some(listed) = line.strip_prefix("worktree ").map(Path::new) else {
            continue;
        };
        if !same_folder(
            (listed, resolve(listed).as_deref()),
            (worktree_path, wanted.as_deref()),
        ) {
            continue;
        }
        let mut found = ListedWorktree::default();
        for line in lines.by_ref().take_while(|line| !line.is_empty()) {
            if let Some(head) = line.strip_prefix("HEAD ") {
                found.head = head
                    .bytes()
                    .any(|digit| digit != b'0')
                    .then(|| head.to_string());
            } else if let Some(branch) = line.strip_prefix("branch ") {
                found.branch = Some(branch.to_string());
            }
        }
        return Ok(Some(found));
    }
    Ok(None)
}

/// Whether two paths, each as written and as the disk resolves it (`None`
/// when it can't), name the same folder. Resolved paths are compared only
/// with each other: on Windows a resolved path is verbatim (`\\?\D:\…`), which
/// never equals one as written. When either can't be resolved, both are
/// compared as written, which on Windows takes `/` and `\` alike and ignores
/// case: git lists a worktree with its folders' case on disk, whatever case it
/// was added with.
fn same_folder(
    (a, a_resolved): (&Path, Option<&Path>),
    (b, b_resolved): (&Path, Option<&Path>),
) -> bool {
    match (a_resolved, b_resolved) {
        (Some(a), Some(b)) => a == b,
        _ if cfg!(windows) => {
            let folded = |path: &Path| {
                path.components()
                    .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
                    .collect::<Vec<_>>()
            };
            folded(a) == folded(b)
        }
        _ => a == b,
    }
}

/// Maximum diff text we load into the viewer (bytes), so a giant diff can't
/// bloat the editor buffer.
const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;

/// The first line of `git_diff`'s text, shown before the diff has run.
pub fn git_diff_placeholder(dir: &Path) -> String {
    tf(
        "# Changes in {dir}\n",
        &[("dir", &dir.display().to_string())],
    )
}

/// What a diff pane's watch needs to know about `dir`'s repository. Resolved by
/// [`diff_plan`] when the pane is first refreshed, and again after HEAD or the
/// index changes.
#[derive(Debug, Clone)]
pub struct DiffPlan {
    /// `git rev-parse --show-toplevel`, as git prints it.
    pub toplevel: String,
    /// Files tracked under `dir`, relative to it.
    pub tracked: Vec<PathBuf>,
    /// HEAD and the index.
    pub state: Vec<PathBuf>,
    /// HEAD's target: the current branch's loose ref, `packed-refs`, and
    /// reftable's `tables.list` (a linked worktree's own too). For a diff
    /// against a base branch, that branch's loose ref as well.
    pub refs: Vec<PathBuf>,
    /// Whether those files settle what `git diff HEAD` reads, by the same
    /// rules as [`GitRefStamp`]: no variable from [`GIT_DISCOVERY_ENV`] set,
    /// and a HEAD [`settled_head`] accepts. Nor is a repository with a
    /// submodule settled: an edit inside one changes the diff (`-dirty`)
    /// without touching a tracked file. An unsettled repository isn't
    /// watched; its pane polls while visible.
    pub settled: bool,
    /// HEAD and the index as they stood before the tracked files were
    /// listed. When they differ at a later refresh, the event that should
    /// have re-planned was lost, and the plan is resolved again.
    pub inputs: PlanInputs,
}

/// The size and modification time of each file a plan was read from (or
/// `None` where it was missing), compared at each refresh to catch a change
/// whose event the watcher lost, without running git.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanInputs(Vec<(PathBuf, Option<(u64, SystemTime)>)>);

impl PlanInputs {
    pub fn read(files: &[PathBuf]) -> Self {
        Self(
            files
                .iter()
                .map(|file| {
                    let stamp = std::fs::metadata(file)
                        .ok()
                        .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
                    (file.clone(), stamp)
                })
                .collect(),
        )
    }

    /// Whether every file still stands as it did when read.
    pub fn current(&self) -> bool {
        let files: Vec<PathBuf> = self.0.iter().map(|(file, _)| file.clone()).collect();
        Self::read(&files) == *self
    }
}

/// `path` with `.` and `..` resolved without touching the disk, so it compares
/// equal to the paths a watcher reports.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// A path git printed with `-z`. Elsewhere than Unix a name that isn't UTF-8
/// is skipped: the watch then misses its edits, which the backstop refresh
/// still shows.
fn git_path(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

/// Resolve [`DiffPlan`] for `dir`, diffed against `base` as [`git_diff`]
/// takes it, with two git commands, `rev-parse` and `ls-files`. `None` where
/// `dir` isn't in a work tree git will read.
pub fn diff_plan(dir: &Path, base: Option<&str>) -> Option<DiffPlan> {
    let git = |args: &[&str]| {
        git_read_command()
            .arg("-C")
            .arg(dir)
            .args(args)
            .profiled_output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| out.stdout)
    };
    let dirs = String::from_utf8(git(&[
        "rev-parse",
        "--show-toplevel",
        "--absolute-git-dir",
    ])?)
    .ok()?;
    let mut lines = dirs.lines();
    let toplevel = lines.next()?.to_string();
    let git_dir = lexical(Path::new(lines.next()?));
    // As [`git_ref_stamp`] finds it, from the `commondir` file.
    let common = lexical(&common_git_dir(&git_dir));
    let state = vec![git_dir.join("HEAD"), git_dir.join("index")];
    // Before listing: a change after this makes the plan stale, never the
    // other way round.
    let inputs = PlanInputs::read(&state);
    let (tracked, submodules) = tracked_files(&git(&["ls-files", "-z", "-s", "--", "."])?);
    let head = (!GIT_DISCOVERY_ENV
        .iter()
        .any(|key| std::env::var_os(key).is_some()))
    .then(|| settled_head(&git_dir, &common))
    .flatten();
    let mut refs = vec![
        common.join("packed-refs"),
        common.join("reftable").join("tables.list"),
    ];
    if git_dir != common {
        refs.push(git_dir.join("reftable").join("tables.list"));
    }
    // The branch HEAD names, where its loose ref would be.
    if let Some(refname) = head
        .as_deref()
        .and_then(|head| std::str::from_utf8(head).ok())
        .and_then(|head| head.trim_end().strip_prefix("ref:"))
        .map(str::trim)
        .filter(|refname| is_valid_ref_name(refname))
    {
        let per_worktree = !refname.starts_with("refs/")
            || ["refs/bisect/", "refs/worktree/", "refs/rewritten/"]
                .iter()
                .any(|prefix| refname.starts_with(prefix));
        refs.push(if per_worktree { &git_dir } else { &common }.join(refname));
    }
    // Merging the worktree into its base moves where the two meet.
    if let Some(refname) = base.and_then(base_branch_ref) {
        refs.push(common.join(refname));
    }
    Some(DiffPlan {
        toplevel,
        tracked,
        state,
        refs,
        settled: head.is_some() && !submodules,
        inputs,
    })
}

/// The ref a diff's `base` names when it's a branch, spelled plainly, as
/// [`repo_current_branch`] spells it (`heads/<name>` where a tag shares the
/// name), or in full. `None` for a commit id, or a name git wouldn't take, which
/// keeps the ref's path inside the git directory.
fn base_branch_ref(base: &str) -> Option<String> {
    let commit_id =
        matches!(base.len(), 40 | 64) && base.bytes().all(|byte| byte.is_ascii_hexdigit());
    if commit_id {
        return None;
    }
    let name = base
        .strip_prefix("refs/heads/")
        .or_else(|| base.strip_prefix("heads/"))
        .unwrap_or(base);
    let refname = format!("refs/heads/{name}");
    is_valid_ref_name(&refname).then_some(refname)
}

/// The paths in `git ls-files -z -s` output (`<mode> <object> <stage>\t<path>`),
/// once each though a conflict lists a path per stage, and whether any is a
/// submodule (mode 160000).
fn tracked_files(listing: &[u8]) -> (Vec<PathBuf>, bool) {
    let mut submodules = false;
    let mut tracked: Vec<PathBuf> = listing
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            let tab = entry.iter().position(|byte| *byte == b'\t')?;
            submodules |= entry.starts_with(b"160000 ");
            git_path(&entry[tab + 1..])
        })
        .collect();
    tracked.dedup();
    (tracked, submodules)
}

/// What a diff pane shows for a folder git won't read, or that's gone.
pub fn not_a_git_repo(dir: &Path) -> String {
    tf(
        "# {dir}\n\nNot a git repository.\n",
        &[("dir", &dir.display().to_string())],
    )
}

/// Working-tree changes for `dir`: tracked changes vs HEAD, scoped to the folder.
/// Returns display-ready unified-diff text, or a short human message when there's
/// nothing to show or `dir` isn't a git repo. Untracked/new files are not shown
/// (we can't tell agent-created files from pre-existing ones without a baseline).
/// With the repository's `toplevel` already known (from a [`DiffPlan`]) it runs
/// one git command instead of two.
///
/// With a `base` (a worktree's [`muxel_core::Worktree::base`]) the diff runs
/// from where HEAD left that branch instead, as a pull request shows it: the
/// worktree's commits and its uncommitted edits, without what the base gained
/// since. That costs a `merge-base` first. A base git can't find, or that
/// shares no history with HEAD, falls back to HEAD, saying so.
pub fn git_diff(dir: &Path, toplevel: Option<&str>, base: Option<&str>) -> String {
    let git = |args: &[&str]| {
        git_read_command()
            .arg("-C")
            .arg(dir)
            .arg("--no-pager")
            .args(args)
            .profiled_output()
    };

    // Resolve the repo root (also our "is this a git repo?" check, in one call).
    let toplevel = match toplevel {
        Some(toplevel) => toplevel.to_string(),
        None => match git(&["rev-parse", "--show-toplevel"]) {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            _ => return not_a_git_repo(dir),
        },
    };

    // A header so it's always obvious which folder the diff is reading from, and
    // a heads-up when that folder is only a subdirectory of a larger repo.
    let mut header = git_diff_placeholder(dir);
    let is_subdir = matches!(
        (dir.canonicalize(), Path::new(&toplevel).canonicalize()),
        (Ok(d), Ok(t)) if d != t
    );
    if is_subdir {
        header.push_str(&tf(
            "# (subfolder of git repo {toplevel} — showing changes under this folder only)\n",
            &[("toplevel", &toplevel)],
        ));
    }
    // An argument starting with `-` would read as an option; no branch does.
    let base = base.filter(|base| !base.is_empty() && !base.starts_with('-'));
    let fork = base.and_then(|base| {
        let out = git(&["merge-base", &base_rev(base)?, "HEAD"])
            .ok()
            .filter(|out| out.status.success())?;
        let fork = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!fork.is_empty()).then_some(fork)
    });
    match (base, &fork) {
        (Some(base), Some(_)) => header.push_str(&tf(
            "# (compared with {base}: commits since branching from it, and uncommitted changes)\n",
            &[("base", base)],
        )),
        (Some(base), None) => header.push_str(&tf(
            "# (can't compare with {base} — showing uncommitted changes only)\n",
            &[("base", base)],
        )),
        (None, _) => {}
    }
    header.push('\n');

    // Tracked changes (staged + unstaged) vs HEAD, or vs where HEAD left the
    // base, scoped to this folder (`-- .`) so a parent repo's changes
    // elsewhere never bleed in.
    let mut out = String::new();
    match git(&[
        "diff",
        fork.as_deref().unwrap_or("HEAD"),
        "--no-color",
        "--",
        ".",
    ]) {
        Ok(o) if o.status.success() => out.push_str(&String::from_utf8_lossy(&o.stdout)),
        // No commits yet (HEAD invalid): fall back to the worktree/index diff.
        _ => {
            if let Ok(o) = git(&["diff", "--no-color", "--", "."]) {
                out.push_str(&String::from_utf8_lossy(&o.stdout));
            }
        }
    }

    cut_diff(&mut out);
    if out.trim().is_empty() {
        format!("{header}{}", t("No changes."))
    } else {
        format!("{header}{out}")
    }
}

/// Start the tmux server *before* any pane creates a session, from this benign
/// command line. Blocking, best-effort, idempotent.
///
/// tmux forks its server from whichever client first needs one, and the server
/// keeps that client's command line (its `comm` becomes `tmux: server`, but its
/// argv does not change). If that first client is a pane's
/// `tmux new-session -A -s muxel_<project>_… `, the argv of the *shared* server
/// contains the project's name — and one server hosts every session. An agent
/// then running `pkill -f <project>` to clear its dev server matches the server,
/// SIGKILLs it, and takes down every muxel session and every agent inside them.
///
/// Starting the server from here keeps project names out of its argv, so such a
/// `pkill` can only reach a pane's own tmux *client*: the session survives, the
/// agent keeps running, and the pane reattaches.
///
/// `exit-empty off` is not optional — by default a server holding no sessions
/// exits at once, so `start-server` alone would evaporate and the next
/// `new-session` would re-fork the server with the project name back in its argv.
/// [`restore_tmux_exit_empty`] puts it back when muxel quits.
///
/// The server is this profile's own: `mxl` for the regular profile, or the
/// isolated root's named socket. Any other owner is left alone: the default
/// server is the user's, and a named one a pane recorded belongs to another
/// muxel version or profile, which muxel didn't start, so it would read as
/// foreign below and have its environment rewritten.
///
/// The server's environment has to be muxel's too. A pane's program starts from
/// the server's global environment, which tmux copies from whatever process
/// started the server. If that wasn't muxel (say a pane killed the server and then
/// ran `tmux new-session`), muxel gives the server the environment it would have
/// started it with before opening a pane there. See
/// `muxel_core::tmux::SERVER_MARK_ENV`.
pub fn ensure_tmux_server(socket: &Socket) {
    let root = local_tmux_root();
    let socket = SessionTarget::new("", Some(socket.clone()))
        .for_profile(root.as_deref())
        .socket
        .unwrap();
    if matches!(socket, Socket::Default | Socket::Named(_)) {
        return;
    }
    ensure_tmux_server_on(&socket, root.as_deref());
}

/// [`ensure_tmux_server`] on `socket`, for the profile rooted at `root`.
fn ensure_tmux_server_on(socket: &Socket, root: Option<&Path>) {
    let mut tmux = tmux_server_command(socket.clone(), root);
    default_utf8_locale(&mut tmux);
    let started = tmux
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if started && tmux_server_origin(socket) == Some(ServerOrigin::Foreign) {
        reseed_tmux_server(socket, &command_environment(&tmux));
    }
}

/// Who started the local server on `socket`, read from the marker that
/// [`tmux_server_command`] gives a server it starts. Reading it also flags the
/// marker removed, so no pane inherits it. `None` if tmux couldn't be run.
fn tmux_server_origin(socket: &Socket) -> Option<ServerOrigin> {
    let out = tmux_on(socket)
        .args(muxel_core::tmux::server_origin_args())
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    Some(ServerOrigin::from_probe(&out.stdout))
}

/// The environment `cmd` runs with: this process's, plus `cmd`'s own changes.
/// For [`tmux_server_command`] this is the global environment of a server it
/// starts, apart from the `PWD` tmux adds.
fn command_environment(cmd: &Command) -> Vec<(OsString, OsString)> {
    let mut env: std::collections::BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for (name, value) in cmd.get_envs() {
        match value {
            Some(value) => env.insert(name.to_owned(), value.to_owned()),
            None => env.remove(name),
        };
    }
    env.into_iter().collect()
}

/// Give the local server on `socket`, which muxel didn't start, the environment
/// muxel would have started it with (`wanted`), and mark it as muxel's either way,
/// so this happens once per server. Blocking, best-effort, and logged. See
/// `muxel_core::tmux::reseed_environment_script`.
fn reseed_tmux_server(socket: &Socket, wanted: &[(OsString, OsString)]) {
    let Ok(out) = tmux_on(socket)
        .args(["show-environment", "-g"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let current = muxel_core::tmux::environment_names(&out.stdout);
    let wanted: Vec<_> = wanted
        .iter()
        .map(|(name, value)| (name.as_encoded_bytes(), value.as_encoded_bytes()))
        .collect();
    let script = muxel_core::tmux::reseed_environment_script(&current, &wanted);
    let server = String::from(socket.clone());
    if tmux_source_stdin(socket, &script) {
        let removed: Vec<_> = muxel_core::tmux::environment_extras(&current, &wanted)
            .into_iter()
            .map(String::from_utf8_lossy)
            .collect();
        let removed = if removed.is_empty() {
            "nothing".to_string()
        } else {
            removed.join(", ")
        };
        muxel_store::append_event_log(&format!(
            "tmux server {server} was not started by muxel; gave it muxel's environment (removed: {removed})"
        ));
    } else {
        // Mark it anyway: another try on this server would fail the same way, on
        // every pane.
        let _ = tmux_on(socket)
            .args(muxel_core::tmux::mark_server_args())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        muxel_store::append_event_log(&format!(
            "tmux server {server} was not started by muxel; could not give it muxel's environment (needs tmux 3.1 or newer)"
        ));
    }
}

/// Run `script` on the local server on `socket` through `tmux source-file -`, so
/// nothing in it lands in a command line. Whether tmux ran it.
fn tmux_source_stdin(socket: &Socket, script: &str) -> bool {
    use std::io::Write as _;
    let Ok(mut child) = tmux_on(socket)
        .args(["source-file", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    // Dropping stdin ends the script. A tmux too old to read one from stdin looks
    // for a file named `-` instead, and fails.
    let written = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(script.as_bytes()).is_ok());
    child.wait().is_ok_and(|status| status.success()) && written
}

fn tmux_server_command(socket: Socket, root: Option<&Path>) -> Command {
    let socket = SessionTarget::new("", Some(socket))
        .for_profile(root)
        .socket
        .unwrap();
    let mut tmux = tmux_on(socket);
    tmux.args(muxel_core::tmux::start_server_args())
        .env(muxel_core::tmux::SERVER_MARK_ENV, "1")
        .env_remove(crate::session_binding::MUXEL_INSTANCE_ID_ENV)
        .env_remove(muxel_core::control::TASK_LAUNCH_TOKEN_ENV)
        .env_remove(muxel_core::child_env::CLAUDE_JOB_DIR_ENV);
    if root.is_some() {
        // A server first started by an isolated GUI must not make its profile
        // the global default for unrelated sessions. Local panes get these
        // values through new-session -e instead.
        tmux.env_remove(muxel_store::USER_DATA_DIR_ENV)
            .env_remove(crate::control::CONTROL_ENV);
    }
    tmux
}

#[cfg(test)]
mod tmux_server_environment_tests {
    use super::tmux_server_command;
    use std::ffi::OsStr;

    #[test]
    fn task_launch_receipt_lookup_replays_the_client_socket_environment() {
        let socket_env = vec![
            ("TMUX_TMPDIR".into(), "relative-sockets".into()),
            ("TMUX".into(), "socket,10,0".into()),
        ];
        let target = super::tmux_task_target(
            muxel_core::tmux::SessionTarget::new(
                "fixture",
                Some(muxel_core::tmux::Socket::Default),
            ),
            &socket_env,
            Some("fixture-cwd".into()),
            false,
        );
        let cmd = super::tmux_task_probe_command(&target).unwrap();
        let vars: Vec<_> = cmd.get_envs().collect();
        for (key, value) in &socket_env {
            assert!(vars.contains(&(OsStr::new(key), Some(OsStr::new(value)))));
        }
        assert_eq!(
            cmd.get_current_dir(),
            Some(std::path::Path::new("fixture-cwd"))
        );
    }

    #[test]
    fn isolated_startup_uses_its_socket_without_seeding_profile_environment() {
        for isolated in [false, true] {
            let root = isolated.then_some(std::path::Path::new("/isolated"));
            let command = tmux_server_command(muxel_core::tmux::Socket::Private, root);
            let args: Vec<_> = command.get_args().collect();
            let prefix = muxel_core::tmux::Socket::local(root)[0].args();
            assert_eq!(args[..2], prefix.iter().map(OsStr::new).collect::<Vec<_>>());
            let removed: Vec<_> = command
                .get_envs()
                .filter(|(_, value)| value.is_none())
                .map(|(key, _)| key)
                .collect();
            assert!(removed.contains(&OsStr::new(crate::session_binding::MUXEL_INSTANCE_ID_ENV)));
            assert!(removed.contains(&OsStr::new(muxel_core::control::TASK_LAUNCH_TOKEN_ENV)));
            assert!(removed.contains(&OsStr::new(muxel_core::child_env::CLAUDE_JOB_DIR_ENV)));
            for key in [muxel_store::USER_DATA_DIR_ENV, crate::control::CONTROL_ENV] {
                assert_eq!(removed.contains(&OsStr::new(key)), isolated);
            }
            assert!(command.get_envs().any(|(key, value)| {
                key == OsStr::new(muxel_core::tmux::SERVER_MARK_ENV) && value.is_some()
            }));
        }
    }
}

/// Against a real tmux, each on a socket of its own.
#[cfg(all(test, unix))]
mod tmux_server_origin_tests {
    use super::{ensure_tmux_server_on, tmux_on, tmux_source_stdin};
    use muxel_core::tmux::{SERVER_MARK_ENV, Socket};
    use std::time::{Duration, Instant};

    /// A server on a socket no other test or muxel uses, killed when dropped.
    struct Server(Socket);

    impl Server {
        fn new() -> Self {
            Self(Socket::Isolated(uuid::Uuid::new_v4().as_u128() as u64))
        }

        fn global(&self, name: &str) -> String {
            let out = tmux_on(&self.0)
                .args(["show-environment", "-g", name])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim_end().to_string()
        }

        /// `name` as a new pane's program sees it, or `None` if it isn't set.
        fn pane_sees(&self, name: &str) -> Option<String> {
            let file = std::env::temp_dir().join(format!("muxel-tmux-{}", uuid::Uuid::new_v4()));
            let done = file.with_extension("done");
            let script = r#"eval "test \${$1+set}" && eval "printf %s \"\$$1\"" > "$2"; : > "$3""#;
            let status = tmux_on(&self.0)
                .args(["new-session", "-d", "--", "sh", "-c", script, "sh", name])
                .arg(&file)
                .arg(&done)
                .status()
                .unwrap();
            assert!(status.success());
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done.exists() {
                assert!(Instant::now() < deadline, "the pane never ran");
                std::thread::sleep(Duration::from_millis(20));
            }
            let value = std::fs::read(&file).ok();
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(&done);
            value.map(|bytes| String::from_utf8(bytes).unwrap())
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = tmux_on(&self.0).arg("kill-server").output();
        }
    }

    #[test]
    #[ignore = "requires tmux 3.1 or newer"]
    fn a_server_muxel_starts_is_marked_without_panes_seeing_the_marker() {
        let server = Server::new();
        ensure_tmux_server_on(&server.0, None);
        assert_eq!(
            server.global(SERVER_MARK_ENV),
            format!("-{SERVER_MARK_ENV}")
        );
        assert_eq!(server.pane_sees(SERVER_MARK_ENV), None);
    }

    #[test]
    #[ignore = "requires tmux 3.1 or newer"]
    fn a_server_something_else_started_gets_muxels_environment() {
        let root = std::env::temp_dir().join(format!("muxel-tmux-{}", uuid::Uuid::new_v4()));
        let storage = muxel_store::test_support::set_root(root.clone());
        let server = Server::new();
        let home = std::env::var("HOME").unwrap();
        // What a pane that kills the server and runs `tmux new-session` leaves.
        let started = tmux_on(&server.0)
            .args(muxel_core::tmux::start_server_args())
            .env("HOME", "/nonexistent")
            .env("MUXEL_TEST_LEFTOVER", "1")
            .status()
            .unwrap();
        assert!(started.success());
        assert_eq!(server.pane_sees("HOME").as_deref(), Some("/nonexistent"));

        ensure_tmux_server_on(&server.0, None);
        assert_eq!(server.pane_sees("HOME"), Some(home));
        assert_eq!(server.pane_sees("MUXEL_TEST_LEFTOVER"), None);
        assert_eq!(
            server.global(SERVER_MARK_ENV),
            format!("-{SERVER_MARK_ENV}")
        );
        let log = std::fs::read_to_string(muxel_store::event_log_path().unwrap()).unwrap();
        assert!(log.contains("was not started by muxel"), "{log}");
        assert!(log.contains("MUXEL_TEST_LEFTOVER"), "{log}");
        drop(storage);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "requires tmux 3.1 or newer"]
    fn values_reach_panes_byte_for_byte() {
        let server = Server::new();
        ensure_tmux_server_on(&server.0, None);
        let value = " $HOME ${HOME} ~ \"q\" 'q' \\ ; \\; #{pid} %if {} -x\nline\ttab é ";
        let script = muxel_core::tmux::reseed_environment_script(
            &[],
            &[
                (b"MUXEL_TEST_VALUE", value.as_bytes()),
                (b"MUXEL_TEST_EMPTY", b""),
            ],
        );
        assert!(tmux_source_stdin(&server.0, &script));
        assert_eq!(server.pane_sees("MUXEL_TEST_VALUE").as_deref(), Some(value));
        assert_eq!(server.pane_sees("MUXEL_TEST_EMPTY").as_deref(), Some(""));
    }
}

/// The checked probes against a real tmux, each test on a throwaway named socket
/// of its own (never the default server or muxel's), skipped without tmux.
#[cfg(all(test, unix))]
mod tmux_probe_tests {
    use super::{
        RepoLoc, ensure_tmux_server, kill_tmux_session_confirmed, local_tmux_has_session_confirmed,
        local_tmux_root, restart_local_tmux, run_local_tmux_input, run_tmux_input,
        session_still_there, tmux_on,
    };
    use muxel_core::tmux::{SERVER_MARK_ENV, SessionTarget, Socket};
    use muxel_terminal::{CommandSpec, PtyChunk, TerminalSession};
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// A named server no other test or muxel uses, killed when dropped. It reads no
    /// tmux config, so nothing of the user's runs in it.
    struct Server(Socket);

    impl Server {
        /// `None` (the test skips) without a tmux to run, or under an isolated
        /// profile, where `kill_tmux_session_confirmed` would aim at the profile's
        /// own server instead.
        fn new() -> Option<Self> {
            if local_tmux_root().is_some() {
                eprintln!("skipped: MUXEL_USER_DATA_DIR is set");
                return None;
            }
            if std::process::Command::new("tmux")
                .arg("-V")
                .output()
                .is_err()
            {
                eprintln!("skipped: tmux is not installed");
                return None;
            }
            let name = format!("mxltest-{}", uuid::Uuid::new_v4().simple());
            Some(Self(Socket::Named(name)))
        }

        /// Start the server with `env` in its global environment, kept running
        /// with no sessions (`exit-empty off`, as muxel's own), so a probe right
        /// after the last session is killed can't catch it shutting down.
        fn start_with(&self, env: &[(&str, &str)]) {
            let status = tmux_on(&self.0)
                .args(["-f", "/dev/null"])
                .args(muxel_core::tmux::start_server_args())
                .envs(env.iter().copied())
                .stdin(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "starting the server");
        }

        fn start(&self, sessions: &[&str]) {
            self.start_with(&[]);
            for session in sessions {
                let status = tmux_on(&self.0)
                    .args(["new-session", "-d", "-s", session, "sleep", "600"])
                    .stdin(std::process::Stdio::null())
                    .status()
                    .unwrap();
                assert!(status.success(), "starting {session}");
            }
        }

        fn has(&self, session: &str) -> bool {
            local_tmux_has_session_confirmed(&self.0, session, deadline()).unwrap()
        }

        fn target(&self, session: &str) -> SessionTarget {
            SessionTarget::new(session, Some(self.0.clone()))
        }

        /// `name` in the server's global environment, as `show-environment -g`
        /// prints it, or `None` if it isn't there.
        fn global(&self, name: &str) -> Option<String> {
            let out = tmux_on(&self.0)
                .args(["show-environment", "-g", name])
                .output()
                .unwrap();
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
        }

        /// Kill the server and wait until it has gone: while it shuts down, a
        /// client can still reach it and get "lost server". Whether it went.
        fn stop(&self) -> bool {
            let _ = tmux_on(&self.0).arg("kill-server").output();
            let until = deadline();
            loop {
                let gone = tmux_on(&self.0)
                    .arg("list-sessions")
                    .output()
                    .is_ok_and(|out| {
                        muxel_core::tmux::confirmed_no_server(&String::from_utf8_lossy(&out.stderr))
                    });
                if gone || Instant::now() >= until {
                    return gone;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop();
            // tmux leaves the socket file behind; it is this test's alone.
            let dir = std::env::var_os("TMUX_TMPDIR")
                .filter(|dir| !dir.is_empty())
                .unwrap_or_else(|| "/tmp".into());
            // SAFETY: `getuid` has no preconditions and cannot fail.
            let uid = unsafe { libc::getuid() };
            let socket = std::path::Path::new(&dir)
                .join(format!("tmux-{uid}"))
                .join(self.0.name().as_ref());
            let _ = std::fs::remove_file(socket);
        }
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    /// Every launch of a pane on Default goes through these answers, so tmux's own
    /// wording for "no such session" and "no server" must read as absent, and
    /// only the exact name as present.
    #[test]
    fn has_session_reads_a_real_servers_answers() {
        let Some(server) = Server::new() else {
            return;
        };
        assert!(!server.has("work"), "no server yet");
        server.start(&[]);
        assert!(!server.has("work"), "a server with no sessions");
        server.start(&["work", "work two"]);
        assert!(server.has("work"));
        assert!(server.has("work two"));
        for absent in ["wor", "work2", "other"] {
            assert!(!server.has(absent), "{absent}");
        }
        assert!(server.stop());
        assert!(!server.has("work"), "server gone");
    }

    /// A detached client and one whose program ended both end with 0.
    #[test]
    fn only_its_server_knows_whether_a_session_runs_without_its_client() {
        let Some(server) = Server::new() else {
            return;
        };
        server.start(&["agent"]);
        let detach: &[&str] = &["detach-client", "-s", "=agent"];
        let interrupt: &[&str] = &["send-keys", "-t", "=agent:", "C-c"];
        for (end, runs) in [(detach, true), (interrupt, false)] {
            let mut args = server.0.args();
            args.extend(["attach-session", "-t", "=agent"].map(String::from));
            let mut spec = CommandSpec::program("tmux", args);
            spec.env_remove.push("TMUX".into());
            let (_client, output) = TerminalSession::spawn(spec, 80, 24).unwrap();
            let until = deadline();
            let mut sent = false;
            let code = loop {
                if let Ok(PtyChunk::Exit { code, .. }) = output.try_recv() {
                    break code;
                }
                let tmux = |args: &[&str]| tmux_on(&server.0).args(args).output().unwrap();
                if !sent && !tmux(&["list-clients", "-t", "=agent"]).stdout.is_empty() {
                    sent = tmux(end).status.success();
                }
                assert!(Instant::now() < until, "{end:?}: the client is still there");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(code, Some(0), "{end:?}");
            let here = RepoLoc::Local(std::env::temp_dir());
            let answer = session_still_there(&here, &server.target("agent"), deadline());
            assert_eq!(answer.unwrap(), runs, "{end:?}");
        }
    }

    #[test]
    fn a_confirmed_kill_stops_only_its_session() {
        let Some(server) = Server::new() else {
            return;
        };
        server.start(&["work", "other"]);
        let target = server.target("work");
        assert_eq!(
            kill_tmux_session_confirmed(&target, deadline()).unwrap(),
            target
        );
        assert!(!server.has("work"));
        assert!(server.has("other"));
        // Already gone, and then no server at all: both are a finished kill.
        assert_eq!(
            kill_tmux_session_confirmed(&target, deadline()).unwrap(),
            target
        );
        assert!(server.stop());
        assert_eq!(
            kill_tmux_session_confirmed(&target, deadline()).unwrap(),
            target
        );
    }

    #[test]
    fn a_local_restart_kills_only_after_saving_its_owner() {
        let Some(server) = Server::new() else {
            return;
        };
        server.start(&["work"]);
        let target = server.target("work");
        let refused = restart_local_tmux(&target, deadline(), |_| anyhow::bail!("save failed"));
        assert!(refused.is_err());
        assert!(server.has("work"), "a failed save leaves the agent running");

        let mut saved = None;
        let (owner, next) = restart_local_tmux(&target, deadline(), |owner| {
            saved = Some(owner.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(saved, Some(target.clone()));
        assert_eq!((owner, next), (target.clone(), target));
        assert!(!server.has("work"));
    }

    /// A pane's recorded named owner is another muxel version's or profile's
    /// server, which this muxel didn't start: muxel must not take it over and
    /// give it its own environment.
    #[test]
    fn a_named_owners_server_keeps_its_own_environment() {
        let Some(server) = Server::new() else {
            return;
        };
        server.start_with(&[("MUXEL_TEST_FOREIGN", "1")]);
        ensure_tmux_server(&server.0);
        assert_eq!(
            server.global("MUXEL_TEST_FOREIGN").as_deref(),
            Some("MUXEL_TEST_FOREIGN=1")
        );
        assert_eq!(
            server.global(SERVER_MARK_ENV),
            None,
            "not marked as muxel's"
        );
    }

    /// A local pane's ctl input runner, on a real server: it finds the pane,
    /// pastes text it is given on standard input (never in an argument, where
    /// tmux would split `;` into another command), and reports tmux's refusal
    /// as a failed command rather than as an error starting it.
    #[test]
    fn ctl_input_runs_on_the_panes_server_with_its_text_on_stdin() {
        use muxel_core::control::Key;
        use muxel_core::tmux;
        let Some(server) = Server::new() else {
            return;
        };
        server.start_with(&[]);
        let dir = std::env::temp_dir().join(format!("muxel-ctl-input-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let recv = dir.join("agent.bin");
        let agent = format!("stty raw -echo; exec cat > '{}'", recv.display());
        let status = tmux_on(&server.0)
            .args(["new-session", "-d", "-s", "agent", "sh", "-c", &agent])
            .stdin(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let until = Instant::now() + Duration::from_secs(10);
        while !recv.exists() {
            assert!(Instant::now() < until, "the agent never started");
            std::thread::sleep(Duration::from_millis(10));
        }

        let out = run_local_tmux_input(&server.0, &tmux::control_pane_args("agent"), None).unwrap();
        let pane = tmux::parse_control_pane("agent", &String::from_utf8_lossy(&out.stdout), true)
            .expect("the agent's pane");
        let buffer = tmux::control_buffer_name(uuid::Uuid::new_v4());
        let text = "it's; $HOME `id` \"x\" ; display-message boom";
        let out = run_local_tmux_input(
            &server.0,
            &tmux::control_paste_args(&buffer, &pane, true),
            Some(text.as_bytes()),
        )
        .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let out = run_local_tmux_input(
            &server.0,
            &tmux::control_keys_args(&pane, &[Key::Char(';'), Key::Enter]),
            None,
        )
        .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let expected = format!("{text};\r");
        let until = Instant::now() + Duration::from_secs(10);
        while std::fs::read(&recv).unwrap_or_default() != expected.as_bytes() {
            assert!(
                Instant::now() < until,
                "the agent got {:?}",
                String::from_utf8_lossy(&std::fs::read(&recv).unwrap_or_default())
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let out = run_local_tmux_input(
            &server.0,
            &tmux::control_keys_args("%999", &[Key::Enter]),
            None,
        )
        .unwrap();
        assert!(!out.status.success(), "a missing pane is refused");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A ctl input command answers within its deadline, even when the child
    /// exits but leaves something holding its output open, or never exits.
    #[test]
    fn ctl_input_commands_answer_within_their_deadline() {
        let within = Duration::from_millis(500);
        let started = Instant::now();
        let mut lingering = Command::new("sh");
        lingering.args(["-c", "sleep 30 & echo started"]);
        let error = run_tmux_input(lingering, None, false, within)
            .expect_err("a reply still open at the deadline is unanswered");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );

        let started = Instant::now();
        let mut stuck = Command::new("sh");
        stuck.args(["-c", "cat >/dev/null; sleep 30"]);
        let error = run_tmux_input(stuck, Some(b"never read to the end"), false, within)
            .expect_err("a command that never exits is unanswered");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );

        let mut quick = Command::new("sh");
        quick.args(["-c", "cat; echo done >&2"]);
        let out = run_tmux_input(quick, Some(b"echoed"), false, within).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"echoed");
        assert_eq!(out.stderr, b"done\n");
    }
}

fn default_utf8_locale(cmd: &mut Command) {
    let var = |k: &str| std::env::var(k).ok();
    if muxel_core::locale::needs_utf8_locale(
        var("LC_ALL").as_deref(),
        var("LC_CTYPE").as_deref(),
        var("LANG").as_deref(),
    ) {
        cmd.env("LANG", muxel_core::locale::FALLBACK_UTF8_LOCALE);
    }
}

/// Whether the local tmux can start a session's program with variables of its
/// own (`new-session -e`, tmux 3.2 and later). Cache support, but probe each
/// negative result again so restarting a pane after an upgrade can recover.
pub fn tmux_session_env_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cached_tmux_session_env_support(&SUPPORTED, || {
        let Ok(out) = command("tmux")
            .arg("-V")
            .stdin(std::process::Stdio::null())
            .output()
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let version = String::from_utf8_lossy(&out.stdout);
        muxel_core::tmux::session_env_supported(&version)
    })
}

fn cached_tmux_session_env_support(
    supported: &std::sync::OnceLock<bool>,
    probe: impl FnOnce() -> bool,
) -> bool {
    if supported.get() == Some(&true) {
        return true;
    }
    if probe() {
        let _ = supported.set(true);
        true
    } else {
        false
    }
}

/// Undo [`ensure_tmux_server`]'s `exit-empty off` so the server goes away with
/// its last session once muxel is gone. Best-effort, fire-and-forget.
///
/// Only this profile's own server: the default one is the user's.
pub fn restore_tmux_exit_empty() {
    let _ = tmux_on(&local_tmux_sockets()[0])
        .args(muxel_core::tmux::restore_exit_empty_args())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// `tmux` on `socket` — muxel's own server, or the default one (see
/// `muxel_core::tmux::Socket`) — with its output in UTF-8 whatever the locale
/// (see `ssh::session_tmux_command`).
fn tmux_on(socket: impl std::borrow::Borrow<Socket>) -> Command {
    let mut cmd = command("tmux");
    cmd.args(socket.borrow().args()).arg("-u");
    cmd
}

fn local_tmux_root() -> Option<PathBuf> {
    std::env::var_os(muxel_store::USER_DATA_DIR_ENV)
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn local_tmux_sockets() -> Vec<Socket> {
    Socket::local(local_tmux_root().as_deref())
}

pub fn profile_tmux_target(session: &SessionTarget) -> SessionTarget {
    session.for_profile(local_tmux_root().as_deref())
}

pub fn profile_tmux_socket() -> Socket {
    local_tmux_root()
        .as_deref()
        .map(Socket::isolated)
        .unwrap_or(Socket::Private)
}

/// Whether the local server on `socket` has session `session`.
fn local_tmux_has_session(socket: Socket, session: &str) -> bool {
    tmux_on(socket)
        .args(muxel_core::tmux::has_session_args(session))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The local server holding `session`: muxel's own, unless the session is a pane
/// from before muxel had one, still running on the default server — which is then
/// reattached where it is rather than replaced. See `Socket::locate`. Blocking:
/// one or two `has-session` calls for the regular profile. An isolated profile
/// selects its own socket without probing either regular-profile server.
pub fn local_tmux_socket(session: &SessionTarget) -> Socket {
    let session = profile_tmux_target(session);
    session
        .socket
        .clone()
        .unwrap_or_else(|| Socket::locate(|socket| local_tmux_has_session(socket, &session.name)))
}

/// The launch target may move off Default only after both exact-name probes
/// answer. A Private namesake belongs to somebody else and is never adopted.
pub fn local_tmux_launch_target(
    session: &SessionTarget,
    deadline: Instant,
) -> Result<SessionTarget> {
    let session = profile_tmux_target(session);
    local_tmux_launch_target_with(&session, |socket| {
        local_tmux_has_session_confirmed(socket, &session.name, deadline)
    })
}

/// [`local_tmux_launch_target`] on `probe`, an exact-name `has-session` on one
/// server. With no tmux to run ([`tmux_missing`]) nothing can say where the
/// session lives or that a move off Default is safe, so the recorded binding is
/// kept: the launch then fails on it, as it always did without tmux.
fn local_tmux_launch_target_with(
    session: &SessionTarget,
    mut probe: impl FnMut(&Socket) -> Result<bool>,
) -> Result<SessionTarget> {
    let target = resolve_tmux_owner_with(session, &mut probe)
        .and_then(|owner| confirmed_tmux_respawn_target(&owner, &mut probe));
    match target {
        Err(error) if tmux_missing(&error) => Ok(session.clone()),
        target => target,
    }
}

/// `session` with its owner resolved: the recorded one, or for legacy metadata
/// the server `probe` finds it on. A failed probe is an error, never an empty
/// server.
fn resolve_tmux_owner_with(
    session: &SessionTarget,
    mut probe: impl FnMut(&Socket) -> Result<bool>,
) -> Result<SessionTarget> {
    let socket = match &session.socket {
        Some(socket) => socket.clone(),
        None => Socket::try_locate(|socket| probe(&socket))?,
    };
    Ok(SessionTarget::new(session.name.clone(), Some(socket)))
}

pub(crate) fn confirmed_tmux_respawn_target(
    session: &SessionTarget,
    probe: impl FnMut(&Socket) -> Result<bool>,
) -> Result<SessionTarget> {
    session.for_respawn(probe)?.with_context(|| {
        t("A session with this name is already running on another tmux server, so this pane was not started. It attaches by itself if another muxel sharing this project's layout assigns that session to it; otherwise stop that session, then restart the pane.")
    })
}

fn local_tmux_has_session_confirmed(
    socket: &Socket,
    session: &str,
    deadline: Instant,
) -> Result<bool> {
    let mut cmd = tmux_on(socket);
    cmd.args(muxel_core::tmux::has_session_args(session));
    has_session_reply(cmd, session, deadline)
}

/// Whether `error` says tmux itself couldn't be run: not installed, or not on
/// `PATH`. Then a kill has nothing to stop, but no probe has answered either: a
/// tmux muxel can't find (one outside the `PATH` it was started with) may still
/// run the session, so this never authorizes a change of owner.
fn tmux_missing(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    })
}

/// [`local_tmux_has_session_confirmed`] for a prepared `has-session` command.
/// No tmux to run is an error ([`tmux_missing`]), not an absent session.
fn has_session_reply(cmd: Command, session: &str, deadline: Instant) -> Result<bool> {
    let out = run_tmux_output_until(cmd, deadline)?;
    if out.status.success() {
        return Ok(true);
    }
    let error = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(1) && muxel_core::tmux::has_session_absent(&error) {
        return Ok(false);
    }
    bail!("couldn't query tmux session “{session}”: {}", error.trim())
}

/// Collect a bounded command reply within one deadline, killing and reaping an
/// overdue child. Both pipes drain concurrently; oversized replies fail closed.
fn run_tmux_output_until(cmd: Command, deadline: Instant) -> Result<std::process::Output> {
    run_tmux_output_with(cmd, deadline, &GitEnv::production())
}

fn run_tmux_output_with(
    mut cmd: Command,
    deadline: Instant,
    lifecycle: &GitEnv,
) -> Result<std::process::Output> {
    use std::io::Read;
    fn capture(
        pipe: impl Read + Send + 'static,
    ) -> std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            const MAX_REPLY: u64 = 1024 * 1024;
            let mut bytes = Vec::new();
            let reply = pipe
                .take(MAX_REPLY + 1)
                .read_to_end(&mut bytes)
                .and_then(|_| {
                    if bytes.len() as u64 > MAX_REPLY {
                        Err(std::io::Error::other("tmux probe reply is too large"))
                    } else {
                        Ok(bytes)
                    }
                });
            let _ = tx.send(reply);
        });
        rx
    }
    if Instant::now() >= deadline {
        bail!("tmux probe timed out");
    }
    cmd.env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = lifecycle.spawn(&mut cmd).context("starting tmux probe")?;
    let stdout = capture(child.child.stdout.take().context("tmux probe stdout")?);
    let stderr = capture(child.child.stderr.take().context("tmux probe stderr")?);
    let (child, status) = lifecycle.wait_until(child, deadline);
    lifecycle.reap(child);
    let status = status.context("tmux probe timed out")?;
    let stdout = stdout.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
    let stderr = stderr.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// Complete, checked inventory for a Default-owner launch. Partial output or an
/// inaccessible server cannot authorize migration to another socket.
pub fn remote_tmux_launch_target(
    loc: &RepoLoc,
    session: &SessionTarget,
    instance: uuid::Uuid,
    require_absent: bool,
    deadline: Instant,
) -> Result<SessionTarget> {
    let RepoLoc::Remote(conn) = loc else {
        bail!("not a remote project")
    };
    let (session, sockets) = tmux_launch_inventory(session, local_tmux_root().as_deref());
    let out = remote_session_names(conn, &sockets, deadline)?;
    // A session still running on Default is reattached there, on Default's answer
    // alone. Only moving it off Default needs every server's checked answer.
    if ssh::still_on_default(
        &ssh::checked_session_listings_on(&out, &sockets),
        &sockets,
        &session,
    ) {
        if require_absent {
            bail!("tmux session “{session}” is still running");
        }
        return Ok(session);
    }
    let sessions = ssh::parse_session_listings_for_migration_on(&out, &sockets)
        .context("couldn't confirm the tmux servers queried")?;
    let resolved = muxel_core::tmux::ClosedSession {
        name: session.name.clone(),
        socket: session.socket.clone(),
        instance,
        local_close_token: None,
        worktree: Default::default(),
    }
    .resolve_owner(&sessions, profile_tmux_socket())
    .target();
    if require_absent
        && sessions
            .iter()
            .any(|row| Some(&row.socket) == session.socket.as_ref() && row.name == resolved.name)
    {
        bail!("tmux session “{session}” is still running");
    }
    confirmed_tmux_respawn_target(&resolved, |socket| {
        Ok(sessions
            .iter()
            .any(|row| &row.socket == socket && row.name == resolved.name))
    })
}

/// Whether `session`, whose client has ended, still runs where `loc` is. It doesn't only
/// if tmux says so; anything else is an error. Run on a background executor.
pub fn session_still_there(
    loc: &RepoLoc,
    session: &SessionTarget,
    deadline: Instant,
) -> Result<bool> {
    let session = profile_tmux_target(session);
    let RepoLoc::Remote(conn) = loc else {
        let has =
            |socket: &Socket| local_tmux_has_session_confirmed(socket, &session.name, deadline);
        let owner = resolve_tmux_owner_with(&session, has)?;
        return owner.socket.as_ref().map_or(Ok(false), has);
    };
    // The last line on stdout is tmux's: a login can print there, and ssh on stderr.
    let has = muxel_core::tmux::has_session_args(&session.name);
    let ask = format!("exec 2>&1; {}", ssh::session_tmux_command(&session, &has));
    let out = run_tmux_output_until(remote_ssh_command(conn, ask), deadline)?;
    let said = String::from_utf8_lossy(&out.stdout);
    let said = said.lines().last().unwrap_or_default();
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) if muxel_core::tmux::has_session_absent(said) => Ok(false),
        _ => bail!("{said} {}", ssh_error_message(&out)),
    }
}

/// [`ssh::list_session_names_command_on`] `sockets` on the host, within `deadline`.
fn remote_session_names(
    conn: &RemoteConn,
    sockets: &[Socket],
    deadline: Instant,
) -> Result<String> {
    let command = format!(
        "export LC_ALL=C; {}",
        ssh::list_session_names_command_on(sockets)
    );
    let out = run_tmux_output_until(remote_ssh_command(conn, command), deadline)?;
    if !out.status.success() {
        bail!("{}", remote_tmux_error(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn tmux_launch_inventory(
    session: &SessionTarget,
    root: Option<&Path>,
) -> (SessionTarget, Vec<Socket>) {
    let session = session.for_profile(root);
    let sockets = match &session.socket {
        Some(Socket::Named(_) | Socket::Isolated(_)) => session.socket.as_slice().to_vec(),
        _ => Socket::local(root),
    };
    (session, sockets)
}

/// Whether a tmux session is still alive, on this profile's servers (exact-match target,
/// so `muxel_p_1` never matches `muxel_p_12`). Fast and blocking; only called for
/// a pane that just died.
pub fn tmux_session_exists(session: &SessionTarget) -> bool {
    let session = profile_tmux_target(session);
    match &session.socket {
        Some(socket) => local_tmux_has_session(socket.clone(), &session.name),
        None => Socket::BOTH
            .into_iter()
            .any(|socket| local_tmux_has_session(socket, &session.name)),
    }
}

// --- import discovery ----------------------------------------------------------

/// Every process of this user where a project lives, for the Import window.
///
/// `ps` has no cwd column, so this runs `import::process_probe_command` — a shell
/// snippet, because it has to work the same over `ssh` as it does locally. `None`
/// means the listing couldn't be run at all (an unreachable host, a Windows one);
/// an empty list means it ran and found nothing.
pub fn list_processes(loc: &RepoLoc) -> Option<Vec<muxel_core::import::ProcessRow>> {
    let probe = muxel_core::import::process_probe_command();
    let out = match loc {
        RepoLoc::Local(_) => command("sh")
            .arg("-c")
            .arg(&probe)
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?,
        RepoLoc::Remote(c) => {
            if c.host.os.is_windows() {
                // No `/proc`, no `ps` of this shape. Nothing to find, and `None`
                // would read as "couldn't reach the host".
                return Some(Vec::new());
            }
            remote_ssh_command(c, probe)
                .stdin(std::process::Stdio::null())
                .output()
                .ok()?
        }
    };
    // A non-zero exit still carries usable lines: the loop's last `readlink` can
    // fail on a process that exited mid-probe without invalidating the rest.
    Some(muxel_core::import::parse_processes(
        &String::from_utf8_lossy(&out.stdout),
    ))
}

/// Claude conversations recorded for `cwd`, as `(session_id, modified)` — its
/// project directory's `*.jsonl` transcripts, newest first.
///
/// Local projects only: the transcripts live on whichever machine ran the agent,
/// and a remote project's are on the host, where muxel would have to read them over
/// ssh. Missing directory or unreadable entries yield an empty list, not an error —
/// "no past conversations here" is the ordinary case.
pub fn claude_conversations(home: &Path, cwd: &Path) -> Vec<(String, i64)> {
    let dir = muxel_core::import::claude_project_dir(home, cwd);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, i64)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension()? != "jsonl" {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let modified = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            Some((id, modified))
        })
        .collect();
    // Newest conversation first.
    out.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    out
}

/// What a Claude conversation was about, read from the head of its transcript.
///
/// Only the head: these files reach megabytes, the title is written early and
/// repeated, and the opening prompt is near the top — so there is nothing to gain
/// from reading the rest, and a lot of time to lose doing it for every row.
pub fn claude_conversation_summary(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut head = Vec::new();
    file.take(muxel_core::import::SUMMARY_SCAN_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    // Lossy on purpose: the cut lands mid-file and can split a multi-byte
    // character, which is not a reason to give up on the whole summary.
    muxel_core::import::conversation_summary(&String::from_utf8_lossy(&head))
}

/// Read the number of clients attached to this exact tmux session.
/// Blocking, for background callers only. Socket discovery and the query share
/// a two-second deadline; unavailable sessions and invalid replies are errors.
pub fn attached_tmux_clients(loc: &RepoLoc, target: &SessionTarget) -> Result<usize> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut target = profile_tmux_target(target);
    if matches!(loc, RepoLoc::Local(_)) {
        target = resolve_tmux_owner_with(&target, |socket| {
            local_tmux_has_session_confirmed(socket, &target.name, deadline)
        })?;
    }
    let cmd = attached_tmux_clients_command(loc, &target)?;
    let out = run_tmux_output_until(cmd, deadline)?;
    parse_attached_tmux_clients(&target.name, out.status.success(), &out.stdout, &out.stderr)
}

fn attached_tmux_clients_command(loc: &RepoLoc, target: &SessionTarget) -> Result<Command> {
    // Include the session name because display-message can succeed with an
    // empty/default format context when the requested target has disappeared.
    let args = vec![
        "display-message".into(),
        "-p".into(),
        "-t".into(),
        format!("={}:", target.name),
        "#{session_name}:#{session_attached}".into(),
    ];
    let mut cmd = match loc {
        RepoLoc::Local(_) => {
            let socket = target
                .socket
                .as_ref()
                .context("tmux session owner is unknown")?;
            let mut cmd = tmux_on(socket);
            cmd.args(&args);
            cmd
        }
        RepoLoc::Remote(conn) => {
            if conn.host.os.is_windows() {
                bail!("tmux is unavailable on Windows remote hosts");
            }
            remote_ssh_command(conn, ssh::session_tmux_command(target, &args))
        }
    };
    cmd.stdin(Stdio::null());
    Ok(cmd)
}

fn parse_attached_tmux_clients(
    session: &str,
    success: bool,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<usize> {
    if !success {
        bail!(
            "couldn't query attached tmux clients: {}",
            String::from_utf8_lossy(stderr).trim()
        );
    }
    let reply = std::str::from_utf8(stdout).context("invalid tmux client count encoding")?;
    let reply = reply.strip_suffix('\n').unwrap_or(reply);
    let reply = reply.strip_suffix('\r').unwrap_or(reply);
    let count = reply
        .strip_prefix(session)
        .and_then(|rest| rest.strip_prefix(':'))
        .filter(|count| !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit()))
        .context("tmux client count did not identify the requested session")?;
    count.parse().context("invalid tmux client count")
}

#[cfg(test)]
mod attached_tmux_client_tests {
    use super::{RepoLoc, attached_tmux_clients_command, parse_attached_tmux_clients};
    use muxel_core::tmux::{SessionTarget, Socket};
    use muxel_core::{RemoteHost, RemoteOs, ssh};
    use std::path::Path;

    #[test]
    fn attached_count_accepts_zero_one_and_multiple_clients() {
        for count in [0, 1, 2, 23, usize::MAX] {
            for ending in ["", "\n", "\r\n"] {
                let reply = format!("work :{count}{ending}");
                assert_eq!(
                    parse_attached_tmux_clients("work ", true, reply.as_bytes(), b"").unwrap(),
                    count
                );
            }
        }
    }

    #[test]
    fn attached_count_rejects_missing_wrong_or_malformed_session_reply() {
        for reply in [
            "",
            "0",
            "work2:0",
            "work:",
            "work:-1",
            "work:+1",
            "work:1 2",
            "work: 1",
            "work:1\nwork:0",
            "work:1\n\n",
            "work:1.0",
            "work:999999999999999999999999999999999999999999999999",
        ] {
            assert!(parse_attached_tmux_clients("work", true, reply.as_bytes(), b"").is_err());
        }
        assert!(parse_attached_tmux_clients("work", true, b"work:\xff", b"").is_err());
        assert!(parse_attached_tmux_clients("work", false, b"work:0\n", b"no server").is_err());
    }

    #[test]
    fn attached_count_local_command_uses_exact_target_and_recorded_socket() {
        let target = SessionTarget::new("work '名", Some(Socket::Named("peer 'socket".into())));
        let cmd =
            attached_tmux_clients_command(&RepoLoc::Local("/unused".into()), &target).unwrap();
        assert_eq!(cmd.get_program(), "tmux");
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "-L",
                "peer 'socket",
                "-u",
                "display-message",
                "-p",
                "-t",
                "=work '名:",
                "#{session_name}:#{session_attached}",
            ]
        );
    }

    #[test]
    fn attached_count_isolated_command_never_selects_regular_sockets() {
        let target =
            SessionTarget::new("work", None).for_profile(Some(Path::new("/isolated-count")));
        let cmd =
            attached_tmux_clients_command(&RepoLoc::Local("/unused".into()), &target).unwrap();
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(&args[..2], target.socket.as_ref().unwrap().args());
        assert!(!args.contains(&"mxl"));
        assert!(
            attached_tmux_clients_command(
                &RepoLoc::Local("/unused".into()),
                &SessionTarget::new("work", None)
            )
            .is_err()
        );
    }

    #[test]
    fn attached_count_remote_command_quotes_session_and_socket_and_reuses_connection() {
        let target =
            SessionTarget::new("work '名;echo", Some(Socket::Named("peer 'socket".into())));
        let loc = RepoLoc::remote(
            RemoteHost::new("test", "test.example"),
            "/unused".into(),
            "/control-count".into(),
            None,
        );
        let cmd = attached_tmux_clients_command(&loc, &target).unwrap();
        assert_eq!(cmd.get_program(), "ssh");
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            args.contains(&"ControlPath=/control-count"),
            cfg!(not(target_os = "windows"))
        );
        assert!(args.contains(&"BatchMode=yes"));
        let script = args.last().unwrap();
        assert!(script.contains(&ssh::sh_quote("=work '名;echo:")));
        assert!(script.contains(&ssh::sh_quote("peer 'socket")));
        assert!(script.ends_with("'#{session_name}:#{session_attached}'"));
    }

    #[test]
    fn attached_count_refuses_windows_remote_hosts() {
        let mut host = RemoteHost::new("test", "test.example");
        host.os = RemoteOs::Windows;
        let loc = RepoLoc::remote(host, "C:/unused".into(), "/control-count".into(), None);
        let target = SessionTarget::new("work", Some(Socket::Private));
        assert!(attached_tmux_clients_command(&loc, &target).is_err());
    }

    #[test]
    fn attached_count_isolated_remote_query_has_no_legacy_socket_probe() {
        let target = SessionTarget::new("work", Some(Socket::Default))
            .for_profile(Some(Path::new("/isolated-count")));
        let loc = RepoLoc::remote(
            RemoteHost::new("test", "test.example"),
            "/unused".into(),
            "/control-count".into(),
            None,
        );
        let cmd = attached_tmux_clients_command(&loc, &target).unwrap();
        let args: Vec<_> = cmd.get_args().collect();
        let script = args.last().unwrap().to_str().unwrap();
        let socket_args = target.socket.as_ref().unwrap().args();
        assert!(script.contains(&socket_args[1]));
        assert!(!script.contains("has-session"));
    }
}

/// Run `tmux <args>` on the server holding `session`, where its project's sessions
/// live: on this machine, or on its SSH host (reusing the host's ControlMaster).
/// For [`TMUX_INPUT_DEADLINE`] at most once connected, then the command is ended. `Ok(None)`
/// if tmux can't be run or its host can't be reached, and for a Windows host, which has none.
fn tmux_at(
    loc: &RepoLoc,
    session: &SessionTarget,
    args: &[String],
) -> Result<Option<std::process::Output>, TmuxUnanswered> {
    let deadline = Instant::now() + time_to_connect(loc) + TMUX_INPUT_DEADLINE;
    let cmd = BoundedTmux::find(loc, session, deadline, &GitEnv::production())
        .and_then(|tmux| tmux.command(args));
    let left = deadline.saturating_duration_since(Instant::now());
    let Ok(cmd) = cmd else {
        return if left.is_zero() {
            Err(TmuxUnanswered)
        } else {
            Ok(None)
        };
    };
    match run_tmux_input(cmd, None, matches!(loc, RepoLoc::Remote(_)), left) {
        Ok(out) => Ok(Some(out)),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Err(TmuxUnanswered),
        Err(_) => Ok(None),
    }
}

/// tmux didn't answer in time, and the command was ended. What the session holds isn't
/// known then, unlike when tmux can't be run or its host can't be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TmuxUnanswered;

impl std::fmt::Display for TmuxUnanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("tmux didn't answer in time")
    }
}

impl std::error::Error for TmuxUnanswered {}

/// How long the ssh of a command may take to connect before the command itself begins. The
/// connection that muxel's commands share is closed after a minute without one, also while
/// the panes on that host stay connected over theirs.
fn time_to_connect(loc: &RepoLoc) -> Duration {
    match loc {
        RepoLoc::Remote(c) if !shared_connection_is_up(&c.control_path) => {
            let limit = ssh::connect_timeout(&c.host);
            limit.unwrap_or(LONGEST_CONNECT).min(LONGEST_CONNECT)
        }
        _ => Duration::ZERO,
    }
}

/// With [`TMUX_INPUT_DEADLINE`] on top, one unanswered command still fits in the 90 seconds
/// that `ctl` waits, with a few to spare for the input box, which a `send` can wait for first.
/// A claim takes several commands, so all of it can take longer than that.
const LONGEST_CONNECT: Duration = Duration::from_secs(70);

/// Whether the ssh that holds the connection for others at `control_path` runs. The file it
/// leaves behind when it is killed takes no connection. One that hangs can keep whoever asks
/// waiting for good, so this gives it a second.
#[cfg(unix)]
fn shared_connection_is_up(control_path: &str) -> bool {
    let path = control_path.to_owned();
    let (up, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = up.send(std::os::unix::net::UnixStream::connect(path).is_ok());
    });
    answer.recv_timeout(Duration::from_secs(1)) == Ok(true)
}

/// ssh on Windows can't share a connection. Every command makes its own.
#[cfg(not(unix))]
fn shared_connection_is_up(_control_path: &str) -> bool {
    false
}

/// How long one outside-control tmux command may take before it counts as
/// unanswered.
const TMUX_INPUT_DEADLINE: Duration = Duration::from_secs(10);

const TMUX_TASK_PROBE_DEADLINE: Duration = Duration::from_secs(1);

pub(crate) fn publish_tmux_task_launch(socket: &str, args: &[String]) -> bool {
    let mut cmd = command("tmux");
    muxel_terminal::sanitize_appimage_command_env(&mut cmd);
    cmd.args(["-S", socket])
        .args(args)
        .env_remove(muxel_core::control::TASK_LAUNCH_TOKEN_ENV);
    run_tmux_input(cmd, None, false, TMUX_TASK_PROBE_DEADLINE).is_ok_and(|out| out.status.success())
}

pub(crate) fn tmux_task_target(
    session: SessionTarget,
    env: &[(String, String)],
    cwd: Option<String>,
    needs_save: bool,
) -> muxel_terminal::TmuxTaskTarget {
    muxel_terminal::TmuxTaskTarget {
        session,
        env: env
            .iter()
            .filter(|(key, _)| {
                key.eq_ignore_ascii_case("TMUX") || key.eq_ignore_ascii_case("TMUX_TMPDIR")
            })
            .cloned()
            .collect(),
        cwd,
        needs_save: needs_save.into(),
    }
}

fn tmux_task_probe_command(target: &muxel_terminal::TmuxTaskTarget) -> Option<Command> {
    let mut cmd = tmux_on(target.session.socket.as_ref()?);
    // The PTY builder cleans the inherited AppImage environment before
    // applying the preset. Follow the same order for the receipt lookup.
    muxel_terminal::sanitize_appimage_command_env(&mut cmd);
    cmd.envs(target.env.iter().map(|(key, value)| (key, value)))
        .args(muxel_core::tmux::task_launch::observation_args(
            &target.session.name,
        ))
        .env_remove(muxel_core::control::TASK_LAUNCH_TOKEN_ENV);
    if let Some(cwd) = &target.cwd {
        cmd.current_dir(cwd);
    }
    Some(cmd)
}

pub(crate) fn observe_tmux_task_launch(target: &muxel_terminal::TmuxTaskTarget) -> Option<String> {
    let cmd = tmux_task_probe_command(target)?;
    let out = run_tmux_input(cmd, None, false, TMUX_TASK_PROBE_DEADLINE).ok()?;
    if out.status.success() {
        String::from_utf8(out.stdout).ok()
    } else {
        None
    }
}

/// One outside-control input command (`muxel_terminal::TmuxInputRoute`) on the
/// local tmux server `socket` a pane's client attached to, with `stdin` as its
/// standard input. Blocking and bounded.
pub fn run_local_tmux_input(
    socket: &Socket,
    args: &[String],
    stdin: Option<&[u8]>,
) -> std::io::Result<std::process::Output> {
    let mut cmd = tmux_on(socket.clone());
    cmd.args(args);
    run_tmux_input(cmd, stdin, false, TMUX_INPUT_DEADLINE)
}

/// The same on a remote pane's host, over the host's commands master, on the
/// server holding `session` (as the shared claim is read and written). The
/// input text travels on ssh's standard input, never in the command line.
pub fn run_remote_tmux_input(
    conn: &RemoteConn,
    session: &SessionTarget,
    args: &[String],
    stdin: Option<&[u8]>,
) -> std::io::Result<std::process::Output> {
    if conn.host.os.is_windows() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "a Windows host has no tmux",
        ));
    }
    let cmd = remote_ssh_command(conn, ssh::session_tmux_command(session, args));
    run_tmux_input(cmd, stdin, true, TMUX_INPUT_DEADLINE)
}

fn run_tmux_input(
    mut cmd: Command,
    stdin: Option<&[u8]>,
    over_ssh: bool,
    within: Duration,
) -> std::io::Result<std::process::Output> {
    use std::io::{Read, Write as _};
    use std::sync::mpsc::Receiver;
    // Each pipe is read on its own thread and collected within the one
    // deadline: a process the child left behind (a backgrounded ssh master,
    // say) can hold a pipe open after the child exits, and must not hold the
    // caller with it. A thread left reading ends when that pipe closes.
    fn drain(mut pipe: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = tx.send(bytes);
        });
        rx
    }
    let unanswered = || {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("no answer within {} seconds", within.as_secs_f32()),
        )
    };
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    // Written from its own thread, so a child that never reads can't hold this
    // one past the deadline. It ends when the child's end of the pipe closes,
    // and nothing waits for it.
    if let Some((data, mut pipe)) = stdin.zip(child.stdin.take()) {
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let deadline = Instant::now() + within;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            None => {
                // The whole process group on Unix (ssh under `sshpass` sits in
                // its own session on sshpass's pty and is hung up when sshpass
                // dies), the whole tree on Windows.
                kill_process_tree(&mut child);
                let _ = child.wait();
                return Err(unanswered());
            }
        }
    };
    let collect = |pipe: Option<Receiver<Vec<u8>>>| match pipe {
        Some(pipe) => pipe
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| unanswered()),
        None => Ok(Vec::new()),
    };
    let stdout = collect(stdout)?;
    let stderr = collect(stderr)?;
    // ssh exits 255 for its own failures, which can come after the remote
    // command ran.
    if over_ssh && status.code() == Some(255) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionAborted,
            format!("ssh failed: {}", String::from_utf8_lossy(&stderr).trim()),
        ));
    }
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// Run this muxel's own `ctl` command (`exe ctl <args>`), the way an outside
/// agent does — Settings → Outside control's Test.
pub fn run_muxel_ctl(exe: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    command(exe)
        .arg("ctl")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
}

/// The title of the agent's own pane in local `session` (`#{pane_title}`): what its
/// program last set with OSC 0/2. A tmux client forwards none of those titles
/// unless `set-titles` is on, which muxel turns on for Codex's sessions alone.
/// Blocking and bounded to two seconds; `None` when the session or server is
/// gone. Never `capture-pane`.
pub fn tmux_pane_title(socket: &Socket, session: &str) -> Option<String> {
    pane_title_from(tmux_on(socket), session)
}

fn pane_title_from(mut tmux: Command, session: &str) -> Option<String> {
    use std::io::Read as _;
    tmux.args(muxel_core::tmux::pane_title_args(session))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        tmux.process_group(0);
    }
    let mut child = tmux.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    status
        .success()
        .then(|| muxel_core::tmux::parse_pane_title(session, &out))
        .flatten()
}

/// Against a real tmux on a throwaway socket that no muxel profile uses.
/// Skipped where tmux isn't installed.
#[cfg(all(test, unix))]
pub(crate) mod pane_title_tests {
    use super::pane_title_from;
    use std::process::Command;
    use std::time::{Duration, Instant};

    pub(crate) struct Server(pub(crate) String);

    impl Server {
        pub(crate) fn tmux(&self) -> Command {
            let mut tmux = Command::new("tmux");
            tmux.args(["-L", &self.0, "-f", "/dev/null"])
                .env_remove("TMUX");
            tmux
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let socket = self
                .tmux()
                .args(["display-message", "-p", "#{socket_path}"])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
                .filter(|path| path.ends_with(&self.0));
            let _ = self.tmux().arg("kill-server").output();
            if let Some(socket) = socket {
                let _ = std::fs::remove_file(socket);
            }
        }
    }

    #[test]
    fn a_tmux_panes_program_title_is_read_without_set_titles() {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("tmux is not installed; skipping");
            return;
        }
        let server = Server(format!("mxltest-{}", uuid::Uuid::new_v4().simple()));
        let session = "muxel_title_12345678";
        let status = server
            .tmux()
            .args([
                "new-session",
                "-d",
                "-s",
                session,
                "-x",
                "80",
                "-y",
                "24",
                "--",
            ])
            .args([
                "sh",
                "-c",
                r"printf '\033]2;scratch | Ready\033\\'; sleep 30",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let title = pane_title_from(server.tmux(), session);
            if title.as_deref() == Some("scratch | Ready") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "pane title never arrived: {title:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        // The exact-match target never reads a namesake, and a missing
        // session or server is no title rather than a stale one.
        assert_eq!(pane_title_from(server.tmux(), "muxel_title_1234567"), None);
        let gone = Server(format!("mxltest-{}", uuid::Uuid::new_v4().simple()));
        assert_eq!(pane_title_from(gone.tmux(), session), None);
    }
}

/// A session named `café` keeps its name in every reply muxel reads, where no
/// UTF-8 locale is set: the real commands against a real tmux on a throwaway
/// socket. Skipped where tmux isn't installed.
#[cfg(all(test, unix))]
mod session_name_tests {
    use super::pane_title_tests::Server;
    use super::{
        RepoLoc, attached_tmux_clients_command, parse_attached_tmux_clients, run_tmux_output_until,
    };
    use muxel_core::ssh;
    use muxel_core::tmux::{SessionTarget, Socket};
    use std::process::{Command, Output};
    use std::time::{Duration, Instant};

    fn without_utf8(mut command: Command) -> Output {
        command.env("LC_ALL", "C").env_remove("TMUX");
        let out = run_tmux_output_until(command, Instant::now() + Duration::from_secs(10)).unwrap();
        assert!(out.status.success(), "{out:?}");
        out
    }

    fn on_a_host(script: String) -> Output {
        let mut sh = Command::new("sh");
        sh.args(["-c", &script]);
        without_utf8(sh)
    }

    #[test]
    fn an_accented_session_name_is_read_back_without_a_utf8_locale() {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("tmux is not installed; skipping");
            return;
        }
        let name = "café";
        let server = Server(format!("mxltest-{}", uuid::Uuid::new_v4().simple()));
        let started = server
            .tmux()
            .args(["-u", "new-session", "-d", "-s", name, "sleep 30"])
            .status()
            .unwrap();
        assert!(started.success());
        let socket = Socket::Named(server.0.clone());
        let sockets = std::slice::from_ref(&socket);

        let out = on_a_host(ssh::list_session_names_command_on(sockets));
        let listed = ssh::parse_session_listings_for_migration_on(
            &String::from_utf8_lossy(&out.stdout),
            sockets,
        )
        .unwrap();
        assert_eq!(listed[0].name, name, "before a pane attaches");

        let out = on_a_host(ssh::list_sessions_command_on(sockets));
        let listed =
            ssh::parse_session_listings_on(&String::from_utf8_lossy(&out.stdout), sockets).unwrap();
        assert_eq!(listed[0].name, name, "Import's list");

        let target = SessionTarget::new(name, Some(socket.clone()));
        let question = [
            "display-message",
            "-p",
            "-t",
            "=café:",
            "#{session_name}:#{session_attached}",
        ];
        let question = ssh::session_tmux_command(&target, &question.map(String::from));
        let here = attached_tmux_clients_command(&RepoLoc::Local("/unused".into()), &target);
        for out in [on_a_host(question), without_utf8(here.unwrap())] {
            let clients = parse_attached_tmux_clients(name, true, &out.stdout, &out.stderr);
            assert_eq!(clients.unwrap(), 0);
        }
    }
}

/// A dropped pane's reattach as its host runs it: the real command, by a real
/// shell, against a real tmux on a throwaway socket that no muxel profile uses.
/// Skipped where tmux isn't installed.
#[cfg(all(test, unix))]
mod reattach_tests {
    use muxel_core::RemoteHost;
    use muxel_core::ssh::{
        PANE_UNLISTED_EXIT, PANE_WORKTREE_GONE_EXIT, PaneListing, SshSpec, ssh_reattach_args,
        ssh_worktree_args,
    };
    use muxel_core::tmux::Socket;
    use muxel_terminal::{CommandSpec, PtyChunk, TerminalSession};
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    const SESSION: &str = "muxel_reattach_12345678";

    struct Host {
        socket: String,
        root: PathBuf,
    }

    fn wait(failure: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done() {
            assert!(Instant::now() < deadline, "{failure}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// How a reattach ended.
    #[derive(Debug, PartialEq)]
    enum Reattached {
        /// The client is on the session.
        Attached,
        Exited(Option<i32>),
    }

    impl Host {
        fn new() -> Self {
            let id = Uuid::new_v4().simple().to_string();
            let root = std::env::temp_dir().join(format!("muxel reattach's {id}"));
            std::fs::create_dir_all(root.join(".muxel")).unwrap();
            Self {
                socket: format!("mxltest-{id}"),
                root,
            }
        }

        fn tmux(&self, args: &[&str]) -> std::process::Output {
            Command::new("tmux")
                .args(["-L", &self.socket, "-f", "/dev/null"])
                .args(args)
                .env_remove("TMUX")
                .output()
                .unwrap()
        }

        fn has_session(&self) -> bool {
            self.tmux(&["has-session", "-t", &format!("={SESSION}")])
                .status
                .success()
        }

        fn layout(&self) -> PathBuf {
            self.root.join(".muxel").join("workspace.json")
        }

        fn reattach(&self, pane: Uuid) -> Reattached {
            let layout = super::remote_layout_abs(self.root.to_str().unwrap());
            let listing = PaneListing {
                layout: &layout,
                pane,
            };
            self.attach(|spec| ssh_reattach_args(spec, &listing))
        }

        /// Run a pane's command until its client attaches or gives up, then hang the
        /// client up, as a dropped connection does.
        fn attach(&self, args: impl Fn(&SshSpec) -> Vec<String>) -> Reattached {
            let remote = RemoteHost::new("fixture", "unused.invalid");
            let root = self.root.to_str().unwrap();
            let args = args(&SshSpec {
                host: &remote,
                control_path: "/unused",
                remote_cwd: Some(root),
                program: None,
                args: &[],
                use_tmux: true,
                tmux_session: Some(SESSION),
                tmux_socket: Some(Socket::Named(self.socket.clone())),
                tmux_client_tag: Some("ab12"),
            });
            let command = args.last().unwrap().clone();
            let mut spec = CommandSpec::program("sh", vec!["-c".into(), command]);
            spec.env_remove.push("TMUX".into());
            // Not the developer's own tmux settings and shell startup files.
            spec.env.push(("HOME".into(), root.into()));
            spec.env.push(("SHELL".into(), "/bin/sh".into()));
            let (client, output) = TerminalSession::spawn(spec, 80, 24).unwrap();
            let mut exited = None;
            wait("the reattach never settled", || {
                while let Ok(chunk) = output.try_recv() {
                    if let PtyChunk::Exit { code, .. } = chunk {
                        exited = Some(code);
                    }
                }
                exited.is_some() || self.has_client()
            });
            if let Some(code) = exited {
                return Reattached::Exited(code);
            }
            client.kill();
            // Or the next reattach could take this client for its own.
            wait("the client never left", || !self.has_client());
            Reattached::Attached
        }

        fn has_client(&self) -> bool {
            let clients = self.tmux(&["list-clients", "-t", &format!("={SESSION}")]);
            clients.status.success() && !clients.stdout.is_empty()
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            let out = self.tmux(&["display-message", "-p", "#{socket_path}"]);
            let socket = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
            self.tmux(&["kill-server"]);
            if socket.ends_with(&self.socket) {
                let _ = std::fs::remove_file(socket);
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_reattach_brings_back_a_lost_session_but_not_a_closed_one() {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("tmux is not installed; skipping");
            return;
        }
        let host = Host::new();
        let pane = Uuid::new_v4();
        let lists = |id: String| format!("{{\"instances\":[{{\"id\":\"{id}\"}}]}}");
        let refused = Reattached::Exited(Some(PANE_UNLISTED_EXIT));

        // Closed on another machine: its session is gone and the layout has moved on.
        std::fs::write(host.layout(), lists(Uuid::new_v4().to_string())).unwrap();
        assert_eq!(host.reattach(pane), refused);
        assert!(!host.has_session(), "a closed agent was started again");

        // A host that rebooted lost the session too, but still lists the pane. The
        // iOS app writes ids in capitals.
        std::fs::write(host.layout(), lists(pane.to_string().to_uppercase())).unwrap();
        assert_eq!(host.reattach(pane), Reattached::Attached);
        assert!(host.has_session());

        // A session still running is always attached, whatever the layout says.
        std::fs::write(host.layout(), lists(Uuid::new_v4().to_string())).unwrap();
        assert_eq!(host.reattach(pane), Reattached::Attached);

        // Then it is closed, and stays closed.
        host.tmux(&["kill-session", "-t", &format!("={SESSION}")]);
        assert_eq!(host.reattach(pane), refused);
        assert!(!host.has_session(), "a closed agent was started again");

        // With no layout to go by, the session is all there is.
        std::fs::remove_file(host.layout()).unwrap();
        assert_eq!(host.reattach(pane), Reattached::Attached);

        // An agent that still runs is reached, though its worktree is gone. Then it ends,
        // and isn't started again in an empty folder.
        let attach = || host.attach(|spec| ssh_worktree_args(spec, None));
        assert_eq!(attach(), Reattached::Attached);
        host.tmux(&["kill-session", "-t", &format!("={SESSION}")]);
        let gone = Reattached::Exited(Some(PANE_WORKTREE_GONE_EXIT));
        assert_eq!(attach(), gone);
        assert!(!host.has_session());
    }
}

/// A tmux session's user option (`@name`), wherever the session lives. `None`
/// when it is unset, the session is gone, or tmux couldn't be reached.
pub fn tmux_option(
    loc: &RepoLoc,
    session: &SessionTarget,
    option: &str,
) -> Result<Option<String>, TmuxUnanswered> {
    let args = muxel_core::tmux::show_option_args(&session.name, option);
    Ok(tmux_at(loc, session, &args)?.and_then(|out| option_value(&out)))
}

/// A `show-options -qv` reply's value: `None` when the option is unset or the
/// command failed.
fn option_value(out: &std::process::Output) -> Option<String> {
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !value.is_empty()).then_some(value)
}

/// How `session`'s tmux server can publish a claim. Probed once per host and
/// remembered for this process; a probe that can't run is not remembered, and
/// the conditional write it falls back to fails the same way an unreachable
/// tmux always has, leaving the send unclaimed. One that isn't answered is an error.
pub fn tmux_claim_write(
    loc: &RepoLoc,
    session: &SessionTarget,
) -> Result<ClaimWrite, TmuxUnanswered> {
    static HOSTS: std::sync::OnceLock<Mutex<HashMap<String, ClaimWrite>>> =
        std::sync::OnceLock::new();
    claim_write_cached(HOSTS.get_or_init(Default::default), tmux_host(loc), || {
        let probe = muxel_core::tmux::match_format_probe_args(&session.name);
        let out = tmux_at(loc, session, &probe)?.filter(|out| out.status.success());
        Ok(out.map(|out| {
            muxel_core::tmux::claim_write_from_probe(&String::from_utf8_lossy(&out.stdout))
        }))
    })
}

/// The machine whose tmux runs `loc`'s sessions. Local panes all use this
/// machine's tmux; a remote one is the SSH login's.
fn tmux_host(loc: &RepoLoc) -> String {
    match loc {
        RepoLoc::Local(_) => "local".into(),
        RepoLoc::Remote(c) => format!(
            "ssh:{}@{}:{}",
            c.host.user,
            c.host.hostname,
            c.host.port.unwrap_or(22)
        ),
    }
}

fn claim_write_cached(
    hosts: &Mutex<HashMap<String, ClaimWrite>>,
    host: String,
    probe: impl FnOnce() -> Result<Option<ClaimWrite>, TmuxUnanswered>,
) -> Result<ClaimWrite, TmuxUnanswered> {
    if let Some(known) = hosts.lock().unwrap_or_else(|e| e.into_inner()).get(&host) {
        return Ok(*known);
    }
    // No lock across the probe: it may wait on SSH. Racing first probes of
    // one host learn the same answer.
    let Some(found) = probe()? else {
        return Ok(ClaimWrite::Conditional);
    };
    hosts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(host, found);
    Ok(found)
}

/// Publish a claim through one tmux server command, conditionally where the
/// server can compare it with the pre-paste observation. A false `if-shell`
/// branch exits cleanly; the caller reads the option back to learn whether its
/// nonce won. One that fails with [`TmuxUnanswered`] may have been published.
pub fn set_tmux_claim(
    loc: &RepoLoc,
    session: &SessionTarget,
    option: &str,
    write: ClaimWrite,
    expected_pattern: Option<&str>,
    value: &str,
) -> Result<()> {
    let args = claim_write_args(session, option, write, expected_pattern, value)?;
    let Some(out) = tmux_at(loc, session, &args)? else {
        bail!("tmux isn't reachable for session “{session}”");
    };
    if !out.status.success() {
        bail!(
            "tmux claim set-option failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn claim_write_args(
    session: &SessionTarget,
    option: &str,
    write: ClaimWrite,
    expected_pattern: Option<&str>,
    value: &str,
) -> Result<Vec<String>> {
    muxel_core::tmux::claim_write_args(&session.name, option, write, expected_pattern, value)
        .ok_or_else(|| anyhow::anyhow!("can't quote the tmux claim safely"))
}

/// Publish a forced send's claim between its paste and Enter, then read it
/// back. Both commands share one two-second deadline, as claim cleanup does,
/// so an SSH stall withholds Enter within that bound rather than holding the
/// pasted prompt for the connect timeout. Returns the value read back.
pub fn publish_tmux_claim_bounded(
    loc: &RepoLoc,
    session: &SessionTarget,
    option: &str,
    write: ClaimWrite,
    expected_pattern: Option<&str>,
    value: &str,
) -> Result<Option<String>> {
    let deadline = Instant::now() + CLAIM_COMMAND_BOUND;
    let lifecycle = GitEnv::production();
    let args = claim_write_args(session, option, write, expected_pattern, value)?;
    let target = BoundedTmux::find(loc, session, deadline, &lifecycle)?;
    let show = muxel_core::tmux::show_option_args(&target.session.name, option);
    publish_claim_until(
        target.command(&args)?,
        || target.command(&show),
        deadline,
        &lifecycle,
    )
}

/// [`publish_tmux_claim_bounded`] for prepared commands: `read` runs only after
/// `write` succeeds, and both stop at `deadline`.
fn publish_claim_until(
    write: Command,
    read: impl FnOnce() -> Result<Command>,
    deadline: Instant,
    lifecycle: &GitEnv,
) -> Result<Option<String>> {
    run_claim_command(write, deadline, lifecycle)?;
    let out = run_tmux_output_with(read()?, deadline, lifecycle)?;
    Ok(option_value(&out))
}

/// Replace an unreadable or uncomparable claim only if its raw bytes have not
/// changed. A unique temporary option holds the expected value outside the
/// command string, where arbitrary option bytes cannot become tmux syntax. If tmux
/// stops answering, that option can stay. Nothing reads it, and it goes with the session.
pub fn normalize_tmux_option_if_raw(
    loc: &RepoLoc,
    session: &SessionTarget,
    option: &str,
    raw: &str,
    normalized: &str,
) -> Result<()> {
    let temp = format!("@muxel-ctl-expected-{}", uuid::Uuid::new_v4().simple());
    let set = muxel_core::tmux::set_option_args(&session.name, &temp, raw);
    let Some(set_out) = tmux_at(loc, session, &set)? else {
        bail!("tmux isn't reachable for session “{session}”");
    };
    if !set_out.status.success() {
        bail!(
            "tmux could not prepare claim repair: {}",
            String::from_utf8_lossy(&set_out.stderr).trim()
        );
    }
    let update =
        muxel_core::tmux::set_option_if_option_args(&session.name, option, &temp, normalized)
            .ok_or_else(|| anyhow::anyhow!("can't prepare conditional tmux claim repair safely"))?;
    let updated = tmux_at(loc, session, &update);
    let cleanup = vec![
        "set-option".to_string(),
        "-qu".to_string(),
        "-t".to_string(),
        format!("={}:", session.name),
        temp,
    ];
    if !matches!(tmux_at(loc, session, &cleanup), Ok(Some(out)) if out.status.success()) {
        log::warn!("muxel ctl: couldn't clean temporary claim comparison option for {session}");
    }
    let Some(out) = updated? else {
        bail!("tmux isn't reachable for session “{session}” during claim repair");
    };
    if !out.status.success() {
        bail!(
            "tmux conditional claim repair failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Restore the displaced claim after a pre-paste refusal with the same bounded
/// conditional command used by claim cleanup.
pub fn restore_tmux_option_if(
    loc: &RepoLoc,
    session: &SessionTarget,
    option: &str,
    pattern: &str,
    value: &str,
) -> Result<()> {
    let args = muxel_core::tmux::set_option_if_args(&session.name, option, Some(pattern), value)
        .ok_or_else(|| anyhow::anyhow!("can't quote tmux claim restoration safely"))?;
    run_bounded_tmux_claim_command(loc, session, args)
}

/// Give claim cleanup two seconds before terminating its command.
pub fn unset_tmux_option_if(
    loc: &RepoLoc,
    session: &SessionTarget,
    option: &str,
    pattern: &str,
) -> Result<()> {
    let args = muxel_core::tmux::unset_option_if_args(&session.name, option, pattern)
        .ok_or_else(|| anyhow::anyhow!("can't quote tmux claim cleanup safely"))?;
    run_bounded_tmux_claim_command(loc, session, args)
}

/// How long a claim command may run where it can hold up typing: cleanup and
/// restore after a send, and a forced send's publish between paste and Enter.
const CLAIM_COMMAND_BOUND: Duration = Duration::from_secs(2);

fn run_bounded_tmux_claim_command(
    loc: &RepoLoc,
    session: &SessionTarget,
    args: Vec<String>,
) -> Result<()> {
    let deadline = Instant::now() + CLAIM_COMMAND_BOUND;
    let lifecycle = GitEnv::production();
    let cmd = BoundedTmux::find(loc, session, deadline, &lifecycle)?.command(&args)?;
    run_claim_command(cmd, deadline, &lifecycle)
}

/// Where bounded claim commands run: a local socket found within the
/// deadline, or the session's SSH host.
struct BoundedTmux<'a> {
    loc: &'a RepoLoc,
    session: SessionTarget,
    socket: Option<Socket>,
}

impl<'a> BoundedTmux<'a> {
    fn find(
        loc: &'a RepoLoc,
        session: &SessionTarget,
        deadline: Instant,
        lifecycle: &GitEnv,
    ) -> Result<Self> {
        let session = profile_tmux_target(session);
        let socket = match loc {
            RepoLoc::Local(_) => Some(bounded_tmux_socket(
                &session,
                deadline,
                lifecycle,
                |socket| {
                    let mut cmd = tmux_on(socket);
                    cmd.args(muxel_core::tmux::has_session_args(&session.name));
                    cmd
                },
            )?),
            RepoLoc::Remote(_) => None,
        };
        Ok(Self {
            loc,
            session,
            socket,
        })
    }

    fn command(&self, args: &[String]) -> Result<Command> {
        match &self.socket {
            Some(socket) => {
                let mut cmd = tmux_on(socket);
                cmd.args(args);
                Ok(cmd)
            }
            None => match self.loc {
                RepoLoc::Remote(c) if !c.host.os.is_windows() => {
                    let args = ssh::session_tmux_command(&self.session, args);
                    Ok(remote_ssh_command(c, args))
                }
                _ => bail!("tmux is unavailable"),
            },
        }
    }
}

fn bounded_tmux_socket(
    session: &SessionTarget,
    deadline: Instant,
    lifecycle: &GitEnv,
    mut probe: impl FnMut(Socket) -> Command,
) -> Result<Socket> {
    if let Some(socket) = &session.socket {
        return Ok(socket.clone());
    }
    Socket::try_locate(|socket| {
        let status = run_tmux_until(probe(socket), deadline, lifecycle)?
            .ok_or_else(|| anyhow::anyhow!("tmux socket discovery timed out"))?;
        Ok(status.success())
    })
}

fn run_claim_command(cmd: Command, deadline: Instant, lifecycle: &GitEnv) -> Result<()> {
    match run_tmux_until(cmd, deadline, lifecycle)? {
        Some(status) if status.success() => Ok(()),
        Some(status) => bail!("tmux claim command failed: {status}"),
        None => bail!("tmux claim command timed out"),
    }
}

fn run_tmux_until(
    mut cmd: Command,
    deadline: Instant,
    lifecycle: &GitEnv,
) -> Result<Option<ExitStatus>> {
    if Instant::now() >= deadline {
        return Ok(None);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let child = lifecycle.spawn(&mut cmd).context("starting tmux command")?;
    let (child, status) = lifecycle.wait_until(child, deadline);
    lifecycle.reap(child);
    Ok(status)
}

/// Resolve a local close's owner so the caller can save it before teardown.
/// Run on a background executor, sharing its deadline with the later kill.
pub fn resolve_local_tmux_close(
    session: &SessionTarget,
    deadline: Instant,
) -> Result<SessionTarget> {
    let session = profile_tmux_target(session);
    resolve_tmux_owner_with(&session, |socket| {
        local_tmux_has_session_confirmed(socket, &session.name, deadline)
    })
}

/// Close a local tmux session on its recorded or confirmed legacy owner.
/// Discovery, kill and absence confirmation share one deadline. Every child is
/// supervised and reaped by the bounded runner; failure never authorizes a kill
/// on another server or a migration to it. Run only on a background executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalTmuxClose {
    Gone,
    Preserved,
}

pub fn close_local_tmux(
    session: &SessionTarget,
    token: uuid::Uuid,
    initialize: bool,
    deadline: Instant,
) -> Result<LocalTmuxClose> {
    let session = profile_tmux_target(session);
    let socket = session
        .socket
        .as_ref()
        .context("tmux close owner is unknown")?;
    if initialize {
        let mut cmd = tmux_on(socket);
        cmd.args(muxel_core::tmux::set_option_args(
            &session.name,
            muxel_core::tmux::LOCAL_CLOSE_GENERATION_OPTION,
            &token.to_string(),
        ));
        let out = run_tmux_output_until(cmd, deadline)?;
        if !out.status.success() {
            if !local_tmux_has_session_confirmed(socket, &session.name, deadline)? {
                return Ok(LocalTmuxClose::Gone);
            }
            bail!(
                "couldn't bind tmux close generation: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    let id = std::cell::RefCell::new(None::<String>);
    close_local_tmux_with(
        &session,
        deadline,
        |socket, deadline| {
            let Some((observed_id, observed_token)) =
                local_close_generation(socket, &session.name, deadline)?
            else {
                return Ok(false);
            };
            if observed_token != Some(token) {
                return Ok(false);
            }
            let mut expected = id.borrow_mut();
            if let Some(expected) = expected.as_ref() {
                Ok(*expected == observed_id)
            } else {
                *expected = Some(observed_id);
                Ok(true)
            }
        },
        |owner, deadline| {
            let socket = owner
                .socket
                .as_ref()
                .context("tmux close owner is unknown")?;
            let mut cmd = tmux_on(socket);
            let id = id.borrow();
            let args = muxel_core::tmux::kill_local_generation_args(
                &owner.name,
                id.as_deref().context("tmux generation was not observed")?,
                token,
            )
            .context("invalid tmux session id")?;
            cmd.args(args);
            // The server compares the token and id again in the same command
            // queue as kill-session. A peer restart cannot transfer the kill.
            run_tmux_output_until(cmd, deadline)?;
            Ok(())
        },
    )?;
    if local_tmux_has_session_confirmed(socket, &session.name, deadline)? {
        Ok(LocalTmuxClose::Preserved)
    } else {
        Ok(LocalTmuxClose::Gone)
    }
}

fn local_close_generation(
    socket: &Socket,
    session: &str,
    deadline: Instant,
) -> Result<Option<(String, Option<uuid::Uuid>)>> {
    let mut cmd = tmux_on(socket);
    cmd.args([
        "display-message".to_string(),
        "-p".into(),
        "-t".into(),
        format!("={session}:"),
        // Parse from the right, so the session name cannot change the id/token
        // boundaries.
        format!(
            "#{{session_name}}:#{{session_id}}:#{{{}}}",
            muxel_core::tmux::LOCAL_CLOSE_GENERATION_OPTION
        ),
    ]);
    let out = run_tmux_output_until(cmd, deadline)?;
    if out.status.success() {
        let text = String::from_utf8(out.stdout).context("tmux generation is not UTF-8")?;
        let line = text.strip_suffix('\n').unwrap_or(&text);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some((prefix, token)) = line.rsplit_once(':')
            && let Some((name, id)) = prefix.rsplit_once(':')
            && name == session
            && id.strip_prefix('$').is_some_and(|digits| {
                !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
            })
        {
            return Ok(Some((id.into(), uuid::Uuid::parse_str(token).ok())));
        }
    }
    // display-message may succeed without a target. An invalid response is
    // never proof of absence; only has-session can confirm that.
    if !local_tmux_has_session_confirmed(socket, session, deadline)? {
        return Ok(None);
    }
    bail!("couldn't read the generation of tmux session “{session}”")
}

fn close_local_tmux_with(
    session: &SessionTarget,
    deadline: Instant,
    mut probe: impl FnMut(&Socket, Instant) -> Result<bool>,
    kill: impl FnOnce(&SessionTarget, Instant) -> Result<()>,
) -> Result<()> {
    let owner = resolve_tmux_owner_with(session, |socket| probe(socket, deadline))?;
    let socket = owner
        .socket
        .as_ref()
        .context("tmux close owner is unknown")?;
    if !probe(socket, deadline)? {
        return Ok(());
    }
    kill(&owner, deadline)?;
    let socket = owner
        .socket
        .as_ref()
        .context("tmux close owner is unknown")?;
    if probe(socket, deadline)? {
        bail!("tmux session “{owner}” is still running");
    }
    Ok(())
}

/// Restart requires a confirmed teardown; a failed kill must never turn into a
/// silent create-or-attach of the old process.
pub fn kill_tmux_session_confirmed(
    session: &SessionTarget,
    deadline: Instant,
) -> Result<SessionTarget> {
    let session = profile_tmux_target(session);
    let socket = session
        .socket
        .as_ref()
        .context("resolve the tmux owner before restart")?;
    let mut cmd = tmux_on(socket);
    cmd.args(muxel_core::tmux::kill_session_args(&session.name));
    kill_tmux_session_confirmed_with(
        &session,
        || kill_session_reply(cmd, deadline),
        |socket| local_tmux_has_session_confirmed(socket, &session.name, deadline),
    )
}

/// [`kill_tmux_session_confirmed`] on `kill` and `probe` (an exact-name
/// `has-session` on one server), for `session` with a resolved owner.
///
/// With no tmux to run ([`tmux_missing`]) nothing runs that muxel could stop or
/// attach to, so the restart goes on, but on the recorded owner: no probe
/// answered, so nothing says a move off Default is safe.
fn kill_tmux_session_confirmed_with(
    session: &SessionTarget,
    kill: impl FnOnce() -> Result<()>,
    mut probe: impl FnMut(&Socket) -> Result<bool>,
) -> Result<SessionTarget> {
    let owner = session
        .socket
        .as_ref()
        .context("resolve the tmux owner before restart")?;
    kill()?;
    let next = probe(owner).and_then(|running| {
        if running {
            bail!("tmux session “{session}” is still running");
        }
        confirmed_tmux_respawn_target(session, |other| {
            if other == owner {
                Ok(false) // The owned session was just confirmed gone.
            } else {
                probe(other)
            }
        })
    });
    match next {
        Err(error) if tmux_missing(&error) => Ok(session.clone()),
        next => next,
    }
}

/// Run a prepared `kill-session` within `deadline`. Its exit status says nothing
/// (a session already gone fails too); the caller confirms the session is gone.
/// No tmux to run means no session muxel could stop.
fn kill_session_reply(cmd: Command, deadline: Instant) -> Result<()> {
    match run_tmux_until(cmd, deadline, &GitEnv::production()) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => bail!("tmux restart timed out"),
        Err(error) if tmux_missing(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

/// The tmux half of restarting a local pane: resolve the owner of its recorded
/// `session`, record it through `save_owner` before anything is stopped, kill
/// and confirm it, and pick the server its next session starts on. Returns that
/// owner and the next target, for the caller to save before relaunching.
pub fn restart_local_tmux(
    session: &SessionTarget,
    deadline: Instant,
    save_owner: impl FnOnce(&SessionTarget) -> Result<()>,
) -> Result<(SessionTarget, SessionTarget)> {
    let session = profile_tmux_target(session);
    restart_local_tmux_with(
        &session,
        |socket| local_tmux_has_session_confirmed(socket, &session.name, deadline),
        save_owner,
        |owner| kill_tmux_session_confirmed(owner, deadline),
    )
}

/// [`restart_local_tmux`] on `probe` (an exact-name `has-session` on one server)
/// and `kill` ([`kill_tmux_session_confirmed`]).
///
/// A pane on Default whose name `mxl` already holds can't start a session after
/// the kill (see [`SessionTarget::for_respawn`]), so that is checked first and
/// its agent is left running: killed, it would leave the pane with nothing.
///
/// With no tmux to run ([`tmux_missing`]) before anything is saved, nothing is
/// stopped or saved and the pane relaunches on its recorded binding, which
/// fails as it always did without tmux.
fn restart_local_tmux_with(
    session: &SessionTarget,
    mut probe: impl FnMut(&Socket) -> Result<bool>,
    save_owner: impl FnOnce(&SessionTarget) -> Result<()>,
    kill: impl FnOnce(&SessionTarget) -> Result<SessionTarget>,
) -> Result<(SessionTarget, SessionTarget)> {
    let checked = resolve_tmux_owner_with(session, &mut probe).and_then(|owner| {
        confirmed_tmux_respawn_target(&owner, |socket| {
            if socket == &Socket::Default {
                Ok(false) // As it will be once killed.
            } else {
                probe(socket)
            }
        })?;
        Ok(owner)
    });
    let owner = match checked {
        Err(error) if tmux_missing(&error) => return Ok((session.clone(), session.clone())),
        owner => owner?,
    };
    save_owner(&owner)?;
    let next = kill(&owner)?;
    Ok((owner, next))
}

/// Restart a pinned remote owner. `begin_command` admits each kill and the
/// subsequent migration/verification phase immediately before command planning.
/// Its returned guard stays alive through that phase's I/O, so cancellation can
/// refuse new work while the caller waits for already-admitted work to drain.
pub fn restart_remote_tmux<G>(
    loc: &RepoLoc,
    session: &SessionTarget,
    instance: uuid::Uuid,
    deadline: Instant,
    begin_command: impl FnMut() -> Option<G>,
) -> Result<SessionTarget> {
    let RepoLoc::Remote(conn) = loc else {
        bail!("not a remote project")
    };
    let session = profile_tmux_target(session);
    if session.socket.is_none() {
        bail!("resolve and save the tmux owner before restart")
    }
    if session.socket == Some(Socket::Default) {
        // As a local restart does: a namesake on `mxl` would stop the restart only
        // after the kill, with nothing started in the agent's place.
        let (target, sockets) = tmux_launch_inventory(&session, local_tmux_root().as_deref());
        let rows = ssh::parse_session_listings_for_migration_on(
            &remote_session_names(conn, &sockets, deadline)?,
            &sockets,
        )
        .context("couldn't confirm the tmux servers queried")?;
        confirmed_tmux_respawn_target(&target, |socket| {
            Ok(socket != &Socket::Default
                && rows
                    .iter()
                    .any(|row| &row.socket == socket && row.name == target.name))
        })?;
    }
    guarded_remote_restart(
        begin_command,
        || {
            let cmd = remote_ssh_command(conn, ssh::kill_and_confirm_command(&session));
            let out = run_tmux_output_until(cmd, deadline)?;
            confirmed_remote_kill(&out, &session, &conn.host.name)
        },
        || {
            if session.socket == Some(Socket::Default) {
                remote_tmux_launch_target(loc, &session, instance, true, deadline)
            } else {
                let rows = ssh::parse_session_listings_for_migration_on(
                    &remote_session_names(conn, session.socket.as_slice(), deadline)?,
                    session.socket.as_slice(),
                )
                .context("couldn't confirm the tmux session's owner")?;
                if rows.iter().any(|row| row.name == session.name) {
                    bail!("tmux session “{session}” is still running");
                }
                Ok(session.clone())
            }
        },
    )
}

fn guarded_remote_restart<G>(
    mut begin_command: impl FnMut() -> Option<G>,
    kill: impl FnOnce() -> Result<()>,
    next_target: impl FnOnce() -> Result<SessionTarget>,
) -> Result<SessionTarget> {
    {
        let _command = begin_command().context("remote restart was cancelled before kill")?;
        kill()?;
    }
    let _command = begin_command().context("remote restart was cancelled before migration")?;
    next_target()
}

/// Resolve a legacy close without mutating either server. The caller must save
/// this owner before its first kill and retain it across failures and retries.
pub fn resolve_remote_tmux_close(
    host: &RemoteHost,
    control_path: &str,
    password: Option<&str>,
    closed: &muxel_core::tmux::ClosedSession,
) -> Result<muxel_core::tmux::ClosedSession> {
    let mut closed = closed.clone();
    closed.socket = profile_tmux_target(&closed.target()).socket;
    if closed.socket.is_some() {
        return Ok(closed);
    }
    let sockets = local_tmux_sockets();
    let command = format!(
        "export LC_ALL=C; {}",
        ssh::list_session_names_command_on(&sockets)
    );
    let out = ssh_run(host, control_path, password, &command)?;
    if !out.status.success() {
        bail!("{}", remote_tmux_error(&out))
    }
    let sessions = ssh::parse_session_listings_for_migration_on(
        &String::from_utf8_lossy(&out.stdout),
        &sockets,
    )
    .ok_or_else(|| anyhow::anyhow!("couldn't determine the tmux session's server"))?;
    Ok(closed.resolve_owner(&sessions, profile_tmux_socket()))
}

/// Kill a tmux session on a remote host over SSH, and **confirm it is gone**
/// (over the host's commands master, which outlives any pane's connection).
///
/// `Ok(())` means the host answered and no longer has the session. An `Err` says
/// "could not confirm" — the session may well still be running — and the caller is
/// expected to try again rather than treat the teardown as finished. See
/// [`ssh::kill_and_confirm_command`] for why a bare `kill-session` can't answer
/// that question.
pub fn kill_remote_tmux(
    host: &RemoteHost,
    control_path: &str,
    password: Option<&str>,
    session: &SessionTarget,
) -> Result<()> {
    let session = profile_tmux_target(session);
    if session.socket.is_none() {
        bail!("resolve and save the tmux session owner before teardown");
    }
    let out = ssh_run(
        host,
        control_path,
        password,
        &ssh::kill_and_confirm_command(&session),
    )?;
    confirmed_remote_kill(&out, &session, &host.name)
}

/// What `host` answered to [`ssh::kill_and_confirm_command`].
fn confirmed_remote_kill(
    out: &std::process::Output,
    session: &SessionTarget,
    host: &str,
) -> Result<()> {
    match out.status.code() {
        Some(0) => Ok(()),
        Some(ssh::TMUX_STILL_ALIVE) => {
            bail!("tmux session “{session}” is still running on {host}")
        }
        _ => bail!("{}", remote_tmux_error(out)),
    }
}

/// Why a host couldn't say what runs in its tmux.
fn remote_tmux_error(out: &std::process::Output) -> String {
    if out.status.code() == Some(ssh::TMUX_MISSING) {
        return "tmux isn't on the host any more, but it has run there, so muxel can't tell \
                whether the session still does"
            .into();
    }
    ssh_error_message(out)
}

/// Give this machine's tmux clients for `sessions` on `host` the window size again
/// (see [`ssh::claim_window_sizes_command`]), in one ssh over the host's
/// ControlMaster. Only a failure to reach the host is an error: a client that never
/// recorded itself, or has since gone, simply has nothing to claim.
pub fn claim_tmux_window_sizes(
    host: &RemoteHost,
    control_path: &str,
    password: Option<&str>,
    sessions: &[SessionTarget],
    tag: &str,
) -> Result<()> {
    let sessions: Vec<SessionTarget> = sessions.iter().map(profile_tmux_target).collect();
    let out = ssh_run(
        host,
        control_path,
        password,
        &ssh::claim_window_sizes_command(&sessions, tag),
    )?;
    // ssh reports its own failures as 255; anything else is the command's answer.
    if out.status.code() == Some(255) {
        bail!("{}", ssh_error_message(&out));
    }
    Ok(())
}

/// Fire-and-forget kill of a remote tmux session, for quit-time cleanup: the
/// spawned ssh child (reusing the warm ControlMaster) outlives muxel, so
/// quitting is never blocked on the network. Errors are ignored.
pub fn kill_remote_tmux_detached(
    host: &RemoteHost,
    control_path: &str,
    password: Option<&str>,
    session: &SessionTarget,
) {
    let remote_cmd = ssh::kill_command(&profile_tmux_target(session));
    let mut argv = ssh::connection_args(host, control_path);
    if password.is_none() {
        argv.push("-o".into());
        argv.push("BatchMode=yes".into());
    }
    argv.push(ssh::target(host));
    argv.push("--".into());
    argv.push(remote_cmd);
    let mut cmd;
    if host.auth == SshAuth::Password {
        cmd = command("sshpass");
        cmd.arg("-e").arg("ssh").args(&argv);
        if let Some(pw) = password {
            cmd.env("SSHPASS", pw);
        }
    } else {
        cmd = command("ssh");
        cmd.args(&argv);
    }
    let _ = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Fire-and-forget kill of a local tmux session on its owner (quit-time cleanup).
pub fn kill_local_tmux_detached(session: &SessionTarget) {
    let session = profile_tmux_target(session);
    let mut cmd = match &session.socket {
        Some(socket) => {
            let mut cmd = tmux_on(socket);
            cmd.args(muxel_core::tmux::kill_session_args(&session.name));
            cmd
        }
        None => {
            let mut cmd = command("sh");
            cmd.args(["-c", &ssh::kill_command(&session)]);
            cmd
        }
    };
    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Open the OS file manager at (or selecting) `path`. Best-effort, cross-platform.
pub fn reveal_in_file_manager(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = command("open").arg("-R").arg(path).output();
    #[cfg(target_os = "windows")]
    let _ = command("explorer")
        .arg(format!("/select,{}", path.display()))
        .output();
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        // No portable "select" on Linux — open the containing directory.
        let dir = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        let _ = command("xdg-open").arg(dir).output();
    }
}

/// Whether this OS has a per-app microphone permission screen worth offering to
/// open. Linux has none (PipeWire/ALSA don't gate per app outside a Flatpak
/// portal), so callers hide the shortcut there rather than open something useless.
pub const HAS_MICROPHONE_SETTINGS: bool = cfg!(any(target_os = "macos", target_os = "windows"));

/// Open the OS microphone privacy settings. Best-effort; no-op where
/// [`HAS_MICROPHONE_SETTINGS`] is false.
pub fn open_microphone_settings() {
    #[cfg(target_os = "macos")]
    let _ = command("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")
        .output();
    #[cfg(target_os = "windows")]
    let _ = command("cmd")
        .args(["/C", "start", "ms-settings:privacy-microphone"])
        .output();
}

/// Local branch names (e.g. `["main", "feature/x"]`) at `loc`. Read with
/// `for-each-ref`, which lists branches only: `git branch` adds a line for a
/// detached HEAD, a rebase or a bisect (`(HEAD detached at 1a2b3c4)`).
pub fn list_branches(loc: &RepoLoc) -> Vec<String> {
    git_read(loc, &["for-each-ref", "--format=%(refname)", "refs/heads/"])
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix("refs/heads/"))
        .map(str::to_string)
        .collect()
}

/// What a branch poll read at a repository.
#[derive(Debug, PartialEq, Eq)]
pub enum BranchRead {
    /// The branch HEAD names (`None` when it names none, or the folder holds
    /// no repository), spelled as [`list_branches`] spells it, and the local
    /// branches.
    Read(Option<String>, Vec<String>),
    /// Nothing came back: ssh or sshpass failed, couldn't start, or was
    /// stopped.
    Unknown,
    /// git failed to list a remote repository's branches, saying this (or
    /// nothing). A git older than 1.9 does, at `%(HEAD)`.
    Failed(String),
}

/// What the branch poll shows for a project at `loc`. One git round, so one
/// ssh for a remote one, where a [`repo_current_branch`] and a
/// [`list_branches`] were two. A local failure reads as no branches.
pub fn read_branches(loc: &RepoLoc) -> BranchRead {
    const LIST: &[&str] = &["for-each-ref", "--format=%(HEAD)%(refname)", "refs/heads/"];
    let out = match loc {
        RepoLoc::Remote(c) => {
            return remote_branch_read(
                remote_ssh_command(c, remote_ops::branches(c.host.os, &c.remote_path))
                    .profiled_output(),
            );
        }
        // The same two reads, the second only where the first marks no branch.
        RepoLoc::Local(_) => git_output(loc, LIST).and_then(|mut out| {
            let marked = out
                .stdout
                .split(|byte| *byte == b'\n')
                .any(|line| line.starts_with(b"*"));
            if out.status.success() && !marked {
                let head = git_output(loc, &["symbolic-ref", "--quiet", "HEAD"])?;
                out.stdout.extend_from_slice(&head.stdout);
                out.status = head.status;
            }
            Ok(out)
        }),
    };
    let (branch, branches) = out
        .ok()
        // 1: HEAD names no branch.
        .filter(|out| matches!(out.status.code(), Some(0 | 1)))
        .map(|out| parse_branches(&out.stdout))
        .unwrap_or_default();
    BranchRead::Read(branch, branches)
}

/// How [`remote_ops::branches`]' ssh command ended: git's failure is told by
/// the line it prints after one, since ssh (255) and sshpass (5 for a wrong
/// password, 6 for an unknown host key) end with codes of their own.
fn remote_branch_read(out: std::io::Result<std::process::Output>) -> BranchRead {
    let Ok(out) = out else {
        return BranchRead::Unknown;
    };
    let failed = String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|line| line.trim_end_matches('\r') == remote_ops::BRANCHES_FAILED);
    if failed {
        return BranchRead::Failed(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    match out.status.code() {
        // 1: HEAD names no branch.
        Some(0 | 1) => {
            let (branch, branches) = parse_branches(&out.stdout);
            BranchRead::Read(branch, branches)
        }
        _ => BranchRead::Unknown,
    }
}

/// [`read_branches`]' output: `*ref` for HEAD's branch and ` ref` for the others,
/// then the ref HEAD names, if any, on a line of its own. Names come out without
/// `refs/heads/`, so a branch reads the same whatever tags there are.
fn parse_branches(stdout: &[u8]) -> (Option<String>, Vec<String>) {
    let text = String::from_utf8_lossy(stdout);
    let plain = |name: &str| name.strip_prefix("refs/heads/").unwrap_or(name).to_string();
    let (mut marked, mut named, mut branches) = (None, None, Vec::new());
    // A branch's name holds neither `*` nor a space.
    for line in text.lines().map(|line| line.trim_end_matches('\r')) {
        if let Some(name) = line.strip_prefix('*') {
            marked = Some(plain(name));
            branches.push(plain(name));
        } else if let Some(name) = line.strip_prefix(' ') {
            branches.push(plain(name));
        } else if !line.is_empty() {
            named = Some(plain(line));
        }
    }
    // The second is a branch with no commit yet, which isn't listed.
    (marked.or(named), branches)
}

/// Check out local branch `branch`. Fails unless HEAD ends up on it: git also
/// checks out a tag or a commit, on no branch, and calls that a success, and
/// then nothing holds on to what is merged or committed there.
pub fn checkout_branch(loc: &RepoLoc, branch: &str) -> Result<String> {
    refuse_mid_merge(loc)?;
    let full = branch_ref(branch);
    verified_ref(loc, &[&full])?.with_context(|| format!("there is no branch called {branch}"))?;
    // `--`: a file can share the name too.
    let out = git_run_loc(loc, &["checkout", branch, "--"])?;
    let points_at = |name: &str| git_name(loc, &["symbolic-ref", "--quiet", name]);
    let head = points_at("HEAD").context("the checkout didn't end on a branch")?;
    // A branch can be another name for one (`master` for `main`), and HEAD
    // then reads as the other.
    if head != full && Some(&head) != points_at(&full).as_ref() {
        bail!("the checkout ended on {head}, not on the branch {branch}");
    }
    Ok(out)
}

/// The local branch checked out at `loc`, or `None` when HEAD is on none.
pub fn checked_out_branch(loc: &RepoLoc) -> Option<String> {
    let head = git_name(loc, &["symbolic-ref", "--quiet", "HEAD"])?;
    Some(head.strip_prefix("refs/heads/")?.to_string())
}

/// The ref name that `git <args>` prints, or `None` for none. A name can end in
/// a no-break space, so only the line's end comes off.
fn git_name(loc: &RepoLoc, args: &[&str]) -> Option<String> {
    let out = git_read(loc, args).ok()?;
    let name = out.trim_end_matches(['\r', '\n']);
    (!name.is_empty()).then(|| name.to_string())
}

/// Create + switch to a new branch.
pub fn create_branch(loc: &RepoLoc, name: &str) -> Result<String> {
    git_run_loc(loc, &["checkout", "-b", name])
}

/// `git pull` at `loc`.
pub fn git_pull(loc: &RepoLoc) -> Result<String> {
    git_run_loc(loc, &["pull"])
}

/// `git push` at `loc`.
pub fn git_push(loc: &RepoLoc) -> Result<String> {
    git_run_loc(loc, &["push"])
}

/// `git fetch` at `loc`.
pub fn git_fetch(loc: &RepoLoc) -> Result<String> {
    git_run_loc(loc, &["fetch"])
}

/// Stash the working tree (incl. untracked) at `loc`.
pub fn git_stash(loc: &RepoLoc) -> Result<String> {
    git_run_loc(loc, &["stash", "push", "--include-untracked"])
}

/// Pop (apply + remove) the most recent stash at `loc`.
pub fn git_stash_pop(loc: &RepoLoc) -> Result<String> {
    git_run_loc(loc, &["stash", "pop"])
}

/// Drop (discard) the most recent stash at `loc` — destructive.
pub fn git_stash_drop(loc: &RepoLoc) -> Result<String> {
    git_run_loc(loc, &["stash", "drop"])
}

/// How a git command the user typed ended.
#[derive(Debug)]
pub struct GitCommandRun {
    /// git's exit status: `Some(0)` for success, `None` when a signal ended it.
    pub code: Option<i32>,
    /// What it printed: stdout, then stderr.
    pub output: String,
}

/// Run git with the arguments the user typed (from
/// [`muxel_core::git_command::parse_git_command`]) in the repo at `loc` — over
/// SSH, on the host, for a remote project — with no terminal and in
/// [`remote_ops::GIT_UNATTENDED_ENV`]. git failing is still a run, with its
/// code and message; `Err` is only for git or ssh not running at all, or ssh
/// failing to reach the host.
pub fn git_user_command(loc: &RepoLoc, args: &[String]) -> Result<GitCommandRun> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = match loc {
        RepoLoc::Local(path) => {
            let mut cmd = command("git");
            cmd.arg("-C").arg(path).args(&args);
            for (k, v) in remote_ops::GIT_UNATTENDED_ENV {
                cmd.env(k, v);
            }
            cmd.profiled_output().context("running git")?
        }
        RepoLoc::Remote(c) => {
            let remote = remote_ops::git_unattended(c.host.os, &c.remote_path, &args);
            let out = ssh_output(c.host.auth, &mut remote_ssh_command(c, remote))
                .map_err(|e| ssh_spawn_error(c.host.auth, e))?;
            if is_ssh_transport_failure(c.host.auth, out.status.code()) {
                bail!("{}", ssh_error_message(&out));
            }
            out
        }
    };
    Ok(GitCommandRun {
        code: out.status.code(),
        output: muxel_core::git_command::command_output(
            &String::from_utf8_lossy(&out.stdout),
            &String::from_utf8_lossy(&out.stderr),
        ),
    })
}

// ---------------------------------------------------------------------------
// Team libraries: non-interactive git runner with a time limit. Blocking.
// ---------------------------------------------------------------------------

/// How library git operations are run: which `git`, its environment and the
/// test hooks.
pub struct GitEnv {
    pub program: OsString,
    /// Replaces the child's `PATH`.
    pub path_override: Option<OsString>,
    pub extra_env: Vec<(OsString, OsString)>,
    /// Tests: `-c` options passed after the production ones, so they win.
    #[cfg(test)]
    pub extra_config: Vec<String>,
    /// Number of git processes spawned, the `core.sshCommand` query included.
    pub spawned: Arc<AtomicUsize>,
    /// Tests: every spawned child, already waited for.
    pub reaped: Option<Arc<Mutex<Vec<Child>>>>,
    /// Directory rename used by clone and re-sync (tests inject failures).
    pub rename: RenameFn,
    /// Recursive delete used by [`remove_dir_force`] (tests inject failures).
    pub remove_dir: RemoveDirFn,
    /// Tests: called first thing in the local-changes check.
    #[cfg(test)]
    pub check_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Opt-in test receipts; no collector or clocks in production builds.
    #[cfg(test)]
    pub timings: Option<Arc<Mutex<GitTimings>>>,
}

struct GitChild {
    child: Child,
    #[cfg(test)]
    spawn_started: Instant,
    #[cfg(test)]
    spawn_finished: Instant,
}

pub type RenameFn = Arc<dyn Fn(&Path, &Path) -> std::io::Result<()> + Send + Sync>;

pub type RemoveDirFn = Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>;

impl GitEnv {
    /// Plain `git` from the user's `PATH`.
    pub fn production() -> Self {
        Self {
            program: OsString::from("git"),
            path_override: None,
            extra_env: Vec::new(),
            #[cfg(test)]
            extra_config: Vec::new(),
            spawned: Arc::new(AtomicUsize::new(0)),
            reaped: None,
            rename: Arc::new(|from: &Path, to: &Path| std::fs::rename(from, to)),
            remove_dir: Arc::new(|dir: &Path| std::fs::remove_dir_all(dir)),
            #[cfg(test)]
            check_hook: None,
            #[cfg(test)]
            timings: None,
        }
    }

    /// Tests: ignore the system and global git config (set on each child's
    /// `Command`, never with `set_var`) and keep every child for `try_wait`.
    #[cfg(test)]
    pub fn for_tests() -> Self {
        static EMPTY_CONFIG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        let empty = EMPTY_CONFIG.get_or_init(|| {
            let path = crate::test_support::short_temp_path();
            std::fs::write(&path, "").expect("write empty git config");
            path
        });
        Self {
            extra_env: vec![
                (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
                (
                    OsString::from("GIT_CONFIG_GLOBAL"),
                    empty.clone().into_os_string(),
                ),
            ],
            reaped: Some(Arc::new(Mutex::new(Vec::new()))),
            ..Self::production()
        }
    }

    fn has_env(&self, name: &str) -> bool {
        std::env::var_os(name).is_some() || self.extra_env.iter().any(|(k, _)| k == name)
    }

    /// The program to spawn. With `path_override`, it is looked up only in
    /// those directories (`None` = not there): on Windows, std would otherwise
    /// fall back to muxel's own `PATH` and find git anyway.
    fn resolve_program(&self) -> Option<OsString> {
        let Some(paths) = &self.path_override else {
            return Some(self.program.clone());
        };
        let exts: &[&str] = if cfg!(windows) {
            &["", ".exe", ".cmd", ".bat", ".com"]
        } else {
            &[""]
        };
        std::env::split_paths(paths).find_map(|dir| {
            exts.iter().find_map(|ext| {
                let mut name = self.program.clone();
                name.push(ext);
                let candidate = dir.join(name);
                candidate.is_file().then(|| candidate.into_os_string())
            })
        })
    }

    /// A git `Command` with the non-interactive environment; `None` when the
    /// program is not on the overridden `PATH`. `ceiling` becomes
    /// `GIT_CEILING_DIRECTORIES` so git never finds a repository above it; git
    /// ignores an entry equal to `cwd`, so it must be a strict ancestor of `cwd`.
    fn base_command(&self, cwd: Option<&Path>, ceiling: Option<&Path>) -> Option<Command> {
        let mut cmd = command(self.resolve_program()?);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        if let Some(dir) = ceiling {
            cmd.env("GIT_CEILING_DIRECTORIES", dir);
        }
        if let Some(path) = &self.path_override {
            cmd.env("PATH", path);
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .envs(self.extra_env.iter().map(|(k, v)| (k, v)))
            // Set after `extra_env` so nothing inherited can undo them. An empty
            // `GIT_ASKPASS` makes git skip every askpass program (`GIT_ASKPASS`,
            // `core.askPass`, `SSH_ASKPASS`), and ssh itself never runs `SSH_ASKPASS`.
            .env("GIT_ASKPASS", "")
            .env_remove("SSH_ASKPASS")
            .env("SSH_ASKPASS_REQUIRE", "never")
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: `setsid` is async-signal-safe and the only call between
            // fork and exec. A new session has no controlling terminal, so git
            // and ssh cannot open /dev/tty to prompt, and the child leads its
            // own process group so the whole tree can be killed.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
        }
        Some(cmd)
    }

    /// Keep a waited-for child for the tests.
    fn reap(&self, child: Child) {
        if let Some(reaped) = &self.reaped {
            reaped.lock().unwrap_or_else(|e| e.into_inner()).push(child);
        }
    }

    fn spawn(&self, command: &mut Command) -> std::io::Result<GitChild> {
        muxel_core::child_env::remove_profiler_env(command);
        #[cfg(test)]
        let spawn_started = Instant::now();
        let child = command.spawn()?;
        #[cfg(test)]
        let spawn_finished = Instant::now();
        self.spawned.fetch_add(1, Ordering::SeqCst);
        Ok(GitChild {
            child,
            #[cfg(test)]
            spawn_started,
            #[cfg(test)]
            spawn_finished,
        })
    }

    #[cfg(test)]
    fn record_timing(&self, receipt: GitTimingReceipt) {
        if let Some(timings) = &self.timings {
            timings.lock().unwrap().children.push(receipt);
        }
    }
}

/// Whether `url` is reached over SSH: `ssh://`, `git+ssh://`, `ssh+git://`, or
/// scp-like `[user@]host:path` (not a Windows drive letter).
pub fn is_ssh_url(url: &str) -> bool {
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    if ["ssh://", "git+ssh://", "ssh+git://"]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return true;
    }
    if url.contains("://") {
        return false;
    }
    let Some(colon) = url.find(':') else {
        return false;
    };
    let host = &url[..colon];
    if host.contains('/') || host.contains('\\') {
        return false;
    }
    let drive = host.len() == 1 && host.as_bytes()[0].is_ascii_alphabetic();
    !drive
}

/// Result of `git config --get core.sshCommand`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshConfigProbe {
    /// Exit 0: the user configured an SSH command.
    Set,
    /// Exit 1: the key is not defined.
    Unset,
    /// Any other exit code, a spawn error or the deadline ran out.
    Failed,
}

/// Whether to run git with `GIT_SSH_COMMAND="ssh -o BatchMode=yes"` so SSH never
/// prompts: only for an SSH URL when the user set none of `GIT_SSH_COMMAND`,
/// `GIT_SSH` or `core.sshCommand`. `probe` is called only when needed.
pub fn ssh_batch_mode_needed(
    url: &str,
    env_git_ssh_command: bool,
    env_git_ssh: bool,
    probe: impl FnOnce() -> SshConfigProbe,
) -> bool {
    if !is_ssh_url(url) || env_git_ssh_command || env_git_ssh {
        return false;
    }
    probe() == SshConfigProbe::Unset
}

/// `git config --get core.sshCommand` in `cwd`, with the same environment and
/// deadline as the operation it precedes.
fn probe_ssh_command_config(
    env: &GitEnv,
    cwd: Option<&Path>,
    ceiling: Option<&Path>,
    deadline: Instant,
) -> SshConfigProbe {
    if Instant::now() >= deadline {
        return SshConfigProbe::Failed;
    }
    let Some(mut cmd) = env.base_command(cwd, ceiling) else {
        return SshConfigProbe::Failed;
    };
    cmd = read_only_git(cmd);
    cmd.args(["config", "--get", "core.sshCommand"])
        .stderr(Stdio::null());
    let Ok(child) = env.spawn(&mut cmd) else {
        return SshConfigProbe::Failed;
    };
    let (child, status) = env.wait_until(child, deadline);
    env.reap(child);
    match status.and_then(|s| s.code()) {
        Some(0) => SshConfigProbe::Set,
        Some(1) => SshConfigProbe::Unset,
        _ => SshConfigProbe::Failed,
    }
}

/// The pause before the next exit poll in [`GitEnv::wait_until`], after one of
/// `pause`: starting at a millisecond and doubling to 50 ms. A short command
/// (a tmux probe, run on the UI thread) is seen to exit within about its own
/// run time, rather than costing a whole 50 ms step; a long one is still polled
/// only every 50 ms.
fn next_exit_poll(pause: Option<Duration>) -> Duration {
    const FIRST: Duration = Duration::from_millis(1);
    const MAX: Duration = Duration::from_millis(50);
    pause.map_or(FIRST, |pause| (pause * 2).min(MAX))
}

impl GitEnv {
    /// Poll until exit or the original deadline, then kill and wait. Test
    /// receipts distinguish deadline expiry from a poll error and OS latency.
    fn wait_until(&self, spawned: GitChild, deadline: Instant) -> (Child, Option<ExitStatus>) {
        #[cfg(test)]
        let wait_entered = Instant::now();
        let mut child = spawned.child;
        #[cfg(test)]
        let mut stop = GitStopReason::Deadline;
        let mut pause = None;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    #[cfg(test)]
                    self.record_timing(GitTimingReceipt {
                        pid: child.id(),
                        deadline,
                        spawn_started: spawned.spawn_started,
                        spawn_finished: spawned.spawn_finished,
                        wait_entered,
                        stop: GitStopReason::Exited,
                        stop_observed: Instant::now(),
                        kill_started: None,
                        kill_finished: None,
                        wait_finished: Instant::now(),
                        wait_succeeded: false,
                    });
                    return (child, Some(status));
                }
                Ok(None) => {}
                Err(_) => {
                    #[cfg(test)]
                    {
                        stop = GitStopReason::PollError;
                    }
                    break;
                }
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let next = next_exit_poll(pause);
            pause = Some(next);
            std::thread::sleep((deadline - now).min(next));
        }
        #[cfg(test)]
        let stop_observed = Instant::now();
        #[cfg(test)]
        let kill_started = Instant::now();
        kill_process_tree(&mut child);
        #[cfg(test)]
        let kill_finished = Instant::now();
        let wait_succeeded = child.wait().is_ok();
        #[cfg(not(test))]
        let _ = wait_succeeded;
        #[cfg(test)]
        self.record_timing(GitTimingReceipt {
            pid: child.id(),
            deadline,
            spawn_started: spawned.spawn_started,
            spawn_finished: spawned.spawn_finished,
            wait_entered,
            stop,
            stop_observed,
            kill_started: Some(kill_started),
            kill_finished: Some(kill_finished),
            wait_finished: Instant::now(),
            wait_succeeded,
        });
        (child, None)
    }
}

/// Kill `child` and everything it started (git spawns helpers such as
/// `git-remote-https` and `ssh`).
pub(crate) fn kill_process_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let _ = command("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        // SAFETY: plain syscall on a pid we spawned and have not reaped yet;
        // it leads its own process group (setsid in `base_command`).
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

const GIT_STDERR_TAIL: usize = 4096;

/// On Windows, `core.longpaths=true` lets git create and read paths past
/// `MAX_PATH` under a deep `LIB_DIR`. The key exists only in git for Windows.
#[cfg(windows)]
const LONG_PATHS: Option<&str> = Some("core.longpaths=true");
#[cfg(not(windows))]
const LONG_PATHS: Option<&str> = None;

/// Run `git <-c…> <args>` for a library operation on `url`, blocking until it
/// ends or `deadline` passes: no stdin, prompts or credential UI, SSH in batch
/// mode per [`ssh_batch_mode_needed`], and the process tree killed on the
/// deadline. `ceiling` as in [`GitEnv::base_command`].
pub fn run_git(
    env: &GitEnv,
    cwd: Option<&Path>,
    ceiling: Option<&Path>,
    url: &str,
    args: &[&OsStr],
    deadline: Instant,
) -> Result<(), GitFailure> {
    let start = Instant::now();
    let limit_secs = deadline
        .saturating_duration_since(start)
        .as_secs_f64()
        .ceil() as u64;
    let batch_mode = ssh_batch_mode_needed(
        url,
        env.has_env("GIT_SSH_COMMAND"),
        env.has_env("GIT_SSH"),
        || probe_ssh_command_config(env, cwd, ceiling, deadline),
    );
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(GitFailure::TimedOut { secs: limit_secs });
    }

    let Some(mut cmd) = env.base_command(cwd, ceiling) else {
        return Err(GitFailure::NotFound);
    };
    if batch_mode {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    // Whole seconds left, rounded up, plus one: curl's stall abort is only a
    // backstop and must never fire before the runner's own deadline.
    let low_speed_secs = remaining.as_secs_f64().ceil() as u64 + 1;
    let low_speed_time = format!("http.lowSpeedTime={low_speed_secs}");
    for opt in [
        "pull.rebase=false",
        "merge.autoStash=false",
        "rebase.autoStash=false",
        "submodule.recurse=false",
        "credential.interactive=false",
        "http.lowSpeedLimit=1000",
        low_speed_time.as_str(),
    ] {
        cmd.arg("-c").arg(opt);
    }
    if let Some(opt) = LONG_PATHS {
        cmd.arg("-c").arg(opt);
    }
    #[cfg(test)]
    for opt in &env.extra_config {
        cmd.arg("-c").arg(opt);
    }
    cmd.args(args).stderr(Stdio::piped());

    let mut child = match env.spawn(&mut cmd) {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(GitFailure::NotFound),
        Err(e) => {
            return Err(GitFailure::Io {
                detail: e.to_string(),
            });
        }
    };
    // Drain stderr on a thread (a full pipe would block git), keeping the tail.
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut stderr) = child.child.stderr.take() {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut tail: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf) {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&buf[..n]);
                if tail.len() > GIT_STDERR_TAIL {
                    tail.drain(..tail.len() - GIT_STDERR_TAIL);
                }
            }
            let _ = tx.send(tail);
        });
    }

    let (child, status) = env.wait_until(child, deadline);
    env.reap(child);
    let Some(status) = status else {
        return Err(GitFailure::TimedOut { secs: limit_secs });
    };
    if status.success() {
        return Ok(());
    }
    // A grandchild may still hold the pipe: wait at most 1 s for the reader.
    let tail = rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
    let text = String::from_utf8_lossy(&tail).trim().to_string();
    let detail = if text.is_empty() {
        tf(
            "git exited with {status}",
            &[("status", &status.to_string())],
        )
    } else {
        text
    };
    Err(GitFailure::Failed { detail })
}

// ---------------------------------------------------------------------------
// Team libraries: clone, pull, re-sync and forced delete. Blocking.
// ---------------------------------------------------------------------------

fn io_failure(e: &std::io::Error) -> GitFailure {
    GitFailure::Io {
        detail: e.to_string(),
    }
}

/// `git clone --single-branch` from `lib_dir`; on failure the half-made
/// `target` is removed.
fn clone_into(
    env: &GitEnv,
    url: &str,
    branch: &str,
    target: &Path,
    lib_dir: &Path,
    deadline: Instant,
) -> Result<(), GitFailure> {
    let mut args: Vec<&OsStr> = vec![
        OsStr::new("clone"),
        OsStr::new("--quiet"),
        OsStr::new("--single-branch"),
    ];
    if !branch.is_empty() {
        args.push(OsStr::new("--branch"));
        args.push(OsStr::new(branch));
    }
    args.push(OsStr::new("--"));
    args.push(OsStr::new(url));
    args.push(target.as_os_str());
    let res = run_git(
        env,
        Some(lib_dir),
        Some(clone_ceiling(lib_dir)),
        url,
        &args,
        deadline,
    );
    if res.is_err() && std::fs::symlink_metadata(target).is_ok() {
        let _ = remove_dir_force(env, target);
    }
    res
}

/// The ceiling for a clone run from `lib_dir`: its parent, since git ignores a
/// ceiling equal to the working directory.
fn clone_ceiling(lib_dir: &Path) -> &Path {
    lib_dir.parent().unwrap_or(lib_dir)
}

/// 8 random hex digits for a clone's temporary siblings (`<id>.c-…`, `.r-…`,
/// `.o-…`). Short so git's paths below them stay under Windows `MAX_PATH`.
pub(crate) fn temp_suffix() -> String {
    let mut hex = uuid::Uuid::new_v4().simple().to_string();
    hex.truncate(8);
    hex
}

/// Clone `url` (`branch`, `""` = the remote's default) into `dest` through a
/// temporary sibling renamed into place, so a failed clone never leaves a
/// half-made `dest`.
pub fn library_clone(
    env: &GitEnv,
    url: &str,
    branch: &str,
    dest: &Path,
    lib_dir: &Path,
    deadline: Instant,
) -> Result<(), GitFailure> {
    std::fs::create_dir_all(lib_dir).map_err(|e| io_failure(&e))?;
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = lib_dir.join(format!("{name}.c-{}", temp_suffix()));
    clone_into(env, url, branch, &tmp, lib_dir, deadline)?;
    if let Err(e) = (env.rename)(&tmp, dest) {
        let _ = remove_dir_force(env, &tmp);
        return Err(io_failure(&e));
    }
    Ok(())
}

/// `git pull --ff-only` and nothing else: no reset, stash, clean or checkout.
/// `url` is only used for the SSH rule. A clone folder without `.git` is
/// [`GitFailure::NotAClone`] without running git: pulling there would reach a
/// repository above `LIB_DIR`, and cloning over it would delete its contents.
pub fn library_pull(
    env: &GitEnv,
    url: &str,
    clone: &Path,
    deadline: Instant,
) -> Result<(), GitFailure> {
    if std::fs::symlink_metadata(clone.join(".git")).is_err() {
        return Err(GitFailure::NotAClone);
    }
    let args = [
        OsStr::new("-C"),
        clone.as_os_str(),
        OsStr::new("pull"),
        OsStr::new("--ff-only"),
        OsStr::new("--quiet"),
    ];
    run_git(env, Some(clone), clone.parent(), url, &args, deadline)
}

/// Re-sync `LIB_DIR/<id>` with the remote: a full clone to `<id>.r-…`, then
/// `<id>` → `<id>.o-…`, the new clone → `<id>`, and the old one removed. On any
/// failure the clone is left as it was, except `ResyncRestoreFailed`, where
/// `<id>` is missing and `<id>.o-…` remains.
pub fn library_resync(
    env: &GitEnv,
    url: &str,
    branch: &str,
    lib_dir: &Path,
    id: uuid::Uuid,
    deadline: Instant,
) -> Result<(), GitFailure> {
    let limit_secs = deadline
        .saturating_duration_since(Instant::now())
        .as_secs_f64()
        .ceil() as u64;
    std::fs::create_dir_all(lib_dir).map_err(|e| io_failure(&e))?;
    let suffix = temp_suffix();
    let dest = lib_dir.join(id.to_string());
    let tmp = lib_dir.join(format!("{id}.r-{suffix}"));
    let old_name = format!("{id}.o-{suffix}");
    let old = lib_dir.join(&old_name);

    match clone_into(env, url, branch, &tmp, lib_dir, deadline) {
        Ok(()) => {}
        Err(GitFailure::TimedOut { .. }) => return Err(GitFailure::TimedOut { secs: limit_secs }),
        Err(e) => return Err(e),
    }
    if Instant::now() >= deadline {
        let _ = remove_dir_force(env, &tmp);
        return Err(GitFailure::TimedOut { secs: limit_secs });
    }

    let moved_old = std::fs::symlink_metadata(&dest).is_ok();
    if moved_old && let Err(e) = (env.rename)(&dest, &old) {
        let _ = remove_dir_force(env, &tmp);
        return Err(io_failure(&e));
    }

    if let Err(replace) = (env.rename)(&tmp, &dest) {
        let _ = remove_dir_force(env, &tmp);
        if moved_old && let Err(restore) = (env.rename)(&old, &dest) {
            return Err(GitFailure::ResyncRestoreFailed {
                replace: replace.to_string(),
                restore: restore.to_string(),
                leftover: old_name,
            });
        }
        return Err(io_failure(&replace));
    }

    // A failure here is still a success: the startup cleanup removes the leftover.
    if moved_old {
        let _ = remove_dir_force(env, &old);
    }
    Ok(())
}

/// The local-changes check before a re-sync: read-only and offline (no fetch).
/// A clone without `.git` has its files counted without running git; otherwise
/// changed files come from `git status` and local commits from
/// `rev-list @{upstream}..HEAD`. Any failure or the deadline → `Unknown`.
///
/// `GIT_OPTIONAL_LOCKS=0` keeps `status` from rewriting the index, and
/// `core.fsmonitor=false` keeps it from starting a daemon.
pub fn library_local_changes(env: &GitEnv, clone: &Path, deadline: Instant) -> LocalChanges {
    #[cfg(test)]
    if let Some(hook) = &env.check_hook {
        hook();
    }
    if std::fs::symlink_metadata(clone).is_err() {
        return LocalChanges::NoClone;
    }
    if std::fs::symlink_metadata(clone.join(".git")).is_err() {
        return match count_files(clone, deadline) {
            Some(0) => LocalChanges::NoClone,
            Some(files) => LocalChanges::from_counts(files, 0),
            None => LocalChanges::Unknown,
        };
    }
    let status = [
        OsStr::new("status"),
        OsStr::new("--porcelain=v1"),
        OsStr::new("-z"),
        OsStr::new("--untracked-files=all"),
    ];
    let Some(files) =
        check_git_output(env, clone, &status, deadline).map(|out| status_entries(&out))
    else {
        return LocalChanges::Unknown;
    };
    let rev_list = [
        OsStr::new("rev-list"),
        OsStr::new("--count"),
        OsStr::new("@{upstream}..HEAD"),
    ];
    let commits = check_git_output(env, clone, &rev_list, deadline)
        .and_then(|out| String::from_utf8_lossy(&out).trim().parse::<usize>().ok());
    match commits {
        Some(commits) => LocalChanges::from_counts(files, commits),
        None => LocalChanges::Unknown,
    }
}

/// Files under `dir`, recursively, without following links; `None` on a
/// read error or past `deadline`.
fn count_files(dir: &Path, deadline: Instant) -> Option<usize> {
    if Instant::now() >= deadline {
        return None;
    }
    let mut files = 0;
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        if entry.file_type().ok()?.is_dir() {
            files += count_files(&entry.path(), deadline)?;
        } else {
            files += 1;
        }
    }
    Some(files)
}

/// Entries of `git status --porcelain=v1 -z`. A rename or copy (`R`/`C`) adds
/// its source path as one more field, which is not another entry.
fn status_entries(out: &[u8]) -> usize {
    let mut fields = out.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut entries = 0;
    while let Some(field) = fields.next() {
        entries += 1;
        if field.len() >= 2 && field[..2].iter().any(|c| matches!(c, b'R' | b'C')) {
            fields.next();
        }
    }
    entries
}

/// Run git `args` in `clone` for the local-changes check and return its stdout;
/// `None` if git is missing, fails, or `deadline` passes.
fn check_git_output(
    env: &GitEnv,
    clone: &Path,
    args: &[&OsStr],
    deadline: Instant,
) -> Option<Vec<u8>> {
    if Instant::now() >= deadline {
        return None;
    }
    let mut cmd = read_only_git(env.base_command(Some(clone), clone.parent())?);
    cmd.args(["-c", "core.fsmonitor=false"]);
    if let Some(opt) = LONG_PATHS {
        cmd.arg("-c").arg(opt);
    }
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = env.spawn(&mut cmd).ok()?;
    // Drain stdout on a thread so a large status never blocks git.
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut stdout) = child.child.stdout.take() {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut out = Vec::new();
            let ok = stdout.read_to_end(&mut out).is_ok();
            let _ = tx.send(ok.then_some(out));
        });
    }
    let (child, status) = env.wait_until(child, deadline);
    env.reap(child);
    if !status?.success() {
        return None;
    }
    let left = deadline.saturating_duration_since(Instant::now());
    rx.recv_timeout(left.max(Duration::from_millis(100)))
        .ok()
        .flatten()
}

/// Delete `dir`; if that fails, clear the read-only attribute of everything
/// under it (git's packfiles are read-only on Windows) and try once more.
pub fn remove_dir_force(env: &GitEnv, dir: &Path) -> std::io::Result<()> {
    if (env.remove_dir)(dir).is_ok() {
        return Ok(());
    }
    clear_read_only(dir);
    (env.remove_dir)(dir)
}

/// Make `path` and everything under it writable, without following symlinks.
/// Best effort.
fn clear_read_only(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    let mut perms = meta.permissions();
    #[cfg(windows)]
    {
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(perms.mode() | 0o200);
    }
    let _ = std::fs::set_permissions(path, perms);
    if meta.is_dir()
        && let Ok(entries) = std::fs::read_dir(path)
    {
        for entry in entries.flatten() {
            clear_read_only(&entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_stays_in, made_by_a_test, stays_in, with_plain_git};

    /// Made here, and by the script a Unix host runs: what's there is never replaced.
    #[test]
    fn making_a_file_or_folder_adds_its_parents_and_replaces_nothing() {
        for remote in [false, true] {
            let root = std::env::temp_dir().join(format!("muxel-make-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            // `Err(true)`: it's there already.
            let make = |path: &Path, folder: bool| {
                if !remote {
                    let made = create_item(&RepoLoc::Local(root.clone()), path, folder);
                    return made.map_err(|e| e.kind() == std::io::ErrorKind::AlreadyExists);
                }
                let spelled = path.to_string_lossy().replace('\\', "/");
                let os = muxel_core::RemoteOs::Unix;
                let script = remote_ops::create_item(os, &spelled, folder);
                let out = host_sh().arg("-c").arg(script).output().unwrap();
                match out.status.code() {
                    Some(0) => Ok(()),
                    code => Err(code == Some(remote_ops::ITEM_EXISTS)),
                }
            };
            let file = root.join("it's new/a/b.md");
            assert_eq!(make(&file, false), Ok(()));
            assert_eq!(std::fs::read(&file).unwrap(), b"");

            std::fs::write(&file, "kept").unwrap();
            for folder in [false, true] {
                assert_eq!(make(&file, folder), Err(true));
                assert_eq!(make(file.parent().unwrap(), folder), Err(true));
                // Below a file, where it can't be: another failure.
                assert_eq!(make(&file.join("c"), folder), Err(false));
            }
            assert_eq!(std::fs::read(&file).unwrap(), b"kept");

            assert_eq!(make(&file.with_file_name("x"), true), Ok(()));
            assert!(file.with_file_name("x").is_dir());
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// A remote file's local copy keeps its name for the tab title, and only the
    /// same file of the same project lands on the same path.
    #[test]
    fn remote_copies_keep_their_name_and_never_collide() {
        let base = Path::new("/cache");
        let (a, b) = (uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(2));
        let doc = remote_copy_path(base, a, "/home/me/proj/docs/report.pdf");
        assert_eq!(doc.file_name().unwrap(), "report.pdf");
        assert!(doc.starts_with(base));
        assert_eq!(
            doc,
            remote_copy_path(base, a, "/home/me/proj/docs/report.pdf"),
            "a refetch must overwrite the copy its pane shows"
        );
        assert_ne!(
            doc,
            remote_copy_path(base, a, "/home/me/proj/old/report.pdf")
        );
        assert_ne!(
            doc,
            remote_copy_path(base, b, "/home/me/proj/docs/report.pdf")
        );
        let odd = remote_copy_path(base, a, "/home/me/what?.pdf");
        assert_eq!(odd.file_name().unwrap(), "what_.pdf");
    }

    /// A fetch replaces the copy a page shows in one step and leaves no
    /// temporary file behind, and clears out only copy folders no fetch has
    /// written to within a week, never the one it is writing.
    #[test]
    fn a_fetch_replaces_its_copy_and_prunes_stale_ones() {
        let dir = std::env::temp_dir().join(format!("muxel-copies-{}", uuid::Uuid::new_v4()));
        let (a, b) = (uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(2));
        let fresh = remote_copy_path(&dir, a, "/home/me/proj/report.pdf");
        let old = remote_copy_path(&dir, b, "/home/me/proj/report.pdf");
        replace_file(&fresh, b"first").unwrap();
        replace_file(&fresh, b"second").unwrap();
        replace_file(&old, b"old").unwrap();
        assert_eq!(std::fs::read(&fresh).unwrap(), b"second");
        let names: Vec<_> = std::fs::read_dir(fresh.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["report.pdf"], "a temporary file was left behind");

        prune_remote_copies(&dir, fresh.parent().unwrap(), SystemTime::now());
        assert!(old.is_file(), "a copy fetched just now was pruned");
        let later = SystemTime::now() + REMOTE_COPY_KEEP + Duration::from_secs(60);
        prune_remote_copies(&dir, fresh.parent().unwrap(), later);
        assert!(!old.parent().unwrap().exists(), "a stale copy was kept");
        assert!(fresh.is_file(), "the copy being fetched was pruned");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file name in a notice page is text, never markup.
    #[test]
    fn a_notice_page_escapes_its_text() {
        let page = notice_html("<b>a & b</b>.pdf couldn't be read");
        assert!(page.contains("<p>&lt;b&gt;a &amp; b&lt;/b&gt;.pdf couldn't be read</p>"));
        assert!(!page.contains("<b>"));
    }

    /// A typed command's run carries git's output and exit code whether it
    /// succeeded or not, and an editor git opens accepts the prefilled message
    /// instead of waiting on a terminal that isn't there.
    #[test]
    fn a_typed_git_command_reports_its_output_and_exit_code() {
        use muxel_core::git_command::parse_git_command;
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("src/app.rs", "one\n")], "first commit");
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        let run = |line: &str| {
            let args = parse_git_command(line, loc.uses_windows_paths()).unwrap();
            git_user_command(&loc, &args).unwrap()
        };

        let path = Path::new("src").join("app.rs");
        let log = run(&format!("git log --format=%s -- {}", path.display()));
        assert_eq!((log.code, log.output.as_str()), (Some(0), "first commit"));

        let bad = run("no-such-subcommand");
        assert_ne!(bad.code, Some(0));
        assert!(bad.output.contains("no-such-subcommand"), "{}", bad.output);

        let amend = run(
            "-c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false \
             -c core.hooksPath=/dev/null commit --amend",
        );
        assert_eq!(amend.code, Some(0), "{}", amend.output);
        assert_eq!(repo.git(&["log", "--format=%s"]), "first commit");
    }

    #[test]
    fn a_remote_typed_git_command_uses_the_hosts_path_rules() {
        use muxel_core::git_command::parse_git_command;
        for (os, path) in [
            (RemoteOs::Unix, "srcapp.rs"),
            (RemoteOs::Windows, r"src\app.rs"),
        ] {
            let mut host = RemoteHost::new("host", "host");
            host.os = os;
            let loc = RepoLoc::remote(host, "/repo".into(), String::new(), None);
            let args = parse_git_command(r"add src\app.rs", loc.uses_windows_paths()).unwrap();
            assert_eq!(args, ["add", path]);
        }
    }

    /// What the branch poll reads: the branch HEAD names, and the local
    /// branches. Detached, mid-bisect and mid-rebase, HEAD names none, and
    /// `git branch` adds a line saying so (`(no branch, rebasing side)`),
    /// which isn't a branch. Before the first commit HEAD's branch has no ref
    /// to list, but is still named.
    #[test]
    fn branches_read_names_head_and_lists_only_branches() {
        let repo = crate::test_support::TestRepo::init();
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        let read = || match read_branches(&loc) {
            BranchRead::Read(branch, branches) => (branch, branches),
            other => panic!("unreadable: {other:?}"),
        };
        let main = || Some("main".to_string());
        assert_eq!(read(), (main(), Vec::new()), "no commit yet");
        repo.commit(&[("a.txt", "one\n")], "one");
        repo.git(&["switch", "-q", "-c", "side"]);
        repo.commit(&[("b.txt", "side\n")], "side");
        repo.git(&["switch", "-q", "main"]);
        repo.commit(&[("a.txt", "two\n")], "two");
        repo.commit(&[("a.txt", "three\n")], "three");
        let both = vec!["main".to_string(), "side".to_string()];
        assert_eq!(read(), (main(), both.clone()));
        let none_named = |what: &str| {
            assert_eq!(read(), (None, both.clone()), "{what}");
            assert_eq!(list_branches(&loc), both, "{what}");
        };
        repo.git(&["switch", "-q", "--detach", "HEAD"]);
        none_named("detached");
        repo.git(&["switch", "-q", "main"]);
        repo.git(&["bisect", "start", "HEAD", "HEAD~2"]);
        none_named("bisecting");
        repo.git(&["bisect", "reset"]);
        // `--exec false` stops the rebase after its one pick.
        repo.git(&["switch", "-q", "side"]);
        let stopped = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args([
                "-c",
                "user.name=muxel-test",
                "-c",
                "user.email=muxel-test@example.invalid",
            ])
            .args(["rebase", "--exec", "false", "main"])
            .output()
            .unwrap();
        assert!(!stopped.status.success(), "the rebase stopped");
        none_named("rebasing");
        repo.git(&["rebase", "--abort"]);
        assert_eq!(read(), (Some("side".to_string()), both.clone()));
    }

    /// A menu can be older than the repository: once the branch is gone, its
    /// name may still be a tag's, and checking that out would leave HEAD on no
    /// branch. The other names here are ones git accepts and lists.
    #[test]
    fn a_listed_branch_is_checked_out_or_refused() {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("a.txt", "one\n"), ("main", "a file\n")], "one");
        repo.git(&["tag", "v1"]);
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        let refused = checkout_branch(&loc, "v1");
        assert_eq!(repo.git(&["branch", "--show-current"]), "main");
        assert!(refused.is_err(), "{refused:?}");
        repo.git(&["branch", "topic/next"]);
        let refused = merge_branch(&loc, "topic");
        assert!(refused.is_err(), "merged topic/next: {refused:?}");
        repo.git(&["branch", "-D", "topic/next"]);

        repo.git(&["branch", "v1"]);
        repo.git(&["branch", "heads/topic"]);
        repo.git(&["branch", "topic"]);
        repo.git(&["branch", "topic\u{a0}"]);
        repo.git(&["symbolic-ref", "refs/heads/trunk", "refs/heads/main"]);
        for (listed, head) in [
            ("v1", "refs/heads/v1"),
            ("heads/topic", "refs/heads/heads/topic"),
            ("main", "refs/heads/main"),
            ("topic\u{a0}", "refs/heads/topic\u{a0}"),
            ("trunk", "refs/heads/main"),
        ] {
            assert!(list_branches(&loc).contains(&listed.to_string()));
            checkout_branch(&loc, listed).unwrap();
            let refs = repo.git(&["for-each-ref", "--format=%(HEAD)%(refname)|", "refs/heads"]);
            assert!(refs.contains(&format!("*{head}|")), "{listed:?}: {refs}");
        }
    }

    /// Git failing isn't a missing branch: over ssh it can be the host's changed
    /// key, which is recognized by the message.
    #[test]
    fn a_failure_to_look_for_a_branch_is_passed_on() {
        let gone = std::env::temp_dir().join(format!("muxel-no-repo-{}", uuid::Uuid::new_v4()));
        let loc = RepoLoc::Local(gone.clone());
        for result in [checkout_branch(&loc, "main"), merge_branch(&loc, "main")] {
            let error = format!("{:#}", result.unwrap_err());
            let name = gone.file_name().unwrap().to_str().unwrap();
            assert!(error.contains(name), "git's own message: {error}");
        }
    }

    /// A Unix host's shell, to run its commands here. On Windows that's Git for
    /// Windows' bash, found where the Git Bash preset finds it: a bare `sh` is
    /// on PATH only in a shell that put Git's `bin` there, and without it every
    /// spawn would fail and read as ssh's failure.
    fn host_sh() -> Command {
        if !cfg!(windows) {
            return command("sh");
        }
        let bash = muxel_core::git_bash_program();
        assert!(
            Path::new(&bash).is_file(),
            "no Git for Windows bash to run a Unix host's command (tried {bash}; \
             MUXEL_GIT_BASH names another)"
        );
        command(bash)
    }

    /// Run a Unix host's `script` here as ssh runs it there, with `input` for
    /// its stdin and `tmp` for its temporary files.
    fn run_on_host(script: &str, input: &[u8], tmp: &Path) -> std::process::Output {
        use std::io::Write;
        made_by_a_test(tmp);
        let mut child = with_plain_git(&mut host_sh())
            .arg("-c")
            .arg(script)
            .env("TMPDIR", tmp.to_string_lossy().replace('\\', "/"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Dropped after the write: the host's stdin ends there.
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    /// A temporary folder with an empty `tmp` inside, and the path of `name` in
    /// it as a Unix host would spell it.
    fn host_folder(name: &str) -> (PathBuf, PathBuf, String) {
        let root = std::env::temp_dir().join(format!("muxel-host-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("tmp")).unwrap();
        let file = root.join(name);
        let spelled = file.to_string_lossy().replace('\\', "/");
        (root, file, spelled)
    }

    /// Restart and close wait for this answer. A pane there runs without tmux, and so
    /// may one that has a session on record: tmux is on by default for a new host.
    #[test]
    fn a_host_without_tmux_has_no_session_to_end() {
        let (root, _, spelled) = host_folder("");
        let session = SessionTarget::new("muxel_fixture_1", Some(Socket::Private));
        let run = |command: &str| run_on_host(command, b"", &root.join("tmp"));
        // All that this host's PATH has, and where a tmux server would have its socket.
        let host = format!("cd '{spelled}' && export PATH=\"$PWD/bin\" TMUX_TMPDIR=\"$PWD\"");
        let made = run(&format!(
            "cd '{spelled}' && mkdir bin && for tool in ls id; do \
             printf '#!/bin/sh\\nexec %s \"$@\"\\n' \"$(command -v $tool)\" > bin/$tool && \
             chmod +x bin/$tool || exit 1; done"
        ));
        assert!(made.status.success());
        let ask = |first: &str, command: String| {
            let command = command.replace(&ssh::tmux_path_prelude(), &host);
            run(&format!("{first}{command}"))
        };
        let end = |first: &str| {
            let out = ask(first, ssh::kill_and_confirm_command(&session));
            confirmed_remote_kill(&out, &session, "fixture").map_err(|error| error.to_string())
        };
        let list = |first: &str| {
            let out = ask(first, ssh::list_session_names_command_on(&Socket::BOTH));
            let said = String::from_utf8_lossy(&out.stdout).into_owned();
            ssh::parse_session_listings_for_migration_on(&said, &Socket::BOTH)
        };
        // What a pane that starts in tmux ends with. Only its own code stops the retries.
        let start = |first: &str| {
            let spec = ssh::SshSpec {
                host: &muxel_core::RemoteHost::new("fixture", "unused.invalid"),
                control_path: "/unused",
                remote_cwd: None,
                program: None,
                args: &[],
                use_tmux: true,
                tmux_session: Some(&session.name),
                tmux_socket: session.socket.clone(),
                tmux_client_tag: None,
            };
            ask(first, ssh::ssh_args(&spec).pop().unwrap())
                .status
                .code()
        };
        assert_eq!(end(""), Ok(()));
        assert_eq!(list(""), Some(Vec::new()));
        assert_eq!(start(""), Some(ssh::PANE_NO_TMUX_EXIT));

        // An empty folder says the same, but not one that can't be read.
        let folder = run(&format!("cd '{spelled}' && mkdir \"tmux-$(id -u)\""));
        assert!(folder.status.success());
        assert_eq!(end(""), Ok(()));
        let unreadable = "ls() { echo 'Permission denied' >&2; return 2; }; ";
        assert!(end(unreadable).unwrap_err().contains("can't tell"));
        assert_eq!(list(unreadable), None);
        assert_eq!(start(unreadable), Some(127));

        // A server still runs, or did, though its tmux is gone.
        let left = run(&format!("cd '{spelled}' && : > \"tmux-$(id -u)/mxl\""));
        assert!(left.status.success());
        assert!(end("").unwrap_err().contains("can't tell"));
        assert_eq!(list(""), None);
        assert_eq!(start(""), Some(127), "a session there is never tried again");

        // With tmux there, an alias for it in the login shell leaves all of this readable.
        // zsh takes one from .zshenv.
        let made = run(&format!(
            "cd '{spelled}' && printf '#!/bin/sh\\necho no server running on /x >&2; exit 1\\n' \
             > bin/tmux && chmod +x bin/tmux"
        ));
        assert!(made.status.success());
        let alias = "shopt -s expand_aliases 2>/dev/null; alias tmux='tmux -2'\n";
        assert_eq!(end(alias), Ok(()));
        assert_eq!(list(alias), Some(Vec::new()));
        assert_eq!(start(alias), Some(1), "tmux itself wasn't started");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_session_isnt_gone_when_its_host_doesnt_answer() {
        let (root, _, _) = host_folder("");
        let session = SessionTarget::new("muxel_fixture_1", Some(Socket::Private));
        let end = |command: &str| {
            let out = run_on_host(command, b"", &root.join("tmp"));
            confirmed_remote_kill(&out, &session, "fixture").map_err(|error| error.to_string())
        };
        let said = end("echo 'Connection timed out' >&2; exit 255");
        assert_eq!(said, Err("Connection timed out".into()));
        let said = end(&format!("exit {}", ssh::TMUX_STILL_ALIVE));
        assert!(said.unwrap_err().contains("still running on fixture"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Ask for a worktree of `repo` as its host would run it, with `home` for the home
    /// folder there.
    fn worktree_on_host(
        home: &Path,
        repo: &Path,
        id: &str,
    ) -> std::result::Result<Option<NewWorktree>, NoWorktree> {
        let dir = format!("shop_{id}");
        let made = home.join(".local/share/muxel/worktrees").join(&dir);
        let check = || {
            stays_in(home, &made);
            git_stays_in(repo);
        };
        check();
        let unix = |path: &Path| ssh::sh_quote(&path.to_string_lossy().replace('\\', "/"));
        let branch = format!("muxel/{id}");
        let repo = repo.to_string_lossy().replace('\\', "/");
        let script = format!(
            "unset XDG_DATA_HOME; export HOME={} GIT_CEILING_DIRECTORIES={}; {}",
            unix(home),
            unix(&std::env::temp_dir()),
            remote_ops::create_worktree(&repo, &dir, &branch)
        );
        let out = run_on_host(&script, b"", home);
        // Also when it says that it made none.
        check();
        let said = String::from_utf8_lossy(&out.stdout);
        let reply = remote_ops::worktree_reply(&said, &branch, ssh_error_message(&out));
        if let Ok(Some(there)) = &reply {
            assert_eq!(there.path, made);
        }
        reply
    }

    #[test]
    fn a_host_makes_a_worktree_on_a_branch_of_its_own() {
        let (home, _, _) = host_folder("");
        let repo = crate::test_support::TestRepo::init();
        let first = repo.commit(&[("a.txt", "one\n")], "one");
        let make = |id: &str| worktree_on_host(&home, repo.path(), id);
        let made = make("0001").unwrap().expect("a worktree");
        assert_eq!(made.base.as_deref(), Some("main"));
        assert!(
            made.path
                .ends_with(".local/share/muxel/worktrees/shop_0001")
        );
        let on = crate::test_support::git_out(&made.path, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert_eq!(
            (on.trim(), made.branch.as_str()),
            ("muxel/0001", "muxel/0001")
        );

        // Never one on another's name, and that one stays.
        std::fs::write(made.path.join("work.txt"), "work").unwrap();
        assert!(matches!(make("0001"), Err(NoWorktree::Failed(_))));
        assert!(made.path.join("work.txt").exists());

        repo.git(&["checkout", "-q", "--detach"]);
        let made = make("0002").unwrap().expect("a worktree");
        assert_eq!(made.base.as_deref(), Some(first.trim()));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_host_that_makes_no_worktree_says_why() {
        let (home, plain, _) = host_folder("plain");
        std::fs::create_dir(&plain).unwrap();
        let make = |repo: &Path| worktree_on_host(&home, repo, "0003");
        // The toggle may stay on for these: the agent starts as it always did.
        assert_eq!(make(&plain), Ok(None));
        assert_eq!(make(&home.join("missing")), Ok(None));

        let repo = crate::test_support::TestRepo::init();
        assert_eq!(make(repo.path()), Err(NoWorktree::NoCommit));

        // git fails with its hook, after it has made the worktree.
        repo.commit(&[("a.txt", "one\n")], "one");
        let hook = repo.path().join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        let script = "echo hers > notes.txt; echo no large files here >&2; exit 2";
        std::fs::write(&hook, format!("#!/bin/sh\n{script}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let failed = make(repo.path());
        let says = "no large files here\nIts folder is still there: ";
        assert!(
            matches!(&failed, Err(NoWorktree::Failed(why)) if why.contains(says)),
            "{failed:?}"
        );
        let made = home.join(".local/share/muxel/worktrees/shop_0003");
        assert!(made.join("notes.txt").exists(), "work in it is lost");
        assert!(
            repo.git(&["branch", "--list", "muxel/*"])
                .contains("muxel/0003")
        );

        // A repository that git can't use is one all the same.
        std::fs::write(plain.join(".git"), "gitdir: nowhere\n").unwrap();
        assert!(matches!(make(&plain), Err(NoWorktree::Failed(_))));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// git refuses a repository that belongs to somebody else.
    #[cfg(windows)]
    #[test]
    fn a_windows_host_tells_no_repository_from_one_that_git_refuses() {
        let none = |path: &Path, somebody_elses: bool| {
            made_by_a_test(path);
            let ask = remote_ops::find_repository(&path.to_string_lossy());
            let mut words = ask.split(' ');
            let mut host = Command::new(words.next().unwrap());
            with_plain_git(&mut host).args(words);
            if somebody_elses {
                host.env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1");
            }
            let out = host.output().unwrap();
            let said = [out.stdout, out.stderr].concat();
            remote_ops::no_repository(&String::from_utf8_lossy(&said))
        };
        let (root, plain, _) = host_folder("it's plain");
        assert!(none(&plain, false), "a folder that isn't there");
        std::fs::create_dir(&plain).unwrap();
        assert!(none(&plain, false));
        let repo = crate::test_support::TestRepo::init();
        assert!(!none(repo.path(), false));
        assert!(!none(repo.path(), true));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pane_starts_nothing_when_its_worktree_is_gone_from_its_host() {
        let (root, folder, spelled) = host_folder("it's a worktree");
        let host = RemoteHost::new("fixture", "unused.invalid");
        let args = ["the-agent".to_string()];
        let command = ssh::ssh_worktree_args(
            &ssh::SshSpec {
                host: &host,
                control_path: "/unused",
                remote_cwd: Some(&spelled),
                program: Some("echo"),
                args: &args,
                use_tmux: false,
                tmux_session: None,
                tmux_socket: None,
                tmux_client_tag: None,
            },
            None,
        );
        let command = format!("export SHELL=/bin/sh; {}", command.last().unwrap());
        let run = || {
            let out = run_on_host(&command, b"", &root.join("tmp"));
            let said = String::from_utf8_lossy(&out.stdout).into_owned();
            (out.status.code(), said)
        };
        let (code, said) = run();
        assert_eq!(code, Some(ssh::PANE_WORKTREE_GONE_EXIT), "{said}");
        assert!(!said.contains("the-agent"), "{said}");
        assert!(!folder.exists());

        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(".git"), "").unwrap();
        assert!(run().1.contains("the-agent"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_remote_read_tells_text_from_what_a_save_would_wipe() {
        let (root, file, spelled) = host_folder("it's a file.md");
        let read = || {
            let script = remote_ops::read_text(muxel_core::RemoteOs::Unix, &spelled, 10);
            editor_text(run_on_host(&script, b"", &root.join("tmp")))
        };
        assert_eq!(read(), Ok(None), "no such file");
        for text in ["", "一\r\n二", "10 bytes.\n"] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(read(), Ok(Some(text.to_string())));
        }
        std::fs::write(&file, "11 bytes..\n").unwrap();
        assert_eq!(read(), Err(Unreadable::TooLarge));
        std::fs::write(&file, b"\xa4\xa4\xa4\xe5\n").unwrap();
        assert_eq!(read(), Err(Unreadable::not_text(b"\xa4\xa4\xa4\xe5\n")));
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(
            read(),
            Err(Unreadable::Failed("not a regular file".to_string()))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_remote_write_cut_short_leaves_the_file_alone() {
        let (root, file, spelled) = host_folder("it's a file.md");
        std::fs::write(&file, "before\n").unwrap();
        let text = "一 after\r\n".as_bytes();
        let script = remote_ops::write_file(muxel_core::RemoteOs::Unix, &spelled, text.len());
        let write = |input: &[u8]| {
            let out = run_on_host(&script, input, &root.join("tmp"));
            let left = std::fs::read_dir(root.join("tmp")).unwrap().count();
            assert_eq!(left, 0, "left its temporary file behind");
            out.status.success()
        };
        // A dropped connection ends the host's stdin like a finished upload.
        for sent in [0, 1, text.len() - 1] {
            assert!(!write(&text[..sent]), "{sent} bytes passed for all of them");
            assert_eq!(std::fs::read(&file).unwrap(), b"before\n", "{sent} bytes");
        }
        assert!(write(text));
        assert_eq!(std::fs::read(&file).unwrap(), text);

        // A new file is made; one in a folder that isn't there fails.
        std::fs::remove_file(&file).unwrap();
        assert!(write(text));
        assert_eq!(std::fs::read(&file).unwrap(), text);
        let lost = remote_ops::write_file(
            muxel_core::RemoteOs::Unix,
            &format!("{spelled}.d/a"),
            text.len(),
        );
        let out = run_on_host(&lost, text, &root.join("tmp"));
        assert!(!out.status.success() && !out.stderr.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn a_remote_write_keeps_the_files_mode_and_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let (root, file, _) = host_folder("run.sh");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let script = remote_ops::write_file(
            muxel_core::RemoteOs::Unix,
            &link.to_string_lossy(),
            "new\n".len(),
        );
        let out = run_on_host(&script, b"new\n", &root.join("tmp"));
        assert!(out.status.success());
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&file).unwrap(), b"new\n");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_save_goes_ahead_only_over_the_text_it_was_edited_from() {
        let opened = Some("opened");
        let change = |now| change_since(now, opened, None, "mine").map_err(|e| e.to_string());
        let some = |text: &str| Ok(Some(text.to_string()));
        // Untouched, already saved by a try that lost its answer, or deleted.
        for now in [some("opened"), some("mine"), Ok(None)] {
            assert!(matches!(change(now), Ok(None)));
        }
        for theirs in ["theirs", ""] {
            assert!(matches!(
                change(some(theirs)),
                Ok(Some(ExternalChange::Modified(now))) if now == theirs
            ));
            // Whatever is there is somebody's where nothing was known of it.
            assert!(matches!(
                change_since(some(theirs), None, None, "mine"),
                Ok(Some(ExternalChange::Modified(now))) if now == theirs
            ));
        }
        for now in [some("mine"), Ok(None)] {
            assert!(matches!(change_since(now, None, None, "mine"), Ok(None)));
        }
        let other = Unreadable::not_text(b"\xff\xfe1\0");
        for reason in [Unreadable::TooLarge, Unreadable::not_text(b"\xff\xfe2\0")] {
            assert!(matches!(
                change(Err(reason.clone())),
                Ok(Some(ExternalChange::Unavailable(now))) if now == reason
            ));
            // The answer holds for what was asked about, and only that.
            let kept = |now| change_since(now, opened, Some(&reason), "mine");
            assert!(matches!(kept(Err(reason.clone())), Ok(None)));
            assert!(matches!(kept(some("theirs")), Ok(Some(_))));
            assert!(matches!(kept(Err(other.clone())), Ok(Some(_))));
        }
        assert!(matches!(
            change(Err(Unreadable::Failed("no connection".into()))),
            Err(error) if error == "no connection"
        ));
    }

    /// Two editors have the same file, and the second is saved while the first save is between
    /// comparing and writing.
    #[test]
    fn the_second_of_two_saves_at_the_same_time_finds_what_the_first_wrote() {
        let file = (Some(uuid::Uuid::new_v4()), Path::new("/project/notes.md"));
        let there = &Mutex::new("opened".to_string());
        let save = move |text: &str, before_write: &dyn Fn()| {
            let read = |_| Ok(Some(there.lock().unwrap().clone()));
            let write = || {
                before_write();
                *there.lock().unwrap() = text.to_string();
                Ok(())
            };
            let known = &mut Some("opened".to_string());
            save_text(file, known, None, text, read, write)
        };
        let (compared, has_compared) = std::sync::mpsc::channel();
        let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let first = scope.spawn(move || {
                save("first", &|| {
                    compared.send(()).unwrap();
                    may_go_on.recv().unwrap();
                })
            });
            has_compared.recv().unwrap();
            let second = scope.spawn(move || save("second", &|| ()));
            // Long enough for the second to go by, if it could.
            let until = Instant::now() + Duration::from_millis(300);
            while !second.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            go_on.send(()).unwrap();
            assert!(matches!(first.join().unwrap(), Ok(None)));
            assert!(matches!(
                second.join().unwrap(),
                Ok(Some(ExternalChange::Modified(now))) if now == "first"
            ));
        });
        assert_eq!(*there.lock().unwrap(), "first");
    }

    /// Nothing opens a file past the editor's limit, but one can grow past it there.
    #[test]
    fn a_text_that_grew_past_the_editors_limit_still_saves() {
        let path = std::env::temp_dir().join(format!("muxel-grown-{}", uuid::Uuid::new_v4()));
        let grown = "a".repeat(crate::editor::MAX_EDITOR_BYTES as usize + 1);
        let mut known = Some("a".to_string());
        std::fs::write(&path, "a").unwrap();
        for text in [grown.as_str(), "b"] {
            let saved = save_local_text(&path, &mut known, None, text);
            assert!(matches!(saved, Ok(None)));
            assert!(std::fs::read_to_string(&path).unwrap() == text);
        }
        let _ = std::fs::remove_file(path);
    }

    /// [`remote_ops::branches`]' Unix command, run here by a Unix shell as ssh
    /// runs it there, after `prelude` (a stand-in for that host's git).
    fn remote_branches_here(dir: &Path, prelude: &str) -> std::io::Result<std::process::Output> {
        let script = remote_ops::branches(
            muxel_core::RemoteOs::Unix,
            &dir.to_string_lossy().replace('\\', "/"),
        );
        host_sh()
            .arg("-c")
            .arg(format!("{prelude}{script}"))
            // A folder outside any repository stays outside one.
            .env("GIT_CEILING_DIRECTORIES", std::env::temp_dir())
            .stdin(Stdio::null())
            .output()
    }

    /// git before 1.9 dies at `%(HEAD)` as today's does at a field it doesn't
    /// know. That reads as git's failure, with what git said; a folder with no
    /// repository reads as no branch, as it did before the listing could fail.
    #[test]
    fn a_remote_git_that_cant_list_branches_says_so() {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("a.txt", "one\n")], "one");
        let old_git = "git() { case \"$*\" in *'%(HEAD)'*) \
                       echo 'fatal: unknown field name: HEAD' >&2; return 128;; esac; \
                       command git \"$@\"; }; ";
        assert_eq!(
            remote_branch_read(remote_branches_here(repo.path(), old_git)),
            BranchRead::Failed("fatal: unknown field name: HEAD".into())
        );
        assert_eq!(
            remote_branch_read(remote_branches_here(repo.path(), "")),
            BranchRead::Read(Some("main".into()), vec!["main".into()])
        );
        // git before 1.8.5 has no `-C` either, so the listing fails before it
        // reaches `%(HEAD)`; telling a repository apart mustn't need `-C`.
        let older_git = "git() { case \" $* \" in *' -C '*) \
                         echo 'Unknown option: -C' >&2; return 129;; esac; \
                         command git \"$@\"; }; ";
        assert_eq!(
            remote_branch_read(remote_branches_here(repo.path(), older_git)),
            BranchRead::Failed("Unknown option: -C".into())
        );
        let plain = crate::test_support::short_temp_path();
        std::fs::create_dir_all(&plain).unwrap();
        let read = remote_branch_read(remote_branches_here(&plain, ""));
        let older = remote_branch_read(remote_branches_here(&plain, older_git));
        let _ = std::fs::remove_dir_all(&plain);
        assert_eq!(read, BranchRead::Read(None, Vec::new()), "no repository");
        assert_eq!(
            older,
            BranchRead::Read(None, Vec::new()),
            "nor with that git"
        );
        // A folder that's gone is no repository either, wherever ssh starts.
        let gone = remote_branch_read(remote_branches_here(&plain, older_git));
        assert_eq!(
            gone,
            BranchRead::Read(None, Vec::new()),
            "a folder that's gone"
        );
    }

    /// ssh's own failure is 255; sshpass's wrong password is 5 and its unknown
    /// host key 6. None of them is git's, whatever they printed.
    #[test]
    fn a_failure_before_git_ran_is_not_blamed_on_git() {
        for code in [255, 5, 6] {
            // The shell has to run, or this reads Unknown for the wrong reason.
            let out = host_sh()
                .arg("-c")
                .arg(format!("echo 'Permission denied' >&2; exit {code}"))
                .stdin(Stdio::null())
                .output()
                .expect("the host shell runs");
            assert_eq!(out.status.code(), Some(code), "the host shell exits {code}");
            assert_eq!(
                remote_branch_read(Ok(out)),
                BranchRead::Unknown,
                "exit {code}"
            );
        }
        let missing = command("muxel-no-such-ssh").output();
        assert_eq!(remote_branch_read(missing), BranchRead::Unknown);
    }

    #[test]
    fn review_close_retry_cannot_kill_when_the_original_generation_is_gone() {
        let target = SessionTarget::new("same-name-replacement", Some(Socket::Private));
        // The expected generation no longer exists. A name still present on
        // that server can be a peer's replacement, never permission to kill it.
        close_local_tmux_with(
            &target,
            Instant::now() + Duration::from_secs(2),
            |_, _| Ok(false),
            |_, _| panic!("kill reached the replacement after the original generation was gone"),
        )
        .unwrap();
    }

    #[test]
    fn local_close_resolves_legacy_owner_and_shares_one_deadline_without_migration() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let killed = std::cell::Cell::new(false);
        let probes = std::cell::RefCell::new(Vec::new());
        let target = SessionTarget::new("work", None);
        close_local_tmux_with(
            &target,
            deadline,
            |socket, observed_deadline| {
                assert_eq!(observed_deadline, deadline);
                probes.borrow_mut().push(socket.clone());
                Ok(!killed.get() && *socket == Socket::Default)
            },
            |owner, observed_deadline| {
                assert_eq!(observed_deadline, deadline);
                assert_eq!(owner.name, "work");
                assert_eq!(owner.socket, Some(Socket::Default));
                killed.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert!(killed.get());
        assert_eq!(
            *probes.borrow(),
            [
                Socket::Private,
                Socket::Default,
                Socket::Default,
                Socket::Default
            ]
        );
    }

    #[test]
    fn local_close_keeps_named_owner_and_fails_closed_on_uncertain_or_live_session() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let target = SessionTarget::new("work", Some(Socket::Named("recorded-peer".into())));
        let killed = std::cell::Cell::new(false);
        assert!(
            close_local_tmux_with(
                &target,
                deadline,
                |socket, _| {
                    assert_eq!(Some(socket), target.socket.as_ref());
                    Ok(true)
                },
                |owner, _| {
                    assert_eq!(owner, &target);
                    killed.set(true);
                    Ok(())
                },
            )
            .is_err()
        );
        let uncertain = SessionTarget::new("work", None);
        assert!(
            close_local_tmux_with(
                &uncertain,
                deadline,
                |_, _| anyhow::bail!("socket discovery timed out"),
                |_, _| panic!("unconfirmed legacy owner must never be killed"),
            )
            .is_err()
        );
        assert!(
            close_local_tmux_with(
                &target,
                deadline,
                |socket, _| {
                    assert_eq!(Some(socket), target.socket.as_ref());
                    Ok(true)
                },
                |_, _| anyhow::bail!("kill timed out"),
            )
            .is_err()
        );
    }

    #[test]
    fn local_close_expired_deadline_refuses_before_running_a_command() {
        let target = SessionTarget::new("work", Some(Socket::Private));
        assert!(close_local_tmux(&target, uuid::Uuid::new_v4(), false, Instant::now()).is_err());
    }

    #[test]
    fn cancelled_remote_restart_refuses_before_planning_a_kill() {
        let planned = std::cell::Cell::new(false);
        let result = guarded_remote_restart(
            || None::<()>,
            || {
                planned.set(true);
                Ok(())
            },
            || panic!("cancelled restart must not plan migration or verification"),
        );
        assert!(result.is_err());
        assert!(!planned.get());
    }

    #[test]
    fn remote_restart_rechecks_admission_before_migration_after_a_kill() {
        let active = std::cell::Cell::new(true);
        let migrated = std::cell::Cell::new(false);
        let admissions = std::cell::Cell::new(0);
        let result = guarded_remote_restart(
            || {
                admissions.set(admissions.get() + 1);
                active.get().then_some(())
            },
            || {
                active.set(false); // Hold lands while the admitted kill runs.
                Ok(())
            },
            || {
                migrated.set(true);
                Ok(SessionTarget::new("work", Some(Socket::Private)))
            },
        );
        assert!(result.is_err());
        assert_eq!(admissions.get(), 2);
        assert!(!migrated.get());
    }

    #[test]
    fn remote_restart_retains_each_command_guard_until_its_operation_returns() {
        struct Guard<'a>(&'a std::cell::Cell<usize>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() - 1);
            }
        }
        let in_flight = std::cell::Cell::new(0);
        let target = SessionTarget::new("work", Some(Socket::Private));
        let result = guarded_remote_restart(
            || {
                in_flight.set(in_flight.get() + 1);
                Some(Guard(&in_flight))
            },
            || {
                assert_eq!(in_flight.get(), 1);
                Ok(())
            },
            || {
                assert_eq!(in_flight.get(), 1);
                Ok(target.clone())
            },
        );
        assert_eq!(result.unwrap(), target);
        assert_eq!(in_flight.get(), 0);
        assert!(
            guarded_remote_restart(
                || {
                    in_flight.set(in_flight.get() + 1);
                    Some(Guard(&in_flight))
                },
                || anyhow::bail!("kill failed"),
                || panic!("failed kill must not migrate"),
            )
            .is_err()
        );
        assert_eq!(in_flight.get(), 0);
    }

    #[test]
    fn launch_inventory_pins_the_profile_and_preserves_named_owner_coverage() {
        let root = Path::new("/isolated-migration");
        let isolated = Socket::isolated(root);
        for prior in [
            None,
            Some(Socket::Private),
            Some(Socket::Default),
            Some(Socket::Isolated(1)),
            Some(Socket::Named("peer '名".into())),
        ] {
            let saved = SessionTarget::new("exact name ", prior);
            let (target, sockets) = tmux_launch_inventory(&saved, Some(root));
            assert_eq!(target.name, saved.name);
            assert_eq!(target.socket, Some(isolated.clone()));
            assert_eq!(sockets, std::slice::from_ref(&isolated));
            assert_eq!(
                confirmed_tmux_respawn_target(&target, |_| panic!("global migration probe"))
                    .unwrap(),
                target
            );
            let reply = "exact name \n:muxel-listed:0\n";
            let rows = ssh::parse_session_listings_for_migration_on(reply, &sockets).unwrap();
            assert_eq!(rows[0].target(), target);
            assert!(ssh::parse_session_listings_for_migration_on(reply, &Socket::BOTH).is_none());
        }
        let named = SessionTarget::new("work", Some(Socket::Named("peer '名".into())));
        let (target, sockets) = tmux_launch_inventory(&named, None);
        assert_eq!(target, named);
        assert_eq!(sockets, named.socket.as_slice());
        for owner in [None, Some(Socket::Private), Some(Socket::Default)] {
            let saved = SessionTarget::new("work", owner);
            assert_eq!(
                tmux_launch_inventory(&saved, None),
                (saved, Socket::BOTH.to_vec())
            );
        }
    }

    fn hanging_tmux_command() -> Command {
        if cfg!(windows) {
            let powershell = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32/WindowsPowerShell/v1.0/powershell.exe");
            let mut cmd = command(powershell);
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Start-Sleep -Seconds 30",
            ]);
            cmd
        } else {
            let mut cmd = command("/bin/sh");
            cmd.args(["-c", "sleep 30"]);
            cmd
        }
    }

    fn assert_one_tmux_child_reaped(lifecycle: &GitEnv) {
        assert_eq!(lifecycle.spawned.load(Ordering::SeqCst), 1);
        let mut reaped = lifecycle.reaped.as_ref().unwrap().lock().unwrap();
        assert_eq!(reaped.len(), 1);
        assert!(reaped[0].try_wait().unwrap().is_some());
    }

    #[test]
    fn claim_cleanup_stops_a_command_that_does_not_finish() {
        let lifecycle = GitEnv::for_tests();
        let started = Instant::now();
        let err = run_claim_command(
            hanging_tmux_command(),
            started + Duration::from_millis(50),
            &lifecycle,
        )
        .expect_err("a 30-second command must not finish within 50 ms");
        assert!(err.to_string().contains("timed out"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_one_tmux_child_reaped(&lifecycle);
    }

    fn shell_command(script: &str) -> Command {
        if cfg!(windows) {
            let mut cmd = command("cmd.exe");
            cmd.args(["/D", "/C", script]);
            cmd
        } else {
            let mut cmd = command("/bin/sh");
            cmd.args(["-c", script]);
            cmd
        }
    }

    #[test]
    fn forced_claim_publish_and_readback_share_one_deadline() {
        // A stalled write stops at the deadline and the readback never runs.
        let lifecycle = GitEnv::for_tests();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(200);
        let err = publish_claim_until(
            hanging_tmux_command(),
            || Ok(shell_command("echo never")),
            deadline,
            &lifecycle,
        )
        .expect_err("a stalled publish must not hold the prompt");
        assert!(err.to_string().contains("timed out"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_one_tmux_child_reaped(&lifecycle);

        // The readback gets only what is left of the same deadline.
        let lifecycle = GitEnv::for_tests();
        let started = Instant::now();
        let err = publish_claim_until(
            shell_command("exit 0"),
            || Ok(hanging_tmux_command()),
            started + Duration::from_secs(1),
            &lifecycle,
        )
        .expect_err("a stalled readback must not hold the prompt");
        assert!(err.to_string().contains("timed out"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(lifecycle.spawned.load(Ordering::SeqCst), 2);

        let lifecycle = GitEnv::for_tests();
        let read = publish_claim_until(
            shell_command("exit 0"),
            || Ok(shell_command("echo v1-claim")),
            Instant::now() + Duration::from_secs(10),
            &lifecycle,
        )
        .unwrap();
        assert_eq!(read.as_deref(), Some("v1-claim"));
    }

    /// A host on this machine that takes a while to say its first line, and then says nothing
    /// more. The receiver hears of each connection that goes on after that line, and of each
    /// that ends.
    fn host_that_falls_silent(
        hello: Duration,
    ) -> (RemoteHost, std::sync::mpsc::Receiver<&'static str>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut host = RemoteHost::new("fixture", "127.0.0.1");
        host.port = Some(listener.local_addr().unwrap().port());
        let (heard, events) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, heard) = (stream.unwrap(), heard.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(hello);
                    let _ = stream.write_all(b"SSH-2.0-fixture\r\n");
                    // Before the host's first line, ssh says no more than its own.
                    let (mut bytes, mut sent, mut went_on) = ([0; 4096], 0, false);
                    while let Ok(count @ 1..) = stream.read(&mut bytes) {
                        sent += count;
                        if sent > 500 && !went_on {
                            went_on = true;
                            let _ = heard.send("went on");
                        }
                    }
                    let _ = heard.send("ended");
                });
            }
        });
        (host, events)
    }

    /// `ctl` asks an agent's host who is using it before a send, and takes no other send to
    /// that pane until this has ended. A slow connection is no reason to give up, a host that
    /// falls silent is.
    #[test]
    fn a_claim_command_waits_for_the_connection_but_not_for_a_silent_host() {
        let mut ssh = command("ssh");
        ssh.arg("-V").stdin(Stdio::null()).stdout(Stdio::null());
        if ssh.stderr(Stdio::null()).status().is_err() {
            eprintln!("ssh is not installed; skipping");
            return;
        }
        // ssh gives the host 15 seconds for its first line, and then waits for a minute.
        let (host, events) = host_that_falls_silent(Duration::from_secs(12));
        let loc = RepoLoc::remote(host, "/work".into(), "/unused".into(), None);
        let loc = std::sync::Arc::new(loc);
        type Ask = fn(&RepoLoc, &SessionTarget) -> String;
        let commands: [(&str, Ask); 4] = [
            ("probe", |loc, session| {
                format!("{:?}", tmux_claim_write(loc, session))
            }),
            ("read", |loc, session| {
                format!("{:?}", tmux_option(loc, session, "@claim"))
            }),
            ("write", |loc, session| {
                let write = ClaimWrite::Unconditional;
                let written = set_tmux_claim(loc, session, "@claim", write, None, "mine");
                format!("{written:?}")
            }),
            ("repair", |loc, session| {
                let repaired = normalize_tmux_option_if_raw(loc, session, "@claim", "a", "b");
                format!("{repaired:?}")
            }),
        ];
        let asked = Instant::now();
        let (answer, answers) = std::sync::mpsc::channel();
        for (name, run) in commands {
            let (loc, answer) = (loc.clone(), answer.clone());
            std::thread::spawn(move || {
                let session = SessionTarget::new("muxel_fixture", Some(Socket::Private));
                let _ = answer.send((name, run(&loc, &session)));
            });
        }
        for _ in commands {
            let left = Duration::from_secs(45).saturating_sub(asked.elapsed());
            let Ok((name, said)) = answers.recv_timeout(left) else {
                panic!("a command was still waiting after {:?}", asked.elapsed());
            };
            eprintln!("{name} after {:?}: {said}", asked.elapsed());
            let unanswered = said.starts_with("Err(") && said.contains("answer");
            assert!(unanswered, "{name}: {said}");
        }
        // None was given up before the host's first line, and none is left.
        let next = || events.recv_timeout(Duration::from_secs(5)).ok();
        let mut heard: Vec<&str> = std::iter::from_fn(next).take(8).collect();
        heard.sort_unstable();
        assert_eq!(heard, [["ended"; 4], ["went on"; 4]].concat());
    }

    #[test]
    fn only_a_new_connection_gets_time_to_come_up() {
        let within = |option: &str, control_path: &str| {
            let mut host = RemoteHost::new("fixture", "unused.invalid");
            host.extra_options = vec!["Compression=no".into(), option.into()];
            let loc = RepoLoc::remote(host, "/work".into(), control_path.into(), None);
            time_to_connect(&loc).as_secs()
        };
        assert_eq!(
            time_to_connect(&RepoLoc::Local("/work".into())).as_secs(),
            0
        );
        for (option, seconds) in [
            ("", 15),
            ("ConnectTimeout=40", 40),
            ("connecttimeout = 40", 40),
            // Longer than anyone waits for the answer, or without a limit.
            ("ConnectTimeout=300", 70),
            ("ConnectTimeout=0", 70),
            ("ConnectTimeout=none", 70),
        ] {
            assert_eq!(within(option, "/unused"), seconds, "{option}");
        }
        #[cfg(unix)]
        {
            let name = uuid::Uuid::new_v4().simple().to_string();
            let path = std::env::temp_dir().join(&name[..8]);
            let shared = std::os::unix::net::UnixListener::bind(&path).unwrap();
            let up = within("", path.to_str().unwrap());
            drop(shared);
            assert!(path.exists());
            // A program that another test is starting has a copy of the socket until it runs.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::os::unix::net::UnixStream::connect(&path).is_ok() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the socket stays open"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let killed = within("", path.to_str().unwrap());
            let _ = std::fs::remove_file(&path);
            assert_eq!([up, killed], [0, 15]);
        }
        // One that hangs takes nobody, and whoever asks it would wait for good. macOS
        // refuses them.
        #[cfg(target_os = "linux")]
        {
            use std::os::{fd::AsRawFd as _, unix::net};
            let name = uuid::Uuid::new_v4().simple().to_string();
            let path = std::env::temp_dir().join(&name[..8]);
            let hangs = net::UnixListener::bind(&path).unwrap();
            // SAFETY: the socket is open. This leaves room for one, which is taken.
            assert_eq!(unsafe { libc::listen(hangs.as_raw_fd(), 0) }, 0);
            let _first = net::UnixStream::connect(&path).unwrap();
            let (answer, seconds) = std::sync::mpsc::channel();
            let control_path = path.to_str().unwrap().to_owned();
            std::thread::spawn(move || answer.send(within("", &control_path)));
            let seconds = seconds.recv_timeout(Duration::from_secs(20));
            let _ = std::fs::remove_file(&path);
            assert_eq!(seconds, Ok(15));
        }
    }

    #[test]
    fn claim_write_is_probed_once_per_host_and_an_unanswered_probe_is_retried() {
        let hosts = Mutex::new(HashMap::new());
        let probes = std::cell::Cell::new(0);
        let probe = |answer: Option<ClaimWrite>| {
            probes.set(probes.get() + 1);
            Ok(answer)
        };
        // One that ran out of time says nothing, and isn't remembered either.
        assert_eq!(
            claim_write_cached(&hosts, "ssh:old".into(), || Err(TmuxUnanswered)),
            Err(TmuxUnanswered)
        );
        // Unreachable tmux: try conditionally now, and probe again next time.
        assert_eq!(
            claim_write_cached(&hosts, "ssh:old".into(), || probe(None)),
            Ok(ClaimWrite::Conditional)
        );
        assert_eq!(
            claim_write_cached(&hosts, "ssh:old".into(), || probe(Some(
                ClaimWrite::Unconditional
            ))),
            Ok(ClaimWrite::Unconditional)
        );
        assert_eq!(
            claim_write_cached(&hosts, "ssh:old".into(), || probe(Some(
                ClaimWrite::Conditional
            ))),
            Ok(ClaimWrite::Unconditional),
            "a host's answer is remembered"
        );
        assert_eq!(probes.get(), 2);
        assert_eq!(
            claim_write_cached(&hosts, "local".into(), || probe(Some(
                ClaimWrite::Conditional
            ))),
            Ok(ClaimWrite::Conditional)
        );
        assert_eq!(probes.get(), 3);
    }

    #[test]
    fn claim_probes_are_keyed_by_the_tmux_host() {
        let remote = |user: &str, hostname: &str, port| {
            let mut host = RemoteHost::new("label", hostname);
            host.user = user.into();
            host.port = port;
            RepoLoc::remote(host, "/srv".into(), "/tmp/cm".into(), None)
        };
        assert_eq!(tmux_host(&RepoLoc::Local("/a".into())), "local");
        assert_eq!(tmux_host(&RepoLoc::Local("/b".into())), "local");
        assert_eq!(
            tmux_host(&remote("me", "box", None)),
            tmux_host(&remote("me", "box", Some(22)))
        );
        assert_ne!(
            tmux_host(&remote("me", "box", None)),
            tmux_host(&remote("you", "box", None))
        );
        assert_ne!(
            tmux_host(&remote("me", "box", None)),
            tmux_host(&remote("me", "box", Some(2222)))
        );
    }

    #[test]
    fn migration_probe_timeout_reaps_the_child_and_does_not_authorize_absence() {
        let lifecycle = GitEnv::for_tests();
        let started = Instant::now();
        let error = run_tmux_output_with(
            hanging_tmux_command(),
            started + Duration::from_millis(50),
            &lifecycle,
        )
        .expect_err("a hung query cannot confirm an empty server");
        assert!(error.to_string().contains("timed out"), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_one_tmux_child_reaped(&lifecycle);
    }

    #[test]
    fn migration_probe_expired_deadline_does_not_spawn() {
        let lifecycle = GitEnv::for_tests();
        assert!(run_tmux_output_with(hanging_tmux_command(), Instant::now(), &lifecycle).is_err());
        assert_eq!(lifecycle.spawned.load(Ordering::SeqCst), 0);
    }

    /// A probe that exits at once is seen within about its own run time, not a
    /// whole 50 ms poll step; a long wait still polls every 50 ms.
    #[test]
    fn exit_polls_start_short_and_back_off_to_fifty_ms() {
        let mut pauses = Vec::new();
        let mut pause = None;
        for _ in 0..9 {
            let next = next_exit_poll(pause);
            pauses.push(next.as_millis());
            pause = Some(next);
        }
        assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 50, 50, 50]);
    }

    /// A spawn that fails with NotFound, as running a tmux muxel can't find does.
    fn tmux_not_found() -> anyhow::Error {
        anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::NotFound))
            .context("starting tmux probe")
    }

    /// No tmux to run: a kill has nothing muxel could stop, but a probe is no
    /// answer, so it never authorizes a move off Default. A tmux outside the
    /// `PATH` muxel started with (MacPorts' `/opt/local/bin` when muxel is opened
    /// from the Dock, say) may still be running the agent there.
    #[test]
    fn a_missing_tmux_never_moves_a_pane_off_default() {
        let missing = || command("muxel-test-no-such-tmux");
        let deadline = Instant::now() + Duration::from_secs(5);
        let error = has_session_reply(missing(), "work", deadline).unwrap_err();
        assert!(tmux_missing(&error), "{error:#}");
        kill_session_reply(missing(), deadline).unwrap();
        assert!(tmux_missing(&tmux_not_found()));
        assert!(!tmux_missing(&anyhow::anyhow!("tmux probe timed out")));

        let on_default = SessionTarget::new("owned", Some(Socket::Default));
        let legacy = SessionTarget::new("owned", None);
        // Launch: the recorded binding is kept, so the launch fails on it as before.
        for session in [&on_default, &legacy] {
            assert_eq!(
                local_tmux_launch_target_with(session, |_| Err(tmux_not_found())).unwrap(),
                *session
            );
        }
        // Any other probe failure still stops the launch.
        assert!(
            local_tmux_launch_target_with(&on_default, |_| Err(anyhow::anyhow!("denied"))).is_err()
        );
        // Restart, before anything is saved: nothing is saved or killed.
        for session in [&on_default, &legacy] {
            let (result, _, steps) = local_restart_on(session.clone(), |_| Err(tmux_not_found()));
            assert_eq!(result.unwrap(), (session.clone(), session.clone()));
            assert!(steps.is_empty(), "{steps:?}");
        }
        // Restart, once killed: the confirmation can't say Default is safe to leave.
        let mut killed = false;
        let next = kill_tmux_session_confirmed_with(
            &on_default,
            || {
                killed = true;
                Ok(())
            },
            |_| Err(tmux_not_found()),
        )
        .unwrap();
        assert!(killed);
        assert_eq!(next, on_default);
        // tmux there, the same confirmation moves it once both servers answer.
        let next = kill_tmux_session_confirmed_with(&on_default, || Ok(()), |_| Ok(false)).unwrap();
        assert_eq!(next.socket, Some(Socket::Private));
    }

    /// The message a namesake refusal shows points at what actually ends it.
    #[test]
    fn a_namesake_refusal_names_a_way_out_that_exists() {
        let target = SessionTarget::new("owned", Some(Socket::Default));
        let error = confirmed_tmux_respawn_target(&target, |socket| Ok(socket == &Socket::Private))
            .unwrap_err()
            .to_string();
        assert!(error.contains("sharing this project's layout"), "{error}");
        assert!(error.contains("restart the pane"), "{error}");
        assert!(!error.contains("Refresh the project layout"), "{error}");
    }

    /// The order a local restart works in, on fake servers: `probes` records each
    /// `has-session` (server, answer), `steps` the save and the kill.
    fn local_restart(
        session: SessionTarget,
        running: &[Socket],
        save_ok: bool,
    ) -> (
        Result<(SessionTarget, SessionTarget)>,
        Vec<Socket>,
        Vec<&'static str>,
    ) {
        local_restart_with(session, |socket| Ok(running.contains(socket)), save_ok)
    }

    /// [`local_restart`] on any `answer`, with the save succeeding.
    fn local_restart_on(
        session: SessionTarget,
        answer: impl Fn(&Socket) -> Result<bool>,
    ) -> (
        Result<(SessionTarget, SessionTarget)>,
        Vec<Socket>,
        Vec<&'static str>,
    ) {
        local_restart_with(session, answer, true)
    }

    fn local_restart_with(
        session: SessionTarget,
        answer: impl Fn(&Socket) -> Result<bool>,
        save_ok: bool,
    ) -> (
        Result<(SessionTarget, SessionTarget)>,
        Vec<Socket>,
        Vec<&'static str>,
    ) {
        let probes = std::cell::RefCell::new(Vec::new());
        let steps = std::cell::RefCell::new(Vec::new());
        let probe = |socket: &Socket| {
            probes.borrow_mut().push(socket.clone());
            answer(socket)
        };
        let result = restart_local_tmux_with(
            &session,
            probe,
            |_| {
                steps.borrow_mut().push("save");
                if save_ok {
                    Ok(())
                } else {
                    bail!("couldn't save the tmux session owner before restart")
                }
            },
            |owner| {
                steps.borrow_mut().push("kill");
                kill_tmux_session_confirmed_with(
                    owner,
                    || Ok(()),
                    |socket| {
                        // The owner's session is gone once killed.
                        Ok(socket != owner.socket.as_ref().unwrap() && answer(socket)?)
                    },
                )
            },
        );
        (result, probes.into_inner(), steps.into_inner())
    }

    #[test]
    fn a_local_restart_saves_the_owner_before_it_kills() {
        let named = Socket::Named("peer".into());
        for socket in [Socket::Private, named.clone()] {
            let target = SessionTarget::new("work", Some(socket.clone()));
            let (result, probes, steps) =
                local_restart(target.clone(), std::slice::from_ref(&socket), true);
            assert_eq!(result.unwrap(), (target.clone(), target.clone()));
            assert!(probes.is_empty(), "a recorded owner needs no lookup");
            assert_eq!(steps, ["save", "kill"]);

            // A failed save stops before anything is killed.
            let (result, _, steps) = local_restart(target, &[socket], false);
            assert!(format!("{:#}", result.unwrap_err()).contains("couldn't save"));
            assert_eq!(steps, ["save"]);
        }
        // A legacy binding is resolved first, and that owner is what gets saved.
        let (result, probes, steps) =
            local_restart(SessionTarget::new("work", None), &[Socket::Default], true);
        let (owner, next) = result.unwrap();
        assert_eq!(owner.socket, Some(Socket::Default));
        assert_eq!(next.socket, Some(Socket::Private));
        assert_eq!(probes[..2], [Socket::Private, Socket::Default]);
        assert_eq!(steps, ["save", "kill"]);
    }

    /// With a live Default session and a namesake on `mxl`, the kill would leave the
    /// pane with nothing to start: the restart refuses first, agent untouched.
    #[test]
    fn a_local_restart_checks_for_a_namesake_before_it_kills() {
        let target = SessionTarget::new("owned", Some(Socket::Default));
        let (result, probes, steps) =
            local_restart(target.clone(), &[Socket::Default, Socket::Private], true);
        assert!(result.unwrap_err().to_string().contains("restart the pane"));
        assert_eq!(probes, [Socket::Private]);
        assert!(steps.is_empty(), "neither saved nor killed");

        // Without one, it moves off Default once the old session is gone.
        let (result, _, steps) = local_restart(target.clone(), &[Socket::Default], true);
        let (owner, next) = result.unwrap();
        assert_eq!(owner, target);
        assert_eq!(next, SessionTarget::new("owned", Some(Socket::Private)));
        assert_eq!(steps, ["save", "kill"]);
    }

    #[test]
    fn claim_cleanup_deadline_includes_a_hung_socket_probe() {
        let lifecycle = GitEnv::for_tests();
        let started = Instant::now();
        let mut probed = Vec::new();
        let err = bounded_tmux_socket(
            &"work".into(),
            started + Duration::from_millis(50),
            &lifecycle,
            |socket| {
                probed.push(socket);
                hanging_tmux_command()
            },
        )
        .expect_err("socket discovery must obey the cleanup deadline");
        assert!(err.to_string().contains("timed out"), "{err:#}");
        assert_eq!(
            probed,
            [Socket::Private],
            "a failed probe must not fall through to another server"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_one_tmux_child_reaped(&lifecycle);
    }

    #[test]
    fn claim_cleanup_reuses_the_known_socket_without_probing() {
        let lifecycle = GitEnv::for_tests();
        let target = SessionTarget::new("work", Some(Socket::Default));
        let socket = bounded_tmux_socket(
            &target,
            Instant::now() + Duration::from_secs(2),
            &lifecycle,
            |_| panic!("a known owner must not probe either server"),
        )
        .unwrap();
        assert_eq!(socket, Socket::Default);
        assert_eq!(lifecycle.spawned.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn negative_tmux_capability_reprobes_after_upgrade_and_caches_success() {
        let supported = std::sync::OnceLock::new();
        for version in ["tmux 3.1c", "unknown", "tmux 3.2a"] {
            assert_eq!(
                cached_tmux_session_env_support(&supported, || {
                    muxel_core::tmux::session_env_supported(version)
                }),
                muxel_core::tmux::session_env_supported(version)
            );
        }
        assert!(cached_tmux_session_env_support(&supported, || panic!(
            "positive result should be cached"
        )));
    }

    #[test]
    fn transport_failure_vs_command_failure() {
        // ssh's own transport/auth error (255) is a connection failure.
        assert!(is_ssh_transport_failure(SshAuth::Agent, Some(255)));
        assert!(is_ssh_transport_failure(SshAuth::Password, Some(255)));
        // sshpass auth failure (e.g. wrong password = 5) is too.
        assert!(is_ssh_transport_failure(SshAuth::Password, Some(5)));
        // A remote command exiting non-zero (e.g. `test -d` = 1 for a missing
        // dir) is NOT a connection failure — it's a path problem.
        assert!(!is_ssh_transport_failure(SshAuth::Key, Some(1)));
        assert!(!is_ssh_transport_failure(SshAuth::Password, Some(1)));
        // sshpass codes 2..=6 only apply to password auth, not key/agent.
        assert!(!is_ssh_transport_failure(SshAuth::Key, Some(5)));

        // A conversation isn't called expired because its ssh was killed.
        assert!(ended_on_host(SshAuth::Key, Some(1), false));
        for (code, cut_off) in [(Some(255), false), (Some(1), true), (None, false)] {
            assert!(!ended_on_host(SshAuth::Key, code, cut_off), "{code:?}");
        }
    }

    #[test]
    fn sshpass_pty_failure_is_recognized() {
        // What macOS sshpass printed when `posix_openpt` failed transiently.
        let seen = b"Failed to get a pseudo terminal: Unknown error: -6\n";
        assert!(is_sshpass_pty_failure(Some(3), seen));
        assert!(is_sshpass_pty_failure(
            Some(3),
            b"Failed to unlock pseudo terminal: Device not configured\n"
        ));
        assert!(is_sshpass_pty_failure(
            Some(3),
            b"Failed to change pseudo terminal's permission: Permission denied\n"
        ));
        // Another exit code is something else (e.g. a remote command's own status).
        assert!(!is_sshpass_pty_failure(Some(1), seen));
        assert!(!is_sshpass_pty_failure(None, seen));
        // A real connection/auth failure is not retried.
        assert!(!is_sshpass_pty_failure(
            Some(3),
            b"ssh: connect to host h port 22: Connection refused\n"
        ));
        assert!(!is_sshpass_pty_failure(Some(5), b""));
    }

    /// The host's agent lookup, run here as the far side would run it: through
    /// `sh`, with a login shell that prints a banner and adds the bin dir an
    /// agent was installed into, as a user's rc files do.
    #[cfg(unix)]
    #[test]
    fn remote_program_lookup_finds_agents_on_the_login_shell_path() {
        let root =
            std::env::temp_dir().join(format!("muxel-remote-programs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let exe = |path: &Path, body: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            crate::test_support::write_program(path, body);
        };
        // `pi` is only on the login shell's PATH (an npm or nvm prefix), `amp`
        // sits in `~/.local/bin`, and `codex` isn't installed at all. Prefixed,
        // so a real agent in a fallback dir like /usr/local/bin can't answer.
        exe(&root.join("npm/bin/muxel-test-pi"), "#!/bin/sh\n");
        exe(&root.join("home/.local/bin/muxel-test-amp"), "#!/bin/sh\n");
        exe(
            &root.join("login-shell"),
            &format!(
                "#!/bin/sh\necho 'Welcome to the host'\nPATH={}:$PATH\nshift\nexec /bin/sh -c \"$1\"\n",
                root.join("npm/bin").display()
            ),
        );
        let programs = ["muxel-test-amp", "muxel-test-codex", "muxel-test-pi"].map(String::from);
        let found = |shell: &Path| {
            let out = Command::new("/bin/sh")
                .arg("-c")
                .arg(remote_ops::find_programs(RemoteOs::Unix, &programs))
                .env("SHELL", shell)
                .env("HOME", root.join("home"))
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            remote_ops::parse_found_programs(&String::from_utf8_lossy(&out.stdout))
        };

        assert_eq!(
            found(&root.join("login-shell")),
            Some(vec![
                "muxel-test-amp".to_string(),
                "muxel-test-pi".to_string()
            ])
        );
        // A login shell that can't be run leaves sshd's PATH and the usual user
        // prefixes: `pi` is out of reach then, but the lookup still answers.
        assert_eq!(
            found(&root.join("no-such-shell")),
            Some(vec!["muxel-test-amp".to_string()])
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A stand-in for sshpass that fails to get its pty on the first two runs.
    #[cfg(unix)]
    fn flaky_pty_command(dir: &Path) -> Command {
        let script = "n=$(cat runs 2>/dev/null || echo 0); n=$((n+1)); echo $n > runs; \
                      if [ $n -lt 3 ]; then \
                      echo 'Failed to get a pseudo terminal: Unknown error: -6' >&2; exit 3; \
                      fi; echo ok";
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]).current_dir(dir);
        cmd
    }

    #[cfg(unix)]
    #[test]
    fn sshpass_pty_failure_is_retried_for_password_auth() {
        let fresh_dir = |label: &str| {
            let dir = std::env::temp_dir().join(format!(
                "muxel-sshpass-retry-{}-{label}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        };

        let dir = fresh_dir("password");
        let out = ssh_output(SshAuth::Password, &mut flaky_pty_command(&dir)).unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok");
        let runs = std::fs::read_to_string(dir.join("runs")).unwrap();
        assert_eq!(runs.trim(), "3");
        let _ = std::fs::remove_dir_all(&dir);

        // Key/agent auth runs plain ssh, never sshpass: its output stands.
        let dir = fresh_dir("key");
        let out = ssh_output(SshAuth::Key, &mut flaky_pty_command(&dir)).unwrap();
        assert_eq!(out.status.code(), Some(3));
        let runs = std::fs::read_to_string(dir.join("runs")).unwrap();
        assert_eq!(runs.trim(), "1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worktree_create_and_remove() {
        let repo = std::env::temp_dir().join("muxel-it-repo");
        let worktree = std::env::temp_dir().join("muxel-it-worktree");
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&worktree);
        std::fs::create_dir_all(&repo).unwrap();

        let git = |args: &[&str]| {
            command("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@muxel"]);
        git(&["config", "user.name", "muxel test"]);
        std::fs::write(repo.join("file.txt"), "hello").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);

        create_worktree(&repo, &worktree, "muxel/test").expect("create worktree");
        assert!(
            worktree.join("file.txt").exists(),
            "worktree should be checked out"
        );

        remove_worktree(&repo, &worktree).expect("worktree should be removed");
        assert!(!worktree.exists(), "worktree should be removed");

        let _ = std::fs::remove_dir_all(&repo);
    }

    /// Away as on a drive that isn't connected, or as one made in WSL is for git on
    /// Windows.
    #[test]
    fn removing_a_worktree_leaves_one_whose_folder_is_away_listed() {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("file.txt", "hello\n")], "init");
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        let base = crate::test_support::short_temp_path();
        let made = |name: &str| {
            let path = base.join(name);
            create_worktree(repo.path(), &path, name).unwrap();
            path
        };
        let away = made("away");
        std::fs::rename(away, base.join("elsewhere")).unwrap();

        let by_path = |path: &Path| remove_worktree(repo.path(), path).unwrap();
        let at_loc = |path: &Path| {
            remove_worktree_loc(&loc, &path.to_string_lossy()).unwrap();
        };
        let removals = [
            ("by-path", &by_path as &dyn Fn(&Path)),
            ("at-loc", &at_loc as &dyn Fn(&Path)),
        ];
        for (name, remove) in removals {
            let deleted = made(&format!("deleted-{name}"));
            std::fs::remove_dir_all(&deleted).unwrap();
            for path in [made(name), deleted] {
                remove(&path);
                let left = repo.git(&["worktree", "list"]);
                assert!(left.contains("[away]"), "{name}: {left}");
                let gone = format!("[{}]", path.file_name().unwrap().display());
                assert!(!left.contains(&gone), "{name}: {left}");
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// `git worktree list` names a worktree when both paths resolve to the
    /// same folder or, when either can't be resolved, when both match as
    /// written. A resolved path is never held against one as written.
    #[test]
    fn worktree_paths_compare_resolved_with_resolved_or_both_as_written() {
        let p = Path::new;
        let wt = p("/srv/wt");
        assert!(same_folder(
            (p("/srv/link"), Some(p("/data/wt"))),
            (wt, Some(p("/data/wt")))
        ));
        assert!(!same_folder(
            (wt, Some(p("/data/a"))),
            (wt, Some(p("/data/b")))
        ));
        // Only the worktree's own path resolves.
        assert!(same_folder((wt, None), (wt, Some(p("/data/wt")))));
        #[cfg(windows)]
        assert!(same_folder(
            (p("D:/Work/wt"), None),
            (p(r"d:\work\WT"), Some(p(r"\\?\D:\work\wt"))),
        ));
    }

    /// Git refuses that in whatever language it's set to.
    #[test]
    fn a_folder_that_git_never_listed_stays_and_so_does_the_branch() {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("file.txt", "hello\n")], "init");
        repo.git(&["branch", "topic"]);
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        let folder = crate::test_support::short_temp_path();
        std::fs::create_dir_all(&folder).unwrap();
        let (left, branch_gone) = delete_worktree(&loc, &folder, "topic");
        let there = folder.exists();
        let _ = std::fs::remove_dir_all(&folder);
        assert!(there && removal_refused(&left), "{left:?}");
        assert!(!branch_gone.unwrap());

        // With no folder there either, it has gone already.
        let (left, branch_gone) = delete_worktree(&loc, &folder, "topic");
        assert!(left.is_ok(), "{left:?}");
        assert!(branch_gone.unwrap());
    }

    /// The project can have its commits checked out on no branch, to look at them.
    #[test]
    fn the_branch_of_a_worktree_that_has_gone_goes_only_if_another_ref_has_its_commits() {
        for (holder, goes) in [
            ("switch -q --detach topic/new", false),
            ("symbolic-ref refs/heads/alias refs/heads/topic/new", false),
            ("branch keep topic/new", true),
            ("update-ref refs/remotes/origin/new topic/new", true),
            ("tag v1 topic/new", true),
        ] {
            let repo = crate::test_support::TestRepo::init();
            repo.commit(&[("file.txt", "hello\n")], "init");
            // On Windows and macOS git then lists the other one as Topic/new.
            repo.git(&["branch", "Topic/old"]);
            repo.git(&["switch", "-q", "-c", "topic/new"]);
            repo.commit(&[("file.txt", "changed\n")], "work");
            repo.git(&["switch", "-q", "main"]);
            repo.git(&holder.split(' ').collect::<Vec<_>>());
            let loc = RepoLoc::Local(repo.path().to_path_buf());
            let gone = crate::test_support::short_temp_path();
            let (left, branch_gone) = delete_worktree(&loc, &gone, "topic/new");
            assert!(left.is_ok(), "{holder}: {left:?}");
            assert_eq!(branch_gone.unwrap(), goes, "{holder}");
            assert_eq!(branch_exists(repo.path(), "topic/new"), !goes, "{holder}");
        }
    }

    /// The command for a host, run here by a Unix shell as ssh runs it there. The shell can
    /// print something first, as from the host's startup files.
    #[test]
    fn a_host_says_which_refs_have_a_commit() {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("file.txt", "hello\n")], "init");
        repo.git(&["switch", "-q", "-c", "topic"]);
        repo.commit(&[("file.txt", "changed\n")], "work");
        repo.git(&["switch", "-q", "main"]);
        repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/topic"]);
        let loc = RepoLoc::remote(
            RemoteHost::new("test", "test.example"),
            repo.path().to_string_lossy().replace('\\', "/"),
            "/control".into(),
            None,
        );
        let ssh = git_command_at(&loc, &refs_with("refs/heads/topic"), true);
        let ask: Vec<_> = ssh.get_args().map(|arg| arg.to_str().unwrap()).collect();
        let ask = format!("echo 'Available modules:'; {}", ask.last().unwrap());
        for held in [false, true] {
            if held {
                repo.git(&["branch", "keep", "topic"]);
            }
            let out = host_sh()
                .arg("-c")
                .arg(&ask)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(said.contains("\nrefs/heads/topic:\n"), "{out:?}");
            assert_eq!(names_another_ref(&said, "refs/heads/topic"), held, "{said}");
        }
        // Without a line break, it can't be told from the name, and the branch stays.
        let said = "Welcome refs/heads/keep:\nrefs/heads/topic:\n";
        assert!(!names_another_ref(said, "refs/heads/topic"));
    }

    #[test]
    fn a_host_lists_a_worktree_however_it_spells_its_folder() {
        let list = "worktree /srv/shop\nHEAD 1\n\nworktree /data/home/me/wt/shop_1\nlocked\n";
        for (path, listed) in [
            ("/home/me/wt/shop_1", true),
            (r"D:\wt\shop_1", true),
            ("/home/me/wt/shop_2", false),
        ] {
            assert_eq!(host_may_list(list, path), listed, "{path}");
        }
    }

    /// Git won't delete a branch a worktree has checked out: `delete_branch`
    /// says it stayed, and says it is gone once deleted, or already gone.
    #[test]
    fn delete_branch_says_whether_the_branch_is_gone() {
        let base = std::env::temp_dir().join(format!("muxel-it-branch-{}", uuid::Uuid::new_v4()));
        let (repo, worktree) = (base.join("repo"), base.join("worktree"));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            command("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@muxel"]);
        git(&["config", "user.name", "muxel test"]);
        git(&["commit", "-q", "--allow-empty", "-m", "init"]);
        create_worktree(&repo, &worktree, "muxel/held").expect("create worktree");
        let while_checked_out = delete_branch(&repo, "muxel/held");
        let removed = remove_worktree(&repo, &worktree);
        let deleted = delete_branch(&repo, "muxel/held");
        let again = delete_branch(&repo, "muxel/held");
        let _ = std::fs::remove_dir_all(&base);
        assert!(removed.is_ok(), "{removed:?}");
        assert_eq!([while_checked_out, deleted, again], [false, true, true]);
    }

    #[test]
    fn a_branch_checked_out_under_another_spelling_is_not_deleted() {
        let repo = crate::test_support::TestRepo::init();
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        repo.commit(&[("a.txt", "one\n")], "one");
        repo.git(&["branch", "Topic/old"]);
        repo.git(&["branch", "topic/new"]);
        if !list_branches(&loc).contains(&"Topic/new".to_string()) {
            return; // Case counts here.
        }
        repo.git(&["switch", "-q", "Topic/new"]);
        let deleted = delete_branch_loc(&loc, "topic/new");
        assert!(deleted.is_err(), "{deleted:?}");
        repo.git(&["switch", "-q", "main"]);
        delete_branch_loc(&loc, "topic/new").unwrap();
        assert_eq!(list_branches(&loc), ["Topic/old", "main"]);
    }

    #[test]
    fn unmerged_count_and_merge() {
        let repo = std::env::temp_dir().join("muxel-it-unmerged");
        let worktree = std::env::temp_dir().join("muxel-it-unmerged-wt");
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&worktree);
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            command("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap()
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "test@muxel"]);
        git(&repo, &["config", "user.name", "muxel test"]);
        std::fs::write(repo.join("file.txt"), "hello").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        create_worktree(&repo, &worktree, "muxel/test").expect("create worktree");
        let unlanded = || {
            let work = unlanded_work(&repo, &worktree, Some("muxel/test"), None).unwrap();
            (work.files, work.commits)
        };
        // A fresh worktree has nothing ahead of base.
        assert_eq!(unlanded(), (0, 0));

        // Commit inside the worktree → one unmerged commit, but a clean tree.
        std::fs::write(worktree.join("feature.txt"), "work").unwrap();
        git(&worktree, &["add", "."]);
        git(&worktree, &["commit", "-q", "-m", "feature"]);
        assert_eq!(unlanded(), (0, 1), "tree should be clean");

        // Merge it into the repo's base branch → the work lands there.
        merge_branch(&RepoLoc::Local(repo.clone()), "muxel/test").expect("merge");
        assert!(
            repo.join("feature.txt").exists(),
            "merged file should appear in the base repo"
        );
        // After merging, nothing is unmerged anymore.
        assert_eq!(unlanded(), (0, 0));

        // Cleanup: remove the worktree, then the (now merged) branch.
        remove_worktree(&repo, &worktree).expect("remove the worktree");
        delete_branch(&repo, "muxel/test");
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// Merge `topic` into `main`, with an edit in the project and a hook that refuses the
    /// merge. The hook does `meanwhile` first, as somebody could in the minutes one can
    /// take. Returns the error.
    fn refused_merge(
        repo: &crate::test_support::TestRepo,
        hook: &str,
        meanwhile: &str,
        config: &[&str],
    ) -> String {
        repo.git(&["config", "core.autocrlf", "false"]);
        repo.commit(
            &[("notes.txt", "first\n"), ("other.txt", "other\n")],
            "seed",
        );
        repo.git(&["switch", "-q", "-c", "topic"]);
        repo.commit(&[("notes.txt", "first\nsecond\n")], "topic work");
        repo.git(&["switch", "-q", "main"]);
        repo.commit(&[("main.txt", "main\n")], "main work");
        std::fs::write(repo.path().join("other.txt"), "edited\n").unwrap();
        if !config.is_empty() {
            repo.git(&[&["config"], config].concat());
        }
        let hooks = repo.path().join(".git").join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let shown = hooks.to_string_lossy().replace('\\', "/");
        repo.git(&["config", "core.hooksPath", &shown]);
        let hook = hooks.join(hook);
        std::fs::write(&hook, format!("#!/bin/sh\n{meanwhile}\nexit 1\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        merge_branch(&loc, "topic").unwrap_err().to_string()
    }

    #[test]
    fn what_is_staged_before_a_hook_refuses_a_merge_stays_staged() {
        for hook in ["pre-merge-commit", "commit-msg"] {
            let repo = crate::test_support::TestRepo::init();
            let said = refused_merge(&repo, hook, "echo hand > new.txt; git add new.txt", &[]);
            let status = repo.git(&["status", "--porcelain"]);
            assert_eq!(status, "A  new.txt\n M other.txt", "{hook}: {said}");
            assert!(!repo.path().join(".git/MERGE_HEAD").exists(), "{hook}");
            assert!(!said.contains("still"), "{said}");
        }
    }

    /// `git merge --abort` drops the first and the last, and refuses the second.
    #[test]
    fn a_refused_merge_that_cannot_be_undone_alone_stays_open_and_says_so() {
        let cases = [
            (
                "notes.txt",
                "echo hand >> notes.txt; git add notes.txt",
                "still open",
            ),
            (
                "notes.txt",
                "echo hand >> notes.txt",
                "still be in the middle",
            ),
            (
                "new.txt",
                "echo hand > new.txt; git add new.txt",
                "still open",
            ),
        ];
        for (file, meanwhile, says) in cases {
            let repo = crate::test_support::TestRepo::init();
            let auto_stash = ["merge.autoStash", "true"];
            let config = if file == "new.txt" {
                &auto_stash[..]
            } else {
                &[]
            };
            let said = refused_merge(&repo, "commit-msg", meanwhile, config);
            assert!(said.contains(says) && said.contains(file), "{said}");
            assert!(repo.path().join(".git/MERGE_HEAD").exists(), "{meanwhile}");
            let kept = std::fs::read_to_string(repo.path().join(file)).unwrap();
            assert!(kept.ends_with("hand\n"), "{meanwhile}: {kept}");
        }
    }

    /// Git stages the resolution it knows and stops, with no file left unmerged. No hook
    /// has run, so nothing there is anybody else's.
    #[test]
    fn a_conflict_that_rerere_resolved_again_is_aborted() {
        let repo = crate::test_support::TestRepo::init();
        repo.git(&["config", "core.autocrlf", "false"]);
        repo.commit(&[("notes.txt", "first\n")], "seed");
        repo.git(&["switch", "-q", "-c", "topic"]);
        repo.commit(&[("notes.txt", "topic\n")], "topic work");
        repo.git(&["switch", "-q", "main"]);
        repo.commit(&[("notes.txt", "main\n")], "main work");
        repo.git(&["config", "rerere.enabled", "true"]);
        repo.git(&["config", "rerere.autoUpdate", "true"]);
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        let main = repo_head(repo.path()).unwrap();
        merge_branch(&loc, "topic").unwrap_err();
        let _ = git_write_output(&loc, &["merge", "topic"]).unwrap();
        repo.commit(&[("notes.txt", "both\n")], "resolved by hand");
        repo.git(&["reset", "-q", "--hard", &main]);

        let said = merge_branch(&loc, "topic").unwrap_err().to_string();
        assert!(!said.contains("still"), "{said}");
        assert_eq!(repo.git(&["status", "--porcelain"]), "", "{said}");
        assert!(!repo.path().join(".git/MERGE_HEAD").exists(), "{said}");
    }

    /// As git before 2.33, which doesn't keep what it staged for the merge.
    const NO_AUTO_MERGE: [&str; 2] = ["pull.twohead", "resolve"];

    /// The second takes main's own file away again, so that just what the branch has is
    /// staged.
    #[test]
    fn a_copy_is_stashed_when_git_cannot_tell_what_a_refused_merge_staged() {
        let cases = [
            (
                "echo hand > new.txt; git add new.txt",
                "main.txt\nnew.txt\nnotes.txt\nother.txt",
            ),
            ("git rm -q main.txt", "notes.txt\nother.txt"),
        ];
        for (meanwhile, copied) in cases {
            let repo = crate::test_support::TestRepo::init();
            let said = refused_merge(&repo, "commit-msg", meanwhile, &NO_AUTO_MERGE);
            assert!(said.contains("in the stash"), "{said}");
            let staged = repo.git(&["ls-tree", "--name-only", "stash@{0}^2"]);
            assert_eq!(staged, copied);
            assert_eq!(repo.git(&["status", "--porcelain"]), "M other.txt");
            assert!(!repo.path().join(".git/MERGE_HEAD").exists());
        }
    }

    /// The first hook stages one file and leaves a second hook, which stages another as
    /// soon as the copy is in the stash.
    #[test]
    fn what_is_staged_while_a_refused_merge_is_undone_stays_staged() {
        let repo = crate::test_support::TestRepo::init();
        let meanwhile = "echo hand > new.txt; git add new.txt
cat > .git/hooks/reference-transaction <<'END'
#!/bin/sh
if [ \"$1\" = committed ] && grep -q refs/stash; then
  echo late > late.txt; git add late.txt
fi
END
chmod +x .git/hooks/reference-transaction";
        let said = refused_merge(&repo, "commit-msg", meanwhile, &NO_AUTO_MERGE);
        assert_eq!(repo.git(&["show", "stash@{0}:new.txt"]), "hand");
        let status = repo.git(&["status", "--porcelain"]);
        assert_eq!(status, "A  late.txt\n M other.txt", "{said}");
        assert!(!repo.path().join(".git/MERGE_HEAD").exists());
    }

    #[test]
    fn git_diff_shows_tracked_changes_only() {
        let repo = std::env::temp_dir().join("muxel-it-diff");
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            command("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@muxel"]);
        git(&["config", "user.name", "muxel test"]);
        std::fs::write(repo.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        std::fs::write(repo.join("sub/insub.txt"), "a\nb\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);

        // Modify tracked files (root + subfolder) and create an untracked file.
        std::fs::write(repo.join("tracked.txt"), "one\nCHANGED\n").unwrap();
        std::fs::write(repo.join("sub/insub.txt"), "a\nSUBCHANGED\n").unwrap();
        std::fs::write(repo.join("untracked_new.txt"), "nope\n").unwrap();

        let diff = git_diff(&repo, None, None);
        // A watched pane's refresh, which knows the top level, shows the same.
        for dir in [repo.clone(), repo.join("sub")] {
            let plan = diff_plan(&dir, None).expect("a work tree");
            assert_eq!(
                git_diff(&dir, Some(&plan.toplevel), None),
                git_diff(&dir, None, None),
                "{}",
                dir.display()
            );
        }
        // The header names the exact folder being diffed.
        assert!(
            diff.contains(&repo.display().to_string()),
            "header shows the folder path:\n{diff}"
        );
        assert!(
            diff.contains("tracked.txt"),
            "tracked change shown:\n{diff}"
        );
        assert!(diff.contains("CHANGED"), "modified line shown:\n{diff}");
        // Untracked files are NOT listed.
        assert!(
            !diff.contains("untracked_new.txt") && !diff.contains("nope"),
            "untracked file must be excluded:\n{diff}"
        );

        // Diffing the subfolder is scoped to it: flags the parent repo, shows the
        // subfolder's change, and does NOT include the parent's tracked.txt change.
        let sub_diff = git_diff(&repo.join("sub"), None, None);
        assert!(
            sub_diff.contains("subfolder of git repo"),
            "subfolder note shown:\n{sub_diff}"
        );
        assert!(
            sub_diff.contains("SUBCHANGED"),
            "subfolder change shown:\n{sub_diff}"
        );
        assert!(
            !sub_diff.contains("tracked.txt"),
            "parent's change must be scoped out:\n{sub_diff}"
        );

        // A non-repo directory reports as such (and still names the folder).
        let plain = std::env::temp_dir().join("muxel-it-not-a-repo");
        let _ = std::fs::remove_dir_all(&plain);
        std::fs::create_dir_all(&plain).unwrap();
        assert!(
            git_diff(&plain, None, None).contains("Not a git repository."),
            "non-repo message"
        );
        assert!(diff_plan(&plain, None).is_none(), "nothing to watch");

        let _ = std::fs::remove_dir_all(&plain);
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// A worktree remembers the branch it was made from, and its diff
    /// against that branch runs from where the two meet: the worktree's
    /// commits and uncommitted edits show, and what the base gained since
    /// doesn't show as undone. A base git can't find falls back to HEAD.
    #[test]
    fn a_worktree_diff_against_its_base_shows_its_commits() {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("notes.txt", "first\n"), ("other.txt", "base\n")], "seed");
        // Windows git's system core.autocrlf=true would check the worktree
        // out as CRLF, which the test's git, without that config, sees as
        // edits to every file.
        repo.git(&["config", "core.autocrlf", "false"]);
        let wt = crate::test_support::short_temp_path();
        let made_from = create_worktree(repo.path(), &wt, "muxel/wt").expect("create worktree");
        assert_eq!(made_from.as_deref(), Some("main"));
        let wt_git = |args: &[&str]| crate::test_support::git_out(&wt, args);

        std::fs::write(wt.join("notes.txt"), "first\ncommitted\n").unwrap();
        wt_git(&["commit", "-q", "-am", "worktree work"]);
        std::fs::write(wt.join("notes.txt"), "first\ncommitted\nuncommitted\n").unwrap();
        // A tag can share the base's name.
        wt_git(&["tag", "main"]);
        // The base moves on after the worktree left it.
        repo.commit(&[("other.txt", "base\nlater on main\n")], "main moves");

        let against_base = git_diff(&wt, None, Some("main"));
        let against_head = git_diff(&wt, None, None);
        let gone = git_diff(&wt, None, Some("no-such-branch"));
        let option = git_diff(&wt, None, Some("--output=x"));
        let plan = diff_plan(&wt, Some("main")).expect("a work tree");
        let _ = remove_worktree(repo.path(), &wt);

        assert!(
            against_base.contains("compared with main"),
            "{against_base}"
        );
        assert!(against_base.contains("+committed"), "{against_base}");
        assert!(against_base.contains("+uncommitted"), "{against_base}");
        assert!(
            !against_base.contains("other.txt"),
            "the base's own later work isn't the worktree's:\n{against_base}"
        );
        assert!(!against_head.contains("+committed"), "{against_head}");
        assert!(against_head.contains("+uncommitted"), "{against_head}");
        assert!(gone.contains("can't compare with no-such-branch"), "{gone}");
        assert!(gone.contains("+uncommitted") && !gone.contains("+committed"));
        assert_eq!(option, against_head, "a leading `-` never reaches git");
        // Its watch follows the base branch, in the common git directory.
        let base_ref = Path::new(".git").join("refs").join("heads").join("main");
        assert!(
            plan.refs.iter().any(|file| file.ends_with(&base_ref)),
            "{:?}",
            plan.refs
        );
    }

    /// From a detached checkout a worktree is made from its commit.
    #[test]
    fn a_worktree_made_from_a_detached_checkout_remembers_the_commit() {
        let repo = crate::test_support::TestRepo::init();
        let head = repo.commit(&[("notes.txt", "first\n")], "seed");
        repo.git(&["checkout", "-q", "--detach"]);
        let wt = crate::test_support::short_temp_path();
        let made_from = create_worktree(repo.path(), &wt, "muxel/wt").expect("create worktree");
        let _ = remove_worktree(repo.path(), &wt);
        assert_eq!(made_from, Some(head));
    }

    /// A base's branch ref, however the branch is spelled; none for a commit
    /// or a name that would leave the git directory.
    #[test]
    fn a_base_names_its_branch_ref() {
        assert_eq!(base_branch_ref("main").as_deref(), Some("refs/heads/main"));
        assert_eq!(
            base_branch_ref("heads/feature/x").as_deref(),
            Some("refs/heads/feature/x")
        );
        assert_eq!(
            base_branch_ref("refs/heads/main").as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(base_branch_ref(&"a".repeat(40)), None);
        assert_eq!(base_branch_ref("../../config"), None);
        assert_eq!(base_branch_ref("/etc"), None);
    }

    /// Reads two diffs longer than the limit. An "é" is two bytes, so in one of
    /// them the limit falls inside a character.
    fn read_long_diffs(read: impl Fn(&Path) -> String) {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("notes.txt", "first\n")], "seed");
        for start in ["", "a"] {
            let line = format!("{start}{}\n", "é".repeat(MAX_DIFF_BYTES / 2));
            std::fs::write(repo.path().join("notes.txt"), line).unwrap();
            let diff = read(repo.path());
            assert!(diff.contains("+"), "no added line");
            assert!(
                diff.ends_with("é\n… diff truncated …\n"),
                "the cut isn't marked"
            );
        }
    }

    #[test]
    fn a_long_file_diff_is_cut_between_characters() {
        read_long_diffs(|dir| git_diff_for(&RepoLoc::Local(dir.to_path_buf()), "notes.txt"));
    }

    #[test]
    fn a_long_folder_diff_is_cut_between_characters() {
        read_long_diffs(|dir| git_diff(dir, None, None));
    }

    /// The window waits out one connection to a host that's gone, not two, and
    /// what it then shows can't read as a file without changes.
    #[test]
    fn a_file_diff_says_when_its_host_cant_be_reached() {
        // Nothing listens on port 1, so ssh is refused at once.
        let mut host = muxel_core::RemoteHost::new("gone", "127.0.0.1");
        host.port = Some(1);
        let control = std::env::temp_dir().join("muxel-no-such-host");
        let control = control.to_string_lossy().into_owned();
        let loc = RepoLoc::remote(host, "/srv/project".into(), control, None);
        let launches = git_launches();
        let diff = git_diff_for(&loc, "notes.txt");
        assert_eq!(git_launches() - launches, 1, "{diff}");
        assert!(diff.contains("Git couldn't read this diff."), "{diff}");
    }

    /// Before the first commit git can't compare with HEAD at all, and what is
    /// staged still shows.
    #[test]
    fn a_file_staged_before_the_first_commit_shows_its_diff() {
        let repo = crate::test_support::TestRepo::init();
        std::fs::write(repo.path().join("notes.txt"), "first\n").unwrap();
        repo.git(&["add", "-A"]);
        let diff = git_diff_for(&RepoLoc::Local(repo.path().to_path_buf()), "notes.txt");
        assert!(diff.contains("+first"), "{diff}");
    }

    /// A changed file whose clean filter is missing or broken has nothing
    /// staged, which can't read as a file without changes.
    #[test]
    fn a_file_diff_says_when_git_cant_read_the_file() {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(&[("cover.psd", "first\n")], "seed");
        repo.git(&["config", "filter.broken.clean", "exit 1"]);
        repo.git(&["config", "filter.broken.required", "true"]);
        let write = |name: &str, text: &str| std::fs::write(repo.path().join(name), text).unwrap();
        write(".gitattributes", "*.psd filter=broken\n");
        write("cover.psd", "first\nsecond\n");
        let diff = git_diff_for(&RepoLoc::Local(repo.path().to_path_buf()), "cover.psd");
        assert!(diff.contains("Git couldn't read this diff."), "{diff}");
    }

    /// The Worktrees tab lists what a worktree committed since it left its
    /// base, from where the two meet: not what the base did since, nor what
    /// the worktree hasn't committed. Each file's diff covers the same.
    #[test]
    fn a_worktrees_committed_files_run_from_its_base() {
        let repo = crate::test_support::TestRepo::init();
        repo.commit(
            &[
                ("notes.txt", "first\n"),
                ("old.txt", "kept the same\nacross the move\n"),
                ("gone.txt", "bye\n"),
                ("other.txt", "base\n"),
            ],
            "seed",
        );
        // Windows git's system core.autocrlf=true would check the worktree
        // out as CRLF, which the test's git sees as edits.
        repo.git(&["config", "core.autocrlf", "false"]);
        let wt = crate::test_support::short_temp_path();
        create_worktree(repo.path(), &wt, "muxel/wt").expect("create worktree");
        let wt_git = |args: &[&str]| crate::test_support::git_out(&wt, args);
        std::fs::write(wt.join("notes.txt"), "first\ncommitted\n").unwrap();
        std::fs::write(wt.join("new.txt"), "new\n").unwrap();
        wt_git(&["mv", "old.txt", "moved.txt"]);
        wt_git(&["rm", "-q", "gone.txt"]);
        wt_git(&["add", "-A"]);
        wt_git(&["commit", "-q", "-m", "worktree work"]);
        // A tag can share the base's name.
        wt_git(&["tag", "main"]);
        std::fs::write(wt.join("notes.txt"), "first\ncommitted\nuncommitted\n").unwrap();
        std::fs::write(wt.join("loose.txt"), "not committed\n").unwrap();
        repo.commit(&[("other.txt", "base\nlater on main\n")], "main moves");

        let loc = RepoLoc::Local(wt.clone());
        let files = git_committed_files(&loc, "main");
        let notes = git_committed_diff_for(&loc, "main", "notes.txt", None);
        let moved = git_committed_diff_for(&loc, "main", "moved.txt", Some("old.txt"));
        let gone = git_committed_files(&loc, "no-such-branch");
        let gone_diff = git_committed_diff_for(&loc, "no-such-branch", "notes.txt", None);
        let option = git_committed_files(&loc, "--output=x");
        let _ = remove_worktree(repo.path(), &wt);

        let change = |status: &str, path: &str, orig: Option<&str>| GitChange {
            status: status.into(),
            path: path.into(),
            orig: orig.map(str::to_string),
        };
        let mut files = files.unwrap();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            files,
            vec![
                change("D ", "gone.txt", None),
                change("R ", "moved.txt", Some("old.txt")),
                change("A ", "new.txt", None),
                change("M ", "notes.txt", None),
            ]
        );
        assert!(notes.contains("+committed"), "{notes}");
        assert!(!notes.contains("uncommitted"), "{notes}");
        assert!(moved.contains("rename from old.txt"), "{moved}");
        let gone = gone.unwrap_err().to_string();
        assert!(gone.contains("no-such-branch"), "{gone}");
        assert!(gone_diff.contains("Can't compare with no-such-branch"));
        // A leading `-` never reaches git.
        assert_eq!(option.unwrap_err().to_string(), "--output=x isn't a branch");
    }

    #[test]
    fn parse_name_status_z_reads_renames_and_odd_names() {
        let raw = b"M\0a.txt\0R087\0old name.txt\0new/n\xc3\xa4me.txt\0A\0b\0C100\0src\0copy\0";
        let change = |status: &str, path: &str, orig: Option<&str>| GitChange {
            status: status.into(),
            path: path.into(),
            orig: orig.map(str::to_string),
        };
        assert_eq!(
            parse_name_status_z(raw),
            vec![
                change("M ", "a.txt", None),
                change("R ", "new/näme.txt", Some("old name.txt")),
                change("A ", "b", None),
                change("C ", "copy", Some("src")),
            ]
        );
        // Output cut off mid-rename keeps what came before.
        assert_eq!(
            parse_name_status_z(b"M\0a.txt\0R100\0half\0"),
            vec![change("M ", "a.txt", None)]
        );
        assert!(parse_name_status_z(b"").is_empty());
    }

    #[test]
    fn ensure_memory_file_local_creates_and_gitignores() {
        let root = std::env::temp_dir().join("muxel-it-memory");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // Pre-existing .gitignore without our entry.
        std::fs::write(root.join(".gitignore"), "target\n").unwrap();

        ensure_memory_file(&RepoLoc::Local(root.clone())).expect("ensure memory");

        let mem = root.join(MEMORY_DIR).join(MEMORY_FILE);
        assert!(mem.exists(), "MEMORY.md should be created");
        let gi = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(gi.lines().any(|l| l.trim() == ".muxel/"), "gitignored");
        assert!(gi.contains("target"), "kept existing entries");

        // Idempotent: a second call doesn't duplicate the gitignore line or clobber.
        std::fs::write(&mem, "kept user notes").unwrap();
        ensure_memory_file(&RepoLoc::Local(root.clone())).expect("ensure memory again");
        let gi2 = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert_eq!(gi2.matches(".muxel/").count(), 1, "no duplicate ignore");
        assert_eq!(std::fs::read_to_string(&mem).unwrap(), "kept user notes");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A repo that already ignores `.muxel/` through `.git/info/exclude` keeps its
    /// tracked `.gitignore` unmodified; one that doesn't still gets the line.
    #[test]
    fn ensure_memory_file_respects_info_exclude() {
        let root = std::env::temp_dir().join("muxel-it-memory-exclude");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let out = command("git")
            .arg("-C")
            .arg(&root)
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(out.status.success(), "git init");
        std::fs::write(root.join(".gitignore"), "target\n").unwrap();
        let exclude = root.join(".git").join("info").join("exclude");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(&exclude, ".muxel/\n").unwrap();

        ensure_memory_file(&RepoLoc::Local(root.clone())).expect("ensure memory");
        assert!(root.join(MEMORY_DIR).join(MEMORY_FILE).exists());
        assert_eq!(
            std::fs::read_to_string(root.join(".gitignore")).unwrap(),
            "target\n",
            ".gitignore untouched when info/exclude already ignores .muxel/"
        );

        std::fs::write(&exclude, "").unwrap();
        ensure_memory_file(&RepoLoc::Local(root.clone())).expect("ensure memory again");
        assert_eq!(
            std::fs::read_to_string(root.join(".gitignore")).unwrap(),
            "target\n.muxel/\n",
            "appended once nothing else ignores .muxel/"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The shared-memory failure modes found in real projects: agent sections never
    /// stamped (so they never aged out), a panel edit saving over sections added
    /// since it loaded, and a failed read treated as an empty memory.
    #[test]
    fn local_memory_is_stamped_kept_and_never_saved_over() {
        use muxel_core::memory::{Edit, MemoryEntry};
        use std::io::Write as _;

        const DAY: i64 = 86_400;
        let now = 1_800_057_600 + 3600;
        let root = std::env::temp_dir().join("muxel-it-memory-upkeep");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let loc = RepoLoc::Local(root.clone());
        let file = root.join(MEMORY_DIR).join(MEMORY_FILE);

        assert!(
            maintain_memory(&loc, now).unwrap().is_empty(),
            "no file: empty"
        );
        ensure_memory_file(&loc).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        writeln!(f, "\n## Agent lesson\nuse the private socket").unwrap();
        drop(f);

        // Stamped on disk the first time muxel maintains it, then left alone.
        let kept = maintain_memory(&loc, now).unwrap();
        assert_eq!(kept.len(), 1);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("created=2027-01-16; accessed=2027-01-16"),
            "{text}"
        );
        maintain_memory(&loc, now).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "stable");

        // An agent adds a section after the panel loaded; pinning from the panel
        // must not erase it.
        let lesson = kept[0].id;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"\n## Second lesson\nadded while the panel was open\n")
            .unwrap();
        let after = edit_memory(&loc, now, &Edit::TogglePin(lesson)).unwrap();
        let titles: Vec<_> = after.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["Agent lesson", "Second lesson"]);
        assert!(after[0].pinned);

        // It ages out 30 days on; the pinned one stays.
        let later = maintain_memory(&loc, now + 31 * DAY).unwrap();
        assert_eq!(later.len(), 1);
        assert_eq!(later[0].title, "Agent lesson");

        // An unreadable memory is an error — and an edit then writes nothing.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap(); // a directory can't be read as text
        assert!(maintain_memory(&loc, now).is_err());
        let add = Edit::Add(MemoryEntry::new("x", "y", Vec::new(), now));
        assert!(edit_memory(&loc, now, &add).is_err());
        assert!(file.is_dir(), "nothing was saved over it");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn local_accomplishments_maintain_only_rewrites_when_needed() {
        use muxel_core::accomplishments::{Accomplishment, AccomplishmentKind};
        use std::io::Write as _;

        const DAY: i64 = 86_400;
        let now = 1_800_057_600 + 3600; // 2027-01-16, local wall clock
        let root = std::env::temp_dir().join("muxel-it-accomplishments");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let loc = RepoLoc::Local(root.clone());
        let file = root.join(MEMORY_DIR).join(ACCOMPLISHMENTS_FILE);

        // No file yet: an empty log, not an error, and nothing is created.
        assert!(maintain_accomplishments(&loc, now, 14).unwrap().is_empty());
        assert!(!file.exists());

        ensure_accomplishments_file(&loc).expect("seed");
        let gi = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(gi.lines().any(|l| l.trim() == ".muxel/"), "gitignored");

        // Agents append: one dated and current, one stale, one undated.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap();
        writeln!(f, "- 2027-01-15 | fix | Fixed the race | claude").unwrap();
        writeln!(f, "- 2026-12-01 | feature | Ancient history | codex").unwrap();
        writeln!(f, "- docs | Wrote the guide | amp").unwrap();
        drop(f);

        let kept = maintain_accomplishments(&loc, now, 14).unwrap();
        let summaries: Vec<_> = kept.iter().map(|e| e.summary.as_str()).collect();
        assert_eq!(summaries, ["Fixed the race", "Wrote the guide"]);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("Ancient history"), "pruned on disk");
        assert!(
            text.contains("- 2027-01-16 | docs | Wrote the guide | amp"),
            "stamped"
        );

        // Clean now: a second load leaves the file byte-for-byte alone.
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        maintain_accomplishments(&loc, now, 14).unwrap();
        assert_eq!(
            std::fs::metadata(&file).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

        // A panel edit applies to what's on disk, keeping a line appended since.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"- 2027-01-16 | perf | Faster startup | claude\n")
            .unwrap();
        let after = edit_accomplishments(&loc, now, 14, |es| {
            es.retain(|e| e.summary != "Fixed the race");
            es.push(Accomplishment::new(
                AccomplishmentKind::Test,
                "Added tests",
                None,
                now,
            ));
        })
        .unwrap();
        let summaries: Vec<_> = after.iter().map(|e| e.summary.as_str()).collect();
        assert_eq!(
            summaries,
            ["Wrote the guide", "Faster startup", "Added tests"]
        );

        // An agent corrects an entry by appending a line with its key — muxel
        // folds it into the original on the next load, without the agent reading.
        let key = after
            .iter()
            .find(|e| e.summary == "Faster startup")
            .and_then(|e| e.key.clone())
            .expect("muxel keys every entry");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(
                format!("- 2027-01-16 | perf | Faster startup and shutdown | claude | #{key}\n")
                    .as_bytes(),
            )
            .unwrap();
        let corrected = maintain_accomplishments(&loc, now, 14).unwrap();
        let summaries: Vec<_> = corrected.iter().map(|e| e.summary.as_str()).collect();
        assert_eq!(
            summaries,
            [
                "Wrote the guide",
                "Faster startup and shutdown",
                "Added tests"
            ]
        );
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            text.matches(&format!("#{key}")).count(),
            1,
            "folded on disk"
        );

        // A shorter window prunes more on the next load.
        assert_eq!(
            maintain_accomplishments(&loc, now + DAY, 1).unwrap().len(),
            0
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn local_layout_push_fetch_roundtrip() {
        let root = std::env::temp_dir().join("muxel-it-local-layout");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let loc = RepoLoc::Local(root.clone());

        // Nothing synced yet.
        assert!(fetch_remote_layout(&loc).is_none());

        // Push writes <root>/.muxel/workspace.json and git-ignores .muxel/.
        push_remote_layout(&loc, "{\"v\":1}").expect("push local layout");
        assert_eq!(fetch_remote_layout(&loc).as_deref(), Some("{\"v\":1}"));
        let gi = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(
            gi.lines().any(|l| l.trim() == ".muxel/"),
            "gitignored: {gi}"
        );

        // A second push backs up the previous copy to workspace.bak.json.
        push_remote_layout(&loc, "{\"v\":2}").expect("push again");
        assert_eq!(fetch_remote_layout(&loc).as_deref(), Some("{\"v\":2}"));
        let bak =
            std::fs::read_to_string(root.join(MEMORY_DIR).join("workspace.bak.json")).unwrap();
        assert_eq!(bak, "{\"v\":1}", "previous copy backed up");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remote_push_prep_cmd_backs_up_and_gitignores() {
        // `sh_quote` leaves quote-safe tokens (paths, `.muxel/`) bare.
        let cmd = remote_push_prep_cmd(RemoteOs::Unix, "/srv/app/");
        // cd into the (trailing-slash-trimmed) root and create the dir.
        assert!(cmd.contains("cd /srv/app "), "cd into root: {cmd}");
        assert!(cmd.contains("mkdir -p .muxel "), "make .muxel: {cmd}");
        // Back up the previous layout before it's overwritten.
        assert!(
            cmd.contains("cp -f .muxel/workspace.json .muxel/workspace.bak.json"),
            "backup prior layout: {cmd}"
        );
        // Idempotently git-ignore .muxel/.
        assert!(
            cmd.contains("grep -qxF .muxel/ .gitignore"),
            "gitignore: {cmd}"
        );
        assert!(cmd.contains(">> .gitignore"), "appends ignore: {cmd}");
    }

    /// The same preparation on a Windows host goes out as one opaque encoded
    /// command, so the far side's `DefaultShell` cannot reinterpret any of it.
    #[test]
    fn remote_push_prep_cmd_is_encoded_for_windows() {
        let cmd = remote_push_prep_cmd(RemoteOs::Windows, "C:/src/app/");
        assert!(
            cmd.starts_with("powershell.exe -NoProfile -NonInteractive -EncodedCommand "),
            "{cmd}"
        );
        let payload = cmd.rsplit(' ').next().unwrap();
        assert!(
            payload
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='),
            "payload is not bare base64: {payload}"
        );
    }

    #[test]
    fn remote_layout_abs_joins_under_dot_muxel() {
        assert_eq!(
            remote_layout_abs("/home/me/proj/"),
            "/home/me/proj/.muxel/workspace.json"
        );
    }

    #[test]
    fn parse_status_z_handles_untracked_modified_and_rename() {
        // -z records: " M a.txt", "?? b c.txt" (space in name, unquoted),
        // and a staged rename "R  new.txt\0old.txt" (new path first, then old).
        let raw = b" M a.txt\0?? b c.txt\0R  new.txt\0old.txt\0";
        let got = parse_status_z(raw);
        assert_eq!(
            got,
            vec![
                GitChange {
                    status: " M".into(),
                    path: "a.txt".into(),
                    orig: None,
                },
                GitChange {
                    status: "??".into(),
                    path: "b c.txt".into(),
                    orig: None,
                },
                GitChange {
                    status: "R ".into(),
                    path: "new.txt".into(),
                    orig: Some("old.txt".into()),
                },
            ]
        );
    }

    #[test]
    fn parse_status_z_reads_worktree_rename_source() {
        // Captured after moving src/old.txt to new.txt and running git add -N new.txt.
        let raw = b" R new.txt\0src/old.txt\0 M z.txt\0";
        assert_eq!(
            parse_status_z(raw),
            vec![
                GitChange {
                    status: " R".into(),
                    path: "new.txt".into(),
                    orig: Some("src/old.txt".into()),
                },
                GitChange {
                    status: " M".into(),
                    path: "z.txt".into(),
                    orig: None,
                },
            ]
        );
    }

    #[test]
    fn parse_status_z_skips_a_multibyte_separator() {
        // Git writes a space after the two status characters; here é takes its place.
        let raw = " Mé.txt\0 M é.txt\0";
        assert_eq!(
            parse_status_z(raw.as_bytes()),
            vec![GitChange {
                status: " M".into(),
                path: "é.txt".into(),
                orig: None,
            }]
        );
    }

    #[test]
    fn status_files_lists_all_changes_and_commit_paths_is_selective() {
        let repo = std::env::temp_dir().join("muxel-it-commit-paths");
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            command("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@muxel"]);
        git(&["config", "user.name", "muxel test"]);
        std::fs::write(repo.join("keep.txt"), "v1\n").unwrap();
        std::fs::write(repo.join("gone.txt"), "bye\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);

        // Modify a tracked file, delete a tracked file, add two untracked files.
        std::fs::write(repo.join("keep.txt"), "v2\n").unwrap();
        std::fs::remove_file(repo.join("gone.txt")).unwrap();
        std::fs::write(repo.join("wanted.txt"), "new\n").unwrap();
        std::fs::write(repo.join("extra.txt"), "junk\n").unwrap();

        let loc = RepoLoc::Local(repo.clone());

        // status lists every changed + untracked file.
        let listed: std::collections::BTreeSet<String> =
            git_status_files(&loc).into_iter().map(|c| c.path).collect();
        assert_eq!(
            listed,
            ["extra.txt", "gone.txt", "keep.txt", "wanted.txt"]
                .iter()
                .map(|s| s.to_string())
                .collect()
        );

        // Commit only a subset (modify + deletion + one new file), NOT extra.txt.
        git_commit_paths(
            &loc,
            "selective",
            &["keep.txt".into(), "gone.txt".into(), "wanted.txt".into()],
        )
        .expect("selective commit");

        // The unselected untracked file is all that remains uncommitted.
        let remaining: Vec<String> = git_status_files(&loc).into_iter().map(|c| c.path).collect();
        assert_eq!(remaining, vec!["extra.txt".to_string()]);

        // HEAD recorded exactly the three selected changes.
        let show = command("git")
            .arg("-C")
            .arg(&repo)
            .args(["show", "--name-status", "--format=", "HEAD"])
            .output()
            .unwrap();
        let names = String::from_utf8_lossy(&show.stdout);
        assert!(names.contains("keep.txt"), "modify committed:\n{names}");
        assert!(names.contains("gone.txt"), "deletion committed:\n{names}");
        assert!(names.contains("wanted.txt"), "new file committed:\n{names}");
        assert!(
            !names.contains("extra.txt"),
            "unselected file must not be committed:\n{names}"
        );

        // An empty selection is rejected rather than producing an empty commit.
        assert!(git_commit_paths(&loc, "noop", &[]).is_err());

        let _ = std::fs::remove_dir_all(&repo);
    }

    /// In a merge git refuses to commit chosen files, but only after muxel has staged them,
    /// and then notes.txt no longer counts as in conflict. In done.txt it's resolved, and
    /// nobody has staged that.
    #[test]
    fn a_file_with_conflict_markers_is_not_committed_until_it_is_staged() {
        let text = |[notes, done]: [&'static str; 2]| {
            [
                ("src/notes.txt", notes),
                ("src/done.txt", done),
                ("src/other.txt", "other\n"),
            ]
        };
        for begin in [["merge", "topic"], ["stash", "pop"]] {
            let repo = crate::test_support::TestRepo::init();
            repo.git(&["config", "core.autocrlf", "false"]);
            repo.git(&["config", "diff.relative", "true"]);
            repo.commit(&text(["first\n", "first\n"]), "seed");
            repo.git(&["switch", "-q", "-c", "topic"]);
            repo.commit(&text(["topic\n", "topic\n"]), "topic work");
            repo.git(&["switch", "-q", "main"]);
            let src = repo.path().join("src");
            for file in ["notes.txt", "done.txt"] {
                std::fs::write(src.join(file), "stashed\n").unwrap();
            }
            repo.git(&["stash", "push", "-q"]);
            let main = repo.commit(&text(["main\n", "main\n"]), "main work");
            std::fs::write(src.join("other.txt"), "edited\n").unwrap();
            let loc = RepoLoc::Local(src.clone());
            // Exits 1 on the conflict, which `TestRepo::git` would panic on.
            let begun = git_write_output(&loc, &begin).unwrap();
            assert_eq!(begun.status.code(), Some(1));
            std::fs::write(src.join("done.txt"), "both  \n").unwrap();

            let chosen = ["src/notes.txt", "src/done.txt", "src/other.txt"].map(str::to_string);
            let refused = git_commit_paths(&loc, "chosen", &chosen);
            let said = refused.unwrap_err().to_string();
            assert!(said.contains("in: src/notes.txt."), "{begin:?}: {said}");
            let status = repo.git(&["status", "--porcelain"]);
            let expected = "UU src/done.txt\nUU src/notes.txt\n M src/other.txt";
            assert_eq!(status, expected, "{begin:?}");
            assert_eq!(repo.git(&["rev-parse", "HEAD"]), main);

            if begin[0] == "stash" {
                git_commit_paths(&loc, "the others", &chosen[1..]).unwrap();
                assert_eq!(repo.git(&["status", "--porcelain"]), "UU src/notes.txt");
                repo.git(&["add", "src/notes.txt"]);
                git_commit_paths(&loc, "with its markers", &chosen[..1]).unwrap();
                assert_eq!(repo.git(&["status", "--porcelain"]), "");
            }
        }
    }

    /// A menu item that is greyed out can still be chosen, with the pointer over it and
    /// Enter, and a menu can be open since before the conflict.
    #[test]
    fn a_file_in_conflict_is_not_unstaged() {
        let files = |text: &'static str| [("src/notes.txt", text), ("src/resolved.txt", text)];
        for begin in [["merge", "topic"], ["stash", "pop"]] {
            let repo = crate::test_support::TestRepo::init();
            repo.git(&["config", "core.autocrlf", "false"]);
            repo.commit(&files("first\n"), "seed");
            repo.git(&["switch", "-q", "-c", "topic"]);
            repo.commit(&files("topic\n"), "topic work");
            repo.git(&["switch", "-q", "main"]);
            for (file, text) in files("stashed\n") {
                std::fs::write(repo.path().join(file), text).unwrap();
            }
            repo.git(&["stash", "push", "-q"]);
            repo.commit(&files("main\n"), "main work");
            let loc = RepoLoc::Local(repo.path().join("src"));
            // Exits 1 on the conflict, which `TestRepo::git` would panic on.
            let begun = git_write_output(&loc, &begin).unwrap();
            assert_eq!(begun.status.code(), Some(1));
            std::fs::write(repo.path().join("src/resolved.txt"), "both\n").unwrap();
            repo.git(&["add", "src/resolved.txt"]);

            // As a host whose shell prints something first answers.
            let motd = "Welcome\nDisk:\t81% used\n";
            for (file, conflict) in [("notes.txt", true), ("resolved.txt", false)] {
                let listed = git_read(&loc, &["ls-files", "-u", "--", file]).unwrap();
                let listed = format!("{motd}{listed}");
                assert_eq!(lists_a_conflict(&listed), conflict, "{listed}");
            }

            let refused = git_unstage_path(&loc, "src/notes.txt").unwrap_err();
            let said = refused.to_string();
            assert!(said.starts_with("src/notes.txt is still in"), "{said}");
            git_unstage_path(&loc, "src/resolved.txt").unwrap();
            let status = repo.git(&["status", "--porcelain"]);
            assert_eq!(status, "UU src/notes.txt\n M src/resolved.txt", "{begin:?}");
        }
    }

    #[test]
    fn stage_unstage_discard_and_diff_single_file() {
        let repo = std::env::temp_dir().join("muxel-it-per-file-ops");
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            command("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@muxel"]);
        git(&["config", "user.name", "muxel test"]);
        // Keep line endings deterministic: Windows git defaults to
        // core.autocrlf=true, which would restore the file as "one\r\n".
        git(&["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);
        let loc = RepoLoc::Local(repo.clone());

        // Modify the file: its single-file diff shows the change.
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        let diff = git_diff_for(&loc, "a.txt");
        assert!(diff.contains("-one"), "diff shows removed line:\n{diff}");
        assert!(diff.contains("+two"), "diff shows added line:\n{diff}");

        // Stage → X column M (staged-modified, worktree clean).
        git_stage_path(&loc, "a.txt").expect("stage");
        assert_eq!(git_status_files(&loc)[0].status, "M ");

        // Unstage → back to worktree-modified.
        git_unstage_path(&loc, "a.txt").expect("unstage");
        assert_eq!(git_status_files(&loc)[0].status, " M");

        // Discard reverts a tracked file to HEAD: clean tree, original content.
        git_discard_path(&loc, "a.txt").expect("discard tracked");
        assert!(
            git_status_files(&loc).is_empty(),
            "tree clean after discard"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "one\n"
        );

        // Discard also removes an untracked file.
        std::fs::write(repo.join("junk.txt"), "x\n").unwrap();
        git_discard_path(&loc, "junk.txt").expect("discard untracked");
        assert!(!repo.join("junk.txt").exists(), "untracked file removed");

        let _ = std::fs::remove_dir_all(&repo);
    }

    /// A repository with `crates/app/src/main.rs` and `docs/notes.md`
    /// committed, for a project opened at `crates/app`.
    fn repo_with_a_project_folder() -> (PathBuf, PathBuf) {
        let repo =
            std::env::temp_dir().join(format!("muxel-it-below-root-{}", uuid::Uuid::new_v4()));
        let folder = repo.join("crates").join("app");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        let git = |args: &[&str]| {
            command("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@muxel"]);
        git(&["config", "user.name", "muxel test"]);
        git(&["config", "core.autocrlf", "false"]);
        std::fs::write(folder.join("src").join("main.rs"), "one\n").unwrap();
        std::fs::write(repo.join("docs").join("notes.md"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);
        (repo, folder)
    }

    /// `git status --porcelain=v1 -z` lists paths from the repository's root,
    /// whatever folder of it runs it, so a project opened below the root lists
    /// `crates/app/src/main.rs`, and files outside its folder too. Each
    /// per-file op takes a path as listed, even with `diff.relative=true`.
    #[test]
    fn per_file_ops_in_a_folder_below_the_root_act_on_the_listed_files() {
        let (repo, folder) = repo_with_a_project_folder();
        let loc = RepoLoc::Local(folder.clone());
        assert!(
            command("git")
                .arg("-C")
                .arg(&repo)
                .args(["config", "diff.relative", "true"])
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(folder.join("src").join("main.rs"), "two\n").unwrap();
        std::fs::write(repo.join("docs").join("notes.md"), "two\n").unwrap();
        std::fs::write(folder.join("new.txt"), "x\n").unwrap();
        let status = |path: &str| {
            git_status_files(&loc)
                .into_iter()
                .find(|change| change.path == path)
                .map(|change| change.status)
        };
        let mut listed: Vec<String> = git_status_files(&loc).into_iter().map(|c| c.path).collect();
        listed.sort();
        assert_eq!(
            listed,
            [
                "crates/app/new.txt",
                "crates/app/src/main.rs",
                "docs/notes.md"
            ]
        );

        let main = "crates/app/src/main.rs";
        let diff = git_diff_for(&loc, main);
        let outside_diff = git_diff_for(&loc, "docs/notes.md");
        let stage = git_stage_path(&loc, main).map(|_| status(main));
        let unstage = git_unstage_path(&loc, main).map(|_| status(main));
        let discard_outside = git_discard_path(&loc, "docs/notes.md")
            .map(|_| std::fs::read_to_string(repo.join("docs").join("notes.md")).unwrap());
        let discard_new =
            git_discard_path(&loc, "crates/app/new.txt").map(|_| folder.join("new.txt").exists());
        let commit = git_commit_paths(&loc, "two", &[main.to_string()]).map(|_| status(main));
        let _ = std::fs::remove_dir_all(&repo);

        assert!(diff.contains("+two"), "the diff: {diff}");
        assert!(
            outside_diff.contains("+two"),
            "outside diff under diff.relative=true: {outside_diff}"
        );
        assert_eq!(stage.ok(), Some(Some("M ".to_string())), "stage");
        assert_eq!(unstage.ok(), Some(Some(" M".to_string())), "unstage");
        assert_eq!(discard_outside.ok().as_deref(), Some("one\n"), "discard");
        assert_eq!(discard_new.ok(), Some(false), "discard an untracked file");
        assert_eq!(commit.ok(), Some(None), "commit");
    }

    /// As a host answers whose shell prints something first, see
    /// `a_host_says_which_refs_have_a_commit`.
    #[test]
    fn a_host_names_a_folders_repository_after_what_its_shell_prints() {
        let mut seen = Vec::new();
        for greeting in [
            "echo",
            "echo Welcome; echo 'Disk: 81% used'",
            "printf 'Welcome '",
        ] {
            let repo = crate::test_support::TestRepo::init();
            repo.commit(&[("project/file.txt", "hello\n")], "init");
            let folder = repo.path().join("project");
            let loc = RepoLoc::remote(
                RemoteHost::new("test", "test.example"),
                folder.to_string_lossy().replace('\\', "/"),
                "/control".into(),
                None,
            );
            let ssh = git_command_at(&loc, &PLACE_ARGS, true);
            let ask = ssh.get_args().last().unwrap().to_str().unwrap();
            let ask = format!("{greeting}; {ask}");
            let place = || {
                let out = host_sh()
                    .arg("-c")
                    .arg(&ask)
                    .stdin(Stdio::null())
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{out:?}");
                place_in(&String::from_utf8_lossy(&out.stdout))
            };
            // What Discard would do: go on, and refuse once the folder is a repository.
            let listed = place();
            let goes_on = same_place(place().as_ref(), listed.as_ref()).is_ok();
            repo.git(&["init", "-q", "project"]);
            let now = place();
            let refuses = same_place(now.as_ref(), listed.as_ref()).is_err();
            let prefixes = [listed, now].map(|place| place.map(|place| place.prefix));
            seen.push((prefixes, goes_on, refuses));
        }
        let right = (["project/", ""].map(|at| Some(at.to_string())), true, true);
        assert_eq!(seen, [right.clone(), right.clone(), right]);
    }

    /// Where a folder sits in its repository: the root, and the folder's path
    /// from it, which takes a listed path to one from the folder.
    #[test]
    fn a_folders_place_in_its_repository() {
        let (repo, folder) = repo_with_a_project_folder();
        let below = git_place(&RepoLoc::Local(folder));
        let at_root = git_place(&RepoLoc::Local(repo.clone()));
        let outside = git_place(&RepoLoc::Local(
            std::env::temp_dir().join("muxel-no-such-folder"),
        ));
        let top = below
            .as_ref()
            .and_then(|below| std::fs::canonicalize(&below.top).ok());
        let repo_resolved = std::fs::canonicalize(&repo).ok();
        let _ = std::fs::remove_dir_all(&repo);

        let below = below.expect("the folder is in a repository");
        assert_eq!(top, repo_resolved, "{below:?}");
        assert_eq!(below.prefix, "crates/app/");
        assert_eq!(
            below.in_folder("crates/app/src/main.rs"),
            Some("src/main.rs")
        );
        assert_eq!(below.in_folder("docs/notes.md"), None);
        let at_root = at_root.expect("the root is in its repository");
        assert_eq!(at_root.prefix, "");
        assert_eq!(at_root.in_folder("docs/notes.md"), Some("docs/notes.md"));
        assert_eq!(outside, None);
    }

    /// A filename containing git pathspec glob characters (`[ab].txt`) must be
    /// matched literally, never expanding to also act on siblings like `a.txt`.
    #[test]
    fn discarding_a_wildcard_named_file_leaves_matching_siblings_alone() {
        let (repo, folder) = repo_with_a_project_folder();
        let git = |args: &[&str]| {
            let out = command("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        std::fs::write(folder.join("[ab].txt"), "one\n").unwrap();
        std::fs::write(folder.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "wildcard pair"]);

        std::fs::write(folder.join("[ab].txt"), "two\n").unwrap();
        std::fs::write(folder.join("a.txt"), "two\n").unwrap();

        let loc = RepoLoc::Local(folder.clone());
        let discarded = git_discard_path(&loc, "crates/app/[ab].txt");
        let wild = std::fs::read_to_string(folder.join("[ab].txt")).unwrap();
        let sibling = std::fs::read_to_string(folder.join("a.txt")).unwrap();
        let _ = std::fs::remove_dir_all(&repo);

        assert!(discarded.is_ok(), "discard failed: {discarded:?}");
        assert_eq!(wild, "one\n", "[ab].txt was not discarded");
        assert_eq!(
            sibling, "two\n",
            "discarding [ab].txt also reverted sibling a.txt"
        );
    }

    /// As `discarding_a_wildcard_named_file_leaves_matching_siblings_alone`, and a folder
    /// still stages everything below it. The files are committed first, since not every git
    /// takes a new `i.txt` along.
    #[test]
    fn adding_a_wildcard_named_file_leaves_matching_siblings_alone() {
        let (repo, folder) = repo_with_a_project_folder();
        let below = folder.join("pages").join("[id]");
        std::fs::create_dir_all(below.join("deep")).unwrap();
        let write = |text: &str| {
            for file in [
                "[id].txt",
                "i.txt",
                "pages/i",
                "pages/[id]/page.txt",
                "pages/[id]/deep/more.txt",
            ] {
                std::fs::write(folder.join(file), text).unwrap();
            }
        };
        write("one\n");
        crate::test_support::git_out(&repo, &["add", "."]);
        crate::test_support::git_out(&repo, &["commit", "-q", "-m", "wildcard names"]);
        write("two\n");
        std::fs::write(below.join("new.txt"), "new\n").unwrap();

        let loc = RepoLoc::Local(folder.clone());
        let staged_after = |path: &Path| {
            git_add_paths(&loc, &[path.display().to_string()])?;
            let files = git_status(&loc)?.into_iter();
            let staged = files.filter(|file| !file.status.starts_with([' ', '?']));
            anyhow::Ok(staged.map(|file| file.path).collect::<Vec<_>>())
        };
        let file = staged_after(Path::new("[id].txt"));
        // With this system's separator, as the file browser has it.
        let all = staged_after(below.strip_prefix(&folder).unwrap());
        let _ = std::fs::remove_dir_all(&repo);

        assert_eq!(file.unwrap(), ["crates/app/[id].txt"]);
        let expected = [
            "crates/app/[id].txt",
            "crates/app/pages/[id]/deep/more.txt",
            "crates/app/pages/[id]/new.txt",
            "crates/app/pages/[id]/page.txt",
        ];
        assert_eq!(all.unwrap(), expected);
    }

    // ---- Team libraries: non-interactive git runner ----

    use crate::test_support::{TestServer, askpass_script};
    use std::ffi::OsStr;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    fn os_args<'a>(args: &[&'a str]) -> Vec<&'a OsStr> {
        args.iter().map(|s| OsStr::new(*s)).collect()
    }

    fn lib_temp_dir() -> PathBuf {
        let dir = crate::test_support::short_temp_path();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every child the runner spawned has been waited for.
    fn assert_all_reaped(env: &GitEnv) {
        let reaped = env
            .reaped
            .as_ref()
            .expect("for_tests keeps reaped children");
        let mut reaped = reaped.lock().unwrap();
        assert!(!reaped.is_empty(), "at least one child was spawned");
        for child in reaped.iter_mut() {
            assert!(
                matches!(child.try_wait(), Ok(Some(_))),
                "child still running"
            );
        }
    }

    #[test]
    fn library_git_missing_from_path_is_not_found() {
        let empty = lib_temp_dir();
        let mut env = GitEnv::for_tests();
        env.path_override = Some(empty.clone().into_os_string());
        let deadline = Instant::now() + Duration::from_secs(10);
        let res = run_git(
            &env,
            None,
            None,
            "https://example.invalid/r.git",
            &os_args(&["--version"]),
            deadline,
        );
        assert_eq!(res, Err(GitFailure::NotFound));
        assert_eq!(env.spawned.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn library_git_http_401_fails_fast_and_child_is_reaped() {
        let server = TestServer::unauthorized();
        let url = server.url("team-lib.git");
        let env = GitEnv::for_tests();
        let start = Instant::now();
        let deadline = start + Duration::from_secs(120);
        let res = run_git(
            &env,
            None,
            None,
            &url,
            &os_args(&["ls-remote", "--", &url]),
            deadline,
        );
        assert!(
            matches!(res, Err(GitFailure::Failed { ref detail }) if !detail.is_empty()),
            "expected a git failure with a message, got {res:?}"
        );
        assert!(start.elapsed() < Duration::from_secs(120));
        let reaped = env.reaped.as_ref().unwrap();
        assert!(matches!(reaped.lock().unwrap()[0].try_wait(), Ok(Some(_))));
        assert_eq!(env.spawned.load(Ordering::SeqCst), 1);
    }

    /// `credential.interactive` is turned back on to stand for a git older than
    /// 2.46, so only `base_command`'s askpass environment can stop the prompt.
    /// git also asks HTTP credentials through `SSH_ASKPASS`, so all three
    /// sources are exercised over HTTP.
    #[test]
    fn library_git_never_runs_an_askpass_program() {
        let server = TestServer::unauthorized();
        let url = server.url("team-lib.git");
        let dir = lib_temp_dir();
        let mut ran = Vec::new();
        for source in ["GIT_ASKPASS", "core.askPass", "SSH_ASKPASS"] {
            // Positive control: unprotected git runs this source's script.
            let plain_marker = dir.join(format!("{source}.plain.called"));
            let plain_script = askpass_script(&dir, &plain_marker);
            let mut plain = command("git");
            plain
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", dir.join("empty.gitconfig"))
                .env("GIT_TERMINAL_PROMPT", "0")
                .env_remove("GIT_ASKPASS")
                .env_remove("SSH_ASKPASS")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .args(["-c", "credential.interactive=true"]);
            match source {
                "core.askPass" => {
                    plain
                        .arg("-c")
                        .arg(format!("core.askPass={}", plain_script.display()));
                }
                _ => {
                    plain.env(source, &plain_script);
                }
            }
            if source == "SSH_ASKPASS" {
                plain.env("SSH_ASKPASS_REQUIRE", "force");
            }
            let status = plain.args(["ls-remote", "--", url.as_str()]).status();
            assert!(status.is_ok(), "{source}: plain git did not start");
            assert!(
                plain_marker.exists(),
                "{source}: plain git did not run the askpass program, so the check below would prove nothing"
            );

            let marker = dir.join(format!("{source}.called"));
            let script = askpass_script(&dir, &marker);
            let mut env = GitEnv::for_tests();
            let config_arg = format!("core.askPass={}", script.display());
            let mut args = vec!["-c", "credential.interactive=true"];
            match source {
                "core.askPass" => args.extend(["-c", config_arg.as_str()]),
                _ => env
                    .extra_env
                    .push((OsString::from(source), script.clone().into_os_string())),
            }
            if source == "SSH_ASKPASS" {
                env.extra_env.push((
                    OsString::from("SSH_ASKPASS_REQUIRE"),
                    OsString::from("force"),
                ));
            }
            args.extend(["ls-remote", "--", url.as_str()]);
            let deadline = Instant::now() + Duration::from_secs(60);
            let res = run_git(&env, None, None, &url, &os_args(&args), deadline);
            assert!(
                matches!(res, Err(GitFailure::Failed { .. })),
                "{source}: {res:?}"
            );
            if marker.exists() {
                ran.push(source);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ran.is_empty(), "git ran the askpass program of {ran:?}");
    }

    #[test]
    fn library_git_timeout_kills_silent_server_operation() {
        let server = TestServer::silent();
        let url = server.url("team-lib.git");
        let env = GitEnv::for_tests();
        let start = Instant::now();
        let deadline = start + Duration::from_secs(2);
        let res = run_git(
            &env,
            None,
            None,
            &url,
            &os_args(&["ls-remote", "--", &url]),
            deadline,
        );
        let elapsed = start.elapsed();
        assert_eq!(res, Err(GitFailure::TimedOut { secs: 2 }));
        assert!(
            elapsed >= Duration::from_secs(2),
            "returned before the deadline: {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(15), "took {elapsed:?}");
        assert_all_reaped(&env);
        assert_eq!(env.spawned.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn library_git_file_url_spawns_one_process() {
        let repo = lib_temp_dir();
        let init = command("git")
            .args(["init", "-q", "-b", "main"])
            .arg(&repo)
            .status()
            .unwrap();
        assert!(init.success());
        let path = repo.to_string_lossy().replace('\\', "/");
        let url = format!("file:///{}", path.trim_start_matches('/'));
        let env = GitEnv::for_tests();
        let deadline = Instant::now() + Duration::from_secs(60);
        let res = run_git(
            &env,
            None,
            None,
            &url,
            &os_args(&["ls-remote", "--", &url]),
            deadline,
        );
        assert_eq!(res, Ok(()));
        assert_eq!(env.spawned.load(Ordering::SeqCst), 1);
        assert_all_reaped(&env);

        let missing = format!("{url}-missing");
        let res = run_git(
            &env,
            None,
            None,
            &missing,
            &os_args(&["ls-remote", "--", &missing]),
            deadline,
        );
        assert!(
            matches!(res, Err(GitFailure::Failed { ref detail }) if !detail.is_empty()),
            "{res:?}"
        );
        assert_eq!(env.spawned.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn library_git_production_env_runs_plain_git() {
        let env = GitEnv::production();
        assert_eq!(env.program, OsStr::new("git"));
        assert!(env.path_override.is_none());
        assert!(env.extra_env.is_empty());
        assert!(env.reaped.is_none());
        assert_eq!(env.spawned.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn library_git_is_ssh_url_cases() {
        assert!(is_ssh_url("git@github.com:org/r.git"));
        assert!(is_ssh_url("ssh://git@h/r"));
        assert!(is_ssh_url("SSH://git@h/r"));
        assert!(is_ssh_url("git+ssh://h/r"));
        assert!(is_ssh_url("ssh+git://h/r"));
        assert!(is_ssh_url("  git@h:r  "));
        assert!(is_ssh_url("host:r"));
        assert!(!is_ssh_url("https://h/r"));
        assert!(!is_ssh_url("file:///C:/r"));
        assert!(!is_ssh_url("C:/r"));
        assert!(!is_ssh_url("C:\\r"));
        assert!(!is_ssh_url("./a:b"));
        assert!(!is_ssh_url("/srv/repos/r"));
        assert!(!is_ssh_url(""));
    }

    #[test]
    fn library_git_ssh_batch_mode_needed_rule() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let probe = |answer: SshConfigProbe| {
            let calls = &calls;
            move || {
                calls.set(calls.get() + 1);
                answer
            }
        };
        assert!(!ssh_batch_mode_needed(
            "https://h/r",
            false,
            false,
            probe(SshConfigProbe::Unset)
        ));
        assert_eq!(calls.get(), 0);
        assert!(ssh_batch_mode_needed(
            "git@h:r",
            false,
            false,
            probe(SshConfigProbe::Unset)
        ));
        assert_eq!(calls.get(), 1);
        assert!(!ssh_batch_mode_needed(
            "git@h:r",
            false,
            false,
            probe(SshConfigProbe::Set)
        ));
        assert!(!ssh_batch_mode_needed(
            "git@h:r",
            false,
            false,
            probe(SshConfigProbe::Failed)
        ));
        assert_eq!(calls.get(), 3);
        assert!(!ssh_batch_mode_needed(
            "ssh://h/r",
            true,
            false,
            probe(SshConfigProbe::Unset)
        ));
        assert!(!ssh_batch_mode_needed(
            "ssh://h/r",
            false,
            true,
            probe(SshConfigProbe::Unset)
        ));
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn library_git_ssh_config_probe_reads_core_ssh_command() {
        let env = GitEnv::for_tests();
        let deadline = Instant::now() + Duration::from_secs(30);
        let plain = lib_temp_dir();
        assert_eq!(
            probe_ssh_command_config(&env, Some(&plain), None, deadline),
            SshConfigProbe::Unset
        );
        let repo = lib_temp_dir();
        assert!(
            command("git")
                .args(["init", "-q"])
                .arg(&repo)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            command("git")
                .arg("-C")
                .arg(&repo)
                .args(["config", "core.sshCommand", "ssh -i k"])
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            probe_ssh_command_config(&env, Some(&repo), None, deadline),
            SshConfigProbe::Set
        );
        assert_eq!(
            probe_ssh_command_config(&env, Some(&plain), None, Instant::now()),
            SshConfigProbe::Failed
        );
        let missing = plain.join("does-not-exist");
        assert_eq!(
            probe_ssh_command_config(&env, Some(&missing), None, deadline),
            SshConfigProbe::Failed
        );
        let _ = std::fs::remove_dir_all(&plain);
        let _ = std::fs::remove_dir_all(&repo);
    }

    // ---- Team libraries: clone / pull / re-sync / forced delete ----

    use crate::test_support::{TestRepo, file_url, git_out};
    use std::collections::BTreeMap;

    const LIB_FILE: &str = "muxel-library.toml";
    const FILE_V1: &str = "[[snippets]]\nname = \"A\"\ntext = \"one\"\n";
    const FILE_V2: &str = "[[snippets]]\nname = \"A\"\ntext = \"one\"\n\n[[snippets]]\nname = \"New\"\ntext = \"two\"\n";

    fn lib_deadline() -> Instant {
        Instant::now() + Duration::from_secs(120)
    }

    fn lib_remote() -> TestRepo {
        let repo = TestRepo::init();
        repo.commit(&[(LIB_FILE, FILE_V1), ("README.md", "readme\n")], "init");
        repo
    }

    fn lib_cloned(repo: &TestRepo) -> (PathBuf, uuid::Uuid, PathBuf) {
        let lib_dir = lib_temp_dir();
        let id = uuid::Uuid::new_v4();
        let dest = lib_dir.join(id.to_string());
        let env = GitEnv::for_tests();
        let res = library_clone(
            &env,
            &file_url(repo.path()),
            "",
            &dest,
            &lib_dir,
            lib_deadline(),
        );
        assert_eq!(res, Ok(()));
        (lib_dir, id, dest)
    }

    fn lib_head(dir: &Path) -> String {
        git_out(dir, &["log", "-1", "--format=%H"])
    }

    fn lib_entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn lib_snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_name() == ".git" {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    walk(root, &path, out);
                } else {
                    let rel = path.strip_prefix(root).unwrap().to_string_lossy();
                    out.insert(rel.replace('\\', "/"), std::fs::read(&path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(dir, dir, &mut out);
        out
    }

    fn assert_no_temp_entries(lib_dir: &Path) {
        for name in lib_entries(lib_dir) {
            assert!(
                !name.contains(".r-") && !name.contains(".o-") && !name.contains(".c-"),
                "leftover entry {name}"
            );
        }
    }

    /// A rename hook that fails when the source's name contains any of `bad`.
    fn lib_failing_rename(bad: &'static [&'static str]) -> RenameFn {
        Arc::new(move |src: &Path, dst: &Path| {
            let name = src.file_name().unwrap().to_string_lossy().into_owned();
            if bad.iter().any(|b| name.contains(b)) {
                Err(std::io::Error::other(format!(
                    "injected rename failure: {name}"
                )))
            } else {
                std::fs::rename(src, dst)
            }
        })
    }

    #[test]
    fn library_clone_default_branch_copies_file() {
        let repo = lib_remote();
        let (lib_dir, id, dest) = lib_cloned(&repo);
        assert_eq!(
            std::fs::read_to_string(dest.join(LIB_FILE)).unwrap(),
            FILE_V1
        );
        assert_eq!(lib_head(&dest), repo.git(&["rev-parse", "HEAD"]));
        assert_eq!(lib_entries(&lib_dir), vec![id.to_string()]);
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_clone_checks_out_the_named_branch() {
        let repo = lib_remote();
        repo.git(&["checkout", "-q", "-b", "team"]);
        let team_file = "[[snippets]]\nname = \"Team\"\ntext = \"t\"\n";
        repo.commit(&[(LIB_FILE, team_file)], "team");
        repo.git(&["checkout", "-q", "main"]);
        let lib_dir = lib_temp_dir();
        let dest = lib_dir.join(uuid::Uuid::new_v4().to_string());
        let env = GitEnv::for_tests();
        let res = library_clone(
            &env,
            &file_url(repo.path()),
            "team",
            &dest,
            &lib_dir,
            lib_deadline(),
        );
        assert_eq!(res, Ok(()));
        assert_eq!(
            std::fs::read_to_string(dest.join(LIB_FILE)).unwrap(),
            team_file
        );
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_clone_missing_branch_leaves_nothing() {
        let repo = lib_remote();
        let lib_dir = lib_temp_dir();
        let dest = lib_dir.join(uuid::Uuid::new_v4().to_string());
        let env = GitEnv::for_tests();
        let res = library_clone(
            &env,
            &file_url(repo.path()),
            "no-such-branch",
            &dest,
            &lib_dir,
            lib_deadline(),
        );
        assert!(
            matches!(res, Err(GitFailure::Failed { ref detail }) if !detail.is_empty()),
            "{res:?}"
        );
        assert!(
            lib_entries(&lib_dir).is_empty(),
            "{:?}",
            lib_entries(&lib_dir)
        );
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_clone_creates_missing_lib_dir() {
        let repo = lib_remote();
        let parent = lib_temp_dir();
        let lib_dir = parent.join("data").join("libraries");
        assert!(!lib_dir.exists());
        let dest = lib_dir.join(uuid::Uuid::new_v4().to_string());
        let env = GitEnv::for_tests();
        let res = library_clone(
            &env,
            &file_url(repo.path()),
            "",
            &dest,
            &lib_dir,
            lib_deadline(),
        );
        assert_eq!(res, Ok(()));
        assert_eq!(
            std::fs::read_to_string(dest.join(LIB_FILE)).unwrap(),
            FILE_V1
        );
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn library_resync_creates_missing_lib_dir_and_clones() {
        let repo = lib_remote();
        let parent = lib_temp_dir();
        let lib_dir = parent.join("libraries");
        let id = uuid::Uuid::new_v4();
        let env = GitEnv::for_tests();
        let res = library_resync(
            &env,
            &file_url(repo.path()),
            "",
            &lib_dir,
            id,
            lib_deadline(),
        );
        assert_eq!(res, Ok(()));
        let dest = lib_dir.join(id.to_string());
        assert_eq!(lib_head(&dest), repo.git(&["rev-parse", "HEAD"]));
        assert_eq!(lib_entries(&lib_dir), vec![id.to_string()]);
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn library_git_ceiling_keeps_git_inside_lib_dir() {
        let outer = TestRepo::init();
        outer.commit(&[("outer.txt", "outer\n")], "outer");
        let lib_dir = outer.path().join("libs");
        let folder = lib_dir.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&folder).unwrap();
        let url = file_url(outer.path());
        let args = os_args(&["rev-parse", "--git-dir"]);
        let env = GitEnv::for_tests();

        let unbounded = run_git(&env, Some(&folder), None, &url, &args, lib_deadline());
        assert_eq!(unbounded, Ok(()), "the outer repository is found");
        let bounded = run_git(
            &env,
            Some(&folder),
            Some(&lib_dir),
            &url,
            &args,
            lib_deadline(),
        );
        assert!(
            matches!(bounded, Err(GitFailure::Failed { .. })),
            "{bounded:?}"
        );
    }

    /// `LIB_DIR` sits inside a repository that sets `core.sshCommand`.
    #[test]
    fn library_git_clone_probe_does_not_reach_repo_above_lib_dir() {
        let outer = TestRepo::init();
        outer.commit(&[("outer.txt", "outer\n")], "outer");
        outer.git(&["config", "core.sshCommand", "ssh -i outer-key"]);
        let lib_dir = outer.path().join("libs");
        std::fs::create_dir_all(&lib_dir).unwrap();
        let env = GitEnv::for_tests();
        assert_eq!(
            probe_ssh_command_config(&env, Some(&lib_dir), None, lib_deadline()),
            SshConfigProbe::Set
        );
        assert_eq!(
            probe_ssh_command_config(
                &env,
                Some(&lib_dir),
                Some(clone_ceiling(&lib_dir)),
                lib_deadline()
            ),
            SshConfigProbe::Unset
        );
        let args = os_args(&["rev-parse", "--git-dir"]);
        let res = run_git(
            &env,
            Some(&lib_dir),
            Some(clone_ceiling(&lib_dir)),
            &file_url(outer.path()),
            &args,
            lib_deadline(),
        );
        assert!(matches!(res, Err(GitFailure::Failed { .. })), "{res:?}");
    }

    #[test]
    fn library_pull_without_dot_git_is_not_a_clone_and_spawns_nothing() {
        let outer = TestRepo::init();
        let head = outer.commit(&[("outer.txt", "outer\n")], "outer");
        let clone = outer.path().join("libs").join("x");
        std::fs::create_dir_all(&clone).unwrap();
        let env = GitEnv::for_tests();
        let res = library_pull(&env, &file_url(outer.path()), &clone, lib_deadline());
        assert_eq!(res, Err(GitFailure::NotAClone));
        assert_eq!(env.spawned.load(Ordering::SeqCst), 0);
        assert_eq!(outer.git(&["rev-parse", "HEAD"]), head);
    }

    #[test]
    fn library_pull_fast_forward() {
        let repo = lib_remote();
        let (lib_dir, _, dest) = lib_cloned(&repo);
        let new_head = repo.commit(&[(LIB_FILE, FILE_V2)], "add New");
        let env = GitEnv::for_tests();
        let res = library_pull(&env, &file_url(repo.path()), &dest, lib_deadline());
        assert_eq!(res, Ok(()));
        assert_eq!(lib_head(&dest), new_head);
        assert_eq!(
            std::fs::read_to_string(dest.join(LIB_FILE)).unwrap(),
            FILE_V2
        );
        assert_eq!(git_out(&dest, &["status", "--porcelain"]), "");
        assert_eq!(env.spawned.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_pull_after_force_push_fails_and_head_unchanged() {
        let repo = lib_remote();
        let (lib_dir, _, dest) = lib_cloned(&repo);
        let before = lib_head(&dest);
        let rewritten = repo.force_push(&[(LIB_FILE, FILE_V2)], "rewritten");
        assert_ne!(rewritten, before);
        let env = GitEnv::for_tests();
        let res = library_pull(&env, &file_url(repo.path()), &dest, lib_deadline());
        assert!(
            matches!(res, Err(GitFailure::Failed { ref detail }) if !detail.is_empty()),
            "{res:?}"
        );
        assert_eq!(lib_head(&dest), before);
        assert_eq!(
            std::fs::read_to_string(dest.join(LIB_FILE)).unwrap(),
            FILE_V1
        );
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_pull_conflicting_local_change_fails_without_touching_files() {
        let repo = lib_remote();
        let (lib_dir, _, dest) = lib_cloned(&repo);
        let local = "[[snippets]]\nname = \"A\"\ntext = \"local\"\n";
        std::fs::write(dest.join(LIB_FILE), local).unwrap();
        std::fs::write(dest.join("notes.txt"), "mine\n").unwrap();
        let before_files = lib_snapshot(&dest);
        let before_head = lib_head(&dest);
        repo.commit(&[(LIB_FILE, FILE_V2)], "upstream change");
        let env = GitEnv::for_tests();
        let res = library_pull(&env, &file_url(repo.path()), &dest, lib_deadline());
        assert!(
            matches!(res, Err(GitFailure::Failed { ref detail }) if !detail.is_empty()),
            "{res:?}"
        );
        assert_eq!(lib_snapshot(&dest), before_files);
        assert_eq!(lib_head(&dest), before_head);
        assert_eq!(git_out(&dest, &["stash", "list"]), "");
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_pull_non_conflicting_local_change_is_kept() {
        let repo = lib_remote();
        let (lib_dir, _, dest) = lib_cloned(&repo);
        std::fs::write(dest.join("README.md"), "edited by hand\n").unwrap();
        let new_head = repo.commit(&[(LIB_FILE, FILE_V2)], "upstream change");
        let env = GitEnv::for_tests();
        let res = library_pull(&env, &file_url(repo.path()), &dest, lib_deadline());
        assert_eq!(res, Ok(()));
        assert_eq!(lib_head(&dest), new_head);
        assert_eq!(
            std::fs::read_to_string(dest.join(LIB_FILE)).unwrap(),
            FILE_V2
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("README.md")).unwrap(),
            "edited by hand\n"
        );
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_pull_with_index_lock_fails_and_lock_stays() {
        let repo = lib_remote();
        let (lib_dir, _, dest) = lib_cloned(&repo);
        let lock = dest.join(".git").join("index.lock");
        std::fs::write(&lock, "").unwrap();
        let before = lib_head(&dest);
        repo.commit(&[(LIB_FILE, FILE_V2)], "upstream change");
        let env = GitEnv::for_tests();
        let res = library_pull(&env, &file_url(repo.path()), &dest, lib_deadline());
        assert!(
            matches!(res, Err(GitFailure::Failed { ref detail }) if !detail.is_empty()),
            "{res:?}"
        );
        assert!(lock.exists());
        assert_eq!(lib_head(&dest), before);
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_resync_dirty_clone_matches_remote() {
        let repo = lib_remote();
        repo.commit(&[(".gitignore", "build.log\n")], "ignore build.log");
        let (lib_dir, id, dest) = lib_cloned(&repo);
        // Hand edit, untracked, ignored, a local commit and an orphan index.lock.
        std::fs::write(dest.join("README.md"), "local commit\n").unwrap();
        git_out(&dest, &["commit", "-q", "-am", "local"]);
        std::fs::write(dest.join(LIB_FILE), "edited by hand\n").unwrap();
        std::fs::write(dest.join("notes.txt"), "mine\n").unwrap();
        std::fs::write(dest.join("build.log"), "log\n").unwrap();
        std::fs::write(dest.join(".git").join("index.lock"), "").unwrap();
        let remote_head = repo.commit(&[(LIB_FILE, FILE_V2)], "add New");

        let env = GitEnv::for_tests();
        let res = library_resync(
            &env,
            &file_url(repo.path()),
            "",
            &lib_dir,
            id,
            lib_deadline(),
        );
        assert_eq!(res, Ok(()));
        assert_eq!(git_out(&dest, &["status", "--porcelain", "--ignored"]), "");
        assert_eq!(lib_head(&dest), remote_head);
        assert!(!dest.join("notes.txt").exists());
        assert!(!dest.join("build.log").exists());
        assert!(!dest.join(".git").join("index.lock").exists());
        assert_eq!(
            std::fs::read(dest.join(LIB_FILE)).unwrap(),
            std::fs::read(repo.path().join(LIB_FILE)).unwrap()
        );
        assert_eq!(lib_entries(&lib_dir), vec![id.to_string()]);
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_resync_after_force_push() {
        let repo = lib_remote();
        let (lib_dir, id, dest) = lib_cloned(&repo);
        let rewritten = repo.force_push(&[(LIB_FILE, FILE_V2)], "rewritten");
        let env = GitEnv::for_tests();
        assert!(library_pull(&env, &file_url(repo.path()), &dest, lib_deadline()).is_err());
        let res = library_resync(
            &env,
            &file_url(repo.path()),
            "",
            &lib_dir,
            id,
            lib_deadline(),
        );
        assert_eq!(res, Ok(()));
        assert_eq!(lib_head(&dest), rewritten);
        assert_eq!(
            std::fs::read_to_string(dest.join(LIB_FILE)).unwrap(),
            FILE_V2
        );
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_resync_remote_gone_keeps_clone() {
        let repo = lib_remote();
        let url = file_url(repo.path());
        let (lib_dir, id, dest) = lib_cloned(&repo);
        std::fs::write(dest.join("notes.txt"), "mine\n").unwrap();
        let before_files = lib_snapshot(&dest);
        let before_head = lib_head(&dest);
        drop(repo); // R deleted: the remote is unreachable.
        let env = GitEnv::for_tests();
        let res = library_resync(&env, &url, "", &lib_dir, id, lib_deadline());
        assert!(
            matches!(res, Err(GitFailure::Failed { ref detail }) if !detail.is_empty()),
            "{res:?}"
        );
        assert_eq!(lib_snapshot(&dest), before_files);
        assert_eq!(lib_head(&dest), before_head);
        assert_eq!(lib_entries(&lib_dir), vec![id.to_string()]);
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_resync_timeout_keeps_clone() {
        let repo = lib_remote();
        let (lib_dir, id, dest) = lib_cloned(&repo);
        std::fs::write(dest.join("notes.txt"), "mine\n").unwrap();
        let before_files = lib_snapshot(&dest);
        let before_head = lib_head(&dest);
        let server = TestServer::silent();
        let env = GitEnv {
            timings: Some(Default::default()),
            ..GitEnv::for_tests()
        };
        let start = Instant::now();
        let deadline = start + Duration::from_secs(2);
        let res = library_resync(
            &env,
            &server.url("team-lib.git"),
            "",
            &lib_dir,
            id,
            deadline,
        );
        let finished = Instant::now();
        assert!(matches!(res, Err(GitFailure::TimedOut { .. })), "{res:?}");
        assert_all_reaped(&env);
        assert_eq!(lib_snapshot(&dest), before_files);
        assert_eq!(lib_head(&dest), before_head);
        assert_eq!(lib_entries(&lib_dir), vec![id.to_string()]);
        crate::test_support::assert_git_timeout(&env, deadline, finished);
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_resync_replace_failure_keeps_clone() {
        let repo = lib_remote();
        let (lib_dir, id, dest) = lib_cloned(&repo);
        std::fs::write(dest.join("notes.txt"), "mine\n").unwrap();
        let before_files = lib_snapshot(&dest);
        let before_head = lib_head(&dest);
        repo.commit(&[(LIB_FILE, FILE_V2)], "add New");
        let mut env = GitEnv::for_tests();
        env.rename = lib_failing_rename(&[".r-"]);
        let res = library_resync(
            &env,
            &file_url(repo.path()),
            "",
            &lib_dir,
            id,
            lib_deadline(),
        );
        assert!(
            matches!(res, Err(GitFailure::Io { ref detail }) if detail.contains("injected")),
            "{res:?}"
        );
        assert_eq!(lib_snapshot(&dest), before_files);
        assert_eq!(lib_head(&dest), before_head);
        assert_no_temp_entries(&lib_dir);
        assert_eq!(lib_entries(&lib_dir), vec![id.to_string()]);
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_resync_without_clone_and_remote_fails() {
        let repo = lib_remote();
        let url = file_url(repo.path());
        drop(repo);
        let lib_dir = lib_temp_dir();
        let id = uuid::Uuid::new_v4();
        let env = GitEnv::for_tests();
        let res = library_resync(&env, &url, "", &lib_dir, id, lib_deadline());
        assert!(res.is_err(), "{res:?}");
        assert!(!lib_dir.join(id.to_string()).exists());
        assert!(
            lib_entries(&lib_dir).is_empty(),
            "{:?}",
            lib_entries(&lib_dir)
        );
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_resync_double_failure_leaves_old_clone() {
        let repo = lib_remote();
        let (lib_dir, id, dest) = lib_cloned(&repo);
        std::fs::write(dest.join("notes.txt"), "old clone\n").unwrap();
        repo.commit(&[(LIB_FILE, FILE_V2)], "add New");
        let mut env = GitEnv::for_tests();
        env.rename = lib_failing_rename(&[".r-", ".o-"]);
        let res = library_resync(
            &env,
            &file_url(repo.path()),
            "",
            &lib_dir,
            id,
            lib_deadline(),
        );
        let Err(GitFailure::ResyncRestoreFailed {
            replace,
            restore,
            leftover,
        }) = res
        else {
            panic!("expected ResyncRestoreFailed, got {res:?}");
        };
        assert!(replace.contains("injected"), "{replace}");
        assert!(restore.contains("injected"), "{restore}");
        assert!(!dest.exists());
        let entries = lib_entries(&lib_dir);
        let prefix = format!("{id}.o-");
        let olds: Vec<&String> = entries.iter().filter(|n| n.starts_with(&prefix)).collect();
        assert_eq!(olds.len(), 1, "{entries:?}");
        assert_eq!(&leftover, olds[0]);
        assert_eq!(
            std::fs::read_to_string(lib_dir.join(&leftover).join("notes.txt")).unwrap(),
            "old clone\n"
        );
        assert!(!entries.iter().any(|n| n.contains(".r-")), "{entries:?}");
        assert_eq!(entries.len(), 1, "{entries:?}");
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    fn lib_make_read_only(dir: &Path) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                lib_make_read_only(&path);
            } else {
                let mut perms = std::fs::metadata(&path).unwrap().permissions();
                perms.set_readonly(true);
                std::fs::set_permissions(&path, perms).unwrap();
            }
        }
        let mut perms = std::fs::metadata(dir).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(dir, perms).unwrap();
    }

    #[test]
    fn library_remove_dir_force_read_only_clone_is_deleted() {
        let repo = lib_remote();
        let (lib_dir, _, dest) = lib_cloned(&repo);
        lib_make_read_only(&dest);
        let calls = Arc::new(AtomicUsize::new(0));
        let mut env = GitEnv::for_tests();
        let counter = calls.clone();
        env.remove_dir = Arc::new(move |dir: &Path| {
            counter.fetch_add(1, Ordering::SeqCst);
            std::fs::remove_dir_all(dir)
        });
        assert!(remove_dir_force(&env, &dest).is_ok());
        assert!(!dest.exists());
        let n = calls.load(Ordering::SeqCst);
        assert!((1..=2).contains(&n), "{n} attempts");
        let _ = std::fs::remove_dir_all(&lib_dir);
    }

    #[test]
    fn library_remove_dir_force_failing_delete_is_tried_twice() {
        let dir = lib_temp_dir();
        std::fs::write(dir.join("f.txt"), "x").unwrap();
        lib_make_read_only(&dir);
        let calls = Arc::new(AtomicUsize::new(0));
        let mut env = GitEnv::for_tests();
        let counter = calls.clone();
        env.remove_dir = Arc::new(move |_: &Path| {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(std::io::Error::other("injected delete failure"))
        });
        assert!(remove_dir_force(&env, &dir).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(dir.exists());
        assert!(
            !std::fs::metadata(dir.join("f.txt"))
                .unwrap()
                .permissions()
                .readonly()
        );
        assert!(remove_dir_force(&GitEnv::production(), &dir).is_ok());
        assert!(!dir.exists());
    }

    // ---- Team libraries: local-changes check before a re-sync ----

    /// Tracked `muxel-library.toml`, `a.txt`, `b.txt` and a `.gitignore` with `*.log`.
    fn check_remote() -> TestRepo {
        let repo = TestRepo::init();
        repo.commit(
            &[
                (LIB_FILE, FILE_V1),
                ("a.txt", "a\n"),
                ("b.txt", "b\n"),
                (".gitignore", "*.log\n"),
            ],
            "init",
        );
        repo
    }

    fn check(clone: &Path) -> LocalChanges {
        library_local_changes(&GitEnv::for_tests(), clone, lib_deadline())
    }

    fn changes(files: usize, commits: usize) -> LocalChanges {
        LocalChanges::Changes { files, commits }
    }

    fn local_commit(clone: &Path, name: &str) {
        std::fs::write(clone.join(name), "local\n").unwrap();
        git_out(clone, &["add", name]);
        git_out(clone, &["commit", "-q", "-m", name]);
    }

    fn lib_cleanup(dir: &Path) {
        let _ = remove_dir_force(&GitEnv::production(), dir);
    }

    #[test]
    fn library_temp_suffix_is_eight_hex_digits_and_random() {
        let a = temp_suffix();
        let b = temp_suffix();
        assert_eq!(a.len(), 8, "{a}");
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()), "{a}");
        assert_ne!(a, b);
    }

    /// git's own files under the clone pass `MAX_PATH` while the clone's `.git`
    /// stays well under it (git for Windows rejects a `.git` path of about 230
    /// characters as "'$GIT_DIR' too big", `core.longpaths` or not).
    ///
    /// The padding is sized from the actual temp dir, so the window holds for
    /// any `TEMP` length (CI's differs from a developer machine's).
    #[cfg(windows)]
    #[test]
    fn library_ops_work_past_windows_max_path() {
        use std::os::windows::ffi::OsStrExt;
        /// The `.git` path length the padding aims for.
        const GIT_DIR_TARGET: usize = 205;
        /// Kept clear of git for Windows' "'$GIT_DIR' too big".
        const GIT_DIR_LIMIT: usize = 215;
        const MAX_PATH: usize = 260;
        const SEGMENT: &str = "deep_segment_past_max_path";
        let len = |p: &Path| p.as_os_str().encode_wide().count();
        // `<lib_dir>` + `\<36>.c-<8>\.git`, and that + `\objects\pack\pack-<40>.keep`.
        let git_dir_suffix = 1 + 36 + ".c-".len() + 8 + r"\.git".len();
        let keep_suffix = r"\objects\pack\pack-".len() + 40 + ".keep".len();

        let root = lib_temp_dir();
        let mut lib_dir = root.clone();
        // Pad to exactly `GIT_DIR_TARGET - git_dir_suffix`; each component
        // costs its name plus one separator.
        let mut need = (GIT_DIR_TARGET - git_dir_suffix).saturating_sub(len(&lib_dir));
        while need > SEGMENT.len() + 2 {
            lib_dir.push(SEGMENT);
            need -= SEGMENT.len() + 1;
        }
        if need >= 2 {
            lib_dir.push("p".repeat(need - 1));
        }
        let git_dir = len(&lib_dir) + git_dir_suffix;
        let keep = git_dir + keep_suffix;
        if git_dir >= GIT_DIR_LIMIT {
            eprintln!(
                "skipping: temp dir {} is too long for a `.git` path under {GIT_DIR_LIMIT} \
                 characters (got {git_dir})",
                root.display()
            );
            lib_cleanup(&root);
            return;
        }
        assert!(
            keep > MAX_PATH,
            "precondition: `.git` path is {git_dir} characters (target {GIT_DIR_TARGET}, \
             limit {GIT_DIR_LIMIT}), pack `.keep` path is {keep} (must exceed {MAX_PATH}); \
             lib_dir {}",
            lib_dir.display()
        );
        let repo = check_remote();
        let url = file_url(repo.path());
        let id = uuid::Uuid::new_v4();
        let dest = lib_dir.join(id.to_string());
        let env = GitEnv::for_tests();
        assert_eq!(
            library_clone(&env, &url, "", &dest, &lib_dir, lib_deadline()),
            Ok(())
        );
        assert_eq!(
            std::fs::read_to_string(dest.join(LIB_FILE)).unwrap(),
            FILE_V1
        );
        repo.commit(&[(LIB_FILE, FILE_V2)], "add New");
        assert_eq!(library_pull(&env, &url, &dest, lib_deadline()), Ok(()));
        assert_eq!(
            std::fs::read_to_string(dest.join(LIB_FILE)).unwrap(),
            FILE_V2
        );
        assert_eq!(
            library_local_changes(&env, &dest, lib_deadline()),
            LocalChanges::None
        );
        assert_eq!(
            library_resync(&env, &url, "", &lib_dir, id, lib_deadline()),
            Ok(())
        );
        assert_no_temp_entries(&lib_dir);
        assert_eq!(lib_entries(&lib_dir), vec![id.to_string()]);
        lib_cleanup(&root);
    }

    #[test]
    fn library_check_clean_clone_is_none() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        // No fetch: a new commit in `R` is not looked at.
        repo.commit(&[(LIB_FILE, FILE_V2)], "add New");
        assert_eq!(check(&clone), LocalChanges::None);
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_missing_or_empty_dir_is_no_clone() {
        let lib_dir = lib_temp_dir();
        let env = GitEnv::for_tests();
        let missing = lib_dir.join(uuid::Uuid::new_v4().to_string());
        assert_eq!(
            library_local_changes(&env, &missing, lib_deadline()),
            LocalChanges::NoClone
        );
        let empty = lib_dir.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            library_local_changes(&env, &empty, lib_deadline()),
            LocalChanges::NoClone
        );
        assert_eq!(env.spawned.load(Ordering::SeqCst), 0);
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_counts_modified_deleted_and_untracked_files_one_by_one() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        std::fs::write(clone.join("a.txt"), "changed\n").unwrap();
        std::fs::remove_file(clone.join("b.txt")).unwrap();
        std::fs::write(clone.join("notes.txt"), "mine\n").unwrap();
        std::fs::create_dir_all(clone.join("tmp")).unwrap();
        std::fs::write(clone.join("tmp/x.txt"), "x\n").unwrap();
        std::fs::write(clone.join("tmp/y.txt"), "y\n").unwrap();
        assert_eq!(check(&clone), changes(5, 0));
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_one_untracked_file() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        std::fs::write(clone.join("notes.txt"), "mine\n").unwrap();
        assert_eq!(check(&clone), changes(1, 0));
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_counts_a_staged_rename_once() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        git_out(&clone, &["mv", "a.txt", "renamed.txt"]);
        // `R  renamed.txt\0a.txt\0`: one entry, its source path is not another.
        assert_eq!(
            git_out(&clone, &["status", "--porcelain"]),
            "R  a.txt -> renamed.txt"
        );
        assert_eq!(check(&clone), changes(1, 0));
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_local_commits_are_counted_against_the_upstream() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        local_commit(&clone, "local.txt");
        assert_eq!(check(&clone), changes(0, 1));
        local_commit(&clone, "local2.txt");
        for name in ["u1.txt", "u2.txt", "u3.txt"] {
            std::fs::write(clone.join(name), "u\n").unwrap();
        }
        assert_eq!(check(&clone), changes(3, 2));
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_no_upstream_or_detached_head_is_unknown() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        git_out(&clone, &["branch", "--unset-upstream"]);
        assert_eq!(check(&clone), LocalChanges::Unknown);
        lib_cleanup(&lib_dir);

        let (lib_dir, _, clone) = lib_cloned(&repo);
        git_out(&clone, &["checkout", "-q", "--detach"]);
        assert_eq!(check(&clone), LocalChanges::Unknown);
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_folder_without_git_counts_its_files_without_git() {
        let lib_dir = lib_temp_dir();
        let dir = lib_dir.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::create_dir_all(dir.join("empty/nested")).unwrap();
        std::fs::write(dir.join(LIB_FILE), FILE_V1).unwrap();
        std::fs::write(dir.join("docs/notes.md"), "notes\n").unwrap();
        let before = lib_snapshot(&dir);
        let env = GitEnv::for_tests();
        assert_eq!(
            library_local_changes(&env, &dir, lib_deadline()),
            changes(2, 0)
        );
        assert_eq!(env.spawned.load(Ordering::SeqCst), 0);
        assert!(!dir.join(".git").exists());
        assert_eq!(lib_snapshot(&dir), before);
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_ignored_files_do_not_count() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        std::fs::write(clone.join("build.log"), "log\n").unwrap();
        assert_eq!(git_out(&clone, &["check-ignore", "build.log"]), "build.log");
        assert_eq!(check(&clone), LocalChanges::None);
        std::fs::write(clone.join("build.txt"), "log\n").unwrap();
        assert_eq!(check(&clone), changes(1, 0));
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_git_missing_is_unknown() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        std::fs::write(clone.join("notes.txt"), "mine\n").unwrap();
        let empty_path = lib_temp_dir();
        let env = GitEnv {
            path_override: Some(empty_path.clone().into_os_string()),
            ..GitEnv::for_tests()
        };
        assert_eq!(
            library_local_changes(&env, &clone, lib_deadline()),
            LocalChanges::Unknown
        );
        assert!(clone.join("notes.txt").is_file());
        lib_cleanup(&lib_dir);
        lib_cleanup(&empty_path);
    }

    #[test]
    fn library_check_broken_head_is_unknown_even_inside_another_repo() {
        // `LIB_DIR` inside a dirty clone `P`: if git fell back to `P` the check
        // would answer `Changes`, not `Unknown`.
        let p_origin = TestRepo::init();
        p_origin.commit(&[("p.txt", "p\n")], "init");
        let p_root = lib_temp_dir();
        git_out(&p_root, &["clone", "-q", &file_url(p_origin.path()), "p"]);
        let parent = p_root.join("p");
        std::fs::write(parent.join("dirty.txt"), "dirty\n").unwrap();
        let repo = check_remote();
        let lib_dir = parent.join("libraries");
        let id = uuid::Uuid::new_v4();
        let clone = lib_dir.join(id.to_string());
        let env = GitEnv::for_tests();
        assert_eq!(
            library_clone(
                &env,
                &file_url(repo.path()),
                "",
                &clone,
                &lib_dir,
                lib_deadline()
            ),
            Ok(())
        );
        std::fs::write(clone.join(".git/HEAD"), "garbage").unwrap();
        assert_eq!(check(&clone), LocalChanges::Unknown);
        assert_eq!(std::fs::read(clone.join(".git/HEAD")).unwrap(), b"garbage");
        lib_cleanup(&p_root);
    }

    #[test]
    fn library_check_expired_deadline_is_unknown_without_git() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        let env = GitEnv::for_tests();
        assert_eq!(
            library_local_changes(&env, &clone, Instant::now()),
            LocalChanges::Unknown
        );
        assert_eq!(env.spawned.load(Ordering::SeqCst), 0);
        lib_cleanup(&lib_dir);
    }

    fn index_state(clone: &Path) -> (Vec<u8>, std::time::SystemTime) {
        let index = clone.join(".git/index");
        (
            std::fs::read(&index).unwrap(),
            std::fs::metadata(&index).unwrap().modified().unwrap(),
        )
    }

    #[test]
    fn display_git_reads_leave_index_untouched() {
        let repo = check_remote();
        let clone = repo.path();
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(clone.join(LIB_FILE), FILE_V1).unwrap();
        let index = index_state(clone);
        let loc = RepoLoc::Local(clone.to_path_buf());

        assert_eq!(worktree_change_count(clone), 0);
        assert_eq!(
            index_state(clone),
            index,
            "worktree count refreshed the index"
        );
        assert!(git_status_files(&loc).is_empty());
        assert_eq!(
            index_state(clone),
            index,
            "display status refreshed the index"
        );
        let _ = git_diff_for(&loc, LIB_FILE);
        assert_eq!(
            index_state(clone),
            index,
            "display diff refreshed the index"
        );

        // A stale optional lock must not obstruct reads, but mutations must
        // still honor the index lock owned by another git process.
        let lock = clone.join(".git/index.lock");
        std::fs::write(&lock, "owned by another process").unwrap();
        std::fs::write(clone.join("pending.txt"), "untracked").unwrap();
        let status = git_status_files(&loc);
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].path, "pending.txt");
        assert_eq!(worktree_change_count(clone), 1);
        assert_eq!(
            index_state(clone),
            index,
            "reads under lock refreshed the index"
        );
        assert!(git_stage_path(&loc, LIB_FILE).is_err());
        assert_eq!(std::fs::read(&lock).unwrap(), b"owned by another process");
        std::fs::remove_file(lock).unwrap();
        std::fs::remove_file(clone.join("pending.txt")).unwrap();

        // Positive control: the same status without the read policy writes.
        git_out(clone, &["status", "--porcelain"]);
        assert_ne!(index_state(clone), index, "control: plain status");
    }

    #[test]
    fn library_check_is_read_only_and_offline() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        local_commit(&clone, "local.txt");
        std::fs::write(clone.join("a.txt"), "changed\n").unwrap();
        std::fs::write(clone.join("notes.txt"), "mine\n").unwrap();
        // Same bytes, new mtime: a plain `git status` would rewrite the index.
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(clone.join(LIB_FILE), FILE_V1).unwrap();
        drop(repo); // `R` gone: the check must not need the remote.

        let files = lib_snapshot(&clone);
        let head = lib_head(&clone);
        let refs = git_out(&clone, &["for-each-ref"]);
        let index = index_state(&clone);
        let env = GitEnv::for_tests();

        assert_eq!(
            library_local_changes(&env, &clone, lib_deadline()),
            changes(2, 1)
        );
        assert_eq!(env.spawned.load(Ordering::SeqCst), 2, "status + rev-list");
        assert_all_reaped(&env);
        assert_eq!(lib_snapshot(&clone), files);
        assert_eq!(lib_head(&clone), head);
        assert_eq!(git_out(&clone, &["for-each-ref"]), refs);
        assert_eq!(index_state(&clone), index, "the index was rewritten");
        assert!(!clone.join(".git/index.lock").exists());
        assert!(!clone.join(".git/FETCH_HEAD").exists());

        // Without GIT_OPTIONAL_LOCKS=0 the same status does rewrite the index.
        git_out(&clone, &["status", "--porcelain"]);
        assert_ne!(index_state(&clone), index, "control: plain status");
        lib_cleanup(&lib_dir);
    }

    #[test]
    fn library_check_runs_no_askpass_program() {
        let repo = check_remote();
        let (lib_dir, _, clone) = lib_cloned(&repo);
        std::fs::write(clone.join("notes.txt"), "mine\n").unwrap();
        let dir = lib_temp_dir();
        let marker = dir.join("M");
        let script = askpass_script(&dir, &marker);
        let mut env = GitEnv::for_tests();
        for var in ["GIT_ASKPASS", "SSH_ASKPASS"] {
            env.extra_env
                .push((OsString::from(var), script.clone().into_os_string()));
        }
        env.extra_env.push((
            OsString::from("SSH_ASKPASS_REQUIRE"),
            OsString::from("force"),
        ));
        assert_eq!(
            library_local_changes(&env, &clone, lib_deadline()),
            changes(1, 0)
        );
        assert!(!marker.exists());
        lib_cleanup(&lib_dir);
        lib_cleanup(&dir);
    }

    // ---- Branch-poll stamp ----

    #[test]
    fn git_ref_stamp_moves_with_head_and_branches() {
        let repo = TestRepo::init();
        repo.commit(&[("a.txt", "one\n")], "init");
        let base = git_ref_stamp(repo.path());
        assert_eq!(base, git_ref_stamp(repo.path()), "stable while untouched");
        let deeper = repo.path().join("src").join("deep");
        std::fs::create_dir_all(&deeper).unwrap();
        assert_eq!(git_ref_stamp(&deeper), base, "found from a subdirectory");

        repo.git(&["branch", "feature/x"]);
        let created = git_ref_stamp(repo.path());
        assert_ne!(created, base, "new nested branch");

        repo.git(&["checkout", "-q", "feature/x"]);
        let switched = git_ref_stamp(repo.path());
        assert_ne!(switched, created, "checkout");

        repo.git(&["checkout", "-q", "main"]);
        repo.git(&["pack-refs", "--all"]);
        let packed = git_ref_stamp(repo.path());
        repo.git(&["branch", "-D", "feature/x"]);
        assert_ne!(git_ref_stamp(repo.path()), packed, "packed branch deleted");
    }

    #[test]
    fn git_ref_stamp_reads_a_linked_worktrees_branches_from_the_main_repo() {
        let repo = TestRepo::init();
        repo.commit(&[("a.txt", "one\n")], "init");
        let wt = crate::test_support::short_temp_path();
        repo.git(&["worktree", "add", "-q", "-b", "wt", &wt.to_string_lossy()]);
        let before = git_ref_stamp(&wt);
        assert_ne!(before, git_ref_stamp(repo.path()), "its own HEAD");
        repo.git(&["branch", "other"]);
        assert_ne!(git_ref_stamp(&wt), before, "branch made in the main repo");
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn git_ref_stamp_notices_git_init() {
        let dir = lib_temp_dir();
        let plain = git_ref_stamp(&dir);
        assert_eq!(plain, git_ref_stamp(&dir));
        git_out(&dir, &["init", "-q", "-b", "main"]);
        assert_ne!(git_ref_stamp(&dir), plain);
        lib_cleanup(&dir);
    }

    /// What `f` returned, and how many git launches it made on this thread.
    fn launches<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let before = LAUNCHES.with(std::cell::Cell::get);
        let out = f();
        (out, LAUNCHES.with(std::cell::Cell::get) - before)
    }

    /// The branch poll's one launch lists the branches with HEAD's marked, as
    /// git spells it; only a listing that marks none costs a second.
    #[test]
    fn the_branch_poll_reads_the_branch_with_the_list() {
        let repo = TestRepo::init();
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        let read = || launches(|| read_branches(&loc));
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let main = Some("main".to_string());
        let unborn = BranchRead::Read(main.clone(), vec![]);
        assert_eq!(read(), (unborn, 2), "before the first commit");
        repo.commit(&[("a.txt", "one\n")], "init");
        repo.git(&["branch", "other"]);
        let on_main = BranchRead::Read(main, names(&["main", "other"]));
        assert_eq!(read(), (on_main, 1), "on a branch");
        // Git's short name for the branch would be `heads/v1`.
        repo.git(&["switch", "-q", "-c", "v1"]);
        repo.git(&["tag", "v1"]);
        let listed = names(&["main", "other", "v1"]);
        let on_v1 = BranchRead::Read(Some("v1".to_string()), listed.clone());
        assert_eq!(read(), (on_v1, 1), "a tag shares its name");
        repo.git(&["switch", "-q", "--detach"]);
        assert_eq!(read(), (BranchRead::Read(None, listed), 2), "detached");
        let plain = lib_temp_dir();
        let read_plain = launches(|| read_branches(&RepoLoc::Local(plain.clone())));
        assert_eq!(
            read_plain,
            (BranchRead::Read(None, vec![]), 1),
            "no repository"
        );
        lib_cleanup(&plain);
    }

    /// With `core.preferSymlinkRefs` git writes a symbolic ref as a symlink
    /// holding the name of the ref it points at, which no file is at relative
    /// to the link. git still reads it, so a branch named like the remote is
    /// `heads/origin` to git.
    #[test]
    fn a_symlinked_remote_head_leaves_the_branch_spelled_as_git_spells_it() {
        let repo = TestRepo::init();
        repo.commit(&[("a.txt", "one\n")], "init");
        repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        repo.git(&["switch", "-q", "-c", "origin"]);
        let link = repo.path().join(".git/refs/remotes/origin/HEAD");
        let target: PathBuf = ["refs", "remotes", "origin", "main"].iter().collect();
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&target, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&target, &link);
        if made.is_err() {
            eprintln!("skipping: can't make a symlink here");
            return;
        }
        let names = repo.git(&["symbolic-ref", "refs/remotes/origin/HEAD"]);
        assert_eq!(
            names.trim(),
            "refs/remotes/origin/main",
            "git reads the link"
        );
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        assert_eq!(repo_current_branch(&loc).as_deref(), Some("heads/origin"));
        let BranchRead::Read(branch, _) = read_branches(&loc) else {
            panic!("a local read is always read");
        };
        assert_eq!(branch.as_deref(), Some("origin"));
    }

    /// `rev-parse` exits 128 both before the first commit and where there's no
    /// repository, over ssh too; only before the first commit is there a branch
    /// for `symbolic-ref` to name.
    #[test]
    fn the_branch_read_asks_symbolic_ref_only_before_the_first_commit() {
        let plain = lib_temp_dir();
        let loc = RepoLoc::Local(plain.clone());
        let read = launches(|| repo_current_branch(&loc));
        assert_eq!(read, (None, 1), "no repository");
        lib_cleanup(&plain);
        let repo = TestRepo::init();
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        let main = Some("main".to_string());
        let read = launches(|| repo_current_branch(&loc));
        assert_eq!(read, (main.clone(), 2), "before the first commit");
        repo.commit(&[("a.txt", "one\n")], "init");
        assert_eq!(
            launches(|| repo_current_branch(&loc)),
            (main, 1),
            "on a branch"
        );
    }

    /// `git init` a reftable repository on `branch`; `false`, with a note, when
    /// this git can't.
    fn init_reftable(dir: &Path, branch: &str) -> bool {
        let init = command("git")
            .arg("-C")
            .arg(dir)
            .args(["init", "-q", "--ref-format=reftable", "-b", branch])
            .output()
            .unwrap();
        if !init.status.success() {
            eprintln!("skipping: this git has no reftable support");
        }
        init.status.success()
    }

    #[test]
    fn git_ref_stamp_sees_a_switch_in_a_linked_reftable_worktree() {
        let dir = lib_temp_dir();
        if !init_reftable(&dir, "main") {
            return lib_cleanup(&dir);
        }
        git_out(&dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git_out(&dir, &["branch", "one"]);
        git_out(&dir, &["branch", "two"]);
        let wt = crate::test_support::short_temp_path();
        git_out(
            &dir,
            &["worktree", "add", "-q", &wt.to_string_lossy(), "one"],
        );
        let before = git_ref_stamp(&wt);
        git_out(&wt, &["switch", "-q", "two"]);
        assert_ne!(
            git_ref_stamp(&wt),
            before,
            "switched between existing branches"
        );
        let _ = std::fs::remove_dir_all(&wt);
        lib_cleanup(&dir);
    }

    /// Whether this process has a variable set that points git elsewhere, so
    /// a check of the lookup itself would follow it.
    fn discovery_env_set() -> bool {
        let set = GIT_DISCOVERY_ENV
            .iter()
            .any(|key| std::env::var_os(key).is_some());
        if set {
            eprintln!("skipping a lookup check: a git discovery variable is set here");
        }
        set
    }

    /// Seconds after the first poll at which the gate checks below ask whether
    /// git may run: the next tick, then either side of the unsettled backstop
    /// and of the settled one.
    const TICKS: [u64; 5] = [1, 59, 60, 299, 300];
    /// Shut until the settled backstop: nothing git reads moved.
    const SHUT: [bool; 5] = [false, false, false, false, true];
    /// Open from the next tick: the stamp moved.
    const OPEN: [bool; 5] = [true; 5];
    /// Shut until the unsettled backstop, master's one minute.
    const MINUTE: [bool; 5] = [false, false, true, true, true];

    /// Whether the branch poll's gate, kept as the app keeps it, lets git run
    /// at each of [`TICKS`] after `change`, with git's environment read from
    /// `env`. Each tick takes a fresh stamp, as the poll does.
    fn gate_opens(dir: &Path, env: &[(&str, &Path)], change: impl FnOnce()) -> [bool; 5] {
        let lookup = |key: &str| {
            env.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.as_os_str().to_owned())
        };
        let mut gate = muxel_core::refresh_gate::RefreshGate::per_stamp(GitRefStamp::backstop);
        let start = Instant::now();
        let first = git_ref_stamp_with(dir, lookup);
        assert!(gate.due(&(), &first, start), "the first poll runs git");
        gate.record((), first, start);
        change();
        TICKS.map(|secs| {
            let stamp = git_ref_stamp_with(dir, lookup);
            gate.due(&(), &stamp, start + Duration::from_secs(secs))
        })
    }

    /// The gate must let git run on the next tick when the stamp sees git's
    /// answer move, wait for master's one-minute backstop where the stamp
    /// can't see what git reads, and otherwise wait for the five-minute one.
    #[test]
    fn the_branch_gate_reopens_whenever_gits_answer_can_move() {
        let repo = TestRepo::init();
        repo.commit(&[("a.txt", "one\n")], "init");
        repo.git(&["branch", "other"]);
        let switch = |branch: &str| {
            repo.git(&["switch", "-q", branch]);
        };
        let mut wrong = Vec::new();
        let mut expect = |case: &str, want: [bool; 5], got: [bool; 5]| {
            if got != want {
                wrong.push(format!(
                    "{case}: due at {TICKS:?} s was {got:?}, want {want:?}"
                ));
            }
        };
        expect("untouched", SHUT, gate_opens(repo.path(), &[], || {}));
        expect(
            "a switch",
            OPEN,
            gate_opens(repo.path(), &[], || switch("other")),
        );

        // The stamp watches the folder shown; git reads the repo named.
        let shown = TestRepo::init();
        shown.commit(&[("b.txt", "two\n")], "init");
        let chosen = repo.path().join(".git");
        for key in ["GIT_DIR", "GIT_COMMON_DIR"] {
            let got = gate_opens(shown.path(), &[(key, &chosen)], || switch("main"));
            expect(&format!("{key}: a switch there"), MINUTE, got);
            switch("other");
        }

        // The stamp holds branch names, not what a symbolic one names.
        repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
        let onto_alias = || {
            repo.git(&["symbolic-ref", "HEAD", "refs/heads/alias"]);
        };
        let got = gate_opens(repo.path(), &[], onto_alias);
        expect("HEAD moved onto a symbolic branch", OPEN, got);
        let retarget = || {
            repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/other"]);
        };
        let got = gate_opens(repo.path(), &[], retarget);
        expect("that branch retargeted", MINUTE, got);
        if !discovery_env_set() {
            let loc = RepoLoc::Local(repo.path().to_path_buf());
            assert_eq!(repo_current_branch(&loc).as_deref(), Some("other"));
        }
        let off_alias = || {
            repo.git(&["symbolic-ref", "HEAD", "refs/heads/other"]);
        };
        let got = gate_opens(repo.path(), &[], off_alias);
        expect("HEAD back on a plain branch", OPEN, got);
        repo.git(&["update-ref", "-d", "--no-deref", "refs/heads/alias"]);

        // Folders git walks on past must not take the repo's place.
        let fixture = repo.path().join("fixture");
        for part in ["objects", "refs"] {
            std::fs::create_dir_all(fixture.join(part)).unwrap();
        }
        std::fs::write(fixture.join("HEAD"), "fixture\n").unwrap();
        let got = gate_opens(&fixture, &[], || switch("main"));
        expect("objects, refs and a HEAD git rejects", OPEN, got);
        let hollow = repo.path().join("hollow");
        std::fs::create_dir_all(hollow.join(".git")).unwrap();
        let got = gate_opens(&hollow, &[], || switch("other"));
        expect("an empty .git folder", OPEN, got);
        let got = gate_opens(&fixture, &[], || {});
        expect("below them, untouched", SHUT, got);

        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// A branch's name can start or end in a no-break space, which is part of it.
    #[test]
    fn a_name_with_unicode_whitespace_still_matches_the_branch_list() {
        let repo = TestRepo::init();
        repo.commit(&[("a.txt", "one\n")], "init");
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        for name in ["topic\u{a0}", "\u{a0}topic"] {
            repo.git(&["switch", "-q", "-c", name]);
            if !discovery_env_set() {
                let current = repo_current_branch(&loc);
                let listed = list_branches(&loc);
                assert!(
                    current.as_ref().is_some_and(|c| listed.contains(c)),
                    "{name:?}: {current:?} isn't in {listed:?}"
                );
            }
            repo.git(&["switch", "-q", "main"]);
        }
    }
}

#[cfg(test)]
mod stray_repository_tests {
    use super::lands_in_stray_repository;
    use std::fs;
    use std::path::{Path, PathBuf};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("muxel-stray-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            // As git sees it: a temp folder can be a link on macOS.
            Self(path.canonicalize().unwrap())
        }

        fn folder(&self, path: &str) -> PathBuf {
            let folder = self.0.join(path);
            fs::create_dir_all(&folder).unwrap();
            folder
        }

        /// What a clone can bring along: a folder laid out as a repository.
        fn laid_out(&self, path: &str) -> PathBuf {
            let folder = self.folder(path);
            fs::write(folder.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            fs::create_dir_all(folder.join("objects")).unwrap();
            fs::create_dir_all(folder.join("refs")).unwrap();
            fs::write(folder.join("config"), "").unwrap();
            folder
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn git_is_kept_out_of_a_folder_that_is_only_laid_out_as_a_repository() {
        let fx = Fixture::new();
        let root = fx.folder("app");
        fs::create_dir_all(root.join(".git")).unwrap();
        let stray = |folder: &Path| lands_in_stray_repository(&root, folder);

        // The project's checkout and folders of it: git finds `.git` above them.
        assert!(!stray(&root));
        assert!(!stray(&fx.folder("app/packages/api")));
        // A linked worktree beside it has a `.git` file.
        let linked = fx.folder("app-worktrees/a");
        fs::write(linked.join(".git"), "gitdir: ../../app/.git/worktrees/a\n").unwrap();
        assert!(!stray(&linked) && !stray(&fx.folder("app-worktrees/a/src")));
        // A folder that is gone names no repository at all.
        assert!(!stray(&fx.0.join("app-worktrees/gone")));

        // What came with the clone: git would take it as a repository of its
        // own, there and in every folder below it.
        let planted = fx.laid_out("app/vendor/planted");
        assert!(stray(&planted));
        assert!(stray(&fx.folder("app/vendor/planted/deeper/still")));
        // Half a layout is no repository to git either.
        let half = fx.folder("app/vendor/half");
        fs::write(half.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(!stray(&half));
        // A path git would resolve differently from how it reads is refused. Put
        // together as text: joined to a path Windows writes in full, `..` is
        // already worked out.
        let dotted = format!("{}/packages/../vendor/missing/..", root.display());
        assert!(stray(Path::new(&dotted)));
        assert!(stray(Path::new("relative/folder")));

        // A bare repository its user added as the project is theirs, with the
        // worktrees inside it.
        let bare = fx.laid_out("bare");
        let inside = fx.folder("bare/feature");
        fs::write(inside.join(".git"), "gitdir: ../worktrees/feature\n").unwrap();
        assert!(!lands_in_stray_repository(&bare, &bare));
        assert!(!lands_in_stray_repository(&bare, &inside));
        assert!(!lands_in_stray_repository(&bare, &bare.join("gone")));
        // But not as seen from another project.
        assert!(lands_in_stray_repository(&root, &bare));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_a_stray_repository_is_followed() {
        let fx = Fixture::new();
        let root = fx.folder("app");
        fs::create_dir_all(root.join(".git")).unwrap();
        let planted = fx.laid_out("app/assets/planted");
        std::os::unix::fs::symlink(&planted, root.join("docs")).unwrap();
        std::os::unix::fs::symlink(root.join("assets"), root.join("media")).unwrap();
        assert!(lands_in_stray_repository(&root, &root.join("docs")));
        assert!(lands_in_stray_repository(
            &root,
            &root.join("media/planted")
        ));
    }
}
