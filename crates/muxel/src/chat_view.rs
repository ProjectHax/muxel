//! The Chat view: the chats on the left, the one that is open beside them, and the
//! message box under it.
//!
//! One [`ChatView`] entity backs each place it appears: the main window, in place
//! of the pane area, and a window of its own. Both draw what the shared
//! [`ChatHub`] has. Like the accomplishments overview, it never reads the app in
//! `render`, which for a new window runs inside the app's own update.

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use chrono::NaiveDate;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::clipboard::Clipboard;
use gpui_component::input::{self, Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_component::select::{Select, SelectEvent, SelectState};
use gpui_component::spinner::Spinner;
use gpui_component::text::{TextView, TextViewState};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Selectable as _, Sizable as _,
    StyledExt as _, TitleBar,
};
use muxel_core::Uuid;
use muxel_core::chat::attach::{self, IMAGE_MAX_BYTES, Refused};
use muxel_core::chat::harness::looks_signed_out;
use muxel_core::chat::models::{self, ChatModel};
use muxel_core::chat::{
    AttachmentKind, ChatMessage, ChatPicks, ChatSummary, Harness, Outcome, Role,
};

use crate::app::MuxelApp;
use crate::chat_hub::{ChatHub, Draft};
use crate::i18n::{t, tf};

/// The widest a conversation is drawn: longer lines are hard to read.
const COLUMN: f32 = 820.0;

const HISTORY_WIDTH: f32 = 260.0;

/// The height of a row of the history, headings included.
const HISTORY_ROW: f32 = 30.0;

/// How long to wait after a key before searching.
const SEARCH_PAUSE: Duration = Duration::from_millis(200);

/// The value of the model picker's last entry, which no CLI has for a model.
const CUSTOM: &str = "\u{0}custom";

/// An entry of the model picker. The value is the model, "" being the default.
#[derive(Clone, Debug, PartialEq)]
struct ModelItem {
    value: String,
    title: SharedString,
}

impl SearchableListItem for ModelItem {
    type Value = String;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &String {
        &self.value
    }

    /// Every word, in the name or in what the CLI calls it. "Custom model…" is
    /// always there: it is where a search that finds nothing goes on.
    fn matches(&self, query: &str) -> bool {
        let text = format!("{} {}", self.title, self.value).to_lowercase();
        self.value == CUSTOM
            || query
                .to_lowercase()
                .split_whitespace()
                .all(|word| text.contains(word))
    }
}

/// The model picker's entries. A model that isn't listed is still there while it
/// is the one picked.
fn model_items(models: &[ChatModel], picked: Option<&str>) -> Vec<ModelItem> {
    let default = models.iter().find(|m| m.is_default);
    let mut items = vec![ModelItem {
        value: String::new(),
        title: match default {
            Some(model) => tf("Default ({model})", &[("model", &model.name)]).into(),
            None => t("Default model"),
        },
    }];
    if let Some(picked) = picked
        && !models.iter().any(|m| m.id == picked)
    {
        items.push(ModelItem {
            value: picked.to_string(),
            title: picked.to_string().into(),
        });
    }
    items.extend(models.iter().map(|model| ModelItem {
        value: model.id.clone(),
        title: if model.name.is_empty() {
            model.id.clone().into()
        } else {
            model.name.clone().into()
        },
    }));
    items.push(ModelItem {
        value: CUSTOM.into(),
        title: t("Custom model…"),
    });
    items
}

fn effort_label(effort: &str) -> SharedString {
    match effort {
        "none" | "off" => t("Off"),
        "minimal" => t("Minimal"),
        "low" => t("Low"),
        "medium" => t("Medium"),
        "high" => t("High"),
        "xhigh" => t("Extra high"),
        "max" => t("Max"),
        other => other.to_string().into(),
    }
}

fn harness_icon(harness: Harness) -> Icon {
    Icon::empty().path(match harness {
        Harness::Claude => "icons/agent-claude.svg",
        Harness::Codex => "icons/agent-codex.svg",
        Harness::Opencode => "icons/agent-opencode.svg",
        Harness::Grok => "icons/agent-grok.svg",
        Harness::Pi => "icons/agent-pi.svg",
    })
}

/// How long ago a chat was used, for the history's headings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Age {
    Today,
    Yesterday,
    Week,
    Month,
    Older,
}

impl Age {
    fn of(day: NaiveDate, today: NaiveDate) -> Self {
        match (today - day).num_days() {
            // A clock that was ahead is no reason for a heading of its own.
            ..=0 => Self::Today,
            1 => Self::Yesterday,
            2..=7 => Self::Week,
            8..=30 => Self::Month,
            _ => Self::Older,
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Today => t("Today"),
            Self::Yesterday => t("Yesterday"),
            Self::Week => t("Previous 7 days"),
            Self::Month => t("Previous 30 days"),
            Self::Older => t("Older"),
        }
    }
}

fn local_day(at: i64) -> NaiveDate {
    chrono::DateTime::from_timestamp(at, 0)
        .unwrap_or_default()
        .with_timezone(&chrono::Local)
        .date_naive()
}

/// A row of the history.
#[derive(Clone, Debug, PartialEq)]
enum HistoryRow {
    Heading(Age),
    Chat(ChatSummary),
}

/// The history's rows: `chats`, which are in order, under the headings they fall
/// under.
fn history_rows(
    chats: &[ChatSummary],
    found: Option<&HashSet<Uuid>>,
    today: NaiveDate,
) -> Vec<HistoryRow> {
    let mut rows = Vec::new();
    let mut last = None;
    for chat in chats
        .iter()
        .filter(|c| found.is_none_or(|f| f.contains(&c.id)))
    {
        let age = Age::of(local_day(chat.updated_at), today);
        if last != Some(age) {
            rows.push(HistoryRow::Heading(age));
            last = Some(age);
        }
        rows.push(HistoryRow::Chat(chat.clone()));
    }
    rows
}

/// Markdown that is drawn, and the text it was drawn from.
struct Shown {
    view: Entity<TextViewState>,
    text: String,
}

impl Shown {
    fn new(text: &str, cx: &mut App) -> Self {
        Self {
            view: cx.new(|cx| TextViewState::markdown(text, cx)),
            text: text.to_string(),
        }
    }

    /// Show `text`. What only grows, as a reply does, is added to. Returns
    /// whether anything changed.
    fn set(&mut self, text: &str, cx: &mut App) -> bool {
        if self.text == text {
            return false;
        }
        match text.strip_prefix(self.text.as_str()) {
            Some(more) => self.view.update(cx, |view, cx| view.push_str(more, cx)),
            None => self.view.update(cx, |view, cx| view.set_text(text, cx)),
        }
        self.text = text.to_string();
        true
    }
}

/// A message on screen.
struct Row {
    id: Uuid,
    body: Shown,
    thinking: Shown,
    thinking_open: bool,
}

pub(crate) struct ChatView {
    hub: Entity<ChatHub>,
    app: WeakEntity<MuxelApp>,
    popped_out: bool,
    /// The chat that is open. `None` is a new one, which starts with its first
    /// message.
    current: Option<Uuid>,
    picks: ChatPicks,
    /// The picks are the person's, or the open chat's, and not a guess made
    /// before the chats were listed.
    picks_settled: bool,
    input: Entity<InputState>,
    drafts: Vec<Draft>,
    /// Why something the person asked for didn't happen.
    notice: Option<String>,
    rows: Vec<Row>,
    list: ListState,
    model_select: Entity<SelectState<SearchableVec<ModelItem>>>,
    model_items: Vec<ModelItem>,
    custom_model: Option<Entity<InputState>>,
    search: Entity<InputState>,
    found: Option<HashSet<Uuid>>,
    searching: Option<Task<()>>,
    history: Vec<HistoryRow>,
    /// The hub's list the history was made from.
    history_generation: Option<u64>,
    renaming: Option<(Uuid, Entity<InputState>)>,
    deleting: Option<Uuid>,
}

impl ChatView {
    pub fn new(
        hub: Entity<ChatHub>,
        app: WeakEntity<MuxelApp>,
        current: Option<Uuid>,
        popped_out: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .auto_grow(1, 12)
                .submit_on_enter(true)
                .placeholder(t("Message"))
        });
        cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = event {
                this.send(window, cx);
            }
        })
        .detach();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t("Search chats")));
        cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.search_changed(cx);
            }
        })
        .detach();
        let model_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true)
        });
        cx.subscribe_in(
            &model_select,
            window,
            |this, _, SelectEvent::Confirm(value), window, cx| {
                this.pick_model(value.clone().unwrap_or_default(), window, cx)
            },
        )
        .detach();
        cx.observe_in(&hub, window, |this, _, window, cx| this.sync(window, cx))
            .detach();
        let list = ListState::new(0, ListAlignment::Top, px(600.0));
        let picks = hub.read(cx).new_picks();
        let mut this = Self {
            hub,
            app,
            popped_out,
            current: None,
            picks,
            picks_settled: false,
            input,
            drafts: Vec::new(),
            notice: None,
            rows: Vec::new(),
            list,
            model_select,
            model_items: Vec::new(),
            custom_model: None,
            search,
            found: None,
            searching: None,
            history: Vec::new(),
            history_generation: None,
            renaming: None,
            deleting: None,
        };
        match current {
            Some(id) => this.open_chat(id, window, cx),
            None => this.sync(window, cx),
        }
        this
    }

    /// List the models of the CLI that is picked, unless that has been done.
    pub fn load_models(&mut self, cx: &mut Context<Self>) {
        let harness = self.picks.harness;
        self.hub
            .update(cx, |hub, cx| hub.ensure_models(harness, cx));
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    // --- keeping up with the hub ---

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hub = self.hub.clone();
        if !self.picks_settled && hub.read(cx).is_listed() {
            self.picks = hub.read(cx).new_picks();
            self.picks_settled = true;
            self.load_models(cx);
        }
        if let Some(id) = self.current
            && hub.read(cx).chat(id).is_none()
        {
            // Deleted, here or in another window.
            self.current = None;
        }
        self.sync_rows(cx);
        self.sync_history(cx);
        self.sync_models(window, cx);
        cx.notify();
    }

    fn sync_rows(&mut self, cx: &mut Context<Self>) {
        let messages = self
            .current
            .and_then(|id| self.hub.read(cx).chat(id))
            .map(|chat| chat.messages.clone())
            .unwrap_or_default();
        let mut kept = 0;
        for (row, message) in self.rows.iter_mut().zip(&messages) {
            if row.id != message.id {
                break;
            }
            if row.body.set(&message.text, cx) | row.thinking.set(&message.thinking, cx) {
                self.list.remeasure_items(kept..kept + 1);
            }
            kept += 1;
        }
        if kept < self.rows.len() || kept < messages.len() {
            self.list
                .splice(kept..self.rows.len(), messages.len() - kept);
            self.rows.truncate(kept);
            for message in &messages[kept..] {
                self.rows.push(Row {
                    id: message.id,
                    body: Shown::new(&message.text, cx),
                    thinking: Shown::new(&message.thinking, cx),
                    thinking_open: false,
                });
            }
        } else if kept > 0 {
            // A reply's end changes what is drawn under it.
            self.list.remeasure_items(kept - 1..kept);
        }
    }

    fn sync_history(&mut self, cx: &mut Context<Self>) {
        let hub = self.hub.read(cx);
        if self.history_generation == Some(hub.generation()) {
            return;
        }
        self.history_generation = Some(hub.generation());
        self.history = history_rows(
            hub.chats(),
            self.found.as_ref(),
            chrono::Local::now().date_naive(),
        );
    }

    /// Fill the model picker with what the chosen CLI has.
    fn sync_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.hub.read(cx).models(self.picks.harness);
        let items = model_items(&list.models, self.picks.model.as_deref());
        let picked = self.picks.model.clone().unwrap_or_default();
        let changed = items != self.model_items;
        self.model_items = items;
        self.model_select.update(cx, |select, cx| {
            if changed {
                select.set_items(SearchableVec::new(self.model_items.clone()), window, cx);
            }
            if changed || select.selected_value() != Some(&picked) {
                let at = self.model_items.iter().position(|i| i.value == picked);
                select.set_selected_index(at.map(|row| IndexPath::default().row(row)), window, cx);
            }
        });
    }

    // --- choosing what answers ---

    fn models(&self, cx: &App) -> Vec<ChatModel> {
        self.hub.read(cx).models(self.picks.harness).models
    }

    fn efforts(&self, cx: &App) -> Vec<String> {
        models::efforts_for(
            self.picks.harness,
            &self.models(cx),
            self.picks.model.as_deref(),
        )
    }

    fn picks_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picks_settled = true;
        self.notice = None;
        let efforts = self.efforts(cx);
        if self
            .picks
            .effort
            .as_ref()
            .is_some_and(|e| !efforts.contains(e))
        {
            self.picks.effort = None;
        }
        if !self.picks.harness.has_web() {
            self.picks.web = false;
        }
        self.sync_models(window, cx);
        cx.notify();
    }

    fn pick_harness(&mut self, harness: Harness, window: &mut Window, cx: &mut Context<Self>) {
        if harness != self.picks.harness {
            self.picks = ChatPicks {
                web: self.picks.web,
                ..ChatPicks::new(harness)
            };
            self.custom_model = None;
        }
        self.load_models(cx);
        self.picks_changed(window, cx);
    }

    fn pick_model(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        if value == CUSTOM {
            self.ask_custom_model(window, cx);
        } else {
            self.picks.model = Some(value).filter(|v| !v.is_empty());
        }
        self.picks_changed(window, cx);
    }

    fn ask_custom_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.picks.model.clone().unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("Model name"))
                .default_value(current)
        });
        cx.subscribe_in(
            &input,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let model = input.read(cx).value().trim().to_string();
                    this.picks.model = Some(model).filter(|m| !m.is_empty());
                    this.custom_model = None;
                    this.focus_input(window, cx);
                    this.picks_changed(window, cx);
                }
                InputEvent::Blur => {
                    this.custom_model = None;
                    cx.notify();
                }
                _ => {}
            },
        )
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        self.custom_model = Some(input);
    }

    // --- chats ---

    fn open_chat(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming = None;
        self.deleting = None;
        self.notice = None;
        if !self.hub.update(cx, |hub, _| hub.open(id)) {
            self.notice = Some(t("This chat can't be read.").to_string());
            cx.notify();
            return;
        }
        self.current = Some(id);
        if let Some(chat) = self.hub.read(cx).chat(id) {
            self.picks = chat.picks.clone();
            self.picks_settled = true;
        }
        self.load_models(cx);
        self.sync(window, cx);
        self.list.set_follow_mode(FollowMode::Tail);
        self.focus_input(window, cx);
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What is picked now, rather than what the latest chat used.
        self.picks = self.picks.for_new_chat();
        self.current = None;
        self.notice = None;
        self.renaming = None;
        self.deleting = None;
        self.sync(window, cx);
        self.focus_input(window, cx);
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if (text.is_empty() && self.drafts.is_empty()) || self.is_running(cx) {
            return;
        }
        if self
            .drafts
            .iter()
            .any(|d| d.accepted.kind == AttachmentKind::Image)
            && !self.takes_images(cx)
        {
            self.notice = Some(
                t("This model doesn't take images. Remove them, or pick another model.")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let sent = self.hub.update(cx, |hub, cx| {
            hub.send(self.current, self.picks.clone(), text, &self.drafts, cx)
        });
        match sent {
            Ok(id) => {
                self.current = Some(id);
                self.drafts.clear();
                self.notice = None;
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.sync(window, cx);
                self.list.set_follow_mode(FollowMode::Tail);
            }
            Err(why) => self.notice = Some(why),
        }
        cx.notify();
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.current else { return };
        let picks = self.picks.clone();
        self.notice = self
            .hub
            .update(cx, |hub, cx| hub.retry(id, picks, cx))
            .err();
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    fn is_running(&self, cx: &App) -> bool {
        self.current
            .is_some_and(|id| self.hub.read(cx).is_running(id))
    }

    fn takes_images(&self, cx: &App) -> bool {
        models::images_for(
            self.picks.harness,
            &self.models(cx),
            self.picks.model.as_deref(),
        )
    }

    fn start_rename(&mut self, chat: &ChatSummary, window: &mut Window, cx: &mut Context<Self>) {
        let title = chat.title.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        cx.subscribe_in(&input, window, |this, input, event, _, cx| {
            if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                return;
            }
            // Enter takes the box away, which then loses the focus as well.
            let Some((id, _)) = this.renaming.take_if(|(_, open)| open == input) else {
                return;
            };
            let title = input.read(cx).value().to_string();
            if let Err(why) = this.hub.update(cx, |hub, cx| hub.rename(id, &title, cx)) {
                this.notice = Some(why);
            }
            cx.notify();
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        self.deleting = None;
        self.renaming = Some((chat.id, input));
        cx.notify();
    }

    fn delete(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.deleting = None;
        self.hub.update(cx, |hub, cx| hub.delete(id, cx));
        cx.notify();
    }

    fn search_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.searching = None;
            self.found = None;
            self.history_generation = None;
            self.sync_history(cx);
            cx.notify();
            return;
        }
        // Another key replaces this, and so ends it.
        self.searching = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_PAUSE).await;
            let Ok(search) = this.read_with(cx, |this, cx| this.hub.read(cx).search(query, cx))
            else {
                return;
            };
            let found = search.await;
            let _ = this.update(cx, |this, cx| {
                this.found = Some(found);
                this.history_generation = None;
                this.sync_history(cx);
                cx.notify();
            });
        }));
    }

    // --- attachments ---

    fn attach(&mut self, name: String, bytes: Vec<u8>) {
        match attach::accept(&bytes) {
            Ok(accepted) => self.drafts.push(Draft {
                name,
                accepted,
                bytes: bytes.into(),
            }),
            Err(why) => self.refuse(&name, why),
        }
    }

    fn refuse(&mut self, name: &str, why: Refused) {
        self.notice = Some(match why {
            Refused::Kind => tf(
                "{file} is neither text nor an image, so it can't be attached.",
                &[("file", name)],
            ),
            Refused::TooLarge(max) => tf(
                "{file} is too large to attach. The limit is {size} KB.",
                &[("file", name), ("size", &(max / 1000).to_string())],
            ),
        });
    }

    fn attach_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.notice = None;
        cx.spawn(async move |this, cx| {
            for path in paths {
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                let read = cx.background_spawn(async move {
                    // Not to read in a film to find that it is too large.
                    match std::fs::metadata(&path) {
                        Ok(about) if about.len() > IMAGE_MAX_BYTES as u64 => Ok(None),
                        _ => std::fs::read(&path).map(Some),
                    }
                });
                let read = read.await;
                let _ = this.update(cx, |this, cx| {
                    match read {
                        Ok(Some(bytes)) => this.attach(name, bytes),
                        Ok(None) => this.refuse(&name, Refused::TooLarge(IMAGE_MAX_BYTES)),
                        Err(e) => {
                            this.notice = Some(tf(
                                "{file} can't be read: {error}",
                                &[("file", &name), ("error", &e.to_string())],
                            ))
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn choose_files(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("Attach")),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await {
                let _ = this.update(cx, |this, cx| this.attach_files(paths, cx));
            }
        })
        .detach();
    }

    /// Attach what is on the clipboard, if it is an image or files. `false` leaves
    /// the paste to the message box.
    fn paste_files(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                    self.notice = None;
                    self.attach(t("Pasted image").to_string(), image.bytes.clone());
                    cx.notify();
                    return true;
                }
                ClipboardEntry::ExternalPaths(paths) if !paths.paths().is_empty() => {
                    self.attach_files(paths.paths().to_vec(), cx);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    // --- drawing ---

    fn render_history(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let empty = match (&self.found, self.history.is_empty()) {
            (_, false) => None,
            (Some(_), true) => Some(t("No chats match.")),
            (None, true) => self
                .hub
                .read(cx)
                .is_listed()
                .then(|| t("Your chats will be listed here.")),
        };
        div()
            .flex_none()
            .w(px(HISTORY_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search).small().cleanable(true)),
                    )
                    .child(
                        Button::new("chat-new")
                            .small()
                            .outline()
                            .icon(IconName::Plus)
                            .tooltip(t("New chat"))
                            .on_click(cx.listener(|this, _, window, cx| this.new_chat(window, cx))),
                    ),
            )
            .children(empty.map(|text| div().p_3().text_sm().text_color(muted).child(text)))
            .child(
                uniform_list(
                    "chat-history",
                    self.history.len(),
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range
                            .map(|ix| this.render_history_row(ix, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .px_2()
                .pb_2(),
            )
    }

    fn render_history_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = div()
            .w_full()
            .h(px(HISTORY_ROW))
            .flex()
            .items_center()
            .text_sm();
        let chat = match self.history.get(ix) {
            Some(HistoryRow::Chat(chat)) => chat.clone(),
            Some(HistoryRow::Heading(age)) => {
                return row
                    .px_2()
                    .pt_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(age.label())
                    .into_any_element();
            }
            None => return row.into_any_element(),
        };
        let id = chat.id;
        if let Some((_, input)) = self.renaming.as_ref().filter(|(at, _)| *at == id) {
            return row
                .child(Input::new(input).small().w_full())
                .into_any_element();
        }
        if self.deleting == Some(id) {
            return row
                .px_2()
                .gap_1()
                .child(div().flex_1().min_w_0().truncate().child(t("Delete it?")))
                .child(
                    Button::new(("chat-delete-yes", ix))
                        .xsmall()
                        .danger()
                        .label(t("Delete"))
                        .tooltip(t(
                            "Deletes muxel's copy. The CLI that answered may keep its own.",
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| this.delete(id, cx))),
                )
                .child(
                    Button::new(("chat-delete-no", ix))
                        .xsmall()
                        .ghost()
                        .label(t("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.deleting = None;
                            cx.notify();
                        })),
                )
                .into_any_element();
        }
        let selected = self.current == Some(id);
        let running = self.hub.read(cx).is_running(id);
        let group = SharedString::from(format!("chat-row-{ix}"));
        let title: SharedString = if chat.title.is_empty() {
            t("Untitled")
        } else {
            chat.title.clone().into()
        };
        row.id(("chat-row", ix))
            .group(group.clone())
            .px_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .when(selected, |row| row.bg(cx.theme().secondary))
            .hover(|row| row.bg(cx.theme().secondary_hover))
            .on_click(cx.listener(move |this, _, window, cx| this.open_chat(id, window, cx)))
            .child(
                harness_icon(chat.picks.harness)
                    .xsmall()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(div().flex_1().min_w_0().truncate().child(title))
            .when(running, |row| {
                row.child(
                    div()
                        .flex_none()
                        .size(px(7.0))
                        .rounded_full()
                        .bg(cx.theme().primary),
                )
            })
            .child(
                div()
                    .flex_none()
                    .flex()
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .child(
                        Button::new(("chat-rename", ix))
                            .xsmall()
                            .ghost()
                            .icon(Icon::empty().path("icons/pencil.svg"))
                            .tooltip(t("Rename"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.start_rename(&chat, window, cx)
                            })),
                    )
                    .child(
                        Button::new(("chat-delete", ix))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip(t("Delete"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.renaming = None;
                                this.deleting = Some(id);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn title(&self, cx: &App) -> SharedString {
        self.current
            .and_then(|id| self.hub.read(cx).chat(id))
            .map(|chat| SharedString::from(chat.title.clone()))
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| t("New chat"))
    }

    /// Over the conversation in the main window. A window of its own has the title
    /// in its title bar, which is also what moves and closes it.
    fn render_header(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .h(px(40.0))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_semibold()
                    .child(self.title(cx)),
            )
            .child(
                Button::new("chat-popout")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .tooltip(t("Pop out into its own window"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let current = this.current;
                        if let Some(app) = this.app.upgrade() {
                            app.update(cx, |app, cx| {
                                app.close_chat_view(cx);
                                app.pop_out_chat(current, cx);
                            });
                        }
                    })),
            )
            .child(
                Button::new("chat-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t("Back to panes"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(app) = this.app.upgrade() {
                            app.update(cx, |app, cx| app.close_chat_view(cx));
                        }
                    })),
            )
    }

    /// What answered: "Claude · Opus 5.6 · High".
    fn answered_by(&self, picks: &ChatPicks, cx: &App) -> String {
        let mut parts = vec![picks.harness.label().to_string()];
        if let Some(model) = &picks.model {
            let models = self.hub.read(cx).models(picks.harness).models;
            let name = models
                .iter()
                .find(|m| m.id == *model)
                .map(|m| m.name.clone())
                .filter(|name| !name.is_empty());
            parts.push(name.unwrap_or_else(|| model.clone()));
        }
        if let Some(effort) = &picks.effort {
            parts.push(effort_label(effort).to_string());
        }
        parts.join(" · ")
    }

    fn render_message(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        // A row is laid out on its own, so what centres the column is inside it.
        div()
            .w_full()
            .flex()
            .justify_center()
            .child(self.render_message_column(ix, cx))
            .into_any_element()
    }

    fn render_message_column(&mut self, ix: usize, cx: &mut Context<Self>) -> Div {
        let column = div()
            .w_full()
            .max_w(px(COLUMN))
            .px_4()
            .py_2()
            .when(ix == 0, |s| s.pt_4());
        let hub = self.hub.read(cx);
        let Some(chat) = self.current.and_then(|id| hub.chat(id)) else {
            return column;
        };
        let Some(message) = chat.messages.get(ix).cloned() else {
            return column;
        };
        let id = chat.id;
        let last = ix + 1 == chat.messages.len();
        let paths: Vec<Option<PathBuf>> = message
            .attachments
            .iter()
            .map(|a| {
                hub.attachment_path(id, a)
                    .filter(|_| a.kind == AttachmentKind::Image)
            })
            .collect();
        if message.role == Role::User {
            return column.child(self.render_user_message(ix, &message, paths, cx));
        }
        // Who answers is said where it changes.
        let before = chat.messages[..ix]
            .iter()
            .rev()
            .find_map(|m| m.picks.clone());
        let who = message.picks.clone().filter(|picks| {
            before.is_none_or(|before| {
                ChatPicks {
                    web: picks.web,
                    ..before
                } != *picks
            })
        });
        column.child(self.render_reply(ix, &message, who, id, last, cx))
    }

    fn render_user_message(
        &self,
        ix: usize,
        message: &ChatMessage,
        paths: Vec<Option<PathBuf>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let group = SharedString::from(format!("chat-message-{ix}"));
        div()
            .group(group.clone())
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .children(message.attachments.iter().zip(paths).map(|(file, path)| {
                match path {
                    Some(path) => img(path)
                        .max_h(px(200.0))
                        .max_w(px(320.0))
                        .rounded(cx.theme().radius_lg)
                        .into_any_element(),
                    None => chip(&file.name, file.kind, cx).into_any_element(),
                }
            }))
            .when(!message.text.is_empty(), |s| {
                s.child(
                    div()
                        .max_w(relative(0.85))
                        .px_3()
                        .py_2()
                        .rounded(cx.theme().radius_lg)
                        .bg(cx.theme().secondary)
                        .child(SharedString::from(message.text.clone())),
                )
                .child(
                    div()
                        .invisible()
                        .group_hover(group, |s| s.visible())
                        .child(copy_button(("chat-copy", ix), message.text.clone())),
                )
            })
    }

    fn render_reply(
        &mut self,
        ix: usize,
        message: &ChatMessage,
        who: Option<ChatPicks>,
        chat: Uuid,
        last: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let muted = cx.theme().muted_foreground;
        let who = who.map(|picks| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .text_xs()
                .text_color(muted)
                .child(harness_icon(picks.harness).xsmall())
                .child(self.answered_by(&picks, cx))
        });
        let hub = self.hub.read(cx);
        let running = message.outcome == Outcome::Running;
        let elsewhere = running && !hub.is_running(chat);
        let trouble = hub.trouble(chat).map(str::to_string).filter(|_| running);
        let waiting = running && message.text.is_empty();
        let Some(row) = self.rows.get(ix) else {
            return div();
        };
        let open = row.thinking_open;
        let thinking = (!message.thinking.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .child(
                    Button::new(("chat-thinking", ix))
                        .xsmall()
                        .ghost()
                        .icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(t("Thinking"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(row) = this.rows.get_mut(ix) {
                                row.thinking_open = !row.thinking_open;
                                this.list.remeasure_items(ix..ix + 1);
                                cx.notify();
                            }
                        })),
                )
                .when(open, |s| {
                    s.child(
                        div()
                            .ml_2()
                            .pl_3()
                            .border_l_2()
                            .border_color(cx.theme().border)
                            .text_sm()
                            .text_color(muted)
                            .child(TextView::new(&row.thinking.view).selectable(true)),
                    )
                })
        });
        let note = |text: String| div().text_sm().text_color(muted).child(text);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(who)
            .children(thinking)
            .when(!message.lookups.is_empty(), |s| {
                s.child(
                    note(tf(
                        "Looked up: {what}",
                        &[("what", &message.lookups.join(" · "))],
                    ))
                    .text_xs(),
                )
            })
            .when(!message.text.is_empty(), |s| {
                s.child(
                    TextView::new(&row.body.view)
                        .selectable(true)
                        .code_block_actions(|block, _, _| {
                            Clipboard::new("copy-code")
                                .value(block.code())
                                .tooltip(t("Copy"))
                        })
                        .on_link_click(|url, _, _, cx| {
                            // What a model wrote opens a page and nothing else.
                            if is_web_link(url) {
                                cx.open_url(url);
                            }
                        }),
                )
            })
            .when(waiting && !elsewhere, |s| {
                s.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(Spinner::new().small())
                        .child(note(t("Waiting for the reply…").to_string())),
                )
            })
            .when(elsewhere, |s| {
                s.child(note(
                    t("Another muxel window is answering this.").to_string(),
                ))
            })
            .children(trouble.map(note))
            .when(message.outcome == Outcome::Stopped, |s| {
                s.child(note(t("Stopped.").to_string()))
            })
            .when(message.outcome == Outcome::Failed, |s| {
                s.child(render_failure(message, cx))
            })
            .when(!running, |s| {
                s.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(!message.text.is_empty(), |s| {
                            s.child(copy_button(("chat-copy", ix), message.text.clone()))
                        })
                        .when(last, |s| {
                            s.child(
                                Button::new("chat-retry")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::empty().path("icons/rotate-ccw.svg"))
                                    .tooltip(t("Answer again, with what is picked below"))
                                    .on_click(cx.listener(|this, _, _, cx| this.retry(cx))),
                            )
                        }),
                )
            })
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .px_4()
            .text_center()
            .text_color(cx.theme().muted_foreground)
            .child(
                Icon::empty()
                    .path("icons/message-square.svg")
                    .size(px(32.0)),
            )
            .child(
                div()
                    .text_lg()
                    .text_color(cx.theme().foreground)
                    .child(t("Ask anything")),
            )
            .child(div().text_sm().child(t(
                "Chats can't see your files or run commands. Attach what a model should read.",
            )))
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> Div {
        let running = self.is_running(cx);
        let ready = !self.input.read(cx).value().trim().is_empty() || !self.drafts.is_empty();
        let drafts = self.drafts.iter().enumerate().map(|(ix, draft)| {
            chip(&draft.name, draft.accepted.kind, cx).child(
                Button::new(("chat-detach", ix))
                    .xsmall()
                    .ghost()
                    .icon(IconName::Close)
                    .tooltip(t("Remove"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.drafts.remove(ix);
                        this.notice = None;
                        cx.notify();
                    })),
            )
        });
        let send = if running {
            Button::new("chat-stop")
                .small()
                .icon(Icon::empty().path("icons/circle-stop.svg"))
                .tooltip(t("Stop"))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(id) = this.current {
                        this.hub.update(cx, |hub, _| hub.stop(id));
                    }
                }))
        } else {
            Button::new("chat-send")
                .small()
                .primary()
                .icon(IconName::ArrowUp)
                .disabled(!ready)
                .tooltip(t("Send"))
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        };
        let warning = self.notice.clone().or_else(|| {
            self.hub
                .read(cx)
                .save_error()
                .map(|e| tf("The chat couldn't be saved: {error}", &[("error", e)]))
        });
        div()
            .flex_none()
            .w_full()
            .max_w(px(COLUMN))
            .mx_auto()
            .px_4()
            .pb_3()
            .pt_1()
            .flex()
            .flex_col()
            .gap_2()
            .children(
                warning.map(|text| div().text_sm().text_color(cx.theme().warning).child(text)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().input)
                    .bg(cx.theme().background)
                    .when(!self.drafts.is_empty(), |s| {
                        s.child(div().flex().flex_wrap().gap_1().children(drafts))
                    })
                    .child(
                        div()
                            .capture_action(cx.listener(|this, _: &input::Paste, _, cx| {
                                if this.paste_files(cx) {
                                    cx.stop_propagation();
                                }
                            }))
                            .child(Input::new(&self.input).appearance(false)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap_1()
                            .child(
                                // In a narrow window these take more lines, and
                                // Send stays where it is.
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .child(self.render_harness_picker(cx))
                                    .child(self.render_model_picker(cx))
                                    .children(self.render_effort_picker(cx))
                                    .child(self.render_web_toggle(cx))
                                    .child(
                                        Button::new("chat-attach")
                                            .small()
                                            .ghost()
                                            .icon(Icon::empty().path("icons/paperclip.svg"))
                                            .tooltip(if self.takes_images(cx) {
                                                t("Attach images or text files")
                                            } else {
                                                t("Attach text files")
                                            })
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.choose_files(cx)),
                                            ),
                                    ),
                            )
                            .child(div().flex_none().child(send)),
                    ),
            )
    }

    fn render_harness_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let picked = self.picks.harness;
        let view = cx.entity().downgrade();
        let hub = self.hub.read(cx);
        let installed = Harness::ALL.map(|h| (h, hub.is_installed(h)));
        Button::new("chat-harness")
            .small()
            .ghost()
            .icon(harness_icon(picked))
            .label(picked.label())
            .dropdown_caret(true)
            .tooltip(t("Which CLI answers"))
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                for (harness, installed) in installed {
                    let view = view.clone();
                    let label = if installed {
                        harness.label().to_string()
                    } else {
                        tf("{harness} (not installed)", &[("harness", harness.label())])
                    };
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .icon(harness_icon(harness))
                            .checked(harness == picked)
                            .disabled(!installed)
                            .on_click(move |_, window, cx| {
                                let _ = view
                                    .update(cx, |this, cx| this.pick_harness(harness, window, cx));
                            }),
                    );
                }
                menu
            })
    }

    fn render_model_picker(&self, cx: &mut Context<Self>) -> Div {
        let list = self.hub.read(cx).models(self.picks.harness);
        let harness = self.picks.harness;
        let picker = match &self.custom_model {
            Some(input) => Input::new(input).small().into_any_element(),
            None => Select::new(&self.model_select)
                .small()
                .appearance(false)
                .menu_width(px(340.0))
                .search_placeholder(t("Search models"))
                .into_any_element(),
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(div().w(px(210.0)).child(picker))
            .child(
                Button::new("chat-models-refresh")
                    .xsmall()
                    .ghost()
                    .loading(list.loading)
                    .icon(if list.error.is_some() {
                        Icon::from(IconName::TriangleAlert)
                    } else {
                        Icon::empty().path("icons/refresh.svg")
                    })
                    .tooltip(match &list.error {
                        Some(error) => tf(
                            "The models couldn't be listed: {error}. Click to try again.",
                            &[("error", error)],
                        )
                        .into(),
                        None => t("List the models again"),
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.hub.update(cx, |hub, cx| {
                            hub.look_for_programs();
                            hub.refresh_models(harness, cx)
                        })
                    })),
            )
    }

    /// `None` for a model that has no levels.
    fn render_effort_picker(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let efforts = self.efforts(cx);
        if efforts.is_empty() {
            return None;
        }
        let picked = self.picks.effort.clone();
        let label = match &picked {
            Some(effort) => tf("Thinking: {level}", &[("level", &effort_label(effort))]),
            None => t("Thinking: default").to_string(),
        };
        let view = cx.entity().downgrade();
        Some(
            Button::new("chat-effort")
                .small()
                .ghost()
                .label(label)
                .dropdown_caret(true)
                .tooltip(t("How much the model thinks before it answers"))
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                    let levels = std::iter::once(None).chain(efforts.iter().cloned().map(Some));
                    for effort in levels {
                        let view = view.clone();
                        let label = match &effort {
                            Some(effort) => effort_label(effort),
                            None => t("Default"),
                        };
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(effort == picked)
                                .on_click(move |_, window, cx| {
                                    let effort = effort.clone();
                                    let _ = view.update(cx, |this, cx| {
                                        this.picks.effort = effort;
                                        this.picks_changed(window, cx);
                                    });
                                }),
                        );
                    }
                    menu
                }),
        )
    }

    fn render_web_toggle(&self, cx: &mut Context<Self>) -> Button {
        let on = self.picks.web;
        let able = self.picks.harness.has_web();
        Button::new("chat-web")
            .small()
            .ghost()
            .icon(IconName::Globe)
            .label(t("Web"))
            .selected(on)
            .disabled(!able)
            .tooltip(if !able {
                tf(
                    "{harness} has no web search",
                    &[("harness", self.picks.harness.label())],
                )
                .into()
            } else if on {
                t("Web search is on for this chat")
            } else {
                t("Let the model search the web in this chat")
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.picks.web = !this.picks.web;
                this.picks_changed(window, cx);
            }))
    }
}

/// An attachment by its name.
fn chip(name: &str, kind: AttachmentKind, cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_0p5()
        .rounded(cx.theme().radius)
        .bg(cx.theme().secondary)
        .text_xs()
        .child(match kind {
            AttachmentKind::Image => Icon::from(IconName::Frame).xsmall(),
            AttachmentKind::Text => Icon::from(IconName::File).xsmall(),
        })
        .child(
            div()
                .max_w(px(220.0))
                .truncate()
                .child(SharedString::from(name.to_string())),
        )
}

fn copy_button(id: impl Into<ElementId>, text: String) -> Clipboard {
    Clipboard::new(id).value(text).tooltip(t("Copy"))
}

fn render_failure(message: &ChatMessage, cx: &App) -> Div {
    let error = message.error.clone().unwrap_or_default();
    let hint = message
        .picks
        .as_ref()
        .filter(|_| looks_signed_out(&error))
        .map(|picks| {
            tf(
                "If {harness} isn't signed in, run \"{command}\" in a terminal pane, then try \
                 again.",
                &[
                    ("harness", picks.harness.label()),
                    ("command", picks.harness.sign_in_command()),
                ],
            )
        });
    div()
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().danger)
        .text_sm()
        .child(SharedString::from(error))
        .children(hint.map(|hint| div().text_color(cx.theme().muted_foreground).child(hint)))
}

/// A link that opens a page or an email, rather than a file or another app.
fn is_web_link(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
}

impl Render for ChatView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let conversation = if self.rows.is_empty() {
            self.render_welcome(cx).into_any_element()
        } else {
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, ix, _, cx| this.render_message(ix, cx)),
                    )
                    .size_full(),
                )
                .vertical_scrollbar(&self.list)
                .into_any_element()
        };
        let title_bar = self.popped_out.then(|| {
            TitleBar::new().child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_semibold()
                    .child(self.title(cx)),
            )
        });
        let body = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .child(self.render_history(cx))
            .child(
                div()
                    .id("chat-main")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .drag_over::<ExternalPaths>(|s, _, _, cx| s.bg(cx.theme().drop_target))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        this.attach_files(paths.paths().to_vec(), cx)
                    }))
                    .when(!self.popped_out, |main| main.child(self.render_header(cx)))
                    .child(conversation)
                    .child(self.render_composer(cx)),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .children(title_bar)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Age, CUSTOM, ChatModel, ChatSummary, HistoryRow, ModelItem, SearchableListItem,
        history_rows, is_web_link, model_items,
    };
    use chrono::NaiveDate;
    use muxel_core::Uuid;
    use muxel_core::chat::{ChatFile, ChatPicks, Harness};
    use std::collections::HashSet;

    fn model(id: &str, name: &str, is_default: bool) -> ChatModel {
        ChatModel {
            id: id.into(),
            name: name.into(),
            efforts: Vec::new(),
            images: true,
            is_default,
        }
    }

    fn values(items: &[ModelItem]) -> Vec<&str> {
        items.iter().map(|i| i.value.as_str()).collect()
    }

    #[test]
    fn the_model_picker_starts_with_the_default_and_ends_with_your_own() {
        let models = [model("a", "Alpha", false), model("b", "Beta", true)];
        let items = model_items(&models, None);
        assert_eq!(values(&items), ["", "a", "b", CUSTOM]);
        assert!(items[0].title.contains("Beta"));
        assert_eq!(values(&model_items(&models, Some("a"))).len(), 4);
        // One that isn't listed is there while it is picked.
        assert_eq!(
            values(&model_items(&models, Some("mine"))),
            ["", "mine", "a", "b", CUSTOM]
        );
        assert_eq!(values(&model_items(&[], None)), ["", CUSTOM]);
    }

    #[test]
    fn models_are_found_by_name_and_by_id_in_any_order() {
        let items = model_items(&[model("zai/glm-5", "GLM 5 (zai)", false)], None);
        let found = |query: &str| items[1].matches(query);
        assert!(found("glm") && found("ZAI glm") && found("glm-5") && found(""));
        assert!(!found("opus"));
        assert!(items.last().unwrap().matches("opus"), "the way on stays");
    }

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, d).unwrap()
    }

    #[test]
    fn chats_are_grouped_by_age() {
        for (then, age) in [
            (day(31), Age::Today),
            (day(30), Age::Yesterday),
            (day(29), Age::Week),
            (day(24), Age::Week),
            (day(23), Age::Month),
            (day(1), Age::Month),
            (NaiveDate::from_ymd_opt(2026, 2, 28).unwrap(), Age::Older),
        ] {
            assert_eq!(Age::of(then, day(31)), age, "{then}");
        }
        assert_eq!(Age::of(day(31), day(30)), Age::Today, "a clock ahead");
    }

    #[test]
    fn a_heading_is_said_once_and_only_over_something() {
        let chat = |at: i64| -> ChatSummary {
            let mut chat = ChatFile::new(ChatPicks::new(Harness::Claude), at);
            chat.updated_at = at;
            chat.summary()
        };
        let now = 1_772_000_000;
        let today = super::local_day(now);
        let chats = [chat(now), chat(now), chat(now - 86_400 * 100)];
        let rows = history_rows(&chats, None, today);
        let heading = |ix: usize| matches!(rows[ix], HistoryRow::Heading(_));
        assert_eq!(rows.len(), 5);
        assert!(heading(0) && !heading(1) && !heading(2) && heading(3));

        let found: HashSet<Uuid> = [chats[2].id].into();
        assert_eq!(
            history_rows(&chats, Some(&found), today),
            [
                HistoryRow::Heading(Age::Older),
                HistoryRow::Chat(chats[2].clone())
            ]
        );
        assert!(history_rows(&chats, Some(&HashSet::new()), today).is_empty());
    }

    #[test]
    fn only_pages_and_email_open_from_a_reply() {
        for url in [
            "https://a.example",
            "HTTP://a.example",
            "mailto:a@b.example",
        ] {
            assert!(is_web_link(url), "{url}");
        }
        for url in ["file:///etc/passwd", "javascript:1", "/tmp/x", "muxel://x"] {
            assert!(!is_web_link(url), "{url}");
        }
    }
}
