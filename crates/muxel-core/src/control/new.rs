//! Pure validation, launch selection and placement for outside pane creation.

use super::{CliCommand, Command, Error, ErrorCode, creation_refusal};
use crate::agent::{LaunchParam, OverrideError, launch_value_ok, parameter_in_args};
use crate::pane::{PaneNode, add_tab, set_active_tab, split_beside};
use crate::{AgentPreset, InjectionMode, Instance, PresetKind, Project, SplitDirection};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewPlacement {
    #[default]
    Tab,
    Right,
    Down,
}

/// Give a new field `skip_serializing_if`: a host refuses a field it doesn't
/// know even when it is null.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewOptions {
    pub cwd: Option<PathBuf>,
    pub name: Option<String>,
    /// Optional stable address, independent of the manual display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Leave the new session independent of the requesting pane.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub top_level: bool,
    pub placement: NewPlacement,
    /// Legacy wire field. The host uses `focus`; CLI serialization mirrors the
    /// requested behavior here so older hosts also preserve focus by default.
    pub background: bool,
    #[serde(default)]
    pub focus: bool,
    pub preset: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Includes PROGRAM, with every subsequent token preserved verbatim.
    pub argv: Option<Vec<String>>,
    /// A user task delivered through the existing one-shot runner path.
    pub prompt: Option<String>,
    /// Replaces the preset's system prompt for this pane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// Client behavior only: the file `system_prompt` is read from.
    #[serde(skip)]
    pub system_prompt_file: Option<PathBuf>,
    /// Caller-supplied display label, never authenticated identity.
    pub from: Option<String>,
    /// Caller-supplied pane UUID; displayed only when it names a live pane.
    pub requesting_pane: Option<Uuid>,
    /// Client behavior only; the host always returns admission immediately.
    #[serde(skip)]
    pub no_wait: bool,
    /// Client behavior only: read a `--prompt` task's delivery until it settles.
    #[serde(skip)]
    pub wait_delivery: bool,
}

/// The longest `--name`, `--label` or `--from`, in characters.
pub const MAX_LABEL_CHARS: usize = 100;
/// The longest `--prompt` task, in characters after trailing whitespace: all of
/// it must fit on the approval card.
pub const MAX_PROMPT_CHARS: usize = 10_000;

impl NewOptions {
    /// The caller's system prompt as it is checked, shown, saved and sent.
    pub fn system_prompt_text(&self) -> Option<&str> {
        self.system_prompt.as_deref().map(str::trim)
    }

    /// Also checked by the server: callers may send JSON without using the CLI.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(label) = &self.label
            && super::pane_label(label)?.is_empty()
        {
            return Err("--label needs a non-empty label".into());
        }
        for (param, value) in [
            (LaunchParam::Model, &self.model),
            (LaunchParam::Effort, &self.effort),
        ] {
            if let Some(value) = value
                && !launch_value_ok(value)
            {
                return Err(bad_launch_value(param));
            }
        }
        // Both are drawn as plain text: the name on tabs, the sidebar and the
        // phone, the caller on the approval card.
        for (flag, value) in [("--name", &self.name), ("--from", &self.from)] {
            if let Some(value) = value
                && (value.trim().is_empty()
                    || value.chars().count() > MAX_LABEL_CHARS
                    || value.chars().any(super::is_hidden_char))
            {
                return Err(format!(
                    "{flag} needs 1–{MAX_LABEL_CHARS} visible characters, without control, format (bidi or zero-width) or line-separator characters"
                ));
            }
        }
        if self
            .prompt
            .as_ref()
            .is_some_and(|text| text.trim().is_empty() || text.contains('\0'))
        {
            return Err("--prompt needs non-empty text without NUL".into());
        }
        if self
            .prompt
            .as_ref()
            .is_some_and(|text| text.trim_end().chars().count() > MAX_PROMPT_CHARS)
        {
            return Err(format!(
                "--prompt is limited to {MAX_PROMPT_CHARS} characters, so its approval card can show all of it"
            ));
        }
        if let Some(text) = self.system_prompt_text() {
            if text.is_empty() || text.contains('\0') {
                return Err("--system-prompt needs non-empty text without NUL".into());
            }
            if text.chars().count() > MAX_PROMPT_CHARS {
                return Err(format!(
                    "--system-prompt is limited to {MAX_PROMPT_CHARS} characters, so its approval card can show all of it"
                ));
            }
        }
        if self.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return Err("--cwd must be an absolute directory".into());
        }
        if self.preset.is_some() && self.argv.is_some() {
            return Err("--preset and -- PROGRAM are mutually exclusive".into());
        }
        if self.preset.as_ref().is_some_and(|name| name.is_empty()) {
            return Err("--preset needs a preset name or id".into());
        }
        if let Some(argv) = &self.argv {
            if argv.first().is_none_or(|program| program.is_empty()) {
                return Err("-- needs a non-empty PROGRAM".into());
            }
            if argv.iter().any(|arg| arg.contains('\0')) {
                return Err("PROGRAM and ARGS cannot contain NUL".into());
            }
        }
        Ok(())
    }

    /// `default_index` is the toolbar selection, or the destination project's
    /// saved default when that project isn't currently selected.
    pub fn instance(
        &self,
        project: &Project,
        presets: &[AgentPreset],
        default_index: usize,
    ) -> Result<Instance, Error> {
        self.validate()?;
        let mut instance = if let Some(argv) = &self.argv {
            if self.model.is_some() || self.effort.is_some() {
                return Err(Error::new(
                    ErrorCode::ParameterUnsupported,
                    "--model and --effort require a preset; configure its Model flag / Effort flag in Settings > Agents instead of using -- PROGRAM",
                ));
            }
            if self.system_prompt.is_some() {
                return Err(Error::new(
                    ErrorCode::ParameterUnsupported,
                    "--system-prompt requires a preset; pass the program's own system prompt flag after -- PROGRAM instead",
                ));
            }
            if self.prompt.is_some() {
                return Err(creation_refusal(ErrorCode::PromptUnsupported));
            }
            let mut instance = Instance::shell(project.id);
            instance.title = argv[0].clone();
            instance.program = Some(argv[0].clone());
            instance.args = argv[1..].to_vec();
            instance.preset.clear();
            instance.preset_id = None;
            instance.literal_argv = true;
            instance
        } else {
            let preset = match &self.preset {
                Some(query) => {
                    let hits: Vec<_> = presets
                        .iter()
                        .filter(|preset| preset.name == *query || preset.id.to_string() == *query)
                        .collect();
                    match hits.as_slice() {
                        [preset] => (*preset).clone(),
                        [] => return Err(format!("no preset matches '{query}'").into()),
                        _ => {
                            return Err(format!(
                                "'{query}' matches more than one preset; use its id"
                            )
                            .into());
                        }
                    }
                }
                None => presets
                    .get(default_index)
                    .cloned()
                    .unwrap_or_else(AgentPreset::shell),
            };
            let preset = preset
                .with_launch_overrides(self.model.as_deref(), self.effort.as_deref())
                .map_err(|error| match error {
                    OverrideError::BadValue(param) => Error::from(bad_launch_value(param)),
                    OverrideError::NoProgram(param) => Error::new(
                        ErrorCode::ParameterUnsupported,
                        format!(
                            "preset '{}' has no program to receive a {} override",
                            preset.name,
                            param.label()
                        ),
                    ),
                    OverrideError::NoFlag(param) => Error::new(
                        ErrorCode::ParameterUnsupported,
                        format!(
                            "preset '{}' cannot override {name}; fill in its {name} flag in Settings > Agents and remove that flag from Extra args",
                            preset.name,
                            name = param.label()
                        ),
                    ),
                })?;
            if preset.kind != PresetKind::Terminal {
                if self.prompt.is_some() {
                    return Err(creation_refusal(ErrorCode::PromptUnsupported));
                }
                return Err(
                    "`ctl new` opens terminal panes; browser presets are not supported yet".into(),
                );
            }
            let system_prompt = self.system_prompt_text();
            if system_prompt.is_some() {
                check_instruction_channel(&preset)?;
            }
            let mut instance = if let Some(prompt) = &self.prompt {
                if !crate::readaloud::is_agent_program(preset.program.as_deref()) {
                    return Err(creation_refusal(ErrorCode::PromptUnsupported));
                }
                let mut instance = crate::Runner {
                    id: Uuid::new_v4(),
                    name: preset.name.clone(),
                    preset_id: Some(preset.id),
                    auto_mode_presses: 0,
                    prompt: "{{input}}".into(),
                    placement: crate::RunnerPlacement::default(),
                    require_input: false,
                }
                .build_instance(project.id, &preset, prompt);
                instance.control_prompt = true;
                // The task is a user turn, independently of the preset's frozen
                // transport for automatic launch instructions. Trailing
                // whitespace is trimmed, as for every runner task: a pasted
                // newline would be an extra Enter without bracketed paste.
                instance.system_prompt = Some(prompt.trim_end().to_string());
                instance.instruction_injection = Some(preset.injection.clone());
                instance
            } else {
                let mut instance = Instance::from_preset(project.id, &preset);
                if system_prompt.is_some() {
                    // Kept out of the field a phone would type from.
                    instance.system_prompt = None;
                }
                instance
            };
            instance.control_instructions = system_prompt.map(str::to_owned);
            instance
        };
        instance.control_created = true;
        instance.custom_name = self.name.clone();
        instance.label = self.label.as_deref().map(|label| label.trim().to_owned());
        instance.launch_dir = Some(
            self.cwd
                .clone()
                .unwrap_or_else(|| project.root_path.clone()),
        );
        Ok(instance)
    }
}

/// A caller's system prompt needs a way into the agent that isn't a user turn.
/// Typing it would submit it, and a flag the preset already passes would leave
/// the agent to pick one of the two.
fn check_instruction_channel(preset: &AgentPreset) -> Result<(), Error> {
    let refuse = |why: &str| {
        Err(Error::new(
            ErrorCode::ParameterUnsupported,
            format!(
                "preset '{}' cannot take --system-prompt: {why}",
                preset.name
            ),
        ))
    };
    if !crate::readaloud::is_agent_program(preset.program.as_deref()) {
        return refuse("it doesn't run an agent");
    }
    let codex = preset
        .program
        .as_deref()
        .is_some_and(crate::is_codex_program);
    let flag = match &preset.injection {
        InjectionMode::None => {
            return refuse("its system prompt injection is off in Settings > Agents");
        }
        _ if codex => "--config=developer_instructions={}",
        InjectionMode::CliFlag { flag } if !flag.trim().is_empty() => flag,
        InjectionMode::SessionHook if crate::muse::is_program(preset.program.as_deref()) => {
            if crate::muse::has_hook_override(&preset.args) {
                return refuse("its Extra args replace the hooks that would carry it");
            }
            return Ok(());
        }
        _ => {
            return refuse(
                "it has no channel for one apart from the conversation; put the instructions in --prompt",
            );
        }
    };
    if parameter_in_args(&preset.args, flag) {
        return refuse("its Extra args already set one");
    }
    Ok(())
}

/// The refusal for a `--model` / `--effort` value that fails [`launch_value_ok`].
fn bad_launch_value(param: LaunchParam) -> String {
    format!(
        "--{} needs 1–64 characters from [A-Za-z0-9._:/@+-], without a leading '-'.",
        param.label().to_ascii_lowercase()
    )
}

pub(super) fn parse(args: &[String]) -> Result<CliCommand, String> {
    let Some((project, args)) = args
        .split_first()
        .filter(|(project, _)| !project.is_empty() && !project.starts_with("--"))
    else {
        return Err("`new` needs a PROJECT (an id or name from `muxel ctl projects`)".into());
    };
    let mut options = NewOptions::default();
    let mut placement_seen = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--" => {
                options.argv = Some(it.cloned().collect());
                break;
            }
            "--cwd" => options.cwd = Some(PathBuf::from(value()?)),
            "--name" => options.name = Some(value()?),
            "--label" => options.label = Some(value()?),
            "--preset" => options.preset = Some(value()?),
            "--model" => options.model = Some(value()?),
            "--effort" => options.effort = Some(value()?),
            "--prompt" => options.prompt = Some(value()?),
            "--system-prompt" => options.system_prompt = Some(value()?),
            "--system-prompt-file" => {
                options.system_prompt_file = Some(PathBuf::from(value()?));
            }
            "--from" => options.from = Some(value()?),
            "--no-wait" => options.no_wait = true,
            "--wait-delivery" => options.wait_delivery = true,
            "--focus" => options.focus = true,
            "--top-level" => options.top_level = true,
            "--background" => {} // accepted for existing callers; background is the default
            "--tab" | "--split" => {
                if placement_seen {
                    return Err("choose either --tab or --split once".into());
                }
                placement_seen = true;
                options.placement = if arg == "--tab" {
                    NewPlacement::Tab
                } else {
                    match value()?.as_str() {
                        "right" => NewPlacement::Right,
                        "down" => NewPlacement::Down,
                        _ => return Err("--split must be right or down".into()),
                    }
                };
            }
            _ => return Err(format!("unexpected argument '{arg}'")),
        }
    }
    if options.wait_delivery && (options.no_wait || options.prompt.is_none()) {
        return Err("--wait-delivery waits for a --prompt task, and not with --no-wait".into());
    }
    if options.system_prompt.is_some() && options.system_prompt_file.is_some() {
        return Err("choose either --system-prompt or --system-prompt-file".into());
    }
    if options.prompt.as_deref() == Some("-") && options.system_prompt.as_deref() == Some("-") {
        return Err(
            "only one of --prompt and --system-prompt can read stdin; use --system-prompt-file"
                .into(),
        );
    }
    options.background = !options.focus;
    options.validate()?;
    Ok(CliCommand::Request(Command::New {
        project: project.clone(),
        options,
    }))
}

/// The common placement mutation, with optional selection preservation. A missing
/// target can seed an empty layout but must never replace a non-empty one.
pub fn place_new_pane(
    layout: &mut Option<PaneNode>,
    target: Option<Uuid>,
    iid: Uuid,
    direction: Option<SplitDirection>,
    background: bool,
) -> bool {
    let split = direction.map(|direction| (direction, false));
    place_new_pane_beside(layout, target, iid, split, background)
}

/// Like [`place_new_pane`], with a split as (direction, before): `before` puts the new
/// pane ahead of `target` (left for horizontal splits, above for vertical splits).
pub fn place_new_pane_beside(
    layout: &mut Option<PaneNode>,
    target: Option<Uuid>,
    iid: Uuid,
    split: Option<(SplitDirection, bool)>,
    background: bool,
) -> bool {
    if layout.is_none() {
        *layout = Some(PaneNode::leaf(iid));
        return true;
    }
    let Some(target) = target else { return false };
    match split {
        Some((direction, before)) => split_beside(layout, target, direction, iid, before),
        None => {
            let previous = layout
                .as_ref()
                .and_then(|layout| layout.leaf_containing(target))
                .and_then(|leaf| match leaf {
                    PaneNode::Leaf(leaf) => leaf.tabs.get(leaf.active).copied(),
                    _ => None,
                });
            if !add_tab(layout, target, iid) {
                return false;
            }
            if background && let Some(previous) = previous {
                set_active_tab(layout, previous);
            }
            true
        }
    }
}
