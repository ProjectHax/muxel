//! An issue number typed in the Ctrl+P palette offers that issue's page, on
//! the GitHub repository of the active session's folder, the same step that
//! makes `#12` in terminal output a link.

use super::{MuxelApp, Project, SearchItem};
use crate::theme;
use gpui::{TestAppContext, WindowHandle};
use uuid::Uuid;

fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>)) {
    let root = std::env::temp_dir().join(format!("muxel-issue-palette-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap_or(root);
    let _storage = muxel_store::test_support::set_root(root.clone());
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
    run(&mut cx, window);
    drop(cx);
    let _ = std::fs::remove_dir_all(&root);
}

/// Make the active project one whose folder is a checkout with `config` as
/// its git config.
fn project(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, name: &str, config: &str) {
    window
        .update(cx, |app, _, _| {
            let root = muxel_store::data_dir().unwrap().join(name);
            std::fs::create_dir_all(root.join(".git")).unwrap();
            std::fs::write(root.join(".git/config"), config).unwrap();
            let pid = app.workspace.add_project(Project::new(name, &root));
            app.workspace.active_project = Some(pid);
            app.active_instance = None;
        })
        .unwrap();
}

fn open_the_palette(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    window
        .update(cx, |app, window, cx| app.open_search_palette(window, cx))
        .unwrap();
}

/// The palette's rows for `query`, in order: an issue row as its text and
/// page, an offer to create a file as `create`, anything else as `other`.
fn rows(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, query: &str) -> Vec<String> {
    window
        .update(cx, |app, _, cx| {
            app.update_search_results(query.to_string(), cx);
            app.search_results
                .iter()
                .map(|item| match item {
                    SearchItem::OpenIssue { issue, url } => format!("{issue} {url}"),
                    SearchItem::CreateFile(_) => "create".to_string(),
                    _ => "other".to_string(),
                })
                .collect()
        })
        .unwrap()
}

#[test]
fn non_issue_palette_queries_never_start_git_discovery() {
    with_app(|cx, window| {
        project(
            cx,
            window,
            "shape",
            "[remote \"origin\"]\n url = https://github.com/acme/widgets.git\n",
        );
        for query in ["ordinary", "#", "#fff", "#12 parser", "src/file.rs#L12"] {
            rows(cx, window, query);
        }
        let untouched = window
            .update(cx, |app, _, _| app.issue_repos.is_empty())
            .unwrap();
        assert!(untouched, "non-issue text reached Git discovery");
    });
}

#[test]
fn the_palette_waits_for_background_git_discovery() {
    with_app(|cx, window| {
        project(
            cx,
            window,
            "background",
            "[remote \"origin\"]\n url = https://github.com/acme/widgets.git\n",
        );
        open_the_palette(cx, window);
        let qualified = rows(cx, window, "other/thing#3");
        assert!(
            !qualified.contains(&"create".to_string()),
            "an issue waiting for its repository was offered as a new file"
        );
        let pending = rows(cx, window, "#12");
        assert!(
            !pending.iter().any(|row| row.contains("/issues/")),
            "Git discovery ran synchronously: {pending:?}"
        );
        cx.run_until_parked();
        let ready = window
            .update(cx, |app, _, _| {
                app.search_results.iter().any(|row| {
                    matches!(
                        row,
                        SearchItem::OpenIssue { url, .. }
                            if url == "https://github.com/acme/widgets/issues/12"
                    )
                })
            })
            .unwrap();
        assert!(
            ready,
            "the completed lookup did not refresh the open palette"
        );

        // Finishing an older issue query must not reset the selection in a
        // different query typed while discovery was pending.
        project(
            cx,
            window,
            "obsolete",
            "[remote \"origin\"]\n url = https://github.com/acme/widgets.git\n",
        );
        open_the_palette(cx, window);
        rows(cx, window, "#12");
        assert!(rows(cx, window, "").len() > 1);
        window
            .update(cx, |app, _, _| app.search_selected = 1)
            .unwrap();
        cx.run_until_parked();
        let (query, selected) = window
            .update(cx, |app, _, _| {
                (app.search_query.clone(), app.search_selected)
            })
            .unwrap();
        assert_eq!(query, "");
        assert_eq!(selected, 1, "an obsolete lookup reset the selection");
    });
}

#[test]
fn the_palette_offers_an_issue_for_a_hash_query() {
    with_app(|cx, window| {
        project(
            cx,
            window,
            "widgets",
            "[remote \"origin\"]\n\turl = https://github.com/acme/widgets.git\n",
        );
        rows(cx, window, "#12");
        cx.run_until_parked();
        assert_eq!(
            rows(cx, window, "#12").first().map(String::as_str),
            Some("#12 https://github.com/acme/widgets/issues/12")
        );
        // A repository by name opens there, and isn't offered as a file to
        // create, though it has a slash.
        let named = rows(cx, window, " other/thing#3 ");
        assert_eq!(
            named.first().map(String::as_str),
            Some("other/thing#3 https://github.com/other/thing/issues/3")
        );
        assert!(!named.contains(&"create".to_string()), "{named:?}");
        for query in ["#fff", "#12 parser", "12", "#"] {
            let found = rows(cx, window, query);
            assert!(
                !found.iter().any(|row| row.contains("/issues/")),
                "{query:?}: {found:?}"
            );
        }

        // A folder with no GitHub remote offers no issue.
        project(
            cx,
            window,
            "elsewhere",
            "[remote \"origin\"]\n\turl = https://gitlab.com/acme/widgets.git\n",
        );
        rows(cx, window, "#12");
        cx.run_until_parked();
        let found = rows(cx, window, "#12");
        assert!(
            !found.iter().any(|row| row.contains("/issues/")),
            "{found:?}"
        );
    });
}
