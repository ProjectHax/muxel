//! Pure file-tree model for the file browser: turn a flat (gitignore-aware) list
//! of project file paths into renderable rows — an expandable folder tree, or a
//! flat search result. No GPUI here, so it's unit-testable on its own.

use muxel_core::RemoteOs;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// One renderable row in the file browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Absolute path (a file, or a directory when `is_dir`).
    pub abs_path: PathBuf,
    /// Display label (the final component for the tree; the relative path in search).
    pub name: String,
    /// Nesting depth from the project root (root's children are depth 0).
    pub depth: usize,
    pub is_dir: bool,
    /// For a directory, whether it's currently expanded (its children follow).
    pub expanded: bool,
}

/// Immediate children of `dir` derived from the flat lists: `(name, is_dir, path)`
/// (a name is a directory if it's one of `folders` or some file lies deeper under
/// it), directories first then files, each case-insensitively alphabetical.
///
/// The path is cut from a listed path rather than built with `dir.join(name)`:
/// a remote project lists `/` paths, and on Windows `join` would add a `\` that
/// the remote host reads as part of the file's name.
fn children_of(dir: &Path, files: &[PathBuf], folders: &[PathBuf]) -> Vec<(String, bool, PathBuf)> {
    let mut map: BTreeMap<String, (bool, PathBuf)> = BTreeMap::new();
    let files = files.iter().map(|file| (file, false));
    for (f, is_folder) in files.chain(folders.iter().map(|folder| (folder, true))) {
        let Ok(rel) = f.strip_prefix(dir) else {
            continue;
        };
        let mut comps = rel.components();
        let Some(first) = comps.next() else {
            continue;
        };
        let name = first.as_os_str().to_string_lossy().to_string();
        // More components below → it's a directory.
        let is_dir = is_folder || comps.next().is_some();
        map.entry(name)
            .and_modify(|(d, _)| *d = *d || is_dir)
            .or_insert_with(|| {
                let child = f.ancestors().find(|a| a.parent() == Some(dir));
                (is_dir, child.unwrap_or(f).to_path_buf())
            });
    }
    let mut v: Vec<(String, bool, PathBuf)> = map
        .into_iter()
        .map(|(name, (is_dir, path))| (name, is_dir, path))
        .collect();
    // Directories first (`!is_dir` puts false<true → dirs lead), then name.
    v.sort_by_key(|(name, is_dir, _)| (!*is_dir, name.to_lowercase()));
    v
}

fn emit(
    dir: &Path,
    depth: usize,
    files: &[PathBuf],
    folders: &[PathBuf],
    expanded: &HashSet<PathBuf>,
    out: &mut Vec<Row>,
) {
    for (name, is_dir, abs) in children_of(dir, files, folders) {
        let expand = is_dir && expanded.contains(&abs);
        out.push(Row {
            abs_path: abs.clone(),
            name,
            depth,
            is_dir,
            expanded: expand,
        });
        if expand {
            emit(&abs, depth + 1, files, folders, expanded, out);
        }
    }
}

/// The visible tree rows for the browser: top-down, descending into a directory
/// only when it's in `expanded`. `folders` adds the ones with no file in them.
pub fn visible_rows(
    files: &[PathBuf],
    folders: &[PathBuf],
    root: &Path,
    expanded: &HashSet<PathBuf>,
) -> Vec<Row> {
    let mut out = Vec::new();
    emit(root, 0, files, folders, expanded, &mut out);
    out
}

impl Row {
    /// Whether this is the row from [`insert_draft`]: no listed one lacks a path.
    pub fn is_draft(&self) -> bool {
        self.abs_path.as_os_str().is_empty()
    }
}

/// Add the row where a new item's name is typed, as the first one in `folder`: at
/// the top of the tree when that's the root, which has no row of its own.
pub fn insert_draft(rows: &mut Vec<Row>, folder: &Path, is_dir: bool) {
    let parent = rows.iter().position(|row| row.abs_path == folder);
    let (at, depth) = parent.map_or((0, 0), |i| (i + 1, rows[i].depth + 1));
    let draft = Row {
        abs_path: PathBuf::new(),
        name: String::new(),
        depth,
        is_dir,
        expanded: false,
    };
    rows.insert(at, draft);
}

/// The path of an item typed as `typed` in `folder`: a name, or a path such as
/// `docs/a.md`. `None` when that names nothing below the folder. `host` is what a
/// remote project's host runs, whose rules for a path count there, not this
/// computer's. A remote path keeps its `/`, as in [`children_of`].
pub fn new_item_path(folder: &Path, typed: &str, host: Option<RemoteOs>) -> Option<PathBuf> {
    let windows = host.map_or(cfg!(windows), |os| os == RemoteOs::Windows);
    let separator = |c: char| c == '/' || (windows && c == '\\');
    // `~` is a home folder to whoever types it, not a folder of that name.
    if typed.starts_with(separator) || typed.split(separator).next() == Some("~") {
        return None;
    }
    let names: Vec<&str> = typed
        .split(separator)
        .filter(|name| !matches!(*name, "" | "."))
        .collect();
    // On Windows `a:b` would write into a hidden stream of the file `a`, and `a:`
    // is a drive.
    let refused = |name: &&str| *name == ".." || (windows && name.contains(':'));
    if names.is_empty() || names.iter().any(refused) {
        return None;
    }
    Some(if host.is_some() {
        let folder = folder.to_string_lossy();
        format!("{}/{}", folder.trim_end_matches('/'), names.join("/")).into()
    } else {
        folder.join(names.iter().collect::<PathBuf>())
    })
}

/// Whether two paths of a project are the same file by the rules of `host`, what a
/// remote project's host runs. Windows takes `\` for `/` and ignores case, also
/// when this computer doesn't.
pub fn same_file(a: &Path, b: &Path, host: Option<RemoteOs>) -> bool {
    if host != Some(RemoteOs::Windows) {
        return a == b;
    }
    let names = |path: &Path| {
        let path = path.to_string_lossy().to_lowercase();
        let names = path.split(['/', '\\']).filter(|name| !name.is_empty());
        names.map(String::from).collect::<Vec<_>>()
    };
    names(a) == names(b)
}

/// How loudly a git status wants to be seen, when one row has to stand for many.
/// A conflict outranks everything; then a file git doesn't know about yet;
/// then any ordinary change.
fn rank(xy: &str) -> u8 {
    let (x, y) = (
        xy.chars().next().unwrap_or(' '),
        xy.chars().nth(1).unwrap_or(' '),
    );
    if x == 'U' || y == 'U' || (x == 'D' && y == 'D') || (x == 'A' && y == 'A') {
        3
    } else if x == '?' || y == '?' {
        2
    } else {
        1
    }
}

/// Git status per row — for **folders too**, each inheriting the strongest status
/// among the files beneath it.
///
/// `git status` only ever speaks about files, so without this a collapsed folder
/// gives no hint that something inside it is unadded or modified: you'd have to open
/// every folder to find out. Keyed by absolute path; only paths under `root` count.
pub fn status_index(changes: &[(PathBuf, String)], root: &Path) -> HashMap<PathBuf, String> {
    let mut out: HashMap<PathBuf, String> = HashMap::new();
    for (path, xy) in changes {
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        // The file itself, then every folder up to (but not including) the root.
        let mut at = root.to_path_buf();
        let mut targets = vec![path.clone()];
        for comp in rel.components() {
            at = at.join(comp);
            if at != *path {
                targets.push(at.clone());
            }
        }
        for target in targets {
            out.entry(target)
                .and_modify(|cur| {
                    if rank(xy) > rank(cur) {
                        *cur = xy.clone();
                    }
                })
                .or_insert_with(|| xy.clone());
        }
    }
    out
}

/// Flat search result: files whose path (relative to `root`) contains `query`
/// (case-insensitive). The label is the relative path; capped for snappiness.
pub fn filter(files: &[PathBuf], root: &Path, query: &str) -> Vec<Row> {
    let q = query.to_lowercase();
    let mut out: Vec<Row> = files
        .iter()
        .filter_map(|f| {
            let rel = f
                .strip_prefix(root)
                .unwrap_or(f)
                .to_string_lossy()
                .to_string();
            rel.to_lowercase().contains(&q).then(|| Row {
                abs_path: f.clone(),
                name: rel,
                depth: 0,
                is_dir: false,
                expanded: false,
            })
        })
        .collect();
    out.sort_by_key(|r| r.name.to_lowercase());
    out.truncate(500);
    out
}

#[cfg(test)]
mod tests {
    use super::{RemoteOs, Row, filter, insert_draft, new_item_path, same_file, visible_rows};
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    fn files() -> Vec<PathBuf> {
        [
            "/proj/src/app.rs",
            "/proj/src/editor.rs",
            "/proj/docs/README.md",
            "/proj/FEATURES.md",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }

    fn names(rows: &[Row]) -> Vec<(String, usize, bool)> {
        rows.iter()
            .map(|r| (r.name.clone(), r.depth, r.is_dir))
            .collect()
    }

    #[test]
    fn collapsed_shows_top_level_dirs_first() {
        let rows = visible_rows(&files(), &[], Path::new("/proj"), &HashSet::new());
        assert_eq!(
            names(&rows),
            vec![
                ("docs".into(), 0, true),
                ("src".into(), 0, true),
                ("FEATURES.md".into(), 0, false),
            ]
        );
    }

    #[test]
    fn expanding_a_dir_reveals_its_children() {
        let mut expanded = HashSet::new();
        expanded.insert(PathBuf::from("/proj/src"));
        let rows = visible_rows(&files(), &[], Path::new("/proj"), &expanded);
        assert_eq!(
            names(&rows),
            vec![
                ("docs".into(), 0, true),
                ("src".into(), 0, true),
                ("app.rs".into(), 1, false),
                ("editor.rs".into(), 1, false),
                ("FEATURES.md".into(), 0, false),
            ]
        );
    }

    #[test]
    fn rows_keep_the_separators_of_the_listed_paths() {
        // A remote project's `/` paths on a Windows client, where `Path::join`
        // would turn them into `/proj\src\main.rs`.
        let files = vec![
            PathBuf::from("/proj/src/main.rs"),
            PathBuf::from("/proj/README.md"),
        ];
        let expanded: HashSet<PathBuf> = [PathBuf::from("/proj/src")].into_iter().collect();
        let rows = visible_rows(&files, &[], Path::new("/proj"), &expanded);
        let paths: Vec<&str> = rows.iter().filter_map(|r| r.abs_path.to_str()).collect();
        assert_eq!(paths, ["/proj/src", "/proj/src/main.rs", "/proj/README.md"]);
    }

    #[test]
    fn an_empty_folder_shows_and_a_new_item_is_typed_first_in_its_folder() {
        let folders = ["/proj/src", "/proj/src/new"].map(PathBuf::from);
        let expanded = [PathBuf::from("/proj/src")].into_iter().collect();
        let mut rows = visible_rows(&files(), &folders, Path::new("/proj"), &expanded);
        let shown: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            shown,
            ["docs", "src", "new", "app.rs", "editor.rs", "FEATURES.md"]
        );
        assert!(rows[2].is_dir);
        assert!(!rows.iter().any(Row::is_draft));

        insert_draft(&mut rows, Path::new("/proj/src"), false);
        assert!(rows[2].is_draft() && rows[2].depth == 1 && !rows[2].is_dir);
        insert_draft(&mut rows, Path::new("/proj"), true);
        assert!(rows[0].is_draft() && rows[0].depth == 0 && rows[0].is_dir);
    }

    #[test]
    fn a_new_item_lands_below_the_folder_it_is_typed_in() {
        for host in [None, Some(RemoteOs::Unix), Some(RemoteOs::Windows)] {
            let path = |typed| new_item_path(Path::new("/proj/docs"), typed, host);
            assert_eq!(path("a b.md"), Some(PathBuf::from("/proj/docs/a b.md")));
            assert_eq!(path("x/y/.env"), Some(PathBuf::from("/proj/docs/x/y/.env")));
            assert_eq!(path("./x/a.md"), Some(PathBuf::from("/proj/docs/x/a.md")));
            assert_eq!(path("~a.md"), Some(PathBuf::from("/proj/docs/~a.md")));
            for typed in [
                "",
                ".",
                "..",
                "../a.md",
                "x/../../a.md",
                "/etc/a.md",
                "~",
                "~/a.md",
            ] {
                assert_eq!(path(typed), None, "{typed:?}");
            }
        }
        // Spelled with `/` on a Windows client too.
        let remote = new_item_path(Path::new("/proj/"), "x/a.md", Some(RemoteOs::Unix)).unwrap();
        assert_eq!(remote.to_str(), Some("/proj/x/a.md"));
    }

    #[test]
    fn the_host_decides_whether_two_paths_are_one_file() {
        use RemoteOs::{Unix, Windows};
        for (a, b, host, same) in [
            // As the file browser and a link write it.
            (r"C:\repo/main.rs", "C:/repo/main.rs", Windows, true),
            (
                r"C:\repo\/src/main.rs",
                "c:/Repo/src/Main.rs",
                Windows,
                true,
            ),
            (r"C:\repo/main.rs", "C:/repo/main.c", Windows, false),
            ("/repo/main.rs", "/repo/main.rs", Unix, true),
            ("/repo/main.rs", "/repo/Main.rs", Unix, false),
        ] {
            let found = same_file(Path::new(a), Path::new(b), Some(host));
            assert_eq!(found, same, "{a} and {b}");
        }
    }

    /// The host's rules decide, whatever this computer runs.
    #[test]
    fn a_new_item_on_a_remote_host_is_named_by_the_hosts_rules() {
        let path = |typed, host| {
            let path = new_item_path(Path::new("C:/proj"), typed, Some(host))?;
            Some(path.to_str().unwrap().to_string())
        };
        for typed in [
            r"..\a.md",
            r"x\..\..\a.md",
            r"\etc\a.md",
            r"D:\a.md",
            "a:b",
            r"~\a.md",
        ] {
            assert_eq!(path(typed, RemoteOs::Windows), None, "{typed:?}");
        }
        let nested = path(r"docs\a.md", RemoteOs::Windows);
        assert_eq!(nested.as_deref(), Some("C:/proj/docs/a.md"));
        // Both are ordinary characters in a Unix name.
        for typed in [r"a\b.md", "a:b"] {
            let made = path(typed, RemoteOs::Unix);
            assert_eq!(made, Some(format!("C:/proj/{typed}")));
        }
    }

    #[test]
    fn search_is_flat_and_case_insensitive() {
        let rows = filter(&files(), Path::new("/proj"), "EDITOR");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "src/editor.rs");
        assert!(!rows[0].is_dir);
        assert_eq!(rows[0].abs_path, PathBuf::from("/proj/src/editor.rs"));
    }

    #[test]
    fn empty_query_matches_everything() {
        assert_eq!(filter(&files(), Path::new("/proj"), "").len(), 4);
    }
}

#[cfg(test)]
mod status_tests {
    use super::status_index;
    use std::path::{Path, PathBuf};

    fn changes() -> Vec<(PathBuf, String)> {
        vec![
            (PathBuf::from("/proj/src/new.rs"), "??".to_string()),
            (PathBuf::from("/proj/src/edited.rs"), " M".to_string()),
            (PathBuf::from("/proj/README.md"), "A ".to_string()),
            (PathBuf::from("/elsewhere/other.rs"), "??".to_string()),
        ]
    }

    #[test]
    fn files_carry_their_own_status() {
        let ix = status_index(&changes(), Path::new("/proj"));
        assert_eq!(ix.get(Path::new("/proj/src/new.rs")).unwrap(), "??");
        assert_eq!(ix.get(Path::new("/proj/README.md")).unwrap(), "A ");
    }

    /// The point of the index: a *collapsed* folder still shows that something inside
    /// it needs attention, and shows the loudest thing in there.
    #[test]
    fn a_folder_inherits_the_strongest_status_beneath_it() {
        let ix = status_index(&changes(), Path::new("/proj"));
        assert_eq!(
            ix.get(Path::new("/proj/src")).unwrap(),
            "??",
            "untracked outranks a plain modification"
        );
    }

    #[test]
    fn a_conflict_outranks_everything() {
        let c = vec![
            (PathBuf::from("/proj/src/a.rs"), "??".to_string()),
            (PathBuf::from("/proj/src/b.rs"), "UU".to_string()),
        ];
        assert_eq!(
            status_index(&c, Path::new("/proj"))
                .get(Path::new("/proj/src"))
                .unwrap(),
            "UU"
        );
    }

    #[test]
    fn the_root_itself_and_paths_outside_it_are_not_indexed() {
        let ix = status_index(&changes(), Path::new("/proj"));
        assert!(
            !ix.contains_key(Path::new("/proj")),
            "the root is not a row"
        );
        assert!(!ix.contains_key(Path::new("/elsewhere/other.rs")));
    }
}
