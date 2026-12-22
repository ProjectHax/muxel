//! A workspace file muxel can't read still holds somebody's layout, so nothing
//! is saved over it until a copy is safe.

use super::default_preset_tests::with_app;
use super::{NotifKind, Project, Workspace};
use muxel_core::Settings;
use muxel_core::cloud::WorkspaceCloud;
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

/// The saved layouts beside `doc` holding exactly `contents`. The workspace's lock
/// file is there too, and it's empty.
fn copies(doc: &Path, contents: &str) -> Vec<PathBuf> {
    std::fs::read_dir(doc.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path != doc && path.extension().is_some_and(|ext| ext == "json"))
        .filter(|path| std::fs::read(path).is_ok_and(|b| b == contents.as_bytes()))
        .collect()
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
fn block_reads(path: &Path) -> Option<impl Drop> {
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
