//! Saving an editor pane never replaces a file whose text the pane doesn't
//! have, and says why it didn't save.

use super::default_preset_tests::with_app;
use super::{ConfirmAction, EditorSnapshot, MuxelApp, OpenFocus, ResourceOrigin};
use crate::editor::{EditorView, MAX_EDITOR_BYTES, Unreadable};
use gpui::{Context, Entity, EntityInputHandler, Window};
use muxel_core::{Project, Settings};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Run in the app with an empty project folder, removed afterwards.
fn in_project(run: impl FnOnce(&mut MuxelApp, &Path, &mut Window, &mut Context<MuxelApp>)) {
    let root = std::env::temp_dir().join(format!("muxel-editor-save-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    with_app(&Settings::default(), |app, window, cx| {
        let pid = app.workspace.add_project(Project::new("project", &root));
        app.workspace.active_project = Some(pid);
        run(app, &root, window, cx);
    });
    let _ = std::fs::remove_dir_all(&root);
}

fn open(
    app: &mut MuxelApp,
    path: PathBuf,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> (Uuid, Entity<EditorView>) {
    let pid = app.workspace.active_project.unwrap();
    let origin = ResourceOrigin::Chrome { near: None };
    let iid = app
        .open_editor_at(pid, Some(path), origin, OpenFocus::Focus, window, cx)
        .unwrap();
    (iid, app.editors[&iid].clone())
}

#[test]
fn no_save_touches_a_file_the_pane_cant_show_as_text() {
    in_project(|app, root, window, cx| {
        let too_large = vec![b'a'; MAX_EDITOR_BYTES as usize + 1];
        for (name, bytes, reason) in [
            ("shot.png", &b"\x89PNG\r\n\x1a\n"[..], Unreadable::NotText),
            // "Chinese" in Big5: `.md`, but not in the encoding a save writes.
            ("big5.md", &b"\xa4\xa4\xa4\xe5\n"[..], Unreadable::NotText),
            ("big.log", &too_large[..], Unreadable::TooLarge),
        ] {
            let path = root.join(name);
            std::fs::write(&path, bytes).unwrap();
            let (iid, editor) = open(app, path.clone(), window, cx);
            assert_eq!(editor.read(cx).unreadable(), Some(&reason), "{name}");

            let too_large = reason == Unreadable::TooLarge;
            let said = |app: &mut MuxelApp, when: &str| {
                let dialog = app.confirm.take().map(|pending| pending.action);
                let shown = matches!(dialog, Some(ConfirmAction::FileTooLarge(id)) if id == iid);
                assert_eq!(shown, too_large, "{name}: a dialog on {when}");
                std::mem::take(&mut app.notifications)
                    .iter()
                    .any(|n| n.title == "Save failed" && n.subtitle.starts_with(name))
            };
            assert!(!said(app, "opening"), "{name} only opened");
            app.save_active_editor(window, cx);
            assert_eq!(said(app, "Save"), !too_large, "{name}");
            app.save_as_active_editor(window, cx);
            assert_eq!(said(app, "Save As"), !too_large, "{name}");
            app.save_editor_before_close(iid, Vec::new(), cx);
            assert_eq!(said(app, "closing"), !too_large, "{name}");

            // A pane moved to another window is rebuilt there, still blocked.
            let moved = EditorSnapshot::capture(&editor, cx).build(app.editor_config(), window, cx);
            assert_eq!(moved.read(cx).save_block(), Some(&reason), "{name}");
            assert!(std::fs::read(&path).unwrap() == bytes, "{name} changed");
        }
    });
}

#[test]
fn any_file_of_utf8_text_still_saves() {
    in_project(|app, root, window, cx| {
        for name in ["Makefile", ".env", "icon.svg", "notes.md", "new.txt"] {
            let path = root.join(name);
            if name != "new.txt" {
                std::fs::write(&path, "一\r\n").unwrap();
            }
            let before = std::fs::read_to_string(&path).unwrap_or_default();
            let (_, editor) = open(app, path.clone(), window, cx);
            editor.read(cx).input_for_test().update(cx, |input, cx| {
                input.replace_text_in_range(None, "typed ", window, cx);
            });
            app.save_active_editor(window, cx);
            assert!(!editor.read(cx).is_dirty(cx), "{name}");
            let after = std::fs::read_to_string(&path).unwrap();
            assert_eq!(after, format!("typed {before}"), "{name}");
            assert!(app.confirm.is_none(), "{name}");
        }
    });
}

#[test]
fn a_failed_save_says_so_and_keeps_the_edits() {
    in_project(|app, root, window, cx| {
        let folder = root.join("gone");
        std::fs::create_dir(&folder).unwrap();
        let (_, editor) = open(app, folder.join("a.txt"), window, cx);
        editor.read(cx).input_for_test().update(cx, |input, cx| {
            input.replace_text_in_range(None, "typed", window, cx);
        });
        std::fs::remove_dir(&folder).unwrap();
        app.notifications.clear();
        app.save_active_editor(window, cx);
        assert_eq!(app.notifications[0].title, "Save failed");
        assert!(editor.read(cx).is_dirty(cx));
        assert_eq!(editor.read(cx).text(cx), "typed");
    });
}
