//! The runner of a workflow's command steps: a shell command line, run with no
//! terminal in the folder a run works in. [`run_command`] blocks until the
//! command is over, so call it off the UI thread.
//!
//! It keeps the promises of the git runner (`workflow_git`), for whatever a
//! person wrote instead of the git commands muxel chose:
//!
//! 1. **Nothing waits for a person.** The command has no terminal (its own
//!    session on Unix) and no input but the text it was given, which ends; the
//!    environment turns off the prompts of git, `gh` and ssh; and it has a
//!    time limit.
//! 2. **Nothing outlives its run.** When the limit passes, or the run is stopped
//!    (the cancel flag), the command is killed with everything it started.
//! 3. **Nothing blocks on a full pipe.** Standard output and standard error are
//!    one pipe, so they keep the order they were written in, and a thread reads
//!    it to the end however much is written. Only the end of it is kept.
//!
//! Every command in flight is on a registry from its spawn to the moment it is
//! reaped, so that [`kill_all_running`] can kill them all at once when muxel
//! quits: stopping a run sets a flag the runner reads every few milliseconds, and
//! the process can exit before that.
//!
//! What is left running afterwards:
//!
//! - **Unix**, at the limit, when stopped or when muxel quits: whatever left the
//!   command's process group (a daemon, anything started with `setsid`, a
//!   container the Docker daemon started). The rest is killed.
//! - **Windows**, at the limit, when stopped or when muxel quits: whatever
//!   `taskkill /T` cannot reach, which is what has been orphaned (a process
//!   whose parent has already exited is no longer in the command's tree).
//! - **Anything the command left behind when it ended by itself** (`server &`):
//!   it was not killed, and is no longer on the registry.
//! - **A crash of muxel**, or any other end of it that is not a quit, either
//!   system: the command, which no one is timing or stopping any more (on Unix
//!   it is in a session of its own, so the loss of muxel's terminal does not
//!   reach it). Its output pipe has no reader now, so it ends at its next write
//!   if it does not ignore that.

use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use muxel_core::workflow::command::CommandEnd;

use crate::integrations;
#[cfg(unix)]
use crate::workflow_git::new_session;
use crate::workflow_git::non_interactive;

/// The most output a command's result holds: the end of it.
const CAPTURE_MAX_BYTES: usize = 1 << 20;

/// How often a running command is checked for having exited, and the cancel flag
/// for having been set.
const POLL: Duration = Duration::from_millis(20);

/// How long to wait for the output to reach its end once the command is over. A
/// process that outlives the command, or got away from the kill, can keep the
/// pipe open.
const READER_GRACE: Duration = Duration::from_secs(1);

/// What to run, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandJob {
    /// The folder to run in.
    pub dir: PathBuf,
    /// The command line, or a few lines of script, as the shell reads it.
    pub command: String,
    /// What the command reads from standard input. `None` is a command that
    /// finds the end of its input at once.
    pub stdin: Option<String>,
    /// How long it may run.
    pub timeout: Duration,
    /// Variables to set for it, over the environment it would have.
    pub env: Vec<(String, String)>,
}

/// How a command went, and what it wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandResult {
    pub end: CommandEnd,
    /// Standard output and standard error as they were written: raw bytes, which
    /// may hold escape sequences or be no text at all. The end of what the
    /// command wrote, under a line that says so when the start was left out; for
    /// a command that could not be started, why not.
    pub output: Vec<u8>,
}

impl CommandResult {
    /// A command that was never started, and why.
    pub(crate) fn not_started(why: String) -> Self {
        Self {
            end: CommandEnd::NotStarted,
            output: why.into_bytes(),
        }
    }

    /// A command whose thread ended without a result: it is not known how far it
    /// got, and it has been killed.
    pub(crate) fn lost() -> Self {
        Self {
            end: CommandEnd::Killed,
            output: b"the thread that ran the command ended without a result".to_vec(),
        }
    }
}

/// The end of a stream of output, at most [`CAPTURE_MAX_BYTES`] of it.
#[derive(Default)]
struct Capture {
    /// What was kept: the end of the stream, which may be longer than the limit
    /// until [`Capture::output`] cuts it.
    tail: Vec<u8>,
    /// How many bytes before `tail` were left out.
    dropped: u64,
}

impl Capture {
    fn push(&mut self, chunk: &[u8]) {
        self.tail.extend_from_slice(chunk);
        // Cut back only once the tail has doubled, so a long stream costs a copy
        // of the kept megabyte for each megabyte, not for each read.
        if self.tail.len() >= 2 * CAPTURE_MAX_BYTES {
            self.cut();
        }
    }

    /// Leave out the start of `tail` that is over the limit.
    fn cut(&mut self) {
        let over = self.tail.len().saturating_sub(CAPTURE_MAX_BYTES);
        self.tail.drain(..over);
        self.dropped += over as u64;
    }

    /// The end of the stream, with a line before it that says so if the start of
    /// the stream was left out. Takes what was kept.
    fn output(&mut self) -> Vec<u8> {
        self.cut();
        let tail = std::mem::take(&mut self.tail);
        if self.dropped == 0 {
            return tail;
        }
        let mut output = format!(
            "[muxel: the first {} bytes of the output were left out]\n",
            self.dropped
        )
        .into_bytes();
        output.extend_from_slice(&tail);
        output
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The commands in flight: the pid of each, which is also the id of its process
/// group on Unix (it leads a session of its own).
///
/// A pid is on it from the spawn until the command has been reaped, and leaves it
/// under the same lock, before or in the same step as the reaping, that a kill
/// takes. A kill therefore never meets a pid that has been reaped and may belong
/// to something else by now.
pub(crate) struct Registry {
    pids: Mutex<Vec<u32>>,
}

impl Registry {
    const fn new() -> Self {
        Self {
            pids: Mutex::new(Vec::new()),
        }
    }

    /// Kill every command on it, and return at once: they are reaped by the
    /// threads that run them. Nothing else changes, so what starts later runs.
    fn kill_all(&self) {
        for pid in lock(&self.pids).iter() {
            signal_tree(*pid);
        }
    }

    #[cfg(all(test, unix))]
    fn pids(&self) -> Vec<u32> {
        lock(&self.pids).clone()
    }
}

/// The commands that are running in this process.
static RUNNING: Registry = Registry::new();

/// Kill every command in flight, and its tree, now: muxel is quitting. Call it
/// after the runs have been stopped (which sets their cancel flags), because the
/// runner threads would kill within a few milliseconds of that and the process
/// can exit sooner. A command that has ended is not touched. One that is being
/// spawned just now is not missed either: its runner looks at its flag, which
/// the stop has set, after the command is on the registry (see `execute`).
pub(crate) fn kill_all_running() {
    RUNNING.kill_all();
}

/// Send the kill to the tree of the command with pid `pid`, which must be on a
/// registry and so not reaped. It does not wait for anything.
fn signal_tree(pid: u32) {
    #[cfg(unix)]
    {
        // SAFETY: `killpg` only sends a signal. The command called `setsid`, so
        // its pid is the id of the process group that holds its tree, and the
        // caller holds the registry's lock, so the pid has not been reaped and
        // cannot belong to anything else yet.
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        let _ = integrations::command("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Put `child` with the commands in flight, for a runner of its own that promises
/// the same: it leads a session of its own ([`new_session`]), and is killed with
/// everything it started when it is let go of or muxel quits.
pub(crate) fn track(child: Child) -> Tracked<'static> {
    Tracked::new(&RUNNING, child)
}

/// A command that has been spawned, on a registry until it has been reaped.
pub(crate) struct Tracked<'a> {
    registry: &'a Registry,
    child: Child,
    /// It has left the registry: it was reaped, or killed and about to be.
    off_registry: bool,
}

impl<'a> Tracked<'a> {
    fn new(registry: &'a Registry, child: Child) -> Self {
        lock(&registry.pids).push(child.id());
        Self {
            registry,
            child,
            off_registry: false,
        }
    }

    /// `Child::try_wait`. A command that is found over is reaped by it, and
    /// leaves the registry under the same lock.
    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        let mut pids = lock(&self.registry.pids);
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.leave(&mut pids);
        }
        Ok(status)
    }

    /// Kill the command and its tree, and reap it. It leaves the registry
    /// before it is reaped, and the wait for the reaping is outside the lock: a
    /// process that cannot be killed at once must not hold up the others.
    pub(crate) fn kill(&mut self) {
        {
            let mut pids = lock(&self.registry.pids);
            signal_tree(self.child.id());
            self.leave(&mut pids);
        }
        // Where the tree could not be reached, at least the command itself.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn leave(&mut self, pids: &mut Vec<u32>) {
        let pid = self.child.id();
        pids.retain(|other| *other != pid);
        self.off_registry = true;
    }
}

impl Drop for Tracked<'_> {
    /// A command that is let go of before it was reaped (a panic) is not left
    /// running.
    fn drop(&mut self) {
        if !self.off_registry {
            self.kill();
        }
    }
}

/// Which shell runs a command line on Unix, and whether it is asked to be a login
/// shell: `$SHELL` (`shell` is its value) as one, so that the `PATH` the person's
/// profile sets up is there, which muxel started from a desktop launcher does not
/// have, when it names a file that exists; otherwise `/bin/sh`, as it is.
///
/// `csh` and `tcsh` are left out as well: they read `-l` only as the sole flag, so
/// `-l -c` fails in them, and a line written for a workflow is far more likely to
/// be in sh syntax than in theirs.
#[cfg(unix)]
fn unix_shell(shell: Option<&std::ffi::OsStr>) -> (PathBuf, bool) {
    match shell.map(std::path::Path::new) {
        // A name without a folder would be looked for next to muxel, not on `PATH`.
        Some(path)
            if path.is_absolute()
                && path.is_file()
                && !path
                    .file_name()
                    .is_some_and(|name| name == "csh" || name == "tcsh") =>
        {
            (path.to_path_buf(), true)
        }
        _ => (PathBuf::from("/bin/sh"), false),
    }
}

/// `shell -l -c line`, for the shell [`unix_shell`] picks for `shell`.
#[cfg(unix)]
fn unix_shell_command(shell: Option<&std::ffi::OsStr>, line: &str) -> Command {
    let (shell, login) = unix_shell(shell);
    let mut cmd = integrations::command(shell);
    if login {
        cmd.arg("-l");
    }
    cmd.arg("-c").arg(line);
    cmd
}

/// The command that runs `line`.
#[cfg(unix)]
fn shell_command(line: &str) -> Command {
    unix_shell_command(std::env::var_os("SHELL").as_deref(), line)
}

/// The command that runs `line`: `cmd.exe /D /S /C "line"`.
#[cfg(windows)]
fn shell_command(line: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = integrations::command("cmd.exe");
    // `/S` has cmd drop the first and the last quote of what follows `/C`, so the
    // line goes in a pair of its own. Both arguments are passed as they are: std's
    // quoting would put a backslash before each quote in the line, and cmd does
    // not read those.
    cmd.raw_arg("/D /S /C").raw_arg(format!("\"{line}\""));
    cmd
}

/// The exit code of a command that ended by itself: the code it exited with, or
/// by convention `128 +` the number of the signal that killed it.
fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status
            .code()
            .or_else(|| status.signal().map(|signal| 128 + signal))
            .unwrap_or(-1)
    }
    #[cfg(not(unix))]
    {
        status.code().unwrap_or(-1)
    }
}

/// Run `job.command` in the user's shell (a login shell on Unix, `cmd.exe` on
/// Windows) in `job.dir`, to its end, to its time limit, or until `cancel` is
/// set, whichever comes first. See the module's documentation for what each
/// leaves behind.
pub(crate) fn run_command(job: &CommandJob, cancel: &AtomicBool) -> CommandResult {
    execute(&RUNNING, shell_command(&job.command), job, cancel)
}

/// Run `job` on a thread of its own, named `workflow-command`, which is its for
/// as long as it takes, and receive its result there. A thread that cannot be
/// started is a command that could not be started, and a thread that ends
/// without a result closes the channel.
pub(crate) fn spawn_command(
    job: CommandJob,
    cancel: Arc<AtomicBool>,
) -> async_channel::Receiver<CommandResult> {
    spawn_with(job, cancel, |work| {
        std::thread::Builder::new()
            .name("workflow-command".to_string())
            .spawn(work)
            .map(drop)
    })
}

/// [`spawn_command`], with the way to start a thread given.
fn spawn_with(
    job: CommandJob,
    cancel: Arc<AtomicBool>,
    start: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> async_channel::Receiver<CommandResult> {
    let (sender, receiver) = async_channel::bounded(1);
    let reply = sender.clone();
    let work = Box::new(move || {
        let _ = reply.send_blocking(run_command(&job, &cancel));
    });
    if let Err(error) = start(work) {
        let why = format!("could not start a thread for the command: {error}");
        let _ = sender.try_send(CommandResult::not_started(why));
    }
    receiver
}

/// [`run_command`] with the command that runs the line already made: `cmd` is
/// given the working folder, the environment, standard input and output, and a
/// session of its own, and is run, on `registry`. Only the rest of `job` is read.
fn execute(
    registry: &Registry,
    mut cmd: Command,
    job: &CommandJob,
    cancel: &AtomicBool,
) -> CommandResult {
    // A run that was stopped while this waited for a thread has no use for what
    // the command would do.
    if cancel.load(Ordering::SeqCst) {
        return CommandResult {
            end: CommandEnd::Killed,
            output: Vec::new(),
        };
    }
    // Spawning reports a missing folder as the error of a missing program on
    // Unix and in a way of its own on Windows: say what it is on both.
    if !job.dir.exists() {
        return CommandResult::not_started(format!(
            "the folder {} does not exist",
            job.dir.display()
        ));
    }
    let Ok((mut reader, stdout)) = std::io::pipe() else {
        return CommandResult::not_started("the output could not be piped".to_string());
    };
    let Ok(stderr) = stdout.try_clone() else {
        return CommandResult::not_started("the output could not be piped".to_string());
    };

    non_interactive(&mut cmd);
    for (key, value) in &job.env {
        cmd.env(key, value);
    }
    cmd.current_dir(&job.dir)
        .stdin(if job.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(stdout)
        .stderr(stderr);
    #[cfg(unix)]
    new_session(&mut cmd);

    let program = cmd.get_program().to_string_lossy().into_owned();
    let spawned = cmd.spawn();
    // The command holds the write ends of the pipe until it is dropped, and the
    // reader sees no end of the output while any is open.
    drop(cmd);
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            return CommandResult::not_started(format!("could not start `{program}`: {error}"));
        }
    };
    let input = child.stdin.take();
    // On the registry from here on. This comes before the first look at `cancel`
    // below, so that a stop that came after the look at the start of this
    // function is not missed: either quitting finds the command on the registry
    // and kills it, or the flag it set before that is there to be found.
    let mut child = Tracked::new(registry, child);

    if let (Some(text), Some(mut pipe)) = (&job.stdin, input) {
        let bytes = text.as_bytes().to_vec();
        // Closing the pipe by dropping it is what tells the command its input is
        // over. The thread ends when the command has read it all, exits or is
        // killed.
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }

    let capture = Arc::new(Mutex::new(Capture::default()));
    let (finished, ended) = mpsc::channel();
    let sink = Arc::clone(&capture);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => lock(&sink).push(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = finished.send(());
    });

    // A limit too far off to add to the clock is no limit.
    let deadline = Instant::now().checked_add(job.timeout);
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => break CommandEnd::Exited(exit_code(status)),
            Ok(None) => {}
            Err(error) => {
                // Not knowing whether it runs, it is not left to.
                log::warn!("could not wait for a workflow command: {error}");
                child.kill();
                break CommandEnd::Killed;
            }
        }
        if cancel.load(Ordering::SeqCst) {
            child.kill();
            break CommandEnd::Killed;
        }
        let now = Instant::now();
        if deadline.is_some_and(|deadline| now >= deadline) {
            child.kill();
            break CommandEnd::TimedOut;
        }
        let wait = deadline.map_or(POLL, |deadline| (deadline - now).min(POLL));
        std::thread::sleep(wait);
    };

    // The output is complete once every process that held the pipe is gone. A
    // process that outlives the command keeps it open, and the end of the output
    // is then what had come by the time the wait is over.
    let _ = ended.recv_timeout(READER_GRACE);
    let output = lock(&capture).output();
    CommandResult { end, output }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use muxel_core::Uuid;
    use muxel_core::workflow::command::CommandEnd;

    use super::{
        CAPTURE_MAX_BYTES, Capture, CommandJob, CommandResult, run_command, spawn_command,
        spawn_with,
    };

    /// A folder that does not exist.
    fn missing_folder() -> PathBuf {
        std::env::temp_dir().join(format!("muxel-workflow-command-{}", Uuid::new_v4()))
    }

    fn job_in(dir: PathBuf, command: &str) -> CommandJob {
        CommandJob {
            dir,
            command: command.to_string(),
            stdin: None,
            timeout: Duration::from_secs(60),
            env: Vec::new(),
        }
    }

    // --- Where the shell does not matter ---

    #[test]
    fn a_missing_folder_is_not_started_and_says_so() {
        let dir = missing_folder();
        let result = run_command(&job_in(dir.clone(), "echo hi"), &AtomicBool::new(false));
        assert_eq!(result.end, CommandEnd::NotStarted);
        assert!(result.end.failed());
        let why = String::from_utf8(result.output).expect("text");
        assert!(why.contains("does not exist"), "{why}");
        assert!(why.contains(&dir.display().to_string()), "{why}");
        assert!(!dir.exists());
    }

    #[test]
    fn a_missing_folder_is_not_started_whatever_the_line() {
        // Nothing of the line is read before the folder is looked at.
        for line in ["", "exit 0", "not a program"] {
            let result = run_command(&job_in(missing_folder(), line), &AtomicBool::new(false));
            assert_eq!(result.end, CommandEnd::NotStarted, "{line:?}");
        }
    }

    #[test]
    fn a_flag_set_before_the_start_is_a_kill_with_no_output() {
        let result = run_command(&job_in(missing_folder(), "echo hi"), &AtomicBool::new(true));
        assert_eq!(result.end, CommandEnd::Killed);
        assert!(result.output.is_empty());
    }

    // --- On a thread of its own ---

    #[test]
    fn a_command_on_a_thread_of_its_own_sends_its_result_to_a_channel() {
        // A missing folder ends before anything is started, which is all a test
        // that shares the process's registry with the app's may do.
        let job = job_in(missing_folder(), "echo hi");
        let result = spawn_command(job, Arc::new(AtomicBool::new(false)))
            .recv_blocking()
            .expect("a result");
        assert_eq!(result.end, CommandEnd::NotStarted);
    }

    #[test]
    fn a_thread_that_cannot_be_started_is_a_command_that_could_not_be_started() {
        let receiver = spawn_with(
            job_in(missing_folder(), "echo hi"),
            Arc::new(AtomicBool::new(false)),
            |_work| Err(std::io::Error::other("out of threads")),
        );
        let result = receiver.recv_blocking().expect("a result");
        assert_eq!(result.end, CommandEnd::NotStarted);
        let why = String::from_utf8(result.output).expect("text");
        assert!(why.contains("could not start a thread"), "{why}");
        assert!(why.contains("out of threads"), "{why}");
        // The one result, and no thread to send another.
        assert!(receiver.recv_blocking().is_err());
    }

    #[test]
    fn a_thread_that_ends_without_a_result_closes_the_channel() {
        let receiver = spawn_with(
            job_in(missing_folder(), "echo hi"),
            Arc::new(AtomicBool::new(false)),
            |work| {
                drop(work);
                Ok(())
            },
        );
        assert!(receiver.recv_blocking().is_err());
        // What the host makes of that.
        let lost = CommandResult::lost();
        assert_eq!(lost.end, CommandEnd::Killed);
        assert!(lost.end.failed());
    }

    // --- What is kept of the output ---

    /// The bytes `from..to` of a stream that counts 0 to 250 over and over.
    fn stream(from: usize, to: usize) -> Vec<u8> {
        (from..to).map(|n| (n % 251) as u8).collect()
    }

    #[test]
    fn output_within_the_limit_is_kept_whole_without_a_marker() {
        let mut capture = Capture::default();
        for (from, to) in [(0, 10), (10, 10), (10, 5_000)] {
            capture.push(&stream(from, to));
        }
        assert_eq!(capture.output(), stream(0, 5_000));

        let mut capture = Capture::default();
        capture.push(&stream(0, CAPTURE_MAX_BYTES));
        assert_eq!(capture.output(), stream(0, CAPTURE_MAX_BYTES));
        assert_eq!(Capture::default().output(), Vec::<u8>::new());
    }

    #[test]
    fn output_over_the_limit_keeps_its_end_under_a_marker() {
        let total = 5 * CAPTURE_MAX_BYTES + 1_234;
        let mut capture = Capture::default();
        // Chunks that do not divide the limit, so a cut lands inside one.
        let mut at = 0;
        while at < total {
            let to = (at + 10_007).min(total);
            capture.push(&stream(at, to));
            // What is held never reaches twice the limit.
            assert!(capture.tail.len() < 2 * CAPTURE_MAX_BYTES);
            at = to;
        }
        let output = capture.output();
        let marker = format!(
            "[muxel: the first {} bytes of the output were left out]\n",
            total - CAPTURE_MAX_BYTES
        );
        assert!(output.starts_with(marker.as_bytes()));
        assert_eq!(
            &output[marker.len()..],
            &stream(total - CAPTURE_MAX_BYTES, total)[..]
        );

        // One byte over is cut, and counted.
        let mut capture = Capture::default();
        capture.push(&stream(0, CAPTURE_MAX_BYTES + 1));
        let output = capture.output();
        assert!(output.starts_with(b"[muxel: the first 1 bytes"));
        assert_eq!(
            output.len() - output.iter().position(|b| *b == b'\n').unwrap() - 1,
            CAPTURE_MAX_BYTES
        );
    }

    // --- Real commands, in a shell that reads sh ---

    #[cfg(unix)]
    mod on_unix {
        use std::ffi::OsStr;
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        use muxel_core::Uuid;
        use muxel_core::workflow::command::CommandEnd;

        use super::super::{
            CAPTURE_MAX_BYTES, CommandJob, CommandResult, Registry, execute, kill_all_running,
            unix_shell, unix_shell_command,
        };

        /// A folder under the system's temp dir, removed when dropped.
        struct Scratch(PathBuf);

        impl Scratch {
            fn new() -> Self {
                let dir =
                    std::env::temp_dir().join(format!("muxel-workflow-command-{}", Uuid::new_v4()));
                std::fs::create_dir_all(&dir).expect("a folder");
                Self(dir)
            }

            fn path(&self) -> &Path {
                &self.0
            }

            fn job(&self, command: &str) -> CommandJob {
                super::job_in(self.0.clone(), command)
            }
        }

        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        /// Run `job` through `/bin/sh -c`: what the person's own shell and profile
        /// print is not a test's business. On `registry`, which each test that
        /// looks at one makes for itself: the process's own is the app's too.
        fn run_in(registry: &Registry, job: &CommandJob, cancel: &AtomicBool) -> CommandResult {
            execute(
                registry,
                unix_shell_command(None, &job.command),
                job,
                cancel,
            )
        }

        fn run(job: &CommandJob, cancel: &AtomicBool) -> CommandResult {
            run_in(&Registry::new(), job, cancel)
        }

        fn run_line(command: &str) -> (CommandEnd, String) {
            let scratch = Scratch::new();
            let result = run(&scratch.job(command), &AtomicBool::new(false));
            (result.end, text(&result))
        }

        fn text(result: &CommandResult) -> String {
            String::from_utf8_lossy(&result.output).into_owned()
        }

        // --- Which shell ---

        #[test]
        fn a_shell_that_exists_is_a_login_shell() {
            let (shell, login) = unix_shell(Some(OsStr::new("/bin/sh")));
            assert_eq!(shell, Path::new("/bin/sh"));
            assert!(login);
        }

        #[test]
        fn no_shell_or_one_that_is_nothing_falls_back_to_bin_sh_and_is_no_login_shell() {
            let scratch = Scratch::new();
            let a_folder = scratch.path().as_os_str().to_owned();
            let a_missing = scratch.path().join("no-such-shell").into_os_string();
            let relative = OsStr::new("sh");
            for shell in [
                None,
                Some(OsStr::new("")),
                Some(relative),
                Some(a_missing.as_os_str()),
                Some(a_folder.as_os_str()),
            ] {
                let (picked, login) = unix_shell(shell);
                assert_eq!(picked, Path::new("/bin/sh"), "{shell:?}");
                assert!(!login, "{shell:?}");
            }
        }

        #[test]
        fn csh_and_tcsh_are_left_out_but_a_name_that_only_holds_their_letters_is_not() {
            let scratch = Scratch::new();
            let file = |path: &str| {
                let path = scratch.path().join(path);
                std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
                std::fs::write(&path, "").expect("a file");
                path.into_os_string()
            };
            for name in ["csh", "tcsh", "lib/csh", "csh-dir/tcsh"] {
                let shell = file(name);
                let (picked, login) = unix_shell(Some(&shell));
                assert_eq!(picked, Path::new("/bin/sh"), "{name}");
                assert!(!login, "{name}");
                let cmd = unix_shell_command(Some(&shell), "echo hi");
                assert_eq!(cmd.get_program(), OsStr::new("/bin/sh"), "{name}");
                assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["-c", "echo hi"]);
            }
            // The file name decides, not the folder it is in or the letters in it.
            for name in [
                "bash",
                "one/tcsh/bash",
                "two/csh/zsh",
                "ksh",
                "tcsh-wrapper",
                "my-csh",
                "cshell",
                "xtcsh",
                "csh.sh",
                "ctcsh",
            ] {
                let shell = file(name);
                let (picked, login) = unix_shell(Some(&shell));
                assert_eq!(picked.as_os_str(), shell, "{name}");
                assert!(login, "{name}");
            }
        }

        #[test]
        fn the_line_goes_to_the_shell_after_dash_c() {
            let login = unix_shell_command(Some(OsStr::new("/bin/sh")), "echo 'a b'; exit 3");
            assert_eq!(login.get_program(), OsStr::new("/bin/sh"));
            assert_eq!(
                login.get_args().collect::<Vec<_>>(),
                ["-l", "-c", "echo 'a b'; exit 3"]
            );
            let fallback = unix_shell_command(None, "echo hi");
            assert_eq!(fallback.get_program(), OsStr::new("/bin/sh"));
            assert_eq!(fallback.get_args().collect::<Vec<_>>(), ["-c", "echo hi"]);
        }

        // --- Output and exit ---

        #[test]
        fn output_and_the_exit_code_come_back() {
            assert_eq!(
                run_line("echo hello; echo world; exit 3"),
                (CommandEnd::Exited(3), "hello\nworld\n".to_string())
            );
            assert_eq!(run_line("true"), (CommandEnd::Exited(0), String::new()));
        }

        #[test]
        fn standard_error_is_kept_in_order_with_standard_output() {
            assert_eq!(
                run_line("echo one; echo two >&2; echo three; echo four >&2; exit 1"),
                (CommandEnd::Exited(1), "one\ntwo\nthree\nfour\n".to_string())
            );
        }

        #[test]
        fn a_missing_program_is_an_exit_code_of_the_shell() {
            let (end, output) = run_line("muxel-no-such-program-xyz --flag");
            assert_eq!(end, CommandEnd::Exited(127));
            assert!(output.contains("muxel-no-such-program-xyz"), "{output}");
        }

        #[test]
        fn a_death_by_signal_is_128_plus_its_number() {
            assert_eq!(run_line("kill -9 $$").0, CommandEnd::Exited(137));
        }

        #[test]
        fn the_output_is_raw_bytes() {
            let (end, output) = run_line(r"printf 'a\033[31mb\377\0c'");
            assert_eq!(end, CommandEnd::Exited(0));
            assert_eq!(output, "a\u{1b}[31mb\u{fffd}\0c");
            let scratch = Scratch::new();
            let result = run(&scratch.job(r"printf '\377\0'"), &AtomicBool::new(false));
            assert_eq!(result.output, [0xff, 0]);
        }

        // --- Input ---

        #[test]
        fn standard_input_reaches_the_command() {
            let scratch = Scratch::new();
            let mut job = scratch.job("cat; echo done");
            job.stdin = Some("from the last step\nsecond line\n".to_string());
            let result = run(&job, &AtomicBool::new(false));
            assert_eq!(result.end, CommandEnd::Exited(0));
            assert_eq!(text(&result), "from the last step\nsecond line\ndone\n");
        }

        #[test]
        fn input_of_many_megabytes_does_not_block_the_command_or_the_runner() {
            let scratch = Scratch::new();
            let mut job = scratch.job("wc -c");
            job.stdin = Some("x".repeat(3 << 20));
            job.timeout = Duration::from_secs(60);
            let result = run(&job, &AtomicBool::new(false));
            assert_eq!(result.end, CommandEnd::Exited(0));
            assert_eq!(text(&result).trim(), (3usize << 20).to_string());
        }

        #[test]
        fn a_command_given_no_input_finds_the_end_of_it_at_once() {
            let scratch = Scratch::new();
            let mut job = scratch.job("cat; echo after");
            // Were it left waiting, this would be a time out, not an exit.
            job.timeout = Duration::from_secs(30);
            let started = Instant::now();
            let result = run(&job, &AtomicBool::new(false));
            assert_eq!(result.end, CommandEnd::Exited(0));
            assert_eq!(text(&result), "after\n");
            assert!(started.elapsed() < Duration::from_secs(20));
        }

        #[test]
        fn an_empty_input_is_an_input_that_ends() {
            let scratch = Scratch::new();
            let mut job = scratch.job("cat; echo after");
            job.stdin = Some(String::new());
            job.timeout = Duration::from_secs(30);
            let result = run(&job, &AtomicBool::new(false));
            assert_eq!(result.end, CommandEnd::Exited(0));
            assert_eq!(text(&result), "after\n");
        }

        #[test]
        fn a_command_that_ignores_its_input_does_not_hang_the_runner() {
            let scratch = Scratch::new();
            let mut job = scratch.job("echo ignored");
            job.stdin = Some("y".repeat(4 << 20));
            let started = Instant::now();
            let result = run(&job, &AtomicBool::new(false));
            assert_eq!(result.end, CommandEnd::Exited(0));
            assert_eq!(text(&result), "ignored\n");
            assert!(started.elapsed() < Duration::from_secs(20));
        }

        // --- Where and with what ---

        #[test]
        fn the_folder_is_the_working_directory() {
            let scratch = Scratch::new();
            let result = run(&scratch.job("pwd -P"), &AtomicBool::new(false));
            let printed = PathBuf::from(text(&result).trim_end());
            assert_eq!(
                printed.canonicalize().expect("a folder"),
                scratch.path().canonicalize().expect("a folder")
            );
        }

        #[test]
        fn the_jobs_environment_is_set_over_the_non_interactive_one() {
            let scratch = Scratch::new();
            let mut job = scratch.job(
                r#"printf '%s|%s|%s' "$MUXEL_WORKFLOW_NAME" "$GIT_EDITOR" "$GIT_TERMINAL_PROMPT""#,
            );
            job.env = vec![
                ("MUXEL_WORKFLOW_NAME".to_string(), "Night shift".to_string()),
                ("GIT_EDITOR".to_string(), "vim".to_string()),
            ];
            let result = run(&job, &AtomicBool::new(false));
            // The job's own variable; one the runner sets, which the job changed; and
            // one the runner sets, which the job left alone.
            assert_eq!(text(&result), "Night shift|vim|0");
        }

        #[test]
        fn the_command_has_no_terminal_to_open() {
            let (end, output) =
                run_line("( : < /dev/tty ) 2>/dev/null && echo has-a-terminal || echo none");
            assert_eq!(end, CommandEnd::Exited(0));
            assert_eq!(output, "none\n");
        }

        // --- Stopping it ---

        /// The line for a command that starts a child, which would write
        /// `survived` in two seconds if it were left alone, and then waits.
        const WITH_A_CHILD: &str = "echo before; (sleep 2; echo late > survived) & sleep 60";

        /// How long to give the command to print before it is stopped.
        const BEFORE_THE_STOP: Duration = Duration::from_millis(800);

        /// Wait until the child would have written, and say whether it did.
        fn survived(scratch: &Scratch) -> bool {
            std::thread::sleep(Duration::from_millis(2_500));
            scratch.path().join("survived").exists()
        }

        #[test]
        fn the_time_limit_kills_the_command_and_what_it_started() {
            let scratch = Scratch::new();
            let mut job = scratch.job(WITH_A_CHILD);
            job.timeout = BEFORE_THE_STOP;
            let started = Instant::now();
            let result = run(&job, &AtomicBool::new(false));
            assert!(started.elapsed() < Duration::from_secs(10));
            assert_eq!(result.end, CommandEnd::TimedOut);
            assert_eq!(text(&result), "before\n");
            assert!(!survived(&scratch));
        }

        #[test]
        fn the_cancel_flag_kills_the_command_and_what_it_started() {
            let scratch = Scratch::new();
            let job = scratch.job(WITH_A_CHILD);
            let cancel = AtomicBool::new(false);
            let started = Instant::now();
            let result = std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(BEFORE_THE_STOP);
                    cancel.store(true, Ordering::SeqCst);
                });
                run(&job, &cancel)
            });
            assert!(started.elapsed() < Duration::from_secs(10));
            assert_eq!(result.end, CommandEnd::Killed);
            assert_eq!(text(&result), "before\n");
            assert!(!survived(&scratch));
        }

        #[test]
        fn a_flag_that_is_set_before_the_start_runs_nothing() {
            let scratch = Scratch::new();
            let result = run(&scratch.job("touch ran"), &AtomicBool::new(true));
            assert_eq!(result.end, CommandEnd::Killed);
            assert!(result.output.is_empty());
            assert!(!scratch.path().join("ran").exists());
        }

        #[test]
        fn a_process_the_command_leaves_behind_does_not_hold_the_result_up() {
            let scratch = Scratch::new();
            // Its child keeps the output open for longer than the wait for it.
            let job = scratch.job("echo started; sleep 4 & exit 4");
            let started = Instant::now();
            let result = run(&job, &AtomicBool::new(false));
            let waited = started.elapsed();
            assert_eq!(result.end, CommandEnd::Exited(4));
            assert_eq!(text(&result), "started\n");
            assert!(waited < Duration::from_secs(3), "{waited:?}");
        }

        // --- The registry, and quitting ---

        /// Wait until `registry` holds `n` commands.
        fn wait_for_commands(registry: &Registry, n: usize) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while registry.pids().len() != n {
                assert!(Instant::now() < deadline, "{:?}", registry.pids());
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// Wait until the command has made `name` in `scratch`.
        fn wait_for_file(scratch: &Scratch, name: &str) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !scratch.path().join(name).exists() {
                assert!(Instant::now() < deadline, "no {name}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// A command that starts a child (see [`WITH_A_CHILD`]), and says when it
        /// has.
        const STARTED_WITH_A_CHILD: &str =
            "(sleep 2; echo late > survived) & touch started; sleep 60";

        #[test]
        fn killing_all_kills_a_running_command_and_what_it_started() {
            let scratch = Scratch::new();
            let registry = Registry::new();
            let job = scratch.job(STARTED_WITH_A_CHILD);
            let cancel = AtomicBool::new(false);
            let started = Instant::now();
            let result = std::thread::scope(|scope| {
                let running = scope.spawn(|| run_in(&registry, &job, &cancel));
                // It is on the registry while it runs.
                wait_for_commands(&registry, 1);
                wait_for_file(&scratch, "started");
                registry.kill_all();
                running.join().expect("the runner")
            });
            assert!(started.elapsed() < Duration::from_secs(10));
            // Killed by the signal, reaped by its own thread.
            assert_eq!(result.end, CommandEnd::Exited(137));
            assert!(registry.pids().is_empty());
            assert!(!survived(&scratch));
        }

        #[test]
        fn killing_all_kills_every_command_in_flight() {
            let (one, two) = (Scratch::new(), Scratch::new());
            let registry = Registry::new();
            let (job_one, job_two) = (one.job(STARTED_WITH_A_CHILD), two.job(STARTED_WITH_A_CHILD));
            let cancel = AtomicBool::new(false);
            let (first, second) = std::thread::scope(|scope| {
                let first = scope.spawn(|| run_in(&registry, &job_one, &cancel));
                let second = scope.spawn(|| run_in(&registry, &job_two, &cancel));
                wait_for_commands(&registry, 2);
                let pids = registry.pids();
                assert_ne!(pids[0], pids[1]);
                wait_for_file(&one, "started");
                wait_for_file(&two, "started");
                registry.kill_all();
                (
                    first.join().expect("the runner"),
                    second.join().expect("the runner"),
                )
            });
            assert_eq!(first.end, CommandEnd::Exited(137));
            assert_eq!(second.end, CommandEnd::Exited(137));
            assert!(registry.pids().is_empty());
            assert!(!survived(&one));
            assert!(!two.path().join("survived").exists());
        }

        #[test]
        fn a_command_that_has_ended_is_not_on_the_registry() {
            let scratch = Scratch::new();
            let registry = Registry::new();
            // It ended by itself.
            let result = run_in(&registry, &scratch.job("echo hi"), &AtomicBool::new(false));
            assert_eq!(result.end, CommandEnd::Exited(0));
            assert!(registry.pids().is_empty());
            // It was out of time.
            let mut slow = scratch.job("sleep 60");
            slow.timeout = Duration::from_millis(200);
            assert_eq!(
                run_in(&registry, &slow, &AtomicBool::new(false)).end,
                CommandEnd::TimedOut
            );
            assert!(registry.pids().is_empty());
            // It was cancelled.
            let cancel = AtomicBool::new(false);
            let result = std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(200));
                    cancel.store(true, Ordering::SeqCst);
                });
                run_in(&registry, &scratch.job("sleep 60"), &cancel)
            });
            assert_eq!(result.end, CommandEnd::Killed);
            assert!(registry.pids().is_empty());
            // So killing all now has nothing to kill.
            registry.kill_all();
        }

        #[test]
        fn killing_all_with_nothing_running_does_nothing() {
            let scratch = Scratch::new();
            let registry = Registry::new();
            registry.kill_all();
            assert!(registry.pids().is_empty());
            // Not a state it stays in: what starts afterwards runs.
            let result = run_in(
                &registry,
                &scratch.job("echo after"),
                &AtomicBool::new(false),
            );
            assert_eq!(result.end, CommandEnd::Exited(0));
            assert_eq!(text(&result), "after\n");
            // The process's own registry, with nothing started on it.
            kill_all_running();
        }

        // --- A lot of output ---

        #[test]
        fn five_megabytes_come_back_capped_with_the_real_end() {
            let scratch = Scratch::new();
            let mut job = scratch
                .job("head -c 5000000 /dev/zero | tr '\\0' 'x'; echo; echo THE-END; echo err >&2");
            job.timeout = Duration::from_secs(120);
            let result = run(&job, &AtomicBool::new(false));
            assert_eq!(result.end, CommandEnd::Exited(0));
            let text = text(&result);
            assert!(text.starts_with("[muxel: the first "));
            assert!(text.ends_with("x\nTHE-END\nerr\n"));
            let marker_end = text.find('\n').expect("a marker line") + 1;
            assert_eq!(text.len() - marker_end, CAPTURE_MAX_BYTES);
        }
    }
}
