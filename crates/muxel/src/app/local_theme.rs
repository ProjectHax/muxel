//! New Window starts a separate process. Share just the choice through the
//! data root, so a second selector window follows too, even without an endpoint.

use super::{MuxelApp, watching::WatchTarget};
use crate::theme;
use gpui::{AsyncApp, Context};
use muxel_store::local_theme as store;

/// A desktop hook and a window observing its choice read the same inputs.
/// Only the hook publishes the change, and only after validation succeeds.
pub(super) enum Change {
    Follow(store::Selection, anyhow::Result<theme::local::Resolved>),
    Clear(Option<(String, String)>),
}

impl Change {
    pub(super) async fn read(selection: Option<store::Selection>, cx: &AsyncApp) -> Self {
        if let Some(selection) = selection {
            let loaded = theme::local::resolve(&selection.choice, cx).await;
            Self::Follow(selection, loaded)
        } else {
            // Another window may have saved a pick this one hasn't seen.
            cx.background_executor()
                .spawn(async {
                    let saved = muxel_store::try_load_settings().ok().flatten();
                    Self::Clear(saved.map(|s| (s.theme, s.theme_mode)))
                })
                .await
        }
    }

    pub(super) fn save(&self) -> anyhow::Result<()> {
        match self {
            Self::Follow(selection, Ok(_)) => store::save(selection),
            Self::Follow(_, Err(e)) => anyhow::bail!("{e:#}"),
            Self::Clear(_) => store::clear(),
        }
    }
}

impl MuxelApp {
    pub(crate) fn watch_local_theme(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = muxel_store::data_dir() else {
            return;
        };
        let spec = crate::file_watch::local_theme(&dir);
        self.poll_local_theme = self.watch(spec, WatchTarget::LocalTheme, cx).is_err();
        // Register first so we can't miss a change during startup.
        self.sync_local_theme(cx);
    }

    pub(super) fn apply_local_theme(&mut self, change: Change, cx: &mut Context<Self>) {
        match change {
            Change::Follow(selection, Ok(theme)) => {
                self.local_theme.install(selection, theme, &self.theme, cx);
            }
            Change::Follow(selection, Err(error)) => self.local_theme.failed_load(selection, error),
            Change::Clear(saved) => {
                if let Some((name, mode)) = saved {
                    self.theme = name;
                    self.theme_mode = mode;
                }
                self.local_theme.clear_active(cx);
                self.local_theme.apply(&self.theme, cx);
            }
        }
    }

    pub(super) fn sync_local_theme(&mut self, cx: &mut Context<Self>) {
        let revision = self.local_theme.revision();
        let generation = self.local_theme.generation;
        self.local_theme.reload = Some(cx.spawn(async move |this, cx| {
            let selection = match cx
                .background_executor()
                .spawn(async { store::load() })
                .await
            {
                Ok(selection) => selection,
                Err(e) => {
                    log::warn!("could not read desktop theme selection: {e:#}");
                    return;
                }
            };
            if selection.as_ref().map(|s| s.revision) == revision {
                return;
            }
            let change = Change::read(selection, cx).await;
            let _ = this.update(cx, |app, cx| {
                if app.local_theme.generation == generation {
                    app.apply_local_theme(change, cx);
                }
            });
        }));
    }
}
