//! An agent's question in a browser, where its choices are buttons.

use super::super::MuxelApp;
use crate::i18n::t;
use gpui::{App, Context, WeakEntity};
use muxel_core::control::{AgentState, Choices};
use muxel_terminal::KeyModifiers;
use muxel_web::{Answer, Asked, Offered};
use std::time::Duration;
use uuid::Uuid;

/// How soon to look again whether the agent has moved its cursor.
const LOOK_AGAIN: Duration = Duration::from_millis(25);
/// How often, before it counts as stuck. Its host can be far away.
const LOOKS: usize = 200;

/// The choice that somebody took, as they were shown it.
pub(super) struct Wanted {
    pub(super) question: String,
    pub(super) choice: usize,
    pub(super) label: String,
}

/// Whether two texts are the same, however wide the pane was that they were wrapped in.
fn same(one: &str, other: &str) -> bool {
    let written = |text: &str| {
        text.chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
    };
    written(one) == written(other)
}

impl MuxelApp {
    /// The question that the agent in `pane` waits with, when it is surely the agent's.
    fn choices_in(&self, pane: Uuid, cx: &App) -> Option<Choices> {
        let instance = self.workspace.instance(pane)?;
        if self.control_state(instance, cx) != Some(AgentState::Blocked) {
            return None;
        }
        let view = self.terminal_view(pane)?.read(cx);
        (!view.asks_out_of_sight()).then(|| view.choices())?
    }

    pub(super) fn web_asked(&self, pane: Uuid, cx: &App) -> Option<Asked> {
        let question = self.choices_in(pane, cx)?;
        let choices = question.choices.into_iter();
        Some(Asked {
            text: question.text,
            choices: choices
                .map(|choice| Offered {
                    wants_words: choice.wants_words(),
                    label: choice.label,
                    more: choice.more,
                    ticked: choice.ticked,
                })
                .collect(),
        })
    }

    pub(super) fn choose_for_browser(
        &mut self,
        pane: Uuid,
        wanted: Wanted,
        answer: Answer,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let mut pressed_at = None;
            for _ in 0..LOOKS {
                let step = this.update(cx, |app, cx| {
                    app.step_to_choice(pane, &wanted, &mut pressed_at, cx)
                });
                match step {
                    Ok(Ok(true)) => {
                        answer.done(None);
                        return;
                    }
                    Ok(Ok(false)) => cx.background_executor().timer(LOOK_AGAIN).await,
                    Ok(Err(why)) => return answer.refused(why),
                    Err(_) => return,
                }
            }
            answer.refused(t("The agent didn't react. Answer it in the terminal."));
        })
        .detach();
    }

    /// Type the choice's number, or go one towards it with the arrow keys, and take it once the
    /// cursor is there: `true`. `pressed_at` is where the cursor was at the last arrow key.
    fn step_to_choice(
        &self,
        pane: Uuid,
        wanted: &Wanted,
        pressed_at: &mut Option<usize>,
        cx: &App,
    ) -> Result<bool, String> {
        let session = self.paste_session(pane, cx);
        let session = session.ok_or_else(|| t("This pane has no running terminal").to_string())?;
        let changed = || Err(t("The question has changed since").to_string());
        let Some(now) = self.choices_in(pane, cx) else {
            // It may be drawing it with the cursor in its new place.
            return if pressed_at.is_some() {
                Ok(false)
            } else {
                changed()
            };
        };
        let choice = now.choices.get(wanted.choice);
        let choice = choice.filter(|choice| same(&choice.label, &wanted.label));
        let Some(choice) = choice.filter(|_| same(&now.text, &wanted.question)) else {
            return changed();
        };
        let press = |key: &str| {
            let pressed = session.viewer_pressed(key, &KeyModifiers::default());
            pressed.map(drop).map_err(|error| error.to_string())
        };
        if let Some(key) = choice.key {
            let typed = session.viewer_typed(&key.to_string());
            return typed.map(|()| true).map_err(|error| error.to_string());
        }
        let Some(cursor) = now.choices.iter().position(|choice| choice.selected) else {
            return changed();
        };
        if cursor == wanted.choice {
            return press("enter").map(|()| true);
        }
        if *pressed_at != Some(cursor) {
            *pressed_at = Some(cursor);
            press(if cursor < wanted.choice { "down" } else { "up" })?;
        }
        Ok(false)
    }
}
