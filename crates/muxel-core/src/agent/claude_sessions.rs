//! Transcript lookup for one launch batch. Call only from a worker.

use super::{claude_session_cwd_with_len, claude_session_path};
use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct ClaudeSessionRequest {
    pub id: String,
    pub path: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeSession {
    pub path: PathBuf,
    pub cwd: Option<PathBuf>,
}

fn list(path: &Path) -> io::Result<std::fs::ReadDir> {
    #[cfg(test)]
    OPERATIONS.with_borrow_mut(|ops| ops.push(("directory", path.to_path_buf())));
    std::fs::read_dir(path)
}

fn stat(path: &Path) -> io::Result<std::fs::Metadata> {
    #[cfg(test)]
    OPERATIONS.with_borrow_mut(|ops| ops.push(("stat", path.to_path_buf())));
    std::fs::metadata(path)
}

fn normalized(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        text.trim_start_matches("//?/").to_ascii_lowercase()
    } else {
        text
    }
}

fn local_absolute(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}

/// Validate peer-supplied transcript paths without touching the filesystem.
/// Only the expected UUID file in one local Claude project directory is allowed.
/// A trusted local verbatim drive path is equivalent to its ordinary form;
/// network and device namespaces are never admitted.
pub fn stored_claude_session_path(home: &Path, path: &Path, id: Uuid) -> bool {
    local_absolute(home)
        && local_absolute(path)
        && !path.components().any(|part| part == Component::ParentDir)
        && path
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| Uuid::parse_str(name).ok())
            == Some(id)
        && path.extension().is_some_and(|ext| ext == "jsonl")
        && path
            .parent()
            .and_then(Path::parent)
            .is_some_and(|parent| normalized(parent) == normalized(&home.join(".claude/projects")))
}

fn found(path: PathBuf, metadata: std::fs::Metadata) -> ClaudeSession {
    // A changing transcript can contain a later /cd even under the same UUID.
    // Reuse the stat's length; do not read metadata again in the tail reader.
    let cwd = claude_session_cwd_with_len(&path, metadata.len())
        .ok()
        .flatten()
        .filter(|cwd| cwd.is_dir());
    ClaudeSession { path, cwd }
}

/// Complete known paths first, then share one all-projects fallback among misses.
/// Errors are never converted to an expired identity. The callback lets a fast
/// pane launch while other panes are still searching their legacy transcripts.
pub fn discover_claude_sessions(
    home: &Path,
    requests: &[ClaudeSessionRequest],
    mut complete: impl FnMut(usize, io::Result<Option<ClaudeSession>>),
) {
    let mut pending: HashMap<Uuid, Vec<usize>> = HashMap::new();
    for (index, request) in requests.iter().enumerate() {
        let Ok(id) = Uuid::parse_str(&request.id) else {
            complete(index, Ok(None));
            continue;
        };
        let preferred = request
            .path
            .as_ref()
            .filter(|path| stored_claude_session_path(home, path, id))
            .cloned()
            .or_else(|| {
                request
                    .cwd
                    .as_deref()
                    .map(|cwd| claude_session_path(home, cwd, &id.to_string()))
            });
        if let Some(path) = preferred {
            match stat(&path) {
                Ok(metadata) if metadata.is_file() => {
                    complete(index, Ok(Some(found(path, metadata))));
                    continue;
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    complete(index, Err(error));
                    continue;
                }
            }
        }
        pending.entry(id).or_default().push(index);
    }
    if pending.is_empty() {
        return;
    }
    let result = search_missing(home, &mut pending, &mut complete);
    for indexes in pending.into_values() {
        for index in indexes {
            complete(
                index,
                match &result {
                    Ok(()) => Ok(None),
                    Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
                },
            );
        }
    }
}

fn search_missing(
    home: &Path,
    pending: &mut HashMap<Uuid, Vec<usize>>,
    complete: &mut impl FnMut(usize, io::Result<Option<ClaudeSession>>),
) -> io::Result<()> {
    let projects_path = home.join(".claude/projects");
    let projects = match list(&projects_path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Windows also reports NotFound when an ancestor is a file. That
            // is a broken store, not proof that the saved conversation expired.
            let mut parent = projects_path.parent();
            while let Some(path) = parent {
                match stat(path) {
                    Ok(metadata) if metadata.is_dir() => return Ok(()),
                    Ok(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::NotADirectory,
                            "Claude store ancestor is not a directory",
                        ));
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => parent = path.parent(),
                    Err(error) => return Err(error),
                }
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    // A project's folder can be a link, such as to another disk. Those come last, so that a
    // drive which doesn't answer holds up no conversation that is in a real folder.
    let mut links = Vec::new();
    for project in projects {
        let project = project?;
        let kind = project.file_type()?;
        if kind.is_symlink() {
            links.push(project.path());
        } else if kind.is_dir() {
            search_project(&project.path(), pending, complete)?;
            if pending.is_empty() {
                return Ok(());
            }
        }
    }
    for link in links {
        use io::ErrorKind::{NotADirectory, PermissionDenied};
        match search_project(&link, pending, complete) {
            // It leads to a file, or to where muxel may not look.
            Err(error) if matches!(error.kind(), NotADirectory | PermissionDenied) => {}
            result => result?,
        }
        if pending.is_empty() {
            break;
        }
    }
    Ok(())
}

/// Complete the requests whose transcript is in this project's folder.
fn search_project(
    folder: &Path,
    pending: &mut HashMap<Uuid, Vec<usize>>,
    complete: &mut impl FnMut(usize, io::Result<Option<ClaudeSession>>),
) -> io::Result<()> {
    let entries = match list(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".jsonl")) else {
            continue;
        };
        let Ok(id) = Uuid::parse_str(stem) else {
            continue;
        };
        if !pending.contains_key(&id) {
            continue;
        }
        let path = entry.path();
        let metadata = match stat(&path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let session = found(path, metadata);
        for index in pending.remove(&id).unwrap() {
            complete(index, Ok(Some(session.clone())));
        }
        if pending.is_empty() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static OPERATIONS: std::cell::RefCell<Vec<(&'static str, PathBuf)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
mod tests {
    use super::{ClaudeSessionRequest, OPERATIONS, discover_claude_sessions};
    use uuid::Uuid;

    #[test]
    fn known_claude_path_has_one_stat_and_no_directory_search() {
        let home = std::env::temp_dir().join(format!("muxel-claude-bounded-{}", Uuid::new_v4()));
        let cwd = home.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let id = Uuid::new_v4().to_string();
        let path = super::claude_session_path(&home, &cwd, &id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::json!({"cwd":cwd}).to_string() + "\n").unwrap();
        OPERATIONS.with_borrow_mut(Vec::clear);
        let mut results = Vec::new();
        discover_claude_sessions(
            &home,
            &[ClaudeSessionRequest {
                id,
                path: Some(path.clone()),
                cwd: Some(cwd.clone()),
            }],
            |_, result| results.push(result.unwrap().unwrap()),
        );
        assert_eq!(results[0].path, path);
        assert_eq!(results[0].cwd, Some(cwd));
        assert_eq!(OPERATIONS.with_borrow(Clone::clone), vec![("stat", path)]);
    }

    #[test]
    fn legacy_claude_panes_share_one_project_directory_walk() {
        let home = std::env::temp_dir().join(format!("muxel-claude-batch-{}", Uuid::new_v4()));
        let project = home.join(".claude/projects/moved");
        std::fs::create_dir_all(&project).unwrap();
        let requests: Vec<_> = (0..3)
            .map(|_| {
                let id = Uuid::new_v4().to_string();
                std::fs::write(project.join(format!("{id}.jsonl")), "{}\n").unwrap();
                ClaudeSessionRequest {
                    id,
                    path: None,
                    cwd: None,
                }
            })
            .collect();
        OPERATIONS.with_borrow_mut(Vec::clear);
        let mut complete = 0;
        discover_claude_sessions(&home, &requests, |_, result| {
            assert!(result.unwrap().is_some());
            complete += 1;
        });
        assert_eq!(complete, 3);
        assert_eq!(
            OPERATIONS
                .with_borrow(|ops| ops.iter().filter(|(kind, _)| *kind == "directory").count()),
            2
        );
    }

    /// Point the folder link `at` at `to`: a junction on Windows, which needs no rights as a
    /// symlink does there.
    fn link_folder(at: &std::path::Path, to: &std::path::Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
        #[cfg(windows)]
        {
            let mklink = ["/d", "/c", "mklink", "/J"];
            let mut command = std::process::Command::new("cmd");
            let made = command.args(mklink).args([at, to]).output().unwrap();
            assert!(made.status.success(), "{made:?}");
        }
    }

    /// Somebody keeps a project's conversations on another disk, and a `/cd` took one there.
    /// A link that leads nowhere is no reason to give up on it, or to keep looking for one
    /// that is gone.
    #[test]
    fn a_claude_conversation_is_found_in_a_project_folder_that_is_a_link() {
        let home = std::env::temp_dir().join(format!("muxel-claude-link-{}", Uuid::new_v4()));
        let projects = home.join(".claude").join("projects");
        let (disk, removed) = (home.join("disk"), home.join("removed"));
        for folder in [&projects, &disk, &removed] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let (moved, link) = (Uuid::new_v4().to_string(), projects.join("linked"));
        std::fs::write(disk.join(format!("{moved}.jsonl")), "{}\n").unwrap();
        link_folder(&link, &disk);
        link_folder(&projects.join("a dead link"), &removed);
        std::fs::remove_dir(&removed).unwrap();
        let requests = [&moved, &Uuid::new_v4().to_string()].map(|id| ClaudeSessionRequest {
            id: id.clone(),
            path: None,
            cwd: None,
        });
        let mut results = [None, None];
        discover_claude_sessions(&home, &requests, |index, result| {
            results[index] = Some(result.unwrap().map(|session| session.path));
        });
        let found = link.join(format!("{moved}.jsonl"));
        assert_eq!(results, [Some(Some(found)), Some(None)]);
    }

    #[test]
    fn known_claude_path_reads_the_latest_cwd_even_when_identity_is_unchanged() {
        let home = std::env::temp_dir().join(format!("muxel-claude-cwd-{}", Uuid::new_v4()));
        // Both directories map to the same Claude project slug.
        let first = home.join("project-name");
        let later = home.join("project/name");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&later).unwrap();
        let id = Uuid::new_v4().to_string();
        let path = super::claude_session_path(&home, &first, &id);
        assert_eq!(path, super::claude_session_path(&home, &later, &id));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::json!({"cwd":first}).to_string() + "\n").unwrap();
        let requests = [ClaudeSessionRequest {
            id,
            path: Some(path.clone()),
            cwd: Some(first.clone()),
        }];
        let mut found = None;
        discover_claude_sessions(&home, &requests, |_, result| found = result.unwrap());
        assert_eq!(found.as_ref().unwrap().cwd, Some(first.clone()));
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n",
                serde_json::json!({"cwd":first}),
                serde_json::json!({"relocatedCwd":later})
            ),
        )
        .unwrap();
        OPERATIONS.with_borrow_mut(Vec::clear);
        discover_claude_sessions(&home, &requests, |_, result| found = result.unwrap());
        assert_eq!(found.unwrap().cwd, Some(later));
        assert_eq!(OPERATIONS.with_borrow(Clone::clone), vec![("stat", path)]);
    }

    #[test]
    fn fast_claude_paths_complete_before_legacy_fallback_and_errors_preserve_identity() {
        let home = std::env::temp_dir().join(format!("muxel-claude-fast-{}", Uuid::new_v4()));
        let cwd = home.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let id = Uuid::new_v4().to_string();
        let path = super::claude_session_path(&home, &cwd, &id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{}\n").unwrap();
        let requests = [
            ClaudeSessionRequest {
                id: Uuid::new_v4().to_string(),
                path: None,
                cwd: None,
            },
            ClaudeSessionRequest {
                id,
                path: Some(path),
                cwd: Some(cwd),
            },
        ];
        let mut order = Vec::new();
        discover_claude_sessions(&home, &requests, |index, result| {
            assert!(result.is_ok());
            order.push(index);
        });
        assert_eq!(order, vec![1, 0]);
        let broken = home.join("not-a-directory");
        std::fs::write(&broken, "x").unwrap();
        let mut errors = 0;
        discover_claude_sessions(&broken, &requests, |_, result| {
            assert!(result.is_err());
            errors += 1;
        });
        assert_eq!(errors, 2);
    }
}
