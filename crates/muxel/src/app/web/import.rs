//! Taking agents into a project, for a browser, that were started outside muxel.

use super::super::MuxelApp;
use super::ask::Did;
use super::files::Wanted;
use crate::i18n::t;
use gpui::{Context, Window};
use muxel_core::import::{ImportCandidate, ImportSource};
use muxel_web::{FoundAs, Importable, Outsider, Told};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// By browser, what was found for it last.
#[derive(Clone, Default)]
pub(super) struct Outsiders(Arc<Mutex<HashMap<Uuid, Vec<Found>>>>);

struct Found {
    id: Uuid,
    project: Uuid,
    candidate: ImportCandidate,
}

impl Outsiders {
    fn keep(&self, browser: Uuid, project: Uuid, found: Vec<ImportCandidate>) -> Vec<Outsider> {
        let found = found.into_iter().map(|candidate| Found {
            id: Uuid::new_v4(),
            project,
            candidate,
        });
        let found: Vec<Found> = found.collect();
        let shown = found.iter().map(shown).collect();
        self.0.lock().unwrap().insert(browser, found);
        shown
    }

    /// It is in muxel after this, so it is no longer one of them.
    fn take(&self, browser: Uuid, id: Uuid) -> Option<Found> {
        let mut all = self.0.lock().unwrap();
        let found = all.get_mut(&browser)?;
        let at = found.iter().position(|one| one.id == id)?;
        Some(found.remove(at))
    }

    pub(super) fn forget(&self, browser: Uuid) {
        self.0.lock().unwrap().remove(&browser);
    }
}

fn shown(found: &Found) -> Outsider {
    let ImportCandidate {
        source,
        preset_name,
        cwd,
        in_tree,
        summary,
        ..
    } = &found.candidate;
    Outsider {
        id: found.id,
        name: preset_name.clone(),
        found: match source {
            ImportSource::TmuxSession { session } => FoundAs::Tmux {
                session: session.to_string(),
            },
            ImportSource::Running { pid, session_id } => FoundAs::Running {
                pid: *pid,
                conversation: session_id.is_some(),
            },
            ImportSource::Conversation { modified, .. } => FoundAs::Conversation {
                modified: *modified,
            },
        },
        summary: summary.clone(),
        folder: cwd.clone(),
        in_project: *in_tree,
    }
}

impl MuxelApp {
    pub(super) fn web_importable(
        &self,
        browser: Option<Uuid>,
        project: Uuid,
        cx: &Context<Self>,
    ) -> Result<Wanted, String> {
        let browser = browser.ok_or_else(|| t("Reload the page first.").to_string())?;
        let closed = || t("That project is closed").to_string();
        let scan = self.import_scan(project, cx).ok_or_else(closed)?;
        let outsiders = self.web.outsiders.clone();
        Ok(Wanted::new(move || {
            let found = outsiders.keep(browser, project, scan()?);
            Ok(Told::Importable(Importable { found }))
        }))
    }

    /// Answers with the pane that has it.
    pub(super) fn web_import(
        &mut self,
        browser: Uuid,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        let gone = || t("That is no longer listed. Look again.").to_string();
        let found = self.web.outsiders.take(browser, id).ok_or_else(gone)?;
        if self.workspace.project(found.project).is_none() {
            return Err(t("That project is closed").to_string());
        }
        let pane = self.take_in(found.project, &found.candidate, window, cx);
        pane.map(Some).ok_or_else(|| {
            t("Nothing muxel can take over: it isn't in tmux, and its conversation couldn't be identified.").to_string()
        })
    }

    #[cfg(all(test, not(target_os = "macos"), unix))]
    pub(super) fn found_for(
        &self,
        browser: Uuid,
        project: Uuid,
        found: Vec<ImportCandidate>,
    ) -> Vec<Outsider> {
        self.web.outsiders.keep(browser, project, found)
    }
}
