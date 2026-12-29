//! The server for the workspace this window has open, on a loopback port that
//! only another muxel window knows how to use.

use crate::files::{self as project_files, Contents, FileOf, UploadTo};
use crate::proto::{Ask, Command, Frame, FromPage, Note, Question, Sound, State, ToPage, Told};
use crate::secrets::random_token;
use crate::serve::{ANSWER_PROOF, NONCE, PEER, Peer, REQUEST_PROOF, Stop, proof, serve};
use crate::spoken;
use anyhow::{Context as _, Result};
use axum::Router;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Request, State as Shared};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use futures::stream::BoxStream;
use futures::{SinkExt as _, StreamExt as _};
use muxel_core::web::browser_name;
use muxel_store::web as files;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use uuid::Uuid;

/// Finds one of the app's own files, such as `icons/agent-shell.svg`.
pub type Assets = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// A browser that has the workspace open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Browser {
    pub id: Uuid,
    /// What it calls itself.
    pub name: String,
    pub address: Option<IpAddr>,
}

/// Where an answer goes, or why there is none. Dropped, it says that muxel couldn't.
pub type Reply<T> = oneshot::Sender<Result<T, String>>;

pub fn reply<T>() -> (Reply<T>, oneshot::Receiver<Result<T, String>>) {
    oneshot::channel()
}

/// What the app hears.
pub enum FromBrowser {
    /// With what to say to this browser alone.
    Joined(Browser, Teller),
    Left(Uuid),
    /// Wants to see a terminal. Dropping `answer` says that there is none.
    Watch {
        browser: Uuid,
        pane: Uuid,
        answer: oneshot::Sender<PaneFeed>,
    },
    Do {
        browser: Uuid,
        command: Command,
        answer: Answer,
    },
    /// `browser` is the one that asks, if its live connection still is there.
    Ask {
        browser: Option<Uuid>,
        ask: Ask,
        answer: Reply<Told>,
    },
    /// What a file holds, to show or to download.
    Read {
        file: FileOf,
        answer: Reply<Contents>,
    },
    /// Put a file next to the project's, or have an agent look at it.
    Upload {
        browser: Option<Uuid>,
        to: UploadTo,
        name: String,
        bytes: Vec<u8>,
        answer: Reply<()>,
    },
    /// What an alert sounds like, as a WAV.
    Sound {
        sound: Sound,
        answer: Reply<Vec<u8>>,
    },
    /// Say this in muxel's voice, as a WAV.
    Speak {
        text: String,
        answer: Reply<Vec<u8>>,
    },
    /// Somebody spoke: one channel of 16,000 samples a second, two bytes each. The words
    /// are for `pane`, or else to be given back.
    Dictated {
        browser: Option<Uuid>,
        pane: Option<Uuid>,
        said: Vec<u8>,
        answer: Reply<String>,
    },
    /// Open a muxel window with this workspace, which none has open.
    OpenWorkspace(Uuid),
    /// List a new workspace.
    NewWorkspace {
        name: String,
        answer: Reply<Uuid>,
    },
    DeleteWorkspace {
        workspace: Uuid,
        answer: Reply<()>,
    },
    /// [`crate::Panel::status`] says something else now.
    StatusChanged,
}

/// What a terminal prints, from its current screen on.
pub type PaneFeed = BoxStream<'static, PaneEvent>;

pub enum PaneEvent {
    /// Start again with a terminal of this size, which these bytes fill.
    Screen {
        cols: u16,
        rows: u16,
        bytes: Vec<u8>,
    },
    Output(Arc<[u8]>),
}

/// Says something to one browser. What all of them see is published instead.
pub struct Teller(mpsc::UnboundedSender<ToPage>);

impl Teller {
    pub fn ask(&self, question: Option<Question>) {
        let _ = self.0.send(ToPage::Question { question });
    }

    pub fn notify(&self, note: Note) {
        let _ = self.0.send(ToPage::Notify { note });
    }

    pub fn chime(&self, sound: Sound) {
        let _ = self.0.send(ToPage::Chime { sound });
    }

    /// The agent in `pane` has finished.
    pub fn replied(&self, pane: Uuid) {
        let _ = self.0.send(ToPage::Replied { pane });
    }
}

/// What a [`Teller`] said, for tests of the app.
pub struct Overheard(mpsc::UnboundedReceiver<ToPage>);

impl Teller {
    pub fn pair() -> (Self, Overheard) {
        let (say, said) = mpsc::unbounded_channel();
        (Self(say), Overheard(said))
    }
}

impl Overheard {
    /// Everything since the last time.
    pub fn all(&mut self) -> Vec<ToPage> {
        std::iter::from_fn(|| self.0.try_recv().ok()).collect()
    }

    /// The latest question, if there was news of one.
    pub fn question(&mut self) -> Option<Question> {
        let mut latest = None;
        while let Ok(said) = self.0.try_recv() {
            if let ToPage::Question { question } = said {
                latest = question;
            }
        }
        latest
    }

    /// How the command went that an [`Answer::pair`] was for, once it is over.
    pub fn answer(&mut self) -> Option<Result<Option<Uuid>, String>> {
        match self.0.try_recv() {
            Ok(ToPage::Done { error, pane, .. }) => Some(error.map_or(Ok(pane), Err)),
            _ => None,
        }
    }
}

/// Says how a command went, once. Dropped without a word, it says that muxel
/// couldn't.
pub struct Answer {
    id: u32,
    to: Option<mpsc::UnboundedSender<ToPage>>,
}

impl Answer {
    /// For a test: one with no browser, and what is said with it.
    pub fn pair() -> (Self, Overheard) {
        let (say, said) = mpsc::unbounded_channel();
        let to = Some(say);
        (Self { id: 0, to }, Overheard(said))
    }

    /// `pane` is one it opened.
    pub fn done(self, pane: Option<Uuid>) {
        self.say(None, pane);
    }

    /// `why` is shown to the user.
    pub fn refused(self, why: impl Into<String>) {
        self.say(Some(why.into()), None);
    }

    fn say(mut self, error: Option<String>, pane: Option<Uuid>) {
        if let Some(to) = self.to.take() {
            let _ = to.send(ToPage::Done {
                id: self.id,
                error,
                pane,
            });
        }
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(to) = self.to.take() {
            let _ = to.send(ToPage::Done {
                id: self.id,
                error: Some("muxel couldn't do that".into()),
                pane: None,
            });
        }
    }
}

/// The latest of each [`State`] topic. Each browser is told what changed since
/// it last looked, so one that is slow skips what is no longer true.
#[derive(Default)]
pub(crate) struct Board {
    topics: Mutex<Topics>,
    changed: watch::Sender<u64>,
}

#[derive(Default)]
struct Topics {
    version: u64,
    latest: HashMap<&'static str, (u64, Utf8Bytes)>,
}

impl Board {
    pub(crate) fn publish(&self, state: State) {
        let topic = state.topic();
        let text = match serde_json::to_string(&ToPage::State(state)) {
            Ok(text) => Utf8Bytes::from(text),
            Err(error) => {
                log::error!("web panel: {topic}: {error}");
                return;
            }
        };
        let mut topics = self.topics.lock();
        if topics
            .latest
            .get(topic)
            .is_some_and(|(_, old)| *old == text)
        {
            return;
        }
        topics.version += 1;
        let version = topics.version;
        topics.latest.insert(topic, (version, text));
        self.changed.send_replace(version);
    }

    /// Forget everything: with nobody looking, it isn't kept up to date.
    fn clear(&self) {
        self.topics.lock().latest.clear();
    }

    fn since(&self, seen: u64) -> (u64, Vec<Utf8Bytes>) {
        let topics = self.topics.lock();
        let mut news: Vec<_> = topics
            .latest
            .values()
            .filter(|(version, _)| *version > seen)
            .collect();
        news.sort_by_key(|(version, _)| *version);
        let news = news.into_iter().map(|(_, text)| text.clone()).collect();
        (topics.version, news)
    }
}

/// How the window with the port reaches this one.
#[derive(Serialize, Deserialize)]
pub(crate) struct Endpoint {
    pub(crate) port: u16,
    pub(crate) token: String,
}

/// The file that says so, for as long as this window listens.
struct EndpointFile {
    path: PathBuf,
    token: String,
}

impl Drop for EndpointFile {
    fn drop(&mut self) {
        // Another window may have opened the workspace since.
        let ours = read_endpoint(&self.path).is_some_and(|there| there.token == self.token);
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn read_endpoint(path: &std::path::Path) -> Option<Endpoint> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub(crate) struct Window {
    pub(crate) board: Board,
    browsers: AtomicUsize,
    assets: Assets,
    pub(crate) app: async_channel::Sender<FromBrowser>,
}

impl Window {
    pub(crate) fn new(assets: Assets, app: async_channel::Sender<FromBrowser>) -> Arc<Self> {
        Arc::new(Self {
            board: Board::default(),
            browsers: AtomicUsize::new(0),
            assets,
            app,
        })
    }

    pub(crate) fn browsers(&self) -> usize {
        self.browsers.load(Ordering::Relaxed)
    }

    /// Answer for `workspace` until `stop`. It does once this returns.
    pub(crate) async fn listen(self: Arc<Self>, workspace: Uuid, mut stop: Stop) -> Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let endpoint = Endpoint {
            port: listener.local_addr()?.port(),
            token: random_token()?,
        };
        let path = files::endpoint_path(workspace).context("no data directory")?;
        files::write_private(&path, &serde_json::to_vec(&endpoint)?)?;
        let file = EndpointFile {
            path,
            token: endpoint.token,
        };
        let app = Router::new()
            .route("/alive", get(|| async { StatusCode::NO_CONTENT }))
            .route("/live", get(live))
            .route("/icons/{*name}", get(icon))
            .merge(project_files::routes())
            .merge(spoken::routes())
            .with_state((self, stop.clone()))
            .layer(from_fn_with_state(
                Arc::<str>::from(&*file.token),
                only_muxel,
            ));
        tokio::spawn(async move {
            let _file = file;
            // Any user of this computer can connect, though not get further than that.
            let room = Arc::new(Semaphore::new(MAX_CONNECTIONS));
            loop {
                let accepted = tokio::select! {
                    accepted = async {
                        let place = room.clone().acquire_owned().await;
                        listener.accept().await.map(|(stream, from)| (stream, from, place))
                    } => accepted,
                    () = stop.stopped() => return,
                };
                match accepted {
                    Ok((stream, from, place)) => {
                        let _ = stream.set_nodelay(true);
                        let peer = Peer {
                            address: from.ip(),
                            tls: false,
                        };
                        let served = serve(stream, app.clone(), peer, stop.clone());
                        tokio::spawn(async move {
                            let _place = place;
                            served.await;
                        });
                    }
                    // Out of file handles, most likely.
                    Err(error) => {
                        log::warn!("web panel: {error}");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
            }
        });
        Ok(())
    }
}

/// Answer another muxel window only, and show it that this is one.
async fn only_muxel(Shared(token): Shared<Arc<str>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let (Some(nonce), Some(given)) = (header(NONCE), header(REQUEST_PROOF)) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let expected = proof("request", &token, nonce);
    if !bool::from(expected.as_bytes().ct_eq(given.as_bytes())) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let answer = proof("answer", &token, nonce);
    let mut response = next.run(request).await;
    if let Ok(answer) = HeaderValue::from_str(&answer) {
        response.headers_mut().insert(ANSWER_PROOF, answer);
    }
    response
}

pub(crate) type Here = (Arc<Window>, Stop);

async fn icon(Shared((window, _)): Shared<Here>, Path(name): Path<String>) -> Response {
    let plain = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'));
    let found = (plain && !name.contains("..") && name.ends_with(".svg"))
        .then(|| (window.assets)(&format!("icons/{name}")))
        .flatten();
    match found {
        Some(svg) => (
            [
                (header::CONTENT_TYPE, "image/svg+xml"),
                (header::CACHE_CONTROL, "private, max-age=3600"),
            ],
            svg,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn live(
    Shared((window, stop)): Shared<Here>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let text = |name: &str| {
        let value = headers.get(name)?.to_str().ok()?;
        Some(value.chars().take(300).collect::<String>())
    };
    let browser = Browser {
        id: Uuid::new_v4(),
        name: browser_name(&text(header::USER_AGENT.as_str()).unwrap_or_default()),
        address: text(PEER).and_then(|address| address.parse().ok()),
    };
    upgrade
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| window.connected(socket, browser, stop))
}

/// A paste is the largest thing a browser says.
/// Connections that are being answered, not counting live ones.
const MAX_CONNECTIONS: usize = 256;
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
/// Terminal output is sent in pieces this large, so that nothing else waits long.
const PIECE: usize = 64 * 1024;
/// How much of a feed may be on its way before the page has to say it drew some.
const IN_FLIGHT: usize = 1024 * 1024;
/// Far more than anyone can look at.
const MAX_FEEDS: usize = 64;
const PING_EVERY: Duration = Duration::from_secs(20);
/// A browser answers pings by itself, so one that is this quiet is gone.
const GONE_AFTER: Duration = Duration::from_secs(65);

/// A terminal that a browser watches.
struct Feed {
    task: tokio::task::AbortHandle,
    room: Arc<Room>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// How much more of a feed may be sent.
struct Room {
    free: Semaphore,
    in_flight: AtomicUsize,
}

impl Room {
    async fn take(&self, bytes: usize) {
        if let Ok(taken) = self.free.acquire_many(bytes as u32).await {
            self.in_flight.fetch_add(bytes, Ordering::Relaxed);
            taken.forget();
        }
    }

    /// The page can't make more room than it was sent.
    fn drew(&self, bytes: usize) {
        let before = self
            .in_flight
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |sent| {
                Some(sent.saturating_sub(bytes))
            })
            .unwrap_or_default();
        self.free.add_permits(bytes.min(before));
    }
}

/// Tells the app that the browser is gone, however the connection ended.
struct Leaving {
    window: Arc<Window>,
    browser: Uuid,
}

impl Drop for Leaving {
    fn drop(&mut self) {
        if self.window.browsers.fetch_sub(1, Ordering::Relaxed) == 1 {
            self.window.board.clear();
        }
        let (app, left) = (self.window.app.clone(), FromBrowser::Left(self.browser));
        // The app may be behind, and still has to hear this.
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn(async move { app.send(left).await })),
            Err(_) => drop(app.try_send(left)),
        }
    }
}

impl Window {
    async fn connected(self: Arc<Self>, socket: WebSocket, browser: Browser, mut stop: Stop) {
        let id = browser.id;
        self.browsers.fetch_add(1, Ordering::Relaxed);
        let _leaving = Leaving {
            window: self.clone(),
            browser: id,
        };
        let (say, said) = mpsc::unbounded_channel();
        let _ = say.send(ToPage::Hello { browser: id });
        let joined = FromBrowser::Joined(browser, Teller(say.clone()));
        if self.app.send(joined).await.is_err() {
            return;
        }
        let (sink, source) = socket.split();
        let (print, printed) = mpsc::channel(4);
        tokio::select! {
            () = self.read(source, id, say, print) => {}
            () = self.write(sink, said, printed) => {}
            () = stop.stopped() => {}
        }
    }

    async fn read(
        &self,
        mut source: futures::stream::SplitStream<WebSocket>,
        browser: Uuid,
        say: mpsc::UnboundedSender<ToPage>,
        print: mpsc::Sender<Vec<u8>>,
    ) {
        let mut feeds: HashMap<u32, Feed> = HashMap::new();
        while let Ok(Some(Ok(message))) = tokio::time::timeout(GONE_AFTER, source.next()).await {
            let text = match message {
                Message::Text(text) => text,
                Message::Close(_) => return,
                _ => continue,
            };
            let asked = match serde_json::from_str(&text) {
                Ok(asked) => asked,
                // A page from another version of muxel. It loads the current one
                // when it reconnects.
                Err(error) => {
                    log::warn!("web panel: not understood: {error}");
                    return;
                }
            };
            match asked {
                FromPage::Watch { feed, pane } => {
                    feeds.remove(&feed);
                    if feeds.len() >= MAX_FEEDS {
                        let _ = say.send(ToPage::Ended { feed });
                        continue;
                    }
                    let (answer, answered) = oneshot::channel();
                    let watch = FromBrowser::Watch {
                        browser,
                        pane,
                        answer,
                    };
                    if self.app.send(watch).await.is_err() {
                        return;
                    }
                    let room = Arc::new(Room {
                        free: Semaphore::new(IN_FLIGHT),
                        in_flight: AtomicUsize::new(0),
                    });
                    let task = tokio::spawn({
                        let (say, print, room) = (say.clone(), print.clone(), room.clone());
                        async move {
                            if let Ok(events) = answered.await {
                                send_feed(feed, events, print, &room).await;
                            }
                            let _ = say.send(ToPage::Ended { feed });
                        }
                    });
                    let task = task.abort_handle();
                    feeds.insert(feed, Feed { task, room });
                }
                FromPage::Unwatch { feed } => drop(feeds.remove(&feed)),
                FromPage::Drew { feed, bytes } => {
                    if let Some(feed) = feeds.get(&feed) {
                        feed.room.drew(bytes as usize);
                    }
                }
                FromPage::Do { id, command } => {
                    let answer = Answer {
                        id,
                        to: Some(say.clone()),
                    };
                    let asked = FromBrowser::Do {
                        browser,
                        command,
                        answer,
                    };
                    if self.app.send(asked).await.is_err() {
                        return;
                    }
                }
            }
        }
    }

    async fn write(
        &self,
        mut sink: futures::stream::SplitSink<WebSocket, Message>,
        mut said: mpsc::UnboundedReceiver<ToPage>,
        mut printed: mpsc::Receiver<Vec<u8>>,
    ) {
        let mut changed = self.board.changed.subscribe();
        // What is there already counts as a change.
        changed.mark_changed();
        let mut seen = 0;
        let mut ping = tokio::time::interval(PING_EVERY);
        loop {
            let message = tokio::select! {
                biased;
                Some(to_page) = said.recv() => match serde_json::to_string(&to_page) {
                    Ok(text) => Message::text(text),
                    Err(_) => continue,
                },
                Ok(()) = changed.changed() => {
                    let (version, news) = self.board.since(seen);
                    seen = version;
                    for text in news {
                        if sink.feed(Message::Text(text)).await.is_err() {
                            return;
                        }
                    }
                    if sink.flush().await.is_err() {
                        return;
                    }
                    continue;
                }
                _ = ping.tick() => Message::Ping(Default::default()),
                Some(frame) = printed.recv() => Message::binary(frame),
                else => return,
            };
            if sink.send(message).await.is_err() {
                return;
            }
        }
    }
}

/// Send what a terminal prints as fast as the page draws it. A page that is slower
/// than the terminal isn't waited for: its feed starts again with the screen.
async fn send_feed(feed: u32, mut events: PaneFeed, print: mpsc::Sender<Vec<u8>>, room: &Room) {
    while let Some(event) = events.next().await {
        let output: &[u8] = match &event {
            PaneEvent::Screen { cols, rows, bytes } => {
                let reset = Frame::Reset {
                    cols: *cols,
                    rows: *rows,
                };
                if print.send(reset.encode(feed)).await.is_err() {
                    return;
                }
                bytes
            }
            PaneEvent::Output(bytes) => bytes,
        };
        for piece in output.chunks(PIECE) {
            room.take(piece.len()).await;
            if print.send(Frame::Output(piece).encode(feed)).await.is_err() {
                return;
            }
        }
    }
}
