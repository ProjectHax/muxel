//! The local theme command and the single name comparison used for files and bundles.

use super::{CliCommand, Command};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(super) const VERSION: u32 = 16;

pub(super) const HELP: &str = "\
usage: muxel ctl theme                         show the active name and source
       muxel ctl theme NAME                    follow a bundled theme
       muxel ctl theme --file PATH [NAME]      follow a theme in a JSON theme set
       muxel ctl theme --clear                 use the theme from Settings

Names ignore case, spaces and hyphens. Quote names with spaces. Give NAME
when the file has multiple themes. A file can contain up to 16 themes and
be at most 1 MiB. Run the command again after editing a file. Muxel also
reads it again at startup. Pick a theme in Settings or use --clear to
remove the local choice. Requires a running muxel with Outside control
enabled and support for theme (protocol v16).";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ThemeRequest {
    Show,
    Clear,
    Follow(ThemeChoice),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum ThemeChoice {
    Bundled { name: String },
    File { path: PathBuf, name: Option<String> },
}

/// Stored locally, separate from the synced appearance.
#[derive(Serialize, Deserialize)]
pub struct Selection {
    /// A hook can write new colours to the same path and select it again.
    pub revision: uuid::Uuid,
    pub choice: ThemeChoice,
}

pub(super) fn parse(args: &[String]) -> Result<CliCommand, String> {
    let word = |s: &String| !s.is_empty() && !s.starts_with("--");
    let request = match args {
        [] => ThemeRequest::Show,
        [flag] if flag == "--clear" => ThemeRequest::Clear,
        [name] if word(name) => ThemeRequest::Follow(ThemeChoice::Bundled { name: name.clone() }),
        [flag, path, rest @ ..]
            if flag == "--file" && word(path) && rest.len() <= 1 && rest.iter().all(word) =>
        {
            ThemeRequest::Follow(ThemeChoice::File {
                path: path.into(),
                name: rest.first().cloned(),
            })
        }
        _ => return Err(HELP.into()),
    };
    Ok(CliCommand::Request(Command::Theme { request }))
}

fn key(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, ' ' | '-'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Return the one matching entry, preserving duplicate names for ambiguity checks.
pub fn select(names: &[&str], requested: Option<&str>) -> Result<usize, String> {
    if names.is_empty() {
        return Err("no themes in this theme set".into());
    }
    let reason = match requested {
        None if names.len() == 1 => return Ok(0),
        None => "choose a theme by name".to_string(),
        Some(name) => {
            let wanted = key(name);
            let mut matches = names.iter().enumerate().filter(|(_, n)| key(n) == wanted);
            match (matches.next(), matches.next()) {
                (Some((index, _)), None) => return Ok(index),
                (None, _) => format!("unknown theme {name:?}"),
                _ => format!("ambiguous theme {name:?}"),
            }
        }
    };
    Err(format!("{reason}. Available themes: {}", names.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::select;

    #[test]
    fn ctl_theme_needs_one_unambiguous_name_even_for_an_exact_spelling() {
        let names = ["Tokyo Night", "Tokyo Moon"];
        assert_eq!(select(&names, Some("toKYo-night")), Ok(0));
        for requested in [None, Some("Tokyo_Night"), Some("moon")] {
            let error = select(&names, requested).unwrap_err();
            assert!(error.contains("Tokyo Night, Tokyo Moon"), "{error}");
        }
        assert!(
            select(&["Desk", "D-esk"], Some("Desk"))
                .unwrap_err()
                .contains("ambiguous")
        );
    }
}
