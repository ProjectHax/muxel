//! Where a link in rendered Markdown goes.
//!
//! Anybody can have written the Markdown: a README in a cloned repository, an
//! agent, a model. So only a web page or a mail address goes to the system. A file
//! is worked out from the folder of the document, as a repository host does it, and
//! everything else is refused. Paths are text here and not `Path`, because the
//! document can be on a remote host with other rules than this computer's.

/// What a click on a link does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkdownLink {
    /// A web page or a mail address, for the system to open.
    System,
    /// A place in the same document.
    Here,
    /// A file on the document's computer, with `/` between folders, and the line in
    /// it, counted from 1.
    File { path: String, line: Option<u32> },
    /// Another scheme, a network share, or a file when the document has no folder.
    Refused,
}

/// Where `href` goes from a document in `folder`, an absolute path or, on a remote
/// host, one that starts in the user's home folder there. This never
/// looks at the disk: on Windows, asking for a file on a share already signs in to
/// that computer.
pub fn resolve(href: &str, folder: Option<&str>) -> MarkdownLink {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return MarkdownLink::Here;
    }
    if ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| strip_scheme(href, scheme).is_some())
    {
        return MarkdownLink::System;
    }
    folder
        .and_then(|folder| resolve_file(href, folder))
        .unwrap_or(MarkdownLink::Refused)
}

fn strip_scheme<'a>(text: &'a str, scheme: &str) -> Option<&'a str> {
    let start = text.get(..scheme.len())?;
    start
        .eq_ignore_ascii_case(scheme)
        .then(|| &text[scheme.len()..])
}

fn resolve_file(href: &str, folder: &str) -> Option<MarkdownLink> {
    let (rest, fragment) = href.split_once('#').unwrap_or((href, ""));
    // A query means nothing to a file (`shot.png?raw=true`).
    let rest = rest.split_once('?').map_or(rest, |(path, _)| path);
    // Authors on Windows write `..\src\main.rs`.
    let decoded = percent_decode(rest)?.replace('\\', "/");
    let written = match strip_scheme(&decoded, "file://") {
        Some(url) => {
            let path = strip_scheme(url, "localhost").unwrap_or(url);
            // What isn't `/` here names another computer.
            let path = path.strip_prefix('/')?;
            if has_drive(path) {
                path
            } else {
                &decoded[decoded.len() - path.len() - 1..]
            }
        }
        None => decoded.as_str(),
    };
    let (written, line) = split_line(written);
    let from_drive = has_drive(written);
    // Any other colon is a scheme, `C:notes.md`, or a hidden stream of a file.
    let after_drive = if from_drive { &written[2..] } else { written };
    if after_drive.contains(':') || after_drive.starts_with("//") {
        return None;
    }

    let windows = has_drive(folder) || folder.starts_with(r"\\");
    if from_drive && !windows {
        return None;
    }
    let mut folder = folder.to_string();
    if windows {
        folder = folder.replace('\\', "/");
        // A canonical path: `\\?\C:\repo` or `\\?\UNC\server\share\repo`.
        if let Some(plain) = folder.strip_prefix("//?/") {
            folder = match plain.strip_prefix("UNC/") {
                Some(share) => format!("//{share}"),
                None => plain.to_string(),
            };
        }
    }
    // What `..` can't leave: the drive, or the share the document is on.
    let root = if has_drive(&folder) {
        2
    } else if windows {
        let mut slashes = folder.match_indices('/').map(|(at, _)| at).skip(3);
        slashes.next().unwrap_or(folder.len())
    } else {
        0
    };
    let (root, below) = folder.split_at(root);
    let (root, path) = if from_drive {
        (&written[..2], after_drive.to_string())
    } else if written.starts_with('/') {
        (root, written.to_string())
    } else {
        (root, format!("{below}/{written}"))
    };
    // A remote project's folder can be relative, as in `projects/app`.
    let start = if root.is_empty() && !path.starts_with('/') {
        ""
    } else {
        "/"
    };
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    Some(MarkdownLink::File {
        path: format!("{root}{start}{}", parts.join("/")),
        line: line.or_else(|| fragment_line(fragment)),
    })
}

/// Whether `path` starts with a Windows drive, as in `C:/notes.md`.
fn has_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

/// The line in `src/main.rs:42` or `src/main.rs:42:7`, as agents and compilers write
/// one. `tel:5551234` is a scheme.
fn split_line(path: &str) -> (&str, Option<u32>) {
    let split = |path| {
        let (file, number) = str::rsplit_once(path, ':')?;
        Some((file, number.parse::<u32>().ok()?))
    };
    match split(path).map(|(file, last)| split(file).unwrap_or((file, last))) {
        Some((file, line)) if file.contains(['.', '/']) => (file, Some(line)),
        _ => (path, None),
    }
}

/// The first line in `#L10`, `#L10C5` or `#L10-L20`.
fn fragment_line(fragment: &str) -> Option<u32> {
    let lines = fragment.strip_prefix('L')?;
    let end = lines.find(|c: char| !c.is_ascii_digit());
    lines[..end.unwrap_or(lines.len())].parse().ok()
}

/// Decode `%20` and the like. A `%` without two hex digits stays as it is written.
/// `None` when the result isn't text.
fn percent_decode(text: &str) -> Option<String> {
    let hex = |byte: u8| char::from(byte).to_digit(16);
    let mut out = Vec::new();
    let mut rest = text.as_bytes();
    while let [byte, after @ ..] = rest {
        let escaped = match after {
            [high, low, ..] if *byte == b'%' => hex(*high).zip(hex(*low)),
            _ => None,
        };
        if let Some((high, low)) = escaped {
            out.push((high * 16 + low) as u8);
            rest = &after[2..];
        } else {
            out.push(*byte);
            rest = after;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::{MarkdownLink, resolve};

    const UNIX: &str = "/repo/docs";
    /// As `canonicalize` gives them.
    const WINDOWS: &str = r"\\?\C:\repo\docs";
    const SHARE: &str = r"\\?\UNC\nas\work\docs";

    #[test]
    fn a_file_link_starts_at_the_documents_folder() {
        for (folder, href, path, line) in [
            (UNIX, "setup.md", "/repo/docs/setup.md", None),
            (UNIX, "./a/../setup.md#install", "/repo/docs/setup.md", None),
            (UNIX, "../../../etc/hosts", "/etc/hosts", None),
            (UNIX, "/var/notes.md", "/var/notes.md", None),
            (UNIX, "my notes.md", "/repo/docs/my notes.md", None),
            (UNIX, "my%20notes.md", "/repo/docs/my notes.md", None),
            (UNIX, "100%.md", "/repo/docs/100%.md", None),
            (UNIX, "shot.png?raw=true", "/repo/docs/shot.png", None),
            (UNIX, r"..\src\main.rs", "/repo/src/main.rs", None),
            (UNIX, "../a.rs#L10-L20", "/repo/a.rs", Some(10)),
            (UNIX, "../a.rs#L10C5", "/repo/a.rs", Some(10)),
            (UNIX, "a.rs:42", "/repo/docs/a.rs", Some(42)),
            (UNIX, "a.rs:42:7", "/repo/docs/a.rs", Some(42)),
            (UNIX, "file:///var/my%20notes.md", "/var/my notes.md", None),
            (UNIX, "FILE://localhost/var/a.md", "/var/a.md", None),
            // A program is a file like any other here. Nothing starts it.
            (WINDOWS, "tool.exe", "C:/repo/docs/tool.exe", None),
            (WINDOWS, "../../../../a.md", "C:/a.md", None),
            (WINDOWS, "/a.md", "C:/a.md", None),
            (WINDOWS, "D:/notes/a.md:3", "D:/notes/a.md", Some(3)),
            (WINDOWS, "D:/notes/a.md:3:9", "D:/notes/a.md", Some(3)),
            (WINDOWS, r"D:\notes\a.md", "D:/notes/a.md", None),
            (WINDOWS, "file:///D:/notes/a.md", "D:/notes/a.md", None),
            // A remote project whose folder starts in the home folder there.
            ("app/docs", "../a.md", "app/a.md", None),
            ("app/docs", "/etc/hosts", "/etc/hosts", None),
            // A project on a share keeps its own links, and only on that share.
            (SHARE, "setup.md", "//nas/work/docs/setup.md", None),
            (SHARE, "../../../a.md", "//nas/work/a.md", None),
        ] {
            let file = MarkdownLink::File {
                path: path.into(),
                line,
            };
            assert_eq!(resolve(href, Some(folder)), file, "{href} in {folder}");
        }
    }

    #[test]
    fn only_the_web_and_mail_go_to_the_system() {
        for href in [
            "https://a.example",
            " HTTP://a.example",
            "mailto:a@b.example",
        ] {
            assert_eq!(resolve(href, None), MarkdownLink::System, "{href}");
            assert_eq!(resolve(href, Some(UNIX)), MarkdownLink::System, "{href}");
        }
        for href in [
            r"\\server\share\a.md",
            "//server/share/a.md",
            r"/\server\share\a.md",
            "%5C%5Cserver%5Cshare%5Ca.md",
            "file://server/share/a.md",
            "file:////server/share/a.md",
            r"file:\\server\share\a.md",
            r"\\?\UNC\server\share\a.md",
            r"\\.\pipe\a",
            "javascript:alert(1)",
            "JavaScript:1",
            "ms-settings:privacy",
            "vscode://file/a",
            "muxel://a",
            "data:text/html,hi",
            "tel:5551234",
            "tel:555:1234",
            "https:a.example",
            "C:a.md",
            "a.md:stream",
            "%FF.md",
        ] {
            for folder in [None, Some(UNIX), Some(WINDOWS), Some(SHARE)] {
                let link = resolve(href, folder);
                assert_eq!(link, MarkdownLink::Refused, "{href} in {folder:?}");
            }
        }
        // A drive on a host that has none, and files with no folder to start from.
        for (href, folder) in [("C:/a.md", Some(UNIX)), ("a.md", None), ("/a.md", None)] {
            let link = resolve(href, folder);
            assert_eq!(link, MarkdownLink::Refused, "{href} in {folder:?}");
        }
    }

    #[test]
    fn a_heading_alone_stays_in_the_document() {
        assert_eq!(resolve("#install", Some(UNIX)), MarkdownLink::Here);
        assert_eq!(resolve("", None), MarkdownLink::Here);
    }
}
