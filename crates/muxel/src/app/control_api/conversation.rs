//! Which conversation an agent is in, as far as muxel can prove it. `status`
//! reports it as `session_id`, and a `send --session-id` types only into it.
//!
//! The id muxel stores for a pane is the last one it learned, which the agent may
//! have left since. Two agents say so when they do, if muxel runs them directly
//! on this computer: Codex names its thread in the window title, and Claude runs
//! muxel's `SessionStart` hook, whose record is a file. When Claude moves the
//! conversation to a background session, only the end of its transcript says so.
//! Those files are read off the UI thread, as late as possible. The read counts only
//! for the pane as it was then, so it's checked on the UI thread, in the update that
//! types or answers.

use super::{
    Answer, App, CtlResult, MuxelApp, TerminalSession, home_dir, is_claude_program,
    is_codex_program, passes_own_settings,
};
use crate::session_binding::{self, HandledClaudeRecord};
use gpui::{AsyncApp, WeakEntity};
use muxel_core::control::{self as ctl, AgentInfo, ErrorCode};
use muxel_core::{Instance, InstanceKind};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use uuid::Uuid;

/// What muxel holds of a pane's conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Conversation {
    /// Nothing muxel can vouch for.
    Unknown,
    /// The agent names this one now.
    Named(String),
    /// Claude's, if a [`HookRead`] bears it out.
    Hook(ClaudeHook),
}

/// The conversation a pane's Claude was in when muxel last heard from its hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClaudeHook {
    pane: Uuid,
    session_id: String,
    launch: Uuid,
    launched_at: SystemTime,
    /// The last hook record muxel took from this launch.
    handled: Option<HandledClaudeRecord>,
    transcript: Option<PathBuf>,
    /// When the pane came to the conversation, by this launch or during it.
    entered: SystemTime,
}

/// What the hook's files said for `hook`.
#[derive(Debug)]
pub(super) struct HookRead {
    hook: ClaudeHook,
    confirmed: bool,
}

impl ClaudeHook {
    /// Reads files: not for the UI thread.
    pub(super) fn read(self) -> HookRead {
        let confirmed = muxel_store::data_dir().is_some_and(|data| {
            session_binding::claude_hook_confirms(
                &data,
                self.pane,
                &self.session_id,
                self.launched_at,
                self.handled.as_ref(),
            )
            .unwrap_or_else(|error| {
                log::warn!("could not read a Claude session hook record: {error}");
                false
            }) && !self.moved(&data)
        });
        #[cfg(all(test, windows))]
        super::conversation_tests::during_read();
        HookRead {
            hook: self,
            confirmed,
        }
    }

    /// Whether Claude went on elsewhere with the conversation. The pane follows it
    /// there a little later, or not at all if another pane has the new one.
    /// If muxel can't tell, it may have.
    fn moved(&self, data: &Path) -> bool {
        let Some(transcript) = &self.transcript else {
            return true;
        };
        match session_binding::claude_went_on(data, self.pane, &self.session_id, transcript) {
            Ok(next) => next.is_some_and(|next| next.at >= self.entered),
            Err(error) => {
                log::warn!("could not read a Claude transcript: {error}");
                true
            }
        }
    }
}

impl Conversation {
    /// What has to be read before this confirms anything.
    fn hook(&self) -> Option<&ClaudeHook> {
        match self {
            Self::Hook(hook) => Some(hook),
            Self::Unknown | Self::Named(_) => None,
        }
    }

    /// The conversation the agent is confirmed to be in. A read made before the
    /// pane moved on says nothing: with `/clear` run twice, muxel can have taken
    /// the first record since, with the second waiting where the first was.
    pub(super) fn confirmed(&self, read: Option<&HookRead>) -> Option<&str> {
        match self {
            Self::Unknown => None,
            Self::Named(id) => Some(id),
            Self::Hook(now) => read
                .filter(|read| read.confirmed && read.hook == *now)
                .map(|_| now.session_id.as_str()),
        }
    }
}

/// The conversation a send was given with `--session-id`, and what Claude's hook
/// said of it as the send came in.
#[derive(Debug)]
pub(super) struct Pin {
    pub(super) session_id: String,
    pub(super) read: Option<HookRead>,
}

impl MuxelApp {
    pub(super) fn control_conversation(&self, iid: Uuid, cx: &App) -> Conversation {
        self.held_conversation(iid, cx)
            .unwrap_or(Conversation::Unknown)
    }

    fn held_conversation(&self, iid: Uuid, cx: &App) -> Option<Conversation> {
        let inst = self.workspace.instance(iid)?;
        let view = self.terminal_view(iid)?.read(cx);
        let session = view.session();
        if inst.kind != InstanceKind::Terminal
            || self.never_confirmed(inst, session).is_some()
            || view.exited()
            || view.launch_error().is_some()
        {
            return None;
        }
        let session_id = inst.session_id.clone()?;
        let program = inst.program.as_deref();
        if is_codex_program(program) {
            (session.title_in_conversation(&session_id) == Some(true))
                .then_some(Conversation::Named(session_id))
        } else if is_claude_program(program) {
            let handled = self
                .claude_hook_seen
                .get(&iid)
                .filter(|(launch, _)| *launch == session.id)
                .map(|(_, record)| record.clone());
            let cwd = inst
                .working_directory()
                .unwrap_or(&self.workspace.project(inst.project_id)?.root_path);
            let transcript = home_dir().and_then(|home| {
                let saved = inst.session_path.as_deref();
                session_binding::claude_transcript(&home, cwd, saved, &session_id)
            });
            let launched_at = session.launched_at();
            Some(Conversation::Hook(ClaudeHook {
                pane: iid,
                session_id,
                launch: session.id,
                launched_at,
                handled,
                transcript,
                entered: inst
                    .conversation_entered()
                    .map_or(launched_at, |entered| entered.max(launched_at)),
            }))
        } else {
            None
        }
    }

    /// What has to be read before a send for a conversation can be checked.
    pub(super) fn control_hook(&self, iid: Uuid, cx: &App) -> Option<ClaudeHook> {
        self.control_conversation(iid, cx).hook().cloned()
    }

    /// Check a pinned send, in the update that types.
    pub(super) fn check_pin(
        &self,
        iid: Uuid,
        pin: &Pin,
        read: Option<&HookRead>,
        cx: &App,
    ) -> CtlResult<()> {
        let now = self.control_conversation(iid, cx);
        let confirmed = now.confirmed(read);
        if confirmed.is_none() && self.titled_elsewhere(iid, &pin.session_id, cx) {
            return Err(ctl::left_conversation(&pin.session_id, None));
        }
        ctl::check_session_id(Some(&pin.session_id), confirmed)
    }

    /// Whether a Codex names another thread than `session_id`, one that muxel may
    /// not have learned of.
    fn titled_elsewhere(&self, iid: Uuid, session_id: &str, cx: &App) -> bool {
        let codex = self
            .workspace
            .instance(iid)
            .is_some_and(|inst| is_codex_program(inst.program.as_deref()));
        codex
            && self.terminal_view(iid).is_some_and(|view| {
                let session = view.read(cx).session();
                session.title_in_conversation(session_id) == Some(false)
            })
    }

    /// Refuse a pinned send that would wait for ever to be confirmed.
    pub(super) fn check_pin_supported(
        &self,
        iid: Uuid,
        session: &Arc<TerminalSession>,
    ) -> CtlResult<()> {
        let never = self
            .workspace
            .instance(iid)
            .and_then(|inst| self.never_confirmed(inst, session));
        let Some((reason, why)) = never else {
            return Ok(());
        };
        Err(ctl::Error::new(
            ErrorCode::ParameterUnsupported,
            format!(
                "--session-id can't be used with this agent: {why}. Send without it, or don't send"
            ),
        )
        .with_reason(reason))
    }

    /// Why muxel can never confirm the conversation of a pane launched as this one
    /// was: a `reason`, and the same in words.
    fn never_confirmed(
        &self,
        inst: &Instance,
        session: &TerminalSession,
    ) -> Option<(&'static str, &'static str)> {
        let program = inst.program.as_deref();
        let claude = is_claude_program(program);
        let remote = self
            .workspace
            .project(inst.project_id)
            .is_none_or(|project| project.remote.is_some());
        if remote {
            Some((
                "remote_project",
                "muxel can't see an agent on another host change conversation",
            ))
        } else if inst.tmux_session.is_some() || session.delivers_through_tmux() {
            Some((
                "tmux_delivery",
                "it's kept in tmux, which takes the text after muxel's last check",
            ))
        } else if inst.literal_argv || !(claude || is_codex_program(program)) {
            Some((
                "unsupported_agent",
                "only a Claude or Codex started from a preset tells muxel which conversation it's in",
            ))
        } else if claude && passes_own_settings(&inst.args) {
            Some((
                "own_settings",
                "it was given its own --settings, so it doesn't run the hook that tells muxel which conversation it's in",
            ))
        } else {
            None
        }
    }

    /// What muxel holds of each agent's conversation as `agents` is made.
    pub(super) fn conversations(&self, agents: &[AgentInfo], cx: &App) -> Conversations {
        Conversations(
            agents
                .iter()
                .map(|agent| self.control_conversation(agent.uuid, cx))
                .collect(),
        )
    }

    /// The answer `sessions` holds, each agent with the `session_id` it's
    /// confirmed in now, if that's also the conversation the rest of the answer is
    /// about: a script pins its next send to the one beside the text it read. An
    /// agent gets one only beside its current `launch_id`: without that it isn't
    /// running, and no send reaches it.
    pub(in crate::app) fn answer_sessions(&self, sessions: Sessions, cx: &App) -> Value {
        let Sessions {
            mut agents,
            conversations,
            reads,
            reply,
        } = sessions;
        for ((agent, then), read) in agents.iter_mut().zip(conversations.0).zip(reads) {
            let launch = self
                .terminal_view(agent.uuid)
                .map(|view| view.read(cx).session().id);
            let now = self.control_conversation(agent.uuid, cx);
            if agent.launch_id.is_some() && agent.launch_id == launch && now == then {
                agent.session_id = now.confirmed(read.as_ref()).map(str::to_string);
            }
        }
        reply(agents)
    }

    /// Answer with `reply(agents)`, each with the `session_id` it's confirmed in.
    pub(super) fn answer_with_sessions(
        &self,
        agents: Vec<AgentInfo>,
        cx: &App,
        reply: impl FnOnce(Vec<AgentInfo>) -> Value + Send + 'static,
    ) -> Answer {
        let conversations = self.conversations(&agents, cx);
        if conversations.0.iter().all(|held| held.hook().is_none()) {
            // Nothing to read, so nothing to leave the UI thread for.
            return Answer::Now(Ok(
                self.answer_sessions(Sessions::read(agents, conversations, reply), cx)
            ));
        }
        Answer::Sessions(Box::new(move || {
            Sessions::read(agents, conversations, reply)
        }))
    }
}

/// How often a pinned send reads a Claude's hook files before it gives up on a
/// pane that keeps moving on meanwhile. One new reading is enough unless Claude
/// changes conversation again just then.
const HOOK_READS: usize = 3;

/// What a pinned send to `iid` goes by: nothing unless it's a Claude, and nothing
/// for one that moved on during each read.
pub(super) async fn read_hook(
    app: &WeakEntity<MuxelApp>,
    iid: Uuid,
    cx: &mut AsyncApp,
) -> Option<HookRead> {
    let mut hook = app
        .read_with(cx, |app, cx| app.control_hook(iid, cx))
        .ok()??;
    for _ in 0..HOOK_READS {
        let read = cx
            .background_executor()
            .spawn(async move { hook.read() })
            .await;
        hook = app
            .read_with(cx, |app, cx| app.control_hook(iid, cx))
            .ok()??;
        if hook == read.hook {
            return Some(read);
        }
    }
    None
}

/// What muxel held of each conversation in a list of agents.
pub(super) struct Conversations(Vec<Conversation>);

/// An answer about `agents`, once their Claudes' hooks have been read.
pub(in crate::app) struct Sessions {
    agents: Vec<AgentInfo>,
    conversations: Conversations,
    reads: Vec<Option<HookRead>>,
    reply: Box<dyn FnOnce(Vec<AgentInfo>) -> Value + Send>,
}

impl Sessions {
    /// Reads files: not for the UI thread if any agent is a Claude muxel can
    /// confirm.
    pub(super) fn read(
        agents: Vec<AgentInfo>,
        conversations: Conversations,
        reply: impl FnOnce(Vec<AgentInfo>) -> Value + Send + 'static,
    ) -> Self {
        let reads = conversations
            .0
            .iter()
            .map(|held| held.hook().cloned().map(ClaudeHook::read))
            .collect();
        Self {
            agents,
            conversations,
            reads,
            reply: Box::new(reply),
        }
    }
}
