//! The web panel's files.
//!
//! `web.toml`, beside `config.toml`, holds its settings, which every open window
//! reads again when it changes. `web/` in the data directory holds what nobody
//! else may read (the password's hash, the sessions and the certificates' keys)
//! and the lock on the one port that all windows share. Each window with a
//! workspace open says in that workspace's folder how the window with the port
//! reaches it.

use crate::{FileLock, config_dir, data_dir, workspace_doc_path};
use anyhow::{Context as _, Result};
use muxel_core::Uuid;
use muxel_core::web::WebConfig;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The settings file.
pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("web.toml"))
}

/// The panel's settings; the defaults, which leave it off, when there are none.
/// One that can't be read is an error, so that it isn't taken for "off" and then
/// saved over.
pub fn load_config() -> Result<WebConfig> {
    let path = config_path().context("no config directory")?;
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(WebConfig::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn save_config(config: &WebConfig) -> Result<()> {
    let path = config_path().context("no config directory")?;
    write_private(&path, toml::to_string_pretty(config)?.as_bytes())
}

/// The directory for the panel's secrets.
pub fn secrets_dir() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("web"))
}

/// Where the window that has workspace `id` open says how to reach it.
pub fn endpoint_path(id: Uuid) -> Option<PathBuf> {
    workspace_doc_path(id).map(|doc| doc.with_file_name("web.json"))
}

/// Take the right to listen on the panel's port, unless another window has it.
/// It is given back when the lock is dropped, or the process ends.
pub fn try_own_port() -> Result<Option<FileLock>> {
    let file = open_private(
        &secrets_dir()
            .context("no data directory")?
            .join("port.lock"),
    )?;
    Ok(FileLock::take(file).ok())
}

/// Wait for the only right to change the secrets.
pub fn lock_secrets() -> Result<FileLock> {
    let file = open_private(
        &secrets_dir()
            .context("no data directory")?
            .join("secrets.lock"),
    )?;
    file.lock()?;
    Ok(FileLock(file))
}

fn open_private(path: &Path) -> Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        create_private_dir(dir)?;
    }
    private_options()
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))
}

fn private_options() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
}

fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

/// Replace `path` with a file only this user can read (on Windows, one with its
/// directory's permissions), so that a reader never sees half of it.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("a file needs a directory")?;
    create_private_dir(dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", Uuid::new_v4()));
    let written = private_options()
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| crate::rename_with_retry(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.with_context(|| format!("writing {}", path.display()))
}
