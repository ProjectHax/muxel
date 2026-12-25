//! Remote editor loading and save-guard regressions: opening, restoring,
//! reopening, pop-out snapshotting, and closing unloaded remote files.

use super::{
    ConfirmAction, EditorSnapshot, ExternalChange, Instance, MuxelApp, OpenFocus, PaneNode,
    Project, ResourceOrigin, Unreadable,
};
use crate::{integrations, theme};
use gpui::{App, Context, EntityInputHandler, TestAppContext, Window, WindowHandle};
use std::path::PathBuf;
use uuid::Uuid;

pub(super) fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>)) {
    let root = std::env::temp_dir().join(format!("muxel-remote-editor-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap_or(root);
    let _storage = muxel_store::test_support::set_root(root.clone());
    let mut cx = TestAppContext::single();
    cx.skip_drawing();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let window = cx.add_window(MuxelApp::new);
    run(&mut cx, window);
    drop(cx);
    let _ = std::fs::remove_dir_all(&root);
}

pub(super) fn remote_project(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Uuid {
    window
        .update(cx, |app, _, _| {
            let root = muxel_store::data_dir().unwrap().join("remote-proj");
            let mut project = Project::new("remote", &root);
            project.remote = Some(muxel_core::RemoteRef {
                host_id: Uuid::new_v4(),
                remote_root: "/remote-project".into(),
            });
            let pid = app.workspace.add_project(project);
            app.workspace.active_project = Some(pid);
            pid
        })
        .unwrap()
}

#[test]
fn reopening_a_loaded_remote_editor_keeps_it_saveable_while_refreshing() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        let remote_path = PathBuf::from("/remote-project/main.rs");
        let (iid, editor) = window
            .update(cx, |app, window, cx| {
                let iid = app
                    .open_editor_at(
                        pid,
                        Some(remote_path.clone()),
                        ResourceOrigin::Chrome { near: None },
                        OpenFocus::Focus,
                        window,
                        cx,
                    )
                    .unwrap();
                let editor = app.editors[&iid].clone();
                assert!(
                    editor.read(cx).remote_pending(),
                    "newly opened remote editor must block saving until loaded"
                );
                app.save_active_editor(window, cx);
                assert!(
                    app.notifications.iter().any(|n| {
                        n.subtitle
                            .contains("This file hasn't loaded from the remote host yet.")
                    }),
                    "saving a pending remote editor should report why it was refused"
                );
                app.apply_remote_editor_content(
                    iid,
                    "/remote-project/main.rs",
                    Ok(Some("loaded\n".into())),
                    window,
                    cx,
                );
                assert!(!editor.read(cx).remote_pending());
                assert_eq!(editor.read(cx).text(cx), "loaded\n");

                // Reopening an already-loaded remote editor must not re-arm
                // `remote_pending`, even if a refresh fails or the user starts
                // typing before it finishes.
                app.notifications.clear();
                let reused = app
                    .open_editor_at(
                        pid,
                        Some(remote_path.clone()),
                        ResourceOrigin::Chrome { near: None },
                        OpenFocus::Focus,
                        window,
                        cx,
                    )
                    .unwrap();
                assert_eq!(reused, iid);
                assert!(
                    !editor.read(cx).remote_pending(),
                    "reopening a loaded remote editor re-armed remote_pending"
                );
                let failed = Err(Unreadable::Failed("no connection".into()));
                app.apply_remote_editor_content(iid, "/remote-project/main.rs", failed, window, cx);
                assert!(!editor.read(cx).remote_pending());
                assert!(
                    app.notifications
                        .iter()
                        .any(|n| n.title == "Couldn't open file")
                );

                // Typing while a refresh is in flight keeps the edits and stays saveable.
                editor.read(cx).input_for_test().update(cx, |input, cx| {
                    input.replace_text_in_range(None, "edited ", window, cx);
                });
                (iid, editor)
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |app, window, cx| {
                assert!(editor.read(cx).is_dirty(cx));
                app.apply_remote_editor_content(
                    iid,
                    "/remote-project/main.rs",
                    Ok(Some("remote v2\n".into())),
                    window,
                    cx,
                );
                assert_eq!(editor.read(cx).text(cx), "edited loaded\n");
                assert!(
                    !editor.read(cx).remote_pending(),
                    "typing during refresh must not lock out saving"
                );
            })
            .unwrap();
    });
}

#[test]
fn save_before_close_refuses_an_unloaded_remote_editor() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        let iid = window
            .update(cx, |app, window, cx| {
                let instance = Instance::editor(pid, Some(PathBuf::from("/remote-project/a.rs")));
                let iid = instance.id;
                app.workspace.add_instance(instance);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                app.spawn_project_pane(iid, window, cx);
                let editor = app.editors[&iid].clone();
                assert!(editor.read(cx).remote_pending());
                editor.read(cx).input_for_test().update(cx, |input, cx| {
                    input.replace_text_in_range(None, "draft", window, cx);
                });
                iid
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |app, _, cx| {
                app.notifications.clear();
                app.save_editor_before_close(iid, Vec::new(), cx);
                assert!(
                    app.workspace.instance(iid).is_some(),
                    "unloaded remote editor must stay open when save-before-close is refused"
                );
                assert!(
                    app.notifications.iter().any(|n| {
                        n.subtitle
                            .contains("This file hasn't loaded from the remote host yet.")
                    }),
                    "save-before-close should report why the remote save was refused"
                );
            })
            .unwrap();
    });
}

#[test]
fn remote_editor_fetch_updates_a_rebuilt_view_and_ignores_a_closed_pane() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        window
            .update(cx, |app, window, cx| {
                let iid = app
                    .open_editor_at(
                        pid,
                        Some(PathBuf::from("/remote-project/pop.rs")),
                        ResourceOrigin::Chrome { near: None },
                        OpenFocus::Focus,
                        window,
                        cx,
                    )
                    .unwrap();
                let original = app.editors[&iid].clone();
                let snapshot = EditorSnapshot::capture(&original, cx);
                assert!(
                    snapshot.remote_pending,
                    "pop-out snapshot must preserve remote_pending"
                );
                let rebuilt = snapshot.build(app.editor_config(), window, cx);
                assert!(rebuilt.read(cx).remote_pending());
                app.editors.insert(iid, rebuilt.clone());

                app.apply_remote_editor_content(
                    iid,
                    "/remote-project/pop.rs",
                    Ok(Some("from ssh\n".into())),
                    window,
                    cx,
                );
                assert_eq!(rebuilt.read(cx).text(cx), "from ssh\n");
                assert!(!rebuilt.read(cx).remote_pending());

                // Closing the pane before a fetch finishes suppresses error toasts.
                app.editors.remove(&iid);
                app.notifications.clear();
                let failed = Err(Unreadable::Failed("no connection".into()));
                app.apply_remote_editor_content(iid, "/remote-project/pop.rs", failed, window, cx);
                assert!(
                    app.notifications.is_empty(),
                    "closed pane should not emit a remote read failure notification"
                );
            })
            .unwrap();
    });
}

/// Open `path` of the remote project `pid`, whose host never answers here.
fn open_remote(
    app: &mut MuxelApp,
    pid: Uuid,
    path: &str,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> Uuid {
    let origin = ResourceOrigin::Chrome { near: None };
    let path = Some(PathBuf::from(path));
    app.open_editor_at(pid, path, origin, OpenFocus::Focus, window, cx)
        .unwrap()
}

#[test]
fn a_remote_file_that_isnt_text_says_so_and_never_saves() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        window
            .update(cx, |app, window, cx| {
                for reason in [
                    Unreadable::TooLarge,
                    Unreadable::not_text(b"\xff"),
                    Unreadable::Failed("no connection".into()),
                ] {
                    let iid = open_remote(app, pid, "/remote-project/data", window, cx);
                    let answer = Err(reason.clone());
                    app.apply_remote_editor_content(
                        iid,
                        "/remote-project/data",
                        answer,
                        window,
                        cx,
                    );
                    let editor = app.editors[&iid].clone();
                    assert_eq!(editor.read(cx).unreadable(), Some(&reason));

                    app.notifications.clear();
                    app.save_active_editor(window, cx);
                    let dialog = app.confirm.take().map(|pending| pending.action);
                    if reason == Unreadable::TooLarge {
                        assert!(
                            matches!(dialog, Some(ConfirmAction::FileTooLarge(id)) if id == iid)
                        );
                    } else {
                        assert!(dialog.is_none());
                        assert_eq!(app.notifications[0].title, "Save failed");
                    }

                    // The pane loads as soon as the host has text for it.
                    let text = Ok(Some("text\n".into()));
                    app.apply_remote_editor_content(iid, "/remote-project/data", text, window, cx);
                    assert_eq!(editor.read(cx).save_block(), None);
                    assert_eq!(editor.read(cx).text(cx), "text\n");
                    app.close_instance_inner(iid, "test", cx);
                }
            })
            .unwrap();
    });
}

#[test]
fn a_save_over_someone_elses_change_asks_which_version_to_keep() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        window
            .update(cx, |app, window, cx| {
                let iid = open_remote(app, pid, "/remote-project/a.rs", window, cx);
                let text = Ok(Some("opened\n".into()));
                app.apply_remote_editor_content(iid, "/remote-project/a.rs", text, window, cx);
                let editor = app.editors[&iid].clone();
                editor.read(cx).input_for_test().update(cx, |input, cx| {
                    input.replace_text_in_range(None, "mine ", window, cx);
                });
                let known = |app: &MuxelApp, cx: &App| {
                    let editor = app.editors[&iid].read(cx);
                    editor.known_text().lock().unwrap().clone()
                };
                assert_eq!(known(app, cx).as_deref(), Some("opened\n"));

                app.notifications.clear();
                let theirs = ExternalChange::Modified("theirs\n".into());
                app.refuse_stale_save(iid, theirs, cx);
                assert_eq!(app.notifications[0].title, "Save failed");
                assert!(editor.read(cx).is_dirty(cx));
                assert_eq!(editor.read(cx).text(cx), "mine opened\n");
                // Until the user answers, another save is refused the same way.
                assert_eq!(known(app, cx).as_deref(), Some("opened\n"));

                // The question moves with the pane to another window.
                let moved =
                    EditorSnapshot::capture(&editor, cx).build(app.editor_config(), window, cx);
                app.editors.insert(iid, moved.clone());
                moved.update(cx, |editor, cx| editor.keep_mine(cx));
                assert_eq!(known(app, cx).as_deref(), Some("theirs\n"));
                assert_eq!(moved.read(cx).text(cx), "mine opened\n");
                assert!(moved.read(cx).is_dirty(cx));
            })
            .unwrap();
    });
}

fn type_text(app: &MuxelApp, iid: Uuid, text: &str, window: &mut Window, cx: &mut App) {
    let input = app.editors[&iid].read(cx).input_for_test().clone();
    input.update(cx, |input, cx| {
        input.replace_text_in_range(None, text, window, cx);
    });
}

/// The file arrives after typing has begun: the pane isn't locked, and the file's
/// text is offered beside what was typed.
#[test]
fn typing_before_a_remote_file_arrives_keeps_the_typing_and_offers_the_file() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        for (host, offered) in [
            (Some("theirs\n"), Some("theirs\n")),
            (Some(""), None),
            (None, None),
        ] {
            window
                .update(cx, |app, window, cx| {
                    let iid = open_remote(app, pid, "/remote-project/a.rs", window, cx);
                    type_text(app, iid, "mine", window, cx);
                    let answer = Ok(host.map(String::from));
                    app.apply_remote_editor_content(
                        iid,
                        "/remote-project/a.rs",
                        answer,
                        window,
                        cx,
                    );
                    let editor = app.editors[&iid].read(cx);
                    assert_eq!(editor.text(cx), "mine");
                    assert!(!editor.lacks_text(), "it can't be saved");
                    let change = editor.external_change();
                    assert_eq!(
                        change.is_some(),
                        offered.is_some(),
                        "with {host:?} on the host"
                    );
                    if let Some(ExternalChange::Modified(text)) = change {
                        assert_eq!(Some(text.as_str()), offered);
                    }
                    // With nothing there to lose, that's what is known of it.
                    let known = editor.known_text().lock().unwrap().clone();
                    assert_eq!(known.as_deref(), offered.is_none().then_some(""));
                    app.close_instance_inner(iid, "test", cx);
                })
                .unwrap();
        }
    });
}

#[test]
fn a_loaded_remote_file_that_goes_missing_keeps_its_text() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        window
            .update(cx, |app, window, cx| {
                let iid = open_remote(app, pid, "/remote-project/a.rs", window, cx);
                for answer in [Some("loaded\n".to_string()), None] {
                    let answer = Ok(answer);
                    app.apply_remote_editor_content(
                        iid,
                        "/remote-project/a.rs",
                        answer,
                        window,
                        cx,
                    );
                }
                let editor = app.editors[&iid].read(cx);
                assert_eq!(editor.text(cx), "loaded\n");
                assert!(matches!(
                    editor.external_change(),
                    Some(ExternalChange::Deleted)
                ));
                assert_eq!(editor.save_block(), None);
            })
            .unwrap();
    });
}

/// **Keep open** lets the next save through, also after the pane has moved to
/// another window.
#[test]
fn keep_open_lets_a_save_replace_a_remote_file_that_cant_be_read() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        window
            .update(cx, |app, window, cx| {
                let iid = open_remote(app, pid, "/remote-project/a.rs", window, cx);
                let text = Ok(Some("opened\n".into()));
                app.apply_remote_editor_content(iid, "/remote-project/a.rs", text, window, cx);
                let editor = app.editors[&iid].clone();
                let reason = Unreadable::TooLarge;
                app.refuse_stale_save(iid, ExternalChange::Unavailable(reason.clone()), cx);
                assert_eq!(editor.read(cx).save_block(), Some(&reason));
                assert_eq!(editor.read(cx).kept_over(), None);

                editor.update(cx, |editor, cx| editor.keep_mine(cx));
                let moved =
                    EditorSnapshot::capture(&editor, cx).build(app.editor_config(), window, cx);
                assert_eq!(moved.read(cx).save_block(), None);
                assert_eq!(moved.read(cx).kept_over(), Some(reason));
                moved.update(cx, |editor, cx| editor.mark_saved("opened\n", cx));
                assert_eq!(moved.read(cx).kept_over(), None, "it was answered once");
            })
            .unwrap();
    });
}

/// Move pane `iid` to another window.
fn move_pane(app: &mut MuxelApp, iid: Uuid, window: &mut Window, cx: &mut App) {
    let moved = EditorSnapshot::capture(&app.editors[&iid], cx);
    let moved = moved.build(app.editor_config(), window, cx);
    app.editors.insert(iid, moved);
}

/// A pane with a host's file, saved on this computer by Save As.
fn saved_here(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Uuid {
    let pid = remote_project(cx, window);
    let folder = muxel_store::data_dir().unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    let here = folder.join("mode.txt");
    let iid = window
        .update(cx, |app, window, cx| {
            let iid = open_remote(app, pid, "/remote-project/mode.txt", window, cx);
            let text = Ok(Some("dev\n".into()));
            app.apply_remote_editor_content(iid, "/remote-project/mode.txt", text, window, cx);
            type_text(app, iid, "mine ", window, cx);
            // It's still a host's file after the move.
            move_pane(app, iid, window, cx);
            app.save_editor_as(iid, cx);
            iid
        })
        .unwrap();
    let picked = here.clone();
    cx.simulate_new_path_selection(|_| Some(picked));
    cx.run_until_parked();
    assert_eq!(std::fs::read_to_string(&here).unwrap(), "mine dev\n");
    iid
}

/// Save As writes on this computer, and the next save goes to the host. What was
/// saved here says nothing about the file there.
#[test]
fn a_local_save_as_never_counts_as_the_hosts_version() {
    with_app(|cx, window| {
        let iid = saved_here(cx, window);
        let folder = muxel_store::data_dir().unwrap();
        window
            .update(cx, |app, window, cx| {
                type_text(app, iid, "private ", window, cx);
                let editor = app.editors[&iid].clone();
                let known = editor.read(cx).known_text();
                let text = editor.read(cx).text(cx);
                // Stands for the host's file, which is compared in the same way.
                let there = folder.join("on-the-host.txt");
                for theirs in ["mine dev\n", "dev\n", ""] {
                    std::fs::write(&there, theirs).unwrap();
                    let mut known = known.lock().unwrap();
                    let change = integrations::save_local_text(&there, &mut known, None, &text);
                    let asks = matches!(
                        change.unwrap(),
                        Some(ExternalChange::Modified(now)) if now == theirs
                    );
                    assert!(asks, "it was saved over {theirs:?} on the host");
                }

                // **Reload** takes the host's version, not the file saved here.
                let theirs = ExternalChange::Modified("theirs\n".into());
                app.refuse_stale_save(iid, theirs, cx);
                editor.update(cx, |editor, cx| editor.reload_external_change(window, cx));
                assert_eq!(editor.read(cx).text(cx), "theirs\n");
            })
            .unwrap();
    });
}

/// Nor does it say that the host's file was empty. A page you emptied since then stays
/// unsaved after **Keep open**.
#[test]
fn a_page_emptied_after_a_local_save_as_stays_unsaved() {
    for moved in [false, true] {
        with_app(|cx, window| {
            let iid = saved_here(cx, window);
            window
                .update(cx, |app, window, cx| {
                    let all = 0..app.editors[&iid].read(cx).text(cx).len();
                    let input = app.editors[&iid].read(cx).input_for_test();
                    input.update(cx, |input, cx| {
                        input.replace_text_in_range(Some(all), "", window, cx);
                    });
                    if moved {
                        move_pane(app, iid, window, cx);
                    }
                    let reason = Unreadable::not_text(b"\xff\xfeh\0i\0");
                    let theirs = ExternalChange::Unavailable(reason.clone());
                    app.refuse_stale_save(iid, theirs, cx);
                    let editor = app.editors[&iid].clone();
                    editor.update(cx, |editor, cx| editor.keep_mine(cx));
                    let editor = editor.read(cx);
                    assert!(editor.is_dirty(cx), "moved: {moved}");
                    assert!(editor.unreadable().is_none(), "moved: {moved}");
                    assert_eq!(editor.kept_over(), Some(reason), "moved: {moved}");
                })
                .unwrap();
        });
    }
}

/// The buffer is only a placeholder until the file arrives: Save As would write
/// that over the file picked.
#[test]
fn save_as_waits_for_a_remote_file_to_arrive() {
    with_app(|cx, window| {
        let pid = remote_project(cx, window);
        window
            .update(cx, |app, window, cx| {
                let iid = open_remote(app, pid, "/remote-project/a.rs", window, cx);
                app.notifications.clear();
                app.save_editor_as(iid, cx);
                assert_eq!(app.notifications[0].title, "Save failed");
            })
            .unwrap();
        assert!(!cx.did_prompt_for_new_path(), "it asked where to save");
    });
}
