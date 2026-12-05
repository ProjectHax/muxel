//! Interpret the work that closing a terminal could interrupt.

use crate::AgentActivityState;
use crate::control::AgentState;
use crate::recoverable_close::{CloseEvidence, PromptLine, ShellReading};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub level: AgentActivityState,
    pub source: CloseEvidence,
    pub attributable: bool,
    pub background: bool,
    pub startup_working: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellFacts {
    pub reading: ShellReading,
    /// A command-start mark or a submission at a marked prompt.
    pub command_started: bool,
    /// `None` means the process inspection could not establish an answer.
    pub child: Option<bool>,
    /// Only a direct Unix default shell can establish a prompt by foreground ownership.
    pub prompt_by_foreground: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneFacts {
    NotRunning,
    Failed,
    Starting,
    Exited,
    Job(Option<Report>),
    Agent(Report),
    Shell {
        facts: ShellFacts,
        via_client: bool,
        report: Option<Report>,
    },
}

/// The status, evidence and attribution shared by close admission and expiry.
pub fn close_reading(facts: &PaneFacts) -> (AgentState, CloseEvidence, bool) {
    use AgentState as State;
    use CloseEvidence as Evidence;
    match *facts {
        PaneFacts::NotRunning => (State::NotRunning, Evidence::Process, true),
        PaneFacts::Failed => (State::Failed, Evidence::Process, true),
        PaneFacts::Starting => (State::Starting, Evidence::Process, true),
        PaneFacts::Exited => (State::Exited, Evidence::Process, true),
        PaneFacts::Job(Some(report)) if report.source == Evidence::Program => agent_work(report),
        PaneFacts::Job(_) => (State::Working, Evidence::Job, true),
        PaneFacts::Agent(report) => agent_work(report),
        PaneFacts::Shell {
            facts,
            via_client,
            report,
        } => {
            let shell = shell_work(facts, via_client);
            if let Some(report) = report {
                let agent = agent_work(report);
                // A report can outlive the program that wrote it. Only an
                // independently verified prompt can corroborate reported rest.
                if shell.0 != State::Working
                    && (!report.attributable
                        || matches!(agent.0, State::Working | State::Blocked)
                        || shell.1 == Evidence::ShellPrompt
                            && matches!(
                                agent,
                                (
                                    State::Idle | State::Done,
                                    Evidence::Program
                                        | Evidence::Hook
                                        | Evidence::Title
                                        | Evidence::Screen,
                                    true,
                                )
                            ))
                {
                    return agent;
                }
            }
            shell
        }
    }
}

fn agent_work(report: Report) -> (AgentState, CloseEvidence, bool) {
    use AgentActivityState as Level;
    use AgentState as State;
    use CloseEvidence as Evidence;
    if !report.attributable {
        let state = match report.level {
            Level::Working => State::Working,
            Level::Blocked => State::Blocked,
            _ => State::Idle,
        };
        return (state, Evidence::Settling, false);
    }
    if report.startup_working && !report.background {
        return (State::Idle, Evidence::StartupReport, true);
    }
    if report.level != Level::Blocked
        && (report.source == Evidence::Background
            || report.background && matches!(report.level, Level::Idle | Level::Done))
    {
        return (State::Working, Evidence::Background, true);
    }
    let state = match report.level {
        Level::Working => State::Working,
        Level::Blocked => State::Blocked,
        Level::Done => State::Done,
        Level::Idle => State::Idle,
    };
    (state, report.source, true)
}

fn shell_work(shell: ShellFacts, via_client: bool) -> (AgentState, CloseEvidence, bool) {
    use AgentState as State;
    use CloseEvidence as Evidence;
    let reading = shell.reading;
    if reading.at_prompt && reading.busy {
        return (State::Working, Evidence::Background, true);
    }
    if shell.command_started && !reading.at_prompt || shell.child == Some(true) {
        return (State::Working, Evidence::Command, true);
    }
    if !reading.at_prompt && (reading.prompt_expected || via_client || shell.child.is_none()) {
        return (State::Idle, Evidence::UnobservableWork, true);
    }
    if shell.child.is_none() {
        return (State::Idle, Evidence::UncheckedChild, true);
    }
    if !reading.at_prompt {
        let evidence = if shell.prompt_by_foreground && reading.line == PromptLine::Empty {
            Evidence::ShellPrompt
        } else {
            Evidence::UnmarkedPrompt
        };
        return (State::Idle, evidence, true);
    }
    let evidence = match reading.line {
        PromptLine::Text => Evidence::UnsentLine,
        PromptLine::Unchecked => Evidence::UncheckedLine,
        PromptLine::Empty => Evidence::ShellPrompt,
    };
    (State::Idle, evidence, true)
}

fn client_name(name: &str) -> bool {
    matches!(name, "ssh" | "sshpass" | "tmux" | "wsl")
}

/// The close-relevant part of effective argv. A live launch need not retain
/// argument values to tell a shell, a job, and a transport apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchWork {
    Agent,
    Shell,
    DefaultShell,
    Job,
    JobUntilPrompt,
    Client,
}

/// Classify the launch before using its status coverage. For a shell that
/// stays open after a startup command, a marked prompt proves it returned.
pub fn non_agent_facts(
    launch: LaunchWork,
    report: Option<Report>,
    read_shell: impl FnOnce() -> ShellFacts,
) -> PaneFacts {
    if launch == LaunchWork::Job {
        return PaneFacts::Job(report);
    }
    let shell = read_shell();
    if launch == LaunchWork::JobUntilPrompt && !shell.reading.at_prompt {
        return PaneFacts::Job(report);
    }
    PaneFacts::Shell {
        facts: shell,
        via_client: launch == LaunchWork::Client,
        report,
    }
}

impl LaunchWork {
    pub fn for_command(program: Option<&str>, args: &[String]) -> Self {
        use LaunchWork::{Agent, Client, Job, JobUntilPrompt, Shell};
        let Some(name) = program.and_then(crate::agent::program_stem) else {
            return Client;
        };
        match name.as_str() {
            "pwsh" | "powershell" => powershell_launch_work(args),
            name if client_name(name) => Client,
            "cmd" => args
                .iter()
                .enumerate()
                .find_map(|(index, arg)| {
                    arg.strip_prefix('/')?;
                    // cmd accepts glued switches. Once /C, /R or /K starts
                    // the command, its tail can contain ordinary slashes.
                    arg.match_indices('/').find_map(|(offset, _)| {
                        match arg.as_bytes().get(offset + 1)?.to_ascii_lowercase() {
                            b'c' | b'r' => Some(Job),
                            b'k' if offset + 2 < arg.len() || index + 1 < args.len() => {
                                Some(JobUntilPrompt)
                            }
                            b'k' => Some(Shell),
                            _ => None,
                        }
                    })
                })
                .unwrap_or(Shell),
            "sh" | "bash" | "zsh" | "dash" | "ksh" | "mksh" | "oksh" | "loksh" | "yash" | "csh"
            | "tcsh" => {
                if sh_runs_a_command(args) {
                    Job
                } else {
                    Shell
                }
            }
            "fish" | "nu" | "xonsh" | "elvish" => script_shell_launch_work(&name, args),
            _ if crate::is_known_agent_program(program) => Agent,
            _ => Job,
        }
    }
}

fn powershell_launch_work(args: &[String]) -> LaunchWork {
    use LaunchWork::{Job, JobUntilPrompt, Shell};
    // The first command or file owns the remaining arguments, even if they
    // contain text that looks like a host switch such as -NoExit.
    let mut args = args.iter();
    let mut no_exit = false;
    let command = |no_exit| if no_exit { JobUntilPrompt } else { Job };
    while let Some(arg) = args.next() {
        let lower = arg.to_ascii_lowercase();
        let Some(flag) = lower
            .strip_prefix("--")
            .or_else(|| lower.strip_prefix(['-', '/']))
        else {
            return command(no_exit);
        };
        let matches = |name: &str, min: usize| flag.len() >= min && name.starts_with(flag);
        if matches("noexit", 3) {
            no_exit = true;
            continue;
        }
        if matches("noninteractive", 4) {
            return Job;
        }
        if matches("file", 1)
            || matches("command", 1)
            || matches("encodedcommand", 1)
            || matches!(flag, "ec" | "commandwithargs" | "cwa")
        {
            return command(no_exit);
        }
        if matches("executionpolicy", 2)
            || matches("inputformat", 3)
            || matches("outputformat", 1)
            || matches("windowstyle", 1)
            || matches("workingdirectory", 2)
            || matches("configurationname", 6)
            || matches("settingsfile", 8)
            || matches("encodedarguments", 8)
            || matches("custompipename", 3)
            || matches!(flag, "wd" | "ep" | "if" | "ea" | "of" | "configurationfile")
        {
            args.next();
        } else if !(matches("nologo", 3)
            || matches("noprofile", 3)
            || matches("interactive", 1)
            || matches("login", 1)
            || matches!(flag, "mta" | "sta"))
        {
            // PowerShell treats the first unrecognized argument as a file.
            return command(no_exit);
        }
    }
    Shell
}

fn script_shell_launch_work(name: &str, args: &[String]) -> LaunchWork {
    use LaunchWork::{Job, JobUntilPrompt, Shell};
    let mut args = args.iter().map(String::as_str).peekable();
    let mut startup_command = false;
    while let Some(arg) = args.next() {
        if arg == "--" {
            if args.next().is_some() {
                return Job;
            }
            break;
        }
        if arg == "-" || !arg.starts_with('-') {
            if arg != "-" {
                return Job;
            }
            break;
        }
        let (flag, value) = arg
            .split_once('=')
            .map_or((arg, None), |(flag, value)| (flag, Some(value)));
        startup_command |= matches!(
            (name, flag),
            ("fish", "--init-command") | ("nu", "-e" | "--execute")
        );
        if name == "xonsh" && flag.starts_with("-c")
            || matches!(
                (name, flag),
                ("fish", "-c" | "--command")
                    | ("nu", "-c" | "--commands")
                    | ("elvish", "-c" | "--c")
            )
        {
            return Job;
        }
        if name == "fish" && !flag.starts_with("--") {
            // A fish short option with a value consumes the rest of its group.
            for (index, option) in flag[1..].char_indices() {
                match option {
                    'c' => return Job,
                    'C' | 'd' | 'o' | 'p' | 'f' => {
                        startup_command |= option == 'C';
                        if index + 2 == flag.len() && value.is_none() {
                            args.next();
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }
        if (name, flag) == ("xonsh", "--rc") && value.is_none() {
            // Xonsh reads a list of RC files up to the next option or --.
            while args.next_if(|arg| !arg.starts_with('-')).is_some() {}
        } else if value.is_none()
            && matches!(
                (name, flag),
                (
                    "fish",
                    "--init-command"
                        | "--debug"
                        | "--debug-output"
                        | "--profile"
                        | "--profile-startup"
                        | "--features"
                ) | (
                    "nu",
                    "-e" | "--execute"
                        | "-I"
                        | "--include-path"
                        | "--config"
                        | "--env-config"
                        | "--config-home"
                        | "--plugin-config"
                        | "--plugins"
                        | "-m"
                        | "--table-mode"
                        | "--log-level"
                        | "--log-target"
                        | "--testbin"
                ) | ("xonsh", "-D" | "-st" | "--shell-type")
                    | (
                        "elvish",
                        "-rc"
                            | "--rc"
                            | "-log"
                            | "--log"
                            | "-db"
                            | "--db"
                            | "-sock"
                            | "--sock"
                            | "-deprecation-level"
                            | "--deprecation-level"
                    )
            )
        {
            args.next();
        }
    }
    if startup_command {
        JobUntilPrompt
    } else {
        Shell
    }
}

fn sh_runs_a_command(args: &[String]) -> bool {
    let (mut command, mut stdin) = (false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if matches!(arg.as_str(), "--" | "-") {
            return command || (!stdin && args.next().is_some());
        }
        if let Some(long) = arg.strip_prefix("--") {
            if matches!(long, "rcfile" | "init-file") {
                args.next();
            }
            continue;
        }
        let Some(group) = arg
            .strip_prefix(['-', '+'])
            .filter(|group| !group.is_empty())
        else {
            return command || !stdin;
        };
        if arg.starts_with('-') {
            command |= group.contains('c');
            stdin |= group.contains('s');
        }
        for _ in group.chars().filter(|letter| matches!(letter, 'o' | 'O')) {
            args.next();
        }
    }
    command
}

#[cfg(test)]
mod tests {
    use super::{LaunchWork, PaneFacts, Report, ShellFacts, close_reading, non_agent_facts};
    use crate::AgentActivityState;
    use crate::control::AgentState;
    use crate::recoverable_close::{CloseEvidence, PromptLine, ShellReading};

    fn is_direct_job(program: Option<&str>, args: &[String]) -> bool {
        LaunchWork::for_command(program, args) == LaunchWork::Job
    }

    #[test]
    fn other_recognized_posix_shells_distinguish_interactive_and_command_launches() {
        let command = ["-c".to_string(), "exit".to_string()];
        for program in ["mksh", "oksh", "loksh", "yash"] {
            assert!(!is_direct_job(Some(program), &[]), "{program}");
            assert!(is_direct_job(Some(program), &command), "{program} -c");
        }
    }

    #[test]
    fn direct_commands_are_distinguished_from_interactive_shells_and_clients() {
        use LaunchWork::{Agent, Client, Job, JobUntilPrompt, Shell};

        for (program, args, expected) in [
            (Some("bash"), &["--noprofile", "-lc", "sleep 90"][..], Job),
            (Some("bash"), &["--rcfile", "startup.sh", "-i"], Shell),
            (Some("bash"), &["--init-file", "startup.sh", "-i"], Shell),
            (Some("/bin/sh"), &["-s", "operand"], Shell),
            (Some("sh"), &["script.sh"], Job),
            (Some("/bin/zsh"), &["-l"], Shell),
            (Some("pwsh.exe"), &["-Command", "Start-Sleep 90"], Job),
            (Some("powershell"), &["-File", "script.ps1"], Job),
            (Some("cmd.exe"), &[], Shell),
            (Some("cmd.exe"), &["/d", "/C", "dir"], Job),
            (Some("cmd.exe"), &["/R", "dir"], Job),
            (Some("cmd.exe"), &["/d/c", "dir"], Job),
            (Some("cmd.exe"), &["/q/c", "dir"], Job),
            (Some("cmd.exe"), &["/Q/Cdir"], Job),
            (Some("cmd.exe"), &["/d/k", "echo", "/c"], JobUntilPrompt),
            (Some("cmd.exe"), &["/q/kEcho"], JobUntilPrompt),
            (Some("cmd.exe"), &["/d/k"], Shell),
            (Some("cmd.exe"), &["/K", "echo", "/c"], JobUntilPrompt),
            (Some("xonsh"), &["-c", "print(1)"], Job),
            (Some("xonsh"), &["-cprint(1)"], Job),
            (Some("xonsh"), &["-c=print(1)"], Job),
            (Some("nu"), &["-c", "print 1"], Job),
            (Some("nu"), &["-c=print 1"], Job),
            (Some("nu"), &["-cprint 1"], Shell),
            (Some("ssh"), &["host"], Client),
            (Some("node"), &["server.js"], Job),
            (Some("claude"), &[], Agent),
            (None, &[], Client),
        ] {
            let args = args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
            assert_eq!(
                LaunchWork::for_command(program, &args),
                expected,
                "{program:?} {args:?}"
            );
        }
    }

    #[test]
    fn powershell_jobs_stop_parsing_host_switches_at_the_command() {
        for (args, job) in [
            (
                &["-ExecutionPolicy", "RemoteSigned", "-NoProfile"][..],
                false,
            ),
            (&["-NoE", "-C", "Start-Sleep 90"], false),
            (&["-NoExit", "-File", "run.ps1"], false),
            (&["-c", "Start-Sleep 90", "-NoExit"], true),
            (&["-f", "run.ps1", "-NoExit"], true),
            (&["-e", "YQBiAGMA"], true),
            (&["-EC", "YQBiAGMA"], true),
            (&["-EncodedCommand", "YQBiAGMA"], true),
            (&["-CommandWithArgs", "Write-Output $args", "-NoExit"], true),
            (
                &["-ConfigurationName", "-NoExit", "-c", "Start-Sleep 90"],
                true,
            ),
            (&["-NoProfile", "/tmp/run.ps1"], true),
            (&["-NoProfile", "-NonInteractive"], true),
            (&["-NoExit", "-NonI", "-File", "run.ps1"], true),
        ] {
            let args = args.iter().map(ToString::to_string).collect::<Vec<_>>();
            assert_eq!(is_direct_job(Some("PWSH.EXE"), &args), job, "{args:?}");
        }
    }

    #[test]
    fn script_shells_distinguish_scripts_from_options_that_take_values() {
        for (shell, launch_options, script) in [
            ("fish", &["-iC", "echo hi"][..], "task.fish"),
            ("nu", &["--env-config", "env.nu"], "task.nu"),
            ("xonsh", &["-st", "readline"], "task.xsh"),
            ("tcsh", &["-f"], "task.csh"),
            ("elvish", &["-rc", "rc.elv"], "task.elv"),
        ] {
            let mut args = launch_options
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            assert!(!is_direct_job(Some(shell), &args), "{shell} {args:?}");
            args.push(script.into());
            assert!(is_direct_job(Some(shell), &args), "{shell} {args:?}");
        }
        let args = ["--rc", "first.xsh", "second.xsh", "--", "task.xsh"].map(str::to_owned);
        assert!(is_direct_job(Some("xonsh"), &args));
    }

    fn idle_report(source: CloseEvidence) -> Report {
        Report {
            level: AgentActivityState::Idle,
            source,
            attributable: true,
            background: false,
            startup_working: false,
        }
    }

    #[test]
    fn direct_job_outweighs_reports_other_than_its_own() {
        for source in [
            CloseEvidence::Marker,
            CloseEvidence::Hook,
            CloseEvidence::Title,
            CloseEvidence::Screen,
            CloseEvidence::Program,
        ] {
            let facts = non_agent_facts(
                LaunchWork::for_command(Some("python"), &["train.py".into()]),
                Some(idle_report(source)),
                || panic!("a direct job must not inspect the shell"),
            );
            let expected = if source == CloseEvidence::Program {
                (AgentState::Idle, CloseEvidence::Program, true)
            } else {
                (AgentState::Working, CloseEvidence::Job, true)
            };
            assert_eq!(close_reading(&facts), expected, "{source:?}");
        }
    }

    #[test]
    fn idle_reports_require_a_verified_shell_prompt_and_work_reports_can_warn() {
        let shell = ShellFacts {
            reading: ShellReading {
                at_prompt: false,
                prompt_expected: false,
                busy: false,
                line: PromptLine::Empty,
                marks: 0,
            },
            command_started: false,
            child: Some(false),
            prompt_by_foreground: false,
        };
        let read = |facts, report| {
            close_reading(&PaneFacts::Shell {
                facts,
                via_client: false,
                report: Some(report),
            })
        };
        let idle = idle_report(CloseEvidence::Program);
        assert_eq!(
            read(shell, idle),
            (AgentState::Idle, CloseEvidence::UnmarkedPrompt, true)
        );
        let marked = ShellFacts {
            reading: ShellReading {
                at_prompt: true,
                ..shell.reading
            },
            ..shell
        };
        assert_eq!(
            read(marked, idle),
            (AgentState::Idle, CloseEvidence::Program, true)
        );
        for prompt in [shell, marked] {
            let settling = Report {
                attributable: false,
                ..idle
            };
            assert_eq!(
                read(prompt, settling),
                (AgentState::Idle, CloseEvidence::Settling, false)
            );
        }
        assert_eq!(
            read(marked, idle_report(CloseEvidence::Marker)),
            (AgentState::Idle, CloseEvidence::ShellPrompt, true)
        );
        let working = Report {
            level: AgentActivityState::Working,
            ..idle
        };
        assert_eq!(
            read(shell, working),
            (AgentState::Working, CloseEvidence::Program, true)
        );
        assert_eq!(
            read(
                ShellFacts {
                    child: Some(true),
                    ..shell
                },
                idle
            ),
            (AgentState::Working, CloseEvidence::Command, true)
        );
    }

    #[test]
    fn foreground_verified_prompt_needs_an_empty_line_to_be_quiet() {
        for (line, expected) in [
            (PromptLine::Empty, CloseEvidence::ShellPrompt),
            (PromptLine::Text, CloseEvidence::UnmarkedPrompt),
            (PromptLine::Unchecked, CloseEvidence::UnmarkedPrompt),
        ] {
            let facts = PaneFacts::Shell {
                facts: ShellFacts {
                    reading: ShellReading {
                        at_prompt: false,
                        prompt_expected: false,
                        busy: false,
                        line,
                        marks: 0,
                    },
                    command_started: false,
                    child: Some(false),
                    prompt_by_foreground: true,
                },
                via_client: false,
                report: None,
            };
            assert_eq!(close_reading(&facts), (AgentState::Idle, expected, true));
        }
    }
}
