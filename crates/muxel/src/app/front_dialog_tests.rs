//! What you type while one of the dialogs of [`super::front_dialog`] is in front.

use super::hotbar::MainView;
use super::placement_tests::{record, text_file};
use super::popout_lifecycle_tests::{focused_pane, with_visual_app};
use super::reminders_ui::Ringing;
use super::{ConfirmAction, MuxelApp, WorktreeDispose};
use gpui::{
    ClipboardItem, Context, Entity, FocusHandle, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
    MouseButton, VisualTestContext, Window, point, px,
};
use muxel_core::{MEMORY_DIR, PaneNode, Project, REMINDERS_FILE, SplitDirection};
use muxel_terminal::TerminalSession;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shows {
    Reminder,
    List,
}

const ALL: [Shows; 2] = [Shows::Reminder, Shows::List];

/// The main window with an agent that has the keyboard.
struct Fixture {
    app: Entity<MuxelApp>,
    project: Uuid,
    /// Closed a moment ago, with Undo still possible.
    closed: Uuid,
    pane: Uuid,
    agent: Arc<TerminalSession>,
}

fn with_an_agent(run: impl FnOnce(&Fixture, &mut VisualTestContext)) {
    with_visual_app(|app, cx| {
        let project = cx.update(|window, cx| {
            window.activate_window();
            app.update(cx, |app, _| {
                app.main_window = Some(window.window_handle());
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                app.settings.confirm_close_terminal = false;
                let root = muxel_store::data_dir().unwrap().join("project");
                std::fs::create_dir_all(&root).unwrap();
                let project = app.workspace.add_project(Project::new("project", root));
                app.workspace.active_project = Some(project);
                project
            })
        });
        let (closed, _) = cx.update(|window, cx| focused_pane(&app, project, window, cx));
        app.update(cx, |app, cx| {
            app.hold_closes(vec![(closed, true)], None, cx)
                .expect("the pane is closing")
        });
        let (pane, view) = cx.update(|window, cx| focused_pane(&app, project, window, cx));
        cx.run_until_parked();
        let agent = view.read_with(cx, |view, _| view.session().clone());
        let fixture = Fixture {
            app,
            project,
            closed,
            pane,
            agent,
        };
        assert!(fixture.gets(cx, "x"), "the agent has the keyboard");
        run(&fixture, cx);
    });
}

/// 2026-01-02 08:00 UTC.
const DUE: i64 = 1_767_340_800;

fn question() -> WorktreeDispose {
    WorktreeDispose {
        project_id: Uuid::new_v4(),
        close_after: Vec::new(),
        close_rest: Vec::new(),
        wid: Uuid::new_v4(),
        name: "worktree".into(),
        color: 0,
        path: "worktree".into(),
        root: "project".into(),
        branch: "muxel/worktree".into(),
        changed: 1,
        unmerged: 0,
        base_label: "main".into(),
    }
}

impl Fixture {
    fn update<T>(
        &self,
        cx: &mut VisualTestContext,
        change: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>) -> T,
    ) -> T {
        let result = cx.update(|window, cx| {
            self.app.update(cx, |app, cx| {
                let result = change(app, window, cx);
                cx.notify();
                result
            })
        });
        cx.run_until_parked();
        result
    }

    /// Whether `keys` reach the agent.
    fn gets(&self, cx: &mut VisualTestContext, keys: &str) -> bool {
        let before = self.agent.input_rev();
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        self.agent.input_rev() != before
    }

    fn reminder(&self, key: &str) -> Ringing {
        Ringing {
            pid: self.project,
            id: format!("#{key}"),
            due: DUE,
            message: format!("{key} the seedlings"),
            agent: None,
        }
    }

    fn ringing(&self, cx: &VisualTestContext) -> usize {
        self.app.read_with(cx, |app, _| app.reminders.ringing.len())
    }

    fn rings(&self, cx: &mut VisualTestContext) {
        self.update(cx, |app, window, cx| {
            app.reminders.ringing = vec![self.reminder("water")];
            app.reminders.popup = true;
            app.reminders.raise_pending = true;
            app.poll_reminders(window, cx);
        });
    }

    /// As it comes up by itself. Only you open the shortcut list.
    fn comes_up(&self, cx: &mut VisualTestContext, shows: Shows) {
        match shows {
            Shows::Reminder => self.rings(cx),
            // Ctrl+Shift+/ on a US keyboard.
            Shows::List => {
                self.gets(cx, "ctrl-?");
            }
        }
        assert!(self.is_open(cx, shows), "{shows:?} isn't there");
    }

    /// It's there, and has the keyboard if it takes that.
    fn open(&self, cx: &mut VisualTestContext, shows: Shows) {
        self.comes_up(cx, shows);
        a_moment(cx);
    }

    fn is_open(&self, cx: &VisualTestContext, shows: Shows) -> bool {
        self.app.read_with(cx, |app, _| match shows {
            Shows::Reminder => app.reminders.popup,
            Shows::List => app.show_keys,
        })
    }

    /// Show one of the two that don't take the keyboard: the list of closing terminals or
    /// the question about a worktree. The terminal in the list isn't closed until you say so, and
    /// Close is one of its buttons.
    fn shows_another(&self, cx: &mut VisualTestContext, closing: bool) {
        self.update(cx, |app, _, _| {
            if closing {
                app.show_close_list = true;
                app.close_groups[0].needs_decision = true;
            } else {
                app.pending_worktree_dispose.push_back(question());
            }
        });
    }

    /// Whether the list of closing terminals is open, for which of them it still asks, and how many
    /// questions there are about a worktree.
    fn unanswered(&self, cx: &VisualTestContext) -> (bool, Vec<bool>, usize) {
        self.app.read_with(cx, |app, _| {
            let asks = app.close_groups.iter().map(|group| group.needs_decision);
            let questions = app.pending_worktree_dispose.len();
            (app.show_close_list, asks.collect(), questions)
        })
    }

    /// Another agent beside this one, which still has the keyboard.
    fn beside(&self, cx: &mut VisualTestContext) -> Fixture {
        let (pane, view) =
            cx.update(|window, cx| focused_pane(&self.app, self.project, window, cx));
        self.update(cx, |app, window, cx| {
            let project = app.workspace.project_mut(self.project).unwrap();
            let mut layout = Some(PaneNode::leaf(self.pane));
            let beside = SplitDirection::Horizontal;
            muxel_core::split(&mut layout, self.pane, beside, pane);
            project.layout = layout;
            app.focus_instance(self.pane, window, cx);
        });
        assert!(self.gets(cx, "x"), "it has no keyboard");
        Fixture {
            app: self.app.clone(),
            agent: view.read_with(cx, |view, _| view.session().clone()),
            pane,
            ..*self
        }
    }

    /// Put the keyboard on the first button of the toolbar.
    fn to_the_toolbar(&self, cx: &mut VisualTestContext) {
        self.update(cx, |app, window, cx| window.focus(&app.focus_handle, cx));
        self.gets(cx, "tab");
        let focus = self.app.read_with(cx, |app, _| app.focus_handle.clone());
        assert_ne!(focused(cx), Some(focus), "no button has it");
    }
}

fn focused(cx: &mut VisualTestContext) -> Option<FocusHandle> {
    cx.update(|window, cx| window.focused(cx))
}

/// Longer than a dialog that came up by itself waits for you to stop typing.
fn a_moment(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(800));
    cx.run_until_parked();
}

/// The same after you typed in the agent. It notes that by the real clock, which stands still
/// here, so what is left of the pause then is all of it.
fn you_stop(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        a_moment(cx);
    }
}

/// Press `key` and let it go, as a button needs it.
fn press(cx: &mut VisualTestContext, key: &str) {
    key_down(cx, key, false);
    let keystroke = Keystroke::parse_with_os(key, cx.read(|cx| cx.platform_info().os)).unwrap();
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
}

/// `again`: it's still down, and Windows sends it once more.
fn key_down(cx: &mut VisualTestContext, key: &str, again: bool) {
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse_with_os(key, cx.read(|cx| cx.platform_info().os)).unwrap(),
        is_held: again,
        prefer_character_input: false,
    });
    cx.run_until_parked();
}

/// Nor does muxel take what it leaves to a terminal: Ctrl+P would open its palette, with
/// the keyboard on nothing.
#[test]
fn what_you_type_stays_out_of_the_agent_behind() {
    with_an_agent(|fixture, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("copied".into()));
        for shows in ALL {
            fixture.open(cx, shows);
            for key in ["x", "tab", "shift-tab", "ctrl-p", "ctrl-s", "ctrl-v"] {
                assert!(!fixture.gets(cx, key), "{shows:?}: {key} reached the agent");
                assert!(fixture.is_open(cx, shows), "{shows:?}: {key} closed it");
            }
            for key in ["ctrl-shift-v", "shift-insert"] {
                assert!(!fixture.gets(cx, key), "{shows:?}: {key} pasted");
            }
            fixture.app.read_with(cx, |app, _| {
                assert!(!app.show_search_palette, "{shows:?}");
                assert!(!app.is_closing(fixture.pane), "{shows:?}: the agent went");
            });
            a_moment(cx);
            assert!(!fixture.gets(cx, "escape"), "{shows:?}");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            for key in ["x", "tab", "shift-tab", "ctrl-shift-v"] {
                assert!(fixture.gets(cx, key), "{shows:?}: {key} is still kept");
            }
        }
    });
}

/// Undo has only a few seconds, and then the closed terminal and its worktree are gone.
#[test]
fn undo_works_with_any_of_them_in_front() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, shows);
            cx.simulate_keystrokes("ctrl-alt-z");
            cx.run_until_parked();
            let closing = fixture
                .app
                .read_with(cx, |app, _| app.is_closing(fixture.closed));
            assert!(!closing, "{shows:?}: Undo did nothing");
        });
    }
    // Nor does a reminder that just came up keep it.
    with_an_agent(|fixture, cx| {
        fixture.rings(cx);
        cx.simulate_keystrokes("ctrl-alt-z");
        cx.run_until_parked();
        let closing = fixture
            .app
            .read_with(cx, |app, _| app.is_closing(fixture.closed));
        assert!(!closing, "Undo did nothing");
    });
}

#[test]
fn tab_goes_round_the_buttons_of_the_reminder() {
    for key in ["enter", "space"] {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, Shows::Reminder);
            let mut round = Vec::new();
            loop {
                press(cx, "tab");
                let on = focused(cx).unwrap();
                if round.first() == Some(&on) {
                    break;
                }
                assert!(!round.contains(&on), "it left out the first one");
                round.push(on);
            }
            assert!(round.len() > 1, "{}", round.len());
            for on in round.iter().rev() {
                press(cx, "shift-tab");
                assert_eq!(focused(cx).as_ref(), Some(on), "back");
            }
            // All of them were its own: the last one closes it.
            press(cx, "shift-tab");
            press(cx, key);
            assert!(!fixture.is_open(cx, Shows::Reminder), "{key} did nothing");
            assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
        });
    }
}

/// Dismiss deletes the line in the project's file, and nothing brings it back. The popup
/// comes up by itself, so that button is only for the mouse, whatever you press there and
/// however long you waited before.
#[test]
fn no_key_dismisses_a_reminder() {
    with_an_agent(|fixture, cx| {
        let root = fixture.app.read_with(cx, |app, _| {
            app.workspace
                .project(fixture.project)
                .unwrap()
                .root_path
                .clone()
        });
        let file = root.join(MEMORY_DIR).join(REMINDERS_FILE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let both = ["water", "turn"];
        // Both are due, and you open the popup, so no key is too early for it.
        let open = |cx: &mut VisualTestContext| {
            let lines = both
                .map(|key| format!("- 2026-01-02 08:00 +0000 | {key} the seedlings | #{key}\n"));
            std::fs::write(&file, lines.concat()).unwrap();
            fixture.update(cx, |app, _, cx| {
                app.close_reminder_popup(cx);
                app.reminders.ringing = both.map(|key| fixture.reminder(key)).into();
            });
            fixture.update(cx, |app, _, cx| app.open_reminder_popup(cx));
        };
        let left = || {
            let text = std::fs::read_to_string(&file).unwrap();
            both.map(|key| text.contains(&format!("{key} the seedlings")))
        };
        // Three times to snooze for each of them, and Later. Once more round and a bit.
        for (steps, way) in (0..=8).flat_map(|steps| [(steps, "tab"), (steps, "shift-tab")]) {
            let arrows = "left right up down enter space";
            for keys in ["enter", "space", arrows] {
                open(cx);
                for key in std::iter::repeat_n(way, steps).chain(keys.split(' ')) {
                    press(cx, key);
                    assert_eq!(left(), [true; 2], "{steps} × {way}, {keys}: {key}");
                }
                let answered = fixture.ringing(cx) < 2 || !fixture.is_open(cx, Shows::Reminder);
                assert_eq!(answered, steps > 0, "{steps} × {way}, {keys}");
            }
        }
        // Dismiss is outside the tab order. A right click must not focus it either.
        for button in ["reminder-dismiss-pop-0", "reminder-dismiss-all"] {
            open(cx);
            let before = focused(cx);
            let at = cx.debug_bounds(button).expect("a button").center();
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
            cx.run_until_parked();
            assert_eq!(focused(cx), before, "{button} took the keyboard");
            for key in ["enter", "space"] {
                press(cx, key);
                assert_eq!(left(), [true; 2], "{key} on {button}");
            }
        }
        // With the mouse it goes, and the next one moves up to where that was.
        open(cx);
        let dismiss = cx.debug_bounds("reminder-dismiss-pop-0").expect("a button");
        cx.simulate_click(dismiss.center(), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(left(), [false, true], "the click missed");
        assert_eq!(fixture.ringing(cx), 1);
        for key in ["enter", "space", "enter", "space"] {
            press(cx, key);
            assert_eq!(left(), [false, true], "{key} after the click");
            assert_eq!(fixture.ringing(cx), 1, "{key} after the click");
        }
        assert!(fixture.is_open(cx, Shows::Reminder));
        open(cx);
        let all = cx.debug_bounds("reminder-dismiss-all").expect("a button");
        cx.simulate_click(all.center(), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(left(), [false; 2], "the click on Dismiss all missed");
    });
}

/// A button that has the keyboard keeps it, so Tab goes on from there.
#[test]
fn the_keyboard_gets_into_the_reminder_from_the_toolbar() {
    for keys in [&["shift-tab"][..], &["shift-tab", "tab", "shift-tab"]] {
        with_an_agent(|fixture, cx| {
            fixture.to_the_toolbar(cx);
            fixture.open(cx, Shows::Reminder);
            // The first button of the window, and the last one is the reminder's.
            for key in keys {
                press(cx, key);
            }
            press(cx, "enter");
            assert!(!fixture.is_open(cx, Shows::Reminder), "{keys:?}");
        });
    }
}

/// Alt+F4 closes the window and Alt+Space opens its menu, unless muxel says that it used
/// the key.
#[test]
fn the_windows_own_keys_still_work() {
    for shows in ALL {
        for toolbar in [false, true] {
            with_an_agent(|fixture, cx| {
                if toolbar {
                    fixture.to_the_toolbar(cx);
                }
                fixture.open(cx, shows);
                for key in ["alt-f4", "alt-space"] {
                    let stroke = Keystroke::parse(key).unwrap();
                    let used = cx.update(|window, cx| window.dispatch_keystroke(stroke, cx));
                    assert!(!used, "{shows:?}, toolbar {toolbar}: {key}");
                }
                cx.simulate_keystrokes("f11");
                cx.run_until_parked();
                let full = cx.update(|window, _| window.is_fullscreen());
                assert!(full, "{shows:?}, toolbar {toolbar}: F11 did nothing");
            });
        }
    }
}

/// A row that waits for its new shortcut in the window that Settings has of its own gets
/// it, whatever is open in the main window.
#[test]
fn settings_in_its_own_window_records_a_shortcut_meanwhile() {
    with_an_agent(|fixture, cx| {
        fixture.update(cx, |app, _, cx| {
            app.settings.settings_floating = true;
            app.show_settings = true;
            app.float_settings(cx);
        });
        let settings = fixture
            .app
            .read_with(cx, |app, _| app.settings_window)
            .expect("Settings has its own window");
        fixture.open(cx, Shows::List);
        let mut there = VisualTestContext::from_window(settings.into(), cx);
        for (key, bound) in [("ctrl-alt-i", "ctrl-alt-i"), ("escape", "ctrl-alt-i")] {
            fixture.app.update(&mut there, |app, cx| {
                app.start_key_recording("ToggleSidebar".into(), cx)
            });
            there.simulate_keystrokes(key);
            there.run_until_parked();
            fixture.app.read_with(&there, |app, _| {
                assert_eq!(app.effective_keystroke("ToggleSidebar"), bound, "{key}");
                assert_eq!(app.settings_ui.kb_recording, None, "{key} did nothing");
                assert!(app.show_keys, "{key} closed the list");
            });
        }
    });
}

#[test]
fn a_dictation_can_be_stopped_beside_the_shortcut_list() {
    with_an_agent(|fixture, cx| {
        let off = fixture.update(cx, |app, _, _| {
            record(app, false);
            app.stt_recording.as_ref().unwrap().0.off()
        });
        fixture.open(cx, Shows::List);
        let stop = cx.debug_bounds("dictation-stop").expect("its Stop button");
        cx.simulate_click(stop.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(off.load(Ordering::Relaxed), "the microphone is still on");
    });
}

/// A reminder can bring muxel forward over another program. What is typed on there goes
/// nowhere, an Escape in the middle of it included.
#[test]
fn a_reminder_takes_what_was_meant_for_another_program() {
    with_an_agent(|fixture, cx| {
        // It comes up while another program is in front.
        let rings = |cx: &mut VisualTestContext| {
            cx.deactivate_window();
            fixture.rings(cx);
            assert!(cx.update(|window, _| window.is_window_active()));
        };
        // Press `keys`, one every `gap` milliseconds, and say whether it's still there.
        let stays_after = |cx: &mut VisualTestContext, keys: &str, gap: u64| {
            for key in keys.split(' ') {
                cx.executor().advance_clock(Duration::from_millis(gap));
                assert!(!fixture.gets(cx, key), "{key} reached the agent");
            }
            fixture.is_open(cx, Shows::Reminder)
        };
        // Typing on in vim: a word, Escape twice, and `:wq`.
        rings(cx);
        assert!(stays_after(
            cx,
            "h i escape escape : w q enter tab enter",
            400
        ));
        // Shift is down early, for the colon. That isn't Escape, however long they wait.
        assert!(stays_after(cx, "x shift-escape : w q enter", 400));
        assert!(stays_after(cx, "shift-escape", 800));
        assert!(!stays_after(cx, "escape", 800));

        // Somebody who wants it gone presses Escape until it works.
        rings(cx);
        assert!(stays_after(cx, "escape escape", 300));
        assert!(!stays_after(cx, "escape", 300));
        assert!(fixture.gets(cx, "x"), "the agent has the keyboard again");

        // Once they stopped, nobody waits between Tab and Enter.
        fixture.open(cx, Shows::Reminder);
        press(cx, "shift-tab");
        press(cx, "enter");
        assert!(!fixture.is_open(cx, Shows::Reminder));
    });
}

/// You look something up in another program and come back. You know that it's there.
#[test]
fn a_dialog_answers_at_once_when_you_come_back_to_it() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, shows);
            cx.deactivate_window();
            a_moment(cx);
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            assert!(!fixture.gets(cx, "x"), "{shows:?}: the agent got it");
            a_moment(cx);
            cx.deactivate_window();
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            assert!(!fixture.gets(cx, "escape"), "{shows:?}");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            assert!(fixture.gets(cx, "x"), "{shows:?}: the agent has none");
        });
    }
}

/// A key that comes too early does nothing. If a button kept the keyboard meanwhile, you'd
/// press that one next, and not the one you were on the way to.
#[test]
fn no_button_stays_chosen_while_a_key_is_too_early() {
    with_an_agent(|fixture, cx| {
        let chosen = |cx: &mut VisualTestContext| {
            press(cx, "tab");
            press(cx, "tab");
        };
        fixture.open(cx, Shows::Reminder);
        // Another one is due while you're in another program, and brings muxel forward.
        chosen(cx);
        cx.deactivate_window();
        fixture.rings(cx);
        press(cx, "shift-tab");
        assert!(fixture.is_open(cx, Shows::Reminder));
        a_moment(cx);
        press(cx, "enter");
        assert_eq!(
            fixture.ringing(cx),
            1,
            "Shift+Tab was lost, and Enter wasn't"
        );
        // You type on.
        chosen(cx);
        press(cx, "x");
        press(cx, "shift-tab");
        a_moment(cx);
        press(cx, "enter");
        assert_eq!(fixture.ringing(cx), 1, "Enter after typing on");
        chosen(cx);
        press(cx, "enter");
        assert_eq!(fixture.ringing(cx), 0, "Enter did nothing");
    });
}

/// The question about a worktree can delete it, and the list of closing terminals can end a
/// program. Either can come up over the shortcut list, which has the keyboard, and Tab must
/// not get from there to their buttons. You're in the agent again, as without the list.
#[test]
fn what_covers_the_shortcut_list_gets_none_of_its_keys() {
    for closing in [false, true] {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, Shows::List);
            fixture.shows_another(cx, closing);
            let before = fixture.unanswered(cx);
            for key in ["tab", "tab", "enter", "shift-tab", "space", "escape"] {
                let agent = fixture.agent.input_rev();
                press(cx, key);
                assert_eq!(fixture.agent.input_rev(), agent, "{closing}: {key}");
                assert_eq!(fixture.unanswered(cx), before, "{closing}: {key}");
            }
            a_moment(cx);
            for key in ["tab", "tab", "enter", "escape"] {
                assert!(fixture.gets(cx, key), "{closing}: {key} is lost");
                assert_eq!(fixture.unanswered(cx), before, "{closing}: {key}");
            }
            assert!(fixture.is_open(cx, Shows::List), "{closing}");
            // It's gone, and the list is in front again once you've stopped.
            fixture.update(cx, |app, _, _| {
                app.show_close_list = false;
                app.pending_worktree_dispose.clear();
            });
            assert!(fixture.gets(cx, "x"), "{closing}: x is lost");
            you_stop(cx);
            assert!(
                !fixture.gets(cx, "x"),
                "{closing}: the list has no keyboard"
            );
            fixture.gets(cx, "escape");
            assert!(!fixture.is_open(cx, Shows::List), "{closing}");
            assert!(fixture.gets(cx, "x"), "{closing}: the agent has none");
        });
    }
}

/// A confirm can be in front just as the agent is to have its keyboard back. It has it once
/// that is gone, and Tab gets from nowhere to the buttons of what is open.
#[test]
fn the_agent_has_its_keyboard_back_after_a_confirm() {
    for closing in [false, true] {
        with_an_agent(|fixture, cx| {
            let root = fixture.app.read_with(cx, |app, _| app.focus_handle.clone());
            fixture.open(cx, Shows::List);
            fixture.update(cx, |app, _, cx| {
                let action = ConfirmAction::DeleteProject(fixture.project);
                app.request_confirm("Remove project?", "", "Remove", action, cx);
            });
            fixture.shows_another(cx, closing);
            let before = fixture.unanswered(cx);
            you_stop(cx);
            assert_ne!(focused(cx).as_ref(), Some(&root), "{closing}: under it");
            assert!(!fixture.gets(cx, "escape"), "{closing}: the agent got it");
            assert!(fixture.app.read_with(cx, |app, _| app.confirm.is_none()));
            for key in ["shift-tab", "shift-tab", "enter", "tab", "x"] {
                assert!(fixture.gets(cx, key), "{closing}: {key} is lost");
                assert_eq!(fixture.unanswered(cx), before, "{closing}: {key}");
            }
        });
    }
}

/// The palette opens behind the reminder, from one of its buttons. That is gone when the palette
/// gives the keyboard back, and so is the reminder. A question can have come up meanwhile.
fn the_palette_closes_after_the_reminder(
    fixture: &Fixture,
    cx: &mut VisualTestContext,
    closing: Option<bool>,
) {
    // The alarm in the title bar.
    fixture.update(cx, |app, _, cx| app.open_reminder_popup(cx));
    let itself = focused(cx);
    press(cx, "tab");
    assert_ne!(focused(cx), itself, "no button has it");
    fixture.gets(cx, "ctrl-shift-p");
    let palette = |app: &MuxelApp, _: &_| app.show_search_palette;
    assert!(fixture.app.read_with(cx, palette), "it isn't open");
    let field = focused(cx);
    let later = cx.debug_bounds("reminder-later").expect("a button");
    cx.simulate_click(later.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(!fixture.is_open(cx, Shows::Reminder), "the click missed");
    assert_eq!(focused(cx), field, "the palette has it no more");
    if let Some(closing) = closing {
        fixture.shows_another(cx, closing);
    }
    fixture.gets(cx, "escape");
    assert!(!fixture.app.read_with(cx, palette), "it's still open");
}

const NOTHING_OR_ANOTHER: [Option<bool>; 3] = [None, Some(false), Some(true)];

#[test]
fn the_agent_has_the_keyboard_after_the_reminder_and_the_palette() {
    for closing in NOTHING_OR_ANOTHER {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, Shows::Reminder);
            fixture.gets(cx, "escape");
            the_palette_closes_after_the_reminder(fixture, cx, closing);
            let before = fixture.unanswered(cx);
            for key in ["shift-tab", "shift-tab", "enter", "tab"] {
                let agent = fixture.agent.input_rev();
                press(cx, key);
                let now = fixture.agent.input_rev();
                assert_ne!(now, agent, "{closing:?}: {key} is lost");
                assert_eq!(fixture.unanswered(cx), before, "{closing:?}: {key}");
            }
            assert!(fixture.gets(cx, "x"), "{closing:?}: x is lost");
        });
    }
}

/// You clicked on the toolbar before, so muxel picks no agent either.
#[test]
fn nobody_has_the_keyboard_after_the_reminder_and_the_palette() {
    for closing in NOTHING_OR_ANOTHER {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, Shows::Reminder);
            fixture.gets(cx, "escape");
            fixture.update(cx, |app, window, cx| app.deselect_pane(window, cx));
            the_palette_closes_after_the_reminder(fixture, cx, closing);
            assert!(!fixture.gets(cx, "x"), "{closing:?}: the agent got x");
            let (agent, before) = (fixture.agent.input_rev(), fixture.unanswered(cx));
            press(cx, "enter");
            let now = fixture.agent.input_rev();
            assert_eq!(now, agent, "{closing:?}: the agent got Enter");
            assert_eq!(fixture.unanswered(cx), before, "{closing:?}: Enter");
            assert!(
                !fixture.gets(cx, "ctrl-p"),
                "{closing:?}: the agent got Ctrl+P"
            );
            let palette = fixture.app.read_with(cx, |app, _| app.show_search_palette);
            assert!(palette, "{closing:?}: Ctrl+P did nothing");
        });
    }
}

/// You closed the only terminal, so nothing of yours is left to protect, and Tab goes to the
/// buttons of the window as ever.
#[test]
fn tab_works_after_you_closed_the_last_terminal_behind_the_list() {
    for key in ["tab", "shift-tab"] {
        with_an_agent(|fixture, cx| {
            let root = fixture.app.read_with(cx, |app, _| app.focus_handle.clone());
            fixture.open(cx, Shows::List);
            press(cx, "ctrl-shift-w");
            let gone = |app: &MuxelApp, _: &_| app.has_gone(fixture.pane);
            assert!(fixture.app.read_with(cx, gone), "it's still there");
            press(cx, "ctrl-?");
            assert!(!fixture.is_open(cx, Shows::List));
            assert_eq!(focused(cx).as_ref(), Some(&root));
            press(cx, key);
            assert_ne!(focused(cx).as_ref(), Some(&root), "{key} is lost");
        });
    }
}

/// Nobody gets what you type after an agent ended by itself, until you pick one. You can do
/// that with the list still there, or after it.
#[test]
fn the_agent_you_pick_after_one_ended_behind_the_list_has_the_keyboard() {
    for meanwhile in [false, true] {
        with_an_agent(|fixture, cx| {
            let other = fixture.beside(cx);
            fixture.open(cx, Shows::List);
            fixture.update(cx, |app, _, cx| app.close_instance(fixture.pane, cx));
            // Next pane.
            if meanwhile {
                assert!(!other.gets(cx, "ctrl-}"));
                assert!(!other.gets(cx, "x"), "it got the key under the list");
            }
            assert!(!other.gets(cx, "escape"), "{meanwhile}: it got Escape");
            assert!(!fixture.is_open(cx, Shows::List), "{meanwhile}");
            if !meanwhile {
                assert!(!other.gets(cx, "x"), "nobody picked it");
                assert!(!other.gets(cx, "ctrl-}"));
            }
            assert!(other.gets(cx, "x"), "{meanwhile}: it has no keyboard");
        });
    }
}

/// The palette has the keyboard as the list goes, so the list can't give it back. You `go`
/// elsewhere, and what comes later isn't about the list any more.
fn the_list_is_forgotten_after(
    go: impl FnOnce(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>),
) {
    with_an_agent(|fixture, cx| {
        let root = fixture.app.read_with(cx, |app, _| app.focus_handle.clone());
        for key in ["ctrl-?", "ctrl-shift-p", "ctrl-?"] {
            fixture.gets(cx, key);
        }
        assert!(!fixture.is_open(cx, Shows::List));
        fixture.update(cx, |app, window, cx| go(app, fixture.pane, window, cx));
        fixture.update(cx, |app, window, cx| {
            app.focus_root(app.focus_handle.clone(), window, cx)
        });
        assert_eq!(focused(cx).as_ref(), Some(&root));
        assert!(!fixture.gets(cx, "x"), "the agent got it");
    });
}

#[test]
fn a_pane_you_go_to_ends_what_the_list_has_to_give_back() {
    the_list_is_forgotten_after(|app, pane, window, cx| app.focus_instance(pane, window, cx));
}

/// gpui puts the keyboard on the window itself when you click on something that takes none.
#[test]
fn a_click_on_nothing_ends_what_the_list_has_to_give_back() {
    the_list_is_forgotten_after(|app, _, window, cx| window.focus(&app.focus_handle, cx));
}

/// The agent you type in can end by itself while the dialog is there. You can still be in the
/// middle of its line, so no other one gets the rest, also when you click the dialog away. If
/// you closed it, you go on in the next one.
#[test]
fn a_click_beside_the_dialog_picks_no_other_agent() {
    for shows in ALL {
        for by_you in [false, true] {
            with_an_agent(|fixture, cx| {
                let other = fixture.beside(cx);
                fixture.open(cx, shows);
                if by_you {
                    press(cx, "ctrl-shift-w");
                } else {
                    fixture.update(cx, |app, _, cx| app.close_instance(fixture.pane, cx));
                }
                let gone = |app: &MuxelApp, _: &_| app.has_gone(fixture.pane);
                assert!(fixture.app.read_with(cx, gone), "{shows:?}, {by_you}");
                cx.simulate_click(point(px(8.0), px(200.0)), Modifiers::default());
                cx.run_until_parked();
                assert!(!fixture.is_open(cx, shows), "{shows:?}: the click missed");
                for key in ["x", "tab"] {
                    assert_eq!(other.gets(cx, key), by_you, "{shows:?}, {by_you}: {key}");
                }
            });
        }
    }
}

/// The Dashboard is in place of the agent, so Ctrl+P is muxel's. It still is after the dialog,
/// and the agent has the keyboard once it's back.
#[test]
fn shortcuts_work_on_the_dashboard_after_the_dialog() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, shows);
            fixture.update(cx, |app, _, _| app.main_view = MainView::Dashboard);
            fixture.gets(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            fixture.gets(cx, "ctrl-p");
            let palette = |app: &MuxelApp, _: &_| app.show_search_palette;
            assert!(
                fixture.app.read_with(cx, palette),
                "{shows:?}: Ctrl+P did nothing"
            );
            fixture.gets(cx, "escape");
            fixture.update(cx, |app, _, _| app.main_view = MainView::Panes);
            assert!(fixture.gets(cx, "x"), "{shows:?}: it has no keyboard");
        });
    }
}

/// You type in the agent beside the question. A reminder comes up over it, and goes. Tab
/// is for the agent again, and not for the buttons of the question.
#[test]
fn a_reminder_over_a_question_gives_the_agent_its_keyboard_back() {
    for closing in [false, true] {
        with_an_agent(|fixture, cx| {
            fixture.shows_another(cx, closing);
            let before = fixture.unanswered(cx);
            assert!(
                fixture.gets(cx, "x"),
                "{closing}: the agent has no keyboard"
            );
            fixture.comes_up(cx, Shows::Reminder);
            you_stop(cx);
            assert!(!fixture.gets(cx, "escape"), "{closing}: the agent got it");
            assert!(!fixture.is_open(cx, Shows::Reminder), "{closing}");
            for key in ["tab", "tab", "enter", "x"] {
                assert!(fixture.gets(cx, key), "{closing}: {key} is lost");
                assert_eq!(fixture.unanswered(cx), before, "{closing}: {key}");
            }
        });
    }
}

/// It can be cancelled elsewhere just before you press one of its buttons. The agent has the
/// keyboard back once you've stopped, so it doesn't get that Enter.
#[test]
fn a_reminder_cancelled_elsewhere_gives_the_keyboard_back_after_a_pause() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::Reminder);
        press(cx, "tab");
        // The project's file doesn't have it any more.
        fixture.update(cx, |app, _, cx| {
            app.reload_reminders(vec![fixture.project], cx)
        });
        assert_eq!(fixture.ringing(cx), 0);
        assert!(!fixture.is_open(cx, Shows::Reminder));
        assert!(!fixture.gets(cx, "enter i tab"), "the agent got it");
        a_moment(cx);
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// It can't take the keyboard from the dialog, and has it once that is gone.
#[test]
fn a_pane_that_starts_behind_the_dialog_has_the_keyboard_after_it() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, shows);
            let (_, view) =
                cx.update(|window, cx| focused_pane(&fixture.app, fixture.project, window, cx));
            cx.run_until_parked();
            let new = Fixture {
                app: fixture.app.clone(),
                agent: view.read_with(cx, |view, _| view.session().clone()),
                ..*fixture
            };
            assert!(!new.gets(cx, "x"), "{shows:?}: it got the key");
            a_moment(cx);
            new.gets(cx, "escape");
            assert!(!new.is_open(cx, shows), "{shows:?}");
            assert!(new.gets(cx, "x"), "{shows:?}: it has no keyboard");
        });
    }
}

/// The terminal it has the keyboard from can be gone by the time you close it, as when there's
/// no tmux on its host. Ctrl+P is muxel's then, and once it runs again you type on in it.
#[test]
fn shortcuts_work_after_the_dialog_when_the_terminal_didnt_start() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, shows);
            let view = fixture.update(cx, |app, _, cx| {
                let view = app.terminals[&fixture.pane].clone();
                app.refuse_terminal_launch(fixture.pane, "no tmux".into(), cx);
                view
            });
            press(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}");
            press(cx, "ctrl-p");
            let palette = |app: &MuxelApp, _: &_| app.show_search_palette;
            assert!(fixture.app.read_with(cx, palette), "{shows:?}: no palette");
            press(cx, "escape");
            assert!(!fixture.app.read_with(cx, palette), "{shows:?}");
            fixture.update(cx, |app, _, _| {
                app.failed_launches.remove(&fixture.pane);
                app.terminals.insert(fixture.pane, view);
            });
            assert!(fixture.gets(cx, "x"), "{shows:?}: it has no keyboard");
        });
    }
}

/// The dialogs only take the keyboard from a terminal. You go on in a text field.
#[test]
fn a_text_field_keeps_the_keyboard() {
    with_an_agent(|fixture, cx| {
        fixture.update(cx, |app, window, cx| app.toggle_broadcast(window, cx));
        cx.simulate_keystrokes("a");
        for (shows, key) in [(Shows::List, "b"), (Shows::Reminder, "c")] {
            fixture.open(cx, shows);
            assert!(!fixture.gets(cx, key));
        }
        fixture.app.read_with(cx, |app, cx| {
            assert_eq!(app.broadcast_input.read(cx).value().as_str(), "abc");
        });
        cx.simulate_click(point(px(8.0), px(200.0)), Modifiers::default());
        cx.run_until_parked();
        assert!(!fixture.is_open(cx, Shows::Reminder), "the click missed");
        assert!(!fixture.gets(cx, "d"), "the agent got it after a click");
        fixture.app.read_with(cx, |app, cx| {
            assert_eq!(app.broadcast_input.read(cx).value().as_str(), "abcd");
        });
    });
}

/// Escape is for the one in front. A confirm keeps all keys, as ever.
#[test]
fn escape_answers_one_at_a_time() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::List);
        fixture.open(cx, Shows::Reminder);
        fixture.update(cx, |app, _, cx| {
            let action = ConfirmAction::DeleteProject(fixture.project);
            app.request_confirm("Remove project?", "", "Remove", action, cx);
        });
        let open = |cx: &VisualTestContext| {
            let confirm = fixture.app.read_with(cx, |app, _| app.confirm.is_some());
            (confirm, ALL.map(|shows| fixture.is_open(cx, shows)))
        };
        assert_eq!(open(cx), (true, [true, true]));
        // The reminder is new in front then, so an Escape too many doesn't close it.
        for _ in 0..2 {
            assert!(!fixture.gets(cx, "escape"));
            assert_eq!(open(cx), (false, [true, true]));
        }
        a_moment(cx);
        assert!(!fixture.gets(cx, "escape"));
        assert_eq!(open(cx), (false, [false, true]));
        assert!(!fixture.gets(cx, "escape"));
        assert_eq!(open(cx), (false, [false, false]));
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// Beside it, a click closes the dialog too.
#[test]
fn a_click_beside_the_dialog_gives_the_keyboard_back() {
    for shows in ALL {
        for tabbed in [false, true] {
            with_an_agent(|fixture, cx| {
                fixture.open(cx, shows);
                if tabbed {
                    press(cx, "tab");
                }
                cx.simulate_click(point(px(8.0), px(200.0)), Modifiers::default());
                cx.run_until_parked();
                assert!(!fixture.is_open(cx, shows), "{shows:?}: the click missed");
                assert!(fixture.gets(cx, "x"), "{shows:?}, tabbed: {tabbed}");
            });
        }
    }
}

/// A button can go while the dialog stays: that reminder was cancelled elsewhere.
#[test]
fn the_dialog_keeps_the_keyboard_when_its_button_goes() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::Reminder);
        fixture.update(cx, |app, _, _| {
            app.reminders.ringing.push(fixture.reminder("turn"));
        });
        // The first button of the second one.
        for _ in 0..4 {
            press(cx, "tab");
        }
        fixture.update(cx, |app, _, _| app.reminders.ringing.pop());
        assert!(!fixture.gets(cx, "x enter"));
        assert_eq!(fixture.ringing(cx), 1);
        a_moment(cx);
        assert!(!fixture.gets(cx, "escape"));
        assert!(!fixture.is_open(cx, Shows::Reminder), "Escape did nothing");
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// The workspace selector hides the dialog and the agent for a while.
#[test]
fn the_agent_has_the_keyboard_after_the_workspace_selector() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::List);
        fixture.update(cx, |app, _, _| app.show_workspace_selector = true);
        fixture.update(cx, |app, _, _| app.show_workspace_selector = false);
        a_moment(cx);
        assert!(!fixture.gets(cx, "x"), "the list is back in front");
        a_moment(cx);
        fixture.gets(cx, "escape");
        assert!(!fixture.is_open(cx, Shows::List));
        assert!(fixture.gets(cx, "x"));
    });
}

/// You clicked on the toolbar, so that Ctrl+P is muxel's. It still is after the dialog.
#[test]
fn a_dialog_gives_no_agent_the_keyboard_that_none_had() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.update(cx, |app, window, cx| app.deselect_pane(window, cx));
            fixture.open(cx, shows);
            fixture.gets(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            assert!(!fixture.gets(cx, "x"), "{shows:?}: the agent got it");
            assert!(
                !fixture.gets(cx, "ctrl-p"),
                "{shows:?}: the agent got Ctrl+P"
            );
            let palette = fixture.app.read_with(cx, |app, _| app.show_search_palette);
            assert!(palette, "{shows:?}: Ctrl+P did nothing");
        });
    }
}

/// If nobody had the keyboard before the dialog, nobody has it after. That's over once the dialog
/// has given it back: a search in the terminal gives the agent the keyboard then, as ever.
#[test]
fn a_dialog_that_is_gone_keeps_the_keyboard_from_no_agent() {
    type Close = fn(&Fixture, &mut VisualTestContext);
    let closes: [(Shows, &str, Close); 7] = [
        (Shows::List, "Escape", |fixture, cx| {
            fixture.gets(cx, "escape");
        }),
        (Shows::Reminder, "Escape", |fixture, cx| {
            fixture.gets(cx, "escape");
        }),
        (Shows::Reminder, "Later", |_, cx| {
            press(cx, "tab");
            let later = cx.debug_bounds("reminder-later").expect("a button");
            cx.simulate_click(later.center(), Modifiers::default());
        }),
        (Shows::Reminder, "a click beside it", |_, cx| {
            cx.simulate_click(point(px(8.0), px(200.0)), Modifiers::default());
        }),
        (Shows::Reminder, "cancelled elsewhere", |fixture, cx| {
            fixture.update(cx, |app, _, cx| {
                app.reload_reminders(vec![fixture.project], cx)
            });
            a_moment(cx);
        }),
        // Something else has the keyboard as it goes, and gives it back later.
        (Shows::List, "behind the palette", |fixture, cx| {
            for key in ["ctrl-shift-p", "ctrl-?", "escape"] {
                fixture.gets(cx, key);
            }
        }),
        (Shows::List, "behind a search", |fixture, cx| {
            fixture.update(cx, |app, window, cx| app.open_term_search(window, cx));
            for key in ["ctrl-?", "escape"] {
                fixture.gets(cx, key);
            }
        }),
    ];
    for (shows, how, close) in closes {
        with_an_agent(|fixture, cx| {
            fixture.update(cx, |app, window, cx| app.deselect_pane(window, cx));
            fixture.open(cx, shows);
            close(fixture, cx);
            cx.run_until_parked();
            assert!(!fixture.is_open(cx, shows), "{shows:?}, {how}: still there");
            assert!(!fixture.gets(cx, "x"), "{shows:?}, {how}: the agent got it");
            fixture.update(cx, |app, window, cx| app.open_term_search(window, cx));
            assert!(!fixture.gets(cx, "escape"), "{shows:?}, {how}: no search");
            assert!(fixture.gets(cx, "x"), "{shows:?}, {how}: still nobody's");
        });
    }
}

/// You look up the palette's shortcut and try it. The list can be closed from there too.
#[test]
fn the_agent_has_the_keyboard_after_the_palette_and_the_shortcut_list() {
    for keys in [["escape", "ctrl-?"], ["ctrl-?", "escape"]] {
        with_an_agent(|fixture, cx| {
            for key in ["ctrl-?", "ctrl-shift-p"] {
                assert!(!fixture.gets(cx, key));
            }
            let open = |cx: &VisualTestContext| {
                let app = &fixture.app;
                app.read_with(cx, |app, _| (app.show_keys, app.show_search_palette))
            };
            assert_eq!(open(cx), (true, true));
            for key in keys {
                assert!(!fixture.gets(cx, key));
            }
            assert_eq!(open(cx), (false, false), "{keys:?}");
            assert!(fixture.gets(cx, "x"), "{keys:?}: it has no keyboard");
        });
    }
}

/// One that comes up by itself in the middle of a line. What you type goes on to the agent,
/// and not to a button you haven't seen.
#[test]
fn what_you_are_typing_goes_on_to_the_agent_until_you_stop() {
    with_an_agent(|fixture, cx| {
        // The last key was a while ago, and the next one is on its way.
        a_moment(cx);
        fixture.comes_up(cx, Shows::Reminder);
        for key in ["tab", "tab", "enter", "space", "escape", "x"] {
            cx.executor().advance_clock(Duration::from_millis(400));
            assert!(fixture.gets(cx, key), "{key} is lost");
        }
        assert!(fixture.is_open(cx, Shows::Reminder), "a key answered it");
        // Enter goes down, stays down, and comes again.
        cx.executor().advance_clock(Duration::from_millis(400));
        key_down(cx, "enter", false);
        for _ in 0..3 {
            let before = fixture.agent.input_rev();
            cx.executor().advance_clock(Duration::from_millis(400));
            key_down(cx, "enter", true);
            assert_ne!(fixture.agent.input_rev(), before);
        }
        you_stop(cx);
        assert!(!fixture.gets(cx, "x"), "it has no keyboard");
        a_moment(cx);
        fixture.gets(cx, "escape");
        assert!(!fixture.is_open(cx, Shows::Reminder), "Escape did nothing");
        assert!(fixture.gets(cx, "x"), "the agent has none");
    });
}

/// It came up a while ago, but you were in the palette. Back in the agent, you type on.
#[test]
fn a_reminder_that_came_up_over_the_palette_waits_for_a_pause_after_it() {
    with_an_agent(|fixture, cx| {
        fixture.gets(cx, "ctrl-shift-p");
        fixture.open(cx, Shows::Reminder);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let palette = |cx: &VisualTestContext| {
            let app = &fixture.app;
            app.read_with(cx, |app, _| app.show_search_palette)
        };
        assert!(!palette(cx), "Escape did nothing");
        for key in ["tab", "tab", "enter"] {
            assert!(fixture.gets(cx, key), "{key} is lost");
        }
        assert!(fixture.is_open(cx, Shows::Reminder), "it was answered");
        you_stop(cx);
        assert!(!fixture.gets(cx, "x"), "the reminder has no keyboard");
    });
}

/// No key says so while a word is written with an input method. Taking the keyboard would
/// drop it.
#[test]
fn a_word_being_written_with_an_input_method_isnt_lost() {
    with_an_agent(|fixture, cx| {
        let agent = &fixture.agent;
        let has_keyboard = |cx: &mut VisualTestContext| {
            let on = focused(cx);
            fixture.app.read_with(cx, |app, cx| {
                let view = app.terminals[&fixture.pane].read(cx);
                on == Some(gpui::Focusable::focus_handle(view, cx))
            })
        };
        fixture.rings(cx);
        agent.set_ime_preedit("nih".into(), None);
        for _ in 0..3 {
            a_moment(cx);
            assert!(agent.is_composing(), "the word is gone");
        }
        // It's done, and the next one begins.
        agent.set_ime_preedit(String::new(), None);
        agent.write_user_input("\u{4f60}\u{597d}".as_bytes());
        cx.executor().advance_clock(Duration::from_millis(400));
        cx.run_until_parked();
        assert!(has_keyboard(cx), "it was taken in between");
        for _ in 0..2 {
            a_moment(cx);
        }
        assert!(!has_keyboard(cx), "the reminder doesn't get it");
    });
}

/// You click into the reminder before the pause is over, so you've seen it.
#[test]
fn a_click_into_a_dialog_that_came_up_by_itself_gives_it_the_keyboard() {
    with_an_agent(|fixture, cx| {
        fixture.comes_up(cx, Shows::Reminder);
        let middle = cx.update(|window, _| {
            let size = window.viewport_size();
            point(size.width / 2., size.height / 2.)
        });
        cx.simulate_click(middle, Modifiers::default());
        cx.run_until_parked();
        assert!(fixture.is_open(cx, Shows::Reminder), "the click missed");
        assert!(!fixture.gets(cx, "x"), "the agent got it");
        fixture.gets(cx, "escape");
        assert!(!fixture.is_open(cx, Shows::Reminder), "Escape did nothing");
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// You opened it, so you know that it's there.
#[test]
fn a_dialog_you_opened_answers_at_once() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            if shows == Shows::Reminder {
                fixture.open(cx, shows);
                fixture.gets(cx, "escape");
                // The alarm in the title bar.
                fixture.update(cx, |app, _, cx| app.open_reminder_popup(cx));
            } else {
                fixture.comes_up(cx, shows);
            }
            assert!(fixture.is_open(cx, shows), "{shows:?}");
            assert!(!fixture.gets(cx, "x"), "{shows:?}: the agent got it");
            assert!(
                !fixture.gets(cx, "escape"),
                "{shows:?}: the agent got Escape"
            );
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            assert!(fixture.gets(cx, "x"), "{shows:?}: the agent has none");
        });
    }
}

/// Held down for something else, Escape comes again and again, also after the pause.
#[test]
fn an_escape_that_is_held_down_closes_nothing() {
    with_an_agent(|fixture, cx| {
        cx.deactivate_window();
        fixture.rings(cx);
        for _ in 0..5 {
            cx.executor().advance_clock(Duration::from_millis(400));
            let before = fixture.agent.input_rev();
            key_down(cx, "escape", true);
            assert!(fixture.is_open(cx, Shows::Reminder));
            assert_eq!(fixture.agent.input_rev(), before, "the agent got it");
        }
    });
}

/// A pane you pick with a shortcut while the dialog is there has the keyboard after it.
#[test]
fn a_pane_you_pick_meanwhile_has_the_keyboard_after_the_dialog() {
    with_an_agent(|fixture, cx| {
        let (other, _) =
            cx.update(|window, cx| focused_pane(&fixture.app, fixture.project, window, cx));
        fixture.update(cx, |app, window, cx| {
            let project = app.workspace.project_mut(fixture.project).unwrap();
            let mut layout = Some(PaneNode::leaf(fixture.pane));
            let beside = SplitDirection::Horizontal;
            muxel_core::split(&mut layout, fixture.pane, beside, other);
            project.layout = layout;
            app.focus_instance(other, window, cx);
        });
        fixture.open(cx, Shows::List);
        // Next pane.
        assert!(!fixture.gets(cx, "ctrl-}"));
        assert!(!fixture.gets(cx, "x"), "it got the key under the list");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(fixture.gets(cx, "x"), "it has no keyboard");
    });
}

/// The pane you typed in went by itself, and nobody gets what you type until you pick one.
/// The dialog's buttons work all the same, and after it, Tab still goes to none of the
/// toolbar's, which the next Enter would press.
#[test]
fn tab_works_in_the_dialog_after_a_pane_went_by_itself_and_not_after_that() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            let root = fixture.app.read_with(cx, |app, _| app.focus_handle.clone());
            fixture.update(cx, |app, _, cx| app.close_instance(fixture.pane, cx));
            assert_eq!(focused(cx).as_ref(), Some(&root), "{shows:?}");
            fixture.open(cx, shows);
            let itself = focused(cx);
            assert_ne!(itself.as_ref(), Some(&root), "{shows:?} has no keyboard");
            press(cx, "tab");
            // The list has no button.
            assert_eq!(focused(cx) == itself, shows == Shows::List, "{shows:?}");
            a_moment(cx);
            press(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            for key in ["tab", "shift-tab"] {
                press(cx, key);
                assert_eq!(
                    focused(cx).as_ref(),
                    Some(&root),
                    "{shows:?}: {key} after it"
                );
            }
        });
    }
}

/// A path on a remote host only opens once the host says that the file is there. A dialog
/// that came up after the click keeps the keyboard, and you go on in the agent after it.
#[test]
fn a_file_that_opens_late_leaves_the_dialog_the_keyboard() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            let (left, _) =
                cx.update(|window, cx| focused_pane(&fixture.app, fixture.project, window, cx));
            fixture.update(cx, |app, window, cx| {
                let project = app.workspace.project_mut(fixture.project).unwrap();
                let mut layout = Some(PaneNode::leaf(left));
                let beside = SplitDirection::Horizontal;
                muxel_core::split(&mut layout, left, beside, fixture.pane);
                project.layout = layout;
                app.focus_instance(fixture.pane, window, cx);
            });
            fixture.open(cx, shows);
            let dialog = focused(cx);
            fixture.update(cx, |app, window, cx| {
                let file = text_file(app, fixture.project, "late.txt");
                let link = muxel_terminal::OpenLink {
                    url: muxel_terminal::file_uri(&file),
                    pane: left,
                };
                app.on_open_link(&link, window, cx);
                assert_eq!(app.editors.len(), 1, "{shows:?}: the file isn't open");
            });
            assert!(
                focused(cx) == dialog,
                "{shows:?}: the file has the keyboard"
            );
            a_moment(cx);
            press(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            assert!(fixture.gets(cx, "x"), "{shows:?}: it has no keyboard");
        });
    }
}
