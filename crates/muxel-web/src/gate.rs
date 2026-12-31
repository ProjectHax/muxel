//! The server on the port from Settings, in the window that has it.
//!
//! It answers for no workspace itself. It decides who may come in, serves the
//! page, and passes the rest on to the window that has the workspace open. All
//! that anyone can reach without signing in is here: the page (the same for
//! everyone), the certificate to trust, and signing in.

use crate::files::{no_answer, refused};
use crate::panel::Words;
use crate::proto::{
    RelayedPage, SessionState, SignedIn, WantedPage, WorkspaceEntry, WorkspaceName,
};
use crate::relay::{self, Relay};
use crate::room::Room;
use crate::secrets::{self, Access, Attempts, Key};
use crate::serve::{ANSWER_PROOF, NONCE, PATIENCE, PEER, Peer, REQUEST_PROOF, Stop, proof, serve};
use crate::window::{Endpoint, FromBrowser, read_endpoint, reply};
use crate::{host, tls};
use anyhow::{Context as _, Result};
use axum::body::{Body, HttpBody as _};
use axum::extract::{DefaultBodyLimit, FromRequest as _, Path, Request, State as Shared};
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{any, delete, get, post};
use axum::{Extension, Json, Router};
use futures::StreamExt as _;
use hyper::client::conn::http1::SendRequest;
use hyper_util::rt::TokioIo;
use muxel_core::web::{
    LocalPage, Network, PANEL_COOKIE, RELAY_PORTS, TEXT_SIZE_COOKIE, WebConfig, host_is_ours,
    may_connect, origin_is_ours,
};
use muxel_store::web as files;
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq as _;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use uuid::Uuid;

/// The page, built from `ui/`.
#[derive(rust_embed::RustEmbed)]
#[folder = "dist"]
struct Page;

/// Checking a password takes memory and time on purpose.
const MAX_SIGNING_IN: usize = 2;
/// How soon a live connection ends after its browser is signed out, and a new
/// certificate is used.
const RECHECK: Duration = Duration::from_secs(2);
/// How long a new window gets to open a workspace before another one may be started.
const OPENING: Duration = Duration::from_secs(20);
/// How often to look for a renewed certificate or a new address of this computer.
const RENEW_CHECK: Duration = Duration::from_secs(60);

pub(crate) struct Gate {
    pub(crate) config: WebConfig,
    /// What it listens on.
    pub(crate) address: IpAddr,
    names: Vec<String>,
    /// Who may connect; see [`may_connect`].
    allowed: Vec<Network>,
    /// The last one who may not, to say so in the log just once.
    turned_away: Mutex<Option<IpAddr>>,
    tls: RwLock<Arc<ServerConfig>>,
    attempts: Mutex<Attempts>,
    signing_in: Arc<Semaphore>,
    /// Workspaces that a window was asked to open, and when.
    opening: Mutex<HashMap<Uuid, Instant>>,
    app: async_channel::Sender<FromBrowser>,
    words: Words,
    relay: Relay,
    pub(crate) stop: Stop,
}

impl Gate {
    /// Whether to talk at all to whoever connected from `from`.
    fn lets_in(&self, stream: &TcpStream, from: IpAddr) -> bool {
        let to = stream.local_addr().ok().map(|at| at.ip());
        let may = may_connect(&self.allowed, from, to);
        if !may && self.turned_away.lock().replace(from) != Some(from) {
            log::info!("web panel: {from} isn't on the list of who may connect");
        }
        may
    }
}

/// A port that is listened on: the panel's own, or one for a page that it relays.
#[derive(Clone)]
pub(crate) struct Door {
    pub(crate) gate: Arc<Gate>,
    pub(crate) port: u16,
    pub(crate) stop: Stop,
}

/// Listen on `address` until `stop`. Returns once it listens, with what serves.
pub(crate) async fn open(
    config: WebConfig,
    address: SocketAddr,
    app: async_channel::Sender<FromBrowser>,
    words: Words,
    stop: Stop,
) -> Result<impl Future<Output = ()> + Send + 'static> {
    let allowed = config.allowed();
    let allowed = allowed.map_err(|problem| anyhow::anyhow!("{problem:?}"))?;
    let listener = TcpListener::bind(address).await?;
    let gate = Arc::new(Gate {
        allowed,
        turned_away: Mutex::default(),
        names: host::names(&config.hostnames),
        tls: RwLock::new(tls::server_config(&config)?),
        address: address.ip(),
        config,
        attempts: Mutex::default(),
        signing_in: Arc::new(Semaphore::new(MAX_SIGNING_IN)),
        opening: Mutex::default(),
        app,
        words,
        relay: Relay::default(),
        stop: stop.clone(),
    });
    let app = router(gate.clone());
    let door = Door {
        port: gate.config.port,
        gate: gate.clone(),
        stop,
    };
    Ok(async move {
        tokio::spawn(keep_certificate_current(gate));
        accept(listener, door, app).await;
    })
}

fn router(gate: Arc<Gate>) -> Router {
    Router::new()
        .route("/api/session", get(session))
        .route(
            "/api/sign-in",
            post(sign_in).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .route("/api/sign-out", post(sign_out))
        .route(
            "/api/workspaces",
            get(workspaces)
                .post(new_workspace)
                .layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .route("/api/workspaces/{workspace}", delete(delete_workspace))
        .route("/api/workspaces/{workspace}/open", post(open_workspace))
        .route(
            "/api/relay",
            post(relay_page).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/words.json", get(words))
        .route("/w/{workspace}/{*path}", any(pass_on))
        .route("/certificate.crt", get(certificate))
        .fallback(get(page))
        .layer(from_fn_with_state(gate.clone(), guard))
        .with_state(gate)
}

async fn keep_certificate_current(gate: Arc<Gate>) {
    let mut stop = gate.stop.clone();
    let mut looked = (tls::made_at(), Instant::now());
    loop {
        tokio::select! {
            () = tokio::time::sleep(RECHECK) => {}
            () = stop.stopped() => return,
        }
        // Settings, in any window, may have thrown muxel's own away.
        if tls::made_at() == looked.0 && looked.1.elapsed() < RENEW_CHECK {
            continue;
        }
        let config = gate.config.clone();
        match tokio::task::spawn_blocking(move || tls::server_config(&config)).await {
            Ok(Ok(current)) => *gate.tls.write() = current,
            Ok(Err(error)) => log::warn!("web panel: keeping the old certificate: {error:#}"),
            Err(_) => {}
        }
        looked = (tls::made_at(), Instant::now());
    }
}

/// Answer with `app` whoever comes to `door`, until it is to stop.
pub(crate) async fn accept(listener: TcpListener, door: Door, app: Router) {
    let room = Room::new();
    let mut stop = door.stop.clone();
    loop {
        let accepted = tokio::select! {
            accepted = async {
                let place = room.free().await;
                (place, listener.accept().await)
            } => accepted,
            () = stop.stopped() => return,
        };
        match accepted {
            (place, Ok((stream, from))) => {
                if !door.gate.lets_in(&stream, from.ip()) {
                    continue;
                }
                let Some(place) = room.give(place, from.ip()) else {
                    continue;
                };
                let (door, app) = (door.clone(), app.clone());
                tokio::spawn(async move {
                    let _place = place;
                    connection(stream, from, door, app).await;
                });
            }
            (_, Err(error)) => {
                log::warn!("web panel: {error}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
}

/// HTTPS and HTTP share the port: a TLS connection always starts with this byte,
/// and an HTTP request never does.
const TLS_HANDSHAKE: u8 = 0x16;

async fn connection(stream: TcpStream, from: SocketAddr, door: Door, app: Router) {
    let Door { gate, stop, .. } = &door;
    let _ = stream.set_nodelay(true);
    let mut first = [0u8];
    let peeked = tokio::time::timeout(PATIENCE, stream.peek(&mut first)).await;
    if !matches!(peeked, Ok(Ok(1))) {
        return;
    }
    let mut peer = Peer {
        address: from.ip().to_canonical(),
        tls: false,
    };
    if first[0] == TLS_HANDSHAKE {
        let acceptor = TlsAcceptor::from(gate.tls.read().clone());
        match tokio::time::timeout(PATIENCE, acceptor.accept(stream)).await {
            Ok(Ok(stream)) => {
                peer.tls = true;
                serve(stream, app, peer, stop.clone()).await;
            }
            // Browsers do this each time they show the certificate warning.
            Ok(Err(error)) => log::debug!("web panel: {error}"),
            Err(_) => {}
        }
    } else if gate.config.allow_http {
        serve(stream, app, peer, stop.clone()).await;
    } else {
        let stop = stop.clone();
        let app = Router::new().fallback(to_https).with_state(door);
        serve(stream, app, peer, stop).await;
    }
}

async fn to_https(Shared(door): Shared<Door>, uri: Uri, headers: HeaderMap) -> Response {
    let Some(host) = our_host(&door.gate, &headers, door.port) else {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    };
    let path = uri.path_and_query().map_or("/", PathAndQuery::as_str);
    let to = format!("https://{host}{path}");
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, to), (header::CONNECTION, "close".into())],
    )
        .into_response()
}

/// The `Host` a request names, if it is the panel's at `port`.
pub(crate) fn our_host<'a>(gate: &Gate, headers: &'a HeaderMap, port: u16) -> Option<&'a str> {
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = hosts.next()?.to_str().ok()?;
    (hosts.next().is_none() && host_is_ours(host, port, &gate.names)).then_some(host)
}

/// `host` without its port, as an address has it.
pub(crate) fn without_port(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    }
}

/// What every request has to pass, and what every answer carries.
async fn guard(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    let Some(host) = our_host(&gate, headers, gate.config.port).map(str::to_string) else {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    };
    let header = |name: HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
    let only_reads = matches!(*request.method(), Method::GET | Method::HEAD);
    let path = request.uri().path();
    let about_the_app = path.starts_with("/api/") || path.starts_with("/w/");
    // Browsers say so when another site's page, or one on another port of this
    // computer, makes the request. Those get the page itself and nothing else.
    let from_elsewhere = header(HeaderName::from_static("sec-fetch-site"))
        .is_some_and(|site| !matches!(site, "same-origin" | "none"));
    if ((!only_reads || headers.contains_key(header::UPGRADE))
        && !origin_is_ours(header(header::ORIGIN), &host, peer.tls))
        || (about_the_app && from_elsewhere)
    {
        return StatusCode::FORBIDDEN.into_response();
    }

    let mut response = next.run(request).await;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        return response;
    }
    let (scheme, live) = match peer.tls {
        true => ("https", "wss"),
        false => ("http", "ws"),
    };
    let name = without_port(&host);
    // Only pages that muxel relays, which are sites of their own.
    let relayed: String = (1..=RELAY_PORTS)
        .map(|above| format!(" {scheme}://{name}:{}", gate.config.port + above))
        .collect();
    let policy = format!(
        "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
         img-src 'self' blob: data:; font-src 'self'; media-src 'self' blob:; \
         connect-src 'self' {live}://{host}; frame-src blob:{relayed}; manifest-src 'self'; \
         worker-src 'self'; \
         base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    let headers = response.headers_mut();
    if let Ok(policy) = HeaderValue::from_str(&policy) {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            HeaderName::from_static("cross-origin-opener-policy"),
            "same-origin",
        ),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

/// The cookie with half of a browser's session. Cookies ignore the port, so its
/// name has it, for two muxels on one computer. Over HTTPS the prefix makes browsers
/// refuse one that was set over HTTP, or for only some of the paths here.
fn cookie_name(gate: &Gate, peer: Peer) -> String {
    let prefix = if peer.tls { "__Host-" } else { "" };
    format!("{prefix}{PANEL_COOKIE}{}", gate.config.port)
}

/// The header with the other half; a live connection has it in its address.
const KEY: &str = "x-muxel-key";

fn shown_key(headers: &HeaderMap) -> Key<'_> {
    Key::Shown(headers.get(KEY).and_then(|key| key.to_str().ok()))
}

/// What a browser has in its cookies of that name.
fn cookies<'a>(headers: &'a HeaderMap, name: &'a str) -> impl Iterator<Item = &'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        // Any page on this computer can add one with letters that aren't ASCII.
        .flat_map(|value| value.as_bytes().split(|byte| *byte == b';'))
        .filter_map(|cookie| std::str::from_utf8(cookie).ok()?.trim().split_once('='))
        .filter_map(move |(cookie, value)| (cookie == name).then_some(value))
}

/// As long as browsers keep a cookie at most.
const KEPT_SECONDS: u64 = 400 * 24 * 60 * 60;

/// The page's own cookie with the size of a device's letters, set once more from here:
/// Safari forgets one that a page has set after seven days.
fn text_size_again(headers: &HeaderMap) -> Option<HeaderValue> {
    let size: f32 = cookies(headers, TEXT_SIZE_COOKIE).next()?.parse().ok()?;
    let kept = format!("Path=/; Max-Age={KEPT_SECONDS}; SameSite=Strict");
    let cookie = format!("{TEXT_SIZE_COOKIE}={size}; {kept}");
    (1.0..100.0)
        .contains(&size)
        .then(|| cookie.parse().ok())
        .flatten()
}

pub(crate) fn access(gate: &Gate, peer: Peer, headers: &HeaderMap, key: Key) -> Access {
    let name = cookie_name(gate, peer);
    let tokens: Vec<&str> = cookies(headers, &name).collect();
    let open = gate.config.listen_on(false).is_ok();
    secrets::access(&tokens, key, peer.tls, open)
}

/// What a browser that may use the panel sends along. Nothing is read for one that may
/// not, and nobody is waited for: whoever never sends the rest would keep their place for
/// good.
#[allow(
    clippy::result_large_err,
    reason = "Callers return the HTTP response directly"
)]
async fn told<T: serde::de::DeserializeOwned>(
    gate: &Gate,
    peer: Peer,
    request: Request,
) -> Result<T, Response> {
    let headers = request.headers();
    if access(gate, peer, headers, shown_key(headers)) == Access::Refused {
        return Err(StatusCode::UNAUTHORIZED.into_response());
    }
    said(request).await
}

#[allow(
    clippy::result_large_err,
    reason = "Callers return the HTTP response directly"
)]
async fn said<T: serde::de::DeserializeOwned>(request: Request) -> Result<T, Response> {
    match tokio::time::timeout(PATIENCE, Json::<T>::from_request(request, &())).await {
        Ok(Ok(Json(said))) => Ok(said),
        Ok(Err(refused)) => Err(refused.into_response()),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT.into_response()),
    }
}

fn set_cookie(gate: &Gate, peer: Peer, value: &str, seconds: u64) -> String {
    let secure = if peer.tls { "; Secure" } else { "" };
    format!(
        "{}={value}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Strict{secure}",
        cookie_name(gate, peer)
    )
}

async fn session(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
) -> Json<SessionState> {
    let access = access(&gate, peer, &headers, shown_key(&headers));
    Json(SessionState {
        sign_in: access == Access::Refused,
        signed_in: matches!(access, Access::SignedIn(_)),
    })
}

#[derive(Deserialize)]
struct SignIn {
    password: String,
}

async fn sign_in(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let browser = request
        .headers()
        .get(header::USER_AGENT)
        .and_then(|agent| agent.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let password = match said(request).await {
        Ok(SignIn { password }) => password,
        Err(refused) => return refused,
    };
    let begun = gate.attempts.lock().begin(peer.address, Instant::now());
    if let Err(wait) = begun {
        let seconds = wait.as_secs() + 1;
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, seconds.to_string())],
        )
            .into_response();
    }
    let Ok(turn) = gate.signing_in.clone().acquire_owned().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let checked = tokio::task::spawn_blocking(move || {
        // Until it is done, even if the browser hangs up before that.
        let _turn = turn;
        secrets::sign_in(&password, &browser, peer)
    });
    match checked.await {
        Ok(Ok(Some(secrets::SignedIn { token, key }))) => {
            gate.attempts.lock().succeeded(peer.address);
            let cookie = set_cookie(&gate, peer, &token, KEPT_SECONDS);
            ([(header::SET_COOKIE, cookie)], Json(SignedIn { key })).into_response()
        }
        Ok(Ok(None)) => StatusCode::UNAUTHORIZED.into_response(),
        Ok(Err(error)) => {
            log::warn!("web panel: signing in: {error:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn sign_out(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
) -> Response {
    if let Access::SignedIn(id) = access(&gate, peer, &headers, shown_key(&headers))
        && let Err(error) = secrets::sign_out(id)
    {
        log::warn!("web panel: signing out: {error:#}");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let cookie = set_cookie(&gate, peer, "", 0);
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

async fn workspaces(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
) -> Response {
    if access(&gate, peer, &headers, shown_key(&headers)) == Access::Refused {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let index = muxel_store::load_workspaces_index();
    let entries = index.workspaces.iter().map(|workspace| async {
        let asked = tokio::time::timeout(Duration::from_secs(1), window_of(workspace.id));
        WorkspaceEntry {
            id: workspace.id,
            name: workspace.name.clone(),
            open: matches!(asked.await, Ok(Ok(_))),
            current: index.current == Some(workspace.id),
        }
    });
    Json(futures::future::join_all(entries).await).into_response()
}

async fn new_workspace(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let name = match told(&gate, peer, request).await {
        Ok(WorkspaceName { name }) => name,
        Err(refused) => return refused,
    };
    let (answer, answered) = reply();
    let asked = FromBrowser::NewWorkspace {
        name: name.clone(),
        answer,
    };
    if gate.app.send(asked).await.is_err() {
        return no_answer();
    }
    match answered.await {
        Ok(Ok(id)) => Json(WorkspaceEntry {
            id,
            name: name.trim().into(),
            open: false,
            current: false,
        })
        .into_response(),
        Ok(Err(why)) => refused(why),
        Err(_) => no_answer(),
    }
}

/// Delete a workspace that no window has open, with its layout. Projects are only
/// listed in it, so they stay.
async fn delete_workspace(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    Path(workspace): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    if access(&gate, peer, &headers, shown_key(&headers)) == Access::Refused {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let (answer, answered) = reply();
    let asked = FromBrowser::DeleteWorkspace { workspace, answer };
    if gate.app.send(asked).await.is_err() {
        return no_answer();
    }
    match answered.await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(why)) => refused(why),
        Err(_) => no_answer(),
    }
}

/// Have a muxel window open a workspace that none has open. It takes a while: the page
/// looks at the list again until it is there.
async fn open_workspace(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    Path(workspace): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    if access(&gate, peer, &headers, shown_key(&headers)) == Access::Refused {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let index = muxel_store::load_workspaces_index();
    if !index.workspaces.iter().any(|known| known.id == workspace) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if window_of(workspace).await.is_ok() {
        return StatusCode::NO_CONTENT.into_response();
    }
    {
        // Asked twice, it would open twice.
        let mut opening = gate.opening.lock();
        opening.retain(|_, asked| asked.elapsed() < OPENING);
        if opening.contains_key(&workspace) {
            return StatusCode::ACCEPTED.into_response();
        }
        opening.insert(workspace, Instant::now());
    }
    match gate.app.send(FromBrowser::OpenWorkspace(workspace)).await {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// Give a page of this computer a port where the browser can get at it.
async fn relay_page(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let url = match told(&gate, peer, request).await {
        Ok(WantedPage { url }) => url,
        Err(refused) => return refused,
    };
    let Some(page) = LocalPage::parse(&url) else {
        return refused("muxel only relays http:// pages of the computer it runs on".into());
    };
    let own = gate.config.port..=gate.config.port + RELAY_PORTS;
    if own.contains(&page.port) {
        return refused("That is the web panel itself".into());
    }
    match gate.relay.port_for(&gate, &page).await {
        Ok(port) => Json(RelayedPage {
            port,
            answers: relay::answers(&page).await,
            rest: page.rest,
        })
        .into_response(),
        Err(error) => refused(format!("{error:#}")),
    }
}

/// Headers of a browser's request that the other window hears about. Neither half
/// of its session is among them.
const PASSED_ON: [HeaderName; 7] = [
    header::ACCEPT,
    header::CONTENT_LENGTH,
    header::CONTENT_TYPE,
    header::IF_NONE_MATCH,
    header::IF_RANGE,
    header::RANGE,
    header::USER_AGENT,
];
const PASSED_ON_TO_UPGRADE: [HeaderName; 4] = [
    header::CONNECTION,
    header::UPGRADE,
    header::SEC_WEBSOCKET_KEY,
    header::SEC_WEBSOCKET_VERSION,
];

/// Pass a request about a workspace on to the window that has it open.
async fn pass_on(
    Shared(gate): Shared<Arc<Gate>>,
    Extension(peer): Extension<Peer>,
    Path((workspace, _)): Path<(Uuid, String)>,
    mut request: Request,
) -> Response {
    let upgrades = request.headers().contains_key(header::UPGRADE);
    let uri = request.uri().clone();
    // `/w/<id>/rest?query` without the first two parts, as it was written.
    let target = uri.path_and_query().map_or("/", PathAndQuery::as_str);
    let mut rest = target.splitn(4, '/').nth(3).unwrap_or_default();
    let key = if upgrades {
        // A page can't add a header to this one. The query is only for the key.
        rest = rest.split('?').next().unwrap_or_default();
        let query = uri.query().unwrap_or_default();
        Key::Shown(query.split('&').find_map(|part| part.strip_prefix("key=")))
    } else if rest.starts_with("icons/") {
        Key::NotNeeded
    } else {
        shown_key(request.headers())
    };
    let access = access(&gate, peer, request.headers(), key);
    if access == Access::Refused {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let browser = hyper::upgrade::on(&mut request);
    let (from, body) = request.into_parts();
    let mut to = Request::builder()
        .method(from.method)
        .uri(format!("/{rest}"))
        .header(PEER, peer.address.to_string());
    let extra: &[HeaderName] = if upgrades { &PASSED_ON_TO_UPGRADE } else { &[] };
    for name in PASSED_ON.iter().chain(extra) {
        if let Some(value) = from.headers.get(name) {
            to = to.header(name, value);
        }
    }
    let Ok(to) = to.body(body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut response = match ask_window(workspace, to).await {
        Ok(response) => response,
        Err(error) => {
            log::debug!("web panel: {error:#}");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let window = hyper::upgrade::on(&mut response);
        let mut stop = gate.stop.clone();
        tokio::spawn(async move {
            let (Ok(browser), Ok(window)) = tokio::join!(browser, window) else {
                return;
            };
            let (mut browser, mut window) = (TokioIo::new(browser), TokioIo::new(window));
            tokio::select! {
                _ = tokio::io::copy_bidirectional(&mut browser, &mut window) => {}
                () = signed_out(access) => {}
                () = stop.stopped() => {}
            }
        });
        return response;
    }
    response.map(|body| while_allowed(body, access))
}

/// `body`, for as long as a browser let in with `access` may stay.
pub(crate) fn while_allowed(body: Body, access: Access) -> Body {
    if body.is_end_stream() {
        return body;
    }
    let rest = body.into_data_stream();
    Body::from_stream(rest.take_until(Box::pin(signed_out(access))))
}

/// Returns when a browser let in with `access` no longer may be.
pub(crate) async fn signed_out(access: Access) {
    loop {
        tokio::time::sleep(RECHECK).await;
        if !secrets::still_allowed(access) {
            return;
        }
    }
}

/// The connection to a window, and the token both know.
type ToWindow = (SendRequest<Body>, String);

/// Connect to the window that has `workspace` open. It has to show that it is one
/// before it is told anything: after a crash, any program could be listening on the
/// port that a window left.
async fn window_of(workspace: Uuid) -> Result<ToWindow> {
    let path = files::endpoint_path(workspace).context("no data directory")?;
    let Endpoint { port, token } = read_endpoint(&path).context("the workspace isn't open")?;
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    let _ = stream.set_nodelay(true);
    let (mut window, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection.with_upgrades());
    let mut alive = Request::get("/alive").body(Body::empty())?;
    let nonce = sign(&mut alive, &token)?;
    let answer = window.send_request(alive).await?;
    let expected = proof("answer", &token, &nonce);
    let given = answer.headers().get(ANSWER_PROOF);
    let given = given.map_or(&b""[..], HeaderValue::as_bytes);
    anyhow::ensure!(
        bool::from(expected.as_bytes().ct_eq(given)),
        "something else listens on the port of a window that is gone"
    );
    Ok((window, token))
}

/// Show in `request` that it comes from a muxel window. Returns the nonce that the
/// answer has to be made with.
fn sign(request: &mut Request, token: &str) -> Result<String> {
    let nonce = secrets::random_token()?;
    let proves = proof("request", token, &nonce);
    let headers = request.headers_mut();
    headers.insert(header::HOST, HeaderValue::from_static("muxel"));
    headers.insert(NONCE, HeaderValue::from_str(&nonce)?);
    headers.insert(REQUEST_PROOF, HeaderValue::from_str(&proves)?);
    Ok(nonce)
}

/// Ask the window that has `workspace` open.
async fn ask_window(workspace: Uuid, mut request: Request) -> Result<Response> {
    let window = tokio::time::timeout(Duration::from_secs(3), window_of(workspace));
    let (mut window, token) = window.await??;
    sign(&mut request, &token)?;
    window.ready().await?;
    let mut response = window.send_request(request).await?;
    response.headers_mut().remove(ANSWER_PROOF);
    Ok(response.map(Body::new))
}

/// The authority's certificate, for a device to trust.
async fn certificate(Shared(gate): Shared<Arc<Gate>>) -> Response {
    match tls::authority_der(&gate.config) {
        Some(der) => (
            [
                (header::CONTENT_TYPE, "application/x-x509-ca-cert"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"muxel.crt\"",
                ),
            ],
            der,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A file of the page. A debug build looks for a newer one where it was built, so
/// that working on the page takes a reload rather than another build of muxel.
fn part_of_page(name: &str) -> Option<Cow<'static, [u8]>> {
    #[cfg(debug_assertions)]
    {
        use std::path::{Component, Path};
        let inside = Path::new(name)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        let built = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/dist")).join(name);
        if inside && let Ok(data) = std::fs::read(built) {
            return Some(data.into());
        }
    }
    Page::get(name).map(|file| file.data)
}

/// The licenses of the packages that are in the page.
pub fn page_licenses() -> String {
    let text = part_of_page("licenses.txt").unwrap_or_default();
    String::from_utf8_lossy(&text).into_owned()
}

/// What the page says, in muxel's language.
async fn words(Shared(gate): Shared<Arc<Gate>>, headers: HeaderMap) -> Response {
    let words = (gate.words)().into_bytes();
    part("application/json", "no-cache", words.into(), &headers)
}

async fn page(uri: Uri, headers: HeaderMap) -> Response {
    let name = match uri.path().trim_start_matches('/') {
        "" => "index.html",
        name => name,
    };
    let Some(data) = part_of_page(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let kind = match name.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    };
    // The names in `assets/` change with what is in them.
    let caching = if name.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let mut response = part(kind, caching, data, &headers);
    if name == "index.html"
        && let Some(cookie) = text_size_again(&headers)
    {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

/// `data`, unless the browser has it already.
fn part(
    kind: &'static str,
    caching: &'static str,
    data: Cow<'static, [u8]>,
    headers: &HeaderMap,
) -> Response {
    let tag = format!("\"{}\"", &hex::encode(Sha256::digest(&data))[..32]);
    let seen = headers.get(header::IF_NONE_MATCH);
    let caching = [
        (header::CACHE_CONTROL, caching.to_string()),
        (header::ETAG, tag.clone()),
    ];
    if seen.is_some_and(|seen| seen.as_bytes() == tag.as_bytes()) {
        return (StatusCode::NOT_MODIFIED, caching).into_response();
    }
    let kind = [(header::CONTENT_TYPE, kind)];
    (caching, kind, data.into_owned()).into_response()
}
