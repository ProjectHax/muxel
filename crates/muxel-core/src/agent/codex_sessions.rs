//! Bounded lookups in Codex's dated rollout store.

use super::{codex_session_meta, is_codex_thread_id_hint, paths_loosely_equal};
use chrono::{DateTime, FixedOffset, Local, NaiveDate, Timelike, Utc};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodexSession {
    pub id: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CodexResumePath {
    Found(PathBuf),
    /// Neither the exact saved path nor its compression sibling is a usable file.
    Missing,
    /// A dated search or untrusted path cannot establish that the rollout is gone.
    Unknown,
}

/// A failed bounded lookup may be reused while its day directories are unchanged.
/// Capture/check these stamps on the background executor, never in a UI update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodexHintMiss {
    hint: String,
    directories: Vec<(PathBuf, Option<SystemTime>)>,
    scanned_at: Instant,
}

impl CodexHintMiss {
    /// Capture before enumerating so a concurrent file creation forces a retry.
    pub fn capture(home: &Path, hint: &str, now: Instant) -> Self {
        Self {
            hint: hint.to_string(),
            directories: directories(home, hint)
                .into_iter()
                .map(|path| {
                    let modified = stat(&path)
                        .ok()
                        .and_then(|metadata| metadata.modified().ok());
                    (path, modified)
                })
                .collect(),
            scanned_at: now,
        }
    }

    pub fn reusable_for(&self, current: &Self) -> bool {
        self.hint == current.hint
            && self.directories == current.directories
            && current
                .scanned_at
                .saturating_duration_since(self.scanned_at)
                < Duration::from_secs(30)
    }
}

fn creation_time(hint: &str) -> Option<DateTime<Utc>> {
    if !is_codex_thread_id_hint(hint) {
        return None;
    }
    let value = hint
        .strip_suffix("...")
        .map(|prefix| format!("{prefix}0000000"))
        .unwrap_or_else(|| hint.to_string());
    let uuid = Uuid::parse_str(&value).ok()?;
    if uuid.get_version_num() != 7 {
        return None;
    }
    let mut timestamp = [0; 8];
    timestamp[2..].copy_from_slice(&uuid.as_bytes()[..6]);
    DateTime::from_timestamp_millis(i64::from_be_bytes(timestamp))
}

fn dates(local: DateTime<FixedOffset>) -> Vec<NaiveDate> {
    let day = local.date_naive();
    let seconds = local.time().num_seconds_from_midnight();
    let neighbor = if seconds < 300 {
        day.pred_opt()
    } else if seconds >= 86_100 {
        day.succ_opt()
    } else {
        let utc_day = local.with_timezone(&Utc).date_naive();
        (utc_day != day).then_some(utc_day)
    };
    std::iter::once(day).chain(neighbor).collect()
}

pub(super) fn directories(home: &Path, hint: &str) -> Vec<PathBuf> {
    directories_in(&home.join(".codex/sessions"), hint)
}

fn directories_in(sessions: &Path, hint: &str) -> Vec<PathBuf> {
    let Some(created) = creation_time(hint) else {
        return Vec::new();
    };
    let local = created.with_timezone(&Local).fixed_offset();
    dates(local)
        .into_iter()
        .map(|day| sessions.join(day.format("%Y/%m/%d").to_string()))
        .collect()
}

fn list(path: &Path) -> io::Result<std::fs::ReadDir> {
    #[cfg(test)]
    super::codex_lookup_tests::record_directory(path);
    std::fs::read_dir(path)
}

fn stat(path: &Path) -> io::Result<std::fs::Metadata> {
    #[cfg(test)]
    super::codex_lookup_tests::record_stat(path);
    std::fs::metadata(path)
}

fn filename_uuid(name: &std::ffi::OsStr) -> Option<&str> {
    let name = name.to_str()?;
    let stem = name
        .strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))?;
    let start = stem.len().checked_sub(36)?;
    if stem.get(start.checked_sub(1)?..start)? != "-" {
        return None;
    }
    stem.get(start..)
}

pub(super) fn filename_id(path: &Path) -> Option<Uuid> {
    Uuid::parse_str(filename_uuid(path.file_name()?)?).ok()
}

/// Identify an uncompressed rollout before opening it, using its UUIDv7 launch time.
pub fn codex_rollout_identity(path: &Path) -> Option<(&str, SystemTime)> {
    if path.extension()? != "jsonl" {
        return None;
    }
    let id = filename_uuid(path.file_name()?)?;
    Some((id, creation_time(id)?.into()))
}

pub fn codex_session_from_hint(home: &Path, hint: &str, cwd: &Path) -> Option<CodexSession> {
    let prefix = hint
        .strip_suffix("...")
        .unwrap_or(hint)
        .to_ascii_lowercase();
    let mut matched: Option<CodexSession> = None;
    let mut unresolved = HashSet::new();
    for directory in directories(home, hint) {
        let entries = match list(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for entry in entries {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let Some(file_uuid) = filename_uuid(&name) else {
                continue;
            };
            if !file_uuid
                .get(..prefix.len())
                .is_some_and(|value| value.eq_ignore_ascii_case(&prefix))
            {
                continue;
            }
            let Ok(file_id) = Uuid::parse_str(file_uuid) else {
                continue;
            };
            let path = entry.path();
            let (id, recorded_cwd) = match codex_session_meta(&path) {
                Ok(Some(meta)) => meta,
                Ok(None) => continue,
                Err(_) => {
                    unresolved.insert(file_id);
                    continue;
                }
            };
            if Uuid::parse_str(&id).ok() != Some(file_id)
                || !paths_loosely_equal(Path::new(&recorded_cwd), cwd)
            {
                continue;
            }
            let id = file_id.to_string();
            if matched.as_ref().is_some_and(|session| session.id != id) {
                return None;
            }
            matched = Some(CodexSession { id, path });
        }
    }
    let matched = matched?;
    let id = Uuid::parse_str(&matched.id).ok()?;
    // A compressed/uncompressed sibling cannot add another thread identity
    // once this id's cwd and top-level metadata have been verified.
    unresolved
        .iter()
        .all(|candidate| *candidate == id)
        .then_some(matched)
}

/// The most of a rollout that one look reads. In 953 saved sessions the
/// longest line ahead of the first message was 1.1 MB.
const LAUNCH_READ_MAX: u64 = 4 << 20;

/// Whether a Codex launched with a task has taken it, by its own rollout. Codex
/// creates that file as the first turn starts and saves the user's message a few
/// seconds into it, so only the message shows that the task was taken.
#[derive(Debug)]
pub struct CodexLaunchRollout {
    sessions: PathBuf,
    launched_at: SystemTime,
    folder: Option<PathBuf>,
    thread: String,
    path: Option<PathBuf>,
    read: u64,
    /// Whether the conversation is in `folder`, once its first record is read.
    here: Option<bool>,
}

impl CodexLaunchRollout {
    /// `sessions` is Codex's rollout store, and `folder` where Codex was launched,
    /// if that is known ([`super::codex_launch_folder`]).
    pub fn new(sessions: PathBuf, launched_at: SystemTime, folder: Option<PathBuf>) -> Self {
        Self {
            sessions,
            launched_at,
            folder,
            thread: String::new(),
            path: None,
            read: 0,
            here: None,
        }
    }

    /// The first message in conversation `thread`, named as in Codex's title,
    /// once Codex has saved it. A conversation older than the launch, or one in
    /// another folder, has none: someone opened it in the pane. Only a background
    /// worker may call this. It reads on from where the last call stopped.
    pub fn first_message(&mut self, thread: &str) -> Option<String> {
        if SystemTime::from(creation_time(thread)?) < self.launched_at {
            return None;
        }
        if self.thread != thread {
            self.thread = thread.to_owned();
            self.path = None;
            self.read = 0;
            self.here = None;
        }
        if self.path.is_none() {
            self.path = directories_in(&self.sessions, thread)
                .iter()
                .find_map(|day| rollout_in(day, thread));
        }
        let mut file = std::fs::File::open(self.path.as_ref()?).ok()?;
        file.seek(SeekFrom::Start(self.read)).ok()?;
        let mut lines = BufReader::new(file.take(LAUNCH_READ_MAX));
        let mut line = Vec::new();
        loop {
            line.clear();
            lines.read_until(b'\n', &mut line).ok()?;
            // Codex may still be writing the last line.
            if line.last() != Some(&b'\n') {
                return None;
            }
            self.read += line.len() as u64;
            let Ok(line) = serde_json::from_slice::<serde_json::Value>(&line) else {
                continue;
            };
            if self.here.is_none() && line["type"] == "session_meta" {
                let recorded = line["payload"]["cwd"].as_str().map(Path::new);
                self.here = Some(self.folder.as_deref().is_none_or(|folder| {
                    recorded.is_some_and(|recorded| paths_loosely_equal(recorded, folder))
                }));
            }
            if let Some(message) = user_message(&line) {
                return (self.here == Some(true)).then_some(message);
            }
        }
    }
}

fn rollout_in(day: &Path, thread: &str) -> Option<PathBuf> {
    let id = thread.strip_suffix("...").unwrap_or(thread);
    list(day).ok()?.flatten().find_map(|entry| {
        filename_uuid(&entry.file_name())?
            .get(..id.len())?
            .eq_ignore_ascii_case(id)
            .then(|| entry.path())
    })
}

/// The text of the message a rollout line completes, if it is the user's. Codex
/// also sends AGENTS.md and the like in the user's role, but only as response
/// items.
fn user_message(line: &serde_json::Value) -> Option<String> {
    if line["type"] != "event_msg" {
        return None;
    }
    let payload = &line["payload"];
    // Codex before 0.158 can still write its older history, without items.
    if payload["type"] == "user_message" {
        return payload["message"].as_str().map(str::to_owned);
    }
    let item = &payload["item"];
    (payload["type"] == "item_completed" && item["type"] == "UserMessage").then(|| {
        let content = item["content"].as_array().into_iter().flatten();
        let text: Vec<_> = content.filter_map(|part| part["text"].as_str()).collect();
        text.join("\n")
    })
}

/// A stored path takes one stat in the normal case. A rollout compressed since
/// capture may have its exact `.zst` sibling instead; no directory scan is needed.
/// Archived sessions are deliberately excluded: Codex requires unarchive first.
pub fn codex_resume_path(
    home: &Path,
    id: &str,
    saved: Option<&Path>,
) -> io::Result<CodexResumePath> {
    let Ok(id) = Uuid::parse_str(id) else {
        return Ok(CodexResumePath::Unknown);
    };
    if let Some(path) = saved {
        if !path.starts_with(home.join(".codex/sessions"))
            || path
                .components()
                .any(|component| matches!(component, Component::ParentDir))
            || filename_id(path) != Some(id)
        {
            return Ok(CodexResumePath::Unknown);
        }
        match stat(path) {
            Ok(metadata) if metadata.is_file() => {
                return Ok(CodexResumePath::Found(path.to_path_buf()));
            }
            // A directory at the saved filename does not rule out a valid
            // compression sibling. Both exact paths must be checked.
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let sibling = match path.extension().and_then(|extension| extension.to_str()) {
            Some("jsonl") => path.with_extension("jsonl.zst"),
            Some("zst") => path.with_extension(""),
            _ => return Ok(CodexResumePath::Unknown),
        };
        return match stat(&sibling) {
            Ok(metadata) if metadata.is_file() => Ok(CodexResumePath::Found(sibling)),
            Ok(_) => Ok(CodexResumePath::Missing),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(CodexResumePath::Missing),
            Err(error) => Err(error),
        };
    }
    let id = id.to_string();
    for directory in directories(home, &id) {
        let entries = match list(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            if filename_uuid(&entry.file_name())
                .is_some_and(|value| value.eq_ignore_ascii_case(&id))
            {
                let path = entry.path();
                if !stat(&path)?.is_file() {
                    continue;
                }
                return Ok(CodexResumePath::Found(path));
            }
        }
    }
    Ok(CodexResumePath::Unknown)
}

/// Visit each rollout file in `~/.codex/sessions` until `visit` returns true.
/// `Some(stopped)` once the walk ended or was stopped; `None` when `deadline`
/// passed or part of the store could not be read, so a miss proves nothing.
/// Only a background worker may call this: it can read the whole store.
fn walk_store(
    home: &Path,
    deadline: Instant,
    visit: &mut dyn FnMut(&std::fs::DirEntry) -> bool,
) -> Option<bool> {
    let root = home.join(".codex/sessions");
    let mut pending = vec![root.clone()];
    // Not followed, so a link loop cannot hold the walk; its contents are
    // unread, though, so a miss is no longer conclusive.
    let mut skipped_link = false;
    while let Some(directory) = pending.pop() {
        let entries = match list(&directory) {
            Ok(entries) => entries,
            // A store that is not there may simply live elsewhere (CODEX_HOME).
            Err(_) if directory == root => return None,
            // A day removed mid-walk held nothing to find.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for entry in entries {
            if Instant::now() >= deadline {
                return None;
            }
            let entry = entry.ok()?;
            let file_type = entry.file_type().ok()?;
            if file_type.is_dir() {
                pending.push(entry.path());
            } else if file_type.is_symlink() && stat(&entry.path()).is_ok_and(|m| m.is_dir()) {
                skipped_link = true;
            } else if filename_uuid(&entry.file_name()).is_some() && visit(&entry) {
                return Some(true);
            }
        }
    }
    (!skipped_link).then_some(false)
}

/// One bounded walk for a saved id that has no saved path and was not in its
/// dated directories: an id older than UUIDv7, or a day the clock or timezone
/// moved. `Missing` only when the whole store was read without finding it;
/// a walk cut short by `deadline` or an unreadable directory is `Unknown`.
pub fn codex_rollout_by_walk(home: &Path, id: &str, deadline: Instant) -> CodexResumePath {
    let Ok(id) = Uuid::parse_str(id) else {
        return CodexResumePath::Unknown;
    };
    let mut found = None;
    let mut uncertain = false;
    let walked = walk_store(home, deadline, &mut |entry| {
        let path = entry.path();
        if filename_id(&path) != Some(id) {
            return false;
        }
        match stat(&path) {
            Ok(metadata) if metadata.is_file() => {
                found = Some(path);
                true
            }
            Ok(_) => false,
            Err(error) => {
                uncertain |= error.kind() != io::ErrorKind::NotFound;
                false
            }
        }
    });
    match (walked, found) {
        (Some(true), Some(path)) => CodexResumePath::Found(path),
        (Some(false), _) if !uncertain => CodexResumePath::Missing,
        _ => CodexResumePath::Unknown,
    }
}

/// The newest top-level rollouts recorded in `cwd`, newest first, skipping
/// `owned` ids, at most `limit`. Identities are ordered by their newest file's
/// modification time; all identities tied at the cutoff are checked. A readable
/// sibling can verify an identity whose newer compressed copy cannot be read.
/// `None` when the store could not be walked completely, since a partial
/// walk could pass over a newer conversation. A deadline reached while
/// opening keeps only matches strictly newer than any unresolved candidate.
pub fn codex_latest_sessions(
    home: &Path,
    cwd: &Path,
    owned: &HashSet<String>,
    limit: usize,
    deadline: Instant,
) -> Option<Vec<CodexSession>> {
    if limit == 0 {
        return Some(Vec::new());
    }
    let owned: HashSet<Uuid> = owned
        .iter()
        .filter_map(|id| Uuid::parse_str(id).ok())
        .collect();
    let mut rollouts = Vec::new();
    let mut unknown_time = false;
    walk_store(home, deadline, &mut |entry| {
        let path = entry.path();
        if let Some(id) = filename_id(&path)
            && !owned.contains(&id)
        {
            match entry.metadata().and_then(|metadata| metadata.modified()) {
                Ok(modified) => rollouts.push((modified, id, path)),
                Err(_) => {
                    unknown_time = true;
                    return true;
                }
            }
        }
        false
    })?;
    if unknown_time {
        return None;
    }
    newest_matches(
        rollouts
            .into_iter()
            .map(|(modified, id, path)| (modified, Some(id), path)),
        cwd,
        limit,
        &mut || Instant::now() >= deadline,
    )
}

struct RolloutGroup {
    id: Option<Uuid>,
    newest: (SystemTime, PathBuf),
    // Most identities have one file; allocate only when a sibling exists.
    siblings: Vec<(SystemTime, PathBuf)>,
}

impl RolloutGroup {
    fn push(&mut self, modified: SystemTime, path: PathBuf) {
        let file = (modified, path);
        if modified > self.newest.0 {
            self.siblings
                .push(std::mem::replace(&mut self.newest, file));
        } else {
            self.siblings.push(file);
        }
    }

    /// A verified sibling resolves this identity, including a confirmed subagent
    /// exclusion, even if its compressed copy cannot be read. Otherwise errors
    /// or expiry leave the group unresolved.
    fn read(
        mut self,
        cwd: &Path,
        expired: &mut dyn FnMut() -> bool,
    ) -> Result<Option<CodexSession>, ()> {
        self.siblings.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        let mut unresolved = false;
        for (_, path) in std::iter::once(self.newest).chain(self.siblings) {
            if expired() {
                return Err(());
            }
            match codex_session_meta(&path) {
                Ok(Some((id, recorded_cwd))) => {
                    if self
                        .id
                        .is_some_and(|expected| Uuid::parse_str(&id).ok() != Some(expected))
                    {
                        unresolved = true;
                        continue;
                    }
                    return Ok(paths_loosely_equal(Path::new(&recorded_cwd), cwd).then(|| {
                        CodexSession {
                            id: self.id.map_or(id, |id| id.to_string()),
                            path,
                        }
                    }));
                }
                Ok(None) => return Ok(None),
                Err(_) => unresolved = true,
            }
        }
        if unresolved { Err(()) } else { Ok(None) }
    }
}

/// Resolve identities newest first, including every identity tied at the cutoff.
/// An unresolved group can only retain a verified prefix strictly newer than it.
/// `None` ids preserve legacy Import filenames without grouping unrelated files.
pub(super) fn newest_matches(
    rollouts: impl Iterator<Item = (SystemTime, Option<Uuid>, PathBuf)>,
    cwd: &Path,
    limit: usize,
    expired: &mut dyn FnMut() -> bool,
) -> Option<Vec<CodexSession>> {
    if limit == 0 {
        return Some(Vec::new());
    }
    let mut groups: Vec<RolloutGroup> = Vec::new();
    let mut positions: HashMap<Uuid, usize> = HashMap::new();
    for (modified, id, path) in rollouts {
        if let Some(index) = id.and_then(|id| positions.get(&id).copied()) {
            groups[index].push(modified, path);
        } else {
            if let Some(id) = id {
                positions.insert(id, groups.len());
            }
            groups.push(RolloutGroup {
                id,
                newest: (modified, path),
                siblings: Vec::new(),
            });
        }
    }
    groups.sort_by_key(|group| std::cmp::Reverse(group.newest.0));
    let mut sessions: Vec<(SystemTime, CodexSession)> = Vec::new();
    let mut accepted = HashSet::new();
    let mut unresolved = false;
    for group in groups {
        let modified = group.newest.0;
        if sessions.len() >= limit && sessions.last().is_some_and(|(at, _)| modified < *at) {
            break;
        }
        match group.read(cwd, expired) {
            Ok(Some(session)) => {
                if accepted.insert(session.id.clone()) {
                    sessions.push((modified, session));
                }
            }
            Ok(None) => {}
            Err(()) => {
                sessions.retain(|(at, _)| *at > modified);
                unresolved = true;
                break;
            }
        }
    }
    if unresolved && sessions.is_empty() {
        return None;
    }
    Some(
        sessions
            .into_iter()
            .take(limit)
            .map(|(_, session)| session)
            .collect(),
    )
}

#[derive(Default)]
pub struct CodexSessionNames {
    path: Option<PathBuf>,
    stamp: Option<(u64, Option<SystemTime>)>,
    names: HashMap<String, String>,
}

impl CodexSessionNames {
    pub(super) fn into_names(self) -> HashMap<String, String> {
        self.names
    }

    pub fn names(&self) -> &HashMap<String, String> {
        &self.names
    }

    /// Unchanged indexes take one stat. Reread a changed file in full on the
    /// worker, including earlier rows that may have been rewritten in place.
    /// Ignore an incomplete final row until its newline arrives.
    pub fn refresh(&mut self, home: &Path) -> io::Result<bool> {
        let path = home.join(".codex/session_index.jsonl");
        let metadata = match stat(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                *self = Self::default();
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        let stamp = (metadata.len(), metadata.modified().ok());
        if self.path.as_ref() == Some(&path) && self.stamp == Some(stamp) {
            return Ok(false);
        }
        #[cfg(test)]
        super::codex_lookup_tests::record_open(&path);
        let file = std::fs::File::open(&path)?;
        let metadata = file.metadata()?;
        let stamp = (metadata.len(), metadata.modified().ok());
        let mut bytes = Vec::new();
        file.take(metadata.len()).read_to_end(&mut bytes)?;
        #[cfg(test)]
        super::codex_lookup_tests::record_read(0, bytes.len());
        let mut names = HashMap::new();
        for row in bytes.split_inclusive(|byte| *byte == b'\n') {
            if row.last() != Some(&b'\n') {
                continue;
            }
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(row)
                && let Some(id) = value.get("id").and_then(serde_json::Value::as_str)
                && let Some(name) = value
                    .get("thread_name")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
            {
                names.insert(id.to_string(), name.to_string());
            }
        }
        // Retain the last good map if opening or reading the changed file fails.
        let changed = self.names != names;
        self.names = names;
        self.path = Some(path);
        self.stamp = Some(stamp);
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::dates;
    use chrono::DateTime;

    #[test]
    fn day_lookup_has_one_day_normally_and_one_neighbor_at_boundaries() {
        let cases = [
            (
                "2026-10-20T01:56:59+13:00",
                vec!["2026-10-20", "2026-10-19"],
            ),
            ("2026-10-19T05:56:59-07:00", vec!["2026-10-19"]),
            (
                "2026-10-19T00:02:00-07:00",
                vec!["2026-10-19", "2026-10-18"],
            ),
            (
                "2026-10-19T23:58:00-07:00",
                vec!["2026-10-19", "2026-10-20"],
            ),
            (
                "2026-10-19T18:00:00-07:00",
                vec!["2026-10-19", "2026-10-20"],
            ),
            (
                "2026-10-19T06:00:00+09:00",
                vec!["2026-10-19", "2026-10-18"],
            ),
        ];
        for (timestamp, expected) in cases {
            let days: Vec<_> = dates(DateTime::parse_from_rfc3339(timestamp).unwrap())
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(days, expected);
        }
    }
}
