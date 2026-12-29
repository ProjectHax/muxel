//! Where the app shows chats: in the main window, and in a window of their own.
//! The chats themselves are in [`ChatHub`], and are drawn by [`ChatView`].

use super::*;
use crate::chat_hub::{ChatHub, ChatSetup, SharedSetup};
use crate::chat_view::ChatView;
use muxel_store::chats::ChatStore;

#[derive(Default)]
pub(super) struct ChatUi {
    /// Made when chats are first shown.
    hub: Option<Entity<ChatHub>>,
    /// What the hub reads of the settings.
    setup: SharedSetup,
    pub(super) view: Option<Entity<ChatView>>,
    pub(super) window: Option<WindowHandle<gpui_component::Root>>,
}

impl ChatUi {
    pub(super) fn hub(&self) -> Option<&Entity<ChatHub>> {
        self.hub.as_ref()
    }
}

impl MuxelApp {
    /// Tell the chats what the settings say now.
    pub(super) fn update_chat_setup(&self) {
        let setup = ChatSetup::new(&self.settings.chat_system_prompt, &self.presets);
        *self.chat_ui.setup.lock().unwrap_or_else(|e| e.into_inner()) = setup;
    }

    /// Whether a chat is being answered, which quitting would cut short.
    pub(super) fn chat_is_answering(&self, cx: &App) -> bool {
        (self.chat_ui.hub.as_ref()).is_some_and(|hub| hub.read(cx).is_answering())
    }

    pub(super) fn chat_hub(&mut self, cx: &mut Context<Self>) -> Entity<ChatHub> {
        self.update_chat_setup();
        if let Some(hub) = &self.chat_ui.hub {
            // A CLI may have been installed since.
            hub.update(cx, |hub, _| hub.look_for_programs());
            return hub.clone();
        }
        // Without a data folder chats last until muxel closes, somewhere another
        // user of the computer can't have made first.
        let store = ChatStore::open().unwrap_or_else(|| {
            ChatStore::at(std::env::temp_dir().join(format!("muxel-chats-{}", Uuid::new_v4())))
        });
        let setup = Arc::clone(&self.chat_ui.setup);
        let hub = cx.new(|cx| ChatHub::new(store, setup, cx));
        self.chat_ui.hub = Some(hub.clone());
        hub
    }

    /// Make the main window's Chat view ready, with the message box focused.
    pub(super) fn show_chat_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hub = self.chat_hub(cx);
        let view = match &self.chat_ui.view {
            Some(view) => view.clone(),
            None => {
                let app = cx.weak_entity();
                let view = cx.new(|cx| ChatView::new(hub, app, None, false, window, cx));
                self.chat_ui.view = Some(view.clone());
                view
            }
        };
        view.update(cx, |view, cx| {
            view.load_models(cx);
            view.focus_input(window, cx);
        });
    }

    /// Go back to the panes, if the main window shows chats.
    pub(crate) fn close_chat_view(&mut self, cx: &mut Context<Self>) {
        if self.main_view == hotbar::MainView::Chat {
            self.main_view = hotbar::MainView::Panes;
        }
        cx.notify();
    }

    /// Open chats in a window of their own, on `chat` or a new one, or bring the
    /// one that is open forward.
    pub(crate) fn pop_out_chat(&mut self, chat: Option<Uuid>, cx: &mut Context<Self>) {
        if let Some(handle) = self.chat_ui.window {
            if handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
            self.chat_ui.window = None;
        }
        let hub = self.chat_hub(cx);
        let app = cx.weak_entity();
        let bounds = Bounds::centered(None, size(px(1000.0), px(760.0)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(640.0), px(420.0))),
                ..crate::window_options()
            },
            move |window, cx| {
                ui_profile::register_profile_window(
                    ui_profile::ProfileWindowKind::Auxiliary,
                    window,
                );
                window.set_window_title("muxel — chat");
                // It must not read the app, whose update this runs inside.
                let view = cx.new(|cx| {
                    let mut view = ChatView::new(hub, app, chat, true, window, cx);
                    view.load_models(cx);
                    view.focus_input(window, cx);
                    view
                });
                cx.new(|cx| gpui_component::Root::new(view, window, cx).bg(cx.theme().background))
            },
        );
        match opened {
            Ok(handle) => self.chat_ui.window = Some(handle),
            Err(e) => log::warn!("could not open the chat window: {e:#}"),
        }
    }
}
