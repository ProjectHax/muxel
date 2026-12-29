//! The models each CLI lists, from what [`Harness::list_models`] printed.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ChatPicks, Harness};

/// Every thinking level, from the least. The CLIs list theirs in any order.
const EFFORT_ORDER: [&str; 10] = [
    "none",
    "off",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChatModel {
    /// What the CLI is given.
    pub id: String,
    /// What the person sees.
    #[serde(default)]
    pub name: String,
    /// The thinking levels it takes, from the least.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// It takes images.
    #[serde(default)]
    pub images: bool,
    /// The CLI uses it when it isn't told which.
    #[serde(default)]
    pub is_default: bool,
}

/// The models in `output`. `grok_cache` is Grok's own cache of its models, where
/// their thinking levels are. Empty when there is nothing to read.
pub fn parse(harness: Harness, output: &str, grok_cache: Option<&str>) -> Vec<ChatModel> {
    match harness {
        Harness::Claude => claude(output),
        Harness::Codex => codex(output),
        Harness::Opencode => opencode(output),
        Harness::Grok => grok(output, grok_cache.unwrap_or_default()),
        Harness::Pi => pi(output),
    }
}

/// What to offer when the CLI's own list can't be had. Only Claude has names that
/// stay the same from one model to the next.
pub fn fallback(harness: Harness) -> Vec<ChatModel> {
    let names: &[(&str, &str)] = match harness {
        Harness::Claude => &[
            ("fable", "Fable"),
            ("opus", "Opus"),
            ("sonnet", "Sonnet"),
            ("haiku", "Haiku"),
        ],
        _ => &[],
    };
    names
        .iter()
        .map(|(id, name)| ChatModel {
            id: id.to_string(),
            name: name.to_string(),
            efforts: usual(harness),
            images: true,
            is_default: false,
        })
        .collect()
}

fn usual(harness: Harness) -> Vec<String> {
    harness
        .usual_efforts()
        .iter()
        .map(|e| e.to_string())
        .collect()
}

/// The thinking levels to offer for `model`, `None` being the CLI's default.
pub fn efforts_for(harness: Harness, models: &[ChatModel], model: Option<&str>) -> Vec<String> {
    match find(models, model) {
        Some(model) => model.efforts.clone(),
        // One the person typed, or a default the CLI doesn't tell.
        None => usual(harness),
    }
}

/// Whether images can go with a message to `model`.
pub fn images_for(harness: Harness, models: &[ChatModel], model: Option<&str>) -> bool {
    harness.takes_images() && find(models, model).is_none_or(|model| model.images)
}

impl ChatPicks {
    /// These, without what doesn't go with them: `models` are the ones the CLI lists.
    pub fn fitting(&self, models: &[ChatModel]) -> Self {
        let efforts = efforts_for(self.harness, models, self.model.as_deref());
        Self {
            effort: self.effort.clone().filter(|e| efforts.contains(e)),
            web: self.web && self.harness.has_web(),
            ..self.clone()
        }
    }
}

fn find<'a>(models: &'a [ChatModel], model: Option<&str>) -> Option<&'a ChatModel> {
    models.iter().find(|m| match model {
        Some(id) => m.id == id,
        None => m.is_default,
    })
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// `efforts` in order, each once. One nobody has heard of goes last.
fn ordered(efforts: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for effort in efforts {
        if !effort.is_empty() && !out.contains(&effort) {
            out.push(effort);
        }
    }
    out.sort_by_key(|effort| {
        EFFORT_ORDER
            .iter()
            .position(|known| known == effort)
            .unwrap_or(EFFORT_ORDER.len())
    });
    out
}

fn claude(output: &str) -> Vec<ChatModel> {
    // The answer also has the account in it: nothing but the models is read.
    let Some(listed) = output
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|line| {
            line.pointer("/response/response/models")?
                .as_array()
                .cloned()
        })
    else {
        return Vec::new();
    };
    // "default" stands for one of the others.
    let default = listed
        .iter()
        .find(|m| m["value"] == "default")
        .map(|m| string(&m["resolvedModel"]));
    let mut found_default = false;
    listed
        .iter()
        .filter(|m| m["value"] != "default")
        .map(|m| {
            let is_default = !found_default
                && default
                    .as_deref()
                    .is_some_and(|d| !d.is_empty() && m["resolvedModel"] == d);
            found_default |= is_default;
            ChatModel {
                id: string(&m["value"]),
                name: string(&m["displayName"]),
                efforts: ordered(
                    m["supportedEffortLevels"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(string),
                ),
                images: true,
                is_default,
            }
        })
        .filter(|m| !m.id.is_empty())
        .collect()
}

fn codex(output: &str) -> Vec<ChatModel> {
    let catalog: Value = serde_json::from_str(output).unwrap_or_default();
    catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["visibility"] == "list")
        .map(|m| ChatModel {
            id: string(&m["slug"]),
            name: string(&m["display_name"]),
            efforts: ordered(
                m["supported_reasoning_levels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|level| string(&level["effort"])),
            ),
            // Listed only when it isn't both.
            images: m["input_modalities"]
                .as_array()
                .is_none_or(|kinds| kinds.iter().any(|kind| kind == "image")),
            is_default: false,
        })
        .filter(|m| !m.id.is_empty())
        .collect()
}

/// A model's name on a line of its own, then an object that describes it.
fn opencode(output: &str) -> Vec<ChatModel> {
    let mut models = Vec::new();
    let mut lines = output.lines().peekable();
    while let Some(line) = lines.next() {
        let id = line.trim_end();
        if id.is_empty() || !id.contains('/') || id.contains(char::is_whitespace) {
            continue;
        }
        let mut body = String::new();
        if lines.peek().is_some_and(|next| next.trim_end() == "{") {
            for line in lines.by_ref() {
                body.push_str(line);
                body.push('\n');
                if line.trim_end() == "}" {
                    break;
                }
            }
        }
        let about: Value = serde_json::from_str(&body).unwrap_or_default();
        // One that draws or speaks can't chat.
        if about.pointer("/capabilities/output/text") == Some(&Value::Bool(false)) {
            continue;
        }
        let name = string(&about["name"]);
        let provider = id.split('/').next().unwrap_or_default();
        models.push(ChatModel {
            id: id.to_string(),
            name: if name.is_empty() {
                id.to_string()
            } else {
                format!("{name} ({provider})")
            },
            efforts: ordered(
                about["variants"]
                    .as_object()
                    .into_iter()
                    .flat_map(|variants| variants.keys().cloned()),
            ),
            images: about.pointer("/capabilities/input/image") == Some(&Value::Bool(true)),
            is_default: false,
        });
    }
    models
}

/// `  * grok-4.7 (default)` and `  - grok-4.6`.
fn grok(output: &str, cache: &str) -> Vec<ChatModel> {
    let cache: Value = serde_json::from_str(cache).unwrap_or_default();
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let id = line
                .strip_prefix("* ")
                .or_else(|| line.strip_prefix("- "))?
                .split_whitespace()
                .next()?;
            let info = &cache["models"][id]["info"];
            let name = string(&info["name"]);
            let efforts = match info["reasoning_efforts"].as_array() {
                Some(levels) => ordered(levels.iter().map(|level| string(&level["value"]))),
                None => usual(Harness::Grok),
            };
            Some(ChatModel {
                id: id.to_string(),
                name: if name.is_empty() { id.into() } else { name },
                efforts,
                images: false,
                is_default: line.contains("(default)"),
            })
        })
        .collect()
}

/// A table: `provider  model  context  max-out  thinking  images`.
fn pi(output: &str) -> Vec<ChatModel> {
    output
        .lines()
        .filter_map(|line| {
            let columns: Vec<&str> = line.split_whitespace().collect();
            let [provider, model, .., thinking, images] = columns[..] else {
                return None;
            };
            let yes_or_no = |s: &str| matches!(s, "yes" | "no");
            if !yes_or_no(thinking) || !yes_or_no(images) {
                return None;
            }
            Some(ChatModel {
                id: format!("{provider}/{model}"),
                name: format!("{model} ({provider})"),
                efforts: if thinking == "yes" {
                    usual(Harness::Pi)
                } else {
                    Vec::new()
                },
                images: images == "yes",
                is_default: false,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{ChatModel, ChatPicks, Harness, efforts_for, fallback, images_for, parse};

    fn ids(models: &[ChatModel]) -> Vec<&str> {
        models.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn claude_default_is_the_model_it_stands_for() {
        let models = parse(
            Harness::Claude,
            include_str!("fixtures/claude_models.json"),
            None,
        );
        assert_eq!(ids(&models), ["opus", "haiku", "claude-haiku-4-5-20251001"]);
        assert_eq!(models[0].name, "Opus 5.6");
        assert!(models[0].is_default && !models[1].is_default);
        assert_eq!(models[0].efforts, ["low", "medium", "high", "xhigh", "max"]);
        // This one can't be told how much to think.
        assert!(models[2].efforts.is_empty());
    }

    #[test]
    fn picks_keep_only_what_goes_with_the_model() {
        let models = fallback(Harness::Claude);
        let mut picks = ChatPicks::new(Harness::Claude);
        picks.model = Some("opus".into());
        picks.effort = Some("max".into());
        picks.web = true;
        assert_eq!(picks.fitting(&models), picks);
        picks.effort = Some("minimal".into());
        assert_eq!(picks.fitting(&models).effort, None);
        let on_pi = ChatPicks {
            harness: Harness::Pi,
            ..picks
        };
        let fitting = on_pi.fitting(&[]);
        assert_eq!(fitting.effort.as_deref(), Some("minimal"));
        assert!(!fitting.web, "it has no web tools");
    }

    #[test]
    fn codex_lists_what_it_shows_in_its_own_picker() {
        let models = parse(
            Harness::Codex,
            include_str!("fixtures/codex_models.json"),
            None,
        );
        assert_eq!(ids(&models), ["gpt-6.3-astra", "gpt-5.5"]);
        assert_eq!(models[1].efforts, ["low", "medium", "high", "xhigh"]);
        assert_eq!(models[0].efforts.last().unwrap(), "persistent");
        assert!(models[0].images);
    }

    #[test]
    fn opencode_leaves_out_models_that_do_not_write() {
        let models = parse(
            Harness::Opencode,
            include_str!("fixtures/opencode_models.txt"),
            None,
        );
        assert_eq!(
            ids(&models),
            ["opencode/amazon-ergo-1.0", "zai/glm-4.5-air"]
        );
        assert_eq!(models[0].name, "Amazon Ergo 1.0 (opencode)");
        assert_eq!(models[0].efforts, ["low", "medium", "high", "xhigh", "max"]);
        assert!(!models[0].images);
        assert!(models[1].efforts.is_empty());
    }

    #[test]
    fn opencode_names_without_details_still_count() {
        let models = parse(Harness::Opencode, "a/b\nnot a model\nc/d/e\n", None);
        assert_eq!(ids(&models), ["a/b", "c/d/e"]);
    }

    #[test]
    fn grok_levels_come_from_its_cache() {
        let list = include_str!("fixtures/grok_models.txt");
        let models = parse(
            Harness::Grok,
            list,
            Some(include_str!("fixtures/grok_models_cache.json")),
        );
        assert_eq!(models[0].id, "grok-4.7");
        assert_eq!(models[0].name, "Grok 4.7");
        assert!(models[0].is_default && !models[1].is_default);
        assert_eq!(models[0].efforts.first().unwrap(), "low");
        assert_eq!(models[0].efforts.last().unwrap(), "xhigh");
        // And without one, the usual ones are offered.
        let models = parse(Harness::Grok, list, None);
        assert_eq!(models[0].name, "grok-4.7");
        assert_eq!(models[0].efforts, ["low", "medium", "high", "xhigh"]);
    }

    #[test]
    fn pi_models_have_their_provider_and_what_they_can_do() {
        let models = parse(Harness::Pi, include_str!("fixtures/pi_models.txt"), None);
        assert_eq!(models[0].id, "anthropic/claude-fable-5");
        let find = |id: &str| models.iter().find(|m| m.id == id).unwrap();
        assert!(find("huggingface/google/gemma-3-12b-it").efforts.is_empty());
        assert!(!find("huggingface/openai/gpt-oss-20b").images);
        // The heading isn't one.
        assert!(!ids(&models).contains(&"provider/model"));
    }

    #[test]
    fn nothing_readable_is_no_models() {
        for harness in Harness::ALL {
            for output in ["", "error: not signed in", "{}", "[1]"] {
                assert_eq!(parse(harness, output, Some("{")), [], "{harness:?}");
            }
        }
    }

    #[test]
    fn levels_and_images_follow_the_model() {
        let models = parse(
            Harness::Claude,
            include_str!("fixtures/claude_models.json"),
            None,
        );
        let efforts = |model| efforts_for(Harness::Claude, &models, model);
        assert_eq!(efforts(None).len(), 5);
        assert!(efforts(Some("claude-haiku-4-5-20251001")).is_empty());
        // A model the person typed gets the usual ones.
        assert_eq!(efforts(Some("claude-next")).len(), 5);
        assert!(images_for(Harness::Claude, &models, None));
        assert!(!images_for(Harness::Grok, &[], None));
        assert!(images_for(Harness::Pi, &[], Some("a/b")));
    }

    #[test]
    fn claude_has_names_to_fall_back_on() {
        assert_eq!(
            ids(&fallback(Harness::Claude)),
            ["fable", "opus", "sonnet", "haiku"]
        );
        assert!(fallback(Harness::Pi).is_empty());
    }
}
