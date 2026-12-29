//! Editors with unsaved text stay open here, whatever layout another computer has saved.

use super::{ConfirmAction, MuxelApp, NotifKind, RedockAnchor, RenameTarget, Unreadable};
use crate::i18n::{t, tf};
use gpui::{App, Context, Window};
use muxel_core::{PaneNode, Project, RemoteLayout};
use uuid::Uuid;

impl MuxelApp {
    /// Whether pane `iid` is one that only this computer has.
    pub(super) fn is_only_here(&self, iid: Uuid) -> bool {
        let pane = self.workspace.instance(iid);
        pane.is_some_and(|pane| pane.only_here.is_some())
    }

    /// Whether pane `iid` is an editor with unsaved text. It can also be one that waits for
    /// the main window to draw it.
    pub(super) fn has_unsaved_text(&self, iid: Uuid, cx: &App) -> bool {
        let editor = self.editors.get(&iid);
        let mut waiting = self.pending_editor_rebuild.iter();
        editor.is_some_and(|editor| editor.read(cx).is_dirty(cx))
            || waiting.any(|(pane, editor)| *pane == iid && editor.dirty)
    }

    /// The layout of project `pid` is about to be replaced by `remote`, from another
    /// computer. Editors with unsaved text whose pane isn't in it become panes that only
    /// this computer has: closed there, they stay closed there. If their pane comes back
    /// from there, that's another one.
    pub(super) fn keep_unsaved_editors(&mut self, pid: Uuid, remote: &RemoteLayout, cx: &App) {
        let panes = self.workspace.project(pid).map(Project::instances);
        let layout = remote.layout.as_ref().map(PaneNode::collect_instances);
        let layout = layout.unwrap_or_default();
        let there = |iid| layout.contains(&iid) && remote.instances.iter().any(|i| i.id == iid);
        for iid in panes.unwrap_or_default() {
            if there(iid) || self.is_only_here(iid) || !self.has_unsaved_text(iid, cx) {
                continue;
            }
            let pane = self.keep_only_here(iid);
            let Some(pane) = pane.and_then(|pane| self.workspace.instance(pane)) else {
                continue;
            };
            let path = pane.editor_path.as_ref();
            let file = path.and_then(|path| Some(path.file_name()?.to_string_lossy()));
            let detail = tf(
                "“{name}” isn't in the layout from another computer. It has unsaved text, so it stays open, on this computer only.",
                &[("name", file.as_deref().unwrap_or(pane.display_name()))],
            );
            self.add_event(NotifKind::Error, t("Editor kept open"), detail);
        }
    }

    /// Make the pane of editor `iid` one that only this computer has. It gets a new id
    /// ([`muxel_core::Workspace::keep_only_here`]), and what was noted here about the old one
    /// is about this one from now on. A load, a save or a file dialog under way asks
    /// [`Self::pane_now`].
    fn keep_only_here(&mut self, iid: Uuid) -> Option<Uuid> {
        let new = self.workspace.keep_only_here(iid)?;
        self.kept_panes.push((iid, new));
        if let Some(editor) = self.editors.remove(&iid) {
            self.editors.insert(new, editor);
        }
        // Someone was closing it here at that moment, with others. It stays open.
        self.close_requests.remove(&iid);

        let editors = self.pending_editor_redock.iter_mut();
        let pages = self.pending_browser_redock.iter_mut();
        let beside = editors.map(|(.., beside)| beside);
        let beside = beside.chain(pages.map(|(.., beside)| beside));
        let beside = beside.chain(self.popouts.values_mut().map(|popout| &mut popout.redock));
        let mut noted: Vec<&mut Uuid> = beside.filter_map(RedockAnchor::pane_mut).collect();
        noted.extend(self.pending_editor_rebuild.iter_mut().map(|(pane, _)| pane));
        noted.extend(self.active_instance.as_mut());
        noted.extend(self.maximized.as_mut());
        let typed_in = self.keyboard_panes.values_mut();
        noted.extend(typed_in.filter_map(|last| last.iid.as_mut()));
        let notes = self.notifications.iter_mut();
        noted.extend(notes.filter_map(|note| note.instance.as_mut()));
        let targets = [&mut self.palette_target, &mut self.snippets_menu_target];
        noted.extend(targets.into_iter().flatten().map(|target| &mut target.iid));
        noted.extend(self.place_menu.as_mut().map(|(pane, ..)| pane));
        noted.extend(self.tab_drop.as_mut().map(|(pane, _)| pane));
        noted.extend(self.pane_drop.as_mut().map(|(pane, _)| pane));
        if let Some(RenameTarget::Instance(pane)) = &mut self.rename {
            noted.push(pane);
        }
        for confirm in self.confirm.iter_mut().chain(self.web.questions()) {
            match &mut confirm.action {
                ConfirmAction::CloseBatch(panes) => noted.extend(panes),
                ConfirmAction::SaveEditorBeforeClose { iid: pane, rest } => {
                    noted.push(pane);
                    noted.extend(rest);
                }
                ConfirmAction::FileTooLarge(pane) => noted.push(pane),
                _ => {}
            }
        }
        for pane in noted {
            if *pane == iid {
                *pane = new;
            }
        }
        Some(new)
    }

    /// What pane `iid` is called now, for something that began when `kept_panes` had `since`
    /// entries. The other computer can have opened `iid` again since then, as another pane,
    /// so neither the id alone nor what is open tells.
    pub(super) fn pane_now(&self, iid: Uuid, since: usize) -> Uuid {
        let mut kept = self.kept_panes.iter().skip(since);
        let kept = kept.find(|(then, _)| *then == iid);
        kept.map_or(iid, |(_, now)| *now)
    }

    /// The host sent `content`, the file at `path`, for what was pane `iid` when `kept_panes`
    /// had `since` entries. Returns what it's called now.
    pub(super) fn remote_text_came(
        &mut self,
        iid: Uuid,
        since: usize,
        path: &str,
        content: Result<Option<String>, Unreadable>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Uuid {
        let iid = self.pane_now(iid, since);
        self.apply_remote_editor_content(iid, path, content, window, cx);
        iid
    }

    /// [`Self::pane_now`] for `iid` and the `rest` that closes with it.
    pub(super) fn close_now(
        &self,
        iid: Uuid,
        mut rest: Vec<Uuid>,
        since: usize,
    ) -> (Uuid, Vec<Uuid>) {
        for pane in &mut rest {
            *pane = self.pane_now(*pane, since);
        }
        (self.pane_now(iid, since), rest)
    }
}

impl RedockAnchor {
    /// The pane beside which one docks again.
    fn pane_mut(&mut self) -> Option<&mut Uuid> {
        match self {
            Self::Tab { sibling: pane, .. } | Self::Split { anchor: pane, .. } => Some(pane),
            Self::Floating => None,
        }
    }
}
