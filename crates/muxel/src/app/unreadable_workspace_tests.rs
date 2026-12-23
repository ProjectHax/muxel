//! A workspace file or `config.toml` that muxel can't read still holds somebody's
//! layout or settings, so nothing is saved over it until a copy is safe.

use super::default_preset_tests::with_app;
use super::workflows_host_tests::with_app_started;
use super::{MuxelApp, NotifKind, Project, Workspace};
use gpui::{TestAppContext, WindowHandle};
use muxel_cloud::store::CloudDir;
use muxel_core::cloud::WorkspaceCloud;
use muxel_core::workflow::Workflow;
use muxel_core::{CURRENT_TERMS_VERSION, Settings};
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
