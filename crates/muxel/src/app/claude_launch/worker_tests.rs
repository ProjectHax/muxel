use super::{LaunchKey, Probe, Request, Resolution, request_record, resolve_batch};
use crate::session_binding;
use muxel_core::{AgentPreset, TerminalLaunchReason};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use uuid::Uuid;

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    data: PathBuf,
    cwd: PathBuf,
    // Shares the Windows app fixtures' lock, including the global lookup hook.
    _storage: muxel_store::test_support::TestRoot,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("muxel-pr108-worker-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let storage = muxel_store::test_support::set_root(root.clone());
        let home = root.join("home");
        let data = root.join("data");
        let cwd = root.join("project");
        for path in [&home, &data, &cwd] {
            std::fs::create_dir_all(path).unwrap();
        }
        Self {
            root,
            home,
            data,
            cwd,
            _storage: storage,
        }
    }

    fn request(&self) -> Request {
        let preset = AgentPreset::claude();
        Request {
            key: LaunchKey {
                workspace: Some(Uuid::new_v4()),
                pane: Uuid::new_v4(),
                project: Uuid::new_v4(),
                token: 1,
                reason: TerminalLaunchReason::Restore,
                generation: 0,
                id: None,
                path: None,
                started: false,
                consumed_hook: None,
                record: Ok(None),
                cwd: self.cwd.clone(),
                program: preset.program.clone(),
                preset,
                args: Vec::new(),
            },
            home: Some(self.home.clone()),
            data: Some(self.data.clone()),
            siblings: HashSet::new(),
            entered: None,
        }
    }

    /// The transcript directory of the fixture's project.
    fn project(&self) -> PathBuf {
        let path = muxel_core::claude_session_path(&self.home, &self.cwd, "any");
        path.parent().unwrap().to_path_buf()
    }

    /// Write `session`'s transcript in `project`: a message, and where Claude
    /// moved the conversation, if it did.
    fn transcript(&self, project: &Path, session: &str, next: Option<&str>) -> PathBuf {
        let message = serde_json::json!({"type": "user", "cwd": self.cwd});
        let moved = next.map(|next| {
            serde_json::json!({"type": "continued-in",
                "timestamp": "2026-12-01T10:00:00.000Z",
                "sessionId": session, "continuedInSessionId": next})
        });
        let lines: String = std::iter::once(message)
            .chain(moved)
            .map(|line| format!("{line}\n"))
            .collect();
        let path = project.join(format!("{session}.jsonl"));
        std::fs::create_dir_all(project).unwrap();
        std::fs::write(&path, lines).unwrap();
        path
    }

    fn hook(&self, pane: Uuid, id: &str, source: &str, transcript_exists: bool) -> PathBuf {
        let path = muxel_core::claude_session_path(&self.home, &self.cwd, id);
        if transcript_exists {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, serde_json::json!({"cwd": self.cwd}).to_string()).unwrap();
        }
        let event = serde_json::json!({
            "hook_event_name": "SessionStart",
            "source": source,
            "session_id": id,
            "transcript_path": path,
            "cwd": self.cwd,
        });
        session_binding::write_claude_binding_from_reader(
            &self.data,
            pane,
            std::io::Cursor::new(event.to_string()),
        )
        .unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn resolve(request: Request) -> Resolution {
    let (sender, receiver) = async_channel::bounded(1);
    resolve_batch(vec![(request, sender)]);
    let resolution = receiver.recv_blocking().unwrap();
    assert!(
        receiver.recv_blocking().is_err(),
        "worker sent more than one result"
    );
    resolution
}

#[test]
fn pr108_worker_consumed_receipt_is_ignored_but_new_stamped_same_uuid_is_adopted() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    let announced = Uuid::new_v4().to_string();
    let path = fixture.hook(request.key.pane, &announced, "resume", true);
    let consumed = request_record(&request).unwrap().unwrap();
    request.key.consumed_hook = Some(consumed.clone());
    let ignored = resolve(request.clone());
    assert!(!ignored.hook);
    assert_eq!(ignored.id, None);
    assert!(matches!(ignored.probe, Probe::Unknown));

    fixture.hook(request.key.pane, &announced, "resume", true);
    let current = request_record(&request).unwrap().unwrap();
    assert_ne!(current, consumed);
    let adopted = resolve(request);
    assert!(adopted.hook);
    assert_eq!(adopted.id.as_deref(), Some(announced.as_str()));
    assert_eq!(adopted.record, Ok(Some(current)));
    let Probe::Found(session) = adopted.probe else {
        panic!("new receipt was not resolved");
    };
    assert_eq!(session.path, path);
    assert_eq!(session.cwd, Some(fixture.cwd.clone()));
}

#[test]
fn pr108_worker_unconsumed_clear_keeps_first_write_path_before_transcript_exists() {
    let fixture = Fixture::new();
    let request = fixture.request();
    let announced = Uuid::new_v4().to_string();
    let path = fixture.hook(request.key.pane, &announced, "clear", false);
    // As in the app fixture, the provider's project directory exists before
    // its first transcript write. Canonical validation still needs that parent.
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    assert!(!path.exists());
    let found = resolve(request);
    assert!(found.hook);
    assert_eq!(found.id.as_deref(), Some(announced.as_str()));
    let Probe::Found(session) = found.probe else {
        panic!("clear lost its first-write allowance");
    };
    assert_eq!(session.path, path);
    assert_eq!(session.cwd, Some(fixture.cwd.clone()));
    assert!(!path.exists(), "lookup must not create the transcript");
}

#[test]
fn pr108_worker_same_mtime_replacement_changes_the_landed_receipt_identity() {
    let fixture = Fixture::new();
    let request = fixture.request();
    let first = Uuid::new_v4().to_string();
    fixture.hook(request.key.pane, &first, "resume", true);
    let record = session_binding::claude_binding_path(&fixture.data, request.key.pane);
    let modified = std::fs::metadata(&record).unwrap().modified().unwrap();
    let landed = resolve(request.clone());
    assert_eq!(landed.id.as_deref(), Some(first.as_str()));
    let second = Uuid::new_v4().to_string();
    fixture.hook(request.key.pane, &second, "resume", true);
    std::fs::File::options()
        .write(true)
        .open(&record)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert_eq!(
        std::fs::metadata(&record).unwrap().modified().unwrap(),
        modified
    );
    let current = request_record(&request);
    assert_ne!(
        landed.record, current,
        "mtime equality hid a new publication"
    );
    let refreshed = resolve(request);
    assert_eq!(refreshed.record, current);
    assert_eq!(refreshed.id.as_deref(), Some(second.as_str()));
    assert!(matches!(refreshed.probe, Probe::Found(_)));
}

#[test]
fn pr108_worker_missing_store_does_not_refuse_an_unrelated_fresh_batch_job() {
    let fixture = Fixture::new();
    let old = fixture.request();
    fixture.hook(old.key.pane, &Uuid::new_v4().to_string(), "clear", false);
    let fresh = fixture.request();
    assert!(!fixture.home.join(".claude/projects").exists());
    let (old_sender, old_receiver) = async_channel::bounded(1);
    let (fresh_sender, fresh_receiver) = async_channel::bounded(1);
    resolve_batch(vec![(old, old_sender), (fresh, fresh_sender)]);
    let old = old_receiver.recv_blocking().unwrap();
    // A missing store leaves this hook unadoptable; it must not turn the
    // unrelated fresh job's answer into a batch-wide refusal.
    assert!(!old.hook);
    assert_eq!(old.id, None);
    assert!(matches!(old.probe, Probe::Unknown));
    let fresh = fresh_receiver.recv_blocking().unwrap();
    assert!(!fresh.hook);
    assert_eq!(fresh.id, None);
    assert!(matches!(fresh.probe, Probe::Unknown));
}

/// The transcript a resolved launch resumes, and the conversations it passed.
fn resumed(resolution: Resolution) -> (PathBuf, Vec<String>) {
    let (session, passed) = match resolution.probe {
        Probe::Found(session) => (session, Vec::new()),
        Probe::Continued(session, passed) => (session, passed),
        _ => panic!("no conversation to resume"),
    };
    let file = session.path.file_stem().unwrap().to_str();
    assert_eq!(resolution.id.as_deref(), file);
    (session.path, passed)
}

/// Claude moved the saved conversation to the background with no muxel there to
/// see it. The pane resumes it where it goes on, up to a conversation that
/// another pane has.
#[test]
fn a_conversation_moved_to_the_background_resumes_where_it_goes_on() {
    let fixture = Fixture::new();
    let project = fixture.project();
    let [old, next, last] = [(); 3].map(|_| Uuid::new_v4().to_string());
    let at_old = fixture.transcript(&project, &old, Some(&next));
    let at_next = fixture.transcript(&project, &next, Some(&last));
    let at_last = fixture.transcript(&project, &last, None);
    let mut request = fixture.request();
    request.key.id = Some(old);
    request.key.started = true;

    let moved = resolve(request.clone());
    assert!(!moved.hook);
    assert_eq!(resumed(moved), (at_last, vec![next.clone()]));

    request.siblings = HashSet::from([last]);
    assert_eq!(resumed(resolve(request.clone())), (at_next, vec![]));
    request.siblings = HashSet::from([next]);
    assert_eq!(resumed(resolve(request)), (at_old, vec![]));
}

/// Someone went back to the old conversation later and only read. The pane
/// resumes that one, by the time saved with it or by the hook's own. An older
/// muxel's hook didn't write one down, but its file has a time too.
#[test]
fn a_pane_that_went_back_to_the_old_conversation_resumes_that() {
    let fixture = Fixture::new();
    let project = fixture.project();
    let [old, next] = [(); 2].map(|_| Uuid::new_v4().to_string());
    let at_old = fixture.transcript(&project, &old, Some(&next));
    fixture.transcript(&project, &next, None);
    let mut request = fixture.request();
    request.key.id = Some(old.clone());
    request.key.started = true;
    request.entered = Some(std::time::SystemTime::now());
    let saved = resolve(request.clone());
    assert_eq!(resumed(saved), (at_old.clone(), vec![]));

    request.key.id = Some(next);
    request.entered = None;
    fixture.hook(request.key.pane, &old, "resume", false);
    let announced = resolve(request.clone());
    assert!(announced.hook);
    assert_eq!(resumed(announced), (at_old.clone(), vec![]));

    let record = session_binding::claude_binding_path(&fixture.data, request.key.pane);
    let mut event: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    let stamp = event
        .as_object_mut()
        .unwrap()
        .remove(session_binding::HOOK_STAMP_FIELD);
    assert!(stamp.is_some());
    std::fs::write(&record, event.to_string()).unwrap();
    let unstamped = resolve(request);
    assert!(unstamped.hook);
    assert_eq!(resumed(unstamped), (at_old, vec![]));
}

/// The saved path can be another conversation's, and Claude can have put the
/// transcript in another directory since. The pane goes by what the end of its
/// own transcript says, wherever that is.
#[test]
fn a_launch_finds_its_transcript_before_it_reads_where_that_goes_on() {
    let fixture = Fixture::new();
    let project = fixture.project();
    let [own, other, elsewhere] = [(); 3].map(|_| Uuid::new_v4().to_string());
    let at_own = fixture.transcript(&project, &own, None);
    fixture.transcript(&project, &elsewhere, None);
    let mut request = fixture.request();
    request.key.id = Some(own.clone());
    request.key.started = true;
    request.key.path = Some(fixture.transcript(&project, &other, Some(&elsewhere)));
    assert_eq!(resumed(resolve(request.clone())), (at_own.clone(), vec![]));

    std::fs::remove_file(&at_own).unwrap();
    request.key.path = Some(at_own);
    let moved = project.with_file_name("moved");
    let next = Uuid::new_v4().to_string();
    fixture.transcript(&moved, &own, Some(&next));
    let at_next = fixture.transcript(&moved, &next, None);
    assert_eq!(resumed(resolve(request.clone())), (at_next, vec![]));

    // A `/clear` that muxel hasn't read yet named the place it moved from.
    fixture.hook(request.key.pane, &own, "clear", false);
    let cleared = resolve(request);
    assert!(cleared.hook);
    let at_moved = moved.join(format!("{own}.jsonl"));
    assert_eq!(resumed(cleared), (at_moved, vec![]));
}
