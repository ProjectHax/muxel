//! The chats of this computer, under `<data dir>/chats`. They are not synced, and
//! every muxel window shows the same ones:
//!
//! - `<chat-uuid>.json`: one chat's [`ChatFile`], its whole transcript.
//! - `<chat-uuid>.lock`: held while a window answers in the chat, so that two
//!   don't at once.
//! - `attachments/<chat-uuid>/`: the images and text files sent in it.
//! - `pi-sessions/<chat-uuid>/`: Pi's own sessions of it. The other CLIs keep
//!   theirs where they always do.
//! - `prompts/<chat-uuid>.md`: the system prompt of the turn being answered.
//! - `models/<harness>.json`: the models a CLI listed last.
//! - `cwd/`: the empty folder the CLIs run in.
//! - `stamp`: changes whenever a chat does. Every window polls it and reloads the
//!   list when it moves.
//!
//! A chat that can't be read, or that a newer muxel wrote in a later layout, is
//! left where it is and not listed.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use muxel_core::Uuid;
use muxel_core::chat::models::ChatModel;
use muxel_core::chat::{CHAT_FILE_VERSION, ChatFile, ChatSummary, Harness};

use crate::{data_dir, try_lock_file, write_atomic};

/// The chats under one root directory.
#[derive(Clone, Debug)]
pub struct ChatStore {
    root: PathBuf,
}

/// The right to answer in a chat, until it is dropped.
#[derive(Debug)]
pub struct ChatLock {
    file: fs::File,
}

impl Drop for ChatLock {
    /// Closing the file is not enough: a process that is just being started, for
    /// anything at all, has a copy of it until it runs its program.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// `name` as a file of a folder: one plain name, and nothing that leads out of
/// it. Names come from a file that may have been edited.
fn plain_name(name: &str) -> Option<&str> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(std::path::Component::Normal(_)), None) => Some(name),
        _ => None,
    }
}

fn harness_file(harness: Harness) -> String {
    format!("{}.json", harness.program())
}

fn warn_unless_missing(path: &Path, result: std::io::Result<()>) {
    if let Err(e) = result
        && e.kind() != ErrorKind::NotFound
    {
        log::warn!("could not remove {}: {e}", path.display());
    }
}

impl ChatStore {
    /// The store under the muxel data directory, when there is one.
    pub fn open() -> Option<Self> {
        data_dir().map(|dir| Self::at(dir.join("chats")))
    }

    /// The store under `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Make the root, for its owner only: what is said in a chat is private.
    fn create_root(&self) -> std::io::Result<()> {
        if self.root.is_dir() {
            return Ok(());
        }
        fs::create_dir_all(&self.root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.create_root()
            .and_then(|()| write_atomic(path, bytes))
            .with_context(|| format!("writing {}", path.display()))
    }

    // --- chats ---

    fn chat_path(&self, id: Uuid) -> PathBuf {
        self.root.join(format!("{id}.json"))
    }

    fn ids(&self) -> Vec<Uuid> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| {
                let name = entry.ok()?.file_name();
                let stem = name.to_str()?.strip_suffix(".json")?;
                let id = Uuid::parse_str(stem).ok()?;
                // Only the spelling `chat_path` gives.
                (id.to_string() == stem).then_some(id)
            })
            .collect()
    }

    /// Every chat, the one used last first.
    pub fn list(&self) -> Vec<ChatSummary> {
        let mut chats: Vec<ChatSummary> = self
            .ids()
            .into_iter()
            .filter_map(|id| {
                let summary: ChatSummary = serde_json::from_str(&self.text(id)?).ok()?;
                (summary.version <= CHAT_FILE_VERSION).then_some(ChatSummary { id, ..summary })
            })
            .collect();
        chats.sort_by_key(|chat| (std::cmp::Reverse(chat.updated_at), chat.id));
        chats
    }

    fn text(&self, id: Uuid) -> Option<String> {
        let path = self.chat_path(id);
        fs::read_to_string(&path)
            .inspect_err(|e| {
                if e.kind() != ErrorKind::NotFound {
                    log::warn!("could not read the chat {}: {e}", path.display());
                }
            })
            .ok()
    }

    /// A chat's file as it is, when this muxel can read it.
    fn read(&self, id: Uuid) -> Option<ChatFile> {
        serde_json::from_str::<ChatFile>(&self.text(id)?)
            .inspect_err(|e| log::warn!("could not read the chat {id}: {e}"))
            .ok()
            .filter(|chat| chat.version <= CHAT_FILE_VERSION)
            .map(|chat| ChatFile { id, ..chat })
    }

    /// A chat's file. A reply that was being written when muxel went away is
    /// marked as cut off, unless another window is still writing it.
    pub fn load(&self, id: Uuid) -> Option<ChatFile> {
        let mut chat = self.read(id)?;
        if chat.is_running() && self.lock(id).is_some() {
            chat.settle_abandoned();
        }
        Some(chat)
    }

    /// Save a chat, then tell every window. Returns the new stamp.
    pub fn save(&self, chat: &ChatFile) -> Result<Option<String>> {
        let bytes = serde_json::to_vec(chat).context("serializing a chat")?;
        self.write(&self.chat_path(chat.id), &bytes)?;
        Ok(self.bump_stamp())
    }

    /// Remove a chat with everything kept for it, then tell every window.
    pub fn delete(&self, id: Uuid) -> Option<String> {
        let chat = self.chat_path(id);
        warn_unless_missing(&chat, fs::remove_file(&chat));
        for path in [self.lock_path(id), self.prompt_path(id)] {
            warn_unless_missing(&path, fs::remove_file(&path));
        }
        for folder in [self.attachments_dir(id), self.pi_sessions_dir(id)] {
            warn_unless_missing(&folder, fs::remove_dir_all(&folder));
        }
        self.bump_stamp()
    }

    /// The chats with `query` in their title or in anything said in them, in any
    /// case.
    pub fn search(&self, query: &str) -> Vec<Uuid> {
        let query = query.trim().to_lowercase();
        self.ids()
            .into_iter()
            .filter(|id| {
                self.read(*id).is_some_and(|chat| {
                    chat.title.to_lowercase().contains(&query)
                        || chat
                            .messages
                            .iter()
                            .any(|m| m.text.to_lowercase().contains(&query))
                })
            })
            .collect()
    }

    // --- answering ---

    fn lock_path(&self, id: Uuid) -> PathBuf {
        self.root.join(format!("{id}.lock"))
    }

    /// The right to answer in a chat, or `None` while another window has it.
    pub fn lock(&self, id: Uuid) -> Option<ChatLock> {
        self.create_root().ok()?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.lock_path(id))
            .ok()?;
        try_lock_file(&file).then_some(ChatLock { file })
    }

    /// The empty folder the CLIs run in.
    pub fn run_dir(&self) -> Result<PathBuf> {
        let dir = self.root.join("cwd");
        self.create_root()
            .and_then(|()| fs::create_dir_all(&dir))
            .with_context(|| format!("creating {}", dir.display()))?;
        Ok(dir)
    }

    fn prompt_path(&self, id: Uuid) -> PathBuf {
        self.root.join("prompts").join(format!("{id}.md"))
    }

    /// Write the system prompt of a chat's turn, for its CLI to read.
    pub fn write_system_prompt(&self, id: Uuid, prompt: &str) -> Result<PathBuf> {
        let path = self.prompt_path(id);
        self.write(&path, prompt.as_bytes())?;
        Ok(path)
    }

    /// Where Pi keeps its sessions of a chat.
    pub fn pi_sessions_dir(&self, id: Uuid) -> PathBuf {
        self.root.join("pi-sessions").join(id.to_string())
    }

    /// Whether Pi still has `session`: `<time>_<session>.jsonl`.
    pub fn has_pi_session(&self, id: Uuid, session: &str) -> bool {
        let end = format!("_{session}.jsonl");
        fs::read_dir(self.pi_sessions_dir(id)).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().ends_with(&end))
        })
    }

    // --- attachments ---

    fn attachments_dir(&self, id: Uuid) -> PathBuf {
        self.root.join("attachments").join(id.to_string())
    }

    /// Keep `bytes` with a chat. Returns the name of its file, which ends in
    /// `extension`: the CLIs tell an image by it.
    pub fn add_attachment(&self, id: Uuid, extension: &str, bytes: &[u8]) -> Result<String> {
        let file = format!("{}.{extension}", Uuid::new_v4());
        let path = self
            .attachment_path(id, &file)
            .context("not a file extension")?;
        self.write(&path, bytes)?;
        Ok(file)
    }

    pub fn attachment_path(&self, id: Uuid, file: &str) -> Option<PathBuf> {
        Some(self.attachments_dir(id).join(plain_name(file)?))
    }

    // --- models ---

    fn models_path(&self, harness: Harness) -> PathBuf {
        self.root.join("models").join(harness_file(harness))
    }

    /// The models a CLI listed last. Empty when it hasn't yet.
    pub fn models(&self, harness: Harness) -> Vec<ChatModel> {
        fs::read_to_string(self.models_path(harness))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save_models(&self, harness: Harness, models: &[ChatModel]) -> Result<()> {
        let bytes = serde_json::to_vec(models).context("serializing models")?;
        self.write(&self.models_path(harness), &bytes)
    }

    // --- stamp ---

    fn stamp_path(&self) -> PathBuf {
        self.root.join("stamp")
    }

    fn bump_stamp(&self) -> Option<String> {
        let value = Uuid::new_v4().to_string();
        write_atomic(&self.stamp_path(), value.as_bytes()).ok()?;
        Some(value)
    }

    /// Changes whenever a chat does. `None` before the first one.
    pub fn stamp(&self) -> Option<String> {
        fs::read_to_string(self.stamp_path()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::ChatStore;
    use muxel_core::Uuid;
    use muxel_core::chat::models::fallback;
    use muxel_core::chat::{ChatFile, ChatMessage, ChatPicks, Harness, Outcome};
    use std::path::PathBuf;

    struct Scratch {
        dir: PathBuf,
        store: ChatStore,
    }

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("muxel-chats-{}", Uuid::new_v4()));
            let store = ChatStore::at(dir.join("chats"));
            Self { dir, store }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn chat(said: &str, at: i64) -> ChatFile {
        let mut chat = ChatFile::new(ChatPicks::new(Harness::Claude), at);
        chat.begin_turn(ChatMessage::user(said.into(), Vec::new(), at));
        let reply = chat.messages.last_mut().unwrap();
        reply.text = "The Answer".into();
        reply.outcome = Outcome::Complete;
        chat.end_turn(Some("s".into()), at);
        chat
    }

    #[test]
    fn a_lock_ends_even_if_a_process_being_started_has_a_copy() {
        let s = Scratch::new();
        let store = &s.store;
        let id = Uuid::new_v4();
        let lock = store.lock(id).unwrap();
        // What a process has of every open file until it runs its program.
        let copy = lock.file.try_clone().unwrap();
        assert!(store.lock(id).is_none());
        drop(lock);
        assert!(store.lock(id).is_some());
        drop(copy);
    }

    #[test]
    fn nothing_there_is_no_chats() {
        let s = Scratch::new();
        assert_eq!(s.store.list(), []);
        assert_eq!(s.store.stamp(), None);
        assert_eq!(s.store.load(Uuid::new_v4()), None);
        assert!(s.store.models(Harness::Pi).is_empty());
        assert!(!s.dir.exists(), "reading makes nothing");
    }

    #[test]
    fn chats_come_back_the_latest_first() {
        let s = Scratch::new();
        let (old, new) = (chat("old", 10), chat("new", 20));
        s.store.save(&new).unwrap();
        let first = s.store.stamp();
        let second = s.store.save(&old).unwrap();
        assert_ne!(first, second);
        assert_eq!(s.store.stamp(), second);
        assert_eq!(s.store.list(), [new.summary(), old.summary()]);
        assert_eq!(s.store.load(old.id), Some(old));
    }

    #[test]
    fn a_chat_that_cannot_be_read_is_left_alone() {
        let s = Scratch::new();
        let mut later = chat("later", 1);
        later.version = 99;
        s.store.save(&later).unwrap();
        let broken = s.store.chat_path(Uuid::new_v4());
        std::fs::write(&broken, "{").unwrap();
        assert_eq!(s.store.list(), []);
        assert_eq!(s.store.load(later.id), None);
        assert!(s.store.search("later").is_empty());
        assert_eq!(std::fs::read_to_string(&broken).unwrap(), "{");
        assert!(s.store.chat_path(later.id).exists());
    }

    #[test]
    fn search_looks_in_titles_and_messages() {
        let s = Scratch::new();
        let (tides, bread) = (chat("How do Tides work?", 1), chat("Bread", 2));
        for chat in [&tides, &bread] {
            s.store.save(chat).unwrap();
        }
        assert_eq!(s.store.search(" tides "), [tides.id]);
        assert_eq!(s.store.search("the answer").len(), 2);
        assert!(s.store.search("cheese").is_empty());
    }

    #[test]
    fn one_window_at_a_time_answers() {
        let s = Scratch::new();
        let id = Uuid::new_v4();
        let held = s.store.lock(id).unwrap();
        assert!(s.store.lock(id).is_none());
        assert!(s.store.lock(Uuid::new_v4()).is_some());
        drop(held);
        assert!(s.store.lock(id).is_some());
    }

    #[test]
    fn a_reply_is_cut_off_only_when_nobody_writes_it() {
        let s = Scratch::new();
        let mut chat = chat("one", 1);
        chat.begin_turn(ChatMessage::user("two".into(), Vec::new(), 2));
        s.store.save(&chat).unwrap();
        let outcome = || s.store.load(chat.id).unwrap().messages[3].outcome;
        let held = s.store.lock(chat.id).unwrap();
        assert_eq!(outcome(), Outcome::Running);
        drop(held);
        assert_eq!(outcome(), Outcome::Stopped);
    }

    #[test]
    fn deleting_a_chat_leaves_nothing_of_it_and_all_of_the_others() {
        let s = Scratch::new();
        let (gone, kept) = (chat("gone", 1), chat("kept", 2));
        let mut files = Vec::new();
        for chat in [&gone, &kept] {
            s.store.save(chat).unwrap();
            drop(s.store.lock(chat.id));
            let image = s.store.add_attachment(chat.id, "png", b"x").unwrap();
            let pi = s.store.pi_sessions_dir(chat.id);
            std::fs::create_dir_all(&pi).unwrap();
            files.push([
                s.store.chat_path(chat.id),
                s.store.lock_path(chat.id),
                s.store.attachment_path(chat.id, &image).unwrap(),
                s.store.write_system_prompt(chat.id, "p").unwrap(),
                pi,
            ]);
        }
        s.store.delete(gone.id);
        assert!(files[0].iter().all(|f| !f.exists()), "{files:?}");
        assert!(files[1].iter().all(|f| f.exists()), "{files:?}");
        // Again is fine.
        s.store.delete(gone.id);
    }

    #[test]
    fn attachments_stay_in_their_folder() {
        let s = Scratch::new();
        let id = Uuid::new_v4();
        for name in ["../x", "a/b", "/etc/passwd", "..", ""] {
            assert_eq!(s.store.attachment_path(id, name), None, "{name}");
        }
        assert!(s.store.attachment_path(id, "a.png").is_some());
        assert!(s.store.add_attachment(id, "/../../x", b"").is_err());
    }

    #[test]
    fn pi_sessions_are_found_by_the_end_of_their_name() {
        let s = Scratch::new();
        let id = Uuid::new_v4();
        assert!(!s.store.has_pi_session(id, "abc"));
        let dir = s.store.pi_sessions_dir(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("2026-01-01T00-00-00_abc.jsonl"), "").unwrap();
        assert!(s.store.has_pi_session(id, "abc"));
        assert!(!s.store.has_pi_session(id, "bc"));
    }

    #[test]
    fn models_are_kept_for_each_cli() {
        let s = Scratch::new();
        let models = fallback(Harness::Claude);
        s.store.save_models(Harness::Claude, &models).unwrap();
        assert_eq!(s.store.models(Harness::Claude), models);
        assert!(s.store.models(Harness::Grok).is_empty());
    }

    #[test]
    fn the_folder_the_clis_run_in_is_empty() {
        let s = Scratch::new();
        s.store.save(&chat("x", 1)).unwrap();
        let dir = s.store.run_dir().unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn chats_are_for_their_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let s = Scratch::new();
        s.store.save(&chat("x", 1)).unwrap();
        let mode = std::fs::metadata(s.dir.join("chats"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
