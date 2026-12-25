//! Saving over a file on this computer that something else changed asks first, in
//! every way to save, and over one that didn't change it never does.

use super::remote_editor_tests::with_app;
use super::{EditorSnapshot, ExternalChange, MuxelApp, OpenFocus, ResourceOrigin};
use crate::editor::{EditorView, MAX_EDITOR_BYTES, read_disk_change};
use gpui::{Context, EntityInputHandler, TestAppContext, Window, WindowHandle};
use muxel_core::Project;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use uuid::Uuid;

/// The app with `notes.txt` open in editor `iid`. The poll that looks at open files
/// runs only in `polled`, as when a save comes before its next turn.
struct Notes<'a> {
    cx: &'a mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    iid: Uuid,
    path: PathBuf,
}

#[derive(Clone, Copy, Debug)]
enum Way {
    Save,
    /// Save As, and picking the file that's open.
    SaveAs,
    /// **Save** in the question that closing asks.
    Close,
}

impl Notes<'_> {
    fn open(text: &str, run: impl FnOnce(&mut Notes)) {
        with_app(|cx, window| {
            let update = window.update(cx, |app, window, cx| {
                let root = muxel_store::data_dir().unwrap().join("project");
                std::fs::create_dir_all(&root).unwrap();
                let pid = app.workspace.add_project(Project::new("project", &root));
                app.workspace.active_project = Some(pid);
                let path = root.join("notes.txt");
                std::fs::write(&path, text).unwrap();
                let origin = ResourceOrigin::Chrome { near: None };
                let opened = Some(path.clone());
                let iid = app.open_editor_at(pid, opened, origin, OpenFocus::Focus, window, cx);
                (iid.unwrap(), path)
            });
            let (iid, path) = update.unwrap();
            run(&mut Notes {
                cx,
                window,
                iid,
                path,
            });
        });
    }

    fn editor<R>(
        &mut self,
        run: impl FnOnce(&mut EditorView, &mut Window, &mut Context<EditorView>) -> R,
    ) -> R {
        let iid = self.iid;
        let update = self.window.update(self.cx, |app, window, cx| {
            app.editors[&iid]
                .clone()
                .update(cx, |editor, cx| run(editor, window, cx))
        });
        update.unwrap()
    }

    fn types(&mut self, text: &str) {
        self.editor(|editor, window, cx| {
            editor.input_for_test().update(cx, |input, cx| {
                input.replace_text_in_range(None, text, window, cx);
            })
        });
    }

    /// Save, and return what the "Save failed" notices said.
    fn save(&mut self, way: Way) -> Vec<String> {
        let iid = self.iid;
        let update = self.window.update(self.cx, |app, window, cx| {
            app.notifications.clear();
            match way {
                Way::Save => app.save_editor(iid, window, cx),
                Way::SaveAs => app.save_editor_as(iid, cx),
                Way::Close => {
                    app.request_close_instance(iid, cx);
                    app.run_confirm(window, cx);
                }
            }
        });
        update.unwrap();
        // With nothing to save it refuses before it asks where.
        if self.cx.did_prompt_for_new_path() {
            let path = self.path.clone();
            self.cx.simulate_new_path_selection(|_| Some(path));
        }
        self.cx.run_until_parked();
        let read = self.window.read_with(self.cx, |app, _| {
            let failed = app
                .notifications
                .iter()
                .filter(|n| n.title == "Save failed");
            failed.map(|n| n.subtitle.to_string()).collect()
        });
        read.unwrap()
    }

    /// Move the pane to another window.
    fn moves(&mut self) {
        let iid = self.iid;
        let moved = self.window.update(self.cx, |app, window, cx| {
            let snapshot = EditorSnapshot::capture(&app.editors[&iid], cx);
            let moved = snapshot.build(app.editor_config(), window, cx);
            app.editors.insert(iid, moved);
        });
        moved.unwrap();
    }

    fn on_disk(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap()
    }

    /// Something else, an agent say, writes the file.
    fn rewritten(&self, text: impl AsRef<[u8]>) {
        std::fs::write(&self.path, text).unwrap();
    }

    /// The file gets a new time, and holds what it did.
    fn touched(&self) {
        let file = std::fs::File::options().write(true).open(&self.path);
        let file = file.unwrap();
        let before = file.metadata().unwrap().modified().unwrap();
        file.set_modified(before + Duration::from_secs(60)).unwrap();
    }

    /// The poll looks at the open files.
    fn polled(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(500));
        self.cx.run_until_parked();
    }
}

#[test]
fn no_save_replaces_what_somebody_else_wrote_without_asking() {
    for way in [Way::Save, Way::SaveAs, Way::Close] {
        Notes::open("one\n", |notes| {
            notes.types("mine ");
            notes.rewritten("theirs\n");
            // It asks until there's an answer, and nothing closes meanwhile.
            for _ in 0..2 {
                let failed = notes.save(way);
                assert_eq!(notes.on_disk(), "theirs\n", "{way:?}");
                assert_eq!(failed.len(), 1, "{way:?}: {failed:?}");
                assert!(failed[0].contains("Reload or Keep mine"), "{failed:?}");
                notes.editor(|editor, _, cx| {
                    let asked = editor.external_change();
                    assert!(
                        matches!(asked, Some(ExternalChange::Modified(text)) if text == "theirs\n")
                    );
                    assert!(editor.is_dirty(cx));
                    assert_eq!(editor.text(cx), "mine one\n");
                });
                let iid = notes.iid;
                let open = notes
                    .window
                    .read_with(notes.cx, |app, _| app.workspace.instance(iid).is_some());
                assert!(open.unwrap(), "{way:?} closed the pane");
            }
            // **Keep mine** is about the version it was shown with, and no later one.
            notes.editor(|editor, _, cx| editor.keep_mine(cx));
            notes.rewritten("theirs, once more\n");
            assert_eq!(notes.save(way).len(), 1, "{way:?}");
            assert_eq!(notes.on_disk(), "theirs, once more\n", "{way:?}");
            notes.editor(|editor, _, cx| editor.keep_mine(cx));
            assert!(notes.save(way).is_empty(), "{way:?}");
            assert_eq!(notes.on_disk(), "mine one\n", "{way:?}");
        });
    }
}

#[test]
fn a_save_asks_nothing_when_there_is_nothing_to_lose() {
    for way in [Way::Save, Way::SaveAs, Way::Close] {
        // Only touched, the same edit made by somebody else, and deleted.
        for now in [Some("one\n"), Some("mine one\n"), None] {
            Notes::open("one\n", |notes| {
                notes.types("mine ");
                match now {
                    Some(text) => notes.rewritten(text),
                    None => std::fs::remove_file(&notes.path).unwrap(),
                }
                assert!(notes.save(way).is_empty(), "{way:?} over {now:?}");
                assert_eq!(notes.on_disk(), "mine one\n", "{way:?} over {now:?}");
            });
        }
    }
}

/// Nor is a pane's own last save, wherever that went and whichever window shows it.
#[test]
fn a_panes_own_saves_are_nobody_elses_change() {
    Notes::open("one\n", |notes| {
        for typed in ["b ", "a "] {
            notes.types(typed);
            assert!(notes.save(Way::Save).is_empty());
        }
        let first = notes.path.clone();
        notes.path = first.with_file_name("other.txt");
        notes.types("c ");
        assert!(notes.save(Way::SaveAs).is_empty());
        notes.moves();
        notes.types("d ");
        assert!(notes.save(Way::Save).is_empty());
        for typed in ["a ", "b ", "c ", "d ", "one\n"] {
            assert!(notes.on_disk().contains(typed), "{}", notes.on_disk());
        }
        assert!(!std::fs::read_to_string(first).unwrap().contains("c "));
    });
}

#[test]
fn saving_a_pane_without_edits_shows_what_the_file_holds_now() {
    for way in [Way::Save, Way::SaveAs] {
        Notes::open("one\n", |notes| {
            notes.rewritten("theirs\n");
            assert!(notes.save(way).is_empty(), "{way:?}");
            assert_eq!(notes.on_disk(), "theirs\n", "{way:?}");
            notes.editor(|editor, _, cx| {
                assert_eq!(editor.text(cx), "theirs\n", "{way:?}");
                assert!(editor.external_change().is_none() && !editor.is_dirty(cx));
            });
        });
    }
}

/// The poll reads a file again as soon as its time or size is another.
#[test]
fn the_poll_asks_only_about_another_text() {
    Notes::open("one\n", |notes| {
        notes.types("mine ");
        for (now, asks, dirty) in [
            ("one\n", false, true),
            ("theirs\n", true, true),
            // Taken back, by a `git stash` say.
            ("one\n", false, true),
            ("mine one\n", false, false),
        ] {
            notes.rewritten(now);
            let change = read_disk_change(&notes.path, None, MAX_EDITOR_BYTES).unwrap();
            notes.editor(|editor, window, cx| {
                editor.apply_disk_change(change, window, cx);
                assert_eq!(editor.external_change().is_some(), asks, "{now:?}");
                assert_eq!(editor.is_dirty(cx), dirty, "{now:?}");
                assert_eq!(editor.text(cx), "mine one\n");
            });
        }
    });
}

/// The question can be older than the file: nothing polls an SVG, for one.
#[test]
fn reload_takes_the_file_as_it_is_by_then() {
    let later = &b"later\n"[..];
    for now in [Some(later), Some(&b"\xff\xfeh\0i\0"[..]), None] {
        Notes::open("one\n", |notes| {
            notes.types("mine ");
            notes.rewritten("theirs\n");
            assert_eq!(notes.save(Way::Save).len(), 1);
            match now {
                Some(bytes) => notes.rewritten(bytes),
                None => std::fs::remove_file(&notes.path).unwrap(),
            }
            notes.editor(|editor, window, cx| editor.reload_external_change(window, cx));
            // With no text there to take, the edits stay and the notice says why.
            let stay = now != Some(later);
            notes.editor(|editor, _, cx| {
                let text = if stay { "mine one\n" } else { "later\n" };
                assert_eq!(editor.text(cx), text, "over {now:?}");
                assert_eq!(editor.is_dirty(cx), stay, "over {now:?}");
                assert_eq!(editor.external_change().is_some(), stay, "over {now:?}");
            });
        });
    }
}

/// Two files that aren't text differ in their bytes alone.
#[test]
fn keep_open_is_about_the_version_it_was_shown_with() {
    for way in [Way::Save, Way::SaveAs, Way::Close] {
        Notes::open("one\n", |notes| {
            notes.types("mine ");
            for version in [b"\xff\xfe1\0", b"\xff\xfe2\0"] {
                notes.rewritten(version);
                assert_eq!(notes.save(way).len(), 1, "{way:?} over {version:?}");
                assert_eq!(std::fs::read(&notes.path).unwrap(), version, "{way:?}");
                notes.editor(|editor, _, cx| editor.keep_mine(cx));
            }
            assert!(notes.save(way).is_empty(), "{way:?}");
            assert_eq!(notes.on_disk(), "mine one\n", "{way:?}");
        });
    }
}

/// The poll reads the file again after a touch, and finds the version that **Keep
/// open** was about.
#[test]
fn a_touch_doesnt_take_back_keep_open() {
    Notes::open("one\n", |notes| {
        notes.types("mine ");
        for version in [&b"\xff\xfeh\0i\0"[..], b"\xff\xfeh\0i\0!\0"] {
            notes.rewritten(version);
            notes.polled();
            notes.editor(|editor, _, cx| {
                assert!(editor.save_block().is_some(), "over {version:?}");
                editor.keep_mine(cx);
            });
            notes.touched();
            notes.polled();
            notes.editor(|editor, _, _| assert!(editor.save_block().is_none()));
        }
        assert!(notes.save(Way::Save).is_empty());
        assert_eq!(notes.on_disk(), "mine one\n");
    });
}

/// A pane can save a text that is too long to open. Its file is then read that far by
/// the poll and by **Reload** as well as by a save, so they agree on what it holds.
#[test]
fn a_file_is_read_as_far_as_its_pane_has_saved_it() {
    let lines =
        |line: &str, more: usize| line.repeat(MAX_EDITOR_BYTES as usize / line.len() + more);
    let own = lines("saved by the pane\n", 3);
    let theirs = lines("somebody elses\n", 2);
    for polled in [false, true] {
        Notes::open("one\n", |notes| {
            // As after a save of `own`, but without that much text in the pane.
            notes.rewritten(&own);
            let (path, text) = (notes.path.clone(), own.clone());
            notes.editor(|editor, _, cx| editor.saved_as(path, text, cx));
            notes.types("mine ");
            notes.touched();
            notes.polled();
            notes.editor(|editor, _, _| {
                assert!(editor.external_change().is_none(), "it was only touched");
            });

            notes.rewritten(&theirs);
            if polled {
                notes.polled();
            } else {
                assert_eq!(notes.save(Way::Save).len(), 1);
            }
            notes.editor(|editor, window, cx| {
                editor.reload_external_change(window, cx);
                assert!(editor.external_change().is_none(), "polled: {polled}");
                assert!(!editor.is_dirty(cx) && editor.text(cx) == theirs);
            });
        });
    }
}

/// Run `during` while another thread has what the pane knows of its file, as the save
/// of a pane that closes does on a slow drive. Nothing in it may wait for that.
fn while_saving(notes: &mut Notes, during: impl FnOnce(&mut Notes)) {
    let known = notes.editor(|editor, _, _| editor.known_text());
    let (started, has_started) = mpsc::channel();
    let (done, is_done) = mpsc::channel();
    let saving = std::thread::spawn(move || {
        let _known = known.lock().unwrap();
        started.send(()).unwrap();
        is_done.recv_timeout(Duration::from_secs(20)).is_ok()
    });
    has_started.recv().unwrap();
    during(notes);
    let _ = done.send(());
    assert!(saving.join().unwrap(), "it waited for the save");
}

/// The poll runs on the thread that draws, so it leaves out a pane that is being saved.
/// Once that is through, it sees what changed.
#[test]
fn the_poll_waits_for_no_save() {
    for theirs in [&b"theirs\n"[..], b"\xff\xfeh\0i\0"] {
        Notes::open("one\n", |notes| {
            notes.types("mine ");
            notes.rewritten(theirs);
            // Read just before the save began, and only shown after that.
            let read = read_disk_change(&notes.path, None, MAX_EDITOR_BYTES).unwrap();
            while_saving(notes, |notes| {
                notes.polled();
                notes.editor(|editor, window, cx| {
                    editor.apply_disk_change(read, window, cx);
                    assert!(editor.external_change().is_none(), "it asked meanwhile");
                });
            });
            notes.polled();
            notes.editor(|editor, _, _| assert!(editor.external_change().is_some()));
        });
    }
}

/// Nor do the save keys and **Reload**. That save says how it went.
#[test]
fn a_save_and_reload_wait_for_no_other_save() {
    Notes::open("one\n", |notes| {
        notes.types("mine ");
        notes.rewritten("theirs\n");
        while_saving(notes, |notes| {
            assert!(notes.save(Way::Save).is_empty());
            notes.editor(|editor, _, cx| assert!(editor.is_dirty(cx), "it looks saved"));
        });
        assert_eq!(notes.on_disk(), "theirs\n");
        assert_eq!(notes.save(Way::Save).len(), 1);
        while_saving(notes, |notes| {
            notes.editor(|editor, window, cx| {
                editor.reload_external_change(window, cx);
                let asked = editor.external_change();
                assert!(matches!(asked, Some(ExternalChange::Modified(_))));
                assert!(editor.is_dirty(cx));
            });
        });
        notes.editor(|editor, window, cx| {
            editor.reload_external_change(window, cx);
            assert_eq!(editor.text(cx), "theirs\n");
        });
    });
}

/// Deleting everything is an edit too. It's never saved over a file that can't be
/// shown, and never taken for saved either.
#[test]
fn keep_open_leaves_a_page_you_emptied_unsaved() {
    let utf16 = b"\xff\xfeh\0i\0";
    for (moved, theirs_was_empty) in [(false, false), (true, false), (true, true)] {
        Notes::open("one\n", |notes| {
            if theirs_was_empty {
                notes.types("mine ");
                notes.rewritten("");
                assert_eq!(notes.save(Way::Save).len(), 1);
                notes.editor(|editor, _, cx| editor.keep_mine(cx));
            }
            notes.editor(|editor, window, cx| {
                let all = 0..editor.text(cx).len();
                editor.input_for_test().update(cx, |input, cx| {
                    input.replace_text_in_range(Some(all), "", window, cx);
                });
            });
            if moved {
                notes.moves();
            }
            notes.rewritten(utf16);
            for way in [Way::Save, Way::SaveAs, Way::Close] {
                assert_eq!(notes.save(way).len(), 1, "{way:?}, moved: {moved}");
                assert_eq!(std::fs::read(&notes.path).unwrap(), utf16, "{way:?}");
                notes.editor(|editor, _, cx| {
                    editor.keep_mine(cx);
                    assert!(editor.is_dirty(cx), "{way:?}, moved: {moved}");
                    assert_eq!(editor.text(cx), "");
                    assert!(editor.unreadable().is_none(), "{way:?}, moved: {moved}");
                });
            }
        });
    }
}

/// Windows PowerShell's `>` writes UTF-16, which an editor can't show.
#[test]
fn an_empty_page_never_empties_a_file_it_cant_show() {
    #[derive(Clone, Copy, Debug)]
    enum Typed {
        Nothing,
        /// Still being composed at **Keep open**, and then cancelled.
        Composed,
        /// Deleted again before the file changed.
        Deleted,
    }
    let utf16 = b"\xff\xfeh\0i\0";
    for way in [Way::Save, Way::SaveAs] {
        for typed in [Typed::Nothing, Typed::Composed, Typed::Deleted] {
            Notes::open("", |notes| {
                let edit = |notes: &mut Notes, range, text: &str| {
                    notes.editor(|editor, window, cx| {
                        let input = editor.input_for_test();
                        input.update(cx, |input, cx| {
                            input.replace_text_in_range(range, text, window, cx)
                        });
                    })
                };
                if let Typed::Deleted = typed {
                    edit(notes, None, "a");
                    edit(notes, Some(0..1), "");
                }
                notes.rewritten(utf16);
                if !matches!(typed, Typed::Nothing) {
                    let change = read_disk_change(&notes.path, None, MAX_EDITOR_BYTES).unwrap();
                    notes.editor(|editor, window, cx| {
                        if let Typed::Composed = typed {
                            editor.input_for_test().update(cx, |input, cx| {
                                input.replace_and_mark_text_in_range(None, "あ", None, window, cx)
                            });
                        }
                        editor.apply_disk_change(change, window, cx);
                        editor.keep_mine(cx);
                    });
                }
                if let Typed::Composed = typed {
                    edit(notes, None, "");
                }
                assert_eq!(notes.save(way).len(), 1, "{way:?}, {typed:?}");
                assert_eq!(
                    std::fs::read(&notes.path).unwrap(),
                    utf16,
                    "{way:?}, {typed:?}"
                );

                // **Keep open** answers it: the pane says why, and has nothing unsaved.
                notes.editor(|editor, _, cx| {
                    editor.keep_mine(cx);
                    assert!(editor.unreadable().is_some(), "{way:?}, {typed:?}");
                    assert!(editor.external_change().is_none() && !editor.is_dirty(cx));
                });
                // So it shows the file as soon as that can be read.
                notes.rewritten("theirs\n");
                let change = read_disk_change(&notes.path, None, MAX_EDITOR_BYTES).unwrap();
                notes.editor(|editor, window, cx| {
                    editor.apply_disk_change(change, window, cx);
                    assert!(editor.unreadable().is_none() && editor.external_change().is_none());
                    assert_eq!(editor.text(cx), "theirs\n", "{way:?}, {typed:?}");
                });
            });
        }
    }
}

/// A rename writes nothing, so neither the edits nor the question are over.
#[test]
fn a_rename_leaves_the_edits_and_the_question() {
    Notes::open("one\n", |notes| {
        notes.types("mine ");
        notes.rewritten("theirs\n");
        let change = read_disk_change(&notes.path, None, MAX_EDITOR_BYTES).unwrap();
        notes.editor(|editor, window, cx| editor.apply_disk_change(change, window, cx));
        let old = notes.path.clone();
        let renamed = notes.window.update(notes.cx, |app, _, cx| {
            app.rename_file_on_disk(&old, "renamed.txt", cx);
        });
        renamed.unwrap();
        notes.path = old.with_file_name("renamed.txt");
        assert_eq!(notes.save(Way::Save).len(), 1);
        assert_eq!(notes.on_disk(), "theirs\n");
        notes.editor(|editor, _, cx| {
            assert_eq!(editor.text(cx), "mine one\n");
            assert!(editor.is_dirty(cx));
            editor.keep_mine(cx);
        });
        assert!(notes.save(Way::Save).is_empty());
        assert_eq!(notes.on_disk(), "mine one\n");
    });
}
