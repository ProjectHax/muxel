//! Remote SSH terminal file-link routing and preview regressions: code files
//! with line/column jumps, Markdown, images (PNG/SVG), HTML/PDF browser pages,
//! error handling, focus preservation on late SSH answers, and security guards.

use super::{
    EditorSnapshot, Instance, OpenFocus, PaneNode, Project, RemoteLinkedAnswer, RemoteLinkedFile,
    ResourceOrigin, Unreadable,
};
use crate::editor::RemoteImage;
use crate::theme;
use gpui::{
    AppContext as _, Entity, EntityInputHandler, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, PlatformInput, TestAppContext, VisualTestContext, point, px,
};
use muxel_core::{RemoteHost, RemoteOs, RemoteRef, SplitDirection, add_tab, split};
use muxel_terminal::{CommandSpec, RemoteFileProbe, TerminalLaunch, TerminalView};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Valid 1x1 transparent PNG bytes.
fn tiny_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 128, 255, 255]));
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
    out
}

fn draw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

fn with_visual_app(run: impl FnOnce(&mut VisualTestContext, Entity<super::MuxelApp>)) {
    let root = std::env::temp_dir().join(format!("muxel-remote-links-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap_or(root);
    let _storage = muxel_store::test_support::set_root(root.clone());
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let mut app = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| super::MuxelApp::new(window, cx));
        app = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let app = app.unwrap();
    let mut visual = VisualTestContext::from_window(window.into(), &cx);
    visual.update(|_, cx| {
        app.update(cx, |app, _| {
            app.show_terms = false;
            app.show_workspace_selector = false;
            app.current_workspace = Some(Uuid::new_v4());
        });
    });
    run(&mut visual, app);
    drop(visual);
    drop(cx);
    let _ = std::fs::remove_dir_all(&root);
}

fn add_remote_project(
    visual: &mut VisualTestContext,
    app: &Entity<super::MuxelApp>,
    os: RemoteOs,
    remote_root: &str,
) -> (Uuid, Uuid) {
    visual.update(|_, cx| {
        app.update(cx, |app, _| {
            let mut host = RemoteHost::new("box", "box.example");
            host.os = os;
            let host_id = host.id;
            app.remotes.push(host);
            let local_placeholder = muxel_store::data_dir().unwrap().join("remote-placeholder");
            let mut project = Project::new("remote", &local_placeholder);
            project.remote = Some(RemoteRef {
                host_id,
                remote_root: remote_root.into(),
            });
            let pid = app.workspace.add_project(project);
            app.workspace.active_project = Some(pid);
            let term = Instance::shell(pid);
            let term_id = term.id;
            app.workspace.add_instance(term);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(term_id));
            app.active_instance = Some(term_id);
            (pid, term_id)
        })
    })
}

#[test]
fn remote_text_link_opens_beside_terminal_and_jumps_to_line_and_column() {
    with_visual_app(|visual, app| {
        let (pid, term) = add_remote_project(visual, &app, RemoteOs::Unix, "/srv/app");
        let body: String = (1..=200)
            .map(|i| format!("line {i:03} content\n"))
            .collect();

        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let from = app.whereabouts(window, cx);
                let link = RemoteLinkedFile {
                    pid,
                    origin: ResourceOrigin::Pane(term),
                    path: "/srv/app/src/main.rs".into(),
                    line: Some(150),
                    column: Some(6),
                    fragment: Some("L150C6".into()),
                    focus: OpenFocus::Focus,
                };
                app.finish_remote_linked_file(
                    link,
                    RemoteLinkedAnswer::Text(Ok(Some(body))),
                    from,
                    window,
                    cx,
                );
            });
        });
        // First draw lays out text, deferred scroll reveals cursor, second draw settles.
        draw(visual);
        visual.run_until_parked();
        draw(visual);

        visual.update(|_, cx| {
            let app = app.read(cx);
            let active = app.active_instance.expect("focused editor");
            assert_ne!(active, term, "editor should open in its own pane");
            let editor = app.editors[&active].read(cx);
            assert_eq!(
                editor.path(),
                Some(std::path::Path::new("/srv/app/src/main.rs"))
            );
            assert!(!editor.remote_pending());
            assert_eq!(editor.cursor(cx).line, 149);
            assert_eq!(editor.cursor(cx).character, 5);
            let rows = editor.input_for_test().read(cx).visible_row_range();
            assert!(
                rows.clone().unwrap().contains(&149),
                "scrolled viewport must include line 149: {rows:?}"
            );
        });
    });
}

#[test]
fn remote_markdown_and_image_links_preview_without_reading_local_disk() {
    with_visual_app(|visual, app| {
        let (pid, term) = add_remote_project(visual, &app, RemoteOs::Unix, "/srv/app");

        // 1. Remote Markdown opens rendered (show_rendered == true) and does not jump lines.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let from = app.whereabouts(window, cx);
                let link = RemoteLinkedFile {
                    pid,
                    origin: ResourceOrigin::Pane(term),
                    path: "/srv/app/docs/guide.md".into(),
                    line: Some(2),
                    column: None,
                    fragment: Some("L2".into()),
                    focus: OpenFocus::Focus,
                };
                app.finish_remote_linked_file(
                    link,
                    RemoteLinkedAnswer::Text(Ok(Some("# Guide\n\nDetails\n".into()))),
                    from,
                    window,
                    cx,
                );
            });
        });
        draw(visual);
        visual.update(|_, cx| {
            let app = app.read(cx);
            let active = app.active_instance.unwrap();
            let editor = app.editors[&active].read(cx);
            assert!(editor.show_rendered(), "remote Markdown must open rendered");
            assert_eq!(editor.text(cx), "# Guide\n\nDetails\n");
        });

        // 2. Remote PNG opens with in-memory RemoteImage::Ready, view-only, and
        // preserves the loaded image across pop-out snapshotting.
        let png = tiny_png();
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let from = app.whereabouts(window, cx);
                let link = RemoteLinkedFile {
                    pid,
                    origin: ResourceOrigin::Pane(term),
                    path: "/srv/app/shot.png".into(),
                    line: None,
                    column: None,
                    fragment: None,
                    focus: OpenFocus::Focus,
                };
                app.finish_remote_linked_file(
                    link,
                    RemoteLinkedAnswer::Image(Ok(Some(png))),
                    from,
                    window,
                    cx,
                );
            });
        });
        draw(visual);
        visual.update(|window, cx| {
            let app = app.read(cx);
            let active = app.active_instance.unwrap();
            let ed_entity = app.editors[&active].clone();
            let editor = ed_entity.read(cx);
            assert!(editor.is_image());
            assert!(editor.show_rendered());
            assert!(
                matches!(editor.remote_image(), Some(RemoteImage::Ready(_))),
                "remote PNG must load into memory"
            );
            assert!(!editor.can_save(), "remote PNG must be view-only");
            assert!(
                !editor.is_renderable(),
                "remote PNG must not offer a Raw/Rendered toggle"
            );

            // Pop-out snapshot preserves RemoteImage::Ready.
            let rebuilt =
                EditorSnapshot::capture(&ed_entity, cx).build(app.editor_config(), window, cx);
            assert!(matches!(
                rebuilt.read(cx).remote_image(),
                Some(RemoteImage::Ready(_))
            ));
        });

        // 3. Remote SVG loads both editable XML text AND rendered RemoteImage::Ready.
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"></svg>"#;
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let from = app.whereabouts(window, cx);
                let link = RemoteLinkedFile {
                    pid,
                    origin: ResourceOrigin::Pane(term),
                    path: "/srv/app/icon.svg".into(),
                    line: None,
                    column: None,
                    fragment: None,
                    focus: OpenFocus::Focus,
                };
                app.finish_remote_linked_file(
                    link,
                    RemoteLinkedAnswer::Text(Ok(Some(svg.into()))),
                    from,
                    window,
                    cx,
                );
            });
        });
        draw(visual);
        visual.update(|_, cx| {
            let app = app.read(cx);
            let active = app.active_instance.unwrap();
            let editor = app.editors[&active].read(cx);
            assert!(editor.is_image());
            assert!(
                editor.is_renderable(),
                "remote SVG offers Raw/Rendered toggle"
            );
            assert!(editor.can_save(), "remote SVG remains editable/saveable");
            assert!(matches!(editor.remote_image(), Some(RemoteImage::Ready(_))));
            assert_eq!(editor.text(cx), svg);
        });
    });
}

#[test]
fn remote_page_link_opens_cached_copy_and_reuses_tab() {
    with_visual_app(|visual, app| {
        let (pid, term) = add_remote_project(visual, &app, RemoteOs::Unix, "/srv/app");
        let copy = muxel_store::data_dir()
            .unwrap()
            .join("remote-files/report.html");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(&copy, "<h1>Hello</h1>").unwrap();

        let embeds = visual.update(|_, cx| app.read(cx).embeds_pages());
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let from = app.whereabouts(window, cx);
                let link = RemoteLinkedFile {
                    pid,
                    origin: ResourceOrigin::Pane(term),
                    path: "/srv/app/report.html".into(),
                    line: None,
                    column: None,
                    fragment: Some("section-1".into()),
                    focus: OpenFocus::Focus,
                };
                app.finish_remote_linked_file(
                    link,
                    RemoteLinkedAnswer::Page(Ok(Some(copy.clone()))),
                    from,
                    window,
                    cx,
                );
            });
        });

        let expected_url = format!("{}#section-1", muxel_terminal::file_uri(&copy));
        if embeds {
            visual.update(|_, cx| {
                let app = app.read(cx);
                let active = app.active_instance.unwrap();
                assert!(app.browsers.contains_key(&active));
                assert_eq!(
                    app.workspace
                        .instance(active)
                        .unwrap()
                        .project_file
                        .as_deref(),
                    Some("/srv/app/report.html")
                );
                assert_eq!(app.browsers[&active].read(cx).url(), expected_url);
            });
            // Clicking again reuses the existing preview tab rather than duplicating.
            visual.update(|window, cx| {
                app.update(cx, |app, cx| {
                    let from = app.whereabouts(window, cx);
                    let link = RemoteLinkedFile {
                        pid,
                        origin: ResourceOrigin::Pane(term),
                        path: "/srv/app/report.html".into(),
                        line: None,
                        column: None,
                        fragment: Some("section-2".into()),
                        focus: OpenFocus::Focus,
                    };
                    app.finish_remote_linked_file(
                        link,
                        RemoteLinkedAnswer::Page(Ok(Some(copy.clone()))),
                        from,
                        window,
                        cx,
                    );
                });
            });
            visual.update(|_, cx| {
                let app = app.read(cx);
                assert_eq!(
                    app.browsers.len(),
                    1,
                    "remote HTML preview should reuse tab"
                );
                let only = app.browsers.values().next().unwrap();
                assert!(only.read(cx).url().ends_with("#section-2"));
            });
        } else {
            // Without an embedded browser (Linux), Page answers hand the local
            // downloaded copy (e.g. a remote PDF) to the OS viewer.
            assert_eq!(visual.opened_url().as_deref(), Some(expected_url.as_str()));
        }
    });
}

#[test]
fn remote_link_errors_and_unsafe_uris_open_nothing_and_never_touch_local_disk() {
    with_visual_app(|visual, app| {
        let (pid, term) = add_remote_project(visual, &app, RemoteOs::Unix, "/srv/app");

        // Create a real local file so we prove a remote project NEVER falls back to it.
        let local_file = muxel_store::data_dir().unwrap().join("secret.txt");
        std::fs::write(&local_file, "local secret").unwrap();
        let local_uri = muxel_terminal::file_uri(&local_file);

        // 1. Missing, unreadable (directory/host down), and oversized remote answers.
        for (answer, expected_substr) in [
            (
                RemoteLinkedAnswer::Text(Ok(None)),
                "There is no file at /srv/app/gone.rs.",
            ),
            (
                RemoteLinkedAnswer::Text(Err(Unreadable::Failed("not a regular file".into()))),
                "/srv/app/gone.rs couldn't be read from the remote host.",
            ),
            (
                RemoteLinkedAnswer::Image(Err(Unreadable::TooLarge)),
                "/srv/app/gone.rs is larger than 64 MB.",
            ),
        ] {
            visual.update(|window, cx| {
                app.update(cx, |app, cx| {
                    app.notifications.clear();
                    let from = app.whereabouts(window, cx);
                    let link = RemoteLinkedFile {
                        pid,
                        origin: ResourceOrigin::Pane(term),
                        path: "/srv/app/gone.rs".into(),
                        line: None,
                        column: None,
                        fragment: None,
                        focus: OpenFocus::Focus,
                    };
                    app.finish_remote_linked_file(link, answer, from, window, cx);
                    assert!(app.editors.is_empty());
                    assert!(app.browsers.is_empty());
                    let last = app.notifications.last().expect("error notification");
                    assert!(
                        last.subtitle.contains(expected_substr),
                        "got {:?}",
                        last.subtitle
                    );
                });
            });
        }

        // 2. Malformed / UNC / Windows-drive-on-Unix `file://` URI routed via on_open_link.
        for bad_uri in [
            "file://evil/share/a.rs",
            "file:///%2F%2Fevil/share/a.rs",
            "file:///C:/Windows/win.ini",
        ] {
            visual.update(|window, cx| {
                app.update(cx, |app, cx| {
                    app.notifications.clear();
                    let action = muxel_terminal::OpenLink {
                        url: bad_uri.into(),
                        pane: term,
                    };
                    app.on_open_link(&action, window, cx);
                    assert!(app.editors.is_empty(), "{bad_uri}");
                    assert_eq!(app.notifications.last().unwrap().title, "Link not opened");
                });
            });
            assert_eq!(visual.opened_url(), None, "{bad_uri}");
        }

        // 3. Unconfigured remote host must fail cleanly and NEVER open a matching local file.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.remotes.clear();
                app.notifications.clear();
                let action = muxel_terminal::OpenLink {
                    url: local_uri.clone(),
                    pane: term,
                };
                app.on_open_link(&action, window, cx);
                assert!(app.editors.is_empty());
                let last = app.notifications.last().unwrap();
                if cfg!(windows) {
                    // A Windows path has a drive letter in its URI, and a Unix host
                    // refuses that as a link before it reads anything.
                    assert_eq!(last.title, "Link not opened");
                } else {
                    assert!(
                        last.subtitle
                            .contains("couldn't be read from the remote host")
                    );
                }
            });
        });
        assert_eq!(visual.opened_url(), None);
    });
}

#[test]
fn late_remote_terminal_link_answer_preserves_focus_when_user_moved_elsewhere() {
    for went_on in [false, true] {
        with_visual_app(|visual, app| {
            let (pid, term) = add_remote_project(visual, &app, RemoteOs::Unix, "/srv/app");
            let before = visual.update(|window, cx| {
                app.update(cx, |app, cx| {
                    // Open a first editor to have a second focusable pane.
                    let first = app
                        .open_remote_editor_pane(
                            pid,
                            PathBuf::from("/srv/app/first.rs"),
                            ResourceOrigin::Pane(term),
                            OpenFocus::Focus,
                            window,
                            cx,
                        )
                        .unwrap();
                    app.apply_remote_editor_content(
                        first,
                        "/srv/app/first.rs",
                        Ok(Some("first\n".into())),
                        window,
                        cx,
                    );
                    let from = app.whereabouts(window, cx);
                    if went_on {
                        // Switch focus to a different editor before the SSH reply lands.
                        let second = app
                            .open_remote_editor_pane(
                                pid,
                                PathBuf::from("/srv/app/second.rs"),
                                ResourceOrigin::Pane(term),
                                OpenFocus::Focus,
                                window,
                                cx,
                            )
                            .unwrap();
                        app.apply_remote_editor_content(
                            second,
                            "/srv/app/second.rs",
                            Ok(Some("second\n".into())),
                            window,
                            cx,
                        );
                    }
                    let before = window.focused(cx);
                    let link = RemoteLinkedFile {
                        pid,
                        origin: ResourceOrigin::Pane(term),
                        path: "/srv/app/late.rs".into(),
                        line: Some(1),
                        column: None,
                        fragment: Some("L1".into()),
                        focus: OpenFocus::Focus,
                    };
                    app.finish_remote_linked_file(
                        link,
                        RemoteLinkedAnswer::Text(Ok(Some("late\n".into()))),
                        from,
                        window,
                        cx,
                    );
                    before
                })
            });
            draw(visual);
            let after = visual.update(|window, cx| window.focused(cx));
            assert_eq!(after == before, went_on, "went_on={went_on}");
            visual.update(|_, cx| {
                let app = app.read(cx);
                assert!(
                    app.editors
                        .values()
                        .any(|ed| ed.read(cx).path()
                            == Some(std::path::Path::new("/srv/app/late.rs"))),
                    "late file must still open"
                );
            });
        });
    }
}

/// You Ctrl+click a path, and the host takes a while to say that it's a file. If you go on
/// in another pane until then, that one gets all you type, and the file opens behind it.
#[test]
fn a_path_the_host_confirms_late_leaves_the_keyboard_where_you_went() {
    for went_on in [false, true] {
        with_visual_app(|visual, app| {
            let (pid, term) = add_remote_project(visual, &app, RemoteOs::Unix, "/srv/app");
            let name = "src/long_enough_to_click.rs";
            let path = format!("/srv/app/{name}");
            let on_host = path.clone();
            // The terminal prints it itself, so nothing its console does later takes that off the
            // screen. More words come after it, or the lines are taken for one path that wraps.
            #[cfg(windows)]
            let spec = {
                let args = format!("/d /k for /l %i in (1,1,12) do @echo {name} is there");
                CommandSpec::program("cmd.exe", args.split(' ').map(String::from).collect())
            };
            #[cfg(not(windows))]
            let spec = {
                let lines = format!("{name} is there\\n").repeat(12);
                let script = format!("printf '{lines}'; cat");
                CommandSpec::program("/bin/sh", vec!["-c".into(), script])
            };
            let spec = spec
                .with_remote_cwd("/srv/app", RemoteOs::Unix)
                .with_remote_file_probe(RemoteFileProbe::new(move |asked| Some(asked == on_host)));

            let (linked, notes, session) = visual.update(|window, cx| {
                app.update(cx, |app, cx| {
                    let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn");
                    let view =
                        cx.new(|cx| TerminalView::new(launch, term, Instant::now(), window, cx));
                    let session = view.read(cx).session().clone();
                    app.terminals.insert(term, view);
                    // The file is open with changes, so that showing it needs no host. It's a
                    // tab behind another one.
                    let paths = [path.as_str(), "/srv/app/notes.rs", "/srv/app/other.rs"];
                    let [linked, notes, other] = paths.map(|path| {
                        let (from, focus) = (ResourceOrigin::Pane(term), OpenFocus::Focus);
                        let iid = app
                            .open_remote_editor_pane(pid, path.into(), from, focus, window, cx)
                            .unwrap();
                        let text = Ok(Some("text\n".into()));
                        app.apply_remote_editor_content(iid, path, text, window, cx);
                        iid
                    });
                    let mut layout = Some(PaneNode::leaf(term));
                    assert!(split(&mut layout, term, SplitDirection::Horizontal, notes));
                    assert!(split(&mut layout, notes, SplitDirection::Vertical, linked));
                    assert!(add_tab(&mut layout, linked, other));
                    app.workspace.project_mut(pid).unwrap().layout = layout;
                    app.editors[&linked]
                        .read(cx)
                        .input_for_test()
                        .update(cx, |input, cx| {
                            input.replace_text_in_range(None, "draft ", window, cx)
                        });
                    app.focus_instance(notes, window, cx);
                    (linked, notes, session)
                })
            });
            let deadline = Instant::now() + Duration::from_secs(20);
            let printed = |visual: &mut VisualTestContext| {
                let text =
                    visual.update(|_, cx| app.read(cx).terminals[&term].read(cx).visible_text());
                text.matches(name).count()
            };
            while printed(visual) < 12 {
                assert!(Instant::now() < deadline, "the path never got there");
                std::thread::sleep(Duration::from_millis(10));
                visual.executor().advance_clock(Duration::from_millis(250));
                draw(visual);
            }
            draw(visual);

            let tab = format!("tab-{}", term.simple());
            let tab = visual.debug_bounds(tab.leak()).expect("the tab is drawn");
            let position = tab.bottom_left() + point(px(60.0), px(60.0));
            let (button, modifiers) = (MouseButton::Left, visual.read(Modifiers::secondary_key));
            // Without waiting for the host in between.
            visual.update(|window, cx| {
                let down = MouseDownEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                };
                window.dispatch_event(PlatformInput::MouseDown(down), cx);
            });
            visual.update(|window, cx| {
                let up = MouseUpEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                };
                window.dispatch_event(PlatformInput::MouseUp(up), cx);
                assert_eq!(app.read(cx).active_instance, Some(term), "the click missed");
                if went_on {
                    app.update(cx, |app, cx| app.focus_instance(notes, window, cx));
                }
            });
            draw(visual);
            visual.simulate_input("typed");

            let (typed_in, shown) = visual.update(|_, cx| {
                let app = app.read(cx);
                let typed_in = [linked, notes]
                    .map(|iid| app.editors[&iid].read(cx).text(cx).contains("typed"));
                let layout = app.workspace.project(pid).unwrap().layout.as_ref();
                (
                    typed_in,
                    layout.unwrap().shown_tabs(None, None).contains(&linked),
                )
            });
            assert_eq!(typed_in, [!went_on, went_on], "went_on={went_on}");
            assert!(
                shown,
                "the file stayed behind the other tab, went_on={went_on}"
            );
            session.kill();
        });
    }
}

#[test]
fn dirty_open_remote_editor_is_focused_and_navigated_without_overwriting_edits() {
    with_visual_app(|visual, app| {
        let (pid, term) = add_remote_project(visual, &app, RemoteOs::Windows, "C:/Repo");

        let iid = visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let iid = app
                    .open_remote_editor_pane(
                        pid,
                        PathBuf::from("C:/Repo/App.rs"),
                        ResourceOrigin::Pane(term),
                        OpenFocus::Focus,
                        window,
                        cx,
                    )
                    .unwrap();
                app.apply_remote_editor_content(
                    iid,
                    "C:/Repo/App.rs",
                    Ok(Some("line1\nline2\nline3\n".into())),
                    window,
                    cx,
                );
                // Make the buffer dirty.
                let input = app.editors[&iid].read(cx).input_for_test();
                input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, "// draft\n", window, cx);
                });
                // Remove remotes to prove the dirty fast path needs no SSH call at all.
                app.remotes.clear();
                // Restore host OS via a host without matching credentials? Even simpler:
                // keep the host with RemoteOs::Windows so case-insensitive matching runs.
                let mut host = RemoteHost::new("win", "win.example");
                host.os = RemoteOs::Windows;
                host.id = app
                    .workspace
                    .project(pid)
                    .unwrap()
                    .remote
                    .as_ref()
                    .unwrap()
                    .host_id;
                app.remotes.push(host);
                iid
            })
        });
        visual.run_until_parked();

        // Click a case-variant link `file:///c:/repo/app.rs#L3` on Windows host.
        visual.update(|window, cx| {
            app.update(cx, |app, cx| {
                let action = muxel_terminal::OpenLink {
                    url: "file:///c:/repo/app.rs#L3".into(),
                    pane: term,
                };
                app.on_open_link(&action, window, cx);
            });
        });
        draw(visual);

        visual.update(|_, cx| {
            let app = app.read(cx);
            assert_eq!(
                app.editors.len(),
                1,
                "must reuse existing Windows remote editor"
            );
            let editor = app.editors[&iid].read(cx);
            assert!(editor.is_dirty(cx), "dirty edits must be preserved");
            assert!(editor.text(cx).starts_with("// draft\n"));
            assert_eq!(editor.cursor(cx).line, 2);
        });
    });
}
