//! What you typed in an editor stays when a pane is closed on another computer.

use super::{
    ConfirmAction, DropZone, EditorSnapshot, EditorView, ExternalChange, MuxelApp, NotifKind,
    Notification, PlacementMode, RedockAnchor, RenameTarget, SnippetTarget,
    moved_editor_tests::give_window, remote_editor_tests::with_app,
};
use gpui::{
    AppContext as _, Context, EntityInputHandler, Point, TestAppContext, Window, WindowHandle,
};
use muxel_core::{
    Instance, PaneNode, Project, RemoteLayout, SplitDirection, add_tab, move_tab_to, remove, split,
};
use std::path::PathBuf;
use uuid::Uuid;

/// A project whose layout is shared with another computer: `notes.md` in a pane beside
/// `main.rs`, which has `todo.md` as a second tab.
struct Shared {
    root: PathBuf,
    pid: Uuid,
    notes: Uuid,
    todo: Uuid,
}

impl Shared {
    fn open(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Self {
        let root = muxel_store::data_dir().unwrap().join("project");
        std::fs::create_dir_all(root.join(".muxel")).unwrap();
        for name in ["main.rs", "notes.md", "todo.md"] {
            std::fs::write(root.join(name), "saved").unwrap();
        }
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.use_tmux = true;
                let pid = app.workspace.add_project(Project::new("shared", &root));
                app.workspace.active_project = Some(pid);
                let panes = ["main.rs", "notes.md", "todo.md"]
                    .map(|name| Instance::editor(pid, Some(root.join(name))));
                let [main, notes, todo] = [0, 1, 2].map(|i| panes[i].id);
                let mut layout = Some(PaneNode::leaf(main));
                split(&mut layout, main, SplitDirection::Horizontal, notes);
                add_tab(&mut layout, main, todo);
                let project = app.workspace.project_mut(pid).unwrap();
                project.layout = layout;
                project.layout_updated_at = Some(1);
                let shared = Self {
                    root: root.clone(),
                    pid,
                    notes,
                    todo,
                };
                for pane in panes {
                    let iid = pane.id;
                    app.workspace.add_instance(pane);
                    app.spawn_project_pane(iid, window, cx);
                }
                app.remote_synced.insert(pid);
                shared.is_there_too(app);
                shared
            })
            .unwrap()
    }

    /// The other computer has this layout too now.
    fn is_there_too(&self, app: &mut MuxelApp) {
        let key = self.layout(app).content_key();
        app.seed_adopted_layout(self.pid, key);
    }

    /// The layout as this computer shares it.
    fn layout(&self, app: &MuxelApp) -> RemoteLayout {
        app.sync_capture(self.pid, 1).unwrap()
    }

    fn type_in(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, editor: Uuid) {
        window
            .update(cx, |app, window, cx| {
                app.focus_instance(editor, window, cx);
                let input = app.editors[&editor].read(cx).input_for_test();
                input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, "typed, ", window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
    }

    /// Another computer saves `layout` without the panes `closed`. Returns its content.
    fn save_elsewhere(&self, mut layout: RemoteLayout, closed: &[Uuid], revision: u64) -> String {
        for &iid in closed {
            assert!(remove(&mut layout.layout, iid));
            layout.instances.retain(|pane| pane.id != iid);
        }
        layout.updated_at = revision;
        std::fs::write(self.root.join(".muxel/workspace.json"), layout.to_json()).unwrap();
        layout.content_key()
    }

    /// The other computer's layout comes in while `app` is in the middle of something.
    fn comes_in(&self, app: &mut MuxelApp, window: &mut Window, cx: &mut Context<MuxelApp>) {
        let json = std::fs::read_to_string(self.root.join(".muxel/workspace.json")).unwrap();
        assert!(app.poll_peer_layout(self.pid, &json, window, cx));
    }

    /// Look at what the other computer saved, as muxel does every few seconds.
    fn look(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| app.fetch_remote_layouts(window, cx))
            .unwrap();
        cx.run_until_parked();
    }

    /// Quit muxel and start it again with what it saved.
    fn restart(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| {
                let id = Uuid::new_v4();
                app.current_workspace = Some(id);
                assert!(app.save_workspace_now());
                let saved = muxel_store::workspace_doc_path(id).unwrap();
                *app = MuxelApp::new(window, cx);
                app._status_timer = gpui::Task::ready(());
                app.use_tmux = true;
                let saved = muxel_store::load_workspace_from(&saved).unwrap();
                app.restore(saved, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn panes(&self, app: &MuxelApp) -> Vec<Uuid> {
        app.workspace.project(self.pid).unwrap().instances()
    }

    /// The pane that only this computer has.
    fn kept(&self, app: &MuxelApp) -> Option<Uuid> {
        let mut panes = app.workspace.instances.iter();
        let pane = panes.find(|pane| pane.only_here.is_some())?.id;
        self.panes(app).contains(&pane).then_some(pane)
    }

    /// What `editor` holds, if it's open in the project.
    fn text(&self, app: &MuxelApp, editor: Uuid, cx: &gpui::App) -> Option<String> {
        app.workspace.instance(editor)?;
        let panes = self.panes(app);
        let view = app
            .editors
            .get(&editor)
            .filter(|_| panes.contains(&editor))?;
        Some(view.read(cx).text(cx))
    }
}

#[test]
fn unsaved_text_stays_when_its_pane_is_closed_on_another_computer() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes, todo) = (shared.pid, shared.notes, shared.todo);
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();

        // Closed there, one after the other, and then opened again. Only the first has unsaved
        // text here.
        let mut stayed = None;
        for (revision, closed) in (2..).zip([&[notes][..], &[notes, todo], &[]]) {
            let theirs = shared.save_elsewhere(first.clone(), closed, revision);
            shared.look(cx, window);
            window
                .read_with(cx, |app, cx| {
                    let kept = shared.kept(app).expect("it stays open");
                    assert_eq!(*stayed.get_or_insert(kept), kept, "{revision}");
                    let text = shared.text(app, kept, cx);
                    assert_eq!(text.as_deref(), Some("typed, saved"), "{revision}");
                    // The others are as they are there. Theirs is an editor of its own.
                    for pane in [notes, todo] {
                        let text = shared.text(app, pane, cx);
                        let there = (!closed.contains(&pane)).then_some("saved");
                        assert_eq!(text.as_deref(), there, "{revision}");
                    }
                    // Nothing is sent back.
                    assert_eq!(shared.layout(app).content_key(), theirs, "{revision}");
                    assert!(!app.remote_push_due.contains_key(&pid), "{revision}");
                    let said = app.notifications.iter();
                    let said = said.filter(|note| note.title == "Editor kept open");
                    let said: Vec<_> = said.map(|note| note.subtitle.as_str()).collect();
                    assert!(matches!(said[..], [one] if one.contains("notes.md")));
                })
                .unwrap();
        }
    });
}

/// Someone has the editor open here, in every way there is, when it's closed on the other
/// computer.
#[test]
fn all_that_was_noted_about_a_pane_is_about_the_editor_that_stayed() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes, todo) = (shared.pid, shared.notes, shared.todo);
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        shared.save_elsewhere(first, &[notes], 2);
        window
            .update(cx, |app, window, cx| {
                app.maximized = Some(notes);
                app.rename = Some(RenameTarget::Instance(notes));
                app.place_menu = Some((notes, PlacementMode::Tab, Point::default()));
                app.tab_drop = Some((notes, 0));
                app.pane_drop = Some((notes, DropZone::Left));
                for target in [&mut app.palette_target, &mut app.snippets_menu_target] {
                    let (iid, launch) = (notes, None);
                    *target = Some(SnippetTarget { iid, launch });
                }
                app.notifications.push(Notification {
                    id: Uuid::new_v4(),
                    instance: Some(notes),
                    kind: NotifKind::Error,
                    title: String::new(),
                    subtitle: String::new(),
                    words: None,
                    browser: None,
                });
                // Another editor is about to dock beside it.
                let editor = EditorSnapshot::capture(&app.editors[&todo], cx);
                let (sibling, index) = (notes, 0);
                let beside = RedockAnchor::Tab { sibling, index };
                app.pending_editor_redock
                    .push((Uuid::new_v4(), editor, beside));
                app.request_close_instance(notes, cx);

                shared.comes_in(app, window, cx);
                let kept = shared.kept(app).expect("it stays open");
                assert_eq!(shared.text(app, kept, cx).unwrap(), "typed, saved");
                assert!(!app.editors.contains_key(&notes));
                let asked = app.confirm.as_ref().map(|confirm| &confirm.action);
                let Some(ConfirmAction::SaveEditorBeforeClose { iid: asked, rest }) = asked else {
                    panic!("the question is gone");
                };
                assert_eq!(rest[..], [kept]);
                assert!(app.rename == Some(RenameTarget::Instance(kept)));
                let RedockAnchor::Tab { sibling, .. } = app.pending_editor_redock[0].2 else {
                    panic!("it has no place to dock");
                };
                let project = app.workspace.project(pid).unwrap();
                let typed_in = &app.keyboard_panes[&window.window_handle().window_id()];
                let notified = app.notifications.iter().find(|note| note.title.is_empty());
                let snippets = [&app.palette_target, &app.snippets_menu_target]
                    .map(|target| target.as_ref().map(|target| target.iid));
                for (role, pane) in [
                    ("asked about", Some(*asked)),
                    ("docked beside", Some(sibling)),
                    ("last used", project.last_focused_instance),
                    ("typed in", typed_in.iid),
                    ("active", app.active_instance),
                    ("maximized", app.maximized),
                    ("notified about", notified.and_then(|note| note.instance)),
                    ("palette", snippets[0]),
                    ("snippets", snippets[1]),
                    ("menu", app.place_menu.map(|(pane, ..)| pane)),
                    ("dropped on tab", app.tab_drop.map(|(pane, _)| pane)),
                    ("dropped on pane", app.pane_drop.map(|(pane, _)| pane)),
                ] {
                    assert_eq!(pane, Some(kept), "{role}");
                }
                // What it saves has nothing of the old one either.
                let saved = serde_json::to_string(&app.workspace).unwrap();
                assert!(!saved.contains(&notes.to_string()));
            })
            .unwrap();
    });
}

#[test]
fn an_editor_that_stayed_saves_and_closes_beside_the_one_that_came_back() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes) = (shared.pid, shared.notes);
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        shared.save_elsewhere(first.clone(), &[notes], 2);
        shared.look(cx, window);
        let theirs = shared.save_elsewhere(first, &[], 3);
        shared.look(cx, window);
        window
            .update(cx, |app, window, cx| {
                let kept = shared.kept(app).expect("it stays open");
                app.request_close_instance(kept, cx);
                let asked = app.confirm.take().map(|confirm| confirm.action);
                assert!(matches!(
                    asked,
                    Some(ConfirmAction::SaveEditorBeforeClose { iid, .. }) if iid == kept
                ));
                app.save_editor(kept, window, cx);
                let saved = std::fs::read_to_string(shared.root.join("notes.md")).unwrap();
                assert_eq!(saved, "typed, saved");
                app.request_close_instance(kept, cx);
                assert!(app.confirm.is_none());
            })
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert_eq!(shared.kept(app), None);
                assert!(shared.panes(app).contains(&notes));
                assert_eq!(shared.layout(app).content_key(), theirs);
                assert!(!app.remote_push_due.contains_key(&pid));
            })
            .unwrap();
    });
}

/// The other computer's layout comes in between the answer and the end of the save.
#[test]
fn an_editor_that_is_saved_and_closed_closes_after_it_was_closed_elsewhere_too() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let notes = shared.notes;
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        shared.save_elsewhere(first, &[notes], 2);
        window
            .update(cx, |app, window, cx| {
                app.save_editor_before_close(notes, vec![notes], cx);
                shared.comes_in(app, window, cx);
                assert!(shared.kept(app).is_some(), "it has unsaved text until then");
            })
            .unwrap();
        cx.run_until_parked();
        let saved = std::fs::read_to_string(shared.root.join("notes.md")).unwrap();
        assert_eq!(saved, "typed, saved");
        let kept = window.read_with(cx, |app, _| shared.kept(app)).unwrap();
        assert_eq!(kept, None);
    });
}

/// Before you pick a name, the project also moves to another window, which builds its editors
/// again, and the other computer opens the pane again.
#[test]
fn save_as_finds_its_editor_after_the_pane_was_closed_elsewhere() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let notes = shared.notes;
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        window
            .update(cx, |app, window, cx| {
                app.save_editor_as(notes, cx);
                let editor = EditorSnapshot::capture(&app.editors[&notes], cx);
                let editor = editor.build(app.editor_config(), window, cx);
                app.editors.insert(notes, editor);
            })
            .unwrap();
        for (revision, closed) in (2..).zip([&[notes][..], &[]]) {
            shared.save_elsewhere(first.clone(), closed, revision);
            shared.look(cx, window);
        }
        let copy = shared.root.join("copy.md");
        let picked = copy.clone();
        cx.simulate_new_path_selection(|_| Some(picked));
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "typed, saved");
        window
            .read_with(cx, |app, cx| {
                let kept = shared.kept(app).expect("it stays open");
                assert!(!app.editors[&kept].read(cx).is_dirty(cx));
                for (pane, file) in [(kept, &copy), (notes, &shared.root.join("notes.md"))] {
                    let pane = app.workspace.instance(pane).unwrap();
                    assert_eq!(pane.editor_path.as_ref(), Some(file));
                }
            })
            .unwrap();
    });
}

/// It has been typed in before its file came from the host, so what comes goes with the choice
/// which one to keep.
#[test]
fn a_file_that_was_loading_from_its_host_comes_to_the_editor_that_stayed() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let notes = shared.notes;
        let path = shared.root.join("notes.md");
        let since = window
            .update(cx, |app, window, cx| {
                let (path, config) = (Some(path.clone()), app.editor_config());
                let editor = cx.new(|cx| EditorView::open_remote(path, config, window, cx));
                app.editors.insert(notes, editor);
                app.kept_panes.len()
            })
            .unwrap();
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        shared.save_elsewhere(first, &[notes], 2);
        shared.look(cx, window);
        window
            .update(cx, |app, window, cx| {
                let kept = shared.kept(app).expect("it stays open");
                assert!(app.editors[&kept].read(cx).remote_pending());
                let (path, came) = (path.to_string_lossy(), Ok(Some("saved".into())));
                let pane = app.remote_text_came(notes, since, &path, came, window, cx);
                assert_eq!(pane, kept);
                let editor = app.editors[&kept].read(cx);
                assert!(!editor.remote_pending());
                assert_eq!(editor.text(cx), "typed, ");
                assert!(matches!(
                    editor.external_change(),
                    Some(ExternalChange::Modified(text)) if text == "saved"
                ));
            })
            .unwrap();
    });
}

/// It's a tab between two others here. The tab that is in front there stays there.
#[test]
fn going_to_an_editor_that_stayed_changes_no_tab_on_the_other_computer() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes, todo) = (shared.pid, shared.notes, shared.todo);
        let main = window
            .update(cx, |app, _, _| {
                let main = shared.panes(app)[0];
                let project = app.workspace.project_mut(pid).unwrap();
                assert!(move_tab_to(&mut project.layout, notes, main, 1));
                shared.is_there_too(app);
                main
            })
            .unwrap();
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        shared.save_elsewhere(first, &[notes], 2);
        shared.look(cx, window);
        window
            .update(cx, |app, window, cx| {
                let kept = shared.kept(app).expect("it stays open");
                for tab in [main, todo] {
                    app.focus_instance(tab, window, cx);
                    let theirs = shared.layout(app).content_key();
                    app.focus_instance(kept, window, cx);
                    assert_eq!(shared.layout(app).content_key(), theirs);
                }
            })
            .unwrap();
    });
}

/// It was closed on the other computer, so a restart here doesn't open it there again.
#[test]
fn an_editor_that_stayed_is_only_open_here_after_a_restart_too() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes, todo) = (shared.pid, shared.notes, shared.todo);
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        let mut theirs = shared.save_elsewhere(first.clone(), &[notes], 2);
        shared.look(cx, window);
        shared.restart(cx, window);
        for revision in [2, 3] {
            window
                .read_with(cx, |app, _| {
                    assert!(shared.kept(app).is_some(), "{revision}");
                    assert_eq!(shared.panes(app).contains(&todo), revision == 2);
                    assert_eq!(shared.layout(app).content_key(), theirs, "{revision}");
                    assert!(!app.remote_push_due.contains_key(&pid), "{revision}");
                })
                .unwrap();
            // Then another pane is closed there.
            theirs = shared.save_elsewhere(first.clone(), &[notes, todo], 3);
            shared.look(cx, window);
        }
    });
}

#[test]
fn unsaved_text_stays_when_its_project_connects_again() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes, todo) = (shared.pid, shared.notes, shared.todo);
        shared.type_in(cx, window, notes);
        shared.type_in(cx, window, todo);
        // Meanwhile one of the two was closed on another computer.
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        shared.save_elsewhere(first, &[notes], 2);
        window
            .update(cx, |app, window, cx| app.reconnect_project(pid, window, cx))
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, cx| {
                let kept = shared.kept(app).expect("it stays open");
                for editor in [kept, todo] {
                    let text = shared.text(app, editor, cx);
                    assert_eq!(text.as_deref(), Some("typed, saved"));
                }
                assert!(app.workspace.instance(notes).is_none());
                assert_eq!(app.workspace.instances.len(), 3);
            })
            .unwrap();
    });
}

/// The main window is minimized, so the editors of a project window you closed are still on
/// their way to it.
#[test]
fn unsaved_text_stays_while_it_moves_to_the_main_window() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes) = (shared.pid, shared.notes);
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        shared.save_elsewhere(first, &[notes], 2);
        window
            .update(cx, |app, window, cx| {
                give_window(app, pid, window, cx);
                app.handle_secondary_closed(window.window_handle().window_id(), cx);
                assert!(!app.editors.contains_key(&notes), "it's on its way");
                shared.comes_in(app, window, cx);
                app.drain_editor_redocks(window, cx);
                let kept = shared.kept(app).expect("it stays open");
                let text = shared.text(app, kept, cx);
                assert_eq!(text.as_deref(), Some("typed, saved"));
            })
            .unwrap();
    });
}

/// Its window has gone on to another project, the main window is still minimized, and another
/// computer closed the pane beside it.
#[test]
fn unsaved_text_stays_when_its_project_connects_again_after_leaving_its_window() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes, todo) = (shared.pid, shared.notes, shared.todo);
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        window
            .update(cx, |app, window, cx| {
                let other = Project::new("other", shared.root.join("other"));
                let other = app.workspace.add_project(other);
                give_window(app, pid, window, cx);
                let id = window.window_handle().window_id();
                app.repoint_secondary_window(id, other, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        shared.save_elsewhere(first, &[todo], 2);
        window
            .update(cx, |app, window, cx| app.reconnect_project(pid, window, cx))
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, cx| {
                assert!(app.workspace.instance(todo).is_none(), "it went on");
                let text = shared.text(app, notes, cx);
                assert_eq!(text.as_deref(), Some("typed, saved"));
            })
            .unwrap();
    });
}
