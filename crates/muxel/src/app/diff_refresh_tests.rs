//! Diff panes run `git diff` only while on screen, and a watched one only
//! when its files change. Draws real frames with no PTY. Each window is a
//! gpui-component `Root`, as muxel opens it, since an editor needs one to
//! paint; on macOS that `Root` asks gpui's test window for an NSView it can't
//! give, so these run on Windows and Linux.
use super::hotbar::MainView;
use super::workflows_host::WorkflowResult;
use super::{
    CHANGES_FILES, ConfirmAction, GitDiffTab, GitModalKind, GitSource, MuxelApp, Project,
    ResourceOrigin, SecondaryWindow, WorkspaceWindow,
};
use crate::editor::TEST_RENDERS;
use crate::file_watch::FileWatch;
use crate::file_watch::test_backend::TestBackend;
use crate::integrations::{RepoLoc, git_launches, git_place};
use crate::test_support::{TestRepo, git_out};
use crate::theme;
use crate::workflow_engine::{Delivery, Ticket};
use gpui::{
    AnyWindowHandle, AppContext, Context, Entity, TestAppContext, VisualTestContext, Window,
    WindowHandle,
};
use gpui_component::Root;
use muxel_core::diff_schedule::{BACKSTOP, MIN_GAP, POLL};
use notify::event::{CreateKind, DataChange, ModifyKind, RemoveKind, RenameMode};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

/// Longer than the poll of a pane without a watch.
const DIFF_TICK: Duration = Duration::from_millis(1600);
/// Past a watched pane's quiet period and its gap after the last refresh,
/// short of the poll: only a watch's wake refreshes the pane within it.
const SOON: Duration = MIN_GAP.saturating_add(Duration::from_millis(100));
const _: () = assert!(SOON.as_millis() < POLL.as_millis());

pub(super) struct Fixture {
    pub(super) pid: Uuid,
    pub(super) a: TestRepo,
    pub(super) b: TestRepo,
}

/// The main window as muxel opens it: the app inside a `Root`.
pub(super) struct Main {
    pub(super) window: WindowHandle<Root>,
    pub(super) app: Entity<MuxelApp>,
}

impl Main {
    pub(super) fn update<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>) -> R,
    ) -> R {
        let app = self.app.clone();
        self.window
            .update(cx, |_, window, cx| {
                app.update(cx, |app, cx| f(app, window, cx))
            })
            .unwrap()
    }
}

fn committed_repo() -> TestRepo {
    let repo = TestRepo::init();
    repo.commit(&[("notes.txt", "first\n")], "seed");
    repo
}

fn add_line(repo: &TestRepo) {
    std::fs::write(repo.path().join("notes.txt"), "first\nsecond\n").unwrap();
}

pub(super) fn with_app(run: impl FnOnce(&mut TestAppContext, &Main, &Fixture)) {
    let root = std::env::temp_dir().join(format!("muxel-diff-refresh-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let _storage = muxel_store::test_support::set_root(root.clone());
    let (a, b) = (committed_repo(), committed_repo());
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let mut app = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| MuxelApp::new(window, cx));
        app = Some(view.clone());
        Root::new(view, window, cx)
    });
    let main = Main {
        window,
        app: app.unwrap(),
    };
    let pid = main.update(&mut cx, |app, _, cx| {
        // The diff timer stays live; the others would add unrelated work.
        app._status_timer = gpui::Task::ready(());
        app._update_timer = gpui::Task::ready(());
        // No watcher, so panes poll while visible, unless a test hands
        // the app one (`watch_with`).
        app.file_watch = Some(None);
        // Past first run: the terms and workspace screens draw no panes.
        app.show_terms = false;
        app.show_workspace_selector = false;
        let pid = app
            .workspace
            .add_project(Project::new("diff fixture", a.path().to_path_buf()));
        app.workspace.active_project = Some(pid);
        app.current_workspace = Some(Uuid::new_v4());
        cx.notify();
        pid
    });
    cx.run_until_parked();
    run(&mut cx, &main, &Fixture { pid, a, b });
    drop(main);
    drop(cx);
    std::fs::remove_dir_all(root).unwrap();
}

fn open_diff(cx: &mut TestAppContext, main: &Main, fx: &Fixture, repo: &TestRepo) -> Uuid {
    let iid = main.update(cx, |app, window, cx| {
        // As the project menu opens it: into the nearest diff pane's group.
        let origin = ResourceOrigin::Chrome {
            near: app.active_instance,
        };
        app.open_diff_for_dir(fx.pid, repo.path().to_path_buf(), origin, window, cx);
        app.active_instance.expect("the new diff pane is focused")
    });
    cx.run_until_parked();
    iid
}

/// Two diff panes as tabs of one group, the second shown: A is hidden.
fn hidden_and_shown(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> (Uuid, Uuid) {
    let a = open_diff(cx, main, fx, &fx.a);
    let b = open_diff(cx, main, fx, &fx.b);
    main.update(cx, |app, _, _| {
        let layout = app.workspace.project(fx.pid).unwrap().layout.as_ref();
        assert_eq!(
            layout.map(|l| l.shown_tabs(app.active_instance, app.maximized)),
            Some(vec![b]),
            "A and B share one tab group with B in front"
        );
    });
    // And a frame really draws B and not A.
    TEST_RENDERS.with(|renders| renders.borrow_mut().clear());
    main.update(cx, |_, window, _| window.refresh());
    cx.run_until_parked();
    assert!(renders(cx, main, b) > 0, "the shown pane is drawn");
    assert_eq!(renders(cx, main, a), 0, "the hidden pane isn't");
    (a, b)
}

fn diff_text(cx: &mut TestAppContext, main: &Main, iid: Uuid) -> String {
    main.update(cx, |app, _, cx| {
        let (_, editor) = app
            .open_editor_resources()
            .into_iter()
            .find(|(id, _)| *id == iid)
            .expect("the diff pane is open");
        editor.read(cx).text(cx)
    })
}

/// How many times `iid`'s editor has rendered since [`TEST_RENDERS`] was
/// cleared.
fn renders(cx: &mut TestAppContext, main: &Main, iid: Uuid) -> usize {
    let editor = main
        .update(cx, |app, _, _| {
            app.open_editor_resources()
                .into_iter()
                .find(|(id, _)| *id == iid)
                .map(|(_, editor)| editor.entity_id())
        })
        .expect("the diff pane is open");
    TEST_RENDERS.with(|renders| renders.borrow().get(&editor).copied().unwrap_or(0))
}

/// git launches on this thread, the app's background work included, while
/// `run` runs.
fn launches_while<R>(run: impl FnOnce() -> R) -> usize {
    let before = git_launches();
    run();
    git_launches() - before
}

fn tick(cx: &mut TestAppContext) {
    wait(cx, DIFF_TICK);
}

fn wait(cx: &mut TestAppContext, time: Duration) {
    cx.executor().advance_clock(time);
    cx.run_until_parked();
}

/// A second window showing `pid`, as a monitor's window does.
pub(super) fn secondary_window(
    cx: &mut TestAppContext,
    main: &Main,
    pid: Uuid,
) -> WindowHandle<Root> {
    // In two windows, its editors would have them draw in turns without end.
    main.update(cx, |app, _, _| {
        let in_main = app.workspace.active_project;
        assert_ne!(
            in_main,
            Some(pid),
            "a project shows in one window at a time"
        );
    });
    let weak = main.app.downgrade();
    let display_uuid = Uuid::new_v4();
    let mut view = None;
    let secondary = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| WorkspaceWindow::new(weak, pid, display_uuid, window, cx));
        view = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let view = view.unwrap();
    let handle: AnyWindowHandle = secondary.into();
    main.app.update(cx, |app, cx| {
        app.secondary_windows.push(SecondaryWindow {
            pid,
            display_uuid,
            window_id: handle.window_id(),
            handle,
            focus_handle: view.read(cx).focus_handle.clone(),
            view,
            active: true,
        });
    });
    secondary
}

/// [`secondary_window`], with the diff pane of `pid` on screen in it.
fn own_window_showing_its_diff(
    cx: &mut TestAppContext,
    main: &Main,
    pid: Uuid,
) -> WindowHandle<Root> {
    let own = secondary_window(cx, main, pid);
    // Its first frame came before the app knew it.
    own.update(cx, |_, window, _| window.refresh()).unwrap();
    cx.run_until_parked();
    // Only one on screen is read again and again.
    assert_ne!(launches_while(|| tick(cx)), 0, "the diff isn't on screen");
    own
}

/// Give the app a watcher whose events the test plays.
fn watch_with(cx: &mut TestAppContext, main: &Main) -> TestBackend {
    let backend = TestBackend::default();
    let (watch, signal) = FileWatch::start_with(|handler| backend.build(handler)).unwrap();
    main.update(cx, |app, _, cx| app.follow_file_watch(watch, signal, cx));
    backend
}

fn watched(cx: &mut TestAppContext, main: &Main, iid: Uuid) -> bool {
    main.update(cx, |app, _, _| app.diff_panes.sources[&iid].watch.is_some())
}

/// A's diff pane, watched through a test backend, past its first refresh
/// and the check after the watch began, so nothing is due but the backstop.
fn watched_diff(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> (TestBackend, Uuid) {
    let backend = watch_with(cx, main);
    let iid = open_diff(cx, main, fx, &fx.a);
    assert!(watched(cx, main, iid), "the pane watches its repository");
    wait(cx, 2 * MIN_GAP);
    (backend, iid)
}

fn send(backend: &TestBackend, kind: notify::EventKind, paths: &[PathBuf]) {
    let mut event = notify::Event::new(kind);
    for path in paths {
        event = event.add_path(path.clone());
    }
    backend.send(Ok(event));
}

fn modified(backend: &TestBackend, path: PathBuf) {
    send(
        backend,
        notify::EventKind::Modify(ModifyKind::Data(DataChange::Content)),
        &[path],
    );
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_tracked_edit_refreshes_a_visible_diff_without_a_tick() {
    with_app(|cx, main, fx| {
        let (backend, iid) = watched_diff(cx, main, fx);
        add_line(&fx.a);
        modified(&backend, fx.a.path().join("notes.txt"));
        wait(cx, SOON);
        assert!(diff_text(cx, main, iid).contains("+second"));
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn writes_under_an_untracked_directory_start_no_git() {
    with_app(|cx, main, fx| {
        let (backend, iid) = watched_diff(cx, main, fx);
        // The tracked edit goes unreported, so only a refresh started by
        // the other writes, or a poll, would show it.
        add_line(&fx.a);
        let root = fx.a.path();
        send(
            &backend,
            notify::EventKind::Create(CreateKind::File),
            &[root.join("target/debug/out.o"), root.join("scratch.txt")],
        );
        modified(&backend, root.join("target"));
        modified(&backend, root.to_path_buf());
        wait(cx, 3 * POLL);
        assert!(!diff_text(cx, main, iid).contains("+second"), "no git ran");
        // The pane is live: its tracked file's event refreshes it.
        modified(&backend, root.join("notes.txt"));
        wait(cx, SOON);
        assert!(diff_text(cx, main, iid).contains("+second"));
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_commit_on_the_branch_refreshes_the_diff() {
    with_app(|cx, main, fx| {
        let (backend, iid) = watched_diff(cx, main, fx);
        add_line(&fx.a);
        modified(&backend, fx.a.path().join("notes.txt"));
        wait(cx, SOON);
        assert!(diff_text(cx, main, iid).contains("+second"));
        fx.a.commit(&[], "second");
        // Only the branch's ref is reported moving, as git renames it into
        // place.
        let heads = fx.a.path().join(".git").join("refs").join("heads");
        send(
            &backend,
            notify::EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &[heads.join("main.lock"), heads.join("main")],
        );
        wait(cx, SOON);
        assert!(!diff_text(cx, main, iid).contains("+second"));
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_lost_diff_watch_refreshes_the_pane_and_watches_again() {
    with_app(|cx, main, fx| {
        let (backend, iid) = watched_diff(cx, main, fx);
        add_line(&fx.a);
        // As a checkout that moves the folder away and back reports it.
        send(
            &backend,
            notify::EventKind::Remove(RemoveKind::Folder),
            &[fx.a.path().to_path_buf()],
        );
        cx.run_until_parked();
        assert!(diff_text(cx, main, iid).contains("+second"), "at once");
        assert!(watched(cx, main, iid), "it planned again and watches");
        let notes = fx.a.path().join("notes.txt");
        std::fs::write(&notes, "first\nsecond\nthird\n").unwrap();
        modified(&backend, notes);
        wait(cx, SOON);
        assert!(
            diff_text(cx, main, iid).contains("+third"),
            "through the new watch"
        );
    });
}

/// `git add` of a new file whose index event the watcher lost: the file is
/// now tracked, but the pane's plan still lists the old files.
fn add_unreported(repo: &TestRepo) -> PathBuf {
    let added = repo.path().join("added.txt");
    std::fs::write(&added, "one\n").unwrap();
    repo.git(&["add", "added.txt"]);
    added
}

/// After the plan caught up, an edit to the newly tracked file wakes the
/// pane by itself.
fn edit_wakes(
    cx: &mut TestAppContext,
    main: &Main,
    backend: &TestBackend,
    iid: Uuid,
    added: PathBuf,
) {
    std::fs::write(&added, "one\nmore\n").unwrap();
    modified(backend, added);
    wait(cx, SOON);
    assert!(
        diff_text(cx, main, iid).contains("+more"),
        "the newly tracked file's edit refreshed the pane"
    );
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_watcher_overflow_re_plans_the_diff() {
    with_app(|cx, main, fx| {
        let (backend, iid) = watched_diff(cx, main, fx);
        let added = add_unreported(&fx.a);
        backend.send(Ok(
            notify::Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan)
        ));
        wait(cx, SOON);
        assert!(
            diff_text(cx, main, iid).contains("+one"),
            "the rescan refreshed"
        );
        edit_wakes(cx, main, &backend, iid, added);
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn the_backstop_re_plans_after_a_lost_index_event() {
    with_app(|cx, main, fx| {
        let (backend, iid) = watched_diff(cx, main, fx);
        let added = add_unreported(&fx.a);
        wait(cx, BACKSTOP);
        assert!(
            diff_text(cx, main, iid).contains("+one"),
            "the backstop refreshed"
        );
        edit_wakes(cx, main, &backend, iid, added);
    });
}

/// `git add` of a new file, reported: the re-plan that follows watches the
/// file from then on, and refreshes once more, since a write to it between
/// the re-plan's `git diff` and the new watch went unrouted.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_re_plan_that_changes_the_watch_refreshes_once_more() {
    with_app(|cx, main, fx| {
        let (backend, iid) = watched_diff(cx, main, fx);
        let added = add_unreported(&fx.a);
        let git = fx.a.path().join(".git");
        send(
            &backend,
            notify::EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &[git.join("index.lock"), git.join("index")],
        );
        wait(cx, SOON);
        assert!(
            diff_text(cx, main, iid).contains("+one"),
            "the re-plan refreshed"
        );
        // Unreported, as a write before the new watch would be.
        std::fs::write(&added, "one\nmore\n").unwrap();
        wait(cx, SOON);
        assert!(
            diff_text(cx, main, iid).contains("+more"),
            "it refreshed once more"
        );
    });
}

/// A tracked folder reported removed and made again, where each folder is
/// its own watch (inotify). The re-plan finds the same files but watches
/// the folder afresh, so it refreshes once more for a write before then.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_re_plan_that_moves_only_the_watch_refreshes_once_more() {
    crate::file_watch::PER_DIR.set(Some(true));
    with_app(|cx, main, fx| {
        fx.a.commit(&[("src/lib.rs", "")], "src");
        let (backend, iid) = watched_diff(cx, main, fx);
        let src = fx.a.path().join("src");
        let folder = std::slice::from_ref(&src);
        send(
            &backend,
            notify::EventKind::Remove(RemoveKind::Folder),
            folder,
        );
        send(
            &backend,
            notify::EventKind::Create(CreateKind::Folder),
            folder,
        );
        wait(cx, SOON);
        // Unreported, as a write before the new watch would be.
        std::fs::write(src.join("lib.rs"), "// edited\n").unwrap();
        wait(cx, SOON);
        assert!(
            diff_text(cx, main, iid).contains("+// edited"),
            "it refreshed once more"
        );
    });
}

/// An edit inside a submodule changes the diff (`-dirty`) without touching a
/// file the plan tracks, so a repository with one polls instead of watching.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_repository_with_a_submodule_polls() {
    with_app(|cx, main, fx| {
        fx.a.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &fx.b.path().to_string_lossy(),
            "sub",
        ]);
        fx.a.commit(&[], "add sub");
        let backend = watch_with(cx, main);
        let iid = open_diff(cx, main, fx, &fx.a);
        assert!(!watched(cx, main, iid), "the pane polls");
        let inside = fx.a.path().join("sub").join("notes.txt");
        std::fs::write(&inside, "first\nsecond\n").unwrap();
        modified(&backend, inside);
        tick(cx);
        assert!(diff_text(cx, main, iid).contains("-dirty"));
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_hidden_diff_pane_starts_no_git_until_it_is_shown() {
    with_app(|cx, main, fx| {
        let (a, b) = hidden_and_shown(cx, main, fx);
        add_line(&fx.a);
        add_line(&fx.b);
        // One pane's poll, as B now stands: its top level is already known.
        let toplevel = crate::integrations::diff_plan(fx.b.path(), None)
            .expect("a work tree")
            .toplevel;
        let one =
            launches_while(|| crate::integrations::git_diff(fx.b.path(), Some(&toplevel), None));
        assert!(one > 0);
        let ticked = launches_while(|| tick(cx));
        assert_eq!(ticked, one, "only the shown pane ran git");
        assert!(
            diff_text(cx, main, b).contains("+second"),
            "the shown pane refreshes on the timer"
        );
        assert!(
            !diff_text(cx, main, a).contains("+second"),
            "the hidden pane ran no git"
        );
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_diff_pane_shown_after_a_change_refreshes_at_once() {
    with_app(|cx, main, fx| {
        let (a, _) = hidden_and_shown(cx, main, fx);
        add_line(&fx.a);
        main.update(cx, |app, window, cx| app.focus_instance(a, window, cx));
        // Frames only: the timer doesn't tick.
        cx.run_until_parked();
        assert!(diff_text(cx, main, a).contains("+second"));
    });
}

/// The workspace selector and the terms screen take the place of the main
/// window's panes, so a diff pane under either runs no git, and refreshes as
/// soon as it's back.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_diff_pane_under_the_workspace_selector_or_terms_starts_no_git() {
    type Cover = fn(&mut MuxelApp, bool);
    let covers: [(&str, Cover); 2] = [
        ("workspace selector", |app, on| {
            app.show_workspace_selector = on
        }),
        ("terms", |app, on| app.show_terms = on),
    ];
    for (name, cover) in covers {
        with_app(|cx, main, fx| {
            let b = open_diff(cx, main, fx, &fx.b);
            let set = |cx: &mut TestAppContext, on| {
                main.update(cx, |app, _, cx| {
                    cover(app, on);
                    cx.notify();
                });
                cx.run_until_parked();
            };
            set(cx, true);
            add_line(&fx.b);
            assert_eq!(launches_while(|| tick(cx)), 0, "{name}: no git");
            assert!(!diff_text(cx, main, b).contains("+second"), "{name}");
            // Frames only: the timer doesn't tick.
            set(cx, false);
            assert!(
                diff_text(cx, main, b).contains("+second"),
                "{name}: back on screen, it refreshes at once"
            );
        });
    }
}

/// A diff pane a secondary window brings into view refreshes at once, even
/// while the main window draws nothing, as when it's minimized.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_secondary_window_refreshes_the_diff_it_shows_without_the_main_window() {
    with_app(|cx, main, fx| {
        let (a, _) = hidden_and_shown(cx, main, fx);
        // The fixture project moves to its own window; the main window shows
        // another.
        main.update(cx, |app, _, cx| {
            let other = app
                .workspace
                .add_project(Project::new("other", fx.b.path().to_path_buf()));
            app.workspace.active_project = Some(other);
            cx.notify();
        });
        let secondary = secondary_window(cx, main, fx.pid);
        cx.run_until_parked();
        add_line(&fx.a);
        // Bring A forward in the secondary window without notifying the app,
        // which would draw the main window too, then draw that window alone.
        main.update(cx, |app, _, _| {
            app.active_instance = Some(a);
            let project = app.workspace.project_mut(fx.pid).unwrap();
            muxel_core::set_active_tab(&mut project.layout, a);
        });
        let main_renders = super::MAIN_TEST_RENDERS.with(|count| count.get());
        secondary
            .update(cx, |_, window, _| window.refresh())
            .unwrap();
        // Frames only: the timer doesn't tick.
        cx.run_until_parked();
        assert_eq!(
            super::MAIN_TEST_RENDERS.with(|count| count.get()),
            main_renders,
            "the main window drew nothing"
        );
        assert!(
            diff_text(cx, main, a).contains("+second"),
            "the secondary window's own frame refreshed it"
        );
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_popped_out_diff_pane_keeps_refreshing() {
    with_app(|cx, main, fx| {
        let a = open_diff(cx, main, fx, &fx.a);
        main.update(cx, |app, window, cx| app.pop_out_instance(a, window, cx));
        cx.run_until_parked();
        main.update(cx, |app, _, _| assert!(app.popouts.contains_key(&a)));
        add_line(&fx.a);
        tick(cx);
        assert!(diff_text(cx, main, a).contains("+second"));
    });
}

/// Docking a diff back builds it anew in the main window, from the text it
/// had in its pop-out; it refreshes in the frame that builds it.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_diff_pane_docked_back_refreshes_at_once() {
    with_app(|cx, main, fx| {
        let a = open_diff(cx, main, fx, &fx.a);
        main.update(cx, |app, window, cx| app.pop_out_instance(a, window, cx));
        cx.run_until_parked();
        add_line(&fx.a);
        // As the pop-out's Dock button does.
        main.update(cx, |app, _, cx| app.redock_popout(a, cx));
        // Frames only: the timer doesn't tick.
        cx.run_until_parked();
        main.update(cx, |app, _, _| {
            assert!(!app.popouts.contains_key(&a));
            assert!(app.editors.contains_key(&a), "rebuilt in the main window");
        });
        assert!(diff_text(cx, main, a).contains("+second"));
    });
}

/// It was on screen in its project's own window until that closed, and is on screen again in
/// the main window's next frame.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_diff_pane_that_comes_home_with_its_project_refreshes_at_once() {
    with_app(|cx, main, fx| {
        let a = open_diff(cx, main, fx, &fx.a);
        let other = project_on_b(cx, main, fx);
        // As when it's popped out: the main window shows another one first.
        main.update(cx, |app, _, cx| {
            app.workspace.active_project = Some(other);
            cx.notify();
        });
        own_window_showing_its_diff(cx, main, fx.pid);
        add_line(&fx.a);
        main.update(cx, |app, _, cx| app.bring_project_to_main(fx.pid, cx));
        // Frames only: the timer doesn't tick.
        cx.run_until_parked();
        main.update(cx, |app, _, _| {
            assert!(app.secondary_windows.is_empty());
            assert!(app.editors.contains_key(&a), "rebuilt in the main window");
        });
        assert!(diff_text(cx, main, a).contains("+second"));
    });
}

/// A project's own window shows another one now, and the main window a third. Nobody sees the
/// first one's diff then, so git runs for it once it's shown again.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_diff_pane_runs_no_git_after_its_window_shows_another_project() {
    with_app(|cx, main, fx| {
        let a = open_diff(cx, main, fx, &fx.a);
        let next = project_on_b(cx, main, fx);
        let in_main = project_on_b(cx, main, fx);
        main.update(cx, |app, _, cx| {
            app.workspace.active_project = Some(in_main);
            cx.notify();
        });
        let own = own_window_showing_its_diff(cx, main, fx.pid);
        add_line(&fx.a);
        let launches = launches_while(|| {
            own.update(cx, |_, window, cx| {
                main.app
                    .update(cx, |app, cx| app.select_project(next, window, cx))
            })
            .unwrap();
            cx.run_until_parked();
            tick(cx);
        });
        main.update(cx, |app, window, cx| {
            assert_eq!(app.secondary_windows[0].pid, next);
            assert_eq!(app.workspace.active_project, Some(in_main));
            assert_eq!(launches, 0);
            app.select_project(fx.pid, window, cx);
        });
        cx.run_until_parked();
        assert!(diff_text(cx, main, a).contains("+second"));
    });
}

// The Changes view: its lists are read off the UI thread, and the project they
// were read for may no longer be the one shown when they land.

/// A second project, on repository B, beside the fixture's on A.
fn project_on_b(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> Uuid {
    main.update(cx, |app, _, _| {
        app.workspace
            .add_project(Project::new("second fixture", fx.b.path().to_path_buf()))
    })
}

/// The paths the Changes view lists, or `None` while it shows none.
fn changes_shown(cx: &mut TestAppContext, main: &Main) -> Option<Vec<String>> {
    main.update(cx, |app, _, _| {
        app.shown_git_diff_files()
            .map(|files| files.iter().map(|file| file.path.clone()).collect())
    })
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn changes_read_for_one_project_dont_land_in_the_next() {
    with_app(|cx, main, fx| {
        add_line(&fx.a);
        let b = project_on_b(cx, main, fx);
        // A's list is still being read when B is chosen.
        main.update(cx, |app, window, cx| {
            app.refresh_git_diff_panel(cx);
            app.select_project(b, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(changes_shown(cx, main), None, "A's changes landed in B");
        // B's own read lists B's.
        main.update(cx, |app, _, cx| app.refresh_git_diff_panel(cx));
        cx.run_until_parked();
        assert_eq!(changes_shown(cx, main), Some(Vec::new()));
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn changes_read_before_the_folder_moved_dont_land() {
    with_app(|cx, main, fx| {
        add_line(&fx.a);
        // As Settings > Projects > Change folder does, while A is read.
        main.update(cx, |app, _, cx| {
            app.refresh_git_diff_panel(cx);
            app.workspace.project_mut(fx.pid).unwrap().root_path = fx.b.path().to_path_buf();
        });
        cx.run_until_parked();
        assert_eq!(
            changes_shown(cx, main),
            None,
            "the old folder's changes landed"
        );
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn switching_projects_stops_showing_the_last_ones_changes() {
    with_app(|cx, main, fx| {
        add_line(&fx.a);
        let b = project_on_b(cx, main, fx);
        main.update(cx, |app, _, cx| app.refresh_git_diff_panel(cx));
        cx.run_until_parked();
        assert_eq!(changes_shown(cx, main), Some(vec!["notes.txt".to_string()]));
        // Until B's own read lands, B has nothing to show.
        main.update(cx, |app, window, cx| app.select_project(b, window, cx));
        assert_eq!(changes_shown(cx, main), None, "B shows A's changes");
    });
}

/// The Changes panel, docked beside the panes with its first list read.
fn dock_changes(cx: &mut TestAppContext, main: &Main) {
    main.update(cx, |app, _, cx| app.toggle_git_diff(cx));
    seconds_pass(cx, main, 1);
    assert_eq!(changes_shown(cx, main), Some(Vec::new()));
}

/// `seconds` go by with the app's one-second status refresh, whose timer
/// `with_app` stops.
fn seconds_pass(cx: &mut TestAppContext, main: &Main, seconds: usize) {
    for _ in 0..seconds {
        wait(cx, Duration::from_millis(500));
        wait(cx, Duration::from_millis(500));
        main.update(cx, |app, _, cx| app.refresh_status(cx));
        cx.run_until_parked();
    }
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_covered_changes_panel_runs_no_git_and_refreshes_once_shown() {
    with_app(|cx, main, fx| {
        dock_changes(cx, main);
        let covers: [fn(&mut MuxelApp, bool); 2] = [
            |app, covered| {
                app.main_view = if covered {
                    MainView::Dashboard
                } else {
                    MainView::Panes
                }
            },
            |app, covered| app.show_workspace_selector = covered,
        ];
        for (n, cover) in covers.into_iter().enumerate() {
            let set = |cx: &mut TestAppContext, covered: bool| {
                main.update(cx, |app, _, cx| {
                    cover(app, covered);
                    cx.notify();
                });
                cx.run_until_parked();
            };
            set(cx, true);
            let file = format!("new-{n}.txt");
            std::fs::write(fx.a.path().join(&file), "new\n").unwrap();
            let launches = launches_while(|| seconds_pass(cx, main, 6));
            assert_eq!(launches, 0, "git ran behind cover {n}");
            // Frames only: no time passes.
            set(cx, false);
            let listed = changes_shown(cx, main).unwrap();
            assert!(listed.contains(&file), "cover {n}: {listed:?}");
        }
    });
}

/// Docked or as the full view, the list on screen is read every 1.5 s, by two git
/// runs. A list that comes back the same draws nothing.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_changes_panel_on_screen_polls_and_redraws_only_for_news() {
    with_app(|cx, main, fx| {
        dock_changes(cx, main);
        for view in [MainView::Panes, MainView::Changes] {
            main.update(cx, |app, window, cx| app.set_main_view(view, window, cx));
            cx.run_until_parked();
            let launches = launches_while(|| seconds_pass(cx, main, 6));
            assert_eq!(launches, 8, "{view:?}: a read every 1.5 s");
        }
        let main_renders = || super::MAIN_TEST_RENDERS.with(|count| count.get());
        let before = main_renders();
        assert_eq!(launches_while(|| tick(cx)), 2);
        assert_eq!(main_renders(), before, "the same list drew a frame");
        add_line(&fx.a);
        tick(cx);
        assert_eq!(changes_shown(cx, main), Some(vec!["notes.txt".to_string()]));
        assert!(main_renders() > before, "the new list wasn't drawn");
    });
}

/// The Changes panel on A, watched through a test backend, past its first
/// refresh and the check after the watch began, so nothing is due but the
/// backstop.
fn watched_changes(cx: &mut TestAppContext, main: &Main) -> TestBackend {
    let backend = watch_with(cx, main);
    main.update(cx, |app, _, cx| app.toggle_git_diff(cx));
    cx.run_until_parked();
    wait(cx, 2 * MIN_GAP);
    backend
}

/// Write `path` in A, a new file, and have the watcher report it.
fn new_file(fx: &Fixture, backend: &TestBackend, path: &str) {
    let path = fx.a.path().join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "new\n").unwrap();
    send(
        backend,
        notify::EventKind::Create(CreateKind::File),
        &[path],
    );
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_watched_changes_panel_asks_git_only_twice_in_a_quiet_minute() {
    with_app(|cx, main, _| {
        let _backend = watched_changes(cx, main);
        let launches = launches_while(|| {
            for _ in 0..60 {
                wait(cx, Duration::from_secs(1));
            }
        });
        // Two runs each time, for the list and for the folder's place.
        assert_eq!(launches, 4);
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_new_file_is_listed_at_once_and_a_build_git_ignores_runs_no_git() {
    with_app(|cx, main, fx| {
        fx.a.commit(&[(".gitignore", "target/\n")], "ignore builds");
        let backend = watched_changes(cx, main);
        // git hasn't said yet that it ignores this folder, so it's asked.
        new_file(fx, &backend, "target/debug/first.o");
        wait(cx, SOON);
        assert_eq!(changes_shown(cx, main), Some(Vec::new()));
        let launches = launches_while(|| {
            for n in 0..20 {
                new_file(fx, &backend, &format!("target/debug/{n}.o"));
                wait(cx, Duration::from_millis(500));
            }
        });
        assert_eq!(launches, 0, "git ran for a build");
        new_file(fx, &backend, "new.txt");
        wait(cx, SOON);
        assert_eq!(changes_shown(cx, main), Some(vec!["new.txt".to_string()]));
    });
}
/// The project moves into a folder of A's repository, with one file, through a folder
/// link. The folder as the project has it, and as a watcher names it: it goes by the
/// repository's root, which git gives without the link. On Windows a short name, such as
/// a temp directory can have, differs from git's in the same way.
fn project_in_a_folder_of_a(
    cx: &mut TestAppContext,
    main: &Main,
    fx: &Fixture,
) -> (PathBuf, PathBuf) {
    fx.a.commit(&[("app/one.txt", "one\n")], "layout");
    let link = fx.b.path().join("to-a");
    link_folder(&link, fx.a.path());
    let folder = link.join("app");
    main.update(cx, |app, _, _| {
        app.workspace.project_mut(fx.pid).unwrap().root_path = folder.clone();
    });
    let root = git_out(&folder, &["rev-parse", "--show-toplevel"]);
    let reported = Path::new(root.trim()).join("app");
    assert_ne!(folder, reported);
    (folder, reported)
}
/// The project's folder was one of a larger repository until then.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_repository_begun_in_the_projects_folder_is_listed_at_once() {
    with_app(|cx, main, fx| {
        let (folder, reported) = project_in_a_folder_of_a(cx, main, fx);
        let backend = watched_changes(cx, main);
        assert_eq!(changes_shown(cx, main), Some(Vec::new()));
        git_out(&folder, &["init", "-q"]);
        let kind = notify::EventKind::Create(CreateKind::Folder);
        send(&backend, kind, &[reported.join(".git")]);
        wait(cx, SOON);
        assert_eq!(changes_shown(cx, main), Some(vec!["one.txt".to_string()]));
    });
}

/// The same with the system's own watcher, and whatever it reports.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_real_git_init_is_noticed_under_another_name_of_the_folder() {
    with_app(|cx, main, fx| {
        let (folder, _) = project_in_a_folder_of_a(cx, main, fx);
        let (watch, signal) = FileWatch::start().unwrap();
        main.update(cx, |app, _, cx| {
            app.follow_file_watch(watch, signal, cx);
            app.toggle_git_diff(cx);
        });
        cx.run_until_parked();
        wait(cx, 2 * MIN_GAP);
        assert_eq!(changes_shown(cx, main), Some(Vec::new()));
        assert!(watched(cx, main, CHANGES_FILES), "the list polls");
        git_out(&folder, &["init", "-q"]);
        // Real time for the watcher, and too little of the app's for the backstop.
        let step = BACKSTOP / 1000;
        for _ in 0..500 {
            std::thread::sleep(Duration::from_millis(20));
            wait(cx, step);
            if changes_shown(cx, main) != Some(Vec::new()) {
                break;
            }
        }
        assert_eq!(changes_shown(cx, main), Some(vec!["one.txt".to_string()]));
    });
}

/// A slow `git init`: the list is read while git is still at it, and what comes inside
/// `.git` after that is not reported.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_repository_that_takes_git_a_while_is_listed_once_its_made() {
    with_app(|cx, main, fx| {
        let (folder, reported) = project_in_a_folder_of_a(cx, main, fx);
        let backend = watched_changes(cx, main);
        std::fs::create_dir(folder.join(".git")).unwrap();
        let kind = notify::EventKind::Create(CreateKind::Folder);
        send(&backend, kind, &[reported.join(".git")]);
        wait(cx, SOON);
        assert_eq!(changes_shown(cx, main), Some(Vec::new()));
        git_out(&folder, &["init", "-q"]);
        tick(cx);
        assert_eq!(changes_shown(cx, main), Some(vec!["one.txt".to_string()]));
        // From then on it's watched again.
        wait(cx, 2 * MIN_GAP);
        let launches = launches_while(|| wait(cx, 2 * POLL));
        assert_eq!(launches, 0);
    });
}

/// What git ignores can change under the panel: by an edit to `.gitignore`, or
/// by a file that is added anyway.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_file_git_no_longer_ignores_is_listed_and_followed() {
    with_app(|cx, main, fx| {
        fx.a.commit(&[(".gitignore", "*.log\ntarget/\n")], "ignore");
        let root = fx.a.path();
        std::fs::create_dir_all(root.join("target")).unwrap();
        for path in ["run.log", "target/kept.txt"] {
            std::fs::write(root.join(path), "ignored\n").unwrap();
        }
        let backend = watched_changes(cx, main);
        let listed = |cx: &mut TestAppContext| {
            wait(cx, SOON);
            main.update(cx, |app, _, _| {
                let files = app.shown_git_diff_files().expect("a list").iter();
                files
                    .map(|file| format!("{} {}", file.status, file.path))
                    .collect::<Vec<_>>()
            })
        };
        assert!(listed(cx).is_empty());

        fx.a.git(&["add", "--force", "target/kept.txt"]);
        let index = root.join(".git").join("index");
        send(
            &backend,
            notify::EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &[index.with_extension("lock"), index],
        );
        assert_eq!(listed(cx), ["A  target/kept.txt"]);
        // Past the read that follows a new plan by itself.
        wait(cx, 2 * MIN_GAP);
        std::fs::write(root.join("target/kept.txt"), "edited\n").unwrap();
        modified(&backend, root.join("target/kept.txt"));
        assert_eq!(listed(cx), ["AM target/kept.txt"], "an edit to it");

        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        modified(&backend, root.join(".gitignore"));
        let mut expected = vec![" M .gitignore", "AM target/kept.txt", "?? run.log"];
        assert_eq!(listed(cx), expected);
        new_file(fx, &backend, "second.log");
        expected.push("?? second.log");
        assert_eq!(listed(cx), expected, "another one like it");
    });
}

/// No time passes here: what muxel did itself shows without waiting for the
/// next poll.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn the_changes_panel_refreshes_after_muxels_own_git_and_a_project_switch() {
    with_app(|cx, main, fx| {
        dock_changes(cx, main);
        add_line(&fx.a);
        seconds_pass(cx, main, 2);
        let status = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, _| {
                let files = app.shown_git_diff_files().expect("a list");
                files.iter().map(|f| f.status.clone()).collect::<Vec<_>>()
            })
        };
        assert_eq!(status(cx), [" M"]);
        main.update(cx, |app, window, cx| {
            app.run_git_source(
                GitSource::Project(fx.pid),
                "Staged".into(),
                "Stage failed".into(),
                |loc| crate::integrations::git_stage_path(loc, "notes.txt"),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(status(cx), ["M "], "the list from before staging");

        let b = project_on_b(cx, main, fx);
        main.update(cx, |app, window, cx| app.select_project(b, window, cx));
        cx.run_until_parked();
        assert_eq!(changes_shown(cx, main), Some(Vec::new()), "B's own list");
    });
}

/// The Worktrees tab keeps to the same rules as the Files tab.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_covered_worktrees_tab_isnt_read_until_its_shown() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        dock_changes(cx, main);
        main.update(cx, |app, _, cx| {
            app.set_git_diff_tab(GitDiffTab::Worktrees, cx)
        });
        cx.run_until_parked();
        let uncommitted = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, _| {
                app.git_diff_worktree_files[&wt.wid].uncommitted.len()
            })
        };
        let show = |cx: &mut TestAppContext, view: MainView| {
            main.update(cx, |app, window, cx| app.set_main_view(view, window, cx));
            cx.run_until_parked();
        };
        let edit = || std::fs::write(wt.path.join("notes.txt"), "third\n").unwrap();
        show(cx, MainView::Dashboard);
        edit();
        // The status refresh counts a worktree's changes itself, so the list
        // tells whether the tab ran git, not the number of launches.
        seconds_pass(cx, main, 4);
        assert_eq!(uncommitted(cx), 0, "the covered tab was read");
        show(cx, MainView::Panes);
        assert_eq!(uncommitted(cx), 1, "the list from before it was covered");
        // Discarding a worktree's work runs outside the shared git task.
        main.update(cx, |app, _, cx| app.discard_worktree_changes(wt.wid, cx));
        cx.run_until_parked();
        assert_eq!(uncommitted(cx), 0, "the list from before the discard");
        edit();
        seconds_pass(cx, main, 2);
        assert_eq!(uncommitted(cx), 1, "no poll on screen");
    });
}

/// Commit all takes in every changed file, so it waits for a list that began to
/// be read after the panel was shown. Frames are drawn between the steps, and git
/// runs only when a step lets it.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn commit_all_waits_for_a_list_read_since_the_panel_was_shown() {
    with_app(|cx, main, fx| {
        let show = |cx: &mut TestAppContext, view: MainView| {
            main.update(cx, |app, window, cx| app.set_main_view(view, window, cx));
        };
        let commit = |cx: &mut TestAppContext, message: &str| {
            main.update(cx, |app, window, cx| {
                app.git_diff_commit_input.update(cx, |input, cx| {
                    input.set_value(message.to_string(), window, cx)
                });
                app.git_diff_panel_commit_all(window, cx);
            });
        };
        let last_commit = || fx.a.git(&["log", "-1", "--format=%s"]).trim().to_string();
        dock_changes(cx, main);
        show(cx, MainView::Dashboard);
        cx.run_until_parked();
        std::fs::write(fx.a.path().join("unseen.txt"), "new\n").unwrap();
        show(cx, MainView::Panes);
        commit(cx, "too early");

        // Covered and shown again before that read ran: it began too soon to
        // count, so its landing lets nothing through.
        show(cx, MainView::Dashboard);
        show(cx, MainView::Panes);
        let launches = git_launches();
        while git_launches() < launches + 4 {
            commit(cx, "too early");
            assert!(cx.executor().tick(), "the second read never ran");
        }
        cx.run_until_parked();
        assert_eq!(last_commit(), "seed", "it committed a file nobody had seen");
        assert_eq!(
            changes_shown(cx, main),
            Some(vec!["unseen.txt".to_string()])
        );
        commit(cx, "seen");
        cx.run_until_parked();
        assert_eq!(last_commit(), "seen");
    });
}

/// Merges two versions of notes.txt in A's project, with the Changes panel docked, and
/// returns the commit that is checked out.
fn conflict_in_a(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> String {
    dock_changes(cx, main);
    fx.a.git(&["switch", "-q", "-c", "topic"]);
    fx.a.commit(&[("notes.txt", "topic\n")], "topic work");
    fx.a.git(&["switch", "-q", "main"]);
    let work = fx.a.commit(&[("notes.txt", "main\n")], "main work");
    // Exits 1 on the conflict, which `git_out` would panic on.
    let merge = std::process::Command::new("git")
        .arg("-C")
        .arg(fx.a.path())
        .args(["merge", "-q", "topic"])
        .output();
    assert_eq!(merge.unwrap().status.code(), Some(1));
    seconds_pass(cx, main, 2);
    work
}

/// Clicks Commit all with `message` in the box. Returns what the box holds right then, and
/// what it holds once git is done.
fn commit_all(cx: &mut TestAppContext, main: &Main, message: &'static str) -> [String; 2] {
    let held = |app: &MuxelApp, cx: &Context<MuxelApp>| {
        app.git_diff_commit_input.read(cx).value().to_string()
    };
    let clicked = main.update(cx, |app, window, cx| {
        app.git_diff_commit_input
            .update(cx, |input, cx| input.set_value(message, window, cx));
        app.git_diff_panel_commit_all(window, cx);
        held(app, cx)
    });
    seconds_pass(cx, main, 2);
    [clicked, main.update(cx, |app, _, cx| held(app, cx))]
}

/// Right-clicks `row` in the Changes panel and chooses the third item that can be chosen,
/// which is Unstage after View diff and Stage. One that is greyed out is passed over.
fn choose_third_in_menu(cx: &mut TestAppContext, main: &Main, row: &'static str) {
    choose_in_menu(cx, main, row, "down down down enter", |_| ());
}

/// Right-clicks `row` in the Changes panel and presses `keys`, with `meanwhile` happening
/// while the menu is open.
fn choose_in_menu(
    cx: &mut TestAppContext,
    main: &Main,
    row: &'static str,
    keys: &str,
    meanwhile: impl FnOnce(&mut TestAppContext),
) {
    let mut visual = VisualTestContext::from_window(main.window.into(), cx);
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    draw(&mut visual);
    let at = visual.debug_bounds(row).expect("the row is drawn").center();
    visual.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::none());
    draw(&mut visual);
    meanwhile(cx);
    visual.simulate_keystrokes(keys);
    seconds_pass(cx, main, 2);
}

/// Git would forget the conflict and leave its markers in the file, where the next commit
/// takes them.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn unstage_is_not_offered_for_a_file_in_conflict() {
    with_app(|cx, main, fx| {
        conflict_in_a(cx, main, fx);
        std::fs::write(fx.a.path().join("new.txt"), "new\n").unwrap();
        fx.a.git(&["add", "new.txt"]);
        seconds_pass(cx, main, 2);

        choose_third_in_menu(cx, main, "changed file notes.txt");
        let status = fx.a.git(&["status", "--porcelain"]);
        assert_eq!(status, "A  new.txt\nUU notes.txt");
        // The third is Discard changes then, which asks first.
        let asked = main.update(cx, |app, _, cx| {
            cx.notify();
            app.confirm.take().map(|asked| asked.action)
        });
        assert!(matches!(asked, Some(ConfirmAction::DiscardFilePath { .. })));

        choose_third_in_menu(cx, main, "changed file new.txt");
        let status = fx.a.git(&["status", "--porcelain"]);
        assert_eq!(status, "UU notes.txt\n?? new.txt");
        // gpui-component never lets go of a menu it opened, so gpui's leak check would
        // fail this test when the app is dropped.
        std::mem::forget(cx.clone());
    });
}

/// The project is a folder of A's repository from here on. Both have a README.md, edited since
/// the last commit: the listed one, and the folder's own.
fn edited_readmes(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> [PathBuf; 2] {
    fx.a.commit(
        &[("README.md", "one\n"), ("app/README.md", "one\n")],
        "layout",
    );
    let folder = fx.a.path().join("app");
    let files = [fx.a.path(), &folder].map(|dir| dir.join("README.md"));
    main.update(cx, |app, _, _| {
        app.workspace.project_mut(fx.pid).unwrap().root_path = folder;
    });
    dock_changes(cx, main);
    for file in &files {
        std::fs::write(file, "edited\n").unwrap();
    }
    seconds_pass(cx, main, 2);
    files
}

/// What both files hold after Discard on README.md, with `menu` happening while its menu is
/// open and `question` while it asks.
fn discard_readme(
    cx: &mut TestAppContext,
    main: &Main,
    files: &[PathBuf; 2],
    menu: impl FnOnce(&mut TestAppContext),
    question: impl FnOnce(&mut TestAppContext),
) -> [Option<String>; 2] {
    let fourth = "down down down down enter";
    choose_in_menu(cx, main, "changed file README.md", fourth, menu);
    question(cx);
    main.update(cx, |app, window, cx| {
        assert!(app.confirm.is_some(), "Discard asks first");
        app.run_confirm(window, cx);
    });
    seconds_pass(cx, main, 2);
    // As in `unstage_is_not_offered_for_a_file_in_conflict`.
    std::mem::forget(cx.clone());
    files
        .each_ref()
        .map(|file| std::fs::read_to_string(file).ok())
}

/// An agent can run `git init` in the project's folder while a menu, or the question that
/// Discard asks, is open. The same path is another file then, one that nobody chose. Git would
/// delete it, or take its edits once the new repository has a commit.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn discard_takes_no_file_of_another_repository_than_the_lists() {
    let mut left = Vec::new();
    for (menu, question, committed) in [
        (Some(2), None, false),
        (None, Some(2), false),
        (None, Some(0), false),
        (None, Some(0), true),
    ] {
        with_app(|cx, main, fx| {
            let files = edited_readmes(cx, main, fx);
            let init = |cx: &mut TestAppContext, seconds: Option<usize>| {
                let Some(seconds) = seconds else { return };
                let folder = files[1].parent().unwrap();
                git_out(folder, &["init", "-q"]);
                if committed {
                    git_out(folder, &["add", "README.md"]);
                    git_out(folder, &["commit", "-q", "-m", "first"]);
                    std::fs::write(&files[1], "newer\n").unwrap();
                }
                seconds_pass(cx, main, seconds);
            };
            left.push(discard_readme(
                cx,
                main,
                &files,
                |cx| init(cx, menu),
                |cx| init(cx, question),
            ));
        });
    }
    let kept = |folders: &str| [Some("edited\n".to_string()), Some(folders.to_string())];
    let edited = kept("edited\n");
    assert_eq!(
        left,
        [edited.clone(), edited.clone(), edited, kept("newer\n")]
    );

    // Once it was refused, the list is the new repository's, which has no commit yet.
    with_app(|cx, main, fx| {
        let files = edited_readmes(cx, main, fx);
        let init = |_: &mut TestAppContext| {
            git_out(files[1].parent().unwrap(), &["init", "-q"]);
        };
        discard_readme(cx, main, &files, |_| (), init);
        let left = discard_readme(cx, main, &files, |_| (), |_| ());
        assert_eq!(left, [Some("edited\n".to_string()), None]);
    });
}

/// The next click there would commit that project's files under it.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn commit_all_gives_no_message_back_in_another_project() {
    with_app(|cx, main, fx| {
        conflict_in_a(cx, main, fx);
        let b = project_on_b(cx, main, fx);
        main.update(cx, |app, window, cx| {
            app.git_diff_commit_input
                .update(cx, |input, cx| input.set_value("both", window, cx));
            app.git_diff_panel_commit_all(window, cx);
            app.select_project(b, window, cx);
        });
        seconds_pass(cx, main, 2);
        let (failed, held) = main.update(cx, |app, _, cx| {
            let held = app.git_diff_commit_input.read(cx).value().to_string();
            (!app.notifications.is_empty(), held)
        });
        assert!(failed, "the commit went through");
        assert_eq!(held, "");
    });
}

/// To stage everything would commit git's markers, and mark the file as resolved.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn commit_all_leaves_conflict_markers_alone_and_gives_the_message_back() {
    with_app(|cx, main, fx| {
        let work = conflict_in_a(cx, main, fx);
        assert_eq!(commit_all(cx, main, "both"), ["", "both"]);
        assert_eq!(fx.a.git(&["rev-parse", "HEAD"]), work);
        assert_eq!(fx.a.git(&["status", "--porcelain"]), "UU notes.txt");
        let said = main.update(cx, |app, _, _| {
            app.notifications.last().map(|n| n.subtitle.clone())
        });
        assert!(said.is_some_and(|said| said.contains("in: notes.txt.")));

        fx.a.git(&["add", "notes.txt"]);
        assert_eq!(commit_all(cx, main, "they belong there"), ["", ""]);
        let subject = fx.a.git(&["log", "-1", "--format=%s"]);
        assert_eq!(subject, "they belong there");
    });
}

/// Git still counts it as in conflict then. The two spaces are something else that git
/// complains of where it looks for markers.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn commit_all_takes_a_conflict_that_is_resolved_and_not_staged() {
    with_app(|cx, main, fx| {
        conflict_in_a(cx, main, fx);
        std::fs::write(fx.a.path().join("notes.txt"), "both  \n").unwrap();
        assert_eq!(fx.a.git(&["status", "--porcelain"]), "UU notes.txt");
        assert_eq!(commit_all(cx, main, "both"), ["", ""]);
        assert_eq!(fx.a.git(&["log", "-1", "--format=%s"]), "both");
        assert_eq!(fx.a.git(&["show", "HEAD:notes.txt"]), "both");
    });
}

/// Git that muxel runs outside its shared git task ends with a refresh too, also
/// when it stopped halfway. No time passes.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn git_from_the_file_browser_and_a_workflow_refreshes_the_changes_panel() {
    with_app(|cx, main, fx| {
        dock_changes(cx, main);
        let status = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, _| {
                let files = app.shown_git_diff_files().expect("a list");
                files.iter().map(|f| f.status.clone()).collect::<Vec<_>>()
            })
        };
        let added = fx.a.path().join("added.txt");
        std::fs::write(&added, "new\n").unwrap();
        main.update(cx, |app, _, cx| app.load_file_browser(fx.pid, cx));
        seconds_pass(cx, main, 2);
        assert_eq!(status(cx), ["??"]);
        main.update(cx, |app, _, cx| app.git_add_from_browser(added, cx));
        cx.run_until_parked();
        assert_eq!(status(cx), ["A "], "the list from before Add to git");

        // A workflow staged everything, and a hook refused its commit.
        add_line(&fx.a);
        fx.a.git(&["add", "-A"]);
        main.update(cx, |app, window, cx| {
            let ticket = Ticket {
                workflow: Uuid::new_v4(),
                run: Uuid::new_v4(),
            };
            let delivery = Delivery::Published(Err("a hook refused".into()));
            app.workflow_inbox
                .push(WorkflowResult::Delivery { ticket, delivery });
            app.observe_workflows(window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            status(cx),
            ["A ", "M "],
            "the list from before the workflow"
        );
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn merge_and_close_refreshes_the_worktrees_tab() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        fx.a.commit(&[("notes.txt", "first\nother\n")], "in its way");
        dock_changes(cx, main);
        main.update(cx, |app, _, cx| {
            app.set_git_diff_tab(GitDiffTab::Worktrees, cx)
        });
        cx.run_until_parked();
        let merge_and_close = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, cx| {
                app.review_worktree(wt.wid, cx);
                let question = app.pending_worktree_dispose.pop_front().unwrap();
                let merge = super::WorktreeDisposeAction::Merge("saved".into());
                app.execute_worktree_dispose(question, merge, cx);
            });
            cx.run_until_parked();
        };
        let uncommitted = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, _| {
                let changes = app.git_diff_worktree_files.get(&wt.wid)?;
                Some(
                    changes
                        .uncommitted
                        .iter()
                        .map(|f| f.path.clone())
                        .collect::<Vec<_>>(),
                )
            })
        };
        assert_eq!(uncommitted(cx), Some(vec!["draft.txt".to_string()]));
        // It commits the draft, and the merge then conflicts.
        merge_and_close(cx);
        assert!(wt.path.exists(), "a worktree that didn't merge stays");
        assert_eq!(uncommitted(cx), Some(Vec::new()), "the list from before");

        let branches = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, _| app.shown_git_diff_branches().to_vec())
        };
        assert!(branches(cx).contains(&"muxel/wt".to_string()));
        fx.a.git(&["reset", "-q", "--hard", "HEAD~1"]);
        merge_and_close(cx);
        assert!(!wt.path.exists(), "the worktree is merged and gone");
        assert!(!branches(cx).contains(&"muxel/wt".to_string()));
    });
}

/// Delete removes a worktree by force, and Discard takes what is at its row's path
/// by then. On a list from before the panel was shown, neither does anything.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn delete_and_discard_wait_for_a_list_read_since_the_panel_was_shown() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let choose = |cx: &mut TestAppContext, action: &ConfirmAction| {
            main.update(cx, |app, window, cx| {
                app.request_confirm("", "", "", action.clone(), cx);
                app.run_confirm(window, cx);
            });
            cx.run_until_parked();
        };
        let tab = |cx: &mut TestAppContext, tab: GitDiffTab| {
            main.update(cx, |app, _, cx| app.set_git_diff_tab(tab, cx));
            cx.run_until_parked();
        };
        // Written while the panel is covered. It's drawn again, and git hasn't run.
        let unseen = |cx: &mut TestAppContext, file: &Path| {
            main.update(cx, |app, window, cx| {
                app.set_main_view(MainView::Dashboard, window, cx)
            });
            cx.run_until_parked();
            std::fs::write(file, "unseen\n").unwrap();
            main.update(cx, |app, window, cx| {
                app.set_main_view(MainView::Panes, window, cx)
            });
        };
        let discard = ConfirmAction::DiscardFilePath {
            src: GitSource::Project(fx.pid),
            path: "notes.txt".into(),
            listed_in: git_place(&RepoLoc::Local(fx.a.path().to_path_buf())),
        };
        let delete = ConfirmAction::DeleteWorktreeFromPanel { wid: wt.wid };
        let (notes, draft) = (fx.a.path().join("notes.txt"), wt.path.join("draft.txt"));
        let edited = || std::fs::read_to_string(&notes).unwrap() == "unseen\n";

        dock_changes(cx, main);
        unseen(cx, &notes);
        choose(cx, &discard);
        let kept = edited();
        tab(cx, GitDiffTab::Worktrees);
        unseen(cx, &draft);
        choose(cx, &delete);
        assert_eq!(
            [kept, draft.exists()],
            [true; 2],
            "it took work nobody had seen"
        );

        // By now the new lists are there.
        choose(cx, &delete);
        assert!(!wt.path.exists());
        tab(cx, GitDiffTab::Files);
        choose(cx, &discard);
        assert!(!edited());
    });
}

/// Point the folder link `at` at `to`: a junction on Windows, which needs no
/// rights a symlink does.
fn link_folder(at: &Path, to: &Path) {
    #[cfg(windows)]
    {
        let _ = std::fs::remove_dir(at);
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .args([at, to])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(at);
        std::os::unix::fs::symlink(to, at).unwrap();
    }
}

/// The project's folder is a link, switched from one checkout to another that has
/// the same files while the panel is covered. Open file must not open, and later
/// save, the first one's.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn open_file_follows_a_folder_link_to_another_checkout() {
    with_app(|cx, main, fx| {
        for repo in [&fx.a, &fx.b] {
            repo.commit(
                &[("README.md", "one\n"), ("src/main.rs", "one\n")],
                "layout",
            );
            std::fs::write(repo.path().join("README.md"), "two\n").unwrap();
        }
        let show = |cx: &mut TestAppContext, view: MainView| {
            main.update(cx, |app, window, cx| app.set_main_view(view, window, cx));
        };
        let readme = |cx: &mut TestAppContext| {
            let file = main.update(cx, |app, _, _| {
                app.changes_file(GitSource::Project(fx.pid), "README.md")
            });
            file.map(|(_, path)| std::fs::canonicalize(path).unwrap())
        };
        let link = crate::test_support::short_temp_path();
        link_folder(&link, &fx.a.path().join("src"));
        main.update(cx, |app, _, cx| {
            app.workspace.project_mut(fx.pid).unwrap().root_path = link.clone();
            app.toggle_git_diff(cx);
        });
        cx.run_until_parked();
        let in_a = readme(cx);
        show(cx, MainView::Dashboard);
        cx.run_until_parked();
        link_folder(&link, &fx.b.path().join("src"));
        show(cx, MainView::Panes);
        let early = readme(cx);
        cx.run_until_parked();
        let in_b = readme(cx);
        #[cfg(windows)]
        std::fs::remove_dir(&link).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(&link).unwrap();
        let of = |repo: &TestRepo| std::fs::canonicalize(repo.path().join("README.md")).ok();
        assert_eq!(in_a, of(&fx.a));
        assert_eq!(early, None, "the list is from before the panel was shown");
        assert_eq!(in_b, of(&fx.b), "the other checkout's file");
    });
}

/// A project can be opened in a folder below its repository's root, and git
/// lists its changes from the root, files outside the folder included. Open
/// file finds each listed file, and the file browser marks the folder's.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_project_below_its_repositorys_root_finds_its_listed_files() {
    with_app(|cx, main, fx| {
        let repo = fx.a.path();
        fx.a.commit(
            &[("app/src/main.rs", "one\n"), ("docs/notes.md", "one\n")],
            "layout",
        );
        let (in_folder, outside) = (repo.join("app/src/main.rs"), repo.join("docs/notes.md"));
        std::fs::write(&in_folder, "two\n").unwrap();
        std::fs::write(&outside, "two\n").unwrap();
        let folder = repo.join("app");
        main.update(cx, |app, _, cx| {
            app.workspace.project_mut(fx.pid).unwrap().root_path = folder.clone();
            app.refresh_git_diff_panel(cx);
            app.load_file_browser(fx.pid, cx);
        });
        cx.run_until_parked();
        let mut listed = changes_shown(cx, main).expect("the folder's changes are read");
        listed.sort();
        assert_eq!(listed, ["app/src/main.rs", "docs/notes.md"]);
        let (opened, marked) = main.update(cx, |app, _, _| {
            (
                ["app/src/main.rs", "docs/notes.md"].map(|rel| {
                    app.changes_file(GitSource::Project(fx.pid), rel)
                        .map(|(_, path)| path)
                }),
                app.file_browser_status
                    .get(&folder.join("src").join("main.rs"))
                    .cloned(),
            )
        });
        let resolved =
            |path: Option<&PathBuf>| path.and_then(|path| std::fs::canonicalize(path).ok());
        assert_eq!(
            opened.each_ref().map(|path| resolved(path.as_ref())),
            [&in_folder, &outside].map(|path| resolved(Some(path))),
            "Open file: {opened:?}"
        );
        assert_eq!(marked.as_deref(), Some(" M"), "the browser's mark");
    });
}

/// Initializing a new repository inside a project folder that previously sat
/// below an outer repository's root must not leave Open file using the outer
/// repository's cached prefix after a refresh.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn refreshing_changes_rereads_the_folders_repository_place() {
    with_app(|cx, main, fx| {
        let repo = fx.a.path();
        fx.a.commit(&[("app/src/main.rs", "one\n")], "layout");
        let folder = repo.join("app");
        let file = folder.join("src").join("main.rs");
        std::fs::write(&file, "two\n").unwrap();
        main.update(cx, |app, _, cx| {
            app.workspace.project_mut(fx.pid).unwrap().root_path = folder.clone();
            app.refresh_git_diff_panel(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            changes_shown(cx, main),
            Some(vec!["app/src/main.rs".to_string()])
        );

        // Now initialize an inner repository in the same project folder and
        // refresh Changes without changing project id or folder path.
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "test@muxel"],
            &["config", "user.name", "muxel test"],
            &["config", "core.autocrlf", "false"],
            &["add", "."],
            &["commit", "-q", "-m", "inner"],
        ] {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&folder)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::fs::write(&file, "three\n").unwrap();
        main.update(cx, |app, _, cx| app.refresh_git_diff_panel(cx));
        cx.run_until_parked();

        assert_eq!(
            changes_shown(cx, main),
            Some(vec!["src/main.rs".to_string()])
        );
        let opened = main.update(cx, |app, _, _| {
            app.changes_file(GitSource::Project(fx.pid), "src/main.rs")
                .map(|(_, path)| path)
        });
        assert_eq!(
            opened
                .as_ref()
                .and_then(|path| std::fs::canonicalize(path).ok()),
            std::fs::canonicalize(&file).ok(),
            "Open file resolved against stale outer prefix: {opened:?}"
        );
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn worktree_lists_read_for_one_project_dont_land_in_the_next() {
    with_app(|cx, main, fx| {
        fx.a.git(&["branch", "only-in-a"]);
        let b = project_on_b(cx, main, fx);
        main.update(cx, |app, window, cx| {
            for (pid, repo) in [(fx.pid, &fx.a), (b, &fx.b)] {
                app.workspace.add_worktree(muxel_core::Worktree {
                    id: Uuid::new_v4(),
                    project_id: pid,
                    name: "fixture".into(),
                    path: repo.path().to_path_buf(),
                    branch: "main".into(),
                    color: 0,
                    detached: false,
                    base: None,
                });
            }
            // A's worktrees and branches are still being read when B is
            // chosen.
            app.refresh_git_diff_worktrees(cx);
            app.select_project(b, window, cx);
        });
        cx.run_until_parked();
        main.update(cx, |app, _, _| {
            assert!(
                app.git_diff_branches.is_empty(),
                "A's branches landed in B's Merge into menu: {:?}",
                app.git_diff_branches
            );
            assert!(app.git_diff_worktree_files.is_empty());
        });
    });
}

/// The Worktrees tab's "Merge into…" offers the branches read for the project
/// it shows: until B's own read lands, B offers none of A's.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn switching_projects_stops_offering_the_last_ones_branches() {
    with_app(|cx, main, fx| {
        fx.a.git(&["branch", "only-in-a"]);
        let b = project_on_b(cx, main, fx);
        main.update(cx, |app, _, cx| {
            for (pid, repo) in [(fx.pid, &fx.a), (b, &fx.b)] {
                app.workspace.add_worktree(muxel_core::Worktree {
                    id: Uuid::new_v4(),
                    project_id: pid,
                    name: "fixture".into(),
                    path: repo.path().to_path_buf(),
                    branch: "main".into(),
                    color: 0,
                    detached: false,
                    base: None,
                });
            }
            app.refresh_git_diff_worktrees(cx);
        });
        cx.run_until_parked();
        let offered = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, _| app.shown_git_diff_branches().to_vec())
        };
        assert!(
            offered(cx).iter().any(|branch| branch == "only-in-a"),
            "A's read offers its branches: {:?}",
            offered(cx)
        );
        main.update(cx, |app, window, cx| app.select_project(b, window, cx));
        assert_eq!(offered(cx), Vec::<String>::new(), "B offers A's branches");
    });
}

/// A remote project's Changes are read in its folder on the host, so they go
/// when that folder changes, and stay when only its local label does.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_remote_projects_changes_follow_its_folder_on_the_host() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, _, _| {
            app.workspace.project_mut(fx.pid).unwrap().remote = Some(muxel_core::RemoteRef {
                host_id: Uuid::new_v4(),
                remote_root: "/srv/one".into(),
            });
            let remote_root = |app: &mut MuxelApp, root: &str| {
                let project = app.workspace.project_mut(fx.pid).unwrap();
                project.remote.as_mut().unwrap().remote_root = root.into();
            };
            // As a read for the project landing.
            app.git_diff_files = Some(Vec::new());
            app.git_diff_files_from = app.changes_source();
            assert!(app.shown_git_diff_files().is_some());
            remote_root(app, "/srv/two");
            assert!(
                app.shown_git_diff_files().is_none(),
                "the old folder's changes still show"
            );
            remote_root(app, "/srv/one");
            app.workspace.project_mut(fx.pid).unwrap().root_path = fx.b.path().to_path_buf();
            assert!(
                app.shown_git_diff_files().is_some(),
                "a new label hid the changes of a folder that didn't move"
            );
        });
    });
}

/// A Changes row's Open file opens the listed file where git listed it: on
/// the host for a remote project, whatever its local label, with the host's
/// `/` between the folder and the path.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_remote_projects_changed_file_opens_on_the_host() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, _, _| {
            let project = app.workspace.project_mut(fx.pid).unwrap();
            project.remote = Some(muxel_core::RemoteRef {
                host_id: Uuid::new_v4(),
                remote_root: "/srv/app".into(),
            });
            app.git_diff_files_from = app.changes_source();
            app.git_diff_files_place = Some(crate::integrations::RepoPlace {
                top: "/srv/app".into(),
                prefix: String::new(),
            });
            let opened = |app: &MuxelApp| {
                app.changes_file(GitSource::Project(fx.pid), "src/main.rs")
                    .map(|(pid, path)| (pid, path.to_string_lossy().into_owned()))
            };
            let on_the_host = Some((fx.pid, "/srv/app/src/main.rs".to_string()));
            // As created, the label is the host's folder.
            app.workspace.project_mut(fx.pid).unwrap().root_path = PathBuf::from("/srv/app");
            assert_eq!(opened(app), on_the_host);
            app.workspace.project_mut(fx.pid).unwrap().root_path = fx.b.path().to_path_buf();
            assert_eq!(opened(app), on_the_host, "it opened the label's folder");
        });
    });
}

/// When a Changes list is shown without a known repository place (for example,
/// `git_place` failed during a refresh), Open file must decline to guess a
/// path from the project folder rather than opening a wrong location.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn changes_file_returns_none_when_place_is_unknown() {
    with_app(|cx, main, fx| {
        let repo = fx.a.path();
        fx.a.commit(&[("app/src/main.rs", "one\n")], "layout");
        let folder = repo.join("app");
        std::fs::write(folder.join("src").join("main.rs"), "two\n").unwrap();
        main.update(cx, |app, _, cx| {
            app.workspace.project_mut(fx.pid).unwrap().root_path = folder.clone();
            app.refresh_git_diff_panel(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            changes_shown(cx, main),
            Some(vec!["app/src/main.rs".to_string()])
        );

        let opened = main.update(cx, |app, _, _| {
            app.git_diff_files_place = None;
            assert!(app.shown_git_diff_files().is_some());
            app.changes_file(GitSource::Project(fx.pid), "app/src/main.rs")
        });
        assert_eq!(
            opened, None,
            "Open file guessed a path without a known place"
        );
    });
}

/// A muxel worktree of A on its own branch, made from `main` and registered
/// with `base`, holding one commit `main` doesn't have. Removed on drop, if the
/// test left it there.
pub(super) struct WorktreeOfA {
    pub(super) path: PathBuf,
    pub(super) wid: Uuid,
    repo: PathBuf,
}

impl Drop for WorktreeOfA {
    fn drop(&mut self) {
        let path = self.path.to_string_lossy().into_owned();
        if self.path.exists() {
            crate::test_support::git_out(&self.repo, &["worktree", "remove", "--force", &path]);
        }
    }
}

pub(super) fn worktree_of_a(
    cx: &mut TestAppContext,
    main: &Main,
    fx: &Fixture,
    base: Option<&str>,
) -> WorktreeOfA {
    let path = crate::test_support::short_temp_path();
    let shown = path.to_string_lossy().into_owned();
    fx.a.git(&["worktree", "add", "-q", "-b", "muxel/wt", &shown]);
    let worktree = WorktreeOfA {
        path: path.clone(),
        wid: Uuid::new_v4(),
        repo: fx.a.path().to_path_buf(),
    };
    std::fs::write(path.join("notes.txt"), "first\nsecond\n").unwrap();
    crate::test_support::git_out(&path, &["commit", "-q", "-am", "worktree work"]);
    let (wid, pid, base) = (worktree.wid, fx.pid, base.map(str::to_string));
    main.update(cx, |app, _, _| {
        app.workspace.add_worktree(muxel_core::Worktree {
            id: wid,
            project_id: pid,
            name: "fixture".into(),
            path,
            branch: "muxel/wt".into(),
            color: 0,
            detached: false,
            base,
        });
    });
    worktree
}

fn open_diff_at(cx: &mut TestAppContext, main: &Main, fx: &Fixture, dir: PathBuf) -> Uuid {
    let iid = main.update(cx, |app, window, cx| {
        let origin = ResourceOrigin::Chrome {
            near: app.active_instance,
        };
        app.open_diff_for_dir(fx.pid, dir, origin, window, cx);
        app.active_instance.expect("the new diff pane is focused")
    });
    cx.run_until_parked();
    iid
}

/// A worktree's diff pane compares it with the branch it came from, so the
/// worktree's commits show, not only what it hasn't committed. One made
/// before muxel recorded its base compares with the project's branch.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_worktree_diff_pane_shows_its_commits_against_its_base() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let iid = open_diff_at(cx, main, fx, wt.path.clone());
        tick(cx);
        let text = diff_text(cx, main, iid);
        assert!(text.contains("compared with main"), "{text}");
        assert!(text.contains("+second"), "{text}");

        // Made before bases were recorded: the project's branch stands in.
        let wid = wt.wid;
        main.update(cx, |app, _, cx| {
            app.workspace.worktree_mut(wid).unwrap().base = None;
            app.project_branches.insert(fx.pid, Some("main".into()));
            app.request_diff(iid, cx);
        });
        tick(cx);
        let text = diff_text(cx, main, iid);
        assert!(text.contains("compared with main"), "{text}");
        assert!(text.contains("+second"), "{text}");

        // With neither, it's HEAD's diff, as for any folder.
        main.update(cx, |app, _, cx| {
            app.project_branches.insert(fx.pid, None);
            app.request_diff(iid, cx);
        });
        tick(cx);
        let text = diff_text(cx, main, iid);
        assert!(!text.contains("+second"), "{text}");
    });
}

/// Merging a worktree into its base moves only the base's ref, and the
/// watched pane follows it: nothing is left to show.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn merging_a_worktree_into_its_base_refreshes_its_diff() {
    with_app(|cx, main, fx| {
        let backend = watch_with(cx, main);
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let iid = open_diff_at(cx, main, fx, wt.path.clone());
        assert!(watched(cx, main, iid), "the pane watches its worktree");
        wait(cx, 2 * MIN_GAP);
        assert!(diff_text(cx, main, iid).contains("+second"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        // The ref as the plan names it: a linked worktree finds the common
        // git directory from the path git wrote into its `.git` file, which
        // on Windows is the long form of the temp directory's short name.
        let plan = crate::integrations::diff_plan(&wt.path, Some("main")).expect("a work tree");
        let base_ref = std::path::Path::new("refs").join("heads").join("main");
        let main_ref = plan
            .refs
            .iter()
            .find(|file| file.ends_with(&base_ref))
            .expect("the plan watches the base branch")
            .clone();
        send(
            &backend,
            notify::EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &[main_ref.with_file_name("main.lock"), main_ref],
        );
        wait(cx, SOON);
        let text = diff_text(cx, main, iid);
        assert!(!text.contains("+second"), "{text}");
    });
}

/// The Worktrees tab lists what a worktree committed since its base beside
/// what it hasn't committed, and a committed file's diff window shows its
/// commits. One made before bases were recorded compares with the project's
/// branch; with neither, only its uncommitted files show.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn the_worktrees_tab_lists_a_worktrees_commits() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let wid = wt.wid;
        std::fs::write(wt.path.join("notes.txt"), "first\nsecond\nthird\n").unwrap();
        let read = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, cx| app.refresh_git_diff_worktrees(cx));
            cx.run_until_parked();
            main.update(cx, |app, _, _| {
                app.git_diff_worktree_files
                    .get(&wid)
                    .cloned()
                    .expect("the worktree's lists were read")
            })
        };
        let listed = |list: &[crate::integrations::GitChange]| {
            list.iter()
                .map(|change| format!("{}{}", change.status, change.path))
                .collect::<Vec<_>>()
        };

        let changes = read(cx);
        assert_eq!(changes.base.as_deref(), Some("main"));
        assert_eq!(listed(&changes.committed), ["M notes.txt"]);
        assert_eq!(listed(&changes.uncommitted), [" Mnotes.txt"]);
        assert_eq!(changes.file_count(), 1, "a file in both lists counts once");

        // Its committed diff is the commit, without the edit on top, in a
        // window of its own beside the uncommitted one.
        let committed = GitSource::WorktreeCommits(wid);
        let window_text = |cx: &mut TestAppContext, src: GitSource| {
            let window = click_changed_file(cx, main, src, "notes.txt");
            file_diff_text(cx, window)
        };
        let text = window_text(cx, committed);
        assert!(
            text.contains("+second") && !text.contains("+third"),
            "{text}"
        );
        let text = window_text(cx, GitSource::Worktree(wid));
        assert!(
            text.contains("+third") && !text.contains("+second"),
            "{text}"
        );

        main.update(cx, |app, _, _| {
            app.workspace.worktree_mut(wid).unwrap().base = None;
            app.project_branches.insert(fx.pid, Some("main".into()));
        });
        assert_eq!(listed(&read(cx).committed), ["M notes.txt"]);

        main.update(cx, |app, _, _| {
            app.project_branches.insert(fx.pid, None);
        });
        let changes = read(cx);
        assert_eq!(changes.base, None);
        assert!(changes.committed.is_empty(), "{:?}", changes.committed);
        assert_eq!(listed(&changes.uncommitted), [" Mnotes.txt"]);
    });
}

// A changed file's own diff window.

/// As a click on `path`'s row does: its diff window, opened or brought forward.
fn click_changed_file(
    cx: &mut TestAppContext,
    main: &Main,
    src: GitSource,
    path: &str,
) -> WindowHandle<Root> {
    main.update(cx, |app, _, cx| {
        app.open_file_diff_window(src, path.into(), cx)
    });
    // Stop as soon as the window exists. Draining the scheduler here would
    // also let the background git read finish before we can close the window.
    let key = (src, path.to_string());
    loop {
        if let Some(window) = main.update(cx, |app, _, _| app.diff_file_windows.get(&key).copied())
        {
            return window;
        }
        assert!(cx.executor().tick(), "the diff window never opened");
    }
}

/// What a diff window holds once git has answered.
fn file_diff_text(cx: &mut TestAppContext, window: WindowHandle<Root>) -> String {
    cx.run_until_parked();
    window
        .update(cx, |root, _, cx| {
            let view = root.view().clone().downcast::<super::FileDiffView>();
            view.expect("a file diff").read(cx).unified_src.to_string()
        })
        .unwrap()
}

/// Whether `window` draws the element marked `selector`.
pub(super) fn draws(
    cx: &TestAppContext,
    window: impl Into<AnyWindowHandle>,
    selector: &'static str,
) -> bool {
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    visual.debug_bounds(selector).is_some()
}

/// Every git command that compares files fails in `repo` from here on.
fn break_index(repo: &TestRepo) {
    std::fs::write(repo.path().join(".git").join("index"), "not an index").unwrap();
}

/// A diff with no lines to lay out is still a change, or a failure.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_diff_window_shows_what_git_said_when_there_are_no_lines() {
    with_app(|cx, main, fx| {
        let src = GitSource::Project(fx.pid);
        fx.a.commit(&[("logo.png", "\0one")], "a binary file");
        std::fs::write(fx.a.path().join("logo.png"), "\0two").unwrap();
        let window = click_changed_file(cx, main, src, "logo.png");
        let text = file_diff_text(cx, window);
        assert!(text.contains("Binary files"), "{text}");
        assert!(draws(cx, window, "file-diff-text"), "it isn't shown");

        break_index(&fx.a);
        let window = click_changed_file(cx, main, src, "notes.txt");
        let text = file_diff_text(cx, window);
        assert!(text.contains("Git couldn't read this diff."), "{text}");
        assert!(draws(cx, window, "file-diff-text"), "it isn't shown");
    });
}

/// A code block ends at the first line that is a fence as long as its own. A
/// Markdown file has such lines, and a diff only puts a space before them.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_markdown_files_diff_stays_in_one_code_block() {
    with_app(|cx, main, fx| {
        let guide = |end: &str| format!("# Use\n\n```sh\nrun\n```\n\n{end}\n");
        fx.a.commit(&[("guide.md", &guide("The end"))], "a guide");
        std::fs::write(fx.a.path().join("guide.md"), guide("The new end")).unwrap();
        let src = GitSource::Project(fx.pid);
        let window = click_changed_file(cx, main, src, "guide.md");
        let text = file_diff_text(cx, window);
        let (fence, diff) = text.split_once("diff\n").unwrap();
        let diff = diff.strip_suffix(fence).unwrap();
        assert!(diff.contains("\n ```\n"), "no fence in the diff:\n{diff}");
        assert!(
            !diff.lines().any(|line| line.trim().starts_with(fence)),
            "the file's fence ends the block:\n{text}"
        );
    });
}

/// A slow git, or a host that doesn't answer, can't hold up the app.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_diff_window_opens_before_git_answers() {
    with_app(|cx, main, fx| {
        add_line(&fx.a);
        let src = GitSource::Project(fx.pid);
        let launches = git_launches();
        let window = click_changed_file(cx, main, src, "notes.txt");
        assert_eq!(git_launches(), launches, "the window waited for git");
        let open = cx.windows().len();
        let again = click_changed_file(cx, main, src, "notes.txt");
        assert_eq!(again.window_id(), window.window_id());
        assert_eq!(cx.windows().len(), open, "a second click opened another");

        // Closed before git answered, and opened again.
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        let window = click_changed_file(cx, main, src, "notes.txt");
        let text = file_diff_text(cx, window);
        assert!(text.contains("+second"), "{text}");
    });
}

// The Commit dialog.

/// As the project menu's **Commit…** does.
fn open_commit(cx: &mut TestAppContext, main: &Main, fx: &Fixture) {
    main.update(cx, |app, window, cx| {
        app.open_git_modal(fx.pid, GitModalKind::Commit, window, cx)
    });
}

/// The files the open Commit dialog lists, and whether each is checked, or
/// `None` with no dialog open.
fn commit_files(cx: &mut TestAppContext, main: &Main) -> Option<Vec<(String, bool)>> {
    main.update(cx, |app, _, _| {
        let modal = app.git_modal.as_ref()?;
        let files = modal.files.iter().map(|file| file.path.clone());
        Some(files.zip(modal.selected.iter().copied()).collect())
    })
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn the_commit_dialog_opens_before_git_answers() {
    with_app(|cx, main, fx| {
        add_line(&fx.a);
        let launches = git_launches();
        open_commit(cx, main, fx);
        assert_eq!(git_launches(), launches, "the dialog waited for git");
        assert_eq!(commit_files(cx, main), Some(Vec::new()));
        cx.run_until_parked();
        assert_eq!(
            commit_files(cx, main),
            Some(vec![("notes.txt".to_string(), true)])
        );

        // Closed before git answered: the list has no dialog to land in.
        main.update(cx, |app, _, cx| app.close_git_modal(cx));
        open_commit(cx, main, fx);
        main.update(cx, |app, _, cx| app.close_git_modal(cx));
        cx.run_until_parked();
        assert_eq!(commit_files(cx, main), None);
    });
}

/// A project git can't read isn't one with nothing to commit.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_failed_git_status_doesnt_look_like_a_clean_project() {
    with_app(|cx, main, fx| {
        add_line(&fx.a);
        break_index(&fx.a);
        open_commit(cx, main, fx);
        cx.run_until_parked();
        assert_eq!(commit_files(cx, main), Some(Vec::new()), "no dialog");
        assert!(draws(cx, main.window, "commit-note"), "it doesn't say why");

        main.update(cx, |app, _, cx| app.refresh_git_diff_panel(cx));
        cx.run_until_parked();
        assert_eq!(changes_shown(cx, main), None, "the panel says it's clean");
    });
}

/// Nor is such a worktree clean, which would ask to delete it as if nothing were
/// in it.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_failed_git_status_doesnt_look_like_a_clean_worktree() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let git_dir = crate::test_support::git_out(&wt.path, &["rev-parse", "--absolute-git-dir"]);
        std::fs::write(Path::new(git_dir.trim()).join("index"), "not an index").unwrap();
        main.update(cx, |app, _, cx| app.refresh_git_diff_worktrees(cx));
        cx.run_until_parked();
        main.update(cx, |app, _, _| {
            let changes = &app.git_diff_worktree_files[&wt.wid];
            assert!(changes.uncommitted.is_empty());
            assert!(changes.error.is_some() && !changes.is_empty());
        });
    });
}

/// What git says is often wider than the Changes panel.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn what_git_said_wraps_in_the_changes_panel() {
    with_app(|cx, main, fx| {
        break_index(&fx.a);
        main.update(cx, |app, _, cx| {
            app.workspace.gitdiff_panel_width = Some(200.0);
            app.project_branches.insert(fx.pid, Some("main".into()));
            app.toggle_git_diff(cx);
        });
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(main.window.into(), cx);
        let note = visual.debug_bounds("changes-note").expect("no note");
        assert!(note.size.width <= gpui::px(200.0), "{note:?}");
    });
}

/// A plain folder isn't a project whose git failed, and a host that can't be
/// reached isn't a folder without a repository.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn only_a_folder_without_a_repository_is_called_one() {
    with_app(|cx, main, fx| {
        let plain = std::env::temp_dir().join(format!("muxel-plain-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&plain).unwrap();
        let error = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, cx| app.refresh_git_diff_panel(cx));
            cx.run_until_parked();
            main.update(cx, |app, _, _| app.shown_git_diff_error())
        };
        main.update(cx, |app, _, _| {
            let pid = app.workspace.add_project(Project::new("plain", &plain));
            app.workspace.active_project = Some(pid);
        });
        assert_eq!(error(cx).as_deref(), Some("Not a git repository."));

        main.update(cx, |app, _, _| app.workspace.active_project = Some(fx.pid));
        break_index(&fx.a);
        let said = error(cx).expect("git's failure is dropped");
        assert_ne!(said.as_ref(), "Not a git repository.");
        let _ = std::fs::remove_dir_all(plain);
    });
}

/// What is typed before the files are listed is kept, and Enter commits nothing.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn a_message_typed_while_the_commit_dialog_loads_is_kept() {
    with_app(|cx, main, fx| {
        // It never lists the files here, as while git is still reading them.
        break_index(&fx.a);
        open_commit(cx, main, fx);
        cx.run_until_parked();
        cx.simulate_input(main.window.into(), "fix the login");
        cx.simulate_keystrokes(main.window.into(), "enter");
        let typed = main.update(cx, |app, _, cx| {
            app.git_action_input.read(cx).value().to_string()
        });
        assert_eq!(typed, "fix the login");
        assert_eq!(commit_files(cx, main), Some(Vec::new()), "it committed");
    });
}
