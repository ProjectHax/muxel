//! Blocking git and `gh` helpers for unattended workflow runs. Call them off the
//! UI thread.
//!
//! A run works with nobody at the keyboard, which gives these helpers two
//! properties that matter more than anything else in the file:
//!
//! 1. **Nothing may ever wait for a person.** Every command runs with no stdin,
//!    no controlling terminal and an environment that turns prompts, editors and
//!    credential dialogs off, and every command has a deadline. When the deadline
//!    passes the command is killed together with its children.
//! 2. **A failure must never look like "nothing changed".** The engine discards a
//!    worktree when a run changed nothing, so every helper returns `Err` when git
//!    fails, never a zero or an empty result.

use crate::integrations;
use anyhow::{Context, Result, anyhow, bail};
use muxel_core::workflow::prompts::REPORT_DIR;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often a running command is checked for having exited.
const POLL: Duration = Duration::from_millis(20);

/// How long to wait for a pipe to reach its end once the command has exited. A
/// grandchild that outlives the command can keep the pipe open.
const PIPE_GRACE: Duration = Duration::from_secs(1);

/// How much of a failed command's output [`failure`] keeps.
const DETAIL_CHARS: usize = 2_000;

/// Serializes edits of `info/exclude` between the threads of this process, so
/// two runs starting together cannot both add the line.
static EXCLUDE_LOCK: Mutex<()> = Mutex::new(());

/// What a finished command left behind.
struct Finished {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// One pipe of a child, read to its end on its own thread so that a full pipe
/// can never block the child.
struct Drain {
    /// Everything read so far.
    bytes: Arc<Mutex<Vec<u8>>>,
    /// Receives once the pipe has reached its end.
    done: Receiver<()>,
}

fn drain(mut pipe: impl Read + Send + 'static) -> Drain {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let (finished, done) = mpsc::channel();
    let sink = Arc::clone(&bytes);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = finished.send(());
    });
    Drain { bytes, done }
}

impl Drain {
    /// The output, waiting at most [`PIPE_GRACE`] for the pipe to end. Past that
    /// it is what has arrived so far.
    fn collect(self) -> String {
        let _ = self.done.recv_timeout(PIPE_GRACE);
        let bytes = self.bytes.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// The command's name for error text: the program and its leading words
/// (`git commit`, `gh pr create`), without any option or value after them. Git's
/// own `-c key=value` settings in front of the subcommand are skipped.
fn describe(cmd: &Command) -> String {
    let program = Path::new(cmd.get_program());
    let mut text = program
        .file_name()
        .unwrap_or(program.as_os_str())
        .to_string_lossy()
        .into_owned();
    let mut args = cmd.get_args().peekable();
    while args.next_if_eq(&OsStr::new("-c")).is_some() {
        args.next();
    }
    for word in args
        .take(3)
        .take_while(|arg| !arg.to_string_lossy().starts_with('-'))
    {
        text.push(' ');
        text.push_str(&word.to_string_lossy());
    }
    text
}

/// Kill `child` and everything it started, then reap it.
///
/// On Unix `child` must have been started with [`new_session`]: its pid is then
/// the id of a process group that holds the whole tree. On Windows the tree is
/// killed with `taskkill /T`, as for every other process muxel runs under a
/// deadline.
fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        // SAFETY: `killpg` only sends a signal. The child called `setsid`, so its
        // pid is its process group's id, and it has not been reaped, so the pid
        // cannot belong to anything else yet.
        unsafe {
            libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        integrations::kill_process_tree(child);
    }
    let _ = child.wait();
}

/// Make what `cmd` runs unable to wait for a person: the environment that turns
/// off the prompts, editors and credential dialogs of git, `gh` and ssh, and no
/// colour. Shared with the runner of a workflow's command steps, which runs
/// whatever the person wrote under the same promise.
pub(crate) fn non_interactive(cmd: &mut Command) {
    muxel_core::child_env::remove_profiler_env(cmd);
    // Set after anything else so that nothing inherited undoes it. An empty
    // `GIT_ASKPASS` makes git skip every askpass program (`GIT_ASKPASS`,
    // `core.askPass`, `SSH_ASKPASS`), and ssh itself never runs `SSH_ASKPASS`.
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_ASKPASS", "")
        .env_remove("SSH_ASKPASS")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1");
}

/// Start `cmd`'s child in a session of its own, so that it has no controlling
/// terminal to open and leads a process group that [`kill_tree`] can kill whole.
#[cfg(unix)]
pub(crate) fn new_session(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `setsid` is async-signal-safe and the only call between fork
    // and exec. A new session has no controlling terminal, so git and ssh
    // cannot open /dev/tty to prompt, and the child leads its own process
    // group so the whole tree can be killed.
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

/// Run `cmd` to its end or to `deadline`, whichever comes first.
///
/// The command gets no terminal and a non-interactive environment, and `stdin`
/// is fed to it when given (it has none otherwise). Past `deadline` the command
/// and its children are killed and the result is an error saying it timed out.
fn run(mut cmd: Command, stdin: Option<&[u8]>, deadline: Instant) -> Result<Finished> {
    non_interactive(&mut cmd);
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(unix)]
    new_session(&mut cmd);

    let what = describe(&cmd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            // A missing working folder fails the spawn: on Unix the same way a
            // missing program does ("not found"), on Windows with an error of
            // its own ("the directory name is invalid"). Say what it is on both.
            if let Some(dir) = cmd.get_current_dir()
                && !dir.exists()
            {
                bail!("`{what}` was not run: {} does not exist", dir.display());
            }
            if e.kind() == ErrorKind::NotFound {
                bail!(
                    "`{}` was not found (is it installed and on PATH?)",
                    cmd.get_program().to_string_lossy()
                );
            }
            return Err(e).with_context(|| format!("starting `{what}`"));
        }
    };

    if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let bytes = bytes.to_vec();
        // The thread ends when the child has read everything, exits or is killed.
        // Closing the pipe by dropping it is what tells the child the input is over.
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                kill_tree(&mut child);
                return Err(e).with_context(|| format!("waiting for `{what}`"));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            kill_tree(&mut child);
            bail!("`{what}` timed out");
        }
        std::thread::sleep((deadline - now).min(POLL));
    };

    Ok(Finished {
        status,
        stdout: stdout.map(Drain::collect).unwrap_or_default(),
        stderr: stderr.map(Drain::collect).unwrap_or_default(),
    })
}

/// The error for a command that ran and failed: `{what}: {detail}`, where the
/// detail is the last [`DETAIL_CHARS`] characters of its stderr, or of its stdout
/// when stderr is empty, or its exit status when both are.
fn failure(what: &str, done: &Finished) -> anyhow::Error {
    let text = if done.stderr.trim().is_empty() {
        &done.stdout
    } else {
        &done.stderr
    }
    .trim();
    let start = text
        .char_indices()
        .rev()
        .nth(DETAIL_CHARS - 1)
        .map_or(0, |(i, _)| i);
    let detail = text[start..].trim();
    if detail.is_empty() {
        anyhow!("{what}: exited with {}", done.status)
    } else {
        anyhow!("{what}: {detail}")
    }
}

/// [`run`], with a command that exits unsuccessfully turned into an error.
fn run_checked(cmd: Command, stdin: Option<&[u8]>, deadline: Instant) -> Result<Finished> {
    let what = describe(&cmd);
    let done = run(cmd, stdin, deadline)?;
    if done.status.success() {
        Ok(done)
    } else {
        Err(failure(&what, &done))
    }
}

/// `git` in `dir`, ready for its arguments.
fn git(dir: &Path) -> Command {
    let mut cmd = integrations::command("git");
    cmd.current_dir(dir);
    cmd
}

/// Run `git args…` in `dir`; an unsuccessful exit is an error.
fn git_checked(dir: &Path, args: &[&str], deadline: Instant) -> Result<Finished> {
    let mut cmd = git(dir);
    cmd.args(args);
    run_checked(cmd, None, deadline)
}

/// Git's own setting that keeps `diff` from refreshing the index. Without it a
/// `diff` against a commit rewrites the index even with optional locks off.
const NO_INDEX_REFRESH: &str = "diff.autoRefreshIndex=false";

/// `git` in `dir` for a command that only reads. A run can read a repository
/// while an agent is using it, so the command must not take git's optional locks
/// (the index lock `status` would otherwise take to refresh the index).
fn git_read(dir: &Path) -> Command {
    let mut cmd = git(dir);
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", NO_INDEX_REFRESH]);
    cmd
}

/// [`git_checked`] for a command that only reads.
fn git_read_checked(dir: &Path, args: &[&str], deadline: Instant) -> Result<Finished> {
    let mut cmd = git_read(dir);
    cmd.args(args);
    run_checked(cmd, None, deadline)
}

/// The pathspec that leaves the review reports out of a command that covers the
/// whole work tree (with `:/` before it): reports are recognised at any depth,
/// whichever folder of the work tree the command runs in.
fn report_pathspec() -> String {
    format!(":(top,exclude,glob)**/{REPORT_DIR}/**")
}

/// The pathspec that selects only the review reports, at any depth.
fn only_reports_pathspec() -> String {
    format!(":(top,glob)**/{REPORT_DIR}/**")
}

/// Whether `path` (as git prints it, relative to the top of the work tree) is a
/// review report, at any depth.
fn is_report(path: &str) -> bool {
    path == REPORT_DIR
        || path.starts_with(&format!("{REPORT_DIR}/"))
        || path.contains(&format!("/{REPORT_DIR}/"))
}

/// Refuse a value that git or gh would read as an option, or that is empty.
fn check_arg(what: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("{what} is empty");
    }
    if value.starts_with('-') {
        bail!("{what} {value:?} starts with `-`");
    }
    Ok(())
}

/// `git rev-parse HEAD` in `dir`: the commit checked out there.
pub(crate) fn head_sha(dir: &Path, deadline: Instant) -> Result<String> {
    let done = git_read_checked(dir, &["rev-parse", "HEAD"], deadline)?;
    let sha = done.stdout.trim();
    if sha.is_empty() {
        bail!("git rev-parse: printed no commit");
    }
    Ok(sha.to_string())
}

/// What a run changed in its worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WorktreeDelta {
    /// Commits on HEAD that the base commit does not have.
    pub commits: u32,
    /// Staged, unstaged and untracked paths, review reports excluded.
    pub dirty: u32,
}

impl WorktreeDelta {
    /// Whether nothing at all changed.
    // For this module's tests: the engine reads the two counts itself.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.commits == 0 && self.dirty == 0
    }
}

/// What changed in `dir` since `base_sha`: the commits made on top of it and the
/// paths still uncommitted. An error when `dir` is missing or git fails,
/// including for a base it does not know; a failure is never an empty delta.
pub(crate) fn worktree_delta(
    dir: &Path,
    base_sha: &str,
    deadline: Instant,
) -> Result<WorktreeDelta> {
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    check_arg("base commit", base_sha)?;
    let range = format!("{base_sha}..HEAD");
    let counted = git_read_checked(dir, &["rev-list", "--count", &range], deadline)?;
    let commits = counted
        .stdout
        .trim()
        .parse::<u32>()
        .with_context(|| format!("git rev-list: unexpected output {:?}", counted.stdout))?;
    let pathspec = report_pathspec();
    let status = git_read_checked(
        dir,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--",
            ":/",
            &pathspec,
        ],
        deadline,
    )?;
    let dirty = status
        .stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    Ok(WorktreeDelta {
        commits,
        dirty: u32::try_from(dirty).unwrap_or(u32::MAX),
    })
}

/// How many distinct paths differ from `base_sha` in `dir`: tracked files changed
/// by commits or by uncommitted edits, plus untracked files that are not ignored,
/// anywhere in the work tree. Review reports are left out.
pub(crate) fn changed_files(dir: &Path, base_sha: &str, deadline: Instant) -> Result<u32> {
    check_arg("base commit", base_sha)?;
    // `-z` keeps git from quoting unusual names, so the same path always reads
    // the same. `diff` names paths from the top of the work tree; `--full-name`
    // and `:/` make `ls-files` do the same, for the whole work tree.
    let tracked = git_read_checked(
        dir,
        // `--no-relative`: a user's `diff.relative` must not shorten the names.
        &["diff", "--name-only", "--no-relative", "-z", base_sha, "--"],
        deadline,
    )?;
    let untracked = git_read_checked(
        dir,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
            "--",
            ":/",
        ],
        deadline,
    )?;
    let paths: HashSet<&str> = tracked
        .stdout
        .split('\0')
        .chain(untracked.stdout.split('\0'))
        .filter(|path| !path.is_empty() && !is_report(path))
        .collect();
    Ok(u32::try_from(paths.len()).unwrap_or(u32::MAX))
}

/// Make the repository `dir` belongs to ignore the review reports, at any depth,
/// by adding `**/{REPORT_DIR}/` to `info/exclude` in its shared git directory. A linked
/// worktree shares that file with its main repository, which is the point: the
/// project's own `.gitignore` is only seen by a worktree when it is committed.
/// Adding the line twice does nothing.
pub(crate) fn exclude_reports(dir: &Path, deadline: Instant) -> Result<()> {
    let common = git_read_checked(dir, &["rev-parse", "--git-common-dir"], deadline)?;
    let common = common.stdout.trim_end_matches(['\r', '\n']);
    if common.is_empty() {
        bail!("git rev-parse: printed no git directory");
    }
    // A relative answer is relative to `dir`; joining an absolute one keeps it.
    let info = dir.join(common).join("info");
    std::fs::create_dir_all(&info).with_context(|| format!("creating {}", info.display()))?;
    let file = info.join("exclude");
    let line = format!("**/{REPORT_DIR}/");

    let _lock = EXCLUDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let existing = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    if String::from_utf8_lossy(&existing)
        .lines()
        .any(|l| l.trim() == line)
    {
        return Ok(());
    }
    let mut addition = String::new();
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        addition.push('\n');
    }
    addition.push_str(&line);
    addition.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| f.write_all(addition.as_bytes()))
        .with_context(|| format!("writing {}", file.display()))
}

/// How long the cleanup of a failed [`create_run_worktree`] may take, counted
/// from when it starts: the deadline of the run may already have passed.
const CLEANUP: Duration = Duration::from_secs(10);

/// What a run's worktree was made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RunBase {
    /// The new worktree's HEAD: the commit the run's changes are measured from.
    pub sha: String,
    /// What the worktree was made from, for its diff to compare with: the branch
    /// the repository had checked out, or `sha` when its HEAD was detached.
    pub made_from: String,
}

/// The branch `repo` has checked out, or `None` when its HEAD is detached.
fn checked_out_branch(repo: &Path, deadline: Instant) -> Result<Option<String>> {
    let mut cmd = git_read(repo);
    cmd.args(["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let done = run(cmd, None, deadline)?;
    match done.status.code() {
        Some(0) => match done.stdout.trim() {
            "" => bail!("git symbolic-ref: printed no branch"),
            branch => Ok(Some(branch.to_string())),
        },
        // Exit status 1 is a detached HEAD.
        Some(1) => Ok(None),
        _ => Err(failure("git symbolic-ref", &done)),
    }
}

/// Whether `repo` has a local branch `branch`.
fn branch_exists(repo: &Path, branch: &str, deadline: Instant) -> Result<bool> {
    let mut cmd = git_read(repo);
    cmd.args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}"));
    let done = run(cmd, None, deadline)?;
    match done.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(failure("git rev-parse", &done)),
    }
}

/// Make a worktree for a run at `path` on a new `branch` off `repo`'s HEAD, with
/// the review reports excluded, and say what it starts from. `repo` needs at least
/// one commit, and neither `path` nor `branch` may exist yet: a failure removes
/// the worktree and the branch again (best effort, even after a timeout), and
/// that must never touch something that was there before. The original error is
/// returned.
pub(crate) fn create_run_worktree(
    repo: &Path,
    path: &Path,
    branch: &str,
    deadline: Instant,
) -> Result<RunBase> {
    check_arg("branch", branch)?;
    check_arg("path", &path.to_string_lossy())?;
    head_sha(repo, deadline).map_err(|e| {
        anyhow!(
            "{} needs a git repository with at least one commit: {e:#}",
            repo.display()
        )
    })?;
    // Read before the worktree exists.
    let checked_out = checked_out_branch(repo, deadline)?;
    if path
        .try_exists()
        .with_context(|| format!("checking {}", path.display()))?
    {
        bail!("{} already exists", path.display());
    }
    if branch_exists(repo, branch, deadline)? {
        bail!("branch {branch:?} already exists");
    }

    let made = (|| {
        let mut add = git(repo);
        add.args(["worktree", "add", "-b"]).arg(branch).arg(path);
        run_checked(add, None, deadline)?;
        exclude_reports(path, deadline)?;
        head_sha(path, deadline)
    })();
    match made {
        Ok(sha) => Ok(RunBase {
            made_from: checked_out.unwrap_or_else(|| sha.clone()),
            sha,
        }),
        Err(e) => {
            let deadline = Instant::now() + CLEANUP;
            // Git locks a worktree while it makes it. Killed then, as during a
            // checkout that takes too long, it leaves that lock, and with it
            // neither the worktree nor the branch it's on would go.
            let mut unlock = git(repo);
            unlock.args(["worktree", "unlock"]).arg(path);
            let _ = run(unlock, None, deadline);
            let remove = || {
                let mut remove = git(repo);
                remove.args(["worktree", "remove", "--force"]).arg(path);
                let _ = run(remove, None, deadline);
            };
            remove();
            // A checkout killed part-way can leave a folder git no longer
            // counts as a worktree. The folder did not exist before this call
            // (checked above), so what is there is ours to remove. Git then drops
            // its entry. A `git worktree prune` would take those of all worktrees
            // whose drive is away.
            if path.exists() {
                let _ = std::fs::remove_dir_all(path);
                remove();
            }
            remove_branch_lock(repo, branch, deadline);
            let mut delete = git(repo);
            delete.args(["branch", "-D"]).arg(branch);
            let _ = run(delete, None, deadline);
            Err(e)
        }
    }
}

/// Remove the lock file of a `branch` whose making was killed part-way. Git would
/// refuse to delete the branch, or ever to make one of that name.
fn remove_branch_lock(repo: &Path, branch: &str, deadline: Instant) {
    // Git allows no such name, and the path must stay among the branches.
    if branch.contains("..") {
        return;
    }
    let mut find = git_read(repo);
    find.args(["rev-parse", "--git-path"])
        .arg(format!("refs/heads/{branch}.lock"));
    if let Ok(found) = run_checked(find, None, deadline) {
        // Relative to `repo`, unless it's absolute.
        let lock = repo.join(found.stdout.trim_end_matches(['\r', '\n']));
        let _ = std::fs::remove_file(lock);
    }
}

/// Commit everything in `dir`'s work tree except the review reports, wherever in
/// the work tree they are. `Ok(false)` when there was nothing to commit. Hooks and
/// signing stay on, so a failing hook is an error carrying its output. So is a file that
/// still has git's conflict markers in it.
pub(crate) fn commit_all(dir: &Path, message: &str, deadline: Instant) -> Result<bool> {
    let list = ["ls-files", "-u", "-z", "--full-name", ":/"];
    let unmerged = git_read_checked(dir, &list, deadline)?.stdout;
    if !unmerged.is_empty() {
        let mut cmd = git_read(dir);
        cmd.args(["-c", "diff.relative=false", "diff", "--check"]);
        let check = run(cmd, None, deadline)?;
        // It exits with 2 for a marker, and for spaces at the end of a line.
        if !matches!(check.status.code(), Some(0 | 2)) {
            return Err(failure("git diff --check", &check));
        }
        let mut files = integrations::files_with_markers(&unmerged, &check.stdout);
        files.retain(|file| !is_report(file));
        if !files.is_empty() {
            let files = files.join(", ");
            bail!("The run committed nothing, since there are still conflict markers in: {files}");
        }
    }

    let pathspec = report_pathspec();
    git_checked(dir, &["add", "-A", "--", ":/", &pathspec], deadline)?;
    // Something may have staged a report before; unstage it. The file stays where
    // it is.
    let reports = only_reports_pathspec();
    git_checked(dir, &["reset", "-q", "--", &reports], deadline)?;

    let mut cmd = git_read(dir);
    cmd.args(["diff", "--cached", "--quiet"]);
    let staged = run(cmd, None, deadline)?;
    match staged.status.code() {
        Some(0) => return Ok(false),
        Some(1) => {}
        _ => return Err(failure("git diff --cached --quiet", &staged)),
    }

    let mut cmd = git(dir);
    cmd.args(["commit", "-m"]).arg(message);
    run_checked(cmd, None, deadline)?;
    Ok(true)
}

/// Push `branch` to `origin` and set it as the upstream. Never asks for a
/// credential: ssh runs in batch mode unless the user has configured how git
/// starts ssh.
pub(crate) fn push_branch(dir: &Path, branch: &str, deadline: Instant) -> Result<()> {
    check_arg("branch", branch)?;
    let mut cmd = git_read(dir);
    cmd.args(["remote", "get-url", "origin"]);
    if !run(cmd, None, deadline)?.status.success() {
        bail!("no \"origin\" remote");
    }

    let mut push = git(dir);
    push.args(["push", "-u", "origin"]).arg(branch);
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
        let mut cmd = git_read(dir);
        cmd.args(["config", "--get", "core.sshCommand"]);
        let configured = run(cmd, None, deadline)?;
        // An unset key is exit status 1.
        if configured.status.code() != Some(1) && !configured.status.success() {
            return Err(failure("git config", &configured));
        }
        if configured.stdout.trim().is_empty() {
            push.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
    }
    run_checked(push, None, deadline)?;
    Ok(())
}

/// Whether `gh` is signed in, so that a later `gh pr create` will not stop to ask.
pub(crate) fn gh_ready(dir: &Path, deadline: Instant) -> Result<()> {
    gh_ready_with(OsStr::new("gh"), dir, deadline)
}

fn gh_ready_with(gh: &OsStr, dir: &Path, deadline: Instant) -> Result<()> {
    let mut cmd = integrations::command(gh);
    cmd.current_dir(dir).args(["auth", "status"]);
    run_checked(cmd, None, deadline)?;
    Ok(())
}

/// Open a draft pull request for `branch` with `gh`, giving it `body` through
/// stdin, and return its URL.
pub(crate) fn create_draft_pr(
    dir: &Path,
    branch: &str,
    title: &str,
    body: &str,
    deadline: Instant,
) -> Result<String> {
    create_draft_pr_with(OsStr::new("gh"), dir, branch, title, body, deadline)
}

fn create_draft_pr_with(
    gh: &OsStr,
    dir: &Path,
    branch: &str,
    title: &str,
    body: &str,
    deadline: Instant,
) -> Result<String> {
    check_arg("branch", branch)?;
    let mut cmd = integrations::command(gh);
    cmd.current_dir(dir)
        .args(["pr", "create", "--draft", "--head"])
        .arg(branch)
        .arg("--title")
        .arg(title)
        .args(["--body-file", "-"]);
    let done = run_checked(cmd, Some(body.as_bytes()), deadline)?;
    done.stdout
        .lines()
        .map(str::trim)
        .rev()
        .find(|line| line.starts_with("http"))
        .map(str::to_string)
        .ok_or_else(|| anyhow!("gh pr create: no pull request URL in its output"))
}

#[cfg(test)]
mod tests {
    use super::{
        WorktreeDelta, changed_files, commit_all, create_run_worktree, exclude_reports, head_sha,
        push_branch, worktree_delta,
    };
    #[cfg(unix)]
    use super::{create_draft_pr_with, gh_ready_with};
    use muxel_core::workflow::prompts::REPORT_DIR;
    use std::ffi::OsStr;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant, SystemTime};

    /// A fresh folder under the temp dir, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "muxel-workflow-git-{}-{}-{tag}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    /// Run git for a test's setup and return its trimmed stdout.
    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// An empty repository, with its own identity and no signing so that the
    /// tests do not depend on the machine's git configuration.
    fn init_empty(root: &Path, name: &str) -> PathBuf {
        let repo = root.join(name);
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        // Hooks come from this repository alone, whatever the machine configures.
        #[cfg(unix)]
        git(
            &repo,
            &[
                "config",
                "core.hooksPath",
                repo.join(".git/hooks").to_str().unwrap(),
            ],
        );
        repo
    }

    /// A repository with one commit holding `a.txt` and `b.txt`.
    fn init_repo(root: &Path) -> PathBuf {
        let repo = init_empty(root, "repo");
        fs::write(repo.join("a.txt"), "one\n").unwrap();
        fs::write(repo.join("b.txt"), "two\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-m", "first"]);
        repo
    }

    fn write_report(dir: &Path) {
        let report = dir.join(REPORT_DIR).join("0123abcd");
        fs::create_dir_all(&report).unwrap();
        fs::write(report.join("review-1-1.md"), "VERDICT: PASS\n").unwrap();
    }

    /// A repository with one commit, and a tracked `sub/s.txt` in a second one.
    /// Returns the repository and the subfolder.
    fn init_repo_with_sub(root: &Path) -> (PathBuf, PathBuf) {
        let repo = init_repo(root);
        let sub = repo.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("s.txt"), "sub\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-m", "with a subfolder"]);
        (repo, sub)
    }

    /// Reports at the top of the repository, in `sub` and deeper in it.
    fn write_reports_everywhere(repo: &Path, sub: &Path) {
        write_report(repo);
        write_report(sub);
        write_report(&sub.join("deep"));
    }

    fn exclude_text(repo: &Path) -> String {
        fs::read_to_string(repo.join(".git/info/exclude")).unwrap_or_default()
    }

    fn exclude_lines(repo: &Path) -> usize {
        let line = format!("**/{REPORT_DIR}/");
        exclude_text(repo).lines().filter(|l| *l == line).count()
    }

    #[cfg(unix)]
    fn write_script(path: &Path, body: &str) {
        crate::test_support::write_program(path, &format!("#!/bin/sh\n{body}\n"));
    }

    #[cfg(unix)]
    fn install_hook(repo: &Path, name: &str, body: &str) {
        fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        write_script(&repo.join(".git/hooks").join(name), body);
    }

    /// Call `attempt` with a deadline of half a second, which is plenty when the
    /// machine is idle, and again with twice the time until a hook has run (its
    /// `ran` file exists): under load a short deadline can pass before the hook
    /// starts, and the test would prove nothing. Gives the last result and how long
    /// the call took beyond its deadline.
    #[cfg(unix)]
    fn until_the_hook_runs<T>(ran: &Path, mut attempt: impl FnMut(Instant) -> T) -> (T, Duration) {
        let mut budget = Duration::from_millis(500);
        loop {
            let started = Instant::now();
            let result = attempt(started + budget);
            let overshoot = started.elapsed().saturating_sub(budget);
            if ran.exists() || budget >= Duration::from_secs(4) {
                return (result, overshoot);
            }
            budget *= 2;
        }
    }

    /// Whether the process is gone. A killed process whose parent died too stays
    /// a zombie until init reaps it, which counts as gone.
    #[cfg(unix)]
    fn process_gone(pid: libc::pid_t) -> bool {
        fn gone_now(pid: libc::pid_t) -> bool {
            // SAFETY: signal 0 only checks that the process exists.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return true;
            }
            fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                stat.rsplit(')')
                    .next()
                    .is_some_and(|rest| rest.trim_start().starts_with('Z'))
            })
        }
        for _ in 0..100 {
            if gone_now(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn head_sha_matches_git() {
        let tmp = TempDir::new("head");
        let repo = init_repo(tmp.path());
        let sha = head_sha(&repo, deadline()).unwrap();
        assert_eq!(sha, git(&repo, &["rev-parse", "HEAD"]));
        assert_eq!(sha.len(), 40);
    }

    #[test]
    fn head_sha_errors_outside_a_repository() {
        let tmp = TempDir::new("head-none");
        assert!(head_sha(tmp.path(), deadline()).is_err());
    }

    #[test]
    fn head_sha_errors_before_the_first_commit() {
        let tmp = TempDir::new("head-unborn");
        let repo = init_empty(tmp.path(), "repo");
        assert!(head_sha(&repo, deadline()).is_err());
    }

    #[test]
    fn a_missing_program_is_named() {
        let tmp = TempDir::new("no-program");
        let mut cmd = std::process::Command::new("muxel-no-such-program-xyz");
        cmd.current_dir(tmp.path());
        let err = super::run(cmd, None, deadline()).err().expect("not found");
        assert!(
            err.to_string().contains("muxel-no-such-program-xyz"),
            "{err:#}"
        );
    }

    #[test]
    fn a_missing_folder_is_not_blamed_on_the_program() {
        let tmp = TempDir::new("no-folder");
        let err = head_sha(&tmp.path().join("missing"), deadline()).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("does not exist"), "{text}");
        assert!(!text.contains("not found"), "{text}");
    }

    #[test]
    fn delta_is_empty_when_nothing_changed() {
        let tmp = TempDir::new("delta-clean");
        let repo = init_repo(tmp.path());
        let base = head_sha(&repo, deadline()).unwrap();
        let delta = worktree_delta(&repo, &base, deadline()).unwrap();
        assert_eq!(
            delta,
            WorktreeDelta {
                commits: 0,
                dirty: 0
            }
        );
        assert!(delta.is_empty());
    }

    #[test]
    fn delta_counts_an_edit_to_a_tracked_file() {
        let tmp = TempDir::new("delta-edit");
        let repo = init_repo(tmp.path());
        let base = head_sha(&repo, deadline()).unwrap();
        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        let delta = worktree_delta(&repo, &base, deadline()).unwrap();
        assert_eq!(
            delta,
            WorktreeDelta {
                commits: 0,
                dirty: 1
            }
        );
        assert!(!delta.is_empty());
    }

    #[test]
    fn delta_counts_every_untracked_file() {
        let tmp = TempDir::new("delta-untracked");
        let repo = init_repo(tmp.path());
        let base = head_sha(&repo, deadline()).unwrap();
        fs::write(repo.join("new.txt"), "x\n").unwrap();
        fs::create_dir_all(repo.join("dir")).unwrap();
        fs::write(repo.join("dir/one.txt"), "x\n").unwrap();
        fs::write(repo.join("dir/two.txt"), "x\n").unwrap();
        let delta = worktree_delta(&repo, &base, deadline()).unwrap();
        assert_eq!(delta.dirty, 3);
        assert_eq!(delta.commits, 0);
    }

    #[test]
    fn delta_counts_a_commit_and_then_no_dirt() {
        let tmp = TempDir::new("delta-commit");
        let repo = init_repo(tmp.path());
        let base = head_sha(&repo, deadline()).unwrap();
        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        git(&repo, &["commit", "-a", "-m", "second"]);
        let delta = worktree_delta(&repo, &base, deadline()).unwrap();
        assert_eq!(
            delta,
            WorktreeDelta {
                commits: 1,
                dirty: 0
            }
        );
    }

    #[test]
    fn delta_is_an_error_for_an_unknown_base() {
        let tmp = TempDir::new("delta-base");
        let repo = init_repo(tmp.path());
        let unknown = "1234567890123456789012345678901234567890";
        assert!(worktree_delta(&repo, unknown, deadline()).is_err());
        assert!(worktree_delta(&repo, "", deadline()).is_err());
        assert!(worktree_delta(&repo, "--output=x", deadline()).is_err());
    }

    #[test]
    fn delta_is_an_error_for_a_missing_folder() {
        let tmp = TempDir::new("delta-missing");
        let repo = init_repo(tmp.path());
        let base = head_sha(&repo, deadline()).unwrap();
        let missing = tmp.path().join("missing");
        assert!(worktree_delta(&missing, &base, deadline()).is_err());
    }

    #[test]
    fn delta_never_counts_reports() {
        let tmp = TempDir::new("delta-reports");
        let repo = init_repo(tmp.path());
        let base = head_sha(&repo, deadline()).unwrap();
        write_report(&repo);
        // Git itself sees the report; the delta must not.
        assert!(git(&repo, &["status", "--porcelain"]).contains(".muxel"));
        assert!(worktree_delta(&repo, &base, deadline()).unwrap().is_empty());

        exclude_reports(&repo, deadline()).unwrap();
        assert!(worktree_delta(&repo, &base, deadline()).unwrap().is_empty());

        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        assert_eq!(worktree_delta(&repo, &base, deadline()).unwrap().dirty, 1);
    }

    #[test]
    fn changed_files_counts_distinct_paths() {
        let tmp = TempDir::new("changed");
        let repo = init_repo(tmp.path());
        let base = head_sha(&repo, deadline()).unwrap();
        assert_eq!(changed_files(&repo, &base, deadline()).unwrap(), 0);

        // A committed change.
        fs::write(repo.join("a.txt"), "committed\n").unwrap();
        git(&repo, &["commit", "-a", "-m", "second"]);
        assert_eq!(changed_files(&repo, &base, deadline()).unwrap(), 1);

        // An uncommitted change to another tracked file.
        fs::write(repo.join("b.txt"), "edited\n").unwrap();
        assert_eq!(changed_files(&repo, &base, deadline()).unwrap(), 2);

        // An untracked file.
        fs::write(repo.join("c.txt"), "new\n").unwrap();
        assert_eq!(changed_files(&repo, &base, deadline()).unwrap(), 3);

        // The committed file changed again, uncommitted: still one path.
        fs::write(repo.join("a.txt"), "again\n").unwrap();
        assert_eq!(changed_files(&repo, &base, deadline()).unwrap(), 3);

        // Reports do not count, excluded or not.
        write_report(&repo);
        assert_eq!(changed_files(&repo, &base, deadline()).unwrap(), 3);
        exclude_reports(&repo, deadline()).unwrap();
        assert_eq!(changed_files(&repo, &base, deadline()).unwrap(), 3);
    }

    #[test]
    fn changed_files_is_an_error_when_git_fails() {
        let tmp = TempDir::new("changed-err");
        let repo = init_repo(tmp.path());
        let unknown = "1234567890123456789012345678901234567890";
        assert!(changed_files(&repo, unknown, deadline()).is_err());
        assert!(changed_files(&repo, "--output=x", deadline()).is_err());
        assert!(changed_files(tmp.path(), "HEAD", deadline()).is_err());
    }

    #[test]
    fn delta_in_a_subfolder_covers_the_repository_but_not_reports() {
        let tmp = TempDir::new("delta-sub");
        let (repo, sub) = init_repo_with_sub(tmp.path());
        let base = head_sha(&sub, deadline()).unwrap();
        write_reports_everywhere(&repo, &sub);
        assert!(worktree_delta(&sub, &base, deadline()).unwrap().is_empty());
        exclude_reports(&sub, deadline()).unwrap();
        assert!(worktree_delta(&sub, &base, deadline()).unwrap().is_empty());

        // Changes outside the subfolder count, and so do those inside it.
        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        assert_eq!(worktree_delta(&sub, &base, deadline()).unwrap().dirty, 1);
        fs::write(repo.join("top.txt"), "new\n").unwrap();
        assert_eq!(worktree_delta(&sub, &base, deadline()).unwrap().dirty, 2);
        fs::write(sub.join("s.txt"), "changed\n").unwrap();
        assert_eq!(worktree_delta(&sub, &base, deadline()).unwrap().dirty, 3);
    }

    #[test]
    fn changed_files_in_a_subfolder_covers_the_repository_but_not_reports() {
        let tmp = TempDir::new("changed-sub");
        let (repo, sub) = init_repo_with_sub(tmp.path());
        let base = head_sha(&sub, deadline()).unwrap();
        write_reports_everywhere(&repo, &sub);
        assert_eq!(changed_files(&sub, &base, deadline()).unwrap(), 0);

        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        assert_eq!(changed_files(&sub, &base, deadline()).unwrap(), 1);
        fs::write(repo.join("top.txt"), "new\n").unwrap();
        assert_eq!(changed_files(&sub, &base, deadline()).unwrap(), 2);
        fs::write(sub.join("s.txt"), "changed\n").unwrap();
        assert_eq!(changed_files(&sub, &base, deadline()).unwrap(), 3);

        exclude_reports(&sub, deadline()).unwrap();
        assert_eq!(changed_files(&sub, &base, deadline()).unwrap(), 3);
    }

    #[test]
    fn commit_all_in_a_subfolder_commits_the_repository_but_not_reports() {
        let tmp = TempDir::new("commit-sub");
        let (repo, sub) = init_repo_with_sub(tmp.path());
        // The exclusion file was not set up, and one report was staged by hand.
        write_reports_everywhere(&repo, &sub);
        git(&repo, &["add", "sub/.muxel"]);
        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        fs::write(repo.join("top.txt"), "new\n").unwrap();
        fs::write(sub.join("s.txt"), "changed\n").unwrap();
        assert!(commit_all(&sub, "everything", deadline()).unwrap());

        let files = git(&repo, &["show", "--name-only", "--format=", "HEAD"]);
        assert_eq!(
            files.lines().collect::<Vec<_>>(),
            ["a.txt", "sub/s.txt", "top.txt"]
        );
        assert!(!git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]).contains(".muxel"));
        for dir in [repo.clone(), sub.clone(), sub.join("deep")] {
            assert!(dir.join(REPORT_DIR).join("0123abcd/review-1-1.md").exists());
        }
        let status = git(&repo, &["status", "--porcelain", "--untracked-files=all"]);
        assert_eq!(status.lines().count(), 3, "{status}");
        assert!(
            status
                .lines()
                .all(|l| l.starts_with("?? ") && l.contains(".muxel"))
        );
    }

    #[test]
    fn exclude_reports_from_a_subfolder_hides_reports_at_every_depth() {
        let tmp = TempDir::new("exclude-sub");
        let (repo, sub) = init_repo_with_sub(tmp.path());
        exclude_reports(&sub, deadline()).unwrap();
        assert_eq!(exclude_lines(&repo), 1);
        write_reports_everywhere(&repo, &sub);
        assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    }

    #[test]
    fn exclude_reports_leaves_an_older_line_alone() {
        let tmp = TempDir::new("exclude-old");
        let repo = init_repo(tmp.path());
        let file = repo.join(".git/info/exclude");
        let both = format!("{REPORT_DIR}/\n**/{REPORT_DIR}/\n");

        fs::write(&file, format!("{REPORT_DIR}/\n")).unwrap();
        exclude_reports(&repo, deadline()).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), both);
        exclude_reports(&repo, deadline()).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), both);
    }

    /// The index file as it is on disk.
    fn index_bytes(repo: &Path) -> Vec<u8> {
        fs::read(repo.join(".git/index")).unwrap()
    }

    /// Move a file's modification time without changing it, which makes git's
    /// record of the file stale and gives a refresh something to write.
    fn make_index_stale(file: &Path, seconds: u64) {
        fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000 + seconds))
            .unwrap();
    }

    #[test]
    fn read_only_commands_do_not_take_optional_locks() {
        let dir = Path::new(".");
        let locks = |cmd: &std::process::Command| {
            cmd.get_envs()
                .find(|(key, _)| *key == OsStr::new("GIT_OPTIONAL_LOCKS"))
                .map(|(_, value)| value.map(OsStr::to_os_string))
        };
        assert_eq!(locks(&super::git_read(dir)), Some(Some("0".into())));
        assert_eq!(locks(&super::git(dir)), None);
    }

    #[test]
    fn reading_does_not_rewrite_the_index() {
        let tmp = TempDir::new("read-only");
        let repo = init_repo(tmp.path());
        let base = head_sha(&repo, deadline()).unwrap();
        let a = repo.join("a.txt");
        let before = index_bytes(&repo);

        make_index_stale(&a, 1);
        worktree_delta(&repo, &base, deadline()).unwrap();
        assert_eq!(index_bytes(&repo), before, "worktree_delta");

        make_index_stale(&a, 2);
        changed_files(&repo, &base, deadline()).unwrap();
        assert_eq!(index_bytes(&repo), before, "changed_files");

        make_index_stale(&a, 3);
        head_sha(&repo, deadline()).unwrap();
        exclude_reports(&repo, deadline()).unwrap();
        assert_eq!(index_bytes(&repo), before, "head_sha and exclude_reports");

        // Control: a plain status does rewrite it.
        make_index_stale(&a, 4);
        git(&repo, &["status", "--porcelain"]);
        assert_ne!(index_bytes(&repo), before, "control: plain status");
    }

    #[test]
    fn commit_all_unstages_a_report_staged_earlier() {
        let tmp = TempDir::new("commit-staged-report");
        let repo = init_repo(tmp.path());
        write_report(&repo);
        git(&repo, &["add", REPORT_DIR]);
        assert!(git(&repo, &["status", "--porcelain"]).contains("A  .muxel"));
        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        assert!(commit_all(&repo, "an edit", deadline()).unwrap());

        let files = git(&repo, &["show", "--name-only", "--format=", "HEAD"]);
        assert_eq!(files.lines().collect::<Vec<_>>(), ["a.txt"]);
        assert!(
            repo.join(REPORT_DIR)
                .join("0123abcd/review-1-1.md")
                .exists()
        );
        assert_eq!(git(&repo, &["status", "--porcelain"]), "?? .muxel/");
    }

    #[test]
    fn commit_all_with_only_a_staged_report_makes_no_commit() {
        let tmp = TempDir::new("commit-only-staged-report");
        let repo = init_repo(tmp.path());
        exclude_reports(&repo, deadline()).unwrap();
        write_report(&repo);
        // The exclusion would refuse a plain `git add`.
        git(&repo, &["add", "-f", REPORT_DIR]);
        assert!(git(&repo, &["status", "--porcelain"]).contains("A  .muxel"));

        assert!(!commit_all(&repo, "nothing but a report", deadline()).unwrap());
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]), "1");
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");
        assert!(
            repo.join(REPORT_DIR)
                .join("0123abcd/review-1-1.md")
                .exists()
        );
    }

    #[test]
    fn exclude_reports_adds_the_line_once() {
        let tmp = TempDir::new("exclude-once");
        let repo = init_repo(tmp.path());
        for _ in 0..3 {
            exclude_reports(&repo, deadline()).unwrap();
        }
        assert_eq!(exclude_lines(&repo), 1);
    }

    #[test]
    fn exclude_reports_keeps_what_is_there() {
        let tmp = TempDir::new("exclude-keep");
        let repo = init_repo(tmp.path());
        let file = repo.join(".git/info/exclude");

        fs::write(&file, "keep-me\n").unwrap();
        exclude_reports(&repo, deadline()).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!("keep-me\n**/{REPORT_DIR}/\n")
        );

        // No newline at the end of the file.
        fs::write(&file, "keep-me").unwrap();
        exclude_reports(&repo, deadline()).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!("keep-me\n**/{REPORT_DIR}/\n")
        );
        exclude_reports(&repo, deadline()).unwrap();
        assert_eq!(exclude_lines(&repo), 1);
    }

    #[test]
    fn exclude_reports_creates_the_file_and_its_folder() {
        let tmp = TempDir::new("exclude-create");
        let repo = init_repo(tmp.path());
        fs::remove_dir_all(repo.join(".git/info")).unwrap();
        exclude_reports(&repo, deadline()).unwrap();
        assert_eq!(exclude_text(&repo), format!("**/{REPORT_DIR}/\n"));
    }

    #[test]
    fn exclude_reports_from_a_linked_worktree_writes_the_main_repository() {
        let tmp = TempDir::new("exclude-linked");
        let repo = init_repo(tmp.path());
        let linked = tmp.path().join("linked");
        git(
            &repo,
            &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
        );
        exclude_reports(&linked, deadline()).unwrap();
        assert_eq!(exclude_lines(&repo), 1);

        write_report(&linked);
        assert_eq!(git(&linked, &["status", "--porcelain"]), "");
    }

    #[test]
    fn create_run_worktree_makes_the_worktree_on_the_branch() {
        let tmp = TempDir::new("run-worktree");
        let repo = init_repo(tmp.path());
        let path = tmp.path().join("run");
        let base = create_run_worktree(&repo, &path, "workflow/run-1", deadline()).unwrap();

        assert_eq!(base.sha, git(&repo, &["rev-parse", "HEAD"]));
        assert_eq!(
            git(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "workflow/run-1"
        );
        assert_eq!(head_sha(&path, deadline()).unwrap(), base.sha);
        assert_eq!(exclude_lines(&repo), 1);
        write_report(&path);
        assert_eq!(git(&path, &["status", "--porcelain"]), "");
    }

    #[test]
    fn create_run_worktree_needs_a_repository_with_a_commit() {
        let tmp = TempDir::new("run-worktree-err");
        let path = tmp.path().join("run");

        let plain = tmp.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(create_run_worktree(&plain, &path, "wf", deadline()).is_err());
        assert!(!path.exists());

        let unborn = init_empty(tmp.path(), "unborn");
        assert!(create_run_worktree(&unborn, &path, "wf", deadline()).is_err());
        assert!(!path.exists());
        assert_eq!(git(&unborn, &["branch", "--list", "wf"]), "");
        assert_eq!(git(&unborn, &["worktree", "list"]).lines().count(), 1);
    }

    #[test]
    fn create_run_worktree_refuses_a_branch_that_looks_like_an_option() {
        let tmp = TempDir::new("run-worktree-dash");
        let repo = init_repo(tmp.path());
        let path = tmp.path().join("run");
        assert!(create_run_worktree(&repo, &path, "-b", deadline()).is_err());
        assert!(create_run_worktree(&repo, &path, "", deadline()).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn create_run_worktree_removes_what_it_made_when_a_later_step_fails() {
        let tmp = TempDir::new("run-worktree-cleanup");
        let repo = init_repo(tmp.path());
        // With a file where `info/` belongs, excluding the reports fails after
        // the worktree exists.
        fs::remove_dir_all(repo.join(".git/info")).unwrap();
        fs::write(repo.join(".git/info"), "not a folder").unwrap();
        let path = tmp.path().join("run");
        let err = create_run_worktree(&repo, &path, "wf", deadline()).unwrap_err();
        assert!(err.to_string().starts_with("creating"), "{err:#}");
        assert!(!path.exists());
        assert_eq!(git(&repo, &["branch", "--list", "wf"]), "");
        assert_eq!(git(&repo, &["worktree", "list"]).lines().count(), 1);
    }

    #[test]
    fn create_run_worktree_says_what_it_was_made_from() {
        let tmp = TempDir::new("run-worktree-from");
        let repo = init_repo(tmp.path());
        git(&repo, &["switch", "-c", "feature/x"]);
        let on_branch =
            create_run_worktree(&repo, &tmp.path().join("one"), "wf-1", deadline()).unwrap();
        assert_eq!(on_branch.made_from, "feature/x");
        assert_eq!(on_branch.sha, git(&repo, &["rev-parse", "HEAD"]));

        git(&repo, &["switch", "--detach"]);
        let detached =
            create_run_worktree(&repo, &tmp.path().join("two"), "wf-2", deadline()).unwrap();
        assert_eq!(detached.sha, git(&repo, &["rev-parse", "HEAD"]));
        assert_eq!(detached.made_from, detached.sha);
    }

    #[test]
    fn create_run_worktree_leaves_what_was_already_there_alone() {
        let tmp = TempDir::new("run-worktree-taken");
        let repo = init_repo(tmp.path());

        let taken = tmp.path().join("taken");
        fs::create_dir_all(&taken).unwrap();
        fs::write(taken.join("keep.txt"), "mine\n").unwrap();
        assert!(create_run_worktree(&repo, &taken, "wf", deadline()).is_err());
        assert!(taken.join("keep.txt").exists());
        assert_eq!(git(&repo, &["branch", "--list", "wf"]), "");

        git(&repo, &["branch", "taken"]);
        let path = tmp.path().join("run");
        assert!(create_run_worktree(&repo, &path, "taken", deadline()).is_err());
        assert!(!path.exists());
        assert!(git(&repo, &["branch", "--list", "taken"]).contains("taken"));
    }

    /// Away as on a drive that isn't connected, or as one made in WSL is for git on
    /// Windows.
    #[test]
    fn a_run_that_fails_leaves_a_worktree_whose_folder_is_away_listed() {
        let tmp = TempDir::new("run-worktree-away");
        let repo = init_repo(tmp.path());
        let other = tmp.path().join("other");
        let shown = other.to_str().unwrap();
        git(&repo, &["worktree", "add", "-b", "other", shown]);
        fs::rename(&other, tmp.path().join("away")).unwrap();
        // Without its `.git`, the run's folder is no worktree to git.
        fs::write(repo.join(".gitattributes"), "half.txt filter=half\n").unwrap();
        fs::write(repo.join("half.txt"), "x\n").unwrap();
        assert!(commit_all(&repo, "a file", deadline()).unwrap());
        git(&repo, &["config", "filter.half.smudge", "rm .git; cat"]);

        let path = tmp.path().join("run");
        assert!(create_run_worktree(&repo, &path, "wf", deadline()).is_err());
        assert!(!path.exists());
        assert_eq!(git(&repo, &["branch", "--list", "wf"]), "");
        let left = git(&repo, &["worktree", "list"]);
        assert!(left.contains("[other]"), "{left}");
        assert_eq!(left.lines().count(), 2, "{left}");
    }

    #[test]
    fn create_run_worktree_refuses_a_path_that_looks_like_an_option() {
        let tmp = TempDir::new("run-worktree-dash-path");
        let repo = init_repo(tmp.path());
        let err = create_run_worktree(&repo, Path::new("-run"), "wf", deadline()).unwrap_err();
        assert!(err.to_string().contains("starts with"), "{err:#}");
        assert_eq!(git(&repo, &["branch", "--list", "wf"]), "");
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_checkout_hook_times_out_and_leaves_nothing_behind() {
        let tmp = TempDir::new("run-worktree-timeout");
        let repo = init_repo(tmp.path());
        let ran = tmp.path().join("hook.ran");
        install_hook(
            &repo,
            "post-checkout",
            &format!("touch '{}'\nsleep 30", ran.display()),
        );
        let path = tmp.path().join("run");

        let (result, overshoot) = until_the_hook_runs(&ran, |deadline| {
            create_run_worktree(&repo, &path, "wf", deadline)
        });
        let err = result.unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err:#}");
        assert!(overshoot < Duration::from_secs(4), "{overshoot:?}");

        assert!(ran.exists(), "the deadline passed before the hook ran");
        assert!(!path.exists());
        assert_eq!(git(&repo, &["worktree", "list"]).lines().count(), 1);
        assert_eq!(git(&repo, &["branch", "--list", "wf"]), "");
    }

    /// As a large Git LFS download is: git still holds its lock on the worktree.
    #[cfg(unix)]
    #[test]
    fn a_checkout_that_takes_too_long_leaves_nothing_behind() {
        let tmp = TempDir::new("run-worktree-slow-checkout");
        let repo = init_repo(tmp.path());
        fs::write(repo.join(".gitattributes"), "*.bin filter=slow\n").unwrap();
        fs::write(repo.join("large.bin"), "x\n").unwrap();
        assert!(commit_all(&repo, "a large file", deadline()).unwrap());
        let ran = tmp.path().join("filter.ran");
        let smudge = format!("touch '{}'; sleep 30", ran.display());
        git(&repo, &["config", "filter.slow.smudge", &smudge]);
        assert_timing_out_leaves_nothing(&tmp, &repo, &ran);
    }

    #[cfg(unix)]
    #[test]
    fn a_branch_that_was_only_half_made_leaves_nothing_behind() {
        let tmp = TempDir::new("run-worktree-half-made");
        let repo = init_repo(tmp.path());
        let ran = tmp.path().join("hook.ran");
        // Once: removing the branch runs it again.
        let hook = format!(
            "[ -e '{0}' ] && exit 0\ntouch '{0}'\nsleep 30",
            ran.display()
        );
        install_hook(&repo, "reference-transaction", &hook);
        assert_timing_out_leaves_nothing(&tmp, &repo, &ran);
        // The name can be used again.
        create_run_worktree(&repo, &tmp.path().join("run"), "workflow/1", deadline()).unwrap();
    }

    /// Making a worktree in `repo` hangs once `ran` exists.
    #[cfg(unix)]
    fn assert_timing_out_leaves_nothing(tmp: &TempDir, repo: &Path, ran: &Path) {
        let path = tmp.path().join("run");
        let (result, _) = until_the_hook_runs(ran, |deadline| {
            create_run_worktree(repo, &path, "workflow/1", deadline)
        });
        let err = result.unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err:#}");
        assert!(ran.exists(), "the deadline passed too soon to tell");
        assert!(!path.exists());
        assert_eq!(git(repo, &["worktree", "list"]).lines().count(), 1);
        assert_eq!(git(repo, &["branch", "--list", "workflow/*"]), "");
        assert!(!repo.join(".git/refs/heads/workflow/1.lock").exists());
    }

    #[test]
    fn commit_all_commits_edits_and_new_files_together() {
        let tmp = TempDir::new("commit");
        let repo = init_repo(tmp.path());
        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        fs::write(repo.join("new.txt"), "new\n").unwrap();
        assert!(commit_all(&repo, "both", deadline()).unwrap());

        assert_eq!(git(&repo, &["status", "--porcelain"]), "");
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]), "2");
        let files = git(&repo, &["show", "--name-only", "--format=", "HEAD"]);
        assert_eq!(files.lines().collect::<Vec<_>>(), ["a.txt", "new.txt"]);
    }

    #[test]
    fn commit_all_never_commits_reports() {
        let tmp = TempDir::new("commit-reports");
        let repo = init_repo(tmp.path());
        // The exclusion file was not set up.
        write_report(&repo);
        assert!(!commit_all(&repo, "only a report", deadline()).unwrap());

        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        assert!(commit_all(&repo, "an edit", deadline()).unwrap());
        assert!(!git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]).contains(".muxel"));
        assert_eq!(git(&repo, &["status", "--porcelain"]), "?? .muxel/");
    }

    /// Until a file is staged, git counts it as in conflict, also once it's resolved.
    #[test]
    fn commit_all_leaves_conflict_markers_alone() {
        let tmp = TempDir::new("commit-markers");
        let repo = init_repo(tmp.path());
        let report = format!("{REPORT_DIR}/review.md");
        fs::create_dir_all(repo.join(REPORT_DIR)).unwrap();
        let write = |text: &str| {
            fs::write(repo.join("a.txt"), text).unwrap();
            fs::write(repo.join(&report), text).unwrap();
        };
        let commit = |text: &str| {
            write(text);
            git(&repo, &["add", "-A"]);
            git(&repo, &["commit", "-m", text]);
        };
        commit("both had this\n");
        git(&repo, &["switch", "-c", "other"]);
        commit("theirs\n");
        git(&repo, &["switch", "-"]);
        commit("ours\n");
        let ours = git(&repo, &["rev-parse", "HEAD"]);
        // Exits 1 on the conflict, which `git` would panic on.
        let merge = std::process::Command::new("git")
            .current_dir(&repo)
            .args(["merge", "other"])
            .output();
        assert_eq!(merge.unwrap().status.code(), Some(1));
        let conflict = git(&repo, &["status", "--porcelain"]);
        assert_eq!(conflict, format!("UU {report}\nUU a.txt"));

        // A report is never committed, so its markers don't count.
        let err = commit_all(&repo, "a run", deadline()).unwrap_err();
        assert!(err.to_string().ends_with("in: a.txt"), "{err:#}");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), ours);
        assert_eq!(git(&repo, &["status", "--porcelain"]), conflict);

        // The spaces are something else that git complains of where it looks for markers.
        fs::write(repo.join("a.txt"), "resolved  \n").unwrap();
        assert!(commit_all(&repo, "a run", deadline()).unwrap());
        assert_eq!(git(&repo, &["show", "HEAD:a.txt"]), "resolved");
        assert_eq!(git(&repo, &["show", &format!("HEAD:{report}")]), "ours");
    }

    #[test]
    fn commit_all_with_nothing_to_commit_makes_no_commit() {
        let tmp = TempDir::new("commit-nothing");
        let repo = init_repo(tmp.path());
        assert!(!commit_all(&repo, "nothing", deadline()).unwrap());
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]), "1");
    }

    #[test]
    fn commit_all_takes_a_message_that_starts_with_a_dash() {
        let tmp = TempDir::new("commit-dash");
        let repo = init_repo(tmp.path());
        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        assert!(commit_all(&repo, "--amend all of it", deadline()).unwrap());
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%s"]),
            "--amend all of it"
        );
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]), "2");
    }

    #[test]
    fn commit_all_is_an_error_outside_a_repository() {
        let tmp = TempDir::new("commit-none");
        fs::write(tmp.path().join("a.txt"), "x\n").unwrap();
        assert!(commit_all(tmp.path(), "msg", deadline()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_hook_is_an_error_with_its_output() {
        let tmp = TempDir::new("commit-hook");
        let repo = init_repo(tmp.path());
        install_hook(&repo, "pre-commit", "echo 'hook says no'\nexit 1");
        fs::write(repo.join("a.txt"), "changed\n").unwrap();
        let err = commit_all(&repo, "msg", deadline()).unwrap_err();
        assert!(err.to_string().contains("hook says no"), "{err:#}");
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]), "1");
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_hook_is_killed_with_its_children() {
        let tmp = TempDir::new("commit-timeout");
        let repo = init_repo(tmp.path());
        let hook_pid = tmp.path().join("hook.pid");
        let sleeper_pid = tmp.path().join("sleeper.pid");
        install_hook(
            &repo,
            "pre-commit",
            &format!(
                "echo $$ > '{}'\nsleep 30 &\necho $! > '{}'\nwait",
                hook_pid.display(),
                sleeper_pid.display()
            ),
        );
        fs::write(repo.join("a.txt"), "changed\n").unwrap();

        let (result, overshoot) = until_the_hook_runs(&sleeper_pid, |deadline| {
            // An attempt that ran out of time before the hook can leave git's lock.
            let _ = fs::remove_file(repo.join(".git/index.lock"));
            commit_all(&repo, "msg", deadline)
        });
        let err = result.unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err:#}");
        assert!(overshoot < Duration::from_secs(4), "{overshoot:?}");

        for file in [hook_pid, sleeper_pid] {
            let text = fs::read_to_string(&file)
                .unwrap_or_else(|e| panic!("the hook never ran ({}): {e}", file.display()));
            let pid: libc::pid_t = text.trim().parse().unwrap();
            assert!(process_gone(pid), "process {pid} survived the timeout");
        }
    }

    /// A repository on branch `topic` whose `origin` is an empty bare repository.
    fn repo_with_origin(root: &Path) -> (PathBuf, PathBuf) {
        let repo = init_repo(root);
        let origin = root.join("origin.git");
        fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "--bare"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["switch", "-c", "topic"]);
        (repo, origin)
    }

    #[test]
    fn push_branch_reaches_origin() {
        let tmp = TempDir::new("push");
        let (repo, origin) = repo_with_origin(tmp.path());
        push_branch(&repo, "topic", deadline()).unwrap();
        assert_eq!(
            git(&origin, &["rev-parse", "topic"]),
            git(&repo, &["rev-parse", "HEAD"])
        );
        assert_eq!(
            git(&repo, &["rev-parse", "--abbrev-ref", "topic@{upstream}"]),
            "origin/topic"
        );
    }

    #[test]
    fn push_branch_needs_an_origin() {
        let tmp = TempDir::new("push-none");
        let repo = init_repo(tmp.path());
        let err = push_branch(&repo, "topic", deadline()).unwrap_err();
        assert!(err.to_string().contains("origin"), "{err:#}");
    }

    #[test]
    fn push_branch_refuses_a_branch_that_looks_like_an_option() {
        let tmp = TempDir::new("push-dash");
        let (repo, origin) = repo_with_origin(tmp.path());
        assert!(push_branch(&repo, "--all", deadline()).is_err());
        assert!(push_branch(&repo, "", deadline()).is_err());
        assert_eq!(git(&origin, &["for-each-ref"]), "");
    }

    /// What `GIT_SSH_COMMAND` was when a push of `repo`'s `topic` branch ran.
    #[cfg(unix)]
    fn ssh_command_seen_by_push(root: &Path, repo: &Path) -> String {
        let seen = root.join("ssh-command");
        install_hook(
            repo,
            "pre-push",
            &format!("printf '%s' \"$GIT_SSH_COMMAND\" > '{}'", seen.display()),
        );
        push_branch(repo, "topic", deadline()).unwrap();
        fs::read_to_string(seen).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn push_branch_runs_ssh_in_batch_mode_unless_the_user_chose_how() {
        let ssh_chosen =
            std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some();

        let tmp = TempDir::new("push-ssh");
        let (repo, _origin) = repo_with_origin(tmp.path());
        let configured = std::process::Command::new("git")
            .current_dir(&repo)
            .args(["config", "--get", "core.sshCommand"])
            .output()
            .unwrap();
        if !ssh_chosen && !configured.status.success() {
            assert_eq!(
                ssh_command_seen_by_push(tmp.path(), &repo),
                "ssh -o BatchMode=yes"
            );
        }

        let tmp = TempDir::new("push-ssh-configured");
        let (repo, _origin) = repo_with_origin(tmp.path());
        git(&repo, &["config", "core.sshCommand", "ssh -i nowhere"]);
        if !ssh_chosen {
            assert_eq!(ssh_command_seen_by_push(tmp.path(), &repo), "");
        }
    }

    #[cfg(unix)]
    #[test]
    fn gh_ready_succeeds_when_gh_does() {
        let tmp = TempDir::new("gh-ready");
        let gh = tmp.path().join("gh");
        write_script(&gh, "exit 0");
        gh_ready_with(gh.as_os_str(), tmp.path(), deadline()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn gh_ready_fails_with_the_message_or_the_exit_status() {
        let tmp = TempDir::new("gh-not-ready");
        let gh = tmp.path().join("gh");

        write_script(&gh, "echo 'not logged in' >&2\nexit 4");
        let err = gh_ready_with(gh.as_os_str(), tmp.path(), deadline()).unwrap_err();
        assert!(err.to_string().contains("not logged in"), "{err:#}");

        write_script(&gh, "exit 4");
        let err = gh_ready_with(gh.as_os_str(), tmp.path(), deadline()).unwrap_err();
        assert!(err.to_string().contains("exit status: 4"), "{err:#}");
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_keeps_the_last_two_thousand_characters() {
        let tmp = TempDir::new("gh-long");
        let gh = tmp.path().join("gh");
        write_script(
            &gh,
            "i=0\nwhile [ $i -lt 300 ]; do printf 'xxxxxxxxxx' >&2; i=$((i+1)); done\necho END >&2\nexit 1",
        );
        let err = gh_ready_with(gh.as_os_str(), tmp.path(), deadline()).unwrap_err();
        let text = err.to_string();
        assert!(text.ends_with("END"), "{text}");
        assert_eq!(text.matches('x').count(), 1997);
    }

    #[cfg(unix)]
    #[test]
    fn commands_run_without_a_prompt_or_input() {
        let tmp = TempDir::new("gh-env");
        let gh = tmp.path().join("gh");
        let seen = tmp.path().join("seen");
        write_script(
            &gh,
            &format!(
                "printf '%s|%s|%s|%s|%s|%s|%s|%s|%s|%s' \"$GIT_TERMINAL_PROMPT\" \"$GCM_INTERACTIVE\" \"$GIT_ASKPASS\" \"${{SSH_ASKPASS+set}}\" \"$SSH_ASKPASS_REQUIRE\" \"$GIT_EDITOR\" \"$GIT_SEQUENCE_EDITOR\" \"$GH_PROMPT_DISABLED\" \"$GH_NO_UPDATE_NOTIFIER\" \"$NO_COLOR\" > '{0}'\n\
                 cat > '{0}.stdin'",
                seen.display()
            ),
        );
        gh_ready_with(gh.as_os_str(), tmp.path(), deadline()).unwrap();
        assert_eq!(
            fs::read_to_string(&seen).unwrap(),
            "0|never|||never|true|true|1|1|1"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("seen.stdin")).unwrap(),
            ""
        );
    }

    #[cfg(unix)]
    #[test]
    fn create_draft_pr_passes_arguments_separately_and_the_body_on_stdin() {
        let tmp = TempDir::new("gh-pr");
        let gh = tmp.path().join("gh");
        let args = tmp.path().join("args");
        let stdin = tmp.path().join("stdin");
        write_script(
            &gh,
            &format!(
                "for a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\n\
                 cat > '{}'\n\
                 echo 'Creating draft pull request'\n\
                 yes progress | head -n 100000\n\
                 echo 'https://example.invalid/o/r/pull/7'\n\
                 echo",
                args.display(),
                stdin.display()
            ),
        );
        let title = "-title with spaces; echo $HOME";
        let body = "first line\nsecond $line `x`\n";
        let url = create_draft_pr_with(
            gh.as_os_str(),
            tmp.path(),
            "workflow/run-1",
            title,
            body,
            deadline(),
        )
        .unwrap();

        assert_eq!(url, "https://example.invalid/o/r/pull/7");
        let args = fs::read_to_string(&args).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            [
                "pr",
                "create",
                "--draft",
                "--head",
                "workflow/run-1",
                "--title",
                title,
                "--body-file",
                "-"
            ]
        );
        assert_eq!(fs::read_to_string(&stdin).unwrap(), body);
    }

    #[cfg(unix)]
    #[test]
    fn create_draft_pr_without_a_url_is_an_error() {
        let tmp = TempDir::new("gh-pr-none");
        let gh = tmp.path().join("gh");
        write_script(&gh, "cat > /dev/null\necho 'all done'");
        let err = create_draft_pr_with(gh.as_os_str(), tmp.path(), "topic", "t", "b", deadline())
            .unwrap_err();
        assert!(err.to_string().contains("no pull request URL"), "{err:#}");
    }

    #[cfg(unix)]
    #[test]
    fn create_draft_pr_fails_with_what_gh_said() {
        let tmp = TempDir::new("gh-pr-fail");
        let gh = tmp.path().join("gh");
        write_script(&gh, "echo 'a pull request already exists' >&2\nexit 1");
        let err = create_draft_pr_with(gh.as_os_str(), tmp.path(), "topic", "t", "b", deadline())
            .unwrap_err();
        assert!(err.to_string().contains("already exists"), "{err:#}");
    }

    #[cfg(unix)]
    #[test]
    fn create_draft_pr_refuses_a_branch_that_looks_like_an_option() {
        let tmp = TempDir::new("gh-pr-dash");
        let gh = tmp.path().join("gh");
        let ran = tmp.path().join("ran");
        write_script(&gh, &format!("touch '{}'", ran.display()));
        for branch in ["--web", ""] {
            assert!(
                create_draft_pr_with(gh.as_os_str(), tmp.path(), branch, "t", "b", deadline())
                    .is_err()
            );
        }
        assert!(!ran.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_gh_that_outlasts_the_deadline_times_out() {
        let tmp = TempDir::new("gh-timeout");
        let gh = tmp.path().join("gh");
        write_script(&gh, "sleep 30");
        let started = Instant::now();

        let soon = Instant::now() + Duration::from_millis(300);
        let err =
            create_draft_pr_with(gh.as_os_str(), tmp.path(), "topic", "t", "b", soon).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err:#}");
        let soon = Instant::now() + Duration::from_millis(300);
        let err = gh_ready_with(gh.as_os_str(), tmp.path(), soon).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err:#}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_missing_gh_is_named() {
        let tmp = TempDir::new("gh-missing");
        let err = super::gh_ready_with(OsStr::new("muxel-no-such-gh-xyz"), tmp.path(), deadline())
            .unwrap_err();
        assert!(err.to_string().contains("muxel-no-such-gh-xyz"), "{err:#}");
    }
}
