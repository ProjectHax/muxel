//! The web panel's rules: which addresses it may listen on, which requests it may
//! answer, and how fast somebody may guess at its password. The server is
//! `muxel-web`; the app's side of it is `muxel/src/app/web`.
//!
//! Whoever can use the panel can run commands as the person whose muxel it is, so
//! what is refused here matters more than what is allowed.

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

/// The port the panel listens on unless another is chosen.
pub const DEFAULT_PORT: u16 = 8722;
/// How many ports right above the panel's own are for pages it relays.
pub const RELAY_PORTS: u16 = 8;

/// The panel's settings, in `web.toml` beside `config.toml`. They aren't part of
/// [`crate::Settings`]: every open window saves its own copy of those over the
/// file, and muxel Cloud syncs them, while these belong to one computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    pub enabled: bool,
    /// The address to listen on, as typed; see [`WebConfig::address`].
    pub address: String,
    pub port: u16,
    /// Answer plain HTTP as well. Off, an HTTP request is sent on to HTTPS.
    pub allow_http: bool,
    /// The user's own certificate and key files (PEM). Unless both are set, muxel
    /// makes its own.
    pub certificate: Option<String>,
    pub key: Option<String>,
    /// Names the panel is reached under besides this computer's own.
    pub hostnames: Vec<String>,
    /// Who the user said may do without a password. Kept here rather than told
    /// from there being none: losing the file with the password must not open the
    /// panel.
    pub without_password: WithoutPassword,
}

/// Who may use a panel that has no password.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WithoutPassword {
    #[default]
    Nobody,
    ThisComputer,
    /// Every device that can reach the address, too.
    Network,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            address: Ipv4Addr::LOCALHOST.to_string(),
            port: DEFAULT_PORT,
            allow_http: false,
            certificate: None,
            key: None,
            hostnames: Vec::new(),
            without_password: WithoutPassword::Nobody,
        }
    }
}

/// Why the panel can't start with these settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigProblem {
    /// Not an IP address.
    Address,
    /// Zero, or too high for the relay's ports to fit above it.
    Port,
    /// Only one of the certificate and its key is set.
    HalfACertificate,
    /// There is no password, and the user hasn't said that this is meant for
    /// everyone who could then use it.
    NoPassword,
}

impl WebConfig {
    pub fn address(&self) -> Option<IpAddr> {
        let typed = self.address.trim();
        let bare = typed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(typed);
        bare.parse().ok()
    }

    /// Where to listen, or what is wrong with these settings.
    pub fn listen_on(&self, has_password: bool) -> Result<SocketAddr, ConfigProblem> {
        let address = self.address().ok_or(ConfigProblem::Address)?;
        if self.port == 0 || self.port.checked_add(RELAY_PORTS).is_none() {
            return Err(ConfigProblem::Port);
        }
        if self.certificate.is_some() != self.key.is_some() {
            return Err(ConfigProblem::HalfACertificate);
        }
        let open_to = if address.is_loopback() {
            WithoutPassword::ThisComputer
        } else {
            WithoutPassword::Network
        };
        if !has_password && self.without_password < open_to {
            return Err(ConfigProblem::NoPassword);
        }
        Ok(SocketAddr::new(address, self.port))
    }
}

/// What a `Host` or `Origin` header names.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Authority {
    host: String,
    port: Option<u16>,
}

impl Authority {
    fn parse(text: &str) -> Option<Self> {
        let (host, port) = if let Some(rest) = text.strip_prefix('[') {
            let (host, after) = rest.split_once(']')?;
            host.parse::<Ipv6Addr>().ok()?;
            (host, after)
        } else {
            match text.find(':') {
                Some(at) => text.split_at(at),
                None => (text, ""),
            }
        };
        let port = match port {
            "" => None,
            port => Some(port.strip_prefix(':')?.parse().ok()?),
        };
        let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
        let named = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':' | b'_'));
        named.then_some(Self { host, port })
    }
}

/// Whether a request that names `host` was meant for this panel.
///
/// A site can point its own name at this computer (DNS rebinding), and a browser
/// then lets that site's page read the panel's answers. Such a request names the
/// site, so only an IP address or a name known to be this computer's is taken.
pub fn host_is_ours(host: &str, port: u16, names: &[String]) -> bool {
    let Some(authority) = Authority::parse(host) else {
        return false;
    };
    // A browser leaves the port out only when it is the scheme's own.
    let right_port = match authority.port {
        Some(named) => named == port,
        None => matches!(port, 80 | 443),
    };
    right_port
        && (authority.host.parse::<IpAddr>().is_ok()
            || authority.host == "localhost"
            || names.iter().any(|name| {
                name.trim()
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(&authority.host)
            }))
}

/// Whether a request that changes something, or opens the live connection, comes
/// from the panel's own page: `origin` must be exactly the address in `host`.
/// Pages relayed on the ports above the panel's share its host name, so the port
/// counts. A program that isn't a browser sends no origin and is refused too.
pub fn origin_is_ours(origin: Option<&str>, host: &str, tls: bool) -> bool {
    let scheme = if tls { "https://" } else { "http://" };
    let Some(from) = origin
        .and_then(|origin| origin.strip_prefix(scheme))
        .and_then(Authority::parse)
    else {
        return false;
    };
    let usual = if tls { 443 } else { 80 };
    Authority::parse(host).is_some_and(|to| {
        from.host == to.host && from.port.unwrap_or(usual) == to.port.unwrap_or(usual)
    })
}

/// How long to wait after `failures` wrong passwords in a row. The first few are
/// typing mistakes.
pub fn sign_in_delay(failures: u32) -> Duration {
    match failures {
        0..=2 => Duration::ZERO,
        more => Duration::from_secs(1 << (more - 3).min(8)).min(Duration::from_secs(300)),
    }
}

/// The address to count somebody's wrong passwords and connections by. An IPv6
/// network has more addresses than anyone can count, and every user of this
/// computer has all of 127.0.0.0/8, so each of those is one source.
pub fn source(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        here if here.is_loopback() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) => {
            let mut parts = v6.segments();
            parts[4..].fill(0);
            IpAddr::V6(parts.into())
        }
        v4 => v4,
    }
}

/// Whether the relay may reach `address`: only what listens on this computer for
/// this computer, never something else in its network.
pub fn may_relay_to(address: IpAddr) -> bool {
    address.to_canonical().is_loopback()
}

/// A short name for the browser that sends this `User-Agent`: `Chrome · Linux`.
/// Browsers name each other in it, so the order here matters.
pub fn browser_name(user_agent: &str) -> String {
    let first = |known: &[(&str, &'static str)]| {
        known
            .iter()
            .find(|(sign, _)| user_agent.contains(sign))
            .map(|(_, name)| *name)
    };
    let browser = first(&[
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("Firefox/", "Firefox"),
        ("FxiOS/", "Firefox"),
        ("CriOS/", "Chrome"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ]);
    let system = first(&[
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Windows", "Windows"),
        ("CrOS", "ChromeOS"),
        ("Macintosh", "macOS"),
        ("Linux", "Linux"),
    ]);
    match (browser, system) {
        (Some(browser), Some(system)) => format!("{browser} · {system}"),
        (Some(name), None) | (None, Some(name)) => name.to_string(),
        // Something else, such as `curl/8.5.0`.
        (None, None) => user_agent
            .chars()
            .take_while(|c| !c.is_whitespace() && !c.is_control())
            .take(40)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ConfigProblem, WebConfig, WithoutPassword, browser_name, host_is_ours, may_relay_to,
        origin_is_ours, sign_in_delay, source,
    };
    use std::time::Duration;

    fn config(change: impl FnOnce(&mut WebConfig)) -> WebConfig {
        let mut config = WebConfig::default();
        change(&mut config);
        config
    }

    #[test]
    fn it_is_off_and_local_until_someone_changes_that() {
        let config = WebConfig::default();
        assert!(!config.enabled);
        assert!(!config.allow_http);
        assert!(config.listen_on(true).unwrap().ip().is_loopback());
    }

    #[test]
    fn going_without_a_password_has_to_be_said() {
        // The file with the password may be gone: that isn't a yes.
        let mut here = WebConfig::default();
        assert_eq!(here.listen_on(false), Err(ConfigProblem::NoPassword));
        here.without_password = WithoutPassword::ThisComputer;
        assert!(here.listen_on(false).is_ok());
        for address in ["0.0.0.0", "::", "192.168.1.20", "[fe80::1]"] {
            let mut config = config(|c| c.address = address.into());
            config.without_password = WithoutPassword::ThisComputer;
            assert_eq!(config.listen_on(false), Err(ConfigProblem::NoPassword));
            assert!(config.listen_on(true).is_ok());
            config.without_password = WithoutPassword::Network;
            assert!(config.listen_on(false).is_ok());
        }
    }

    #[test]
    fn settings_that_cannot_work_are_named() {
        let problem = |change: fn(&mut WebConfig)| config(change).listen_on(true).unwrap_err();
        assert_eq!(
            problem(|c| c.address = "here".into()),
            ConfigProblem::Address
        );
        assert_eq!(problem(|c| c.port = 0), ConfigProblem::Port);
        assert_eq!(problem(|c| c.port = 65_530), ConfigProblem::Port);
        assert_eq!(
            problem(|c| c.certificate = Some("cert.pem".into())),
            ConfigProblem::HalfACertificate
        );
    }

    #[test]
    fn another_sites_name_for_this_computer_is_refused() {
        let names = ["desk.example.net".to_string()];
        for ours in [
            "127.0.0.1:8722",
            "192.168.1.20:8722",
            "[::1]:8722",
            "localhost:8722",
            "DESK.example.net:8722",
            "desk.example.net.:8722",
        ] {
            assert!(host_is_ours(ours, 8722, &names), "{ours}");
        }
        for theirs in [
            "",
            "evil.example:8722",
            "localhost.evil.example:8722",
            "127.0.0.1.evil.example:8722",
            "127.0.0.1:8723",
            "127.0.0.1",
            "[::1:8722",
            "localhost:8722@evil.example",
            "localhost/:8722",
        ] {
            assert!(!host_is_ours(theirs, 8722, &names), "{theirs}");
        }
        assert!(host_is_ours("desk.example.net", 443, &names));
    }

    #[test]
    fn only_the_panels_own_page_may_change_something() {
        let host = "192.168.1.20:8722";
        assert!(origin_is_ours(
            Some("https://192.168.1.20:8722"),
            host,
            true
        ));
        assert!(origin_is_ours(
            Some("http://192.168.1.20:8722"),
            host,
            false
        ));
        assert!(origin_is_ours(Some("https://desk"), "desk:443", true));
        for other in [
            None,
            Some("null"),
            Some("https://evil.example"),
            // A relayed page, on the port above.
            Some("https://192.168.1.20:8723"),
            // The same address without TLS could be somebody in between.
            Some("http://192.168.1.20:8722"),
            Some("https://192.168.1.20"),
        ] {
            assert!(!origin_is_ours(other, host, true), "{other:?}");
        }
    }

    #[test]
    fn guessing_gets_slower_and_stays_slow() {
        assert_eq!(sign_in_delay(2), Duration::ZERO);
        assert_eq!(sign_in_delay(3), Duration::from_secs(1));
        assert_eq!(sign_in_delay(6), Duration::from_secs(8));
        let delays: Vec<_> = (0..64).map(sign_in_delay).collect();
        assert!(delays.is_sorted());
        assert!(sign_in_delay(u32::MAX) >= Duration::from_secs(200));
    }

    #[test]
    fn one_network_cannot_guess_from_many_addresses() {
        let source = |text: &str| source(text.parse().unwrap());
        assert_eq!(source("2001:db8:1:2::1"), source("2001:db8:1:2:9:9:9:9"));
        assert_ne!(source("2001:db8:1:2::1"), source("2001:db8:1:3::1"));
        assert_ne!(source("192.168.1.2"), source("192.168.1.3"));
        assert_eq!(source("::ffff:192.168.1.2"), source("192.168.1.2"));
    }

    #[test]
    fn the_relay_reaches_only_this_computer() {
        let may = |text: &str| may_relay_to(text.parse().unwrap());
        assert!(may("127.0.0.1") && may("127.0.0.53") && may("::1") && may("::ffff:127.0.0.1"));
        assert!(!may("192.168.1.1") && !may("169.254.169.254") && !may("0.0.0.0") && !may("::"));
    }

    #[test]
    fn browsers_are_named_as_people_know_them() {
        for (user_agent, name) in [
            (
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/150.0.0.0 Safari/537.36",
                "Chrome · Linux",
            ),
            (
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/150.0.0.0 Safari/537.36 Edg/150.0.0.0",
                "Edge · Windows",
            ),
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 \
                 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1",
                "Safari · iPhone",
            ),
            (
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:150.0) Gecko/20100101 Firefox/150.0",
                "Firefox · macOS",
            ),
            (
                "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/150.0.0.0 Mobile Safari/537.36",
                "Chrome · Android",
            ),
            ("curl/8.5.0", "curl/8.5.0"),
            ("a\u{7}b", "a"),
            ("", ""),
        ] {
            assert_eq!(browser_name(user_agent), name, "{user_agent}");
        }
        assert_eq!(browser_name(&"x".repeat(500)).len(), 40);
    }
}
