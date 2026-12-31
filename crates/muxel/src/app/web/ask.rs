//! Doing something for a browser, and asking it what the desktop would ask in a
//! dialog.
//!
//! The app has one question open at a time. Each browser has one of its own, which
//! takes that place while the app does what the browser said. So the code that asks,
//! and that acts on the answer, is the desktop's.

use super::super::pending_quit::UnsavedQuestion;
use super::super::recoverable_close_ui::{close_alternative_label, offers_stop_asking};
use super::super::{ConfirmAction, MuxelApp, PendingConfirm};
use crate::i18n::t;
use gpui::{AppContext, AsyncWindowContext, Context, WeakEntity, Window};
use muxel_web::{Answer, Choice, Question};
use uuid::Uuid;

/// The question a browser has open.
#[derive(Default)]
pub(super) struct Asked {
    confirm: Option<PendingConfirm>,
    unsaved: UnsavedQuestion,
    stop_asking: bool,
    /// As the browser has it.
    shown: Option<Question>,
}

impl super::Web {
    /// What the browsers are being asked now.
    pub(in super::super) fn questions(&mut self) -> impl Iterator<Item = &mut PendingConfirm> {
        let asked = self.asked.values_mut();
        asked.filter_map(|asked| asked.confirm.as_mut())
    }

    /// The password that came with the answer being acted on.
    pub(in super::super) fn take_typed(&mut self) -> String {
        std::mem::take(&mut self.typed)
    }
}

/// What came of a command: the pane it opened, if any, or why it wasn't done.
pub(super) type Did = Result<Option<Uuid>, String>;

/// Something that goes on in the background: whom it is done for, and that a browser
/// waits to hear when it is over.
#[must_use]
pub(in super::super) struct WhenDone {
    asker: Option<Uuid>,
    answer: Option<Answer>,
}

impl WhenDone {
    /// It is over, and this is left to do.
    pub(in super::super) fn say(
        self,
        app: &WeakEntity<MuxelApp>,
        cx: &mut impl AppContext,
        then: impl FnOnce(&mut MuxelApp, &mut Context<MuxelApp>),
    ) {
        let mut answer = self.answer;
        let _ = app.update(cx, |app, cx| {
            let prev = std::mem::replace(&mut app.web.answer, answer.take());
            app.on_behalf_of(self.asker, cx, then);
            answer = std::mem::replace(&mut app.web.answer, prev);
        });
        if let Some(answer) = answer {
            answer.done(None);
        }
    }

    /// The same, with something to do in a window. It may open a pane.
    pub(in super::super) fn say_in(
        self,
        app: &WeakEntity<MuxelApp>,
        cx: &mut AsyncWindowContext,
        then: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>) -> Option<Uuid>,
    ) {
        let opened = app.update_in(cx, |app, window, cx| {
            app.on_behalf_of(self.asker, cx, |app, cx| then(app, window, cx))
        });
        if let Some(answer) = self.answer {
            answer.done(opened.ok().flatten());
        }
    }
}

impl MuxelApp {
    /// The browser that the app is doing something for right now. Nothing done for
    /// one may move the desktop's focus, its project or its windows.
    pub(in super::super) fn asker(&self) -> Option<Uuid> {
        self.web.asker
    }

    /// Take over telling the browser that what it asked for is done.
    pub(in super::super) fn when_done(&mut self) -> WhenDone {
        WhenDone {
            asker: self.asker(),
            answer: self.web.answer.take(),
        }
    }

    /// Do `what` for `browser` and say how it went, unless that takes a while and says so
    /// itself: see [`Self::when_done`].
    pub(super) fn answering(
        &mut self,
        browser: Uuid,
        answer: Answer,
        cx: &mut Context<Self>,
        what: impl FnOnce(&mut Self, &mut Context<Self>) -> Did,
    ) {
        self.web.answer = Some(answer);
        let did = self.on_behalf_of(Some(browser), cx, what);
        if let Some(answer) = self.web.answer.take() {
            match did {
                Ok(pane) => answer.done(pane),
                Err(why) => answer.refused(why),
            }
        }
    }

    /// Do `what` for `asker`, or for whoever is at the desktop if that is `None`. What
    /// goes on later must be done for the same one: keep [`Self::asker`] until then.
    pub(in super::super) fn on_behalf_of<R>(
        &mut self,
        asker: Option<Uuid>,
        cx: &mut Context<Self>,
        what: impl FnOnce(&mut Self, &mut Context<Self>) -> R,
    ) -> R {
        let Some(browser) = asker else {
            return what(self, cx);
        };
        let mut asked = self.web.asked.remove(&browser).unwrap_or_default();
        self.web.open_question = asked.shown.as_ref().map(|shown| shown.id);
        self.swap_question(&mut asked);
        let before = self.web.asker.replace(browser);
        self.web.asks_anew = false;
        let fronts = self.tabs_in_front();
        let did = what(self, cx);
        self.bring_to_front_again(fronts);
        let anew = std::mem::take(&mut self.web.asks_anew);
        // Gone meanwhile: nobody is left to answer.
        let there = self.web.browsers.contains_key(&browser);
        if !there && self.confirm.is_some() {
            self.cancel_confirm(cx);
        }
        self.web.asker = before;
        self.swap_question(&mut asked);
        if there {
            self.show_question(browser, asked, anew);
        }
        did
    }

    fn tabs_in_front(&self) -> Vec<Uuid> {
        let layouts = self.workspace.projects.iter();
        let layouts = layouts.filter_map(|project| project.layout.as_ref());
        layouts
            .flat_map(|layout| layout.shown_tabs(None, None))
            .collect()
    }

    /// The desktop goes on showing the tabs it showed. The browser has its own.
    fn bring_to_front_again(&mut self, mut before: Vec<Uuid>) {
        let now = self.tabs_in_front();
        if now == before {
            return;
        }
        // Moved in with another one, the tab that is used here stays the one shown.
        before.sort_by_key(|tab| Some(*tab) == self.active_instance);
        for tab in before {
            if !self.tabs_in_front().contains(&tab) && !self.is_closing(tab) {
                self.workspace.show_tab(tab);
            }
        }
    }

    /// Whether worktree `wid`, about to lose its last pane, stays without a question
    /// because a browser closes that.
    pub(in super::super) fn keeps_for_browser(&mut self, wid: Uuid) -> bool {
        let keeps = self.asker().is_some();
        if keeps {
            self.web.keep_worktrees.insert(wid);
        } else {
            self.web.keep_worktrees.remove(&wid);
        }
        keeps
    }

    fn swap_question(&mut self, asked: &mut Asked) {
        std::mem::swap(&mut self.confirm, &mut asked.confirm);
        std::mem::swap(&mut self.confirm_unsaved, &mut asked.unsaved);
        std::mem::swap(&mut self.confirm_stop_asking, &mut asked.stop_asking);
    }

    fn show_question(&mut self, browser: Uuid, mut asked: Asked, anew: bool) {
        let before = asked.shown.take();
        asked.shown = asked.confirm.as_ref().map(|pending| Question {
            id: before
                .as_ref()
                .map_or_else(Uuid::new_v4, |before| before.id),
            title: pending.title.to_string(),
            message: pending.message.to_string(),
            details: pending
                .details
                .iter()
                .map(|(label, value)| (label.to_string(), value.to_string()))
                .collect(),
            unsaved: asked.unsaved.names(),
            confirm: pending.confirm_label.to_string(),
            destroys: !matches!(
                pending.action,
                ConfirmAction::RunSharedTask(_)
                    | ConfirmAction::FileTooLarge(_)
                    | ConfirmAction::GiveHostPassword { .. }
            ),
            alternative: close_alternative_label(&pending.action).map(|label| label.to_string()),
            offers_stop_asking: offers_stop_asking(&pending.action),
            password: matches!(pending.action, ConfirmAction::GiveHostPassword { .. }),
        });
        if anew || asked.shown != before {
            // An answer to what it showed before no longer counts.
            if let Some(shown) = &mut asked.shown {
                shown.id = Uuid::new_v4();
            }
            if let Some((_, teller)) = self.web.browsers.get(&browser) {
                teller.ask(asked.shown.clone());
            }
        }
        if asked.confirm.is_some() {
            self.web.asked.insert(browser, asked);
        }
    }

    /// Act on an answer. Done for the browser that gave it.
    pub(super) fn take_answer(
        &mut self,
        id: Uuid,
        choice: Choice,
        stop_asking: bool,
        typed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Did {
        if self.web.open_question != Some(id) || self.confirm.is_none() {
            return Err(t("That question is no longer open").to_string());
        }
        self.confirm_stop_asking = stop_asking;
        // The page has put the question away: one that is still open is sent again.
        self.web.asks_anew = true;
        match choice {
            Choice::Confirm => {
                let pid = match self.confirm.as_ref().map(|pending| &pending.action) {
                    Some(ConfirmAction::RunSharedTask(task)) => Some(task.project()),
                    _ => None,
                };
                self.web.typed = typed.unwrap_or_default();
                let did = self.opening(pid, cx, |app, cx| app.run_confirm(window, cx));
                self.web.typed.clear();
                return did;
            }
            Choice::Alternative => self.run_close_alternative(cx),
            Choice::Cancel => self.cancel_confirm(cx),
        }
        Ok(None)
    }

    /// Do `what` for `browser` in the window that shows project `pid`, or else the main
    /// one, and say how it went.
    pub(super) fn do_in_window(
        &self,
        browser: Uuid,
        pid: Option<Uuid>,
        answer: Answer,
        cx: &mut Context<Self>,
        what: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> Did + 'static,
    ) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let mut unanswered = Some(answer);
            Self::in_project_or_main(&this, pid, cx, |app, window, cx| {
                if let Some(answer) = unanswered.take() {
                    app.answering(browser, answer, cx, |app, cx| what(app, window, cx));
                }
            });
            if let Some(answer) = unanswered {
                answer.refused(t("muxel has no window open to do that in"));
            }
            let _ = this.update(cx, |app, cx| app.show_browsers(cx));
        })
        .detach();
    }
}
