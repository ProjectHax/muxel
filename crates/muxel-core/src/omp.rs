//! Oh My Pi (`omp`): where it keeps its conversations.
//!
//! omp writes a conversation to `<sessions>/<folder per cwd>/<time>_<id>.jsonl`,
//! and only once it has a message. Resuming an id it never wrote fails
//! (`Session "<id>" not found.`), so muxel looks for the file before passing
//! `--resume`.

use std::path::{Path, PathBuf};

/// Whether `program` runs omp, by its executable's name.
pub fn is_program(program: Option<&str>) -> bool {
    program.and_then(crate::agent::program_stem).as_deref() == Some("omp")
}

/// The folder omp keeps conversations in, for a launch with `args` under the
/// variables `var` reads (the pane's own first, then muxel's). omp keeps them
/// under `$PI_CODING_AGENT_DIR`, else `$XDG_DATA_HOME/omp` when that folder
/// exists (`is_dir`), else `~/.omp/agent`. `None` when the launch picks a store
/// muxel doesn't follow: a profile, a session folder, a renamed config folder,
/// or a relative path.
pub fn sessions_dir(
    home: &Path,
    args: &[String],
    var: impl Fn(&str) -> Option<String>,
    is_dir: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let elsewhere = args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| matches!(arg.split('=').next(), Some("--session-dir" | "--profile")));
    let var = |key: &str| var(key).filter(|value| !value.trim().is_empty());
    if elsewhere || var("PI_PROFILE").is_some() || var("PI_CONFIG_DIR").is_some() {
        return None;
    }
    if let Some(agent) = var("PI_CODING_AGENT_DIR") {
        let agent = PathBuf::from(agent);
        return agent.is_absolute().then(|| agent.join("sessions"));
    }
    if let Some(data) = var("XDG_DATA_HOME").map(PathBuf::from) {
        let omp = data.join("omp");
        if data.is_absolute() && is_dir(&omp) {
            return Some(omp.join("sessions"));
        }
    }
    home.is_absolute()
        .then(|| home.join(".omp").join("agent").join("sessions"))
}

/// Whether a file named `name` in a sessions folder holds conversation `id`:
/// `<time>_<id>.jsonl`.
pub fn is_session_file(name: &str, id: &str) -> bool {
    !id.is_empty()
        && name
            .strip_suffix(".jsonl")
            .and_then(|stem| stem.strip_suffix(id))
            .is_some_and(|time| time.len() > 1 && time.ends_with('_'))
}

#[cfg(test)]
mod tests {
    use super::{is_program, is_session_file, sessions_dir};
    use std::path::{Path, PathBuf};

    const ID: &str = "3294a881-6a79-4595-902f-4d26da32b718";

    /// `path` made absolute on this platform: Windows needs a drive.
    fn abs(path: &str) -> String {
        if cfg!(windows) && path.starts_with('/') {
            format!("C:{path}")
        } else {
            path.to_string()
        }
    }

    fn at(path: &str) -> Option<PathBuf> {
        Some(PathBuf::from(abs(path)))
    }

    fn dir(args: &[&str], vars: &[(&str, &str)], dirs: &[&str]) -> Option<PathBuf> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        sessions_dir(
            Path::new(&abs("/home/me")),
            &args,
            |key| {
                vars.iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| abs(value))
            },
            |path| dirs.iter().any(|dir| Path::new(&abs(dir)) == path),
        )
    }

    #[test]
    fn omp_is_matched_by_its_executable_name() {
        for program in ["omp", "/home/me/.local/bin/omp", "OMP.EXE", "omp.cmd"] {
            assert!(is_program(Some(program)), "{program}");
        }
        for program in [None, Some("pi"), Some("omp-wrapper"), Some("/opt/omp/")] {
            assert!(!is_program(program), "{program:?}");
        }
    }

    #[test]
    fn sessions_live_under_the_agent_folder_by_default() {
        assert_eq!(dir(&[], &[], &[]), at("/home/me/.omp/agent/sessions"));
        // A model flag, or a positional after `--`, changes nothing. Nor does
        // `--no-session`: omp then saves nothing, which the store shows.
        assert_eq!(
            dir(
                &["--no-session", "--model", "opus", "--", "--profile"],
                &[],
                &[]
            ),
            at("/home/me/.omp/agent/sessions")
        );
    }

    #[test]
    fn the_agent_folder_variable_and_an_existing_xdg_data_folder_move_them() {
        assert_eq!(
            dir(&[], &[("PI_CODING_AGENT_DIR", "/agent")], &["/data/omp"]),
            at("/agent/sessions")
        );
        assert_eq!(
            dir(&[], &[("XDG_DATA_HOME", "/data")], &["/data/omp"]),
            at("/data/omp/sessions")
        );
        assert_eq!(
            dir(&[], &[("XDG_DATA_HOME", "/data")], &[]),
            at("/home/me/.omp/agent/sessions"),
            "omp uses XDG_DATA_HOME only once its folder exists"
        );
        assert_eq!(
            dir(&[], &[("PI_CODING_AGENT_DIR", " ")], &[]),
            at("/home/me/.omp/agent/sessions"),
            "an empty variable is unset"
        );
    }

    #[test]
    fn a_store_muxel_does_not_follow_is_unknown() {
        for args in [
            &["--session-dir", "/s"][..],
            &["--session-dir=/s"],
            &["--profile", "work"],
        ] {
            assert_eq!(dir(args, &[], &[]), None, "{args:?}");
        }
        for var in [
            ("PI_PROFILE", "work"),
            ("PI_CONFIG_DIR", ".omp-work"),
            ("PI_CODING_AGENT_DIR", "relative/agent"),
        ] {
            assert_eq!(dir(&[], &[var], &[]), None, "{var:?}");
        }
    }

    #[test]
    fn a_session_file_names_its_conversation_after_the_time() {
        assert!(is_session_file(
            &format!("2026-12-14T18-59-03-008Z_{ID}.jsonl"),
            ID
        ));
        for name in [
            format!("{ID}.jsonl"),
            format!("_{ID}.jsonl"),
            format!("2026-12-14T18-59-03-008Z_{ID}.json"),
            format!("2026-12-14T18-59-03-008Z_x{ID}.jsonl"),
            "2026-12-14T18-59-03-008Z_.jsonl".to_string(),
        ] {
            assert!(!is_session_file(&name, ID), "{name}");
        }
        assert!(!is_session_file("2026_.jsonl", ""));
    }
}
