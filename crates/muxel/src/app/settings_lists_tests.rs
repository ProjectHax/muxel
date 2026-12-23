//! A sync can change the settings lists while a question, an editor or a dialog
//! is open on one of their items.

use super::default_preset_tests::with_app;
use super::{ConfirmAction, MuxelApp, PaletteCommand};
use crate::settings_view::RemoteTestState;
use gpui::{Context, Window};
use muxel_core::{Loop, Project, RemoteHost, Runner, Settings, SshAuth};
use uuid::Uuid;

/// Three runners, and the id of the second.
fn with_runners(run: impl FnOnce(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>)) {
    with_app(&Settings::default(), |app, window, cx| {
        let runner = |name: &str| Runner {
            id: Uuid::new_v4(),
            name: name.into(),
            preset_id: None,
            auto_mode_presses: 0,
            prompt: format!("{name} prompt"),
        };
        app.runners = ["First", "Second", "Third"].map(runner).into();
        let second = app.runners[1].id;
        run(app, second, window, cx);
    });
}

/// Another computer deleted what is called `name`, and this one has synced.
fn deleted_elsewhere(app: &mut MuxelApp, name: &str) {
    let mut synced = app.settings_base();
    synced.runners.retain(|r| r.name != name);
    synced.remotes.retain(|h| h.name != name);
    app.cloud_adopt_fields(&synced);
}

/// Each runner's name and prompt.
fn runners(app: &MuxelApp) -> Vec<(&str, &str)> {
    fn shown(r: &Runner) -> (&str, &str) {
        (&r.name, &r.prompt)
    }
    app.runners.iter().map(shown).collect()
}

#[test]
fn delete_removes_the_runner_it_asked_about() {
    with_runners(|app, second, window, cx| {
        let delete = ConfirmAction::DeleteRunner(second);
        app.request_confirm("Delete runner?", "Second", "Delete", delete, cx);
        deleted_elsewhere(app, "First");
        app.run_confirm(window, cx);
        assert_eq!(runners(app), [("Third", "Third prompt")]);
    });
}

#[test]
fn an_editor_saves_only_the_runner_it_opened() {
    with_runners(|app, second, window, cx| {
        app.open_runner_editor(second, window, cx);
        deleted_elsewhere(app, "First");
        app.settings_ui
            .r_prompt
            .update(cx, |s, cx| s.set_value("Changed", window, cx));
        app.save_runner(cx);
        let third = ("Third", "Third prompt");
        assert_eq!(runners(app), [("Second", "Changed"), third]);

        deleted_elsewhere(app, "Second");
        app.save_runner(cx);
        assert_eq!(runners(app), [third], "the open runner is gone");
    });
}

#[test]
fn the_run_dialog_keeps_the_runner_it_opened() {
    with_runners(|app, _, _, cx| {
        app.open_run_dialog(1, cx);
        deleted_elsewhere(app, "First");
        assert_eq!(app.run_dialog_content(), Some(("Second", "Second prompt")));
    });
}

#[test]
fn the_palette_keeps_the_runner_it_listed() {
    with_runners(|app, _, _, cx| {
        let second =
            |app: &MuxelApp, c: &PaletteCommand| app.palette_command_label(*c) == "Run: Second";
        let listed = app.palette_commands(cx);
        let command = listed.into_iter().find(|c| second(app, c)).unwrap();
        deleted_elsewhere(app, "First");
        assert!(second(app, &command));
    });
}

#[test]
fn a_typed_password_never_tests_another_host() {
    with_app(&Settings::default(), |app, window, cx| {
        app.remotes = ["asked", "other"].map(|n| RemoteHost::new(n, n)).into();
        app.remotes[0].auth = SshAuth::Password;
        app.test_remote_connection(app.remotes[0].id, window, cx);
        assert!(app.password_prompt.is_some());
        app.password_prompt_input
            .update(cx, |s, cx| s.set_value("typed", window, cx));
        deleted_elsewhere(app, "asked");
        // With the other host's page open, a test of it would show.
        app.settings_ui.selected_remote = Some(app.remotes[0].id);
        app.confirm_password_prompt(window, cx);
        assert!(matches!(app.settings_ui.s_test, RemoteTestState::Idle));
    });
}

#[test]
fn a_loop_that_starts_does_not_start_one_that_is_off() {
    with_app(&Settings::default(), |app, window, cx| {
        let root = muxel_store::data_dir().unwrap();
        let pid = app.workspace.add_project(Project::new("Loops", root));
        // With no agent to run, starting a loop only turns it off and says so.
        app.loops = ["First", "Second", "Off"].map(|n| Loop::new(n, pid)).into();
        app.loops[2].enabled = false;
        for lp in &mut app.loops {
            lp.last_run = Some(1);
        }
        app.persist_settings();

        // Signed in, a save takes in that another window deleted the second.
        let account = app.cloud.dir().unwrap().root().join("account.json");
        std::fs::create_dir_all(account.parent().unwrap()).unwrap();
        std::fs::write(account, "{}").unwrap();
        let mut theirs = app.settings_base();
        theirs.loops.remove(1);
        muxel_store::save_settings(&theirs).unwrap();
        app.tick_loops(window, cx);

        assert_eq!(app.loops.len(), 2, "the deletion was taken in");
        let said = |name: &str| app.notifications.iter().any(|n| n.title.contains(name));
        assert_eq!((said("First"), said("“Off”")), (true, false));
    });
}

#[test]
fn the_picked_agent_stays_picked_when_an_earlier_one_goes_and_comes_back() {
    with_app(&Settings::default(), |app, window, cx| {
        let picked = Some(app.presets[1].id);
        app.current_preset = 1;
        app.toggle_settings(window, cx);
        app.delete_preset(0, cx);
        assert_eq!(app.current_preset_id(), picked);
        app.revert_settings(window, cx);
        assert_eq!(app.current_preset_id(), picked);
    });
}
