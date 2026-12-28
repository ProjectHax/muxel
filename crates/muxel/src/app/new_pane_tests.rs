//! A pane opened here stays when another computer's layout comes in that doesn't have it yet.

use super::{MuxelApp, remote_editor_tests::with_app};
use gpui::{App, AppContext as _, TestAppContext, WindowHandle};
use muxel_core::{Instance, PaneNode, Project, RemoteLayout, SplitDirection, split, split_beside};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

/// A project whose layout is shared with another computer. It has three panes side by side.
/// The second of these four runs a program, and isn't among them yet.
pub(super) struct Row {
    root: PathBuf,
    pub(super) pid: Uuid,
    pub(super) panes: [Uuid; 4],
    program: Arc<TerminalSession>,
}

impl Drop for Row {
    fn drop(&mut self) {
        self.program.kill();
    }
}

impl Row {
    pub(super) fn open(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Self {
        let root = muxel_store::data_dir().unwrap().join("project");
        std::fs::create_dir_all(root.join(".muxel")).unwrap();
        // It waits for input.
        let waits = if cfg!(windows) {
            let args = ["/d", "/q", "/c", "more"].map(String::from);
            CommandSpec::program("cmd.exe", args.to_vec())
        } else {
            CommandSpec::program("cat", Vec::new())
        };
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.use_tmux = true;
                // No test here may ask a real tmux.
                app.tmux_available = false;
                app.settings.confirm_close_terminal = false;
                let pid = app.workspace.add_project(Project::new("shared", &root));
                app.workspace.active_project = Some(pid);
                let panes = [(); 4].map(|()| {
                    let mut pane = Instance::shell(pid);
                    pane.literal_argv = true;
                    let iid = pane.id;
                    app.workspace.add_instance(pane);
                    iid
                });
                let mut layout = Some(PaneNode::leaf(panes[0]));
                for (beside, pane) in [(panes[0], panes[2]), (panes[2], panes[3])] {
                    split(&mut layout, beside, SplitDirection::Horizontal, pane);
                }
                app.workspace.project_mut(pid).unwrap().layout = layout;
                app.remote_synced.insert(pid);
                for docked in [0, 2, 3] {
                    let none = "it has no program in this test".into();
                    app.failed_launches.insert(panes[docked], none);
                }
                let second = panes[1];
                let launch = TerminalLaunch::spawn(waits, (80, 24)).expect("spawn the fixture");
                let view =
                    cx.new(|cx| TerminalView::new(launch, second, Instant::now(), window, cx));
                let program = view.read(cx).session().clone();
                app.terminals.insert(second, view);
                Self {
                    root: root.clone(),
                    pid,
                    panes,
                    program,
                }
            })
            .unwrap()
    }

    /// Put the second pane beside the first.
    pub(super) fn dock_second(&self, layout: &mut Option<PaneNode>) {
        let [first, second, ..] = self.panes;
        let beside = SplitDirection::Horizontal;
        assert!(split_beside(layout, first, beside, second, false));
    }

    fn layout_file(&self) -> PathBuf {
        self.root.join(".muxel/workspace.json")
    }

    /// Save the layout for the other computer, as muxel does after a change. Returns what
    /// is there to read.
    pub(super) fn share(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> String {
        window
            .update(cx, |app, window, cx| {
                app.push_remote_layout_now(self.pid, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        std::fs::read_to_string(self.layout_file()).unwrap()
    }

    /// The layout in `json`, as the other computer reads it.
    pub(super) fn read(&self, json: &str) -> RemoteLayout {
        RemoteLayout::parse(json, &self.root.display().to_string()).unwrap()
    }

    /// The panes in `json`.
    pub(super) fn listed(&self, json: &str) -> Vec<Uuid> {
        self.read(json).layout.unwrap().collect_instances()
    }

    /// The other computer changes the shared layout.
    pub(super) fn changes_there(&self, change: impl FnOnce(&mut RemoteLayout)) {
        let mut layout = self.read(&std::fs::read_to_string(self.layout_file()).unwrap());
        change(&mut layout);
        layout.updated_at = layout.updated_at.max(u64::from(u32::MAX)) + 2;
        std::fs::write(self.layout_file(), layout.to_json()).unwrap();
    }

    /// This computer has a change that is newer than the shared layout.
    pub(super) fn changes_here(&self, app: &mut MuxelApp) {
        let shared = self.read(&std::fs::read_to_string(self.layout_file()).unwrap());
        let project = app.workspace.project_mut(self.pid).unwrap();
        project.reminders_enabled ^= true;
        project.layout_updated_at = Some(shared.updated_at + 1);
    }

    /// The other computer closes a pane.
    pub(super) fn closes_there(&self, pane: Uuid) {
        self.changes_there(|layout| {
            assert!(muxel_core::remove(&mut layout.layout, pane));
            layout.instances.retain(|instance| instance.id != pane);
        });
    }

    /// Look at what the other computer saved, as muxel does every few seconds.
    pub(super) fn look(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| app.fetch_remote_layouts(window, cx))
            .unwrap();
        cx.run_until_parked();
    }

    /// Take all of it, as **Reconnect** does.
    pub(super) fn reconnect(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| {
                app.reconnect_project(self.pid, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    /// Whether the program from the start still runs in its pane.
    pub(super) fn goes_on(&self, app: &MuxelApp, cx: &App) -> bool {
        app.terminal_view(self.panes[1]).is_some_and(|view| {
            let view = view.read(cx);
            !view.exited() && Arc::ptr_eq(view.session(), &self.program)
        })
    }

    pub(super) fn docked(&self, app: &MuxelApp) -> Vec<Uuid> {
        app.workspace.project(self.pid).unwrap().instances()
    }
}

/// The other computer closes one pane while a new one opens here, and later the new one too.
#[test]
fn a_new_pane_stays_until_it_is_closed_on_another_computer_too() {
    for reconnects in [false, true] {
        with_app(|cx, window| {
            let row = Row::open(cx, window);
            row.share(cx, window);
            window
                .update(cx, |app, _, _| {
                    row.dock_second(&mut app.workspace.project_mut(row.pid).unwrap().layout);
                    if reconnects {
                        // That starts the programs again, except for those that couldn't.
                        let none = "it only runs once in this test".into();
                        app.failed_launches.insert(row.panes[1], none);
                    }
                })
                .unwrap();
            row.closes_there(row.panes[3]);
            if reconnects {
                row.reconnect(cx, window);
            } else {
                row.look(cx, window);
            }
            window
                .read_with(cx, |app, cx| {
                    assert_eq!(row.docked(app), row.panes[..3], "{reconnects}");
                    assert!(reconnects || row.goes_on(app, cx));
                })
                .unwrap();
            let shared = row.share(cx, window);
            assert_eq!(row.listed(&shared), row.panes[..3], "{reconnects}");

            row.closes_there(row.panes[1]);
            row.look(cx, window);
            let shared = row.share(cx, window);
            assert_eq!(row.listed(&shared), [row.panes[0], row.panes[2]]);
        });
    }
}

/// A pane that opened there comes in while this computer has a newer change, and is closed
/// there again before that change is shared.
#[test]
fn a_pane_opened_and_closed_on_another_computer_is_not_a_new_one() {
    with_app(|cx, window| {
        let row = Row::open(cx, window);
        row.share(cx, window);
        let theirs = Instance::shell(row.pid);
        let pane = theirs.id;
        let docked = [row.panes[0], row.panes[2], row.panes[3]];
        row.changes_there(|layout| {
            let beside = SplitDirection::Horizontal;
            assert!(split(&mut layout.layout, docked[2], beside, pane));
            layout.instances.push(theirs);
        });
        window
            .update(cx, |app, _, _| {
                let none = "it has no program in this test".into();
                app.failed_launches.insert(pane, none);
                row.changes_here(app);
            })
            .unwrap();
        row.share(cx, window);
        window
            .read_with(cx, |app, _| {
                assert_eq!(row.docked(app), [&docked[..], &[pane]].concat());
            })
            .unwrap();

        row.changes_there(|layout| {
            assert!(muxel_core::remove(&mut layout.layout, pane));
            layout.instances.retain(|instance| instance.id != pane);
            // With nothing else changed, it'd be the layout from the start again.
            layout.instances[0].custom_name = Some("renamed".into());
        });
        row.look(cx, window);
        window
            .read_with(cx, |app, _| assert_eq!(row.docked(app), docked))
            .unwrap();
    });
}
