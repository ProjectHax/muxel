//! What the desktop shows of browsers that have this workspace open.

use super::super::{MuxelApp, SettingsSection};
use crate::i18n::{t, tf};
use gpui::{Context, SharedString};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Icon, Sizable as _};
use uuid::Uuid;

impl MuxelApp {
    /// Says who has this workspace open in a browser, while anyone has.
    pub(in crate::app) fn web_visitors_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let mut visitors: Vec<String> = self
            .web
            .browsers
            .values()
            .map(|(browser, _)| match browser.address {
                Some(address) => format!("{} · {address}", browser.name),
                None => browser.name.clone(),
            })
            .collect();
        if visitors.is_empty() {
            return None;
        }
        visitors.sort();
        let tip = tf(
            "Open in a browser: {browsers}",
            &[("browsers", &visitors.join(", "))],
        );
        Some(
            Button::new("web-visitors")
                .ghost()
                .icon(Icon::empty().path("icons/globe.svg"))
                .tooltip(tip)
                .on_click(cx.listener(|this, _ev, window, cx| {
                    if !this.show_settings {
                        this.toggle_settings(window, cx);
                    }
                    this.set_section(SettingsSection::WebPanel, cx);
                })),
        )
    }

    /// Gives a terminal the size of its pane here, while a browser decides it.
    /// Clicking or typing in it does the same.
    pub(in crate::app) fn own_size_button(
        &self,
        iid: Uuid,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        let session = self.terminal_view(iid)?.read(cx).session();
        session.held_size()?;
        Some(
            Button::new(SharedString::from(format!("own-size-{}", iid.simple())))
                .ghost()
                .xsmall()
                .icon(Icon::empty().path("icons/scaling.svg"))
                .tooltip(t(
                    "This terminal has the size of a browser that uses it. Press to use the size of this pane.",
                ))
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    if let Some(view) = this.terminal_view(iid) {
                        view.read(cx).session().release_size();
                    }
                    cx.notify();
                })),
        )
    }
}
