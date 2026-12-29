//! Finding agents that are running — or have run — outside muxel, so a project can
//! take them over.
//!
//! Three kinds of thing turn up, and they are not equally good to import:
//!
//! 1. **A live tmux session.** The best case by far. muxel attaches a pane to it,
//!    the agent keeps running untouched, and the pane survives a muxel restart.
//!    This works for *any* program, because muxel never has to know what is inside
//!    — which is the only way opencode or Amp, neither of which can resume a
//!    conversation, can be imported at all.
//! 2. **An agent running outside tmux.** Its terminal belongs to whatever started
//!    it and cannot be taken over: a running process's PTY can't be moved into a
//!    tmux session. The most muxel can do is resume its *conversation* in a new
//!    pane, which leaves the original still running on the same conversation. That
//!    is worth offering, but only with the warning attached.
//! 3. **A conversation on disk with nothing running.** Clean: muxel starts the
//!    agent with its resume flag, in a tmux session when the project uses them.
//!
//! Everything here is pure and unit-tested. The `muxel` crate runs the commands
//! ([`process_probe_command`], `tmux::list_sessions_args`) and reads the
//! conversation directories; this module decides what the results *mean*.

use crate::PresetKind;
use crate::agent::AgentPreset;
use crate::tmux::{RemoteSession, SessionTarget};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Where an importable agent was found, and what importing it will actually do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportSource {
    /// A live tmux session: attach to it. The agent is untouched.
    TmuxSession {
        /// The session's own name, which the pane attaches to verbatim.
        session: SessionTarget,
    },
    /// A process running outside tmux. Its conversation can be resumed, but the
    /// process itself keeps running — `session_id` is `None` when muxel couldn't
    /// work out which conversation is its, in which case it can only be reported,
    /// not imported.
    Running {
        pid: u32,
        session_id: Option<String>,
    },
    /// A conversation on disk with nothing running.
    Conversation {
        session_id: String,
        /// Unix seconds the conversation was last written, for ordering.
        modified: i64,
    },
}

impl ImportSource {
    /// Whether importing this actually attaches to the running agent, rather than
    /// starting a second one against the same conversation.
    pub fn is_attach(&self) -> bool {
        matches!(self, Self::TmuxSession { .. })
    }

    /// Whether this can be imported at all. A process muxel can't tie to a
    /// conversation is listed to explain itself, but there is nothing to import.
    pub fn is_importable(&self) -> bool {
        match self {
            Self::TmuxSession { .. } | Self::Conversation { .. } => true,
            Self::Running { session_id, .. } => session_id.is_some(),
        }
    }
}

/// One row in the Import window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportCandidate {
    pub source: ImportSource,
    /// The program muxel will run (or that is already running): `claude`, `zsh`, …
    pub program: Option<String>,
    /// The preset this matched, when one did.
    pub preset_id: Option<Uuid>,
    /// Display name for the preset, or the raw command when nothing matched.
    pub preset_name: String,
    /// Working directory the agent is (or was) running in.
    pub cwd: String,
    /// Whether `cwd` is the project root or beneath it.
    pub in_tree: bool,
    /// What the agent was working on, when that can be told: a live pane's title,
    /// or a conversation's own summary. `None` when there is nothing honest to
    /// show — the caller fills this in, since reading it is I/O.
    pub summary: Option<String>,
}

/// Whether `path` is `root` or sits beneath it (a worktree, say). Mirrors the
/// containment rule `tmux::orphan_sessions` uses, so a session is attributed to a
/// project the same way wherever the question is asked.
pub fn in_tree(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    let path = path.trim_end_matches('/');
    path == root || path.strip_prefix(root).is_some_and(|r| r.starts_with('/'))
}

/// The terminal preset whose program is `command`, matched on the basename so a
/// `pane_current_command` of `claude` matches a preset that runs
/// `/usr/local/bin/claude`. Shell presets match too — a plain shell session is a
/// perfectly good thing to import.
pub fn preset_for_command<'a>(
    presets: &'a [AgentPreset],
    command: &str,
) -> Option<&'a AgentPreset> {
    let want = basename(command);
    presets.iter().find(|p| {
        p.kind == PresetKind::Terminal
            && p.program
                .as_deref()
                .is_some_and(|program| basename(program) == want)
    })
}

/// The last path component, so `/usr/local/bin/claude` and `claude` compare equal.
fn basename(command: &str) -> &str {
    command.rsplit('/').next().unwrap_or(command)
}

/// Every tmux session that isn't already a muxel pane, as import candidates.
///
/// Unlike `tmux::orphan_sessions` — which adopts only muxel's *own* abandoned
/// sessions — this deliberately includes sessions muxel never created. That is the
/// whole point: the user started something in their own tmux and wants it in here.
/// Sessions a pane already owns are excluded, because importing one would put two
/// panes on one session.
pub fn tmux_candidates(
    sessions: &[RemoteSession],
    owned: &[SessionTarget],
    closed: &[crate::tmux::ClosedSession],
    root: &str,
    presets: &[AgentPreset],
) -> Vec<ImportCandidate> {
    let owned = crate::tmux::owned_session_keys(sessions, owned);
    let closed = crate::tmux::closed_session_keys(sessions, closed);
    sessions
        .iter()
        .filter(|s| !owned.contains(&(s.name.as_str(), &s.socket)))
        .filter(|s| !closed.contains(&(s.name.as_str(), &s.socket)))
        .map(|s| {
            let preset = preset_for_command(presets, &s.command);
            ImportCandidate {
                source: ImportSource::TmuxSession {
                    session: s.target(),
                },
                program: Some(s.command.clone()),
                preset_id: preset.map(|p| p.id),
                preset_name: preset.map_or_else(|| s.command.clone(), |p| p.name.clone()),
                cwd: s.path.clone(),
                in_tree: in_tree(&s.path, root),
                summary: None,
            }
        })
        .collect()
}

/// One process from [`process_probe_command`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessRow {
    pub pid: u32,
    pub ppid: u32,
    /// Working directory, empty when it couldn't be read (a process owned by
    /// another user, or a platform without `/proc`).
    pub cwd: String,
    /// The executable's name, as the OS reports it.
    pub comm: String,
}

/// A shell snippet listing every process of this user as `pid|ppid|cwd|comm`.
///
/// `ps` alone can't answer the question — it has no cwd column — so each pid's cwd
/// comes from `/proc/<pid>/cwd` where that exists and `lsof` where it doesn't
/// (macOS). `lsof` reads `/proc` too, so where there is one it has nothing to add,
/// and starting it for each of the system's processes took minutes. A pid whose cwd
/// can't be read still gets a line with an empty cwd rather than being dropped, so it
/// can be shown and explained. Written as one snippet because it has to run over
/// `ssh` for a remote project just as it does locally.
pub fn process_probe_command() -> String {
    // `ps -eo` is POSIX; the `=` suffixes suppress headers on both Linux and BSD.
    // The subshell keeps a missing `lsof` from failing the whole listing.
    r#"ps -eo pid=,ppid=,comm= | while read -r p pp c; do
  d=""
  if [ -e /proc/self/cwd ]; then
    if [ -r "/proc/$p/cwd" ]; then d=$(readlink "/proc/$p/cwd" 2>/dev/null || true); fi
  elif command -v lsof >/dev/null 2>&1; then
    d=$(lsof -a -p "$p" -d cwd -Fn 2>/dev/null | sed -n 's/^n//p' | head -1 || true)
  fi
  printf '%s|%s|%s|%s\n' "$p" "$pp" "$d" "$c"
done"#
        .to_string()
}

/// Parse [`process_probe_command`] output. Malformed lines are skipped rather than
/// failing the lot — this runs against whatever shell the far side happens to have.
pub fn parse_processes(out: &str) -> Vec<ProcessRow> {
    out.lines()
        .filter_map(|line| {
            let mut f = line.splitn(4, '|');
            let (Some(pid), Some(ppid), Some(cwd), Some(comm)) =
                (f.next(), f.next(), f.next(), f.next())
            else {
                return None;
            };
            let comm = comm.trim();
            if comm.is_empty() {
                return None;
            }
            Some(ProcessRow {
                pid: pid.trim().parse().ok()?,
                ppid: ppid.trim().parse().ok()?,
                cwd: cwd.trim().to_string(),
                comm: comm.to_string(),
            })
        })
        .collect()
}

/// Whether `pid` has an ancestor in `exclude`, walking up `ppid` links.
///
/// This is what keeps the list honest. A process inside tmux is already offered as
/// its tmux session — the good kind of import — so listing it again as a bare
/// process would offer the *worse* way to take over the very same agent. muxel's
/// own panes are excluded the same way: they are already in muxel.
///
/// The walk is bounded by the number of rows, so a corrupt ppid cycle (pid 1
/// reparenting during the probe) terminates instead of hanging.
pub fn has_ancestor(rows: &[ProcessRow], pid: u32, exclude: &[u32]) -> bool {
    let parent_of = |p: u32| rows.iter().find(|r| r.pid == p).map(|r| r.ppid);
    let mut current = pid;
    for _ in 0..rows.len() {
        if exclude.contains(&current) {
            return true;
        }
        match parent_of(current) {
            // pid 0/1 is the top: nothing above it to find.
            Some(parent) if parent != 0 && parent != current => current = parent,
            _ => return false,
        }
    }
    false
}

/// Agent processes running outside tmux and outside muxel, as import candidates.
///
/// `tmux_pids` and `muxel_pids` are the roots whose descendants are skipped — see
/// [`has_ancestor`]. `session_for` is asked to name the conversation each process
/// is on; returning `None` still yields a row, so the user can see the agent was
/// found and why it can't be taken over.
pub fn process_candidates(
    rows: &[ProcessRow],
    tmux_pids: &[u32],
    muxel_pids: &[u32],
    root: &str,
    presets: &[AgentPreset],
    mut session_for: impl FnMut(&ProcessRow, &AgentPreset) -> Option<String>,
) -> Vec<ImportCandidate> {
    let mut excluded: Vec<u32> = Vec::with_capacity(tmux_pids.len() + muxel_pids.len());
    excluded.extend_from_slice(tmux_pids);
    excluded.extend_from_slice(muxel_pids);
    rows.iter()
        .filter(|r| !r.cwd.is_empty())
        .filter_map(|r| {
            // Only things muxel knows how to be: a preset's program. A bare `zsh`
            // outside tmux is not worth importing — there is no conversation to
            // resume and no session to attach to.
            let preset = preset_for_command(presets, &r.comm)?;
            // opencode, Amp, a shell: nothing to resume, and we can't attach to a
            // process's own terminal, so there is no way to take it over at all.
            preset.resume_flag.as_ref()?;
            if has_ancestor(rows, r.pid, &excluded) {
                return None;
            }
            Some(ImportCandidate {
                source: ImportSource::Running {
                    pid: r.pid,
                    session_id: session_for(r, preset),
                },
                program: preset.program.clone(),
                preset_id: Some(preset.id),
                preset_name: preset.name.clone(),
                cwd: r.cwd.clone(),
                in_tree: in_tree(&r.cwd, root),
                summary: None,
            })
        })
        .collect()
}

/// Claude's project directory for an agent running in `cwd`:
/// `<home>/.claude/projects/<slug>`, where `slug` is `cwd` with every
/// non-ASCII-alphanumeric character replaced by `-`. The per-conversation
/// transcripts are the `*.jsonl` files inside it.
///
/// This is the directory half of [`crate::claude_session_path`], and shares its
/// slug encoding rather than repeating it — the two must agree or an imported
/// conversation would resume against a path Claude never wrote.
pub fn claude_project_dir(home: &Path, cwd: &Path) -> PathBuf {
    home.join(".claude")
        .join("projects")
        .join(crate::agent::claude_project_slug(cwd))
}

/// Turn `(session_id, modified)` pairs — read out of a conversation directory — into
/// candidates, dropping any conversation a pane is already on.
///
/// `live` is the set of session ids muxel panes already hold. Importing one of those
/// would put a second agent on a conversation that is already open in muxel, which
/// is the one outcome this window must never produce.
pub fn conversation_candidates(
    conversations: &[(String, i64)],
    live: &[String],
    cwd: &str,
    root: &str,
    preset: &AgentPreset,
) -> Vec<ImportCandidate> {
    conversations
        .iter()
        .filter(|(id, _)| !live.iter().any(|l| l == id))
        .map(|(id, modified)| ImportCandidate {
            source: ImportSource::Conversation {
                session_id: id.clone(),
                modified: *modified,
            },
            program: preset.program.clone(),
            preset_id: Some(preset.id),
            preset_name: preset.name.clone(),
            cwd: cwd.to_string(),
            in_tree: in_tree(cwd, root),
            summary: None,
        })
        .collect()
}

/// How much of a conversation to read looking for a summary. Claude writes its
/// title early and repeats it, and the opening prompt is near the top, so the head
/// of the file is enough — these transcripts run to megabytes.
pub const SUMMARY_SCAN_BYTES: u64 = 256 * 1024;

/// What a Claude conversation was about, read from the head of its transcript.
///
/// Claude records its own one-line title as an `ai-title`, which is exactly the
/// summary wanted here. Older conversations have none, so the opening user message
/// stands in — unwrapped from the `<command-name>`/`<command-args>` envelope a
/// slash command arrives in, because "release-muxel /release-muxel" says nothing
/// while the arguments to it usually say everything.
pub fn conversation_summary(head: &str) -> Option<String> {
    let mut first_prompt: Option<String> = None;
    for line in head.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            // A truncated last line is expected: the read stops mid-file.
            continue;
        };
        match value.get("type").and_then(serde_json::Value::as_str) {
            Some("ai-title") => {
                if let Some(title) = value
                    .get("aiTitle")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                {
                    // The agent's own summary always wins; stop at the first.
                    return Some(tidy(title));
                }
            }
            Some("user") if first_prompt.is_none() => {
                if let Some(text) = user_text(&value) {
                    first_prompt = Some(text);
                }
            }
            _ => {}
        }
    }
    first_prompt
}

/// The plain text of a `user` record, whether its content is a bare string or a
/// list of blocks.
fn user_text(value: &serde_json::Value) -> Option<String> {
    let content = value.get("message")?.get("content")?;
    let raw = match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    let unwrapped = command_args(&raw).unwrap_or(&raw);
    let cleaned = strip_tags(unwrapped);
    (!cleaned.trim().is_empty()).then(|| tidy(&cleaned))
}

/// The text inside `<command-args>…</command-args>`, when the prompt is a slash
/// command that carried arguments.
fn command_args(raw: &str) -> Option<&str> {
    let start = raw.find("<command-args>")? + "<command-args>".len();
    let end = raw[start..].find("</command-args>")? + start;
    let args = raw[start..end].trim();
    (!args.is_empty()).then_some(args)
}

/// Drop any `<tag>` wrappers, keeping what is between them.
fn strip_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Collapse whitespace and cut to one readable line.
fn tidy(text: &str) -> String {
    const MAX: usize = 120;
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(MAX) {
        None => flat,
        Some((cut, _)) => format!("{}…", flat[..cut].trim_end()),
    }
}

/// Whether a pane title actually says what the agent is *working on*, rather than
/// just naming the agent or echoing a shell prompt.
///
/// Claude publishes `✳ Claude Code` until it has a task, and a shell's title is the
/// prompt it draws (`you@host:~/work`). Showing either as a summary is worse than
/// showing nothing: it fills the row with something the user already knows, and
/// hides the fact that this session has nothing to say for itself.
pub fn informative_title(title: &str, program: Option<&str>, preset_name: &str) -> Option<String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }
    // The agent naming itself is not a summary.
    if program
        .map(basename)
        .is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
        || preset_name.eq_ignore_ascii_case(trimmed)
        || GENERIC_TITLES
            .iter()
            .any(|generic| generic.eq_ignore_ascii_case(trimmed))
    {
        return None;
    }
    if looks_like_shell_prompt(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Titles an agent shows before it has been given anything to do.
const GENERIC_TITLES: &[&str] = &[
    "Claude Code",
    "Claude",
    "Codex",
    "opencode",
    "Amp",
    "Grok",
    "Shell",
    "bash",
    "zsh",
    "fish",
];

/// Whether a title is a shell's own prompt rather than a description of work:
/// `user@host:/path`, which is what a shell sets its terminal title to.
fn looks_like_shell_prompt(title: &str) -> bool {
    let Some((user_host, path)) = title.split_once(':') else {
        return false;
    };
    // `user@host` before the colon and a path after it, with no spaces in either —
    // a real summary containing a colon ("Fix: the pager") has spaces around it.
    user_host.contains('@')
        && !user_host.contains(char::is_whitespace)
        && !path.contains(char::is_whitespace)
        && (path.starts_with('/') || path.starts_with('~'))
}

/// Order the window's rows: the project's own first, then the ones muxel can truly
/// attach to, then the most recently used, then by name so the list never shuffles
/// between two refreshes that found the same things.
pub fn sort_candidates(candidates: &mut [ImportCandidate]) {
    candidates.sort_by(|a, b| {
        b.in_tree
            .cmp(&a.in_tree)
            .then_with(|| b.source.is_attach().cmp(&a.source.is_attach()))
            .then_with(|| b.source.is_importable().cmp(&a.source.is_importable()))
            .then_with(|| recency(&b.source).cmp(&recency(&a.source)))
            .then_with(|| a.preset_name.cmp(&b.preset_name))
            .then_with(|| a.cwd.cmp(&b.cwd))
            .then_with(|| key(&a.source).cmp(&key(&b.source)))
    });
}

/// How recently a candidate was used, where that is known (conversations only).
fn recency(source: &ImportSource) -> i64 {
    match source {
        ImportSource::Conversation { modified, .. } => *modified,
        _ => 0,
    }
}

/// A stable tiebreak, so equal rows keep a fixed order across refreshes.
fn key(source: &ImportSource) -> String {
    match source {
        ImportSource::TmuxSession { session } => format!(
            "{}:{}",
            session
                .socket
                .as_ref()
                .unwrap_or(&crate::tmux::Socket::Private)
                .name(),
            session.name
        ),
        ImportSource::Running { pid, .. } => pid.to_string(),
        ImportSource::Conversation { session_id, .. } => session_id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ImportCandidate, ImportSource, ProcessRow, claude_project_dir, conversation_candidates,
        conversation_summary, has_ancestor, in_tree, informative_title, parse_processes,
        preset_for_command, process_candidates, process_probe_command, sort_candidates,
    };
    use crate::agent::AgentPreset;
    use crate::tmux::{RemoteSession, SessionTarget};
    use std::path::Path;

    fn presets() -> Vec<AgentPreset> {
        vec![
            AgentPreset::claude(),
            AgentPreset::opencode(),
            AgentPreset::shell(),
        ]
    }

    fn session(name: &str, path: &str, command: &str) -> RemoteSession {
        RemoteSession {
            name: name.to_string(),
            socket: crate::tmux::Socket::Private,
            path: path.to_string(),
            command: command.to_string(),
            title: String::new(),
        }
    }

    fn row(pid: u32, ppid: u32, cwd: &str, comm: &str) -> ProcessRow {
        ProcessRow {
            pid,
            ppid,
            cwd: cwd.to_string(),
            comm: comm.to_string(),
        }
    }

    #[test]
    fn a_program_matches_its_preset_by_basename() {
        let presets = presets();
        let found = preset_for_command(&presets, "/usr/local/bin/claude").expect("claude");
        assert_eq!(found.program.as_deref(), Some("claude"));
        // An unknown program matches nothing rather than falling back to a shell.
        assert!(preset_for_command(&presets, "vim").is_none());
    }

    #[test]
    fn a_users_own_tmux_session_is_offered_but_a_pane_s_own_is_not() {
        let sessions = vec![
            session("work", "/home/u/proj", "claude"),
            session("muxel_proj_1a2b3c4d", "/home/u/proj", "claude"),
        ];
        // The muxel-owned one is already a pane; the user's own is the point.
        let got = tmux_only(&sessions, &["muxel_proj_1a2b3c4d".into()], "/home/u/proj");
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].source,
            ImportSource::TmuxSession {
                session: SessionTarget::new("work", Some(crate::tmux::Socket::Private))
            }
        );
        assert!(got[0].in_tree);
        assert!(got[0].source.is_attach(), "a tmux session is a real attach");
    }

    #[test]
    fn a_session_outside_the_project_is_listed_but_marked_out_of_tree() {
        let sessions = vec![session("elsewhere", "/home/u/other", "claude")];
        let got = tmux_only(&sessions, &[], "/home/u/proj");
        assert_eq!(got.len(), 1, "everything is offered, wherever it lives");
        assert!(!got[0].in_tree);
    }

    #[test]
    fn importing_one_socket_keeps_the_namesake_on_the_other_available() {
        let private = session("work", "/home/u/proj", "claude");
        let mut default = private.clone();
        default.socket = crate::tmux::Socket::Default;
        let got = tmux_only(
            &[private.clone(), default.clone()],
            &[private.target()],
            "/home/u/proj",
        );
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].source,
            ImportSource::TmuxSession {
                session: default.target()
            }
        );
    }

    fn tmux_only(
        sessions: &[RemoteSession],
        owned: &[SessionTarget],
        root: &str,
    ) -> Vec<ImportCandidate> {
        super::tmux_candidates(sessions, owned, &[], root, &presets())
    }

    #[test]
    fn review_close_import_excludes_pending_kills_on_their_recorded_server() {
        let pending = session("muxel_proj_pending", "/home/u/proj", "claude");
        let mut namesake = pending.clone();
        namesake.socket = crate::tmux::Socket::Default;
        let closed = serde_json::from_value(serde_json::json!({
            "name": pending.name, "socket": "mxl", "instance": uuid::Uuid::new_v4()
        }))
        .unwrap();
        let got = super::tmux_candidates(
            &[pending, namesake.clone()],
            &[],
            &[closed],
            "/home/u/proj",
            &presets(),
        );
        assert_eq!(got.len(), 1, "Import offered a session pending teardown");
        assert_eq!(
            got[0].source,
            ImportSource::TmuxSession {
                session: namesake.target()
            }
        );
    }

    #[test]
    fn containment_matches_the_rule_orphan_sessions_uses() {
        assert!(in_tree("/home/u/proj", "/home/u/proj"));
        assert!(in_tree("/home/u/proj/wt", "/home/u/proj"));
        assert!(in_tree("/home/u/proj/", "/home/u/proj"));
        // A sibling that merely shares a prefix is not inside it.
        assert!(!in_tree("/home/u/project2", "/home/u/proj"));
        assert!(!in_tree("/home/u", "/home/u/proj"));
    }

    #[test]
    fn the_process_probe_reads_a_cwd_ps_cannot_give_it() {
        let cmd = process_probe_command();
        assert!(cmd.contains("ps -eo"), "still a process listing");
        assert!(cmd.contains("/proc/$p/cwd"), "Linux cwd");
        assert!(cmd.contains("lsof"), "macOS fallback");
    }

    #[test]
    fn process_rows_parse_and_bad_lines_are_skipped() {
        let out = "\
 101|1|/home/u/proj|claude
 102|101|/home/u/proj|node
nonsense
 103|1||claude
 |1|/x|claude
";
        let rows = parse_processes(out);
        assert_eq!(rows.len(), 3, "three well-formed lines");
        assert_eq!(rows[0], row(101, 1, "/home/u/proj", "claude"));
        assert_eq!(rows[2].cwd, "", "an unreadable cwd still yields a row");
    }

    #[test]
    fn a_process_under_tmux_or_muxel_is_found_by_walking_parents() {
        let rows = vec![
            row(10, 1, "/", "tmux: server"),
            row(20, 10, "/home/u/proj", "zsh"),
            row(30, 20, "/home/u/proj", "claude"),
            row(40, 1, "/home/u/proj", "claude"),
        ];
        assert!(has_ancestor(&rows, 30, &[10]), "grandchild of tmux");
        assert!(!has_ancestor(&rows, 40, &[10]), "started from a shell");
    }

    #[test]
    fn a_parent_cycle_terminates_instead_of_hanging() {
        // pid 1 reparenting mid-probe can produce a loop; it must not spin.
        let rows = vec![row(5, 6, "/x", "claude"), row(6, 5, "/x", "claude")];
        assert!(!has_ancestor(&rows, 5, &[99]));
    }

    #[test]
    fn an_agent_inside_tmux_is_not_also_offered_as_a_bare_process() {
        // It is already offered as its tmux session, which is the better import.
        let rows = vec![
            row(10, 1, "/", "tmux: server"),
            row(30, 10, "/home/u/proj", "claude"),
            row(40, 1, "/home/u/proj", "claude"),
        ];
        let got = process_candidates(&rows, &[10], &[], "/home/u/proj", &presets(), |r, _| {
            Some(format!("conv-{}", r.pid))
        });
        assert_eq!(got.len(), 1, "only the one outside tmux");
        assert_eq!(
            got[0].source,
            ImportSource::Running {
                pid: 40,
                session_id: Some("conv-40".to_string()),
            }
        );
        assert!(
            !got[0].source.is_attach(),
            "resuming a conversation is not attaching"
        );
    }

    #[test]
    fn an_agent_that_cannot_resume_is_not_offered_as_a_bare_process() {
        // opencode has no resume flag: there is no way to take it over at all.
        let rows = vec![row(40, 1, "/home/u/proj", "opencode")];
        let got = process_candidates(&rows, &[], &[], "/home/u/proj", &presets(), |_, _| None);
        assert!(got.is_empty());
    }

    #[test]
    fn a_process_whose_conversation_is_unknown_is_listed_but_not_importable() {
        let rows = vec![row(40, 1, "/home/u/proj", "claude")];
        let got = process_candidates(&rows, &[], &[], "/home/u/proj", &presets(), |_, _| None);
        assert_eq!(got.len(), 1, "shown, so the user knows it was found");
        assert!(!got[0].source.is_importable(), "but nothing to import");
    }

    #[test]
    fn muxels_own_panes_are_never_offered_back_to_it() {
        let rows = vec![
            row(7, 1, "/", "muxel"),
            row(30, 7, "/home/u/proj", "claude"),
        ];
        let got = process_candidates(&rows, &[], &[7], "/home/u/proj", &presets(), |_, _| {
            Some("c".to_string())
        });
        assert!(got.is_empty());
    }

    #[test]
    fn the_claude_project_dir_is_the_transcript_paths_parent() {
        let dir = claude_project_dir(Path::new("/home/u"), Path::new("/home/u/Proj"));
        let file =
            crate::claude_session_path(Path::new("/home/u"), Path::new("/home/u/Proj"), "id");
        assert_eq!(
            file.parent(),
            Some(dir.as_path()),
            "must agree, or a resume aims at a path Claude never wrote"
        );
        assert!(dir.ends_with("-home-u-Proj"));
    }

    #[test]
    fn a_conversation_a_pane_is_already_on_is_not_offered() {
        let convs = vec![("open".to_string(), 20), ("closed".to_string(), 10)];
        let got = conversation_candidates(
            &convs,
            &["open".to_string()],
            "/home/u/proj",
            "/home/u/proj",
            &AgentPreset::claude(),
        );
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].source,
            ImportSource::Conversation {
                session_id: "closed".to_string(),
                modified: 10,
            }
        );
    }

    #[test]
    fn a_conversations_own_title_is_the_summary() {
        let head = concat!(
            r#"{"type":"mode","mode":"x"}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"do a thing"}}"#,
            "\n",
            r#"{"type":"ai-title","aiTitle":"Grok bot muxel sessions flap error 137"}"#,
            "\n",
        );
        assert_eq!(
            conversation_summary(head).as_deref(),
            Some("Grok bot muxel sessions flap error 137"),
            "the agent's own title beats the opening prompt"
        );
    }

    #[test]
    fn without_a_title_the_opening_prompt_stands_in() {
        let head = concat!(
            r#"{"type":"user","message":{"role":"user","content":"  build   a framework  "}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"and then another thing"}}"#,
            "\n",
        );
        assert_eq!(
            conversation_summary(head).as_deref(),
            Some("build a framework"),
            "the first prompt, with its whitespace collapsed"
        );
    }

    #[test]
    fn a_slash_command_is_unwrapped_to_its_arguments() {
        // "/plan" is not a summary of anything; what was asked for is in the args.
        let head = concat!(
            r#"{"type":"user","message":{"role":"user","content":"#,
            r#""<command-name>/plan</command-name><command-args>add a nix flake</command-args>"}}"#,
            "\n",
        );
        assert_eq!(
            conversation_summary(head).as_deref(),
            Some("add a nix flake")
        );
    }

    #[test]
    fn block_content_and_a_truncated_tail_are_both_survivable() {
        let head = concat!(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"fix the pager"}]}}"#,
            "\n",
            r#"{"type":"ai-ti"#,
        );
        assert_eq!(
            conversation_summary(head).as_deref(),
            Some("fix the pager"),
            "a half-written last line is expected — the read stops mid-file"
        );
    }

    #[test]
    fn a_long_prompt_is_cut_to_one_readable_line() {
        let long = "word ".repeat(80);
        let head = format!(r#"{{"type":"user","message":{{"role":"user","content":"{long}"}}}}"#);
        let got = conversation_summary(&head).expect("a summary");
        assert!(got.ends_with('…'), "cut, not run on: {got:?}");
        assert!(got.chars().count() <= 121, "{} chars", got.chars().count());
    }

    #[test]
    fn nothing_to_say_is_none() {
        assert_eq!(conversation_summary(""), None);
        assert_eq!(conversation_summary("not json at all\n"), None);
        assert_eq!(
            conversation_summary(r#"{"type":"user","message":{"role":"user","content":"   "}}"#),
            None
        );
    }

    #[test]
    fn an_agent_naming_itself_is_not_a_summary() {
        // 6 of 8 live panes on a busy machine say exactly this.
        assert_eq!(
            informative_title("Claude Code", Some("claude"), "Claude"),
            None
        );
        assert_eq!(informative_title("claude", Some("claude"), "Claude"), None);
        assert_eq!(informative_title("Claude", Some("claude"), "Claude"), None);
        assert_eq!(informative_title("  ", Some("claude"), "Claude"), None);
    }

    #[test]
    fn a_real_task_title_is_kept() {
        assert_eq!(
            informative_title("Quest changes review", Some("claude"), "Claude").as_deref(),
            Some("Quest changes review")
        );
        assert_eq!(
            informative_title("websocket-game-client-relay", Some("claude"), "Claude").as_deref(),
            Some("websocket-game-client-relay")
        );
    }

    #[test]
    fn a_shells_prompt_is_not_a_summary_but_a_colon_in_real_work_is() {
        assert_eq!(
            informative_title("me@devbox:~/Projects/work/site", Some("zsh"), "Shell"),
            None
        );
        assert_eq!(
            informative_title("deploy@prod:/srv/app", Some("bash"), "Shell"),
            None
        );
        // A summary that merely contains a colon must survive.
        assert_eq!(
            informative_title("Fix: the pager scrolls twice", Some("claude"), "Claude").as_deref(),
            Some("Fix: the pager scrolls twice")
        );
    }

    #[test]
    fn rows_are_ordered_by_project_then_attachability_then_recency() {
        let claude = AgentPreset::claude();
        let mk = |source: ImportSource, in_tree: bool, cwd: &str| ImportCandidate {
            source,
            program: claude.program.clone(),
            preset_id: Some(claude.id),
            preset_name: claude.name.clone(),
            cwd: cwd.to_string(),
            in_tree,
            summary: None,
        };
        let mut rows = vec![
            mk(
                ImportSource::Conversation {
                    session_id: "old".into(),
                    modified: 1,
                },
                true,
                "/p",
            ),
            mk(
                ImportSource::TmuxSession {
                    session: "outside".into(),
                },
                false,
                "/other",
            ),
            mk(
                ImportSource::Conversation {
                    session_id: "new".into(),
                    modified: 9,
                },
                true,
                "/p",
            ),
            mk(
                ImportSource::TmuxSession {
                    session: "mine".into(),
                },
                true,
                "/p",
            ),
        ];
        sort_candidates(&mut rows);
        let order: Vec<String> = rows.iter().map(|r| super::key(&r.source)).collect();
        assert_eq!(
            order,
            vec!["mxl:mine", "new", "old", "mxl:outside"],
            "in-tree first, attachable before resumable, newest conversation first"
        );
    }
}
