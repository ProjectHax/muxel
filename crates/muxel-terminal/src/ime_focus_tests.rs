use super::TerminalInputHandler;
use crate::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use gpui::{
    AppContext, Bounds, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement,
    PlatformInputHandler, Render, Styled, TestAppContext, Window, WindowHandle, div, point, px,
    size,
};
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

#[derive(Default)]
struct Host(Vec<Entity<TerminalView>>);

impl Host {
    fn add_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<TerminalView> {
        #[cfg(windows)]
        let spec = CommandSpec::program("cmd.exe", vec!["/D".into(), "/Q".into(), "/K".into()]);
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let launch = TerminalLaunch::spawn(spec, (40, 4)).unwrap();
        let view =
            cx.new(|cx| TerminalView::new(launch, Uuid::new_v4(), Instant::now(), window, cx));
        self.0.push(view.clone());
        cx.notify();
        view
    }
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().flex().children(
            self.0
                .iter()
                .cloned()
                .map(|view| div().flex_1().min_w_0().h_full().child(view)),
        )
    }
}

struct Pane {
    window: WindowHandle<Host>,
    view: Entity<TerminalView>,
    session: Arc<TerminalSession>,
    // GPUI checks for leaked entity handles when its test context drops.
    cx: TestAppContext,
}

impl Pane {
    fn new() -> Self {
        let mut cx = TestAppContext::single();
        let source = cx.add_window(|_, _| Host::default());
        let view = source
            .update(&mut cx, |root, window, cx| {
                let view = root.add_pane(window, cx);
                window.focus(&view.focus_handle(cx), cx);
                window.activate_window();
                view
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(source.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        let session = cx.read(|cx| view.read(cx).session().clone());
        Self {
            cx,
            window: source,
            view,
            session,
        }
    }

    fn handler(&mut self) -> PlatformInputHandler {
        self.window
            .update(&mut self.cx, |_, window, cx| {
                assert!(self.view.focus_handle(cx).is_focused(window));
                let handler = TerminalInputHandler {
                    instance_id: Uuid::new_v4(),
                    session: self.session.clone(),
                    view_id: self.view.entity_id(),
                    focus_handle: self.view.focus_handle(cx),
                    ime_window: self.view.read(cx).ime_window_lifetime(),
                    cursor_bounds: Bounds::new(point(px(20.), px(40.)), size(px(8.), px(16.))),
                    pane_left: px(0.),
                    pane_right: px(320.),
                    cell_width: px(8.),
                };
                PlatformInputHandler::new(window.to_async(cx), Box::new(handler))
            })
            .unwrap()
    }

    fn blur(&mut self) -> FocusHandle {
        self.window
            .update(&mut self.cx, |_, window, cx| {
                let other = cx.focus_handle();
                window.focus(&other, cx);
                other
            })
            .unwrap()
    }

    fn draw(&mut self) {
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                window.draw(cx).clear(cx)
            })
            .unwrap();
    }

    fn activate(&mut self, window: WindowHandle<Host>) {
        window
            .update(&mut self.cx, |_, window, _| window.activate_window())
            .unwrap();
        self.cx.run_until_parked();
    }

    fn pop_out(&mut self) {
        let popout = self.cx.add_window(|_, _| Host::default());
        self.move_to(popout);
        self.activate(popout);
    }

    fn move_to(&mut self, destination: WindowHandle<Host>) {
        self.window
            .update(&mut self.cx, |root, _, cx| {
                root.0.clear();
                cx.notify();
            })
            .unwrap();
        destination
            .update(&mut self.cx, |root, window, cx| {
                root.0.push(self.view.clone());
                window.focus(&self.view.focus_handle(cx), cx);
                cx.notify();
            })
            .unwrap();
        self.window = destination;
        self.draw();
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        self.session.kill();
    }
}

#[test]
fn painted_window_routes_printable_text_to_the_focused_pane() {
    let mut pane = Pane::new();
    let other = pane.window.update(&mut pane.cx, Host::add_pane).unwrap();
    let first_session = pane.session.clone();
    let other_session = pane.cx.read(|cx| other.read(cx).session().clone());
    let revisions = || (first_session.input_rev(), other_session.input_rev());
    let (first, second) = revisions();
    pane.draw();
    pane.cx.simulate_keystrokes(pane.window.into(), "a");
    let after_first = revisions();

    pane.window
        .update(&mut pane.cx, |_, window, cx| {
            window.focus(&other.focus_handle(cx), cx)
        })
        .unwrap();
    pane.draw();
    pane.cx.simulate_keystrokes(pane.window.into(), "b");
    let after_second = revisions();
    other_session.kill();
    assert_eq!(after_first, (first + 1, second));
    assert_eq!(after_second, (first + 1, second + 1));
}

#[test]
fn old_handler_discards_commit_and_printable_key_after_focus_moves() {
    let mut pane = Pane::new();
    let mut handler = pane.handler();
    handler.replace_and_mark_text_in_range(None, "ni", None);
    assert_eq!(handler.marked_text_range(), Some(0..2));
    let _other = pane.blur();
    let before = pane.session.input_rev();
    handler.replace_text_in_range(None, "你");
    let after_commit = pane.session.input_rev();
    handler.replace_text_in_range(None, "a");
    assert_eq!(
        (
            after_commit - before,
            pane.session.input_rev() - after_commit
        ),
        (0, 0)
    );
}

#[test]
fn late_provisional_update_and_bounds_follow_focus_before_repaint() {
    let mut pane = Pane::new();
    let mut handler = pane.handler();
    assert!(handler.bounds_for_range(0..0).is_some());
    let _other = pane.blur();
    handler.replace_and_mark_text_in_range(None, "ni", None);
    assert_eq!(
        (
            pane.session.ime_preedit().is_some(),
            handler.bounds_for_range(0..0).is_some()
        ),
        (false, false)
    );
}

#[test]
fn preedit_clears_on_blur_in_original_and_moved_windows() {
    let mut pane = Pane::new();
    let mut handler = pane.handler();
    handler.replace_and_mark_text_in_range(None, "ni", None);
    assert!(pane.session.ime_preedit().is_some());
    let _other = pane.blur();
    pane.draw();
    assert!(pane.session.ime_preedit().is_none(), "original window blur");

    pane.pop_out();
    let mut handler = pane.handler();
    handler.replace_and_mark_text_in_range(None, "hao", None);
    assert!(pane.session.ime_preedit().is_some());
    let _other = pane.blur();
    pane.draw();
    assert!(pane.session.ime_preedit().is_none(), "moved window blur");
}

#[test]
fn window_move_clears_preedit_and_retires_the_previous_handler() {
    let mut pane = Pane::new();
    let original = pane.window;
    pane.pop_out();
    let mut old = pane.handler();
    old.replace_and_mark_text_in_range(None, "ni", None);
    assert!(pane.session.ime_preedit().is_some());
    pane.move_to(original);
    let carried = pane.session.ime_preedit().is_some();
    assert!(pane.session.set_ime_preedit("new".into(), None));
    let before = pane.session.input_rev();
    old.replace_text_in_range(None, "a");
    old.replace_and_mark_text_in_range(None, "old", None);
    old.unmark_text();
    assert_eq!(
        (
            carried,
            pane.session.input_rev() - before,
            pane.session.ime_preedit().map(|p| p.text)
        ),
        (false, 0, Some("new".into()))
    );
}

#[test]
fn inactive_window_discards_preedit_but_accepts_focused_text() {
    let mut pane = Pane::new();
    let other = pane.window;
    pane.pop_out();
    let mut handler = pane.handler();
    handler.replace_and_mark_text_in_range(None, "ni", None);
    assert!(pane.session.ime_preedit().is_some());
    pane.activate(other);
    pane.window
        .update(&mut pane.cx, |_, window, cx| {
            assert!(!window.is_window_active());
            assert!(pane.view.focus_handle(cx).is_focused(window));
        })
        .unwrap();
    let survived = pane.session.ime_preedit().is_some();
    handler.unmark_text();
    assert!(pane.session.ime_preedit().is_none());
    handler.replace_and_mark_text_in_range(None, "late", None);
    let restored = pane.session.ime_preedit().is_some();
    let before = pane.session.input_rev();
    handler.replace_text_in_range(None, "你");
    let after_commit = pane.session.input_rev();
    handler.replace_text_in_range(None, "x");
    assert_eq!(
        (
            after_commit - before,
            pane.session.input_rev() - after_commit
        ),
        (1, 1)
    );
    assert!(handler.bounds_for_range(0..0).is_some());
    assert_eq!((survived, restored), (false, false));
}
