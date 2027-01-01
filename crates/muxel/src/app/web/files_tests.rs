//! Git and files for a browser, with real repositories.

use super::super::diff_refresh_tests::{Fixture, Main, with_app};
use super::super::{NotifKind, OpenFocus, ResourceOrigin};
use super::feed;
use super::tests::{Said, join, open};
use futures::{FutureExt as _, StreamExt as _};
use gpui::TestAppContext;
use muxel_core::PaneNode;
use muxel_core::worktree::Worktree;
use muxel_web::{
    Answer, Ask, Choice, Command, Contents, DiffOf, FileOf, GitAct, PaneEvent, Repo, Saved, Told,
    UploadTo, WorktreeAct, reply, version,
};
use std::path::Path;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A browser that has the fixture's project open.
pub(super) struct There<'a> {
    pub(super) cx: &'a mut TestAppContext,
    pub(super) main: &'a Main,
    pub(super) fx: &'a Fixture,
    at: Repo,
    pub(super) browser: Uuid,
    pub(super) said: Said,
}

pub(super) fn with_browser(run: impl FnOnce(There)) {
    with_app(|cx, main, fx| {
        let (browser, said) = main.update(cx, |app, _, _| {
            app.main_window = Some(main.window.into());
            join(app)
        });
        let at = Repo::Project(fx.pid);
        run(There {
            cx,
            main,
            fx,
            at,
            browser,
            said,
        });
    });
}

impl There<'_> {
    pub(super) fn try_to(&mut self, command: Command) -> Result<Option<Uuid>, String> {
        let (answer, mut heard) = Answer::pair();
        let browser = self.browser;
        self.main.update(self.cx, |app, _, cx| {
            app.act_for_browser(browser, command, answer, cx)
        });
        self.cx.run_until_parked();
        heard.answer().expect("it was answered")
    }

    pub(super) fn act(&mut self, command: Command) -> Option<Uuid> {
        self.try_to(command).expect("it was done")
    }

    fn git(&mut self, act: GitAct) -> Result<Option<Uuid>, String> {
        let project = self.fx.pid;
        self.try_to(Command::Git { project, act })
    }

    pub(super) fn try_ask(&mut self, ask: Ask) -> Result<Told, String> {
        let (answer, mut told) = reply();
        let browser = Some(self.browser);
        self.main.update(self.cx, |app, _, cx| {
            app.tell_browser(browser, ask, answer, cx)
        });
        self.cx.run_until_parked();
        told.try_recv().expect("it was answered")
    }

    pub(super) fn ask(&mut self, ask: Ask) -> Told {
        self.try_ask(ask).expect("it was told")
    }

    /// Each changed file with git's two characters.
    fn changed(&mut self) -> Vec<String> {
        let at = self.at;
        let Told::Changes(changes) = self.ask(Ask::Changes { at }) else {
            panic!("the changes");
        };
        let files = changes.files.into_iter();
        files.map(|file| file.status + &file.path).collect()
    }

    /// The latest thing in the feed: what came of this browser's doing.
    fn outcome(&mut self) -> (NotifKind, String) {
        let browser = self.browser;
        self.main.update(self.cx, |app, _, _| {
            let latest = app.notifications.last().expect("something was said");
            assert_eq!(latest.browser, Some(browser));
            (latest.kind, format!("{} {}", latest.title, latest.subtitle))
        })
    }

    /// Answer what this browser is asked now, and return the question.
    pub(super) fn answer(&mut self, choice: Choice) -> String {
        let question = self.said.question().expect("it was asked");
        self.act(Command::Answer {
            id: question.id,
            choice,
            stop_asking: false,
            typed: None,
        });
        question.title
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.fx.a.path().join(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.fx.a.path().join(name)).unwrap()
    }

    pub(super) fn upload(&mut self, to: UploadTo, name: &str, bytes: &[u8]) -> Result<(), String> {
        let (answer, mut told) = reply();
        let browser = Some(self.browser);
        self.main.update(self.cx, |app, _, cx| {
            app.take_upload(browser, to, name, bytes.to_vec(), answer, cx)
        });
        self.cx.run_until_parked();
        told.try_recv().expect("it was answered")
    }

    fn save(&mut self, pane: Uuid, text: &str, version: Option<String>) -> Saved {
        let (text, name) = (text.into(), None);
        match self.ask(Ask::Save {
            pane,
            text,
            version,
            name,
        }) {
            Told::Save(saved) => saved,
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_browser_stages_and_commits_what_it_chose() {
    with_browser(|mut there| {
        let at = there.at;
        there.write("notes.txt", "first\nsecond\n");
        there.write("new.txt", "new\n");
        assert_eq!(there.changed(), [" Mnotes.txt", "??new.txt"]);

        let path = String::from("new.txt");
        there.act(Command::Stage {
            at,
            path: path.clone(),
        });
        assert_eq!(there.changed(), ["A new.txt", " Mnotes.txt"]);
        there.act(Command::Unstage {
            at,
            path: path.clone(),
        });
        assert_eq!(there.changed(), [" Mnotes.txt", "??new.txt"]);

        let commit = |message: &str, paths| GitAct::Commit {
            message: message.into(),
            paths,
        };
        assert!(there.git(commit(" \n", None)).is_err());
        there.git(commit("only new", Some(vec![path]))).unwrap();
        assert_eq!(there.outcome().0, NotifKind::Success);
        assert_eq!(there.changed(), [" Mnotes.txt"]);
        there.git(commit("the rest", None)).unwrap();
        assert!(there.changed().is_empty());
        let log = there.fx.a.git(&["log", "--format=%s"]);
        assert_eq!(log, "the rest\nonly new\nseed");

        // Nobody to push to: done with the command, and the feed says how it went.
        there.git(GitAct::Push).unwrap();
        let (kind, why) = there.outcome();
        assert_eq!(kind, NotifKind::Error, "{why}");
    });
}

#[test]
fn a_browser_sees_diffs_and_what_git_says() {
    with_browser(|mut there| {
        let (at, project) = (there.at, there.fx.pid);
        there.write("notes.txt", "first\nsecond\n");
        let path = String::from("notes.txt");
        let of = DiffOf::File { at, path };
        let Told::Diff(diff) = there.ask(Ask::Diff { of }) else {
            panic!("a diff");
        };
        assert!(diff.text.contains("\n+second"), "{}", diff.text);

        let pane = there.act(Command::OpenDiff { at, beside: None });
        let of = DiffOf::Pane {
            pane: pane.expect("a pane"),
        };
        let Told::Diff(whole) = there.ask(Ask::Diff { of }) else {
            panic!("a diff");
        };
        assert!(whole.text.contains("\n+second"), "{}", whole.text);
        // Once more goes to the pane that is there.
        assert_eq!(there.act(Command::OpenDiff { at, beside: None }), pane);

        let mut git = |line: &str| {
            there.try_ask(Ask::GitCommand {
                project,
                line: line.into(),
            })
        };
        let Ok(Told::GitCommand(said)) = git("log --format=%s") else {
            panic!("it ran");
        };
        assert_eq!((said.code, said.output.trim()), (Some(0), "seed"));
        let Ok(Told::GitCommand(said)) = git("no-such-command") else {
            panic!("it ran");
        };
        assert_ne!(said.code, Some(0));
        assert!(git("log 'open").is_err());
    });
}

#[test]
fn a_browser_is_asked_before_changes_go() {
    with_browser(|mut there| {
        let at = there.at;
        there.write("notes.txt", "mine\n");
        let Told::Changes(changes) = there.ask(Ask::Changes { at }) else {
            panic!("the changes");
        };
        let discard = |listed_in| Command::DiscardFile {
            at,
            path: "notes.txt".into(),
            listed_in,
        };
        there.act(discard(changes.listed_in.clone()));
        let asked = there
            .main
            .update(there.cx, |app, _, _| app.confirm.is_some());
        assert!(!asked, "the desktop isn't");
        assert_eq!(there.answer(Choice::Cancel), "Discard changes?");
        assert_eq!(there.read("notes.txt"), "mine\n");

        // Without knowing where the list was read, nothing is touched.
        there.act(discard(None));
        there.answer(Choice::Confirm);
        assert_eq!(there.outcome().0, NotifKind::Error);
        assert_eq!(there.read("notes.txt"), "mine\n");

        there.act(discard(changes.listed_in));
        there.answer(Choice::Confirm);
        assert_eq!(there.read("notes.txt"), "first\n");
    });
}

#[test]
fn a_browser_can_inspect_but_not_change_a_worktree_during_its_commit() {
    with_browser(|there| {
        let wt = super::super::diff_refresh_tests::worktree_of_a(
            there.cx,
            there.main,
            there.fx,
            Some("main"),
        );
        let wid = wt.wid;
        let at = Repo::Worktree(wid);
        let browser = there.browser;
        std::fs::write(wt.path.join("draft.txt"), "chosen").unwrap();
        there.main.update(there.cx, |app, window, cx| {
            app.review_worktree(wid, cx);
            app.dispose_worktree_commit(cx);
            // Stay in this window update so the commit cannot yet report back.
            for stage in [true, false] {
                let (answer, mut heard) = Answer::pair();
                app.answering(browser, answer, cx, |app, cx| {
                    app.web_stage(at, "draft.txt".into(), stage, window, cx)
                });
                let why = heard.answer().expect("refused immediately").unwrap_err();
                assert!(why.contains("muxel is committing"));
            }
            for act in [
                WorktreeAct::DiscardChanges,
                WorktreeAct::Discard,
                WorktreeAct::Delete,
                WorktreeAct::MergeInto {
                    branch: "main".into(),
                },
                WorktreeAct::Push,
            ] {
                let (answer, mut heard) = Answer::pair();
                app.answering(browser, answer, cx, |app, cx| {
                    app.web_worktree_act(wid, act, window, cx)
                });
                let why = heard.answer().expect("refused immediately").unwrap_err();
                assert!(why.contains("muxel is committing"));
            }
            assert!(app.web_look_at_git(Ask::Changes { at }).unwrap().is_ok());
            // Opening a PR only reads. Creating one pushes the branch.
            for new in [false, true] {
                let ask = Ask::PullRequest { worktree: wid, new };
                assert_eq!(app.web_look_at_git(ask).unwrap().is_err(), new);
            }
        });
        there.cx.run_until_parked();
    });
}

#[test]
fn a_browser_merges_and_deletes_a_worktree() {
    with_browser(|mut there| {
        let folder = there.fx.a.path().with_extension("wt");
        let shown = folder.to_string_lossy().into_owned();
        let repo = &there.fx.a;
        repo.git(&["worktree", "add", "-q", "-b", "muxel/quiet", &shown]);
        std::fs::write(folder.join("done.txt"), "done\n").unwrap();
        repo.git(&["-C", &shown, "add", "-A"]);
        repo.git(&["-C", &shown, "commit", "-q", "-m", "done"]);
        std::fs::write(folder.join("open.txt"), "open\n").unwrap();
        let worktree = Worktree {
            id: Uuid::new_v4(),
            project_id: there.fx.pid,
            name: "quiet-otter".into(),
            path: folder.clone(),
            branch: "muxel/quiet".into(),
            color: 0,
            detached: true,
            base: Some("main".into()),
        };
        let wid = worktree.id;
        there
            .main
            .update(there.cx, |app, _, _| app.workspace.worktrees.push(worktree));

        let project = there.fx.pid;
        let Told::Worktrees(told) = there.ask(Ask::Worktrees { project }) else {
            panic!("the worktrees");
        };
        let [one] = &told.worktrees[..] else {
            panic!("one worktree");
        };
        assert_eq!(one.committed[0].path, "done.txt");
        assert_eq!(one.uncommitted[0].path, "open.txt");
        assert!(!one.used);

        let branch = String::from("main");
        let act = WorktreeAct::MergeInto { branch };
        there.act(Command::ForWorktree { worktree: wid, act });
        assert_eq!(there.read("done.txt"), "done\n");

        let act = WorktreeAct::Delete;
        there.act(Command::ForWorktree { worktree: wid, act });
        there.answer(Choice::Confirm);
        assert!(!folder.exists());
        let left = there
            .main
            .update(there.cx, |app, _, _| app.workspace.worktree(wid).is_some());
        assert!(!left);
        let act = WorktreeAct::Push;
        let gone = there.try_to(Command::ForWorktree { worktree: wid, act });
        assert_eq!(gone.unwrap_err(), "That worktree is gone");
    });
}

#[test]
fn a_file_is_saved_only_over_the_text_it_was_made_from() {
    with_browser(|mut there| {
        let at = there.at;
        let before = there.main.update(there.cx, |app, _, _| app.active_instance);
        let open = Command::OpenFile {
            at,
            path: "notes.txt".into(),
            beside: None,
        };
        let pane = there.act(open).expect("a pane");
        let now = there.main.update(there.cx, |app, _, _| app.active_instance);
        assert_eq!(now, before, "the desktop stays where it is");
        let Told::Open(opened) = there.ask(Ask::Open { pane }) else {
            panic!("a file");
        };
        assert_eq!(opened.text.as_deref(), Some("first\n"));
        assert_eq!(opened.version, Some(version("first\n")));

        let saved = there.save(pane, "there\n", opened.version.clone());
        assert_eq!((saved.version, saved.theirs), (version("there\n"), None));
        assert_eq!(there.read("notes.txt"), "there\n");
        let editor = there.main.update(there.cx, |app, _, cx| {
            let editor = app.open_editor_view(pane).unwrap();
            editor.read(cx).clean_text().to_string()
        });
        assert_eq!(editor, "there\n", "the desktop has it too");

        // An agent was faster.
        there.write("notes.txt", "agent\n");
        let refused = there.save(pane, "mine\n", Some(version("there\n")));
        assert_eq!(refused.theirs.as_deref(), Some("agent\n"));
        assert_eq!(there.read("notes.txt"), "agent\n");
        // Having seen that, it is meant.
        there.save(pane, "mine\n", Some(refused.version));
        assert_eq!(there.read("notes.txt"), "mine\n");

        // Gone meanwhile: it is written again.
        std::fs::remove_file(there.fx.a.path().join("notes.txt")).unwrap();
        there.save(pane, "back\n", Some(version("mine\n")));
        assert_eq!(there.read("notes.txt"), "back\n");
    });
}

#[test]
fn an_untitled_file_gets_its_name_there() {
    with_browser(|mut there| {
        let pid = there.fx.pid;
        let pane = there.main.update(there.cx, |app, window, cx| {
            let origin = ResourceOrigin::Chrome { near: None };
            app.open_editor_at(pid, None, origin, OpenFocus::Background, window, cx)
        });
        let pane = pane.expect("a pane");
        let save = |name: &str| Ask::Save {
            pane,
            text: "typed\n".into(),
            version: None,
            name: Some(name.into()),
        };
        for taken in ["notes.txt", "../out.txt", ""] {
            assert!(there.try_ask(save(taken)).is_err(), "{taken}");
        }
        assert_eq!(there.read("notes.txt"), "first\n");
        there.ask(save("docs/typed.md"));
        assert_eq!(there.read("docs/typed.md"), "typed\n");
        let title = there.main.update(there.cx, |app, _, _| {
            app.workspace.instance(pane).unwrap().title.clone()
        });
        assert_eq!(title, "typed.md");
    });
}

#[test]
fn what_a_browser_makes_or_uploads_replaces_nothing() {
    with_browser(|mut there| {
        let project = there.fx.pid;
        let new = |path: &str| Command::NewItem {
            project,
            folder: String::new(),
            path: path.into(),
            is_folder: false,
        };
        let pane = there.act(new("docs/a.md"));
        assert!(pane.is_some(), "it opens");
        there.write("docs/a.md", "kept\n");
        there.act(new("docs/a.md"));
        assert_eq!(there.outcome().0, NotifKind::Error);
        assert!(there.try_to(new("../a.md")).is_err());

        let docs = || UploadTo::Folder {
            project,
            folder: "docs".into(),
        };
        there.upload(docs(), "b.bin", &[0, 255]).unwrap();
        let bytes = std::fs::read(there.fx.a.path().join("docs/b.bin")).unwrap();
        assert_eq!(bytes, [0, 255]);
        assert!(there.upload(docs(), "a.md", b"mine").is_err());
        assert_eq!(there.read("docs/a.md"), "kept\n");

        there.act(Command::RenameFile {
            project,
            path: "docs/a.md".into(),
            to: "c.md".into(),
        });
        assert_eq!(there.read("docs/c.md"), "kept\n");
        there.act(Command::AddToGit {
            project,
            path: "docs".into(),
        });
        assert_eq!(there.changed(), ["A docs/b.bin", "A docs/c.md"]);

        let (answer, mut told) = reply();
        let file = FileOf::Path {
            at: there.at,
            path: "docs/b.bin".into(),
        };
        there.main.update(there.cx, |app, _, cx| {
            app.read_for_browser(file, answer, cx)
        });
        there.cx.run_until_parked();
        let Ok(Ok(Contents::Here(path))) = told.try_recv() else {
            panic!("it is here");
        };
        assert!(path.ends_with("docs/b.bin"));
    });
}

#[test]
fn a_projects_files_are_listed_and_searched() {
    with_browser(|mut there| {
        let project = there.fx.pid;
        there
            .fx
            .a
            .commit(&[("src/main.rs", "fn main() {}\n")], "code");
        std::fs::create_dir(there.fx.a.path().join("empty")).unwrap();
        let Told::Files(files) = there.ask(Ask::Files { project }) else {
            panic!("the files");
        };
        assert!(files.files.contains(&"src/main.rs".into()), "{files:?}");
        assert!(files.folders.contains(&"empty".into()), "{files:?}");
        let text = String::from("FN MAIN");
        let Told::Find(found) = there.ask(Ask::Find { project, text }) else {
            panic!("lines");
        };
        let [hit] = &found.hits[..] else {
            panic!("one line: {found:?}");
        };
        assert_eq!((hit.path.as_str(), hit.line), ("src/main.rs", 1));
        assert!(!found.more);
    });
}

#[test]
fn what_is_pasted_there_reaches_the_agent_as_a_path() {
    with_browser(|mut there| {
        let pid = there.fx.pid;
        let (pane, session) = there.main.update(there.cx, |app, window, cx| {
            let (pane, session) = open(app, pid, window, cx);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(pane));
            (pane, session)
        });
        let mut feed = feed(session.attach_viewer(100));
        there
            .upload(UploadTo::Pane(pane), "image.png", b"a picture")
            .unwrap();
        let folder = muxel_store::data_dir().unwrap().join("pasted");
        let kept: Vec<_> = std::fs::read_dir(&folder).unwrap().flatten().collect();
        let [file] = &kept[..] else {
            panic!("one file");
        };
        assert_eq!(std::fs::read(file.path()).unwrap(), b"a picture");
        assert!(file.path().extension().is_some_and(|end| end == "png"));
        let name = file.file_name().into_string().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut seen = String::new();
        while !seen.contains(&name) {
            assert!(Instant::now() < deadline, "saw only {seen:?}");
            there
                .cx
                .executor()
                .advance_clock(Duration::from_millis(300));
            there.cx.run_until_parked();
            match feed.next().now_or_never() {
                Some(Some(PaneEvent::Screen { bytes, .. })) => {
                    seen = String::from_utf8_lossy(&bytes).into_owned();
                }
                Some(Some(PaneEvent::Output(bytes))) => seen += &String::from_utf8_lossy(&bytes),
                Some(None) => panic!("it ended after {seen:?}"),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }

        let nowhere = UploadTo::Pane(Uuid::new_v4());
        assert!(there.upload(nowhere, "image.png", b"x").is_err());
        assert!(Path::new(&folder).exists());
    });
}
