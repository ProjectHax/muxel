//! What browsers are shown of the app.

use super::super::libraries_ui::active_loop_ids;
use super::super::settings_shell::unnamed_or;
use super::super::{
    MuxelApp, NotifKind, color_status, done_is_read, instance_icon_path, preset_icon_path,
    project_text_color, shown_terminal_status, worktree_color,
};
use crate::settings_view::DEFAULT_KEYBINDINGS;
use crate::theme;
use gpui::{App, Hsla, Rgba, SharedString};
use gpui_component::ActiveTheme as _;
use muxel_core::recoverable_close::CloseStage;
use muxel_core::worktree::Worktree;
use muxel_core::{InstanceKind, PaneNode, PresetKind, Project, SplitDirection};
use muxel_terminal::AgentStatus;
use muxel_web as web;
use std::collections::BTreeMap;
use std::time::Instant;
use uuid::Uuid;

impl MuxelApp {
    /// Bring every browser up to date. The panel sends only what changed.
    pub(super) fn show_browsers(&self, cx: &App) {
        let Some(running) = &self.web.running else {
            return;
        };
        if self.web.browsers.is_empty() {
            return;
        }
        for state in [
            web::State::Workspace(self.web_workspace(running.workspace)),
            web::State::Theme(self.web_theme(cx)),
            web::State::Projects(self.web_projects(cx)),
            web::State::Statuses(self.web_statuses(cx)),
            web::State::Launcher(self.web_launcher()),
            web::State::Notifications(self.web_notifications()),
            web::State::Closing(self.web_closing()),
            web::State::Repos(self.web_repos()),
            web::State::Alarm(self.web_alarm()),
            web::State::Update(self.web_update()),
        ] {
            running.panel.publish(state);
        }
    }

    fn web_workspace(&self, id: Uuid) -> web::Workspace {
        let known = self.workspaces.workspaces.iter();
        let name = known.into_iter().find(|workspace| workspace.id == id);
        web::Workspace {
            id,
            name: name
                .map(|workspace| workspace.name.clone())
                .unwrap_or_default(),
            host: crate::control::local_hostname().to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    fn web_theme(&self, cx: &App) -> web::Theme {
        let theme = cx.theme();
        let colors = [
            ("background", theme.background),
            ("foreground", theme.foreground),
            ("border", theme.border),
            ("secondary", theme.secondary),
            ("muted", theme.muted),
            ("muted-foreground", theme.muted_foreground),
            ("sidebar", theme.sidebar),
            ("sidebar-foreground", theme.sidebar_foreground),
            ("sidebar-accent", theme.sidebar_accent),
            ("sidebar-accent-foreground", theme.sidebar_accent_foreground),
            ("title-bar", theme.title_bar),
            ("tab-active", theme.tab_active),
            ("primary", theme.primary),
            ("primary-foreground", theme.primary_foreground),
            ("warning", theme.warning),
            ("danger", theme.danger),
            ("success", theme.success),
        ];
        let palette = theme::palette_from_theme(cx);
        let solid = |color: u32| format!("#{color:06x}");
        web::Theme {
            dark: theme.mode.is_dark(),
            colors: colors
                .map(|(name, color)| (name.to_string(), css(color)))
                .into(),
            terminal: web::TerminalColors {
                background: solid(palette.background),
                foreground: solid(palette.foreground),
                cursor: solid(palette.cursor),
                selection: css(palette.selection_hsla()),
                ansi: palette.ansi.map(solid).to_vec(),
            },
            mono_font: self.settings.font_family.clone(),
        }
    }

    pub(super) fn web_projects(&self, cx: &App) -> Vec<web::Project> {
        let projects = self.workspace.projects.iter();
        projects
            .map(|project| web::Project {
                id: project.id,
                name: project.name.clone(),
                path: project.root_path.display().to_string(),
                remote: self.web_remote(project),
                color: project_text_color(project).map(css),
                layout: project.layout.as_ref().map(layout),
                panes: self
                    .panes_by_worktree(project)
                    .into_iter()
                    .filter_map(|(_, iid)| self.web_pane(iid, cx))
                    .collect(),
                kept: self
                    .workspace
                    .worktrees
                    .iter()
                    .filter(|worktree| worktree.project_id == project.id)
                    .filter(|worktree| self.workspace.instances_using(worktree.id).is_empty())
                    .map(web_worktree)
                    .collect(),
                startup: project.startup.len(),
                unreachable: self
                    .remote_connect_failed
                    .get(&project.id)
                    .filter(|_| !self.project_has_live_panes(project.id))
                    .cloned(),
            })
            .collect()
    }

    fn web_remote(&self, project: &Project) -> Option<String> {
        let host = project.remote.as_ref()?.host_id;
        let host = self.remotes.iter().find(|known| known.id == host);
        Some(host.map(|host| host.name.clone()).unwrap_or_default())
    }

    fn web_pane(&self, iid: Uuid, cx: &App) -> Option<web::Pane> {
        let instance = self.workspace.instance(iid)?;
        let icon = instance_icon_path(instance.kind, instance.program.as_deref());
        let worktree = instance
            .worktree_id
            .and_then(|id| self.workspace.worktree(id));
        Some(web::Pane {
            id: iid,
            title: self.instance_title(iid, cx).to_string(),
            icon: icon.trim_start_matches("icons/").to_string(),
            kind: match instance.kind {
                InstanceKind::Terminal => web::PaneKind::Terminal,
                InstanceKind::Editor => web::PaneKind::Editor,
                InstanceKind::Diff => web::PaneKind::Diff,
                InstanceKind::Browser => web::PaneKind::Browser,
            },
            worktree: worktree.map(web_worktree),
            pinned: instance.pinned,
            run: self
                .terminal_view(iid)
                .map(|view| view.read(cx).session().id),
            url: instance
                .browser_url
                .clone()
                .filter(|_| instance.kind == InstanceKind::Browser),
        })
    }

    pub(super) fn web_statuses(&self, cx: &App) -> BTreeMap<Uuid, web::PaneStatus> {
        self.terminal_views()
            .filter_map(|(&iid, view)| {
                let instance = self.workspace.instance(iid)?;
                let view = view.read(cx);
                let status = shown_terminal_status(
                    view,
                    Some(instance),
                    self.restoring_activity.contains(&iid),
                    self.in_startup_window(iid),
                );
                let (cols, rows) = view.session().size();
                let shown = web::PaneStatus {
                    status: match color_status(status, self.shows_ended(iid, cx)) {
                        AgentStatus::Working => web::Status::Working,
                        AgentStatus::Idle => web::Status::Idle,
                        AgentStatus::Blocked => web::Status::Blocked,
                        AgentStatus::Done => web::Status::Done,
                    },
                    seen: done_is_read(status, Some(&instance.activity)),
                    label: self.pane_status_label(iid, status, &instance.activity, cx),
                    cols,
                    rows,
                    sized_by: view.session().held_size().map(|held| held.by),
                    auto: web::Auto {
                        on: self.auto_continue_on(iid),
                        message: self.continue_message_for(iid),
                        own: self.has_own_continue_message(iid),
                    },
                    asked: self.web_asked(iid, cx),
                };
                Some((iid, shown))
            })
            .collect()
    }
}

impl MuxelApp {
    pub(super) fn web_launcher(&self) -> web::Launcher {
        let icon = |path: SharedString| Some(path.trim_start_matches("icons/").to_string());
        let running = active_loop_ids(&self.running_loops, true);
        let engine = self.workflow_engine.as_ref();
        web::Launcher {
            presets: self
                .presets
                .iter()
                .map(|preset| web::Launchable {
                    id: preset.id,
                    name: preset.name.clone(),
                    icon: icon(preset_icon_path(preset)),
                    url: (preset.kind == PresetKind::Browser).then(|| preset.url.clone()),
                    require_input: false,
                })
                .collect(),
            preset: self
                .presets
                .get(self.current_preset)
                .map(|preset| preset.id),
            place: if self.settings.new_agents_open_as_panes() {
                web::Place::Right
            } else {
                web::Place::Tab
            },
            use_worktree: self.use_worktree,
            use_tmux: self.tmux_available.then_some(self.use_tmux),
            runners: self
                .runners
                .iter()
                .map(|runner| web::Launchable {
                    id: runner.id,
                    name: runner.name.clone(),
                    icon: None,
                    url: None,
                    require_input: runner.require_input,
                })
                .collect(),
            snippets: self
                .snippets
                .iter()
                .map(|snippet| named(snippet.id, &snippet.name))
                .collect(),
            loops: self
                .loops
                .iter()
                .map(|one| web::Scheduled {
                    id: one.id,
                    name: one.name.clone(),
                    project: one.project_id,
                    running: running.contains(&one.id),
                })
                .collect(),
            workflows: self
                .workflows
                .iter()
                .map(|one| web::Scheduled {
                    id: one.id,
                    name: unnamed_or(&one.name),
                    project: one.project_id,
                    running: engine.is_some_and(|engine| {
                        engine.is_running(one.id) || engine.awaiting_head(one.id)
                    }),
                })
                .collect(),
            workflows_paused: engine.is_some_and(|engine| engine.paused()),
            workflows_waiting: self.workflows_ui.attention,
            tasks: self.tasks_available().then(|| self.tasks_badge()),
            libraries: self.web_libraries(),
            shortcuts: DEFAULT_KEYBINDINGS
                .iter()
                .map(|(action, ..)| (action.to_string(), self.effective_keystroke(action)))
                .collect(),
        }
    }

    fn web_notifications(&self) -> Vec<web::Notification> {
        let newest_first = self.notifications.iter().rev();
        newest_first
            .map(|note| web::Notification {
                id: note.id,
                pane: note.instance,
                kind: match note.kind {
                    NotifKind::Blocked => web::NotificationKind::Blocked,
                    NotifKind::Done => web::NotificationKind::Done,
                    NotifKind::Success => web::NotificationKind::Success,
                    NotifKind::Error => web::NotificationKind::Error,
                },
                title: note.title.clone(),
                text: match &note.words {
                    Some(words) => words.to_string(),
                    None => note.subtitle.clone(),
                },
                browser: note.browser,
            })
            .collect()
    }

    pub(super) fn web_repos(&self) -> web::Repos {
        let known = self.project_branches.iter();
        let branches = known.filter_map(|(pid, current)| {
            let all = self.project_branch_lists.get(pid);
            let all = all.cloned().unwrap_or_default();
            // Neither of the two: it isn't a repository.
            let is_repo = current.is_some() || !all.is_empty();
            let current = current.clone();
            is_repo.then_some((*pid, web::Branches { current, all }))
        });
        web::Repos {
            branches: branches.collect(),
            changed: self
                .worktree_changes
                .iter()
                .map(|(wid, files)| (*wid, *files))
                .collect(),
            pull_requests: self.gh_available,
        }
    }

    fn web_closing(&self) -> Vec<web::Closing> {
        let now = Instant::now();
        let newest_first = self.close_groups.iter().rev();
        newest_first
            .map(|group| {
                let counts = group.stage() == CloseStage::CountingDown;
                let left = group.countdown_remaining(now);
                web::Closing {
                    id: group.id,
                    text: self.close_group_text(group).to_string(),
                    seconds: counts.then(|| left.as_secs_f32().ceil() as u32),
                    needs_decision: group.needs_decision && !group.undoing,
                }
            })
            .collect()
    }
}

pub(super) fn web_worktree(worktree: &Worktree) -> web::Worktree {
    web::Worktree {
        id: worktree.id,
        name: worktree.name.clone(),
        color: css(worktree_color(worktree.color)),
    }
}

fn named(id: Uuid, name: &str) -> web::Launchable {
    web::Launchable {
        id,
        name: name.to_string(),
        icon: None,
        url: None,
        require_input: false,
    }
}

fn layout(node: &PaneNode) -> web::Layout {
    match node {
        PaneNode::Leaf(leaf) => web::Layout::Tabs {
            id: leaf.pane_id,
            panes: leaf.tabs.clone(),
            active: leaf.active,
        },
        PaneNode::Split {
            direction,
            sizes,
            children,
        } => web::Layout::Split {
            key: node.split_key(),
            stacked: *direction == SplitDirection::Vertical,
            sizes: sizes.clone(),
            parts: children.iter().map(layout).collect(),
        },
    }
}

fn css(color: Hsla) -> String {
    let Rgba { r, g, b, a } = color.into();
    let byte = |part: f32| (part.clamp(0.0, 1.0) * 255.0).round() as u8;
    let solid = format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b));
    match byte(a) {
        255 => solid,
        alpha => format!("{solid}{alpha:02x}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{css, layout};
    use gpui::{Hsla, rgb, rgba};
    use muxel_core::{PaneNode, SplitDirection, Uuid};
    use muxel_web::Layout;

    #[test]
    fn colours_keep_what_shows_through_them() {
        assert_eq!(css(Hsla::from(rgb(0x1a2b3c))), "#1a2b3c");
        assert_eq!(css(Hsla::from(rgba(0x1a2b3c80))), "#1a2b3c80");
    }

    #[test]
    fn a_vertical_split_is_stacked() {
        let (above, below) = (Uuid::new_v4(), Uuid::new_v4());
        let node = PaneNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![1.0, 2.0],
            children: vec![PaneNode::leaf(above), PaneNode::leaf(below)],
        };
        let Layout::Split {
            key,
            stacked,
            sizes,
            parts,
        } = layout(&node)
        else {
            panic!("a split");
        };
        assert!(stacked);
        assert_eq!(key, node.split_key());
        assert_eq!(sizes, [1.0, 2.0]);
        assert!(matches!(&parts[1], Layout::Tabs { panes, active: 0, .. } if panes == &[below]));
    }
}
