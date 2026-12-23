//! A workspace file or `config.toml` that muxel can't read still holds somebody's
//! layout or settings, so nothing is saved over it until a copy is safe.

use super::cloud_ui::CloudPhase;
use super::default_preset_tests::with_app;
use super::workflows_host_tests::with_app_started;
use super::{MuxelApp, NotifKind, Project, Workspace};
use gpui::{Context, TestAppContext, Window, WindowHandle};
use muxel_cloud::engine::{EngineState, Output};
use muxel_cloud::store::CloudDir;
use muxel_core::cloud::WorkspaceCloud;
use muxel_core::workflow::Workflow;
use muxel_core::{CURRENT_TERMS_VERSION, Settings, Snippet};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// `workspace.json` for a workspace with one project called `name`.
fn layout(name: &str) -> String {
    let mut workspace = Workspace::default();
    workspace.add_project(Project::new(name, std::env::temp_dir()));
    serde_json::to_string_pretty(&workspace).unwrap()
}

fn write_doc(id: Uuid, contents: &str) -> PathBuf {
    let doc = muxel_store::workspace_doc_path(id).unwrap();
    std::fs::create_dir_all(doc.parent().unwrap()).unwrap();
    std::fs::write(&doc, contents).unwrap();
    doc
}

/// The files beside `doc`, of its kind, holding exactly `contents`. A workspace's
/// lock file is there too, and it's empty.
fn copies(doc: &Path, contents: &str) -> Vec<PathBuf> {
    std::fs::read_dir(doc.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path != doc && path.extension() == doc.extension())
        .filter(|path| std::fs::read(path).is_ok_and(|b| b == contents.as_bytes()))
        .collect()
}

/// Whether the feed has an error that names `path`.
fn feed_names(app: &MuxelApp, path: &Path) -> bool {
    let path = path.display().to_string();
    app.notifications
        .iter()
        .any(|n| matches!(n.kind, NotifKind::Error) && n.subtitle.contains(&path))
}

/// Keeps `path` from being read until dropped, as a backup or an antivirus
/// holding it does. `None` where that can't be done: root reads anything.
#[cfg(windows)]
fn block_reads(path: &Path) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut held = std::fs::OpenOptions::new();
    Some(held.read(true).share_mode(0).open(path).unwrap())
}

#[cfg(unix)]
fn block_reads(path: &Path) -> Option<impl Drop + use<>> {
    use std::os::unix::fs::PermissionsExt as _;
    struct Held(PathBuf);
    impl Drop for Held {
        fn drop(&mut self) {
            std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let held = Held(path.to_path_buf());
    std::fs::read(path).is_err().then_some(held)
}

#[test]
fn a_layout_that_cannot_be_read_is_kept_before_anything_is_saved_over_it() {
    let damaged = layout("damaged");
    let damaged = &damaged[..damaged.len() / 2];
    // A pane of a kind this muxel doesn't know, from a newer one.
    let newer = r#"{"projects":[],"active_project":null,"instances":[
        {"id":"00000000-0000-0000-0000-000000000001",
         "project_id":"00000000-0000-0000-0000-000000000002",
         "title":"later","kind":"FromALaterMuxel"}]}"#;
    with_app(&Settings::default(), |app, window, cx| {
        for contents in [damaged, newer] {
            let id = Uuid::new_v4();
            let doc = write_doc(id, contents);

            // Looking at it and leaving, twice, changes nothing.
            for _ in 0..2 {
                app.enter_workspace(id, window, cx);
                assert_eq!(app.current_workspace, Some(id));
                assert!(app.workspace.projects.is_empty());
                assert!(app.try_persist());
                app.enter_workspace(Uuid::new_v4(), window, cx);
            }
            assert_eq!(std::fs::read_to_string(&doc).unwrap(), contents);

            // Working in it saves over it, with the old layout safe beside it.
            app.notifications.clear();
            app.enter_workspace(id, window, cx);
            app.workspace
                .add_project(Project::new("new work", std::env::temp_dir()));
            assert!(app.try_persist());
            let saved = muxel_store::load_workspace_from(&doc).expect("the new work is saved");
            assert_eq!(saved.projects[0].name, "new work");
            let kept = copies(&doc, contents);
            assert_eq!(kept.len(), 1, "one copy of the old layout: {kept:?}");
            let kept = kept[0].display().to_string();
            assert!(
                app.notifications
                    .iter()
                    .any(|n| matches!(n.kind, NotifKind::Error) && n.subtitle.contains(&kept)),
                "the window says where the old layout is"
            );
        }
    });
}

/// As a power cut can leave it: there is nothing to keep, so nothing is, and
/// the window doesn't point to an empty copy.
#[test]
fn a_blank_layout_is_reported_and_not_copied() {
    with_app(&Settings::default(), |app, window, cx| {
        for contents in ["", "\0\0\0\0"] {
            let id = Uuid::new_v4();
            let doc = write_doc(id, contents);
            app.notifications.clear();
            app.enter_workspace(id, window, cx);
            assert_eq!(app.current_workspace, Some(id));
            assert_eq!(copies(&doc, contents), Vec::<PathBuf>::new());
            let doc = doc.display().to_string();
            assert!(
                app.notifications
                    .iter()
                    .any(|n| matches!(n.kind, NotifKind::Error) && n.subtitle.contains(&doc)),
                "the window says the layout was blank"
            );
        }
    });
}

/// A workspace can belong to a team before it has a project, and opening it
/// must not drop that.
#[test]
fn a_team_workspace_with_no_projects_keeps_its_team() {
    with_app(&Settings::default(), |app, window, cx| {
        let id = Uuid::new_v4();
        app.enter_workspace(id, window, cx);
        let team = WorkspaceCloud {
            team_id: Uuid::new_v4(),
            team_name: "Orchard".into(),
            share_activity: false,
            tasks_enabled: true,
        };
        app.workspace.cloud = Some(team.clone());
        assert!(app.try_persist());

        app.enter_workspace(Uuid::new_v4(), window, cx);
        assert!(app.workspace.cloud.is_none());
        app.enter_workspace(id, window, cx);
        assert!(app.try_persist());
        let doc = muxel_store::workspace_doc_path(id).unwrap();
        let saved = muxel_store::load_workspace_from(&doc).unwrap();
        assert_eq!(saved.cloud.map(|cloud| cloud.team_id), Some(team.team_id));
    });
}

#[test]
fn a_layout_another_program_holds_is_left_alone_until_it_can_be_read() {
    with_app(&Settings::default(), |app, window, cx| {
        let current = Uuid::new_v4();
        app.enter_workspace(current, window, cx);
        let id = Uuid::new_v4();
        let contents = layout("held");
        let doc = write_doc(id, &contents);

        let Some(held) = block_reads(&doc) else {
            return;
        };
        app.enter_workspace(id, window, cx);
        drop(held);
        // Whatever is open now saves, as it does on nearly every click.
        assert!(app.try_persist());
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), contents);
        assert_eq!(app.current_workspace, Some(current), "it stayed put");
        assert!(app.show_workspace_selector && app.workspace_busy.is_some());

        app.enter_workspace(id, window, cx);
        assert_eq!(app.current_workspace, Some(id));
        assert_eq!(app.workspace.projects[0].name, "held");
    });
}

/// Write `contents` as the `config.toml` muxel is about to start with.
fn write_config(contents: &str) -> PathBuf {
    let config = muxel_store::settings_path().unwrap();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, contents).unwrap();
    config
}

/// Without its settings muxel shows the terms again, and agreeing to them is the
/// first thing that saves.
#[test]
fn agreeing_to_the_terms_keeps_settings_with_a_typo() {
    let typed = "theme = \"Dusk\"\nfont_size = big\n";
    let started = || {
        write_config(typed);
    };
    with_app_started(started, |cx, window| {
        window
            .update(cx, |app, _, cx| {
                let config = muxel_store::settings_path().unwrap();
                assert!(app.show_terms);
                assert_eq!(std::fs::read_to_string(&config).unwrap(), typed);

                app.accept_terms(cx);
                let saved = muxel_store::try_load_settings().unwrap().unwrap();
                assert_eq!(saved.accepted_terms_version, CURRENT_TERMS_VERSION);
                let kept = copies(&config, typed);
                assert_eq!(kept.len(), 1, "one copy of the old settings: {kept:?}");
                assert!(feed_names(app, &kept[0]), "the feed says where it is");
            })
            .unwrap();
    });
}

/// Put good settings in place while muxel runs on the defaults, and find that it
/// saves nothing over them and says so where the user is looking.
fn leaves_settings_it_never_loaded(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    let good = "theme = \"Dusk\"\n";
    let config = write_config(good);
    window
        .update(cx, |app, _, cx| {
            app.accept_terms(cx);
            app.persist_library_state();
            app.persist_workflows();
            assert_eq!(std::fs::read_to_string(&config).unwrap(), good);
            assert!(feed_names(app, &config), "the feed says nothing is saved");
            assert!(app.show_terms, "and so do the terms");
        })
        .unwrap();
}

#[test]
fn settings_whose_typo_is_fixed_are_not_saved_over() {
    let started = || {
        write_config("theme = Dusk\n");
    };
    with_app_started(started, leaves_settings_it_never_loaded);
}

#[test]
fn settings_another_program_lets_go_of_are_not_saved_over() {
    let held = RefCell::new(None);
    let started = || *held.borrow_mut() = block_reads(&write_config("theme = \"Dusk\"\n"));
    with_app_started(started, |cx, window| {
        if held.take().is_some() {
            leaves_settings_it_never_loaded(cx, window);
        }
    });
}

/// As when somebody brings their settings to a new machine with the terms open.
#[test]
fn settings_that_arrive_after_the_start_are_not_saved_over() {
    with_app_started(|| {}, leaves_settings_it_never_loaded);
}

/// As when a copy or an editor's save is caught before it has written anything.
#[test]
fn settings_that_fill_a_blank_file_are_not_saved_over() {
    let started = || {
        write_config("\n");
    };
    with_app_started(started, leaves_settings_it_never_loaded);
}

#[test]
fn a_first_run_goes_on_saving_its_settings() {
    with_app_started(
        || {},
        |cx, window| {
            window
                .update(cx, |app, _, cx| {
                    app.accept_terms(cx);
                    assert!(!app.show_terms);
                    app.settings.cursor_shape = "underline".into();
                    app.persist_settings();
                    let saved = muxel_store::try_load_settings().unwrap().unwrap();
                    assert_eq!(saved.cursor_shape, "underline");
                })
                .unwrap();
        },
    );
}

/// Another open window still has the workflows that were in the file. Defaults
/// saved as knowing all of them would delete them there.
#[test]
fn defaults_saved_over_a_file_that_did_not_load_do_not_speak_for_its_workflows() {
    for contents in ["theme = Dusk\n", "\n"] {
        let started = || {
            write_config(contents);
        };
        with_app_started(started, |cx, window| {
            window
                .update(cx, |app, _, cx| {
                    app.accept_terms(cx);
                    let saved = muxel_store::try_load_settings().unwrap().unwrap();
                    assert!(!saved.workflows_saved, "{contents:?}");
                    let cloud = CloudDir::new(&muxel_store::data_dir().unwrap());
                    assert!(cloud.workflow_recheck_requested(), "{contents:?}");

                    // The other window puts its list back. From then on this one
                    // knows it, and says so: otherwise the other would take the
                    // next save for one that had lost the list.
                    let theirs = Settings {
                        workflows: vec![Workflow::new("Theirs", Uuid::new_v4())],
                        workflows_saved: true,
                        ..saved
                    };
                    muxel_store::save_settings(&theirs).unwrap();
                    app.persist_settings_checked().unwrap();
                    let saved = muxel_store::try_load_settings().unwrap().unwrap();
                    assert_eq!(saved.workflows, theirs.workflows, "{contents:?}");
                    assert!(saved.workflows_saved, "{contents:?}");
                })
                .unwrap();
        });
    }
}

/// muxel Cloud's folder, with an account in it.
fn signed_in() -> CloudDir {
    let dir = CloudDir::new(&muxel_store::data_dir().unwrap());
    std::fs::create_dir_all(dir.root()).unwrap();
    std::fs::write(dir.root().join("account.json"), "{}").unwrap();
    dir
}

fn on_disk() -> Settings {
    muxel_store::try_load_settings().unwrap().unwrap()
}

/// To the sync, what defaults lack would be deleted: on the server and then on
/// every other computer. The time tells it that they aren't the settings it knew.
#[test]
fn defaults_saved_without_the_settings_carry_the_time_and_loaded_ones_keep_theirs() {
    for contents in [Some("theme = Dusk\n"), Some("\n"), None] {
        let started = || {
            if let Some(contents) = contents {
                write_config(contents);
            }
        };
        with_app_started(started, |cx, window| {
            window
                .update(cx, |app, _, cx| {
                    app.accept_terms(cx);
                    let since = on_disk().defaults_since;
                    assert!(since > 0, "{contents:?}");
                    app.persist_settings();
                    app.persist_library_state();
                    app.persist_workflows();
                    assert_eq!(on_disk().defaults_since, since, "{contents:?}");
                })
                .unwrap();
        });
    }
    for (contents, since) in [
        ("theme = \"Dusk\"\n", 0),
        ("theme = \"Dusk\"\ndefaults_since = 5\n", 5),
    ] {
        let started = || {
            write_config(contents);
        };
        with_app_started(started, |cx, window| {
            window
                .update(cx, |app, _, _| {
                    app.persist_settings();
                    assert_eq!(on_disk().defaults_since, since);
                    assert_eq!(on_disk().theme, "Dusk");
                })
                .unwrap();
        });
    }
}

/// The clock can have been set back since.
#[test]
fn the_time_of_defaults_is_after_that_of_what_was_synced() {
    let ahead = 1 << 60;
    let started = || {
        write_config("theme = Dusk\n");
        let state = EngineState {
            defaults_since: ahead,
            ..EngineState::default()
        };
        signed_in().save_state(&state).unwrap();
    };
    with_app_started(started, |cx, window| {
        window
            .update(cx, |app, _, cx| {
                app.accept_terms(cx);
                assert_eq!(on_disk().defaults_since, ahead + 1);
            })
            .unwrap();
    });
}

/// A host, a workflow and a theme.
fn some_settings() -> Settings {
    let host = serde_json::json!({
        "id": Uuid::new_v4(), "name": "box", "hostname": "box.example",
    });
    Settings {
        accepted_terms_version: CURRENT_TERMS_VERSION,
        theme: "Nord".into(),
        remotes: vec![serde_json::from_value(host).unwrap()],
        workflows: vec![Workflow::new("Mine", Uuid::new_v4())],
        ..Settings::default()
    }
}

type Look = fn(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>);

/// Another window couldn't load the settings and saves defaults. This one has
/// them, keeps them, and puts them back, whether it looks or saves first.
#[test]
fn a_window_with_the_settings_puts_them_back_over_another_windows_defaults() {
    let observes: Look = |app, window, cx| app.observe_workflows(window, cx);
    let syncs: Look = |app, _, cx| app.tick_cloud(cx);
    let saves: Look = |app, _, _| app.persist_settings();
    for (account, look) in [
        (true, observes),
        (true, syncs),
        (true, saves),
        (false, observes),
        (false, saves),
    ] {
        // A settings file that is missing, and not damaged, leaves the mark on.
        for workflows_saved in [false, true] {
            let started = || {
                write_config("");
                muxel_store::save_settings(&some_settings()).unwrap();
                if account {
                    signed_in();
                }
            };
            with_app_started(started, |cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        app.current_workspace = Some(Uuid::new_v4());
                        app.tick_cloud(cx);
                        let mut defaults = Settings {
                            workflows_saved,
                            defaults_since: 5,
                            ..Settings::default()
                        };
                        defaults.snippets[0].name = "Theirs".into();
                        muxel_store::save_settings(&defaults).unwrap();
                        let dir = CloudDir::new(&muxel_store::data_dir().unwrap());
                        if account {
                            dir.bump_stamp();
                        }

                        look(app, window, cx);
                        let saved = on_disk();
                        let case = format!("mark: {workflows_saved}, account: {account}");
                        assert_eq!(saved.defaults_since, 0, "{case}");
                        assert_eq!(saved.theme, "Nord", "{case}");
                        assert_eq!(saved.remotes.len(), 1, "{case}");
                        assert_eq!(saved.workflows.len(), 1, "{case}");
                        assert!(saved.workflows_saved, "{case}");
                        assert_eq!(app.remotes.len(), 1, "{case}");
                        assert_eq!(app.workflows.len(), 1, "{case}");
                        if account {
                            let theirs = |s: &Snippet| s.name == "Theirs";
                            assert!(saved.snippets.iter().any(theirs), "{case}");
                            // From here another window's saves are like any other.
                            let mut saved = saved;
                            saved.remotes.clear();
                            muxel_store::save_settings(&saved).unwrap();
                            dir.bump_stamp();
                            app.tick_cloud(cx);
                            assert!(app.remotes.is_empty(), "{case}");
                        }
                    })
                    .unwrap();
            });
        }
    }
}

/// The other side of it: the window with the defaults finds the settings back, and
/// neither saves over them nor syncs what it has.
#[test]
fn a_window_on_defaults_stops_once_the_settings_are_back() {
    let looks: [Look; 5] = [
        |app, window, cx| app.observe_workflows(window, cx),
        |app, _, cx| app.tick_cloud(cx),
        |app, _, _| app.persist_settings(),
        |app, _, _| app.persist_library_state(),
        |app, _, _| app.persist_workflows(),
    ];
    for (nr, look) in looks.into_iter().enumerate() {
        for accepted in [true, false] {
            let damaged = || {
                write_config("theme = Dusk\n");
                signed_in();
            };
            with_app_started(damaged, |cx, window| {
                window
                    .update(cx, |app, window, cx| {
                        app.current_workspace = Some(Uuid::new_v4());
                        if accepted {
                            app.accept_terms(cx);
                        }
                        app.tick_cloud(cx);
                        app.settings.cloud.enabled = true;
                        muxel_store::save_settings(&some_settings()).unwrap();
                        signed_in().bump_stamp();
                        let config = muxel_store::settings_path().unwrap();
                        let back = std::fs::read(&config).unwrap();

                        look(app, window, cx);
                        let case = format!("look {nr}, accepted: {accepted}");
                        assert!(app.on_replaced_settings(), "{case}");
                        assert!(!app.cloud_may_sync(), "{case}");
                        assert!(feed_names(app, &config), "{case}");
                        app.persist_settings();
                        app.persist_library_state();
                        app.persist_workflows();
                        assert_eq!(std::fs::read(&config).unwrap(), back, "{case}");
                    })
                    .unwrap();
            });
        }
    }
}

/// Only the workflows change, but the rest of the file is gone too.
#[test]
fn saving_a_workflow_into_a_missing_file_saves_all_the_settings() {
    let started = || {
        write_config("");
        muxel_store::save_settings(&some_settings()).unwrap();
    };
    with_app_started(started, |cx, window| {
        window
            .update(cx, |app, _, _| {
                std::fs::remove_file(muxel_store::settings_path().unwrap()).unwrap();
                app.persist_workflows();
                let saved = on_disk();
                assert_eq!((saved.remotes.len(), saved.workflows.len()), (1, 1));
                assert_eq!(saved.theme, "Nord");
            })
            .unwrap();
    });
}

/// An item that is recorded as synced and isn't in `config.toml` reads as deleted
/// at the next start. Whom the user approved is no such item.
#[test]
fn what_was_synced_is_recorded_only_once_the_settings_are_saved() {
    let saves: [fn(&mut MuxelApp); 2] =
        [|app| app.persist_settings(), |app| app.persist_workflows()];
    for save in saves {
        with_app_started(
            || (),
            |cx, window| {
                window
                    .update(cx, |app, _, cx| {
                        app.persist_settings();
                        let dir = signed_in();
                        let team = Uuid::new_v4();
                        let finish = |app: &mut MuxelApp, cx: &mut Context<MuxelApp>| {
                            app.cloud.phase = CloudPhase::Ready;
                            app.settings.cloud.enabled = true;
                            let mut state = EngineState::default();
                            state.sync.cursor = 9;
                            state.trust.insert(team, Default::default());
                            app.finish_cycle_from(state, Output::default(), cx);
                            let saved = dir.load_state();
                            (saved.sync.cursor, saved.trust.contains_key(&team))
                        };
                        // A folder where the file should be: no save can succeed.
                        let config = muxel_store::settings_path().unwrap();
                        std::fs::remove_file(&config).unwrap();
                        std::fs::create_dir_all(config.join("x")).unwrap();
                        save(app);
                        assert_eq!(finish(app, cx), (0, true));

                        std::fs::remove_dir_all(&config).unwrap();
                        assert_eq!(finish(app, cx), (9, true));
                        assert!(config.is_file(), "the settings were saved first");
                    })
                    .unwrap();
            },
        );
    }
}

/// A warning, a list or large text can need more room than the window has. macOS
/// is left out, as gpui's test window there can't hold the `Root` these draw in.
#[cfg(not(target_os = "macos"))]
mod short_window {
    use super::super::diff_refresh_tests::{Main, with_app};
    use super::super::{BusyWorkspace, MuxelApp, SettingsProblem, WorkspaceMeta};
    use crate::theme;
    use gpui::{
        Bounds, Pixels, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext, point,
        px, size,
    };
    use uuid::Uuid;

    fn long_path() -> String {
        format!("{}/config.toml", "/a folder with a long name".repeat(9))
    }

    fn long_error() -> String {
        format!(
            "parsing {}: line 3, column 17: invalid boolean",
            long_path()
        )
    }

    /// The main window after `set`.
    fn showing(
        cx: &mut TestAppContext,
        main: &Main,
        set: impl FnOnce(&mut MuxelApp),
    ) -> VisualTestContext {
        let window = main.update(cx, |app, window, cx| {
            set(app);
            cx.notify();
            window.window_handle()
        });
        VisualTestContext::from_window(window, cx)
    }

    fn terms(app: &mut MuxelApp) {
        app.show_terms = true;
        app.settings_problem = Some(SettingsProblem::Damaged(long_error()));
    }

    fn picker(app: &mut MuxelApp) {
        app.show_workspace_selector = true;
        app.workspaces.workspaces = (0..14)
            .map(|n| WorkspaceMeta {
                id: Uuid::new_v4(),
                name: format!("workspace {n}"),
            })
            .collect();
        app.workspace_busy = Some(BusyWorkspace::Unreadable(Uuid::new_v4(), long_error()));
    }

    /// The window at 640 by `height` with `text` pixel text, and where it draws
    /// `names`.
    fn drawn<const N: usize>(
        visual: &mut VisualTestContext,
        text: f32,
        height: f32,
        names: [&'static str; N],
    ) -> [Bounds<Pixels>; N] {
        visual.update(|_, cx| theme::set_ui_font_size(text, cx));
        visual.simulate_resize(size(px(640.0), px(height)));
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        names.map(|name| visual.debug_bounds(name).expect(name))
    }

    /// One turn of the wheel with the pointer over the card, `y` down the window.
    fn wheel(visual: &mut VisualTestContext, y: Pixels, by: f32) {
        visual.simulate_event(ScrollWheelEvent {
            position: point(px(320.0), y),
            delta: ScrollDelta::Pixels(point(px(0.0), px(by))),
            ..Default::default()
        });
    }

    #[test]
    fn the_terms_scroll_above_their_buttons() {
        with_app(|cx, main, _| {
            let visual = &mut showing(cx, main, terms);
            let names = ["terms-buttons", "terms-links"];
            let [buttons, links] = drawn(visual, 16.0, 480.0, names);
            assert!(buttons.bottom() <= px(480.0), "{buttons:?}");
            assert!(links.bottom() > buttons.top(), "the fixture fits");

            wheel(visual, px(240.0), -4000.0);
            let [still, links] = drawn(visual, 16.0, 480.0, names);
            assert!(links.bottom() <= buttons.top(), "{links:?}");
            assert_eq!(still, buttons, "one turn moved the whole card too");
        });
    }

    #[test]
    fn the_workspace_picker_keeps_its_buttons_and_its_list() {
        with_app(|cx, main, _| {
            let visual = &mut showing(cx, main, picker);
            let names = ["workspace-buttons", "workspaces-list"];
            let [buttons, list] = drawn(visual, 16.0, 480.0, names);
            assert!(buttons.bottom() <= px(480.0), "{buttons:?}");
            assert!(list.size.height > px(64.0), "{list:?}");
        });
    }

    /// The largest interface text, then the default text at the largest zoom.
    #[test]
    fn large_text_leaves_every_button_in_reach() {
        with_app(|cx, main, _| {
            let mut reach = |set: fn(&mut MuxelApp), buttons: &'static str| {
                let visual = &mut showing(cx, main, set);
                for text in [28.0, 64.0] {
                    drawn(visual, text, 480.0, [buttons]);
                    wheel(visual, px(100.0), -4000.0);
                    let [row] = drawn(visual, text, 480.0, [buttons]);
                    assert!(row.bottom() <= px(480.0), "{buttons} at {text}: {row:?}");
                }
            };
            reach(terms, "terms-buttons");
            reach(
                |app| {
                    app.show_terms = false;
                    picker(app);
                },
                "workspace-buttons",
            );
        });
    }

    #[test]
    fn a_changed_settings_warning_starts_at_its_top() {
        with_app(|cx, main, _| {
            for text in [16.0, 28.0] {
                let visual = &mut showing(cx, main, terms);
                let names = ["terms-body", "settings-warning"];
                let [body, before] = drawn(visual, text, 480.0, names);
                assert!(body.size.height >= px(4.0 * text), "{body:?}");
                assert!(before.top() < px(400.0), "{before:?}");
                wheel(visual, body.center().y, -4000.0);
                let [_, scrolled] = drawn(visual, text, 480.0, names);
                assert!(scrolled.top() < before.top(), "nothing scrolled");

                // Somebody repaired the file, and I Agree was clicked.
                let visual = &mut showing(cx, main, |app| {
                    app.settings_problem = Some(SettingsProblem::NeverLoaded(long_path()));
                });
                let [_, changed] = drawn(visual, text, 480.0, names);
                assert_eq!(changed.top(), before.top(), "at {text}");
            }
        });
    }

    #[test]
    fn a_changed_workspace_warning_starts_at_its_top_and_keeps_the_list() {
        with_app(|cx, main, _| {
            for text in [16.0, 28.0] {
                let visual = &mut showing(cx, main, picker);
                let names = [
                    "workspace-warning",
                    "workspace-warning-text",
                    "workspaces-list",
                ];
                let [warning, before, list] = drawn(visual, text, 480.0, names);
                assert!(warning.size.height >= px(3.0 * text), "{warning:?}");
                assert!(before.top() < px(400.0), "{before:?}");
                wheel(visual, list.center().y, -100.0);
                wheel(visual, warning.center().y, -4000.0);
                let [_, scrolled, _] = drawn(visual, text, 480.0, names);
                assert!(scrolled.top() < before.top(), "nothing scrolled");
                let place = |cx: &mut TestAppContext| {
                    main.update(cx, |app, _, _| app.workspace_list_scroll.offset())
                };
                let listed = place(cx);
                assert!(listed.y < px(0.0), "the list didn't scroll");

                // Another workspace fails with the same words.
                let visual = &mut showing(cx, main, |app| {
                    app.workspace_busy =
                        Some(BusyWorkspace::Unreadable(Uuid::new_v4(), long_error()));
                });
                let [_, changed, _] = drawn(visual, text, 480.0, names);
                assert_eq!(changed.top(), before.top(), "at {text}");
                assert_eq!(place(cx), listed, "the list lost its place");
            }
        });
    }

    /// Window heights with the text size they are drawn at. The last is too short
    /// for the card, which scrolls.
    const SHORT: [(f32, f32); 3] = [(16.0, 280.0), (28.0, 480.0), (28.0, 280.0)];

    /// The `button` is in view, after a turn of the wheel where the card needs one.
    fn reach_and_return(
        visual: &mut VisualTestContext,
        text: f32,
        height: f32,
        button: &'static str,
    ) {
        if text > 16.0 {
            wheel(visual, px(100.0), -4000.0);
        }
        let [row] = drawn(visual, text, height, [button]);
        assert!(row.bottom() <= px(height), "{height} at {text}: {row:?}");
        wheel(visual, px(100.0), 4000.0);
    }

    /// Quit draws the same card.
    #[test]
    fn the_restart_question_shows_what_it_interrupts() {
        with_app(|cx, main, _| {
            let visual = &mut showing(cx, main, |app| {
                app.show_terms = true;
                app.show_quit_confirm = true;
                app.restart_question = Some((0..20).map(|n| format!("input {n}")).collect());
            });
            for (text, height) in SHORT {
                let names = ["quit-pending-input", "input 0"];
                let [list, row] = drawn(visual, text, height, names);
                assert!(row.top() >= list.top(), "{row:?} in {list:?}");
                assert!(row.bottom() <= list.bottom(), "{row:?} in {list:?}");
                reach_and_return(visual, text, height, "restart-confirm");
            }
        });
    }
}
