//! The panel as a browser sees it, and as somebody who shouldn't get in does.

use muxel_core::Uuid;
use muxel_core::web::{RELAY_PORTS, WebConfig, WithoutPassword};
use muxel_store::test_support::TestRoot;
use muxel_web::{
    Ask, Command, Contents, FileOf, FromBrowser, Html, PaneEvent, Panel, Problem, Role, State,
    Told, UploadTo, Workspace,
};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio_rustls::rustls;
use tungstenite::Message;

#[path = "panel/relay.rs"]
mod relay;

/// Its own storage, and a free port.
struct Home {
    _root: TestRoot,
    dir: PathBuf,
    port: u16,
}

/// One with room above it for pages of this computer. It is lower than those that a
/// system gives to whoever asks for any port: macOS and Windows give them out in turn, so
/// a site that a test starts would get one of those above the panel's.
fn free_port() -> u16 {
    static TRIED: AtomicU16 = AtomicU16::new(0);
    static FIRST: LazyLock<u16> = LazyLock::new(|| Uuid::new_v4().as_fields().1 % 750);
    loop {
        let nth = (*FIRST + TRIED.fetch_add(1, Ordering::Relaxed)) % 750;
        let port = 20_000 + nth * 16;
        let mut all = port..=port + RELAY_PORTS;
        if all.all(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()) {
            return port;
        }
    }
}

impl Home {
    fn new(change: impl FnOnce(&mut WebConfig)) -> Self {
        let dir = std::env::temp_dir().join(format!("muxel-web-{}", Uuid::new_v4()));
        let root = muxel_store::test_support::set_root(dir.clone());
        let port = free_port();
        let mut config = WebConfig {
            enabled: true,
            allow_http: true,
            port,
            without_password: WithoutPassword::ThisComputer,
            ..WebConfig::default()
        };
        change(&mut config);
        muxel_store::web::save_config(&config).unwrap();
        Self {
            _root: root,
            dir,
            port,
        }
    }

    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn origin(&self) -> String {
        format!("http://{}", self.host())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A window with a pretend app behind it.
struct App {
    panel: Arc<Panel>,
    workspace: Uuid,
    /// The workspaces that it was to open a window for.
    opened: Arc<Mutex<Vec<Uuid>>>,
}

impl App {
    fn start(name: &str) -> Self {
        let workspace = Uuid::new_v4();
        let index = muxel_core::WorkspacesIndex::default();
        muxel_store::update_workspaces_index(&index, |index| {
            index.workspaces.push(muxel_core::WorkspaceMeta {
                id: workspace,
                name: name.into(),
            });
        })
        .unwrap();
        let assets = Arc::new(|name: &str| (name == "icons/x.svg").then(|| b"<svg/>".to_vec()));
        let words = Arc::new(|| r#"{"lang":"de","words":{"Close":"Schließen"}}"#.to_string());
        let (panel, heard) = Panel::start(workspace, assets, words).unwrap();
        let panel = Arc::new(panel);
        let (app, name) = (Arc::downgrade(&panel), name.to_string());
        let opened: Arc<Mutex<Vec<Uuid>>> = Arc::default();
        let opens = opened.clone();
        std::thread::spawn(move || {
            while let Ok(said) = heard.recv_blocking() {
                let Some(panel) = app.upgrade() else { return };
                match said {
                    FromBrowser::Joined(..) => panel.publish(State::Workspace(Workspace {
                        id: workspace,
                        name: name.clone(),
                        host: "here".into(),
                        version: "1".into(),
                    })),
                    // Prints without end.
                    FromBrowser::Watch { answer, .. } => {
                        let screen = PaneEvent::Screen {
                            cols: 80,
                            rows: 24,
                            bytes: b"hello".to_vec(),
                        };
                        let more = std::iter::repeat_with(|| {
                            PaneEvent::Output(vec![b'x'; 100_000].into())
                        });
                        let events = futures::stream::iter(std::iter::once(screen).chain(more));
                        let _ = answer.send(Box::pin(events));
                    }
                    FromBrowser::Do {
                        command, answer, ..
                    } => match command {
                        Command::Type { .. } => answer.done(None),
                        Command::Paste { .. } => answer.refused("no"),
                        _ => drop(answer),
                    },
                    FromBrowser::Ask { ask, answer, .. } => {
                        let _ = answer.send(match ask {
                            Ask::Html { markdown } => Ok(Told::Html(Html { html: markdown })),
                            _ => Err("no".into()),
                        });
                    }
                    FromBrowser::Read { file, answer } => {
                        let _ = answer.send(match file {
                            FileOf::Pane(_) => Ok(Contents::Fetched(b"<script>".to_vec())),
                            FileOf::Chat { file, .. } => Ok(Contents::Fetched(file.into())),
                            FileOf::Path { path, .. } => Ok(Contents::Here(path.into())),
                        });
                    }
                    FromBrowser::Upload {
                        to, bytes, answer, ..
                    } => {
                        let _ = answer.send(match to {
                            UploadTo::Folder { folder, .. } if folder == "docs" => {
                                assert_eq!(bytes.len(), 3_000_000);
                                Ok(())
                            }
                            _ => Err("no".into()),
                        });
                    }
                    FromBrowser::OpenWorkspace(id) => opens.lock().unwrap().push(id),
                    FromBrowser::NewWorkspace { name, answer } => {
                        let made = (!name.trim().is_empty()).then(|| Uuid::from_u128(5));
                        let _ = answer.send(made.ok_or_else(|| "no name".into()));
                    }
                    FromBrowser::DeleteWorkspace {
                        workspace: gone,
                        answer,
                    } => {
                        let open = gone == workspace;
                        let _ = answer.send((!open).then_some(()).ok_or_else(|| "open".into()));
                    }
                    FromBrowser::Sound { answer, .. } => {
                        let _ = answer.send(Ok(b"RIFF".to_vec()));
                    }
                    FromBrowser::Speak { text, answer } => {
                        let _ = answer.send(Ok(text.into_bytes()));
                    }
                    FromBrowser::Dictated {
                        pane, said, answer, ..
                    } => {
                        let _ = answer.send(Ok(format!("{} for {pane:?}", said.len())));
                    }
                    FromBrowser::Left(_) | FromBrowser::StatusChanged => {}
                }
            }
        });
        Self {
            panel,
            workspace,
            opened,
        }
    }

    fn listens(&self) {
        let start = Instant::now();
        loop {
            match self.panel.status().role {
                Role::Listening(_) => return,
                role if start.elapsed() > Duration::from_secs(20) => panic!("it is {role:?}"),
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

struct Reply {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn exchange(mut stream: impl Read + Write, request: &str) -> Reply {
    stream.write_all(request.as_bytes()).unwrap();
    let mut all = Vec::new();
    // Whoever closes without the TLS goodbye has said everything all the same.
    let _ = stream.read_to_end(&mut all);
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(all[..end].to_vec()).unwrap();
    let mut lines = head.lines();
    let status = lines.next().unwrap().split(' ').nth(1).unwrap();
    Reply {
        status: status.parse().unwrap(),
        headers: lines
            .filter_map(|line| line.split_once(": "))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.to_string()))
            .collect(),
        body: all[end + 4..].to_vec(),
    }
}

/// Send a request with just these headers.
fn send(home: &Home, first: &str, headers: &[(&str, &str)], body: &str) -> Reply {
    let mut request = format!("{first} HTTP/1.1\r\nConnection: close\r\n");
    for (name, value) in headers {
        request += &format!("{name}: {value}\r\n");
    }
    if !body.is_empty() {
        request += &format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
    }
    request += &format!("\r\n{body}");
    exchange(
        TcpStream::connect((Ipv4Addr::LOCALHOST, home.port)).unwrap(),
        &request,
    )
}

/// The cookie and the key of a browser that has signed in.
fn session(reply: &Reply) -> (String, String) {
    assert_eq!(reply.status, 200);
    let cookie = reply.headers["set-cookie"].split(';').next().unwrap();
    let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    (cookie.into(), body["key"].as_str().unwrap().into())
}

fn sign_in(home: &Home, password: &str) -> Reply {
    let body = format!(r#"{{"password":"{password}"}}"#);
    let (host, origin) = (home.host(), home.origin());
    let headers = [("Host", &*host), ("Origin", &*origin)];
    send(home, "POST /api/sign-in", &headers, &body)
}

#[test]
fn only_the_panels_own_page_may_ask_for_anything() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let host = home.host();
    let get = |path: &str, headers: &[(&str, &str)]| {
        send(&home, &format!("GET {path}"), headers, "").status
    };

    let page = send(&home, "GET /", &[("Host", &host)], "");
    assert_eq!(page.status, 200);
    let policy = &page.headers["content-security-policy"];
    assert!(policy.contains("default-src 'none'") && policy.contains("frame-ancestors 'none'"));
    assert_eq!(page.headers["x-content-type-options"], "nosniff");
    assert_eq!(get("/api/workspaces", &[("Host", &host)]), 200);
    let icon = format!("/w/{}/icons/x.svg", app.workspace);
    assert_eq!(get(&icon, &[("Host", &host)]), 200);

    // A site that points its own name at this computer.
    let theirs = format!("rebound.example:{}", home.port);
    assert_eq!(get("/", &[("Host", &theirs)]), 421);
    assert_eq!(get("/", &[("Host", "127.0.0.1:1")]), 421);
    assert_eq!(get("/", &[("Host", &host), ("Host", &theirs)]), 421);
    assert_eq!(get("/", &[]), 421);

    // Another site's page, and one on another port of this computer.
    for site in ["cross-site", "same-site"] {
        let headers = [("Host", &*host), ("Sec-Fetch-Site", site)];
        assert_eq!(get("/api/workspaces", &headers), 403);
        assert_eq!(get(&icon, &headers), 403);
        assert_eq!(get("/", &headers), 200);
    }
    let live = format!("/w/{}/live", app.workspace);
    let other_port = format!("http://127.0.0.1:{}", home.port + 1);
    for origin in [
        None,
        Some("https://example.com"),
        Some(&*other_port),
        Some("null"),
    ] {
        let mut headers = vec![("Host", &*host)];
        headers.extend(origin.map(|origin| ("Origin", origin)));
        let post = send(&home, "POST /api/sign-out", &headers, "");
        assert_eq!(post.status, 403, "{origin:?}");
        headers.extend([
            ("Connection", "upgrade"),
            ("Upgrade", "websocket"),
            ("Sec-WebSocket-Version", "13"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ]);
        assert_eq!(get(&live, &headers), 403, "{origin:?}");
    }
}

#[test]
fn a_projects_files_are_sent_as_bytes_and_never_as_pages() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let (host, origin) = (home.host(), home.origin());
    let ours = [("Host", &*host), ("Origin", &*origin)];
    let to = |what: &str| format!("/w/{}/{what}", app.workspace);
    let id = Uuid::new_v4();

    let question = r#"{"about":"html","markdown":"x"}"#;
    let ask = format!("POST {}", to("ask"));
    let told = send(&home, &ask, &ours, question);
    assert_eq!(told.status, 200);
    assert_eq!(told.body, br#"{"about":"html","html":"x"}"#);
    let known = [ours[0], ours[1], ("If-None-Match", &*told.headers["etag"])];
    let again = send(&home, &ask, &known, question);
    assert_eq!((again.status, again.body.len()), (304, 0));
    let refused = send(
        &home,
        &ask,
        &ours,
        &format!(r#"{{"about":"files","project":"{id}"}}"#),
    );
    assert_eq!(
        (refused.status, &*refused.body),
        (422, &br#"{"why":"no"}"#[..])
    );
    assert_eq!(send(&home, &ask, &ours[..1], question).status, 403);

    let get = |path: String| send(&home, &format!("GET {}", to(&path)), &ours[..1], "");
    let page = get(format!("file?pane={id}"));
    assert_eq!((page.status, &*page.body), (200, &b"<script>"[..]));
    assert_eq!(page.headers["content-type"], "application/octet-stream");
    assert_eq!(page.headers["content-disposition"], "attachment");
    assert_eq!(page.headers["x-content-type-options"], "nosniff");
    let long: Vec<u8> = (0..200_000_u32).map(|n| n as u8).collect();
    std::fs::create_dir_all(&home.dir).unwrap();
    std::fs::write(home.dir.join("long.bin"), &long).unwrap();
    let path = |name: &str| format!("{}/{name}", home.dir.display());
    let file = get(format!("file?project={id}&path={}", path("long.bin")));
    assert_eq!(file.headers["content-length"], "200000");
    assert!(file.body == long);
    for nothing in ["gone.bin", ""] {
        let file = get(format!("file?project={id}&path={}", path(nothing)));
        assert_eq!(file.status, 422, "{nothing}");
    }
    assert_eq!(get("file?path=/etc/hosts".into()).status, 400);

    let upload = |folder: &str, bytes: usize| {
        let path = to(&format!(
            "upload?project={id}&folder={folder}&name=a%20b.txt"
        ));
        send(&home, &format!("POST {path}"), &ours, &"x".repeat(bytes)).status
    };
    assert_eq!(upload("docs", 3_000_000), 204);
    assert_eq!(upload("src", 3), 422);
    let path = to(&format!("upload?project={id}&name=x"));
    let without = send(&home, &format!("POST {path}"), &ours[..1], "x");
    assert_eq!(without.status, 403);
}

#[test]
fn sound_goes_both_ways() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let (host, origin) = (home.host(), home.origin());
    let ours = [("Host", &*host), ("Origin", &*origin)];
    let to = |what: &str| format!("/w/{}/{what}", app.workspace);
    let rung = send(&home, &format!("GET {}", to("sound/blocked")), &ours, "");
    assert_eq!((rung.status, &*rung.body), (200, &b"RIFF"[..]));
    assert_eq!(rung.headers["content-type"], "audio/wav");
    let other = send(&home, &format!("GET {}", to("sound/siren")), &ours, "");
    assert_eq!(other.status, 400);
    let spoken = send(&home, &format!("POST {}", to("speech")), &ours, "Hello.");
    assert_eq!((spoken.status, &*spoken.body), (200, &b"Hello."[..]));
    let long = "a".repeat(20_000);
    assert_eq!(
        send(&home, &format!("POST {}", to("speech")), &ours, &long).status,
        413
    );
    let words = send(&home, &format!("POST {}", to("dictate")), &ours, "0123");
    assert_eq!((words.status, &*words.body), (200, &b"4 for None"[..]));
    // Only the panel's own page may use the microphone's way in.
    assert_eq!(
        send(
            &home,
            &format!("POST {}", to("dictate")),
            &ours[..1],
            "0123"
        )
        .status,
        403
    );
}

#[test]
fn the_page_gets_muxels_words_before_anybody_signs_in() {
    let home = Home::new(|_| {});
    muxel_web::set_password("right").unwrap();
    let app = App::start("one");
    app.listens();
    let host = home.host();
    let words = send(&home, "GET /words.json", &[("Host", &host)], "");
    assert_eq!(words.status, 200);
    assert!(words.body.starts_with(br#"{"lang":"de","words":"#));
    let known = [("Host", &*host), ("If-None-Match", &*words.headers["etag"])];
    assert_eq!(send(&home, "GET /words.json", &known, "").status, 304);
}

#[test]
fn anybody_can_read_the_licenses_of_what_is_in_the_page() {
    let home = Home::new(|_| {});
    muxel_web::set_password("right").unwrap();
    let app = App::start("one");
    app.listens();
    let found = send(&home, "GET /licenses.txt", &[("Host", &home.host())], "");
    assert_eq!(found.status, 200);
    assert_eq!(found.headers["content-type"], "text/plain; charset=utf-8");
    let text = String::from_utf8(found.body).unwrap();
    // A script, what only makes styles, and what another package has inside it.
    for name in ["\npreact ", "\ntailwindcss ", "Microsoft Corporation"] {
        assert!(text.contains(name), "{name:?} is missing");
    }
}

#[test]
fn a_devices_text_size_is_kept_for_longer_than_safari_would() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let host = home.host();
    let set = |path: &str, cookie: &str| {
        let reply = send(&home, path, &[("Host", &host), ("Cookie", cookie)], "");
        assert_eq!(reply.status, 200);
        reply.headers.get("set-cookie").cloned()
    };
    assert_eq!(
        set("GET /", "a=1; muxel-text-size=12.5").as_deref(),
        Some("muxel-text-size=12.5; Path=/; Max-Age=34560000; SameSite=Strict")
    );
    for odd in [
        "a=1",
        "muxel-text-size=",
        "muxel-text-size=9e9",
        "muxel-text-size=NaN",
    ] {
        assert_eq!(set("GET /", odd), None, "{odd}");
    }
    assert_eq!(set("GET /licenses.txt", "muxel-text-size=12"), None);
}

#[test]
fn a_password_keeps_everything_but_the_page_shut() {
    let home = Home::new(|_| {});
    muxel_web::set_password("right").unwrap();
    let app = App::start("one");
    app.listens();
    let host = home.host();
    let icon = format!("GET /w/{}/icons/x.svg", app.workspace);
    let get = |first: &str, cookie: &str, key: &str| {
        let headers = [("Host", &*host), ("Cookie", cookie), ("X-Muxel-Key", key)];
        send(&home, first, &headers, "")
    };
    assert_eq!(get("GET /", "", "").status, 200);
    let asked = get("GET /api/session", "", "");
    assert_eq!(asked.body, br#"{"signIn":true,"signedIn":false}"#);
    assert_eq!(get("GET /api/workspaces", "", "").status, 401);
    assert_eq!(get(&icon, "", "").status, 401);

    let signed_in = sign_in(&home, "right");
    let set = &signed_in.headers["set-cookie"];
    assert!(set.contains("; HttpOnly") && set.contains("; SameSite=Strict"));
    let (cookie, key) = session(&signed_in);
    assert_eq!(get(&icon, &cookie, "").body, b"<svg/>");
    let asked = get("GET /api/session", &cookie, &key);
    assert_eq!(asked.body, br#"{"signIn":false,"signedIn":true}"#);
    assert_eq!(get("GET /api/workspaces", &cookie, &key).status, 200);

    // Other ports of this computer get to see the cookie, so it opens nothing alone.
    for key in ["", "0000"] {
        assert_eq!(get("GET /api/workspaces", &cookie, key).status, 401);
        let refused = try_live(&home, app.workspace, &cookie, key).unwrap_err();
        assert!(refused.contains("401"), "{refused}");
    }
    let mut socket = live(&home, app.workspace, &cookie, &key);
    hear(&mut socket);

    // Signing out ends the session, not only the cookie.
    let origin = home.origin();
    let headers = [
        ("Host", &*host),
        ("Origin", &*origin),
        ("Cookie", &*cookie),
        ("X-Muxel-Key", &*key),
    ];
    assert_eq!(send(&home, "POST /api/sign-out", &headers, "").status, 204);
    assert_eq!(get(&icon, &cookie, &key).status, 401);

    // Guessing is slowed down, and then the right one has to wait as well.
    let guesses: Vec<u16> = (0..4).map(|_| sign_in(&home, "wrong").status).collect();
    assert_eq!(guesses, [401, 401, 401, 429]);
    let late = sign_in(&home, "right");
    assert_eq!(late.status, 429);
    assert!(late.headers.contains_key("retry-after"));
}

#[test]
fn https_is_trusted_with_the_certificate_and_http_is_sent_there() {
    let home = Home::new(|config| config.allow_http = false);
    let app = App::start("one");
    app.listens();
    let host = home.host();
    let sent_on = send(&home, "GET /some?where", &[("Host", &host)], "");
    assert_eq!(sent_on.status, 307);
    assert_eq!(
        sent_on.headers["location"],
        format!("https://{host}/some?where")
    );
    // Never to an address that somebody else named.
    let lured = send(&home, "GET /", &[("Host", "example.com")], "");
    assert_eq!(lured.status, 421);

    use rustls::pki_types::pem::PemObject as _;
    let config = muxel_store::web::load_config().unwrap();
    let authority = muxel_web::authority_certificate(&config).unwrap();
    let authority = rustls::pki_types::CertificateDer::from_pem_slice(authority.as_bytes());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(authority.unwrap()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let client = Arc::new(client);
    // This checks the names in the certificate and what its authority may sign.
    for name in ["127.0.0.1", "localhost"] {
        let server = name.to_string().try_into().unwrap();
        let connection = rustls::ClientConnection::new(client.clone(), server).unwrap();
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, home.port)).unwrap();
        let request = format!(
            "GET / HTTP/1.1\r\nHost: {name}:{}\r\nConnection: close\r\n\r\n",
            home.port
        );
        let reply = exchange(rustls::StreamOwned::new(connection, stream), &request);
        assert_eq!(reply.status, 200, "{name}");
    }
}

type Socket = tungstenite::WebSocket<TcpStream>;

fn live(home: &Home, workspace: Uuid, cookie: &str, key: &str) -> Socket {
    try_live(home, workspace, cookie, key).unwrap()
}

fn try_live(home: &Home, workspace: Uuid, cookie: &str, key: &str) -> Result<Socket, String> {
    let address = format!("ws://{}/w/{workspace}/live?key={key}", home.host());
    let request = tungstenite::http::Request::get(address)
        .header("Host", home.host())
        .header("Origin", home.origin())
        .header("Cookie", cookie)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header(
            "Sec-WebSocket-Key",
            tungstenite::handshake::client::generate_key(),
        )
        .body(())
        .unwrap();
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, home.port)).unwrap();
    let timeout = Some(Duration::from_secs(10));
    stream.set_read_timeout(timeout).unwrap();
    tungstenite::client(request, stream)
        .map(|(socket, _)| socket)
        .map_err(|error| error.to_string())
}

/// The next message that isn't a ping.
fn hear(socket: &mut Socket) -> Message {
    loop {
        match socket.read().unwrap() {
            Message::Ping(_) => {}
            message => return message,
        }
    }
}

/// The name that a browser sees for `workspace`.
fn name_seen(home: &Home, workspace: Uuid) -> String {
    let mut socket = live(home, workspace, "", "");
    loop {
        let text = hear(&mut socket).into_text().unwrap();
        let said: serde_json::Value = serde_json::from_str(&text).unwrap();
        if said["topic"] == "workspace" {
            return said["value"]["name"].as_str().unwrap().to_string();
        }
    }
}

#[test]
fn a_browser_follows_the_app_and_is_never_buried() {
    let home = Home::new(|_| {});
    let app = App::start("desk");
    app.listens();
    let mut socket = live(&home, app.workspace, "", "");
    let hello = hear(&mut socket).into_text().unwrap();
    assert!(hello.starts_with(r#"{"kind":"hello","browser":"#));
    let first = hear(&mut socket).into_text().unwrap();
    assert!(first.contains(r#""topic":"workspace""#) && first.contains("desk"));
    assert_eq!(app.panel.browsers(), 1);

    let mut done = |command: &str| {
        let ask = format!(
            r#"{{"kind":"do","id":5,"command":{{"name":"{command}","pane":"{}","text":"a"}}}}"#,
            Uuid::nil()
        );
        socket.send(Message::text(ask)).unwrap();
        hear(&mut socket).into_text().unwrap().to_string()
    };
    assert_eq!(
        done("type"),
        r#"{"kind":"done","id":5,"error":null,"pane":null}"#
    );
    assert_eq!(
        done("paste"),
        r#"{"kind":"done","id":5,"error":"no","pane":null}"#
    );

    let watch = format!(r#"{{"kind":"watch","feed":3,"pane":"{}"}}"#, Uuid::nil());
    socket.send(Message::text(watch)).unwrap();
    assert_eq!(
        &hear(&mut socket).into_data()[..],
        [0, 0, 0, 0, 3, 0, 80, 0, 24]
    );
    assert_eq!(&hear(&mut socket).into_data()[..], b"\x01\0\0\0\x03hello");
    // The terminal prints without end, but only so much comes undrawn.
    let quiet = Some(Duration::from_millis(500));
    socket.get_ref().set_read_timeout(quiet).unwrap();
    let drain = |socket: &mut Socket| {
        let mut bytes = 0;
        while let Ok(message) = socket.read() {
            if message.is_binary() {
                bytes += message.len() - 5;
            }
        }
        bytes
    };
    let undrawn = drain(&mut socket);
    assert!((900_000..=1024 * 1024).contains(&undrawn), "{undrawn}");
    let drew = r#"{"kind":"drew","feed":3,"bytes":200000}"#;
    socket.send(Message::text(drew)).unwrap();
    let more = drain(&mut socket);
    assert!((100_000..=300_000).contains(&more), "{more}");

    drop(socket);
    eventually("the browser left", || {
        (app.panel.browsers() == 0).then_some(())
    });
}

#[test]
fn connections_that_stall_leave_room_for_others() {
    let home = Home::new(|_| {});
    muxel_web::set_password("x").unwrap();
    let app = App::start("one");
    app.listens();
    // More than there are places, all from this computer, and none says it all.
    let stalled: Vec<TcpStream> = (0..40)
        .map(|_| {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, home.port)).unwrap();
            let request = format!(
                "POST /api/sign-in HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\n\
                 Content-Type: application/json\r\nContent-Length: 100\r\n\r\n",
                home.host(),
                home.origin()
            );
            // Those above this computer's share are hung up on.
            let _ = stream.write_all(request.as_bytes());
            stream
        })
        .collect();
    // They are given up on, though they never close.
    eventually("an answer", || {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, home.port)).unwrap();
        let request = format!(
            "GET / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            home.host()
        );
        stream.write_all(request.as_bytes()).ok()?;
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer.starts_with("HTTP/1.1 200").then_some(())
    });
    drop(stalled);
}

#[test]
fn who_may_not_come_in_is_told_so_before_they_said_everything() {
    let home = Home::new(|_| {});
    muxel_web::set_password("x").unwrap();
    let app = App::start("one");
    app.listens();
    for path in ["/api/relay", "/api/workspaces"] {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, home.port)).unwrap();
        // Less than the server waits for somebody.
        let limit = Some(Duration::from_secs(5));
        stream.set_read_timeout(limit).unwrap();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\n\
             Content-Type: application/json\r\nContent-Length: 100\r\n\r\n",
            home.host(),
            home.origin()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = [0; 12];
        stream.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"HTTP/1.1 401", "{path}");
    }
}

#[test]
fn another_pages_cookies_do_not_shut_a_browser_out() {
    let home = Home::new(|_| {});
    muxel_web::set_password("x").unwrap();
    let app = App::start("one");
    app.listens();
    let (cookie, key) = session(&sign_in(&home, "x"));
    let name = cookie.split_once('=').unwrap().0;
    let all = format!("a=\u{fc}; {name}=not it; {cookie}");
    let host = home.host();
    let headers = [("Host", &*host), ("Cookie", &*all), ("X-Muxel-Key", &*key)];
    let list = send(&home, "GET /api/workspaces", &headers, "");
    assert_eq!(list.status, 200);
}

#[test]
fn a_certificate_that_was_thrown_away_is_replaced() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let host = home.host();
    let get = || send(&home, "GET /certificate.crt", &[("Host", &host)], "");
    let first = get().body;
    muxel_web::reset_authority().unwrap();
    let next = eventually("another certificate", || {
        let answer = get();
        (answer.status == 200).then_some(answer.body)
    });
    assert_ne!(next, first);
}

#[test]
fn a_new_password_ends_live_connections() {
    let home = Home::new(|_| {});
    muxel_web::set_password("first").unwrap();
    let app = App::start("one");
    app.listens();
    let (cookie, key) = session(&sign_in(&home, "first"));
    let mut socket = live(&home, app.workspace, &cookie, &key);
    hear(&mut socket);
    muxel_web::set_password("second").unwrap();
    let start = Instant::now();
    while socket.read().is_ok() {}
    assert!(start.elapsed() < Duration::from_secs(8));
    eventually("the browser left", || {
        (app.panel.browsers() == 0).then_some(())
    });
}

#[test]
fn another_window_takes_the_port_over() {
    let home = Home::new(|_| {});
    let first = App::start("first");
    first.listens();
    let second = App::start("second");
    eventually("the second window waits", || {
        (second.panel.status().role == Role::Elsewhere).then_some(())
    });
    // The one with the port passes on what is for the other.
    let host = home.host();
    let list = send(&home, "GET /api/workspaces", &[("Host", &host)], "");
    let list = String::from_utf8(list.body).unwrap();
    assert_eq!(list.matches(r#""open":true"#).count(), 2, "{list}");
    assert_eq!(name_seen(&home, second.workspace), "second");

    let gone = first.workspace;
    drop(first);
    second.listens();
    assert_eq!(name_seen(&home, second.workspace), "second");
    let icon = format!("GET /w/{gone}/icons/x.svg");
    assert_eq!(send(&home, &icon, &[("Host", &host)], "").status, 503);
}

#[test]
fn a_program_on_the_port_of_a_window_that_crashed_gets_nothing_across() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let gone = Uuid::new_v4();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = format!(r#"{{"port":{port},"token":"secret"}}"#);
    let path = muxel_store::web::endpoint_path(gone).unwrap();
    muxel_store::web::write_private(&path, endpoint.as_bytes()).unwrap();
    let impostor = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut asked = [0; 4096];
        let length = stream.read(&mut asked).unwrap();
        let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nevil";
        stream.write_all(answer).unwrap();
        String::from_utf8_lossy(&asked[..length]).into_owned()
    });
    let host = home.host();
    let headers = [("Host", &*host), ("Cookie", "mine=1")];
    let reply = send(&home, &format!("GET /w/{gone}/icons/x.svg"), &headers, "");
    assert_eq!(reply.status, 503);
    let asked = impostor.join().unwrap();
    assert!(
        !asked.contains("secret") && !asked.contains("mine=1") && !asked.contains("x.svg"),
        "{asked}"
    );
}

#[test]
fn it_says_why_it_does_not_listen() {
    let home = Home::new(|config| config.address = "0.0.0.0".into());
    let app = App::start("one");
    let problem = |wanted: Problem| {
        eventually("the problem", || {
            (app.panel.status().role == Role::Problem(wanted.clone())).then_some(())
        });
    };
    problem(Problem::Config(muxel_core::web::ConfigProblem::NoPassword));

    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, home.port)).unwrap();
    let mut config = muxel_store::web::load_config().unwrap();
    config.address = "127.0.0.1".into();
    muxel_store::web::save_config(&config).unwrap();
    app.panel.settings_changed();
    problem(Problem::PortInUse(home.port));
    drop(taken);
    app.panel.settings_changed();
    app.listens();

    config.enabled = false;
    muxel_store::web::save_config(&config).unwrap();
    app.panel.settings_changed();
    eventually("off", || {
        (app.panel.status().role == Role::Off).then_some(())
    });
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, home.port)).is_err());
}

#[test]
fn workspaces_are_made_and_deleted_by_whoever_may() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let (host, origin) = (home.host(), home.origin());
    let make = |name: &str, origin: &str| {
        let body = format!(r#"{{"name":"{name}"}}"#);
        let headers = [("Host", &*host), ("Origin", origin)];
        send(&home, "POST /api/workspaces", &headers, &body)
    };
    let delete = |workspace: Uuid, origin: &str| {
        let first = format!("DELETE /api/workspaces/{workspace}");
        send(&home, &first, &[("Host", &host), ("Origin", origin)], "")
    };
    let elsewhere = "https://example.com";
    assert_eq!(make("Mine", elsewhere).status, 403);
    let made = make(" Mine ", &origin);
    assert_eq!(made.status, 200);
    let made: serde_json::Value = serde_json::from_slice(&made.body).unwrap();
    let id = Uuid::from_u128(5);
    assert_eq!(made["name"], "Mine");
    assert_eq!(made["id"], id.to_string());
    assert_eq!(make(" ", &origin).status, 422);
    assert_eq!(delete(id, elsewhere).status, 403);
    assert_eq!(delete(id, &origin).status, 204);
    let refused = delete(app.workspace, &origin);
    assert_eq!(refused.status, 422);
    let refused: serde_json::Value = serde_json::from_slice(&refused.body).unwrap();
    assert_eq!(refused["why"], "open");

    muxel_web::set_password("right").unwrap();
    eventually("shut", || (delete(id, &origin).status == 401).then_some(()));
    assert_eq!(make("Mine", &origin).status, 401);
}

/// rustls panics when a program has two crypto providers and doesn't say which. All
/// of muxel uses `ring`, so a dependency that brings the other one along has to have
/// that feature turned off.
#[test]
fn there_is_only_one_crypto_provider() {
    let lock = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock");
    let lock = std::fs::read_to_string(lock).unwrap();
    assert!(lock.contains("name = \"ring\""));
    assert!(!lock.contains("name = \"aws-lc-rs\""));
}

#[test]
fn a_closed_workspace_is_opened_once_and_only_if_there_is_one() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let closed = Uuid::new_v4();
    let index = muxel_core::WorkspacesIndex::default();
    muxel_store::update_workspaces_index(&index, |index| {
        index.workspaces.push(muxel_core::WorkspaceMeta {
            id: closed,
            name: "closed".into(),
        });
    })
    .unwrap();
    let (host, origin) = (home.host(), home.origin());
    let open = |workspace: Uuid, origin: &str| {
        let first = format!("POST /api/workspaces/{workspace}/open");
        send(&home, &first, &[("Host", &host), ("Origin", origin)], "").status
    };
    assert_eq!(open(closed, "https://example.com"), 403);
    assert_eq!(open(Uuid::new_v4(), &origin), 404);
    assert_eq!(open(app.workspace, &origin), 204, "it is open already");
    assert_eq!([open(closed, &origin), open(closed, &origin)], [202, 202]);
    eventually("asked", || {
        (!app.opened.lock().unwrap().is_empty()).then_some(())
    });
    assert_eq!(*app.opened.lock().unwrap(), [closed]);

    // Not without the password.
    muxel_web::set_password("right").unwrap();
    eventually("shut", || (open(closed, &origin) == 401).then_some(()));
}
