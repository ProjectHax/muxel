//! Pages that programs on this computer serve for it alone, such as a site somebody
//! is working on, for a browser that is somewhere else.
//!
//! Each gets a port of its own, right above the panel's, so to the browser it is
//! another site than the panel: it can't read the panel or do anything there. Only
//! what listens on this computer's own addresses is reached, and only by a browser
//! that may use the panel. Which page a port is for is said over the panel's API and
//! never by a request to the port itself.

use crate::gate::{Door, Gate, accept, access, our_host, signed_out, while_allowed, without_port};
use crate::ports;
use crate::secrets::{Access, Key};
use crate::serve::{Peer, Stop, Stopper, stopper};
use anyhow::{Context as _, Result};
use axum::body::Body;
use axum::extract::{Request, State as Shared};
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse as _, Response};
use axum::{Extension, Router};
use hyper_util::rt::TokioIo;
use muxel_core::web::{
    LocalPage, RELAY_PORTS, cookie_from_page, cookies_for_page, may_relay_to, origin_is_ours,
    policy_for_frame,
};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};

/// How long a program gets to take a connection. It is on this computer.
const CONNECT: Duration = Duration::from_secs(3);

/// A server whose pages are relayed, and the port that is for it.
struct Relayed {
    page: LocalPage,
    port: u16,
    /// When a browser last asked for something there.
    asked: Arc<Mutex<Instant>>,
    serving: tokio::task::JoinHandle<()>,
    stopper: Stopper,
}

#[derive(Default)]
pub(crate) struct Relay(tokio::sync::Mutex<Vec<Relayed>>);

impl Relay {
    /// The port that `page`'s server is relayed at from now on, the one it had before if
    /// it can. The page that nobody asked for the longest time makes room, if none is left.
    pub(crate) async fn port_for(&self, gate: &Arc<Gate>, page: &LocalPage) -> Result<u16> {
        let mut all = self.0.lock().await;
        let same = |one: &&mut Relayed| one.page.authority() == page.authority();
        if let Some(there) = all.iter_mut().find(same) {
            *there.asked.lock() = Instant::now();
            return Ok(there.port);
        }
        let server = page.authority();
        let (listener, port) = loop {
            match free_port(gate, &server, &all).await? {
                Some(found) => break found,
                // Other pages have them all, or other programs the rest.
                None => {
                    let oldest = (0..all.len()).min_by_key(|&at| *all[at].asked.lock());
                    let at = oldest.context("every port for pages is taken")?;
                    close(all.swap_remove(at)).await;
                }
            }
        };
        let second_hand = ports::give(port, &server)?;
        let asked = Arc::new(Mutex::new(Instant::now()));
        let (stopper, stop) = stopper();
        let stop = stop.or(&gate.stop);
        let door = Door {
            gate: gate.clone(),
            port,
            stop: stop.clone(),
        };
        let app = Router::new().fallback(relay).with_state(Arc::new(To {
            gate: gate.clone(),
            page: page.clone(),
            port,
            stop,
            asked: asked.clone(),
            cleared: second_hand.then(Mutex::default),
        }));
        all.push(Relayed {
            page: page.clone(),
            port,
            asked,
            serving: tokio::spawn(accept(listener, door, app)),
            stopper,
        });
        Ok(port)
    }
}

/// Its port is free once this returns.
async fn close(relayed: Relayed) {
    drop(relayed.stopper);
    let _ = relayed.serving.await;
}

async fn free_port(
    gate: &Gate,
    server: &str,
    taken: &[Relayed],
) -> Result<Option<(TcpListener, u16)>> {
    let first = gate.config.port + 1;
    for port in ports::for_page(server, first..=gate.config.port + RELAY_PORTS)? {
        if taken.iter().any(|one| one.port == port) {
            continue;
        }
        let at = SocketAddr::new(gate.address, port);
        if let Ok(listener) = TcpListener::bind(at).await {
            return Ok(Some((listener, port)));
        }
    }
    Ok(None)
}

/// Whether something answers there, for the page to say so rather than show nothing.
pub(crate) async fn answers(page: &LocalPage) -> bool {
    connect(page).await.is_ok()
}

async fn connect(page: &LocalPage) -> Result<TcpStream> {
    let mut last = anyhow::anyhow!("not an address of this computer");
    // Some servers listen on only one of the two addresses that `localhost` is.
    for address in page.addresses() {
        if !may_relay_to(address) {
            continue;
        }
        let connecting = TcpStream::connect((address, page.port));
        match tokio::time::timeout(CONNECT, connecting).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(error)) => last = error.into(),
            Err(late) => last = late.into(),
        }
    }
    Err(last)
}

/// What a port is for.
struct To {
    gate: Arc<Gate>,
    page: LocalPage,
    port: u16,
    stop: Stop,
    asked: Arc<Mutex<Instant>>,
    /// If another page had the port before: those who were told to forget it.
    cleared: Option<Mutex<HashSet<(Access, IpAddr)>>>,
}

/// Of one connection only, or about who is at the other end of it.
const NOT_PASSED_ON: [HeaderName; 9] = [
    header::HOST,
    header::CONNECTION,
    header::COOKIE,
    header::EXPECT,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];
/// The same, or what would say something about the address that the page shares with
/// the panel.
const NOT_ANSWERED: [HeaderName; 13] = [
    header::ALT_SVC,
    header::CACHE_CONTROL,
    header::CONNECTION,
    header::CONTENT_SECURITY_POLICY,
    header::EXPIRES,
    header::LOCATION,
    header::PRAGMA,
    header::PROXY_AUTHENTICATE,
    header::SET_COOKIE,
    header::STRICT_TRANSPORT_SECURITY,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
    header::X_FRAME_OPTIONS,
];

/// A browser that may see the page.
struct Admitted {
    /// The name it has for this computer.
    host: String,
    access: Access,
    /// It may have things of another page that had this port.
    clears: bool,
}

/// Who asks, if they may.
fn admitted(
    to: &To,
    peer: Peer,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Admitted, StatusCode> {
    let Some(host) = our_host(&to.gate, headers, to.port) else {
        return Err(StatusCode::MISDIRECTED_REQUEST);
    };
    let access = access(&to.gate, peer, headers, Key::NotNeeded);
    if access == Access::Refused {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let site = header("sec-fetch-site");
    let only_reads = matches!(*method, Method::GET | Method::HEAD);
    let changes = !only_reads || headers.contains_key(header::UPGRADE);
    let own = site == Some("same-origin") || origin_is_ours(header("origin"), host, peer.tls);
    // Browsers don't say it over HTTP.
    let opens = header("sec-fetch-mode").is_none_or(|mode| mode == "navigate");
    // The panel's page shows this one in a frame. Pages on the other ports are the same
    // site to a browser as well, and may only have links to it.
    let from_elsewhere = match site {
        Some("same-origin" | "none") | None => false,
        Some("same-site") => !opens,
        Some(_) => true,
    };
    // A service worker would go on answering for this port when that is another page's.
    if from_elsewhere || (changes && !own) || headers.contains_key("service-worker") {
        return Err(StatusCode::FORBIDDEN);
    }
    let clears = match &to.cleared {
        None => false,
        Some(cleared) => {
            let browser = (access, peer.address);
            let mut cleared = cleared.lock();
            // What asks before the page was opened belongs to the one that was here.
            if !opens && !cleared.contains(&browser) {
                return Err(StatusCode::FORBIDDEN);
            }
            cleared.insert(browser)
        }
    };
    *to.asked.lock() = Instant::now();
    Ok(Admitted {
        host: without_port(host).to_string(),
        access,
        clears,
    })
}

async fn relay(
    Shared(to): Shared<Arc<To>>,
    Extension(peer): Extension<Peer>,
    mut request: Request,
) -> Response {
    let admitted = admitted(&to, peer, request.method(), request.headers());
    let Admitted {
        host,
        access,
        clears,
    } = match admitted {
        Ok(admitted) => admitted,
        Err(StatusCode::UNAUTHORIZED) => {
            return said(StatusCode::UNAUTHORIZED, "Sign in to muxel first.");
        }
        Err(refused) => return refused.into_response(),
    };
    let scheme = if peer.tls { "https" } else { "http" };
    let here = format!("{scheme}://{host}:{}", to.port);
    let upgrades = request.headers().contains_key(header::UPGRADE);
    let browser = hyper::upgrade::on(&mut request);
    let Some(asked) = passed_on(&to.page, &here, request, upgrades) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let answer = tokio::select! {
        answer = send(&to.page, asked) => answer,
        () = signed_out(access) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    let mut answer = match answer {
        Ok(answer) => answer,
        Err(error) => {
            log::debug!("web panel: {}: {error:#}", to.page.authority());
            let what = format!(
                "Nothing answers at {} on the computer muxel runs on.",
                to.page.authority()
            );
            return said(StatusCode::BAD_GATEWAY, what);
        }
    };
    let framed_by = format!(
        "frame-ancestors 'self' {scheme}://{host}:{}",
        to.gate.config.port
    );
    let mut headers = answered(&to.page, &here, answer.headers(), peer.tls, &framed_by);
    if answer.status() == StatusCode::SWITCHING_PROTOCOLS {
        let page = hyper::upgrade::on(&mut answer);
        let mut stop = to.stop.clone();
        tokio::spawn(async move {
            let (Ok(browser), Ok(page)) = tokio::join!(browser, page) else {
                return;
            };
            let (mut browser, mut page) = (TokioIo::new(browser), TokioIo::new(page));
            tokio::select! {
                _ = tokio::io::copy_bidirectional(&mut browser, &mut page) => {}
                () = signed_out(access) => {}
                () = stop.stopped() => {}
            }
        });
        for name in [header::CONNECTION, header::UPGRADE] {
            if let Some(value) = answer.headers().get(&name) {
                headers.insert(name, value.clone());
            }
        }
    }
    if clears {
        headers.insert(CLEAR_SITE_DATA, FORGET);
    }
    // A page can go on being told things for as long as it is open.
    let mut answer = answer.map(|body| while_allowed(body, access));
    *answer.headers_mut() = headers;
    answer
}

const CLEAR_SITE_DATA: HeaderName = HeaderName::from_static("clear-site-data");
/// All but the cookies: the panel's would go with them.
const FORGET: HeaderValue = HeaderValue::from_static("\"cache\", \"storage\"");

fn said(status: StatusCode, what: impl Into<String>) -> Response {
    let kind = [(header::CONTENT_TYPE, "text/plain; charset=utf-8")];
    (status, kind, what.into()).into_response()
}

/// The request as the page's server would get it from a browser on this computer.
fn passed_on(page: &LocalPage, here: &str, request: Request, upgrades: bool) -> Option<Request> {
    let (from, body) = request.into_parts();
    let target = from.uri.path_and_query().map_or("/", PathAndQuery::as_str);
    let mut to = Request::new(body);
    *to.method_mut() = from.method;
    *to.uri_mut() = target.parse::<Uri>().ok()?;
    let there = format!("http://{}", page.authority());
    let headers = to.headers_mut();
    for (name, value) in &from.headers {
        if NOT_PASSED_ON.contains(name) || name.as_str().starts_with("x-muxel-") {
            continue;
        }
        // It would refuse what seems to come from another site.
        let its_own = (*name == header::ORIGIN || *name == header::REFERER)
            .then(|| value.to_str().ok()?.strip_prefix(here))
            .flatten()
            .filter(|rest| rest.is_empty() || rest.starts_with('/'));
        let value = match its_own {
            Some(rest) => HeaderValue::from_str(&format!("{there}{rest}")).ok()?,
            None => value.clone(),
        };
        headers.append(name, value);
    }
    let cookies = from.headers.get_all(header::COOKIE).iter();
    let cookies: Vec<&str> = cookies.filter_map(text).collect();
    if let Some(cookies) = cookies_for_page(&cookies.join("; ")) {
        let cookies = HeaderValue::from_bytes(cookies.as_bytes()).ok()?;
        headers.insert(header::COOKIE, cookies);
    }
    headers.insert(header::HOST, HeaderValue::from_str(&page.authority()).ok()?);
    if upgrades {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        for wanted in from.headers.get_all(header::UPGRADE) {
            headers.append(header::UPGRADE, wanted.clone());
        }
    }
    Some(to)
}

/// What a header says. Cookies can have letters that aren't ASCII.
fn text(value: &HeaderValue) -> Option<&str> {
    std::str::from_utf8(value.as_bytes()).ok()
}

async fn send(page: &LocalPage, request: Request) -> Result<Response> {
    let stream = connect(page).await?;
    let (mut server, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection.with_upgrades());
    Ok(server.send_request(request).await?.map(Body::new))
}

/// The answer's headers, as those of a site at `here` that only the panel may frame.
fn answered(
    page: &LocalPage,
    here: &str,
    from: &HeaderMap,
    tls: bool,
    framed_by: &str,
) -> HeaderMap {
    let mut to = HeaderMap::new();
    for (name, value) in from {
        // It would clear the panel's cookies too.
        if NOT_ANSWERED.contains(name) || *name == CLEAR_SITE_DATA {
            continue;
        }
        to.append(name, value.clone());
    }
    let mut add = |name: HeaderName, text: String| {
        if let Ok(value) = HeaderValue::from_bytes(text.as_bytes()) {
            to.append(name, value);
        }
    };
    for cookie in from.get_all(header::SET_COOKIE).iter().filter_map(text) {
        if let Some(cookie) = cookie_from_page(cookie, tls) {
            add(header::SET_COOKIE, cookie);
        }
    }
    if let Some(location) = from.get(header::LOCATION).and_then(text) {
        let moved = page
            .same_server(location)
            .map(|rest| format!("{here}{rest}"));
        add(
            header::LOCATION,
            moved.unwrap_or_else(|| location.to_string()),
        );
    }
    for policy in from
        .get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .filter_map(text)
    {
        if let Some(policy) = policy_for_frame(policy) {
            add(header::CONTENT_SECURITY_POLICY, policy);
        }
    }
    add(header::CONTENT_SECURITY_POLICY, framed_by.to_string());
    // Another page may have this port one day.
    add(header::CACHE_CONTROL, "no-store".to_string());
    to
}
