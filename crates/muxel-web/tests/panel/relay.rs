//! Pages that a program on this computer serves, seen through the panel.

use super::{App, Home, Reply, eventually, exchange, free_port, send, session, sign_in};
use muxel_core::web::RELAY_PORTS;
use muxel_web::{Problem, Role};
use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};

/// A site on this computer that says what it was asked. It keeps on listening for as
/// long as the test runs.
fn site(name: &'static str) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let head = String::from_utf8(head).unwrap();
                if head.to_ascii_lowercase().contains("\r\nupgrade: ") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: echo\r\n\
                          Set-Cookie: muxel-8722=stolen\r\n\r\n",
                    );
                    // Says everything back.
                    while stream.read(&mut byte).unwrap_or(0) == 1 {
                        let _ = stream.write_all(&byte);
                    }
                    return;
                }
                let body = format!("{name}\n{head}");
                let _ = write!(
                    stream,
                    "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/next?a=1\r\n\
                     Set-Cookie: id=7; Domain=localhost; Secure; Path=/\r\n\
                     Set-Cookie: muxel-8722=stolen\r\nX-Frame-Options: DENY\r\n\
                     Content-Security-Policy: img-src *; frame-ancestors 'none'\r\n\
                     Set-Cookie: =muxel-8722=stolen\r\nSet-Cookie: name=\u{fc}ber\r\n\
                     Cache-Control: max-age=99, immutable\r\nExpires: Never\r\n\
                     Clear-Site-Data: \"*\"\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    port
}

fn relay(home: &Home, url: &str, headers: &[(&str, &str)]) -> Reply {
    let (host, origin) = (home.host(), home.origin());
    let mut all = vec![("Host", &*host), ("Origin", &*origin)];
    all.extend(headers);
    let body = format!(r#"{{"url":"{url}"}}"#);
    send(home, "POST /api/relay", &all, &body)
}

/// The port that a page is relayed at.
fn at(reply: &Reply) -> u16 {
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    let told: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    told["port"].as_u64().unwrap() as u16
}

/// Ask a relayed page for something, as a browser on it does.
fn get(port: u16, first: &str, headers: &[(&str, &str)]) -> Reply {
    let mut request = format!("{first} HTTP/1.1\r\nConnection: close\r\n");
    if !headers.iter().any(|(name, _)| *name == "Host") {
        request += &format!("Host: 127.0.0.1:{port}\r\n");
    }
    for (name, value) in headers {
        request += &format!("{name}: {value}\r\n");
    }
    request += "\r\n";
    exchange(
        TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap(),
        &request,
    )
}

#[test]
fn a_page_is_relayed_as_a_site_of_its_own() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let there = site("shop");
    let told = relay(&home, &format!("http://localhost:{there}/start?x#y"), &[]);
    let port = at(&told);
    assert!((home.port + 1..=home.port + RELAY_PORTS).contains(&port));
    let told: serde_json::Value = serde_json::from_slice(&told.body).unwrap();
    assert_eq!(
        (&told["rest"], &told["answers"]),
        (&"/start?x#y".into(), &true.into())
    );
    // The same server again is the same site.
    assert_eq!(
        at(&relay(&home, &format!("http://127.0.0.1:{there}"), &[])),
        at(&relay(&home, &format!("http://127.0.0.1:{there}/b"), &[]))
    );

    let here = format!("http://127.0.0.1:{port}");
    let referer = format!("{here}/start");
    let page = get(
        port,
        "GET /start?x",
        &[
            (
                "Cookie",
                "id=7; muxel-8722=half; __Host-muxel-8722=half; n=\u{fc}",
            ),
            ("X-Muxel-Key", "other half"),
            ("Referer", &referer),
        ],
    );
    let heard = String::from_utf8(page.body).unwrap().to_ascii_lowercase();
    assert!(heard.starts_with("shop\nget /start?x http/1.1"), "{heard}");
    assert!(
        heard.contains(&format!("\r\nhost: localhost:{there}\r\n")),
        "{heard}"
    );
    assert!(
        heard.contains(&format!("\r\nreferer: http://localhost:{there}/start\r\n")),
        "{heard}"
    );
    assert!(heard.contains("\r\ncookie: id=7; n=\u{fc}\r\n"), "{heard}");
    assert!(!heard.contains("half"), "{heard}");

    assert_eq!(page.status, 302);
    assert_eq!(page.headers["location"], format!("{here}/next?a=1"));
    // The last one of three: the two like the panel's are left out.
    assert_eq!(page.headers["set-cookie"], "name=\u{fc}ber");
    assert_eq!(page.headers["cache-control"], "no-store");
    assert!(!page.headers.contains_key("expires"));
    assert!(!page.headers.contains_key("x-frame-options"));
    assert!(!page.headers.contains_key("clear-site-data"));
    // The last of the two is muxel's.
    let policy = &page.headers["content-security-policy"];
    assert_eq!(policy, &format!("frame-ancestors 'self' {}", home.origin()));

    // The panel's page may show it.
    let host = home.host();
    let panel = send(&home, "GET /", &[("Host", &host)], "");
    let policy = &panel.headers["content-security-policy"];
    assert!(
        policy.contains(&format!(
            "frame-src blob: http://127.0.0.1:{}",
            home.port + 1
        )),
        "{policy}"
    );
}

#[test]
fn a_relayed_page_can_keep_a_connection_open() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let port = at(&relay(
        &home,
        &format!("http://localhost:{}", site("live")),
        &[],
    ));
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    write!(
        stream,
        "GET /live HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n\
         Connection: Upgrade\r\nUpgrade: echo\r\n\r\n"
    )
    .unwrap();
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(stream.read(&mut byte).unwrap(), 1);
        head.push(byte[0]);
    }
    assert!(head.starts_with(b"HTTP/1.1 101"));
    let head = String::from_utf8(head).unwrap();
    assert!(!head.contains("stolen"), "{head}");
    stream.write_all(b"there and back").unwrap();
    let mut back = [0; 14];
    stream.read_exact(&mut back).unwrap();
    assert_eq!(&back, b"there and back");

    // It ends with the panel.
    drop(app);
    let mut rest = Vec::new();
    let _ = stream.read_to_end(&mut rest);
    assert!(rest.is_empty());
    eventually("the port is free", || {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok()
    });
}

#[test]
fn only_this_computers_pages_are_relayed_and_never_the_panel() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    for elsewhere in [
        "http://192.0.2.1/".to_string(),
        "http://169.254.169.254/latest/meta-data".into(),
        "http://example.com/".into(),
        "https://localhost:3000/".into(),
        format!("http://localhost:{}/", home.port),
        format!("http://127.0.0.1:{}/", home.port + 1),
        format!("http://[::1]:{}/", home.port + RELAY_PORTS),
    ] {
        assert_eq!(relay(&home, &elsewhere, &[]).status, 422, "{elsewhere}");
    }
    // Nothing there is no reason not to: it may start later.
    let gone = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = gone.local_addr().unwrap().port();
    drop(gone);
    let told = relay(&home, &format!("http://127.0.0.1:{port}/"), &[]);
    assert_eq!(get(at(&told), "GET /", &[]).status, 502);
    let told: serde_json::Value = serde_json::from_slice(&told.body).unwrap();
    assert_eq!(told["answers"], false);
}

#[test]
fn a_relayed_page_is_for_whoever_may_use_the_panel() {
    let home = Home::new(|config| config.without_password = Default::default());
    muxel_web::set_password("correct horse").unwrap();
    let app = App::start("one");
    app.listens();
    let url = format!("http://localhost:{}/", site("private"));
    assert_eq!(relay(&home, &url, &[]).status, 401);
    let (cookie, key) = session(&sign_in(&home, "correct horse"));
    // Half of a session isn't one: any page on this computer gets the cookie sent.
    assert_eq!(relay(&home, &url, &[("Cookie", &cookie)]).status, 401);
    let port = at(&relay(
        &home,
        &url,
        &[("Cookie", &cookie), ("X-Muxel-Key", &key)],
    ));

    let status = |first: &str, headers: &[(&str, &str)]| get(port, first, headers).status;
    let signed_in = ("Cookie", &*cookie);
    assert_eq!(status("GET /", &[]), 401);
    assert_eq!(status("GET /", &[signed_in]), 302);
    assert_eq!(
        status(
            "GET /",
            &[
                signed_in,
                ("Sec-Fetch-Site", "same-site"),
                ("Sec-Fetch-Mode", "navigate")
            ]
        ),
        302
    );
    // The page on the next port is the same site, but it isn't the same page.
    assert_eq!(
        status(
            "GET /",
            &[
                signed_in,
                ("Sec-Fetch-Site", "same-site"),
                ("Sec-Fetch-Mode", "cors")
            ]
        ),
        403
    );
    // Other sites, by whatever name they reach it.
    assert_eq!(
        status("GET /", &[signed_in, ("Sec-Fetch-Site", "cross-site")]),
        403
    );
    let host = format!("rebound.example:{port}");
    assert_eq!(status("GET /", &[signed_in, ("Host", &host)]), 421);
    assert_eq!(
        status("POST /", &[signed_in, ("Origin", "https://example.com")]),
        403
    );
    assert_eq!(status("POST /", &[signed_in]), 403);
    let own = format!("http://127.0.0.1:{port}");
    assert_eq!(status("POST /", &[signed_in, ("Origin", &own)]), 302);
    // It would answer for the next page at this port.
    assert_eq!(
        status("GET /sw.js", &[signed_in, ("Service-Worker", "script")]),
        403
    );

    muxel_web::sign_out_all().unwrap();
    assert_eq!(status("GET /", &[signed_in]), 401);
}

#[test]
fn the_page_longest_not_asked_for_makes_room() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let sites: Vec<u16> = (0..=RELAY_PORTS).map(|_| site("one of many")).collect();
    let ports: Vec<u16> = sites
        .iter()
        .map(|site| at(&relay(&home, &format!("http://localhost:{site}/"), &[])))
        .collect();
    for port in &ports {
        assert_eq!(get(*port, "GET /", &[]).status, 302);
    }
    // The first gave its port to the last, unless other programs have some of them.
    let mut different = ports.clone();
    different.sort_unstable();
    different.dedup();
    assert!(different.len() <= usize::from(RELAY_PORTS));
    let last = *ports.last().unwrap();
    // It isn't told anything new, so it still is second-hand.
    let same = format!("http://localhost:{}/", sites.last().unwrap());
    assert_eq!(at(&relay(&home, &same, &[])), last);
    let last = get(last, "GET /", &[]);
    assert!(!last.headers.contains_key("clear-site-data"));
    let heard = String::from_utf8(last.body).unwrap();
    assert!(
        heard.contains(&format!("localhost:{}", sites.last().unwrap())),
        "{heard}"
    );
}

#[test]
fn a_port_stays_with_its_page_and_never_becomes_the_panels() {
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let url = |site: u16| format!("http://localhost:{site}/");
    let (shop, docs) = (url(site("shop")), url(site("docs")));
    let first = at(&relay(&home, &shop, &[]));
    drop(app);
    // Another window has the panel now, and hears of the other page first.
    let app = App::start("two");
    app.listens();
    let second = at(&relay(&home, &docs, &[]));
    assert_ne!(second, first);
    assert_eq!(at(&relay(&home, &shop, &[])), first);

    muxel_web::set_password("x").unwrap();
    let signed_in = || {
        eventually("signing in", || {
            let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                sign_in(&home, "x").status == 200
            }));
            reply.unwrap_or(false).then_some(())
        });
    };
    signed_in();
    assert_eq!(muxel_web::sessions().unwrap().len(), 1);
    let mut config = muxel_store::web::load_config().unwrap();
    config.port = first;
    muxel_store::web::save_config(&config).unwrap();
    app.panel.settings_changed();
    eventually("the problem", || {
        let problem = Role::Problem(Problem::PortHadPages(first));
        (app.panel.status().role == problem).then_some(())
    });
    assert_eq!(muxel_web::sessions().unwrap().len(), 1);

    // Whatever listens at the old port next is sent the cookies of those signed in.
    let its_own = home.port..=home.port + RELAY_PORTS;
    let elsewhere = || Some(free_port()).filter(|port| !its_own.contains(port));
    config.port = std::iter::repeat_with(elsewhere).flatten().next().unwrap();
    muxel_store::web::save_config(&config).unwrap();
    app.panel.settings_changed();
    app.listens();
    assert!(muxel_web::sessions().unwrap().is_empty());
}

#[test]
fn a_port_that_another_page_had_is_cleared_first() {
    let home = Home::new(|_| {});
    // Every port had a page.
    let pages: Vec<String> = (1..=RELAY_PORTS)
        .map(|above| {
            let port = home.port + above;
            format!(r#"{{"port":{port},"server":"localhost:{above}","second_hand":false}}"#)
        })
        .collect();
    let ports = format!(
        r#"{{"panel":[{}],"pages":[{}]}}"#,
        home.port,
        pages.join(",")
    );
    let path = muxel_store::web::secrets_dir().unwrap().join("ports.json");
    muxel_store::web::write_private(&path, ports.as_bytes()).unwrap();
    let app = App::start("one");
    app.listens();
    let port = at(&relay(
        &home,
        &format!("http://localhost:{}/", site("new")),
        &[],
    ));
    let mode = |mode| [("Sec-Fetch-Site", "same-origin"), ("Sec-Fetch-Mode", mode)];
    // A tab that still has the page before.
    assert_eq!(get(port, "GET /", &mode("cors")).status, 403);
    let opened = get(port, "GET /", &mode("navigate"));
    assert_eq!(opened.status, 302);
    let cleared = &opened.headers["clear-site-data"];
    assert_eq!(cleared, r#""cache", "storage""#);
    for how in ["cors", "navigate"] {
        let next = get(port, "GET /", &mode(how));
        assert_eq!(next.status, 302);
        assert!(!next.headers.contains_key("clear-site-data"));
    }
}

/// Whether anything answers at `port` to a connection from `from`, another address of this
/// computer than the one it goes to: to the panel, that is another device.
#[cfg(target_os = "linux")]
fn answers_to(from: std::net::IpAddr, port: u16) -> bool {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .unwrap();
    let stream = runtime.block_on(async {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind((from, 0).into()).unwrap();
        let stream = socket.connect((Ipv4Addr::LOCALHOST, port).into()).await;
        stream.ok().map(|stream| stream.into_std().unwrap())
    });
    // It isn't there for a moment when the settings change.
    let Some(mut stream) = stream else {
        return false;
    };
    stream.set_nonblocking(false).unwrap();
    let asked = write!(
        stream,
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    asked.is_ok() && stream.read(&mut [0]).is_ok_and(|read| read == 1)
}

#[cfg(target_os = "linux")]
#[test]
fn only_those_on_the_list_get_an_answer() {
    let here = muxel_web::addresses();
    let Some(from) = here.into_iter().find(std::net::IpAddr::is_ipv4) else {
        eprintln!("skipped: this computer has no network");
        return;
    };
    let home = Home::new(|_| {});
    let app = App::start("one");
    app.listens();
    let url = format!("http://localhost:{}/", site("shop"));
    let page = at(&relay(&home, &url, &[]));
    assert!(answers_to(from, home.port) && answers_to(from, page));

    let list = |allowed: &[String]| {
        let mut config = muxel_store::web::load_config().unwrap();
        config.allowed = allowed.to_vec();
        muxel_store::web::save_config(&config).unwrap();
        app.panel.settings_changed();
    };
    list(&["203.0.113.0/24".into()]);
    eventually("the list counts", || {
        (!answers_to(from, home.port)).then_some(())
    });
    app.listens();
    // This computer goes on, and so do the pages for it alone.
    let page = eventually("a page", || {
        let relayed = std::panic::AssertUnwindSafe(|| relay(&home, &url, &[]));
        let relayed = std::panic::catch_unwind(relayed);
        relayed.ok().filter(|reply| reply.status == 200)
    });
    let page = at(&page);
    assert!(!answers_to(from, home.port) && !answers_to(from, page));

    list(&["203.0.113.0/24".into(), format!("{from}/255.255.255.0")]);
    eventually("it is on the list", || {
        answers_to(from, home.port).then_some(())
    });

    list(&["home".into()]);
    eventually("the problem", || {
        let problem = muxel_core::web::ConfigProblem::Allowed("home".into());
        (app.panel.status().role == Role::Problem(Problem::Config(problem))).then_some(())
    });
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, home.port)).is_err());
}
