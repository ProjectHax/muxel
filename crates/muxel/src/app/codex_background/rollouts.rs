//! Local Codex child turns that run beside a pane's root conversation.

use chrono::{DateTime, Local, NaiveDate, Utc};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const READ_BYTES: u64 = 256 * 1024;
const RECORD_BYTES: usize = 1024 * 1024;
type Launches<'a> = HashMap<&'a str, Vec<SystemTime>>;

/// Shared by all stores in one app refresh, including repeated catch-up reads.
pub struct CodexReadBudget {
    remaining: u64,
    entries: usize,
    deadline: Instant,
}

impl Default for CodexReadBudget {
    fn default() -> Self {
        Self {
            remaining: 2 * 1024 * 1024,
            entries: 512,
            deadline: Instant::now() + Duration::from_millis(50),
        }
    }
}

impl CodexReadBudget {
    fn exhausted(&self) -> bool {
        self.remaining == 0 || Instant::now() >= self.deadline
    }
}

#[derive(Default, Debug)]
pub struct CodexSubagentSnapshot {
    pub running: HashSet<(String, SystemTime)>,
    pub observed: HashSet<(String, SystemTime)>,
}

#[derive(Default)]
pub struct CodexSubagents {
    oldest_launch: Option<SystemTime>,
    next_day: Option<NaiveDate>,
    directories: HashMap<NaiveDate, SystemTime>,
    scan: Option<(Option<SystemTime>, std::fs::ReadDir)>,
    children: HashMap<PathBuf, Child>,
    next_child: usize,
}

impl CodexSubagents {
    /// Incomplete reads never change the pane's last confirmed observation.
    pub fn refresh(
        &mut self,
        store: &Path,
        parents: &[(String, SystemTime)],
        now: SystemTime,
        budget: &mut CodexReadBudget,
    ) -> CodexSubagentSnapshot {
        let Some(oldest) = parents.iter().map(|(_, launched)| *launched).min() else {
            return CodexSubagentSnapshot::default();
        };
        let today = DateTime::<Utc>::from(now);
        let utc = today.date_naive();
        let local = today.with_timezone(&Local).date_naive();
        let first = DateTime::<Utc>::from(oldest);
        let first = first
            .date_naive()
            .min(first.with_timezone(&Local).date_naive());
        // An older pane may resolve late. Revisit skipped files once, then
        // check only recent directories for changes across local and UTC midnight.
        if self.oldest_launch.is_none_or(|seen| oldest < seen) {
            self.oldest_launch = Some(oldest);
            self.directories.clear();
            self.scan = None;
            self.next_day = None;
        }
        let mut day = self.next_day.unwrap_or(first);
        for _ in 0..32 {
            if day > utc.max(local) || !self.discover(store, day, oldest, budget) {
                break;
            }
            day = day.succ_opt().unwrap_or(day);
        }
        self.next_day = Some(if day <= utc.max(local) {
            day
        } else {
            first.max(local.pred_opt().unwrap_or(local).min(utc))
        });

        let mut requested = Launches::new();
        for (id, launched) in parents {
            requested.entry(id).or_default().push(*launched);
        }
        let mut result = CodexSubagentSnapshot::default();
        let mut children: Vec<_> = self.children.iter_mut().collect();
        let count = children.len();
        let start = self.next_child.checked_rem(count).unwrap_or(0);
        children.rotate_left(start);
        for (position, (path, child)) in children.into_iter().enumerate() {
            if !child.needed(&requested) {
                continue;
            }
            let current = !budget.exhausted() && {
                // Count skipped paths too. A large file cannot starve its siblings.
                self.next_child = start + position + 1;
                child.refresh(path, budget, &requested).unwrap_or(false)
            };
            // A partial file can already contain a start or end. Publish neither
            // until caught up. A sibling may still have a complete observation.
            if current && let Some(parent) = &child.parent {
                child.confirmed = child.active.as_ref().map(|(_, at)| (parent.clone(), *at));
                for launched in requested.get(parent.as_str()).into_iter().flatten() {
                    result.observed.insert((parent.clone(), *launched));
                }
            }
            if let Some((parent, started)) = &child.confirmed {
                for launched in requested.get(parent.as_str()).into_iter().flatten() {
                    if started >= launched {
                        result.running.insert((parent.clone(), *launched));
                    }
                }
            }
        }
        result
    }

    fn discover(
        &mut self,
        store: &Path,
        day: NaiveDate,
        oldest: SystemTime,
        budget: &mut CodexReadBudget,
    ) -> bool {
        // A busy day may span several polls. Stamp it only after consuming the
        // last entry, using the stamp from before the scan so additions are seen.
        let (stamp, mut entries) = if let Some(scan) = self.scan.take() {
            scan
        } else {
            let path = store.join(day.format("%Y/%m/%d").to_string());
            let stamp = match std::fs::metadata(&path) {
                Ok(meta) => meta.modified().ok(),
                Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
            };
            if stamp.is_some() && self.directories.get(&day).copied() == stamp {
                return true;
            }
            let Ok(entries) = std::fs::read_dir(&path) else {
                return false;
            };
            (stamp, entries)
        };
        while budget.entries > 0 && !budget.exhausted() {
            match entries.next() {
                Some(Ok(entry)) => {
                    let path = entry.path();
                    if let Some((id, created)) = muxel_core::codex_rollout_identity(&path)
                        && created >= oldest
                    {
                        let id = id.to_owned();
                        self.children.entry(path).or_insert_with(|| Child {
                            id,
                            ..Default::default()
                        });
                    }
                }
                Some(Err(_)) => return false,
                None => {
                    // Leave freshly-modified directories uncached until their
                    // mtime ages past coarse filesystem timer granularity so a
                    // child created in the same tick isn't skipped.
                    if let Some(stamp) = stamp
                        && SystemTime::now()
                            .duration_since(stamp)
                            .is_ok_and(|age| age >= Duration::from_secs(2))
                    {
                        self.directories.insert(day, stamp);
                    }
                    return true;
                }
            }
            budget.entries -= 1;
        }
        self.scan = Some((stamp, entries));
        false
    }
}

#[derive(Default)]
struct Child {
    id: String,
    offset: u64,
    pending: Vec<u8>,
    skipping: bool,
    ordinal: u64,
    history_start: Option<u64>,
    parent: Option<String>,
    active: Option<(String, SystemTime)>,
    confirmed: Option<(String, SystemTime)>,
}

impl Child {
    fn needed(&self, parents: &Launches<'_>) -> bool {
        self.ordinal == 0
            || self
                .parent
                .as_deref()
                .is_some_and(|p| parents.contains_key(p))
    }

    fn refresh(
        &mut self,
        path: &Path,
        budget: &mut CodexReadBudget,
        requested: &Launches<'_>,
    ) -> std::io::Result<bool> {
        let len = std::fs::metadata(path)?.len();
        if len == 0 {
            return Ok(false);
        }
        if len < self.offset {
            *self = Self {
                id: self.id.clone(),
                confirmed: self.confirmed.take(),
                ..Default::default()
            };
        }
        if len > self.offset {
            let mut file = std::fs::File::open(path)?;
            file.seek(SeekFrom::Start(self.offset))?;
            let mut bytes = Vec::new();
            while self.offset < len && !budget.exhausted() {
                bytes.clear();
                let chunk = if self.ordinal == 0 { 8192 } else { READ_BYTES };
                (&mut file)
                    .take(chunk.min(budget.remaining))
                    .read_to_end(&mut bytes)?;
                if bytes.is_empty() {
                    break;
                }
                budget.remaining -= bytes.len() as u64;
                self.offset += bytes.len() as u64;
                for part in bytes.split_inclusive(|byte| *byte == b'\n') {
                    self.skipping |= self.pending.len() + part.len() > RECORD_BYTES;
                    if !self.skipping {
                        self.pending.extend_from_slice(part);
                    }
                    if part.last() == Some(&b'\n') {
                        let row = std::mem::take(&mut self.pending);
                        if !self.skipping {
                            self.record(&row);
                        }
                        self.skipping = false;
                        self.ordinal += 1;
                    }
                }
                if !self.needed(requested) {
                    return Ok(true);
                }
            }
        }
        Ok(self.offset >= len && self.pending.is_empty() && !self.skipping)
    }

    fn record(&mut self, bytes: &[u8]) {
        let Ok(record) = serde_json::from_slice::<Record>(bytes) else {
            return;
        };
        let payload = record.payload;
        if self.ordinal == 0 {
            if record.kind == "session_meta"
                && payload
                    .id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&self.id))
            {
                let history_start = payload.subagent_history_start_ordinal;
                self.parent = payload
                    .parent_thread_id()
                    .filter(|parent| !parent.is_empty() && !parent.eq_ignore_ascii_case(&self.id));
                self.history_start = history_start;
            }
            return;
        }
        if record.kind == "session_meta" && self.history_start.is_none() {
            // Copied history without an explicit boundary cannot establish a
            // child's own lifecycle. Older, non-forked child files have no copy.
            self.parent = None;
            self.active = None;
            return;
        }
        if self.parent.is_none()
            || self.history_start.is_some_and(|start| self.ordinal < start)
            || record.kind != "event_msg"
        {
            return;
        }
        let Some(turn) = payload.turn_id else {
            return;
        };
        match payload.kind.as_deref() {
            Some("task_started") => {
                // Windows SystemTime cannot represent every RFC 3339 date.
                if let Some(stamp) = record
                    .timestamp
                    .as_deref()
                    .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
                    .filter(|stamp| stamp.timestamp() >= 0)
                {
                    self.active = Some((turn, SystemTime::from(stamp)));
                }
            }
            Some("task_complete" | "turn_aborted")
                if self.active.as_ref().is_some_and(|(id, _)| *id == turn) =>
            {
                self.active = None;
            }
            _ => {}
        }
    }
}

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    payload: Payload,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    parent_thread_id: Option<String>,
    source: Option<serde_json::Value>,
    subagent_history_start_ordinal: Option<u64>,
    turn_id: Option<String>,
}

impl Payload {
    fn parent_thread_id(self) -> Option<String> {
        self.parent_thread_id.or_else(|| {
            self.source?
                .get("subagent")?
                .get("thread_spawn")?
                .get("parent_thread_id")?
                .as_str()
                .map(str::to_owned)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Child, CodexReadBudget, CodexSubagentSnapshot, CodexSubagents};
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};
    use uuid::Uuid;

    const PARENT: &str = "01a1bba7-6f16-7000-8000-000000000001";
    const CHILD: &str = "01a1bbaa-121c-7000-8000-000000000002";
    const ROWS: &str = r#"{"timestamp":"2026-11-08T14:57:27.591Z","type":"session_meta","payload":{"id":"01a1bbaa-121c-7000-8000-000000000002","parent_thread_id":"01a1bba7-6f16-7000-8000-000000000001","timestamp":"2026-11-08T14:57:27.589Z","subagent_history_start_ordinal":4}}
{"timestamp":"2026-11-08T14:57:27.591Z","type":"session_meta","payload":{"id":"01a1bba7-6f16-7000-8000-000000000001"}}
{"timestamp":"2026-11-08T14:57:27.593Z","type":"event_msg","payload":{"type":"task_started","turn_id":"parent-turn"}}
{"timestamp":"2026-11-08T14:57:27.593Z","type":"response_item","payload":{"type":"message","role":"developer","content":[]}}
{"timestamp":"2026-11-08T14:57:27.595Z","type":"event_msg","payload":{"type":"thread_settings_applied"}}
{"timestamp":"2026-11-08T14:57:27.700Z","type":"event_msg","payload":{"type":"task_started","turn_id":"child-turn"}}
{"timestamp":"2026-11-08T14:59:08.080Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"OK"}]}}
{"timestamp":"2026-11-08T14:59:08.094Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"child-turn"}}
"#;

    struct Fixture {
        home: PathBuf,
        child: PathBuf,
        now: SystemTime,
    }

    impl Fixture {
        fn new() -> Self {
            let home =
                std::env::temp_dir().join(format!("muxel-codex-background-{}", Uuid::new_v4()));
            let day = home.join("2026/11/08");
            fs::create_dir_all(&day).unwrap();
            let child = day.join(format!("rollout-2026-11-08T07-57-27-{CHILD}.jsonl"));
            let now = chrono::DateTime::parse_from_rfc3339("2026-11-08T14:58:00Z")
                .unwrap()
                .into();
            Self { home, child, now }
        }

        fn parents(&self) -> Vec<(String, SystemTime)> {
            vec![(PARENT.into(), self.now - Duration::from_secs(240))]
        }

        fn read(
            &self,
            index: &mut CodexSubagents,
            parents: &[(String, SystemTime)],
        ) -> CodexSubagentSnapshot {
            // Lifecycle assertions do not impose the production clock slice.
            // Exhausted byte/time budgets are exercised separately below.
            let mut budget = CodexReadBudget {
                deadline: std::time::Instant::now() + Duration::from_secs(5),
                ..CodexReadBudget::default()
            };
            index.refresh(&self.home, parents, self.now, &mut budget)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.home).unwrap();
        }
    }

    #[test]
    fn codex_background_failed_directory_scan_leaves_status_alone_and_can_recover() {
        let fixture = Fixture::new();
        let day = fixture.child.parent().unwrap();
        fs::remove_dir(day).unwrap();
        fs::write(day, "not a directory").unwrap();
        let mut index = CodexSubagents::default();
        let parent = fixture.parents()[0].clone();
        let pending = fixture.read(&mut index, &fixture.parents());
        assert!(pending.running.is_empty());
        assert!(pending.observed.is_empty());
        fs::remove_file(day).unwrap();
        fs::create_dir(day).unwrap();
        let rows: Vec<_> = ROWS.split_inclusive('\n').collect();
        fs::write(&fixture.child, rows[..6].concat()).unwrap();
        let current = fixture.read(&mut index, &fixture.parents());
        assert!(current.running.contains(&parent));
        assert!(current.observed.contains(&parent));
    }

    #[test]
    fn codex_background_resumes_a_partial_directory_and_finds_the_child() {
        let fixture = Fixture::new();
        let rows: Vec<_> = ROWS.split_inclusive('\n').collect();
        fs::write(&fixture.child, rows[..6].concat()).unwrap();
        fs::write(fixture.child.with_extension("txt"), "").unwrap();
        let mut index = CodexSubagents::default();
        let parents = fixture.parents();
        let mut read = || {
            let mut budget = CodexReadBudget {
                entries: 1,
                deadline: std::time::Instant::now() + Duration::from_secs(5),
                ..Default::default()
            };
            index.refresh(&fixture.home, &parents, fixture.now, &mut budget)
        };
        read();
        read();
        let current = read();
        assert!(current.observed.contains(&parents[0]));
        assert!(current.running.contains(&parents[0]));
    }

    #[test]
    fn codex_background_shared_budget_withholds_a_partial_completion() {
        let fixture = Fixture::new();
        let rows: Vec<_> = ROWS.split_inclusive('\n').collect();
        let mut history = rows[..6].concat();
        for _ in 0..3 {
            history.push_str(&format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"text\":\"{}\"}}}}\n",
                "x".repeat(200_000)
            ));
        }
        history.push_str(rows[7]);
        fs::write(&fixture.child, history).unwrap();
        let parent = fixture.parents()[0].clone();
        let mut index = CodexSubagents::default();
        let mut budget = CodexReadBudget {
            remaining: 256 * 1024,
            deadline: std::time::Instant::now() + Duration::from_secs(5),
            ..CodexReadBudget::default()
        };
        let partial = index.refresh(&fixture.home, &fixture.parents(), fixture.now, &mut budget);
        assert!(partial.running.is_empty());
        assert!(partial.observed.is_empty());
        assert_eq!(budget.remaining, 0);
        // A second store in the same worker receives no additional read allowance.
        let mut other = CodexSubagents::default();
        let pending = other.refresh(&fixture.home, &fixture.parents(), fixture.now, &mut budget);
        assert!(pending.running.is_empty());
        assert!(pending.observed.is_empty());
        let mut expired = CodexReadBudget {
            deadline: std::time::Instant::now() - Duration::from_secs(1),
            ..CodexReadBudget::default()
        };
        let pending = other.refresh(&fixture.home, &fixture.parents(), fixture.now, &mut expired);
        assert!(pending.running.is_empty());
        assert!(pending.observed.is_empty());
        assert_eq!(expired.remaining, 2 * 1024 * 1024);
        let current = fixture.read(&mut index, &fixture.parents());
        assert!(current.observed.contains(&parent));
        assert!(current.running.is_empty());
    }

    #[test]
    fn codex_background_excluded_files_do_not_starve_another_parents_completion() {
        for excluded in [1, 8, 64] {
            let fixture = Fixture::new();
            let launched = fixture.parents()[0].1;
            let parents = vec![(PARENT.into(), launched), ("other-parent".into(), launched)];
            let mut index = CodexSubagents::default();
            for slot in 0..excluded + 2 {
                let id = format!("01a1bbaa-121c-7000-8000-{slot:012x}");
                let path = fixture
                    .child
                    .parent()
                    .unwrap()
                    .join(format!("rollout-2026-11-08T07-57-27-{id}.jsonl"));
                index.children.insert(
                    path,
                    Child {
                        id,
                        ..Default::default()
                    },
                );
            }
            // Assign roles after insertion to fix the adverse order without
            // assuming a HashMap seed. Existing-path discovery cannot grow it.
            index.children.reserve(1);
            let order: Vec<_> = index.children.keys().cloned().collect();
            let rows: Vec<_> = ROWS.lines().collect();
            for (position, path) in order.iter().enumerate() {
                let parent = if position == excluded {
                    Some(PARENT)
                } else if position == excluded + 1 {
                    Some("other-parent")
                } else if position % 2 == 0 {
                    None // Already-parsed roots are excluded.
                } else {
                    Some("unrequested-parent") // So are other parents' children.
                };
                let child = index.children.get_mut(path).unwrap();
                let metadata = serde_json::json!({
                    "type": "session_meta",
                    "payload": {"id": child.id, "parent_thread_id": parent},
                });
                let mut prefix = format!("{metadata}\n");
                if position >= excluded {
                    prefix.push_str(rows[5]); // A previously observed own turn.
                    prefix.push('\n');
                }
                for record in prefix.as_bytes().split_inclusive(|byte| *byte == b'\n') {
                    child.record(record);
                    child.ordinal += 1;
                }
                if let (Some(parent), Some((_, at))) = (&child.parent, &child.active) {
                    child.confirmed = Some((parent.clone(), *at));
                }
                child.offset = prefix.len() as u64;
                let tail = if position == excluded {
                    format!(
                        "{{\"type\":\"response_item\",\"payload\":{{\"text\":\"{}\"}}}}\n",
                        "x".repeat(200_000)
                    )
                } else if position == excluded + 1 {
                    format!("{}\n", rows[7]) // This child has already completed.
                } else {
                    String::new()
                };
                fs::write(path, prefix + &tail).unwrap();
            }
            let mut refresh = || {
                let mut budget = CodexReadBudget {
                    remaining: 64 * 1024,
                    deadline: std::time::Instant::now() + Duration::from_secs(5),
                    ..CodexReadBudget::default()
                };
                index.refresh(&fixture.home, &parents, fixture.now, &mut budget)
            };
            let first = refresh();
            assert!(first.running.contains(&parents[1]));
            assert!(!first.observed.contains(&parents[1]));
            let second = refresh();
            assert!(!second.observed.contains(&parents[0]));
            assert!(
                second.observed.contains(&parents[1]),
                "{excluded} excluded files must not put the large child first again"
            );
            assert!(!second.running.contains(&parents[1]));
        }
    }

    #[test]
    fn codex_background_large_history_publishes_only_a_complete_observation() {
        let fixture = Fixture::new();
        let rows: Vec<_> = ROWS.split_inclusive('\n').collect();
        let mut history = rows[0].to_string();
        for _ in 0..3 {
            history.push_str(&format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"text\":\"{}\"}}}}\n",
                "x".repeat(200_000)
            ));
        }
        history.push_str(rows[5]);
        fs::write(&fixture.child, history).unwrap();
        let mut index = CodexSubagents::default();
        let observed = index.refresh(
            &fixture.home,
            &fixture.parents(),
            fixture.now,
            &mut CodexReadBudget::default(),
        );
        let parent = fixture.parents()[0].clone();
        assert_eq!(
            observed.running.contains(&parent),
            observed.observed.contains(&parent)
        );
        let current = fixture.read(&mut index, &fixture.parents());
        assert!(current.observed.contains(&parent));
        assert!(current.running.contains(&parent));
    }

    #[test]
    fn codex_background_child_fixture_tracks_its_own_turn_and_complete_rows() {
        let fixture = Fixture::new();
        let rows: Vec<_> = ROWS.split_inclusive('\n').collect();
        let mut index = CodexSubagents::default();
        // The copied parent's last turn is running. It belongs to the parent.
        fs::write(&fixture.child, rows[..4].concat()).unwrap();
        assert!(
            fixture
                .read(&mut index, &fixture.parents())
                .running
                .is_empty()
        );
        let mut file = OpenOptions::new()
            .append(true)
            .open(&fixture.child)
            .unwrap();
        file.write_all(rows[4..6].concat().as_bytes()).unwrap();
        assert_eq!(
            fixture.read(&mut index, &fixture.parents()).running,
            [fixture.parents()[0].clone()].into()
        );
        // An assistant's final text is not a completed turn.
        file.write_all(rows[6].as_bytes()).unwrap();
        assert!(
            fixture
                .read(&mut index, &fixture.parents())
                .running
                .contains(&fixture.parents()[0])
        );
        let complete = rows[7];
        let split = complete.len() / 2;
        file.write_all(&complete.as_bytes()[..split]).unwrap();
        assert!(
            fixture
                .read(&mut index, &fixture.parents())
                .running
                .contains(&fixture.parents()[0])
        );
        file.write_all(&complete.as_bytes()[split..]).unwrap();
        assert!(
            fixture
                .read(&mut index, &fixture.parents())
                .running
                .is_empty()
        );
    }

    #[test]
    fn codex_background_discovery_catches_up_when_an_older_pane_resolves_later() {
        let fixture = Fixture::new();
        let rows: Vec<_> = ROWS.split_inclusive('\n').collect();
        fs::write(&fixture.child, rows[..6].concat()).unwrap();
        let mut index = CodexSubagents::default();
        let mut parents = vec![(Uuid::new_v4().to_string(), fixture.now)];
        assert!(fixture.read(&mut index, &parents).running.is_empty());

        // Without any file changes, the older pane still owns live work.
        parents.extend(fixture.parents());
        assert!(
            fixture
                .read(&mut index, &parents)
                .running
                .contains(&fixture.parents()[0])
        );
    }

    #[test]
    fn codex_background_children_belong_to_one_launch_and_clear_only_on_confirmed_end() {
        let fixture = Fixture::new();
        let rows: Vec<_> = ROWS.split_inclusive('\n').collect();
        fs::write(&fixture.child, rows[..6].concat()).unwrap();
        let mut index = CodexSubagents::default();
        assert!(
            fixture
                .read(&mut index, &[(CHILD.into(), fixture.parents()[0].1)])
                .running
                .is_empty()
        );
        assert!(
            fixture
                .read(&mut index, &fixture.parents())
                .running
                .contains(&fixture.parents()[0])
        );
        assert!(
            fixture
                .read(&mut index, &[(PARENT.into(), fixture.now)])
                .running
                .is_empty()
        );
        assert!(
            fixture
                .read(&mut index, &fixture.parents())
                .running
                .contains(&fixture.parents()[0])
        );
        let mut file = OpenOptions::new()
            .append(true)
            .open(&fixture.child)
            .unwrap();
        file.write_all(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"turn_aborted\",\"turn_id\":\"child-turn\"}}\n").unwrap();
        assert!(
            fixture
                .read(&mut index, &fixture.parents())
                .running
                .is_empty()
        );
        file.write_all(rows[5].as_bytes()).unwrap();
        assert!(
            fixture
                .read(&mut index, &fixture.parents())
                .running
                .contains(&fixture.parents()[0])
        );
        drop(file);
        fs::write(&fixture.child, "").unwrap();
        let empty = fixture.read(&mut index, &fixture.parents());
        assert!(empty.observed.is_empty());
        assert!(empty.running.contains(&fixture.parents()[0]));
        fs::remove_file(&fixture.child).unwrap();
        let missing = fixture.read(&mut index, &fixture.parents());
        assert!(missing.observed.is_empty());
        assert!(missing.running.contains(&fixture.parents()[0]));
    }

    #[test]
    fn codex_background_unreadable_sibling_cannot_hide_a_confirmed_start_or_end() {
        let fixture = Fixture::new();
        let rows: Vec<_> = ROWS.split_inclusive('\n').collect();
        let other = fixture
            .child
            .with_file_name("rollout-01a1bbaa-121c-7000-8000-000000000003.jsonl");
        fs::write(other, "{").unwrap();
        fs::write(&fixture.child, rows[..6].concat()).unwrap();
        let parents = fixture.parents();
        let mut index = CodexSubagents::default();
        let started = fixture.read(&mut index, &parents);
        assert!(started.observed.contains(&parents[0]));
        assert!(started.running.contains(&parents[0]));
        fs::write(&fixture.child, ROWS).unwrap();
        let done = fixture.read(&mut index, &parents);
        assert!(done.observed.contains(&parents[0]));
        assert!(done.running.is_empty());
    }

    #[test]
    fn codex_background_pre_epoch_dates_cannot_start_or_replace_a_child_turn() {
        let mut child = Child {
            id: CHILD.into(),
            ..Default::default()
        };
        let rows: Vec<_> = ROWS.lines().collect();
        child.record(rows[0].as_bytes());
        child.ordinal = 5;
        let invalid = br#"{"timestamp":"0001-01-01T00:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"invalid"}}"#;
        child.record(invalid);
        assert!(child.active.is_none());
        child.record(rows[5].as_bytes());
        child.record(invalid);
        assert_eq!(
            child.active.as_ref().map(|(turn, _)| turn.as_str()),
            Some("child-turn")
        );
    }

    #[test]
    fn codex_background_nested_thread_spawn_source_links_child_to_parent() {
        let fixture = Fixture::new();
        let header = serde_json::json!({
            "timestamp": "2026-11-08T14:57:27.591Z",
            "type": "session_meta",
            "payload": {
                "id": CHILD,
                "session_id": PARENT,
                "source": {"subagent": {"thread_spawn": {"parent_thread_id": PARENT}}}
            }
        });
        let start = serde_json::json!({
            "timestamp": "2026-11-08T14:57:27.700Z",
            "type": "event_msg",
            "payload": {"type": "task_started", "turn_id": "nested-turn"}
        });
        let end = serde_json::json!({
            "timestamp": "2026-11-08T14:59:08.094Z",
            "type": "event_msg",
            "payload": {"type": "task_complete", "turn_id": "nested-turn"}
        });
        fs::write(&fixture.child, format!("{header}\n{start}\n")).unwrap();
        let mut index = CodexSubagents::default();
        let parents = fixture.parents();
        let started = fixture.read(&mut index, &parents);
        assert!(started.observed.contains(&parents[0]));
        assert!(started.running.contains(&parents[0]));
        fs::write(&fixture.child, format!("{header}\n{start}\n{end}\n")).unwrap();
        let done = fixture.read(&mut index, &parents);
        assert!(done.observed.contains(&parents[0]));
        assert!(done.running.is_empty());

        // A self-referential parent_thread_id cannot pin a rollout to itself.
        let mut self_child = Child {
            id: CHILD.into(),
            ..Default::default()
        };
        let bogus = serde_json::json!({
            "type": "session_meta",
            "payload": {
                "id": CHILD,
                "source": {"subagent": {"thread_spawn": {"parent_thread_id": CHILD}}}
            }
        });
        self_child.record(bogus.to_string().as_bytes());
        assert_eq!(self_child.parent, None);
    }

    #[test]
    fn codex_background_freshly_modified_day_directory_is_not_cached_prematurely() {
        let fixture = Fixture::new();
        let mut index = CodexSubagents::default();
        let parents = fixture.parents();
        // First poll sees an empty, just-created day directory and must not
        // cache its mtime while it is still within the racy-mtime window.
        assert!(fixture.read(&mut index, &parents).running.is_empty());
        assert!(index.directories.is_empty());
        let rows: Vec<_> = ROWS.split_inclusive('\n').collect();
        fs::write(&fixture.child, rows[..6].concat()).unwrap();
        let found = fixture.read(&mut index, &parents);
        assert!(found.running.contains(&parents[0]));
    }
}
