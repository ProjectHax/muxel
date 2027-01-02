//! What you dictate is for the agent you spoke to, or for another one you picked
//! while you spoke. If yours can't get the words, no other does. They wait in the
//! feed.

use super::super::popout_lifecycle_tests::with_visual_app;
use super::super::{NotifKind, OpenFocus, ResourceOrigin, install_keybindings};
use super::marked_pane_tests::open_run_task;
use super::{
    MuxelApp, OnTerminal, SttState, add_project, dock, focused, live_terminal, pop_out,
    side_by_side, text_file, to_front, two_terminals,
};
use crate::stt::Recording;
use gpui::{
    AnyWindowHandle, App, AppContext, ClickEvent, ClipboardItem, Context, Entity,
    EntityInputHandler, FocusHandle, KeyUpEvent, Keystroke, Modifiers, Pixels, PlatformInput,
    Point, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, Window, point, px,
};
use muxel_core::{
    KeyBindingCfg, PaneNode, Project, RemoteHost, RemoteLayout, RemoteOs, RemoteRef, Settings,
    SplitDirection, TerminalLaunchReason, remove, split,
};
use muxel_terminal::{CommandSpec, RemoteFileProbe, TerminalLaunch, TerminalSession, TerminalView};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

const SAID: &str = "pick up some milk";

/// Start a dictation that hears `recording`, without the microphone.
fn record(cx: &mut TestAppContext, app: &Entity<MuxelApp>, recording: Recording) {
    app.update(cx, |app, cx| begin(app, recording, cx));
    cx.run_until_parked();
}

fn begin(app: &mut MuxelApp, recording: Recording, cx: &mut Context<MuxelApp>) {
    let kind = super::super::pending_input::PendingKind::Dictation;
    let pending = app.pending_inputs.begin(kind, None).unwrap();
    app.keep_recording(recording, pending, cx);
    cx.notify();
}

/// Say [`SAID`] after the shortcut for a dictation, pressed in `window`. It brings the
/// main window to the front.
fn record_with_the_shortcut(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
) {
    cx.update_window(window, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.show_dictation(window, cx);
            begin(app, Recording::saying(SAID), cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    let front = app.read_with(cx, |app, _| app.window_in_front());
    assert_ne!(front, Some(window), "the main window didn't come forward");
}

/// Say [`SAID`] after a click on the microphone in `window`'s toolbar. There is no agent for
/// a moment, so that click fails before it opens the one of this computer.
fn start_with_the_button(cx: &mut TestAppContext, app: &Entity<MuxelApp>, window: AnyWindowHandle) {
    cx.update_window(window, |_, window, cx| {
        app.update(cx, |app, cx| {
            let agent = app.active_instance.take();
            app.click_dictation(&ClickEvent::default(), window, cx);
            assert!(matches!(app.stt_state, SttState::Error { .. }));
            app.active_instance = agent;
            begin(app, Recording::saying(SAID), cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
}

/// Dictate [`SAID`] in `window`. `speaking` happens before you stop, and
/// `transcribing` before the words are there.
fn dictate(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
    speaking: impl FnOnce(&mut TestAppContext),
    transcribing: impl FnOnce(&mut TestAppContext),
) {
    record(cx, app, Recording::saying(SAID));
    speaking(cx);
    cx.run_until_parked();
    stop(cx, app, window, transcribing);
}

/// Stop the dictation in `window`. `transcribing` happens before the words are there.
fn stop(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
    transcribing: impl FnOnce(&mut TestAppContext),
) {
    cx.update_window(window, |_, window, cx| {
        app.update(cx, |app, cx| app.toggle_speech(window, cx))
    })
    .unwrap();
    transcribing(cx);
    cx.run_until_parked();
}

/// Write an old message to all agents in `main`, and leave it open.
fn leave_a_message(cx: &mut TestAppContext, main: AnyWindowHandle) {
    to_front(cx, main);
    cx.simulate_keystrokes(main, "ctrl-shift-i");
    cx.simulate_input(main, "old");
}

/// Click into the message to all agents, beside where the recording lies over it.
fn click_into_the_message(cx: &mut TestAppContext, main: AnyWindowHandle) {
    let message = focused(cx, main);
    let mut visual = VisualTestContext::from_window(main, cx);
    let close = visual.debug_bounds("broadcast-close").unwrap();
    let field = close.center() - point(px(400.0), px(0.0));
    visual.simulate_click(field, Modifiers::none());
    assert_eq!(focused(cx, main), message, "that wasn't in it");
}

/// Write on in the message to all agents as a handwriting panel does. Or `compose` a word,
/// as you do in Japanese: that is there, but not written yet.
fn write_without_a_key(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    main: AnyWindowHandle,
    compose: bool,
) {
    let message = app.read_with(cx, |app, _| app.broadcast_input.clone());
    cx.update_window(main, |_, window, cx| {
        message.update(cx, |message, cx| {
            if compose {
                message.replace_and_mark_text_in_range(None, "に", None, window, cx)
            } else {
                message.replace_text_in_range(None, "er", window, cx)
            }
        })
    })
    .unwrap();
    cx.run_until_parked();
}

fn ask_to_quit(cx: &mut TestAppContext, app: &Entity<MuxelApp>) {
    app.update(cx, |app, cx| {
        app.show_quit_confirm = true;
        cx.notify();
    });
    cx.run_until_parked();
}

/// As the status tick closes a pane once its program has ended.
fn end(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    app.update(cx, |app, cx| {
        app.close_instance_inner(on.iid, "auto-close (exit)", cx)
    });
}

/// Let `app` run until `done`.
fn wait_until(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    done: impl Fn(&MuxelApp, &App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !app.read_with(cx, |app, cx| done(app, cx)) {
        assert!(Instant::now() < deadline, "it never got there");
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Wait until the shell in `on` shows [`SAID`], as it does with all it's given. If that was
/// `sent`, until it has answered and asks for more.
fn heard(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal, sent: bool) {
    let said: String = SAID.split_whitespace().collect();
    wait_until(cx, app, |app, cx| {
        let Some(view) = app.terminal_view(on.iid) else {
            return false;
        };
        // What is too long for a row goes on in the next one.
        let shown: String = view.read(cx).visible_text().split_whitespace().collect();
        let after = shown.rsplit_once(&said).map(|(_, after)| after);
        after.is_some_and(|after| !sent || after.contains('>'))
    });
}

/// Its program ends, and its pane stays to show why.
fn crash(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    app.update(cx, |app, _| app._status_timer = gpui::Task::ready(()));
    on.session.kill();
    wait_until(cx, app, |app, cx| app.terminals[&on.iid].read(cx).exited());
}

/// Its program ends, and starts again.
fn start_again(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    on.session.kill();
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            app._status_timer = gpui::Task::ready(());
            app.terminals.remove(&on.iid);
            app.spawn_terminal_deferred(on.iid, TerminalLaunchReason::Recovery, window, cx);
        })
    })
    .unwrap();
}

/// New Project on a folder where another machine works in the agent `on`.
fn open_its_folder(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            let beside = app.workspace.project_mut(on.pid).unwrap();
            let folder = beside.root_path.join("saved");
            remove(&mut beside.layout, on.iid);
            let mut saved = Project::new("saved", folder.clone());
            saved.layout = Some(PaneNode::leaf(on.iid));
            let saved = RemoteLayout::capture(&saved, &app.workspace, u64::MAX / 2);
            app.workspace.remove_instance_meta(on.iid);
            std::fs::create_dir_all(folder.join(".muxel")).unwrap();
            std::fs::write(folder.join(".muxel/workspace.json"), saved.to_json()).unwrap();
            app.use_tmux = true;
            app.create_project_at(folder, "saved".into(), window, cx);
            app.use_tmux = false;
        })
    })
    .unwrap();
    cx.run_until_parked();
}

/// Pick the agent `on`, as a click in its pane does.
fn pick(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| app.focus_instance(on.iid, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

/// Open a file beside `on`, and go on in it.
fn read_a_file(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            let path = Some(text_file(app, on.pid, "notes.txt"));
            let beside = ResourceOrigin::Pane(on.iid);
            app.open_editor_at(on.pid, path, beside, OpenFocus::Focus, window, cx)
        })
    })
    .unwrap()
    .expect("the file opens");
    cx.run_until_parked();
}

/// Click what is drawn as `name`.
fn click(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    let mut visual = VisualTestContext::from_window(window, cx);
    let drawn = visual.debug_bounds(name.to_string().leak());
    let drawn = drawn.unwrap_or_else(|| panic!("{name} isn't drawn"));
    visual.simulate_click(drawn.center(), Modifiers::none());
}

/// Click what is drawn as `name` for the newest entry in the feed.
fn click_in_feed(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
    name: &str,
) {
    let entry = app.read_with(cx, |app, _| app.notifications.last().map(|n| n.id));
    let entry = entry.expect("nothing in the feed").simple();
    click(cx, window, &format!("{name} {entry}"));
}

fn clipboard(cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| cx.read_from_clipboard())?.text()
}

#[test]
fn what_you_say_to_an_agent_that_ends_waits_in_the_feed() {
    for (only_one, speaking) in [(false, true), (false, false), (true, true)] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [other, yours] = side_by_side(cx, &app, main);
            app.update(cx, |app, cx| {
                app.settings.stt_autosubmit = true;
                let instance = app.workspace.instance_mut(yours.iid).unwrap();
                instance.custom_name = Some("Yours".into());
                if only_one {
                    app.close_instance(other.iid, cx);
                }
                cx.write_to_clipboard(ClipboardItem::new_string("mine".into()));
            });
            let before = other.session.input_rev();
            let ends = |cx: &mut TestAppContext| end(cx, &app, &yours);
            let nothing = |_: &mut TestAppContext| {};
            if speaking {
                dictate(cx, &app, main, ends, nothing);
            } else {
                dictate(cx, &app, main, nothing, ends);
            }
            assert_eq!(other.session.input_rev(), before, "another agent got them");

            app.read_with(cx, |app, cx| {
                let kept = app.notifications.last().expect("the words are gone");
                assert_eq!(kept.title, "Yours ended before your words got there");
                let elsewhere = app
                    .build_tray_model(cx)
                    .notifications
                    .into_iter()
                    .map(|n| n.label)
                    .chain(
                        app.dev_log
                            .iter()
                            .map(|e| format!("{} {}", e.title, e.detail)),
                    )
                    .find(|line| line.contains(SAID));
                assert_eq!(elsewhere, None);
            });
            click_in_feed(cx, &app, main, "notification");
            assert_eq!(clipboard(cx).as_deref(), Some("mine"));
            click_in_feed(cx, &app, main, "notification copy");
            assert_eq!(clipboard(cx).as_deref(), Some(SAID));
        });
    }
}

/// The sentence was begun for yours, whatever makes another one active since.
#[test]
fn what_you_say_to_an_agent_that_ended_is_for_no_other_one() {
    let mut got_them = Vec::new();
    for way in ["you closed a search", "you docked it"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [other, yours] = side_by_side(cx, &app, main);
            let popout = (way == "you docked it").then(|| pop_out(cx, &app, main, other.iid));
            to_front(cx, main);
            pick(cx, &app, &yours);
            let before = other.session.input_rev();
            let speaking = |cx: &mut TestAppContext| {
                if way == "you closed a search" {
                    cx.simulate_keystrokes(main, "ctrl-shift-f");
                }
                end(cx, &app, &yours);
                cx.run_until_parked();
                match popout {
                    Some(popout) => dock(cx, &app, main, popout, other.iid),
                    None => cx.simulate_keystrokes(main, "escape"),
                }
                let active = app.read_with(cx, |app, _| app.active_instance);
                assert_eq!(active, Some(other.iid), "{way}");
            };
            dictate(cx, &app, main, speaking, |_| {});
            if other.session.input_rev() != before {
                got_them.push(way);
            }
            let title = app.read_with(cx, |app, _| {
                app.notifications.last().map(|n| n.title.clone())
            });
            let title = title.unwrap_or_default();
            let ended = title.ends_with("ended before your words got there");
            assert!(ended || got_them.contains(&way), "{way}: {title:?}");
        });
    }
    assert!(got_them.is_empty(), "another agent got them: {got_them:?}");
}

#[test]
fn what_you_say_goes_to_the_agent_you_pick_while_you_speak() {
    for ended in [false, true] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [picked, yours] = side_by_side(cx, &app, main);
            let received = || [&picked, &yours].map(|on| on.session.input_rev());
            let before = received();
            let speaking = |cx: &mut TestAppContext| {
                if ended {
                    end(cx, &app, &yours);
                }
                pick(cx, &app, &picked);
            };
            dictate(cx, &app, main, speaking, |_| {});
            let after = received();
            assert_ne!(after[0], before[0], "the words went nowhere");
            assert_eq!(after[1], before[1], "the one you left got them");
            heard(cx, &app, &picked, false);
        });
    }
}

/// The first program that runs in its pane is the one you meant. A shell in the place
/// of one that can't start isn't, and until then the words are for nobody else.
#[test]
fn what_you_say_to_an_agent_that_still_starts_is_for_no_other_one() {
    let mut wrong = Vec::new();
    for (it, kept) in [
        ("runs when you stop", None),
        ("still starts", Some("Picked couldn't take your words")),
        (
            "waits for its host",
            Some("Picked couldn't take your words"),
        ),
        ("can't start", Some("Picked couldn't take your words")),
        (
            "has ended",
            Some("Picked ended before your words got there"),
        ),
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [picked, left] = side_by_side(cx, &app, main);
            app.update(cx, |app, _| {
                let instance = app.workspace.instance_mut(picked.iid).unwrap();
                instance.custom_name = Some("Picked".into());
                if it == "can't start" {
                    instance.program = Some("muxel-no-such-program.exe".into());
                }
            });
            let before = left.session.input_rev();
            let mut runs = None;
            let speaking = |cx: &mut TestAppContext| {
                match it {
                    "has ended" => crash(cx, &app, &picked),
                    "waits for its host" => {
                        picked.session.kill();
                        app.update(cx, |app, _| {
                            app._status_timer = gpui::Task::ready(());
                            app.terminals.remove(&picked.iid);
                        });
                    }
                    _ => start_again(cx, &app, &picked),
                }
                pick(cx, &app, &picked);
                let there = app.read_with(cx, |app, _| app.terminals.contains_key(&picked.iid));
                assert_eq!(there, it == "has ended");
                if ["runs when you stop", "can't start"].contains(&it) {
                    wait_until(cx, &app, |app, _| app.terminals.contains_key(&picked.iid));
                    app.read_with(cx, |app, cx| {
                        let view = app.terminals[&picked.iid].read(cx);
                        assert_eq!(view.launch_error().is_some(), it == "can't start");
                        runs = Some((view.session().input_rev(), view.session().clone()));
                    });
                }
            };
            dictate(cx, &app, main, speaking, |_| {});
            if left.session.input_rev() != before {
                wrong.push(format!("the one you left got them: it {it}"));
            }
            if let Some(kept) = kept {
                let title = app.read_with(cx, |app, _| {
                    app.notifications.last().map(|n| n.title.clone())
                });
                if title.as_deref() != Some(kept) {
                    wrong.push(format!("the feed says {title:?}: it {it}"));
                }
            } else {
                let (before, session) = runs.unwrap();
                assert_ne!(session.input_rev(), before, "the words went nowhere");
                heard(cx, &app, &picked, false);
            }
        });
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// You close it while the words are being transcribed, and bring it back. Nothing is
/// typed in it any more then, but it didn't end.
#[test]
fn what_you_say_to_an_agent_you_closed_and_brought_back_waits_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        app.update(cx, |app, _| {
            let instance = app.workspace.instance_mut(yours.iid).unwrap();
            instance.custom_name = Some("Yours".into());
        });
        let transcribing = |cx: &mut TestAppContext| {
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.request_close_instance(yours.iid, cx);
                    assert!(app.is_closing(yours.iid));
                    app.undo_latest_close(window, cx);
                    assert!(!app.is_closing(yours.iid));
                })
            })
            .unwrap();
        };
        dictate(cx, &app, main, |_| {}, transcribing);
        let title = app.read_with(cx, |app, _| {
            app.notifications.last().map(|n| n.title.clone())
        });
        assert_eq!(title.as_deref(), Some("Yours couldn't take your words"));
    });
}

/// The bar lies over the pane beside yours, and its button picks nothing there.
#[test]
fn closing_a_bar_with_the_mouse_picks_no_other_agent() {
    for (bar, close) in [
        ("search", "terminal-search-close"),
        ("broadcast", "broadcast-close"),
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [yours, below] = side_by_side(cx, &app, main);
            pick(cx, &app, &yours);
            let received = || [&yours, &below].map(|on| on.session.input_rev());
            let before = received();
            let speaking = |cx: &mut TestAppContext| {
                cx.update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| match bar {
                        "search" => app.open_term_search(window, cx),
                        _ => app.toggle_broadcast(window, cx),
                    })
                })
                .unwrap();
                cx.run_until_parked();
                click(cx, main, close);
            };
            dictate(cx, &app, main, speaking, |_| {});
            let after = received();
            assert_eq!(after[1], before[1], "another agent got them: {bar}");
            assert_ne!(after[0], before[0], "the words went nowhere: {bar}");
            assert_eq!(focused(cx, main), Some(yours.keyboard.clone()), "{bar}");
            heard(cx, &app, &yours, false);
        });
    }
}

/// The search and broadcast bars lie over Find in project, which lies over the panes. After a
/// click back into a bar and Escape there, it isn't left open with the keyboard on nothing.
#[test]
fn find_in_project_isnt_left_open_without_the_keyboard() {
    let mut left = Vec::new();
    for (bar, open) in [
        ("terminal-search-field", "ctrl-shift-f"),
        ("broadcast-field", "ctrl-shift-i"),
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [yours, _] = side_by_side(cx, &app, main);
            pick(cx, &app, &yours);
            cx.simulate_keystrokes(main, open);
            cx.simulate_keystrokes(main, "ctrl-shift-f");
            assert!(app.read_with(cx, |app, _| app.show_find_panel), "{bar}");
            let mut visual = VisualTestContext::from_window(main, cx);
            let field = visual.debug_bounds(bar).expect("the bar is drawn");
            let upper_half = point(field.center().x, field.top() + px(2.));
            visual.simulate_click(upper_half, Modifiers::none());
            cx.simulate_keystrokes(main, "escape");
            let (find, root) =
                app.read_with(cx, |app, _| (app.show_find_panel, app.focus_handle.clone()));
            if find && focused(cx, main) == Some(root) {
                left.push(bar);
            }
        });
    }
    assert!(left.is_empty(), "{left:?}");
}

/// You stop with the mouse. The bar with its Stop lies over the panes, and a click
/// there picks none of them.
#[test]
fn the_button_you_stop_with_picks_no_other_agent() {
    let mut wrong = Vec::new();
    for button in ["toolbar-dictate", "dictation-stop"] {
        for (yours, popped_out) in [(0, false), (1, false), (1, true)] {
            with_visual_app(|app, cx| {
                let main = cx.update(|window, _| window.window_handle());
                let cx: &mut TestAppContext = cx;
                let panes = side_by_side(cx, &app, main);
                pick(cx, &app, &panes[yours]);
                record(cx, &app, Recording::saying(SAID));
                if popped_out {
                    // A click on the toolbar takes the keyboard off the panes.
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| app.deselect_pane(window, cx))
                    })
                    .unwrap();
                    pop_out(cx, &app, main, panes[yours].iid);
                    to_front(cx, main);
                }
                let received = || panes.each_ref().map(|on| on.session.input_rev());
                let before = received();
                click(cx, main, button);
                cx.run_until_parked();
                let after = received();
                let got = [0, 1].map(|i| after[i] != before[i]);
                if got == [yours == 0, yours == 1] {
                    heard(cx, &app, &panes[yours], false);
                } else {
                    wrong.push((button, yours, popped_out, got));
                }
            });
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// It is still there in its own window, and only the one you typed in meanwhile
/// ended.
#[test]
fn what_you_say_to_an_agent_you_popped_out_still_gets_there() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [typed_in, yours] = side_by_side(cx, &app, main);
        let before = yours.session.input_rev();
        let speaking = |cx: &mut TestAppContext| {
            pop_out(cx, &app, main, yours.iid);
            to_front(cx, main);
            assert_eq!(focused(cx, main), Some(typed_in.keyboard.clone()));
            end(cx, &app, &typed_in);
        };
        dictate(cx, &app, main, speaking, |_| {});
        assert_ne!(yours.session.input_rev(), before, "the words went nowhere");
        heard(cx, &app, &yours, false);
    });
}

/// Nobody reads what goes to its pane.
#[test]
fn what_you_say_to_a_pane_whose_program_ended_waits_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        dictate(cx, &app, main, |cx| crash(cx, &app, &yours), |_| {});
        click_in_feed(cx, &app, main, "notification copy");
        assert_eq!(clipboard(cx).as_deref(), Some(SAID));
    });
}

/// You spoke to the one you picked last. Not even the one you began with gets them.
#[test]
fn what_you_say_to_the_agent_you_picked_is_not_for_the_one_you_left() {
    for crashed in [false, true] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [left, picked] = side_by_side(cx, &app, main);
            app.update(cx, |app, _| {
                let instance = app.workspace.instance_mut(picked.iid).unwrap();
                instance.custom_name = Some("Picked".into());
            });
            pick(cx, &app, &left);
            let before = left.session.input_rev();
            let speaking = |cx: &mut TestAppContext| {
                pick(cx, &app, &picked);
                if crashed {
                    crash(cx, &app, &picked);
                } else {
                    cx.simulate_keystrokes(main, "ctrl-shift-f");
                    end(cx, &app, &picked);
                    cx.run_until_parked();
                    cx.simulate_keystrokes(main, "escape");
                }
            };
            dictate(cx, &app, main, speaking, |_| {});
            assert_eq!(left.session.input_rev(), before, "crashed: {crashed}");
            let title = app.read_with(cx, |app, _| {
                app.notifications.last().map(|n| n.title.clone())
            });
            let title = title.as_deref();
            assert_eq!(title, Some("Picked ended before your words got there"));
        });
    }
}

/// As when a saved conversation can't be resumed, and muxel starts a new one in the
/// same pane.
#[test]
fn what_you_say_to_an_agent_is_not_for_the_next_one_in_its_pane() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        let start_another = |cx: &mut TestAppContext| {
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let (_, view) = live_terminal(app, yours.pid, window, cx);
                    app.terminals.insert(yours.iid, view.clone());
                    view.read(cx).session().clone()
                })
            })
            .unwrap()
        };
        let mut next = None;
        let speaking = |cx: &mut TestAppContext| {
            let session = start_another(cx);
            next = Some((session.input_rev(), session));
        };
        dictate(cx, &app, main, speaking, |_| {});
        let (before, session) = next.unwrap();
        assert_eq!(session.input_rev(), before, "the next one got them");
        click_in_feed(cx, &app, main, "notification copy");
        assert_eq!(clipboard(cx).as_deref(), Some(SAID));
    });
}

/// Its connection drops while you speak, and muxel attaches to its tmux session again.
#[test]
fn what_you_say_to_an_agent_that_reconnects_still_gets_there() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        let speaking = |cx: &mut TestAppContext| {
            app.update(cx, |app, _| app.reconnecting.insert(yours.iid, 1));
            start_again(cx, &app, &yours);
            wait_until(cx, &app, |app, _| app.terminals.contains_key(&yours.iid));
        };
        dictate(cx, &app, main, speaking, |_| {});
        heard(cx, &app, &yours, false);
    });
}

/// Its agent is the active one then. You didn't pick it.
#[test]
fn a_project_that_opens_while_you_speak_gets_none_of_it() {
    for way in ["its own window closed", "New Project on its folder"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let closes = way == "its own window closed";
            let [yours, other] = if closes {
                two_terminals(cx, &app, main)
            } else {
                let [other, yours] = side_by_side(cx, &app, main);
                [yours, other]
            };
            to_front(cx, main);
            let received = || [&yours, &other].map(|on| on.session.input_rev());
            let before = received();
            let speaking = |cx: &mut TestAppContext| {
                if closes {
                    cx.update_window(other.window, |_, window, _| window.remove_window())
                        .unwrap();
                    cx.run_until_parked();
                } else {
                    open_its_folder(cx, &app, &other);
                }
                let active = app.read_with(cx, |app, _| app.active_instance);
                assert_eq!(active, Some(other.iid), "{way}");
            };
            dictate(cx, &app, main, speaking, |_| {});
            let after = received();
            assert_eq!(after[1], before[1], "another agent got them: {way}");
            assert_ne!(after[0], before[0], "the words went nowhere: {way}");
            heard(cx, &app, &yours, false);
        });
    }
}

/// Duplicate for an agent in another window, or a restart of the one beside yours. That one
/// has the keyboard then. You didn't pick it to speak to.
#[test]
fn what_you_say_while_you_start_another_agent_is_for_yours() {
    for way in ["Duplicate", "Restart agent"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [yours, other] = if way == "Duplicate" {
                two_terminals(cx, &app, main)
            } else {
                side_by_side(cx, &app, main)
            };
            to_front(cx, main);
            pick(cx, &app, &yours);
            let before = yours.session.input_rev();
            let speaking = |cx: &mut TestAppContext| {
                cx.update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| match way {
                        "Duplicate" => app.duplicate_instance(other.iid, window, cx),
                        _ => app.restart_agent(other.iid, window, cx),
                    })
                })
                .unwrap();
                cx.run_until_parked();
                let active = app.read_with(cx, |app, _| app.active_instance);
                assert_ne!(active, Some(yours.iid), "{way} didn't take you there");
            };
            dictate(cx, &app, main, speaking, |_| {});
            assert_ne!(yours.session.input_rev(), before, "it got nothing: {way}");
            heard(cx, &app, &yours, false);
        });
    }
}

/// With the wake phrase on you can begin while you are in a file, to say it. These
/// words are something else.
#[test]
fn what_you_say_to_no_agent_waits_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        app.update(cx, |app, _| app.settings.stt_wake_command = true);
        read_a_file(cx, &app, &panes[1]);
        let received = || panes.each_ref().map(|on| on.session.input_rev());
        let before = received();
        dictate(cx, &app, main, |_| {}, |_| {});
        assert_eq!(received(), before, "an agent got them");
        let title = app.read_with(cx, |app, _| {
            app.notifications.last().map(|n| n.title.clone())
        });
        assert_eq!(title.as_deref(), Some("No agent was active for your words"));
        click_in_feed(cx, &app, main, "notification copy");
        assert_eq!(clipboard(cx).as_deref(), Some(SAID));
    });
}

/// They are nowhere else.
#[test]
fn newer_entries_leave_your_words_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        dictate(cx, &app, main, |cx| end(cx, &app, &yours), |_| {});
        let titles = app.update(cx, |app, _| {
            let words = app.notifications.last().expect("the words are gone").id;
            for i in 0..60 {
                app.add_event(NotifKind::Success, format!("event {i}"), "");
            }
            let kept = app.notifications.iter().filter(|n| n.id == words);
            let kept = kept.count();
            let newer = app.notifications.iter().filter(|n| n.id != words);
            (kept, newer.map(|n| n.title.clone()).collect::<Vec<_>>())
        });
        let newest: Vec<_> = (10..60).map(|i| format!("event {i}")).collect();
        assert_eq!(titles, (1, newest));
    });
}

/// You are somewhere else by the time the words come: in a search, the palette or a file,
/// which you may have opened before you stopped, or in the agent beside it. That one can
/// have the keyboard without a pick, as a pane you open does.
#[test]
fn what_you_say_leaves_the_keyboard_where_you_type() {
    let mut took = Vec::new();
    for place in [
        "a search you stopped in",
        "a search you stopped in with the button",
        "a search",
        "the palette",
        "a file you stopped in",
        "a page you stopped in",
        "a pane you opened and stopped in",
        "another agent",
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [other, yours] = side_by_side(cx, &app, main);
            let received = || [&other, &yours].map(|on| on.session.input_rev());
            let before = received();
            let go = |cx: &mut TestAppContext| match place {
                "another agent" => pick(cx, &app, &other),
                "a pane you opened and stopped in" => {
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| {
                            app.focus_instance_with_attendance(other.iid, true, window, cx)
                        })
                    })
                    .unwrap();
                }
                "a file you stopped in" => read_a_file(cx, &app, &yours),
                "a page you stopped in" => {
                    let url = "https://example.test/first".to_string();
                    let beside = ResourceOrigin::Pane(yours.iid);
                    let focus = OpenFocus::Focus;
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| {
                            let pid = yours.pid;
                            app.open_browser_in_project(pid, url, beside, None, focus, window, cx)
                        })
                    })
                    .unwrap()
                    .expect("the page opens");
                }
                "the palette" => {
                    let lines = "a line\r\n".repeat(300);
                    yours.session.process_probe_output(lines.as_bytes());
                    cx.simulate_keystrokes(main, "ctrl-shift-p");
                    cx.simulate_input(main, "clear scrollback");
                }
                _ => cx.simulate_keystrokes(main, "ctrl-shift-f"),
            };
            if place.ends_with("the button") {
                record(cx, &app, Recording::saying(SAID));
                go(cx);
                click(cx, main, "toolbar-dictate");
                cx.run_until_parked();
            } else if place.contains("stopped in") {
                dictate(cx, &app, main, go, |_| {});
            } else {
                dictate(cx, &app, main, |_| {}, go);
            }
            let words = received();
            assert_eq!(words[0], before[0], "another agent got the words: {place}");
            assert_ne!(words[1], before[1], "the words went nowhere: {place}");
            heard(cx, &app, &yours, false);
            // Clear scrollback sends nothing to the agent.
            let next = if place == "the palette" {
                "enter"
            } else {
                "x enter"
            };
            cx.simulate_keystrokes(main, next);
            if received()[1] != words[1] {
                took.push(place);
            } else if place == "the palette" {
                let (history, ..) = yours.session.grid_metrics();
                assert!(history < 100, "the command didn't run: {history} lines");
            }
        });
    }
    assert!(took.is_empty(), "the agent got what was typed in {took:?}");
}

/// Starting a dictation brings the main window to the front, and the words take you
/// back to your agent's window. Where you go yourself while you speak, you stay. What you
/// were typing in the main window goes on when you come back to that.
#[test]
fn the_words_take_you_back_only_from_where_the_dictation_took_you() {
    let mut wrong = Vec::new();
    for (place, yours, stop_in) in [
        ("the agent's window", 1, 1),
        ("the agent's window, with an old file in the main one", 1, 1),
        ("the main window", 1, 0),
        ("the main window, over an old message", 1, 0),
        ("the main window, over an old message, with Stop", 1, 0),
        (
            "the main window, over an old message under the palette",
            1,
            0,
        ),
        ("a project you went to in the main window", 1, 0),
        ("another project's window", 0, 1),
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let panes = two_terminals(cx, &app, main);
            if place.contains("message") {
                leave_a_message(cx, main);
            }
            if place.ends_with("the palette") {
                cx.simulate_keystrokes(main, "ctrl-shift-p");
            }
            to_front(cx, panes[yours].window);
            let received = || panes.each_ref().map(|on| on.session.input_rev());
            let before = received();
            if yours == 1 {
                record_with_the_shortcut(cx, &app, panes[yours].window);
            } else {
                record(cx, &app, Recording::saying(SAID));
            }
            to_front(cx, panes[stop_in].window);
            if place.ends_with("the palette") {
                cx.simulate_keystrokes(main, "escape");
                assert!(app.read_with(cx, |app, _| !app.show_search_palette));
            }
            if place.starts_with("a project") {
                cx.update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| app.select_project(panes[0].pid, window, cx))
                })
                .unwrap();
            }
            if place.ends_with("with Stop") {
                click(cx, main, "dictation-stop");
                cx.run_until_parked();
            } else {
                stop(cx, &app, panes[stop_in].window, |_| {});
            }
            let after = received();
            let got = [0, 1].map(|i| after[i] != before[i]);
            let front = app.read_with(cx, |app, _| app.window_in_front());
            let ends_in = if place.starts_with("a project") { 0 } else { 1 };
            let there = &panes[ends_in];
            let typing = focused(cx, there.window) == Some(there.keyboard.clone());
            if got != [yours == 0, yours == 1] || front != Some(there.window) || !typing {
                wrong.push((place, got, typing));
            } else {
                heard(cx, &app, &panes[yours], false);
            }
        });
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// A dictation for an agent in another window brought the main one forward. What you go on
/// with there keeps the keyboard, and the agent doesn't get the next key.
#[test]
fn what_you_go_on_with_in_the_main_window_keeps_the_keyboard() {
    let mut lost = Vec::new();
    for place in [
        "an old message you write on in",
        "an old message you write on in, stopped with Stop",
        "an old message you write on in after you stopped",
        "an old message you write on in by hand, stopped with Stop",
        "an old message you compose a word in",
        "an old message you click into",
        "a message you open from your agent's window",
        "the old message you went to yourself, after the microphone button",
        "an old file",
        "a question whether to quit",
        "a question whether to quit after you stopped",
        "an old question whether to quit",
        "an old question whether to quit, asked again from your agent's window",
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [shown, yours] = two_terminals(cx, &app, main);
            if place.contains("old message") {
                leave_a_message(cx, main);
            }
            if place.starts_with("an old question") {
                ask_to_quit(cx, &app);
            }
            if place.contains("file") {
                to_front(cx, main);
                read_a_file(cx, &app, &shown);
            }
            to_front(cx, yours.window);
            let before = yours.session.input_rev();
            record_with_the_shortcut(cx, &app, yours.window);
            if place.ends_with("the microphone button") {
                stop(cx, &app, main, |_| {});
                start_with_the_button(cx, &app, yours.window);
                to_front(cx, main);
            }
            let go_on = |cx: &mut TestAppContext| match place {
                "an old message you write on in by hand, stopped with Stop" => {
                    write_without_a_key(cx, &app, main, false)
                }
                "an old message you compose a word in" => write_without_a_key(cx, &app, main, true),
                "an old message you click into" => click_into_the_message(cx, main),
                "a message you open from your agent's window" => {
                    to_front(cx, yours.window);
                    cx.simulate_keystrokes(yours.window, "ctrl-shift-i");
                }
                "an old question whether to quit, asked again from your agent's window" => {
                    to_front(cx, yours.window);
                    app.update(cx, |app, cx| app.request_quit(cx));
                    cx.run_until_parked();
                }
                _ if place.starts_with("an old message") => cx.simulate_input(main, "er"),
                _ if place.starts_with("a question") => ask_to_quit(cx, &app),
                _ => {}
            };
            let stopped_first = place.ends_with("after you stopped");
            if !stopped_first {
                go_on(cx);
            }
            if place.ends_with("with Stop") {
                click(cx, main, "dictation-stop");
                cx.run_until_parked();
            } else {
                stop(cx, &app, main, |cx| {
                    if stopped_first {
                        go_on(cx);
                    }
                });
            }
            let words = yours.session.input_rev();
            assert_ne!(words, before, "the words went nowhere: {place}");
            // The microphone button stopped a first one as well, for the same agent.
            heard(cx, &app, &yours, false);
            let front = app.read_with(cx, |app, _| app.window_in_front()).unwrap();
            cx.simulate_keystrokes(front, "x");
            if front != main || yours.session.input_rev() != words {
                lost.push(place);
            }
        });
    }
    assert!(lost.is_empty(), "{lost:?}");
}

/// You press Stop with the keyboard, and that button goes. The next Enter is for your agent
/// in its own window, not for the one in the main window.
#[test]
fn stopping_with_the_keyboard_takes_you_back_to_your_agent() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = two_terminals(cx, &app, main);
        to_front(cx, main);
        cx.update_window(main, |_, window, cx| {
            app.update(cx, |app, cx| app.deselect_pane(window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        let quiet = yours.session.input_rev();
        press_stop(cx, main, |cx| {
            to_front(cx, yours.window);
            record_with_the_shortcut(cx, &app, yours.window);
        });
        let words = yours.session.input_rev();
        assert_ne!(words, quiet, "the words went nowhere");
        heard(cx, &app, &yours, false);
        let front = app.read_with(cx, |app, _| app.window_in_front()).unwrap();
        cx.simulate_keystrokes(front, "enter");
        assert_ne!(yours.session.input_rev(), words, "the Enter went elsewhere");
        heard(cx, &app, &yours, true);
    });
}

/// Something is open over your agent, and you go from there to Stop with the keyboard. The
/// next Enter is for what is open, and the agent doesn't get it.
#[test]
fn stopping_with_the_keyboard_leaves_you_in_what_is_open_over_your_agent() {
    let mut wrong = Vec::new();
    type Open = fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>);
    let both: Open = |app, window, cx| {
        app.open_search_palette(window, cx);
        app.open_find_panel(window, cx);
        assert!(app.show_search_palette);
    };
    for (name, open) in [
        ("the palette", MuxelApp::open_search_palette as Open),
        ("Find in project", MuxelApp::open_find_panel),
        ("Find in project over the palette", both),
        ("Run task", open_run_task),
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [yours, _] = two_terminals(cx, &app, main);
            to_front(cx, main);
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| open(app, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            let field = focused(cx, main);
            let quiet = yours.session.input_rev();
            press_stop(cx, main, |cx| record(cx, &app, Recording::saying(SAID)));
            let words = yours.session.input_rev();
            assert_ne!(words, quiet, "the words went nowhere: {name}");
            heard(cx, &app, &yours, false);
            let back = focused(cx, main) == field;
            cx.simulate_keystrokes(main, "x");
            // From Run task's field you go on with a click, as after any button that goes.
            if yours.session.input_rev() != words || (!back && name != "Run task") {
                wrong.push((name, back));
            }
        });
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// Go to Stop in `main` with the keyboard and press it, in a dictation that `start` begins.
fn press_stop(
    cx: &mut TestAppContext,
    main: AnyWindowHandle,
    start: impl FnOnce(&mut TestAppContext),
) {
    let before = tab_stops(cx, main);
    start(cx);
    // Something else can be new as well, but the dictation is drawn after that.
    let mut now = tab_stops(cx, main).into_iter();
    let stop = now.rfind(|stop| !before.contains(stop));
    let stop = stop.expect("Stop isn't there");
    cx.update_window(main, |_, window, cx| window.focus(&stop, cx))
        .unwrap();
    cx.run_until_parked();
    press_enter(cx, main);
}

/// What Tab goes through in `window`. The keyboard is where it was after it.
fn tab_stops(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<FocusHandle> {
    cx.update_window(window, |_, window, cx| {
        let before = window.focused(cx);
        let mut stops = Vec::new();
        loop {
            window.focus_next(cx);
            match window.focused(cx) {
                Some(stop) if !stops.contains(&stop) => stops.push(stop),
                _ => break,
            }
        }
        if let Some(before) = before {
            window.focus(&before, cx);
        }
        stops
    })
    .unwrap()
}

/// Press Enter and let go of it, which is when a button acts.
fn press_enter(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.simulate_keystrokes(window, "enter");
    let keystroke = Keystroke::parse("enter").unwrap();
    cx.update_window(window, |_, window, cx| {
        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Only the main window shows that a dictation failed. You stay where you stopped, in the
/// middle of a sentence or not, and the feed says it too.
#[test]
fn a_dictation_that_fails_leaves_you_where_you_are() {
    for place in ["the agent", "a file", "another app"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [_, yours] = two_terminals(cx, &app, main);
            record(cx, &app, Recording::silent());
            if place == "a file" {
                read_a_file(cx, &app, &yours);
            }
            let typed_in = focused(cx, yours.window);
            if place == "another app" {
                VisualTestContext::from_window(yours.window, cx).deactivate_window();
            }
            cx.simulate_keystrokes(yours.window, "ctrl-shift-m");
            let (failed, front, told) = app.read_with(cx, |app, _| {
                let failed = matches!(app.stt_state, SttState::Error { .. });
                let told = app.notifications.last().map(|n| n.title.clone());
                (failed, app.window_in_front(), told)
            });
            assert!(failed, "it didn't fail");
            let there = (place != "another app").then_some(yours.window);
            assert!(front == there, "from {place}");
            assert_eq!(focused(cx, yours.window), typed_in, "from {place}");
            assert_eq!(told.as_deref(), Some("Dictation"), "from {place}");
        });
    }
}

/// How the pointer got to the word you click: from elsewhere in the same moment, as after the
/// palette closes, or over it with the link key down, before you speak or while you do.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pointer {
    Jumps,
    WasThere,
    Moves,
}

/// With Ctrl+Shift+H every click has Ctrl down. You click the agent beside yours to speak to
/// it, and hit a file on its host, or a version number. Once you let go, Ctrl+click opens
/// files again.
#[test]
fn a_click_while_you_hold_ctrl_to_talk_picks_the_agent_and_opens_nothing() {
    for there in [true, false] {
        for pointer in [Pointer::Jumps, Pointer::WasThere, Pointer::Moves] {
            with_visual_app(|app, cx| {
                let main = cx.update(|window, _| window.window_handle());
                let cx: &mut TestAppContext = cx;
                let [yours, other] = side_by_side(cx, &app, main);
                let host = show_a_file_on_its_host(cx, &app, &yours, &other, there);
                pick(cx, &app, &yours);
                app.update(cx, |app, _| app.settings.stt_autosubmit = true);
                let before = yours.session.input_rev();
                let case = format!("{pointer:?} {there}");

                if pointer == Pointer::WasThere {
                    point_at_the_path(cx, main, &other);
                }
                let asked = host.asked.load(Ordering::Relaxed);
                hold_to_talk(cx, &app, main, "ctrl-shift-h");
                if pointer == Pointer::Moves {
                    point_at_the_path(cx, main, &other);
                }
                click_the_path(cx, main, &other);
                assert_eq!(host.asked.load(Ordering::Relaxed), asked, "{case}");
                let_go(cx, main, "ctrl-shift-h");
                heard(cx, &app, &other, true);
                assert_eq!(yours.session.input_rev(), before, "{case}");
                let active = |cx: &TestAppContext| app.read_with(cx, |app, _| app.active_instance);
                assert_eq!(active(cx), Some(other.iid), "{case}");

                click_the_path(cx, main, &other);
                let expected = if there { host.file } else { other.iid };
                assert_eq!(active(cx), Some(expected), "after it, {case}");
                host.session.kill();
            });
        }
    }
}

/// You look something up in the agent beside yours with Ctrl+click, and it's a file there or
/// it isn't. A shortcut without Ctrl leaves that to you while you hold it.
#[test]
fn a_click_for_a_link_never_changes_who_you_speak_to() {
    for (held, there, pointer) in [
        (None, true, Pointer::Jumps),
        (None, true, Pointer::WasThere),
        (None, true, Pointer::Moves),
        (None, false, Pointer::Jumps),
        (None, false, Pointer::WasThere),
        (None, false, Pointer::Moves),
        (Some("f9"), true, Pointer::Moves),
        (Some("f9"), false, Pointer::Jumps),
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [yours, other] = side_by_side(cx, &app, main);
            let host = show_a_file_on_its_host(cx, &app, &yours, &other, there);
            pick(cx, &app, &yours);
            app.update(cx, |app, _| app.settings.stt_autosubmit = true);
            let before = host.session.input_rev();
            let case = format!("{held:?} {there} {pointer:?}");

            if pointer == Pointer::WasThere {
                point_at_the_path(cx, main, &other);
            }
            if let Some(key) = held {
                let settings = Settings {
                    keybindings: vec![KeyBindingCfg {
                        action: "HoldSpeechToText".into(),
                        keystroke: key.into(),
                    }],
                    ..Settings::default()
                };
                cx.update(|cx| {
                    cx.clear_key_bindings();
                    install_keybindings(&settings, cx);
                });
                hold_to_talk(cx, &app, main, key);
            } else {
                record(cx, &app, Recording::saying(SAID));
            }
            if pointer == Pointer::Moves {
                point_at_the_path(cx, main, &other);
            }
            click_the_path(cx, main, &other);
            let active = app.read_with(cx, |app, _| app.active_instance);
            let expected = if there { host.file } else { other.iid };
            assert_eq!(active, Some(expected), "{case}");
            match held {
                Some(key) => let_go(cx, main, key),
                None => stop(cx, &app, main, |_| {}),
            }
            heard(cx, &app, &yours, true);
            assert_eq!(host.session.input_rev(), before, "{case}");
            host.session.kill();
        });
    }
}

/// You click a page in a browser pane while you hold Ctrl+Shift+H, and the page gets your
/// key-up. Once Ctrl has come up, or you press Stop, a click with it is for links again.
#[test]
fn a_hold_whose_key_up_never_comes_leaves_you_your_links() {
    for after in ["a move", "Ctrl comes up", "Stop"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [yours, other] = side_by_side(cx, &app, main);
            let host = show_a_file_on_its_host(cx, &app, &yours, &other, true);
            pick(cx, &app, &yours);
            app.update(cx, |app, _| app.settings.stt_autosubmit = true);

            hold_to_talk(cx, &app, main, "ctrl-shift-h");
            point_at_the_path(cx, main, &other);
            let path = path_on_screen(cx, main, &other);
            if after == "Stop" {
                stop(cx, &app, main, |_| {});
                // For muxel the key is still down. If it is, it repeats, and that starts nothing.
                let agent = app.update(cx, |app, _| app.active_instance.take());
                cx.simulate_keystrokes(main, "ctrl-shift-h");
                app.update(cx, |app, _| {
                    assert!(!matches!(app.stt_state, SttState::Error { .. }));
                    app.active_instance = agent;
                });
            } else {
                let mut visual = VisualTestContext::from_window(main, cx);
                if after == "a move" {
                    visual.simulate_mouse_move(path, None, Modifiers::none());
                } else {
                    visual.simulate_modifiers_change(Modifiers::none());
                }
            }
            click_the_path(cx, main, &other);
            let active = app.read_with(cx, |app, _| app.active_instance);
            assert_eq!(active, Some(host.file), "after: {after}");
            if after != "Stop" {
                stop(cx, &app, main, |_| {});
            }
            heard(cx, &app, &yours, true);
            host.session.kill();
        });
    }
}

/// Hold `keys` in `window`, without the microphone: with no agent to dictate to, the try fails
/// before it gets that far.
fn hold_to_talk(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
    keys: &str,
) {
    let agent = app.update(cx, |app, _| app.active_instance.take());
    cx.simulate_keystrokes(window, keys);
    app.update(cx, |app, cx| {
        assert!(matches!(app.stt_state, SttState::Error { .. }));
        assert!(app.stt_hold);
        app.active_instance = agent;
        begin(app, Recording::saying(SAID), cx);
    });
    cx.run_until_parked();
}

fn let_go(cx: &mut TestAppContext, window: AnyWindowHandle, keys: &str) {
    let keystroke = Keystroke::parse_with_os(keys, cx.read(|cx| cx.platform_info().os)).unwrap();
    cx.update_window(window, |_, window, cx| {
        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Move the pointer over the path in `on` with the link key down.
fn point_at_the_path(cx: &mut TestAppContext, window: AnyWindowHandle, on: &OnTerminal) {
    let path = path_on_screen(cx, window, on);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_mouse_move(path, None, cx.read(Modifiers::secondary_key));
}

fn click_the_path(cx: &mut TestAppContext, window: AnyWindowHandle, on: &OnTerminal) {
    let path = path_on_screen(cx, window, on);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_click(path, cx.read(Modifiers::secondary_key));
}

/// Where the terminal of `on` shows the path of [`show_a_file_on_its_host`].
fn path_on_screen(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    on: &OnTerminal,
) -> Point<Pixels> {
    let mut visual = VisualTestContext::from_window(window, cx);
    let tab = format!("tab-{}", on.iid.simple());
    let tab = visual.debug_bounds(tab.leak()).expect("its tab is drawn");
    tab.bottom_left() + point(px(60.), px(60.))
}

/// A terminal on a host, with a file that is open beside it.
struct OnHost {
    session: Arc<TerminalSession>,
    file: Uuid,
    /// How often the host was asked for a file.
    asked: Arc<AtomicUsize>,
}

/// Put the project on a host, and a path on the screen of `other`. If it isn't `there`, it's a
/// version number. The file is open below `yours`, with changes, so nobody has to fetch it.
fn show_a_file_on_its_host(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    yours: &OnTerminal,
    other: &OnTerminal,
    there: bool,
) -> OnHost {
    let path = "/srv/app/src/long_enough_to_click.rs";
    let asked = Arc::new(AtomicUsize::new(0));
    let asks = asked.clone();
    let made = cx.update_window(other.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            app._status_timer = gpui::Task::ready(());
            let host = RemoteHost::new("box", "box.example");
            let remote = RemoteRef {
                host_id: host.id,
                remote_root: "/srv/app".into(),
            };
            app.remotes.push(host);
            app.workspace.project_mut(other.pid).unwrap().remote = Some(remote);

            // The console prints it itself, so nothing it does later takes that off the screen.
            // More words come after it, or the lines are taken for one path that wraps.
            let line = if there {
                "src/long_enough_to_click.rs is there"
            } else {
                "python-version-3.12.2 is newer"
            };
            let args = format!("/d /k for /l %i in (1,1,12) do @echo {line}");
            let args = args.split(' ').map(String::from).collect();
            let spec = CommandSpec::program("cmd.exe", args)
                .with_remote_cwd("/srv/app", RemoteOs::Unix)
                .with_remote_file_probe(RemoteFileProbe::new(move |asked| {
                    asks.fetch_add(1, Ordering::Relaxed);
                    Some(asked == path)
                }));
            let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn the terminal");
            let view =
                cx.new(|cx| TerminalView::new(launch, other.iid, Instant::now(), window, cx));
            let session = view.read(cx).session().clone();
            app.terminals.insert(other.iid, view);

            let (from, focus) = (ResourceOrigin::Pane(other.iid), OpenFocus::Focus);
            let file = app
                .open_remote_editor_pane(other.pid, path.into(), from, focus, window, cx)
                .unwrap();
            let text = Ok(Some("text\n".into()));
            app.apply_remote_editor_content(file, path, text, window, cx);
            let input = app.editors[&file].read(cx).input_for_test().clone();
            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "draft ", window, cx)
            });
            let mut layout = Some(PaneNode::leaf(yours.iid));
            let (right, below) = (SplitDirection::Horizontal, SplitDirection::Vertical);
            assert!(split(&mut layout, yours.iid, right, other.iid));
            assert!(split(&mut layout, yours.iid, below, file));
            app.workspace.project_mut(other.pid).unwrap().layout = layout;
            cx.notify();
            (file, session)
        })
    });
    let (file, session) = made.unwrap();
    // Its prompt comes last.
    wait_until(cx, app, |app, cx| {
        let view = app.terminal_view(other.iid);
        view.is_some_and(|view| view.read(cx).visible_text().contains('>'))
    });
    OnHost {
        session,
        file,
        asked,
    }
}

/// You don't dictate at all. From the sidebar of a project's window you duplicate a terminal
/// of a project that no window shows, and that one shows it.
#[test]
fn a_terminal_you_duplicate_is_shown_in_the_window_you_did_it_in() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [shown, beside] = two_terminals(cx, &app, main);
        let (pid, iid) = cx
            .update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let pid = add_project(app, main, "in no window");
                    let (iid, _) = live_terminal(app, pid, window, cx);
                    let project = app.workspace.project_mut(pid).unwrap();
                    project.layout = Some(PaneNode::leaf(iid));
                    (pid, iid)
                })
            })
            .unwrap();
        to_front(cx, beside.window);
        cx.update_window(beside.window, |_, window, cx| {
            app.update(cx, |app, cx| app.duplicate_instance(iid, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
        let showing = |pid| app.read_with(cx, |app, _| app.window_showing(pid));
        assert!(showing(shown.pid) == Some(main), "the main window changed");
        assert!(showing(pid) == Some(beside.window), "yours doesn't show it");
    });
}

/// You don't dictate at all. The bar keeps the click on its × off the terminal below, and
/// you go on typing there all the same.
#[test]
fn you_type_on_in_your_terminal_after_the_message_to_all_agents() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [yours, _] = two_terminals(cx, &app, main);
        to_front(cx, main);
        cx.simulate_keystrokes(main, "ctrl-shift-i");
        click(cx, main, "broadcast-close");
        assert!(app.read_with(cx, |app, _| !app.broadcasting));
        cx.simulate_input(main, SAID);
        heard(cx, &app, &yours, false);
    });
}

#[test]
fn the_wheel_scrolls_the_terminal_below_a_bar() {
    for bar in ["broadcast-field", "dictation-stop"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [yours, _] = two_terminals(cx, &app, main);
            to_front(cx, main);
            if bar == "dictation-stop" {
                record(cx, &app, Recording::saying(SAID));
            } else {
                cx.simulate_keystrokes(main, "ctrl-shift-i");
            }
            let mut visual = VisualTestContext::from_window(main, cx);
            settle(&mut visual);
            let position = visual.debug_bounds(bar).expect("the bar is drawn").center();
            visual.simulate_mouse_move(position, None, Modifiers::none());
            assert_ne!(scrolled(&mut visual, position, &yours), 0, "{bar}");
        });
    }
}

/// The mouse stays where it is while you type, and you see what is above again.
#[test]
fn the_wheel_scrolls_the_terminal_you_just_typed_in() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [yours, _] = two_terminals(cx, &app, main);
        to_front(cx, main);
        let mut visual = VisualTestContext::from_window(main, cx);
        settle(&mut visual);
        let tab = format!("tab-{}", yours.iid.simple());
        let tab = visual.debug_bounds(tab.leak()).expect("its tab is drawn");
        let position = tab.bottom_left() + point(px(60.), px(60.));
        visual.simulate_mouse_move(position, None, Modifiers::none());
        visual.simulate_keystrokes("x");
        assert_ne!(scrolled(&mut visual, position, &yours), 0);
    });
}

/// Wait until its panes have their size, which they get a moment after they're drawn. The rows
/// one gains then come from above, as if it was scrolled down.
fn settle(visual: &mut VisualTestContext) {
    for _ in 0..2 {
        std::thread::sleep(Duration::from_millis(80));
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
    }
}

/// Turn the wheel up at `position`, and see how far back `on` is.
fn scrolled(visual: &mut VisualTestContext, position: Point<Pixels>, on: &OnTerminal) -> usize {
    visual.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., 3.)),
        ..ScrollEvent::default()
    });
    let (_, back, _) = on.session.grid_metrics();
    back
}
