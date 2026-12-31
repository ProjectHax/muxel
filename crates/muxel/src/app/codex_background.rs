//! Direct child turns of local Codex panes, read with the existing status poll.
use super::{MuxelApp, is_codex_program};
use gpui::Context;
use rollouts::{CodexReadBudget, CodexSubagents};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use uuid::Uuid;

mod rollouts;

pub(super) type Index = HashMap<PathBuf, CodexSubagents>;

struct Parent {
    pane: Uuid,
    launch: Uuid,
    binding: u64,
    generation: u64,
    thread: (String, SystemTime),
    running: Option<bool>,
}

#[derive(Default)]
pub(super) struct Parents(HashMap<PathBuf, Vec<Parent>>);

fn store(path: &Path) -> Option<&Path> {
    if !path.is_absolute() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return None;
        }
    }
    // sessions/YYYY/MM/DD/rollout-….jsonl
    path.ancestors().nth(4)
}

impl MuxelApp {
    pub(super) fn codex_parents(&self, home: Option<&Path>, cx: &Context<Self>) -> Parents {
        let default = home.map(|home| home.join(".codex/sessions"));
        let moved = std::env::var_os("CODEX_HOME")
            .filter(|p| !p.is_empty())
            .map(|home| PathBuf::from(home).join("sessions"));
        let mut parents = Parents::default();
        for pane in &self.workspace.instances {
            let (Some(id), Some(root), Some(view)) = (
                pane.session_id.as_ref(),
                pane.session_path.as_deref().and_then(store),
                self.terminal_view(pane.id),
            ) else {
                continue;
            };
            if !is_codex_program(pane.program.as_deref())
                || self
                    .workspace
                    .project(pane.project_id)
                    .is_none_or(|p| p.is_remote())
                || (Some(root) != default.as_deref() && Some(root) != moved.as_deref())
            {
                continue;
            }
            let terminal = view.read(cx);
            let session = terminal.session();
            if terminal.exited()
                || terminal.child_pid().is_none()
                || session.title_in_conversation(id) == Some(false)
            {
                continue;
            }
            parents.0.entry(root.to_owned()).or_default().push(Parent {
                pane: pane.id,
                launch: session.id,
                binding: session.binding_revision(),
                generation: self.session_discoveries.binding_generation(pane.id),
                thread: (id.clone(), session.launched_at()),
                running: None,
            });
        }
        parents
    }
}

impl Parents {
    pub(super) fn refresh(&mut self, index: &mut Index) {
        index.retain(|root, _| self.0.contains_key(root));
        let mut budget = CodexReadBudget::default();
        for (root, parents) in &mut self.0 {
            let requested: Vec<_> = parents.iter().map(|p| p.thread.clone()).collect();
            let state = index.entry(root.clone()).or_default().refresh(
                root,
                &requested,
                SystemTime::now(),
                &mut budget,
            );
            for parent in parents {
                if state.observed.contains(&parent.thread) {
                    parent.running = Some(state.running.contains(&parent.thread));
                }
            }
        }
    }

    pub(super) fn apply(self, app: &MuxelApp, cx: &mut Context<MuxelApp>) {
        for (root, parents) in self.0 {
            for parent in parents {
                let id = &parent.thread.0;
                if let Some(running) = parent.running
                    && app.session_discoveries.binding_generation(parent.pane) == parent.generation
                    && let Some(pane) = app.workspace.instance(parent.pane)
                    && pane.session_id.as_ref() == Some(id)
                    && pane.session_path.as_deref().and_then(store) == Some(root.as_path())
                    && Uuid::parse_str(id).is_ok()
                    && let Some(view) = app.terminal_view(parent.pane)
                    && view.read(cx).session().title_in_conversation(id) != Some(false)
                {
                    view.update(cx, |view, cx| {
                        view.set_codex_subagents(parent.launch, parent.binding, running, cx)
                    });
                }
            }
        }
    }
}
