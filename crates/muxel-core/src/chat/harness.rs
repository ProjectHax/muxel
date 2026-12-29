//! The CLIs a chat can use, and the command that answers one message with each.
//!
//! Every command turns the CLI's own tools off. The flags that do it were checked
//! against the real CLIs (Claude 2.1.355, Codex 0.179.0, opencode 1.19.4, Grok
//! 1.0.112, Pi 1.10.0), and [`super::stream::Reply`] is the check behind them: a
//! reply that reports a tool it wasn't given ends the turn.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::ChatPicks;

/// The agent opencode answers a chat with, defined for the one run.
const OPENCODE_AGENT: &str = "muxel-chat";

/// What Codex has on that a chat doesn't use. Codex refuses to start over a name
/// it doesn't know, so only what gives the model a tool or runs something is here.
/// `apply_patch` can't be turned off; the read-only sandbox refuses it.
const CODEX_FEATURES_OFF: [&str; 7] = [
    "shell_tool",
    "unified_exec",
    "view_image",
    "hooks",
    "apps",
    "plugins",
    "multi_agent",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Harness {
    #[default]
    Claude,
    Codex,
    Opencode,
    Grok,
    Pi,
}

/// An image sent with a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatImage {
    pub path: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// The CLI session a turn runs in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnSession {
    /// A new one, with this id where the CLI lets muxel choose it.
    New(Uuid),
    Resume(String),
}

/// One message to answer.
#[derive(Clone, Debug)]
pub struct TurnRequest<'a> {
    pub picks: &'a ChatPicks,
    pub session: TurnSession,
    pub prompt: &'a str,
    pub images: &'a [ChatImage],
    pub system_prompt: &'a str,
    /// A file that holds `system_prompt`: command lines are visible to every
    /// program, short on Windows, and re-read by its batch scripts.
    pub system_prompt_file: &'a str,
    /// The empty folder the CLI runs in.
    pub cwd: &'a str,
    /// Where Pi keeps the sessions of chats.
    pub pi_sessions: &'a str,
}

/// A process to run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliCommand {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Written to its standard input, which then ends.
    pub stdin: String,
}

impl Harness {
    pub const ALL: [Self; 5] = [
        Self::Claude,
        Self::Codex,
        Self::Opencode,
        Self::Grok,
        Self::Pi,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Opencode => "opencode",
            Self::Grok => "Grok",
            Self::Pi => "Pi",
        }
    }

    /// The program's name on `PATH`.
    pub fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Grok => "grok",
            Self::Pi => "pi",
        }
    }

    /// It takes images with a message.
    pub fn takes_images(self) -> bool {
        // Grok's only way in is a command line argument, too short for a photo.
        self != Self::Grok
    }

    /// It has web tools of its own.
    pub fn has_web(self) -> bool {
        self != Self::Pi
    }

    /// The command that signs in, for a CLI that says it isn't.
    pub fn sign_in_command(self) -> &'static str {
        match self {
            Self::Claude => "claude auth login",
            Self::Codex => "codex login",
            Self::Opencode => "opencode auth login",
            Self::Grok => "grok login",
            Self::Pi => "pi",
        }
    }

    /// The thinking levels to offer for a model whose CLI doesn't list them.
    pub fn usual_efforts(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["low", "medium", "high", "xhigh", "max"],
            Self::Codex => &["low", "medium", "high", "xhigh"],
            // Every opencode model has its own set, and may have none.
            Self::Opencode => &[],
            Self::Grok => &["low", "medium", "high", "xhigh"],
            Self::Pi => &["off", "minimal", "low", "medium", "high", "xhigh", "max"],
        }
    }

    /// Whether what a failed resume printed says the CLI no longer has the
    /// session. Pi never says so: it starts a new one under the same id, so its
    /// session file is looked for before resuming.
    pub fn is_lost_session(self, said: &str) -> bool {
        let sign = match self {
            Self::Claude => "No conversation found with session ID",
            Self::Codex => "no rollout found for thread id",
            Self::Opencode => "Session not found",
            Self::Grok => "No saved copy of session",
            Self::Pi => return false,
        };
        said.contains(sign)
    }

    /// The CLI that `program`, a preset's, runs: a name, or a path to it.
    pub fn of_program(program: &str) -> Option<Self> {
        let name = program.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
        let name = [".exe", ".cmd", ".bat"]
            .iter()
            .find_map(|end| name.strip_suffix(end))
            .unwrap_or(&name);
        Self::ALL.into_iter().find(|h| h.program() == name)
    }

    /// The command that answers one message.
    pub fn turn(self, turn: &TurnRequest) -> CliCommand {
        match self {
            Self::Claude => claude(turn),
            Self::Codex => codex(turn),
            Self::Opencode => opencode(turn),
            Self::Grok => grok(turn),
            Self::Pi => pi(turn),
        }
    }

    /// The command that prints the CLI's models, for [`super::models::parse`].
    /// None of them asks a model anything.
    pub fn list_models(self) -> CliCommand {
        let (args, stdin): (&[&str], String) = match self {
            // The request the Agent SDK opens a session with. Its answer lists
            // the models the account may use.
            Self::Claude => (
                &[
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--safe-mode",
                    "--strict-mcp-config",
                    "--tools",
                    "",
                    "--no-session-persistence",
                ],
                format!(
                    "{}\n",
                    json!({
                        "type": "control_request",
                        "request_id": "muxel-models",
                        "request": { "subtype": "initialize" },
                    })
                ),
            ),
            Self::Codex => (&["debug", "models"], String::new()),
            Self::Opencode => (&["models", "--verbose"], String::new()),
            Self::Grok => (&["models"], String::new()),
            Self::Pi => (&["--list-models"], String::new()),
        };
        CliCommand {
            args: args.iter().map(|a| a.to_string()).collect(),
            env: Vec::new(),
            stdin,
        }
    }
}

/// Whether a failure reads as if the CLI isn't signed in. Only for a hint beside
/// its own words.
pub fn looks_signed_out(said: &str) -> bool {
    let said = said.to_lowercase();
    [
        "401",
        "unauthorized",
        "not logged in",
        "log in",
        "/login",
        "sign in",
        "oauth",
        "token refresh",
        "refresh token",
        "api key",
        "authenticat",
    ]
    .iter()
    .any(|sign| said.contains(sign))
}

/// An argument list under construction.
#[derive(Default)]
struct Args(Vec<String>);

impl Args {
    fn all(mut self, args: &[&str]) -> Self {
        self.0.extend(args.iter().map(|a| a.to_string()));
        self
    }

    /// `flag value`, when there is a value.
    fn opt(self, flag: &str, value: Option<&str>) -> Self {
        match value.filter(|v| !v.is_empty()) {
            Some(value) => self.all(&[flag, value]),
            None => self,
        }
    }
}

fn claude(turn: &TurnRequest) -> CliCommand {
    let tools = if turn.picks.web {
        "WebSearch,WebFetch"
    } else {
        ""
    };
    let mut args = Args::default()
        .all(&[
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--safe-mode",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--tools",
            tools,
            "--permission-prompts",
            "none",
            "--thinking-display",
            "summarized",
            "--system-prompt-file",
            turn.system_prompt_file,
        ])
        .opt("--allowedTools", Some(tools))
        .opt("--model", turn.picks.model.as_deref())
        .opt("--effort", turn.picks.effort.as_deref());
    args = match &turn.session {
        TurnSession::New(id) => args.all(&["--session-id", &id.to_string()]),
        TurnSession::Resume(id) => args.all(&["--resume", id]),
    };
    let mut content: Vec<serde_json::Value> = turn
        .images
        .iter()
        .map(|image| {
            json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": image.mime,
                    "data": base64::engine::general_purpose::STANDARD.encode(&image.data),
                },
            })
        })
        .collect();
    // An empty text block is an error.
    if !turn.prompt.is_empty() {
        content.push(json!({ "type": "text", "text": turn.prompt }));
    }
    CliCommand {
        args: args.0,
        env: Vec::new(),
        stdin: format!(
            "{}\n",
            json!({ "type": "user", "message": { "role": "user", "content": content } })
        ),
    }
}

fn codex(turn: &TurnRequest) -> CliCommand {
    let effort = turn
        .picks
        .effort
        .as_ref()
        .map(|effort| format!("model_reasoning_effort={effort}"));
    // Unquoted: a value that isn't TOML is taken as the text it is, and quotes
    // don't survive codex.cmd on Windows.
    let instructions = format!("model_instructions_file={}", turn.system_prompt_file);
    let web = if turn.picks.web {
        "web_search=live"
    } else {
        "web_search=disabled"
    };
    let mut args = Args::default().all(&[
        "exec",
        "--json",
        "--skip-git-repo-check",
        "--ignore-user-config",
        "--ignore-rules",
        "-s",
        "read-only",
        "-C",
        turn.cwd,
        "-c",
        "approval_policy=never",
        "-c",
        &instructions,
        "-c",
        web,
        "-c",
        "skills.include_instructions=false",
        "-c",
        "include_environment_context=false",
        "-c",
        "include_permissions_instructions=false",
        "-c",
        "project_doc_max_bytes=0",
    ]);
    for feature in CODEX_FEATURES_OFF {
        args = args.all(&["-c", &format!("features.{feature}=false")]);
    }
    args = args
        .opt("-m", turn.picks.model.as_deref())
        .opt("-c", effort.as_deref());
    if let TurnSession::Resume(id) = &turn.session {
        args = args.all(&["resume", id]);
    }
    for image in turn.images {
        args = args.all(&["-i", &image.path]);
    }
    CliCommand {
        // `-i` takes every argument up to `--`.
        args: args.all(&["--", "-"]).0,
        env: Vec::new(),
        stdin: turn.prompt.to_string(),
    }
}

fn opencode(turn: &TurnRequest) -> CliCommand {
    let mut permission = serde_json::Map::new();
    permission.insert("*".into(), json!("deny"));
    if turn.picks.web {
        permission.insert("webfetch".into(), json!("allow"));
        permission.insert("websearch".into(), json!("allow"));
    }
    let config = json!({
        "agent": {
            OPENCODE_AGENT: {
                "mode": "primary",
                "prompt": turn.system_prompt,
                "permission": permission,
            },
        },
    });
    let mut args = Args::default().all(&["run"]);
    for image in turn.images {
        args = args.all(&["-f", &image.path]);
    }
    args = args
        .all(&[
            "--pure",
            "--format",
            "json",
            "--thinking",
            "--agent",
            OPENCODE_AGENT,
        ])
        .opt("-m", turn.picks.model.as_deref())
        .opt("--variant", turn.picks.effort.as_deref());
    args = match &turn.session {
        // Without a title it asks a model for one.
        TurnSession::New(_) => args.all(&["--title", "muxel chat"]),
        TurnSession::Resume(id) => args.all(&["-s", id]),
    };
    CliCommand {
        args: args.0,
        env: vec![("OPENCODE_CONFIG_CONTENT".into(), config.to_string())],
        stdin: turn.prompt.to_string(),
    }
}

fn grok(turn: &TurnRequest) -> CliCommand {
    let mut args = Args::default().all(&[
        "-p",
        "--output-format",
        "streaming-json",
        "--system-prompt-file",
        turn.system_prompt_file,
        "--no-subagents",
        "--no-memory",
        "--no-plan",
        "--no-auto-update",
        "--permission-mode",
        "dontAsk",
    ]);
    for tool in ["Bash", "Edit", "Write", "Read", "Grep", "MCPTool"] {
        args = args.all(&["--deny", tool]);
    }
    args = if turn.picks.web {
        args.all(&[
            "--tools",
            "web_search,web_fetch",
            "--disallowed-tools",
            "search_tool,use_tool",
        ])
    } else {
        // An empty `--tools` means all of them, so: one, and then not that one.
        args.all(&[
            "--disable-web-search",
            "--deny",
            "WebFetch",
            "--tools",
            "todo_write",
            "--disallowed-tools",
            "todo_write,search_tool,use_tool",
        ])
    };
    args = args
        .opt("-m", turn.picks.model.as_deref())
        .opt("--effort", turn.picks.effort.as_deref());
    args = match &turn.session {
        TurnSession::New(id) => args.all(&["-s", &id.to_string()]),
        TurnSession::Resume(id) => args.all(&["-r", id]),
    };
    CliCommand {
        args: args.0,
        env: Vec::new(),
        stdin: turn.prompt.to_string(),
    }
}

fn pi(turn: &TurnRequest) -> CliCommand {
    let session = match &turn.session {
        TurnSession::New(id) => id.to_string(),
        TurnSession::Resume(id) => id.clone(),
    };
    let mut args = Args::default()
        .all(&[
            "--mode",
            "json",
            "--no-tools",
            "--no-extensions",
            "--no-mcp",
            "--no-skills",
            "--no-prompt-templates",
            "--no-context-files",
            "--no-approve",
            "--session-dir",
            turn.pi_sessions,
            "--session-id",
            &session,
            "--system-prompt",
            turn.system_prompt_file,
        ])
        .opt("--model", turn.picks.model.as_deref())
        .opt("--thinking", turn.picks.effort.as_deref());
    for image in turn.images {
        args = args.all(&[&format!("@{}", image.path)]);
    }
    CliCommand {
        args: args.0,
        env: Vec::new(),
        stdin: turn.prompt.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{ChatImage, ChatPicks, CliCommand, Harness, TurnRequest, TurnSession};
    use uuid::Uuid;

    const ID: Uuid = Uuid::from_u128(7);

    fn command(harness: Harness, change: impl FnOnce(&mut ChatPicks)) -> CliCommand {
        with(harness, change, TurnSession::New(ID), &[])
    }

    fn with(
        harness: Harness,
        change: impl FnOnce(&mut ChatPicks),
        session: TurnSession,
        images: &[ChatImage],
    ) -> CliCommand {
        let mut picks = ChatPicks::new(harness);
        change(&mut picks);
        harness.turn(&TurnRequest {
            picks: &picks,
            session,
            prompt: "--help \"me\"",
            images,
            system_prompt: "Be brief.",
            system_prompt_file: "/data/sys.md",
            cwd: "/data/cwd",
            pi_sessions: "/data/pi",
        })
    }

    fn image() -> ChatImage {
        ChatImage {
            path: "/data/a b.png".into(),
            mime: "image/png".into(),
            data: vec![1, 2, 3],
        }
    }

    fn line(command: &CliCommand) -> String {
        command
            .args
            .iter()
            .map(|a| if a.is_empty() { "''" } else { a })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn claude_has_no_tools() {
        assert_eq!(
            line(&command(Harness::Claude, |_| {})),
            "-p --input-format stream-json --output-format stream-json --verbose \
             --include-partial-messages --safe-mode --strict-mcp-config \
             --disable-slash-commands --tools '' --permission-prompts none \
             --thinking-display summarized --system-prompt-file /data/sys.md \
             --session-id 00000000-0000-0000-0000-000000000007"
        );
    }

    #[test]
    fn claude_web_search_allows_only_the_web_tools() {
        let line = line(&command(Harness::Claude, |p| p.web = true));
        assert!(line.contains("--tools WebSearch,WebFetch --permission-prompts none"));
        assert!(line.contains("--allowedTools WebSearch,WebFetch"));
    }

    #[test]
    fn codex_can_only_read_and_has_no_shell() {
        assert_eq!(
            line(&command(Harness::Codex, |p| p.effort = Some("high".into()))),
            "exec --json --skip-git-repo-check --ignore-user-config --ignore-rules -s read-only \
             -C /data/cwd -c approval_policy=never -c model_instructions_file=/data/sys.md \
             -c web_search=disabled -c skills.include_instructions=false \
             -c include_environment_context=false -c include_permissions_instructions=false \
             -c project_doc_max_bytes=0 -c features.shell_tool=false \
             -c features.unified_exec=false -c features.view_image=false \
             -c features.hooks=false -c features.apps=false -c features.plugins=false \
             -c features.multi_agent=false -c model_reasoning_effort=high -- -"
        );
        assert!(line(&command(Harness::Codex, |p| p.web = true)).contains("-c web_search=live"));
    }

    #[test]
    fn codex_images_come_after_the_session_and_before_the_prompt() {
        let command = with(
            Harness::Codex,
            |_| {},
            TurnSession::Resume("t".into()),
            &[image()],
        );
        assert!(line(&command).ends_with("resume t -i /data/a b.png -- -"));
    }

    #[test]
    fn opencode_answers_with_an_agent_that_may_use_nothing() {
        let command = command(Harness::Opencode, |p| {
            p.model = Some("zai/glm".into());
            p.effort = Some("low".into());
        });
        assert_eq!(
            line(&command),
            "run --pure --format json --thinking --agent muxel-chat -m zai/glm --variant low \
             --title muxel chat"
        );
        let config: serde_json::Value = serde_json::from_str(&command.env[0].1).unwrap();
        let agent = &config["agent"]["muxel-chat"];
        assert_eq!(command.env[0].0, "OPENCODE_CONFIG_CONTENT");
        assert_eq!(agent["permission"], serde_json::json!({ "*": "deny" }));
        assert_eq!(agent["prompt"], "Be brief.");
    }

    #[test]
    fn opencode_applies_the_last_rule_that_matches_so_web_comes_after_deny() {
        let command = command(Harness::Opencode, |p| p.web = true);
        assert!(
            command.env[0]
                .1
                .contains(r#""permission":{"*":"deny","webfetch":"allow","websearch":"allow"}"#),
            "{}",
            command.env[0].1
        );
    }

    #[test]
    fn grok_is_left_with_no_tools() {
        assert_eq!(
            line(&command(Harness::Grok, |_| {})),
            "-p --output-format streaming-json --system-prompt-file /data/sys.md --no-subagents \
             --no-memory --no-plan --no-auto-update --permission-mode dontAsk --deny Bash \
             --deny Edit --deny Write --deny Read --deny Grep --deny MCPTool \
             --disable-web-search --deny WebFetch --tools todo_write \
             --disallowed-tools todo_write,search_tool,use_tool \
             -s 00000000-0000-0000-0000-000000000007"
        );
        let web = line(&command(Harness::Grok, |p| p.web = true));
        assert!(web.contains("--tools web_search,web_fetch --disallowed-tools"));
        assert!(!web.contains("--disable-web-search") && !web.contains("WebFetch"));
    }

    #[test]
    fn pi_has_no_tools_and_keeps_its_sessions_with_the_chats() {
        let command = with(
            Harness::Pi,
            |p| p.model = Some("a/b".into()),
            TurnSession::Resume("s".into()),
            &[image()],
        );
        assert_eq!(
            line(&command),
            "--mode json --no-tools --no-extensions --no-mcp --no-skills --no-prompt-templates \
             --no-context-files --no-approve --session-dir /data/pi --session-id s \
             --system-prompt /data/sys.md --model a/b @/data/a b.png"
        );
    }

    #[test]
    fn no_command_line_holds_what_was_said() {
        for harness in Harness::ALL {
            let command = command(harness, |_| {});
            assert!(!line(&command).contains("--help"), "{harness:?}");
            assert!(!line(&command).contains("Be brief"), "{harness:?}");
            assert!(command.stdin.contains("--help"), "{harness:?}");
        }
    }

    #[test]
    fn a_resumed_turn_names_the_session_once_and_starts_none() {
        for harness in Harness::ALL {
            let command = with(harness, |_| {}, TurnSession::Resume("sess".into()), &[]);
            assert_eq!(
                command.args.iter().filter(|a| *a == "sess").count(),
                1,
                "{harness:?}"
            );
            assert!(!line(&command).contains(&ID.to_string()), "{harness:?}");
        }
    }

    #[test]
    fn claude_gets_images_as_data_before_the_text() {
        let command = with(
            Harness::Claude,
            |_| {},
            TurnSession::Resume("s".into()),
            &[image()],
        );
        assert_eq!(command.stdin.matches('\n').count(), 1);
        let line: serde_json::Value = serde_json::from_str(&command.stdin).unwrap();
        let content = &line["message"]["content"];
        assert_eq!(content[0]["source"]["data"], "AQID");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert_eq!(content[1]["text"], "--help \"me\"");
    }

    #[test]
    fn a_preset_is_known_by_its_program() {
        for (program, harness) in [
            ("claude", Some(Harness::Claude)),
            ("/opt/bin/codex", Some(Harness::Codex)),
            (r"C:\npm\Grok.CMD", Some(Harness::Grok)),
            ("claude-wrapper", None),
            ("", None),
        ] {
            assert_eq!(Harness::of_program(program), harness, "{program}");
        }
    }

    #[test]
    fn a_missing_sign_in_is_recognized() {
        for said in [
            "OAuth refresh failed for anthropic",
            "xAI token refresh failed (400)",
            "Invalid API key · Please run /login",
        ] {
            assert!(super::looks_signed_out(said), "{said}");
        }
        assert!(!super::looks_signed_out("The model is overloaded"));
    }

    #[test]
    fn a_lost_session_is_told_from_other_failures() {
        for (harness, said) in [
            (
                Harness::Claude,
                "No conversation found with session ID: 123",
            ),
            (
                Harness::Codex,
                "Error: thread/resume: thread/resume failed: no rollout found for thread id 1",
            ),
            (Harness::Opencode, "Error: Session not found"),
            (
                Harness::Grok,
                "No saved copy of session 1 was found remotely",
            ),
        ] {
            assert!(harness.is_lost_session(said), "{harness:?}");
            assert!(!harness.is_lost_session("401 Unauthorized"), "{harness:?}");
        }
    }
}
