//! What each computer remembers about workflow runs, kept out of settings so it
//! never syncs. A workflow's definition lives in settings; its history, the run
//! in flight and when it last fired live here, under `<data dir>/workflows`:
//!
//! - `runs/<workflow-uuid>.json`: one workflow's [`WorkflowRunFile`]. Only the
//!   window that owns the workflow (the one whose workspace holds its project)
//!   writes it; every other window just reads it. A file that cannot be loaded
//!   is moved aside to `<workflow-uuid>.json.bad`.
//! - `paused`: a marker file. While it exists all workflows are paused. Any
//!   window may create or remove it, and a marker has no content for two windows
//!   to corrupt.
//! - `stamp`: changes whenever anything above (or a request) does. Every window
//!   polls it once a second and reloads what it shows when it moves.
//! - `requests/<nanos>-<uuid>.json`: a queue of [`RunRequest`]s. Any window, or
//!   `muxel ctl`, adds one; the window that owns the workflow handles it and
//!   removes it.
//! - `reports/<run-uuid>/review-<step+1>-<attempt>.md`: copies of review
//!   reports, kept so a run's history outlives its worktree. Written by the
//!   owning window.
//!
//! Every file is written atomically, and no method here fails because a
//! directory is missing: reads find nothing and writes create what they need.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use muxel_core::Uuid;
use muxel_core::workflow::run::{RUN_FILE_VERSION, RunRequest, WorkflowRunFile};

use crate::{data_dir, rename_with_retry, write_atomic};

/// The workflow files under one root directory.
#[derive(Clone, Debug)]
pub struct WorkflowStore {
    root: PathBuf,
}

/// Nanoseconds since the Unix epoch.
fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

/// The leading nanosecond timestamp in a request's file name.
fn request_nanos(path: &Path) -> Option<u128> {
    path.file_name()?
        .to_str()?
        .split('-')
        .next()?
        .parse::<u128>()
        .ok()
}

/// Log a failed delete, unless there was nothing to delete.
fn warn_unless_missing(path: &Path, result: std::io::Result<()>) {
    match result {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            log::warn!("could not remove {}: {e}", path.display());
        }
        _ => {}
    }
}

impl WorkflowStore {
    /// The store under the muxel data directory, when there is one.
    pub fn open() -> Option<Self> {
        data_dir().map(|dir| Self::at(dir.join("workflows")))
    }

    /// The store under `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The directory everything is kept under.
    pub fn root(&self) -> &Path {
        &self.root
    }

    // --- run files ---

    fn runs_dir(&self) -> PathBuf {
        self.root.join("runs")
    }

    /// Where a workflow's run file is.
    pub fn run_file_path(&self, id: Uuid) -> PathBuf {
        self.runs_dir().join(format!("{id}.json"))
    }

    /// Where a run file that could not be loaded is moved to.
    fn bad_file_path(&self, id: Uuid) -> PathBuf {
        self.runs_dir().join(format!("{id}.json.bad"))
    }

    /// A workflow's run file. A missing file gives a new one. A file that cannot
    /// be read or parsed, or that a newer build wrote in a later layout, is moved
    /// aside to `<workflow-uuid>.json.bad`, replacing an earlier one, and a new
    /// file is returned. The result is always about `id`, whatever the file said.
    pub fn load_runs(&self, id: Uuid) -> WorkflowRunFile {
        let path = self.run_file_path(id);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return WorkflowRunFile::new(id),
            Err(e) => return self.set_aside(id, &e),
        };
        match serde_json::from_str::<WorkflowRunFile>(&text) {
            // A newer build's layout: saving it from here would drop what this
            // build doesn't know about, so it is kept aside instead.
            Ok(file) if file.version > RUN_FILE_VERSION => self.set_aside(
                id,
                &format!("written by a newer muxel (layout {})", file.version),
            ),
            Ok(file) => WorkflowRunFile {
                workflow_id: id,
                ..file
            },
            Err(e) => self.set_aside(id, &e),
        }
    }

    /// Move an unusable run file out of the way and start a new one.
    fn set_aside(&self, id: Uuid, why: &dyn std::fmt::Display) -> WorkflowRunFile {
        let path = self.run_file_path(id);
        let bad = self.bad_file_path(id);
        match rename_with_retry(&path, &bad) {
            Ok(()) => log::warn!(
                "ignoring unusable workflow run file {} ({why}); moved it to {}",
                path.display(),
                bad.display()
            ),
            Err(e) => log::warn!(
                "ignoring unusable workflow run file {} ({why}); could not move it aside: {e}",
                path.display()
            ),
        }
        WorkflowRunFile::new(id)
    }

    /// Save a run file as pretty JSON, then tell every window.
    pub fn save_runs(&self, file: &WorkflowRunFile) -> Result<()> {
        let path = self.run_file_path(file.workflow_id);
        let bytes = serde_json::to_vec_pretty(file).context("serializing workflow run file")?;
        write_atomic(&path, &bytes).with_context(|| format!("writing {}", path.display()))?;
        self.bump_stamp();
        Ok(())
    }

    /// Delete a workflow's run file and the `.bad` one beside it, then tell every
    /// window. Files that are not there are fine.
    pub fn remove_runs(&self, id: Uuid) {
        for path in [self.run_file_path(id), self.bad_file_path(id)] {
            warn_unless_missing(&path, fs::remove_file(&path));
        }
        self.bump_stamp();
    }

    /// The workflows that have a run file, sorted.
    pub fn run_ids(&self) -> Vec<Uuid> {
        let Ok(entries) = fs::read_dir(self.runs_dir()) else {
            return Vec::new();
        };
        let mut ids: Vec<Uuid> = entries
            .filter_map(|entry| {
                let name = entry.ok()?.file_name();
                let stem = name.to_str()?.strip_suffix(".json")?;
                let id = Uuid::parse_str(stem).ok()?;
                // Only the spelling `run_file_path` gives, so every id found here
                // loads the file it was found in.
                (id.to_string() == stem).then_some(id)
            })
            .collect();
        ids.sort();
        ids
    }

    // --- pause ---

    fn paused_path(&self) -> PathBuf {
        self.root.join("paused")
    }

    /// Whether all workflows are paused.
    pub fn paused(&self) -> bool {
        self.paused_path().exists()
    }

    /// Pause or resume all workflows, then tell every window. Doing what is
    /// already done is fine.
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        let path = self.paused_path();
        if paused {
            fs::create_dir_all(&self.root)
                .and_then(|()| fs::File::create(&path))
                .with_context(|| format!("creating {}", path.display()))?;
        } else {
            match fs::remove_file(&path) {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("removing {}", path.display()));
                }
                _ => {}
            }
        }
        self.bump_stamp();
        Ok(())
    }

    // --- stamp ---

    fn stamp_path(&self) -> PathBuf {
        self.root.join("stamp")
    }

    /// Tell every window the shared files changed. Returns the new stamp, so the
    /// caller can tell its own bump from another window's.
    pub fn bump_stamp(&self) -> Option<String> {
        let value = format!("{}-{}", now_nanos(), Uuid::new_v4().simple());
        write_atomic(&self.stamp_path(), value.as_bytes()).ok()?;
        Some(value)
    }

    /// The stamp's content: it changes on every bump, so it is cheap to poll
    /// each second. `None` before the first bump.
    pub fn stamp(&self) -> Option<String> {
        fs::read_to_string(self.stamp_path()).ok()
    }

    // --- requests ---

    fn requests_dir(&self) -> PathBuf {
        self.root.join("requests")
    }

    /// Ask the window that owns a workflow to act on it (any window may, the
    /// owner included), then tell every window.
    pub fn enqueue_request(&self, request: &RunRequest) -> Result<()> {
        let name = format!("{:032}-{}.json", now_nanos(), Uuid::new_v4().simple());
        let path = self.requests_dir().join(name);
        let bytes = serde_json::to_vec(request).context("serializing workflow request")?;
        write_atomic(&path, &bytes).with_context(|| format!("writing {}", path.display()))?;
        self.bump_stamp();
        Ok(())
    }

    /// The queued requests' files, oldest first. Only `.json` files, so never a
    /// temporary file that is still being written.
    fn request_files(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(self.requests_dir()) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        // The names start with a zero-padded timestamp.
        files.sort();
        files
    }

    /// Every queued request with its file, oldest first, left in place: the
    /// window that handles one removes it with [`Self::remove_request`]. A file
    /// that cannot be parsed is deleted so it cannot wedge the queue.
    pub fn pending_requests(&self) -> Vec<(PathBuf, RunRequest)> {
        let mut requests = Vec::new();
        for path in self.request_files() {
            match fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<RunRequest>(&text).ok())
            {
                Some(request) => requests.push((path, request)),
                None => {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        requests
    }

    /// Delete one request. A window removes only the requests it has handled.
    /// A path that is not a file in the queue is left alone.
    pub fn remove_request(&self, path: &Path) {
        if path.parent() == Some(self.requests_dir().as_path()) {
            let _ = fs::remove_file(path);
        }
    }

    /// Delete the requests queued more than `max_age` ago, by the timestamp their
    /// file names start with, and any whose name has none. A request for a
    /// workflow that no open window owns would otherwise sit forever.
    pub fn drop_stale_requests(&self, max_age: Duration) {
        let cutoff = now_nanos().saturating_sub(max_age.as_nanos());
        for path in self.request_files() {
            if request_nanos(&path).is_none_or(|queued| queued < cutoff) {
                let _ = fs::remove_file(&path);
            }
        }
    }

    // --- reports ---

    fn reports_dir(&self, run: Uuid) -> PathBuf {
        self.root.join("reports").join(run.to_string())
    }

    /// Where the copy of a review report is. `step` is the review's index in the
    /// workflow, shown from 1; `attempt` counts from 1.
    pub fn report_path(&self, run: Uuid, step: usize, attempt: u8) -> PathBuf {
        self.reports_dir(run)
            .join(format!("review-{}-{attempt}.md", step.saturating_add(1)))
    }

    /// Keep a copy of a review report. Returns where it is.
    pub fn save_report(&self, run: Uuid, step: usize, attempt: u8, text: &str) -> Result<PathBuf> {
        let path = self.report_path(run, step, attempt);
        write_atomic(&path, text.as_bytes())
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(path)
    }

    /// The kept copy of a review report, if there is one.
    pub fn load_report(&self, run: Uuid, step: usize, attempt: u8) -> Option<String> {
        fs::read_to_string(self.report_path(run, step, attempt)).ok()
    }

    /// Delete every report kept for a run.
    pub fn remove_reports(&self, run: Uuid) {
        let dir = self.reports_dir(run);
        warn_unless_missing(&dir, fs::remove_dir_all(&dir));
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use muxel_core::Uuid;
    use muxel_core::workflow::run::{
        Phase, RunOutcome, RunRecord, RunRequest, RunSnapshot, RunTrigger, RunWorktree, StepKind,
        StepRecord, TurnEnd, WorkflowRunFile,
    };

    use super::{WorkflowStore, now_nanos};

    /// A fresh directory under the system temp dir, removed when it drops. The
    /// store's root does not exist until something writes to it.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("muxel-workflows-test-{}", Uuid::new_v4())))
        }

        fn store(&self) -> WorkflowStore {
            WorkflowStore::at(self.0.clone())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// The names in `dir`, sorted.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into())
            .collect();
        names.sort();
        names
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("make dir");
        std::fs::write(path, bytes).expect("write");
    }

    fn step(kind: StepKind, end: Option<TurnEnd>) -> StepRecord {
        StepRecord {
            kind,
            preset_name: "Claude".to_string(),
            model: Some("opus".to_string()),
            started_at: 100,
            finished_at: end.map(|_| 160),
            end,
            verdict: None,
            command_name: String::new(),
            command_end: None,
            command_output: String::new(),
        }
    }

    fn worktree() -> RunWorktree {
        RunWorktree {
            id: id(77),
            path: PathBuf::from("worktrees/nightly"),
            branch: "workflow/nightly".to_string(),
        }
    }

    fn record(n: u128) -> RunRecord {
        RunRecord {
            id: id(n),
            trigger: RunTrigger::Schedule,
            started_at: 1_000,
            finished_at: 1_900,
            outcome: RunOutcome::Passed,
            base_sha: Some("abc123".to_string()),
            worktree: Some(worktree()),
            worktree_gone: false,
            commits: Some(2),
            files_changed: Some(5),
            fix_rounds: 0,
            steps: vec![step(StepKind::Author, Some(TurnEnd::Settled))],
            summary: "Fixed 2 tests.".to_string(),
            detail: None,
            pr_url: None,
            publish_error: None,
            task_id: None,
        }
    }

    /// A file with history, an in-flight run and the bookkeeping around them.
    fn busy_file(workflow: Uuid) -> WorkflowRunFile {
        let mut file = WorkflowRunFile::new(workflow);
        file.armed_at = Some(500);
        file.last_fired = Some(2_000);
        file.last_base_sha = Some("def456".to_string());
        file.dismissed = Some(id(10));
        file.history = vec![record(10), record(11)];
        file.in_flight = Some(RunSnapshot {
            run_id: id(13),
            trigger: RunTrigger::Manual,
            started_at: 3_000,
            heartbeat_at: 3_060,
            phase: Phase::Fixing { step: 0, round: 1 },
            base_sha: Some("def456".to_string()),
            worktree: Some(worktree()),
            panes: vec![id(20), id(21)],
            steps: vec![
                step(StepKind::Author, Some(TurnEnd::Settled)),
                step(StepKind::Fix { round: 1 }, None),
            ],
        });
        file
    }

    fn run(workflow: u128) -> RunRequest {
        RunRequest::Run {
            workflow: id(workflow),
            trigger: RunTrigger::Control,
        }
    }

    /// The workflows the queue holds, in order.
    fn queued(store: &WorkflowStore) -> Vec<Uuid> {
        store
            .pending_requests()
            .iter()
            .map(|(_, request)| request.workflow())
            .collect()
    }

    // --- run files ---

    #[test]
    fn a_run_file_round_trips_with_its_history_and_in_flight_run() {
        let scratch = Scratch::new();
        let store = scratch.store();
        assert_eq!(store.root(), scratch.0);
        let file = busy_file(id(1));

        store.save_runs(&file).expect("save");
        assert_eq!(
            store.run_file_path(id(1)),
            scratch.0.join("runs").join(format!("{}.json", id(1)))
        );
        assert_eq!(store.load_runs(id(1)), file);
        // Another window's store on the same root sees it too.
        assert_eq!(scratch.store().load_runs(id(1)), file);
        // Nothing but the file is left in the folder.
        assert_eq!(
            names_in(&scratch.0.join("runs")),
            [format!("{}.json", id(1))]
        );

        // Saving again replaces it.
        let mut next = file.clone();
        next.push_record(record(12));
        next.in_flight = None;
        store.save_runs(&next).expect("save again");
        assert_eq!(store.load_runs(id(1)), next);
    }

    #[test]
    fn a_missing_run_file_loads_as_a_new_one() {
        let scratch = Scratch::new();
        let store = scratch.store();
        assert_eq!(store.load_runs(id(1)), WorkflowRunFile::new(id(1)));
        // Loading writes nothing.
        assert!(!scratch.0.exists());
    }

    #[test]
    fn a_corrupt_run_file_is_moved_aside_and_a_new_one_returned() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let path = store.run_file_path(id(1));
        let bad = scratch.0.join("runs").join(format!("{}.json.bad", id(1)));

        write(&path, b"{ this is not json");
        assert_eq!(store.load_runs(id(1)), WorkflowRunFile::new(id(1)));
        assert!(!path.exists());
        assert_eq!(std::fs::read(&bad).expect("kept"), b"{ this is not json");

        // A second corrupt file, one that cannot even be read as text, replaces it.
        write(&path, &[0xff, 0xfe, 0xfd]);
        assert_eq!(store.load_runs(id(1)), WorkflowRunFile::new(id(1)));
        assert!(!path.exists());
        assert_eq!(std::fs::read(&bad).expect("kept"), [0xff, 0xfe, 0xfd]);

        // The new file saves and loads as usual, beside the one set aside.
        let file = busy_file(id(1));
        store.save_runs(&file).expect("save");
        assert_eq!(store.load_runs(id(1)), file);
        assert!(bad.exists());
    }

    #[test]
    fn a_run_file_claiming_another_workflow_loads_with_the_requested_id() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let other = busy_file(id(2));
        write(
            &store.run_file_path(id(1)),
            &serde_json::to_vec(&other).expect("serialize"),
        );
        let loaded = store.load_runs(id(1));
        assert_eq!(loaded.workflow_id, id(1));
        assert_eq!(
            loaded,
            WorkflowRunFile {
                workflow_id: id(1),
                ..other
            }
        );
    }

    #[test]
    fn saving_and_removing_runs_change_the_stamp() {
        let scratch = Scratch::new();
        let store = scratch.store();
        assert_eq!(store.stamp(), None);

        store.save_runs(&busy_file(id(1))).expect("save");
        let saved = store.stamp().expect("stamp after save");
        store.save_runs(&busy_file(id(1))).expect("save again");
        let saved_again = store.stamp().expect("stamp after another save");
        assert_ne!(saved, saved_again);

        // The `.bad` file goes with it.
        let bad = scratch.0.join("runs").join(format!("{}.json.bad", id(1)));
        write(&bad, b"old");
        store.remove_runs(id(1));
        let removed = store.stamp().expect("stamp after remove");
        assert_ne!(saved_again, removed);
        assert!(!store.run_file_path(id(1)).exists());
        assert!(!bad.exists());
        assert_eq!(store.load_runs(id(1)), WorkflowRunFile::new(id(1)));

        // Nothing there is fine.
        store.remove_runs(id(1));
        store.remove_runs(id(2));
    }

    #[test]
    fn run_ids_lists_only_uuid_named_json_files_sorted() {
        let scratch = Scratch::new();
        let store = scratch.store();
        assert!(store.run_ids().is_empty());

        for n in [3, 1, 2] {
            store.save_runs(&WorkflowRunFile::new(id(n))).expect("save");
        }
        let runs = scratch.0.join("runs");
        write(&runs.join("notes.json"), b"{}");
        write(&runs.join("not-a-uuid.json"), b"{}");
        write(&runs.join(format!("{}.txt", id(4))), b"{}");
        write(&runs.join(format!("{}.json.bad", id(5))), b"{}");
        write(&runs.join(format!(".{}.json.{}.tmp", id(6), id(7))), b"{}");
        write(&runs.join(format!("{}.json", id(8).simple())), b"{}");
        assert_eq!(store.run_ids(), [id(1), id(2), id(3)]);

        store.remove_runs(id(2));
        assert_eq!(store.run_ids(), [id(1), id(3)]);
    }

    // --- pause ---

    #[test]
    fn pausing_is_a_marker_file_that_every_window_sees() {
        let scratch = Scratch::new();
        let (here, there) = (scratch.store(), scratch.store());
        assert!(!here.paused());
        assert!(!there.paused());

        // Resuming what is not paused is fine, and does not create a marker.
        here.set_paused(false).expect("clear");
        assert!(!here.paused());

        let before = here.stamp();
        here.set_paused(true).expect("set");
        assert!(here.paused());
        assert!(there.paused());
        let paused = here.stamp();
        assert!(paused.is_some());
        assert_ne!(paused, before);
        assert!(scratch.0.join("paused").is_file());

        here.set_paused(true).expect("set again");
        assert!(here.paused());

        there.set_paused(false).expect("clear from another window");
        assert!(!here.paused());
        assert!(!there.paused());
        assert_ne!(here.stamp(), paused);
        assert!(!scratch.0.join("paused").exists());

        there.set_paused(false).expect("clear again");
        assert!(!here.paused());
    }

    // --- stamp ---

    #[test]
    fn the_stamp_changes_on_every_bump_and_names_the_last_one() {
        let scratch = Scratch::new();
        let store = scratch.store();
        assert_eq!(store.stamp(), None);

        let first = store.bump_stamp().expect("first bump");
        assert_eq!(store.stamp(), Some(first.clone()));
        let second = store.bump_stamp().expect("second bump");
        assert_ne!(first, second);
        assert_eq!(store.stamp(), Some(second.clone()));
        // Another window's store reads the same one.
        assert_eq!(scratch.store().stamp(), Some(second));
        // Only the stamp is there.
        assert_eq!(names_in(&scratch.0), ["stamp"]);
    }

    // --- requests ---

    #[test]
    fn requests_come_back_oldest_first_and_stay_until_removed() {
        let scratch = Scratch::new();
        let store = scratch.store();
        assert_eq!(store.stamp(), None);

        let requests = [
            run(1),
            RunRequest::Stop { workflow: id(2) },
            RunRequest::Run {
                workflow: id(3),
                trigger: RunTrigger::Manual,
            },
        ];
        let mut stamps = Vec::new();
        for request in &requests {
            store.enqueue_request(request).expect("enqueue");
            stamps.push(store.stamp().expect("stamp"));
        }
        // Each enqueue told the other windows.
        assert!(stamps.windows(2).all(|pair| pair[0] != pair[1]));

        let pending = store.pending_requests();
        let found: Vec<RunRequest> = pending.iter().map(|(_, request)| request.clone()).collect();
        assert_eq!(found, requests);
        // Reading does not consume them.
        assert_eq!(store.pending_requests().len(), 3);
        // Another window sees the same files.
        assert_eq!(scratch.store().pending_requests(), pending);
        assert!(
            pending
                .iter()
                .all(|(path, _)| path.starts_with(scratch.0.join("requests"))
                    && path.extension().is_some_and(|ext| ext == "json"))
        );
    }

    #[test]
    fn an_unparsable_request_is_dropped_without_wedging_the_queue() {
        let scratch = Scratch::new();
        let store = scratch.store();
        store.enqueue_request(&run(1)).expect("enqueue");
        let requests = scratch.0.join("requests");
        // Sorts before the real one, so it is met first.
        let junk = requests.join(format!("{:032}-{}.json", 1, id(9).simple()));
        write(&junk, b"{ not a request");
        let unknown = requests.join(format!("{:032}-{}.json", 2, id(10).simple()));
        write(&unknown, br#"{"kind":"explode","workflow":"x"}"#);
        store.enqueue_request(&run(2)).expect("enqueue");

        assert_eq!(queued(&store), [id(1), id(2)]);
        assert!(!junk.exists());
        assert!(!unknown.exists());
        assert_eq!(names_in(&requests).len(), 2);
    }

    #[test]
    fn a_leftover_temporary_file_is_not_a_request() {
        let scratch = Scratch::new();
        let store = scratch.store();
        store.enqueue_request(&run(1)).expect("enqueue");
        let requests = scratch.0.join("requests");
        let name = format!("{:032}-{}.json", 1, id(9).simple());
        let tmp = requests.join(format!(".{name}.{}.tmp", id(10)));
        write(&tmp, &serde_json::to_vec(&run(2)).expect("serialize"));

        assert_eq!(queued(&store), [id(1)]);
        // It is left for the write that made it to finish.
        assert!(tmp.exists());
        store.drop_stale_requests(Duration::from_secs(60));
        assert!(tmp.exists());
    }

    #[test]
    fn remove_request_removes_just_that_one() {
        let scratch = Scratch::new();
        let store = scratch.store();
        for n in 1..=3 {
            store.enqueue_request(&run(n)).expect("enqueue");
        }
        let pending = store.pending_requests();
        assert_eq!(pending.len(), 3);

        store.remove_request(&pending[1].0);
        assert_eq!(queued(&store), [id(1), id(3)]);
        // Again is fine.
        store.remove_request(&pending[1].0);
        assert_eq!(queued(&store), [id(1), id(3)]);

        store.remove_request(&pending[0].0);
        store.remove_request(&pending[2].0);
        assert!(store.pending_requests().is_empty());
    }

    #[test]
    fn remove_request_leaves_files_outside_the_queue_alone() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let file = WorkflowRunFile::new(id(4));
        store.save_runs(&file).expect("save");
        let run_file = store.run_file_path(id(4));
        store.remove_request(&run_file);
        assert!(run_file.exists());
        let elsewhere = scratch.0.join("elsewhere").join("note.json");
        write(&elsewhere, b"{}");
        store.remove_request(&elsewhere);
        assert!(elsewhere.exists());
    }

    #[test]
    fn a_run_file_from_a_newer_layout_is_kept_aside_not_overwritten() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let mut newer = WorkflowRunFile::new(id(5));
        newer.version += 1;
        newer.armed_at = Some(123);
        let text = serde_json::to_string(&newer).expect("serialize");
        write(&store.run_file_path(id(5)), text.as_bytes());

        let loaded = store.load_runs(id(5));
        assert_eq!(loaded, WorkflowRunFile::new(id(5)));
        // The newer file is still there to go back to.
        let bad = store.run_file_path(id(5)).with_extension("json.bad");
        assert_eq!(std::fs::read_to_string(bad).expect("kept"), text);
        assert!(!store.run_file_path(id(5)).exists());
    }

    #[test]
    fn stale_requests_are_dropped() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let requests = scratch.0.join("requests");
        let body = serde_json::to_vec(&run(1)).expect("serialize");
        let hour = Duration::from_secs(3_600);

        // Queued in 1970, and two hours ago.
        let ancient = requests.join(format!("{:032}-{}.json", 1, id(1).simple()));
        let two_hours_ago = now_nanos() - 2 * hour.as_nanos();
        let old = requests.join(format!("{two_hours_ago:032}-{}.json", id(2).simple()));
        // Ten seconds ago.
        let ten_seconds_ago = now_nanos() - Duration::from_secs(10).as_nanos();
        let recent = requests.join(format!("{ten_seconds_ago:032}-{}.json", id(3).simple()));
        // No timestamp to go by.
        let nameless = requests.join("nonsense.json");
        let not_a_number = requests.join(format!("soon-{}.json", id(4).simple()));
        for path in [&ancient, &old, &recent, &nameless, &not_a_number] {
            write(path, &body);
        }
        store.enqueue_request(&run(5)).expect("enqueue a fresh one");
        assert_eq!(names_in(&requests).len(), 6);

        store.drop_stale_requests(hour);
        assert!(!ancient.exists());
        assert!(!old.exists());
        assert!(!nameless.exists());
        assert!(!not_a_number.exists());
        assert!(recent.exists());
        assert_eq!(queued(&store), [id(1), id(5)]);

        // A shorter limit takes the recent one too, and not the fresh one.
        store.drop_stale_requests(Duration::from_secs(5));
        assert!(!recent.exists());
        assert_eq!(queued(&store), [id(5)]);
        store.drop_stale_requests(Duration::from_secs(5));
        assert_eq!(queued(&store), [id(5)]);
    }

    #[test]
    fn there_are_no_requests_without_a_directory() {
        let scratch = Scratch::new();
        let store = scratch.store();
        assert!(store.pending_requests().is_empty());
        store.drop_stale_requests(Duration::from_secs(60));
        store.remove_request(&scratch.0.join("requests").join("gone.json"));
        assert!(store.pending_requests().is_empty());
        assert!(!scratch.0.exists());
    }

    // --- reports ---

    #[test]
    fn reports_are_kept_per_run_and_removed_with_it() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let (run, other) = (id(1), id(2));
        assert_eq!(store.load_report(run, 0, 1), None);

        // Review step 0 is shown as review 1.
        let path = store.report_path(run, 0, 1);
        assert_eq!(
            path,
            scratch
                .0
                .join("reports")
                .join(run.to_string())
                .join("review-1-1.md")
        );
        assert_eq!(
            store.report_path(run, 2, 3),
            scratch
                .0
                .join("reports")
                .join(run.to_string())
                .join("review-3-3.md")
        );

        let saved = store
            .save_report(run, 0, 1, "# Review\nLooks fine.\n")
            .expect("save");
        assert_eq!(saved, path);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "# Review\nLooks fine.\n"
        );
        assert_eq!(
            store.load_report(run, 0, 1).as_deref(),
            Some("# Review\nLooks fine.\n")
        );
        // Another attempt, step and run are other files.
        assert_eq!(store.load_report(run, 0, 2), None);
        assert_eq!(store.load_report(run, 1, 1), None);
        assert_eq!(store.load_report(other, 0, 1), None);

        // Saving again replaces it.
        store.save_report(run, 0, 1, "Second.").expect("replace");
        assert_eq!(store.load_report(run, 0, 1).as_deref(), Some("Second."));
        store.save_report(run, 1, 2, "Other.").expect("save");
        store.save_report(other, 0, 1, "Kept.").expect("save");

        store.remove_reports(run);
        assert!(!scratch.0.join("reports").join(run.to_string()).exists());
        assert_eq!(store.load_report(run, 0, 1), None);
        assert_eq!(store.load_report(run, 1, 2), None);
        assert_eq!(store.load_report(other, 0, 1).as_deref(), Some("Kept."));

        // Nothing there is fine.
        store.remove_reports(run);
        store.remove_reports(id(3));
    }
}
