//! This computer's names and addresses.

use std::net::IpAddr;

/// This computer's name, without a domain, or nothing if it can't be read.
pub fn hostname() -> Option<String> {
    let name = raw_hostname()?;
    let short = name.split('.').next()?.trim().to_ascii_lowercase();
    (!short.is_empty()).then_some(short)
}

#[cfg(unix)]
fn raw_hostname() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its whole length, and a name that fills it
    // is dropped below for want of an end.
    let read = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    let end = buffer.iter().position(|&byte| byte == 0)?;
    (read == 0).then(|| String::from_utf8_lossy(&buffer[..end]).into_owned())
}

#[cfg(not(unix))]
fn raw_hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

/// The names other devices may know this computer by, with `extra` from Settings.
pub(crate) fn names(extra: &[String]) -> Vec<String> {
    let mut names = vec!["localhost".to_string()];
    if let Some(name) = hostname() {
        names.push(format!("{name}.local"));
        names.push(name);
    }
    names.extend(
        extra
            .iter()
            .map(|name| name.trim().trim_end_matches('.').to_ascii_lowercase()),
    );
    names.retain(|name| !name.is_empty() && name.is_ascii());
    names.sort();
    names.dedup();
    names
}

/// The addresses other devices can reach this computer at, IPv4 first.
pub fn addresses() -> Vec<IpAddr> {
    let mut addresses: Vec<IpAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|interface| interface.ip())
        // A link-local IPv6 address only works together with an interface name.
        .filter(|ip| {
            !ip.is_loopback() && !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local())
        })
        .collect();
    addresses.sort();
    addresses.dedup();
    addresses
}
