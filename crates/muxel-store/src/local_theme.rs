//! Desktop preference shared by the windows of a single data root. Kept
//! outside config.toml and the cloud's appearance records.

use anyhow::{Context as _, Result, ensure};
pub use muxel_core::control::theme::Selection;
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "local-theme.json";
const LIMIT: u64 = 1 << 20;

fn path() -> Result<PathBuf> {
    Ok(super::data_dir()
        .context("no data directory")?
        .join(FILE_NAME))
}

pub fn load() -> Result<Option<Selection>> {
    let path = path()?;
    match read_file(&path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("invalid local theme selection")?,
        )),
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn save(selection: &Selection) -> Result<()> {
    super::write_atomic(&path()?, &serde_json::to_vec(selection)?).context("saving the local theme")
}

pub fn clear() -> Result<()> {
    match std::fs::remove_file(path()?) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result.context("clearing the local theme"),
    }
}

/// Bound the read itself too: a hook can rewrite the file after the size check.
pub fn read_file(path: &Path) -> Result<Vec<u8>> {
    ensure!(path.is_absolute(), "the theme path must be absolute");
    let meta = path.metadata()?;
    ensure!(meta.is_file(), "expected a regular theme file");
    ensure!(meta.len() <= LIMIT, "theme file exceeds 1 MiB");
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "theme file exceeds 1 MiB");
    Ok(bytes)
}
