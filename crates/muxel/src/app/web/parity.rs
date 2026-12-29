//! What the web panel has of everything the desktop does.
//!
//! The lists here are matched exhaustively, so a new command, question, settings
//! page or shortcut doesn't pass the tests until somebody decided about it. The
//! panel is a Preview until nothing is [`Web::NotYet`].

use super::super::{ConfirmAction, PaletteCommand};
use crate::settings_view::{DEFAULT_KEYBINDINGS, SettingsSection};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Web {
    /// The panel does it too.
    Has,
    /// Still to come.
    NotYet,
    /// Stays on the desktop, and why.
    DesktopOnly(&'static str),
}
use Web::{DesktopOnly, Has, NotYet};

const PREFERENCES: &str = "muxel's own preferences are changed on the desktop";
const THIS_COMPUTERS_WINDOWS: &str = "is about windows on this computer's screen";

#[allow(dead_code)] // Matching on it is the point.
fn command(command: PaletteCommand) -> Web {
    use PaletteCommand::*;
    match command {
        SplitRight | SplitDown | NewTab | ClosePane | RestartAgent | ClearScrollback => Has,
        ToggleWorktree | FocusAttention | ToggleDashboard | ToggleSidebar => Has,
        OpenSettings => NotYet,
        OpenMemory | OpenAccomplishments | OpenReminders | ShowAllAccomplishments => NotYet,
        PopOutAccomplishments | PopOutChat => DesktopOnly(THIS_COMPUTERS_WINDOWS),
        ReadAloud | ReadAloudRestart | ReadAloudStop | CopyRichText => NotYet,
        NewWindow => DesktopOnly(THIS_COMPUTERS_WINDOWS),
        RunRunner(_) | SendSnippet(_) | RunWorkflow(_) | ToggleWorkflowsPaused => Has,
        OpenWorkflows | NewWorkflow | OpenChat => NotYet,
    }
}

#[allow(dead_code)] // Matching on it is the point.
fn question(action: &ConfirmAction) -> Web {
    use ConfirmAction::*;
    match action {
        DeleteWorkspace(_) | SwitchWorkspace(_) | DeleteProject(_) => NotYet,
        DeletePreset(_) | DeleteRunner(_) | DeleteSnippet(_) | DeleteLoop(_) => NotYet,
        DeleteWorkflow(_) | DiscardWorkflowEdits(_) | RemoveSharedWorkflow { .. } => NotYet,
        DeleteRemote(_) | DeleteIdentity(_) | ResyncLibrary(_) | RemoveSkill(_) => NotYet,
        CloseBatch(_) | RunSharedTask(_) => Has,
        SaveEditorBeforeClose { .. } | FileTooLarge(_) => NotYet,
        SwitchBranch { .. } | DiscardFilePath { .. } | StashPop(_) | StashDrop(_) => NotYet,
        DeleteWorktreeFromPanel { .. }
        | DiscardWorktreeChanges(_)
        | DiscardWorktree(_)
        | DiscardAskedWorktree(_)
        | RemoveMergedWorktree { .. } => NotYet,
        TrustHostKey { .. } => NotYet,
        OpenWebPanel(_) | ReplaceWebCertificate => {
            DesktopOnly("a browser must not be able to open the panel further")
        }
    }
}

fn page(section: SettingsSection) -> Web {
    use SettingsSection::*;
    match section {
        Agents | Skills | Runners | Snippets | Loops | Workflows | Libraries => NotYet,
        Remotes | Identities | Projects => NotYet,
        Appearance | Editor | Behavior | Sounds | Speech | ReadAloud | Chat | Keybindings => {
            DesktopOnly(PREFERENCES)
        }
        OutsideControl | WebPanel => {
            DesktopOnly("decides who may drive muxel, which a browser must not")
        }
        Cloud => DesktopOnly("the account belongs to this computer"),
    }
}

fn shortcut(action: &str) -> Option<Web> {
    let numbered = action.trim_end_matches(|c: char| c.is_ascii_digit());
    Some(match numbered {
        "NewPane" | "NewTab" | "SplitRight" | "SplitDown" | "ClosePane" | "UndoClose" => Has,
        "TabNext" | "TabPrev" | "FocusNext" | "FocusPrev" => Has,
        "FocusLeft" | "FocusRight" | "FocusUp" | "FocusDown" => Has,
        "ZoomIn" | "ZoomOut" | "ToggleFullScreen" => {
            DesktopOnly("the browser has its own zoom and fullscreen")
        }
        "ToggleSidebar" | "ToggleDashboard" | "GlobalSearch" | "ShowKeys" => Has,
        "ToggleSettings" => NotYet,
        "SearchTerminal" | "ClearTerminal" | "FocusAttention" => Has,
        "ToggleBroadcast" | "ToggleWorktree" => Has,
        "FindInProject" => NotYet,
        "ToggleSpeechToText" | "HoldSpeechToText" => NotYet,
        "ReadAloud" | "ReadAloudRestart" | "ReadAloudStop" => NotYet,
        "ToggleDevConsole" => DesktopOnly("shows how the desktop window draws"),
        "NewWindow" => DesktopOnly(THIS_COMPUTERS_WINDOWS),
        "SaveFile" | "SaveFileAs" => NotYet,
        "JumpToTab" | "JumpToProject" | "NewAgent" => Has,
        _ => return None,
    })
}

#[test]
fn every_shortcut_was_decided_about() {
    for (action, ..) in DEFAULT_KEYBINDINGS {
        assert!(
            shortcut(action).is_some(),
            "{action}: does the web panel have it? See app/web/parity.rs"
        );
    }
}

#[test]
fn preferences_stay_on_the_desktop() {
    let on_the_web: Vec<_> = SettingsSection::all()
        .into_iter()
        .filter(|section| !matches!(page(*section), DesktopOnly(_)))
        .collect();
    use SettingsSection::*;
    assert_eq!(
        on_the_web,
        [
            Agents, Skills, Runners, Snippets, Loops, Workflows, Libraries, Remotes, Identities,
            Projects,
        ]
    );
}
