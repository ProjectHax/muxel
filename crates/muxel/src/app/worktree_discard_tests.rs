//! Discard, in the question about a worktree's work, deletes that for good. Pressed with the
//! keyboard it asks once more, and no key says yes there.
use super::diff_refresh_tests::{Main, WorktreeOfA, secondary_window, with_app, worktree_of_a};
use super::{ConfirmAction, WorktreeDispose, install_keybindings};
use gpui::{
    Focusable as _, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, VisualTestContext,
};
use muxel_core::{Instance, Project, Settings};
use uuid::Uuid;

/// The question about a worktree with a commit that only it has, and with `changes` a file
/// that isn't committed. Without, it has no message box.
fn with_a_question(changes: bool, run: impl FnOnce(&mut VisualTestContext, &Main, &WorktreeOfA)) {
    with_app(|cx, main, fx| {
        cx.update(|cx| install_keybindings(&Settings::default(), cx));
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        if changes {
            std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        }
        main.update(cx, |app, _, cx| {
            app.dispose_worktree_if_orphaned(wt.wid, cx)
        });
        let mut cx = VisualTestContext::from_window(main.window.into(), cx);
        cx.run_until_parked();
        assert_eq!(questions(&mut cx, main), ["fixture"]);
        run(&mut cx, main, &wt);
    });
}

/// The worktrees that muxel still asks about.
fn questions(cx: &mut VisualTestContext, main: &Main) -> Vec<String> {
    main.update(cx, |app, _, _| {
        let asked = app.pending_worktree_dispose.iter();
        asked.map(|d| d.name.clone()).collect()
    })
}

/// What muxel asks before it deletes one.
fn asks_again(cx: &mut VisualTestContext, main: &Main) -> Option<String> {
    main.update(cx, |app, _, _| {
        app.confirm.as_ref().map(|asked| asked.message.to_string())
    })
}

/// Press `key` and let it go, as a button needs it.
fn press(cx: &mut VisualTestContext, key: &str) {
    let keystroke = Keystroke::parse(key).unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
}

/// Put the keyboard on Discard: with Tab from the message box, or with a right click.
fn to_discard(cx: &mut VisualTestContext, main: &Main, with_tab: bool) {
    if with_tab {
        main.update(cx, |app, window, cx| {
            let message = app.dispose_commit_input.read(cx).focus_handle(cx);
            window.focus(&message, cx);
        });
        cx.run_until_parked();
        press(cx, "tab");
        press(cx, "tab");
    } else {
        right_click(cx, "wt-discard");
    }
}

/// It puts the keyboard on `button`, and presses nothing.
fn right_click(cx: &mut VisualTestContext, button: &'static str) {
    let before = cx.update(|window, cx| window.focused(cx));
    let at = cx.debug_bounds(button).expect("a button").center();
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    let now = cx.update(|window, cx| window.focused(cx));
    assert!(now.is_some() && now != before, "{button} hasn't got it");
}

fn click(cx: &mut VisualTestContext, button: &'static str) {
    let at = cx.debug_bounds(button).expect("a button").center();
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
}

#[test]
fn no_key_discards_a_worktree() {
    for (changes, with_tab, key) in [
        (true, true, "enter"),
        (true, true, "space"),
        (false, false, "enter"),
    ] {
        with_a_question(changes, |cx, main, wt| {
            to_discard(cx, main, with_tab);
            press(cx, key);
            assert!(wt.path.exists(), "{key} deleted it");
            let work = if changes {
                "1 uncommitted file and 1 unmerged commit"
            } else {
                "1 unmerged commit"
            };
            let asked =
                format!("fixture is deleted with {work} (not in main). This can't be undone.");
            assert_eq!(asks_again(cx, main), Some(asked.clone()));
            for next in "enter space tab enter shift-tab space left enter right enter".split(' ') {
                press(cx, next);
                assert!(wt.path.exists(), "{key}, {next} deleted it");
                assert_eq!(asks_again(cx, main), Some(asked.clone()), "{key}, {next}");
            }
            // Escape goes back to the first question, where Discard still has the keyboard.
            press(cx, "escape");
            assert_eq!(asks_again(cx, main), None);
            assert_eq!(questions(cx, main), ["fixture"]);
            press(cx, key);
            assert!(wt.path.exists(), "{key} deleted it the second time");
            // Also with the keyboard on the button that says yes.
            right_click(cx, "confirm-ok");
            for next in ["enter", "space"] {
                press(cx, next);
                assert!(wt.path.exists(), "{next} on the button deleted it");
                assert_eq!(asks_again(cx, main), Some(asked.clone()), "{next}");
            }
            click(cx, "confirm-ok");
            assert_eq!(asks_again(cx, main), None);
            assert!(!wt.path.exists(), "you said yes");
            assert!(questions(cx, main).is_empty());
        });
    }
}

#[test]
fn a_click_on_discard_acts_at_once() {
    with_a_question(true, |cx, main, wt| {
        click(cx, "wt-discard");
        assert_eq!(asks_again(cx, main), None);
        assert!(!wt.path.exists());
        assert!(questions(cx, main).is_empty());
    });
}

/// A project in a window of its own asks there, whether to close a terminal for example. That
/// one would be gone without an answer.
#[test]
fn it_doesnt_take_the_place_of_another_question() {
    with_a_question(true, |cx, main, wt| {
        let (other, pane) = main.update(cx, |app, _, _| {
            let other = Project::new("another", std::env::temp_dir());
            let other = app.workspace.add_project(other);
            let pane = Instance::shell(other);
            let iid = pane.id;
            app.workspace.add_instance(pane);
            (other, iid)
        });
        secondary_window(cx, main, other);
        main.update(cx, |app, _, cx| {
            let action = ConfirmAction::CloseBatch(vec![pane]);
            app.request_confirm(
                "Close terminal?",
                "It is still working.",
                "Close",
                action,
                cx,
            );
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        to_discard(cx, main, false);
        press(cx, "enter");
        assert!(wt.path.exists(), "it deleted the worktree");
        let open = asks_again(cx, main);
        assert_eq!(open.as_deref(), Some("It is still working."));
        assert_eq!(questions(cx, main), ["fixture"]);
        let said = main.update(cx, |app, _, _| {
            let last = app.notifications.last();
            last.map(|n| format!("{}: {}", n.title, n.subtitle))
        });
        assert_eq!(
            said.as_deref(),
            Some("fixture wasn't deleted: Another question is open. Answer that one first.")
        );
        main.update(cx, |app, _, cx| app.cancel_confirm(cx));
        cx.run_until_parked();
        press(cx, "enter");
        let open = asks_again(cx, main).unwrap_or_default();
        assert!(open.starts_with("fixture is deleted with"), "{open}");
    });
}

/// The question that it's about can be answered another way meanwhile, and the next one is in
/// its place then.
#[test]
fn a_yes_is_only_for_the_worktree_it_was_asked_about() {
    with_a_question(true, |cx, main, wt| {
        main.update(cx, |app, _, cx| {
            let behind = &app.pending_worktree_dispose[0];
            let first = WorktreeDispose {
                project_id: behind.project_id,
                close_after: Vec::new(),
                close_rest: Vec::new(),
                wid: Uuid::new_v4(),
                name: "another".into(),
                color: 0,
                path: "another".into(),
                root: behind.root.clone(),
                branch: "muxel/another".into(),
                changed: 2,
                unmerged: 0,
                base_label: "main".into(),
            };
            app.pending_worktree_dispose.push_front(first);
            cx.notify();
        });
        cx.run_until_parked();
        to_discard(cx, main, true);
        press(cx, "enter");
        assert_eq!(
            asks_again(cx, main).as_deref(),
            Some("another is deleted with 2 uncommitted files. This can't be undone.")
        );
        main.update(cx, |app, _, cx| app.dispose_worktree_keep(cx));
        click(cx, "confirm-ok");
        assert_eq!(asks_again(cx, main), None);
        assert_eq!(questions(cx, main), ["fixture"]);
        assert!(wt.path.exists(), "it deleted the next one");
    });
}
