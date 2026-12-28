//! The two dialogs that take the keyboard from the terminal behind them: a due reminder and
//! the shortcut list. Both are in the main window.
//!
//! What you type is for what you see in front, so it must not end up in an agent. The
//! dialog borrows the keyboard for that, and gives it back to the terminal it has it from. If
//! nobody had it, muxel gives it to nobody, until you pick a pane.
//! It changes hands at once when you did it: you opened the dialog, or closed it. When it
//! happened by itself you can be in the middle of a word, so it's after a pause, see
//! [`PAUSE`]. By itself is what counts unless [`ByYou`] says otherwise. As long as the
//! terminal can't have it back, the dialog keeps it, also once it's closed.
//!
//! A pause only says that nobody types. It doesn't say that somebody has seen what came up,
//! so a dialog may take the keyboard only if no key in it can destroy anything. The list of
//! closing terminals can end a program and the question about a worktree's changes can
//! delete them, so neither does, and no key presses a reminder's Dismiss.
//!
//! Nothing else changes: a shortcut runs as without the dialog, and a text field or a
//! button that has the keyboard keeps it. A confirm and the Quit question have their own
//! rule, see [`MuxelApp::dialog_keystroke`].

use super::*;

/// How long nobody may have typed: as long as an approval card waits before its buttons
/// work.
const PAUSE: Duration = Duration::from_millis(muxel_core::control::APPROVAL_ARM_DELAY_MS);

/// One of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrontDialog {
    Reminder,
    /// It has no buttons, and Escape only closes it. So no key is ever too early for it.
    ShortcutList,
}

/// What a key or a click of yours just did.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ByYou {
    Opened(FrontDialog),
    /// The one in front.
    Closed,
}

/// What had the keyboard before the dialog.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lender {
    /// Which one is noted where every window's is: see [`MuxelApp::pane_to_type_in`].
    Terminal,
    /// It was on nothing, as after a click on the toolbar.
    Nobody,
}

/// A key that came during the pause.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EarlyKey {
    Escape,
    Typing,
}

/// The main window's keyboard while one of them is in front.
pub(super) struct FrontKeyboard {
    /// The dialog itself, with the keyboard on none of its buttons. Once it's closed, the
    /// window draws this as nothing until the keyboard is given back.
    pub focus: FocusHandle,
    /// Set where a dialog takes the keyboard, and taken where it's given back or you put it
    /// somewhere yourself, see [`MuxelApp::end_loan`]. It stays when the palette or a text
    /// field has the keyboard in between, and while the terminal can't have it back yet.
    lender: Option<Lender>,
    /// Since the window was last drawn.
    pub by_you: Option<ByYou>,
    /// A reminder is bringing the window forward, over whatever you are typing in.
    pub raised: bool,
    /// The one in front as the window was last drawn.
    shown: Option<FrontDialog>,
    /// Whether that came up by itself.
    by_itself: bool,
    /// Whether it had the keyboard then, itself or something in it.
    had_keyboard: bool,
    /// Runs until the pause is over.
    waiting: Option<Task<()>>,
    /// It just was. A dialog that came up by itself takes a terminal's keyboard only then.
    paused: bool,
    early_key: Option<EarlyKey>,
}

impl FrontKeyboard {
    pub(super) fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            lender: None,
            by_you: None,
            raised: false,
            shown: None,
            by_itself: false,
            had_keyboard: false,
            waiting: None,
            paused: false,
            early_key: None,
        }
    }

    /// Whether you pressed a key too early for the dialog.
    pub(super) fn pressed_early(&self) -> bool {
        self.early_key.is_some()
    }

    fn end_pause(&mut self) {
        self.waiting = None;
        self.early_key = None;
    }
}

impl MuxelApp {
    /// The one in front, in the order the main window draws them.
    pub(super) fn front_dialog(&self) -> Option<FrontDialog> {
        // The terms and the workspace selector are drawn instead.
        if self.show_terms || self.show_workspace_selector {
            return None;
        }
        if self.reminders.popup {
            return Some(FrontDialog::Reminder);
        }
        // Either is drawn over the shortcut list. With the keyboard still in that, Tab would
        // get to their buttons, so it goes back to the terminal.
        let closing = self.show_close_list && !self.close_groups.is_empty();
        let covered = closing || !self.pending_worktree_dispose.is_empty();
        (self.show_keys && !covered).then_some(FrontDialog::ShortcutList)
    }

    /// Whether a confirm, the Quit question or another dialog with a text field is drawn
    /// over `dialog`.
    fn front_is_covered(&self, dialog: FrontDialog, window: &Window, cx: &App) -> bool {
        let message = self.auto_message_popup.is_some() && self.auto_message_window_pid().is_none();
        let run = self.show_run_dialog && self.run_dialog_content().is_some();
        self.dialog_shown_in(window, cx)
            || match dialog {
                FrontDialog::Reminder => false,
                FrontDialog::ShortcutList => message || run || self.library_dialog.is_some(),
            }
    }

    /// The one in front, unless something covers that.
    fn front_in_sight(&self, window: &Window, cx: &App) -> Option<FrontDialog> {
        let dialog = self.front_dialog();
        dialog.filter(|dialog| !self.front_is_covered(*dialog, window, cx))
    }

    /// `element`, drawn for `dialog`. While that is the one in front, the keyboard is in it.
    /// Escape closes it.
    pub(super) fn in_front(
        &self,
        dialog: FrontDialog,
        element: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.front_dialog() != Some(dialog) {
            return element;
        }
        // Tab goes on from here into the dialog, and stays here if that has nothing to go to.
        let context = dialog_context(std::panic::Location::caller());
        div()
            .key_context(context.clone())
            .absolute()
            .inset_0()
            .track_focus(&self.front.focus)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                // Held down, it's still the one for something else.
                if is_escape(&event.keystroke)
                    && !event.is_held
                    && this.front_dialog() == Some(dialog)
                {
                    this.close_front_dialog(dialog, cx);
                }
            }))
            .child(element)
            .child(note_front_dialog(Some(context)))
            .into_any_element()
    }

    /// As a click beside it does.
    fn close_front_dialog(&mut self, dialog: FrontDialog, cx: &mut Context<Self>) {
        match dialog {
            FrontDialog::Reminder => self.close_reminder_popup(cx),
            FrontDialog::ShortcutList => self.toggle_shortcut_list(),
        }
        cx.notify();
    }

    pub(super) fn toggle_shortcut_list(&mut self) {
        self.show_keys = !self.show_keys;
        self.front.by_you = Some(if self.show_keys {
            ByYou::Opened(FrontDialog::ShortcutList)
        } else {
            ByYou::Closed
        });
    }

    /// As the main window is drawn: see that the dialog in front has the keyboard, and that
    /// it's given back once there is none.
    pub(super) fn keep_keyboard_in_front(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let by_you = self.front.by_you.take();
        let paused = std::mem::take(&mut self.front.paused);
        // By the last frame.
        let has_keyboard = self.front.focus.contains_focused(window, cx);
        let had_keyboard = std::mem::replace(&mut self.front.had_keyboard, has_keyboard);
        let now = self.front_in_sight(window, cx);
        if now.is_none() && self.front_dialog().is_some() {
            // It comes to the front again once that is gone.
            self.front.shown = None;
            return;
        }
        let same = now == self.front.shown;
        if !same {
            self.front_changed(now, by_you, has_keyboard, window, cx);
        }
        // Behind another program or window nobody types in here, and what they type once a
        // reminder brings this one forward is for the other one. So no terminal must have the
        // keyboard by then.
        let away = !window.is_window_active();
        if self.front.waiting.is_some() && !(now.is_some() && away) {
            return;
        }
        if now.is_some() {
            let Some(lender) = self.front_lender(window, cx) else {
                return;
            };
            // You can also have typed in a text field meanwhile and be back in the terminal.
            // Something that took it from the dialog by itself has no right to it.
            let yours = !self.front.by_itself;
            if yours || away || (same && (paused || had_keyboard)) {
                self.borrow_keyboard(lender, window, cx);
            } else {
                self.wait_for_a_pause(cx);
            }
        } else if self.focus_handle.is_focused(window) {
            // Only a click of yours puts it there while a dialog still has it to give back.
            self.front.lender = None;
        } else if has_keyboard {
            let (this, main) = (cx.weak_entity(), window.window_handle());
            // Not in the middle of drawing: the pane that gets it notifies.
            cx.defer(move |cx| {
                Self::update_in_window(&this, main, cx, |this, window, cx| {
                    if this.front_dialog().is_none() && this.front.focus.is_focused(window) {
                        this.return_keyboard(window, cx);
                    }
                });
            });
        }
    }

    /// Another one is in front, or none any more.
    fn front_changed(
        &mut self,
        now: Option<FrontDialog>,
        by_you: Option<ByYou>,
        has_keyboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.front.shown = now;
        let made = now.map_or(ByYou::Closed, ByYou::Opened);
        // The workspace selector and the terms only hide it for a while.
        let hidden = self.show_terms || self.show_workspace_selector;
        let by_itself = by_you != Some(made) && !hidden;
        self.front.by_itself = by_itself;
        self.front.end_pause();
        if !has_keyboard {
            return;
        }
        if by_itself && now != Some(FrontDialog::ShortcutList) {
            self.hold_for_a_pause(window, cx);
        } else {
            window.focus(&self.front.focus, cx);
        }
    }

    /// Wait for a pause with the keyboard in the dialog. A key that comes too early does
    /// nothing, so none of the buttons has it meanwhile: the next key would press that one,
    /// and not the one you were on the way to.
    fn hold_for_a_pause(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.front.focus, cx);
        self.wait_for_a_pause(cx);
    }

    /// Wait until nobody has typed for [`PAUSE`], from now.
    fn wait_for_a_pause(&mut self, cx: &mut Context<Self>) {
        self.wait_for(PAUSE, cx);
    }

    /// It's a pause if nobody types for `rest`.
    fn wait_for(&mut self, rest: Duration, cx: &mut Context<Self>) {
        let before = self.last_typed(cx);
        self.front.waiting = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(rest).await;
            let _ = this.update(cx, |this, cx| {
                let mut terminals = this.terminals.values();
                let composing = terminals.any(|view| view.read(cx).session().is_composing());
                let typed = this.last_typed(cx).filter(|typed| Some(*typed) != before);
                let since = typed.map(|typed| PAUSE.saturating_sub(typed.elapsed()));
                let rest = if composing { Some(PAUSE) } else { since };
                if let Some(rest) = rest.filter(|rest| !rest.is_zero()) {
                    this.wait_for(rest, cx);
                    return;
                }
                this.front.end_pause();
                this.front.paused = true;
                cx.notify();
            });
        }));
    }

    /// When somebody last typed into a terminal. An input method tells nobody but the
    /// terminal, so the keys alone don't say.
    fn last_typed(&self, cx: &App) -> Option<Instant> {
        let sessions = self.terminals.values().map(|view| view.read(cx).session());
        sessions
            .filter_map(|session| session.last_user_input())
            .max()
    }

    /// The main window is in front now. If a reminder brought it there, somebody may still be
    /// typing what was for another program, however long it took.
    pub(super) fn front_came_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raised = std::mem::take(&mut self.front.raised);
        if self.front_in_sight(window, cx).is_none() {
            return;
        }
        if let Some(lender) = self.front_lender(window, cx) {
            self.borrow_keyboard(lender, window, cx);
        }
        // A text field or a button of the window keeps it.
        if raised && self.front.focus.contains_focused(window, cx) {
            self.front.by_itself = true;
            self.hold_for_a_pause(window, cx);
        }
    }

    /// You clicked in `window`. If the dialog in front was waiting for a pause, that's one,
    /// and it has the keyboard for the field or button you clicked.
    pub(super) fn front_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let waits = self.front.waiting.is_some() && self.is_main_window(window);
        if waits && self.front_in_sight(window, cx).is_some() {
            self.front.end_pause();
            self.front.by_itself = false;
            if let Some(lender) = self.front_lender(window, cx) {
                self.borrow_keyboard(lender, window, cx);
            }
        }
    }

    /// What the dialog in front can have the keyboard from: a terminal that has it, or nothing.
    /// None if something else has it, which keeps it, or the dialog itself.
    fn front_lender(&self, window: &Window, cx: &App) -> Option<Lender> {
        let focus = window.focused(cx);
        if focus
            .as_ref()
            .is_none_or(|focus| *focus == self.focus_handle)
        {
            return Some(self.lender_on_nothing(window));
        }
        let iid = self.pane_with_keyboard(window, cx)?;
        let terminal = self.terminals.get(&iid)?.read(cx).focus_handle(cx);
        // Not a field in that pane.
        (Some(terminal) == focus).then_some(Lender::Terminal)
    }

    /// Whose the keyboard is while it's on nothing: a pane that can't have it yet, such as
    /// behind the workspace selector, is waiting for it.
    fn lender_on_nothing(&self, window: &Window) -> Lender {
        let here = window.window_handle().window_id();
        if self.keyboard_waits.contains(&here) && self.pane_to_type_in(here).is_some() {
            Lender::Terminal
        } else {
            Lender::Nobody
        }
    }

    /// Nothing else in `window` has the keyboard. Whether the dialog has it then: one is in
    /// front, or still has it to give back. On the window's root, Tab would get from there to
    /// the buttons of whatever else is open.
    pub(super) fn front_takes_over(&mut self, window: &Window) -> bool {
        let open = self.front_dialog().is_some() || self.front.lender.is_some();
        if !open || !self.is_main_window(window) {
            return false;
        }
        if self.front.lender.is_none() {
            self.front.lender = Some(self.lender_on_nothing(window));
        }
        self.front.had_keyboard = true;
        true
    }

    /// A pane has the keyboard of `window`, or you clicked it away from everything, so no
    /// dialog has it to give back any more. One in front borrows it again.
    pub(super) fn end_loan(&mut self, window: WindowId) {
        if self.front_is_in(window) {
            self.front.lender = None;
        }
    }

    /// Whether a dialog has the keyboard of `window` from nobody. Muxel gives it to no pane then,
    /// also when something else had it in between, such as the palette.
    pub(super) fn front_owes_nobody(&self, window: WindowId) -> bool {
        self.front.lender == Some(Lender::Nobody) && self.front_is_in(window)
    }

    fn front_is_in(&self, window: WindowId) -> bool {
        self.main_window
            .is_none_or(|main| main.window_id() == window)
    }

    /// The dialog in front has the keyboard from here on.
    fn borrow_keyboard(&mut self, lender: Lender, window: &mut Window, cx: &mut Context<Self>) {
        if lender == Lender::Terminal
            && let Some(iid) = self.pane_with_keyboard(window, cx)
        {
            self.note_typing_in(iid, window, cx);
        }
        self.front.lender = Some(lender);
        // Also before the next frame, should a pane that starts take it.
        self.front.had_keyboard = true;
        window.focus(&self.front.focus, cx);
    }

    /// Give the keyboard back to what the dialog has it from. If you closed that terminal, it
    /// goes to the one you go on in, if there is one. If it went by itself, nobody gets it: see
    /// [`MuxelApp::typing_is_cut_off`].
    ///
    /// While the terminal can't have it, as with a confirm in front, it stays where it is, and
    /// this is asked again as the window is next drawn. If there is no terminal, as after a
    /// launch that failed, the window waits for one, and its shortcuts work meanwhile.
    fn return_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let here = window.window_handle().window_id();
        if self.front.lender == Some(Lender::Terminal)
            && let Some(iid) = self.pane_to_type_in(here)
        {
            if self.can_go_on_in(iid, window) {
                self.give_keyboard(iid, window, cx);
            } else if !self.has_view(iid) {
                self.front.lender = None;
                self.pass_keyboard_on(window, cx);
            }
            return;
        }
        if self.front.lender.take().is_some() {
            self.focus_root(self.focus_handle.clone(), window, cx);
        } else {
            // You went into it with Tab, from a button of the toolbar.
            self.cut_off_typing(window, cx);
        }
    }

    /// Whether a click in the main window is about the dialog in front, or the one that just
    /// was. It picks no pane then: see [`Self::end_cut_off`].
    pub(super) fn click_is_for_front(&self, window: &Window) -> bool {
        self.is_main_window(window)
            && (self.front_dialog().is_some() || self.front.focus.is_focused(window))
    }

    /// The main window draws nothing any more that has its keyboard. If that was a button of
    /// the dialog in front, the dialog keeps it.
    pub(super) fn front_lost_keyboard(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.front.had_keyboard {
            return;
        }
        let (lost, main) = (window.focused(cx), window.window_handle());
        let this = cx.weak_entity();
        // Deferred as in [`Self::keyboard_lost`], and once less, so this comes first.
        cx.defer(move |cx| {
            Self::update_in_window(&this, main, cx, |this, window, cx| {
                let now = window.focused(cx);
                if this.front_dialog().is_some() && (now.is_none() || now == lost) {
                    window.focus(&this.front.focus, cx);
                }
            });
        });
    }

    /// Whether the dialog has the keyboard of a terminal. What muxel leaves to a terminal,
    /// such as Ctrl+P or Ctrl+S, isn't a shortcut then either. With the Dashboard in place of
    /// the terminals it is.
    pub(super) fn front_keeps_terminal_keys(&self, window: &Window, cx: &App) -> bool {
        self.front.lender == Some(Lender::Terminal)
            && !self.main_panes_covered()
            && self.front.focus.contains_focused(window, cx)
    }

    /// Whether the dialog has the keyboard of nothing.
    pub(super) fn front_has_nobodys_keyboard(&self, window: &Window) -> bool {
        self.front.lender == Some(Lender::Nobody) && self.front.focus.is_focused(window)
    }

    /// Handle a key-down event that is for the dialog in front, before anything else does.
    /// Return true to consume it: a key that would answer the dialog, before the pause.
    pub(super) fn front_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // A row in Settings that waits for its new shortcut takes the next key.
        if !self.front.focus.contains_focused(window, cx)
            || self.front_dialog() == Some(FrontDialog::ShortcutList)
            || self.settings_ui.kb_recording.is_some()
        {
            return false;
        }
        let held = keystroke.modifiers;
        let escape = is_escape(keystroke);
        let answers = match keystroke.key.as_str() {
            "tab" => !(held.control || held.alt || held.platform || held.function),
            "enter" | "space" => !held.modified(),
            _ => escape,
        };
        let waits = self.front.waiting.is_some();
        // Any other key is part of what is being typed, and so is one of these until that
        // stops. Escape after another key is too. Pressed again and again it isn't, or it
        // would never work for somebody who wants the dialog gone.
        if waits || (self.front.by_itself && !answers) {
            if !escape || self.front.early_key == Some(EarlyKey::Typing) {
                self.hold_for_a_pause(window, cx);
            }
            self.front.early_key = Some(if escape {
                EarlyKey::Escape
            } else {
                EarlyKey::Typing
            });
            cx.notify();
        }
        waits && answers
    }
}

/// Escape on its own. Shift can be down early, for the colon of `:wq`.
fn is_escape(keystroke: &Keystroke) -> bool {
    keystroke.key == "escape" && !keystroke.modifiers.modified()
}
