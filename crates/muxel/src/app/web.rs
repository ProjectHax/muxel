//! The app's side of the web panel (`muxel-web` is the server): what browsers are
//! shown, and what they may do.
//!
//! A browser is one more viewer of the app that runs here. It has a selection of
//! its own, so nothing it asks for may move the desktop's.

mod here;
#[cfg(test)]
mod parity;
mod settings;
mod show;
#[cfg(all(test, not(target_os = "macos"), unix))]
mod tests;

use super::{MuxelApp, SettingsSection};
use crate::i18n::t;
use gpui::{App, Context, Task, WeakEntity};
use muxel_core::web::WebConfig;
use muxel_terminal::{KeyModifiers, TerminalSession, TerminalViewer, ViewerEvent};
use muxel_web::{Browser, Command, FromBrowser, PaneEvent, PaneFeed, Panel};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

pub(super) use settings::{Field, Opening};

/// How often browsers are brought up to date. Terminals don't wait for this.
const SHOW_EVERY: Duration = Duration::from_millis(200);
/// Rows of history a browser gets with a terminal's screen.
const HISTORY: usize = 5_000;

/// What the app keeps for the web panel.
#[derive(Default)]
pub(super) struct Web {
    /// The settings file as last read, and when it was written.
    config: WebConfig,
    written: Option<SystemTime>,
    /// Why it couldn't be read. The panel stays as it was meanwhile.
    unreadable: Option<String>,
    running: Option<Running>,
    browsers: HashMap<Uuid, Browser>,
    page: settings::Page,
}

/// The panel while it is on. Dropping it closes every connection.
struct Running {
    workspace: Uuid,
    panel: Panel,
    _hears: Task<()>,
    /// Keeps browsers up to date while there are any.
    shows: Option<Task<()>>,
}

impl MuxelApp {
    /// Run the panel while its settings say so and a workspace is open. Called
    /// each second, since another window may have changed them.
    pub(super) fn sync_web(&mut self, cx: &mut Context<Self>) {
        self.read_web_config();
        if self.show_settings && self.settings_ui.section == SettingsSection::WebPanel {
            self.web.read_page();
            cx.notify();
        }
        let workspace = self.current_workspace.filter(|_| self.web.config.enabled);
        if self.web.running.as_ref().map(|running| running.workspace) == workspace {
            return;
        }
        self.stop_web(cx);
        let Some(workspace) = workspace else { return };
        let assets = cx.asset_source().clone();
        let assets = Arc::new(move |path: &str| Some(assets.load(path).ok()??.into_owned()));
        match Panel::start(workspace, assets) {
            Ok((panel, heard)) => {
                let hears = cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    while let Ok(said) = heard.recv().await {
                        if this
                            .update(cx, |app, cx| app.hear_browser(said, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                self.web.running = Some(Running {
                    workspace,
                    panel,
                    _hears: hears,
                    shows: None,
                });
            }
            // Only if the system can't start a thread. Tried again next second.
            Err(error) => log::error!("the web panel could not start: {error:#}"),
        }
        cx.notify();
    }

    fn read_web_config(&mut self) {
        let written = muxel_store::web::config_path()
            .and_then(|path| std::fs::metadata(path).ok())
            .and_then(|meta| meta.modified().ok());
        if written == self.web.written && self.web.unreadable.is_none() {
            return;
        }
        match muxel_store::web::load_config() {
            Ok(config) => {
                self.web.config = config;
                self.web.unreadable = None;
            }
            Err(error) => {
                let error = format!("{error:#}");
                if self.web.unreadable.as_ref() != Some(&error) {
                    log::warn!("web panel: {error}");
                }
                self.web.unreadable = Some(error);
            }
        }
        self.web.written = written;
    }

    fn stop_web(&mut self, cx: &mut Context<Self>) {
        self.web.running = None;
        for browser in std::mem::take(&mut self.web.browsers).into_keys() {
            self.browser_left(browser, cx);
        }
    }

    fn hear_browser(&mut self, said: FromBrowser, cx: &mut Context<Self>) {
        match said {
            FromBrowser::Joined(browser) => {
                self.web.browsers.insert(browser.id, browser);
                self.show_browsers(cx);
                self.keep_browsers_current(cx);
                cx.notify();
            }
            FromBrowser::Left(browser) => {
                self.web.browsers.remove(&browser);
                self.browser_left(browser, cx);
                if self.web.browsers.is_empty()
                    && let Some(running) = &mut self.web.running
                {
                    running.shows = None;
                }
                cx.notify();
            }
            FromBrowser::Watch { pane, answer, .. } => {
                if let Some(session) = self.paste_session(pane, cx) {
                    let _ = answer.send(feed(session.attach_viewer(HISTORY)));
                }
            }
            FromBrowser::Do {
                browser,
                command,
                answer,
            } => {
                match self.do_for_browser(browser, command, cx) {
                    Ok(()) => answer.done(),
                    Err(why) => answer.refused(why),
                }
                self.show_browsers(cx);
            }
            FromBrowser::StatusChanged => cx.notify(),
        }
    }

    /// Its terminals get the size of their panes back.
    fn browser_left(&mut self, browser: Uuid, cx: &App) {
        for (_, view) in self.terminal_views() {
            let session = view.read(cx).session();
            if session.held_size().is_some_and(|held| held.by == browser) {
                session.release_size();
            }
        }
    }

    fn keep_browsers_current(&mut self, cx: &mut Context<Self>) {
        let Some(running) = &mut self.web.running else {
            return;
        };
        running.shows.get_or_insert_with(|| {
            cx.spawn(async move |this: WeakEntity<Self>, cx| {
                loop {
                    cx.background_executor().timer(SHOW_EVERY).await;
                    if this.update(cx, |app, cx| app.show_browsers(cx)).is_err() {
                        break;
                    }
                }
            })
        });
    }

    fn do_for_browser(
        &mut self,
        browser: Uuid,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let session = |app: &Self, pane: Uuid| app.paste_session(pane, cx);
        match command {
            Command::Type { pane, text } => write(session(self, pane), |to| to.viewer_typed(&text)),
            Command::Press { pane, key } => write(session(self, pane), |to| {
                let modifiers = KeyModifiers {
                    control: key.ctrl,
                    shift: key.shift,
                    alt: key.alt,
                    platform: key.platform,
                };
                to.viewer_pressed(&key.key, &modifiers).map(drop)
            }),
            Command::Paste { pane, text } => {
                write(session(self, pane), |to| to.viewer_pasted(&text))
            }
            Command::Mouse { pane, report } => {
                // Each character is one byte; the old encoding isn't text.
                let bytes: Option<Vec<u8>> = report.chars().map(|c| u8::try_from(c).ok()).collect();
                if let Some((session, bytes)) = session(self, pane).zip(bytes) {
                    session.viewer_moused(&bytes);
                }
                Ok(())
            }
            Command::TakeSize { pane, cols, rows } => write(session(self, pane), |to| {
                to.hold_size(browser, cols, rows);
                Ok(())
            }),
            Command::OpenProject { project } => {
                cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    // Not deferred: that stops for a project no window shows.
                    Self::in_project_or_main(&this, Some(project), cx, |app, window, cx| {
                        app.ensure_project_terminals(project, window, cx);
                    });
                })
                .detach();
                Ok(())
            }
        }
    }
}

fn write(
    session: Option<Arc<TerminalSession>>,
    write: impl FnOnce(&TerminalSession) -> std::io::Result<()>,
) -> Result<(), String> {
    let session = session.ok_or_else(|| t("This pane has no running terminal").to_string())?;
    write(&session).map_err(|error| error.to_string())
}

fn feed(viewer: TerminalViewer) -> PaneFeed {
    Box::pin(futures::stream::unfold(viewer, |viewer| async move {
        let event = match viewer.next().await? {
            ViewerEvent::Screen { cols, rows, bytes } => PaneEvent::Screen { cols, rows, bytes },
            ViewerEvent::Output(bytes) => PaneEvent::Output(bytes),
        };
        Some((event, viewer))
    }))
}
