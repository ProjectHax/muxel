//! OSC 133 prompt and command-start marks for interactive Windows PowerShell.

/// The wrapper's final prompt mark prefixes, each followed by its launch token.
pub const BUSY_MARK: &str = "133;B;muxel=busy;";
pub const IDLE_MARK: &str = "133;B;muxel=idle;";
pub const TOKEN_LEN: usize = 32;
pub type PromptToken = [u8; TOKEN_LEN];

#[derive(Debug, PartialEq, Eq)]
pub struct PromptLaunch {
    pub args: Vec<String>,
    pub token: PromptToken,
}

// The text is one Windows argv element. It needs no double quotes or user input.
const POWERSHELL_WRAP: &str = include_str!("prompt_marks.ps1");

/// Arguments to append for an interactive PowerShell prompt. Exact argv,
/// script, command and unknown argument forms keep their original arguments.
pub fn for_launch(program: &str, args: &[String], literal_argv: bool) -> Option<PromptLaunch> {
    if literal_argv {
        return None;
    }
    let leaf = program
        .trim()
        .rsplit(['/', '\\'])
        .next()?
        .to_ascii_lowercase();
    if !matches!(
        leaf.strip_suffix(".exe").unwrap_or(&leaf),
        "powershell" | "pwsh"
    ) {
        return None;
    }
    let mut rest = args.iter().map(|arg| arg.to_ascii_lowercase());
    let mut no_exit = false;
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-executionpolicy" | "-ep" | "-ex" | "-exec" => {
                rest.next()?;
            }
            "-noexit" | "-noe" => no_exit = true,
            "-nologo" | "-nol" | "-noprofile" | "-nop" | "-mta" | "-sta" | "-login" | "-l"
            | "-interactive" | "-i" => {}
            _ => return None,
        }
    }
    let mut added = Vec::new();
    if !no_exit {
        added.push("-NoExit".into());
    }
    let token = uuid::Uuid::new_v4().simple().to_string();
    added.push("-Command".into());
    added.push(POWERSHELL_WRAP.replace("__MUXEL_PROMPT_TOKEN__", &token));
    Some(PromptLaunch {
        args: added,
        token: token.into_bytes().try_into().expect("32-digit UUID"),
    })
}

#[cfg(test)]
mod tests {
    use super::for_launch;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn interactive_powershell_launches_append_prompt_marks() {
        for program in [
            "powershell.exe",
            "pwsh",
            r"C:\Program Files\PowerShell\7\PWSH.EXE",
            "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
        ] {
            let added = for_launch(program, &[], false)
                .expect("interactive PowerShell")
                .args;
            assert_eq!(&added[..2], &["-NoExit", "-Command"]);
            assert_eq!(added.len(), 3);
        }
        for switch in [
            "-NoLogo",
            "-NoL",
            "-NoProfile",
            "-NoP",
            "-Mta",
            "-Sta",
            "-Login",
            "-L",
            "-Interactive",
            "-I",
        ] {
            let added = for_launch("pwsh", &args(&[switch]), false)
                .expect(switch)
                .args;
            assert_eq!(&added[..2], &["-NoExit", "-Command"]);
        }
        for switch in ["-ExecutionPolicy", "-Ep", "-Ex", "-Exec"] {
            let added = for_launch("pwsh", &args(&[switch, "Bypass", "-NoP"]), false)
                .expect(switch)
                .args;
            assert_eq!(&added[..2], &["-NoExit", "-Command"]);
        }
        for switch in ["-NoExit", "-NoE"] {
            let added = for_launch("pwsh", &args(&[switch]), false)
                .expect(switch)
                .args;
            assert_eq!(added[0], "-Command");
            assert_eq!(added.len(), 2);
        }
    }

    #[test]
    fn interactive_powershell_uses_plain_command_text_with_a_launch_token() {
        let first = for_launch("pwsh", &[], false).unwrap();
        let second = for_launch("pwsh", &[], false).unwrap();
        assert_eq!(&first.args[..2], &["-NoExit", "-Command"]);
        assert!(!first.args[2].contains('"'));
        assert!(first.token.iter().all(u8::is_ascii_hexdigit));
        assert!(first.args[2].contains(std::str::from_utf8(&first.token).unwrap()));
        assert_ne!(first.token, second.token);
    }

    #[test]
    fn powershell_scripted_and_exact_launches_keep_their_argv() {
        for scripted in [
            &["-Command", "Get-Date"][..],
            &["-c", "dir"],
            &["-File", "setup.ps1"],
            &["-EncodedCommand", "AAAA"],
            &["script.ps1"],
            &["-NoExit", "-Command", "Import-Module x"],
            &["-NonInteractive"],
            &["-ExecutionPolicy"],
        ] {
            assert_eq!(
                for_launch("pwsh", &args(scripted), false),
                None,
                "{scripted:?}"
            );
        }
        assert_eq!(for_launch("pwsh", &[], true), None);
        assert_eq!(
            for_launch("powershell.exe", &args(&["-NoLogo"]), true),
            None
        );
    }

    #[test]
    fn other_programs_are_not_marked() {
        for program in [
            "cmd.exe",
            "bash.exe",
            "ssh",
            "wsl.exe",
            "codex.cmd",
            "python",
            "",
        ] {
            assert_eq!(for_launch(program, &[], false), None, "{program}");
        }
    }
}
