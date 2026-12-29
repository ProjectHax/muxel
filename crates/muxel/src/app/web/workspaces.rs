//! The list of workspaces, for a browser that chooses one.

use super::super::MuxelApp;
use super::act::LONGEST_NAME;
use crate::i18n::t;
use gpui::Context;
use uuid::Uuid;

impl MuxelApp {
    /// A new one, which no window has open yet.
    pub(super) fn web_new_workspace(&mut self, name: &str) -> Result<Uuid, String> {
        let name: String = name.trim().chars().take(LONGEST_NAME).collect();
        if name.is_empty() {
            return Err(t("Give it a name.").to_string());
        }
        Ok(self.add_workspace(name))
    }

    pub(super) fn web_delete_workspace(
        &mut self,
        id: Uuid,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let open = || t("A muxel window has that workspace open. Close it first.").to_string();
        if self.current_workspace == Some(id) || muxel_store::workspace_in_use(id) {
            return Err(open());
        }
        // Another window may have made or deleted some.
        self.refresh_workspace_selector();
        if self.workspaces.workspaces.len() <= 1 {
            return Err(t("The last workspace can't be deleted.").to_string());
        }
        self.delete_workspace(id, cx);
        let listed = self.workspaces.workspaces.iter().any(|one| one.id == id);
        // A window opened it just now.
        (!listed).then_some(()).ok_or_else(open)
    }
}
