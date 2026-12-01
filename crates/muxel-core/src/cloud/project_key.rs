//! Portable project identity. A loop names its project by a per-install UUID;
//! across devices the same project is recognised by its git remote (plus the
//! subdirectory within the repository), falling back to its name.

/// Normalise a git remote URL so the HTTPS and SSH spellings of one repository
/// compare equal: `git@github.com:Org/Repo.git`, `ssh://git@github.com/org/repo`
/// and `https://github.com/org/repo/` all become `github.com/org/repo`.
pub fn normalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let rest = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        rest
    } else if let Some((userhost, path)) = url.split_once(':') {
        // scp-like `user@host:path` — but not a Windows drive (`C:\…`).
        if userhost.len() <= 1 || userhost.contains('/') {
            return None;
        }
        return normalize_remote(&format!("ssh://{userhost}/{path}"));
    } else {
        return None;
    };
    let rest = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
    let (host, path) = rest.split_once('/')?;
    let host = host.split(':').next()?.to_ascii_lowercase();
    let path = path
        .trim_matches('/')
        .trim_end_matches(".git")
        .trim_matches('/')
        .to_ascii_lowercase();
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("{host}/{path}"))
}

/// The portable key of a project: `git:<remote>[#<subdir>]` when it has a
/// remote, else `name:<lowercased name>`.
pub fn project_key(remote_url: Option<&str>, subdir: &str, name: &str) -> String {
    if let Some(remote) = remote_url.and_then(normalize_remote) {
        let sub = subdir.trim_matches(['/', '\\']).replace('\\', "/");
        if sub.is_empty() {
            format!("git:{remote}")
        } else {
            format!("git:{remote}#{sub}")
        }
    } else {
        format!("name:{}", name.trim().to_lowercase())
    }
}

/// A readable project name for a key no local project matches, so a synced item
/// can say which project it wants. `name:<name>` gives the name; `git:<remote>`
/// gives the last path segment of the remote without `.git`, followed by
/// `#<subdir>` when the key carries one. Anything else is returned as it is.
pub fn name_from_key(key: &str) -> String {
    let key = key.trim();
    if let Some(name) = key.strip_prefix("name:") {
        return name.trim().to_string();
    }
    let Some(rest) = key.strip_prefix("git:") else {
        return key.to_string();
    };
    let (remote, subdir) = match rest.split_once('#') {
        Some((remote, subdir)) => (remote, subdir.trim_matches('/')),
        None => (rest, ""),
    };
    let last = remote
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let last = last.strip_suffix(".git").unwrap_or(last);
    if subdir.is_empty() {
        last.to_string()
    } else {
        format!("{last}#{subdir}")
    }
}

/// Resolve a key against local projects `(key, id)`. A git key also matches a
/// project by name as a last resort only when the key carries none.
pub fn resolve<'a, I>(key: &str, local: I) -> Option<uuid::Uuid>
where
    I: IntoIterator<Item = (&'a str, uuid::Uuid)>,
{
    local.into_iter().find(|(k, _)| *k == key).map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::{name_from_key, normalize_remote, project_key};

    #[test]
    fn spellings_of_one_repo_agree() {
        let want = Some("github.com/org/repo".to_string());
        assert_eq!(normalize_remote("git@github.com:Org/Repo.git"), want);
        assert_eq!(normalize_remote("ssh://git@github.com/org/repo"), want);
        assert_eq!(normalize_remote("https://github.com/org/repo/"), want);
        assert_eq!(
            normalize_remote("https://user:pw@github.com:443/org/repo.git"),
            want
        );
    }

    #[test]
    fn non_remotes_are_rejected() {
        assert_eq!(normalize_remote(""), None);
        assert_eq!(normalize_remote("/srv/git/repo"), None);
        assert_eq!(normalize_remote("C:\\repos\\x"), None);
        assert_eq!(normalize_remote("file:///srv/repo"), None);
    }

    #[test]
    fn keys() {
        assert_eq!(
            project_key(Some("git@github.com:o/r.git"), "", "R"),
            "git:github.com/o/r"
        );
        assert_eq!(
            project_key(Some("git@github.com:o/r.git"), "crates\\app/", "R"),
            "git:github.com/o/r#crates/app"
        );
        assert_eq!(project_key(None, "", " My App "), "name:my app");
    }

    #[test]
    fn a_name_key_names_itself() {
        assert_eq!(name_from_key("name:foo"), "foo");
        assert_eq!(name_from_key("name:my app"), "my app");
        assert_eq!(name_from_key("name: padded "), "padded");
        assert_eq!(name_from_key("name:"), "");
    }

    #[test]
    fn a_git_key_is_named_by_its_repository() {
        assert_eq!(name_from_key("git:github.com/o/r"), "r");
        assert_eq!(name_from_key("git:github.com/org/my-repo"), "my-repo");
        // Not just normalized keys: a stray `.git` or trailing slash goes too.
        assert_eq!(name_from_key("git:github.com/o/r.git"), "r");
        assert_eq!(name_from_key("git:github.com/o/r/"), "r");
        assert_eq!(name_from_key("git:github.com/o/r.git/"), "r");
        // A host with no path is its own name.
        assert_eq!(name_from_key("git:example.com"), "example.com");
    }

    #[test]
    fn a_git_key_with_a_subdirectory_keeps_it() {
        assert_eq!(
            name_from_key("git:github.com/o/r#crates/app"),
            "r#crates/app"
        );
        assert_eq!(name_from_key("git:github.com/o/r.git#web"), "r#web");
        assert_eq!(name_from_key("git:github.com/o/r#/web/"), "r#web");
        // An empty subdirectory is none.
        assert_eq!(name_from_key("git:github.com/o/r#"), "r");
    }

    #[test]
    fn names_derived_from_the_keys_this_module_makes() {
        let key = project_key(Some("git@github.com:Org/Repo.git"), "pkg/a", "Repo");
        assert_eq!(name_from_key(&key), "repo#pkg/a");
        let key = project_key(None, "", " My App ");
        assert_eq!(name_from_key(&key), "my app");
    }

    #[test]
    fn a_key_of_no_known_kind_is_returned_as_it_is() {
        assert_eq!(name_from_key("something-else"), "something-else");
        assert_eq!(name_from_key("  spaced  "), "spaced");
        assert_eq!(name_from_key(""), "");
    }
}
