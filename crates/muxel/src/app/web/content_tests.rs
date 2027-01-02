//! What a browser edits of the things that Settings lists.

use super::super::unix_now;
use super::files_tests::{There, with_browser};
use muxel_core::library::parse::parse_library;
use muxel_core::{AgentPreset, Loop, Project, RemoteHost, Runner, SavedItem, SavedKind, Snippet};
use muxel_web::{
    Ask, Choice, Command, Content, Edited, ItemId, ProjectOption, Shared, SharedLoop, Told,
};
use uuid::Uuid;

fn snippet(name: &str, text: &str) -> Snippet {
    Snippet {
        id: Uuid::new_v4(),
        name: name.into(),
        text: text.into(),
        submit: false,
    }
}

impl There<'_> {
    fn content(&mut self) -> Content {
        match self.ask(Ask::Content) {
            Told::Content(content) => *content,
            other => panic!("{other:?}"),
        }
    }

    /// What a new profile starts with goes.
    fn start_empty(&mut self) {
        self.main.update(self.cx, |app, _, _| {
            app.snippets.clear();
            app.runners.clear();
        });
    }

    fn save_item(&mut self, was: Option<SavedItem>, item: SavedItem) -> Result<(), String> {
        self.save_with(was, item, None)
    }

    fn save_with(
        &mut self,
        was: Option<SavedItem>,
        item: SavedItem,
        args: Option<&str>,
    ) -> Result<(), String> {
        let args = args.map(String::from);
        let edited = Box::new(Edited {
            was,
            item,
            args,
            password: None,
        });
        self.try_to(Command::SaveItem { edited }).map(|_| ())
    }

    fn set(&mut self, project: Uuid, option: ProjectOption) -> Result<(), String> {
        let command = Command::SetProject { project, option };
        self.try_to(command).map(|_| ())
    }
}

#[test]
fn a_browser_edits_and_deletes_what_settings_lists() {
    with_browser(|mut there| {
        there.start_empty();
        let mut one = snippet(" Go on ", "continue");
        there
            .save_item(None, SavedItem::Snippet(one.clone()))
            .unwrap();
        one.name = "Go on".into();
        assert_eq!(there.content().snippets, [one.clone()]);
        let was = SavedItem::Snippet(one.clone());
        assert!(
            there.save_item(None, was.clone()).is_err(),
            "it is there already"
        );

        let mut mine = one.clone();
        mine.text = "go on".into();
        let mine = SavedItem::Snippet(mine);
        there.save_item(Some(was.clone()), mine.clone()).unwrap();
        // What was read before that isn't saved over it.
        let mut late = one.clone();
        late.submit = true;
        let late = SavedItem::Snippet(late);
        assert!(there.save_item(Some(was.clone()), late).is_err());
        assert_eq!(there.content().snippets[0].text, "go on");

        let (kind, id) = (SavedKind::Snippet, one.id);
        let item = ItemId { kind, id };
        there.act(Command::DeleteItem { item });
        assert_eq!(there.answer(Choice::Cancel), "Delete snippet?");
        assert_eq!(there.content().snippets.len(), 1);
        there.act(Command::DeleteItem { item });
        there.answer(Choice::Confirm);
        assert!(there.content().snippets.is_empty());
        assert!(there.try_to(Command::DeleteItem { item }).is_err());
        assert!(there.save_item(Some(mine.clone()), mine).is_err());
    });
}

#[test]
fn an_agents_arguments_are_a_line_there() {
    with_browser(|mut there| {
        let content = there.content();
        let before = content.presets.len();
        let mut preset = AgentPreset::shell();
        preset.name = "Mine".into();
        let id = preset.id;
        let new = SavedItem::Preset(Box::new(preset));
        assert!(
            there
                .save_with(None, new.clone(), Some("--say \"two"))
                .is_err()
        );
        assert_eq!(there.content().presets.len(), before);
        there
            .save_with(None, new, Some("--say \"two words\" -v"))
            .unwrap();
        let content = there.content();
        let saved = content.presets.iter().find(|preset| preset.id == id);
        assert_eq!(saved.unwrap().args, ["--say", "two words", "-v"]);
        let line = muxel_core::split_preset_args(&content.args[&id]);
        assert_eq!(line, Some(saved.unwrap().args.clone()));

        there.act(Command::DefaultPreset { preset: id });
        assert_eq!(there.content().default_preset, Some(id));

        // Agents are launched by their place in a list that is never empty.
        for preset in &content.presets[1..] {
            let (kind, id) = (SavedKind::Preset, preset.id);
            let item = ItemId { kind, id };
            there.act(Command::DeleteItem { item });
            there.answer(Choice::Confirm);
        }
        let (kind, id) = (SavedKind::Preset, content.presets[0].id);
        let item = ItemId { kind, id };
        assert!(there.try_to(Command::DeleteItem { item }).is_err());
        assert_eq!(there.content().presets.len(), 1);
    });
}

#[test]
fn a_loop_made_there_knows_its_agent_and_project_and_waits_its_turn() {
    with_browser(|mut there| {
        let agent = there.content().presets[0].id;
        let mut one = Loop::new("Nightly", there.fx.pid);
        one.preset_id = None;
        assert!(there.save_item(None, SavedItem::Loop(one.clone())).is_err());
        one.preset_id = Some(agent);
        one.project_id = Uuid::new_v4();
        assert!(there.save_item(None, SavedItem::Loop(one.clone())).is_err());
        one.project_id = there.fx.pid;
        one.last_run = None;
        there.save_item(None, SavedItem::Loop(one.clone())).unwrap();
        let saved = there.content().loops[0].clone();
        assert!(saved.last_run.is_some_and(|at| unix_now() - at < 60));

        // It ran while it was being edited: that is no change to what was edited, and stays.
        let ran = Some(unix_now() + 5);
        there
            .main
            .update(there.cx, |app, _, _| app.loops[0].last_run = ran);
        let mut edited = saved.clone();
        edited.enabled = false;
        there
            .save_item(Some(SavedItem::Loop(saved)), SavedItem::Loop(edited))
            .unwrap();
        let saved = there.content().loops[0].clone();
        assert_eq!((saved.enabled, saved.last_run), (false, ran));
    });
}

/// Saving from the desktop writes the whole item, so an editor left open there with an
/// old copy would undo what a browser did.
#[test]
fn the_desktops_open_editor_follows_unless_it_was_typed_in() {
    with_browser(|mut there| {
        there.start_empty();
        let one = snippet("One", "before");
        let id = one.id;
        there
            .save_item(None, SavedItem::Snippet(one.clone()))
            .unwrap();
        let typed = |there: &mut There| {
            there.main.update(there.cx, |app, _, cx| {
                app.settings_ui.sn_text.read(cx).value().to_string()
            })
        };
        there.main.update(there.cx, |app, window, cx| {
            app.open_snippet_editor(id, window, cx)
        });
        assert_eq!(typed(&mut there), "before");
        let mut now = one.clone();
        now.text = "from a browser".into();
        there
            .save_item(
                Some(SavedItem::Snippet(one)),
                SavedItem::Snippet(now.clone()),
            )
            .unwrap();
        assert_eq!(typed(&mut there), "from a browser");

        there.main.update(there.cx, |app, window, cx| {
            let field = app.settings_ui.sn_text.clone();
            field.update(cx, |field, cx| field.set_value("typed here", window, cx));
        });
        let mut next = now.clone();
        next.text = "again".into();
        there
            .save_item(Some(SavedItem::Snippet(now)), SavedItem::Snippet(next))
            .unwrap();
        assert_eq!(typed(&mut there), "typed here");
        assert_eq!(there.content().snippets[0].text, "again");
    });
}

#[test]
fn a_browser_sets_a_projects_options() {
    with_browser(|mut there| {
        let pid = there.fx.pid;
        let other = there.fx.b.path().to_path_buf();
        let shown = |there: &mut There| there.content().projects[0].clone();
        assert_eq!(shown(&mut there).color, None);
        there
            .set(pid, ProjectOption::Color(Some("#12ab34".into())))
            .unwrap();
        assert_eq!(shown(&mut there).color.as_deref(), Some("#12AB34"));

        let on = shown(&mut there).memory;
        there.set(pid, ProjectOption::Memory(on)).unwrap();
        assert_eq!(shown(&mut there).memory, on, "it is no toggle");
        there.set(pid, ProjectOption::Memory(!on)).unwrap();
        assert_eq!(shown(&mut there).memory, !on);

        let to = |path: &std::path::Path| ProjectOption::Folder(path.display().to_string());
        assert!(there.set(pid, to(&other.join("nowhere"))).is_err());
        assert!(there.set(pid, ProjectOption::Folder("src".into())).is_err());
        let second = there.main.update(there.cx, |app, _, _| {
            app.workspace
                .add_project(Project::new("Second", other.clone()))
        });
        assert!(
            there.set(pid, to(&other)).is_err(),
            "another project is there"
        );
        there.act(Command::MoveProject {
            project: second,
            up: true,
        });
        assert_eq!(there.content().projects[0].id, second);
        there.act(Command::DeleteProject { project: second });
        there.answer(Choice::Confirm);
        assert_eq!(there.content().projects.len(), 1);
        there.set(pid, to(&other)).unwrap();
        assert_eq!(shown(&mut there).folder, other.display().to_string());
    });
}

#[test]
fn a_browser_opens_a_folder_as_a_project() {
    with_browser(|mut there| {
        let folder = there.fx.b.path().to_path_buf();
        std::fs::create_dir_all(folder.join("Beta")).unwrap();
        std::fs::create_dir_all(folder.join("alpha")).unwrap();
        let list = |path: &str| Ask::Folders {
            path: Some(path.into()),
        };
        assert!(there.try_ask(list("relative")).is_err());
        let Told::Folders(found) = there.ask(list(&folder.display().to_string())) else {
            panic!("folders");
        };
        let names: Vec<_> = found.names.iter().filter(|name| *name != ".git").collect();
        assert_eq!(names, ["alpha", "Beta"]);
        let path = folder.join("made there").display().to_string();
        let made = Ask::MakeFolder { path: path.clone() };
        assert!(matches!(there.ask(made.clone()), Told::MakeFolder(made) if made.path == path));
        assert!(there.try_ask(made).is_err(), "it is there already");

        let before = there.main.update(there.cx, |app, _, _| {
            // Whatever is started, it ends with the test.
            app.presets[app.current_preset].program = Some("/bin/cat".into());
            app.use_tmux = false;
            app.workspace.active_project
        });
        let new = |folder: &str| Command::NewProject {
            host: None,
            folder: folder.into(),
            label: String::new(),
        };
        let pane = there.act(new(&path)).expect("its first pane");
        assert!(there.try_to(new(&path)).is_err(), "it is open already");
        assert!(there.try_to(new("relative")).is_err());
        there.main.update(there.cx, |app, _, _| {
            assert_eq!(app.workspace.active_project, before, "the desktop stays");
            let project = app.workspace.instance(pane).unwrap().project_id;
            assert_eq!(app.workspace.project(project).unwrap().name, "made there");
        });
        let host = Some(Uuid::new_v4());
        let gone = Command::NewProject {
            host,
            folder: "/srv/x".into(),
            label: String::new(),
        };
        assert!(there.try_to(gone).is_err(), "there is no such host");
    });
}

#[test]
fn a_shared_loop_runs_only_as_it_was_read() {
    with_browser(|mut there| {
        there.start_empty();
        let library = Uuid::new_v4();
        let pid = there.fx.pid;
        let agent = there.content().presets[0].id;
        let share = |there: &mut There, prompt: &str| {
            let text = format!(
                "[[loops]]\nname = \"Tidy\"\nprompt = \"{prompt}\"\n\
                 [[runners]]\nname = \"Review\"\nprompt = \"look\"\n"
            );
            let items = parse_library(&text).unwrap();
            there.main.update(there.cx, |app, _, _| {
                let _ = app
                    .library_hub
                    .set_cloud_library(library, "Team", Some(items));
            });
        };
        let shared = Shared {
            library,
            item: "Tidy".into(),
        };
        let read = |there: &mut There| -> SharedLoop {
            let shared = shared.clone();
            match there.ask(Ask::SharedLoop { shared }) {
                Told::SharedLoop(shown) => shown,
                other => panic!("{other:?}"),
            }
        };
        let is_on = |there: &mut There| {
            there
                .main
                .update(there.cx, |app, _, _| app.web_libraries()[0].loops[0].on)
        };
        share(&mut there, "Tidy up");
        let first = read(&mut there);
        assert_eq!(first.prompt, "Tidy up");
        assert_eq!(first.agent, None, "it is to be picked");
        assert!(!is_on(&mut there));

        share(&mut there, "Delete it all");
        let on = |version: &str, agent| Command::SwitchOnLoop {
            shared: shared.clone(),
            version: version.into(),
            project: pid,
            agent,
        };
        assert!(there.try_to(on(&first.version, Some(agent))).is_err());
        let second = read(&mut there);
        assert!(there.try_to(on(&second.version, None)).is_err());
        assert!(!is_on(&mut there));
        there.act(on(&second.version, Some(agent)));
        assert!(is_on(&mut there));
        let shared = shared.clone();
        there.act(Command::SwitchOffLoop { shared });
        assert!(!is_on(&mut there));

        // A copy is the user's own to edit.
        there.act(Command::CopyShared {
            kind: SavedKind::Runner,
            shared: Shared {
                library,
                item: "Review".into(),
            },
            project: Some(pid),
        });
        assert_eq!(there.content().runners[0].prompt, "look");
    });
}

#[test]
fn a_password_is_never_told() {
    with_browser(|mut there| {
        there.start_empty();
        let mut host = RemoteHost::new("Far", "192.0.2.10");
        host.auth = muxel_core::SshAuth::Password;
        let id = host.id;
        there.main.update(there.cx, |app, _, _| {
            app.session_passwords.insert(id, "hunter2".into());
            app.remotes.push(host);
            app.runners.push(Runner {
                id: Uuid::new_v4(),
                name: "Any".into(),
                preset_id: None,
                auto_mode_presses: 0,
                prompt: String::new(),
                placement: muxel_core::RunnerPlacement::default(),
                require_input: false,
            });
        });
        let content = there.content();
        assert_eq!((content.hosts.len(), content.runners.len()), (1, 1));
        let sent = serde_json::to_string(&content).unwrap();
        assert!(!sent.contains("hunter2"));
    });
}
