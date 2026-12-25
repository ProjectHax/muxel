//! A click on a link in a rendered Markdown pane.

use super::OpenFocus;
use super::markdown_copy_tests::MdPane;
use super::markdown_links::LinkedFile;
use crate::editor::Unreadable;
use gpui::{Modifiers, MouseButton};
use muxel_core::RemoteRef;
use std::path::PathBuf;
use uuid::Uuid;

impl MdPane {
    /// Click the first line of the rendered view, near its left.
    fn click(&mut self, button: MouseButton) {
        let at = self.at(40.);
        self.visual
            .simulate_mouse_down(at, button, Modifiers::default());
        self.visual
            .simulate_mouse_up(at, button, Modifiers::default());
        self.draw();
    }

    fn folder(&mut self) -> PathBuf {
        let (app, md) = (self.app.clone(), self.md);
        self.visual.update(|_, cx| {
            let app = app.read(cx);
            let path = app.editors[&md].read(cx).path().unwrap();
            path.parent().unwrap().to_path_buf()
        })
    }

    /// The files open in editors, and the newest notification's text.
    fn shows(&mut self) -> (Vec<String>, String) {
        let app = self.app.clone();
        self.visual.update(|_, cx| {
            let app = app.read(cx);
            let name = |path: &std::path::Path| path.file_name()?.to_str().map(String::from);
            let files = app.editor_views();
            let files = files.filter_map(|(_, view)| name(view.read(cx).path()?));
            let said = app.notifications.last().map(|n| n.subtitle.clone());
            (files.collect(), said.unwrap_or_default())
        })
    }
}

#[test]
fn a_click_on_a_relative_link_opens_the_file_in_the_editor() {
    for popped_out in [false, true] {
        let mut pane = MdPane::showing("[the linked file](linked%20file.rs#L150)\n", false);
        let linked = pane.folder().join("linked file.rs");
        std::fs::write(&linked, "line\n".repeat(200)).unwrap();
        let linked = linked.canonicalize().unwrap();
        if popped_out {
            pane.pop_out();
        }

        pane.click(MouseButton::Right);
        assert!(!pane.shows().0.contains(&"linked file.rs".into()));

        pane.click(MouseButton::Left);
        // The first draw lays the text out, and the next is at the line.
        pane.draw();
        let app = pane.app.clone();
        pane.visual.update(|_, cx| {
            let app = app.read(cx);
            let active = app.active_instance.expect("a focused pane");
            let editor = app.editors[&active].read(cx);
            assert_eq!(editor.path(), Some(linked.as_path()));
            assert_eq!(editor.cursor(cx).line, 149);
            let rows = editor.input_for_test().read(cx).visible_row_range();
            assert!(rows.clone().unwrap().contains(&149), "it shows {rows:?}");
        });
        assert_eq!(pane.visual.opened_url(), None);
    }
}

#[test]
fn a_link_that_cannot_open_says_so_and_starts_nothing() {
    for (href, remote) in [
        ("gone.md", false),
        ("ms-settings:privacy", false),
        ("file://server/share/a.md", false),
        // The same path on this computer is another file than the one on the host.
        ("fine.txt", true),
        ("shot.png", true),
    ] {
        let mut pane = MdPane::showing(&format!("[the linked file]({href})\n"), false);
        let folder = pane.folder();
        for name in ["fine.txt", "shot.png"] {
            std::fs::write(folder.join(name), "fine").unwrap();
        }
        let (app, md) = (pane.app.clone(), pane.md);
        pane.visual.update(|_, cx| {
            app.update(cx, |app, _| {
                let pid = app.workspace.instance(md).unwrap().project_id;
                app.workspace.project_mut(pid).unwrap().remote = remote.then(|| RemoteRef {
                    host_id: Uuid::new_v4(),
                    remote_root: folder.to_string_lossy().into_owned(),
                });
            });
        });
        let open = pane.shows().0;
        pane.click(MouseButton::Left);
        let (files, said) = pane.shows();
        assert_eq!(pane.visual.opened_url(), None, "{href}");
        assert!(said.contains(href), "{href}: {said}");
        assert_eq!(files, open, "{href}");
    }
}

#[test]
fn a_late_answer_from_a_host_leaves_you_where_you_went() {
    for went_on in [false, true] {
        let mut pane = MdPane::showing("text\n", true);
        let (app, md) = (pane.app.clone(), pane.md);
        let before = pane.visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let pid = app.workspace.instance(md).unwrap().project_id;
                app.workspace.project_mut(pid).unwrap().remote = Some(RemoteRef {
                    host_id: Uuid::new_v4(),
                    remote_root: "/repo".into(),
                });
                let other = app.active_instance.expect("a focused pane");
                app.focus_instance(md, window, cx);
                let from = app.whereabouts(window, cx);
                if went_on {
                    app.focus_instance(other, window, cx);
                }
                let before = window.focused(cx);
                let link = LinkedFile {
                    pane: md,
                    pid,
                    path: "/repo/late.rs".into(),
                    line: Some(3),
                    focus: OpenFocus::Focus,
                };
                // It is there, and longer than the no bytes that were asked for.
                let found = Err(Unreadable::TooLarge);
                app.linked_file_answer(link, found, from, window, cx);
                before
            })
        });
        pane.draw();
        assert!(pane.shows().0.contains(&"late.rs".into()));
        let after = pane.visual.update(|window, cx| window.focused(cx));
        assert_eq!(after == before, went_on, "went on: {went_on}");
    }
}

/// A link to a folder there, or a host that's gone.
#[test]
fn a_link_the_host_couldnt_read_opens_no_pane() {
    let mut pane = MdPane::showing("text\n", true);
    let (app, md) = (pane.app.clone(), pane.md);
    let open = pane.shows().0;
    pane.visual.update(|window, cx| {
        app.update(cx, |app, cx| {
            let from = app.whereabouts(window, cx);
            let link = LinkedFile {
                pane: md,
                pid: app.workspace.instance(md).unwrap().project_id,
                path: "/repo/docs".into(),
                line: None,
                focus: OpenFocus::Focus,
            };
            let found = Err(Unreadable::Failed("not a regular file".into()));
            app.linked_file_answer(link, found, from, window, cx);
        })
    });
    let (files, said) = pane.shows();
    assert_eq!(files, open);
    assert!(said.contains("/repo/docs couldn't be read"), "{said}");
}

#[test]
fn a_link_to_a_program_only_shows_that_it_is_no_text() {
    let mut pane = MdPane::showing("[the linked file](tool.exe)\n", false);
    std::fs::write(pane.folder().join("tool.exe"), b"MZ\x90\x00\xff").unwrap();
    pane.click(MouseButton::Left);
    assert_eq!(pane.visual.opened_url(), None);
    let app = pane.app.clone();
    pane.visual.update(|_, cx| {
        let app = app.read(cx);
        let active = app.active_instance.expect("a focused pane");
        let editor = app.editors[&active].read(cx);
        assert!(matches!(editor.unreadable(), Some(Unreadable::NotText(_))));
    });
}

#[test]
fn a_web_link_goes_to_the_system() {
    let page = "https://example.com/a";
    let mut pane = MdPane::showing(&format!("[the page]({page})\n"), false);
    pane.click(MouseButton::Left);
    assert_eq!(pane.visual.opened_url().as_deref(), Some(page));
}
