//! Runs a chat's CLI: one process, its input written and closed, its output
//! handed over line by line as it comes. Nothing here knows what the lines mean.
//!
//! The process is on the registry of `workflow_command`, so quitting muxel kills
//! it with everything it started, as stopping it does.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use muxel_core::chat::harness::CliCommand;

use crate::integrations;
#[cfg(unix)]
use crate::workflow_git::new_session;
use crate::workflow_git::non_interactive;

/// How often a running CLI is checked for having ended, and for being stopped.
const POLL: Duration = Duration::from_millis(20);

/// How long to wait for the end of the output once the CLI has ended: something
/// it left running may hold the pipe.
const READER_GRACE: Duration = Duration::from_secs(1);

/// How much of the end of the error output is kept.
const STDERR_MAX_BYTES: usize = 8 * 1024;

/// A CLI to run.
pub(crate) struct Job {
    /// Its name on `PATH`, or its path.
    pub program: String,
    /// The environment its preset adds. The command's own comes after.
    pub env: Vec<(String, String)>,
    pub command: CliCommand,
    pub dir: PathBuf,
    /// Kill it after this long. A reply may take as long as it takes.
    pub limit: Option<Duration>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// A line of standard output, without its end.
    Line(String),
    /// It is over, and nothing follows.
    Ended(Ended),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// It could not be started, and why.
    NotStarted(String),
    /// It ran to its end.
    Exited { ok: bool, stderr: String },
    /// It was stopped, or passed its limit.
    Killed,
}

/// Run `job` on threads of its own, until it ends or `stop` is set.
pub(crate) fn start(job: Job, stop: Arc<AtomicBool>) -> async_channel::Receiver<Output> {
    let (sender, receiver) = async_channel::unbounded();
    let out = sender.clone();
    let spawned = std::thread::Builder::new()
        .name("muxel-chat".into())
        .spawn(move || {
            let ended = run(job, &stop, &out);
            let _ = out.send_blocking(Output::Ended(ended));
        });
    if let Err(e) = spawned {
        let _ = sender.try_send(Output::Ended(Ended::NotStarted(e.to_string())));
    }
    receiver
}

/// Run `job` to its end, and return all it wrote on standard output. Blocks.
pub(crate) fn output(job: Job) -> Result<String, String> {
    let lines = start(job, Arc::default());
    let mut text = String::new();
    while let Ok(line) = lines.recv_blocking() {
        match line {
            Output::Line(line) => {
                text.push_str(&line);
                text.push('\n');
            }
            Output::Ended(Ended::Exited { ok: true, .. }) => return Ok(text),
            Output::Ended(Ended::Exited { stderr, .. }) => return Err(stderr),
            Output::Ended(Ended::NotStarted(why)) => return Err(why),
            Output::Ended(Ended::Killed) => break,
        }
    }
    Err("it did not answer in time".into())
}

fn run(job: Job, stop: &AtomicBool, out: &async_channel::Sender<Output>) -> Ended {
    // npm's launchers have to be found by name on Windows.
    let mut cmd = integrations::command(muxel_terminal::resolve_program_for_spawn(&job.program));
    non_interactive(&mut cmd);
    cmd.args(&job.command.args)
        .envs(job.env)
        .envs(job.command.env)
        .current_dir(&job.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    new_session(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return Ended::NotStarted(e.to_string()),
    };
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let mut child = crate::workflow_command::track(child);

    // Closing it, by letting it go, is what says the message is whole.
    let input = job.command.stdin;
    std::thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(input.as_bytes());
        }
    });

    let (finished, readers) = mpsc::channel::<()>();
    if let Some(stdout) = stdout {
        let (out, finished) = (out.clone(), finished.clone());
        std::thread::spawn(move || {
            let _finished = finished;
            let mut stdout = BufReader::new(stdout);
            let mut line = Vec::new();
            while stdout.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end_matches(['\n', '\r']).to_string();
                line.clear();
                if out.send_blocking(Output::Line(text)).is_err() {
                    break;
                }
            }
        });
    }
    let errors = Arc::new(Mutex::new(Vec::new()));
    if let Some(mut stderr) = stderr {
        let errors = Arc::clone(&errors);
        std::thread::spawn(move || {
            let _finished = finished;
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut chunk) {
                let mut kept = errors.lock().unwrap_or_else(|e| e.into_inner());
                kept.extend_from_slice(&chunk[..n]);
                let over = kept.len().saturating_sub(STDERR_MAX_BYTES);
                kept.drain(..over);
            }
        });
    }

    let deadline = job.limit.map(|limit| Instant::now() + limit);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                log::warn!("could not wait for a chat's CLI: {e}");
                child.kill();
                return Ended::Killed;
            }
        }
        if stop.load(Ordering::SeqCst) || deadline.is_some_and(|d| Instant::now() >= d) {
            child.kill();
            return Ended::Killed;
        }
        std::thread::sleep(POLL);
    };
    // Nobody sends: this is over when both readers have let go of their ends.
    let _ = readers.recv_timeout(READER_GRACE);
    let errors = errors.lock().unwrap_or_else(|e| e.into_inner());
    Ended::Exited {
        ok: status.success(),
        stderr: String::from_utf8_lossy(&errors).into_owned(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{CliCommand, Ended, Job, Output, output, start};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    fn job(script: &str) -> Job {
        Job {
            program: "/bin/sh".into(),
            env: vec![("WHO".into(), "preset".into())],
            command: CliCommand {
                args: vec!["-c".into(), script.into()],
                env: Vec::new(),
                stdin: "hello\n".into(),
            },
            dir: std::env::temp_dir(),
            limit: Some(Duration::from_secs(20)),
        }
    }

    fn all(job: Job) -> Vec<Output> {
        let lines = start(job, Arc::default());
        std::iter::from_fn(|| lines.recv_blocking().ok()).collect()
    }

    #[test]
    fn lines_come_before_the_end_even_without_a_newline() {
        assert_eq!(
            all(job("read said; echo \"$said\"; printf 'a\\r\\nb'")),
            [
                Output::Line("hello".into()),
                Output::Line("a".into()),
                Output::Line("b".into()),
                Output::Ended(Ended::Exited {
                    ok: true,
                    stderr: String::new()
                }),
            ]
        );
    }

    #[test]
    fn lines_come_as_they_are_written() {
        let lines = start(job("echo one; sleep 30"), Arc::default());
        let asked = Instant::now();
        assert_eq!(lines.recv_blocking().unwrap(), Output::Line("one".into()));
        assert!(asked.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_failure_brings_what_was_said_about_it() {
        let mut ended = all(job("echo part; echo no >&2; exit 3"));
        assert_eq!(
            ended.pop().unwrap(),
            Output::Ended(Ended::Exited {
                ok: false,
                stderr: "no\n".into()
            })
        );
        assert_eq!(ended, [Output::Line("part".into())]);
    }

    #[test]
    fn stopping_kills_what_the_cli_started_too() {
        let stop = Arc::new(AtomicBool::new(false));
        // The child of the shell holds the output: it ends only if both do.
        let lines = start(job("echo up; sleep 30; echo late"), Arc::clone(&stop));
        assert_eq!(lines.recv_blocking().unwrap(), Output::Line("up".into()));
        let asked = Instant::now();
        stop.store(true, Ordering::SeqCst);
        assert_eq!(lines.recv_blocking().unwrap(), Output::Ended(Ended::Killed));
        assert!(lines.recv_blocking().is_err());
        assert!(asked.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_missing_program_is_not_started() {
        let mut missing = job("");
        missing.program = "/nonexistent/muxel-cli".into();
        assert!(matches!(
            all(missing)[..],
            [Output::Ended(Ended::NotStarted(_))]
        ));
    }

    #[test]
    fn a_long_message_does_not_block_a_cli_that_reads_none_of_it() {
        let mut long = job("echo done");
        long.command.stdin = "x".repeat(1 << 20);
        assert_eq!(all(long)[0], Output::Line("done".into()));
    }

    #[test]
    fn only_the_end_of_a_long_error_is_kept() {
        let ended = all(job(
            "i=0; while [ $i -lt 2000 ]; do echo error-$i >&2; i=$((i+1)); done; exit 1",
        ));
        let Some(Output::Ended(Ended::Exited { stderr, .. })) = ended.last() else {
            panic!("{ended:?}");
        };
        assert!(stderr.ends_with("error-1999\n") && stderr.len() <= super::STDERR_MAX_BYTES);
    }

    #[test]
    fn the_whole_output_or_why_there_is_none() {
        assert_eq!(output(job("echo a; echo $WHO")), Ok("a\npreset\n".into()));
        assert_eq!(output(job("echo no >&2; exit 1")), Err("no\n".into()));
        let mut slow = job("sleep 30");
        slow.limit = Some(Duration::from_millis(100));
        assert!(output(slow).is_err());
    }
}
