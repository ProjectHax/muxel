//! muxel-terminal — embedded terminal sessions for muxel.
//!
//! - [`TerminalSession`] owns a PTY child + the `alacritty_terminal` emulator.
//! - [`TerminalView`] is the gpui entity that renders and drives one session.

// `Arc<TerminalSession>` is shared only on the GPUI main thread (between the view
// and its element); the session is intentionally not `Send + Sync` (the PTY
// master isn't `Sync`). Same trade-off gpui-component makes for its entities.
#![allow(clippy::arc_with_non_send_sync)]

#[cfg(windows)]
mod codex_version;
mod colors;
mod control_input;
mod control_paste;
mod cut_screen;
mod element;
mod git_remote;
mod keymap;
mod links;
mod listener;
mod pane_job;
mod present_flag;
#[cfg(unix)]
mod process_tree_unix;
mod profile;
mod profile_idle;
pub mod profile_log;
mod program_status;
mod pty_spawn;
mod replies;
mod search;
mod send_check;
mod session;
#[cfg(windows)]
mod shell_process;
mod snapshot;
mod startup;
mod view;
mod viewers;

pub use colors::TerminalPalette;
pub use control_input::{
    ControlInput, ControlWrite, ControlWriteError, QueuedWriteProgress, TmuxInputRoute, TmuxRunner,
    TmuxTaskTarget,
};
pub use element::{LINUX_MONO_FONTS, default_mono_font, select_linux_mono_font};
pub use element::{RowLink, TalkKeys, links_in_row};
pub use git_remote::{IssueRepo, IssueRepoLookup, issue_repo_of};
pub use keymap::KeyModifiers;
pub use links::{
    FileLinkTarget, IssueSource, RemoteFileLinkTarget, file_target_from_uri, file_uri,
    is_issue_query, issue_query, path_from_file_uri, remote_file_target_from_uri, remote_file_uri,
    resolve_remote_path,
};
pub use pane_job::{HitStatus, MemoryLimitHit};
#[cfg(windows)]
pub use portable_pty::win::{set_console_directory, set_force_system_console};
pub use present_flag::{mark_present_needed, take_present_needed};
pub use profile::startup_event;
pub use program_status::ProgramStatusKind;
pub use send_check::{InputBox, SendRefusal, is_message, without_zero_width};
pub use session::{
    BATCH_SYNTAX, CommandSpec, InputFence, LaunchArgs, LaunchBinding, LaunchMisfit,
    PTY_OUTPUT_QUEUE_BYTE_CAPACITY, PTY_OUTPUT_QUEUE_CHUNK_CAPACITY, PtyChunk, PtyOutputQueueStats,
    PtyReceiver, RemoteCwd, RemoteFileProbe, ShellCloseCheck, ShellCloseReading, TerminalSession,
    TitleSource, launch_misfit, literal_program_for_spawn, log_quotes_command_line,
    muse_config_supported, resolve_program_for_spawn, sanitize_appimage_command_env,
};
pub use startup::{StartupQuestion, TaskNotStarted};
pub use view::{
    AgentStatus, DisplayEpoch, LocalPaste, LocalPasteHandler, OpenLink, OpenLinkBackground,
    PathPasteErrorHandler, PromptSubmission, PromptSubmissionState, TerminalCursorShape,
    TerminalFocusObserver, TerminalFocusProfile, TerminalLaunch, TerminalLink, TerminalMouseMode,
    TerminalNotifyCause, TerminalRuntimeSnapshot, TerminalStatusCoverage, TerminalStatusReason,
    TerminalView, TextPasteErrorHandler, clean_agent_title, pane_grid,
    paste_clipboard_into_session,
};
pub use viewers::{HeldSize, TerminalViewer, ViewerEvent};
