//! Resolve a local palette before changing the active theme. File themes
//! never enter the registry, even if they share a name with a bundled theme.

use super::{apply_initial_theme, apply_scale};
use anyhow::{Context as _, Result, ensure};
use gpui::{App, AsyncApp, SharedString};
use gpui_component::{
    ActiveTheme, Theme, ThemeConfig, ThemeRegistry, try_parse_background, try_parse_color,
};
use muxel_core::control::{ThemeChoice, theme::select};
use muxel_store::local_theme::{self as store, Selection};
use serde_json::{Value, json};
use std::rc::Rc;
use uuid::Uuid;

pub enum Resolved {
    Bundled(String),
    File(Box<ThemeConfig>),
}

// Match the component's ThemeSet, but bound its array while decoding. Even
// an empty JSON object expands to a ThemeConfig with hundreds of fields.
#[derive(serde::Deserialize)]
struct ThemeFile {
    #[serde(default, rename = "name")]
    _name: SharedString,
    #[serde(rename = "author")]
    _author: Option<SharedString>,
    #[serde(rename = "url")]
    _url: Option<SharedString>,
    #[serde(deserialize_with = "read_themes")]
    themes: Vec<ThemeConfig>,
}

fn read_themes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<ThemeConfig>, D::Error> {
    use serde::de::{self, IgnoredAny, SeqAccess, Visitor};

    const LIMIT: usize = 16;
    struct Themes;
    impl<'de> Visitor<'de> for Themes {
        type Value = Vec<ThemeConfig>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "an array of at most {LIMIT} themes")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut themes = Vec::new();
            while themes.len() < LIMIT {
                let Some(theme) = seq.next_element()? else {
                    return Ok(themes);
                };
                themes.push(theme);
            }
            if seq.next_element::<IgnoredAny>()?.is_some() {
                return Err(de::Error::invalid_length(LIMIT + 1, &self));
            }
            Ok(themes)
        }
    }
    d.deserialize_seq(Themes)
}

fn parse_file(bytes: &[u8], requested: Option<&str>) -> Result<ThemeConfig> {
    let mut set: ThemeFile = serde_json::from_slice(bytes).context("invalid theme JSON")?;
    let names: Vec<_> = set.themes.iter().map(|t| t.name.as_ref()).collect();
    let index = select(&names, requested).map_err(anyhow::Error::msg)?;
    let config = set.themes.swap_remove(index);
    ensure!(!config.name.trim().is_empty(), "theme has no name");
    // apply_config silently substitutes defaults for malformed colours.
    let colors = serde_json::to_value(&config.colors)?;
    let mut any = false;
    for (key, value) in colors.as_object().context("expected theme colors")? {
        if let Some(value) = value.as_str() {
            let valid = if key == "background" || key.ends_with(".background") {
                try_parse_background(value).is_ok()
            } else {
                try_parse_color(value).is_ok()
            };
            ensure!(valid, "invalid color for {key}");
            any = true;
        }
    }
    ensure!(any, "theme has no recognized colors");
    Ok(config)
}

pub async fn resolve(choice: &ThemeChoice, cx: &AsyncApp) -> Result<Resolved> {
    match choice {
        ThemeChoice::Bundled { name } => {
            let bundled = cx.update(|cx| super::theme_names(cx));
            let names: Vec<_> = bundled.iter().map(|n| n.as_ref()).collect();
            let index = select(&names, Some(name)).map_err(anyhow::Error::msg)?;
            Ok(Resolved::Bundled(names[index].to_owned()))
        }
        ThemeChoice::File { path, name } => {
            let path = path.clone();
            let name = name.clone();
            cx.background_executor()
                .spawn(async move {
                    let config = store::read_file(&path)
                        .and_then(|bytes| parse_file(&bytes, name.as_deref()))
                        .with_context(|| format!("reading theme {}", path.display()))?;
                    Ok(Resolved::File(Box::new(config)))
                })
                .await
        }
    }
}

#[derive(Default)]
pub struct LocalTheme {
    /// Even clearing an empty choice or clicking the current Settings
    /// swatch supersedes an earlier command still reading a palette.
    pub generation: u64,
    /// A new watcher event, an accepted command or a Settings pick cancels
    /// any pending load of an older selection.
    pub reload: Option<gpui::Task<()>>,
    selection: Option<Selection>,
    /// Last revision observed on disk, including a failed reload, so polling
    /// fallback does not re-read a broken file every tick while keeping a good palette.
    seen_revision: Option<Uuid>,
    active: Option<Rc<ThemeConfig>>,
    problem: Option<String>,
    // apply_config leaves optional attributes such as fonts and highlighting
    // alone. Restore them when leaving or switching desktop themes.
    previous: Option<Box<Theme>>,
}

impl LocalTheme {
    /// Order desktop hooks by arrival, independent of how long their reads take.
    pub fn begin_change(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    pub fn revision(&self) -> Option<Uuid> {
        self.seen_revision
    }

    /// A desktop palette is separate from the Settings pick. Otherwise mark
    /// what's on screen, even if sync sent an empty or unknown name.
    pub fn picker_name(&self, saved: &str, cx: &App) -> SharedString {
        if self.active.is_some() {
            super::saved_theme(saved, cx).name.clone()
        } else {
            cx.theme().theme_name().clone()
        }
    }

    pub fn status(&self, cx: &App) -> Value {
        let choice = self.selection.as_ref().map(|s| &s.choice);
        let source = match choice {
            Some(ThemeChoice::File { .. }) if self.active.is_some() => "file",
            Some(ThemeChoice::Bundled { .. }) if self.active.is_some() => "bundled",
            _ => "settings",
        };
        json!({
            "name": cx.theme().theme_name(),
            "source": source,
            "following": choice,
            "warning": self.problem,
        })
    }

    pub fn failed_load(&mut self, selection: Selection, error: anyhow::Error) {
        log::warn!("could not load desktop theme: {error:#}");
        self.seen_revision = Some(selection.revision);
        // Keep a good palette on screen. On startup Settings is already in
        // use, but show which file to fix and retry on the next launch.
        if self.active.is_none() {
            self.selection = Some(selection);
        }
        self.problem = Some(format!("{error:#}"));
    }

    /// Sync can bring a name from a newer version. Leave the current palette
    /// alone if the name is unknown or the desktop already supplies one.
    pub fn apply_synced(&self, saved: &str, cx: &mut App) {
        if self.active.is_none()
            && let Some(config) = ThemeRegistry::global(cx).themes().get(saved).cloned()
        {
            Theme::global_mut(cx).apply_config(&config);
            apply_scale(cx);
        }
    }

    pub fn apply(&self, saved: &str, cx: &mut App) {
        if let Some(config) = &self.active {
            Theme::global_mut(cx).apply_config(config);
            apply_scale(cx);
        } else {
            apply_initial_theme(saved, cx);
        }
        cx.refresh_windows();
    }

    /// GPUI's registry observer re-applies a registered theme by name after
    /// startup. A file can have that same name and completely different colours.
    pub fn keep_active(&self, cx: &mut App) {
        if let Some(config) = &self.active {
            let theme = cx.theme();
            let current = if theme.is_dark() {
                &theme.dark_theme
            } else {
                &theme.light_theme
            };
            if !Rc::ptr_eq(config, current) {
                Theme::global_mut(cx).apply_config(config);
                apply_scale(cx);
                cx.refresh_windows();
            }
        }
    }

    pub fn stop(&mut self, cx: &mut App) {
        self.begin_change();
        self.reset(cx);
    }

    /// Clear the active local theme without superseding an in-flight command.
    pub fn clear_active(&mut self, cx: &mut App) {
        self.reset(cx);
    }

    // Finishing a read (including the deferred startup read) is not a
    // new choice. It must not displace a hook that is still loading.
    fn reset(&mut self, cx: &mut App) {
        if let Some(previous) = self.previous.take() {
            *Theme::global_mut(cx) = *previous;
        }
        *self = Self {
            generation: self.generation,
            ..Self::default()
        };
    }

    pub fn install(&mut self, selection: Selection, resolved: Resolved, saved: &str, cx: &mut App) {
        self.reset(cx);
        self.seen_revision = Some(selection.revision);
        self.selection = Some(selection);
        self.previous = Some(Box::new(cx.theme().clone()));
        self.active = Some(match resolved {
            Resolved::Bundled(name) => ThemeRegistry::global(cx).themes()[name.as_str()].clone(),
            Resolved::File(config) => Rc::from(config),
        });
        self.apply(saved, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::parse_file;
    use serde_json::json;

    #[test]
    fn ctl_theme_stops_at_the_file_limit_even_when_the_first_name_matches() {
        let mut themes = vec![json!({"name":"Desk","colors":{"background":"#123456"}})];
        for n in 1..16 {
            themes.push(json!({"name":format!("Other {n}")}));
        }
        let mut bytes = serde_json::to_vec(&json!({"themes":themes})).unwrap();
        parse_file(&bytes, Some("Desk")).unwrap();

        bytes.truncate(bytes.len() - 2);
        // The seventeenth entry alone must reject the file. Never reach the
        // malformed tail, even when a tiny entry could expand into a large theme.
        for tail in [",{}]}", ",{},broken]}"] {
            let mut oversized = bytes.clone();
            oversized.extend_from_slice(tail.as_bytes());
            let error = parse_file(&oversized, Some("Desk")).unwrap_err();
            assert!(format!("{error:#}").contains("16 themes"), "{error:#}");
        }
    }

    #[test]
    fn failed_load_records_seen_revision_without_replacing_working_selection() {
        use super::LocalTheme;
        use muxel_core::control::ThemeChoice;
        use muxel_store::local_theme::Selection;
        use uuid::Uuid;

        let first = Uuid::new_v4();
        let broken = Uuid::new_v4();
        let mut local = LocalTheme {
            selection: Some(Selection {
                revision: first,
                choice: ThemeChoice::Bundled {
                    name: "Tokyo Night".into(),
                },
            }),
            seen_revision: Some(first),
            active: Some(std::rc::Rc::new(gpui_component::ThemeConfig::default())),
            ..LocalTheme::default()
        };
        local.failed_load(
            Selection {
                revision: broken,
                choice: ThemeChoice::Bundled {
                    name: "Missing".into(),
                },
            },
            anyhow::anyhow!("unknown theme"),
        );
        assert_eq!(local.revision(), Some(broken));
        assert_eq!(local.selection.as_ref().map(|s| s.revision), Some(first));
        assert!(local.problem.is_some());
    }
}
