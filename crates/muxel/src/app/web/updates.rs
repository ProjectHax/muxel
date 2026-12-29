//! muxel's own updates, from a browser.

use super::super::{ConfirmAction, MuxelApp, UpdateState};
use super::ask::Did;
use crate::i18n::t;
use crate::update;
use gpui::Context;
use muxel_core::control::StartupTurnOwner;
use muxel_web::{self as web, UpdateStep};

impl MuxelApp {
    pub(super) fn web_update(&self) -> web::Update {
        let step = match &self.update_state {
            _ if !update::OFFICIAL_RELEASE => UpdateStep::Off,
            UpdateState::Idle => UpdateStep::Idle,
            UpdateState::Checking => UpdateStep::Checking,
            UpdateState::UpToDate => UpdateStep::UpToDate,
            UpdateState::Available(info) => UpdateStep::Available {
                version: info.version.clone(),
                notes: info.notes.trim().to_string(),
                by_hand: (!self.install_kind.self_updatable()).then(|| {
                    self.install_kind
                        .upgrade_hint()
                        .unwrap_or_default()
                        .to_string()
                }),
            },
            UpdateState::Downloading => UpdateStep::Downloading,
            UpdateState::Ready { error, .. } => UpdateStep::Ready {
                error: error.as_ref().map(ToString::to_string),
            },
            UpdateState::Restarting(phase) => UpdateStep::Restarting {
                text: phase.message().to_string(),
            },
            UpdateState::Error(why) => UpdateStep::Failed { why: why.clone() },
        };
        web::Update {
            version: update::APP_VERSION.to_string(),
            step,
        }
    }

    /// Restart into the update that is there, after a question if that would interrupt
    /// something. `asked` is what the browser was told that it would.
    pub(in super::super) fn web_restart(
        &mut self,
        asked: Option<&[String]>,
        cx: &mut Context<Self>,
    ) -> Did {
        if !matches!(self.update_state, UpdateState::Ready { .. }) || self.confirm_quit {
            return Err(t("There is no update to restart for").to_string());
        }
        // As for the desktop's question: nothing may start while this looks.
        let _dispatch = StartupTurnOwner::hold_argument_dispatch();
        if self.startup_argument_dispatching() {
            return Err(t("Waiting for terminal launches and editor moves to finish…").to_string());
        }
        let rows = self.restart_question_rows(cx);
        if rows.is_empty() || asked == Some(&*rows) {
            self.begin_pending_restart(cx);
            return Ok(None);
        }
        let details = rows
            .iter()
            .map(|row| (row.clone().into(), "".into()))
            .collect();
        self.request_confirm_with_details(
            t("Restart muxel?"),
            t("Restart may interrupt this work."),
            t("Restart"),
            details,
            ConfirmAction::RestartForUpdate(rows),
            cx,
        );
        Ok(None)
    }
}
