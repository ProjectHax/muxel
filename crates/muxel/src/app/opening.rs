//! Keep a second click from opening the same window twice. Only move panes
//! or bind fields after the platform has made the new window.

use super::*;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum Opening {
    Console,
    Chat,
    Accomplishments,
    Settings,
    Diff((GitSource, String)),
    Project(Uuid),
    Pane(Uuid),
}

impl MuxelApp {
    pub(super) fn request_window(
        &mut self,
        key: Opening,
        options: gpui::WindowOptions,
        cx: &mut Context<Self>,
        build: impl FnOnce(
            &mut Self,
            WindowHandle<gpui_component::Root>,
            &mut Window,
            &mut Context<Self>,
        ) -> Option<gpui::AnyView>
        + 'static,
    ) {
        if self.opening.contains_key(&key) {
            return;
        }
        // A cancellation followed by a new request for the same window
        // must not let the first attempt consume the second.
        let request = Uuid::new_v4();
        self.opening.insert(key.clone(), request);
        let app = cx.weak_entity();
        let pending = key.clone();
        let opened = cx.open_window(options, move |window, cx| {
            let view = app.upgrade().and_then(|app| {
                app.update(cx, |this, cx| {
                    if this.opening.get(&pending) != Some(&request) {
                        return None;
                    }
                    this.opening.remove(&pending);
                    let handle = window.window_handle().downcast::<gpui_component::Root>()?;
                    build(this, handle, window, cx)
                })
            });
            let view = view.unwrap_or_else(|| {
                // Its owner went away or changed workspaces before the first draw.
                window.defer(cx, |window, _| window.remove_window());
                cx.new(|_| gpui::Empty).into()
            });
            cx.new(|cx| gpui_component::Root::new(view, window, cx).bg(cx.theme().background))
        });
        cx.spawn(async move |app, cx| {
            if let Err(e) = opened.await {
                let _ = app.update(cx, |this, cx| {
                    if this.opening.get(&key) != Some(&request) {
                        return;
                    }
                    this.opening.remove(&key);
                    log::warn!("could not open {key:?} window: {e:#}");
                    match key {
                        Opening::Project(_) => this.add_event(
                            NotifKind::Error,
                            t("Multi-monitor"),
                            tf("Couldn't open a window: {err}", &[("err", &format!("{e}"))]),
                        ),
                        Opening::Settings => {
                            this.settings.settings_floating = false;
                            this.persist_settings();
                        }
                        _ => {}
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }
}
