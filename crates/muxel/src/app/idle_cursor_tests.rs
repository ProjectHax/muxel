//! An address bar nobody is typing in leaves the window still. gpui-component
//! blinks a caret by notifying its box twice a second, and each of those redraws
//! the whole window, so a blink that outlives focus costs two redraws a second
//! for as long as the page is on screen.

use super::popout_lifecycle_tests::with_visual_app;
use super::{
    Instance, MuxelApp, OpenFocus, PaneNode, PlacementMode, Project, ResourceOrigin,
    SecondaryWindow, WorkspaceWindow,
};
use crate::browser::BrowserView;
use gpui::{
    AppContext, ClipboardItem, Entity, Focusable, Modifiers, MouseButton, Pixels, Task,
    VisualTestContext, px, size,
};
use gpui_component::input::{InputEvent, InputState, MoveToEnd};
use muxel_core::SplitDirection;
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use uuid::Uuid;

struct Fixture {
    app: Entity<MuxelApp>,
    pid: Uuid,
    /// Holds the focus to begin with, in the window the user is on.
    terminal: Uuid,
}

fn with_terminal(run: impl FnOnce(&mut VisualTestContext, &Fixture)) {
    with_visual_app(|app, cx| {
        cx.simulate_resize(size(px(1400.0), px(800.0)));
        let fx = cx.update(|window, cx| {
            // GPUI's TestWindow starts inactive.
            window.activate_window();
            app.update(cx, |state, cx| {
                // Only the address bar may redraw the window while a test counts.
                state._status_timer = Task::ready(());
                state._loop_timer = Task::ready(());
                state._update_timer = Task::ready(());
                state.file_watch = Some(None);
                state.show_terms = false;
                state.show_workspace_selector = false;
                state.use_tmux = false;
                state.use_worktree = false;
                state.current_workspace = Some(Uuid::new_v4());
                state.main_window = Some(window.window_handle());
                let root = muxel_store::data_dir().unwrap().join("project");
                std::fs::create_dir_all(&root).unwrap();
                let pid = state.workspace.add_project(Project::new("cursors", root));
                state.workspace.active_project = Some(pid);
                let mut instance = Instance::shell(pid);
                instance.program = Some("cmd.exe".into());
                instance.args = ["/d", "/q", "/c", "more"].map(String::from).into();
                let terminal = instance.id;
                let spec = CommandSpec::program("cmd.exe", instance.args.clone())
                    .with_markers(vec!["never shown".into()], Vec::new());
                let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn an idle command");
                let view =
                    cx.new(|cx| TerminalView::new(launch, terminal, Instant::now(), window, cx));
                state.workspace.add_instance(instance);
                state.terminals.insert(terminal, view);
                state.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(terminal));
                state.focus_instance(terminal, window, cx);
                cx.notify();
                Fixture {
                    app: app.clone(),
                    pid,
                    terminal,
                }
            })
        });
        // The PTY's first bytes arrive on a real thread.
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(10));
            wait(cx, Duration::from_millis(50));
        }
        run(cx, &fx);
    });
}

fn wait(cx: &mut VisualTestContext, time: Duration) {
    cx.executor().advance_clock(time);
    cx.run_until_parked();
}

impl Fixture {
    /// Another project, with nothing in it.
    fn project(&self, cx: &mut VisualTestContext, name: &str) -> Uuid {
        let root = muxel_store::data_dir().unwrap().join(name);
        std::fs::create_dir_all(&root).unwrap();
        self.app.update(cx, |app, _| {
            app.workspace.add_project(Project::new(name, root))
        })
    }

    /// A page drawn beside the terminal, which keeps focus.
    fn page(&self, cx: &mut VisualTestContext, url: &str) -> Entity<BrowserView> {
        let (iid, page) = cx.update(|window, cx| {
            self.app.update(cx, |app, cx| {
                let iid = app
                    .open_browser_in_project(
                        self.pid,
                        url.into(),
                        ResourceOrigin::Pane(self.terminal),
                        Some(PlacementMode::Split(SplitDirection::Horizontal)),
                        OpenFocus::Background,
                        window,
                        cx,
                    )
                    .unwrap();
                (iid, app.browsers[&iid].clone())
            })
        });
        wait(cx, Duration::from_secs(1));
        self.assert_shown(cx, iid);
        page
    }

    fn assert_shown(&self, cx: &mut VisualTestContext, iid: Uuid) {
        cx.update(|_, cx| {
            let shown = self.app.read(cx).shown_layout_tabs();
            assert!(shown.contains(&iid) && shown.contains(&self.terminal));
        });
    }

    /// The main window shows `pid`, as after a click in its sidebar.
    fn show_in_main(&self, cx: &mut VisualTestContext, pid: Uuid) {
        self.app.update(cx, |app, cx| {
            app.workspace.active_project = Some(pid);
            cx.notify();
        });
        cx.run_until_parked();
    }

    fn focus(&self, cx: &mut VisualTestContext, iid: Uuid) {
        cx.update(|window, cx| {
            self.app
                .update(cx, |app, cx| app.focus_instance(iid, window, cx))
        });
        cx.run_until_parked();
    }
}

/// A page whose project has a window of its own, in front of the main one.
struct OwnWindow {
    cx: VisualTestContext,
    pid: Uuid,
    iid: Uuid,
    page: Entity<BrowserView>,
}

impl OwnWindow {
    fn new(cx: &mut VisualTestContext, fx: &Fixture, url: &str) -> Self {
        let pid = fx.project(cx, "pages");
        let app = fx.app.clone();
        let window = cx.cx.add_window(|window, cx| {
            let display_uuid = Uuid::new_v4();
            let weak = app.downgrade();
            let view = cx.new(|cx| WorkspaceWindow::new(weak, pid, display_uuid, window, cx));
            let handle = window.window_handle();
            app.update(cx, |app, cx| {
                app.secondary_windows.push(SecondaryWindow {
                    pid,
                    display_uuid,
                    window_id: handle.window_id(),
                    handle,
                    focus_handle: view.read(cx).focus_handle.clone(),
                    view: view.clone(),
                    active: true,
                })
            });
            gpui_component::Root::new(view, window, cx)
        });
        let mut own = VisualTestContext::from_window(window.into(), &cx.cx);
        own.simulate_resize(size(px(1400.0), px(800.0)));
        let (iid, page) = own.update(|window, cx| {
            window.activate_window();
            app.update(cx, |app, cx| {
                let iid = app
                    .open_browser_in_project(
                        pid,
                        url.into(),
                        ResourceOrigin::Chrome { near: None },
                        None,
                        OpenFocus::Background,
                        window,
                        cx,
                    )
                    .unwrap();
                (iid, app.browsers[&iid].clone())
            })
        });
        wait(&mut own, Duration::from_secs(1));
        Self {
            cx: own,
            pid,
            iid,
            page,
        }
    }

    /// As a click on `pid` in this window's sidebar does.
    fn show(&mut self, fx: &Fixture, pid: Uuid) {
        self.cx.update(|window, cx| {
            let id = window.window_handle().window_id();
            fx.app.update(cx, |app, cx| {
                app.repoint_secondary_window(id, pid, window, cx)
            });
        });
        self.cx.run_until_parked();
    }
}

fn is_focused(cx: &mut VisualTestContext, input: &Entity<InputState>) -> bool {
    cx.update(|window, cx| input.read(cx).focus_handle(cx).is_focused(window))
}

/// What ten seconds with nobody at the keyboard cost: how often `input`
/// notified, and how often the main window drew.
fn ten_idle_seconds(cx: &mut VisualTestContext, input: &Entity<InputState>) -> (usize, usize) {
    // Whatever the last change still owes has a second to finish.
    wait(cx, Duration::from_secs(1));
    let notified = Rc::new(Cell::new(0));
    let count = notified.clone();
    let _watch = cx.update(|_, cx| cx.observe(input, move |_, _| count.set(count.get() + 1)));
    let drawn = || super::MAIN_TEST_RENDERS.with(|count| count.get());
    let before = drawn();
    for _ in 0..100 {
        wait(cx, Duration::from_millis(100));
    }
    (notified.get(), drawn() - before)
}

fn assert_still(cx: &mut VisualTestContext, input: &Entity<InputState>) {
    let (notified, drawn) = ten_idle_seconds(cx, input);
    assert_eq!(
        (notified, drawn),
        (0, 0),
        "in ten idle seconds the box notified {notified} times and the window drew {drawn} times"
    );
}

fn assert_blinks(cx: &mut VisualTestContext, input: &Entity<InputState>) {
    let (notified, drawn) = ten_idle_seconds(cx, input);
    assert!(
        (18..=21).contains(&notified) && (18..=21).contains(&drawn),
        "blinked {notified} times over {drawn} frames"
    );
}

/// Wider than any address bar these tests draw.
fn long_address() -> String {
    format!("https://example.test/{}", "long-path/".repeat(60))
}

/// How far the address is scrolled. Zero shows its start.
fn scrolled(cx: &mut VisualTestContext, input: &Entity<InputState>) -> Pixels {
    input.read_with(cx, |input, _| input.scroll_offset().x)
}

fn click_address(cx: &mut VisualTestContext, page: &Entity<BrowserView>) {
    cx.update(|window, cx| page.update(cx, |page, cx| page.focus_address_for_test(window, cx)));
    cx.run_until_parked();
}

/// The user clicks the bar and types `text` over the address.
fn type_address(cx: &mut VisualTestContext, page: &Entity<BrowserView>, text: &str) {
    cx.update(|window, cx| {
        page.update(cx, |page, cx| page.type_address_for_test(text, window, cx));
    });
    cx.run_until_parked();
}

/// A click as gpui-component takes it: it focuses the box and starts its blink.
fn press(cx: &mut VisualTestContext, input: &Entity<InputState>) {
    cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
    cx.run_until_parked();
    assert!(is_focused(cx, input));
}

/// Focus goes from the address bar to the page's pane.
fn leave(cx: &mut VisualTestContext, page: &Entity<BrowserView>, input: &Entity<InputState>) {
    cx.update(|window, cx| {
        let pane = page.read(cx).focus_handle(cx);
        window.focus(&pane, cx);
    });
    cx.run_until_parked();
    assert!(!is_focused(cx, input));
}

/// The webview reports `url`, as it does for a redirect or a link followed, and
/// the app's tick, which runs in the main window `cx`, picks it up.
fn commit(cx: &mut VisualTestContext, fx: &Fixture, page: &Entity<BrowserView>, url: &str) {
    page.update(cx, |page, _| page.commit_for_test(url));
    cx.update(|window, cx| fx.app.update(cx, |app, cx| app.tick(window, cx)));
    cx.run_until_parked();
}

/// [`commit`], for a page on screen: its address bar follows.
fn move_page(cx: &mut VisualTestContext, fx: &Fixture, page: &Entity<BrowserView>, url: &str) {
    commit(cx, fx, page, url);
    assert_eq!(
        page.read_with(cx, |page, cx| page.address_for_test(cx)),
        url
    );
}

#[test]
fn a_page_that_moves_leaves_its_address_bar_still() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, "https://example.test");
        let address = long_address();
        move_page(cx, fx, &page, &address);
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        assert_still(cx, &input);
        assert_eq!(scrolled(cx, &input), px(0.0));

        // A click still selects the whole address, with a caret that blinks.
        click_address(cx, &page);
        assert_eq!(
            input.read_with(cx, |input, _| input.selected_range()),
            0..address.len()
        );
        assert_blinks(cx, &input);
        assert_eq!(scrolled(cx, &input), px(0.0), "the click shows the tail");
    });
}

#[test]
fn an_address_bar_the_user_left_is_still() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, &long_address());
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        click_address(cx, &page);
        assert!(is_focused(cx, &input));
        assert_blinks(cx, &input);
        cx.update(|window, cx| {
            let handle = input.read(cx).focus_handle(cx);
            handle.dispatch_action(&MoveToEnd, window, cx);
        });
        wait(cx, Duration::from_secs(1));
        assert!(scrolled(cx, &input) < px(0.0), "the address fits the bar");

        fx.focus(cx, fx.terminal);
        assert!(!is_focused(cx, &input));
        assert_still(cx, &input);
        assert_eq!(scrolled(cx, &input), px(0.0));
    });
}

/// An address typed and opened: the bar was in use, and the page then reports the
/// address in full. The test navigates and moves focus itself, as Enter does.
#[test]
fn an_address_typed_and_opened_leaves_its_bar_still() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, "https://example.test/");
        type_address(cx, &page, "other.test");
        wait(cx, Duration::from_secs(1));
        page.update(cx, |page, cx| page.navigate("https://other.test", cx));
        fx.focus(cx, fx.terminal);
        let address = long_address();
        move_page(cx, fx, &page, &address);
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        assert_still(cx, &input);
        assert_eq!(scrolled(cx, &input), px(0.0));

        click_address(cx, &page);
        assert_eq!(
            input.read_with(cx, |input, _| input.selected_range()),
            0..address.len()
        );
        assert_blinks(cx, &input);
        assert_eq!(scrolled(cx, &input), px(0.0), "the click shows the tail");
    });
}

/// The tick keeps following a page whose project no window shows, and it runs in
/// the main window. A bar made there never hears that it lost focus in the
/// project's own window, and blinks on.
#[test]
fn a_page_that_moved_while_hidden_comes_back_with_a_still_address_bar() {
    with_terminal(|cx, fx| {
        let mut own = OwnWindow::new(cx, fx, "https://example.test");
        let other = fx.project(cx, "other");
        own.show(fx, other);
        let address = long_address();
        commit(cx, fx, &own.page, &address);
        let saved = fx.app.read_with(cx, |app, _| {
            app.workspace.instance(own.iid).unwrap().browser_url.clone()
        });
        assert_eq!(
            saved.as_ref(),
            Some(&address),
            "the hidden page was not synced"
        );

        own.show(fx, own.pid);
        let (cx, page) = (&mut own.cx, &own.page);
        assert_eq!(
            page.read_with(cx, |page, cx| page.address_for_test(cx)),
            address
        );
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        press(cx, &input);
        let (notified, _) = ten_idle_seconds(cx, &input);
        assert!((18..=21).contains(&notified), "blinked {notified} times");
        leave(cx, page, &input);
        assert_still(cx, &input);
        assert_eq!(scrolled(cx, &input), px(0.0));

        // The bar hears that it gained focus, too.
        press(cx, &input);
        assert_eq!(
            input.read_with(cx, |input, _| input.selected_range()),
            0..address.len()
        );
    });
}

/// A page that stayed where it was, whose project the main window then shows.
#[test]
fn a_page_shown_in_another_window_has_a_still_address_bar() {
    with_terminal(|cx, fx| {
        let address = "https://example.test/page";
        let mut own = OwnWindow::new(cx, fx, address);
        let other = fx.project(cx, "other");
        own.show(fx, other);
        cx.update(|window, cx| {
            window.activate_window();
            fx.app.update(cx, |app, cx| {
                app.workspace.active_project = Some(own.pid);
                app.active_instance = Some(own.iid);
                cx.notify();
            });
        });
        wait(cx, Duration::from_secs(1));

        let input = own
            .page
            .read_with(cx, |page, _| page.address_input_for_test());
        press(cx, &input);
        assert_blinks(cx, &input);
        leave(cx, &own.page, &input);
        assert_still(cx, &input);

        press(cx, &input);
        assert_eq!(
            input.read_with(cx, |input, _| input.selected_range()),
            0..address.len()
        );
    });
}

/// A pane tab's menu gives the keyboard back to what had it, also when the page
/// has moved meanwhile, here twice.
#[test]
fn closing_a_menu_over_a_page_that_moved_leaves_the_keyboard_in_its_address_bar() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, "https://example.test/first");
        type_address(cx, &page, "example.test/th");
        let tab: &'static str = format!("tab-{}", fx.terminal.simple()).leak();
        let tab = cx.debug_bounds(tab).expect("the tab is drawn").center();
        cx.simulate_mouse_down(tab, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(tab, MouseButton::Right, Modifiers::none());
        let in_the_bar = cx.update(|window, cx| page.read(cx).address_focused(window, cx));
        assert!(!in_the_bar, "the menu took no keyboard");
        move_page(cx, fx, &page, "https://example.test/second");
        move_page(cx, fx, &page, "https://example.test/third");

        cx.simulate_keystrokes("escape");
        cx.simulate_input("x");
        assert_eq!(
            page.read_with(cx, |page, cx| page.address_for_test(cx)),
            "x",
            "typing after the menu closed didn't replace the address"
        );
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        assert_blinks(cx, &input);
        leave(cx, &page, &input);
        assert_still(cx, &input);
        // gpui-component never lets go of a menu it opened, so gpui's leak check
        // would fail a finished test.
        std::mem::forget(cx.cx.clone());
    });
}

/// A click can land after the tick saw the page move and before the window draws.
#[test]
fn a_click_just_after_the_page_moved_selects_its_new_address() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, "https://example.test/first");
        let address = "https://example.test/second";
        page.update(cx, |page, _| page.commit_for_test(address));
        // One update, so the window draws after both.
        cx.update(|window, cx| {
            fx.app.update(cx, |app, cx| app.tick(window, cx));
            page.update(cx, |page, cx| page.focus_address_for_test(window, cx));
        });
        cx.run_until_parked();
        assert_eq!(
            page.read_with(cx, |page, cx| page.address_for_test(cx)),
            address
        );
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        assert_eq!(
            input.read_with(cx, |input, _| input.selected_range()),
            0..address.len()
        );
        assert_blinks(cx, &input);
        leave(cx, &page, &input);
        assert_still(cx, &input);
    });
}

/// The keyboard is back in the bar the user was typing in, so a paste replaces the
/// address there. The pane in use is the terminal beside it, which gets nothing.
fn assert_pastes_into_the_bar(
    cx: &mut VisualTestContext,
    fx: &Fixture,
    page: &Entity<BrowserView>,
) {
    let session = fx.app.read_with(cx, |app, cx| {
        assert_eq!(app.active_instance, Some(fx.terminal));
        app.terminals[&fx.terminal].read(cx).session().clone()
    });
    let before = session.input_rev();
    cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("pasted.test".into())));
    cx.simulate_keystrokes("ctrl-v");
    assert_eq!(session.input_rev(), before, "the terminal got the paste");
    assert_eq!(
        page.read_with(cx, |page, cx| page.address_for_test(cx)),
        "pasted.test"
    );
}

/// `keys` open something over the window while half an address is in the bar.
/// Nobody is typing there then, so the tick puts the page's own address back.
fn leave_half_an_address_for(keys: &str, open: fn(&MuxelApp) -> bool) {
    with_terminal(|cx, fx| {
        let address = "https://example.test/first";
        let page = fx.page(cx, address);
        type_address(cx, &page, "example.test/th");
        cx.simulate_keystrokes(keys);
        assert!(fx.app.read_with(cx, |app, _| open(app)), "it didn't open");
        move_page(cx, fx, &page, address);
        move_page(cx, fx, &page, address);
        cx.simulate_keystrokes("escape");
        assert!(!fx.app.read_with(cx, |app, _| open(app)), "it's still open");
        assert_pastes_into_the_bar(cx, fx, &page);
    });
}

#[test]
fn closing_the_palette_leaves_the_keyboard_in_the_address_bar() {
    leave_half_an_address_for("ctrl-shift-p", |app| app.show_search_palette);
}

#[test]
fn closing_find_in_project_leaves_the_keyboard_in_the_address_bar() {
    leave_half_an_address_for("ctrl-shift-f", |app| app.show_find_panel);
}

/// You're in the bar of `page` and maximize the terminal beside it, with the button in its
/// strip, which leaves the keyboard in the bar. After `meanwhile` you see the page again.
/// The bar's text then, and whether it has the keyboard.
fn behind_the_terminal(
    cx: &mut VisualTestContext,
    fx: &Fixture,
    page: &Entity<BrowserView>,
    meanwhile: impl FnOnce(&mut VisualTestContext),
) -> (String, bool) {
    let bar = page.read_with(cx, |page, _| page.address_input_for_test());
    let maximize_or_restore = |cx: &mut VisualTestContext| {
        fx.app
            .update(cx, |app, cx| app.toggle_maximize(fx.terminal, cx));
        cx.run_until_parked();
    };
    assert!(is_focused(cx, &bar));
    maximize_or_restore(cx);
    assert!(!is_focused(cx, &bar));
    meanwhile(cx);
    maximize_or_restore(cx);
    let text = page.read_with(cx, |page, cx| page.address_for_test(cx));
    (text, is_focused(cx, &bar))
}

/// What you typed is still there after the tick, also if the page has moved on. Not if you
/// went on in another pane.
#[test]
fn half_an_address_outlasts_a_pane_that_was_maximized_over_it() {
    let first = "https://example.test/first";
    let second = "https://example.test/second";
    let half = "example.test/th";
    for (page_is_at, goes_on_in_the_terminal, expected) in [
        (first, false, (half, true)),
        (second, false, (half, true)),
        (first, true, (first, false)),
    ] {
        with_terminal(|cx, fx| {
            let page = fx.page(cx, first);
            move_page(cx, fx, &page, first);
            type_address(cx, &page, half);
            let (text, focused) = behind_the_terminal(cx, fx, &page, |cx| {
                if goes_on_in_the_terminal {
                    fx.focus(cx, fx.terminal);
                }
                for _ in 0..2 {
                    commit(cx, fx, &page, page_is_at);
                }
            });
            assert_eq!((text.as_str(), focused), expected);
        });
    }
}

/// You clicked the bar, but typed nothing. The page is redirected while you don't see it, or
/// just before. Or you had opened that page from the bar yourself, or typed its address and
/// then followed a link there.
#[test]
fn an_untouched_address_follows_its_page_behind_a_maximized_pane() {
    for before in ["nothing", "redirected", "opened", "followed a link"] {
        with_terminal(|cx, fx| {
            let [first, second] = ["https://example.test/first", "https://example.test/second"];
            let page = fx.page(cx, first);
            move_page(cx, fx, &page, first);
            if before == "opened" {
                let opened = "https://example.test/opened";
                type_address(cx, &page, opened);
                let bar = page.read_with(cx, |page, _| page.address_input_for_test());
                bar.update(cx, |_, cx| {
                    cx.emit(InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    })
                });
                cx.run_until_parked();
                assert_eq!(page.read_with(cx, |page, _| page.url().to_string()), opened);
                move_page(cx, fx, &page, opened);
            }
            if before == "followed a link" {
                let linked = "https://example.test/linked";
                type_address(cx, &page, linked);
                fx.focus(cx, fx.terminal);
                move_page(cx, fx, &page, linked);
            }
            click_address(cx, &page);
            if before == "redirected" {
                commit(cx, fx, &page, second);
            }
            let seen = behind_the_terminal(cx, fx, &page, |cx| {
                for _ in 0..2 {
                    commit(cx, fx, &page, second);
                }
            });
            assert_eq!(seen, (second.to_string(), true), "{before}");
        });
    }
}

/// Each window has a bar of its own for the page, and gets it back with the page. The
/// project that comes back is typed in in its active pane, until the user clicks the bar.
#[test]
fn a_page_back_from_another_window_has_the_bar_it_left() {
    with_terminal(|cx, fx| {
        let address = "https://example.test/first";
        let page = fx.page(cx, address);
        let mut own = OwnWindow::new(cx, fx, "https://example.test/own");
        let other = fx.project(cx, "other");
        cx.update(|window, _| window.activate_window());
        fx.focus(cx, fx.terminal);
        type_address(cx, &page, "example.test/th");
        let bar = |cx: &mut VisualTestContext| {
            page.read_with(cx, |page, _| page.address_input_for_test())
        };
        let left = bar(cx);
        assert!(is_focused(cx, &left));

        fx.show_in_main(cx, other);
        own.show(fx, fx.pid);
        move_page(cx, fx, &page, address);
        assert!(bar(cx) != left, "the other window has the main one's bar");
        // "Bring back to main window", which closes that window.
        fx.app
            .update(cx, |app, cx| app.bring_project_to_main(fx.pid, cx));
        cx.run_until_parked();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert!(bar(cx) == left, "the bar is another one");
        cx.update(|window, cx| {
            let terminal = &fx.app.read(cx).terminals[&fx.terminal];
            assert!(terminal.read(cx).focus_handle(cx).is_focused(window));
        });

        press(cx, &left);
        assert_pastes_into_the_bar(cx, fx, &page);
    });
}

/// The bar can hold a caret further along than the next address is long, or in the
/// middle of one of its characters. What was typed before it can't be undone.
#[test]
fn a_page_that_moves_leaves_no_caret_or_undo_behind() {
    for typed in ["example.test/something/longer", "nine-long"] {
        with_terminal(|cx, fx| {
            let page = fx.page(cx, "https://example.test/first");
            click_address(cx, &page);
            cx.simulate_input(typed);
            fx.focus(cx, fx.terminal);
            let address = "https://é.test";
            move_page(cx, fx, &page, address);
            wait(cx, Duration::from_secs(1));

            click_address(cx, &page);
            let input = page.read_with(cx, |page, _| page.address_input_for_test());
            assert_eq!(
                input.read_with(cx, |input, _| input.selected_range()),
                0..address.len()
            );
            let shown = |cx: &mut VisualTestContext| {
                page.read_with(cx, |page, cx| page.address_for_test(cx))
            };
            cx.simulate_keystrokes("ctrl-z");
            assert_eq!(shown(cx), address, "Undo went back past the move");
            cx.simulate_input("x");
            assert_eq!(shown(cx), "x");
            cx.simulate_keystrokes("ctrl-z");
            assert_eq!(shown(cx), address);
        });
    }
}

/// The user selects the end of a long address and goes to another program to copy
/// something for the bar. Returns how far the bar was scrolled then.
fn leave_with_the_end_selected(cx: &mut VisualTestContext, page: &Entity<BrowserView>) -> Pixels {
    cx.update(|window, _| window.activate_window());
    let input = page.read_with(cx, |page, _| page.address_input_for_test());
    click_address(cx, page);
    cx.simulate_keystrokes("end shift-left shift-left shift-left shift-left shift-left");
    wait(cx, Duration::from_secs(1));
    let left_at = scrolled(cx, &input);
    assert!(left_at < px(0.0), "the address fits the bar");
    cx.deactivate_window();
    left_at
}

/// What the address is after a paste.
fn paste(cx: &mut VisualTestContext, page: &Entity<BrowserView>, text: &str) -> String {
    cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.into())));
    cx.simulate_keystrokes("ctrl-v");
    page.read_with(cx, |page, cx| page.address_for_test(cx))
}

/// Back in the window without a click, as Alt+Tab does, a paste replaces the
/// selected end alone.
fn assert_comes_back_as_left(cx: &mut VisualTestContext, page: &Entity<BrowserView>) {
    let left_at = leave_with_the_end_selected(cx, page);
    cx.update(|window, _| window.activate_window());
    wait(cx, Duration::from_secs(1));
    let input = page.read_with(cx, |page, _| page.address_input_for_test());
    let back_at = scrolled(cx, &input);
    assert_eq!(paste(cx, page, "second"), long_address() + "second");
    assert_eq!(back_at, left_at, "the selected end went out of sight");
}

/// Back by pressing `button` in the middle of the bar, a paste replaces the whole
/// address. Windows reports the press before the window is in front.
fn assert_a_click_back_selects_all(
    cx: &mut VisualTestContext,
    page: &Entity<BrowserView>,
    button: MouseButton,
) {
    leave_with_the_end_selected(cx, page);
    let bar = cx.debug_bounds("address-bar").expect("the bar is drawn");
    cx.simulate_mouse_down(bar.center(), button, Modifiers::none());
    cx.update(|window, _| window.activate_window());
    wait(cx, Duration::from_secs(1));
    assert_eq!(
        paste(cx, page, "https://second.test"),
        "https://second.test"
    );
}

#[test]
fn a_window_back_in_front_has_its_address_bar_as_it_was_left() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, &(long_address() + "first"));
        assert_comes_back_as_left(cx, &page);
    });
}

#[test]
fn a_page_that_changed_windows_has_its_address_bar_as_it_was_left() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, &(long_address() + "first"));
        let mut own = OwnWindow::new(cx, fx, "https://example.test/own");
        let other = fx.project(cx, "other");
        fx.show_in_main(cx, other);
        own.show(fx, fx.pid);
        assert_comes_back_as_left(&mut own.cx, &page);
    });
}

#[test]
fn a_click_into_the_bar_that_brings_the_window_back_selects_all() {
    for button in [MouseButton::Left, MouseButton::Right] {
        with_terminal(|cx, fx| {
            let page = fx.page(cx, &(long_address() + "first"));
            assert_a_click_back_selects_all(cx, &page, button);
        });
    }
}

#[test]
fn a_click_into_a_bar_that_changed_windows_selects_all_on_the_way_back() {
    for button in [MouseButton::Left, MouseButton::Right] {
        with_terminal(|cx, fx| {
            let page = fx.page(cx, &(long_address() + "first"));
            let mut own = OwnWindow::new(cx, fx, "https://example.test/own");
            let other = fx.project(cx, "other");
            fx.show_in_main(cx, other);
            own.show(fx, fx.pid);
            assert_a_click_back_selects_all(&mut own.cx, &page, button);
        });
    }
}

/// While the window is in the back, a script can put the keyboard somewhere else. A
/// click into the bar later on is a new one, and selects the whole address.
#[test]
fn a_bar_that_lost_the_keyboard_in_the_back_selects_all_on_a_click() {
    with_terminal(|cx, fx| {
        let address = long_address();
        let page = fx.page(cx, &address);
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        click_address(cx, &page);
        cx.simulate_keystrokes("end shift-left");
        cx.deactivate_window();
        fx.focus(cx, fx.terminal);
        cx.update(|window, _| window.activate_window());
        wait(cx, Duration::from_secs(1));
        let back_at = scrolled(cx, &input);

        click_address(cx, &page);
        assert_eq!(
            input.read_with(cx, |input, _| input.selected_range()),
            0..address.len()
        );
        assert_eq!(back_at, px(0.0), "the bar still showed the tail");
    });
}
