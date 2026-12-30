//! Preset selection, editing and direct local launches.

use super::MuxelApp;
use crate::theme;
use gpui::{Context, TestAppContext, Window};
use muxel_core::{AgentPreset, Instance, Project, Settings, Workspace};
use uuid::Uuid;

pub(super) fn with_app<R>(
    settings: &Settings,
    run: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>) -> R,
) -> R {
    let root = std::env::temp_dir().join(format!("muxel-default-preset-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let storage = muxel_store::test_support::set_root(root.clone());
    muxel_store::save_settings(settings).unwrap();
    let mut cx = TestAppContext::single();
    cx.skip_drawing();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let window = cx.add_window(MuxelApp::new);
    let result = window.update(&mut cx, run).unwrap();
    // The app and its tasks go first, then its files, then the lease.
    drop(cx);
    std::fs::remove_dir_all(root).unwrap();
    drop(storage);
    result
}

#[test]
fn the_default_preset_opened_with_is_the_starred_one_by_id_or_name() {
    for by_name in [false, true] {
        // Saved before the app loads it: built-in preset ids are minted
        // fresh until settings are written.
        let mut settings = Settings::default();
        let codex = settings
            .presets
            .iter()
            .find(|p| p.name == "Codex")
            .expect("the built-in Codex preset")
            .id;
        settings.default_preset = if by_name {
            "Codex".to_string()
        } else {
            codex.to_string()
        };
        let (opened, starred) = with_app(&settings, |app, _, _| {
            (
                app.presets[app.current_preset].id,
                app.active_default_preset_id(),
            )
        });
        assert_eq!(opened, codex, "opens with Codex, by name: {by_name}");
        assert_eq!(starred, Some(codex), "stars Codex, by name: {by_name}");
    }
}

#[cfg(windows)]
#[test]
fn windows_preset_arguments_survive_save_reopen_and_launch() {
    let cases: &[(&str, &[&str])] = &[
        (
            r"-NoExit -File C:\profiles\default\profile.ps1",
            &["-NoExit", "-File", r"C:\profiles\default\profile.ps1"],
        ),
        (
            r#"-NoLogo -NoExit -Command "& 'C:\tools\init.ps1'""#,
            &["-NoLogo", "-NoExit", "-Command", r"& 'C:\tools\init.ps1'"],
        ),
        (
            r#"-File "C:\Program Files\tools\init.ps1""#,
            &["-File", r"C:\Program Files\tools\init.ps1"],
        ),
        (
            r"-File \\server\share\init.ps1",
            &["-File", r"\\server\share\init.ps1"],
        ),
        (
            "-ExecutionPolicy Bypass -NoProfile",
            &["-ExecutionPolicy", "Bypass", "-NoProfile"],
        ),
    ];
    super::codex_capture_tests::with_app(|cx, window| {
        let differences = window
            .update(cx, |app, window, cx| {
                let cwd = muxel_store::data_dir().unwrap();
                let project = app.workspace.add_project(Project::new("fixture", cwd));
                let mut preset = AgentPreset::shell();
                preset.program = Some("powershell.exe".into());
                let id = preset.id;
                let index = app.presets.len();
                app.presets.push(preset);
                let mut differences = Vec::new();
                for &(typed, expected) in cases {
                    app.open_preset_editor(index, window, cx);
                    app.settings_ui
                        .p_args
                        .update(cx, |s, cx| s.set_value(typed, window, cx));
                    app.save_preset(cx);
                    let saved = muxel_store::try_load_settings()
                        .unwrap()
                        .unwrap()
                        .presets
                        .into_iter()
                        .find(|p| p.id == id)
                        .unwrap();
                    let instance = Instance::from_preset(project, &saved);
                    let iid = instance.id;
                    app.workspace.add_instance(instance);
                    let (spec, _) = app.command_for(iid, None).unwrap();
                    app.presets[index] = saved;
                    app.open_preset_editor(index, window, cx);
                    let stored = &app.presets[index].args;
                    let reopened = app.settings_ui.p_args.read(cx).value().to_string();
                    if stored != expected || reopened != typed || spec.args != expected {
                        differences.push(format!(
                            "typed {typed}\nstored {stored:?}\nreopened {reopened}\nlaunch {:?}",
                            spec.args
                        ));
                    }
                }
                differences
            })
            .unwrap();
        assert!(differences.is_empty(), "{}", differences.join("\n\n"));
    });
}

fn add_shell_copy(app: &mut MuxelApp, mut preset: AgentPreset) -> Uuid {
    preset.name = "Shell copy".into();
    preset.program = None;
    let project = app
        .workspace
        .add_project(Project::new("fixture", muxel_store::data_dir().unwrap()));
    let instance = Instance::from_preset(project, &preset);
    let iid = instance.id;
    app.presets.push(preset);
    app.workspace.add_instance(instance);
    iid
}

#[test]
fn default_shell_launch_receives_preset_arguments() {
    let args = with_app(&Settings::default(), |app, _, _| {
        let preset = AgentPreset {
            model: Some("small".into()),
            effort: Some("low".into()),
            args: vec!["-NoLogo".into(), "-NoProfile".into()],
            ..AgentPreset::claude()
        };
        let iid = add_shell_copy(app, preset);
        app.command_for(iid, None).unwrap().0.args
    });
    assert_eq!(args, ["-NoLogo", "-NoProfile"]);
}

#[test]
fn cleared_agent_program_opens_a_plain_shell_on_launch_and_restore() {
    let (fresh, restored) = with_app(&Settings::default(), |app, _, _| {
        let iid = add_shell_copy(app, AgentPreset::claude());
        let fresh = app.command_for(iid, None).unwrap().0.args;
        let pane = app.workspace.instance_mut(iid).unwrap();
        pane.session_started = true;
        pane.session_id = Some(Uuid::new_v4().to_string());
        muxel_store::save_workspace(&app.workspace).unwrap();
        app.workspace = muxel_store::load_workspace().unwrap();
        // Later preset edits belong to future panes.
        app.presets
            .last_mut()
            .unwrap()
            .args
            .push("-NoProfile".into());
        (fresh, app.command_for(iid, None).unwrap().0.args)
    });
    assert_eq!(
        (fresh, restored),
        (Vec::<String>::new(), Vec::<String>::new())
    );
}

#[test]
fn restore_repairs_only_matching_legacy_shell_arguments() {
    let extras: &[&str] = &["--model", "small", "--effort=low", "-NoProfile"];
    let legacy: &[&str] = &[
        "--model",
        "small",
        "--effort=low",
        "--model",
        "small",
        "--effort=low",
        "-NoProfile",
    ];
    let edited: &[&str] = &["--model", "small", "--effort=low", "-NoLogo"];
    let shell = AgentPreset {
        name: "Shell copy".into(),
        program: None,
        model: Some("small".into()),
        effort: Some("low".into()),
        effort_flag: Some("--effort={}".into()),
        args: extras.iter().copied().map(String::from).collect(),
        ..AgentPreset::claude()
    };
    let named = AgentPreset {
        id: Uuid::new_v4(),
        name: "Program set again".into(),
        program: Some("claude".into()),
        ..shell.clone()
    };
    let settings = Settings {
        presets: vec![shell.clone(), named.clone()],
        ..Settings::default()
    };
    let cases = [
        (Some(shell.id), legacy, extras),
        (Some(named.id), legacy, extras),
        (Some(shell.id), extras, extras),
        (Some(Uuid::new_v4()), legacy, legacy),
        (Some(shell.id), edited, edited),
        (None, legacy, extras),
    ];
    let restored = with_app(&settings, |app, window, cx| {
        let mut saved = Workspace::default();
        let root = muxel_store::data_dir().unwrap();
        // Keep the saved panes in an inactive project so restore does not spawn them.
        saved.add_project(Project::new("active", root.join("active")));
        let project = saved.add_project(Project::new("shells", root.join("shells")));
        let mut ids = Vec::new();
        for (preset_id, before, _) in cases {
            let mut pane = Instance::from_preset(project, &shell);
            pane.preset_id = preset_id;
            pane.args = before.iter().copied().map(String::from).collect();
            ids.push(pane.id);
            saved.add_instance(pane);
        }
        let id = Uuid::new_v4();
        let path = muxel_store::workspace_doc_path(id).unwrap();
        muxel_store::save_workspace_to(&path, &saved).unwrap();
        app.current_workspace = Some(id);
        app.restore(muxel_store::load_workspace_from(&path).unwrap(), window, cx);
        let persisted = muxel_store::load_workspace_from(&path).unwrap();
        ids.iter()
            .map(|id| persisted.instance(*id).unwrap().args.clone())
            .collect::<Vec<_>>()
    });
    for (actual, (preset_id, before, expected)) in restored.iter().zip(cases) {
        assert_eq!(
            actual.as_slice(),
            expected,
            "preset {preset_id:?}, saved {before:?}"
        );
    }
}

#[test]
fn new_default_shell_pane_keeps_the_configured_command_and_arguments() {
    let mut settings = Settings::default();
    let index = settings
        .presets
        .iter()
        .position(|p| p.program.is_none())
        .unwrap();
    settings.presets[index].args = vec!["extra argument".into()];
    let mut persisted = serde_json::to_value(settings).unwrap();
    persisted["default_shell_command"] =
        serde_json::json!(["fish", "--init-command", "echo hello"]);
    let settings: Settings = serde_json::from_value(persisted).unwrap();
    let (program, args) = with_app(&settings, |app, window, cx| {
        let project = app
            .workspace
            .add_project(Project::new("fixture", muxel_store::data_dir().unwrap()));
        app.workspace.active_project = Some(project);
        app.use_tmux = false;
        app.use_worktree = false;
        app.place_with_preset(None, super::PlacementMode::Tab, index, window, cx);
        let iid = app
            .workspace
            .project(project)
            .unwrap()
            .first_instance()
            .unwrap();
        let spec = app.command_for(iid, None).unwrap().0;
        (spec.program, spec.args)
    });
    assert_eq!(program, "fish");
    assert_eq!(args, ["--init-command", "echo hello", "extra argument"]);
}

#[test]
fn untouched_shell_command_keeps_a_line_break() {
    let command = ["fish", "--init-command", "echo first\necho second"];
    untouched_shell_command(command);
}

#[test]
fn untouched_shell_command_keeps_a_tab() {
    untouched_shell_command(["fish", "--init-command", "echo\thello"]);
}

fn untouched_shell_command(command: [&str; 3]) {
    let settings = Settings {
        default_shell_command: command.map(str::to_owned).into(),
        ..Settings::default()
    };
    with_app(&settings, |app, window, cx| {
        app.toggle_settings(window, cx);
        app.dismiss_settings(window, cx);
        let saved = muxel_store::try_load_settings().unwrap().unwrap();
        assert_eq!(saved.default_shell_command, command);
    });
}

#[test]
fn untouched_preset_arguments_keep_a_tab() {
    check_preset_arguments("echo\thello", None);
}

#[test]
fn untouched_preset_arguments_keep_a_line_break() {
    check_preset_arguments("echo first\necho second", None);
}

#[test]
fn untouched_arguments_survive_renaming_the_preset() {
    check_preset_arguments("echo\tfirst\necho second", Some("Other shell"));
}

fn check_preset_arguments(command: &str, rename: Option<&str>) {
    let mut settings = Settings::default();
    let mut preset = AgentPreset::shell();
    let id = preset.id;
    preset.name = "Fish".into();
    preset.program = Some("fish".into());
    preset.args = vec!["--init-command".into(), command.into()];
    settings.presets.push(preset);
    with_app(&settings, |app, window, cx| {
        app.toggle_settings(window, cx);
        let index = app.presets.iter().position(|p| p.id == id).unwrap();
        app.open_preset_editor(index, window, cx);
        if let Some(name) = rename {
            app.settings_ui
                .p_name
                .update(cx, |field, cx| field.set_value(name, window, cx));
        }
        app.save_preset(cx);
        app.dismiss_settings(window, cx);
        let saved = muxel_store::try_load_settings().unwrap().unwrap();
        let preset = saved.presets.iter().find(|p| p.id == id).unwrap();
        assert_eq!(preset.name, rename.unwrap_or("Fish"));
        assert_eq!(preset.args, ["--init-command", command]);
    });
}

#[test]
fn default_shell_command_editor_saves_quoted_arguments_and_rejects_invalid_input() {
    use super::settings_shell::TextSetting;

    with_app(&Settings::default(), |app, window, cx| {
        app.show_settings = true;
        let input = app.settings_ui.default_shell_command.clone();
        let command = r#""/opt/shells/my fish" --init-command "echo hi""#;
        input.update(cx, |field, cx| field.set_value(command, window, cx));
        app.apply_text_setting(TextSetting::DefaultShellCommand, window, cx);
        let saved = || {
            muxel_store::try_load_settings()
                .unwrap()
                .unwrap()
                .default_shell_command
        };
        assert_eq!(
            saved(),
            ["/opt/shells/my fish", "--init-command", "echo hi"]
        );

        // Untouched field does not re-validate or emit an event when flushed.
        let notifs_before = app.notifications.len();
        app.load_behavior_inputs(window, cx);
        app.apply_text_setting(TextSetting::DefaultShellCommand, window, cx);
        assert_eq!(app.notifications.len(), notifs_before);

        input.update(cx, |field, cx| field.set_value(r#""unclosed"#, window, cx));
        app.apply_text_setting(TextSetting::DefaultShellCommand, window, cx);
        assert_eq!(
            saved(),
            ["/opt/shells/my fish", "--init-command", "echo hi"]
        );
        assert_eq!(
            muxel_core::split_preset_args(input.read(cx).value().as_ref()).unwrap(),
            saved(),
        );

        #[cfg(not(windows))]
        {
            input.update(cx, |field, cx| field.set_value("fish value\\ ", window, cx));
            app.apply_text_setting(TextSetting::DefaultShellCommand, window, cx);
            assert_eq!(saved(), ["fish", "value "]);
        }

        input.update(cx, |field, cx| field.set_value("", window, cx));
        app.apply_text_setting(TextSetting::DefaultShellCommand, window, cx);
        assert!(saved().is_empty());
    });
}

#[test]
fn default_shell_command_leaves_remote_and_explicit_programs_to_their_presets() {
    let settings = Settings {
        default_shell_command: vec!["fish".into(), "-l".into()],
        ..Settings::default()
    };
    with_app(&settings, |app, _, _| {
        let mut remote = Project::new("remote", "/tmp/remote");
        remote.remote = Some(muxel_core::RemoteRef {
            host_id: Uuid::new_v4(),
            remote_root: "/tmp/remote".into(),
        });
        let remote = app.workspace.add_project(remote);
        let local = app
            .workspace
            .add_project(Project::new("local", "/tmp/local"));
        let preset = AgentPreset::codex();
        assert_eq!(
            app.instance_from_preset(local, &preset).program,
            preset.program
        );
        assert!(
            app.instance_from_preset(remote, &AgentPreset::shell())
                .program
                .is_none()
        );
    });
}
