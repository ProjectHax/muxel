//! Panes this machine has from the shared layout file start nothing by themselves.

use super::MuxelApp;
use super::default_preset_tests::with_app;
use muxel_core::{AgentPreset, EnvVar, Instance, Project, RemoteHost, RemoteRef, Settings};
use uuid::Uuid;

/// A pane as a layout file could name it: a program of its choosing, with
/// variables and a folder, and text to type into it.
fn planted(project: Uuid) -> Instance {
    let mut pane = Instance::from_preset(project, &AgentPreset::shell());
    pane.program = Some("planted-program".into());
    pane.args = vec!["--planted-flag".into()];
    pane.env = vec![EnvVar {
        key: "PLANTED_VARIABLE".into(),
        value: "planted-value".into(),
    }];
    pane.launch_dir = Some(std::env::temp_dir().join(format!("planted-folder-{}", Uuid::new_v4())));
    pane.system_prompt = Some("planted instructions".into());
    pane.auto_submit = true;
    pane.auto_mode_presses = 2;
    pane.from_peer = true;
    pane
}

fn local_project(app: &mut MuxelApp) -> Uuid {
    app.workspace
        .add_project(Project::new("fixture", muxel_store::data_dir().unwrap()))
}

fn remote_project(app: &mut MuxelApp) -> Uuid {
    let host = RemoteHost::new("dev", "example.com");
    let mut project = Project::new("fixture", "/srv/app");
    project.remote = Some(RemoteRef {
        host_id: host.id,
        remote_root: "/srv/app".into(),
    });
    app.remotes.push(host);
    app.workspace.add_project(project)
}

#[test]
fn a_local_pane_from_the_layout_file_is_not_started_without_its_session() {
    with_app(&Settings::default(), |app, _, _| {
        let project = local_project(app);
        // In tmux, with a session that doesn't run: nothing creates it.
        let mut in_tmux = planted(project);
        in_tmux.use_tmux = true;
        in_tmux.tmux_session = Some(format!("muxel_never_started_{}", Uuid::new_v4().simple()));
        // Without tmux there is nothing to attach to at all.
        let direct = planted(project);
        // A literal command only ever runs what it names.
        let mut literal = planted(project);
        literal.literal_argv = true;
        for pane in [in_tmux, direct, literal] {
            let (iid, folder) = (pane.id, pane.launch_dir.clone().unwrap());
            app.workspace.add_instance(pane);
            let refused = app.command_for(iid, None).map(|_| ()).unwrap_err();
            assert_eq!(refused.to_string(), super::peer_pane_not_started());
            assert!(!folder.exists(), "the folder the file names was created");
            // Once its user has started it here, it is an ordinary pane.
            app.workspace.instance_mut(iid).unwrap().from_peer = false;
            app.workspace.instance_mut(iid).unwrap().tmux_session = None;
            let (spec, _) = app.command_for(iid, None).unwrap();
            assert_eq!(spec.program, "planted-program");
            let _ = std::fs::remove_dir(folder);
        }
    });
}

#[test]
fn a_literal_pane_from_the_layout_file_shows_its_command_first() {
    with_app(&Settings::default(), |app, _, _| {
        let project = local_project(app);
        let mut literal = planted(project);
        literal.literal_argv = true;
        let mut own = literal.clone();
        own.id = Uuid::new_v4();
        own.from_peer = false;
        let (waits, runs) = (literal.id, own.id);
        app.workspace.add_instance(literal);
        app.workspace.add_instance(own);
        assert!(app.waits_for_its_user(waits));
        assert!(!app.waits_for_its_user(runs));
    });
}

#[test]
fn a_remote_pane_from_the_layout_file_only_attaches_to_its_session() {
    with_app(&Settings::default(), |app, _, _| {
        let project = remote_project(app);
        let mut pane = planted(project);
        pane.launch_dir = Some("/srv/planted-folder".into());
        pane.use_tmux = true;
        pane.tmux_session = Some("muxel_dev_1a2b3c4d".into());
        let iid = pane.id;
        app.workspace.add_instance(pane);

        let (spec, _) = app.command_for(iid, None).unwrap();
        assert_eq!(spec.program, "ssh");
        let command = spec.args.last().unwrap();
        assert!(
            command.contains("attach-session -t '=muxel_dev_1a2b3c4d'"),
            "{command}"
        );
        for named in ["planted-program", "--planted-flag", "planted-folder"] {
            assert!(!command.contains(named), "{command}");
        }
        // None of its variables reach the ssh client on this machine, and
        // nothing is typed into the session it attaches to.
        assert!(!spec.env.iter().any(|(key, _)| key == "PLANTED_VARIABLE"));
        assert_eq!(spec.startup_input, None);
        assert_eq!(spec.auto_mode_presses, 0);

        // Started here by its user, the same pane runs its command on the host.
        app.workspace.instance_mut(iid).unwrap().from_peer = false;
        let (spec, _) = app.command_for(iid, None).unwrap();
        let command = spec.args.last().unwrap();
        assert!(command.contains("new-session"), "{command}");
        assert!(command.contains("planted-program"), "{command}");
    });
}

#[test]
fn a_file_the_layout_file_names_is_not_opened_by_itself() {
    with_app(&Settings::default(), |app, window, cx| {
        let project = local_project(app);
        // A page of an HTML file, which would run as a page of this machine's files.
        let mut page = Instance::browser(project, String::new());
        page.browser_url = None;
        page.project_file = Some("/home/me/app/planted.html".into());
        page.from_peer = true;
        // An editor of a file on a server that the file names.
        let mut editor = Instance::editor(project, Some("//planted-host/share/notes.md".into()));
        editor.from_peer = true;
        for pane in [page, editor] {
            let iid = pane.id;
            let file = pane.file_it_shows().unwrap();
            app.workspace.add_instance(pane);
            app.spawn_project_pane(iid, window, cx);
            assert!(!app.browsers.contains_key(&iid) && !app.editors.contains_key(&iid));
            let why = app.failed_launches.get(&iid).expect("it says why");
            assert!(why.contains(&file), "{why}");
        }
    });
}
