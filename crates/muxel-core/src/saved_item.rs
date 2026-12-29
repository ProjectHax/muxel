//! What is saved in Settings as a list of things to edit, whichever list it is in.

use crate::workflow::{MAX_AUTO_MODE_PRESSES, Workflow};
use crate::{
    AgentPreset, Identity, InjectionMode, Loop, LoopSchedule, PresetKind, RemoteHost, Runner,
    Snippet, normalize_url,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "item", rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum SavedItem {
    Preset(Box<AgentPreset>),
    Runner(Runner),
    Snippet(Snippet),
    Loop(Loop),
    Workflow(Box<Workflow>),
    Host(Box<RemoteHost>),
    Identity(Identity),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum SavedKind {
    Preset,
    Runner,
    Snippet,
    Loop,
    Workflow,
    Host,
    Identity,
}

impl SavedItem {
    pub fn kind(&self) -> SavedKind {
        match self {
            Self::Preset(_) => SavedKind::Preset,
            Self::Runner(_) => SavedKind::Runner,
            Self::Snippet(_) => SavedKind::Snippet,
            Self::Loop(_) => SavedKind::Loop,
            Self::Workflow(_) => SavedKind::Workflow,
            Self::Host(_) => SavedKind::Host,
            Self::Identity(_) => SavedKind::Identity,
        }
    }

    pub fn id(&self) -> Uuid {
        match self {
            Self::Preset(preset) => preset.id,
            Self::Runner(runner) => runner.id,
            Self::Snippet(snippet) => snippet.id,
            Self::Loop(one) => one.id,
            Self::Workflow(workflow) => workflow.id,
            Self::Host(host) => host.id,
            Self::Identity(identity) => identity.id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Preset(preset) => &preset.name,
            Self::Runner(runner) => &runner.name,
            Self::Snippet(snippet) => &snippet.name,
            Self::Loop(one) => &one.name,
            Self::Workflow(workflow) => &workflow.name,
            Self::Host(host) => &host.name,
            Self::Identity(identity) => &identity.name,
        }
    }

    fn name_mut(&mut self) -> &mut String {
        match self {
            Self::Preset(preset) => &mut preset.name,
            Self::Runner(runner) => &mut runner.name,
            Self::Snippet(snippet) => &mut snippet.name,
            Self::Loop(one) => &mut one.name,
            Self::Workflow(workflow) => &mut workflow.name,
            Self::Host(host) => &mut host.name,
            Self::Identity(identity) => &mut identity.name,
        }
    }

    /// Whether nobody has edited one into the other. When a loop last ran is
    /// something muxel notes by itself.
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Loop(one), Self::Loop(two)) => {
                let last_run = two.last_run;
                Loop {
                    last_run,
                    ..one.clone()
                } == *two
            }
            _ => self == other,
        }
    }

    /// As it is saved in place of `before`, or as a new one: without the blanks
    /// around what was typed, and with its numbers in range. Without a name it keeps
    /// the one it had.
    pub fn tidied(mut self, before: Option<&Self>) -> Self {
        match &mut self {
            Self::Preset(preset) => tidy_preset(preset),
            Self::Runner(runner) => clamp_presses(&mut runner.auto_mode_presses),
            Self::Loop(one) => {
                clamp_presses(&mut one.auto_mode_presses);
                one.schedule = in_range(one.schedule);
                if let Some(Self::Loop(before)) = before {
                    one.last_run = before.last_run;
                }
            }
            Self::Host(host) => tidy_host(host),
            Self::Identity(identity) => {
                trim(&mut identity.user);
                tidy_path(&mut identity.identity_file);
            }
            Self::Snippet(_) | Self::Workflow(_) => {}
        }
        let name = self.name_mut();
        trim(name);
        if name.is_empty()
            && let Some(before) = before
        {
            *name = before.name().to_string();
        }
        self
    }
}

fn trim(text: &mut String) {
    let trimmed = text.trim();
    if trimmed.len() != text.len() {
        *text = trimmed.to_string();
    }
}

fn tidy_option(text: &mut Option<String>) {
    if let Some(text) = text {
        trim(text);
    }
    text.take_if(|text| text.is_empty());
}

fn tidy_path(path: &mut Option<PathBuf>) {
    let typed = path.take();
    let typed = typed.map(|path| match path.to_str() {
        Some(text) => PathBuf::from(text.trim()),
        None => path,
    });
    *path = typed.filter(|path| !path.as_os_str().is_empty());
}

fn tidy_list(list: &mut Vec<String>) {
    list.iter_mut().for_each(trim);
    list.retain(|entry| !entry.is_empty());
}

fn clamp_presses(presses: &mut u8) {
    *presses = (*presses).min(MAX_AUTO_MODE_PRESSES);
}

fn in_range(schedule: LoopSchedule) -> LoopSchedule {
    match schedule {
        LoopSchedule::EveryMinutes { minutes } => LoopSchedule::EveryMinutes {
            minutes: minutes.max(1),
        },
        LoopSchedule::EveryHours { hours } => LoopSchedule::EveryHours {
            hours: hours.max(1),
        },
        LoopSchedule::DailyAt { hour, minute } => LoopSchedule::DailyAt {
            hour: hour.min(23),
            minute: minute.min(59),
        },
    }
}

fn tidy_preset(preset: &mut AgentPreset) {
    for field in [
        &mut preset.program,
        &mut preset.model,
        &mut preset.model_flag,
        &mut preset.effort,
        &mut preset.effort_flag,
    ] {
        tidy_option(field);
    }
    preset
        .system_prompt
        .take_if(|prompt| prompt.trim().is_empty());
    for variable in &mut preset.env {
        trim(&mut variable.key);
    }
    preset.env.retain(|variable| !variable.key.is_empty());
    tidy_list(&mut preset.working_markers);
    tidy_list(&mut preset.blocked_markers);
    trim(&mut preset.url);
    if preset.kind == PresetKind::Browser {
        preset.url = normalize_url(&preset.url);
    }
    if let InjectionMode::CliFlag { flag } = &mut preset.injection {
        trim(flag);
        if flag.is_empty() {
            *flag = prompt_flag(preset.program.as_deref()).to_string();
        }
    }
}

/// The flag that gives `program` its instructions, when none was typed.
fn prompt_flag(program: Option<&str>) -> &'static str {
    let stem = program.and_then(|program| Path::new(program).file_stem()?.to_str());
    match stem {
        Some(stem) if stem.eq_ignore_ascii_case("grok") => "--rules",
        _ => "--append-system-prompt",
    }
}

fn tidy_host(host: &mut RemoteHost) {
    trim(&mut host.hostname);
    trim(&mut host.user);
    trim(&mut host.strict_host_key);
    tidy_option(&mut host.jump_host);
    tidy_path(&mut host.identity_file);
    tidy_list(&mut host.extra_options);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EnvVar;

    fn preset(edit: impl FnOnce(&mut AgentPreset)) -> AgentPreset {
        let mut preset = AgentPreset::shell();
        edit(&mut preset);
        match SavedItem::Preset(Box::new(preset)).tidied(None) {
            SavedItem::Preset(preset) => *preset,
            _ => unreachable!(),
        }
    }

    #[test]
    fn blanks_in_a_preset_are_nothing() {
        let tidy = preset(|preset| {
            preset.name = " Mine ".into();
            preset.program = Some(" claude ".into());
            preset.model = Some("  ".into());
            preset.system_prompt = Some("\n".into());
            preset.env = vec![
                EnvVar {
                    key: " KEY ".into(),
                    value: " as typed ".into(),
                },
                EnvVar {
                    key: " ".into(),
                    value: "lost".into(),
                },
            ];
            preset.working_markers = vec![" esc to interrupt".into(), String::new()];
        });
        assert_eq!(tidy.name, "Mine");
        assert_eq!(tidy.program.as_deref(), Some("claude"));
        assert_eq!((tidy.model, tidy.system_prompt), (None, None));
        assert_eq!(tidy.env.len(), 1);
        assert_eq!(
            (&*tidy.env[0].key, &*tidy.env[0].value),
            ("KEY", " as typed ")
        );
        assert_eq!(tidy.working_markers, ["esc to interrupt"]);
    }

    #[test]
    fn a_prompt_flag_fits_the_program() {
        for (program, typed, flag) in [
            ("/usr/bin/grok", " ", "--rules"),
            ("claude", "", "--append-system-prompt"),
            ("grok", "--mine", "--mine"),
        ] {
            let tidy = preset(|preset| {
                preset.program = Some(program.into());
                preset.injection = InjectionMode::CliFlag { flag: typed.into() };
            });
            let expected = InjectionMode::CliFlag { flag: flag.into() };
            assert_eq!(tidy.injection, expected, "{program}");
        }
    }

    #[test]
    fn a_homepage_gets_its_scheme() {
        let browser = |url: &str| {
            preset(|preset| {
                preset.kind = PresetKind::Browser;
                preset.url = url.into();
            })
            .url
        };
        assert_eq!(browser(" example.com "), "https://example.com");
        assert_eq!(browser(" "), "");
    }

    fn scheduled(schedule: LoopSchedule) -> Loop {
        Loop {
            schedule,
            auto_mode_presses: 200,
            ..Loop::new("Loop", Uuid::nil())
        }
    }

    #[test]
    fn a_loops_numbers_are_in_range() {
        for (typed, saved) in [
            (
                LoopSchedule::EveryMinutes { minutes: 0 },
                LoopSchedule::EveryMinutes { minutes: 1 },
            ),
            (
                LoopSchedule::DailyAt {
                    hour: 24,
                    minute: 75,
                },
                LoopSchedule::DailyAt {
                    hour: 23,
                    minute: 59,
                },
            ),
        ] {
            let SavedItem::Loop(tidy) = SavedItem::Loop(scheduled(typed)).tidied(None) else {
                unreachable!()
            };
            assert_eq!((tidy.schedule, tidy.auto_mode_presses), (saved, 9));
        }
    }

    #[test]
    fn a_loop_that_ran_meanwhile_is_the_same_and_stays_run() {
        let seen = SavedItem::Loop(Loop::new("Loop", Uuid::nil()));
        let SavedItem::Loop(mut now) = seen.clone() else {
            unreachable!()
        };
        now.last_run = Some(5);
        let now = SavedItem::Loop(now);
        assert!(seen.same(&now));
        let SavedItem::Loop(mut renamed) = seen.clone() else {
            unreachable!()
        };
        renamed.name = " ".into();
        renamed.prompt = "new".into();
        assert!(!SavedItem::Loop(renamed.clone()).same(&now));
        let SavedItem::Loop(saved) = SavedItem::Loop(renamed).tidied(Some(&now)) else {
            unreachable!()
        };
        assert_eq!((&*saved.name, saved.last_run), ("Loop", Some(5)));
    }

    #[test]
    fn a_host_has_no_blank_options() {
        let host = RemoteHost {
            jump_host: Some(" ".into()),
            identity_file: Some(" ~/.ssh/key ".into()),
            extra_options: vec![" A=1 ".into(), " ".into()],
            ..RemoteHost::new("Host", " box ")
        };
        let SavedItem::Host(tidy) = SavedItem::Host(Box::new(host)).tidied(None) else {
            unreachable!()
        };
        assert_eq!((&*tidy.hostname, &tidy.jump_host), ("box", &None));
        assert_eq!(tidy.identity_file.as_deref(), Some(Path::new("~/.ssh/key")));
        assert_eq!(tidy.extra_options, ["A=1"]);
    }
}
