//! The password and the browsers that are signed in.
//!
//! Both are in one file that every window reads when it needs it: Settings may be
//! open in another window than the one that has the port. The file holds only
//! hashes, so reading it doesn't let anyone in.

use crate::serve::Peer;
use anyhow::{Context as _, Result};
use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher as _, PasswordVerifier as _};
use muxel_core::web::{browser_name, sign_in_delay, source};
use muxel_store::web as files;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq as _;
use uuid::Uuid;

/// How long a browser stays signed in without being used.
const IDLE_DAYS: u64 = 30;
/// Noting every use would write the file all the time.
const NOTE_USE_EVERY: u64 = 10 * 60;
const MAX_SESSIONS: usize = 200;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Secrets {
    password: Option<String>,
    sessions: Vec<Session>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Session {
    id: Uuid,
    /// SHA-256 of what the browser's cookie holds.
    token: String,
    /// SHA-256 of what its page holds; see [`Key`].
    key: String,
    /// Made over HTTPS. One made over HTTP may have been read on the way, so it
    /// doesn't count there.
    tls: bool,
    browser: String,
    address: String,
    created: u64,
    used: u64,
}

/// A signed-in browser, for the list in Settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: Uuid,
    /// What it calls itself.
    pub browser: String,
    pub address: String,
    /// Unix seconds.
    pub created: u64,
    pub used: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn load() -> Result<Secrets> {
    let path = files::secrets_dir()
        .context("no data directory")?
        .join("secrets.json");
    match std::fs::read(&path) {
        // Damaged is an error and not "no password": that would let anyone in.
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("reading {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Secrets::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Change the secrets with every other window kept out meanwhile.
fn change<R>(change: impl FnOnce(&mut Secrets) -> R) -> Result<R> {
    let _lock = files::lock_secrets()?;
    let mut secrets = load()?;
    let result = change(&mut secrets);
    save(&secrets)?;
    Ok(result)
}

fn save(secrets: &Secrets) -> Result<()> {
    let path = files::secrets_dir()
        .context("no data directory")?
        .join("secrets.json");
    files::write_private(&path, &serde_json::to_vec(secrets)?)
}

pub fn has_password() -> Result<bool> {
    Ok(load()?.password.is_some())
}

/// Set the password, and sign every browser out.
pub fn set_password(password: &str) -> Result<()> {
    anyhow::ensure!(!password.is_empty(), "the password is empty");
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|error| anyhow::anyhow!("hashing the password: {error}"))?
        .to_string();
    let _lock = files::lock_secrets()?;
    save(&Secrets {
        password: Some(hash),
        sessions: Vec::new(),
    })
}

/// Let anyone who reaches the panel in without a password.
pub fn remove_password() -> Result<()> {
    let _lock = files::lock_secrets()?;
    save(&Secrets::default())
}

pub fn sessions() -> Result<Vec<SessionInfo>> {
    let now = now();
    let mut sessions: Vec<SessionInfo> = load()?
        .sessions
        .into_iter()
        .filter(|session| session.is_current(now))
        .map(|session| SessionInfo {
            id: session.id,
            browser: session.browser,
            address: session.address,
            created: session.created,
            used: session.used,
        })
        .collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.used));
    Ok(sessions)
}

pub fn sign_out_all() -> Result<()> {
    change(|secrets| secrets.sessions.clear())
}

pub(crate) fn sign_out(id: Uuid) -> Result<()> {
    change(|secrets| secrets.sessions.retain(|session| session.id != id))
}

impl Session {
    fn is_current(&self, now: u64) -> bool {
        now.saturating_sub(self.used) < IDLE_DAYS * 24 * 60 * 60
    }
}

/// Whether somebody may use the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Access {
    /// There is no password to ask for.
    Open,
    SignedIn(Uuid),
    Refused,
}

/// The second half of a session. Browsers send a cookie to every port of a
/// computer, so whatever else listens on this one may get to see it. The page
/// keeps this half in its own storage, which no other port's page can read.
#[derive(Clone, Copy)]
pub(crate) enum Key<'a> {
    Shown(Option<&'a str>),
    /// For pictures, which a browser fetches with the cookie alone.
    NotNeeded,
}

/// What one of `tokens`, from a browser's cookies, allows together with `key`: a page on
/// another port can add cookies of the same name. `open` is whether the user said that
/// anybody may do without, for the file with the password can be gone. Anything unreadable
/// refuses.
pub(crate) fn access(tokens: &[&str], key: Key, tls: bool, open: bool) -> Access {
    let secrets = match load() {
        Ok(secrets) => secrets,
        Err(error) => {
            log::warn!("web panel: {error:#}");
            return Access::Refused;
        }
    };
    if secrets.password.is_none() {
        return if open { Access::Open } else { Access::Refused };
    }
    let tokens: Vec<String> = tokens.iter().map(|token| hash_token(token)).collect();
    let key = match key {
        Key::Shown(None) => return Access::Refused,
        Key::Shown(Some(key)) => Some(hash_token(key)),
        Key::NotNeeded => None,
    };
    let now = now();
    let found = secrets
        .sessions
        .iter()
        .find(|session| {
            let is_its = |token: &String| session.token.as_bytes().ct_eq(token.as_bytes()).into();
            tokens.iter().any(is_its)
        })
        .filter(|session| session.is_current(now) && session.tls == tls)
        .filter(|session| {
            key.is_none_or(|key| bool::from(session.key.as_bytes().ct_eq(key.as_bytes())))
        });
    let Some(session) = found else {
        return Access::Refused;
    };
    let id = session.id;
    if now.saturating_sub(session.used) > NOTE_USE_EVERY {
        let noted = change(|secrets| {
            if let Some(session) = secrets.sessions.iter_mut().find(|s| s.id == id) {
                session.used = now;
            }
        });
        if let Err(error) = noted {
            log::warn!("web panel: {error:#}");
        }
    }
    Access::SignedIn(id)
}

/// Whether a connection that was let in with `access` still may stay.
pub(crate) fn still_allowed(access: Access) -> bool {
    let Ok(secrets) = load() else {
        return false;
    };
    match access {
        Access::Open => secrets.password.is_none(),
        Access::SignedIn(id) => {
            secrets.password.is_some() && secrets.sessions.iter().any(|session| session.id == id)
        }
        Access::Refused => false,
    }
}

fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// A secret nobody can guess.
pub(crate) fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| anyhow::anyhow!("no random numbers: {error}"))?;
    Ok(hex::encode(bytes))
}

/// The two halves of a new session.
pub(crate) struct SignedIn {
    pub(crate) token: String,
    pub(crate) key: String,
}

/// Check `password`, which takes a while on purpose, and sign the browser that
/// calls itself `browser` in. `None` when it is wrong.
pub(crate) fn sign_in(password: &str, browser: &str, peer: Peer) -> Result<Option<SignedIn>> {
    let Some(hash) = load()?.password else {
        return Ok(None);
    };
    let parsed =
        PasswordHash::new(&hash).map_err(|error| anyhow::anyhow!("the saved password: {error}"))?;
    if Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_err()
    {
        return Ok(None);
    }
    let (token, key) = (random_token()?, random_token()?);
    let now = now();
    let session = Session {
        id: Uuid::new_v4(),
        token: hash_token(&token),
        key: hash_token(&key),
        tls: peer.tls,
        browser: browser_name(browser),
        address: peer.address.to_canonical().to_string(),
        created: now,
        used: now,
    };
    let signed_in = change(|secrets| {
        // Changed while this one was checked: the old one no longer counts.
        if secrets.password.as_deref() != Some(&hash) {
            return false;
        }
        secrets.sessions.retain(|session| session.is_current(now));
        secrets.sessions.push(session);
        let extra = secrets.sessions.len().saturating_sub(MAX_SESSIONS);
        secrets.sessions.drain(..extra);
        true
    })?;
    Ok(signed_in.then_some(SignedIn { token, key }))
}

/// Slows down whoever keeps getting the password wrong.
#[derive(Default)]
pub(crate) struct Attempts {
    by_source: HashMap<IpAddr, (u32, Instant)>,
}

impl Attempts {
    const REMEMBERED: Duration = Duration::from_secs(60 * 60);
    const MAX_SOURCES: usize = 4096;

    /// Count one more try from `address`, before it is checked, so that many at
    /// once don't all get through. `Err` is how long to wait instead.
    pub(crate) fn begin(&mut self, address: IpAddr, now: Instant) -> Result<(), Duration> {
        if self.by_source.len() >= Self::MAX_SOURCES {
            self.by_source
                .retain(|_, (_, last)| now.duration_since(*last) < Self::REMEMBERED);
        }
        let source = source(address);
        let full = self.by_source.len() >= Self::MAX_SOURCES;
        if full && !self.by_source.contains_key(&source) {
            return Err(Duration::from_secs(60));
        }
        let (failures, last) = self.by_source.entry(source).or_insert((0, now));
        let since = now.duration_since(*last);
        if since >= Self::REMEMBERED {
            *failures = 0;
        }
        let wait = sign_in_delay(*failures);
        if since < wait {
            return Err(wait - since);
        }
        *failures = failures.saturating_add(1);
        *last = now;
        Ok(())
    }

    pub(crate) fn succeeded(&mut self, address: IpAddr) {
        self.by_source.remove(&source(address));
    }
}

#[cfg(test)]
mod tests {
    use super::{Access, Attempts, Key, SignedIn, access, sign_in, still_allowed};
    use super::{has_password, remove_password, sessions, set_password, sign_out_all};
    use crate::serve::Peer;
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{Duration, Instant};

    const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    const PEER: Peer = Peer {
        address: HERE,
        tls: true,
    };

    fn nobody() -> Access {
        access(&[], Key::Shown(None), true, true)
    }

    fn with(session: &SignedIn) -> Access {
        let tokens = ["another", &session.token];
        access(&tokens, Key::Shown(Some(&session.key)), true, true)
    }

    fn isolated() -> (muxel_store::test_support::TestRoot, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("muxel-web-{}", uuid::Uuid::new_v4()));
        (muxel_store::test_support::set_root(root.clone()), root)
    }

    #[test]
    fn a_password_lets_in_only_who_knows_it() {
        let (_guard, root) = isolated();
        assert_eq!(nobody(), Access::Open);
        // Unless that isn't what the user wanted.
        let refused = access(&[], Key::Shown(None), true, false);
        assert_eq!(refused, Access::Refused);
        set_password("correct horse").unwrap();
        assert!(has_password().unwrap());
        assert_eq!(nobody(), Access::Refused);
        assert!(sign_in("wrong", "Firefox/1", PEER).unwrap().is_none());
        let session = sign_in("correct horse", "Firefox/1", PEER);
        let session = session.unwrap().unwrap();
        let let_in = with(&session);
        assert!(matches!(let_in, Access::SignedIn(_)));
        assert_eq!(access(&["0"], Key::NotNeeded, true, true), Access::Refused);
        assert_eq!(sessions().unwrap()[0].browser, "Firefox");
        // The file holds neither of them.
        let file = std::fs::read_to_string(root.join("data/web/secrets.json")).unwrap();
        for secret in ["correct horse", &session.token, &session.key] {
            assert!(!file.contains(secret));
        }

        // A new password signs everyone out, connected or not.
        set_password("another").unwrap();
        assert_eq!(with(&session), Access::Refused);
        assert!(!still_allowed(let_in));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_cookie_that_another_port_got_to_see_is_not_enough() {
        let (_guard, root) = isolated();
        set_password("x").unwrap();
        let SignedIn { token, key } = sign_in("x", "", PEER).unwrap().unwrap();
        let tokens = [&*token];
        for wrong in [None, Some(&*token), Some("")] {
            let refused = access(&tokens, Key::Shown(wrong), true, true);
            assert_eq!(refused, Access::Refused);
        }
        assert!(matches!(
            access(&tokens, Key::NotNeeded, true, true),
            Access::SignedIn(_)
        ));
        // Nor does a session count over HTTP that was made over HTTPS, or the
        // other way round.
        let refused = access(&tokens, Key::Shown(Some(&key)), false, true);
        assert_eq!(refused, Access::Refused);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn adding_a_password_ends_open_access() {
        let (_guard, root) = isolated();
        assert!(still_allowed(Access::Open));
        set_password("x").unwrap();
        assert!(!still_allowed(Access::Open));
        let session = sign_in("x", "", PEER).unwrap().unwrap();
        sign_out_all().unwrap();
        assert_eq!(with(&session), Access::Refused);
        remove_password().unwrap();
        assert_eq!(nobody(), Access::Open);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_damaged_file_lets_nobody_in() {
        let (_guard, root) = isolated();
        set_password("x").unwrap();
        std::fs::write(root.join("data/web/secrets.json"), "{").unwrap();
        assert_eq!(nobody(), Access::Refused);
        assert!(!still_allowed(Access::Open));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_can_read_the_secrets() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_guard, root) = isolated();
        set_password("x").unwrap();
        let mode = |path: &str| {
            let meta = std::fs::metadata(root.join(path)).unwrap();
            meta.permissions().mode() & 0o777
        };
        assert_eq!(mode("data/web"), 0o700);
        assert_eq!(mode("data/web/secrets.json"), 0o600);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn guesses_at_once_count_before_they_are_checked() {
        let mut attempts = Attempts::default();
        let now = Instant::now();
        let through = (0..50)
            .filter(|_| attempts.begin(HERE, now).is_ok())
            .count();
        assert_eq!(through, 3);
        let wait = attempts.begin(HERE, now).unwrap_err();
        assert!(attempts.begin(HERE, now + wait).is_ok());
        // Every user of this computer has these addresses as well.
        for same in ["127.9.9.9", "::1", "::ffff:127.0.0.2"] {
            assert!(
                attempts.begin(same.parse().unwrap(), now).is_err(),
                "{same}"
            );
        }
        // Somebody else isn't held up by it.
        assert!(attempts.begin("10.0.0.9".parse().unwrap(), now).is_ok());
        attempts.succeeded(HERE);
        assert!(attempts.begin(HERE, now + Duration::from_millis(1)).is_ok());
    }
}
