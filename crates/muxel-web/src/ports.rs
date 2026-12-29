//! What each port has been for.
//!
//! To a browser, an address with its port is one site, whatever serves it. It goes on
//! with the files, the storage and the open tabs that it has of that site. So a port that
//! had a page of this computer never becomes the panel's, nor the other way round, and it
//! goes to another page only when there is none left that no page has had.

use crate::secrets;
use anyhow::{Context as _, Result};
use muxel_store::web as files;
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;
use std::path::PathBuf;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Ports {
    /// Those the panel had. The last is the one it has.
    panel: Vec<u16>,
    /// The one that was given out the longest time ago comes first.
    pages: Vec<Page>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Page {
    port: u16,
    /// The page's server, as an address has it.
    server: String,
    /// Another server had the port before.
    second_hand: bool,
}

fn path() -> Result<PathBuf> {
    let dir = files::secrets_dir().context("no data directory")?;
    Ok(dir.join("ports.json"))
}

/// Only the window that has the panel's port reads and writes this.
fn load() -> Result<Ports> {
    let path = path()?;
    match std::fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("reading {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ports::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn save(ports: &Ports) -> Result<()> {
    files::write_private(&path()?, &serde_json::to_vec(ports)?)
}

/// Whether a page of this computer was ever at `port`.
pub(crate) fn had_page(port: u16) -> Result<bool> {
    Ok(load()?.pages.iter().any(|page| page.port == port))
}

/// The panel is at `port` now. If it was at another one, every browser is signed out:
/// whatever serves that one next gets its cookies, and what its page has stored.
pub(crate) fn panel_is_at(port: u16) -> Result<()> {
    let mut ports = load()?;
    let before = ports.panel.last().copied();
    if before == Some(port) {
        return Ok(());
    }
    if before.is_some() {
        secrets::sign_out_all()?;
    }
    ports.panel.retain(|had| *had != port);
    ports.panel.push(port);
    save(&ports)
}

/// The ports in `among` that `server` may be relayed at, the best one first.
pub(crate) fn for_page(server: &str, among: RangeInclusive<u16>) -> Result<Vec<u16>> {
    let Ports { panel, pages } = load()?;
    let had = |port: &u16| pages.iter().any(|page| page.port == *port);
    let its_own = pages.iter().filter(|page| page.server == server);
    let others = pages.iter().filter(|page| page.server != server);
    Ok(its_own
        .rev()
        .map(|page| page.port)
        .chain(among.clone().filter(|port| !had(port)))
        .chain(others.map(|page| page.port))
        .filter(|port| among.contains(port) && !panel.contains(port))
        .collect())
}

/// `server` has `port` from now on. Whether another one had it before.
pub(crate) fn give(port: u16, server: &str) -> Result<bool> {
    let mut ports = load()?;
    let at = ports.pages.iter().position(|page| page.port == port);
    let before = at.map(|at| ports.pages.remove(at));
    let second_hand = before.is_some_and(|had| had.second_hand || had.server != server);
    ports.pages.push(Page {
        port,
        server: server.to_string(),
        second_hand,
    });
    save(&ports)?;
    Ok(second_hand)
}

#[cfg(test)]
mod tests {
    use super::{for_page, give, had_page, panel_is_at};

    #[test]
    fn a_port_is_not_used_for_something_else_while_another_is_left() {
        let root = std::env::temp_dir().join(format!("muxel-web-{}", uuid::Uuid::new_v4()));
        let _guard = muxel_store::test_support::set_root(root.clone());
        let choice = |server: &str| for_page(server, 11..=13).unwrap();
        panel_is_at(10).unwrap();
        assert_eq!(choice("shop"), [11, 12, 13]);
        assert!(!give(11, "shop").unwrap());
        assert!(!give(12, "docs").unwrap());
        assert_eq!(choice("shop"), [11, 13, 12]);
        assert_eq!(choice("docs"), [12, 13, 11]);
        assert_eq!(choice("blog"), [13, 11, 12]);
        // The one given out the longest time ago is the first to go.
        assert!(!give(11, "shop").unwrap());
        assert!(!give(13, "blog").unwrap());
        assert_eq!(choice("new"), [12, 11, 13]);
        assert!(give(12, "new").unwrap());
        // It stays second-hand.
        assert!(give(12, "new").unwrap());

        assert!(had_page(13).unwrap() && !had_page(14).unwrap());
        panel_is_at(9).unwrap();
        assert_eq!(for_page("new", 10..=12).unwrap(), [12, 11]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
