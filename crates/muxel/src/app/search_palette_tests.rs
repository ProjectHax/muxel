//! Enter in the Ctrl+P palette and in Find in Project, pressed as a person does:
//! in the drawn window, with the cursor in the search field.

use super::popout_lifecycle_tests::with_visual_app;
use super::{Instance, PaletteCommand, PaneNode, Project, SearchItem};
use crate::test_support::TestRepo;
use gpui::{AppContext as _, VisualTestContext};
use muxel_core::Snippet;
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView};
use std::time::Instant;
use uuid::Uuid;

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

#[test]
fn enter_sends_the_chosen_snippet_once() {
    with_visual_app(|app, cx| {
        let session = cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                let root = muxel_store::data_dir().unwrap().join("palette");
                std::fs::create_dir_all(&root).unwrap();
                let project = app.workspace.add_project(Project::new("palette", root));
                app.workspace.active_project = Some(project);
                let mut instance = Instance::shell(project);
                instance.program = Some("cmd.exe".into());
                instance.args = ["/d", "/q", "/c", "more"].map(String::from).to_vec();
                let pane = instance.id;
                let spec = CommandSpec::program("cmd.exe", instance.args.clone());
                let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                let session = view.read(cx).session().clone();
                app.workspace.add_instance(instance);
                app.workspace.project_mut(project).unwrap().layout = Some(PaneNode::leaf(pane));
                app.use_tmux = false;
                app.use_worktree = false;
                app.terminals.insert(pane, view);
                app.focus_instance(pane, window, cx);
                app.snippets = vec![Snippet {
                    id: Uuid::new_v4(),
                    name: "Greet the zebra".into(),
                    text: "hello zebra".into(),
                    submit: false,
                }];
                app.open_search_palette(window, cx);
                session
            })
        });
        draw(cx);
        cx.simulate_input("zebra");
        draw(cx);
        cx.update(|_, cx| {
            let app = app.read(cx);
            assert!(matches!(
                app.search_results.get(app.search_selected),
                Some(SearchItem::RunCommand(PaletteCommand::SendSnippet(id)))
                    if *id == app.snippets[0].id
            ));
        });

        let before = session.input_rev();
        cx.simulate_keystrokes("enter");
        draw(cx);
        assert_eq!(session.input_rev() - before, 1, "one Enter pastes it once");
        cx.update(|_, cx| assert!(!app.read(cx).show_search_palette));
    });
}

#[test]
fn enter_opens_the_match_chosen_in_find_in_project() {
    let repo = TestRepo::init();
    repo.commit(&[("notes.txt", "one\nzebra\n")], "seed");
    with_visual_app(|app, cx| {
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                let project = Project::new("find", repo.path().to_path_buf());
                app.workspace.active_project = Some(app.workspace.add_project(project));
                app.open_find_panel(window, cx);
            })
        });
        draw(cx);
        cx.simulate_input("zebra");
        draw(cx);
        cx.simulate_keystrokes("enter");
        draw(cx);
        cx.update(|_, cx| {
            let app = app.read(cx);
            assert!(!app.show_find_panel);
            let editor = app
                .active_instance
                .and_then(|iid| app.open_editor_view(iid))
                .expect("Enter opens the file");
            assert_eq!(editor.read(cx).cursor(cx).line, 1, "at the match");
        });
    });
}
