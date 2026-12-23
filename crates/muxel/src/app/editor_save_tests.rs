//! Saving an editor pane never replaces a file whose text the pane doesn't
//! have, and says why it didn't save. Its button and the save keys save that
//! pane, docked or popped out.

use super::default_preset_tests::with_app;
use super::{
    ConfirmAction, EditorSnapshot, MuxelApp, OpenFocus, ResourceOrigin, install_keybindings,
};
use crate::editor::{EditorView, MAX_EDITOR_BYTES, Unreadable};
use crate::theme;
use gpui::{
    AppContext as _, Context, Entity, EntityInputHandler, TestAppContext, VisualTestContext, Window,
};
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
            assert!(!editor.read(cx).can_save(), "{name} has a Save button");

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

#[test]
fn a_panes_save_button_saves_that_pane_only() {
    in_project(|app, root, window, cx| {
        let panes = ["a.txt", "b.txt"].map(|name| {
            let (iid, editor) = open(app, root.join(name), window, cx);
            editor.read(cx).input_for_test().update(cx, |input, cx| {
                input.replace_text_in_range(None, name, window, cx);
            });
            assert!(editor.read(cx).can_save(), "{name}");
            (iid, editor)
        });
        assert_eq!(app.active_instance, Some(panes[1].0));
        app.save_editor(panes[0].0, window, cx);
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "a.txt"
        );
        assert!(!root.join("b.txt").exists());
        assert!(panes[1].1.read(cx).is_dirty(cx));
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn the_save_keys_save_a_pane_docked_and_popped_out() {
    let root = std::env::temp_dir().join(format!("muxel-editor-keys-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let storage = muxel_store::test_support::set_root(root.clone());
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
        install_keybindings(&Settings::default(), cx);
    });
    let mut app = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| MuxelApp::new(window, cx));
        app = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let app = app.unwrap();
    let mut docked = VisualTestContext::from_window(window.into(), &cx);
    let path = root.join("notes.txt");
    let iid = docked.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.show_terms = false;
            app.show_workspace_selector = false;
            app.current_workspace = Some(Uuid::new_v4());
            let pid = app.workspace.add_project(Project::new("project", &root));
            app.workspace.active_project = Some(pid);
            let (iid, _) = open(app, path.clone(), window, cx);
            app.focus_instance(iid, window, cx);
            iid
        })
    });
    let types_and_saves = |visual: &mut VisualTestContext, shown: &str| {
        let keys = [
            "ctrl-s",
            #[cfg(target_os = "macos")]
            "cmd-s",
        ];
        for key in keys {
            visual.run_until_parked();
            visual.update(|window, cx| {
                let _ = window.draw(cx);
            });
            let before = std::fs::read_to_string(&path).unwrap_or_default();
            visual.simulate_input("x");
            visual.simulate_keystrokes(key);
            let after = std::fs::read_to_string(&path).unwrap_or_default();
            assert_eq!(after.len(), before.len() + 1, "{key}, {shown}");
        }
    };
    types_and_saves(&mut docked, "docked");
    let popped_out = docked.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.pop_out_instance(iid, window, cx);
            app.popouts[&iid].window
        })
    });
    let mut popped_out = VisualTestContext::from_window(popped_out.into(), &cx);
    types_and_saves(&mut popped_out, "popped out");
    // The app and its tasks go first, then its files, then the lease.
    drop((app, docked, popped_out, cx));
    std::fs::remove_dir_all(root).unwrap();
    drop(storage);
}

/// Cmd+S is the Mac's own, so nobody asked for it here: it gives way to a
/// shortcut the user put there, and to a terminal.
#[cfg(target_os = "macos")]
#[test]
fn cmd_s_saves_unless_the_user_or_a_terminal_has_it() {
    let bound = |settings: &Settings, context: &str| {
        let cx = TestAppContext::single();
        cx.update(|cx| {
            install_keybindings(settings, cx);
            let keys = [gpui::Keystroke::parse("cmd-s").unwrap()];
            let context = [gpui::KeyContext::parse(context).unwrap()];
            let keymap = cx.key_bindings();
            let (found, _) = keymap.borrow().bindings_for_input(&keys, &context);
            found.first().map(|binding| binding.action().name())
        })
    };
    let mut settings = Settings::default();
    assert_eq!(bound(&settings, "Input"), Some("muxel::SaveFile"));
    assert_eq!(bound(&settings, "Terminal"), None);
    settings.keybindings.push(muxel_core::KeyBindingCfg {
        action: "SplitRight".into(),
        keystroke: "cmd-s".into(),
    });
    assert_eq!(bound(&settings, "Input"), Some("muxel::SplitRight"));
}
