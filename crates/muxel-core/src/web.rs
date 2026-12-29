//! The web panel's rules: which addresses it may listen on, which requests it may
//! answer, and how fast somebody may guess at its password. The server is
//! `muxel-web`; the app's side of it is `muxel/src/app/web`.
//!
//! Whoever can use the panel can run commands as the person whose muxel it is, so
//! what is refused here matters more than what is allowed.

use serde::{Deserialize, Serialize};
use std::fmt;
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
    /// Who may connect, each as [`Network::parse`] takes it. Without any, whoever can
    /// reach the address.
    pub allowed: Vec<String>,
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
            allowed: Vec::new(),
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
    /// This in the list of who may connect isn't an address or a network. Leaving it out
    /// could let in everybody.
    Allowed(String),
    /// There is no password, and the user hasn't said that this is meant for
    /// everyone who could then use it.
    NoPassword,
}

impl WebConfig {
    pub fn address(&self) -> Option<IpAddr> {
        parse_address(&self.address)
    }

    /// Who may connect; see [`may_connect`].
    pub fn allowed(&self) -> Result<Vec<Network>, ConfigProblem> {
        let networks = self.allowed.iter().map(|typed| {
            Network::parse(typed).ok_or_else(|| ConfigProblem::Allowed(typed.clone()))
        });
        networks.collect()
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
        self.allowed()?;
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

/// An IP address, also in the brackets that one of IPv6 has in a web address.
fn parse_address(typed: &str) -> Option<IpAddr> {
    let typed = typed.trim();
    let bare = typed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(typed);
    bare.parse().ok()
}

/// One address, or all that begin with the same `bits`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Network {
    /// Its first address.
    address: IpAddr,
    bits: u8,
}

impl Network {
    /// `192.0.2.7`, `192.0.2.0/24` or `192.0.2.0/255.255.255.0`, and the same for IPv6.
    /// Any address of a network stands for it.
    pub fn parse(typed: &str) -> Option<Self> {
        let (address, mask) = match typed.split_once('/') {
            Some((address, mask)) => (address, Some(mask.trim())),
            None => (typed, None),
        };
        let written = parse_address(address)?;
        let address = written.to_canonical();
        let all = Self::all_bits(address);
        let bits = match mask {
            None => all,
            // The mask counts from the start of what an IPv4 address was written into.
            Some(_) if address != written => return None,
            Some(mask) => match mask.parse() {
                Ok(bits) => bits,
                Err(_) => Self::bits_of(mask.parse().ok()?, address)?,
            },
        };
        let network = Self { address, bits };
        (bits <= all).then(|| Self {
            address: network.first(),
            bits,
        })
    }

    /// How many ones a subnet mask for `address` begins with. There may be none after a
    /// zero: `0.0.0.255`, as routers have it, would be another set of addresses.
    fn bits_of(mask: IpAddr, address: IpAddr) -> Option<u8> {
        let (ones, first) = match (mask, address) {
            (IpAddr::V4(mask), IpAddr::V4(_)) => {
                (mask.to_bits().count_ones(), mask.to_bits().leading_ones())
            }
            (IpAddr::V6(mask), IpAddr::V6(_)) => {
                (mask.to_bits().count_ones(), mask.to_bits().leading_ones())
            }
            _ => return None,
        };
        (ones == first).then(|| u8::try_from(ones).ok())?
    }

    fn all_bits(address: IpAddr) -> u8 {
        if address.is_ipv4() { 32 } else { 128 }
    }

    fn first(self) -> IpAddr {
        let rest = u32::from(Self::all_bits(self.address) - self.bits);
        match self.address {
            IpAddr::V4(v4) => {
                let mask = u32::MAX.checked_shl(rest).unwrap_or(0);
                IpAddr::V4(Ipv4Addr::from_bits(v4.to_bits() & mask))
            }
            IpAddr::V6(v6) => {
                let mask = u128::MAX.checked_shl(rest).unwrap_or(0);
                IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & mask))
            }
        }
    }

    pub fn contains(self, address: IpAddr) -> bool {
        let address = address.to_canonical();
        let there = Self { address, ..self };
        address.is_ipv4() == self.address.is_ipv4() && there.first() == self.address
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.address)?;
        if self.bits < Self::all_bits(self.address) {
            write!(f, "/{}", self.bits)?;
        }
        Ok(())
    }
}

/// Whether somebody at `from` may connect to `to`, an address of this computer. The
/// computer itself always may: `from` is one of its own then, or the same as `to`.
pub fn may_connect(allowed: &[Network], from: IpAddr, to: Option<IpAddr>) -> bool {
    let from = from.to_canonical();
    allowed.is_empty()
        || from.is_loopback()
        || to.is_some_and(|to| to.to_canonical() == from)
        || allowed.iter().any(|network| network.contains(from))
}

/// A firewall on Linux that lets nobody through to a port until it is told to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Firewall {
    Firewalld,
    Ufw,
}

impl Firewall {
    pub const ALL: [Self; 2] = [Self::Firewalld, Self::Ufw];

    pub fn program(self) -> &'static str {
        match self {
            Self::Firewalld => "firewall-cmd",
            Self::Ufw => "ufw",
        }
    }

    /// The command that lets `allowed`, or everybody, through to the panel at `port` and
    /// to the pages that it relays. It holds after a restart, too.
    pub fn command(self, port: u16, allowed: &[Network]) -> String {
        let last = port.saturating_add(RELAY_PORTS);
        match self {
            Self::Firewalld => {
                let rule = |network: &Network| {
                    let family = if network.address.is_ipv4() {
                        "ipv4"
                    } else {
                        "ipv6"
                    };
                    format!(
                        " --add-rich-rule='rule family=\"{family}\" source address=\"{network}\" \
                         port port=\"{port}-{last}\" protocol=\"tcp\" accept'"
                    )
                };
                let options = if allowed.is_empty() {
                    format!(" --add-port={port}-{last}/tcp")
                } else {
                    allowed.iter().map(rule).collect()
                };
                // `--reload` would drop what others have opened until a restart only.
                format!("sudo firewall-cmd{options} && sudo firewall-cmd --permanent{options}")
            }
            Self::Ufw => {
                let rule = |from: &str| {
                    format!("sudo ufw allow proto tcp from {from} to any port {port}:{last}")
                };
                if allowed.is_empty() {
                    return rule("any");
                }
                let rules: Vec<_> = allowed.iter().map(|one| rule(&one.to_string())).collect();
                rules.join(" && ")
            }
        }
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

/// A page that a program on this computer serves for this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalPage {
    /// The name in its address, which some servers tell their sites apart by.
    pub host: String,
    pub port: u16,
    /// What comes after that: `/`, or `/docs?page=2#top`.
    pub rest: String,
}

impl LocalPage {
    /// `url`, if it is one of those. Only `http`: a certificate for `localhost` is one
    /// that nobody vouches for.
    pub fn parse(url: &str) -> Option<Self> {
        let url = url.trim();
        let (scheme, after) = url.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("http") {
            return None;
        }
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let (authority, rest) = after.split_at(end);
        let Authority { host, port } = Authority::parse(authority)?;
        let slash = if rest.starts_with('/') { "" } else { "/" };
        let page = Self {
            host,
            port: port.unwrap_or(80),
            rest: format!("{slash}{rest}"),
        };
        let clean = page.rest.bytes().all(|b| b.is_ascii_graphic());
        (page.port != 0 && clean && !page.addresses().is_empty()).then_some(page)
    }

    /// Where it may be listening, or nothing if that is another computer.
    pub fn addresses(&self) -> Vec<IpAddr> {
        let here = [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()];
        match self.host.parse::<IpAddr>() {
            // What a server says that listens on all of them.
            Ok(all) if all.is_unspecified() => here.to_vec(),
            Ok(one) if may_relay_to(one) => vec![one],
            Ok(_) => Vec::new(),
            Err(_) if self.host == "localhost" || self.host.ends_with(".localhost") => {
                here.to_vec()
            }
            Err(_) => Vec::new(),
        }
    }

    /// The host and port, as its address has them.
    pub fn authority(&self) -> String {
        let host = match self.host.parse::<IpAddr>() {
            Ok(all) if all.is_unspecified() => "localhost".to_string(),
            Ok(IpAddr::V6(v6)) => format!("[{v6}]"),
            _ => self.host.clone(),
        };
        match self.port {
            80 => host,
            port => format!("{host}:{port}"),
        }
    }

    /// The rest of `url`, if that is an address of the same server.
    pub fn same_server<'a>(&self, url: &'a str) -> Option<&'a str> {
        let there = Self::parse(url)?;
        let same = there.port == self.port
            && (there.host == self.host || (self.is_plain() && there.is_plain()));
        if !same {
            return None;
        }
        let after = url.trim().split_once("://")?.1;
        Some(&after[after.find(['/', '?', '#']).unwrap_or(after.len())..])
    }

    /// Not a name of its own, such as `shop.localhost`.
    fn is_plain(&self) -> bool {
        self.host == "localhost" || self.host.parse::<IpAddr>().is_ok()
    }
}

/// The cookies of a request without the panel's own, for a page that it relays. A
/// browser sends those to every port of a computer.
pub fn cookies_for_page(cookies: &str) -> Option<String> {
    let kept: Vec<&str> = cookies
        .split(';')
        .map(str::trim)
        .filter(|cookie| !cookie.is_empty() && !is_panel_cookie(cookie))
        .collect();
    (!kept.is_empty()).then(|| kept.join("; "))
}

/// A cookie that a relayed page sets, as one of the address it is relayed at. Nothing
/// for one that would replace the panel's own.
pub fn cookie_from_page(cookie: &str, tls: bool) -> Option<String> {
    if is_panel_cookie(cookie.trim()) {
        return None;
    }
    let mut parts = cookie.split(';').map(str::trim);
    let mut kept = vec![parts.next()?];
    kept.extend(parts.filter(|part| {
        let name = part.split('=').next().unwrap_or_default().trim();
        // `localhost` isn't the browser's name for this computer, and without HTTPS it
        // would drop one that wants that.
        !(part.is_empty()
            || name.eq_ignore_ascii_case("domain")
            || (!tls && name.eq_ignore_ascii_case("secure")))
    }));
    Some(kept.join("; "))
}

/// Of the panel on any port, for there can be two.
fn is_panel_cookie(cookie: &str) -> bool {
    // A browser sends one without a name as its value alone, which then looks like one
    // that has a name.
    let cookie = cookie.trim_start_matches(|c: char| c == '=' || c.is_whitespace());
    let name = cookie.split('=').next().unwrap_or_default().trim();
    let name = name.strip_prefix("__Host-").unwrap_or(name);
    name == TEXT_SIZE_COOKIE
        || name
            .strip_prefix(PANEL_COOKIE)
            .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
}

/// What the name of the panel's cookie starts with, before its port.
pub const PANEL_COOKIE: &str = "muxel-";

/// How large a device wants the letters in terminals. Its page sets it.
pub const TEXT_SIZE_COOKIE: &str = "muxel-text-size";

/// A page's own policy for what may be on it, without who may show it in a frame:
/// that is the panel's to say for a page it relays.
pub fn policy_for_frame(policy: &str) -> Option<String> {
    let kept: Vec<&str> = policy
        .split(';')
        .map(str::trim)
        .filter(|rule| {
            let name = rule.split_whitespace().next().unwrap_or_default();
            !(name.is_empty() || name.eq_ignore_ascii_case("frame-ancestors"))
        })
        .collect();
    (!kept.is_empty()).then(|| kept.join("; "))
}

#[cfg(test)]
mod tests {
    use super::{
        ConfigProblem, Firewall, LocalPage, Network, WebConfig, WithoutPassword, browser_name,
        cookie_from_page, cookies_for_page, host_is_ours, may_connect, may_relay_to,
        origin_is_ours, policy_for_frame, sign_in_delay, source,
    };
    use std::net::IpAddr;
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
        // It isn't left out, which could leave none and let in everybody.
        assert_eq!(
            problem(|c| c.allowed = vec!["192.0.2.0/24".into(), "home".into()]),
            ConfigProblem::Allowed("home".into())
        );
    }

    #[test]
    fn a_network_is_typed_with_its_bits_or_its_mask() {
        let read = |typed: &str| Network::parse(typed).map(|network| network.to_string());
        for (typed, meant) in [
            ("192.0.2.7", "192.0.2.7"),
            (" 192.0.2.7/32 ", "192.0.2.7"),
            ("192.168.1.0/24", "192.168.1.0/24"),
            ("192.168.1.20 / 24", "192.168.1.0/24"),
            ("192.168.1.0/255.255.255.0", "192.168.1.0/24"),
            ("10.1.2.3/255.255.240.0", "10.1.0.0/20"),
            ("10.0.0.0/255.255.255.255", "10.0.0.0"),
            ("0.0.0.0/0", "0.0.0.0/0"),
            ("10.0.0.0/0.0.0.0", "0.0.0.0/0"),
            ("fd12:3456::1/64", "fd12:3456::/64"),
            ("[fd00::1]", "fd00::1"),
            ("fd00::/ff00::", "fd00::/8"),
            ("::/0", "::/0"),
            ("::ffff:192.0.2.7", "192.0.2.7"),
        ] {
            assert_eq!(read(typed).as_deref(), Some(meant), "{typed}");
        }
        for typed in [
            "",
            "/",
            "/24",
            "home",
            "192.168.1",
            "192.168.1.300",
            "192.168.1.0/",
            "192.168.1.0/33",
            "192.168.1.0/-1",
            "192.168.1.0/24/24",
            "192.168.1.0/0.0.0.255",
            "192.168.1.0/255.0.255.0",
            "192.168.1.0/ffff::",
            "fd00::/129",
            "fd00::/255.0.0.0",
            "::ffff:192.0.2.0/120",
            "192.168.1.1-192.168.1.9",
        ] {
            assert_eq!(read(typed), None, "{typed}");
        }
    }

    #[test]
    fn only_those_on_the_list_may_connect() {
        let list = |typed: &[&str]| -> Vec<_> {
            typed.iter().filter_map(|one| Network::parse(one)).collect()
        };
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let to = Some(ip("192.168.1.5"));
        let allowed = list(&["192.168.1.64/26", "10.0.0.9", "fd00::/8"]);
        for from in [
            "192.168.1.64",
            "192.168.1.127",
            "::ffff:192.168.1.70",
            "10.0.0.9",
            "fd12::1",
        ] {
            assert!(may_connect(&allowed, ip(from), to), "{from}");
        }
        for from in [
            "192.168.1.63",
            "192.168.1.128",
            "::ffff:192.168.1.63",
            "10.0.0.8",
            "fe80::1",
            // The same bits, but of IPv6.
            "c0a8:0140::",
        ] {
            assert!(!may_connect(&allowed, ip(from), to), "{from}");
        }
        // This computer, by any of its addresses.
        for (from, to) in [
            ("127.0.0.1", "127.0.0.1"),
            ("::1", "::1"),
            ("::ffff:127.0.0.1", "::ffff:127.0.0.1"),
            ("192.168.1.5", "192.168.1.5"),
            ("192.168.1.5", "::ffff:192.168.1.5"),
        ] {
            assert!(may_connect(&allowed, ip(from), Some(ip(to))), "{from}");
        }
        assert!(!may_connect(&allowed, ip("192.168.1.5"), None));
        assert!(may_connect(&[], ip("203.0.113.1"), to));
        let everybody = list(&["0.0.0.0/0"]);
        assert!(may_connect(&everybody, ip("203.0.113.1"), to));
        assert!(!may_connect(&everybody, ip("2001:db8::1"), to));
    }

    #[test]
    fn a_firewall_is_opened_for_who_may_connect() {
        let everybody = |firewall: Firewall| firewall.command(8722, &[]);
        assert_eq!(
            everybody(Firewall::Firewalld),
            "sudo firewall-cmd --add-port=8722-8730/tcp && \
             sudo firewall-cmd --permanent --add-port=8722-8730/tcp"
        );
        assert_eq!(
            everybody(Firewall::Ufw),
            "sudo ufw allow proto tcp from any to any port 8722:8730"
        );
        let allowed = ["192.168.1.9/255.255.255.0", "fd00::7"];
        let allowed = allowed.map(|typed| Network::parse(typed).unwrap());
        let options = " --add-rich-rule='rule family=\"ipv4\" source address=\"192.168.1.0/24\" \
                       port port=\"9000-9008\" protocol=\"tcp\" accept' \
                       --add-rich-rule='rule family=\"ipv6\" source address=\"fd00::7\" \
                       port port=\"9000-9008\" protocol=\"tcp\" accept'";
        assert_eq!(
            Firewall::Firewalld.command(9000, &allowed),
            format!("sudo firewall-cmd{options} && sudo firewall-cmd --permanent{options}")
        );
        assert_eq!(
            Firewall::Ufw.command(9000, &allowed),
            "sudo ufw allow proto tcp from 192.168.1.0/24 to any port 9000:9008 && \
             sudo ufw allow proto tcp from fd00::7 to any port 9000:9008"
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

    #[test]
    fn only_pages_of_this_computer_are_relayed() {
        let page = |url: &str| LocalPage::parse(url).map(|page| (page.authority(), page.rest));
        let is = |authority: &str, rest: &str| Some((authority.to_string(), rest.to_string()));
        assert_eq!(page("http://localhost:5173"), is("localhost:5173", "/"));
        assert_eq!(
            page("HTTP://LocalHost:3000/a?b#c"),
            is("localhost:3000", "/a?b#c")
        );
        assert_eq!(page("http://127.0.0.1?x=1"), is("127.0.0.1", "/?x=1"));
        assert_eq!(page("http://[::1]:8080/"), is("[::1]:8080", "/"));
        assert_eq!(page("http://0.0.0.0:4000/x"), is("localhost:4000", "/x"));
        assert_eq!(
            page("http://shop.localhost:4000"),
            is("shop.localhost:4000", "/")
        );
        for elsewhere in [
            "https://localhost:3000",
            "http://example.com",
            "http://192.168.1.4:3000",
            "http://169.254.169.254/latest",
            "http://localhost.example.com",
            "http://user@localhost:3000",
            "http://localhost:0",
            "http://localhost:99999",
            "http://localhost:3000/a\r\nX-Other: 1",
            "file:///etc/passwd",
            "localhost:3000",
            "",
        ] {
            assert_eq!(page(elsewhere), None, "{elsewhere}");
        }
    }

    #[test]
    fn an_address_of_the_same_server_is_known() {
        let page = LocalPage::parse("http://localhost:3000/").unwrap();
        assert_eq!(
            page.same_server("http://localhost:3000/in?a#b"),
            Some("/in?a#b")
        );
        assert_eq!(page.same_server("http://127.0.0.1:3000"), Some(""));
        assert_eq!(page.same_server("http://localhost:3001/"), None);
        assert_eq!(page.same_server("http://shop.localhost:3000/"), None);
        assert_eq!(page.same_server("https://example.com/"), None);
        let named = LocalPage::parse("http://shop.localhost:3000/").unwrap();
        assert_eq!(named.same_server("http://localhost:3000/"), None);
        assert_eq!(
            named.same_server("http://shop.localhost:3000/x"),
            Some("/x")
        );
    }

    #[test]
    fn a_relayed_page_never_has_the_panels_cookies() {
        assert_eq!(
            cookies_for_page(
                "a=1; __Host-muxel-8722=secret; muxel-8722=x; muxel-text-size=12;muxel-theme=dark"
            ),
            Some("a=1; muxel-theme=dark".into())
        );
        assert_eq!(cookies_for_page("muxel-8722=x"), None);
        assert_eq!(cookies_for_page(""), None);
        assert_eq!(cookie_from_page("__Host-muxel-8722=x; Path=/", true), None);
        assert_eq!(cookie_from_page(" muxel-9000 = x", true), None);
        assert_eq!(cookie_from_page("= muxel-8722=x; Path=/", true), None);
        assert_eq!(
            cookie_from_page("id=1; Domain=localhost; Path=/; Secure; HttpOnly", true),
            Some("id=1; Path=/; Secure; HttpOnly".into())
        );
        assert_eq!(
            cookie_from_page("id=1; domain=localhost; secure", false),
            Some("id=1".into())
        );
    }

    #[test]
    fn a_page_doesnt_say_who_may_frame_it() {
        assert_eq!(
            policy_for_frame("default-src 'self'; Frame-Ancestors 'none'; img-src *"),
            Some("default-src 'self'; img-src *".into())
        );
        assert_eq!(policy_for_frame("frame-ancestors 'none'"), None);
    }
}
