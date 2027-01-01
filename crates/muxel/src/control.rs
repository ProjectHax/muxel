//! `muxel ctl`: outside control of the running app over a loopback port.
//!
//! While Settings → Outside control → "Allow outside tools to control muxel" is on, the
//! app listens on `127.0.0.1:<random port>` and writes the port and a fresh random
//! token to `<data dir>/control.json`. Unix creates the file with mode 0600;
//! Windows inherits the parent directory's ACL, so the user data directory must
//! be private to the intended OS account. `--user-data-dir` does not impose an
//! owner-only ACL. `muxel ctl …` — this same binary, run with those arguments —
//! reads that file, connects, sends one JSON request line and prints the reply.
//! Knowing the token is the whole of the authorization; anyone able to read it
//! can exercise the enabled control authority.
//!
//! Several muxel windows (each its own process) can run at once. Each also
//! publishes its endpoint as `<data dir>/workspaces/<id>/control.json` for the
//! workspace it has open, and `ctl` run in a pane goes to the window holding that
//! pane's workspace (see [`choose_endpoint`]). Other callers reach the window
//! that wrote `control.json` last, as long as it has a workspace open.
//!
//! The protocol and the decisions in it live in `muxel_core::control`; the app
//! answers requests in `app/control_api.rs`. This file is only sockets and files.

use anyhow::{Context as _, Result};
use muxel_core::control::{
    self, AgentState, CliCommand, Command, Endpoint, ErrorCode, PROTOCOL_VERSION, Request,
    Response, WaitOutcome,
};
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Largest request line read; a prompt longer than this is refused.
const MAX_REQUEST_BYTES: u64 = 1 << 20;
/// Connections served at once; more are answered `busy` rather than queued.
const MAX_CONNECTIONS: usize = 16;
/// How long the accept thread waits to write the `busy` answer to a connection
/// over [`MAX_CONNECTIONS`].
const BUSY_IO: Duration = Duration::from_millis(100);
/// How long a refused connection's request is read, on a thread of its own,
/// unless its caller hangs up first.
const BUSY_DRAIN: Duration = Duration::from_millis(300);
/// Refused connections drained at once. Past this many, a refused connection
/// is closed as soon as its `busy` answer is written.
const MAX_DRAINS: usize = 4;
/// How long a connection waits for the app to answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(90);
/// Socket read/write timeout, so a stalled peer can't hold a thread.
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// How often `wait` checks on the agent.
const WAIT_POLL: Duration = Duration::from_secs(1);
/// How long `new --prompt --wait-delivery` reads for its task to settle.
const DELIVERY_WAIT: Duration = Duration::from_secs(90);

const NOT_RUNNING: &str = "muxel isn't running, or outside control is off: open muxel and \
     turn on Settings > Outside control > \"Allow outside tools to control muxel\". (If it is \
     running, this command may see a different home directory than muxel does: set \
     MUXEL_CONTROL to the path of muxel's control.json.)";

/// A request on its way to the app, with where its reply goes.
pub struct Incoming {
    /// The app and the worker's timeout each get one attempt to take this
    /// request. Only the first may act on it.
    pub dispatch_claimed: Arc<AtomicBool>,
    pub command: Command,
    pub caller_instance_id: Option<Uuid>,
    pub task_launch_hash: Option<control::TaskLaunchHash>,
    pub reply: mpsc::Sender<Response>,
    /// Closes when the connection worker finishes writing the reply.
    pub written: Option<async_channel::Receiver<()>>,
}

/// The listener for outside control and local task panes.
/// Dropping it stops accepting and removes its endpoint file.
pub struct Server {
    stop: Arc<AtomicBool>,
    port: u16,
    path: PathBuf,
    token: String,
    /// The open workspace this endpoint is also published for, and that file.
    workspace: Option<(Uuid, PathBuf)>,
}

impl Server {
    /// Listen on a random loopback port, publish it in the endpoint file, and hand
    /// each authorized request to `tx`.
    pub fn start(tx: async_channel::Sender<Incoming>) -> Result<Self> {
        let dir = muxel_store::data_dir().context("no data directory")?;
        Self::start_in(&dir, tx)
    }

    /// [`Self::start`], publishing the endpoint file in `dir`.
    fn start_in(dir: &Path, tx: async_channel::Sender<Incoming>) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("opening a loopback port")?;
        let port = listener.local_addr()?.port();
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let path = dir.join(control::ENDPOINT_FILE);
        write_endpoint(
            &path,
            &Endpoint {
                version: PROTOCOL_VERSION,
                port,
                token: token.clone(),
                pid: std::process::id(),
                exe: Some(exe_path()),
            },
        )
        .with_context(|| format!("writing {}", path.display()))?;

        let stop = Arc::new(AtomicBool::new(false));
        let accept_stop = stop.clone();
        let accept_token = token.clone();
        std::thread::Builder::new()
            .name("muxel-control".into())
            .spawn(move || {
                accept(
                    &listener,
                    &accept_stop,
                    &Places::new(MAX_CONNECTIONS, MAX_DRAINS),
                    move |stream| {
                        serve(
                            stream,
                            &accept_token,
                            &tx,
                            #[cfg(all(test, windows))]
                            || {},
                        )
                    },
                    |stream| drain_request(&stream, BUSY_DRAIN),
                );
            })
            .context("starting the control thread")?;
        Ok(Self {
            stop,
            port,
            path,
            token,
            workspace: None,
        })
    }

    /// Publish this endpoint in workspace `id`'s folder too (withdrawing it from
    /// the previous one), so `ctl` from that workspace's panes finds this window
    /// when other windows run. Cheap when nothing changed; called every tick.
    pub fn set_workspace(&mut self, id: Option<Uuid>) {
        if self.workspace.as_ref().map(|(current, _)| *current) == id {
            return;
        }
        self.withdraw_workspace();
        let Some(id) = id else { return };
        let Some(path) = workspace_endpoint_path(&self.path, id) else {
            return;
        };
        let endpoint = Endpoint {
            version: PROTOCOL_VERSION,
            port: self.port,
            token: self.token.clone(),
            pid: std::process::id(),
            exe: Some(exe_path()),
        };
        // The workspace's folder exists while its lock is held.
        if let Err(error) = write_endpoint(&path, &endpoint) {
            log::warn!("couldn't write {}: {error:#}", path.display());
        }
        // Remembered even on failure, so a broken folder isn't retried every tick.
        self.workspace = Some((id, path));
    }

    fn withdraw_workspace(&mut self) {
        if let Some((_, path)) = self.workspace.take()
            && read_endpoint(&path).is_some_and(|e| e.token == self.token)
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Where the endpoint for workspace `id` goes, beside the main endpoint file.
fn workspace_endpoint_path(main: &Path, id: Uuid) -> Option<PathBuf> {
    Some(
        main.parent()?
            .join("workspaces")
            .join(id.to_string())
            .join(control::ENDPOINT_FILE),
    )
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake the accept loop so it notices `stop`.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_millis(200),
        );
        // Another muxel may have published its own endpoint since; leave that one.
        if read_endpoint(&self.path).is_some_and(|e| e.token == self.token) {
            let _ = std::fs::remove_file(&self.path);
        }
        self.withdraw_workspace();
    }
}

/// The accept loop's places: connections being served and refused ones being
/// drained, each against its limit.
struct Places {
    serving: Arc<AtomicUsize>,
    max_serving: usize,
    draining: Arc<AtomicUsize>,
    max_draining: usize,
}

impl Places {
    fn new(max_serving: usize, max_draining: usize) -> Self {
        Self {
            serving: Arc::default(),
            max_serving,
            draining: Arc::default(),
            max_draining,
        }
    }
}

/// Serve each connection on a thread of its own, or answer it `busy` when
/// every serving place is taken. A refused connection's request is drained on
/// another thread, so the loop accepts again at once and a place that opens
/// meanwhile goes to the next connection. With every drain place taken too, a
/// refused connection is closed once its answer is written.
fn accept(
    listener: &TcpListener,
    stop: &AtomicBool,
    places: &Places,
    serve: impl Fn(TcpStream) + Clone + Send + 'static,
    drain: impl Fn(TcpStream) + Clone + Send + 'static,
) {
    for stream in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(stream) = stream else { continue };
        if places.serving.load(Ordering::Relaxed) >= places.max_serving {
            if write_busy(&stream) && places.draining.load(Ordering::Relaxed) < places.max_draining
            {
                let drain = drain.clone();
                spawn_in_slot(&places.draining, "muxel-control-drain", move || {
                    drain(stream)
                });
            }
            continue;
        }
        let serve = serve.clone();
        spawn_in_slot(&places.serving, "muxel-control-conn", move || serve(stream));
    }
}

/// A place held by a connection being served or drained. Dropping it gives
/// the place back, so a connection whose thread panics doesn't keep its
/// place: enough kept places would answer every later request `busy`.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(active: &Arc<AtomicUsize>) -> Self {
        active.fetch_add(1, Ordering::Relaxed);
        Self(active.clone())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Run `work` on its own thread in one of `active`'s places. The place goes
/// back when the thread ends, however it ends, or at once if the thread can't
/// start (the closure holding it is dropped then).
fn spawn_in_slot(active: &Arc<AtomicUsize>, name: &str, work: impl FnOnce() + Send + 'static) {
    let slot = Slot::take(active);
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _slot = slot;
            work();
        });
}

/// Answer one connection: one request line in, one response line out.
pub(crate) fn serve(
    stream: TcpStream,
    token: &str,
    tx: &async_channel::Sender<Incoming>,
    #[cfg(all(test, windows))] before_reply: impl FnOnce(),
) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut finished = None;
    let response = match read_request(&stream, token) {
        Ok(request) => {
            let written = matches!(
                request.command,
                Command::Send { .. } | Command::Keys { .. } | Command::Answer { .. }
            )
            .then(|| {
                let (completion, written) = async_channel::bounded(1);
                finished = Some(completion);
                written
            });
            dispatch(request, tx, written)
        }
        Err(error) => Response::err(error),
    };
    let mut line = serde_json::to_string(&response)
        .unwrap_or_else(|_| r#"{"ok":false,"error":"unencodable reply"}"#.to_string());
    line.push('\n');
    #[cfg(all(test, windows))]
    before_reply();
    let _ = (&stream).write_all(line.as_bytes());
    drop(finished);
}

/// Answer a connection over [`MAX_CONNECTIONS`] `busy` without reading its
/// request, so its caller knows nothing was done; false if the answer couldn't
/// be written.
fn write_busy(stream: &TcpStream) -> bool {
    let _ = stream.set_write_timeout(Some(BUSY_IO));
    let busy = control::Error::new(
        ErrorCode::Busy,
        format!(
            "muxel is already serving {MAX_CONNECTIONS} ctl connections and read nothing of \
             this one, so nothing was done: try again shortly"
        ),
    );
    let mut line = serde_json::to_string(&Response::err(busy))
        .expect("control errors have a JSON representation");
    line.push('\n');
    let mut stream = stream;
    if stream.write_all(line.as_bytes()).is_err() {
        return false;
    }
    let _ = stream.shutdown(std::net::Shutdown::Write);
    true
}

/// Read and drop a refused connection's request for up to `drain`, or until
/// its caller hangs up: closing a socket with input unread resets the
/// connection, and a TCP stack may discard an answer its caller hasn't read
/// yet when the reset arrives.
fn drain_request(stream: &TcpStream, drain: Duration) {
    // A pause doesn't end the drain: a caller slowed by a loaded machine, as
    // it may well be when muxel is this busy, can send its request late.
    let deadline = Instant::now() + drain;
    let mut sink = [0u8; 4096];
    let mut stream = stream;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match stream.read(&mut sink) {
            // The caller hung up.
            Ok(0) => break,
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
}

/// Read a connection's request. One without `token`, or that asks for anything
/// this muxel doesn't know, is refused here and never reaches the app.
fn read_request(stream: &TcpStream, token: &str) -> Result<Request, control::Error> {
    let mut line = String::new();
    BufReader::new(stream.take(MAX_REQUEST_BYTES))
        .read_line(&mut line)
        .map_err(|e| format!("reading the request: {e}"))?;
    control::read_request(&line, |sent| same_secret(sent.as_bytes(), token.as_bytes()))
}

fn dispatch(
    request: Request,
    tx: &async_channel::Sender<Incoming>,
    written: Option<async_channel::Receiver<()>>,
) -> Response {
    dispatch_with_wait(request, tx, written, |answer| {
        answer.recv_timeout(REPLY_TIMEOUT)
    })
}

/// Hand a request [`read_request`] accepted to the app and wait for its answer.
pub(crate) fn dispatch_with_wait(
    request: Request,
    tx: &async_channel::Sender<Incoming>,
    written: Option<async_channel::Receiver<()>>,
    wait: impl FnOnce(mpsc::Receiver<Response>) -> Result<Response, mpsc::RecvTimeoutError>,
) -> Response {
    let status_poll = matches!(&request.command, Command::NewStatus { .. });
    let (reply, answer) = mpsc::channel();
    let dispatch_claimed = Arc::new(AtomicBool::new(false));
    let incoming = Incoming {
        dispatch_claimed: dispatch_claimed.clone(),
        task_launch_hash: request
            .task_launch_token
            .filter(|_| request.command.is_task())
            .as_ref()
            .map(task_launch_hash),
        command: request.command,
        caller_instance_id: request.caller_instance_id,
        reply,
        written,
    };
    // The app uses an unbounded channel. Never wait for queue space before
    // starting the reply timeout, even with a bounded sender.
    if let Err(error) = tx.try_send(incoming) {
        let message = if error.is_closed() {
            "muxel is shutting down"
        } else {
            "muxel couldn't queue the request"
        };
        return Response::err(if status_poll {
            control::Error::new(ErrorCode::HostUnavailable, message)
        } else {
            message.into()
        });
    }
    match wait(answer) {
        Ok(response) => response,
        Err(mpsc::RecvTimeoutError::Timeout) if !dispatch_claimed.swap(true, Ordering::AcqRel) => {
            let (reason, message) = if status_poll {
                (
                    "poll_expired_before_start",
                    "the status poll expired before it started. Check the same creation \
                     with `new-status`",
                )
            } else {
                (
                    "expired_before_start",
                    "muxel timed out before starting this request. It cannot run later. \
                     Check the target before trying again",
                )
            };
            Response::err(
                control::Error::new(ErrorCode::HostUnavailable, message).with_reason(reason),
            )
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Response::err(uncertain_reply(
            status_poll,
            "reply_timeout",
            "muxel took the request but didn't answer in time",
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Response::err(uncertain_reply(
            status_poll,
            "reply_disconnected",
            "muxel closed the reply channel without answering",
        )),
    }
}

/// Allow automatic retries of read-only approval polls. A coded refusal on a
/// mutation would tell older callers that nothing happened.
fn uncertain_reply(status_poll: bool, reason: &str, message: &str) -> control::Error {
    if status_poll {
        control::Error::new(ErrorCode::HostUnavailable, message)
    } else {
        control::Error::from(format!(
            "{message}. The request may still take effect. Inspect the target before repeating it"
        ))
    }
    .with_reason(reason)
}

/// Compare secrets without leaking, through timing, how much of a guess was right.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) fn task_launch_hash(token: &control::TaskLaunchToken) -> control::TaskLaunchHash {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(token.0.as_bytes()).into()
}

/// Write the endpoint file atomically. Unix creates mode 0600; Windows inherits
/// the parent ACL, so the user data directory must be private to the intended
/// account.
fn write_endpoint(path: &Path, endpoint: &Endpoint) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(serde_json::to_string(endpoint)?.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_endpoint(path: &Path) -> Option<Endpoint> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

// --- The client: `muxel ctl …` -------------------------------------------------

/// Run `muxel ctl <args>` against the running app, print the result as JSON, and
/// return the process exit code: 0 on success, 1 for a request failure (including
/// no running muxel), 2 for an invalid command line or stdin.
pub fn run_cli(args: &[String]) -> i32 {
    let command = match control::parse_cli(args) {
        Ok(command) => command,
        Err(error) => return fail(error.into(), 2, Task::None),
    };
    let mut task = task_of(&command);
    let result = match command {
        CliCommand::Help(command) => {
            emit(
                command
                    .as_deref()
                    .and_then(control::command_help)
                    .unwrap_or(control::USAGE),
            );
            return 0;
        }
        CliCommand::Skill => {
            emit(control::skill(&exe_path()).trim_end());
            return 0;
        }
        CliCommand::Request(Command::Send {
            agent,
            text,
            force,
            launch_id,
            session_id,
        }) if text == "-" => {
            let mut text = String::new();
            match std::io::stdin().read_to_string(&mut text) {
                Ok(_) if !text.trim().is_empty() => request(Command::Send {
                    agent,
                    text: text.trim_end_matches(['\r', '\n']).to_string(),
                    force,
                    launch_id,
                    session_id,
                }),
                Ok(_) => {
                    return fail(
                        "`send AGENT -` read no text from stdin".into(),
                        2,
                        Task::None,
                    );
                }
                Err(e) => return fail(format!("reading stdin: {e}").into(), 2, Task::None),
            }
        }
        CliCommand::Request(Command::New {
            project,
            mut options,
        }) => {
            if let Err(error) = read_new_texts(&mut options, &mut std::io::stdin()) {
                return fail(error.into(), 2, Task::None);
            }
            options.requesting_pane = std::env::var(control::INSTANCE_ID_ENV)
                .ok()
                .and_then(|id| id.parse().ok());
            create(project, options, &mut task, request, || {
                std::thread::sleep(WAIT_POLL)
            })
        }
        CliCommand::Request(command) => request(command),
        CliCommand::Wait {
            agent,
            timeout_secs,
            full,
            turn,
        } => wait(&agent, Duration::from_secs(timeout_secs), full, turn),
    };
    match result {
        Ok(value) => {
            let value = with_host(value);
            emit(&serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()));
            0
        }
        Err(error) => fail(error, 1, task),
    }
}

/// Fill in the texts `new` was told to read from stdin or a file. Both are read
/// here, so a relative path is the caller's and muxel is sent only the text.
fn read_new_texts(
    options: &mut control::NewOptions,
    stdin: &mut impl std::io::Read,
) -> Result<(), String> {
    for (flag, option) in [
        ("--prompt", &mut options.prompt),
        ("--system-prompt", &mut options.system_prompt),
    ] {
        if option.as_deref() != Some("-") {
            continue;
        }
        let mut text = String::new();
        stdin
            .read_to_string(&mut text)
            .map_err(|error| format!("reading stdin: {error}"))?;
        if text.trim().is_empty() {
            return Err(format!("`new {flag} -` read no text from stdin"));
        }
        *option = Some(text.trim_end_matches(['\r', '\n']).to_string());
    }
    if let Some(path) = options.system_prompt_file.take() {
        // Bound the read before UTF-8 decoding so a huge file cannot exhaust
        // memory while still accepting pipes and process substitutions.
        const MAX_FILE_BYTES: u64 = 1 << 20;
        let file = std::fs::File::open(&path)
            .map_err(|error| format!("reading {} as UTF-8: {error}", path.display()))?;
        let mut bytes = Vec::new();
        std::io::Read::take(file, MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("reading {} as UTF-8: {error}", path.display()))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(format!(
                "{} is larger than 1 MiB (--system-prompt is limited to {} characters)",
                path.display(),
                control::MAX_PROMPT_CHARS
            ));
        }
        let text = String::from_utf8(bytes)
            .map_err(|error| format!("reading {} as UTF-8: {error}", path.display()))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if text.trim().is_empty() {
            return Err(format!("{} has no text in it", path.display()));
        }
        options.system_prompt = Some(text.to_string());
    }
    options.validate()
}

/// Where a failed command stood with the task (prompt text) it carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Task {
    /// It carried none, so its failure reports no outcome.
    None,
    /// No request carrying it was admitted.
    Unsent,
    /// muxel admitted a creation carrying it, which can still deliver it.
    Admitted,
}

/// `send` and `new --prompt` carry a task; nothing else does.
fn task_of(command: &CliCommand) -> Task {
    match command {
        CliCommand::Request(Command::Send { .. }) => Task::Unsent,
        CliCommand::Request(Command::New { options, .. }) if options.prompt.is_some() => {
            Task::Unsent
        }
        _ => Task::None,
    }
}

/// `new`: ask for the pane, wait out its approval and, with `--prompt`, read
/// where its task stands. `task` becomes [`Task::Admitted`] once muxel has taken
/// a request carrying one. By default that read is a single one: the reply
/// comes once the pane exists, with the task delivered, refused or still
/// pending. `--wait-delivery` keeps reading until the task settles, for up to
/// [`DELIVERY_WAIT`].
fn create(
    project: String,
    options: control::NewOptions,
    task: &mut Task,
    mut request: impl FnMut(Command) -> Result<Value, control::Error>,
    mut pause: impl FnMut(),
) -> Result<Value, control::Error> {
    let no_wait = options.no_wait;
    let wait = if options.wait_delivery {
        DELIVERY_WAIT
    } else {
        Duration::ZERO
    };
    let has_prompt = options.prompt.is_some();
    let mut value = request(Command::New { project, options })?;
    if has_prompt {
        *task = Task::Admitted;
    }
    if no_wait {
        if has_prompt && value["pending"].as_bool() == Some(true) {
            value["outcome"] = Value::Null;
            value["prompt_pending"] = json!(true);
            value["next"] = value["request_id"]
                .as_str()
                .map(|id| json!(format!("muxel ctl new-status {id}")))
                .unwrap_or(Value::Null);
        }
        return Ok(value);
    }
    let created = wait_creation_with(
        value,
        |request_id| request(Command::NewStatus { request_id }),
        &mut pause,
    )?;
    if !has_prompt {
        return Ok(created);
    }
    wait_prompt_delivery_with(
        created,
        wait,
        |agent| {
            request(Command::Status {
                agent: Some(agent.to_owned()),
            })
        },
        pause,
    )
}

/// Attach Windows GUI builds to the invoking shell's console so ctl can print.
/// Preserve inherited redirection and avoid sharing the shell's keyboard input.
/// If there is no parent console, or this process already has one, do nothing.
#[cfg(windows)]
pub fn attach_parent_console() {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE, SetStdHandle,
    };
    // SAFETY: plain Win32 calls; the handles put back are the ones this process
    // was started with.
    unsafe {
        let started = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .map(|id| (id, GetStdHandle(id).ok()));
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        // AttachConsole replaces redirected handles too. Restore them, and leave
        // absent stdin absent: the shell may already be reading its next prompt.
        for (id, handle) in started {
            match handle {
                Some(handle) => {
                    let _ = SetStdHandle(id, handle);
                }
                None if id == STD_INPUT_HANDLE => {
                    let _ = SetStdHandle(id, HANDLE(0));
                }
                None => {}
            }
        }
    }
}

fn fail(error: control::Error, status: i32, task: Task) -> i32 {
    emit(&failure_body(error, task).to_string());
    status
}

/// A failed command's reply. One that carried a task adds the task's `outcome`:
/// `not_delivered` only for a coded refusal before any input, and otherwise
/// `unconfirmed`, since the task may have gone in or, for an admitted creation,
/// may still go in once it's approved.
pub(crate) fn failure_body(error: control::Error, task: Task) -> Value {
    let refused = error.pasted != Some(true)
        && match (task, error.code) {
            (_, None) => false,
            // A lost or refused poll says nothing of the creation it was asking after.
            (
                Task::Admitted,
                Some(ErrorCode::HostUnavailable | ErrorCode::StaleEndpoint | ErrorCode::Busy),
            ) => false,
            (_, Some(_)) => true,
        };
    let mut reply = serde_json::to_value(control::Response::err(error))
        .expect("control errors have a JSON representation");
    if task != Task::None {
        reply["outcome"] = json!(if refused {
            control::PromptOutcome::NotDelivered
        } else {
            control::PromptOutcome::Unconfirmed
        });
        reply["next"] = json!("muxel ctl panes");
    }
    with_host(reply)
}

/// Print one reply. A reader that stops early (`muxel ctl panes | head`, `grep
/// -q`) closes the pipe; that's its business, not a crash — so write errors are
/// ignored where `println!` would panic.
fn emit(text: &str) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}").and_then(|()| out.flush());
}

/// `value` with `host` — the computer whose muxel answered — first, so an agent
/// driving muxel on several computers can tell which one it is talking to. The
/// app is always on this computer: it only listens on loopback.
fn with_host(value: Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut out = serde_json::Map::new();
            out.insert("host".into(), json!(local_hostname()));
            out.extend(fields);
            Value::Object(out)
        }
        other => json!({ "host": local_hostname(), "result": other }),
    }
}

/// This computer's name, as `hostname` prints it.
pub fn local_hostname() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        #[cfg(unix)]
        {
            let mut buf = [0u8; 256];
            // SAFETY: the buffer is valid for its length; gethostname writes at most
            // that many bytes and we stop at the first NUL (or the end).
            let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if ok && end > 0 {
                return String::from_utf8_lossy(&buf[..end]).into_owned();
            }
        }
        std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "unknown".to_string())
    })
}

/// The binary a skill should tell an agent to run: this one — `/usr/bin/muxel`
/// from a .deb or .rpm, wherever a tarball put it — or, when running from an
/// AppImage, the `.AppImage` file itself rather than its short-lived mount.
pub fn exe_path() -> String {
    crate::update::running_appimage()
        .or_else(|| std::env::current_exe().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "muxel".to_string())
}

/// Names the running app's endpoint file, for a `muxel ctl` whose environment
/// gives it a different home or `XDG_DATA_HOME` than the app has.
/// Without an isolated root it overrides the platform endpoint. With a root it
/// must name that root's endpoint; GUI runs clear it before starting panes.
pub const CONTROL_ENV: &str = "MUXEL_CONTROL";

/// An isolated root never routes control to a foreign endpoint.
fn endpoint_path() -> Result<Option<PathBuf>, String> {
    let default = muxel_store::data_dir().map(|dir| dir.join(control::ENDPOINT_FILE));
    let supplied = std::env::var_os(CONTROL_ENV)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let isolated =
        std::env::var_os(muxel_store::USER_DATA_DIR_ENV).is_some_and(|root| !root.is_empty());
    let (default, supplied) = if isolated {
        (
            default.map(normalize_endpoint_path),
            supplied.map(normalize_endpoint_path),
        )
    } else {
        (default, supplied)
    };
    muxel_core::isolated_root::select_control_endpoint(default, isolated, supplied)
        .map_err(|error| error.to_string())
}

fn normalize_endpoint_path(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path)
        .or_else(|_| std::path::absolute(&path))
        .unwrap_or(path)
}

/// Whether the muxel that wrote the endpoint file is still running. A killed app
/// leaves its file behind; its port may since belong to something else, which
/// must not be sent the token or a prompt.
fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // Signal 0 checks existence only. EPERM means it exists as another user.
        let signalled = unsafe { libc::kill(pid, 0) } == 0;
        signalled || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            WaitForSingleObject,
        };
        // SAFETY: plain Win32 calls on a handle this function opens and closes.
        unsafe {
            // Fail closed if either right is denied; synchronize access alone
            // can be granted to unrelated processes. This is a liveness check,
            // not proof of identity: an accessible reused PID can still pass.
            let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
            let Ok(process) = OpenProcess(access, false, pid) else {
                return false;
            };
            // Retained handles can keep exited processes open. Waiting avoids
            // confusing a real exit code of 259 with STILL_ACTIVE.
            let running = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
            let _ = CloseHandle(process);
            running
        }
    }
}

/// One request to the running app. For mutations, only failures before sending
/// are known to have done nothing. Read-only creation status can safely retry a
/// transport failure after sending as well.
fn request(mut command: Command) -> Result<Value, control::Error> {
    if let Command::Theme {
        request: control::ThemeRequest::Follow(control::ThemeChoice::File { path, .. }),
    } = &mut command
    {
        // Relative to the hook. Keep a symlink that the desktop may retarget.
        *path = std::path::absolute(&*path).map_err(|e| format!("resolving theme path: {e}"))?;
    }
    let path = endpoint_path()?
        .ok_or_else(|| control::Error::new(ErrorCode::HostUnavailable, "no data directory"))?;
    // Chosen once per `ctl` run, so `wait`'s repeated checks stay on one window.
    static CHOSEN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let path = CHOSEN.get_or_init(|| {
        let caller = std::env::var(control::INSTANCE_ID_ENV)
            .ok()
            .and_then(|id| id.parse().ok());
        choose_endpoint(&path, caller)
    });
    request_at(path, command)
}

/// Which window's endpoint a request goes to, given the main endpoint file and
/// the calling pane. A pane's request goes to the window holding the workspace
/// that pane belongs to. Otherwise it goes to the main file's window while that
/// runs with a workspace open, and failing that to the window that published
/// most recently. So neither a new window still on the workspace selector nor
/// closing the window that wrote the main file cuts the other windows off.
fn choose_endpoint(main: &Path, caller: Option<Uuid>) -> PathBuf {
    let Some(dir) = main.parent().map(|dir| dir.join("workspaces")) else {
        return main.to_path_buf();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return main.to_path_buf();
    };
    let live: Vec<(PathBuf, Endpoint, std::time::SystemTime)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path().join(control::ENDPOINT_FILE);
            let endpoint = read_endpoint(&path)?;
            let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
            process_alive(endpoint.pid).then_some((path, endpoint, modified))
        })
        .collect();
    let main_endpoint = read_endpoint(main).filter(|e| process_alive(e.pid));
    // One window (or only the main one) running: nothing to choose between.
    if live.iter().all(|(_, endpoint, _)| {
        main_endpoint
            .as_ref()
            .is_some_and(|main| main.token == endpoint.token)
    }) {
        return main.to_path_buf();
    }
    if let Some(caller) = caller {
        let owner = live.iter().find(|(path, _, _)| {
            path.parent()
                .map(|ws| ws.join("workspace.json"))
                .and_then(|doc| muxel_store::load_workspace_from(&doc))
                .is_some_and(|ws| ws.instances.iter().any(|i| i.id == caller))
        });
        if let Some((path, _, _)) = owner {
            return path.clone();
        }
    }
    let main_has_workspace = main_endpoint.as_ref().is_some_and(|main| {
        live.iter()
            .any(|(_, endpoint, _)| endpoint.token == main.token)
    });
    if main_has_workspace {
        return main.to_path_buf();
    }
    live.into_iter()
        .max_by_key(|(_, _, modified)| *modified)
        .map_or_else(|| main.to_path_buf(), |(path, _, _)| path)
}

/// Poll a pending creation until muxel answers it. Each poll owns a fresh
/// socket; approvals never occupy a connection slot.
fn wait_creation_with(
    value: Value,
    mut status: impl FnMut(Uuid) -> Result<Value, control::Error>,
    mut pause: impl FnMut(),
) -> Result<Value, control::Error> {
    if value["pending"].as_bool() != Some(true) {
        return Ok(value);
    }
    let request_id = value["request_id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .ok_or("muxel returned an invalid creation request id")?;
    let mut retries = 0;
    loop {
        pause();
        match status(request_id) {
            Ok(value) if value["pending"].as_bool() != Some(true) => return Ok(value),
            Ok(_) => retries = 0,
            Err(error)
                if matches!(
                    error.code,
                    Some(ErrorCode::HostUnavailable | ErrorCode::StaleEndpoint | ErrorCode::Busy)
                ) =>
            {
                if retries < 3 {
                    retries += 1;
                } else {
                    return Err(creation_poll_error(error, request_id));
                }
            }
            // A muxel that doesn't take the poll says nothing of the creation.
            Err(error) if matches!(error.code, None | Some(ErrorCode::UnsupportedRequest)) => {
                return Err(creation_poll_error(error, request_id));
            }
            Err(error) => return Err(error),
        }
    }
}

/// Read-only polls of the created UUID until its task settles or `wait` is up,
/// whichever comes first; at least one. A task still pending then is reported
/// as pending, with `status` as the next read. Creation and text are never
/// reissued.
fn wait_prompt_delivery_with(
    mut created: Value,
    wait: Duration,
    mut status: impl FnMut(&str) -> Result<Value, control::Error>,
    mut pause: impl FnMut(),
) -> Result<Value, control::Error> {
    let agent = created["uuid"]
        .as_str()
        .ok_or("muxel returned a creation without its pane UUID")?
        .to_owned();
    let started = Instant::now();
    let mut unavailable = 0;
    loop {
        match status(&agent) {
            Ok(info) => {
                unavailable = 0;
                if let Some(error) = info.get("startup_error") {
                    created["startup_error"] = error.clone();
                }
                let Some(value) = info.get("prompt_delivery") else {
                    let mut delivery =
                        control::PromptDelivery::new(&agent, control::PromptOutcome::Unconfirmed);
                    delivery.submission_confirmed = None;
                    delivery.apply(&mut created);
                    return Ok(created);
                };
                let delivery: control::PromptDelivery = serde_json::from_value(value.clone())
                    .map_err(|error| format!("invalid startup receipt: {error}; inspect `muxel ctl screen {agent}` before more input"))?;
                if !delivery.prompt_pending || started.elapsed() >= wait {
                    delivery.apply(&mut created);
                    return Ok(created);
                }
            }
            Err(error) => {
                unavailable += 1;
                if unavailable > 3 {
                    created["startup_error"] =
                        json!(format!("Could not observe the startup task: {error}"));
                    let mut delivery =
                        control::PromptDelivery::new(&agent, control::PromptOutcome::Unconfirmed);
                    delivery.next = Some(format!("muxel ctl status {agent}"));
                    delivery.apply(&mut created);
                    return Ok(created);
                }
            }
        }
        pause();
    }
}

/// What a failed check on creation `request_id` tells the caller.
fn creation_poll_error(mut error: control::Error, request_id: Uuid) -> control::Error {
    let query = format!("ctl new-status {request_id}");
    // Its own code and words say nothing was done, and here that would read as
    // the creation being refused. This program's check would be refused again.
    let next = if error.code == Some(ErrorCode::UnsupportedRequest) {
        error = "the running muxel didn't take the status check, so whether this creation went \
                 through is unknown"
            .into();
        format!(
            "query this creation with the running muxel's own program, the `exe` in its control file: `EXE {query}`"
        )
    } else {
        format!("query this creation with `muxel {query}` when the host is available")
    };
    error.message = format!(
        "{}; {next}; do not repeat `new` because the original request may still be waiting",
        error.message,
    );
    error
}

/// [`request`] to the muxel whose endpoint file is `path`.
fn request_at(path: &Path, command: Command) -> Result<Value, control::Error> {
    let status_poll = matches!(&command, Command::NewStatus { .. });
    let transport_error =
        |message: String| uncertain_reply(status_poll, "transport_error", &message);
    let unavailable = |message| control::Error::new(ErrorCode::HostUnavailable, message);
    let endpoint = read_endpoint(path).ok_or_else(|| unavailable(NOT_RUNNING))?;
    if !process_alive(endpoint.pid) {
        return Err(control::Error::new(ErrorCode::StaleEndpoint, NOT_RUNNING));
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|_| unavailable(NOT_RUNNING))?;
    let _ = stream.set_read_timeout(Some(REPLY_TIMEOUT + IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut line = serde_json::to_string(&Request {
        version: control::request_version(&command),
        token: endpoint.token,
        caller_instance_id: std::env::var(control::INSTANCE_ID_ENV)
            .ok()
            .and_then(|id| id.parse().ok()),
        task_launch_token: command
            .is_task()
            .then(|| std::env::var(control::TASK_LAUNCH_TOKEN_ENV).ok())
            .flatten()
            .map(control::TaskLaunchToken),
        command,
    })
    .map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| transport_error(format!("sending to muxel: {e}")))?;
    drop(line);
    let mut reply = String::new();
    BufReader::new(&stream)
        .read_line(&mut reply)
        .map_err(|e| transport_error(format!("reading muxel's reply: {e}")))?;
    if reply.trim().is_empty() {
        return Err(transport_error(
            "muxel closed the connection without a reply".into(),
        ));
    }
    let response: Response = serde_json::from_str(&reply)
        .map_err(|e| transport_error(format!("unreadable reply from muxel: {e}")))?;
    response.into_result()
}

/// `wait`: check on the agent until its turn ends (it finishes, blocks on a
/// question or exits) or `timeout` passes, then show it.
fn wait(agent: &str, timeout: Duration, full: bool, turn: bool) -> Result<Value, control::Error> {
    let started = Instant::now();
    // Pin the agent by uuid: its name follows its title, which can change mid-turn.
    let mut target = agent.to_string();
    let mut background: Value;
    let mut seen_turn = false;
    let outcome = loop {
        let info = request(Command::Status {
            agent: Some(target.clone()),
        })?;
        if let Some(uuid) = info["uuid"].as_str() {
            target = uuid.to_string();
        }
        let Ok(state) = serde_json::from_value::<AgentState>(info["status"].clone()) else {
            return Err(format!("'{agent}' is not a terminal pane").into());
        };
        background = info["background"].clone();
        if let Some(outcome) = wait_poll(&info, state, turn, &mut seen_turn) {
            break outcome;
        }
        if started.elapsed() >= timeout {
            break WaitOutcome::TimedOut;
        }
        std::thread::sleep(WAIT_POLL);
    };
    let mut shown = request(Command::Show {
        agent: target,
        full,
    })?;
    shown["wait"] = json!({
        "outcome": outcome,
        "waited_secs": started.elapsed().as_secs(),
    });
    if !background.is_null() {
        shown["wait"]["background"] = background;
    }
    Ok(shown)
}

/// What one of `wait`'s status replies (`info`, the pane in `state`) settles,
/// or `None` to keep waiting. A startup task that failed ends the wait, except
/// one that went in without a receipt (`prompt_delivery.outcome` `unconfirmed`
/// with `enter_admitted` or `launched_with_task`) once this wait has seen the pane
/// working or blocked beside the failure (`seen_turn`): that turn may be the
/// task, so the wait follows it. A turn seen while the task was pending
/// doesn't count, since it didn't confirm the task, and one seen before a restart
/// stops counting, since that agent is gone. The client can't date the
/// failure, so a turn it follows may be another one (the reply still carries
/// `startup_error`), and a pane idle when the wait sees the failure still
/// reads `submission_failed`.
fn wait_poll(
    info: &Value,
    state: AgentState,
    turn: bool,
    seen_turn: &mut bool,
) -> Option<WaitOutcome> {
    let delivery = &info["prompt_delivery"];
    // The agent holds its task behind a card that only a person answers.
    if delivery["prompt_pending"] == true && delivery["blocked_by"].is_string() {
        return Some(WaitOutcome::Blocked);
    }
    if info["startup_error"].is_string() {
        let went_in = delivery["outcome"] == "unconfirmed"
            && (delivery["enter_admitted"] == true || delivery["launched_with_task"] == true);
        *seen_turn |= went_in && matches!(state, AgentState::Working | AgentState::Blocked);
        if !(went_in && *seen_turn) {
            return Some(WaitOutcome::SubmissionFailed);
        }
    }
    if turn && info["turn_over"].as_bool().unwrap_or(false) {
        return Some(WaitOutcome::Finished);
    }
    control::wait_outcome(
        Some(state),
        info["awaiting_reply"].as_bool().unwrap_or(false),
    )
}

#[cfg(test)]
mod request_tests;

#[cfg(test)]
mod tests {
    use super::{
        BUSY_IO, DELIVERY_WAIT, MAX_CONNECTIONS, Places, Server, Task, accept, choose_endpoint,
        create, dispatch, drain_request, failure_body, process_alive, read_endpoint, request_at,
        same_secret, spawn_in_slot, task_of, wait_creation_with, wait_poll,
        wait_prompt_delivery_with, write_busy, write_endpoint,
    };
    use muxel_core::control::{
        self, CliCommand, Command, Endpoint, ErrorCode, PROTOCOL_VERSION, Response,
    };
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::path::PathBuf;

    /// `muxel ctl new ARGS`, run against a muxel that answers each request
    /// with `answer`: the reply, or the failure as the CLI prints it.
    fn run_new(
        args: &[&str],
        mut answer: impl FnMut(Command) -> Result<serde_json::Value, control::Error>,
    ) -> Result<serde_json::Value, serde_json::Value> {
        let args: Vec<String> = ["new", "proj"]
            .iter()
            .chain(args)
            .map(|arg| arg.to_string())
            .collect();
        let CliCommand::Request(Command::New { project, options }) =
            control::parse_cli(&args).unwrap()
        else {
            panic!("not a new command");
        };
        let mut task = task_of(&control::parse_cli(&args).unwrap());
        create(project, options, &mut task, &mut answer, || {})
            .map_err(|error| failure_body(error, task))
    }

    /// The failure `muxel ctl ARGS` prints when its first request fails.
    fn first_request_failure(args: &[&str], error: control::Error) -> serde_json::Value {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        failure_body(error, task_of(&control::parse_cli(&args).unwrap()))
    }

    /// An agent launched with its task waits behind a folder-trust card for as
    /// long as nobody answers it. `wait` has to say so instead of waiting too,
    /// whatever state the pane is read as.
    #[test]
    fn wait_reports_a_task_held_behind_a_card() {
        use control::{StartupBlocker, StartupBlockerKind, StartupTurn};
        let turn = StartupTurn::default();
        let owner = turn.claim().unwrap();
        assert!(owner.argument_admitted());
        owner.argument_finished(Some(1));
        let poll = || {
            let info = serde_json::json!({
                "awaiting_reply": true,
                "startup_error": turn.startup_error(),
                "prompt_delivery": turn.delivery("abcd", false),
            });
            wait_poll(&info, control::AgentState::Idle, true, &mut false)
        };
        assert_eq!(poll(), None);
        owner.blocked(StartupBlocker {
            kind: StartupBlockerKind::FolderTrust,
            excerpt: "Trust this folder?".into(),
        });
        assert_eq!(poll(), Some(control::WaitOutcome::Blocked));
    }

    /// A startup task whose Enter went in without a receipt may be the turn the
    /// pane then runs: once `wait --turn` sees the pane working or blocked
    /// beside the failure, it waits for that turn rather than calling the task
    /// failed. A turn seen while the task was pending didn't confirm it, so it
    /// doesn't count; a pane idle at the failure, a paste whose Enter never went
    /// in, a task never typed and one lost with the agent launched with it still
    /// end the wait as `submission_failed`. The replies come from the host's own
    /// startup tracking.
    #[test]
    fn wait_follows_a_turn_an_unconfirmed_startup_task_may_have_started() {
        use control::WaitOutcome::{Blocked, Finished, SubmissionFailed};
        use control::{StartupFailure, StartupTurn};
        /// A startup task, as far as it got.
        #[derive(Clone, Copy, Debug)]
        enum Stage {
            /// Pasted and its Enter in, with no receipt yet.
            Pending,
            /// Failed after its Enter went in.
            Entered,
            /// Passed as a launch argument, and never confirmed.
            Launched,
            /// Passed as a launch argument to an agent that a restart replaced.
            Dropped,
            /// Failed after its Enter went in, and then the pane was restarted.
            Restarted,
            /// Failed after its paste, before an Enter.
            Pasted,
            /// Failed before anything was typed.
            NotTyped,
            /// Still to be typed when the pane was restarted.
            Withheld,
        }
        use Stage::{Dropped, Entered, Launched, NotTyped, Pasted, Pending, Restarted, Withheld};
        let reply = |state: &str, task: Stage| {
            let turn = StartupTurn::default();
            let owner = turn.claim().expect("a new task is unclaimed");
            if !matches!(task, NotTyped | Launched | Dropped | Withheld) {
                owner.record_paste(true);
            }
            if matches!(task, Pending | Entered | Restarted) {
                owner.enter_admitted(1);
            }
            match task {
                Pending => {}
                Entered => owner.fail(StartupFailure::NotAccepted),
                Launched => {
                    assert!(owner.argument_admitted());
                    owner.argument_finished(Some(1));
                    owner.fail(StartupFailure::ArgumentUnconfirmed);
                }
                Dropped => {
                    assert!(owner.argument_admitted());
                    owner.argument_finished(Some(1));
                    turn.cancel();
                }
                Restarted => {
                    owner.fail(StartupFailure::NotAccepted);
                    turn.retire();
                }
                Pasted | NotTyped => owner.fail(StartupFailure::NotReady),
                Withheld => turn.retire(),
            }
            serde_json::json!({
                "status": state,
                "awaiting_reply": false,
                "startup_error": turn.startup_error(),
                "prompt_delivery": turn.delivery("abcd", false),
            })
        };
        let wait = |polls: &[(&str, Stage)]| {
            let mut seen_turn = false;
            polls.iter().find_map(|&(state, task)| {
                let info = reply(state, task);
                let state = serde_json::from_value(info["status"].clone()).unwrap();
                wait_poll(&info, state, true, &mut seen_turn)
            })
        };
        let cases = [
            (
                &[
                    ("working", Entered),
                    ("working", Entered),
                    ("done", Entered),
                ][..],
                Some(Finished),
            ),
            (&[("working", Entered), ("idle", Entered)], Some(Finished)),
            (&[("working", Launched), ("idle", Launched)], Some(Finished)),
            (&[("idle", Launched)], Some(SubmissionFailed)),
            // Whatever the pane runs now is another agent's work.
            (&[("working", Dropped)], Some(SubmissionFailed)),
            (
                &[("working", Entered), ("idle", Restarted)],
                Some(SubmissionFailed),
            ),
            (&[("blocked", Entered)], Some(Blocked)),
            (&[("working", Entered)], None),
            (&[("idle", Entered)], Some(SubmissionFailed)),
            // Working while pending, then failed with the pane idle.
            (
                &[("working", Pending), ("idle", Entered)],
                Some(SubmissionFailed),
            ),
            (
                &[("working", Pasted), ("idle", Pasted)],
                Some(SubmissionFailed),
            ),
            (&[("working", NotTyped)], Some(SubmissionFailed)),
            (&[("idle", Withheld)], Some(SubmissionFailed)),
        ];
        let wrong: Vec<_> = cases
            .iter()
            .filter_map(|(polls, expected)| {
                let got = wait(polls);
                (got != *expected).then(|| format!("{polls:?}: {got:?}, not {expected:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn only_send_and_new_with_a_task_report_an_outcome() {
        let lost = || control::Error::new(ErrorCode::HostUnavailable, "no muxel");
        for args in [
            &["screen", "claude"][..],
            &["status", "claude"],
            &["wait", "claude"],
            &["panes"],
            &["keys", "claude", "enter"],
            &["new", "proj"],
        ] {
            let reply = first_request_failure(args, lost());
            assert!(reply.get("outcome").is_none(), "{args:?}: {reply}");
            assert!(reply.get("next").is_none(), "{args:?}: {reply}");
        }
        for args in [
            &["send", "claude", "hi"][..],
            &["new", "proj", "--prompt", "hi"],
        ] {
            let reply = first_request_failure(args, lost());
            assert_eq!(reply["outcome"], "not_delivered", "{args:?}");
            assert_eq!(reply["code"], "host_unavailable", "{args:?}");
        }
    }

    /// Both refusals of a pinned send share a code. Only the one whose text is in
    /// the agent's box may not read as undelivered.
    #[test]
    fn a_pinned_send_that_was_pasted_does_not_read_as_undelivered() {
        let send = &["send", "claude", "hi", "--session-id", "a"][..];
        let refused = control::check_session_id(Some("a"), Some("b")).unwrap_err();
        let withheld = control::left_conversation_after_paste("a");
        for (error, pasted, outcome) in [
            (refused, serde_json::Value::Null, "not_delivered"),
            (withheld, serde_json::json!(true), "unconfirmed"),
        ] {
            let reply = first_request_failure(send, error);
            assert_eq!(reply["code"], "session_mismatch", "{reply}");
            assert_eq!(reply["reason"], "conversation_changed", "{reply}");
            assert_eq!(reply["pasted"], pasted, "{reply}");
            assert_eq!(reply["outcome"], outcome, "{reply}");
        }
    }

    #[test]
    fn an_admitted_task_is_unconfirmed_when_muxel_stops_answering_its_poll() {
        let id = uuid::Uuid::new_v4();
        let creation = |poll: control::Error| {
            run_new(&["--prompt", "hi"], |command| match command {
                Command::New { .. } => Ok(serde_json::json!({"pending":true,"request_id":id})),
                _ => Err(poll.clone()),
            })
            .unwrap_err()
        };
        let lost = creation(control::Error::new(
            ErrorCode::HostUnavailable,
            "connection lost",
        ));
        assert_eq!(lost["outcome"], "unconfirmed", "{lost}");
        assert_eq!(lost["code"], "host_unavailable");
        let denied = creation(control::Error::new(ErrorCode::ApprovalDenied, "denied"));
        assert_eq!(denied["outcome"], "not_delivered", "{denied}");
        // A busy muxel refused the poll, not the creation.
        let busy = creation(control::Error::new(ErrorCode::Busy, "busy"));
        assert_eq!(busy["outcome"], "unconfirmed", "{busy}");
        assert_eq!(busy["code"], "busy");
    }

    /// The host refuses the check, not the creation, which may still be waiting
    /// or have opened its pane. Its own words, "nothing was done", would tell the
    /// caller to run `new` again.
    #[test]
    fn a_refused_check_on_a_creation_does_not_read_as_a_refused_creation() {
        let id = uuid::Uuid::new_v4();
        let poll = serde_json::json!({
            "version":1,"token":"test","command":{"cmd":"new_status","request_id":id},
        });
        let refusal = control::read_request(&poll.to_string(), |_| true).unwrap_err();
        assert_eq!(refusal.code, Some(ErrorCode::UnsupportedRequest));
        for (args, outcome) in [
            (&[][..], None),
            (&["--prompt", "hi"][..], Some("unconfirmed")),
        ] {
            let reply = run_new(args, |command| match command {
                Command::New { .. } => Ok(serde_json::json!({"pending":true,"request_id":id})),
                _ => Err(refusal.clone()),
            })
            .unwrap_err();
            assert_eq!(reply["ok"], false, "{reply}");
            assert!(reply.get("code").is_none(), "{reply}");
            assert!(reply.get("reason").is_none(), "{reply}");
            assert_eq!(reply.get("outcome").and_then(|o| o.as_str()), outcome);
            let message = reply["error"].as_str().unwrap();
            assert!(!message.contains("nothing was done"), "{reply}");
            // The check this program makes is the one that was just refused.
            assert!(
                message.contains(&format!("`EXE ctl new-status {id}`")),
                "{reply}"
            );
            assert!(message.contains("do not repeat `new`"), "{reply}");
        }
    }

    #[test]
    fn new_with_a_task_answers_once_the_pane_exists() {
        let id = uuid::Uuid::new_v4().to_string();
        let mut reads = 0;
        let reply = run_new(&["--prompt", "hi"], |command| match command {
            Command::New { .. } => Ok(serde_json::json!({"uuid":id,"program":"codex"})),
            Command::Status { agent } => {
                assert_eq!(agent.as_deref(), Some(id.as_str()));
                reads += 1;
                Ok(serde_json::json!({"prompt_delivery":control::PromptDelivery::pending(&id)}))
            }
            _ => panic!("new reissued or polled something else"),
        })
        .unwrap();
        assert_eq!(reads, 1, "one read of the created pane");
        assert_eq!(reply["uuid"], id);
        assert_eq!(reply["prompt_pending"], true);
        assert!(
            reply["outcome"].is_null(),
            "pending isn't an outcome: {reply}"
        );
        assert_eq!(reply["next"], format!("muxel ctl status {id}"));
    }

    #[test]
    fn wait_delivery_reads_the_created_uuid_until_a_terminal_receipt() {
        let id = uuid::Uuid::new_v4().to_string();
        let mut reads = 0;
        let reply = run_new(
            &["--prompt", "hi", "--wait-delivery"],
            |command| match command {
                Command::New { .. } => {
                    Ok(serde_json::json!({"uuid":id,"program":"codex","args":[]}))
                }
                Command::Status { agent } => {
                    assert_eq!(agent.as_deref(), Some(id.as_str()));
                    reads += 1;
                    let receipt = if reads == 1 {
                        control::PromptDelivery::pending(&id)
                    } else {
                        control::PromptDelivery::new(&id, control::PromptOutcome::Submitted)
                    };
                    Ok(serde_json::json!({"prompt_delivery":receipt}))
                }
                _ => panic!("new reissued or polled something else"),
            },
        )
        .unwrap();
        assert_eq!(reads, 2);
        assert_eq!(reply["outcome"], "submitted");
        assert_eq!(reply["submission_confirmed"], true);
        assert_eq!(reply["program"], "codex");
        assert!(reply["next"].is_null());
    }

    #[test]
    fn lost_startup_status_keeps_the_created_pane_and_never_recreates_it() {
        let id = uuid::Uuid::new_v4().to_string();
        let mut reads = 0;
        let reply = wait_prompt_delivery_with(
            serde_json::json!({"uuid":id}),
            DELIVERY_WAIT,
            |_| {
                reads += 1;
                Err("host unavailable".into())
            },
            || {},
        )
        .unwrap();
        assert_eq!(reads, 4);
        assert_eq!(reply["uuid"], id);
        assert_eq!(reply["outcome"], "unconfirmed");
        assert_eq!(reply["next"], format!("muxel ctl status {id}"));
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("muxel-ctl-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An endpoint file for a window with `token`, run by `pid`.
    fn publish(path: &std::path::Path, token: &str, pid: u32) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let endpoint = Endpoint {
            version: PROTOCOL_VERSION,
            port: 1,
            token: token.into(),
            pid,
            exe: None,
        };
        write_endpoint(path, &endpoint).unwrap();
    }

    /// Workspace `ws` under `data`, holding the pane `instance`, published by
    /// the window with `token`. Returns its endpoint file.
    fn workspace_window(
        data: &std::path::Path,
        ws: uuid::Uuid,
        instance: uuid::Uuid,
        token: &str,
    ) -> PathBuf {
        let dir = data.join("workspaces").join(ws.to_string());
        let mut pane = muxel_core::Instance::shell(uuid::Uuid::new_v4());
        pane.id = instance;
        let doc = muxel_core::Workspace {
            instances: vec![pane],
            ..Default::default()
        };
        std::fs::create_dir_all(&dir).unwrap();
        muxel_store::save_workspace_to(&dir.join("workspace.json"), &doc).unwrap();
        let path = dir.join(control::ENDPOINT_FILE);
        publish(&path, token, std::process::id());
        path
    }

    #[test]
    fn a_pane_reaches_the_window_holding_its_workspace() {
        let data = scratch("route");
        let main = data.join(control::ENDPOINT_FILE);
        let me = std::process::id();
        // Nothing but the main file: it's used, as before.
        publish(&main, "first", me);
        assert_eq!(choose_endpoint(&main, Some(uuid::Uuid::new_v4())), main);

        let (pane_a, pane_b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let a = workspace_window(&data, uuid::Uuid::new_v4(), pane_a, "first");
        // One window publishing under both names: still the main file.
        assert_eq!(choose_endpoint(&main, Some(pane_b)), main);

        // A second window, which didn't write the main file, holds pane B.
        let b = workspace_window(&data, uuid::Uuid::new_v4(), pane_b, "second");
        assert_eq!(choose_endpoint(&main, Some(pane_b)), b);
        let to_a = choose_endpoint(&main, Some(pane_a));
        assert_eq!(read_endpoint(&to_a).unwrap().token, "first");
        // Outside tools and unknown panes go to the main file's window.
        assert_eq!(choose_endpoint(&main, None), main);
        assert_eq!(choose_endpoint(&main, Some(uuid::Uuid::new_v4())), main);

        // A new window still on the workspace selector wrote the main file last:
        // outside tools go to a window with a workspace open instead.
        publish(&main, "selector", me);
        let newest = choose_endpoint(&main, None);
        assert!(newest == a || newest == b, "{}", newest.display());
        assert_eq!(choose_endpoint(&main, Some(pane_b)), b);
        publish(&main, "first", me);

        // The main file's window exited: the others are still reachable.
        std::fs::remove_file(&main).unwrap();
        std::fs::remove_file(&a).unwrap();
        assert_eq!(choose_endpoint(&main, None), b);

        // A window that died without cleaning up isn't chosen.
        let dead = (1..)
            .map(|n| u32::MAX / 2 - n)
            .find(|pid| !process_alive(*pid))
            .unwrap();
        publish(&b, "second", dead);
        assert_eq!(choose_endpoint(&main, Some(pane_b)), main);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_server_publishes_for_the_open_workspace_and_withdraws_after() {
        let data = scratch("publish-workspace");
        let (one, two) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let file = |id: uuid::Uuid| {
            data.join("workspaces")
                .join(id.to_string())
                .join(control::ENDPOINT_FILE)
        };
        for id in [one, two] {
            std::fs::create_dir_all(file(id).parent().unwrap()).unwrap();
        }
        let (tx, _rx) = async_channel::unbounded();
        let mut server = Server::start_in(&data, tx).unwrap();
        let main = read_endpoint(&data.join(control::ENDPOINT_FILE)).unwrap();

        server.set_workspace(Some(one));
        assert_eq!(read_endpoint(&file(one)).unwrap(), main);
        server.set_workspace(Some(two));
        assert!(!file(one).exists());
        assert_eq!(read_endpoint(&file(two)).unwrap().port, main.port);
        server.set_workspace(None);
        assert!(!file(two).exists());

        server.set_workspace(Some(one));
        drop(server);
        assert!(!file(one).exists());
        assert!(!data.join(control::ENDPOINT_FILE).exists());
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A connection past the limit is told so with a code, not cut off: a cut
    /// connection reads as a muxel that isn't running, and a task sent on it as
    /// one that may have gone in.
    #[test]
    fn a_connection_over_the_limit_is_refused_busy_before_its_request_is_read() {
        let dir = scratch("over-the-limit");
        let (tx, rx) = async_channel::unbounded();
        let server = Server::start_in(&dir, tx).unwrap();
        // Connections that send nothing hold their places until they time out.
        let held: Vec<TcpStream> = (0..MAX_CONNECTIONS)
            .map(|_| TcpStream::connect((Ipv4Addr::LOCALHOST, server.port)).unwrap())
            .collect();
        let refused = request_at(
            &dir.join(control::ENDPOINT_FILE),
            Command::Send {
                agent: "claude".into(),
                text: "hi".into(),
                force: false,
                launch_id: None,
                session_id: None,
            },
        )
        .unwrap_err();
        assert_eq!(
            serde_json::to_value(refused.code).unwrap(),
            "busy",
            "{refused:?}"
        );
        assert!(refused.message.contains("try again"), "{refused:?}");
        let reply = failure_body(refused, Task::Unsent);
        assert_eq!(reply["outcome"], "not_delivered", "{reply}");
        assert!(
            rx.try_recv().is_err(),
            "the refused request reached the app"
        );
        drop(held);
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A refused caller slow to send its request still reads `busy`. A pause
    /// doesn't end the drain, so the late request is read instead of meeting
    /// a closed socket, whose reset would discard the answer before it's read.
    #[test]
    fn a_refused_caller_that_writes_late_still_reads_busy() {
        use std::time::Duration;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (refused, _) = listener.accept().unwrap();
        // A drain long enough that the late request lands well inside it.
        let server = std::thread::spawn(move || {
            assert!(write_busy(&refused));
            drain_request(&refused, Duration::from_secs(3));
        });
        // Later than one read timeout: the pause that used to end the drain.
        std::thread::sleep(BUSY_IO * 4);
        (&caller).write_all(b"{\"late\":true}\n").unwrap();
        // Time for a reset to come back, had the request met a closed socket.
        std::thread::sleep(BUSY_IO * 2);
        let mut answer = String::new();
        let read = BufReader::new(&caller).read_line(&mut answer);
        assert!(
            read.is_ok() && answer.contains(r#""code":"busy""#),
            "{read:?}: {answer:?}"
        );
        drop(caller);
        server.join().unwrap();
    }

    /// A connection whose thread panics gives its place back; enough kept
    /// places would answer every later request `busy`.
    #[test]
    fn a_connection_that_panics_gives_its_place_back() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        let active = Arc::new(AtomicUsize::new(0));
        // Unwinds as a panic does, without printing one.
        spawn_in_slot(&active, "muxel-control-conn", || {
            std::panic::resume_unwind(Box::new("serve failed"))
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while active.load(Ordering::Relaxed) != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            active.load(Ordering::Relaxed),
            0,
            "the connection that panicked kept its place"
        );
    }

    /// A refused caller's drain doesn't hold up the accept loop: a place that
    /// opens while it drains goes to the next connection at once. With every
    /// drain place taken, a refused caller is answered and not drained.
    /// The drain is held open by the test, so no step depends on a timing
    /// margin; the waits only bound a failure.
    #[test]
    fn a_connection_is_served_while_a_refused_one_drains() {
        use std::io::Read as _;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let places = Arc::new(Places::new(1, 1));
        let stop = Arc::new(AtomicBool::new(false));
        let (served_tx, served) = mpsc::channel();
        let (draining_tx, draining) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let accepting = {
            let (places, stop) = (places.clone(), stop.clone());
            std::thread::spawn(move || {
                accept(
                    &listener,
                    &stop,
                    &places,
                    // Holds its place until its caller hangs up.
                    move |stream| {
                        served_tx.send(()).unwrap();
                        let _ = (&stream).read(&mut [0; 1]);
                    },
                    move |_stream| {
                        draining_tx.send(()).unwrap();
                        let _ = released.lock().unwrap().recv();
                    },
                );
            })
        };
        let bound = Duration::from_secs(10);
        let reads_busy = |caller: &TcpStream| {
            caller.set_read_timeout(Some(bound)).unwrap();
            let mut answer = String::new();
            let read = BufReader::new(caller).read_line(&mut answer);
            assert!(
                read.is_ok() && answer.contains(r#""code":"busy""#),
                "{read:?}: {answer:?}"
            );
        };

        // Every serving place is taken: the caller is refused, and its drain
        // stays open until the test releases it.
        places.serving.store(1, Ordering::Relaxed);
        let refused = TcpStream::connect(address).unwrap();
        reads_busy(&refused);
        draining
            .recv_timeout(bound)
            .expect("the refused caller drains");

        // A place opens during the drain, and the next caller gets it.
        places.serving.store(0, Ordering::Relaxed);
        let next = TcpStream::connect(address).unwrap();
        served
            .recv_timeout(bound)
            .expect("a caller arriving during a drain is served");

        // Its place and the one drain place are taken: the caller is answered
        // and not drained. The loop takes one connection at a time, so once a
        // later caller has its answer, any drain place for this one is taken.
        let undrained = TcpStream::connect(address).unwrap();
        reads_busy(&undrained);
        let later = TcpStream::connect(address).unwrap();
        reads_busy(&later);
        assert_eq!(
            places.draining.load(Ordering::Relaxed),
            1,
            "a refused caller was drained past the limit"
        );

        release.send(()).unwrap();
        drop((refused, next, undrained, later));
        stop.store(true, Ordering::Relaxed);
        // Wake the loop so it notices `stop`.
        let _ = TcpStream::connect(address);
        accepting.join().unwrap();
    }

    #[test]
    fn a_closing_refusal_keeps_its_deadline_through_socket_and_cli_json() {
        let dir = scratch("closing");
        let (tx, rx) = async_channel::unbounded();
        let server = Server::start_in(&dir, tx).unwrap();
        let deadline = 1_800_000_000_015;
        let app = std::thread::spawn(move || {
            let incoming = rx.recv_blocking().unwrap();
            assert!(matches!(incoming.command, Command::Keys { .. }));
            incoming
                .reply
                .send(Response::err(control::Error::closing(deadline)))
                .unwrap();
        });
        let error = request_at(
            &dir.join(control::ENDPOINT_FILE),
            Command::Keys {
                agent: "claude".into(),
                keys: vec!["enter".into()],
                force: false,
            },
        )
        .unwrap_err();
        assert_eq!(error.code, Some(ErrorCode::Closing));
        assert_eq!(error.undo_until, Some(deadline));
        let json = failure_body(error, Task::None);
        assert_eq!(json["ok"], false);
        assert_eq!(json["code"], "closing");
        assert_eq!(json["undo_until"], deadline);
        assert!(json["host"].is_string());
        let decoded: Response = serde_json::from_value(json).unwrap();
        assert_eq!(
            decoded.into_result().unwrap_err().undo_until,
            Some(deadline)
        );
        app.join().unwrap();
        drop(server);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cli_failures_without_an_undo_deadline_omit_the_field() {
        for error in [
            control::Error::new(ErrorCode::Working, "the agent is working"),
            control::Error::from("no match"),
        ] {
            let reply = failure_body(error, Task::Unsent);
            assert!(reply.get("undo_until").is_none());
            assert!(reply.get("result").is_none());
        }
    }

    #[test]
    fn cli_failure_body_keeps_reason_and_pasted() {
        let working = failure_body(
            control::Error::new(ErrorCode::Working, "prior turn is open")
                .with_reason("just_submitted"),
            Task::Unsent,
        );
        assert_eq!(working["ok"], false);
        assert_eq!(working["code"], "working");
        assert_eq!(working["reason"], "just_submitted");
        assert!(working.get("pasted").is_none());
        assert!(working["host"].is_string());

        let pasted = failure_body(
            control::Error::new(ErrorCode::InputChanged, "Enter withheld").after_paste(),
            Task::Unsent,
        );
        assert_eq!(pasted["pasted"], true);
        assert_eq!(pasted["error"], "Enter withheld");
        assert_eq!(pasted["outcome"], "unconfirmed");
    }

    #[test]
    fn trailing_help_flag_is_a_cli_refusal() {
        let args = ["send", "agent", "prompt", "-h"].map(str::to_string);
        assert_eq!(super::run_cli(&args), 2);
    }

    #[test]
    fn approval_poll_retries_keep_the_same_id_and_reset_after_a_pending_reply() {
        let id = uuid::Uuid::new_v4();
        let pending = serde_json::json!({"pending":true,"request_id":id});
        let outage = || {
            Err(control::Error::new(
                ErrorCode::HostUnavailable,
                "connection lost",
            ))
        };
        let mut replies = std::collections::VecDeque::from([
            outage(),
            outage(),
            Ok(serde_json::json!({"pending":true,"request_id":uuid::Uuid::new_v4()})),
            outage(),
            outage(),
            outage(),
            Ok(serde_json::json!({"uuid":"created-once"})),
        ]);
        let mut polls = 0;
        let mut pauses = 0;
        let result = wait_creation_with(
            pending,
            |request_id| {
                assert_eq!(request_id, id);
                polls += 1;
                replies.pop_front().expect("unexpected extra poll")
            },
            || pauses += 1,
        )
        .unwrap();
        assert_eq!(result["uuid"], "created-once");
        assert_eq!(polls, 7);
        assert_eq!(pauses, polls);
    }

    #[test]
    fn approval_poll_exhaustion_keeps_the_error_code_and_tells_callers_which_id_to_query() {
        let id = uuid::Uuid::new_v4();
        let mut polls = 0;
        let error = wait_creation_with(
            serde_json::json!({"pending":true,"request_id":id}),
            |request_id| {
                assert_eq!(request_id, id);
                polls += 1;
                Err(control::Error::new(
                    ErrorCode::HostUnavailable,
                    "outside control is off",
                ))
            },
            || {},
        )
        .unwrap_err();
        assert_eq!(polls, 4);
        assert_eq!(error.code, Some(ErrorCode::HostUnavailable));
        assert!(error.message.contains(&id.to_string()));
        assert!(error.message.contains("new-status"));
    }

    #[test]
    fn uncoded_approval_poll_error_keeps_the_request_id_and_recovery_guidance() {
        let id = uuid::Uuid::new_v4();
        let mut polls = 0;
        let error = wait_creation_with(
            serde_json::json!({"pending":true,"request_id":id}),
            |request_id| {
                assert_eq!(request_id, id);
                polls += 1;
                Err("muxel didn't answer in time".into())
            },
            || {},
        )
        .unwrap_err();
        assert_eq!(polls, 1);
        assert_eq!(error.code, None);
        assert!(error.message.starts_with("muxel didn't answer in time"));
        assert!(error.message.contains(&id.to_string()));
        assert!(error.message.contains("new-status"));
        assert!(error.message.contains("do not repeat `new`"));
    }

    #[test]
    fn approval_poll_never_retries_a_terminal_host_refusal() {
        for expected in [
            control::Error::new(ErrorCode::ApprovalDenied, "denied"),
            "unknown or expired creation request id".into(),
        ] {
            let mut polls = 0;
            let id = uuid::Uuid::new_v4();
            let error = wait_creation_with(
                serde_json::json!({"pending":true,"request_id":id}),
                |_| {
                    polls += 1;
                    Err(expected.clone())
                },
                || {},
            )
            .unwrap_err();
            assert_eq!(polls, 1);
            if expected.code.is_some() {
                assert_eq!(error, expected);
            } else {
                assert_eq!(error.code, None);
                assert!(error.message.starts_with(&expected.message));
                assert!(error.message.contains(&id.to_string()));
                assert!(error.message.contains("do not repeat `new`"));
            }
        }
    }

    #[test]
    fn an_expired_approval_poll_never_expires_the_creation() {
        let id = uuid::Uuid::new_v4();
        let mut polls = 0;
        let failure = run_new(&["--prompt", "hi"], |command| {
            match command {
                Command::New { .. } => {
                    return Ok(serde_json::json!({"pending":true,"request_id":id}));
                }
                Command::NewStatus { request_id } => assert_eq!(request_id, id),
                _ => panic!("unexpected command"),
            }
            polls += 1;
            let (tx, _rx) = async_channel::unbounded();
            let request = control::Request {
                version: control::request_version(&command),
                token: "test".into(),
                caller_instance_id: None,
                task_launch_token: None,
                command,
            };
            super::dispatch_with_wait(request, &tx, None, |answer| {
                answer.recv_timeout(std::time::Duration::ZERO)
            })
            .into_result()
        })
        .unwrap_err();
        assert_eq!(polls, 4);
        assert_eq!(failure["code"], "host_unavailable");
        assert_eq!(failure["outcome"], "unconfirmed");
        assert_eq!(failure["reason"], "poll_expired_before_start");
        let message = failure["error"].as_str().unwrap();
        assert!(message.contains(&format!("new-status {id}")));
        assert!(message.contains("do not repeat `new`"));
    }

    #[test]
    fn a_dropped_reply_and_a_legacy_timeout_are_uncertain() {
        let command = Command::New {
            project: "repo".into(),
            options: Default::default(),
        };
        let request = control::Request {
            version: control::request_version(&command),
            token: "test".into(),
            caller_instance_id: None,
            task_launch_token: None,
            command,
        };
        let (tx, rx) = async_channel::unbounded();
        let lost = super::dispatch_with_wait(request, &tx, None, |answer| {
            drop(rx.try_recv().unwrap());
            answer.recv_timeout(std::time::Duration::from_secs(1))
        });
        assert_eq!(lost.reason.as_deref(), Some("reply_disconnected"));
        let legacy: Response =
            serde_json::from_str(r#"{"ok":false,"error":"muxel didn't answer in time"}"#).unwrap();
        for response in [lost, legacy] {
            let error = response.into_result().unwrap_err();
            assert_eq!(error.code, None);
            let failure = first_request_failure(&["new", "repo", "--prompt", "hi"], error);
            assert_eq!(failure["outcome"], "unconfirmed");
        }
    }

    #[test]
    fn a_lost_status_reply_is_retryable_without_claiming_a_mutation_did_nothing() {
        let dir = scratch("lost-status");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let path = dir.join(control::ENDPOINT_FILE);
        write_endpoint(
            &path,
            &Endpoint {
                version: PROTOCOL_VERSION,
                port: listener.local_addr().unwrap().port(),
                token: "test".into(),
                pid: std::process::id(),
                exe: None,
            },
        )
        .unwrap();
        let host = std::thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                // Lose the reply after receiving the entire request.
            }
        });
        let ambiguous = request_at(
            &path,
            Command::New {
                project: "repo".into(),
                options: Default::default(),
            },
        )
        .unwrap_err();
        let status = request_at(
            &path,
            Command::NewStatus {
                request_id: uuid::Uuid::new_v4(),
            },
        )
        .unwrap_err();
        host.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(ambiguous.code, None);
        assert_eq!(ambiguous.reason.as_deref(), Some("transport_error"));
        assert_eq!(
            failure_body(ambiguous, Task::Unsent)["outcome"],
            "unconfirmed"
        );
        assert_eq!(status.code, Some(ErrorCode::HostUnavailable));
    }

    #[test]
    fn a_disconnected_status_dispatch_is_retryable_without_reclassifying_creation() {
        let (tx, rx) = async_channel::unbounded();
        drop(rx);
        for (command, expected) in [
            (
                Command::New {
                    project: "repo".into(),
                    options: Default::default(),
                },
                None,
            ),
            (
                Command::NewStatus {
                    request_id: uuid::Uuid::new_v4(),
                },
                Some(ErrorCode::HostUnavailable),
            ),
        ] {
            let request = control::Request {
                version: control::request_version(&command),
                token: "test".into(),
                caller_instance_id: None,
                task_launch_token: None,
                command,
            };
            assert_eq!(
                dispatch(request, &tx, None).into_result().unwrap_err().code,
                expected
            );
        }
    }

    /// The path a refusal takes from the app to the caller: the server, the
    /// socket and `muxel ctl`'s reading of the reply.
    #[test]
    fn a_refusal_reaches_the_caller_with_its_code() {
        let dir = scratch("refusal");
        let (tx, rx) = async_channel::unbounded();
        let server = Server::start_in(&dir, tx).unwrap();
        // Stands in for the app: refuse the first send with a code, as a send to
        // a working agent is, then return an admitted paste receipt.
        let app = std::thread::spawn(move || {
            let first = rx.recv_blocking().unwrap();
            assert!(matches!(
                &first.command,
                Command::Send { launch_id: Some(launch), .. } if *launch == uuid::Uuid::from_u128(42)
            ));
            let working = control::Error::new(ErrorCode::Working, "the agent is working");
            first.reply.send(Response::err(working)).unwrap();
            let second = rx.recv_blocking().unwrap();
            let receipt =
                control::pasted_prompt_receipt(uuid::Uuid::from_u128(7), uuid::Uuid::from_u128(42));
            second.reply.send(Response::ok(receipt)).unwrap();
            let third = rx.recv_blocking().unwrap();
            assert!(matches!(third.command, Command::Projects));
            third
                .reply
                .send(Response::ok(serde_json::Value::Null))
                .unwrap();
        });
        let path = dir.join(control::ENDPOINT_FILE);
        let send = || Command::Send {
            agent: "claude".into(),
            text: "hi".into(),
            force: false,
            launch_id: Some(uuid::Uuid::from_u128(42)),
            session_id: None,
        };
        let refused = request_at(&path, send()).unwrap_err();
        assert_eq!(refused.code, Some(ErrorCode::Working));
        let receipt = request_at(&path, send()).unwrap();
        assert_eq!(receipt["pasted"], true);
        assert_eq!(receipt["launch_id"], uuid::Uuid::from_u128(42).to_string());
        assert_eq!(
            request_at(&path, Command::Projects).unwrap(),
            serde_json::Value::Null
        );
        app.join().unwrap();
        // Closing removes the file: there is no muxel to ask, and the code says so.
        drop(server);
        let gone = request_at(&path, Command::Projects).unwrap_err();
        assert_eq!(gone.code, Some(ErrorCode::HostUnavailable));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_v2_host_cannot_silently_drop_creation_parameters() {
        let dir = scratch("v2-parameters");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let path = dir.join(control::ENDPOINT_FILE);
        write_endpoint(
            &path,
            &Endpoint {
                version: PROTOCOL_VERSION,
                port: listener.local_addr().unwrap().port(),
                token: "test".into(),
                pid: std::process::id(),
                exe: None,
            },
        )
        .unwrap();
        let legacy = std::thread::spawn(move || {
            let mut mutations = 0;
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                // A v2 host ignores unknown option fields. If this client sends
                // v2, that host would create with defaults and lose the choices.
                let response = if request["version"] == 2 {
                    mutations += 1;
                    Response::ok(serde_json::json!({"created_with_defaults":true}))
                } else {
                    Response::err("v2 host refuses this request version")
                };
                writeln!(stream, "{}", serde_json::to_string(&response).unwrap()).unwrap();
            }
            mutations
        });
        for options in [
            control::NewOptions {
                model: Some("sonnet".into()),
                ..Default::default()
            },
            control::NewOptions {
                effort: Some("high".into()),
                ..Default::default()
            },
        ] {
            let error = request_at(
                &path,
                Command::New {
                    project: "repo".into(),
                    options,
                },
            )
            .unwrap_err();
            assert!(error.message.contains("v2 host refuses"));
        }
        assert_eq!(legacy.join().unwrap(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn new_reads_its_texts_from_stdin_and_a_file() {
        use super::read_new_texts;
        let dir = scratch("new-texts");
        let file = dir.join("rules.md");
        let from_file = || control::NewOptions {
            prompt: Some("-".into()),
            system_prompt_file: Some(file.clone()),
            ..Default::default()
        };
        std::fs::write(&file, "\u{feff}# Rules\r\nbe terse\r\n").unwrap();
        let mut options = from_file();
        read_new_texts(&mut options, &mut "the task\r\n".as_bytes()).unwrap();
        assert_eq!(options.prompt.as_deref(), Some("the task"));
        assert_eq!(
            options.system_prompt.as_deref(),
            Some("# Rules\r\nbe terse\r\n")
        );
        assert_eq!(options.system_prompt_file, None);

        let mut options = control::NewOptions {
            system_prompt: Some("-".into()),
            ..Default::default()
        };
        read_new_texts(&mut options, &mut "rules\n".as_bytes()).unwrap();
        assert_eq!(options.system_prompt.as_deref(), Some("rules"));
        options.system_prompt = Some("-".into());
        let error = read_new_texts(&mut options, &mut "\n".as_bytes()).unwrap_err();
        assert!(error.contains("--system-prompt -"), "{error}");

        let too_long = "a".repeat(control::MAX_PROMPT_CHARS + 1);
        let oversized = vec![b' '; (1 << 20) + 1];
        for (bytes, why) in [
            (b" \n".as_slice(), "no text"),
            // What Windows PowerShell's `>` writes.
            (b"\xff\xfeh\0i\0".as_slice(), "UTF-8"),
            (too_long.as_bytes(), "limited to"),
            (oversized.as_slice(), "1 MiB"),
        ] {
            std::fs::write(&file, bytes).unwrap();
            let error = read_new_texts(&mut from_file(), &mut "task".as_bytes()).unwrap_err();
            assert!(error.contains(why), "{why}: {error}");
        }
        std::fs::remove_file(&file).unwrap();
        assert!(read_new_texts(&mut from_file(), &mut "task".as_bytes()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_legacy_host_refuses_guarded_and_creation_requests_before_mutation() {
        let dir = scratch("legacy-guard");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let path = dir.join(control::ENDPOINT_FILE);
        write_endpoint(
            &path,
            &Endpoint {
                version: 1,
                port: listener.local_addr().unwrap().port(),
                token: "t".into(),
                pid: std::process::id(),
                exe: None,
            },
        )
        .unwrap();
        let commands = [
            Command::Send {
                agent: "a".into(),
                text: "hi".into(),
                force: false,
                launch_id: Some(uuid::Uuid::from_u128(42)),
                session_id: None,
            },
            Command::New {
                project: "repo".into(),
                options: Default::default(),
            },
            Command::New {
                project: "repo".into(),
                options: control::NewOptions {
                    prompt: Some("task".into()),
                    ..Default::default()
                },
            },
            Command::NewStatus {
                request_id: uuid::Uuid::new_v4(),
            },
        ];
        let count = commands.len();
        let legacy = std::thread::spawn(move || {
            for _ in 0..count {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["version"], 2);
                stream
                    .write_all(b"{\"ok\":false,\"error\":\"legacy host rejects request v2\"}\n")
                    .unwrap();
            }
        });
        for command in commands {
            let refused = request_at(&path, command).unwrap_err();
            assert!(refused.message.contains("legacy host rejects"));
        }
        legacy.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_left_by_a_muxel_that_exited_reaches_no_one() {
        let dir = scratch("stale");
        let mut gone = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit"])
                .spawn()
        } else {
            std::process::Command::new("true").spawn()
        }
        .unwrap();
        let pid = gone.id();
        gone.wait().unwrap();
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let path = dir.join(control::ENDPOINT_FILE);
        let endpoint = Endpoint {
            version: PROTOCOL_VERSION,
            port,
            token: "t".into(),
            pid,
            exe: None,
        };
        write_endpoint(&path, &endpoint).unwrap();
        let error = request_at(&path, Command::Projects).unwrap_err();
        // Both supported process checks reject the exited owner before connecting.
        let expected = if cfg!(any(unix, windows)) {
            ErrorCode::StaleEndpoint
        } else {
            ErrorCode::HostUnavailable
        };
        assert_eq!(error.code, Some(expected));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_running_process_is_alive_and_an_exited_one_is_not() {
        assert!(process_alive(std::process::id()));
        // 259 is also the exit code Windows reports for a process still running.
        for code in [3, 259] {
            let mut child = if cfg!(windows) {
                std::process::Command::new("cmd")
                    .args(["/C", &format!("exit {code}")])
                    .spawn()
            } else {
                std::process::Command::new("sh")
                    .args(["-c", &format!("exit {code}")])
                    .spawn()
            }
            .unwrap();
            let pid = child.id();
            let status = child.wait().unwrap();
            #[cfg(windows)]
            assert_eq!(status.code(), Some(code));
            // On Windows `child` still holds the process's handle, so the exited
            // process is still there to open — and must still read as not running.
            assert!(!process_alive(pid), "{status}");
        }
        // No process has this id.
        assert!(!process_alive(u32::MAX));
    }

    /// Refuse inaccessible processes even when the filename or wait access fits.
    #[cfg(windows)]
    #[test]
    fn a_process_we_may_not_open_is_not_alive() {
        // A copy of cmd.exe named like muxel's own program, which no one may open:
        // a check of the program's name would have let it through.
        let dir = std::env::temp_dir().join(format!("muxel-ctl-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let muxel = dir.join("muxel.exe");
        std::fs::copy(std::env::var("ComSpec").unwrap(), &muxel).unwrap();
        let named_like_muxel = alive_once_locked(&muxel, "D:");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            !named_like_muxel,
            "an unopenable muxel.exe counted as alive"
        );
        // cmd.exe, which lets everyone wait on it and do nothing else. Rights are
        // granted one by one, so being allowed to wait proves nothing.
        let cmd = std::path::Path::new("cmd");
        let wait_only = alive_once_locked(cmd, "D:(A;;0x00100000;;;WD)");
        assert!(!wait_only, "a process we may only wait on counted as alive");
    }

    /// Start `program` (cmd.exe or a copy, which runs until its input closes), give
    /// its process the access list `dacl` (in SDDL), and say whether
    /// `process_alive` then counts it as running. The child is ended either way.
    #[cfg(windows)]
    fn alive_once_locked(program: &std::path::Path, dacl: &str) -> bool {
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows::Win32::Security::{
            AdjustTokenPrivileges, DACL_SECURITY_INFORMATION, ImpersonateSelf,
            PSECURITY_DESCRIPTOR, RevertToSelf, SecurityImpersonation, SetKernelObjectSecurity,
            TOKEN_ADJUST_PRIVILEGES,
        };
        use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
        use windows::core::PCWSTR;
        let mut child = std::process::Command::new(program)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let open = process_alive(pid);
        let dacl: Vec<u16> = dacl.encode_utf16().chain([0]).collect();
        // `child` keeps the full-access handle it was created with, to end it below.
        // SAFETY: a NUL-terminated string that outlives the call, a descriptor
        // Windows allocates and that is freed here, and the child's handle, which
        // `child` owns and keeps open.
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(dacl.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .unwrap();
            let set = SetKernelObjectSecurity(
                HANDLE(child.as_raw_handle() as isize),
                DACL_SECURITY_INFORMATION,
                sd,
            );
            LocalFree(HLOCAL(sd.0));
            set.unwrap();
        }
        // An enabled SeDebugPrivilege bypasses process DACLs. Restrict only a
        // fresh thread's token, leaving concurrent tests and the process alone.
        // SAFETY: the token belongs to this thread and is closed before use of
        // the liveness check. Impersonation ends here or when the thread exits.
        let locked = std::thread::spawn(move || unsafe {
            ImpersonateSelf(SecurityImpersonation).unwrap();
            let mut token = HANDLE::default();
            OpenThreadToken(
                GetCurrentThread(),
                TOKEN_ADJUST_PRIVILEGES,
                true,
                &mut token,
            )
            .unwrap();
            let adjusted = AdjustTokenPrivileges(token, true, None, 0, None, None);
            let _ = CloseHandle(token);
            adjusted.unwrap();
            assert!(process_alive(std::process::id()));
            let alive = process_alive(pid);
            RevertToSelf().unwrap();
            alive
        })
        .join();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(
            open,
            "{} wasn't alive before it was locked",
            program.display()
        );
        locked.unwrap()
    }

    #[test]
    fn secrets_compare_whole() {
        assert!(same_secret(b"abc", b"abc"));
        assert!(!same_secret(b"abc", b"abd"));
        assert!(!same_secret(b"abc", b"abcd"));
    }

    #[test]
    fn endpoint_file_round_trips_owner_only() {
        let dir = std::env::temp_dir().join(format!("muxel-ctl-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("control.json");
        let endpoint = Endpoint {
            version: 1,
            port: 4242,
            token: "secret".into(),
            pid: 7,
            exe: Some("/Applications/muxel.app/Contents/MacOS/muxel".into()),
        };
        write_endpoint(&path, &endpoint).unwrap();
        // Replacing it works too (a restarted server).
        write_endpoint(&path, &endpoint).unwrap();
        assert_eq!(read_endpoint(&path), Some(endpoint));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
