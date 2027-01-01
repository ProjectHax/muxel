//! Agent presets and system-prompt injection.
//!
//! A [`AgentPreset`] is a template for launching an agent (Claude, opencode, a
//! plain shell, …). [`resolve_launch`] turns an [`Instance`] into the concrete
//! program/args plus any text to type in at startup, applying the configured
//! [`InjectionMode`] for the system prompt.

use crate::Instance;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

mod claude_sessions;
mod codex_sessions;
pub use claude_sessions::{
    ClaudeSession, ClaudeSessionRequest, discover_claude_sessions, stored_claude_session_path,
};
pub use codex_sessions::{
    CodexHintMiss, CodexLaunchRollout, CodexResumePath, CodexSession, CodexSessionNames,
    codex_latest_sessions, codex_resume_path, codex_rollout_by_walk, codex_rollout_identity,
    codex_session_from_hint,
};

#[cfg(test)]
mod codex_lookup_tests;

/// What a preset opens: a terminal agent or a web-browser pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum PresetKind {
    /// A terminal running an agent/shell (`program`, `args`, … apply).
    #[default]
    Terminal,
    /// A web-browser pane that opens `url` (the terminal fields are unused).
    Browser,
}

/// How an instance's system prompt is delivered to the agent.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum InjectionMode {
    /// Don't inject a system prompt.
    #[default]
    None,
    /// Pass it as a CLI flag, e.g. `claude --append-system-prompt <prompt>`.
    CliFlag { flag: String },
    /// Type it into the terminal and press Enter shortly after the agent starts.
    TypeIn,
    /// Add context through Muse's SessionStart hook, without a user turn.
    SessionHook,
}

/// An environment variable applied to an agent's process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EnvVar {
    pub key: String,
    pub value: String,
}

fn default_model_flag() -> Option<String> {
    Some("--model".to_string())
}

/// A launch template for an agent. Editable + persisted; `compose_args` turns
/// the structured fields (model/effort/extra) into a concrete argument list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AgentPreset {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub name: String,
    /// Program to run; `None` = the user's default shell.
    #[serde(default)]
    pub program: Option<String>,
    /// Model name, passed via `model_flag` when both are set.
    #[serde(default)]
    pub model: Option<String>,
    /// Flag used to pass the model (e.g. `--model`).
    #[serde(default)]
    pub model_flag: Option<String>,
    /// Reasoning-effort value, passed via `effort_flag` when both are set.
    #[serde(default)]
    pub effort: Option<String>,
    /// Flag used to pass the effort (tool-specific; often unset).
    #[serde(default)]
    pub effort_flag: Option<String>,
    /// Extra arguments appended after model/effort.
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub injection: InjectionMode,
    /// Environment variables to set for the process.
    #[serde(default)]
    pub env: Vec<EnvVar>,
    /// Override on-screen markers that mean the agent is actively working (its
    /// spinner). Empty → use the built-in defaults for the program, else the
    /// output-activity heuristic.
    #[serde(default)]
    pub working_markers: Vec<String>,
    /// Override on-screen markers that mean the agent is blocked on the user (a
    /// permission/approval prompt). Empty → built-in defaults, else none.
    #[serde(default)]
    pub blocked_markers: Vec<String>,
    /// Fixed delay (ms) after the agent first produces output before runner
    /// automation types into it — for agents that keep loading after their first
    /// draw (e.g. opencode). 0 = auto: wait until output goes quiet instead.
    #[serde(default)]
    pub startup_delay_ms: u32,
    /// Forward macOS Cmd+A and Cmd+C to agents that bind Shift+F1 and Ctrl+Insert.
    #[serde(default)]
    pub forward_macos_agent_edit_keys: bool,
    /// CLI flag that starts a conversation with a chosen session ID (e.g. Claude's
    /// `--session-id <uuid>`). When set with [`Self::resume_flag`], muxel mints a
    /// stable id per pane and passes it on first launch. When `None` but
    /// `resume_flag` is set (e.g. Codex), the agent mints its own id and muxel
    /// captures it from disk before the next resume. `None` + no `resume_flag`
    /// = no resume support.
    #[serde(default)]
    pub session_id_flag: Option<String>,
    /// CLI flag or subcommand that resumes a conversation by session ID (e.g.
    /// Claude's `--resume`, Codex's `resume`). Required for resume support.
    #[serde(default)]
    pub resume_flag: Option<String>,
    /// Whether this preset opens a terminal agent or a browser pane.
    #[serde(default)]
    pub kind: PresetKind,
    /// Homepage for a `Browser`-kind preset (ignored for terminals).
    #[serde(default)]
    pub url: String,
}

impl AgentPreset {
    /// The default-shell preset: `program: None` flows through
    /// [`CommandSpec::shell`], the OS default shell. Named "PowerShell" on Windows
    /// (where that's the default), "Shell" elsewhere.
    pub fn shell() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: if cfg!(windows) { "PowerShell" } else { "Shell" }.to_string(),
            program: None,
            model: None,
            model_flag: None,
            effort: None,
            effort_flag: None,
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::None,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    /// The Windows `cmd.exe` shell, offered alongside PowerShell. Runs `cmd.exe`
    /// explicitly (PowerShell is the `program: None` default). Only seeded on
    /// Windows (see [`AgentPreset::defaults`]).
    pub fn cmd() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Cmd".to_string(),
            program: Some("cmd.exe".to_string()),
            model: None,
            model_flag: None,
            effort: None,
            effort_flag: None,
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::None,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    /// Git for Windows' bash, offered alongside PowerShell and cmd. Only seeded
    /// on Windows (see [`AgentPreset::defaults`]).
    ///
    /// `-i -l` matches what Windows Terminal and VS Code launch: the login shell
    /// is what sets up the MSYS `PATH`, so without `-l` the pane starts without
    /// the Unix tools that are the reason to use Git Bash at all. `CHERE_INVOKING`
    /// is what keeps the pane in its project — Git Bash's `/etc/profile` `cd`s to
    /// `$HOME` on every login shell unless it is set, which would drop every pane
    /// out of the worktree muxel just opened it in.
    pub fn git_bash() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Git Bash".to_string(),
            program: Some(git_bash_program()),
            model: None,
            model_flag: None,
            effort: None,
            effort_flag: None,
            args: vec!["-i".to_string(), "-l".to_string()],
            system_prompt: None,
            injection: InjectionMode::None,
            env: vec![EnvVar {
                key: "CHERE_INVOKING".to_string(),
                value: "1".to_string(),
            }],
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    pub fn claude() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Claude".to_string(),
            program: Some("claude".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: Some("--effort".to_string()),
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::CliFlag {
                flag: "--append-system-prompt".to_string(),
            },
            env: Vec::new(),
            // Claude prints "esc to interrupt" on its status line for the whole
            // duration of a turn, so it's a reliable "working" signal — far more so
            // than the output-activity timer, which the long "Computing…" phase
            // (quiet output / a stalled spinner) trips into a false "idle".
            working_markers: vec!["esc to interrupt".to_string()],
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: Some("--session-id".to_string()),
            resume_flag: Some("--resume".to_string()),
        }
    }

    pub fn opencode() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "opencode".to_string(),
            program: Some("opencode".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: None,
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::TypeIn,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            // opencode keeps loading well after its first draw; wait before typing.
            startup_delay_ms: 6000,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    /// The built-in presets, in display order.
    pub fn hermes() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Hermes".to_string(),
            program: Some("hermes".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: None,
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::TypeIn,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    pub fn ollama() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Ollama".to_string(),
            program: Some("ollama".to_string()),
            model: None,
            model_flag: None,
            effort: None,
            effort_flag: None,
            // `ollama run <model>` — change the model in the preset's args.
            args: vec!["run".to_string(), "llama3.2".to_string()],
            system_prompt: None,
            injection: InjectionMode::TypeIn,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    /// Run a coding agent backed by an Ollama model via `ollama launch <agent>
    /// --model <model>` (e.g. `ollama launch opencode --model glm-5.2:cloud`). The
    /// whole launch line lives in `args` because the `--model` flag has to follow
    /// the `launch` subcommand and its agent — change the agent or model there.
    /// Markers default to opencode's TUI (the seeded agent); adjust them if you
    /// point it at a different agent.
    pub fn ollama_code() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Ollama Code".to_string(),
            program: Some("ollama".to_string()),
            model: None,
            model_flag: None,
            effort: None,
            effort_flag: None,
            args: vec![
                "launch".to_string(),
                "opencode".to_string(),
                "--model".to_string(),
                "glm-5.2:cloud".to_string(),
            ],
            system_prompt: None,
            injection: InjectionMode::TypeIn,
            env: Vec::new(),
            working_markers: vec!["esc interrupt".to_string()],
            blocked_markers: vec!["Permission required".to_string()],
            // The launched agent (opencode) keeps loading after its first draw, on
            // top of ollama's own connect — wait before any runner types into it.
            startup_delay_ms: 6000,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    pub fn pi() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Pi".to_string(),
            program: Some("pi".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: None,
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::TypeIn,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    /// Oh My Pi (`omp`), a fork of pi.
    ///
    /// Its `--session-id` names a new conversation, and `--resume` reopens it.
    /// omp writes nothing to disk until the first message, so muxel checks for
    /// the saved file before resuming (see [`crate::omp`]).
    pub fn omp() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Oh My Pi".to_string(),
            program: Some("omp".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: Some("--thinking".to_string()),
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::CliFlag {
                flag: "--append-system-prompt".to_string(),
            },
            env: Vec::new(),
            // omp's spinner animates while it works, it goes silent when idle,
            // and it rings the bell at the end of a turn. Output activity
            // reads it reliably, so no screen markers are needed.
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: Some("--session-id".to_string()),
            resume_flag: Some("--resume".to_string()),
        }
    }

    /// Sourcegraph's Amp (https://ampcode.com) — the `amp` CLI.
    pub fn amp() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Amp".to_string(),
            program: Some("amp".to_string()),
            model: None,
            model_flag: None,
            effort: None,
            effort_flag: None,
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::TypeIn,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    /// xAI's Grok CLI (https://x.ai/cli) — the `grok` command.
    ///
    /// Grok speaks the same session flags as Claude (`--session-id` / `--resume`),
    /// so panes reopen their prior conversation after a muxel restart.
    pub fn grok() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Grok".to_string(),
            program: Some("grok".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: None,
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::CliFlag {
                flag: "--rules".to_string(),
            },
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            // Grok's welcome screen animates its logo for as long as it is shown,
            // so its output never goes quiet and the auto wait would sit out its
            // full cap before a runner typed anything. Its prompt is ready about a
            // second and a half after the first draw.
            startup_delay_ms: 3000,
            forward_macos_agent_edit_keys: false,
            session_id_flag: Some("--session-id".to_string()),
            resume_flag: Some("--resume".to_string()),
        }
    }

    /// OpenAI's Codex CLI (`codex`). Codex mints its own session UUID (no
    /// `--session-id` on create); resume is the subcommand `codex resume <id>`.
    /// muxel captures the real id from `~/.codex/sessions` before restarting.
    pub fn codex() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Codex".to_string(),
            program: Some("codex".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: Some("--config=model_reasoning_effort={}".to_string()),
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::TypeIn,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            // Agent-owned id: leave session_id_flag unset; resume is a subcommand.
            session_id_flag: None,
            resume_flag: Some("resume".to_string()),
        }
    }

    /// Meta's Muse Code CLI (https://dev.meta.ai/docs/muse-code).
    pub fn muse() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Muse Code".to_string(),
            program: Some("muse".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: Some("--reasoning-effort".to_string()),
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::SessionHook,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: Some("resume".to_string()),
        }
    }

    /// Google's Antigravity CLI (https://antigravity.google/docs/cli/reference) —
    /// the `agy` command.
    pub fn agy() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Antigravity".to_string(),
            program: Some("agy".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: Some("--effort".to_string()),
            args: Vec::new(),
            system_prompt: None,
            // No verified hidden instruction transport; never type into a live prompt.
            injection: InjectionMode::None,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            // `effective_resume_flag` also supports existing saved presets.
            session_id_flag: None,
            resume_flag: None,
        }
    }

    /// Google's Gemini CLI (https://github.com/google-gemini/gemini-cli) —
    /// the `gemini` command.
    pub fn gemini() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Terminal,
            url: String::new(),
            name: "Gemini CLI".to_string(),
            program: Some("gemini".to_string()),
            model: None,
            model_flag: default_model_flag(),
            effort: None,
            effort_flag: None,
            args: Vec::new(),
            system_prompt: None,
            // No verified hidden instruction transport; never type into a live prompt.
            injection: InjectionMode::None,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            // gemini can resume via `--resume <id|latest>`, but muxel does not capture its id.
            session_id_flag: None,
            resume_flag: None,
        }
    }

    /// A built-in web-browser preset. Picked like an agent; opens a browser pane
    /// (embedded on macOS/Windows, a separate window on Linux) at `url`.
    pub fn browser() -> Self {
        Self {
            id: Uuid::new_v4(),
            kind: PresetKind::Browser,
            url: "https://duckduckgo.com".to_string(),
            name: "Browser".to_string(),
            program: None,
            model: None,
            model_flag: None,
            effort: None,
            effort_flag: None,
            args: Vec::new(),
            system_prompt: None,
            injection: InjectionMode::None,
            env: Vec::new(),
            working_markers: Vec::new(),
            blocked_markers: Vec::new(),
            startup_delay_ms: 0,
            forward_macos_agent_edit_keys: false,
            session_id_flag: None,
            resume_flag: None,
        }
    }

    pub fn defaults() -> Vec<AgentPreset> {
        let mut presets = vec![Self::shell()];
        // On Windows, offer cmd.exe and Git Bash alongside the PowerShell default.
        #[cfg(windows)]
        {
            presets.push(Self::cmd());
            presets.push(Self::git_bash());
        }
        presets.extend(Self::builtin_agents());
        presets.push(Self::browser());
        presets
    }

    /// The built-in agent presets: every default terminal preset that runs an
    /// agent rather than a shell. Their programs are the agent providers muxel
    /// knows (see [`is_known_agent_program`]).
    pub fn builtin_agents() -> [AgentPreset; 13] {
        [
            Self::claude(),
            Self::opencode(),
            Self::amp(),
            Self::grok(),
            Self::codex(),
            Self::muse(),
            Self::agy(),
            Self::gemini(),
            Self::hermes(),
            Self::ollama(),
            Self::ollama_code(),
            Self::pi(),
            Self::omp(),
        ]
    }

    /// A default shell gets only extra args. For a program, prepend model and
    /// effort. A flag containing `{}` takes the value inline. Other flags are
    /// followed by a separate value.
    pub fn compose_args(&self) -> Vec<String> {
        if self.program.is_none() {
            return self.args.clone();
        }
        let mut args = self.model_effort_args();
        args.extend_from_slice(&self.args);
        args
    }

    pub(super) fn model_effort_args(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (flag, value) in [
            (&self.model_flag, &self.model),
            (&self.effort_flag, &self.effort),
        ] {
            if let (Some(flag), Some(value)) = (
                flag.as_ref().filter(|flag| !flag.trim().is_empty()),
                value.as_ref().filter(|value| !value.is_empty()),
            ) {
                if flag.contains("{}") {
                    out.push(flag.replace("{}", value));
                } else {
                    out.push(flag.clone());
                    out.push(value.clone());
                }
            }
        }
        out
    }

    /// A copy of this preset with the given model and/or effort set, for a
    /// launch that overrides what the preset configures. Each value is checked
    /// with [`launch_value_ok`], then needs a program to receive it and its flag
    /// filled in and not already spelled out in Extra args. Model is checked
    /// before Effort. With both `None` the copy is identical.
    pub fn with_launch_overrides(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<AgentPreset, OverrideError> {
        let mut preset = self.clone();
        for (param, value, flag, target) in [
            (
                LaunchParam::Model,
                model,
                &self.model_flag,
                &mut preset.model,
            ),
            (
                LaunchParam::Effort,
                effort,
                &self.effort_flag,
                &mut preset.effort,
            ),
        ] {
            let Some(value) = value else { continue };
            if !launch_value_ok(value) {
                return Err(OverrideError::BadValue(param));
            }
            if self.program.is_none() {
                return Err(OverrideError::NoProgram(param));
            }
            let flag = flag.as_deref().filter(|flag| !flag.trim().is_empty());
            if flag.is_none_or(|flag| parameter_in_args(&self.args, flag)) {
                return Err(OverrideError::NoFlag(param));
            }
            *target = Some(value.to_string());
        }
        Ok(preset)
    }

    /// Muse presets saved by v18 predate capture support. Detect the capability
    /// without replaying settings migrations or rewriting users' presets.
    pub fn effective_resume_flag(&self) -> Option<&str> {
        self.resume_flag
            .as_deref()
            .or_else(|| crate::muse::is_program(self.program.as_deref()).then_some("resume"))
            .or_else(|| {
                self.builtin_antigravity_resume()
                    .then_some("--conversation")
            })
    }

    /// Explicit conversation flags belong to the preset's own launch policy.
    pub fn builtin_antigravity_resume(&self) -> bool {
        cfg!(windows)
            && is_antigravity_program(self.program.as_deref())
            && self.session_id_flag.is_none()
            && self.resume_flag.is_none()
            && !antigravity_has_conversation_arg(&self.args)
    }

    pub fn builtin_antigravity_resume_for(&self, instance: &Instance) -> bool {
        self.builtin_antigravity_resume()
            && is_antigravity_program(instance.program.as_deref())
            && !instance.literal_argv
            && !instance.use_tmux
            && instance.tmux_session.is_none()
            && !antigravity_has_conversation_arg(&instance.args)
    }
}

/// A preset parameter a launch can override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchParam {
    Model,
    Effort,
}

impl LaunchParam {
    pub fn label(self) -> &'static str {
        match self {
            LaunchParam::Model => "Model",
            LaunchParam::Effort => "Effort",
        }
    }
}

/// Why [`AgentPreset::with_launch_overrides`] refused an override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverrideError {
    /// The value isn't acceptable to [`launch_value_ok`].
    BadValue(LaunchParam),
    /// The preset has no program (the default shell) to receive the value.
    NoProgram(LaunchParam),
    /// The preset's flag for this parameter is blank, or already in Extra args.
    NoFlag(LaunchParam),
}

/// Whether `value` may be passed as a model or effort: 1 to 64 bytes from
/// `[A-Za-z0-9._:/@+-]`, without a leading `-` so it can't read as another flag.
pub fn launch_value_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b))
}

pub(crate) fn parameter_in_args(args: &[String], flag: &str) -> bool {
    fn config_value(arg: &str) -> Option<&str> {
        arg.strip_prefix("--config=")
            .or_else(|| arg.strip_prefix("--config "))
            .or_else(|| arg.strip_prefix("-c"))
            .map(str::trim_start)
    }
    if let Some(key) =
        config_value(flag).and_then(|value| value.split_once('=').map(|(key, _)| key))
    {
        return args.iter().enumerate().any(|(index, arg)| {
            let value = if arg == "-c" || arg == "--config" {
                args.get(index + 1).map(String::as_str)
            } else {
                config_value(arg)
            };
            value
                .and_then(|value| value.split_once('='))
                .is_some_and(|(existing, _)| existing.trim() == key)
        });
    }
    let matches = |arg: &str| {
        if let Some((prefix, suffix)) = flag.split_once("{}") {
            (arg.starts_with(prefix) && arg.ends_with(suffix))
                || prefix.strip_suffix('=').is_some_and(|flag| arg == flag)
        } else {
            arg == flag
                || arg
                    .strip_prefix(flag)
                    .is_some_and(|tail| tail.starts_with('='))
        }
    };
    args.iter().enumerate().any(|(index, arg)| {
        matches(arg)
            || flag.contains(' ')
                && args
                    .get(index + 1)
                    .is_some_and(|next| matches(&format!("{arg} {next}")))
    })
}

pub fn is_antigravity_program(program: Option<&str>) -> bool {
    matches!(
        program.and_then(program_stem).as_deref(),
        Some("agy" | "antigravity")
    )
}

/// Whether `program` is an agent with a verified prompt-delivery protocol:
/// Claude, Codex, Grok or Antigravity. Matched on the executable's basename like
/// [`is_known_agent_program`], and the same rule as the terminal's title
/// provider. Anything else (including other known agents) is not.
pub fn has_verified_startup(program: Option<&str>) -> bool {
    matches!(
        program.and_then(program_stem).as_deref(),
        Some("claude" | "codex" | "grok" | "agy" | "antigravity")
    )
}

pub fn antigravity_has_conversation_arg(args: &[String]) -> bool {
    args.iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| {
            matches!(
                arg.split('=').next(),
                Some("--conversation" | "--continue" | "-c")
            )
        })
}

pub(super) fn program_stem(program: &str) -> Option<String> {
    let program = program.trim();
    let leaf = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let stem = [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|suffix| leaf.strip_suffix(suffix))
        .unwrap_or(&leaf);
    (!stem.is_empty()).then(|| stem.to_string())
}

/// Whether `program` runs one of muxel's built-in agent providers — the program
/// of a [`AgentPreset::builtin_agents`] preset — matched on the executable's
/// basename, ignoring its directory, case and a trailing `.exe`, `.cmd` or
/// `.bat` (npm's Windows shims, which a bare name already reaches through
/// `PATH`). Anything else (`ssh`, `wsl.exe`, `python`, a wrapper script with its
/// own name, a shell) is not, even if a user preset runs it.
pub fn is_known_agent_program(program: Option<&str>) -> bool {
    let Some(name) = program.and_then(program_stem) else {
        return false;
    };
    AgentPreset::builtin_agents()
        .iter()
        .filter_map(|preset| preset.program.as_deref().and_then(program_stem))
        .any(|known| known == name)
}

/// Whether launching `program` runs a known agent provider
/// ([`is_known_agent_program`]) from a place its caller can't choose: an
/// absolute path, or a bare name that `path` (a `PATH` value) resolves through
/// absolute entries only. A relative path, or a relative or empty `PATH` entry
/// reached before the match, resolves against a working directory — for
/// outside creation, the caller's `--cwd` — so it doesn't count. `found` says
/// whether a launchable file is at a candidate path (with Windows' extensions).
pub fn launches_known_agent(
    program: Option<&str>,
    path: Option<&std::ffi::OsStr>,
    found: impl Fn(&Path) -> bool,
) -> bool {
    let Some(program) = program.map(str::trim).filter(|p| !p.is_empty()) else {
        return false;
    };
    if !is_known_agent_program(Some(program)) {
        return false;
    }
    if program.contains(['/', '\\']) {
        return Path::new(program).is_absolute();
    }
    let Some(path) = path else {
        return false;
    };
    for dir in std::env::split_paths(path) {
        if !dir.is_absolute() {
            return false;
        }
        if found(&dir.join(program)) {
            return true;
        }
    }
    false
}

/// Concrete launch parameters resolved from an instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLaunch {
    /// Program to run; `None` = default shell.
    pub program: Option<String>,
    pub args: Vec<String>,
    /// Text to type into the terminal once the agent is ready (TypeIn injection).
    pub startup_input: Option<String>,
    /// Invocation-only context supplied by a provider SessionStart hook.
    pub session_context: Option<String>,
    /// Number of Shift+Tab presses to send before typing (runner "auto mode").
    pub auto_mode_presses: u8,
    /// Press Enter to submit after typing `startup_input`.
    pub submit: bool,
    /// Environment variables to set for the process.
    pub env: Vec<(String, String)>,
}

/// Resolve an instance into program/args (+ any startup input + env), applying
/// its system-prompt injection mode.
pub fn resolve_launch(instance: &Instance) -> ResolvedLaunch {
    resolve_launch_for_session(instance, false)
}

/// Resolve a launch while respecting whether it resumes an existing conversation.
///
/// Type-in injection is a real user turn. It belongs only to a new conversation;
/// submitting it again on process restart mutates the resumed transcript. CLI
/// flags remain launch configuration and may need to be applied on every process.
pub fn resolve_launch_for_session(instance: &Instance, resuming: bool) -> ResolvedLaunch {
    if instance.literal_argv {
        return ResolvedLaunch {
            program: instance.program.clone(),
            args: instance.args.clone(),
            startup_input: None,
            session_context: None,
            auto_mode_presses: 0,
            submit: false,
            env: instance
                .env
                .iter()
                .map(|e| (e.key.clone(), e.value.clone()))
                .collect(),
        };
    }
    let mut args = instance.args.clone();
    let mut startup_input = None;
    let mut session_context = None;

    if let Some(prompt) = instance.system_prompt.as_ref().filter(|p| !p.is_empty()) {
        if instance.control_prompt {
            if !resuming && instance.auto_submit {
                startup_input = Some(prompt.clone());
            }
        } else {
            match &instance.injection {
                InjectionMode::CliFlag { flag } => {
                    args.push(flag.clone());
                    args.push(prompt.split_whitespace().collect::<Vec<_>>().join(" "));
                }
                InjectionMode::TypeIn if !resuming => {
                    // A raw newline is Enter in TUIs without bracketed-paste mode.
                    // Keep the instruction bundle to one startup turn everywhere.
                    // Consumed ctl tasks leave no text, including automatically
                    // assembled instructions, in a later conversation's input.
                    startup_input = Some(prompt.split_whitespace().collect::<Vec<_>>().join(" "));
                }
                InjectionMode::TypeIn => {}
                InjectionMode::None => {}
                InjectionMode::SessionHook
                    if crate::muse::is_program(instance.program.as_deref()) =>
                {
                    session_context = Some(prompt.clone());
                }
                InjectionMode::SessionHook => {}
            }
        }
    }

    if instance.program.as_deref().is_some_and(is_codex_program) {
        args.push("--config".to_string());
        args.push(codex_terminal_title_override().to_string());
    }

    let submit = instance.auto_submit && (!instance.control_prompt || startup_input.is_some());
    ResolvedLaunch {
        program: instance.program.clone(),
        args,
        startup_input,
        session_context,
        auto_mode_presses: instance.auto_mode_presses,
        submit,
        env: instance
            .env
            .iter()
            .map(|e| (e.key.clone(), e.value.clone()))
            .collect(),
    }
}

/// The CLI arguments to start or resume a session for a resume-capable agent.
///
/// Resume support requires [`AgentPreset::resume_flag`]. Two shapes:
///
/// - **Host-minted** (`session_id_flag` set, e.g. Claude): first launch returns
///   `[session_id_flag, id]`; later launches return `[resume_flag, id]`.
/// - **Agent-minted** (`session_id_flag` unset, e.g. Codex): first launch returns
///   `None` (bare start — the agent creates its own id); later launches return
///   `[resume_flag, id]` once the caller has captured the real id.
///
/// Keying off `session_started` rather than probing the agent's on-disk session
/// avoids a flush race for host-minted agents. When a session was genuinely
/// deleted, the caller probes the disk and restarts cleanly.
pub fn session_resume_args(preset: &AgentPreset, instance: &Instance) -> Option<Vec<String>> {
    if instance.literal_argv {
        return None;
    }
    if crate::muse::is_program(instance.program.as_deref())
        && instance.args.iter().any(|arg| arg == "--no-session-log")
    {
        return None;
    }
    let resume_flag = preset.effective_resume_flag()?;
    if preset.builtin_antigravity_resume() {
        let uuid = Uuid::parse_str(instance.session_id.as_deref()?).ok()?;
        let path = instance.session_path.as_deref()?;
        if !preset.builtin_antigravity_resume_for(instance)
            || !path.ends_with(
                Path::new(".gemini/antigravity-cli/conversations").join(format!("{uuid}.db")),
            )
        {
            return None;
        }
    }
    if instance.session_started {
        let id = instance.session_id.as_deref()?;
        return Some(vec![resume_flag.to_string(), id.to_string()]);
    }
    // First launch: only host-minted agents pass an id flag.
    let id_flag = preset.session_id_flag.as_deref()?;
    let id = instance.session_id.as_deref()?;
    Some(vec![id_flag.to_string(), id.to_string()])
}

#[cfg(all(test, windows))]
#[test]
fn antigravity_resume_requires_an_observed_conversation() {
    let preset = AgentPreset::agy();
    let mut pane = Instance::from_preset(Uuid::new_v4(), &preset);
    let id = "3294a881-6a79-4595-902f-4d26da32b718";
    pane.session_started = true;
    pane.session_id = Some(id.into());
    assert_eq!(session_resume_args(&preset, &pane), None);

    pane.session_path =
        Some(Path::new("profile/.gemini/antigravity-cli/conversations").join(format!("{id}.db")));
    assert_eq!(
        session_resume_args(&preset, &pane),
        Some(vec!["--conversation".into(), id.into()])
    );

    pane.args.push("--continue".into());
    assert_eq!(session_resume_args(&preset, &pane), None);
    pane.args.clear();
    pane.session_path = Some(Path::new("unverified").join("another.db"));
    assert_eq!(session_resume_args(&preset, &pane), None);
}

#[cfg(test)]
#[test]
fn antigravity_custom_flags_keep_the_preset_launch_policy() {
    let mut preset = AgentPreset::agy();
    preset.session_id_flag = Some("--new-id".into());
    preset.resume_flag = Some("--reopen".into());
    let mut pane = Instance::from_preset(Uuid::new_v4(), &preset);
    pane.use_tmux = true;
    pane.session_id = Some("configured-id".into());
    assert_eq!(
        session_resume_args(&preset, &pane).unwrap(),
        ["--new-id", "configured-id"]
    );
    pane.session_started = true;
    assert_eq!(
        session_resume_args(&preset, &pane).unwrap(),
        ["--reopen", "configured-id"]
    );
}

/// Path to Claude's on-disk session transcript for an agent running in `cwd`:
/// `<home>/.claude/projects/<slug>/<session_id>.jsonl`, where `slug` is `cwd` with
/// every non-ASCII-alphanumeric character replaced by `-` — Claude's project-dir
/// encoding (e.g. `/home/u/Proj` → `-home-u-Proj`, `/home/u/.local` →
/// `-home-u--local`). Pure path-building; use [`find_claude_session_path`] when
/// deciding whether a durable session UUID still exists after a cwd change.
pub fn claude_session_path(home: &Path, cwd: &Path, session_id: &str) -> PathBuf {
    let slug = claude_project_slug(cwd);
    home.join(".claude")
        .join("projects")
        .join(slug)
        .join(format!("{session_id}.jsonl"))
}

/// Claude's encoding of a working directory as a project-store directory name:
/// every character that is not ASCII alphanumeric becomes `-`. The one definition
/// of it — [`claude_session_path`] and `import::claude_project_dir` both build on
/// this rather than repeating it, because a second copy that drifted would aim a
/// resume at a directory Claude never wrote.
pub(crate) fn claude_project_slug(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Find Claude's transcript by its durable session UUID, preferring the pane's
/// configured cwd but allowing Claude's `/cd` and worktree flows to have moved
/// the conversation into another project directory.
///
/// A failed scan is distinct from a confirmed miss: callers deciding whether to
/// discard a saved resume id must preserve it on I/O errors.
pub fn find_claude_session_path(
    home: &Path,
    preferred_cwd: Option<&Path>,
    session_id: &str,
) -> std::io::Result<Option<PathBuf>> {
    let Ok(session_id) = Uuid::parse_str(session_id) else {
        return Ok(None);
    };
    if let Some(cwd) = preferred_cwd {
        let preferred = claude_session_path(home, cwd, &session_id.to_string());
        match std::fs::metadata(&preferred) {
            Ok(metadata) if metadata.is_file() => return Ok(Some(preferred)),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }

    claude_transcripts(&home.join(".claude").join("projects"), session_id)?
        .next()
        .transpose()
}

/// Conversation `session_id`'s transcripts in the project directories of `projects`,
/// which is `~/.claude/projects` unless `CLAUDE_CONFIG_DIR` moved it. There can be
/// several, such as a restored copy where a `/cd` took the transcript away. A
/// project's folder can be a link, so this asks for the file in every entry.
/// A failed scan is distinct from a confirmed miss here too. Only a project that
/// muxel isn't let into is left out: a Claude of the same user isn't either.
pub fn claude_transcripts(
    projects: &Path,
    session_id: Uuid,
) -> std::io::Result<impl Iterator<Item = std::io::Result<PathBuf>> + use<>> {
    use std::io::ErrorKind::{NotADirectory, NotFound, PermissionDenied};
    let filename = format!("{}.jsonl", session_id.hyphenated());
    let projects = match std::fs::read_dir(projects) {
        Ok(projects) => Some(projects),
        Err(error) if error.kind() == NotFound => None,
        Err(error) => return Err(error),
    };
    let transcript = move |project: std::io::Result<std::fs::DirEntry>| {
        let candidate = project?.path().join(&filename);
        match std::fs::metadata(&candidate) {
            Ok(metadata) => Ok(metadata.is_file().then_some(candidate)),
            Err(error) if matches!(error.kind(), NotFound | NotADirectory | PermissionDenied) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    };
    Ok(projects
        .into_iter()
        .flatten()
        .filter_map(move |project| transcript(project).transpose()))
}

/// Read the most recent working directory Claude recorded in a transcript.
///
/// Claude moves a conversation between project stores when `/cd` changes its
/// cwd. Its resume command must start in that recorded directory, not merely in
/// the directory where Muxel originally launched the pane. Transcripts can be
/// very large, so only inspect a bounded tail; current entries carry `cwd`, and
/// relocation entries carry the more specific `relocatedCwd`.
pub fn claude_session_cwd(transcript: &Path) -> std::io::Result<Option<PathBuf>> {
    let file = std::fs::File::open(transcript)?;
    let len = file.metadata()?.len();
    read_claude_session_cwd(transcript, file, len)
}

/// Read the bounded cwd tail after a caller has already checked the transcript.
pub fn claude_session_cwd_with_len(
    transcript: &Path,
    len: u64,
) -> std::io::Result<Option<PathBuf>> {
    read_claude_session_cwd(transcript, std::fs::File::open(transcript)?, len)
}

fn read_claude_session_cwd(
    transcript: &Path,
    mut file: std::fs::File,
    len: u64,
) -> std::io::Result<Option<PathBuf>> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};

    const TAIL_BYTES: u64 = 2 * 1024 * 1024;

    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file);
    if start > 0 {
        // The seek likely landed inside a JSON record, perhaps in the middle of
        // a multi-byte UTF-8 character. Discard bytes rather than decoding the
        // partial record as a String.
        let mut partial = Vec::new();
        reader.read_until(b'\n', &mut partial)?;
    }

    let expected_slug = transcript
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    let mut latest = None;
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? != 0 {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line) else {
            line.clear();
            continue;
        };
        let recorded = value
            .get("relocatedCwd")
            .or_else(|| value.get("cwd"))
            .and_then(serde_json::Value::as_str);
        if let Some(recorded) = recorded {
            let path = PathBuf::from(recorded);
            let slug_matches = expected_slug.is_some_and(|expected| {
                let actual = claude_project_slug(&path);
                if cfg!(windows) {
                    actual.eq_ignore_ascii_case(expected)
                } else {
                    actual == expected
                }
            });
            if path.is_absolute() && slug_matches {
                latest = Some(path);
            }
        }
        line.clear();
    }
    Ok(latest)
}

/// Latest saved display name for each Codex session id.
///
/// Codex appends an entry to `~/.codex/session_index.jsonl` when `/rename`
/// changes a thread name. Session ids make this a Codex-owned name source:
/// commands running inside the terminal cannot replace it with their own OSC
/// title. Later rows win because the index is append-only.
pub fn codex_session_names(
    home: &Path,
) -> std::io::Result<std::collections::HashMap<String, String>> {
    let mut index = CodexSessionNames::default();
    index.refresh(home)?;
    Ok(index.into_names())
}

/// The Codex-owned thread field from a semantic terminal title.
///
/// `thread-id` is the immutable session UUID, but Codex truncates every terminal
/// title field to 32 characters. Current releases therefore publish the first
/// 29 UUID characters plus `...`; older releases may publish the full UUID.
/// The caller must resolve a truncated hint against Codex's rollout store with
/// [`codex_session_id_from_hint`] before adopting it.
pub fn codex_session_hint_from_title(preset: &AgentPreset, title: &str) -> Option<String> {
    if !preset.program.as_deref().is_some_and(is_codex_program) {
        return None;
    }
    let title = title.trim();
    if is_codex_thread_id_hint(title) {
        return Some(title.to_string());
    }

    // Accept an id only when it owns the complete thread field. A UUID merely
    // mentioned inside another title must never rebind the pane. Codex 0.147+
    // uses `thread | run-state [spinner]`; older releases used a middle dot.
    let (thread, state) = if let Some(rest) = title
        .strip_prefix("[ ! ] Action Required | ")
        .or_else(|| title.strip_prefix("[ . ] Action Required | "))
    {
        rest.split_once(" | ").unwrap_or((rest, "Ready"))
    } else {
        let (thread, state) = title.split_once(" | ")?;
        (thread, state)
    };
    let thread = thread.trim();
    (is_codex_title_state(state) && is_codex_thread_id_hint(thread)).then(|| thread.to_string())
}

pub(crate) fn is_codex_thread_id_hint(value: &str) -> bool {
    if Uuid::parse_str(value).is_ok() {
        return true;
    }
    let Some(prefix) = value.strip_suffix("...") else {
        return false;
    };
    if prefix.len() != 29 {
        return false;
    }
    Uuid::parse_str(&format!("{prefix}0000000")).is_ok()
}

/// Resolve a validated Codex terminal-title hint to one rollout for `cwd`.
///
/// Truncated hints are accepted only when exactly one full session UUID with a
/// matching recorded cwd exists. This preserves pane identity without trusting
/// arbitrary OSC title text or a newest-file heuristic.
pub fn codex_session_id_from_hint(home: &Path, hint: &str, cwd: &Path) -> Option<String> {
    codex_session_from_hint(home, hint, cwd).map(|session| session.id)
}

fn is_codex_title_state(state: &str) -> bool {
    let state = state.trim();
    if let Some((run_state, activity)) = state.split_once('·') {
        if activity.contains('·') {
            return false;
        }
        let run_state = run_state.trim().to_ascii_lowercase();
        let activity = activity.trim().to_ascii_lowercase();
        return (run_state == "ready" && matches!(activity.as_str(), "" | "action required"))
            || (matches!(
                run_state.as_str(),
                "starting" | "working" | "thinking" | "waiting"
            ) && !activity.is_empty());
    }

    let mut parts = state.split_whitespace();
    let Some(run_state) = parts.next() else {
        return false;
    };
    let activity = parts.next();
    if parts.next().is_some() {
        return false;
    }
    match (run_state.to_ascii_lowercase().as_str(), activity) {
        ("ready", None) => true,
        ("starting" | "working" | "thinking" | "waiting", None) => true,
        ("starting" | "working" | "thinking" | "waiting", Some(spinner)) => matches!(
            spinner,
            "⠋" | "⠙" | "⠹" | "⠸" | "⠼" | "⠴" | "⠦" | "⠧" | "⠇" | "⠏"
        ),
        _ => false,
    }
}

/// Most recently modified Codex session id whose `session_meta.cwd` matches `cwd`.
///
/// Explicit Import uses this history search in the background. Restore instead
/// uses the bounded, ownership-aware [`codex_latest_sessions`] on a worker, and
/// only for a started pane that has no saved id.
pub fn codex_latest_session_id(home: &Path, cwd: &Path) -> Option<String> {
    let root = home.join(".codex").join("sessions");
    if !root.is_dir() {
        return None;
    }
    let mut rollouts = Vec::new();
    let mut unknown_time = false;
    walk_jsonl(&root, &mut |path| {
        let Ok(meta) = std::fs::metadata(path) else {
            unknown_time = true;
            return true;
        };
        let Ok(mtime) = meta.modified() else {
            unknown_time = true;
            return true;
        };
        rollouts.push((mtime, codex_sessions::filename_id(path), path.to_path_buf()));
        false // scan every rollout to find the newest
    })?;
    if unknown_time {
        return None;
    }
    codex_sessions::newest_matches(rollouts.into_iter(), cwd, 1, &mut || false)?
        .into_iter()
        .next()
        .map(|session| session.id)
}

/// Walk Codex rollout files (`*.jsonl` and compressed `*.jsonl.zst`) under `dir`,
/// calling `visit` on each. `visit` returns `true` to stop the walk early;
/// returns whether the walk was stopped, or `None` if any
/// directory or entry could not be read.
fn walk_jsonl(dir: &Path, visit: &mut dyn FnMut(&Path) -> bool) -> Option<bool> {
    #[cfg(test)]
    codex_lookup_tests::record_directory(dir);
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries {
        let entry = entry.ok()?;
        let path = entry.path();
        let file_type = entry.file_type().ok()?;
        if file_type.is_dir() {
            if walk_jsonl(&path, visit)? {
                return Some(true);
            }
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".jsonl") || n.ends_with(".jsonl.zst"))
            && visit(&path)
        {
            return Some(true);
        }
    }
    Some(false)
}

/// First top-level `session_meta` line → `(thread id, cwd)`. Only a confirmed
/// subagent is `Ok(None)`; unreadable or incomplete metadata remains unresolved.
fn codex_session_meta(path: &Path) -> std::io::Result<Option<(String, String)>> {
    use std::io::{self, BufRead, BufReader};
    let invalid_meta = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "unresolved Codex session metadata",
        )
    };
    #[cfg(test)]
    codex_lookup_tests::record_open(path);
    let file = std::fs::File::open(path)?;
    for line in BufReader::new(file).lines().take(8) {
        let line = line?;
        let v: serde_json::Value = serde_json::from_str(&line)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if v.get("type").and_then(serde_json::Value::as_str) != Some("session_meta") {
            continue;
        }
        let payload = v.get("payload").ok_or_else(invalid_meta)?;
        // A subagent shares its parent's session_id but owns a different thread.
        // Neither its thread nor its parent's id describes this terminal pane.
        if payload
            .get("parent_thread_id")
            .is_some_and(|parent| !parent.is_null())
            || payload.get("source").is_some_and(|source| {
                source.as_str() == Some("subagent") || source.get("subagent").is_some()
            })
        {
            return Ok(None);
        }
        let id = payload
            .get("id")
            .or_else(|| payload.get("session_id"))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(invalid_meta)?
            .to_string();
        let cwd = payload
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(invalid_meta)?
            .to_string();
        return Ok(Some((id, cwd)));
    }
    Err(invalid_meta())
}

pub(crate) fn paths_loosely_equal(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (a.canonicalize(), b.canonicalize()) {
        return ca == cb;
    }
    // Fallback when a recorded cwd no longer exists on disk (canonicalize fails).
    // Normalize per the platform's own path semantics — Windows is case-
    // insensitive and separator-agnostic; Unix is case-sensitive with `/`. The
    // previous unconditional Windows-shaped normalization wrongly treated
    // `/x/ProjA` and `/x/proja` as equal on Linux.
    fn norm(p: &Path) -> String {
        let s = p.to_string_lossy();
        #[cfg(windows)]
        {
            s.replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase()
        }
        #[cfg(not(windows))]
        {
            s.trim_end_matches('/').to_string()
        }
    }
    norm(a) == norm(b)
}

/// Directory (under the project root) holding muxel's per-project files.
pub const MEMORY_DIR: &str = ".muxel";
/// The shared per-project agent memory file, inside [`MEMORY_DIR`].
pub const MEMORY_FILE: &str = "MEMORY.md";
/// The per-project accomplishment log agents append to, inside [`MEMORY_DIR`].
pub const ACCOMPLISHMENTS_FILE: &str = "ACCOMPLISHMENTS.md";
/// The per-project reminders file agents append to, inside [`MEMORY_DIR`].
pub const REMINDERS_FILE: &str = "REMINDERS.md";

/// How to refer to a project's `.muxel/MEMORY.md` from inside an agent's system
/// prompt, given the project `root` and the `cwd` the agent will run in.
///
/// This lands in the agent's **argv** (via `--append-system-prompt`), and argv is
/// what `pkill -f <pattern>` matches. An absolute path puts the project's name in
/// every one of its agents' command lines, so an agent running a routine cleanup
/// like `pkill -f myproject` SIGKILLs every pane in the project — including its
/// own. Prefer a path relative to the agent's cwd, which names nothing.
///
/// Falls back to the absolute path when the memory file isn't under the cwd (an
/// instance running in a worktree), where a relative path simply wouldn't resolve.
pub fn memory_reference(root: &str, cwd: Option<&str>) -> String {
    muxel_file_reference(root, cwd, MEMORY_FILE)
}

/// [`memory_reference`] for any `file` in a project's [`MEMORY_DIR`]: relative to
/// the agent's cwd when that's the project root, absolute otherwise.
pub fn muxel_file_reference(root: &str, cwd: Option<&str>, file: &str) -> String {
    let trimmed = root.trim_end_matches('/');
    let relative = format!("{MEMORY_DIR}/{file}");
    match cwd {
        Some(cwd) if cwd.trim_end_matches('/') != trimmed => {
            format!("{trimmed}/{relative}")
        }
        _ => relative,
    }
}

/// The system-prompt snippet appended to an agent's prompt when a project has
/// shared memory enabled. `path` is how the agent should refer to its project's
/// `.muxel/MEMORY.md` — see [`memory_reference`].
pub fn memory_instruction(path: &str) -> String {
    format!(
        "This project has a shared, muxel-maintained memory file at `{path}`, \
persisted across every agent and run here. At the start of a task, `grep -i` it for \
prior lessons, decisions, and gotchas relevant to what you're doing (each entry is a \
`##` section with a `tags=` line, so one grep finds it), then read that section. \
Whenever you learn something durable — a fix, a convention, a pitfall, an important \
detail — record it by adding a new `## Short Title` section with a concise note (a \
few keywords help future greps). muxel timestamps, orders (newest first), and \
prunes the file automatically (un-pinned entries expire 30 days after they're \
added), so don't renumber, reorder, or delete other entries, and don't repeat what's \
already there."
    )
}

/// The system-prompt snippet appended when a project has its accomplishment log
/// enabled. `path` refers to the project's `.muxel/ACCOMPLISHMENTS.md` (see
/// [`muxel_file_reference`]); `agent` is the short name muxel fills into the line
/// template (see [`crate::accomplishments::agent_label`]).
///
/// The agent is told to append with a shell command and never open the file: the
/// log only ever grows by a line, so reading it would spend tokens on nothing the
/// agent needs, and it's the one write path that needs no prior read in agents
/// (Claude Code's Edit/Write tools refuse to touch a file they haven't read).
/// Corrections are appends too — a line reusing the entry's `#KEY`, which muxel
/// folds into the original — so updating an entry costs at most a `grep`.
pub fn accomplishments_instruction(path: &str, agent: &str) -> String {
    format!(
        "Muxel keeps a log of work finished in this project at `{path}`. Don't read it. \
Each time you complete a meaningful outcome (a feature added, a bug fixed, a \
refactor, or a perf, docs or test improvement), append one line without opening the \
file: `echo '- YYYY-MM-DD | TYPE | SUMMARY | {agent} | #KEY' >> {path}` (in \
PowerShell: `Add-Content {path} '...'`). Use today's date; TYPE is one of feature, \
fix, refactor, perf, docs, test, chore; SUMMARY is one plain sentence without `|`; \
KEY is a short kebab-case name you choose for the result. If a logged result later \
changes (more got fixed, part was reverted, it was renamed), append a corrected line \
with the same #KEY and muxel replaces the old entry; if you no longer know the key, \
grep the file for it rather than reading it. Log finished results only (not plans, \
attempts, or intermediate steps), and each result once."
    )
}

/// The system-prompt snippet appended when a project has reminders enabled. `path`
/// refers to the project's `.muxel/REMINDERS.md` (see [`muxel_file_reference`]);
/// `agent` is the short name muxel fills into the line template.
///
/// Like the accomplishment log, it's append-only for agents: muxel watches the file,
/// alerts the user when a reminder comes due, and removes it once dismissed. The
/// time carries its UTC offset (from `date %z`), so a remote host on another zone
/// still writes the moment the user meant.
pub fn reminders_instruction(path: &str, agent: &str) -> String {
    format!(
        "Muxel can remind the user at a set time. When the user asks to be reminded \
of something (or to have you check back with them later), append one line to \
`{path}` without reading it: `echo '- YYYY-MM-DD HH:MM +HHMM | MESSAGE | {agent} | \
#KEY' >> {path}` (in PowerShell: `Add-Content {path} '...'`). The time is when the \
user should be alerted, in their local time with its UTC offset; compute it with \
`date`, e.g. `date -d '+2 hours' '+%Y-%m-%d %H:%M %z'` (macOS: `date -v+2H '+%Y-%m-%d \
%H:%M %z'`; PowerShell: `(Get-Date).AddHours(2).ToString('yyyy-MM-dd HH:mm zzz')`). \
MESSAGE is one short plain sentence without `|` or single quotes, written to the \
user; KEY is a short kebab-case name. To move a reminder, append a new line with \
the same #KEY; to cancel one, append `- cancel | #KEY`. Muxel alerts the user when \
it's due, so don't wait or poll for it yourself, and only add reminders the user \
asked for."
    )
}

/// Seed contents written when a project's `REMINDERS.md` is first created.
pub fn reminders_header() -> &'static str {
    crate::reminders::document_header()
}

/// Seed contents written when a project's `ACCOMPLISHMENTS.md` is first created.
pub fn accomplishments_header() -> &'static str {
    crate::accomplishments::document_header()
}

/// System-prompt guidance for file citations muxel can open directly.
pub fn file_link_instruction() -> &'static str {
    "When citing a file, use a Markdown link with an absolute file:/// URI \
and an optional source fragment such as #L12C4, for example \
[browser.rs:112](file:///D:/dev/muxel/crates/muxel/src/browser.rs#L112). Keep the \
label readable and never invent a target."
}

/// Add one capability instruction to the prompt bundle delivered by the
/// preset's configured transport.
pub fn append_agent_instruction(prompt: &mut Option<String>, instruction: String) {
    *prompt = Some(match prompt.take() {
        Some(base) if !base.is_empty() => format!("{base}\n\n{instruction}"),
        _ => instruction,
    });
}

/// Add instructions through Codex's one-run `--config` override.
///
/// Codex reads the value as TOML, and as raw text only when that fails: an
/// unquoted `42` or `"a" # b` would arrive as something else. A `'''` string
/// needs no escapes and none of the characters npm's `codex.cmd` would read as
/// shell syntax. Only text it can't hold takes a `"` string, which that shim
/// refuses. A single line also avoids command-script newline handling.
pub fn codex_developer_instructions_override(instructions: &str) -> String {
    let flattened = instructions
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    format!("developer_instructions={}", toml_line(&flattened))
}

fn toml_line(text: &str) -> String {
    if !text.contains("'''") && !text.contains(char::is_control) {
        return format!("'''{text}'''");
    }
    let mut quoted = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' | '\\' => quoted.extend(['\\', ch]),
            ch if ch.is_control() => quoted.push_str(&format!("\\u{:04X}", ch as u32)),
            ch => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

/// Canonical Git for Windows install path, used when nothing is discoverable so
/// the preset still names a real target the user can correct in settings.
pub const GIT_BASH_DEFAULT_PATH: &str = r"C:\Program Files\Git\bin\bash.exe";

/// Absolute paths where Git for Windows' `bash.exe` may live, most preferred
/// first. Environment lookup is injected so this stays testable off Windows.
///
/// `System32\bash.exe` is deliberately unreachable from here: that name is the
/// WSL launcher, not Git Bash, so resolving a bare `bash` through `PATH` would
/// frequently start the wrong shell. Every candidate is an explicit Git layout.
pub fn git_bash_candidates(
    env: impl Fn(&str) -> Option<String>,
    git_on_path: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };

    // An explicit override wins, so a portable or non-standard install is
    // reachable without editing the preset.
    if let Some(explicit) = env("MUXEL_GIT_BASH").filter(|value| !value.trim().is_empty()) {
        push(PathBuf::from(explicit.trim()));
    }

    // Git installs `git.exe` in `<root>\cmd` (and `<root>\bin`), with the bash
    // wrapper in `<root>\bin`. Deriving the root from whichever git is actually
    // on PATH covers installs in a custom directory.
    if let Some(root) = git_on_path.and_then(Path::parent).and_then(Path::parent) {
        push(root.join("bin").join("bash.exe"));
    }

    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(base) = env(var).filter(|value| !value.trim().is_empty()) {
            push(
                Path::new(base.trim())
                    .join("Git")
                    .join("bin")
                    .join("bash.exe"),
            );
        }
    }
    // Git for Windows' per-user install, which needs no administrator.
    if let Some(base) = env("LocalAppData").filter(|value| !value.trim().is_empty()) {
        push(
            Path::new(base.trim())
                .join("Programs")
                .join("Git")
                .join("bin")
                .join("bash.exe"),
        );
    }
    // Scoop keeps a stable `current` junction per app.
    if let Some(home) = env("USERPROFILE").filter(|value| !value.trim().is_empty()) {
        push(
            Path::new(home.trim())
                .join("scoop")
                .join("apps")
                .join("git")
                .join("current")
                .join("bin")
                .join("bash.exe"),
        );
    }
    out
}

/// First candidate that exists. `exists` is injected so the selection order is
/// testable without a Git for Windows install.
pub fn select_git_bash(
    candidates: Vec<PathBuf>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    candidates.into_iter().find(|path| exists(path))
}

/// Locate `git.exe` on `PATH`, so a Git installed outside the standard
/// directories still leads to its bundled bash.
fn git_on_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("git.exe"))
        .find(|candidate| candidate.is_file())
}

/// The Git Bash program a Windows shell preset should launch. Falls back to the
/// canonical install path when Git is absent, so the preset still points
/// somewhere meaningful rather than a bare `bash` that could resolve to WSL.
pub fn git_bash_program() -> String {
    resolved_git_bash_program()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| GIT_BASH_DEFAULT_PATH.to_string())
}

/// The existing executable selected by the Git Bash preset's resolver.
pub fn resolved_git_bash_program() -> Option<PathBuf> {
    select_git_bash(
        git_bash_candidates(|key| std::env::var(key).ok(), git_on_path().as_deref()),
        |path| path.is_file(),
    )
}

pub fn is_codex_program(program: &str) -> bool {
    let leaf = program
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        leaf.as_str(),
        "codex" | "codex.exe" | "codex.cmd" | "codex.bat"
    )
}

/// Whether a Codex launch with `args` can take a task as its last argument. A
/// preset that names a subcommand, brings its own prompt or ends its options
/// with `--` has used that place. So has a word after a flag not listed here,
/// which may be the flag's value or a prompt. Such a flag on its own is taken to
/// need no value: muxel's own options follow it, so one that did is broken
/// however the task goes in.
pub fn codex_prompt_argument_is_free(args: &[String]) -> bool {
    const TAKES_VALUE: [&str; 21] = [
        "-c",
        "--config",
        "--enable",
        "--disable",
        "--remote",
        "--remote-auth-token-env",
        "--env",
        "-i",
        "--image",
        "-m",
        "--model",
        "--local-provider",
        "-p",
        "--profile",
        "-s",
        "--sandbox",
        "-C",
        "--cd",
        "--add-dir",
        "-a",
        "--ask-for-approval",
    ];
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let free = if TAKES_VALUE.contains(&arg) {
            args.next().is_some()
        } else {
            arg.starts_with('-') && !matches!(arg, "-" | "--")
        };
        if !free {
            return false;
        }
    }
    true
}

/// The folder that a Codex launched in `cwd` with `args` works in, which is the
/// one its session file names. `None` with `--worktree`: Codex makes that folder
/// itself.
pub fn codex_launch_folder(args: &[String], cwd: &Path) -> Option<PathBuf> {
    let mut folder = cwd.to_path_buf();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next().filter(|arg| *arg != "--") {
        let moved = match arg {
            "--worktree" => return None,
            "-C" | "--cd" => args.next(),
            _ => ["--cd=", "-C=", "-C"]
                .into_iter()
                .find_map(|flag| arg.strip_prefix(flag)),
        };
        if let Some(moved) = moved {
            folder = cwd.join(moved);
        }
    }
    Some(folder)
}

/// Whether `task` opens with a command for Codex: `!` and a shell command,
/// which leaves no user message in its session, or a slash command, which only
/// its composer runs. The composer takes the first word for one unless the word
/// has another slash, as a path does.
pub fn opens_with_codex_command(task: &str) -> bool {
    task.starts_with('!')
        || task
            .split_whitespace()
            .next()
            .and_then(|word| word.strip_prefix('/'))
            .is_some_and(|name| !name.contains('/'))
}

/// One-run Codex title contract consumed by Muxel's lifecycle parser.
/// Single-quoted TOML strings survive the npm `.cmd` wrapper on Windows.
pub fn codex_terminal_title_override() -> &'static str {
    // `thread` becomes the mutable display name after `/rename` (and after
    // `/resume` selects a named thread), so it cannot durably identify the
    // conversation. `thread-id` stays the rollout UUID in every title frame.
    "tui.terminal_title=['thread-id','run-state','activity']"
}

/// Give Codex's tool runner the pane identity and any required local profile route.
/// A tmux attach ignores the creation argv, keeping the running agent's policy.
pub fn prepend_codex_pane_env(
    instance: &Instance,
    local_project: bool,
    user_data_root: Option<&Path>,
    args: &mut Vec<String>,
) {
    if !local_project
        || instance.literal_argv
        || !instance.program.as_deref().is_some_and(is_codex_program)
        || codex_has_explicit_tool_environment(args)
    {
        return;
    }

    let mut overrides = Vec::new();
    // Explicit set re-admits names the user's exclusions would drop. Use only
    // the pane ID and the selected profile paths. The paths are visible in argv,
    // as they already are for isolated tmux. Keep preset and other inherited
    // values, including secrets, out of argv.
    let mut set = |name, value| {
        overrides.extend([
            "-c".to_string(),
            format!("shell_environment_policy.set.{name}={value}"),
        ]);
    };
    set(
        crate::control::INSTANCE_ID_ENV,
        format!("'{}'", instance.id),
    );
    if let Some(root) = user_data_root.filter(|root| !root.as_os_str().is_empty()) {
        let Some(root_arg) = codex_route_value(root) else {
            return;
        };
        set("MUXEL_USER_DATA_DIR", root_arg);
        if instance.tmux_session.is_some() {
            let endpoint = crate::isolated_root::control_endpoint(root);
            let Some(endpoint_arg) = codex_route_value(&endpoint) else {
                return;
            };
            set("MUXEL_CONTROL", endpoint_arg);
        }
    }
    // Commit the whole route before any user-supplied option terminator.
    args.splice(..0, overrides);
}

fn codex_has_explicit_tool_environment(args: &[String]) -> bool {
    let mut args = args
        .iter()
        .map(String::as_str)
        .take_while(|arg| *arg != "--");
    while let Some(arg) = args.next() {
        if arg == "--remote" || arg.starts_with("--remote=") {
            return true;
        }
        let value = match arg {
            "-c" | "--config" => args.next(),
            _ => arg.strip_prefix("--config=").or_else(|| {
                arg.strip_prefix("-c")
                    .map(|value| value.strip_prefix('=').unwrap_or(value))
            }),
        };
        if value
            .and_then(|value| value.split_once('='))
            .is_some_and(|(key, _)| {
                key.trim().split('.').next() == Some("shell_environment_policy")
            })
        {
            return true;
        }
    }
    false
}

fn codex_route_value(path: &Path) -> Option<String> {
    let path = path.to_str()?;
    if cfg!(windows) {
        // Even a native-looking Codex command can resolve to a batch shim.
        // Keep the alphabet verified through that runner and TOML literal quoting.
        path.chars()
            .all(|ch| {
                ch.is_alphanumeric() || matches!(ch, ' ' | ':' | '/' | '\\' | '.' | '_' | '-')
            })
            .then(|| format!("'{path}'"))
    } else {
        Some(toml::Value::String(path.to_string()).to_string())
    }
}

/// Seed contents written when a project's `MEMORY.md` is first created. Delegates to
/// the memory model so the seeded file matches muxel's maintained format exactly.
pub fn memory_header() -> &'static str {
    crate::memory::document_header()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    /// A task put after any of the refused ones would be a syntax error, a
    /// second prompt or an argument to something else.
    #[test]
    fn a_codex_task_follows_only_options_known_to_leave_its_prompt_free() {
        let free = |args: &[&str]| {
            codex_prompt_argument_is_free(
                &args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>(),
            )
        };
        for args in [
            &[][..],
            &["--model", "gpt-6", "-c", "model_reasoning_effort=high"],
            &["--sandbox=read-only", "-mgpt-6", "--search"],
            &["--image", "shot.png", "--full-auto"],
        ] {
            assert!(free(args), "{args:?}");
        }
        for args in [
            &["review"][..],
            &["--search", "a prompt of its own"],
            &["--", "a prompt of its own"],
            &["--search", "--"],
            &["-"],
            &["--model"],
            &["--flag-from-a-later-codex", "value"],
        ] {
            assert!(!free(args), "{args:?}");
        }
    }

    /// Taken for the pane's folder, these would leave every task unconfirmed.
    #[test]
    fn a_preset_can_move_codex_to_another_folder() {
        let folder = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
            codex_launch_folder(&args, Path::new("/work"))
        };
        for args in [
            &["--cd", "app", "--", "--cd elsewhere"][..],
            &["--search", "-C", "app"],
            &["--cd=app"],
            &["-Capp"],
        ] {
            assert_eq!(folder(args), Some("/work/app".into()), "{args:?}");
        }
        assert_eq!(
            folder(&["-c", "a=b", "--", "--worktree"]),
            Some("/work".into())
        );
        assert_eq!(folder(&["-C", "/other"]), Some("/other".into()));
        assert_eq!(folder(&["--worktree"]), None);
    }

    #[test]
    fn only_a_leading_slash_command_or_shell_command_is_a_codex_command() {
        for task in [
            "/review the diff",
            "/compact",
            "  /plan it\nthen stop",
            "!echo READY",
        ] {
            assert!(opens_with_codex_command(task), "{task:?}");
        }
        for task in [
            "/etc/hosts is wrong",
            "run /review",
            "@src/lib.rs",
            " !important",
            "",
            "//",
        ] {
            assert!(!opens_with_codex_command(task), "{task:?}");
        }
    }

    #[test]
    fn known_agents_are_the_builtin_agent_programs_by_basename() {
        for program in [
            "claude",
            "codex",
            "grok",
            "opencode",
            "amp",
            "muse",
            "agy",
            "gemini",
            "hermes",
            "ollama",
            "pi",
            "omp",
            "/usr/local/bin/codex",
            "/home/me/.local/bin/omp",
            "/Users/me/.local/bin/agy",
            "/usr/local/bin/gemini",
            r"C:\Users\me\AppData\Roaming\npm\Claude.EXE",
            "  GROK  ",
            // npm's shims, which a bare `codex` already finds through PATH.
            "codex.cmd",
            "agy.cmd",
            "gemini.cmd",
            r"C:\Users\me\AppData\Roaming\npm\claude.cmd",
            "AMP.BAT",
        ] {
            assert!(is_known_agent_program(Some(program)), "{program}");
        }
        for program in [
            None,
            Some(""),
            Some("ssh"),
            Some("wsl.exe"),
            Some("python3"),
            Some("node"),
            Some("bash"),
            Some("cmd.exe"),
            Some("pwsh"),
            Some("claude-wrapper"),
            Some("claude-wrapper.cmd"),
            Some(".cmd"),
            Some("/opt/codex/"),
        ] {
            assert!(!is_known_agent_program(program), "{program:?}");
        }
        // Only a location the caller can't choose counts: an absolute path, or
        // a bare name found through absolute PATH entries.
        let root = if cfg!(windows) {
            r"C:\tools"
        } else {
            "/usr/local/bin"
        };
        let elsewhere = if cfg!(windows) {
            r"C:\other"
        } else {
            "/opt/other"
        };
        let path = |dirs: &[&str]| std::env::join_paths(dirs).unwrap();
        let installed = |candidate: &Path| candidate.starts_with(root);
        let absolute = Path::new(root).join("claude");
        for (program, dirs, expected) in [
            (absolute.to_str().unwrap(), vec![], true),
            ("claude", vec![elsewhere, root], true),
            ("claude", vec![elsewhere], false),
            ("claude", vec![".", root], false),
            ("claude", vec!["node_modules/.bin", root], false),
            ("claude", vec!["", root], false),
            ("claude", vec![root, "."], true),
            ("./node_modules/.bin/claude", vec![root], false),
            ("bin/claude", vec![root], false),
            ("ssh", vec![root], false),
        ] {
            let dirs = path(&dirs);
            assert_eq!(
                launches_known_agent(Some(program), Some(dirs.as_os_str()), installed),
                expected,
                "{program} via {dirs:?}"
            );
        }
        assert!(!launches_known_agent(Some("claude"), None, installed));
        assert!(!launches_known_agent(
            None,
            Some(path(&[root]).as_os_str()),
            installed
        ));

        // The list is the seeded built-ins, not a second copy of them.
        let defaults = AgentPreset::defaults();
        for agent in AgentPreset::builtin_agents() {
            assert!(defaults.iter().any(|preset| preset.name == agent.name));
            assert!(crate::readaloud::is_agent_program(agent.program.as_deref()));
        }
    }

    #[test]
    fn verified_startup_is_claude_codex_grok_and_antigravity() {
        for program in [
            "claude",
            "codex",
            "grok",
            "agy",
            "antigravity",
            "/usr/local/bin/codex",
            r"C:\Users\me\AppData\Roaming\npm\Claude.EXE",
            "codex.cmd",
            "agy.cmd",
            "ANTIGRAVITY",
            "  GROK  ",
        ] {
            assert!(has_verified_startup(Some(program)), "{program}");
        }
        for program in [
            None,
            Some(""),
            Some("opencode"),
            Some("amp"),
            Some("gemini"),
            Some("muse"),
            Some("bash"),
            Some("npx"),
            Some("claude-wrapper"),
        ] {
            assert!(!has_verified_startup(program), "{program:?}");
        }
    }

    fn instance(preset: &AgentPreset, prompt: Option<&str>) -> Instance {
        let mut i = Instance::from_preset(Uuid::new_v4(), preset);
        i.system_prompt = prompt.map(|p| p.to_string());
        i
    }

    #[test]
    fn codex_rename_keeps_the_immutable_resume_binding_in_launch_titles() {
        assert_eq!(
            codex_terminal_title_override(),
            "tui.terminal_title=['thread-id','run-state','activity']"
        );
        let preset = AgentPreset::codex();
        let mut pane = instance(&preset, None);
        let session_id = Uuid::new_v4().to_string();
        pane.session_id = Some(session_id.clone());
        pane.session_started = true;
        pane.custom_name = Some("Renamed tab".to_string());
        let launch = resolve_launch(&pane);
        assert!(launch.args.windows(2).any(|pair| {
            pair == [
                "--config",
                "tui.terminal_title=['thread-id','run-state','activity']",
            ]
        }));
        assert_eq!(
            session_resume_args(&preset, &pane),
            Some(vec!["resume".to_string(), session_id])
        );
    }

    #[test]
    fn codex_pane_environment_forwards_only_the_owned_launch_route() {
        let root = Path::new(if cfg!(windows) {
            r"C:\fixture root\pane_1-2.3"
        } else {
            "/fixture root/pane_1-2.3"
        });
        let id_only = &["MUXEL_INSTANCE_ID"][..];
        let direct = &["MUXEL_INSTANCE_ID", "MUXEL_USER_DATA_DIR"][..];
        let tmux = &["MUXEL_INSTANCE_ID", "MUXEL_USER_DATA_DIR", "MUXEL_CONTROL"][..];
        for (local_tmux, isolated, restored, expected) in [
            (false, false, false, id_only),
            (false, true, false, direct),
            (false, true, true, direct),
            (true, false, false, id_only),
            (true, true, false, tmux),
            (true, true, true, tmux),
        ] {
            let preset = AgentPreset::codex();
            let mut pane = instance(&preset, None);
            pane.tmux_session = local_tmux.then(|| "fixture-session".into());
            pane.session_started = restored;
            pane.session_id = restored.then(|| "11111111-1111-4111-8111-111111111111".into());
            pane.env.push(EnvVar {
                key: "PANE_FIXTURE_TOKEN".into(),
                value: "neutral".into(),
            });
            let mut original = session_resume_args(&preset, &pane).unwrap_or_default();
            original.extend(resolve_launch_for_session(&pane, restored).args);
            let mut args = original.clone();
            prepend_codex_pane_env(&pane, true, isolated.then_some(root), &mut args);
            assert!(args.ends_with(&original));
            assert_eq!(args.len(), original.len() + expected.len() * 2);
            let id = pane.id.to_string();
            let endpoint = root.join("data").join("control.json");
            let actual_values = [
                id.as_str(),
                root.to_str().unwrap(),
                endpoint.to_str().unwrap(),
            ];
            for ((pair, name), value) in args[..expected.len() * 2]
                .chunks_exact(2)
                .zip(expected)
                .zip(actual_values)
            {
                assert_eq!(pair[0], "-c");
                let prefix = format!("shell_environment_policy.set.{name}=");
                let encoded = pair[1].strip_prefix(&prefix).unwrap();
                let decoded: toml::Table = toml::from_str(&format!("value={encoded}")).unwrap();
                assert_eq!(decoded["value"].as_str(), Some(value));
            }
        }
    }

    #[test]
    fn codex_pane_environment_preserves_explicit_policy_and_other_launches() {
        let cases: &[(&str, bool, bool, &[&str])] = &[
            ("codex", false, false, &[]), // also an unresolved remote host's fallback
            ("codex", true, true, &[]),
            ("sh", true, false, &[]),
            ("codex", true, false, &["--remote", "ws://example.invalid"]),
            ("codex", true, false, &["--remote=ws://example.invalid"]),
            (
                "codex",
                true,
                false,
                &["-c", "shell_environment_policy.inherit=none"],
            ),
            (
                "codex",
                true,
                false,
                &["--config", "shell_environment_policy={}"],
            ),
            (
                "codex",
                true,
                false,
                &["--config=shell_environment_policy.set.X=x"],
            ),
            (
                "codex",
                true,
                false,
                &["-cshell_environment_policy.inherit=none"],
            ),
        ];
        for &(program, local, literal, original) in cases {
            let mut pane = instance(&AgentPreset::codex(), None);
            pane.program = Some(program.into());
            pane.literal_argv = literal;
            let mut args: Vec<_> = original.iter().map(|arg| (*arg).to_string()).collect();
            prepend_codex_pane_env(&pane, local, Some(Path::new("/fixture")), &mut args);
            assert_eq!(args, original);
        }
        let pane = instance(&AgentPreset::codex(), None);
        let original = ["--", "--remote", "--config=shell_environment_policy={}"];
        let mut args = original.map(str::to_string).to_vec();
        prepend_codex_pane_env(&pane, true, None, &mut args);
        assert_eq!(&args[2..], original);
    }

    #[test]
    fn codex_pane_environment_drops_the_entire_unrepresentable_isolated_route() {
        #[cfg(windows)]
        let root = PathBuf::from(r"C:\unsafe!root");
        #[cfg(unix)]
        let root = {
            use std::os::unix::ffi::OsStringExt as _;
            PathBuf::from(std::ffi::OsString::from_vec(b"/fixture/\xff".to_vec()))
        };
        for local_tmux in [false, true] {
            let mut pane = instance(&AgentPreset::codex(), None);
            pane.tmux_session = local_tmux.then(|| "fixture-session".into());
            let mut args = resolve_launch(&pane).args;
            let original = args.clone();
            prepend_codex_pane_env(&pane, true, Some(&root), &mut args);
            assert_eq!(args, original);
        }
    }

    #[test]
    fn windows_settings_wait_for_verified_codec() {
        let launch = resolve_launch(&instance(&AgentPreset::codex(), None));
        assert!(
            !launch
                .args
                .iter()
                .any(|arg| arg.contains("disable_paste_burst")),
            "pure launch resolution cannot verify the native codec; leave paste detection enabled"
        );
    }

    #[test]
    fn codex_control_launches_configure_input_without_changing_literal_argv() {
        let mut pane = instance(&AgentPreset::codex(), Some("startup task"));
        pane.control_prompt = true;
        pane.auto_submit = true;
        let launch = resolve_launch(&pane);
        assert_eq!(launch.startup_input.as_deref(), Some("startup task"));
        assert!(
            !launch
                .args
                .windows(2)
                .any(|pair| { pair == ["--config", "disable_paste_burst=true"] })
        );
        let resumed = resolve_launch_for_session(&pane, true);
        assert!(resumed.startup_input.is_none());

        pane.literal_argv = true;
        pane.args = vec!["--config".into(), "disable_paste_burst=false".into()];
        assert_eq!(resolve_launch(&pane).args, pane.args);
    }

    #[test]
    fn codex_session_id_is_extracted_from_semantic_title() {
        let id = Uuid::new_v4().to_string();
        for title in [
            format!("{id} | Working ⠋"),
            format!("{id} | Working"),
            format!("{id} | Ready"),
            format!("{id} | Working · Responding"),
            format!("[ ! ] Action Required | {id}"),
        ] {
            assert_eq!(
                codex_session_hint_from_title(&AgentPreset::codex(), &title).as_deref(),
                Some(id.as_str()),
                "rejected semantic title {title:?}"
            );
        }
        let title = format!("{id} | Working ⠋");

        assert_eq!(
            codex_session_hint_from_title(
                &AgentPreset::codex(),
                &format!("Review {id} carefully | Ready")
            ),
            None
        );
        assert_eq!(
            codex_session_hint_from_title(
                &AgentPreset {
                    program: Some("codex-title-proxy.exe".to_string()),
                    ..AgentPreset::codex()
                },
                &title
            ),
            None
        );
        assert_eq!(
            codex_session_hint_from_title(
                &AgentPreset::codex(),
                &format!("{id} | unowned child title")
            ),
            None
        );
    }

    #[test]
    fn claude_preset_supports_resume() {
        let c = AgentPreset::claude();
        assert_eq!(c.session_id_flag.as_deref(), Some("--session-id"));
        assert_eq!(c.resume_flag.as_deref(), Some("--resume"));
        assert_eq!(c.working_markers, vec!["esc to interrupt".to_string()]);
        assert!(AgentPreset::shell().session_id_flag.is_none());
    }

    #[test]
    fn grok_preset_supports_resume() {
        let g = AgentPreset::grok();
        assert_eq!(g.session_id_flag.as_deref(), Some("--session-id"));
        assert_eq!(g.resume_flag.as_deref(), Some("--resume"));
        // Same flag shape as Claude, so the shared session_resume_args path applies.
        let mut inst = instance(&g, None);
        inst.session_id = Some("abc".to_string());
        assert_eq!(
            session_resume_args(&g, &inst),
            Some(vec!["--session-id".to_string(), "abc".to_string()])
        );
        inst.session_started = true;
        assert_eq!(
            session_resume_args(&g, &inst),
            Some(vec!["--resume".to_string(), "abc".to_string()])
        );
    }

    #[test]
    fn omp_preset_resumes_and_passes_model_thinking_and_instructions() {
        let mut preset = AgentPreset::omp();
        assert_eq!(preset.name, "Oh My Pi");
        let mut inst = instance(&preset, None);
        inst.session_id = Some("3294a881-6a79-4595-902f-4d26da32b718".to_string());
        assert_eq!(
            session_resume_args(&preset, &inst).unwrap(),
            ["--session-id", "3294a881-6a79-4595-902f-4d26da32b718"]
        );
        inst.session_started = true;
        assert_eq!(
            session_resume_args(&preset, &inst).unwrap(),
            ["--resume", "3294a881-6a79-4595-902f-4d26da32b718"]
        );

        preset.model = Some("sonnet".to_string());
        preset.effort = Some("high".to_string());
        let launch = resolve_launch(&instance(&preset, Some("Be terse.\nUse tabs.")));
        assert_eq!(launch.program.as_deref(), Some("omp"));
        assert_eq!(
            launch.args,
            [
                "--model",
                "sonnet",
                "--thinking",
                "high",
                "--append-system-prompt",
                "Be terse. Use tabs."
            ]
        );
        assert_eq!(launch.startup_input, None);
    }

    #[test]
    fn muse_preset_resolves_supported_arguments_without_startup_input() {
        let mut preset = AgentPreset::muse();
        let launch = resolve_launch(&instance(&preset, None));
        assert_eq!(launch.program.as_deref(), Some("muse"));
        assert!(
            launch.args.is_empty(),
            "leave Muse's configured defaults in effect"
        );

        preset.model = Some("configured-model".to_string());
        preset.effort = Some("high".to_string());
        let inst = instance(&preset, Some("Project instructions\nwith details"));
        let launch = resolve_launch(&inst);
        assert_eq!(
            launch.args,
            ["--model", "configured-model", "--reasoning-effort", "high"]
        );
        assert_eq!(launch.startup_input, None);
        assert_eq!(preset.injection, InjectionMode::SessionHook);
        assert_eq!(
            launch.session_context.as_deref(),
            Some("Project instructions\nwith details")
        );
        assert_eq!(session_resume_args(&preset, &inst), None);
    }

    #[test]
    fn agy_preset_resolves_supported_arguments_without_startup_input() {
        let mut preset = AgentPreset::agy();
        let launch = resolve_launch(&instance(&preset, None));
        assert_eq!(launch.program.as_deref(), Some("agy"));
        assert!(
            launch.args.is_empty(),
            "leave agy's configured defaults in effect"
        );

        preset.model = Some("configured-model".to_string());
        preset.effort = Some("high".to_string());
        let inst = instance(&preset, Some("Project instructions\nwith details"));
        let launch = resolve_launch(&inst);
        assert_eq!(
            launch.args,
            ["--model", "configured-model", "--effort", "high"]
        );
        assert_eq!(launch.startup_input, None);
        assert_eq!(launch.session_context, None);
        assert_eq!(preset.injection, InjectionMode::None);
        assert_eq!(session_resume_args(&preset, &inst), None);
    }

    #[test]
    fn gemini_preset_resolves_supported_arguments_without_startup_input() {
        let mut preset = AgentPreset::gemini();
        let launch = resolve_launch(&instance(&preset, None));
        assert_eq!(launch.program.as_deref(), Some("gemini"));
        assert!(
            launch.args.is_empty(),
            "leave Gemini CLI's configured defaults in effect"
        );

        preset.model = Some("gemini-2.5-pro".to_string());
        preset.effort = Some("high".to_string());
        let inst = instance(&preset, Some("Project instructions\nwith details"));
        let launch = resolve_launch(&inst);
        assert_eq!(launch.args, ["--model", "gemini-2.5-pro"]);
        assert_eq!(launch.startup_input, None);
        assert_eq!(launch.session_context, None);
        assert_eq!(preset.injection, InjectionMode::None);
        assert_eq!(session_resume_args(&preset, &inst), None);
    }

    #[test]
    fn muse_resume_uses_bound_id_and_preserves_overrides() {
        let mut preset = AgentPreset::muse();
        preset.model = Some("configured-model".into());
        preset.effort = Some("medium".into());
        preset.args = vec!["--worktree".into(), "off".into()];
        let mut pane = instance(&preset, Some("launch context"));
        assert_eq!(session_resume_args(&preset, &pane), None);
        pane.session_id = Some("01a14039-60e8-7532-9187-0cd6f75f15a0".into());
        pane.session_started = true;
        let mut args = session_resume_args(&preset, &pane).unwrap();
        let launch = resolve_launch_for_session(&pane, true);
        args.extend(launch.args);
        assert_eq!(
            args,
            [
                "resume",
                "01a14039-60e8-7532-9187-0cd6f75f15a0",
                "--model",
                "configured-model",
                "--reasoning-effort",
                "medium",
                "--worktree",
                "off"
            ]
        );
        assert!(launch.startup_input.is_none());
        preset.resume_flag = None;
        assert!(session_resume_args(&preset, &pane).is_some());
        pane.args.push("--no-session-log".into());
        assert!(session_resume_args(&preset, &pane).is_none());
    }

    #[test]
    fn muse_full_launch_places_hook_config_before_a_preserved_positional_tail() {
        let sid = "01a14039-60e8-7532-9187-0cd6f75f15a0";
        let config = "managed_hooks_path=\"C:/Muxel data/hooks.json\"";
        for resuming in [false, true] {
            for positional in [false, true] {
                let mut preset = AgentPreset::muse();
                preset.model = Some("configured-model".into());
                preset.effort = Some("medium".into());
                preset.args = if positional {
                    ["--", "preserved prompt", "--literal-tail", "-chooks={}"]
                        .map(str::to_string)
                        .to_vec()
                } else {
                    ["--worktree", "off"].map(str::to_string).to_vec()
                };
                let mut pane = instance(&preset, None);
                pane.session_id = Some(sid.into());
                pane.session_started = resuming;
                let launch = resolve_launch_for_session(&pane, resuming);
                let mut args = session_resume_args(&preset, &pane).unwrap_or_default();
                args.extend(launch.args);
                crate::muse::insert_hook_config(&mut args, config.into());
                let mut expected = if resuming {
                    vec!["resume".to_string(), sid.into()]
                } else {
                    Vec::new()
                };
                expected.extend(
                    [
                        "--model",
                        "configured-model",
                        "--reasoning-effort",
                        "medium",
                    ]
                    .map(str::to_string),
                );
                if positional {
                    expected.extend(
                        [
                            "--config",
                            config,
                            "--",
                            "preserved prompt",
                            "--literal-tail",
                            "-chooks={}",
                        ]
                        .map(str::to_string),
                    );
                } else {
                    expected.extend(["--worktree", "off", "--config", config].map(str::to_string));
                }
                assert_eq!(
                    args, expected,
                    "resuming={resuming}, positional={positional}"
                );
                assert!(launch.startup_input.is_none());
            }
        }
    }

    #[test]
    fn cmd_preset_runs_cmd_exe() {
        let c = AgentPreset::cmd();
        assert_eq!(c.name, "Cmd");
        assert_eq!(c.program.as_deref(), Some("cmd.exe"));
    }

    #[test]
    fn windows_shell_presets() {
        // The default-shell preset is PowerShell on Windows, Shell elsewhere; it
        // always runs via CommandSpec::shell (program: None). Cmd is seeded only
        // on Windows, where the user gets both PowerShell and Cmd.
        let defaults = AgentPreset::defaults();
        let names: Vec<&str> = defaults.iter().map(|p| p.name.as_str()).collect();
        assert!(AgentPreset::shell().program.is_none());
        if cfg!(windows) {
            assert_eq!(AgentPreset::shell().name, "PowerShell");
            assert!(names.contains(&"PowerShell"));
            assert!(names.contains(&"Cmd"));
            assert!(names.contains(&"Git Bash"));
            assert!(!names.contains(&"Shell"));
        } else {
            assert_eq!(AgentPreset::shell().name, "Shell");
            assert!(names.contains(&"Shell"));
            assert!(!names.contains(&"Cmd"));
            assert!(!names.contains(&"Git Bash"));
        }
    }

    #[test]
    fn git_bash_preset_keeps_its_pane_directory_and_gets_a_login_shell() {
        let preset = AgentPreset::git_bash();
        assert_eq!(preset.name, "Git Bash");
        // A login shell is what populates the MSYS PATH; without it the pane has
        // none of the Unix tools that are the point of Git Bash.
        assert_eq!(preset.args, vec!["-i".to_string(), "-l".to_string()]);
        // Without CHERE_INVOKING, /etc/profile cd's to $HOME and the pane leaves
        // the project or worktree muxel opened it in.
        assert_eq!(
            preset
                .env
                .iter()
                .find(|var| var.key == "CHERE_INVOKING")
                .map(|var| var.value.as_str()),
            Some("1")
        );
        // Never a bare `bash`: on Windows that resolves to the WSL launcher.
        let program = preset.program.expect("git bash preset names a program");
        assert!(
            program.contains('\\') || program.contains('/'),
            "expected an absolute path, got {program:?}"
        );
    }

    #[test]
    fn git_bash_candidates_prefer_the_override_then_the_git_on_path_root() {
        let env = |key: &str| match key {
            "MUXEL_GIT_BASH" => Some(r"D:\portable\git\bin\bash.exe".to_string()),
            "ProgramFiles" => Some(r"C:\Program Files".to_string()),
            _ => None,
        };
        // Forward slashes so `Path::parent` splits this on every host: Windows
        // accepts both separators, but a `\` is an ordinary character elsewhere
        // and the test would silently stop exercising the root derivation.
        let git = PathBuf::from("E:/tools/Git/cmd/git.exe");
        let candidates = git_bash_candidates(env, Some(&git));

        assert_eq!(
            candidates[0],
            PathBuf::from(r"D:\portable\git\bin\bash.exe")
        );
        assert_eq!(
            candidates[1],
            PathBuf::from("E:/tools/Git").join("bin").join("bash.exe")
        );
        assert!(
            candidates.contains(
                &PathBuf::from(r"C:\Program Files")
                    .join("Git")
                    .join("bin")
                    .join("bash.exe")
            )
        );
    }

    #[test]
    fn git_bash_candidates_never_offer_the_wsl_launcher() {
        // A PATH whose only `bash.exe` is System32's WSL launcher must not
        // produce it as a Git Bash candidate, whatever else is set.
        let env = |key: &str| match key {
            "ProgramFiles" => Some(r"C:\Program Files".to_string()),
            "LocalAppData" => Some(r"C:\Users\dev\AppData\Local".to_string()),
            "USERPROFILE" => Some(r"C:\Users\dev".to_string()),
            _ => None,
        };
        let candidates = git_bash_candidates(env, None);

        assert!(!candidates.is_empty());
        for candidate in &candidates {
            let lower = candidate.display().to_string().to_ascii_lowercase();
            assert!(
                !lower.contains("system32"),
                "WSL launcher offered: {candidate:?}"
            );
            assert!(lower.ends_with("bash.exe"));
        }
    }

    #[test]
    fn git_bash_candidates_dedupe_when_roots_overlap() {
        // ProgramFiles and ProgramW6432 are the same directory on 64-bit installs.
        let env = |key: &str| match key {
            "ProgramFiles" | "ProgramW6432" => Some(r"C:\Program Files".to_string()),
            _ => None,
        };
        let candidates = git_bash_candidates(env, None);
        assert_eq!(candidates.len(), 1, "expected dedupe, got {candidates:?}");
    }

    #[test]
    fn select_git_bash_takes_the_first_existing_candidate() {
        let missing = PathBuf::from(r"D:\nope\bin\bash.exe");
        let present = PathBuf::from(r"C:\Program Files\Git\bin\bash.exe");
        let candidates = vec![missing.clone(), present.clone()];

        assert_eq!(
            select_git_bash(candidates.clone(), |path| path == present),
            Some(present)
        );
        assert_eq!(select_git_bash(candidates, |_| false), None);
    }

    #[test]
    fn session_resume_args_session_id_then_resume() {
        let preset = AgentPreset::claude();
        let mut inst = instance(&preset, None);
        // No session id yet → nothing to add.
        assert_eq!(session_resume_args(&preset, &inst), None);
        // First launch (not started): start the session with a chosen id.
        inst.session_id = Some("abc".to_string());
        assert_eq!(
            session_resume_args(&preset, &inst),
            Some(vec!["--session-id".to_string(), "abc".to_string()])
        );
        // Any later launch (started): resume by id — no on-disk probe, so a
        // not-yet-flushed session can't be mistaken for a fresh one.
        inst.session_started = true;
        assert_eq!(
            session_resume_args(&preset, &inst),
            Some(vec!["--resume".to_string(), "abc".to_string()])
        );
        // A non-resume agent (shell) never gets resume args.
        let shell = AgentPreset::shell();
        let mut s = instance(&shell, None);
        s.session_id = Some("abc".to_string());
        s.session_started = true;
        assert_eq!(session_resume_args(&shell, &s), None);
    }

    #[test]
    fn codex_preset_is_agent_minted_resume() {
        let c = AgentPreset::codex();
        assert_eq!(c.program.as_deref(), Some("codex"));
        assert!(c.session_id_flag.is_none());
        assert_eq!(c.resume_flag.as_deref(), Some("resume"));
        let mut inst = instance(&c, None);
        // First launch: bare — Codex mints its own id.
        assert_eq!(session_resume_args(&c, &inst), None);
        // After capture: resume subcommand + id.
        inst.session_id = Some("abc".to_string());
        inst.session_started = true;
        assert_eq!(
            session_resume_args(&c, &inst),
            Some(vec!["resume".to_string(), "abc".to_string()])
        );
    }

    #[test]
    fn codex_session_id_comes_from_uuid_terminal_title() {
        let codex = AgentPreset::codex();
        let id = Uuid::new_v4().to_string();
        assert_eq!(
            codex_session_hint_from_title(&codex, &format!(" {id} ")).as_deref(),
            Some(id.as_str())
        );
        let shortened = format!("{}...", &id[..29]);
        assert_eq!(
            codex_session_hint_from_title(&codex, &format!("{shortened} | Ready")).as_deref(),
            Some(shortened.as_str())
        );
        assert_eq!(
            codex_session_hint_from_title(&codex, "Review changes"),
            None
        );
        assert_eq!(
            codex_session_hint_from_title(&AgentPreset::claude(), &id),
            None
        );
    }

    #[test]
    fn codex_latest_session_id_picks_matching_cwd() {
        use std::io::Write;
        let tmp = std::env::temp_dir().join(format!("muxel-codex-test-{}", Uuid::new_v4()));
        let day = tmp
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("07")
            .join("09");
        std::fs::create_dir_all(&day).unwrap();
        let cwd = if cfg!(windows) {
            PathBuf::from(r"D:\dev\proj")
        } else {
            PathBuf::from("/home/u/proj")
        };
        let other = if cfg!(windows) {
            PathBuf::from(r"D:\other")
        } else {
            PathBuf::from("/home/u/other")
        };
        // Older matching session.
        let older = day.join("rollout-old-id-old.jsonl");
        let mut f = std::fs::File::create(&older).unwrap();
        writeln!(
            f,
            r#"{{"type":"session_meta","payload":{{"session_id":"id-old","cwd":"{}"}}}}"#,
            cwd.display().to_string().replace('\\', "\\\\")
        )
        .unwrap();
        // Newer matching session.
        let newer = day.join("rollout-new-id-new.jsonl");
        // Ensure newer mtime.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut f = std::fs::File::create(&newer).unwrap();
        writeln!(
            f,
            r#"{{"type":"session_meta","payload":{{"session_id":"id-new","cwd":"{}"}}}}"#,
            cwd.display().to_string().replace('\\', "\\\\")
        )
        .unwrap();
        // Different cwd — ignored.
        let distractor = day.join("rollout-other-id-other.jsonl");
        let mut f = std::fs::File::create(&distractor).unwrap();
        writeln!(
            f,
            r#"{{"type":"session_meta","payload":{{"session_id":"id-other","cwd":"{}"}}}}"#,
            other.display().to_string().replace('\\', "\\\\")
        )
        .unwrap();

        assert_eq!(
            codex_latest_session_id(&tmp, &cwd).as_deref(),
            Some("id-new")
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn truncated_codex_hint_resolves_one_matching_cwd_and_rejects_ambiguity() {
        let tmp = std::env::temp_dir().join(format!("muxel-codex-hint-{}", Uuid::new_v4()));
        let first = "019f95d7-db31-7db0-904d-9e08330e0000";
        let second = "019f95d7-db31-7db0-904d-9e08330e0001";
        let day = codex_sessions::directories(&tmp, first)[0].clone();
        let cwd = tmp.join("project");
        let other = tmp.join("other");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let hint = format!("{}...", &first[..29]);
        let write_rollout = |id: &str, recorded_cwd: &Path| {
            let meta = serde_json::json!({
                "type": "session_meta",
                "payload": { "session_id": id, "cwd": recorded_cwd }
            });
            std::fs::write(day.join(format!("rollout-{id}.jsonl")), meta.to_string()).unwrap();
        };

        write_rollout(first, &cwd);
        write_rollout(second, &other);
        assert_eq!(
            codex_session_id_from_hint(&tmp, &hint, &cwd).as_deref(),
            Some(first)
        );
        assert_eq!(
            codex_session_id_from_hint(&tmp, first, &cwd).as_deref(),
            Some(first)
        );

        write_rollout(second, &cwd);
        assert_eq!(codex_session_id_from_hint(&tmp, &hint, &cwd), None);
        assert_eq!(codex_session_id_from_hint(&tmp, "not-a-hint", &cwd), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_session_names_use_the_latest_valid_index_row() {
        use std::io::Write;

        let tmp = std::env::temp_dir().join(format!("muxel-codex-index-{}", Uuid::new_v4()));
        let index_dir = tmp.join(".codex");
        std::fs::create_dir_all(&index_dir).unwrap();
        let mut index = std::fs::File::create(index_dir.join("session_index.jsonl")).unwrap();
        writeln!(
            index,
            r#"{{"id":"session-a","thread_name":"First name","updated_at":"1"}}"#
        )
        .unwrap();
        writeln!(index, "not json").unwrap();
        writeln!(
            index,
            r#"{{"id":"session-b","thread_name":"Other name","updated_at":"2"}}"#
        )
        .unwrap();
        writeln!(
            index,
            r#"{{"id":"session-a","thread_name":"  foo  ","updated_at":"3"}}"#
        )
        .unwrap();
        writeln!(
            index,
            r#"{{"id":"session-a","thread_name":"   ","updated_at":"4"}}"#
        )
        .unwrap();

        let names = codex_session_names(&tmp).unwrap();
        assert_eq!(names.get("session-a").map(String::as_str), Some("foo"));
        assert_eq!(
            names.get("session-b").map(String::as_str),
            Some("Other name")
        );
        assert_eq!(names.len(), 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn paths_loosely_equal_respects_platform_case() {
        use std::path::Path;
        // A trailing separator is ignored on both platforms.
        assert!(super::paths_loosely_equal(
            Path::new("/x/proj/"),
            Path::new("/x/proj")
        ));
        // Case sensitivity follows the platform: Unix distinguishes `ProjA` from
        // `proja` (the old fallback wrongly lowercased and merged them); Windows
        // treats them as the same path. These paths don't exist, so this exercises
        // the canonicalize-failure fallback specifically.
        assert_eq!(
            super::paths_loosely_equal(Path::new("/x/ProjA"), Path::new("/x/proja")),
            cfg!(windows)
        );
    }

    #[test]
    fn claude_session_path_encodes_cwd() {
        use std::path::Path;
        let p = super::claude_session_path(
            Path::new("/home/u"),
            Path::new("/home/me/Projects/muxel"),
            "abc-123",
        );
        assert_eq!(
            p,
            Path::new("/home/u/.claude/projects/-home-me-Projects-muxel/abc-123.jsonl")
        );
        // A worktree path: '/' and '.' both collapse to '-' (so '/.' becomes '--').
        let w =
            super::claude_session_path(Path::new("/h"), Path::new("/home/me/.local/share/x"), "id");
        assert_eq!(
            w,
            Path::new("/h/.claude/projects/-home-me--local-share-x/id.jsonl")
        );
    }

    #[test]
    fn claude_session_lookup_survives_a_cross_project_cwd_move() {
        let root = std::env::temp_dir().join(format!("muxel-claude-find-{}", Uuid::new_v4()));
        let home = root.join("home");
        let original = root.join("original");
        let moved = root.join("moved-worktree");
        std::fs::create_dir_all(&moved).unwrap();
        let session_id = Uuid::new_v4().to_string();
        let moved_transcript = super::claude_session_path(&home, &moved, &session_id);
        std::fs::create_dir_all(moved_transcript.parent().unwrap()).unwrap();
        std::fs::write(
            &moved_transcript,
            format!(
                "{{\"type\":\"assistant\",\"cwd\":{:?}}}\n{{\"type\":\"relocated\",\"relocatedCwd\":{:?}}}\n{{\"type\":\"assistant\",\"cwd\":{:?}}}\n",
                original.to_string_lossy(),
                moved.to_string_lossy(),
                moved.join("nested-shell-cwd").to_string_lossy()
            ),
        )
        .unwrap();

        assert_eq!(
            super::find_claude_session_path(&home, Some(&original), &session_id).unwrap(),
            Some(moved_transcript.clone())
        );
        assert_eq!(
            super::claude_session_cwd(&moved_transcript).unwrap(),
            Some(moved.clone()),
            "resume must use Claude's relocated cwd, not the pane's original cwd"
        );

        let utf8_boundary = moved_transcript
            .parent()
            .unwrap()
            .join("utf8-boundary.jsonl");
        let final_record = format!(
            "{{\"type\":\"relocated\",\"relocatedCwd\":{:?}}}\n",
            moved.to_string_lossy()
        );
        let tail_bytes = 2 * 1024 * 1024;
        let mut contents = "🙂".as_bytes().to_vec();
        contents.extend(std::iter::repeat_n(
            b'x',
            tail_bytes + 1 - contents.len() - final_record.len() - 1,
        ));
        contents.push(b'\n');
        contents.extend_from_slice(final_record.as_bytes());
        std::fs::write(&utf8_boundary, contents).unwrap();
        assert_eq!(
            super::claude_session_cwd(&utf8_boundary).unwrap(),
            Some(moved.clone()),
            "a seek inside multi-byte UTF-8 must not hide the following cwd record"
        );

        let preferred_transcript = super::claude_session_path(&home, &original, &session_id);
        std::fs::create_dir_all(preferred_transcript.parent().unwrap()).unwrap();
        std::fs::write(&preferred_transcript, "{}\n").unwrap();
        assert_eq!(
            super::find_claude_session_path(&home, Some(&original), &session_id).unwrap(),
            Some(preferred_transcript)
        );
        assert!(
            super::find_claude_session_path(&home, None, "not-a-session-id")
                .unwrap()
                .is_none()
        );

        let nested_id = Uuid::new_v4().to_string();
        let nested = home
            .join(".claude/projects/project/nested")
            .join(format!("{nested_id}.jsonl"));
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "{}\n").unwrap();
        assert_eq!(
            super::find_claude_session_path(&home, None, &nested_id).unwrap(),
            None,
            "the global lookup must not recurse below direct project directories"
        );

        let broken_home = root.join("broken-home");
        std::fs::create_dir_all(broken_home.join(".claude")).unwrap();
        std::fs::write(broken_home.join(".claude/projects"), "not a directory").unwrap();
        assert!(
            super::find_claude_session_path(&broken_home, None, &session_id).is_err(),
            "an unreadable session store must not look like a confirmed miss"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_claude_transcript_is_found_in_a_project_folder_that_is_a_link() {
        let root = std::env::temp_dir().join(format!("muxel-claude-link-{}", Uuid::new_v4()));
        let projects = root.join("projects");
        let elsewhere = root.join("elsewhere");
        let session_id = Uuid::new_v4();
        let transcript = format!("{session_id}.jsonl");
        for folder in [&projects, &elsewhere] {
            std::fs::create_dir_all(folder).unwrap();
        }
        // No project, such as the .DS_Store that macOS leaves.
        std::fs::write(projects.join("a file"), "").unwrap();
        std::fs::write(elsewhere.join(&transcript), "{}\n").unwrap();
        let link = projects.join("linked");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        // A junction needs no rights, as a symlink does there.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                .args([&link, &elsewhere])
                .output()
                .unwrap()
                .status
                .success()
        );
        let found: Vec<_> = super::claude_transcripts(&projects, session_id)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(found, [link.join(transcript)]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_flag_appends_flag_and_prompt() {
        let r = resolve_launch(&instance(&AgentPreset::claude(), Some("be terse")));
        assert_eq!(r.program.as_deref(), Some("claude"));
        assert_eq!(
            r.args,
            vec!["--append-system-prompt".to_string(), "be terse".to_string()]
        );
        assert_eq!(r.startup_input, None);
    }

    #[test]
    fn type_in_sets_startup_input() {
        let r = resolve_launch(&instance(&AgentPreset::opencode(), Some("hello there")));
        assert_eq!(r.program.as_deref(), Some("opencode"));
        assert!(r.args.is_empty());
        assert_eq!(r.startup_input.as_deref(), Some("hello there"));
    }

    #[test]
    fn type_in_does_not_submit_another_user_turn_on_resume() {
        let r = resolve_launch_for_session(
            &instance(&AgentPreset::opencode(), Some("hello there")),
            true,
        );
        assert!(r.args.is_empty());
        assert_eq!(r.startup_input, None);
    }

    #[test]
    fn cli_flag_remains_launch_configuration_on_resume() {
        let r =
            resolve_launch_for_session(&instance(&AgentPreset::claude(), Some("be terse")), true);
        assert_eq!(
            r.args,
            vec!["--append-system-prompt".to_string(), "be terse".to_string()]
        );
        assert_eq!(r.startup_input, None);
    }

    #[test]
    fn prompt_transports_keep_multiline_bundles_to_one_turn() {
        let cli = resolve_launch(&instance(&AgentPreset::claude(), Some("one\n\ntwo")));
        assert_eq!(cli.args.last().map(String::as_str), Some("one two"));
        let typed = resolve_launch(&instance(&AgentPreset::opencode(), Some("one\n\ntwo")));
        assert_eq!(typed.startup_input.as_deref(), Some("one two"));
    }

    #[test]
    fn codex_developer_instructions_reach_codex_exactly() {
        assert_eq!(
            codex_developer_instructions_override("open \"D:\\dev\\x\"\nnext"),
            "developer_instructions='''open \"D:\\dev\\x\" next'''"
        );
        for text in [
            "42",
            "true",
            "[] # x",
            "\"Move fast\" # Rules",
            "it's",
            "ends in '",
            "ends in ''",
            "'starts and ends'",
            "''twice''",
            "a ''' b \\ \"c\"",
            "'''",
            "bell\u{7} and '''",
            "C:\\new\\table 100%",
            "é 漢 😀",
        ] {
            let argument = codex_developer_instructions_override(text);
            let table: toml::Table = toml::from_str(&argument).expect(text);
            assert_eq!(
                table["developer_instructions"].as_str(),
                Some(text),
                "{argument}"
            );
        }
    }

    #[test]
    fn combines_custom_prompt_and_capabilities_once_for_any_transport() {
        let mut prompt = Some("custom rules".to_string());
        append_agent_instruction(&mut prompt, "file links".to_string());
        append_agent_instruction(&mut prompt, "project memory".to_string());
        assert_eq!(
            prompt.as_deref(),
            Some("custom rules\n\nfile links\n\nproject memory")
        );
    }

    #[test]
    fn no_prompt_injects_nothing() {
        let r = resolve_launch(&instance(&AgentPreset::claude(), None));
        assert!(r.args.is_empty());
        assert_eq!(r.startup_input, None);
    }

    #[test]
    fn empty_prompt_injects_nothing() {
        let r = resolve_launch(&instance(&AgentPreset::opencode(), Some("")));
        assert_eq!(r.startup_input, None);
    }

    #[test]
    fn shell_has_no_program() {
        let r = resolve_launch(&instance(
            &AgentPreset::shell(),
            Some("ignored-no-injection"),
        ));
        assert_eq!(r.program, None);
        assert!(r.args.is_empty());
        assert_eq!(r.startup_input, None);
    }

    #[test]
    fn compose_args_orders_model_effort_extra() {
        let mut p = AgentPreset::claude();
        p.model = Some("claude-opus-4-8".into());
        p.effort = Some("high".into());
        p.effort_flag = Some("--effort".into());
        p.args = vec!["--foo".into(), "bar".into()];
        assert_eq!(
            p.compose_args(),
            vec![
                "--model",
                "claude-opus-4-8",
                "--effort",
                "high",
                "--foo",
                "bar"
            ]
        );
    }

    #[test]
    fn blank_program_keeps_only_extra_args() {
        let mut preset = AgentPreset::claude();
        preset.model = Some("small".into());
        preset.effort = Some("low".into());
        // A word explicitly entered in Extra arguments always belongs to the user.
        preset.args = vec!["--model".into(), "my value".into()];
        let program = preset.program.take();
        let pane = Instance::from_preset(Uuid::new_v4(), &preset);
        assert_eq!(pane.args, ["--model", "my value"]);

        preset.program = program;
        let agent = Instance::from_preset(Uuid::new_v4(), &preset);
        assert_eq!(
            agent.args,
            ["--model", "small", "--effort", "low", "--model", "my value"]
        );
    }

    #[test]
    fn compose_args_skips_unset_model_and_effort() {
        // Configured flags without values add no arguments.
        assert!(AgentPreset::claude().compose_args().is_empty());
    }

    #[test]
    fn launch_param_labels() {
        assert_eq!(LaunchParam::Model.label(), "Model");
        assert_eq!(LaunchParam::Effort.label(), "Effort");
    }

    #[test]
    fn launch_value_ok_edge_cases() {
        let longest = "a".repeat(64);
        let too_long = "a".repeat(65);
        for good in [
            "o",
            "opus",
            "claude-opus-4-8",
            "gpt-5.1:high",
            "provider/model@2+x_y",
            "x-",
            longest.as_str(),
        ] {
            assert!(launch_value_ok(good), "{good:?} should be accepted");
        }
        for bad in [
            "",
            too_long.as_str(),
            "-x",
            "-",
            "--dangerously-skip-permissions",
            "two words",
            " opus",
            "opus\n",
            "o\0pus",
            "modèl",
            "模型",
            "a=b",
            "a;b",
        ] {
            assert!(!launch_value_ok(bad), "{bad:?} should be refused");
        }
    }

    #[test]
    fn launch_overrides_with_nothing_to_set_is_an_identical_clone() {
        let mut preset = AgentPreset::claude();
        preset.model = Some("old-model".into());
        preset.effort = Some("low".into());
        preset.args = vec!["--model".into(), "kept".into()];
        assert_eq!(preset.with_launch_overrides(None, None), Ok(preset.clone()));
        // Nothing is asked of a preset that couldn't take a value, either.
        let shell = AgentPreset::shell();
        assert_eq!(shell.with_launch_overrides(None, None), Ok(shell.clone()));
    }

    #[test]
    fn launch_overrides_refuse_bad_values_for_both_parameters() {
        let preset = AgentPreset::claude();
        for value in ["", "-x", "--dangerously-skip-permissions", "a b"] {
            assert_eq!(
                preset.with_launch_overrides(Some(value), None),
                Err(OverrideError::BadValue(LaunchParam::Model)),
                "{value:?}"
            );
            assert_eq!(
                preset.with_launch_overrides(None, Some(value)),
                Err(OverrideError::BadValue(LaunchParam::Effort)),
                "{value:?}"
            );
        }
        // The value is judged before the preset: no program and no flag still
        // report the bad value.
        let mut shell = AgentPreset::shell();
        shell.model_flag = None;
        assert_eq!(
            shell.with_launch_overrides(Some("-x"), None),
            Err(OverrideError::BadValue(LaunchParam::Model))
        );
    }

    #[test]
    fn launch_overrides_need_a_program_for_both_parameters() {
        // The default shell has a program of `None` (and no flags either, so
        // this also shows the program is checked before the flag).
        let shell = AgentPreset::shell();
        assert_eq!(
            shell.with_launch_overrides(Some("opus"), None),
            Err(OverrideError::NoProgram(LaunchParam::Model))
        );
        assert_eq!(
            shell.with_launch_overrides(None, Some("high")),
            Err(OverrideError::NoProgram(LaunchParam::Effort))
        );
        let programless_claude = AgentPreset {
            program: None,
            ..AgentPreset::claude()
        };
        assert_eq!(
            programless_claude.with_launch_overrides(Some("opus"), Some("high")),
            Err(OverrideError::NoProgram(LaunchParam::Model))
        );
    }

    #[test]
    fn launch_overrides_need_a_filled_in_flag_for_both_parameters() {
        for missing in [None, Some(String::new()), Some("  ".to_string())] {
            let mut preset = AgentPreset::claude();
            preset.model_flag = missing.clone();
            assert_eq!(
                preset.with_launch_overrides(Some("opus"), None),
                Err(OverrideError::NoFlag(LaunchParam::Model)),
                "{missing:?}"
            );
            // The other parameter is unaffected by it.
            assert!(preset.with_launch_overrides(None, Some("high")).is_ok());

            let mut preset = AgentPreset::claude();
            preset.effort_flag = missing.clone();
            assert_eq!(
                preset.with_launch_overrides(None, Some("high")),
                Err(OverrideError::NoFlag(LaunchParam::Effort)),
                "{missing:?}"
            );
            assert!(preset.with_launch_overrides(Some("opus"), None).is_ok());
        }
    }

    #[test]
    fn launch_overrides_refuse_a_flag_already_in_extra_args() {
        use LaunchParam::{Effort, Model};
        for (args, model_flag, effort_flag, taken) in [
            (&["--model", "mine"][..], "--model", "--effort", Model),
            (&["--model=mine"][..], "--model", "--effort", Model),
            (&["--model=mine"][..], "--model={}", "--effort", Model),
            (&["--effort", "mine"][..], "--model", "--effort", Effort),
            (&["--effort=mine"][..], "--model", "--effort={}", Effort),
            (
                &["-c", "model_reasoning_effort=low"][..],
                "--model",
                "--config=model_reasoning_effort={}",
                Effort,
            ),
        ] {
            let mut preset = AgentPreset::claude();
            preset.model_flag = Some(model_flag.into());
            preset.effort_flag = Some(effort_flag.into());
            preset.args = args.iter().map(ToString::to_string).collect();
            let model = preset.with_launch_overrides(Some("opus"), None);
            let effort = preset.with_launch_overrides(None, Some("high"));
            // Only the parameter whose flag the user already wrote is refused.
            let (refused, allowed) = match taken {
                Model => (model, effort),
                Effort => (effort, model),
            };
            assert_eq!(refused, Err(OverrideError::NoFlag(taken)), "{args:?}");
            assert!(allowed.is_ok(), "{args:?}");
        }
    }

    #[test]
    fn launch_overrides_check_model_before_effort() {
        let mut preset = AgentPreset::claude();
        preset.model_flag = None;
        assert_eq!(
            preset.with_launch_overrides(Some("opus"), Some("-x")),
            Err(OverrideError::NoFlag(LaunchParam::Model))
        );
        preset.model_flag = default_model_flag();
        assert_eq!(
            preset.with_launch_overrides(Some("opus"), Some("-x")),
            Err(OverrideError::BadValue(LaunchParam::Effort))
        );
    }

    #[test]
    fn launch_overrides_show_up_in_compose_args_for_separate_and_inline_flags() {
        let mut preset = AgentPreset::claude();
        preset.model = Some("old-model".into());
        preset.args = vec!["--verbose".into()];
        let separate = preset
            .with_launch_overrides(Some("claude-opus-4-8"), Some("high"))
            .unwrap();
        assert_eq!(separate.model.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(separate.effort.as_deref(), Some("high"));
        assert_eq!(
            separate.compose_args(),
            [
                "--model",
                "claude-opus-4-8",
                "--effort",
                "high",
                "--verbose"
            ]
        );
        // Only the copy changed.
        assert_eq!(preset.model.as_deref(), Some("old-model"));
        assert_eq!(preset.effort, None);

        preset.model_flag = Some("--model={}".into());
        preset.effort_flag = Some("--config=model_reasoning_effort={}".into());
        let inline = preset
            .with_launch_overrides(Some("gpt-5.1"), Some("xhigh"))
            .unwrap();
        assert_eq!(
            inline.compose_args(),
            [
                "--model=gpt-5.1",
                "--config=model_reasoning_effort=xhigh",
                "--verbose"
            ]
        );
    }

    #[test]
    fn launch_overrides_leave_the_other_value_alone() {
        let mut preset = AgentPreset::claude();
        preset.model = Some("kept-model".into());
        preset.effort = Some("kept-effort".into());
        let only_model = preset.with_launch_overrides(Some("new"), None).unwrap();
        assert_eq!(only_model.model.as_deref(), Some("new"));
        assert_eq!(only_model.effort.as_deref(), Some("kept-effort"));
        let only_effort = preset.with_launch_overrides(None, Some("new")).unwrap();
        assert_eq!(only_effort.model.as_deref(), Some("kept-model"));
        assert_eq!(only_effort.effort.as_deref(), Some("new"));
    }

    #[test]
    fn ollama_code_runs_an_agent_with_a_model() {
        let p = AgentPreset::ollama_code();
        assert_eq!(p.program.as_deref(), Some("ollama"));
        // `--model` must follow the `launch` subcommand + agent, so the whole line
        // lives in args (the model field can't place the flag after them).
        let r = resolve_launch(&instance(&p, None));
        assert_eq!(r.program.as_deref(), Some("ollama"));
        assert_eq!(r.args, ["launch", "opencode", "--model", "glm-5.2:cloud"]);
        // It's part of the seeded defaults so existing users get it on upgrade.
        assert!(
            AgentPreset::defaults()
                .iter()
                .any(|p| p.name == "Ollama Code")
        );
    }

    #[test]
    fn resolve_launch_carries_env() {
        let mut i = Instance::from_preset(Uuid::new_v4(), &AgentPreset::shell());
        i.env = vec![EnvVar {
            key: "FOO".into(),
            value: "bar".into(),
        }];
        let r = resolve_launch(&i);
        assert_eq!(r.env, vec![("FOO".to_string(), "bar".to_string())]);
    }

    #[test]
    fn memory_instruction_carries_path_and_guidance() {
        let s = memory_instruction("/srv/app/.muxel/MEMORY.md");
        assert!(s.contains("/srv/app/.muxel/MEMORY.md"));
        assert!(s.contains("grep"));
        assert!(s.contains("## "));
    }

    #[test]
    fn memory_reference_is_relative_when_the_agent_starts_at_the_project_root() {
        assert_eq!(
            memory_reference("/srv/app", Some("/srv/app")),
            ".muxel/MEMORY.md"
        );
        // No cwd recorded → the agent runs at the root by default.
        assert_eq!(memory_reference("/srv/app", None), ".muxel/MEMORY.md");
        // A trailing slash on either side is still the same directory.
        assert_eq!(
            memory_reference("/srv/app/", Some("/srv/app")),
            ".muxel/MEMORY.md"
        );
    }

    #[test]
    fn memory_reference_stays_absolute_for_a_worktree_cwd() {
        // The memory file lives at the project root, outside the worktree, so a
        // relative path would not resolve from there.
        assert_eq!(
            memory_reference("/srv/app", Some("/srv/worktrees/app-feature")),
            "/srv/app/.muxel/MEMORY.md"
        );
    }

    /// Regression: the instruction goes into the agent's argv, and `pkill -f` matches
    /// argv. If the project's path is in there, an agent running `pkill -f <project>`
    /// (a routine "kill my dev server" cleanup) SIGKILLs every pane in the project,
    /// its own included — four at once, indistinguishable from four crashes.
    #[test]
    fn memory_instruction_keeps_the_project_name_out_of_argv() {
        let root = "/home/me/Projects/webapp";
        let s = memory_instruction(&memory_reference(root, Some(root)));
        assert!(
            !s.contains("webapp"),
            "project name leaked into the agent's argv: {s}"
        );
    }

    #[test]
    fn accomplishments_instruction_says_append_never_read() {
        let s = accomplishments_instruction(".muxel/ACCOMPLISHMENTS.md", "claude");
        assert!(s.contains("Don't read it"));
        assert!(s.contains(">> .muxel/ACCOMPLISHMENTS.md"));
        assert!(
            s.contains("| claude | #KEY'"),
            "muxel fills in the agent: {s}"
        );
        assert!(s.contains("same #KEY"), "says how to correct an entry: {s}");
        // The line template parses as the format the log model reads.
        let line = "- 2026-10-20 | fix | Fixed it | claude | #fixed-it";
        let e = crate::accomplishments::parse_line(line).expect("parses");
        assert_eq!(e.agent.as_deref(), Some("claude"));
        assert_eq!(e.key.as_deref(), Some("fixed-it"));
    }

    #[test]
    fn reminders_instruction_says_append_never_read() {
        let s = reminders_instruction(".muxel/REMINDERS.md", "claude");
        assert!(s.contains("without reading it"));
        assert!(s.contains(">> .muxel/REMINDERS.md"));
        assert!(
            s.contains("| claude | #KEY'"),
            "muxel fills in the agent: {s}"
        );
        assert!(s.contains("- cancel | #KEY"), "says how to cancel: {s}");
        // The template, filled in the way `date %z` writes it, parses.
        let line = "- 2026-11-16 15:00 -0500 | Check the deploy | claude | #deploy";
        let zone = crate::reminders::FixedZone(0);
        match crate::reminders::parse_line(line, &zone) {
            Some(crate::reminders::Line::Reminder(r)) => {
                assert_eq!(r.agent.as_deref(), Some("claude"));
                assert_eq!(r.key.as_deref(), Some("deploy"));
                assert!(r.due.is_some());
            }
            other => panic!("didn't parse: {other:?}"),
        }
    }

    #[test]
    fn accomplishments_reference_follows_the_memory_rules() {
        let root = "/home/me/Projects/webapp";
        let rel = muxel_file_reference(root, Some(root), ACCOMPLISHMENTS_FILE);
        assert_eq!(rel, ".muxel/ACCOMPLISHMENTS.md");
        let s = accomplishments_instruction(&rel, "codex");
        assert!(!s.contains("webapp"), "project name leaked: {s}");
        assert_eq!(
            muxel_file_reference(root, Some("/srv/worktrees/x"), ACCOMPLISHMENTS_FILE),
            "/home/me/Projects/webapp/.muxel/ACCOMPLISHMENTS.md"
        );
    }
}
