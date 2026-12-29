//! The chats a muxel window has: the list, the ones being answered, and the
//! models each CLI offers.
//!
//! One [`ChatHub`] entity stands behind both places a chat is shown, the main
//! window's Chat view and its pop-out, so they show the same replies as they are
//! written. It is separate from `MuxelApp`: a reply redraws only what shows it.
//! What it needs from the settings is in a [`SharedSetup`], which the app fills in.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::*;
use muxel_core::chat::harness::{ChatImage, TurnRequest, TurnSession};
use muxel_core::chat::models::{self, ChatModel};
use muxel_core::chat::replay::{REPLAY_MAX_BYTES, replay_prompt, with_files};
use muxel_core::chat::stream::{End, ForbiddenTool, Reply, parse_line};
use muxel_core::chat::{
    Attachment, AttachmentKind, ChatFile, ChatMessage, ChatPicks, ChatSummary,
    DEFAULT_SYSTEM_PROMPT, Harness, Outcome, TurnPlan,
};
use muxel_core::{AgentPreset, Uuid};
use muxel_store::chats::{ChatLock, ChatStore};

use crate::chat_runner::{self, Ended, Job, Output};
use crate::i18n::{t, tf};

/// How often what is shown catches up with a reply.
const FRAME: Duration = Duration::from_millis(33);

/// How often a reply is saved while it is written.
const SAVE_EVERY: Duration = Duration::from_secs(2);

/// How often another window's changes are looked for.
const POLL: Duration = Duration::from_secs(1);

/// How long a CLI may take to list its models.
const LIST_LIMIT: Duration = Duration::from_secs(45);

/// The longest failure shown, in characters.
const FAILURE_CHARS: usize = 1500;

/// What chats take from the settings.
#[derive(Clone, Debug, Default)]
pub(crate) struct ChatSetup {
    system_prompt: String,
    /// The program and environment of the first preset for each CLI.
    programs: HashMap<Harness, (String, Vec<(String, String)>)>,
}

pub(crate) type SharedSetup = Arc<Mutex<ChatSetup>>;

impl ChatSetup {
    pub fn new(system_prompt: &str, presets: &[AgentPreset]) -> Self {
        let mut programs = HashMap::new();
        for preset in presets {
            if let Some(program) = preset.program.as_deref()
                && let Some(harness) = Harness::of_program(program)
            {
                programs.entry(harness).or_insert_with(|| {
                    let env = preset
                        .env
                        .iter()
                        .map(|var| (var.key.clone(), var.value.clone()))
                        .collect();
                    (program.to_string(), env)
                });
            }
        }
        Self {
            system_prompt: match system_prompt.trim() {
                "" => DEFAULT_SYSTEM_PROMPT.to_string(),
                own => own.to_string(),
            },
            programs,
        }
    }

    fn program(&self, harness: Harness) -> (String, Vec<(String, String)>) {
        self.programs
            .get(&harness)
            .cloned()
            .unwrap_or_else(|| (harness.program().to_string(), Vec::new()))
    }
}

fn read(setup: &SharedSetup) -> ChatSetup {
    setup.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// A file about to be sent.
#[derive(Clone)]
pub(crate) struct Draft {
    pub name: String,
    pub accepted: muxel_core::chat::attach::Accepted,
    pub bytes: Arc<[u8]>,
}

/// A CLI's models, as far as they are known.
#[derive(Clone, Default)]
pub(crate) struct ModelList {
    pub models: Vec<ChatModel>,
    pub loading: bool,
    /// Why they couldn't be listed.
    pub error: Option<String>,
    /// They have been asked for since muxel started.
    asked: bool,
}

/// A reply being written.
struct Running {
    stop: Arc<AtomicBool>,
    /// What the CLI last said was wrong, while it goes on trying.
    trouble: Option<String>,
    _lock: ChatLock,
}

pub(crate) struct ChatHub {
    store: ChatStore,
    setup: SharedSetup,
    chats: Vec<ChatSummary>,
    /// The chats that have been opened, and the ones being answered.
    open: HashMap<Uuid, ChatFile>,
    running: HashMap<Uuid, Running>,
    models: HashMap<Harness, ModelList>,
    installed: HashSet<Harness>,
    /// The stamp this window has caught up with.
    stamp: Option<String>,
    /// A chat couldn't be saved.
    save_error: Option<String>,
    /// The chats have been listed once.
    listed: bool,
    /// Goes up whenever the list changes.
    generation: u64,
}

impl ChatHub {
    pub fn new(store: ChatStore, setup: SharedSetup, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            // Set apart from every stamp, so that the first look lists the chats.
            let mut first = true;
            loop {
                let Ok((store, seen)) =
                    this.read_with(cx, |hub, _| (hub.store.clone(), hub.stamp.clone()))
                else {
                    return;
                };
                let news = cx
                    .background_spawn(async move {
                        let stamp = store.stamp();
                        (first || stamp != seen).then(|| (stamp, store.list()))
                    })
                    .await;
                if let Some((stamp, chats)) = news {
                    let _ = this.update(cx, |hub, cx| hub.catch_up(stamp, chats, cx));
                }
                first = false;
                cx.background_executor().timer(POLL).await;
            }
        })
        .detach();
        let mut hub = Self {
            store,
            setup,
            chats: Vec::new(),
            open: HashMap::new(),
            running: HashMap::new(),
            models: HashMap::new(),
            installed: HashSet::new(),
            stamp: None,
            save_error: None,
            listed: false,
            generation: 0,
        };
        hub.look_for_programs();
        hub
    }

    /// Find out which CLIs are installed.
    pub fn look_for_programs(&mut self) {
        let setup = read(&self.setup);
        self.installed = Harness::ALL
            .into_iter()
            .filter(|h| crate::app::program_on_path(&setup.program(*h).0))
            .collect();
    }

    /// Another window changed something.
    fn catch_up(
        &mut self,
        stamp: Option<String>,
        mut chats: Vec<ChatSummary>,
        cx: &mut Context<Self>,
    ) {
        // What is being answered here is newer than its file.
        for chat in &mut chats {
            if self.running.contains_key(&chat.id)
                && let Some(open) = self.open.get(&chat.id)
            {
                *chat = open.summary();
            }
        }
        self.stamp = stamp;
        self.chats = chats;
        self.listed = true;
        let ids: Vec<Uuid> = self.open.keys().copied().collect();
        for id in ids {
            if self.running.contains_key(&id) {
                continue;
            }
            match self.store.load(id) {
                Some(chat) => self.open.insert(id, chat),
                None => self.open.remove(&id),
            };
        }
        self.sort();
        cx.notify();
    }

    /// The list has changed: put it in order.
    fn sort(&mut self) {
        self.generation += 1;
        self.chats
            .sort_by_key(|chat| (std::cmp::Reverse(chat.updated_at), chat.id));
    }

    // --- reading ---

    pub fn chats(&self) -> &[ChatSummary] {
        &self.chats
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_listed(&self) -> bool {
        self.listed
    }

    pub fn is_installed(&self, harness: Harness) -> bool {
        self.installed.contains(&harness)
    }

    /// An opened chat.
    pub fn chat(&self, id: Uuid) -> Option<&ChatFile> {
        self.open.get(&id)
    }

    /// Whether any chat is being answered.
    pub fn is_answering(&self) -> bool {
        !self.running.is_empty()
    }

    pub fn is_running(&self, id: Uuid) -> bool {
        self.running.contains_key(&id)
    }

    /// What is going wrong with the reply to a chat that is still tried for.
    pub fn trouble(&self, id: Uuid) -> Option<&str> {
        self.running.get(&id)?.trouble.as_deref()
    }

    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    pub fn attachment_path(&self, id: Uuid, attachment: &Attachment) -> Option<std::path::PathBuf> {
        self.store.attachment_path(id, &attachment.file)
    }

    /// What a new chat starts with: what the last one used, or the first CLI that
    /// is installed.
    pub fn new_picks(&self) -> ChatPicks {
        match self.chats.first() {
            Some(last) => last.picks.for_new_chat(),
            None => ChatPicks::new(
                Harness::ALL
                    .into_iter()
                    .find(|h| self.is_installed(*h))
                    .unwrap_or_default(),
            ),
        }
    }

    /// Read a chat in. `false` when it is gone.
    pub fn open(&mut self, id: Uuid) -> bool {
        if !self.open.contains_key(&id)
            && let Some(chat) = self.store.load(id)
        {
            self.open.insert(id, chat);
        }
        self.open.contains_key(&id)
    }

    /// The chats with `query` in them.
    pub fn search(&self, query: String, cx: &App) -> Task<HashSet<Uuid>> {
        let store = self.store.clone();
        cx.background_spawn(async move { store.search(&query).into_iter().collect() })
    }

    /// To look through the saved chats away from the UI.
    pub fn store(&self) -> ChatStore {
        self.store.clone()
    }

    // --- models ---

    pub fn models(&self, harness: Harness) -> ModelList {
        self.models.get(&harness).cloned().unwrap_or_default()
    }

    /// Ask a CLI for its models, unless that has been done.
    pub fn ensure_models(&mut self, harness: Harness, cx: &mut Context<Self>) {
        if !self.models.get(&harness).is_some_and(|list| list.asked) {
            self.refresh_models(harness, cx);
        }
    }

    pub fn refresh_models(&mut self, harness: Harness, cx: &mut Context<Self>) {
        let installed = self.is_installed(harness);
        let list = self.models.entry(harness).or_default();
        if list.loading {
            return;
        }
        if list.models.is_empty() {
            list.models = self.store.models(harness);
            if list.models.is_empty() {
                list.models = models::fallback(harness);
            }
        }
        list.asked = true;
        if !installed {
            return;
        }
        list.loading = true;
        list.error = None;
        cx.notify();
        let (store, setup) = (self.store.clone(), read(&self.setup));
        cx.spawn(async move |this, cx| {
            let listed = cx
                .background_spawn(async move { list_models(&store, &setup, harness) })
                .await;
            let _ = this.update(cx, |hub, cx| {
                let list = hub.models.entry(harness).or_default();
                list.loading = false;
                match listed {
                    Ok(models) => list.models = models,
                    Err(why) => list.error = Some(why),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // --- changing chats ---

    /// Send a message, in a new chat when `id` is `None`. Returns the chat, or why
    /// it can't be sent.
    pub fn send(
        &mut self,
        id: Option<Uuid>,
        picks: ChatPicks,
        text: String,
        drafts: &[Draft],
        cx: &mut Context<Self>,
    ) -> Result<Uuid, String> {
        let now = chrono::Utc::now().timestamp();
        let (mut chat, lock) = match id {
            Some(id) => self.take(id)?,
            None => {
                let chat = ChatFile::new(picks.clone(), now);
                let lock = self.store.lock(chat.id).ok_or_else(busy)?;
                (chat, lock)
            }
        };
        let mut attachments = Vec::new();
        for draft in drafts {
            let file = self
                .store
                .add_attachment(chat.id, draft.accepted.extension, &draft.bytes)
                .map_err(|e| format!("{e:#}"))?;
            attachments.push(Attachment {
                name: draft.name.clone(),
                file,
                kind: draft.accepted.kind,
                mime: draft.accepted.mime.to_string(),
            });
        }
        chat.picks = picks;
        chat.begin_turn(ChatMessage::user(text, attachments, now));
        Ok(self.answer(chat, lock, cx))
    }

    /// Have the last reply written again, by `picks`.
    pub fn retry(
        &mut self,
        id: Uuid,
        picks: ChatPicks,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (mut chat, lock) = self.take(id)?;
        chat.picks = picks;
        if chat.begin_retry(chrono::Utc::now().timestamp()) {
            self.answer(chat, lock, cx);
        }
        Ok(())
    }

    /// A chat as it is saved, with the right to change it.
    fn take(&mut self, id: Uuid) -> Result<(ChatFile, ChatLock), String> {
        if self.is_running(id) {
            return Err(busy());
        }
        let lock = self.store.lock(id).ok_or_else(busy)?;
        let mut chat = self
            .store
            .load(id)
            .ok_or_else(|| t("This chat is gone.").to_string())?;
        // Whoever was writing it isn't: the right to is here.
        chat.settle_abandoned();
        Ok((chat, lock))
    }

    pub fn stop(&mut self, id: Uuid) {
        if let Some(running) = self.running.get(&id) {
            running.stop.store(true, Ordering::SeqCst);
        }
    }

    pub fn rename(&mut self, id: Uuid, title: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            return Ok(());
        }
        if self.is_running(id) {
            if let Some(chat) = self.open.get_mut(&id) {
                chat.title = title;
            }
            self.save(id);
        } else {
            let (mut chat, _lock) = self.take(id)?;
            chat.title = title;
            self.open.insert(id, chat);
            self.save(id);
        }
        cx.notify();
        Ok(())
    }

    /// Delete a chat, stopping its reply.
    pub fn delete(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.stop(id);
        self.open.remove(&id);
        self.chats.retain(|chat| chat.id != id);
        self.sort();
        self.stamp = self.store.delete(id);
        cx.notify();
    }

    /// Save an opened chat, and keep the list in step.
    fn save(&mut self, id: Uuid) {
        let Some(chat) = self.open.get(&id) else {
            return;
        };
        let saved = self.store.save(chat);
        let summary = chat.summary();
        self.chats.retain(|other| other.id != id);
        self.chats.push(summary);
        self.sort();
        self.saved(saved);
    }

    fn saved(&mut self, saved: anyhow::Result<Option<String>>) {
        match saved {
            Ok(stamp) => {
                self.stamp = stamp;
                self.save_error = None;
            }
            Err(e) => {
                log::warn!("could not save a chat: {e:#}");
                self.save_error = Some(format!("{e:#}"));
            }
        }
    }

    // --- answering ---

    /// Have the running reply of `chat` written.
    fn answer(&mut self, chat: ChatFile, lock: ChatLock, cx: &mut Context<Self>) -> Uuid {
        let id = chat.id;
        let stop = Arc::new(AtomicBool::new(false));
        self.open.insert(id, chat);
        self.running.insert(
            id,
            Running {
                stop: Arc::clone(&stop),
                trouble: None,
                _lock: lock,
            },
        );
        self.save(id);
        cx.notify();
        let (store, setup) = (self.store.clone(), read(&self.setup));
        cx.spawn(async move |this, cx| {
            let finished = write_reply(&this, id, &store, setup, &stop, cx).await;
            let _ = this.update(cx, |hub, cx| hub.finish(id, finished, cx));
        })
        .detach();
        id
    }

    /// Put what has come of a reply where it is shown.
    fn show(&mut self, id: Uuid, reply: &Reply, cx: &mut Context<Self>) {
        if let Some(running) = self.running.get_mut(&id) {
            running.trouble = match &reply.end {
                Some(End::Error(said)) => Some(said.clone()),
                _ => None,
            };
        }
        if let Some(message) = self.open.get_mut(&id).and_then(|c| c.messages.last_mut()) {
            reply.copy_to(message);
        }
        cx.notify();
    }

    fn finish(&mut self, id: Uuid, finished: Finished, cx: &mut Context<Self>) {
        let running = self.running.remove(&id);
        if let Some(chat) = self.open.get_mut(&id) {
            if let Some(message) = chat.messages.last_mut() {
                finished.reply.copy_to(message);
                message.outcome = finished.outcome;
                message.error = finished.error;
            }
            chat.end_turn(finished.reply.session, chrono::Utc::now().timestamp());
            self.save(id);
        } else {
            // Deleted meanwhile, and maybe saved once more since.
            self.stamp = self.store.delete(id);
        }
        // Only now may another window answer: the file is whole.
        drop(running);
        cx.notify();
    }
}

fn busy() -> String {
    t("This chat is being answered. Wait for the reply, or stop it.").to_string()
}

/// How a turn came out.
struct Finished {
    reply: Reply,
    outcome: Outcome,
    error: Option<String>,
}

/// Run the CLI for the running reply of a chat, showing and saving what comes.
async fn write_reply(
    hub: &WeakEntity<ChatHub>,
    id: Uuid,
    store: &ChatStore,
    setup: ChatSetup,
    stop: &Arc<AtomicBool>,
    cx: &mut AsyncApp,
) -> Finished {
    let mut may_resume = true;
    loop {
        let failed = |why: String| Finished {
            reply: Reply::default(),
            outcome: Outcome::Failed,
            error: Some(why),
        };
        let Ok(Some(chat)) = hub.read_with(cx, |hub, _| hub.open.get(&id).cloned()) else {
            return failed(String::new());
        };
        let picks = chat.picks.clone();
        let prepared = cx
            .background_spawn({
                let (store, setup) = (store.clone(), setup.clone());
                async move { prepare(&store, &chat, &setup, may_resume) }
            })
            .await;
        let (job, resumed) = match prepared {
            Ok(prepared) => prepared,
            Err(e) => return failed(format!("{e:#}")),
        };
        let lines = chat_runner::start(job, Arc::clone(stop));
        let mut reply = Reply::new(picks.web);
        let mut forbidden = None;
        let mut ended = None;
        let mut saved = Instant::now();
        while ended.is_none() {
            let mut next = lines.recv().await.ok();
            if next.is_none() {
                break;
            }
            while let Some(output) = next {
                match output {
                    Output::Line(line) if forbidden.is_none() => {
                        for event in parse_line(picks.harness, &line) {
                            if let Err(ForbiddenTool(name)) = reply.apply(event) {
                                stop.store(true, Ordering::SeqCst);
                                forbidden = Some(name);
                                break;
                            }
                        }
                    }
                    Output::Line(_) => {}
                    Output::Ended(how) => ended = Some(how),
                }
                next = lines.try_recv().ok();
            }
            if ended.is_some() {
                break;
            }
            let _ = hub.update(cx, |hub, cx| hub.show(id, &reply, cx));
            if saved.elapsed() >= SAVE_EVERY {
                saved = Instant::now();
                if let Ok(Some(chat)) = hub.read_with(cx, |hub, _| hub.open.get(&id).cloned()) {
                    let store = store.clone();
                    let result = cx.background_spawn(async move { store.save(&chat) }).await;
                    let _ = hub.update(cx, |hub, _| hub.saved(result));
                }
            }
            cx.background_executor().timer(FRAME).await;
        }
        let ended = ended.unwrap_or(Ended::Killed);
        let stopped = stop.load(Ordering::SeqCst);
        if resumed && !stopped && reply.text.is_empty() && lost(picks.harness, &reply, &ended) {
            log::info!("a chat's {} session is gone", picks.harness.label());
            may_resume = false;
            continue;
        }
        let (outcome, error) = conclude(picks.harness, &reply, &ended, stopped, forbidden);
        return Finished {
            reply,
            outcome,
            error,
        };
    }
}

fn lost(harness: Harness, reply: &Reply, ended: &Ended) -> bool {
    let said = matches!(&reply.end, Some(End::Error(said)) if harness.is_lost_session(said));
    said || matches!(ended, Ended::Exited { stderr, .. } if harness.is_lost_session(stderr))
}

/// How a turn came out, from everything its CLI did.
fn conclude(
    harness: Harness,
    reply: &Reply,
    ended: &Ended,
    stopped: bool,
    forbidden: Option<String>,
) -> (Outcome, Option<String>) {
    let failed = |why: String| (Outcome::Failed, Some(why));
    if let Some(tool) = forbidden {
        return failed(tf(
            "{harness} tried to use a tool, {tool}. Chats have no tools, so the reply was stopped.",
            &[("harness", harness.label()), ("tool", &tool)],
        ));
    }
    if stopped {
        return (Outcome::Stopped, None);
    }
    let stderr = match ended {
        Ended::NotStarted(why) => {
            return failed(tf(
                "{harness} could not be started: {error}",
                &[("harness", harness.label()), ("error", why)],
            ));
        }
        Ended::Exited { stderr, .. } => tidy(stderr),
        Ended::Killed => String::new(),
    };
    match (&reply.end, ended) {
        (Some(End::Error(said)), _) if !said.trim().is_empty() => failed(tidy(said)),
        (Some(End::Error(_)), _) if !stderr.is_empty() => failed(stderr),
        (Some(End::Done), _) | (None, Ended::Exited { ok: true, .. })
            if !reply.text.trim().is_empty() =>
        {
            (Outcome::Complete, None)
        }
        (Some(End::Done), _) => failed(t("The reply was empty.").to_string()),
        _ if !stderr.is_empty() => failed(stderr),
        _ => failed(tf(
            "{harness} ended without finishing its reply.",
            &[("harness", harness.label())],
        )),
    }
}

/// What a CLI printed, without its colors, and no longer than can be read.
fn tidy(said: &str) -> String {
    let mut out = String::new();
    let mut chars = said.chars();
    while let Some(c) = chars.next() {
        match c {
            // A color: `ESC [ … m`.
            '\u{1b}' => {
                if chars.next() == Some('[') {
                    chars.find(|c| c.is_ascii_alphabetic());
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let out = out.trim();
    let over = out.chars().count().saturating_sub(FAILURE_CHARS);
    match over {
        0 => out.to_string(),
        // Its end says what went wrong.
        over => format!("…{}", out.chars().skip(over).collect::<String>()),
    }
}

/// The CLI to run for the running reply of `chat`, and whether it resumes a
/// session.
fn prepare(
    store: &ChatStore,
    chat: &ChatFile,
    setup: &ChatSetup,
    may_resume: bool,
) -> anyhow::Result<(Job, bool)> {
    use anyhow::Context as _;
    let harness = chat.picks.harness;
    let [earlier @ .., message, _reply] = &chat.messages[..] else {
        anyhow::bail!("there is no message to answer");
    };
    let session = match chat.plan_turn() {
        TurnPlan::Resume(session)
            if may_resume
                // Pi would start a new one without a word.
                && (harness != Harness::Pi || store.has_pi_session(chat.id, &session)) =>
        {
            TurnSession::Resume(session)
        }
        _ => TurnSession::New(Uuid::new_v4()),
    };
    let sent = |message: &ChatMessage| {
        let files: Vec<(String, String)> = message
            .attachments
            .iter()
            .filter(|a| a.kind == AttachmentKind::Text)
            .filter_map(|a| {
                let path = store.attachment_path(chat.id, &a.file)?;
                Some((a.name.clone(), std::fs::read_to_string(path).ok()?))
            })
            .collect();
        with_files(&message.text, &files)
    };
    let mut prompt = sent(message);
    let mut images = Vec::new();
    for image in message
        .attachments
        .iter()
        .filter(|a| a.kind == AttachmentKind::Image)
    {
        if !harness.takes_images() {
            prompt.push_str(&format!("\n[image, not shown: {}]", image.name));
            continue;
        }
        let path = store
            .attachment_path(chat.id, &image.file)
            .context("not an attachment")?;
        images.push(ChatImage {
            data: std::fs::read(&path).with_context(|| format!("reading {}", image.name))?,
            path: path.to_string_lossy().into_owned(),
            mime: image.mime.clone(),
        });
    }
    let resumed = matches!(session, TurnSession::Resume(_));
    if !resumed {
        prompt = replay_prompt(earlier, &prompt, REPLAY_MAX_BYTES, sent);
    }
    let dir = store.run_dir()?;
    let system_prompt_file = store.write_system_prompt(chat.id, &setup.system_prompt)?;
    let command = harness.turn(&TurnRequest {
        picks: &chat.picks,
        session,
        prompt: &prompt,
        images: &images,
        system_prompt: &setup.system_prompt,
        system_prompt_file: &system_prompt_file.to_string_lossy(),
        cwd: &dir.to_string_lossy(),
        pi_sessions: &store.pi_sessions_dir(chat.id).to_string_lossy(),
    });
    let (program, env) = setup.program(harness);
    Ok((
        Job {
            program,
            env,
            command,
            dir,
            limit: None,
        },
        resumed,
    ))
}

/// Ask a CLI for its models and keep them.
fn list_models(
    store: &ChatStore,
    setup: &ChatSetup,
    harness: Harness,
) -> Result<Vec<ChatModel>, String> {
    let (program, env) = setup.program(harness);
    let output = chat_runner::output(Job {
        program,
        env,
        command: harness.list_models(),
        dir: store.run_dir().map_err(|e| format!("{e:#}"))?,
        limit: Some(LIST_LIMIT),
    })
    .map_err(|e| tidy(&e))?;
    let cache = (harness == Harness::Grok)
        .then(crate::app::home_dir)
        .flatten()
        .and_then(|home| std::fs::read_to_string(home.join(".grok/models_cache.json")).ok());
    let models = models::parse(harness, &output, cache.as_deref());
    if models.is_empty() {
        return Err(tf(
            "{harness} listed no models.",
            &[("harness", harness.label())],
        ));
    }
    if let Err(e) = store.save_models(harness, &models) {
        log::warn!("could not keep a list of models: {e:#}");
    }
    Ok(models)
}

#[cfg(test)]
#[path = "chat_hub_tests.rs"]
mod tests;
