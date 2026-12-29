//! What a browser brings into muxel from outside: agents, and whole workspaces.

use super::files_tests::{There, with_browser};
use muxel_core::import::{ImportCandidate, ImportSource};
use muxel_core::tmux::SessionTarget;
use muxel_core::{AgentPreset, WorkspaceMeta};
use muxel_web::{Ask, Command, FoundAs, Outsider};
use uuid::Uuid;

impl There<'_> {
    fn finds(&mut self, source: ImportSource) -> Outsider {
        let (browser, pid) = (self.browser, self.fx.pid);
        self.main.update(self.cx, |app, _, _| {
            let shell = AgentPreset::shell();
            let candidate = ImportCandidate {
                source,
                program: None,
                preset_id: Some(shell.id),
                preset_name: shell.name.clone(),
                cwd: "/elsewhere".into(),
                in_tree: false,
                summary: Some("Tidying".into()),
            };
            app.presets.push(shell);
            app.found_for(browser, pid, vec![candidate]).remove(0)
        })
    }

    fn import(&mut self, found: &Outsider) -> Result<Option<Uuid>, String> {
        let project = self.fx.pid;
        self.try_to(Command::Import {
            project,
            outsider: found.id,
        })
    }
}

#[test]
fn a_browser_takes_in_an_agent_once() {
    with_browser(|mut there| {
        let project = there.fx.pid;
        assert!(
            there
                .try_ask(Ask::Importable {
                    project: Uuid::new_v4()
                })
                .is_err()
        );
        let conversation = ImportSource::Conversation {
            session_id: "abc".into(),
            modified: 5,
        };
        let found = there.finds(conversation.clone());
        assert_eq!(found.found, FoundAs::Conversation { modified: 5 });
        assert!(!found.in_project && found.summary.as_deref() == Some("Tidying"));
        let pane = there.import(&found).unwrap().expect("it has a pane");
        there.main.update(there.cx, |app, _, _| {
            let instance = app.workspace.instance(pane).unwrap();
            assert_eq!(instance.project_id, project);
            assert_eq!(instance.session_id.as_deref(), Some("abc"));
            assert_ne!(app.active_instance, Some(pane), "that is the desktop's");
        });
        assert!(there.import(&found).is_err(), "it is in muxel now");

        // Found before the pane had the conversation.
        let again = there.finds(conversation);
        assert_eq!(there.import(&again), Ok(Some(pane)));

        let running = there.finds(ImportSource::Running {
            pid: 7,
            session_id: None,
        });
        assert!(there.import(&running).is_err(), "nothing to go on with");
        let session = there.finds(ImportSource::TmuxSession {
            session: SessionTarget::new("work", None),
        });
        assert_eq!(
            session.found,
            FoundAs::Tmux {
                session: "work".into()
            }
        );
    });
}

#[test]
fn a_browser_makes_and_deletes_workspaces() {
    with_browser(|there| {
        there.main.update(there.cx, |app, _, cx| {
            let here = Uuid::new_v4();
            app.current_workspace = Some(here);
            app.update_workspaces_index(|index| {
                index.workspaces = vec![WorkspaceMeta {
                    id: here,
                    name: "Here".into(),
                }];
            });
            assert!(app.web_new_workspace("  ").is_err());
            assert!(app.web_delete_workspace(here, cx).is_err(), "it is open");
            let new = app.web_new_workspace(" Second ").unwrap();
            assert_eq!(app.current_workspace, Some(here), "the desktop stays");
            let saved = muxel_store::load_workspaces_index();
            let names: Vec<_> = saved.workspaces.iter().map(|one| &one.name[..]).collect();
            assert_eq!(names, ["Here", "Second"]);

            let held = muxel_store::try_lock_workspace(new).unwrap();
            assert!(app.web_delete_workspace(new, cx).is_err(), "it is open");
            drop(held);
            let endpoint = muxel_store::web::endpoint_path(new).unwrap();
            std::fs::write(&endpoint, "{}").unwrap();
            app.web_delete_workspace(new, cx).unwrap();
            assert!(!endpoint.exists());
            assert_eq!(muxel_store::load_workspaces_index().workspaces.len(), 1);
        });
    });
}
