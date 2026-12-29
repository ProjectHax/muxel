//! What a browser and muxel say to each other over the live connection.
//!
//! Text frames are the JSON of [`FromPage`] and [`ToPage`]. Binary frames, only
//! ever to the browser, are terminal output: see [`Frame`]. The page has the same
//! types in `ui/src/proto.ts`, which a test here writes and compares.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Said by the page.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum FromPage {
    /// Send what the terminal in `pane` prints as `feed`, a number of the page's
    /// own choosing, starting with what is on its screen.
    Watch {
        feed: u32,
        pane: Uuid,
    },
    Unwatch {
        feed: u32,
    },
    /// The page has drawn this many more bytes of `feed`. Without it muxel stops
    /// sending, so that a slow device isn't buried.
    Drew {
        feed: u32,
        bytes: u32,
    },
    /// Do something, and say how it went as [`ToPage::Done`] with this `id`.
    Do {
        id: u32,
        command: Command,
    },
}

/// Something to do in the app. Everything names what it is about: a browser's
/// own selection isn't the desktop's.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "name",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Command {
    /// Type characters into a terminal.
    Type {
        pane: Uuid,
        text: String,
    },
    /// Press one key that isn't just a character.
    Press {
        pane: Uuid,
        key: Key,
    },
    Paste {
        pane: Uuid,
        text: String,
    },
    /// Pass on a mouse report, for a program that asked for them.
    Mouse {
        pane: Uuid,
        report: String,
    },
    /// Make the terminal this large, until someone uses it elsewhere.
    TakeSize {
        pane: Uuid,
        cols: u16,
        rows: u16,
    },
    /// Start the panes of a project that aren't running, as showing it on the
    /// desktop does.
    OpenProject {
        project: Uuid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Key {
    /// As GPUI names it: `enter`, `up`, `f5`, `c`.
    pub key: String,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    /// Command on a Mac, the Windows key elsewhere.
    #[serde(default)]
    pub platform: bool,
}

/// Said to the page.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum ToPage {
    /// Said first. The page is this `browser` until the connection ends.
    Hello {
        browser: Uuid,
    },
    State(State),
    /// How a [`FromPage::Do`] went.
    Done {
        id: u32,
        error: Option<String>,
    },
    /// The terminal behind `feed` is gone, or never was.
    Ended {
        feed: u32,
    },
}

/// One part of what the app shows. Each is sent whole when it changes.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "topic", content = "value", rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum State {
    Workspace(Workspace),
    Theme(Theme),
    Projects(Vec<Project>),
    /// By pane. Apart from the projects because it changes all the time.
    Statuses(BTreeMap<Uuid, PaneStatus>),
}

impl State {
    pub(crate) fn topic(&self) -> &'static str {
        match self {
            Self::Workspace(_) => "workspace",
            Self::Theme(_) => "theme",
            Self::Projects(_) => "projects",
            Self::Statuses(_) => "statuses",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Workspace {
    pub id: Uuid,
    pub name: String,
    /// The computer muxel runs on.
    pub host: String,
    pub version: String,
}

/// The app's resolved colours and fonts, as CSS values.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Theme {
    pub dark: bool,
    /// By name: `background`, `sidebar`, `border` and so on.
    pub colors: BTreeMap<String, String>,
    pub terminal: TerminalColors,
    pub mono_font: String,
    pub mono_size: f32,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TerminalColors {
    pub background: String,
    pub foreground: String,
    pub cursor: String,
    pub selection: String,
    /// The sixteen ANSI colours in order.
    pub ansi: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    pub path: String,
    /// The SSH host's label, for a project on another computer.
    pub remote: Option<String>,
    /// The colour of its name, when the user picked one.
    pub color: Option<String>,
    pub layout: Option<Layout>,
    pub panes: Vec<Pane>,
}

/// How a project's panes are arranged.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Layout {
    /// Panes behind each other. `active` is the desktop's choice, a browser's
    /// starting point.
    Tabs {
        id: Uuid,
        panes: Vec<Uuid>,
        active: usize,
    },
    /// Beside each other, or below each other when `stacked`.
    Split {
        stacked: bool,
        sizes: Vec<f32>,
        parts: Vec<Layout>,
    },
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Pane {
    pub id: Uuid,
    pub title: String,
    /// What to fetch as `icons/…`.
    pub icon: String,
    pub kind: PaneKind,
    pub worktree: Option<Worktree>,
    pub pinned: bool,
    /// Its terminal. Another one each time the program is started again, and none
    /// when none runs.
    pub run: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Worktree {
    pub id: Uuid,
    pub name: String,
    pub color: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum PaneKind {
    Terminal,
    Editor,
    Diff,
    Browser,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PaneStatus {
    /// Which colour it is shown in.
    pub status: Status,
    /// Done, and somebody has looked since: shown faintly.
    pub seen: bool,
    /// The words for it, as the desktop has them.
    pub label: String,
    pub cols: u16,
    pub rows: u16,
    /// The browser whose size it has, if it isn't the desktop's.
    pub sized_by: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Status {
    Working,
    Idle,
    Blocked,
    Done,
}

/// What `GET /api/session` says before anyone has signed in.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SessionState {
    /// Whether the password is still to be asked for.
    pub sign_in: bool,
    /// Whether there is a session to sign out of.
    pub signed_in: bool,
}

/// What `POST /api/sign-in` answers the right password with, besides its cookie.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SignedIn {
    /// To be shown with every request. Unlike the cookie, only this page has it.
    pub key: String,
}

/// One of `GET /api/workspaces`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WorkspaceEntry {
    pub id: Uuid,
    pub name: String,
    /// A muxel window has it open, so a browser can too.
    pub open: bool,
    /// The one used last.
    pub current: bool,
}

/// A binary frame: one byte for what it is, four for the feed, then the rest.
/// Numbers are big-endian.
pub(crate) enum Frame<'a> {
    /// Start again with an empty terminal of this size. What is on its screen
    /// follows as output.
    Reset {
        cols: u16,
        rows: u16,
    },
    Output(&'a [u8]),
}

impl Frame<'_> {
    pub(crate) fn encode(&self, feed: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(9);
        match self {
            Self::Reset { cols, rows } => {
                out.push(0);
                out.extend(feed.to_be_bytes());
                out.extend(cols.to_be_bytes());
                out.extend(rows.to_be_bytes());
            }
            Self::Output(bytes) => {
                out.push(1);
                out.extend(feed.to_be_bytes());
                out.extend(*bytes);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, Frame, FromPage, Key, State, ToPage};
    use ts_rs::{Config, TS};

    /// The page's types. `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` writes them.
    #[test]
    fn the_page_has_the_same_types() {
        let config = Config::new().with_large_int("number");
        let mut text = String::from(
            "// Written by `MUXEL_WRITE_TYPES=1 cargo test -p muxel-web` from src/proto.rs.\n",
        );
        macro_rules! declare {
            ($($name:ident),* $(,)?) => {
                $(text += &format!("\nexport {}\n", super::$name::decl(&config));)*
            };
        }
        declare!(
            FromPage,
            Command,
            Key,
            ToPage,
            State,
            Workspace,
            Theme,
            TerminalColors,
            Project,
            Layout,
            Pane,
            Worktree,
            PaneKind,
            PaneStatus,
            Status,
            SessionState,
            SignedIn,
            WorkspaceEntry,
        );
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/ui/src/proto.ts");
        if std::env::var_os("MUXEL_WRITE_TYPES").is_some() {
            std::fs::write(path, &text).unwrap();
        }
        let saved = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        assert_eq!(saved, text, "run with MUXEL_WRITE_TYPES=1");
    }

    #[test]
    fn what_goes_over_the_wire() {
        let pane = uuid::Uuid::nil();
        let press = FromPage::Do {
            id: 7,
            command: Command::Press {
                pane,
                key: Key {
                    key: "c".into(),
                    ctrl: true,
                    alt: false,
                    shift: false,
                    platform: false,
                },
            },
        };
        let sent = r#"{"kind":"do","id":7,"command":{"name":"press",
            "pane":"00000000-0000-0000-0000-000000000000","key":{"key":"c","ctrl":true}}}"#;
        assert_eq!(serde_json::from_str::<FromPage>(sent).unwrap(), press);
        let state = ToPage::State(State::Projects(Vec::new()));
        assert_eq!(
            serde_json::to_string(&state).unwrap(),
            r#"{"kind":"state","topic":"projects","value":[]}"#
        );
        assert_eq!(
            Frame::Reset { cols: 80, rows: 24 }.encode(258),
            [0, 0, 0, 1, 2, 0, 80, 0, 24]
        );
        assert_eq!(Frame::Output(b"hi").encode(1), [1, 0, 0, 0, 1, b'h', b'i']);
    }
}
