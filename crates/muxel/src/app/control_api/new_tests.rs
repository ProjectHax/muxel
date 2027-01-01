//! Compile the production mutation boundary with inert UI/launch adapters.
//! Domain selection, validation and policy are real; the only replacements are
//! window identity and the final methods that would focus, persist and spawn.

use super::super::{ConfirmAction, PlacementMode, WorktreeChoice, resolve_agent_launch};
use super::{ControlTurn, CtlResult, control_launch_spec, control_program_writable};
use muxel_core::control::{self as ctl, CreationPolicy, ErrorCode};
use muxel_core::readaloud;
use muxel_core::{AgentPreset, Instance, PaneNode, Project, Settings, SplitDirection, Workspace};
use muxel_terminal::CommandSpec;
use serde_json::{Value, json};
use std::marker::PhantomData;
use std::path::Path;
use uuid::Uuid;

#[path = "new.rs"]
#[allow(
    clippy::duplicate_mod,
    reason = "exercise the production method with inert UI and spawn adapters"
)]
mod production;

#[derive(Clone, Copy)]
struct WindowHandle(u8);
impl WindowHandle {
    fn window_id(self) -> u8 {
        self.0
    }
}

#[derive(Default)]
struct Window {
    activations: usize,
}
impl Window {
    fn window_handle(&self) -> WindowHandle {
        WindowHandle(1)
    }
    fn activate_window(&mut self) {
        self.activations += 1;
    }
}

struct Context<T>(PhantomData<T>);
struct SecondaryWindow {
    pid: Uuid,
    handle: WindowHandle,
    active: bool,
}
struct PendingConfirm {
    action: ConfirmAction,
}

struct MuxelApp {
    settings: Settings,
    workspace: Workspace,
    presets: Vec<AgentPreset>,
    current_preset: usize,
    current_workspace: Option<Uuid>,
    workspace_busy: Option<Uuid>,
    use_tmux: bool,
    tmux_available: bool,
    confirm_quit: bool,
    restart_preparing: bool,
    show_quit_confirm: bool,
    confirm: Option<PendingConfirm>,
    secondary_windows: Vec<SecondaryWindow>,
    main_window: Option<WindowHandle>,
    active_instance: Option<Uuid>,
    /// The panes with a live terminal view (the app keeps the view itself).
    terminals: std::collections::HashMap<Uuid, ()>,
    popped_out: Option<Uuid>,
    selections: usize,
    placements: usize,
    persists: usize,
    launches: usize,
    control_turns: std::collections::HashMap<Uuid, ControlTurn>,
    reject_placement: bool,
}

impl MuxelApp {
    fn caller_running(&self, pane: Uuid, _: &Context<Self>) -> bool {
        self.terminals.contains_key(&pane) || self.popped_out == Some(pane)
    }

    fn fixture() -> Self {
        let mut project = Project::new("repo", std::env::current_dir().unwrap());
        let pid = project.id;
        let existing = Instance::shell(pid);
        let active_instance = Some(existing.id);
        let terminals = [(existing.id, ())].into();
        project.layout = Some(PaneNode::leaf(existing.id));
        Self {
            settings: Settings {
                control_enabled: true,
                control_allow_new: CreationPolicy::Allow,
                ..Settings::default()
            },
            workspace: Workspace {
                projects: vec![project],
                instances: vec![existing],
                active_project: Some(pid),
                ..Workspace::default()
            },
            presets: vec![AgentPreset::shell(), AgentPreset::codex()],
            current_preset: 0,
            current_workspace: Some(Uuid::new_v4()),
            workspace_busy: None,
            use_tmux: false,
            tmux_available: false,
            confirm_quit: false,
            restart_preparing: false,
            show_quit_confirm: false,
            confirm: None,
            secondary_windows: vec![],
            main_window: Some(WindowHandle(1)),
            active_instance,
            terminals,
            popped_out: None,
            selections: 0,
            placements: 0,
            persists: 0,
            launches: 0,
            control_turns: Default::default(),
            reject_placement: false,
        }
    }

    fn select_project(&mut self, pid: Uuid, _: &mut Window, _: &mut Context<Self>) {
        self.selections += 1;
        self.workspace.active_project = Some(pid);
    }

    #[allow(clippy::too_many_arguments)]
    fn place_and_spawn_with_focus(
        &mut self,
        pid: Uuid,
        instance: Instance,
        placement: PlacementMode,
        target: Option<Uuid>,
        worktree: Option<WorktreeChoice>,
        focus: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.placements += 1;
        if self.reject_placement {
            return;
        }
        if instance.control_prompt {
            assert!(
                self.control_turns.contains_key(&instance.id),
                "publish pending before placement"
            );
        }
        assert!(matches!(worktree, Some(WorktreeChoice::None)));
        let direction = match placement {
            PlacementMode::Tab => None,
            PlacementMode::Split(direction) => Some(direction),
        };
        assert!(ctl::place_new_pane(
            &mut self.workspace.project_mut(pid).unwrap().layout,
            target,
            instance.id,
            direction,
            !focus,
        ));
        if focus {
            self.active_instance = Some(instance.id);
        }
        self.workspace.instances.push(instance);
        self.persists += 1;
        self.launches += 1;
    }

    fn open(&mut self, options: ctl::NewOptions, window: &mut Window) -> CtlResult<Value> {
        self.control_new(
            self.workspace.projects[0].id,
            options,
            true,
            window,
            &mut Context(PhantomData),
        )
    }

    fn snapshot(&self, window: &Window) -> Value {
        json!({
            "workspace": self.workspace, "settings": self.settings,
            "active_instance": self.active_instance, "preset": self.current_preset,
            "selections": self.selections, "placements": self.placements,
            "persists": self.persists, "launches": self.launches,
            "activations": window.activations,
            "control_turns": self.control_turns.len(),
        })
    }

    fn refuses_without_mutation(&mut self, options: ctl::NewOptions, message: &str) {
        let mut window = Window::default();
        let before = self.snapshot(&window);
        let result = self.open(options, &mut window);
        assert!(
            self.snapshot(&window) == before,
            "refusal mutated state: {result:?}"
        );
        let error = result.expect_err("request should be refused");
        assert!(
            error.message.contains(message),
            "unexpected refusal: {error}"
        );
    }
}

/// Bare names resolve through one absolute PATH entry here; the PATH rules
/// themselves are muxel-core's `launches_known_agent`.
fn launches_known_agent(instance: &Instance) -> bool {
    let root = std::env::temp_dir();
    muxel_core::launches_known_agent(instance.program.as_deref(), Some(root.as_os_str()), |_| {
        true
    })
}

fn argv(program: &str) -> ctl::NewOptions {
    ctl::NewOptions {
        argv: Some(vec![
            program.into(),
            "caller-selected command".into(),
            "".into(),
        ]),
        ..Default::default()
    }
}

#[test]
fn control_new_parameters_validate_before_mutation_and_preserve_allow_policy() {
    let mut app = MuxelApp::fixture();
    app.settings.control_allow_new = CreationPolicy::Allow;
    app.presets = vec![AgentPreset::claude()];
    app.current_preset = 0;
    app.refuses_without_mutation(
        ctl::NewOptions {
            model: Some("--bad".into()),
            ..Default::default()
        },
        "--model needs",
    );
    app.presets[0].effort_flag = None;
    app.refuses_without_mutation(
        ctl::NewOptions {
            effort: Some("high".into()),
            ..Default::default()
        },
        "Effort flag",
    );
    app.presets[0].effort_flag = Some("--effort".into());
    let options = ctl::NewOptions {
        model: Some("sonnet".into()),
        effort: Some("high".into()),
        ..Default::default()
    };
    let instance = app
        .prepare_control_new(app.workspace.projects[0].id, &options)
        .unwrap();
    assert_eq!(
        app.creation_decision(&instance),
        ctl::CreationDecision::Allow
    );
    let result = app.open(options, &mut Window::default()).unwrap();
    assert_eq!(
        result["args"],
        json!(["--model", "sonnet", "--effort", "high"])
    );
    assert_eq!(app.launches, 1);
}

#[test]
fn a_system_prompt_is_refused_before_a_pane_opens_when_the_launch_cannot_carry_it() {
    let mut app = MuxelApp::fixture();
    app.presets = vec![AgentPreset::claude()];
    app.current_preset = 0;
    let rules = |text: &str| ctl::NewOptions {
        system_prompt: Some(text.into()),
        ..Default::default()
    };
    app.presets[0].injection = muxel_core::InjectionMode::TypeIn;
    app.refuses_without_mutation(rules("be terse"), "no channel");
    app.presets[0] = AgentPreset::claude();
    #[cfg(windows)]
    {
        let dir = std::env::temp_dir().join(format!("muxel-rules-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let shim = dir.join("claude.cmd");
        std::fs::write(&shim, "@echo off\r\n").unwrap();
        app.presets[0].program = Some(shim.display().to_string());
        for syntax in ["say \"hi\"", "100%", "a & b", "a | b", "<b>", "a ^ b"] {
            app.refuses_without_mutation(rules(syntax), "from it");
        }
        app.refuses_without_mutation(rules(&"x".repeat(9_000)), "too long");
        app.open(rules("be terse\nand kind"), &mut Window::default())
            .unwrap();
        assert_eq!(app.launches, 1);
        // Not the caller's doing, so the reply doesn't ask them to change it.
        app.workspace.projects[0].accomplishments_enabled = true;
        app.refuses_without_mutation(rules("be terse"), "turn off accomplishments");
        app.open(ctl::NewOptions::default(), &mut Window::default())
            .unwrap();
        app.workspace.projects[0].accomplishments_enabled = false;
        app.launches = 1;
        std::fs::remove_dir_all(dir).unwrap();
        app.presets[0] = AgentPreset::claude();
        app.presets[0].program = Some(std::env::current_exe().unwrap().display().to_string());
        app.open(rules("say \"hi\" & <b>"), &mut Window::default())
            .unwrap();
        app.open(rules(&"x".repeat(10_000)), &mut Window::default())
            .unwrap();
        assert_eq!(app.launches, 3);
    }
}

#[test]
fn a_system_prompt_too_long_for_tmux_is_refused_before_a_pane_opens() {
    let mut app = MuxelApp::fixture();
    let mut preset = AgentPreset::claude();
    preset.program = Some(std::env::current_exe().unwrap().display().to_string());
    app.presets = vec![preset];
    let rules = |text: String| ctl::NewOptions {
        system_prompt: Some(text),
        ..Default::default()
    };
    (app.use_tmux, app.tmux_available) = (true, true);
    app.refuses_without_mutation(rules("é".repeat(10_000)), "too long");
    app.open(rules("x".repeat(10_000)), &mut Window::default())
        .unwrap();
    // tmux isn't used where it isn't installed.
    app.tmux_available = false;
    app.open(rules("é".repeat(10_000)), &mut Window::default())
        .unwrap();
    assert_eq!(app.launches, 2);
}

/// Muse gets the text only through a hook, so where muxel can't add one the
/// request is refused. The reply doesn't quote this computer's settings.
#[test]
fn a_system_prompt_muse_would_never_see_is_refused_before_a_pane_opens() {
    let root = std::env::temp_dir().join(format!("muxel-muse-new-{}", Uuid::new_v4()));
    std::fs::create_dir_all(root.join("muse")).unwrap();
    let settings = root.join("muse/settings.json");
    let mut app = MuxelApp::fixture();
    let mut preset = AgentPreset::muse();
    // Never started: only its name and that it is no batch file matter.
    preset.program = Some(root.join("muse.exe").display().to_string());
    for name in ["XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
        preset.env.push(muxel_core::EnvVar {
            key: name.into(),
            value: root.display().to_string(),
        });
    }
    app.presets = vec![preset];
    let rules = || ctl::NewOptions {
        system_prompt: Some("be terse".into()),
        ..Default::default()
    };
    std::fs::write(&settings, "not JSON").unwrap();
    app.refuses_without_mutation(rules(), "can't add its hook");
    let error = app.open(rules(), &mut Window::default()).unwrap_err();
    assert!(!error.message.contains("JSON"), "{error}");
    // An ordinary pane still opens, without the hook.
    app.open(ctl::NewOptions::default(), &mut Window::default())
        .unwrap();
    std::fs::write(&settings, "{}").unwrap();
    app.open(rules(), &mut Window::default()).unwrap();
    assert_eq!(app.launches, 2);
    std::fs::remove_dir_all(root).unwrap();
}

const COMMAND_SETTING: &str = "Also allow typing into shell panes";

fn target_project(app: &mut MuxelApp, empty: bool) -> (Uuid, Option<Uuid>) {
    let mut project = Project::new("other", std::env::current_dir().unwrap());
    let existing = (!empty).then(|| Instance::shell(project.id));
    let selected = existing.as_ref().map(|instance| instance.id);
    if let Some(existing) = existing {
        project.layout = Some(PaneNode::leaf(existing.id));
        app.terminals.insert(existing.id, ());
        app.workspace.instances.push(existing);
    }
    let pid = project.id;
    app.workspace.projects.push(project);
    (pid, selected)
}

#[test]
fn control_new_default_preserves_project_tab_and_focus_without_window_activation() {
    for background in [false, true] {
        for placement in [
            ctl::NewPlacement::Tab,
            ctl::NewPlacement::Right,
            ctl::NewPlacement::Down,
        ] {
            for empty in [false, true] {
                let mut app = MuxelApp::fixture();
                let active = app.active_instance;
                let project = app.workspace.active_project;
                let current_layout = app.workspace.projects[0].layout.clone();
                let (pid, selected) = target_project(&mut app, empty);
                let mut window = Window::default();
                let result = app
                    .control_new(
                        pid,
                        ctl::NewOptions {
                            preset: Some("Codex".into()),
                            background,
                            placement,
                            ..Default::default()
                        },
                        true,
                        &mut window,
                        &mut Context(PhantomData),
                    )
                    .unwrap();
                let iid: Uuid = serde_json::from_value(result["uuid"].clone()).unwrap();
                assert!(app.workspace.instance(iid).is_some());
                assert_eq!(app.active_instance, active);
                assert_eq!(app.workspace.active_project, project);
                assert_eq!(app.workspace.projects[0].layout, current_layout);
                assert_eq!(app.selections, 0);
                assert_eq!(window.activations, 0);
                if let Some(selected) = selected {
                    let PaneNode::Leaf(leaf) = app
                        .workspace
                        .project(pid)
                        .unwrap()
                        .layout
                        .as_ref()
                        .unwrap()
                        .leaf_containing(selected)
                        .unwrap()
                    else {
                        panic!("expected leaf");
                    };
                    assert_eq!(leaf.tabs[leaf.active], selected);
                }
            }
        }
    }
}

#[test]
fn control_new_focus_selects_the_new_pane_project_and_activates_its_window() {
    for background in [false, true] {
        for placement in [
            ctl::NewPlacement::Tab,
            ctl::NewPlacement::Right,
            ctl::NewPlacement::Down,
        ] {
            let mut app = MuxelApp::fixture();
            let (pid, _) = target_project(&mut app, false);
            let mut window = Window::default();
            let result = app
                .control_new(
                    pid,
                    ctl::NewOptions {
                        preset: Some("Codex".into()),
                        focus: true,
                        background,
                        placement,
                        ..Default::default()
                    },
                    true,
                    &mut window,
                    &mut Context(PhantomData),
                )
                .unwrap();
            let iid: Uuid = serde_json::from_value(result["uuid"].clone()).unwrap();
            assert_eq!(result["focused"], true);
            assert_eq!(app.active_instance, Some(iid));
            assert_eq!(app.workspace.active_project, Some(pid));
            assert_eq!(app.selections, 1);
            assert_eq!(window.activations, 1);
            let PaneNode::Leaf(leaf) = app
                .workspace
                .project(pid)
                .unwrap()
                .layout
                .as_ref()
                .unwrap()
                .leaf_containing(iid)
                .unwrap()
            else {
                panic!("expected leaf");
            };
            assert_eq!(leaf.tabs[leaf.active], iid);
        }
    }
}

fn open_from(app: &mut MuxelApp, requesting_pane: Option<Uuid>) -> Uuid {
    open_placed(app, requesting_pane, ctl::NewPlacement::Tab)
}

fn open_placed(
    app: &mut MuxelApp,
    requesting_pane: Option<Uuid>,
    placement: ctl::NewPlacement,
) -> Uuid {
    let result = app
        .open(
            ctl::NewOptions {
                preset: Some("Codex".into()),
                requesting_pane,
                placement,
                ..Default::default()
            },
            &mut Window::default(),
        )
        .unwrap();
    serde_json::from_value(result["uuid"].clone()).unwrap()
}

/// The fixture's focused pane with `beside` split to its right, in one row.
fn focused_beside(app: &mut MuxelApp, beside: Instance, live: bool) -> (Uuid, Uuid) {
    let pid = app.workspace.projects[0].id;
    let focused = app.active_instance.unwrap();
    let beside_id = beside.id;
    let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
    assert!(muxel_core::split(
        layout,
        focused,
        SplitDirection::Horizontal,
        beside_id
    ));
    app.workspace.instances.push(beside);
    if live {
        app.terminals.insert(beside_id, ());
    }
    (focused, beside_id)
}

fn group(app: &MuxelApp, iid: Uuid) -> Vec<Uuid> {
    let layout = app.workspace.projects[0].layout.as_ref();
    layout.unwrap().tab_group(iid).unwrap().to_vec()
}

#[test]
fn control_new_opens_in_the_calling_panes_group_else_the_focused_group() {
    let mut app = MuxelApp::fixture();
    let pid = app.workspace.projects[0].id;
    let (focused, caller) = focused_beside(&mut app, Instance::shell(pid), true);

    // An agent in the right-hand group asks while the left-hand group has focus.
    let from_caller = open_from(&mut app, Some(caller));
    assert_eq!(group(&app, caller), [caller, from_caller]);

    // A caller outside this project, a closed one, or none gets the focused group.
    let (_, other_project_pane) = target_project(&mut app, false);
    let from_elsewhere = open_from(&mut app, other_project_pane);
    let from_closed = open_from(&mut app, Some(Uuid::new_v4()));
    let from_outside = open_from(&mut app, None);
    assert_eq!(
        group(&app, focused),
        [focused, from_elsewhere, from_closed, from_outside]
    );
    assert_eq!(app.active_instance, Some(focused));
}

#[test]
fn a_popped_out_caller_is_the_opener_but_does_not_choose_the_tab_group() {
    let mut app = MuxelApp::fixture();
    let focused = app.active_instance.unwrap();
    let caller = Instance::shell(app.workspace.projects[0].id);
    let id = caller.id;
    app.workspace.instances.push(caller);
    app.popped_out = Some(id);

    let child = open_from(&mut app, Some(id));
    assert_eq!(app.workspace.instance(child).unwrap().opened_by, Some(id));
    assert_eq!(group(&app, focused), [focused, child]);
}

#[test]
fn control_new_records_only_a_live_caller_in_this_project() {
    let mut app = MuxelApp::fixture();
    let pid = app.workspace.projects[0].id;
    let (_, caller) = focused_beside(&mut app, Instance::shell(pid), true);
    let child = open_from(&mut app, Some(caller));
    let child = app.workspace.instance(child).unwrap();
    assert_eq!(child.opened_by, Some(caller));
    assert!(child.opened_at.is_some());
    let args = ["new", "repo", "--top-level", "--preset", "Codex"].map(String::from);
    let ctl::CliCommand::Request(ctl::Command::New { mut options, .. }) =
        ctl::parse_cli(&args).unwrap()
    else {
        panic!("expected a new pane");
    };
    options.requesting_pane = Some(caller);
    let response = app.open(options, &mut Window::default()).unwrap();
    let top = serde_json::from_value(response["uuid"].clone()).unwrap();
    assert_eq!(app.workspace.instance(top).unwrap().opened_by, None);
    assert_eq!(group(&app, top), group(&app, caller));
    let (_, other) = target_project(&mut app, false);
    let unrelated = open_from(&mut app, other);
    assert_eq!(app.workspace.instance(unrelated).unwrap().opened_by, None);
    app.terminals.remove(&caller);
    let stale = open_from(&mut app, Some(caller));
    assert_eq!(app.workspace.instance(stale).unwrap().opened_by, None);
}

#[test]
fn control_new_split_goes_beside_the_calling_pane() {
    let mut app = MuxelApp::fixture();
    let pid = app.workspace.projects[0].id;
    let (focused, caller) = focused_beside(&mut app, Instance::shell(pid), true);

    let split = open_placed(&mut app, Some(caller), ctl::NewPlacement::Right);
    let row = app.workspace.projects[0].layout.as_ref().unwrap();
    assert_eq!(row.collect_instances(), [focused, caller, split]);
}

#[test]
fn control_new_trusts_a_declared_caller_only_when_it_is_a_live_terminal() {
    // The approval card names the requesting pane only when it is a live
    // terminal, so no other id may steer where the new pane lands.
    let not_live_terminals: [fn(Uuid) -> Instance; 3] = [
        |pid| Instance::editor(pid, Some("notes.md".into())),
        |pid| Instance::browser(pid, "https://example.com".into()),
        // A terminal pane whose process hasn't started (or failed to).
        Instance::shell,
    ];
    for beside in not_live_terminals {
        let mut app = MuxelApp::fixture();
        let pid = app.workspace.projects[0].id;
        let (focused, declared) = focused_beside(&mut app, beside(pid), false);

        let opened = open_from(&mut app, Some(declared));
        assert_eq!(group(&app, focused), [focused, opened]);
        assert_eq!(group(&app, declared), [declared]);
    }
}

#[test]
fn control_new_startup_wait_is_pending_before_placement_until_actual_submission() {
    let mut app = MuxelApp::fixture();
    let result = app
        .open(
            ctl::NewOptions {
                preset: Some("Codex".into()),
                prompt: Some("task".into()),
                ..Default::default()
            },
            &mut Window::default(),
        )
        .unwrap();
    let iid: Uuid = serde_json::from_value(result["uuid"].clone()).unwrap();
    let instance = app.workspace.instance(iid).unwrap();
    assert!(instance.control_created);
    let turn = app.control_turns.get(&iid).unwrap();
    let activity = muxel_core::AgentActivity::default();
    assert!(turn.awaiting_reply(Some(ctl::AgentState::Idle), &activity, 90_000));
    let owner = turn.startup.as_ref().unwrap().claim().unwrap();
    let spec = control_launch_spec(
        Some(instance),
        Some(turn),
        Some(owner),
        CommandSpec::program("codex", vec![]).with_startup_input("task"),
    );
    assert!(!spec.allow_shell_fallback);
    spec.startup_turn.as_ref().unwrap().enter_admitted(90_001);
    assert!(turn.awaiting_reply(Some(ctl::AgentState::Idle), &activity, 120_000));
    spec.startup_turn
        .as_ref()
        .unwrap()
        .submitted(90_001, Uuid::nil());
    assert!(turn.awaiting_reply(Some(ctl::AgentState::Idle), &activity, 90_002));
    let completed = muxel_core::AgentActivity {
        completed_at: Some(90_003),
        ..Default::default()
    };
    assert!(!turn.awaiting_reply(Some(ctl::AgentState::Done), &completed, 90_004));
}

#[test]
fn control_new_submission_failure_is_visible_without_claiming_terminal_exit() {
    let mut app = MuxelApp::fixture();
    let result = app
        .open(
            ctl::NewOptions {
                preset: Some("Codex".into()),
                prompt: Some("task".into()),
                ..Default::default()
            },
            &mut Window::default(),
        )
        .unwrap();
    let iid: Uuid = serde_json::from_value(result["uuid"].clone()).unwrap();
    let turn = app.control_turns.get(&iid).unwrap();
    let owner = turn.startup.as_ref().unwrap().claim().unwrap();
    owner.enter_admitted(10);
    owner.fail(ctl::StartupFailure::NotAccepted);
    drop(owner);
    assert!(!turn.awaiting_reply(Some(ctl::AgentState::Idle), &Default::default(), 50_000));
    assert!(turn.startup_error().unwrap().contains("not confirmed"));
    assert!(app.workspace.instance(iid).is_some());
}

#[test]
fn control_new_failed_placement_rolls_back_pending_and_plain_creation_has_no_task() {
    let mut app = MuxelApp::fixture();
    app.reject_placement = true;
    assert!(
        app.open(
            ctl::NewOptions {
                preset: Some("Codex".into()),
                prompt: Some("task".into()),
                ..Default::default()
            },
            &mut Window::default()
        )
        .is_err()
    );
    assert!(app.control_turns.is_empty());
    app.reject_placement = false;
    let reply = app
        .open(
            ctl::NewOptions {
                preset: Some("Codex".into()),
                ..Default::default()
            },
            &mut Window::default(),
        )
        .unwrap();
    let iid: Uuid = serde_json::from_value(reply["uuid"].clone()).unwrap();
    assert!(app.workspace.instance(iid).unwrap().control_created);
    assert!(app.control_turns.is_empty());
}

#[test]
fn control_new_startup_lost_owner_suppresses_input_and_controller_drop_cancels_live_owner() {
    let mut instance = Instance::from_preset(Uuid::new_v4(), &AgentPreset::codex());
    instance.control_prompt = true;
    instance.system_prompt = Some("task".into());
    let turn = ControlTurn::startup("task".into());
    let signal = turn.startup.as_ref().unwrap().clone();
    let owner = signal.claim().unwrap();
    let ordinary = CommandSpec::program("codex", vec![])
        .with_startup_input("task")
        .with_auto_mode(2);
    // Even without the outside-creation marker (a duplicate drops it), a task
    // with no runtime owner is never typed by ordinary automation.
    let unmarked = control_launch_spec(Some(&instance), None, None, ordinary.clone());
    assert!(unmarked.allow_shell_fallback);
    assert!(unmarked.startup_input.is_none());
    assert!(!unmarked.submit);
    instance.control_created = true;
    let restored = control_launch_spec(Some(&instance), None, None, ordinary.clone());
    assert!(
        restored.startup_input.is_none(),
        "cancelled startup must not replay after losing runtime state"
    );
    assert!(!restored.submit);
    let cancelled = control_launch_spec(Some(&instance), Some(&turn), None, ordinary);
    assert!(cancelled.startup_input.is_none());
    assert_eq!(cancelled.auto_mode_presses, 0);
    assert!(!cancelled.submit);
    assert!(!owner.is_pending());
    // Consumed tasks must not suppress a later fresh conversation's automatic
    // instructions merely because their old control-turn record still exists.
    instance.system_prompt = None;
    let ordinary = CommandSpec::program("codex", vec![]).with_startup_input("new rules");
    let spec = control_launch_spec(Some(&instance), Some(&turn), None, ordinary);
    assert_eq!(spec.startup_input.as_deref(), Some("new rules"));
    let next = ControlTurn::startup("next".into());
    let next_owner = next.startup.as_ref().unwrap().claim().unwrap();
    drop(next);
    assert!(!next_owner.is_pending());
}

const CREATION_SETTING: &str = "Outside terminal creation";

#[test]
fn control_new_policy_creation_opt_in_denies_all_launch_classes() {
    for current_preset in [0, 1] {
        for options in [
            ctl::NewOptions::default(),
            ctl::NewOptions {
                preset: Some("Codex".into()),
                ..Default::default()
            },
            ctl::NewOptions {
                preset: Some(AgentPreset::shell().name),
                ..Default::default()
            },
            argv(std::env::current_exe().unwrap().to_str().unwrap()),
        ] {
            for background in [false, true] {
                let mut app = MuxelApp::fixture();
                app.current_preset = current_preset;
                app.settings.control_allow_new = CreationPolicy::Off;
                app.settings.control_allow_shells = true;
                let mut options = options.clone();
                options.background = background;
                app.refuses_without_mutation(options, CREATION_SETTING);
            }
        }
    }
    let mut app = MuxelApp::fixture();
    app.settings.control_allow_new = CreationPolicy::Off;
    app.settings.control_allow_shells = true;
    app.presets.clear();
    app.refuses_without_mutation(ctl::NewOptions::default(), CREATION_SETTING);
}

#[test]
fn control_new_policy_creation_opt_in_is_checked_at_admission() {
    let source = include_str!("../control_api.rs");
    let admission = source
        .split("fn control_command(")
        .nth(1)
        .unwrap()
        .split("    fn control_new_destination(")
        .next()
        .unwrap();
    let gate = admission
        .find("self.settings.control_allow_new == ctl::CreationPolicy::Off")
        .expect("admission must check creation opt-in");
    assert!(gate < admission.find("self.current_workspace.is_none()").unwrap());
    assert!(gate < admission.find("self.control_turns.retain(").unwrap());
    let compact = admission.split_whitespace().collect::<String>();
    assert!(
        compact.contains("matches!(&command,Command::New{..})&&self.settings.control_allow_new==ctl::CreationPolicy::Off")
    );
}

#[test]
fn control_new_policy_raw_write_revocation() {
    let mut app = MuxelApp::fixture();
    let project = &app.workspace.projects[0];
    for program in [
        "codex",
        "claude",
        "python",
        "wsl",
        "renamed-shell",
        "unknown-program",
    ] {
        let instance = argv(program).instance(project, &[], 0).unwrap();
        let before = serde_json::to_value(&instance).unwrap();
        app.settings.control_allow_shells = true;
        assert!(
            control_program_writable(&instance, app.settings.control_allow_shells, false).is_ok()
        );
        app.settings.control_allow_shells = false;
        let error = control_program_writable(&instance, app.settings.control_allow_shells, false)
            .expect_err("raw-command write permission revoked");
        assert!(
            error.message.contains(COMMAND_SETTING),
            "unexpected refusal: {error}"
        );
        assert!(
            !error.message.contains("is a shell"),
            "raw program mislabeled: {error}"
        );
        assert_eq!(error.code, Some(ErrorCode::CommandPermissionRequired));
        assert_eq!(serde_json::to_value(&instance).unwrap(), before);
    }
}

#[test]
fn control_new_policy_configured_agent_writes_survive_shell_opt_out() {
    let mut app = MuxelApp::fixture();
    app.settings.control_allow_new = CreationPolicy::Off;
    assert!(app.settings.control_enabled);
    assert!(!app.settings.control_allow_shells);
    let instance = Instance::from_preset(app.workspace.projects[0].id, &AgentPreset::codex());
    assert!(!instance.literal_argv);
    assert!(control_program_writable(&instance, app.settings.control_allow_shells, false).is_ok());
    app.settings.control_allow_shells = true;
    for instance in [
        Instance::shell(app.workspace.projects[0].id),
        argv("codex")
            .instance(&app.workspace.projects[0], &[], 0)
            .unwrap(),
    ] {
        assert!(
            control_program_writable(&instance, app.settings.control_allow_shells, false).is_ok()
        );
    }
}

#[test]
fn control_fallback_shell_permission_tracks_restored_and_relaunched_agent() {
    let app = MuxelApp::fixture();
    let original = Instance::from_preset(app.workspace.projects[0].id, &AgentPreset::codex());
    let saved = serde_json::to_value(&original).unwrap();
    for restored in [false, true] {
        let instance = if restored {
            serde_json::from_value::<Instance>(saved.clone()).unwrap()
        } else {
            original.clone()
        };
        assert!(!instance.control_created);
        assert!(control_program_writable(&instance, false, false).is_ok());
        let missing = std::env::temp_dir()
            .join(format!("muxel-missing-agent-{}", Uuid::new_v4()))
            .join("codex.exe");
        assert!(!missing.exists());
        let spec = control_launch_spec(
            Some(&instance),
            None,
            None,
            CommandSpec::program(missing.to_string_lossy().into_owned(), vec![]),
        );
        assert!(spec.allow_shell_fallback);
        let fallback =
            muxel_terminal::TerminalLaunch::spawn_for_instance(spec, (80, 24), instance.id)
                .expect("ordinary agent failure must install the real fallback shell");
        assert!(fallback.launch_error().is_some());
        for grant in [false, true, false] {
            let result =
                control_program_writable(&instance, grant, fallback.launch_error().is_some());
            if grant {
                assert!(result.is_ok());
            } else {
                let error = result.expect_err("saved agent metadata must not authorize its shell");
                assert!(error.message.contains(COMMAND_SETTING));
                assert_eq!(error.code, Some(ErrorCode::NotRunning));
            }
        }
        drop(fallback);

        // The test executable stands in for an installed agent: --help exits
        // without starting another test or contacting a provider. A fresh
        // successful launch must clear the old fallback's permission requirement.
        let spec = control_launch_spec(
            Some(&instance),
            None,
            None,
            CommandSpec::program(
                std::env::current_exe().unwrap().display().to_string(),
                vec!["--help".into()],
            ),
        );
        let relaunched =
            muxel_terminal::TerminalLaunch::spawn_for_instance(spec, (80, 24), instance.id)
                .expect("successful requested process must launch without a fallback");
        assert!(relaunched.launch_error().is_none());
        assert!(
            control_program_writable(&instance, false, relaunched.launch_error().is_some()).is_ok()
        );
        assert_eq!(serde_json::to_value(&instance).unwrap(), saved);
    }
}

#[test]
fn control_write_policy_recognizes_known_agent_names_without_local_resolution() {
    let app = MuxelApp::fixture();
    let custom = std::env::temp_dir().join("custom-agent").join("CoDeX.EXE");
    for (program, known) in [
        ("codex", true),
        ("claude", true),
        (custom.to_str().unwrap(), true),
        ("ssh", false),
        ("wsl.exe", false),
        ("python", false),
        ("python3", false),
        ("node", false),
        ("claude-wrapper.sh", false),
        ("./codex", true),
    ] {
        let mut instance =
            Instance::from_preset(app.workspace.projects[0].id, &AgentPreset::codex());
        instance.program = Some(program.into());
        instance.args = vec!["host".into()];
        assert!(!instance.literal_argv);
        let before = serde_json::to_value(&instance).unwrap();
        let result = control_program_writable(&instance, false, false);
        assert_eq!(result.is_ok(), known, "{program}: {result:?}");
        if let Err(error) = result {
            assert!(
                error.message.contains(COMMAND_SETTING),
                "{program}: {error}"
            );
        }
        assert!(
            control_program_writable(&instance, true, false).is_ok(),
            "{program}"
        );
        assert_eq!(serde_json::to_value(&instance).unwrap(), before);
    }
}

#[test]
fn control_write_policy_remote_agents_need_no_local_installation() {
    let mut app = MuxelApp::fixture();
    app.workspace.projects[0].remote = Some(muxel_core::RemoteRef {
        host_id: Uuid::new_v4(),
        remote_root: "/remote/repo".into(),
    });
    for program in ["codex", "claude"] {
        let mut instance =
            Instance::from_preset(app.workspace.projects[0].id, &AgentPreset::codex());
        instance.program = Some(program.into());
        assert!(
            app.workspace
                .project(instance.project_id)
                .unwrap()
                .is_remote()
        );
        assert!(
            control_program_writable(&instance, false, false).is_ok(),
            "{program}"
        );
    }
}

#[test]
fn control_new_policy_write_entry_points_recheck_permission() {
    let source = include_str!("../control_api.rs");
    let write_boundary = source
        .split("fn control_writable(")
        .nth(1)
        .unwrap()
        .split("    fn control_claim_site(")
        .next()
        .unwrap();
    let write_boundary = write_boundary.split_whitespace().collect::<String>();
    assert!(
        write_boundary
            .find(
                "control_program_writable(inst,self.settings.control_allow_shells,fallback_shell)?"
            )
            .unwrap()
            < write_boundary.find("self.control_program_state(").unwrap()
    );
    for (method, next) in [
        ("control_send", "control_answer"),
        ("control_answer", "control_keys"),
        ("control_keys", "control_press"),
    ] {
        let body = source
            .split(&format!("    fn {method}("))
            .nth(1)
            .unwrap()
            .split(&format!("    fn {next}("))
            .next()
            .unwrap();
        assert!(
            body.contains("self.control_writable(iid, cx)?"),
            "missing gate in {method}"
        );
    }
    let press = source
        .split("    fn control_press(")
        .nth(1)
        .unwrap()
        .split("\nfn typed(")
        .next()
        .unwrap();
    assert!(press.contains("self.control_writable(typing.iid, cx)"));
    // Retaining a session does not retain permission. Both timer callbacks must
    // recheck current app state without redirecting input to a restarted session.
    let callbacks: Vec<_> = press.split("cx.spawn(async move").skip(1).collect();
    assert_eq!(callbacks.len(), 2);
    for (index, callback) in callbacks.into_iter().enumerate() {
        let callback = callback.split_whitespace().collect::<String>();
        let timer = callback.find(".await;").unwrap();
        let update = callback
            .find("this.update(cx,")
            .expect("timer must re-enter current app state");
        let gate = callback
            .find("app.control_writable(iid,cx)")
            .expect("timer must recheck current permission");
        let (same_session, write) = if index == 0 {
            (
                callback.find("enter_verdict(live,&session,").unwrap(),
                callback.find("press_prompt_enter(&session,").unwrap(),
            )
        } else {
            // A submitting key is written as the submit, whose facts are
            // recorded only once the Enter is taken, never marked ahead of a
            // write that tmux may refuse.
            assert!(!callback.contains("mark_turn_submitted"));
            assert!(callback.contains("ControlInput::SubmitKey"));
            (
                callback
                    .find("Arc::ptr_eq(&session,&current_session)")
                    .unwrap(),
                callback
                    .find("session.control_write_tracked(input)")
                    .unwrap(),
            )
        };
        assert!(timer < update && update < gate && gate < same_session && same_session < write);
        if index == 0 {
            // A turn begun between the paste and the Enter is no receipt.
            let sampled = callback
                .find("attempt.enter_pressed()")
                .expect("the Enter takes the status report sample");
            assert!(same_session < sampled && sampled < write);
        }
    }
}

#[test]
fn control_new_policy_shell_classification_refuses_uppercase_presets() {
    for program in [
        r"C:\Windows\System32\powershell.EXE",
        "CmD.ExE",
        "/bin/PwSh.eXe",
    ] {
        let mut app = MuxelApp::fixture();
        app.presets[0].program = Some(program.into());
        app.refuses_without_mutation(ctl::NewOptions::default(), COMMAND_SETTING);
    }
}

#[test]
fn control_new_policy_shell_classification_refuses_writes_after_opt_out() {
    for program in [
        r"C:\Windows\System32\powershell.EXE",
        "CmD.ExE",
        "/bin/PwSh.eXe",
    ] {
        let project = Project::new("repo", std::env::current_dir().unwrap());
        let preset = AgentPreset {
            program: Some(program.into()),
            ..AgentPreset::shell()
        };
        for options in [ctl::NewOptions::default(), argv(program)] {
            let instance = options
                .instance(&project, std::slice::from_ref(&preset), 0)
                .unwrap();
            // This is the program metadata a preset/literal shell retains after
            // creation. control_writable invokes this same policy on every write.
            assert!(control_program_writable(&instance, true, false).is_ok());
            let error = control_program_writable(&instance, false, false)
                .expect_err("shell permission revoked");
            assert!(
                error.message.contains(COMMAND_SETTING),
                "unexpected refusal: {error}"
            );
        }
    }
}

#[test]
fn control_new_policy_refuses_all_literal_argv_without_mutation() {
    let native = std::env::current_exe().unwrap();
    for program in [native.to_str().unwrap(), "pwsh", "cmd", "node"] {
        for background in [false, true] {
            let mut options = argv(program);
            options.background = background;
            MuxelApp::fixture().refuses_without_mutation(options, COMMAND_SETTING);
        }
    }
}

#[test]
fn control_new_policy_refuses_agent_looking_literal_argv_without_mutation() {
    for program in ["codex", "claude"] {
        MuxelApp::fixture().refuses_without_mutation(argv(program), COMMAND_SETTING);
    }
}

#[test]
fn control_new_policy_refuses_shell_presets_and_defaults_without_mutation() {
    for program in [None, Some("cmd.exe"), Some("/usr/bin/bash")] {
        let mut app = MuxelApp::fixture();
        app.presets[0].name = "Custom terminal".into();
        app.presets[0].program = program.map(str::to_owned);
        for preset in [
            None,
            Some(app.presets[0].name.clone()),
            Some(app.presets[0].id.to_string()),
        ] {
            app.refuses_without_mutation(
                ctl::NewOptions {
                    preset,
                    ..Default::default()
                },
                COMMAND_SETTING,
            );
        }
        // Inactive projects select their saved default rather than the toolbar.
        app.workspace.active_project = None;
        app.workspace.projects[0].default_preset = Some(app.presets[0].id);
        app.current_preset = 1;
        app.refuses_without_mutation(ctl::NewOptions::default(), COMMAND_SETTING);
        app.presets.clear();
        app.refuses_without_mutation(ctl::NewOptions::default(), COMMAND_SETTING);
    }
}

#[test]
fn control_new_policy_allows_defined_agent_presets_with_creation_permission() {
    for preset in [None, Some("Codex".into())] {
        let mut app = MuxelApp::fixture();
        app.current_preset = 1;
        assert!(
            app.settings.control_enabled && app.settings.control_allow_new == CreationPolicy::Allow
        );
        assert!(!app.settings.control_allow_shells);
        app.open(
            ctl::NewOptions {
                preset,
                ..Default::default()
            },
            &mut Window::default(),
        )
        .unwrap();
        assert_eq!(app.launches, 1);
        assert_eq!(app.persists, 1);
        assert_eq!(
            app.workspace.instances.last().unwrap().preset_id,
            Some(app.presets[1].id)
        );
    }
}

#[test]
fn control_new_policy_opt_in_permits_literal_and_shell_launches() {
    for options in [
        argv(std::env::current_exe().unwrap().to_str().unwrap()),
        ctl::NewOptions::default(),
    ] {
        for background in [false, true] {
            let mut app = MuxelApp::fixture();
            app.settings.control_allow_shells = true;
            let mut options = options.clone();
            options.background = background;
            app.open(options, &mut Window::default()).unwrap();
            assert_eq!(app.placements, 1);
            assert_eq!(app.launches, 1);
            assert_eq!(app.persists, 1);
        }
    }
}

#[test]
fn control_new_policy_rechecks_current_settings_at_mutation_time() {
    let mut app = MuxelApp::fixture();
    app.current_preset = 1;
    let queued = ctl::NewOptions::default();
    app.settings.control_allow_new = CreationPolicy::Off;
    app.current_preset = 0;
    app.refuses_without_mutation(queued, CREATION_SETTING);
    let queued = ctl::NewOptions {
        preset: Some(app.presets[1].id.to_string()),
        ..Default::default()
    };
    app.presets[1].program = Some("cmd.exe".into());
    app.refuses_without_mutation(queued, CREATION_SETTING);
    // Re-enabling creation must still use the changed program and require the
    // separate command grant, not the agent classification from admission.
    app.settings.control_allow_new = CreationPolicy::Allow;
    let queued = ctl::NewOptions {
        preset: Some(app.presets[1].id.to_string()),
        ..Default::default()
    };
    app.refuses_without_mutation(queued, COMMAND_SETTING);
    app.presets[1] = AgentPreset::codex();
    app.settings.control_allow_shells = true;
    let queued = argv(std::env::current_exe().unwrap().to_str().unwrap());
    // The queue captures the request, not permission. Revoke before its callback.
    app.settings.control_allow_shells = false;
    app.refuses_without_mutation(queued, COMMAND_SETTING);
    // Default/preset selection may also change while the request is queued.
    app.current_preset = 1;
    let queued = ctl::NewOptions::default();
    app.current_preset = 0;
    app.refuses_without_mutation(queued, COMMAND_SETTING);
    let queued = ctl::NewOptions {
        preset: Some(app.presets[1].id.to_string()),
        ..Default::default()
    };
    app.presets[1].program = Some("cmd.exe".into());
    app.refuses_without_mutation(queued, COMMAND_SETTING);
    app.current_preset = 1;
    app.settings.control_allow_shells = true;
    app.settings.control_enabled = false;
    for options in [ctl::NewOptions::default(), argv("codex")] {
        app.refuses_without_mutation(options, "outside control is disabled");
    }
}

#[test]
fn control_new_policy_keeps_browser_lifecycle_and_window_refusals() {
    let mut app = MuxelApp::fixture();
    app.settings.control_allow_shells = true;
    app.presets[0].kind = muxel_core::PresetKind::Browser;
    app.refuses_without_mutation(ctl::NewOptions::default(), "browser presets");
    app.confirm_quit = true;
    app.refuses_without_mutation(ctl::NewOptions::default(), "quitting");
    app.confirm_quit = false;
    app.workspace_busy = app.current_workspace;
    app.refuses_without_mutation(ctl::NewOptions::default(), "workspace is closing");
    app.workspace_busy = None;
    app.presets[0].kind = muxel_core::PresetKind::Terminal;
    app.main_window = Some(WindowHandle(2));
    app.refuses_without_mutation(ctl::NewOptions::default(), "window changed");
}

#[test]
fn control_new_policy_production_queue_enters_the_tested_mutation_boundary() {
    let source = include_str!("../control_api.rs");
    assert!(source.contains("mod new;"));
    let queue = include_str!("approval.rs");
    let deferred = queue.split("cx.defer(move |cx|").nth(1).unwrap();
    assert!(deferred.contains("app.current_workspace != prepared.workspace"));
    let compact = deferred.split_whitespace().collect::<String>();
    assert!(compact.contains("app.control_new(prepared.pid,prepared.options,approved,window,cx)"));
    assert!(!queue.contains("place_and_spawn"));
    let write_boundary = source
        .split("fn control_writable(")
        .nth(1)
        .unwrap()
        .split("    fn control_claim_site(")
        .next()
        .unwrap();
    assert!(
        write_boundary
            .split_whitespace()
            .collect::<String>()
            .contains(
                "control_program_writable(inst,self.settings.control_allow_shells,fallback_shell)?"
            )
    );
}

#[test]
fn control_new_policy_ask_and_literal_allow_require_a_click_without_mutation() {
    for (policy, options) in [
        (
            CreationPolicy::Ask,
            ctl::NewOptions {
                preset: Some("Codex".into()),
                ..Default::default()
            },
        ),
        (
            CreationPolicy::Allow,
            argv(std::env::current_exe().unwrap().to_str().unwrap()),
        ),
        (CreationPolicy::Allow, ctl::NewOptions::default()),
    ] {
        let mut app = MuxelApp::fixture();
        app.settings.control_allow_new = policy;
        app.settings.control_allow_shells = true;
        let mut window = Window::default();
        let before = app.snapshot(&window);
        let result = app.control_new(
            app.workspace.projects[0].id,
            options,
            false,
            &mut window,
            &mut Context(PhantomData),
        );
        assert!(result.unwrap_err().message.contains("requires a click"));
        assert_eq!(app.snapshot(&window), before);
    }
}

#[test]
fn control_new_policy_allow_opens_only_known_agent_programs_without_a_click() {
    let grok = std::env::temp_dir().join("bin").join("Grok");
    let opencode = std::env::temp_dir().join("OpenCode.EXE");
    let node = std::env::temp_dir().join("node");
    for (program, known) in [
        ("codex", true),
        ("claude", true),
        (grok.to_str().unwrap(), true),
        (opencode.to_str().unwrap(), true),
        ("codex.cmd", true),
        // A relative path resolves against the caller's --cwd.
        ("./node_modules/.bin/claude", false),
        ("bin/codex", false),
        ("ssh", false),
        ("wsl.exe", false),
        ("python3", false),
        (node.to_str().unwrap(), false),
        ("claude-wrapper.sh", false),
        ("claude-wrapper.cmd", false),
    ] {
        let mut app = MuxelApp::fixture();
        app.settings.control_allow_new = CreationPolicy::Allow;
        assert!(!app.settings.control_allow_shells);
        app.presets[1].program = Some(program.into());
        app.presets[1].args = vec!["me@devbox".into()];
        let options = ctl::NewOptions {
            preset: Some("Codex".into()),
            ..Default::default()
        };
        let instance = app
            .prepare_control_new(app.workspace.projects[0].id, &options)
            .unwrap();
        // Programs that aren't shells by name still need no command grant;
        // only a known agent provider skips the click.
        assert_eq!(
            app.creation_decision(&instance),
            if known {
                ctl::CreationDecision::Allow
            } else {
                ctl::CreationDecision::Ask
            },
            "{program}"
        );
        let mut window = Window::default();
        let before = app.snapshot(&window);
        let result = app.control_new(
            app.workspace.projects[0].id,
            options,
            false,
            &mut window,
            &mut Context(PhantomData),
        );
        if known {
            result.unwrap();
            assert_eq!(app.launches, 1, "{program}");
        } else {
            assert!(
                result.unwrap_err().message.contains("requires a click"),
                "{program}"
            );
            assert_eq!(app.snapshot(&window), before, "{program}");
        }
    }
}

#[test]
fn control_new_focus_without_a_click_never_takes_focus_or_raises_the_window() {
    for placement in [ctl::NewPlacement::Tab, ctl::NewPlacement::Right] {
        let mut app = MuxelApp::fixture();
        let active = app.active_instance;
        let project = app.workspace.active_project;
        let (pid, selected) = target_project(&mut app, false);
        let mut window = Window::default();
        let result = app
            .control_new(
                pid,
                ctl::NewOptions {
                    preset: Some("Codex".into()),
                    focus: true,
                    placement,
                    ..Default::default()
                },
                false,
                &mut window,
                &mut Context(PhantomData),
            )
            .unwrap();
        // Under Allow, keystrokes stay where the user is typing.
        assert_eq!(result["focused"], false);
        assert_eq!(app.active_instance, active);
        assert_eq!(app.workspace.active_project, project);
        assert_eq!(app.selections, 0);
        assert_eq!(window.activations, 0);
        let iid: Uuid = serde_json::from_value(result["uuid"].clone()).unwrap();
        assert!(app.workspace.instance(iid).is_some());
        let PaneNode::Leaf(leaf) = app
            .workspace
            .project(pid)
            .unwrap()
            .layout
            .as_ref()
            .unwrap()
            .leaf_containing(selected.unwrap())
            .unwrap()
        else {
            panic!("expected leaf");
        };
        assert_eq!(leaf.tabs[leaf.active], selected.unwrap());
    }
}

#[test]
fn control_new_policy_approved_request_still_honors_revoked_creation_and_command_grants() {
    let mut app = MuxelApp::fixture();
    app.settings.control_allow_new = CreationPolicy::Off;
    let mut window = Window::default();
    let error = app
        .open(
            ctl::NewOptions {
                preset: Some("Codex".into()),
                ..Default::default()
            },
            &mut window,
        )
        .unwrap_err();
    assert_eq!(error.code, Some(ErrorCode::CreationDisabled));
    app.settings.control_allow_new = CreationPolicy::Ask;
    let error = app.open(argv("codex"), &mut window).unwrap_err();
    assert_eq!(error.code, Some(ErrorCode::CommandPermissionRequired));
    assert_eq!(app.launches, 0);
    assert_eq!(app.persists, 0);
}

#[test]
fn antigravity_startup_task_leaves_the_typed_input_path() {
    let task = "--one literal task\nwith \"quotes\" and & | ^ %";
    let mut instance = Instance::from_preset(Uuid::new_v4(), &AgentPreset::agy());
    instance.control_created = true;
    instance.control_prompt = true;
    instance.system_prompt = Some(task.into());
    let turn = ControlTurn::startup(task.into());
    let owner = turn.startup.as_ref().unwrap().claim().unwrap();
    let spec =
        CommandSpec::program("agy", vec!["--mode".into(), "plan".into()]).with_startup_input(task);
    let installed = control_launch_spec(Some(&instance), Some(&turn), Some(owner), spec);
    assert!(
        installed.startup_input.is_none(),
        "an admitted Antigravity task must use one argv argument"
    );
    assert_eq!(installed.startup_argument.as_deref(), Some(task));
    assert_eq!(installed.args, ["--mode", "plan"]);
    assert_eq!(
        turn.startup.as_ref().unwrap().state(),
        ctl::StartupTurnState::Pending
    );

    let restored = CommandSpec::program("agy", Vec::new()).with_startup_input(task);
    let unowned = control_launch_spec(Some(&instance), None, None, restored);
    assert!(unowned.startup_input.is_none() && unowned.startup_argument.is_none());
}

/// A direct local Codex takes the task as an argument, so a footer muxel can't
/// read no longer decides whether it arrives. Every other launch types it.
#[test]
fn codex_startup_task_leaves_the_typed_input_path_only_for_a_direct_launch() {
    let launch = |program: &str, args: &[&str], task: &str, mode_keys: u8| {
        let mut instance = Instance::from_preset(Uuid::new_v4(), &AgentPreset::codex());
        instance.control_created = true;
        instance.control_prompt = true;
        instance.system_prompt = Some(task.into());
        let turn = ControlTurn::startup(task.into());
        let owner = turn.startup.as_ref().unwrap().claim().unwrap();
        let args = args.iter().map(|arg| arg.to_string()).collect();
        let spec = CommandSpec::program(program, args)
            .with_auto_mode(mode_keys)
            .with_startup_input(task);
        let spec = control_launch_spec(Some(&instance), Some(&turn), Some(owner), spec);
        assert_eq!(spec.auto_mode_presses, mode_keys);
        (spec.startup_argument, spec.startup_input)
    };
    let options = ["--model", "gpt-6"];
    for task in [
        "--one literal task\nwith \"quotes\" and & | ^ %",
        "review",
        "/etc/hosts looks wrong",
        "@src/lib.rs explain this",
    ] {
        assert_eq!(
            launch("codex", &options, task, 0),
            (Some(task.to_owned()), None),
            "{task:?} was not passed as Codex's prompt"
        );
    }
    assert_eq!(
        launch("codex", &options, "first line\r\nsecond line", 0),
        (Some("first line\nsecond line".to_owned()), None)
    );
    let task = "explain this repository";
    for (program, args, task, mode_keys) in [
        ("codex", &options[..], "/review the diff", 0),
        ("codex", &options[..], "!echo READY", 0),
        ("codex", &options[..], task, 2),
        ("codex", &["--", "a prompt of its own"][..], task, 0),
        ("tmux", &["new-session", "codex"][..], task, 0),
        ("ssh", &["host", "codex"][..], task, 0),
    ] {
        assert_eq!(
            launch(program, args, task, mode_keys),
            (None, Some(task.to_owned())),
            "{program} {args:?} {task:?} was not left to be typed"
        );
    }
}

#[test]
fn control_new_honors_default_shell_command_for_blank_program_presets() {
    let mut app = MuxelApp::fixture();
    app.settings.default_shell_command = vec!["fish".into(), "-l".into()];
    app.presets[0].args = vec!["--init-command".into(), "echo hi".into()];
    let pid = app.workspace.projects[0].id;
    let shell_options = ctl::NewOptions {
        preset: Some(app.presets[0].name.clone()),
        ..Default::default()
    };

    // With shell creation disabled, a configured shell command is still refused.
    let err = app.prepare_control_new(pid, &shell_options).unwrap_err();
    assert_eq!(err.code, Some(ErrorCode::CommandPermissionRequired));

    app.settings.control_allow_shells = true;
    let shell = app.prepare_control_new(pid, &shell_options).unwrap();
    assert_eq!(shell.program.as_deref(), Some("fish"));
    assert_eq!(shell.args, ["-l", "--init-command", "echo hi"]);
    assert_eq!(app.creation_decision(&shell), ctl::CreationDecision::Ask);

    // Explicit agent presets keep their own program.
    let agent = app
        .prepare_control_new(
            pid,
            &ctl::NewOptions {
                preset: Some("Codex".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(agent.program.as_deref(), Some("codex"));
    assert_eq!(app.creation_decision(&agent), ctl::CreationDecision::Allow);

    // A non-shell default_shell_command is classified as Program (Ask), not Shell.
    app.settings.control_allow_shells = false;
    app.settings.default_shell_command = vec!["custom-wrapper".into(), "--flag".into()];
    let custom = app.prepare_control_new(pid, &shell_options).unwrap();
    assert_eq!(custom.program.as_deref(), Some("custom-wrapper"));
    assert_eq!(custom.args, ["--flag", "--init-command", "echo hi"]);
    assert_eq!(app.creation_decision(&custom), ctl::CreationDecision::Ask);
}
