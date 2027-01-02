//! Saving an editor pane never replaces a file whose text the pane doesn't
//! have, and says why it didn't save. Its button and the save keys save that
//! pane, docked or popped out. Renaming a file loses neither its unsaved edits
//! nor another file.

use super::default_preset_tests::with_app;
use super::{
    ConfirmAction, EditorSnapshot, MuxelApp, OpenFocus, RenameOrigin, RenameTarget, ResourceOrigin,
    install_keybindings,
};
use crate::editor::{EditorView, ExternalChange, MAX_EDITOR_BYTES, Unreadable};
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

/// Rename the file at `path` in the file browser.
fn rename(
    app: &mut MuxelApp,
    path: PathBuf,
    name: &str,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) {
    let target = RenameTarget::File(path);
    app.start_rename(target, RenameOrigin::FileBrowser, String::new(), window, cx);
    app.rename_input.update(cx, |input, cx| {
        input.set_value(name.to_string(), window, cx);
    });
    app.commit_rename(window, cx);
}

fn type_in(editor: &Entity<EditorView>, window: &mut Window, cx: &mut Context<MuxelApp>) {
    editor.read(cx).input_for_test().update(cx, |input, cx| {
        input.replace_text_in_range(None, "typed ", window, cx);
    });
}

/// `root` as a folder dialog gives it. On Windows an opened file's path is
/// spelled another way.
fn as_picked(root: &Path) -> PathBuf {
    root.to_str().unwrap().trim_start_matches(r"\\?\").into()
}

#[test]
fn no_save_touches_a_file_the_pane_cant_show_as_text() {
    in_project(|app, root, window, cx| {
        let too_large = vec![b'a'; MAX_EDITOR_BYTES as usize + 1];
        let picture = b"\x89PNG\r\n\x1a\n";
        // "Chinese" in Big5: `.md`, but not in the encoding a save writes.
        let big5 = b"\xa4\xa4\xa4\xe5\n";
        for (name, bytes, reason) in [
            ("shot.png", &picture[..], Unreadable::not_text(picture)),
            ("big5.md", &big5[..], Unreadable::not_text(big5)),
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
fn a_renamed_file_keeps_its_unsaved_edits() {
    in_project(|app, root, window, cx| {
        for (folder, old, new) in [
            (root.to_path_buf(), "a.txt", "b.rs"),
            (as_picked(root), "c.txt", "d.rs"),
        ] {
            std::fs::write(root.join(old), "saved").unwrap();
            let (iid, editor) = open(app, root.join(old), window, cx);
            type_in(&editor, window, cx);
            editor.update(cx, |editor, cx| {
                editor.set_external_change(ExternalChange::Modified("theirs".into()), cx);
            });
            rename(app, folder.join(old), new, window, cx);

            let new = root.join(new);
            assert_eq!(std::fs::read_to_string(&new).unwrap(), "saved");
            let renamed = editor.read(cx);
            assert_eq!(renamed.path(), Some(new.as_path()));
            assert!(renamed.is_dirty(cx), "the edits count as saved");
            let notice = renamed.external_change();
            assert!(matches!(notice, Some(ExternalChange::Modified(_))));
            // Where a restart finds the pane's file.
            let pane = app.workspace.instance(iid).unwrap();
            assert_eq!(pane.editor_path.as_ref(), Some(&new));

            app.save_active_editor(window, cx);
            assert_eq!(std::fs::read_to_string(&new).unwrap(), "typed saved");
            assert!(!root.join(old).exists(), "saved under the old name");
        }
    });
}

#[test]
fn a_rename_never_replaces_another_file() {
    in_project(|app, root, window, cx| {
        let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
        let reason = "There is already a file or folder with that name.";
        let mut taken = vec![("a.txt", "b.txt", "b.txt")];
        if cfg!(windows) {
            // Rust lowercases these two names to the same one. Windows has them apart.
            taken.push(("\u{130}.txt", "i\u{307}.TXT", "i\u{307}.txt"));
        }
        for (old, new, other) in taken {
            std::fs::write(root.join(old), "old").unwrap();
            std::fs::write(root.join(other), "other").unwrap();
            rename(app, root.join(old), new, window, cx);
            assert_eq!((read(old), read(other)), ("old".into(), "other".into()));
            let said = app.notifications.remove(0);
            assert_eq!(said.title, format!("Couldn't rename “{old}” to “{new}”"));
            assert_eq!(said.subtitle, reason);
        }

        // The name it has, and that in another case, aren't another file's. Nor is
        // an accent typed the other way, which a Mac takes for the same.
        std::fs::write(root.join("x\u{3c3}"), "sigma").unwrap();
        std::fs::write(root.join("\u{e9}.txt"), "accent").unwrap();
        for (old, new) in [
            ("a.txt", "a.txt"),
            ("a.txt", "A.txt"),
            ("x\u{3c3}", "x\u{3a3}"),
            ("\u{e9}.txt", "E\u{301}.txt"),
        ] {
            rename(app, root.join(old), new, window, cx);
            assert!(app.notifications.is_empty(), "{new:?} was refused");
            let mut entries = std::fs::read_dir(root).unwrap().flatten();
            assert!(entries.any(|entry| entry.file_name() == new));
        }
        // Unless case counts here, and this makes a second file.
        std::fs::write(root.join("a.txt"), "second").unwrap();
        rename(app, root.join("A.txt"), "a.txt", window, cx);
        assert_eq!(read("a.txt"), "second");

        app.notifications.clear();
        // Two names of one file, which Unix leaves alone and calls a success.
        if cfg!(unix) {
            std::fs::hard_link(root.join("b.txt"), root.join("link.txt")).unwrap();
            rename(app, root.join("b.txt"), "link.txt", window, cx);
            assert_eq!(app.notifications.remove(0).subtitle, reason);
        }

        rename(app, root.join("gone.txt"), "c.txt", window, cx);
        let said = &app.notifications[0].title;
        assert_eq!(said, "Couldn't rename “gone.txt” to “c.txt”");
    });
}

#[test]
fn a_rename_keeps_a_file_in_its_folder() {
    in_project(|app, root, window, cx| {
        // Past the length Windows once had for a path.
        let docs = "docs".repeat(60);
        std::fs::create_dir(root.join(&docs)).unwrap();
        let folder = as_picked(root).join(&docs);
        std::fs::write(folder.join("a.txt"), "saved").unwrap();
        let (_, editor) = open(app, root.join(&docs).join("a.txt"), window, cx);
        type_in(&editor, window, cx);
        let mut names = vec!["../b.txt", "x/b.txt", "b.txt /", "..", "."];
        if cfg!(windows) {
            names.extend([r"..\b.txt", "a.txt:b", "C:b.txt"]);
        }
        for name in names {
            rename(app, folder.join("a.txt"), name, window, cx);
            let said = app.notifications.pop().expect(name);
            let reason = "Type a name, not a path. A rename doesn't move it.";
            assert_eq!(said.subtitle, reason, "{name}");
            assert!(folder.join("a.txt").exists(), "{name}");
        }

        // Windows drops the dot, and the editor saves where the file went.
        let typed = if cfg!(windows) { "b.txt." } else { "b.txt" };
        rename(app, folder.join("a.txt"), typed, window, cx);
        app.save_active_editor(window, cx);
        let entries = std::fs::read_dir(&folder).unwrap().flatten();
        let entries: Vec<_> = entries.map(|entry| entry.file_name()).collect();
        assert_eq!(entries, ["b.txt"]);
        let saved = std::fs::read_to_string(folder.join("b.txt")).unwrap();
        assert_eq!(saved, "typed saved");
    });
}

/// Another desktop's Save As points the pane at that file, and the editor here
/// still shows the old one.
#[test]
fn a_rename_leaves_an_editor_that_shows_another_file() {
    in_project(|app, root, window, cx| {
        let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();
        let (iid, editor) = open(app, root.join("a.txt"), window, cx);
        type_in(&editor, window, cx);
        app.workspace.instance_mut(iid).unwrap().editor_path = Some(root.join("b.txt"));
        rename(app, root.join("b.txt"), "c.txt", window, cx);
        app.save_editor(iid, window, cx);
        assert_eq!(
            (read("a.txt"), read("c.txt")),
            ("typed a".into(), "b".into())
        );
        // A restart opens the pane's own file.
        let pane = app.workspace.instance(iid).unwrap();
        assert_eq!(pane.editor_path, Some(root.join("c.txt")));
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_popped_out_pane_saves_under_its_files_new_name() {
    with_editor_window(|app, root, docked| {
        std::fs::write(root.join("a.txt"), "saved").unwrap();
        let iid = docked.update(|window, cx| {
            app.update(cx, |app, cx| {
                let (iid, editor) = open(app, root.join("a.txt"), window, cx);
                app.pop_out_instance(iid, window, cx);
                // Typing before the new window arrives must travel with the pane.
                type_in(&editor, window, cx);
                iid
            })
        });
        docked.run_until_parked();
        docked.update(|window, cx| {
            app.update(cx, |app, cx| {
                assert!(app.popouts.contains_key(&iid));
                rename(app, as_picked(root).join("a.txt"), "b.txt", window, cx);
                app.save_editor(iid, window, cx);
            })
        });
        let saved = std::fs::read_to_string(root.join("b.txt")).unwrap();
        assert_eq!(saved, "typed saved");
        assert!(!root.join("a.txt").exists(), "saved under the old name");
    });
}

#[cfg(windows)]
#[test]
fn typing_braces_and_newlines_only_inserts_the_characters_typed() {
    super::popout_lifecycle_tests::with_visual_app(|app, cx| {
        let editor = cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                let root = muxel_store::data_dir().unwrap();
                let pid = app.workspace.add_project(Project::new("project", &root));
                app.workspace.active_project = Some(pid);
                let (iid, editor) = open(app, root.join("main.rs"), window, cx);
                app.focus_instance(iid, window, cx);
                editor
            })
        });
        cx.run_until_parked();
        cx.simulate_input("{");
        assert_eq!(editor.read_with(cx, |ed, cx| ed.text(cx)), "{");
        cx.simulate_input("}");
        cx.simulate_keystrokes("left enter");
        assert_eq!(editor.read_with(cx, |ed, cx| ed.text(cx)), "{\n}");
        cx.simulate_keystrokes("ctrl-enter");
        assert_eq!(editor.read_with(cx, |ed, cx| ed.text(cx)), "{\n\n}");
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn the_save_keys_save_a_pane_docked_and_popped_out() {
    with_editor_window(|app, root, docked| {
        let path = root.join("notes.txt");
        let iid = docked.update(|window, cx| {
            app.update(cx, |app, cx| {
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
        types_and_saves(docked, "docked");
        docked.update(|window, cx| app.update(cx, |app, cx| app.pop_out_instance(iid, window, cx)));
        docked.run_until_parked();
        let popped_out = app.read_with(docked, |app, _| app.popouts[&iid].window);
        let mut popped_out = VisualTestContext::from_window(popped_out.into(), &docked.cx);
        types_and_saves(&mut popped_out, "popped out");
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn secondary_enter_bound_to_save_writes_the_file_without_adding_a_line() {
    with_editor_window(|app, root, docked| {
        let path = root.join("notes.txt");
        let key = if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        };
        let editor = docked.update(|window, cx| {
            let mut settings = Settings::default();
            settings.keybindings.push(muxel_core::KeyBindingCfg {
                action: "SaveFile".into(),
                keystroke: key.into(),
            });
            super::rebind_keys(&Settings::default(), &settings, cx);
            app.update(cx, |app, cx| {
                let (iid, editor) = open(app, path.clone(), window, cx);
                app.focus_instance(iid, window, cx);
                editor
            })
        });
        docked.run_until_parked();
        docked.simulate_input("draft");
        docked.simulate_keystrokes(key);
        assert_eq!(editor.read_with(docked, |ed, cx| ed.text(cx)), "draft");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "draft");
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn reopening_replace_keeps_the_replacement() {
    with_editor_window(|app, root, docked| {
        let path = root.join("notes.txt");
        std::fs::write(&path, "apple and apple").unwrap();
        let editor = docked.update(|window, cx| {
            app.update(cx, |app, cx| {
                let (iid, editor) = open(app, path.clone(), window, cx);
                app.focus_instance(iid, window, cx);
                editor
            })
        });
        docked.run_until_parked();

        // Open Replace, type query and replacement, then close Replace.
        docked.dispatch_action(gpui_component::input::Replace);
        docked.run_until_parked();
        docked.simulate_input("apple");
        docked.simulate_keystrokes("tab");
        docked.simulate_input("pear");
        docked.simulate_keystrokes("escape");
        docked.run_until_parked();

        // Reopen Replace and Replace All without retyping the replacement.
        docked.dispatch_action(gpui_component::input::Replace);
        docked.run_until_parked();
        docked.dispatch_action(gpui_component::input::ReplaceAll);
        docked.run_until_parked();

        assert_eq!(
            editor.read_with(docked, |ed, cx| ed.text(cx)),
            "pear and pear"
        );
    });
}

fn with_editor_window(run: impl FnOnce(&Entity<MuxelApp>, &Path, &mut VisualTestContext)) {
    let root = std::env::temp_dir().join(format!("muxel-editor-keys-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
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
    app.update(&mut docked, |app, _| {
        app.show_terms = false;
        app.show_workspace_selector = false;
        app.current_workspace = Some(Uuid::new_v4());
        let pid = app.workspace.add_project(Project::new("project", &root));
        app.workspace.active_project = Some(pid);
    });
    run(&app, &root, &mut docked);
    // The app and its tasks go first, then its files, then the lease.
    drop((app, docked, cx));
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
