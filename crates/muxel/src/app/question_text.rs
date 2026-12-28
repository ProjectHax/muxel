//! Text that comes while a confirmation or the Quit question shows over a terminal. The question
//! keeps every key from the terminal, but an input method, the emoji panel and the system's voice
//! typing give their text without one. The question takes that too, and drops it.
//!
//! A text box behind the question is left alone. Nothing goes out from there without a key, and
//! it can hold half a word that only its input method can finish.

use super::*;

/// The backdrop of a confirmation or the Quit question.
pub(super) fn question_backdrop() -> Div {
    modal_backdrop().child(no_text_behind())
}

/// Such text goes to what the window drew last for typing. This is drawn over the terminal.
fn no_text_behind() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, cx| {
            if let Some(focus) = window.focused(cx)
                && let Some(no_text) = NoText::over_terminal(window, cx)
            {
                window.handle_input(&focus, no_text, cx);
            }
        },
    )
    .absolute()
    .size_0()
}

/// Takes the text for a terminal, and holds none.
pub(super) struct NoText(WeakEntity<TerminalView>);

impl NoText {
    /// For the terminal that has the keyboard in `window`, also a popped-out one.
    pub(super) fn over_terminal(window: &Window, cx: &App) -> Option<Self> {
        let app = cx.try_global::<MuxelHandle>()?.0.upgrade()?;
        let app = app.read(cx);
        let popped_out = app.popouts.values().filter_map(PopOut::terminal_view);
        let mut terminals = app.terminals.values().chain(popped_out);
        let terminal = terminals.find(|view| view.read(cx).focus_handle(cx).is_focused(window))?;
        Some(Self(terminal.downgrade()))
    }

    /// The word somebody was in the middle of as the question came up ended here. The terminal
    /// only shows it, and stops.
    fn end_word(&self, cx: &mut App) {
        let _ = self
            .0
            .update(cx, |terminal, cx| terminal.clear_ime_preedit(cx));
    }
}

impl InputHandler for NoText {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(
        &mut self,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<std::ops::Range<usize>> {
        None
    }

    fn text_for_range(
        &mut self,
        _range: std::ops::Range<usize>,
        _adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        _text: &str,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.end_word(cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        text: &str,
        _selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) {
        // Without text it was given up. With some it goes on.
        if text.is_empty() {
            self.end_word(cx);
        }
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut App) {
        self.end_word(cx);
    }

    fn bounds_for_range(
        &mut self,
        _range: std::ops::Range<usize>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        None
    }

    /// Windows turns the input method off for this, which first ends the word.
    fn accepts_text_input(&mut self, _window: &mut Window, _cx: &mut App) -> bool {
        false
    }
}
