//! The repository a folder's git remote names on a code host muxel knows,
//! read from the repo's config file without running git, so issue numbers
//! in terminal output and the palette can become links.
//!
//! Only the files git's own pointers name are read: `.git` in the folder or
//! the nearest one above it (a folder, or a file whose `gitdir:` line names
//! one), that folder's `commondir` (a linked worktree's pointer to the shared
//! repository), and the `config` there. Anything missing, malformed or on a
//! network share means no repository, and so no link.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// A code host whose issue numbers become links: a remote on one of
/// `remote_hosts` names a repository there, and its issue `{n}` is at
/// `issue_url`. Another host is another row of [`ISSUE_HOSTS`].
#[derive(Debug, PartialEq, Eq)]
pub struct IssueHost {
    /// The host names remote URLs use.
    remote_hosts: &'static [&'static str],
    /// The page of issue `{n}` in repository `{owner}/{repo}`.
    issue_url: &'static str,
}

/// GitHub sends an issue URL for a pull request's number on to the pull
/// request, so one pattern serves both.
const ISSUE_HOSTS: &[IssueHost] = &[IssueHost {
    remote_hosts: &["github.com", "www.github.com", "ssh.github.com"],
    issue_url: "https://github.com/{owner}/{repo}/issues/{n}",
}];

/// A repository on one of the [`ISSUE_HOSTS`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueRepo {
    host: &'static IssueHost,
    pub owner: String,
    pub name: String,
}

/// A single background lookup, shared by terminal links and the palette.
/// A closed channel wakes every waiter, including when no repository was found.
#[derive(Clone)]
pub struct IssueRepoLookup {
    result: Arc<OnceLock<Option<IssueRepo>>>,
    finished: async_channel::Receiver<()>,
}

impl IssueRepoLookup {
    pub fn new(folder: Option<PathBuf>, executor: &gpui::BackgroundExecutor) -> Self {
        let result = Arc::new(OnceLock::new());
        let (done, finished) = async_channel::bounded(1);
        let completed = result.clone();
        executor
            .spawn(async move {
                let _ = completed.set(folder.as_deref().and_then(issue_repo_of));
                drop(done);
            })
            .detach();
        Self { result, finished }
    }

    pub fn is_ready(&self) -> bool {
        self.result.get().is_some()
    }

    pub fn repo(&self) -> Option<&IssueRepo> {
        self.result.get()?.as_ref()
    }

    pub async fn wait(&self) {
        let _ = self.finished.recv().await;
    }
}

impl IssueRepo {
    /// The page for issue `number`.
    pub fn issue_url(&self, number: u32) -> String {
        // Owner and name are checked names, so neither holds a `{`.
        self.host
            .issue_url
            .replace("{owner}", &self.owner)
            .replace("{repo}", &self.name)
            .replace("{n}", &number.to_string())
    }

    /// The repository `owner/name` on this one's host.
    pub fn sibling(&self, full: &str) -> Option<Self> {
        let (owner, name) = split_full_name(full)?;
        Some(Self {
            host: self.host,
            owner,
            name,
        })
    }
}

/// `owner/name`, when both are names a host allows. The rules are GitHub's,
/// the one host so far.
pub(crate) fn split_full_name(full: &str) -> Option<(String, String)> {
    let (owner, name) = full.split_once('/')?;
    (is_owner(owner) && is_repo_name(name)).then(|| (owner.to_string(), name.to_string()))
}

/// The repository for `dir`: the remotes of the git repository that holds
/// it, picked as [`issue_repo_from_config`] picks.
pub fn issue_repo_of(dir: &Path) -> Option<IssueRepo> {
    let config = read_capped(&config_path(dir)?, MAX_CONFIG_BYTES)?;
    issue_repo_from_config(&config)
}

/// Larger than any real config, so an odd file is never read in whole.
const MAX_CONFIG_BYTES: u64 = 1 << 20;
/// A `.git` file or `commondir` holds one path.
const MAX_POINTER_BYTES: u64 = 4096;

/// The config file of the git repository holding `dir`.
fn config_path(dir: &Path) -> Option<PathBuf> {
    if is_network_path(dir) {
        return None;
    }
    let (folder, dot_git) = dir
        .ancestors()
        .map(|folder| (folder, folder.join(".git")))
        .find(|(_, dot_git)| std::fs::symlink_metadata(dot_git).is_ok())?;
    if symlink_points_to_network(&dot_git) || !owned_by_current_user(&dot_git) {
        return None;
    }
    let meta = std::fs::metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let text = read_capped(&dot_git, MAX_POINTER_BYTES)?;
        let target = text.lines().next()?.strip_prefix("gitdir:")?;
        pointed(folder, target)?
    } else {
        return None;
    };
    // A linked worktree's git folder points at the shared one; a checkout's
    // own has no pointer. One that is there but can't be read is malformed.
    let commondir = git_dir.join("commondir");
    let common = if std::fs::symlink_metadata(&commondir).is_ok() {
        let text = read_capped(&commondir, MAX_POINTER_BYTES)?;
        pointed(&git_dir, text.lines().next()?)?
    } else {
        git_dir
    };
    Some(common.join("config"))
}

/// Whether `path` is a symlink whose target names a network share (checked
/// without following the link so Windows never authenticates to a remote host).
fn symlink_points_to_network(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    match std::fs::read_link(path) {
        Ok(target) => is_network_path(&target),
        Err(_) => true,
    }
}

/// Whether `path` is owned by the current user, stopping upward `.git` walks
/// at directories or pointers planted by another local account.
#[cfg(unix)]
fn owned_by_current_user(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(link_meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if link_meta.uid() != euid {
        return false;
    }
    if link_meta.file_type().is_symlink() {
        std::fs::metadata(path).is_ok_and(|meta| meta.uid() == euid)
    } else {
        true
    }
}

#[cfg(windows)]
fn owned_by_current_user(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{BOOL, CloseHandle, HANDLE, PSID};
    use windows::Win32::Security::{
        EqualSid, GetFileSecurityW, GetSecurityDescriptorOwner, GetTokenInformation,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
        TokenOwner, TokenUser,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut sd_needed = 0u32;
    // SAFETY: Querying required buffer length for a null-terminated UTF-16 path.
    let _ = unsafe {
        GetFileSecurityW(
            PCWSTR(wide.as_ptr()),
            OWNER_SECURITY_INFORMATION.0,
            PSECURITY_DESCRIPTOR(std::ptr::null_mut()),
            0,
            &mut sd_needed,
        )
    };
    if sd_needed == 0 {
        return false;
    }
    let mut sd_buf = vec![0usize; (sd_needed as usize).div_ceil(std::mem::size_of::<usize>())];
    let sd = PSECURITY_DESCRIPTOR(sd_buf.as_mut_ptr().cast());
    // SAFETY: `sd_buf` is pointer-aligned and at least `sd_needed` bytes long.
    if !unsafe {
        GetFileSecurityW(
            PCWSTR(wide.as_ptr()),
            OWNER_SECURITY_INFORMATION.0,
            sd,
            sd_needed,
            &mut sd_needed,
        )
    }
    .as_bool()
    {
        return false;
    }
    let mut file_owner = PSID::default();
    let mut defaulted = BOOL(0);
    // SAFETY: `sd` was populated by `GetFileSecurityW` and remains valid for the call.
    if unsafe { GetSecurityDescriptorOwner(sd, &mut file_owner, &mut defaulted) }.is_err()
        || file_owner.is_invalid()
    {
        return false;
    }

    let mut token = HANDLE::default();
    // SAFETY: Opening the current process's own token for read-only query.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let read_token_info = |class| -> Option<Vec<usize>> {
        let mut needed = 0u32;
        // SAFETY: Querying required buffer length on an open process token.
        let _ = unsafe { GetTokenInformation(token, class, None, 0, &mut needed) };
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
        // SAFETY: `buf` is pointer-aligned and at least `needed` bytes long.
        unsafe {
            GetTokenInformation(
                token,
                class,
                Some(buf.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
        }
        .ok()?;
        Some(buf)
    };
    let matches_user = read_token_info(TokenUser).is_some_and(|buf| {
        // SAFETY: `GetTokenInformation(TokenUser)` initializes a `TOKEN_USER` at `buf`.
        let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
        unsafe { EqualSid(file_owner, user.User.Sid) }.is_ok()
    });
    let matches_default_owner = !matches_user
        && read_token_info(TokenOwner).is_some_and(|buf| {
            // SAFETY: `GetTokenInformation(TokenOwner)` initializes a `TOKEN_OWNER` at `buf`.
            let owner = unsafe { &*(buf.as_ptr().cast::<TOKEN_OWNER>()) };
            unsafe { EqualSid(file_owner, owner.Owner) }.is_ok()
        });
    // SAFETY: `token` was opened by `OpenProcessToken` above.
    let _ = unsafe { CloseHandle(token) };
    matches_user || matches_default_owner
}

#[cfg(not(any(unix, windows)))]
fn owned_by_current_user(_path: &Path) -> bool {
    true
}

/// The folder a git pointer file names, relative to `base` when it isn't
/// absolute. Never a network path: opening one makes Windows authenticate to
/// the named host.
fn pointed(base: &Path, target: &str) -> Option<PathBuf> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    let path = base.join(target);
    (!is_network_path(&path)).then_some(path)
}

fn is_network_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        match path.components().next() {
            Some(Component::Prefix(prefix)) => {
                !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            _ => false,
        }
    }
    #[cfg(not(windows))]
    {
        path.as_os_str().as_encoded_bytes().starts_with(b"//")
    }
}

/// A regular file's text, if it is local and reads as UTF-8 within `cap` bytes.
/// Checking `is_file()` before opening prevents a named pipe / FIFO from
/// blocking a background lookup thread.
fn read_capped(path: &Path, cap: u64) -> Option<String> {
    if is_network_path(path) || symlink_points_to_network(path) {
        return None;
    }
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(cap + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= cap).then_some(text)
}

/// The repository a git config's remotes name, picked as `gh` picks its
/// default: first any remote marked with `gh-resolved`, otherwise `upstream`,
/// `github`, `origin`, or the first remote across all configured remotes. If
/// the chosen remote is not on one of the [`ISSUE_HOSTS`], returns `None`.
pub fn issue_repo_from_config(config: &str) -> Option<IssueRepo> {
    let remotes: Vec<Remote> = remotes(config)
        .into_iter()
        .filter(|remote| remote.url.is_some())
        .collect();
    // `base` marks the remote's own repository; any other value names one
    // on the remote's host.
    if let Some(remote) = remotes.iter().find(|remote| remote.resolved.is_some()) {
        let repo = issue_repo_from_url(remote.url.as_deref()?)?;
        return match remote.resolved.as_deref() {
            Some("base") => Some(repo),
            Some(full) => repo.sibling(full),
            None => None,
        };
    }
    let picked = ["upstream", "github", "origin"]
        .iter()
        .find_map(|name| remotes.iter().find(|remote| remote.name == *name))
        .or(remotes.first())?;
    issue_repo_from_url(picked.url.as_deref()?)
}

struct Remote {
    name: String,
    url: Option<String>,
    resolved: Option<String>,
}

/// Each `[remote "name"]` section's first `url` and its `gh-resolved`.
/// Sections of one name merge, as git merges them.
fn remotes(config: &str) -> Vec<Remote> {
    let mut remotes: Vec<Remote> = Vec::new();
    let mut current: Option<usize> = None;
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            current = remote_section(line).map(|name| {
                remotes
                    .iter()
                    .position(|remote| remote.name == name)
                    .unwrap_or_else(|| {
                        remotes.push(Remote {
                            name,
                            url: None,
                            resolved: None,
                        });
                        remotes.len() - 1
                    })
            });
            continue;
        }
        let (Some(index), Some((key, value))) = (current, line.split_once('=')) else {
            continue;
        };
        let remote = &mut remotes[index];
        let value = config_value(value);
        let key = key.trim();
        if key.eq_ignore_ascii_case("url") {
            remote.url.get_or_insert(value);
        } else if key.eq_ignore_ascii_case("gh-resolved") {
            remote.resolved = Some(value);
        }
    }
    remotes
}

/// The name in a `[remote "name"]` header.
fn remote_section(header: &str) -> Option<String> {
    let (inner, _) = header.strip_prefix('[')?.split_once(']')?;
    let (section, name) = inner.trim().split_once(char::is_whitespace)?;
    if !section.eq_ignore_ascii_case("remote") {
        return None;
    }
    let name = name.trim().strip_prefix('"')?.strip_suffix('"')?;
    (!name.is_empty()).then(|| name.to_string())
}

/// A config value without its surrounding quotes or trailing comment.
fn config_value(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(quoted) = raw.strip_prefix('"') {
        return quoted.split('"').next().unwrap_or_default().to_string();
    }
    raw.split(['#', ';'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The repository a remote URL names, when it is on one of the
/// [`ISSUE_HOSTS`]: the `https://`, `ssh://` and `git://` forms, and
/// `git@host:owner/repo`.
pub fn issue_repo_from_url(url: &str) -> Option<IssueRepo> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let known = ["https", "http", "ssh", "git", "git+ssh", "ssh+git"];
            if !known.iter().any(|s| scheme.eq_ignore_ascii_case(s)) {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            // User info (a token, say) comes before the host, a port after.
            let host = authority.rsplit('@').next()?;
            (host.split(':').next()?, path)
        }
        None => {
            // `[user@]host:path`. A local path with a drive (`D:/x`) names a
            // host of one letter, which no row lists.
            let (authority, path) = url.split_once(':')?;
            if authority.contains('/') {
                return None;
            }
            (authority, path)
        }
    };
    let host = authority.rsplit('@').next()?;
    let host = ISSUE_HOSTS.iter().find(|row| {
        row.remote_hosts
            .iter()
            .any(|name| host.eq_ignore_ascii_case(name))
    })?;
    let path = path.trim_matches('/');
    let (owner, name) = split_full_name(path.strip_suffix(".git").unwrap_or(path))?;
    Some(IssueRepo { host, owner, name })
}

/// A GitHub user or organization name: letters, digits and single hyphens,
/// not at either end.
fn is_owner(owner: &str) -> bool {
    (1..=39).contains(&owner.len())
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !owner.starts_with('-')
        && !owner.ends_with('-')
}

/// A GitHub repository name: letters, digits, `.`, `_` and `-`.
fn is_repo_name(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && name != "."
        && name != ".."
}

#[cfg(test)]
mod tests {
    use super::{
        ISSUE_HOSTS, IssueRepo, MAX_CONFIG_BYTES, MAX_POINTER_BYTES, is_network_path,
        issue_repo_from_config, issue_repo_from_url, issue_repo_of, owned_by_current_user, pointed,
        read_capped, symlink_points_to_network,
    };
    use std::path::{Path, PathBuf};

    /// `owner/name` on GitHub.
    fn repo(owner: &str, name: &str) -> Option<IssueRepo> {
        Some(IssueRepo {
            host: &ISSUE_HOSTS[0],
            owner: owner.into(),
            name: name.into(),
        })
    }

    #[test]
    fn a_github_repo_has_its_issue_pages_on_github() {
        let widgets = repo("acme", "widgets").unwrap();
        assert_eq!(
            widgets.issue_url(12),
            "https://github.com/acme/widgets/issues/12"
        );
        assert_eq!(
            widgets.sibling("other/thing.js").unwrap().issue_url(3),
            "https://github.com/other/thing.js/issues/3"
        );
        assert_eq!(widgets.sibling("other"), None);
        assert_eq!(widgets.sibling("other/{n}"), None);
    }

    #[test]
    fn every_github_remote_form_names_its_repo() {
        for url in [
            "https://github.com/acme/widgets.git",
            "https://github.com/acme/widgets",
            "https://github.com/acme/widgets/",
            "https://someone@github.com/acme/widgets.git",
            "https://someone:not-a-token@github.com/acme/widgets.git",
            "http://github.com/acme/widgets",
            "git@github.com:acme/widgets.git",
            "git@github.com:acme/widgets",
            "ssh://git@github.com/acme/widgets.git",
            "ssh://git@ssh.github.com:443/acme/widgets.git",
            "git://github.com/acme/widgets.git",
            "  https://GitHub.com/acme/widgets.git  ",
        ] {
            assert_eq!(issue_repo_from_url(url), repo("acme", "widgets"), "{url}");
        }
        assert_eq!(
            issue_repo_from_url("https://github.com/acme/widgets.js.git"),
            repo("acme", "widgets.js")
        );
    }

    #[test]
    fn a_remote_off_github_is_no_repo() {
        for url in [
            "https://gitlab.com/acme/widgets.git",
            "git@gitlab.example:acme/widgets.git",
            "git@github-work:acme/widgets.git",
            "https://github.com.example.net/acme/widgets",
            "https://github.com/acme",
            "https://github.com/acme/widgets/tree/main",
            "https://github.com/-acme/widgets",
            "https://github.com/acme/wid gets",
            "https://github.com/acme/..",
            "ftp://github.com/acme/widgets",
            "D:/repos/widgets",
            "../widgets.git",
            "",
        ] {
            assert_eq!(issue_repo_from_url(url), None, "{url}");
        }
    }

    #[test]
    fn the_repo_is_picked_as_gh_picks_its_default() {
        let two = r#"
[remote "origin"]
	url = https://github.com/acme/widgets.git
	fetch = +refs/heads/*:refs/remotes/origin/*
[remote "fork"]
	url = https://github.com/someone/widgets.git
"#;
        assert_eq!(issue_repo_from_config(two), repo("acme", "widgets"));

        // `gh repo set-default someone/widgets` marks the fork.
        let set = format!("{two}\tgh-resolved = base\n");
        assert_eq!(issue_repo_from_config(&set), repo("someone", "widgets"));

        let named = format!("{two}\tgh-resolved = other/thing\n");
        assert_eq!(issue_repo_from_config(&named), repo("other", "thing"));

        let upstream = r#"
[remote "origin"]
	url = git@github.com:someone/widgets.git
[remote "upstream"]
	url = git@github.com:acme/widgets.git
"#;
        assert_eq!(issue_repo_from_config(upstream), repo("acme", "widgets"));

        let unnamed = r#"
[remote "mine"]
	url = https://github.com/someone/widgets
[remote "theirs"]
	url = https://github.com/acme/widgets
"#;
        assert_eq!(issue_repo_from_config(unnamed), repo("someone", "widgets"));

        // GitLab `origin` plus a GitHub remote of another name gives no repo:
        // `origin` wins by name across all remotes and is not on GitHub.
        let gitlab_origin_github_mirror = r#"
[remote "origin"]
	url = https://gitlab.com/acme/widgets.git
[remote "mirror"]
	url = https://github.com/acme/widgets.git
"#;
        assert_eq!(issue_repo_from_config(gitlab_origin_github_mirror), None);

        // A GitHub fork as `origin` of a GitLab `upstream` gives no repo:
        // `upstream` wins by name across all remotes and is not on GitHub.
        let github_fork_gitlab_upstream = r#"
[remote "origin"]
	url = https://github.com/someone/widgets.git
[remote "upstream"]
	url = https://gitlab.com/acme/widgets.git
"#;
        assert_eq!(issue_repo_from_config(github_fork_gitlab_upstream), None);

        // A GitHub `origin` with a GitHub `upstream` picks `upstream`.
        let both_github = r#"
[remote "origin"]
	url = https://github.com/someone/widgets.git
[remote "upstream"]
	url = https://github.com/acme/widgets.git
"#;
        assert_eq!(issue_repo_from_config(both_github), repo("acme", "widgets"));

        // Explicit `gh-resolved` still overrides name order even beside a GitLab `origin`.
        let resolved_mirror = format!("{gitlab_origin_github_mirror}\tgh-resolved = base\n");
        assert_eq!(
            issue_repo_from_config(&resolved_mirror),
            repo("acme", "widgets")
        );

        // Explicit `gh-resolved` on a GitLab remote gives no repo (does not fall back).
        let resolved_gitlab = r#"
[remote "origin"]
	url = https://gitlab.com/acme/widgets.git
	gh-resolved = base
[remote "mirror"]
	url = https://github.com/acme/widgets.git
"#;
        assert_eq!(issue_repo_from_config(resolved_gitlab), None);
    }

    #[test]
    fn config_syntax_git_accepts_still_reads() {
        let config = r#"
# a comment
[core]
	bare = false
[Remote "origin"] ; trailing comment
	URL = "https://github.com/acme/widgets.git"
	url = https://github.com/acme/second.git
[remote "origin"]
	pushurl = https://github.com/acme/push.git
"#;
        assert_eq!(issue_repo_from_config(config), repo("acme", "widgets"));
        let commented = "[remote \"origin\"]\n url = https://github.com/acme/widgets.git # old\n";
        assert_eq!(issue_repo_from_config(commented), repo("acme", "widgets"));
    }

    #[test]
    fn a_malformed_config_is_no_repo() {
        for config in [
            "",
            "[remote \"origin\"\n url = https://github.com/acme/widgets",
            "[remote origin]\n url = https://github.com/acme/widgets",
            "[remote \"\"]\n url = https://github.com/acme/widgets",
            "url = https://github.com/acme/widgets",
            "[remote \"origin\"]\n url",
            "[remote \"origin\"]\n url = \"",
            "[[[[\n]]]]\n=\n==\n\"\"\"",
            "[remote \"origin\"]\n gh-resolved = base\n",
            "\u{feff}\u{0}[remote \"\u{0}\"]\n url = \u{0}",
        ] {
            assert_eq!(issue_repo_from_config(config), None, "{config:?}");
        }
    }

    /// A folder under the test's own temp root, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("muxel-git-remote-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn write(&self, relative: &str, text: &str) -> PathBuf {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const ACME: &str = "[remote \"origin\"]\n\turl = https://github.com/acme/widgets.git\n";

    #[test]
    fn a_folder_below_a_checkout_reads_its_config() {
        let scratch = Scratch::new();
        scratch.write("main/.git/config", ACME);
        let nested = scratch.0.join("main/src/deep");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(issue_repo_of(&nested), repo("acme", "widgets"));
    }

    #[test]
    fn a_linked_worktree_reads_the_shared_config() {
        let scratch = Scratch::new();
        scratch.write("main/.git/config", ACME);
        scratch.write("main/.git/worktrees/side/commondir", "../..\n");
        let gitdir = scratch.0.join("main/.git/worktrees/side");
        scratch.write("side/.git", &format!("gitdir: {}\n", gitdir.display()));
        assert_eq!(
            issue_repo_of(&scratch.0.join("side")),
            repo("acme", "widgets")
        );

        // A relative `gitdir:` resolves against the folder holding `.git`.
        scratch.write("near/.git", "gitdir: ../main/.git/worktrees/side\n");
        assert_eq!(
            issue_repo_of(&scratch.0.join("near")),
            repo("acme", "widgets")
        );
    }

    /// `link_at` makes an issue link only from a repository this returns.
    #[test]
    fn no_github_remote_no_link() {
        let scratch = Scratch::new();
        scratch.write(
            "elsewhere/.git/config",
            "[remote \"origin\"]\n\turl = https://gitlab.com/acme/widgets.git\n",
        );
        assert_eq!(issue_repo_of(&scratch.0.join("elsewhere")), None);
        scratch.write("none/.git/config", "[core]\n\tbare = false\n");
        assert_eq!(issue_repo_of(&scratch.0.join("none")), None);
    }

    #[test]
    fn a_folder_outside_any_repo_or_with_broken_pointers_is_no_repo() {
        let scratch = Scratch::new();
        let loose = scratch.0.join("loose");
        std::fs::create_dir_all(&loose).unwrap();
        // The temp folder itself is in no repository.
        assert_eq!(issue_repo_of(&loose), None);

        for (name, dot_git) in [
            ("empty", ""),
            ("no-prefix", "../main/.git\n"),
            ("blank", "gitdir:   \n"),
            ("missing", "gitdir: ../nowhere/.git\n"),
        ] {
            scratch.write(&format!("{name}/.git"), dot_git);
            assert_eq!(issue_repo_of(&scratch.0.join(name)), None, "{name}");
        }

        // A commondir that names nothing has no config to read.
        scratch.write("lost/.git/commondir", "../../gone\n");
        scratch.write("lost/.git/config", ACME);
        assert_eq!(issue_repo_of(&scratch.0.join("lost")), None);
    }

    #[test]
    fn a_submodule_uses_its_own_remote() {
        let scratch = Scratch::new();
        scratch.write("parent/.git/config", ACME);
        scratch.write(
            "parent/.git/modules/sub/config",
            "[remote \"origin\"]\n\turl = https://github.com/other/sub.git\n",
        );
        scratch.write("parent/sub/.git", "gitdir: ../.git/modules/sub\n");
        assert_eq!(
            issue_repo_of(&scratch.0.join("parent/sub")),
            repo("other", "sub")
        );
    }

    #[test]
    fn is_network_path_and_pointed_reject_shares_directly() {
        assert!(is_network_path(Path::new("//attacker.example/share/.git")));
        assert!(!is_network_path(Path::new("relative/path")));
        #[cfg(windows)]
        {
            assert!(is_network_path(Path::new(r"\\attacker.example\share\.git")));
            assert!(is_network_path(Path::new(
                r"\\?\UNC\attacker.example\share"
            )));
            assert!(is_network_path(Path::new(r"\\.\pipe\muxel")));
            assert!(is_network_path(Path::new(
                r"\\?\GLOBALROOT\Device\LanmanRedirector\a\b"
            )));
            assert!(!is_network_path(Path::new(r"C:\repos\widgets")));
            assert!(!is_network_path(Path::new(r"\\?\C:\repos\widgets")));
        }
        #[cfg(not(windows))]
        {
            assert!(!is_network_path(Path::new("/tmp/widgets")));
        }

        let base = if cfg!(windows) {
            Path::new(r"C:\repos\side")
        } else {
            Path::new("/tmp/side")
        };
        assert_eq!(
            pointed(base, "  ../main/.git/worktrees/side  "),
            Some(base.join("../main/.git/worktrees/side"))
        );
        assert_eq!(pointed(base, ""), None);
        assert_eq!(pointed(base, "   "), None);
        assert_eq!(pointed(base, "//attacker.example/share/.git"), None);
        #[cfg(windows)]
        {
            assert_eq!(pointed(base, r"\\attacker.example\share"), None);
            assert_eq!(pointed(base, r"\\?\UNC\attacker.example\share"), None);
        }
    }

    #[test]
    fn read_caps_reject_oversized_pointer_and_config_files() {
        let scratch = Scratch::new();
        let exact = scratch.write("exact", &"a".repeat(32));
        let over = scratch.write("over", &"a".repeat(33));
        assert_eq!(read_capped(&exact, 32).map(|s| s.len()), Some(32));
        assert_eq!(read_capped(&over, 32), None);

        // Oversized `.git` pointer file (> MAX_POINTER_BYTES).
        let big_pointer = format!(
            "gitdir: ../main/.git\n{}",
            "#".repeat(MAX_POINTER_BYTES as usize)
        );
        scratch.write("main/.git/config", ACME);
        scratch.write("big-ptr/.git", &big_pointer);
        assert_eq!(issue_repo_of(&scratch.0.join("big-ptr")), None);

        // Oversized `commondir` (> MAX_POINTER_BYTES).
        let big_common = format!("../..\n{}", "#".repeat(MAX_POINTER_BYTES as usize));
        scratch.write("main/.git/worktrees/big/commondir", &big_common);
        scratch.write("big-wt/.git", "gitdir: ../main/.git/worktrees/big\n");
        assert_eq!(issue_repo_of(&scratch.0.join("big-wt")), None);

        // Oversized `config` (> MAX_CONFIG_BYTES).
        let big_config = format!("{ACME}\n# {}\n", "x".repeat(MAX_CONFIG_BYTES as usize + 64));
        scratch.write("big-cfg/.git/config", &big_config);
        assert_eq!(issue_repo_of(&scratch.0.join("big-cfg")), None);
    }

    #[test]
    fn non_regular_files_are_refused_before_open() {
        let scratch = Scratch::new();
        // A directory at `config` or `commondir` is not a regular file.
        let cfg_dir = scratch.0.join("dir-cfg/.git/config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        assert_eq!(read_capped(&cfg_dir, MAX_CONFIG_BYTES), None);
        assert_eq!(issue_repo_of(&scratch.0.join("dir-cfg")), None);

        let common_dir = scratch.0.join("dir-common/.git/commondir");
        std::fs::create_dir_all(&common_dir).unwrap();
        scratch.write("dir-common/.git/config", ACME);
        assert_eq!(issue_repo_of(&scratch.0.join("dir-common")), None);

        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let fifo_root = scratch.0.join("fifo-repo/.git");
            std::fs::create_dir_all(&fifo_root).unwrap();
            let fifo = fifo_root.join("config");
            let c_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
            // SAFETY: Creating a FIFO in our private scratch directory.
            assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
            assert_eq!(read_capped(&fifo, MAX_CONFIG_BYTES), None);
            assert_eq!(issue_repo_of(&scratch.0.join("fifo-repo")), None);
        }
    }

    #[test]
    fn owned_by_current_user_accepts_own_dir_and_rejects_system_dir() {
        let scratch = Scratch::new();
        assert!(owned_by_current_user(&scratch.0));

        #[cfg(windows)]
        {
            let sys = Path::new(r"C:\Windows\System32");
            if sys.exists() {
                assert!(
                    !owned_by_current_user(sys),
                    "System32 should not be reported as owned by the current user"
                );
            }
        }
        #[cfg(unix)]
        {
            // SAFETY: `geteuid` has no preconditions.
            if unsafe { libc::geteuid() } != 0 {
                assert!(!owned_by_current_user(Path::new("/")));
            }
        }
    }

    #[test]
    fn symlink_to_network_path_is_refused() {
        let scratch = Scratch::new();
        let link = scratch.0.join("net-link/.git");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink("//attacker.example/share/.git", &link).is_ok();
        #[cfg(windows)]
        let created =
            std::os::windows::fs::symlink_dir(r"\\attacker.example\share\.git", &link).is_ok();
        #[cfg(not(any(unix, windows)))]
        let created = false;
        if created {
            assert!(symlink_points_to_network(&link));
            assert_eq!(issue_repo_of(&scratch.0.join("net-link")), None);
        }
        // Regular local directories are never flagged as network symlinks.
        let local_git = scratch.0.join("local/.git");
        std::fs::create_dir_all(&local_git).unwrap();
        assert!(!symlink_points_to_network(&local_git));
    }

    #[test]
    fn a_pointer_to_a_network_share_is_never_followed() {
        let scratch = Scratch::new();
        scratch.write("share/.git", "gitdir: //attacker.example/share/.git\n");
        assert_eq!(issue_repo_of(&scratch.0.join("share")), None);
        scratch.write("common/.git/commondir", r"\\attacker.example\share");
        scratch.write("common/.git/config", ACME);
        assert_eq!(issue_repo_of(&scratch.0.join("common")), None);
        assert_eq!(issue_repo_of(Path::new("//attacker.example/share/x")), None);
    }

    #[test]
    #[cfg(windows)]
    fn a_verbatim_drive_path_is_local() {
        let scratch = Scratch::new();
        scratch.write("main/.git/config", ACME);
        let verbatim = std::fs::canonicalize(scratch.0.join("main")).unwrap();
        assert!(verbatim.to_string_lossy().starts_with(r"\\?\"));
        assert_eq!(issue_repo_of(&verbatim), repo("acme", "widgets"));
    }
}
