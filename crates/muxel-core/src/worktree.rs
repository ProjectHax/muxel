//! Pure helpers for naming git worktrees and branches, plus the [`Worktree`]
//! registry record. The binary runs the actual `git worktree` commands.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// A named git worktree, owned by one project and shared by one or more agent
/// instances. Promotes the old per-instance `worktree_path`/`worktree_branch`
/// into a first-class entity so worktrees can be named, colored, and shared.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Worktree {
    pub id: Uuid,
    pub project_id: Uuid,
    /// Auto-assigned adjective-noun display name; user-renamable. Decoupled from
    /// the git branch, so renaming never touches git.
    pub name: String,
    pub path: PathBuf,
    /// Git branch (`muxel/<id8>`); stable for the worktree's lifetime.
    pub branch: String,
    /// Index into the app's worktree color palette.
    pub color: u8,
    /// True when no instance references it but it's kept on disk (resumable).
    #[serde(default)]
    pub detached: bool,
    /// The branch the worktree was made from, as `git rev-parse --abbrev-ref
    /// HEAD` named it in the project's checkout then, or that checkout's
    /// commit when it was detached. The worktree's diff compares with it from
    /// where the two meet, so the worktree's commits show beside its
    /// uncommitted edits. `None` for a worktree made before muxel recorded
    /// it: that one compares with the checkout's current branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// A worktree git has just made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewWorktree {
    pub path: PathBuf,
    pub branch: String,
    /// See [`Worktree::base`].
    pub base: Option<String>,
}

/// Why a worktree that was asked for isn't there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoWorktree {
    /// The repository has no commit to start one from.
    NoCommit,
    /// muxel doesn't make them on a Windows host.
    WindowsHost,
    /// The connection was lost, with `error`, while git was making it. It can be on
    /// the host now.
    Unanswered { branch: String, error: String },
    /// What git or ssh said.
    Failed(String),
}

const ADJECTIVES: &[&str] = &[
    "amber", "azure", "bold", "brave", "bright", "calm", "crisp", "deft", "eager", "fleet",
    "fresh", "glad", "keen", "kind", "lush", "merry", "nimble", "proud", "quick", "quiet", "rapid",
    "sage", "sharp", "solar", "steady", "swift", "teal", "warm", "wise", "zesty",
];

const NOUNS: &[&str] = &[
    "acorn", "beacon", "bloom", "brook", "cedar", "crest", "dawn", "delta", "dune", "echo", "fern",
    "fjord", "flint", "forge", "frost", "glade", "grove", "haven", "ledge", "mesa", "mist", "peak",
    "pine", "prism", "reef", "ridge", "spark", "spire", "tide", "vale",
];

/// A random `adjective-noun` display name for a new worktree (e.g. `swift-pine`).
/// Collisions are harmless (names are display-only).
pub fn random_name() -> String {
    // Not the clock: on Windows it moves in steps of 100 ns and on macOS of 1000 ns,
    // which leaves 9 of the 900 names.
    let seed = Uuid::new_v4().as_u128() as usize;
    let adj = ADJECTIVES[seed % ADJECTIVES.len()];
    let noun = NOUNS[(seed / ADJECTIVES.len()) % NOUNS.len()];
    format!("{adj}-{noun}")
}

/// A filesystem-safe slug for a repo/project name.
pub fn slug(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let s = s.trim_matches('-');
    if s.is_empty() {
        "repo".to_string()
    } else {
        s.to_string()
    }
}

/// The branch name muxel creates for an instance's worktree.
pub fn branch_name(instance: Uuid) -> String {
    format!("muxel/{}", &instance.simple().to_string()[..8])
}

/// Directory name for an instance's worktree, e.g. `myrepo_1a2b3c4d`.
pub fn dir_name(repo_name: &str, instance: Uuid) -> String {
    format!(
        "{}_{}",
        slug(repo_name),
        &instance.simple().to_string()[..8]
    )
}

/// Full worktree path: `<base>/<repo-slug>_<id8>`.
pub fn worktree_path(base: &Path, repo_name: &str, instance: Uuid) -> PathBuf {
    base.join(dir_name(repo_name, instance))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record written before bases were recorded loads with none, and one
    /// without a base writes no key, so older muxels and the iOS port read it
    /// as before.
    #[test]
    fn a_worktree_base_is_optional_on_disk() {
        let old = r#"{"id":"00000000-0000-0000-0000-000000000001",
            "project_id":"00000000-0000-0000-0000-000000000002",
            "name":"swift-pine","path":"/wt","branch":"muxel/00000001","color":3}"#;
        let mut worktree: Worktree = serde_json::from_str(old).unwrap();
        assert_eq!(worktree.base, None);
        assert!(!serde_json::to_string(&worktree).unwrap().contains("base"));
        worktree.base = Some("main".into());
        let json = serde_json::to_string(&worktree).unwrap();
        let back: Worktree = serde_json::from_str(&json).unwrap();
        assert_eq!(back.base.as_deref(), Some("main"));
    }

    #[test]
    fn slug_sanitizes() {
        assert_eq!(slug("My Repo!"), "My-Repo");
        assert_eq!(slug("///"), "repo");
    }

    #[test]
    fn branch_and_dir_use_id_prefix() {
        let id = Uuid::nil();
        assert_eq!(branch_name(id), "muxel/00000000");
        assert_eq!(dir_name("My Repo", id), "My-Repo_00000000");
    }

    #[test]
    fn worktree_path_joins_base() {
        let p = worktree_path(Path::new("/data/worktrees"), "repo", Uuid::nil());
        assert_eq!(p, PathBuf::from("/data/worktrees/repo_00000000"));
    }

    #[test]
    fn random_name_is_adjective_hyphen_noun() {
        for _ in 0..20 {
            let name = random_name();
            let (adj, noun) = name.split_once('-').expect("adj-noun");
            assert!(ADJECTIVES.contains(&adj), "unknown adjective: {adj}");
            assert!(NOUNS.contains(&noun), "unknown noun: {noun}");
        }
    }

    /// Of the 900 there are, 300 tries should meet about 255.
    #[test]
    fn random_names_differ() {
        let names: std::collections::HashSet<_> = (0..300).map(|_| random_name()).collect();
        assert!(names.len() > 100, "only {} names: {names:?}", names.len());
    }
}
