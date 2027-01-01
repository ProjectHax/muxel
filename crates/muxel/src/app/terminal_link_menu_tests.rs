//! End-to-end tests for the terminal pane right-click context menu:
//! - "Copy link text" alongside "Copy link" for hyperlinks and file URLs/paths
//! - right-click copying highlighted text in CopyPaste mode instead of opening
//!   the link context menu (while RightClickMenu mode keeps its menu).
//!
//! Not on Windows, where the links would have to come through its console. What a right-click
//! copies there is covered in muxel-terminal, which can write to the screen itself.

use super::{DisplayEpoch, terminal_pane_element};
use gpui::{
    AppContext as _, ClipboardItem, Context, Entity, IntoElement, Modifiers, MouseButton,
    ParentElement, Pixels, Point, Render, Styled, TestAppContext, VisualTestContext, Window, div,
    point, px, size,
};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalMouseMode, TerminalView};
use std::time::{Duration, Instant};
use uuid::Uuid;

struct PaneHost {
    view: Entity<TerminalView>,
    shown: DisplayEpoch,
}

impl Render for PaneHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(terminal_pane_element(&self.view, false, &self.shown, cx))
    }
}

fn spawn_host(
    cx: &mut TestAppContext,
    cwd: &std::path::Path,
    output: &str,
    ready_needle: &str,
) -> (gpui::AnyWindowHandle, Entity<TerminalView>) {
    cx.update(gpui_component::init);
    // gpui-component never drops a PopupMenu it opened, so leak-check would fail on teardown.
    std::mem::forget(cx.clone());

    let payload = cwd.join(".link-menu-payload.bin");
    std::fs::write(&payload, output.as_bytes()).unwrap();
    let payload_str = payload.to_string_lossy().into_owned();

    let spec = CommandSpec::program(
        "/bin/sh",
        vec![
            "-c".into(),
            "cat \"$1\"; sleep 30".into(),
            "sh".into(),
            payload_str,
        ],
    )
    .with_cwd(cwd.to_string_lossy().into_owned());

    let pane = Uuid::new_v4();
    let pane_size = size(px(900.0), px(300.0));
    let mut terminal_view = None;
    let window = cx.open_window(pane_size, |window, cx| {
        // A column resize during the drag clears the selection. Start at the grid we paint.
        let family = gpui::SharedString::default();
        let font_size = 14.0;
        let grid = muxel_terminal::pane_grid(window, &family, font_size, pane_size);
        let launch = TerminalLaunch::spawn(spec, grid).expect("spawn");
        let view = cx.new(|cx| {
            let mut view = TerminalView::new(launch, pane, Instant::now(), window, cx);
            view.set_config(family, font_size);
            view
        });
        terminal_view = Some(view.clone());
        let host = cx.new(|_| PaneHost {
            view,
            shown: DisplayEpoch::default(),
        });
        gpui_component::Root::new(host, window, cx)
    });
    let handle: gpui::AnyWindowHandle = window.into();
    let view = terminal_view.expect("terminal view created");
    let session = view.read_with(cx, |v, _| v.session().clone());

    let mut visual = VisualTestContext::from_window(handle, cx);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        visual
            .cx
            .executor()
            .advance_clock(Duration::from_millis(50));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        if !session.search_match_lines(ready_needle).is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for terminal output containing {ready_needle:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(visual);
    (handle, view)
}

fn find_link_point(
    cx: &mut TestAppContext,
    handle: gpui::AnyWindowHandle,
    view: &Entity<TerminalView>,
    expected_url: &str,
) -> Point<Pixels> {
    let mut visual = VisualTestContext::from_window(handle, cx);
    for row in 0..10 {
        let y = px(12.0 + row as f32 * 18.0);
        for step in 0..30 {
            let x = px(14.0 + step as f32 * 24.0);
            let p = point(x, y);
            visual.simulate_mouse_move(p, None, Modifiers::none());
            let found = visual.read(|cx| view.read(cx).link_at_pointer(cx));
            if found.as_ref().is_some_and(|l| l.url == expected_url) {
                return p;
            }
        }
    }
    panic!("could not find rendered link for {expected_url}");
}

fn popup_menu_open(cx: &mut TestAppContext, handle: gpui::AnyWindowHandle) -> bool {
    cx.update_window(handle, |_, window, _| {
        window
            .context_stack()
            .iter()
            .any(|c| c.contains("PopupMenu"))
    })
    .unwrap()
}

fn right_click(cx: &mut TestAppContext, handle: gpui::AnyWindowHandle, at: Point<Pixels>) {
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_mouse_move(at, None, Modifiers::none());
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
}

#[test]
fn link_context_menu_copies_link_text_for_hyperlinks_and_file_urls() {
    let root = std::env::temp_dir().join(format!("muxel-link-menu-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("readme.md");
    std::fs::write(&file, "# hi\n").unwrap();
    let file_url = muxel_terminal::file_uri(&file);
    let plain_file = root.join("other.txt");
    std::fs::write(&plain_file, "plain\n").unwrap();
    let plain_file_url = muxel_terminal::file_uri(&plain_file);

    let screen = format!(
        "\x1b]8;;https://example.com/guide\x07Read Guide\x1b]8;;\x07\r\n\
         \x1b]8;;{file_url}\x07Open Readme\x1b]8;;\x07\r\n\
         {plain_file_url} ok\r\n\
         see readme.md:4 SENTINEL\r\n"
    );
    let mut cx = TestAppContext::single();
    let (handle, view) = spawn_host(&mut cx, &root, &screen, "SENTINEL");
    let session = view.read_with(&cx, |v, _| v.session().clone());

    let cases = [
        ("https://example.com/guide", "Read Guide"),
        (file_url.as_str(), "Open Readme"),
        (plain_file_url.as_str(), plain_file_url.as_str()),
        (&format!("{file_url}#L4"), "readme.md:4"),
    ];

    for (expected_url, expected_text) in cases {
        let pos = find_link_point(&mut cx, handle, &view, expected_url);

        // Last item in the link menu ("up" wraps to item 4) is "Copy link text".
        cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
        right_click(&mut cx, handle, pos);
        assert!(
            popup_menu_open(&mut cx, handle),
            "link menu must open for {expected_url}"
        );
        cx.simulate_keystrokes(handle, "up");
        cx.simulate_keystrokes(handle, "enter");
        cx.run_until_parked();
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()),
            Some(expected_text.to_string()),
            "Copy link text must copy visible text for {expected_url}"
        );

        // Second-to-last item ("up", "up") is "Copy link".
        cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
        right_click(&mut cx, handle, pos);
        assert!(popup_menu_open(&mut cx, handle));
        cx.simulate_keystrokes(handle, "up");
        cx.simulate_keystrokes(handle, "up");
        cx.simulate_keystrokes(handle, "enter");
        cx.run_until_parked();
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()),
            Some(expected_url.to_string()),
            "Copy link must still copy the URL for {expected_url}"
        );
    }

    session.kill();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn right_click_with_highlighted_text_copies_instead_of_opening_link_menu() {
    let root = std::env::temp_dir().join(format!("muxel-link-sel-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let screen = "visit \x1b]8;;https://example.com\x07Example\x1b]8;;\x07 SENTINEL\r\n";

    let mut cx = TestAppContext::single();
    let (handle, view) = spawn_host(&mut cx, &root, screen, "SENTINEL");
    let session = view.read_with(&cx, |v, _| v.session().clone());

    let link_pos = find_link_point(&mut cx, handle, &view, "https://example.com");
    let start_pos = point(px(10.0), link_pos.y);
    let end_pos = point(link_pos.x + px(120.0), link_pos.y);

    // 1. CopyPaste mode (default): highlight text across the hyperlink and
    // right-click on the link. It copies the highlighted text and opens no menu.
    cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
    {
        let mut visual = VisualTestContext::from_window(handle, &cx);
        visual.simulate_mouse_down(start_pos, MouseButton::Left, Modifiers::none());
        visual.simulate_mouse_move(end_pos, Some(MouseButton::Left), Modifiers::none());
        visual.simulate_mouse_up(end_pos, MouseButton::Left, Modifiers::none());
        visual.run_until_parked();
    }
    let selected = session.selection_to_string().expect("selection created");
    assert!(selected.contains("Example"), "selected {selected:?}");

    right_click(&mut cx, handle, link_pos);
    assert!(
        !popup_menu_open(&mut cx, handle),
        "right-click with highlighted text in CopyPaste mode must not open the context menu"
    );
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()),
        Some(selected)
    );
    assert!(session.selection_to_string().is_none());

    // 2. Right-clicking the link again with no selection opens the link menu.
    right_click(&mut cx, handle, link_pos);
    assert!(
        popup_menu_open(&mut cx, handle),
        "right-click on link without selection must open the link context menu"
    );
    cx.simulate_keystrokes(handle, "escape");
    cx.run_until_parked();

    // 3. RightClickMenu mode still opens the context menu even when text is highlighted.
    view.update(&mut cx, |v, cx| {
        v.set_mouse_mode(TerminalMouseMode::RightClickMenu);
        cx.notify();
    });
    {
        let mut visual = VisualTestContext::from_window(handle, &cx);
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        visual.simulate_mouse_down(start_pos, MouseButton::Left, Modifiers::none());
        visual.simulate_mouse_move(end_pos, Some(MouseButton::Left), Modifiers::none());
        visual.simulate_mouse_up(end_pos, MouseButton::Left, Modifiers::none());
        visual.run_until_parked();
    }
    assert!(session.selection_to_string().is_some());
    right_click(&mut cx, handle, link_pos);
    assert!(
        popup_menu_open(&mut cx, handle),
        "RightClickMenu mode must still open the context menu when text is highlighted"
    );

    session.kill();
    let _ = std::fs::remove_dir_all(&root);
}
