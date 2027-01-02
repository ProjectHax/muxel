//! A sync can change the settings lists while a question, an editor or a dialog
//! is open on one of their items.

use super::default_preset_tests::with_app;
use super::{ConfirmAction, MuxelApp, PaletteCommand, PasswordAction, SshRetry};
use crate::settings_view::RemoteTestState;
use gpui::{Context, Window};
use muxel_core::{
    AgentPreset, Identity, Instance, Loop, LoopSchedule, PaneNode, Project, RemoteHost, RemoteRef,
    Runner, RunnerPlacement, Settings, SplitDirection, SshAuth, Worktree,
};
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
            placement: RunnerPlacement::default(),
            require_input: false,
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
    with_runners(|app, _, window, cx| {
        app.open_run_dialog(1, window, cx);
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
fn a_password_is_not_tried_on_a_host_that_changed_meanwhile() {
    with_app(&Settings::default(), |app, window, cx| {
        for after_new_key in [false, true] {
            let mut host = RemoteHost::new("box", "box.example");
            host.auth = SshAuth::Password;
            let id = host.id;
            app.remotes = vec![host.clone()];
            app.settings_ui.selected_remote = Some(id);
            app.test_remote_connection(id, window, cx);
            app.password_prompt_input
                .update(cx, |s, cx| s.set_value("typed", window, cx));

            let mut synced = app.settings_base();
            synced.remotes[0].hostname = "elsewhere.example".into();
            app.cloud_adopt_fields(&synced);
            if after_new_key {
                let (host, password) = (Box::new(host), Some("typed".into()));
                app.retry_after_trust(SshRetry::VerifyHost { host, password }, window, cx);
            } else {
                app.confirm_password_prompt(window, cx);
            }
            let state = &app.settings_ui.s_test;
            assert!(matches!(state, RemoteTestState::Failed(_)));
            app.settings_ui.s_test = RemoteTestState::Idle;
        }
    });
}

/// The same for a project that waits for its host's password.
#[test]
fn a_password_is_kept_only_for_the_connection_it_was_asked_for() {
    // What changed, and whether the prompt comes back.
    type Change = fn(&mut Settings);
    let kept: [(&str, bool, Change); 2] = [
        ("nothing", false, |_| {}),
        ("its name", false, |s| s.remotes[0].name = "new".into()),
    ];
    let dropped: [(&str, bool, Change); 4] = [
        ("its address", true, |s| {
            s.remotes[0].hostname = "elsewhere.example".into()
        }),
        ("its login's user", true, |s| {
            s.identities[0].user = "other".into()
        }),
        ("its login", true, |s| s.remotes[0].identity_id = None),
        ("the host is gone", false, |s| s.remotes.clear()),
    ];
    with_app(&Settings::default(), |app, window, cx| {
        let root = muxel_store::data_dir().unwrap();
        let kept = kept.map(|change| (true, change));
        let dropped = dropped.map(|change| (false, change));
        for (kept, (what, asks_again, change)) in kept.into_iter().chain(dropped) {
            let mut login = Identity::new("login");
            login.user = "me".into();
            login.auth = SshAuth::Password;
            let mut host = RemoteHost::new("box", "box.example");
            host.auth = SshAuth::Password;
            host.identity_id = Some(login.id);
            let (id, owner) = (host.id, login.id);
            app.identities = vec![login];
            app.remotes = vec![host];
            // A new one each time, which hasn't connected yet. With a password it
            // would, so only a project that asks again is on the host.
            let project = Project::new("remote", root.clone());
            let project = app.workspace.add_project(project);
            app.workspace.project_mut(project).unwrap().remote = asks_again.then(|| RemoteRef {
                host_id: id,
                remote_root: "/srv".into(),
            });
            let connect = PasswordAction::Connect(project);
            app.prompt_password(id, connect, window, cx);
            app.password_prompt_input
                .update(cx, |s, cx| s.set_value("typed", window, cx));

            let mut synced = app.settings_base();
            change(&mut synced);
            app.cloud_adopt_fields(&synced);
            app.confirm_password_prompt(window, cx);
            let password = app.session_passwords.remove(&owner);
            assert_eq!(password.is_some(), kept, "{what}");
            assert!(app.session_passwords.is_empty(), "{what}");
            let prompt = app.password_prompt.take();
            assert_eq!(prompt.is_some(), asks_again, "{what}");
        }
    });
}

#[test]
fn the_first_sync_keeps_what_was_typed_in_an_open_editor() {
    with_app(&Settings::default(), |app, window, cx| {
        app.open_snippet_editor(app.snippets[0].id, window, cx);
        app.settings_ui
            .sn_text
            .update(cx, |s, cx| s.set_value("Changed", window, cx));
        // The account has the same built-in snippet under an id of its own.
        let mut synced = app.settings_base();
        synced.snippets[0].id = Uuid::new_v4();
        app.cloud_adopt_fields(&synced);
        app.save_snippet(cx);
        let first = &app.snippets[0];
        assert_eq!((first.id, &*first.text), (synced.snippets[0].id, "Changed"));
    });
}

/// Three loops that are due, but the last is off. The first has no agent, so
/// starting it only turns it off and says so. The save that goes with that takes in
/// `change`, what another window has saved.
fn with_due_loops(change: impl FnOnce(&mut Vec<Loop>), check: impl FnOnce(&mut MuxelApp)) {
    with_app(&Settings::default(), |app, window, cx| {
        let root = muxel_store::data_dir().unwrap();
        let pid = app.workspace.add_project(Project::new("Loops", root));
        app.loops = ["First", "Second", "Off"].map(|n| Loop::new(n, pid)).into();
        app.presets[0].program = Some("no-such-agent".into());
        app.loops[1].preset_id = Some(app.presets[0].id);
        app.loops[2].enabled = false;
        for lp in &mut app.loops {
            lp.last_run = Some(1);
        }
        app.persist_settings();

        // A save takes in other windows' changes while signed in.
        let account = app.cloud.dir().unwrap().root().join("account.json");
        std::fs::create_dir_all(account.parent().unwrap()).unwrap();
        std::fs::write(account, "{}").unwrap();
        let mut theirs = app.settings_base();
        change(&mut theirs.loops);
        muxel_store::save_settings(&theirs).unwrap();
        app.tick_loops(window, cx);
        assert!(said(app, "First"));
        // Neither of the others was started.
        assert!(app.loops[1..].iter().all(|l| l.last_run == Some(1)) && !said(app, "“Off”"));
        check(app);
    });
}

fn said(app: &MuxelApp, name: &str) -> bool {
    app.notifications.iter().any(|n| n.title.contains(name))
}

#[test]
fn a_loop_that_starts_does_not_start_one_that_is_off() {
    let delete_second = |loops: &mut Vec<Loop>| drop(loops.remove(1));
    with_due_loops(delete_second, |app| {
        assert_eq!(app.loops.len(), 2, "the deletion was taken in");
    });
}

#[test]
fn a_due_loop_that_another_window_moved_is_not_started() {
    let elsewhere = Uuid::new_v4();
    let later = LoopSchedule::EveryHours { hours: u32::MAX };
    with_due_loops(
        |loops| loops[1].project_id = elsewhere,
        |app| assert_eq!(app.loops[1].project_id, elsewhere),
    );
    with_due_loops(
        |loops| loops[1].schedule = later,
        |app| assert_eq!(app.loops[1].schedule, later),
    );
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

/// A project whose layout is one shell pane, and the ids of both.
fn with_a_pane(run: impl FnOnce(&mut MuxelApp, Uuid, Uuid, &mut Window, &mut Context<MuxelApp>)) {
    with_app(&Settings::default(), |app, window, cx| {
        app.use_tmux = false;
        app.use_worktree = false;
        let pid = app.workspace.add_project(Project::new("repo", "/tmp"));
        app.workspace.active_project = Some(pid);
        let shell = Instance::from_preset(pid, &AgentPreset::shell());
        let pane = shell.id;
        app.workspace.add_instance(shell);
        app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(pane));
        app.active_instance = Some(pane);
        run(app, pid, pane, window, cx);
    });
}

/// A runner that requires input.
fn asks_first(app: &MuxelApp) -> Runner {
    Runner {
        id: Uuid::new_v4(),
        name: "Ask first".into(),
        preset_id: Some(app.presets[0].id),
        auto_mode_presses: 0,
        prompt: "Run with {{input}}".into(),
        placement: RunnerPlacement::Tab,
        require_input: true,
    }
}

#[test]
fn runners_open_in_configured_tab_left_pane_or_right_pane() {
    for (placement, at) in [
        (RunnerPlacement::Tab, None),
        (RunnerPlacement::LeftPane, Some(1)),
        (RunnerPlacement::RightPane, Some(0)),
    ] {
        with_a_pane(|app, pid, anchor, window, cx| {
            app.runners = vec![Runner {
                placement,
                require_input: false,
                ..asks_first(app)
            }];
            app.open_run_dialog(0, window, cx);
            app.execute_runner(window, cx);
            let layout = app.workspace.project(pid).unwrap().layout.as_ref().unwrap();
            match (layout, at) {
                // It joins the anchor's leaf as a second tab.
                (PaneNode::Leaf(leaf), None) => {
                    assert_eq!(leaf.tabs.len(), 2);
                    assert_eq!(leaf.tabs[0], anchor);
                }
                // The anchor is the child at `at`, and the new pane the other one.
                (
                    PaneNode::Split {
                        direction,
                        children,
                        ..
                    },
                    Some(at),
                ) => {
                    assert_eq!(*direction, SplitDirection::Horizontal);
                    assert_eq!(children[at].collect_instances(), vec![anchor]);
                    assert_eq!(children[1 - at].collect_instances().len(), 1);
                }
                _ => panic!("{placement:?} gave {layout:?}"),
            }
        });
    }
}

#[test]
fn runner_with_required_input_auto_focuses_and_blocks_empty_launch() {
    with_a_pane(|app, pid, anchor, window, cx| {
        let runner = asks_first(app);
        let runner_id = runner.id;
        app.runners = vec![runner];

        // Launching from the command palette opens the run dialog with focus in the input box.
        app.palette_project = Some(pid);
        app.run_palette_runner(runner_id, window, cx);
        assert!(app.show_run_dialog);
        let field = gpui::Focusable::focus_handle(app.runner_input.read(cx), cx);
        assert!(
            field.is_focused(window),
            "run dialog input should be focused"
        );

        // Empty or whitespace-only input refuses to launch and keeps the dialog open & focused.
        let before = app.workspace.instances.len();
        app.execute_runner(window, cx);
        assert!(app.show_run_dialog, "dialog stays open when input is empty");
        assert_eq!(app.workspace.instances.len(), before);
        assert!(field.is_focused(window));

        app.runner_input
            .update(cx, |f, cx| f.set_value("   ", window, cx));
        app.execute_runner(window, cx);
        assert!(app.show_run_dialog, "whitespace-only input is rejected");
        assert_eq!(app.workspace.instances.len(), before);
        assert!(field.is_focused(window));

        // Non-empty input launches the task.
        app.runner_input
            .update(cx, |f, cx| f.set_value("fix bug", window, cx));
        app.execute_runner(window, cx);
        assert!(!app.show_run_dialog);
        assert_eq!(app.workspace.instances.len(), before + 1);
        let spawned = app
            .workspace
            .instances
            .iter()
            .find(|i| i.id != anchor)
            .expect("spawned runner");
        assert_eq!(spawned.system_prompt.as_deref(), Some("Run with fix bug"));
    });
}

#[test]
fn runner_settings_editor_saves_placement_and_require_input() {
    with_runners(|app, second, window, cx| {
        app.open_runner_editor(second, window, cx);
        app.set_runner_placement(RunnerPlacement::LeftPane, cx);
        app.toggle_runner_require_input(cx);
        app.save_runner(cx);

        let saved = app.runners.iter().find(|r| r.id == second).unwrap();
        assert_eq!(saved.placement, RunnerPlacement::LeftPane);
        assert!(saved.require_input);
    });
}

#[test]
fn a_runner_asked_for_in_a_worktree_never_runs_outside_it() {
    with_app(&Settings::default(), |app, window, cx| {
        app.use_tmux = false;
        app.use_worktree = false;
        let pid = app.workspace.add_project(Project::new("repo", "/tmp"));
        app.workspace.active_project = Some(pid);
        let wid = Uuid::new_v4();
        app.workspace.add_worktree(Worktree {
            id: wid,
            project_id: pid,
            name: "kept".into(),
            path: "/tmp".into(),
            branch: "muxel/kept".into(),
            color: 0,
            detached: true,
            base: None,
        });
        let runner = asks_first(app);
        let runner_id = runner.id;
        app.runners = vec![runner];

        // Git is deleting it: nothing is asked.
        app.worktrees_going.insert(wid);
        app.run_runner_in_worktree(runner_id, wid, window, cx);
        assert!(!app.show_run_dialog);
        app.worktrees_going.remove(&wid);

        // It goes while the details are typed: nothing starts, and they are kept.
        app.run_runner_in_worktree(runner_id, wid, window, cx);
        assert!(app.show_run_dialog);
        app.runner_input
            .update(cx, |f, cx| f.set_value("fix bug", window, cx));
        app.workspace.remove_worktree_meta(wid);
        app.execute_runner(window, cx);
        assert!(app.workspace.instances.is_empty());
        let mut feed = app.notifications.iter();
        assert!(feed.any(|event| event.subtitle == "That worktree is gone"));
        assert!(app.run_details.iter().any(|typed| typed.text == "fix bug"));
    });
}
