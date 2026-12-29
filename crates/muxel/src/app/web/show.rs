//! What browsers are shown of the app.

use super::super::{
    MuxelApp, color_status, done_is_read, instance_icon_path, project_text_color,
    shown_terminal_status, worktree_color,
};
use crate::theme;
use gpui::{App, Hsla, Rgba};
use gpui_component::ActiveTheme as _;
use muxel_core::{InstanceKind, PaneNode, Project, SplitDirection};
use muxel_terminal::AgentStatus;
use muxel_web as web;
use std::collections::BTreeMap;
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
            mono_size: self.settings.font_size * self.settings.zoom,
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
            worktree: worktree.map(|worktree| web::Worktree {
                id: worktree.id,
                name: worktree.name.clone(),
                color: css(worktree_color(worktree.color)),
            }),
            pinned: instance.pinned,
            run: self
                .terminal_view(iid)
                .map(|view| view.read(cx).session().id),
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
                };
                Some((iid, shown))
            })
            .collect()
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
            stacked,
            sizes,
            parts,
        } = layout(&node)
        else {
            panic!("a split");
        };
        assert!(stacked);
        assert_eq!(sizes, [1.0, 2.0]);
        assert!(matches!(&parts[1], Layout::Tabs { panes, active: 0, .. } if panes == &[below]));
    }
}
