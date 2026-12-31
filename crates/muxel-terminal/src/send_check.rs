//! Whether Claude or Codex is at its prompt, for an unforced `muxel ctl send`: its input
//! box is on the screen, and nothing is in it. Startup input and the checks after Enter
//! have their own readers in [`crate::startup`].

use crate::startup::{CODEX_MARKERS, SHELL_MARK, Screen, codex_footer};
use std::ops::Range;
use std::time::Duration;
use unicode_width::UnicodeWidthChar as _;

/// How long after a key or paste an input box that looks empty may still be the
/// one from before it: an agent can draw what it was given late.
const SETTLE: Duration = Duration::from_secs(3);

/// The row Codex draws in place of its status line after Esc in an empty box.
const CODEX_ESC_HINT: &str = "esc again to edit previous message";

/// How both agents begin the label they show in place of pasted text or an image.
const PASTE_LABELS: [&str; 2] = ["[Pasted ", "[Image #"];

/// Most rows a menu's highlighted choice can be above its key hints.
const MENU_ROWS: usize = 24;

/// Most rows a highlighted choice can be below the question it answers.
const QUESTION_ROWS: usize = 12;

/// Why an unforced `muxel ctl send` withholds the paste or its Enter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendRefusal {
    /// Claude's live footer still offers to interrupt the current turn.
    Working,
    /// The input box can't be read: the agent isn't ready, or is asking something, and
    /// Enter would pick an answer.
    PromptHidden,
    /// The last prompt muxel pasted never got its Enter, and is or may be in the
    /// input box still.
    LeftoverPaste,
    /// The input box holds text, which the prompt would be added to.
    TypedText,
    /// A key or paste went in moments ago, and the input box may not show it yet.
    RecentInput,
}

/// The agents whose input box can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Agent {
    Claude,
    Codex,
}

/// What went into a terminal since its last Enter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SinceEnter {
    /// How long ago the last key or paste was. A bare Esc doesn't count: it puts
    /// in no text, and text it brings back is drawn.
    pub typed: Option<Duration>,
    /// How long ago ctl pasted a prompt.
    pub pasted: Option<Duration>,
    /// ctl's input is still on its way through tmux.
    pub under_way: bool,
    /// The program wrote output that isn't on the screen yet.
    pub undrawn: bool,
}

impl SinceEnter {
    /// Whether the input box may not show it all yet.
    fn recent(&self) -> bool {
        self.under_way
            || [self.typed, self.pasted]
                .into_iter()
                .flatten()
                .any(|age| age < SETTLE)
    }

    /// Whether an input box that looks empty may be the one from before the last input.
    fn unsettled(&self) -> bool {
        self.recent() || self.undrawn && self.typed.is_some()
    }
}

/// What an agent's input box holds, as its screen shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputBox {
    /// Blank, or holding only the agent's own suggestion.
    Empty,
    /// Looks empty, but isn't for sure: it may not show the last key, paste or output
    /// yet, or somebody typed and what they typed can look like this. With the cursor at
    /// its start, that's a draft in a terminal without colour, and one that begins with
    /// blank lines in a Codex before 0.179.
    Settling,
    /// Text that hasn't been sent, as it is drawn: a row to a line, without the prompt
    /// mark and the indent.
    Text(String),
}

/// A terminal's screen, with what it draws dim told apart.
pub(crate) struct SendScreen {
    pub screen: Screen,
    /// `screen.text` with a space for every dim cell.
    pub undimmed: String,
    /// The rows with something dim or in colour in them.
    pub styled: Vec<usize>,
}

/// Where an input box is on the screen.
struct BoxRows {
    rows: Range<usize>,
    /// No lower edge proves that it's one: see [`codex_open_rows`].
    open: bool,
}

impl SendScreen {
    /// Why an unforced send types nothing. Through tmux, tmux's own status line can be the
    /// last row.
    pub(crate) fn refusal(
        &self,
        agent: Agent,
        through_tmux: bool,
        since: SinceEnter,
    ) -> Option<SendRefusal> {
        if agent == Agent::Claude && self.screen.claude_interrupt_hint() {
            return Some(SendRefusal::Working);
        }
        let found = match self.input_box(agent, since) {
            Some(InputBox::Text(_)) => Some(SendRefusal::TypedText),
            Some(InputBox::Settling) => since.unsettled().then_some(SendRefusal::RecentInput),
            Some(InputBox::Empty) => None,
            None if !self.goes_on_unread(agent, through_tmux, false) => {
                return Some(SendRefusal::PromptHidden);
            }
            // Refusing for anything typed since Enter would never end by itself:
            // a key that puts in no text would hold off every later send.
            None if since.pasted.is_some() => Some(SendRefusal::LeftoverPaste),
            None => since.recent().then_some(SendRefusal::RecentInput),
        };
        found.map(|refusal| match since.pasted {
            Some(_) => SendRefusal::LeftoverPaste,
            None => refusal,
        })
    }

    /// Why the Enter for a just-pasted prompt must be withheld.
    pub(crate) fn enter_refusal(
        &self,
        agent: Agent,
        through_tmux: bool,
        prompt: &str,
    ) -> Option<SendRefusal> {
        if agent == Agent::Claude && self.screen.claude_interrupt_hint() {
            return Some(SendRefusal::Working);
        }
        let ready = self.box_rows(agent).is_some_and(|found| !found.open)
            || (agent == Agent::Codex && codex_holds(&self.screen, prompt))
            || self.goes_on_unread(agent, through_tmux, true);
        (!ready).then_some(SendRefusal::PromptHidden)
    }

    /// Whether a send goes on though the agent's input box can't be read. Only in tmux:
    /// a split can have the cursor there, or another window can be in front of the agent,
    /// which can be ready all the same. The questions muxel knows still count.
    fn goes_on_unread(&self, agent: Agent, through_tmux: bool, pasted: bool) -> bool {
        let rows: Vec<&str> = self.screen.text.lines().map(str::trim_end).collect();
        let above_status = &rows[..rows.len().saturating_sub(1)];
        // To complete a name in the prompt, Codex opens a list under it that can look like
        // a menu. The cursor stays in the prompt then. Over a menu Codex hides it.
        let list = pasted && agent == Agent::Codex && self.screen.cursor_visible;
        through_tmux
            && (list
                || !(menu_open(&rows)
                    || menu_open(above_status)
                    || agent == Agent::Claude && plan_approval(&rows)))
    }

    /// What the agent's input box holds, or `None` if it can't be read.
    pub(crate) fn input_box(&self, agent: Agent, since: SinceEnter) -> Option<InputBox> {
        self.read(self.box_rows(agent)?, since)
    }

    /// [`Self::input_box`] where muxel only guesses which agent runs. A shell's prompt can
    /// look like the box of a Codex that has just started, so that one isn't read.
    pub(crate) fn framed_input_box(&self, agent: Agent, since: SinceEnter) -> Option<InputBox> {
        self.read(self.box_rows(agent).filter(|found| !found.open)?, since)
    }

    /// The screen's text without the agent's input box, or `None` if that can't be read.
    pub(crate) fn beside_input_box(&self, agent: Agent) -> Option<String> {
        let BoxRows { rows, .. } = self.box_rows(agent)?;
        let beside = |&(row, _): &(usize, &str)| !rows.contains(&row);
        let lines = self.screen.text.lines().enumerate().filter(beside);
        Some(lines.map(|(_, line)| line).collect::<Vec<_>>().join("\n"))
    }

    fn box_rows(&self, agent: Agent) -> Option<BoxRows> {
        let screen = &self.screen;
        let framed = match agent {
            Agent::Claude => screen
                .claude_input_rows(true)
                .or_else(|| screen.claude_input_rows(false)),
            Agent::Codex => codex_input_rows(screen),
        };
        let open = |rows| BoxRows { rows, open: true };
        match framed {
            Some(rows) => Some(BoxRows { rows, open: false }),
            None if agent == Agent::Codex => codex_open_rows(screen).map(open),
            None => None,
        }
    }

    fn read(&self, BoxRows { rows, open }: BoxRows, since: SinceEnter) -> Option<InputBox> {
        let first = self.screen.text.lines().nth(rows.start);
        let prefix = first.map_or(0, indent);
        let shell = first.is_some_and(|row| row.trim_start().starts_with(SHELL_MARK));
        let inside = |text: &str| {
            text.lines()
                .enumerate()
                .skip(rows.start)
                .take(rows.len())
                // Past the prompt mark on the first row, and the indent.
                .map(|(row, line)| {
                    let mark = if row == rows.start { prefix + 1 } else { 0 };
                    let mut line = line.trim_end().chars().skip(mark).peekable();
                    for _ in mark..prefix + 2 {
                        line.next_if(|ch| ch.is_whitespace());
                    }
                    line.collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let drawn = inside(&self.screen.text);
        if shell {
            // Never empty: a prompt added here would run as a command.
            let typed = format!("{SHELL_MARK}{}", drawn.trim_end());
            return (!open).then_some(InputBox::Text(typed));
        }
        let all_dim = inside(&self.undimmed).trim().is_empty();
        // A label is the user's however it is drawn.
        let label = PASTE_LABELS.iter().any(|label| drawn.contains(label));
        let at_start = usize::try_from(self.screen.cursor_row) == Ok(rows.start)
            && self.screen.cursor_column == prefix + 2;
        let several_rows = drawn.trim_end().contains('\n');
        if open && (label || !at_start || !all_dim || several_rows) {
            return None;
        }
        let empty = if since.unsettled() {
            InputBox::Settling
        } else {
            InputBox::Empty
        };
        if drawn.trim().is_empty() {
            // Codex shows its suggestion in an empty box. Without one, and without a line
            // under the box, the rows there can be the rest of a draft. A line in a draft
            // starts further in than the prompt mark.
            let edge = self.screen.text.lines().nth(rows.end);
            let edge = edge.filter(|row| indent(row) <= prefix);
            let sure = since.typed.is_none() || edge.is_some_and(rule);
            return Some(if sure { empty } else { InputBox::Settling });
        }
        // An agent leaves the cursor before its suggestion, and draws it dim where it
        // can. A draft looks the same but for the dim, with the cursor at its start.
        if label || !at_start {
            return Some(InputBox::Text(drawn.trim_end().to_owned()));
        }
        if all_dim || since.typed.is_none() {
            return Some(empty);
        }
        // Only an agent that can draw its suggestion dim tells it from a draft. It shows
        // that in the box and its lower edge: a style elsewhere can be tmux's status line.
        let can_dim = self
            .styled
            .iter()
            .any(|row| (rows.start..=rows.end).contains(row));
        Some(if can_dim {
            InputBox::Text(drawn.trim_end().to_owned())
        } else {
            InputBox::Settling
        })
    }
}

/// The row with Codex's prompt mark: the last one at the screen's edge. An earlier one
/// is a message already sent.
fn codex_prompt_row(rows: &[&str]) -> Option<usize> {
    let prompt = |row: &&str| {
        row.starts_with(CODEX_MARKERS) && highlighted(row).is_some()
            || row
                .strip_prefix(SHELL_MARK)
                .is_some_and(|after| after.is_empty() || after.starts_with(char::is_whitespace))
    };
    rows.iter().rposition(prompt)
}

/// Codex's input box: from its prompt mark to its lower edge, with the cursor inside.
/// That is the line Codex draws there since 0.179, or else the top of its status lines,
/// the last thing it draws. Text in the box can look like any of these, but starts two
/// columns in.
pub(crate) fn codex_input_rows(screen: &Screen) -> Option<Range<usize>> {
    if !screen.cursor_visible || !screen.bracketed_paste {
        return None;
    }
    let rows: Vec<&str> = screen.text.lines().collect();
    let top = codex_prompt_row(&rows)?;
    let below = &rows[top + 1..];
    let edge = below
        .iter()
        .position(|row| indent(row) == 0 && rule(row))
        .or_else(|| {
            let status = below
                .iter()
                .rposition(|row| codex_footer(row) || row.trim() == CODEX_ESC_HINT)?;
            let blank = |row: &&str| row.trim().is_empty();
            let top = below[..status].iter().rposition(blank)? + 1;
            // With more under it, it's a row of the draft over a status line muxel doesn't
            // know. tmux's own status line starts at the screen's edge.
            let mut under = below[status..].iter().skip_while(|row| !blank(row));
            let last = !under.any(|row| !blank(row) && indent(row) >= 2);
            last.then_some(top)
        })?;
    let input = top..top + 1 + edge;
    let indented = |row: &&str| row.trim().is_empty() || indent(row) >= 2;
    let cursor = usize::try_from(screen.cursor_row).ok()?;
    (input.contains(&cursor) && below[..edge].iter().all(indented)).then_some(input)
}

/// The input box of a Codex before 0.179, which draws no line under it, where the rows
/// under it don't show its edge either: just after its start there are none, and a
/// status line can be one muxel doesn't know. Codex marks a menu's choice the same way,
/// so this counts only while it holds nothing but Codex's own suggestion, a dim row.
/// It can go once such a Codex is no longer around.
fn codex_open_rows(screen: &Screen) -> Option<Range<usize>> {
    if !screen.cursor_visible || !screen.bracketed_paste {
        return None;
    }
    let rows: Vec<&str> = screen.text.lines().map(str::trim_end).collect();
    let top = codex_prompt_row(&rows)?;
    let last = rows.iter().rposition(|row| !row.is_empty())?;
    let status = rows[top..=last].iter().rposition(|row| row.is_empty());
    let end = status.map_or(last + 1, |blank| top + blank);
    let below = &rows[top + 1..=last];
    let indented = below.iter().all(|row| row.is_empty() || indent(row) >= 2);
    let cursor = usize::try_from(screen.cursor_row).ok()?;
    (indented && (top..end).contains(&cursor) && !menu_open(&rows)).then_some(top..end)
}

/// Whether `prompt` is all there is from Codex's prompt mark to the row with the cursor,
/// or the label Codex shows for a text of just that length.
pub(crate) fn codex_holds(screen: &Screen, prompt: &str) -> bool {
    let rows: Vec<&str> = screen.text.lines().collect();
    let cursor = usize::try_from(screen.cursor_row).ok();
    let Some(above) = cursor.and_then(|cursor| rows.get(..=cursor)) else {
        return false;
    };
    let Some(top) = codex_prompt_row(above) else {
        return false;
    };
    // Codex wraps the text.
    let bare = |text: &str| {
        let text = without_zero_width(text);
        text.split_whitespace().collect::<String>()
    };
    let drawn = bare(&above[top..].concat());
    let drawn = drawn.strip_prefix(CODEX_MARKERS).unwrap_or(&drawn);
    let label = format!("[Pasted Content {} chars]", prompt.chars().count());
    screen.cursor_visible
        && screen.bracketed_paste
        && (drawn == bare(prompt) || drawn == bare(&label))
}

/// `text` without the characters that take up no cell, such as an accent written after its
/// letter, or the U+FE0F that makes ⚠ an emoji. The text of a screen has none of them, so
/// what an agent was given is compared with what it shows without them.
pub fn without_zero_width(text: &str) -> String {
    text.chars().filter(|ch| ch.width() != Some(0)).collect()
}

/// Whether `text`, as an input box shows it, is `message` and nothing else. A box wraps its
/// text, and a wide character takes two cells, so spaces and line breaks don't count.
pub fn is_message(text: &str, message: &str) -> bool {
    let bare = |text: &str| text.split_whitespace().collect::<String>();
    bare(text) == bare(&without_zero_width(message))
}

/// Whether Claude is asking to approve its plan. It names no key there, so
/// [`menu_open`] doesn't know it.
fn plan_approval(rows: &[&str]) -> bool {
    let choice = |row: &&str| row.trim_start().starts_with('❯') && highlighted(row).is_some();
    let Some(picked) = rows.iter().rposition(choice) else {
        return false;
    };
    let asked = rows[picked.saturating_sub(QUESTION_ROWS)..picked].join(" ");
    let asked = asked.split_whitespace().collect::<Vec<_>>().join(" ");
    asked.contains("Would you like to proceed?") && !rows[picked..].iter().any(|row| rule(row))
}

/// Whether the screen ends in a menu, as far as muxel knows one by its shape: a
/// highlighted choice, another choice in line with it, and under them, as the last
/// thing on screen, what Enter and Esc do. Claude's numbered choices need only Esc
/// there, as in its permission requests. An agent always draws a row of its own under
/// its input box, so a menu quoted in a reply or a draft is never the last thing on
/// screen.
fn menu_open(rows: &[&str]) -> bool {
    let Some(last) = rows.iter().rposition(|row| !row.is_empty()) else {
        return false;
    };
    // A narrow terminal wraps the hints.
    let hints = rows[..=last]
        .iter()
        .rposition(|row| row.is_empty() || rule(row))
        .map_or(0, |edge| edge + 1)
        .max(last.saturating_sub(2));
    let keys = rows[hints..=last].join(" ").to_lowercase();
    let names = |key: &str| {
        keys.split(|ch: char| !ch.is_alphanumeric())
            .any(|word| word == key)
    };
    if !names("esc") {
        return false;
    }
    let reach = last.saturating_sub(MENU_ROWS);
    let above = &rows[reach..=last];
    let marked = |(row, text): (usize, &&str)| Some((row, highlighted(text)?));
    let Some((picked, column)) = above.iter().enumerate().rev().find_map(marked) else {
        return false;
    };
    // Nothing behind the last mark: an empty input box.
    let choice: String = above[picked].chars().skip(column).collect();
    let numbered = choice
        .split_once(". ")
        .is_some_and(|(number, _)| number.parse::<u8>().is_ok());
    // Codex's menus name Enter, and a row under its input box can name Esc alone.
    let request = numbered && above[picked].trim_start().starts_with('❯');
    if choice.is_empty() || !(names("enter") || request) {
        return false;
    }
    // Between two drawn lines it's an input box, and the rows under it are a status
    // line, which can hold any words. One line alone can be part of a menu.
    let over = (reach + picked).checked_sub(1).map(|row| rows[row]);
    let under_a_line = over.is_some_and(|row| row.starts_with(['─', '━']));
    if under_a_line && above[picked + 1..].iter().any(|row| rule(row)) {
        return false;
    }
    let in_line = |row: &&str| indent(row) == column && row.chars().count() > column;
    let listed = |row: &&&str| !row.is_empty();
    above[..picked].iter().rev().take_while(listed).any(in_line)
        || above[picked + 1..].iter().take_while(listed).any(in_line)
}

fn indent(row: &str) -> usize {
    row.chars().take_while(|ch| ch.is_whitespace()).count()
}

/// A line drawn across the screen.
pub(crate) fn rule(row: &str) -> bool {
    let row = row.trim();
    row.chars().count() >= 8 && row.chars().all(|ch| ch == '─' || ch == '━')
}

/// The column of the text after the mark both agents put before the highlighted
/// choice, which is also their prompt mark.
fn highlighted(row: &str) -> Option<usize> {
    let mark = |ch: char| ch == '❯' || CODEX_MARKERS.contains(&ch);
    let after = row.trim_start().strip_prefix(mark)?;
    (after.is_empty() || after.starts_with(char::is_whitespace)).then(|| indent(row) + 2)
}

#[cfg(test)]
mod tests {
    use super::{
        Agent::{self, Claude, Codex},
        InputBox, MENU_ROWS, SETTLE, SendRefusal, SendScreen, SinceEnter, is_message,
    };
    use crate::session::{CommandSpec, PtyReceiver, TerminalSession};
    use crate::startup::Screen;
    use std::sync::Arc;
    use std::time::Duration;

    const RULE: &str =
        "────────────────────────────────────────────────────────────────────────────────";

    impl SendScreen {
        fn takes_enter(&self, agent: Agent, through_tmux: bool, prompt: &str) -> bool {
            self.enter_refusal(agent, through_tmux, prompt).is_none()
        }
    }

    /// A screen written out: `«»` around what is drawn dim, and `▌` just before
    /// the cell the cursor is on. Without `▌` the cursor is hidden.
    fn drawn(sample: &str) -> SendScreen {
        let (mut text, mut undimmed) = (String::new(), String::new());
        let (mut dim, mut row, mut column, mut cursor) = (false, 0, 0, None);
        for ch in sample.chars() {
            match ch {
                '«' => dim = true,
                '»' => dim = false,
                '▌' => cursor = Some((row, column)),
                '\n' => {
                    text.push(ch);
                    undimmed.push(ch);
                    (row, column) = (row + 1, 0);
                }
                _ => {
                    text.push(ch);
                    undimmed.push(if dim { ' ' } else { ch });
                    column += 1;
                }
            }
        }
        let (cursor_row, cursor_column) = cursor.unwrap_or((0, 0));
        let styled = (0..text.lines().count()).collect();
        SendScreen {
            screen: Screen {
                text,
                cursor_column,
                cursor_row,
                cursor_visible: cursor.is_some(),
                bracketed_paste: true,
            },
            undimmed,
            styled,
        }
    }

    /// Claude Code 2.1.322 after a `/model` it kept.
    fn claude(input: &str) -> String {
        format!(
            "❯ /model\n  ⎿  Kept model as Sonnet 5.5\n\n{RULE}\n❯ {input}\n{RULE}\n  ⏵⏵ auto mode on (shift+tab to cycle)"
        )
    }

    /// Codex 0.167.2 after a turn.
    fn codex(input: &str) -> String {
        format!(
            "«› »Reply with the single word ok.\n\n«• »ok\n\n  «Worked for 5s • 13:20»\n\n› {input}\n\n  GPT-6.1-Sol low · Reply ok · Context 98% left · C:\\work\\demo-app"
        )
    }

    /// Codex 0.179.0, which draws rules around its box and a user's own status line.
    fn codex_179(input: &str) -> String {
        format!(
            "  >_ OpenAI Codex (v0.179.0)\n     C:\\work\\demo-app\n\n  Local  ctrl+x b cycle\n\n{RULE}\n› {input}\n{RULE}\n  my-status · 239k · main\n  ← for agents · ? for shortcuts                      ⚠ 3 warnings · f2 to view"
        )
    }

    /// Every box muxel can read, holding `input`.
    fn boxes(input: &str) -> [(Agent, String); 3] {
        [
            (Claude, claude(input)),
            (Codex, codex(input)),
            (Codex, codex_179(input)),
        ]
    }

    /// The same, holding only the agent's own hint.
    fn empty_boxes() -> [(Agent, String); 3] {
        let codex_hint = "▌«Ask Codex to do anything»";
        [
            (Claude, claude("▌«Try \"write a test for <filepath>\"»")),
            (Codex, codex(codex_hint)),
            (Codex, codex_179(codex_hint)),
        ]
    }

    /// Codex 0.167.2 with nothing under its prompt that muxel knows: just after its start,
    /// and with a status line of the user's own.
    fn open_boxes(input: &str) -> [String; 2] {
        let started = format!("  >_ OpenAI Codex (v0.167.2)\n     C:\\work\\demo-app\n\n› {input}");
        let status = format!("{started}\n\n  my-status · main");
        [started, status]
    }

    /// Codex 0.179.0 after `/new` in a git checkout.
    const NEW_CONVERSATION: &str = "• steady\n\n  Worked for 3s • 08:32\n\n  Where should the new conversation run?\n\n› 1. Use current Git worktree  Keep using the current working directory\n  2. Create new Git worktree   Create a separate checkout of this repository in\n                               another directory\n\n  enter select · esc back";

    /// Claude Code 2.1.322's `/model`.
    const MODEL_PICKER: &str = "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n   Select model\n   Switch between Claude models. Your pick becomes the default for new sessions.\n\n     1.  Default (recommended)  Fable 5.2\n     2.  Opus 5.5               For complex work and everyday tasks\n     3.  Fable 5.2              For your toughest challenges\n   ❯ 4.  Sonnet 5.5 ✔           Most efficient for simpler tasks\n     5.  Haiku 5.5              Fastest for quick answers\n     ▸   More models\n\n   ○ Low effort ←/→ to adjust\n\n   Use /fast to turn on Fast mode (Opus 5.5).\n\n   Enter to set as default · s to use this session only · Esc to cancel";

    const MENUS: [&str; 9] = [
        NEW_CONVERSATION,
        MODEL_PICKER,
        "  Trust this folder?\n\n› 1. Trust and continue\n  2. Quit\n\n  enter continue · esc quit",
        "  Would you like to choose Alpha or Beta?\n\n  › 1. Alpha (Recommended)  Choose Alpha for this request.\n    2. Beta                 Choose Beta for this request.\n\n  tab to add notes | enter to submit answer | esc to interrupt",
        "❯ 1. Alpha\n     Choose Alpha.\n  2. Beta\n     Choose Beta.\n\nEnter to select · ↑/↓ to\nnavigate · Esc to cancel",
        // Claude draws a line across this one.
        "Alpha or Beta?\n\n❯ 1. Alpha\n  2. Beta\n  3. Type something.\n────────────────────\n  4. Chat about this\n\nEnter to select · ↑/↓ to navigate · Esc to cancel",
        "Alpha or Beta?\n\n  1. Alpha\n  2. Beta\n  3. Type something.\n────────────────────\n❯ 4. Chat about this\n\nEnter to select · ↑/↓ to navigate · Esc to cancel",
        // Claude's permission requests don't name Enter.
        " Bash command\n\n   cargo test --workspace\n   Run the test suite\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again for cargo test commands in [project]\n   3. No, and tell Claude what to do differently (esc)\n\n Esc to cancel · Tab to amend · ctrl+e to explain",
        " Create file\n note.txt\n\n Do you want to create note.txt?\n   1. Yes\n ❯ 2. Yes, and switch to accept edits\n   3. No\n\n Esc to cancel · Tab to\n amend",
    ];

    /// Claude Code 2.1.312's approval of a plan, once with each choice highlighted. No key
    /// is named on it.
    fn plan_approvals() -> [String; 3] {
        let choices = [
            "1. Yes, and auto-accept edits",
            "2. Yes, and manually approve edits",
            "3. No, keep planning",
        ];
        choices.map(|picked| {
            let marked = |choice| if choice == picked { " ❯ " } else { "   " };
            let choices = choices.map(|choice| format!("{}{choice}", marked(choice)));
            format!(
                " Ready to code?\n\n Here is Claude's plan:\n ╭────────────────────────────────╮\n │ 1. Fix the parser's error path │\n ╰────────────────────────────────╯\n\n Claude has written up a plan and is ready to execute. Would you like to\n proceed?\n\n{}",
                choices.join("\n")
            )
        })
    }

    const NOTHING: SinceEnter = SinceEnter {
        typed: None,
        pasted: None,
        under_way: false,
        undrawn: false,
    };

    fn typed(age: Duration) -> SinceEnter {
        SinceEnter {
            typed: Some(age),
            ..NOTHING
        }
    }

    fn check(agent: Agent, sample: &str, since: SinceEnter) -> Option<SendRefusal> {
        drawn(sample).refusal(agent, false, since)
    }

    #[test]
    fn an_empty_box_takes_a_prompt() {
        let others = [
            (Claude, claude("▌")),
            (Claude, claude("▌«Name the next prime after 13.»")),
            (
                Codex,
                "› ▌«Ask Codex to do anything»\n\n  ? for shortcuts      98% context left".into(),
            ),
            // The status line with a shortcut row under it.
            (
                Codex,
                format!("{}\n  ? for shortcuts", codex("▌«Ask Codex to do anything»")),
            ),
            // After Esc.
            (
                Codex,
                "› ▌«Ask Codex to do anything»\n\n  esc again to edit previous message".into(),
            ),
            // A long folder wraps the status line, and Codex adds its own notices.
            (
                Codex,
                "                    ⚠ weekly limit: 13% left · resets at 16:22 on 11 Dec · /status\n\n› ▌«Ask Codex to do anything»\n\n  GPT-6.2-Astra xhigh · Finish the docs · Context 77% left · C:\\work\\demo-app ·\n  docs/setup · Main [default]\n  ← for agents · ? for shortcuts                      ⚠ 4 warnings · f2 to view"
                    .into(),
            ),
            // A suggestion with brackets in it isn't a label for a paste.
            (Claude, claude("▌«Fix the params in pages/[slug].tsx»")),
        ];
        for (agent, sample) in empty_boxes().into_iter().chain(others) {
            assert_eq!(check(agent, &sample, NOTHING), None, "{sample}");
            assert_eq!(check(agent, &sample, typed(SETTLE)), None, "{sample}");
            // The key may not be drawn yet.
            let undrawn = SinceEnter {
                undrawn: true,
                ..typed(SETTLE)
            };
            let under_way = SinceEnter {
                under_way: true,
                ..NOTHING
            };
            for since in [typed(Duration::ZERO), undrawn, under_way] {
                assert_eq!(
                    check(agent, &sample, since),
                    Some(SendRefusal::RecentInput),
                    "{since:?}\n{sample}"
                );
            }
        }
    }

    #[test]
    fn text_in_the_box_is_a_draft_wherever_the_cursor_is() {
        for input in [
            "fix the login bug▌",
            "fix the ▌login bug",
            "▌fix the login bug",
            "/mo▌",
            "fix the login bug\n  and add a test▌",
            "\n  ▌fix the login bug",
        ] {
            for (agent, sample) in boxes(input) {
                for since in [typed(SETTLE * 100), typed(Duration::ZERO)] {
                    assert_eq!(
                        check(agent, &sample, since),
                        Some(SendRefusal::TypedText),
                        "{since:?}\n{sample}"
                    );
                }
                // Claude puts a prompt back in its box after Esc, with the cursor at
                // its end.
                if !input.starts_with('▌') {
                    let untouched = check(agent, &sample, NOTHING);
                    assert_eq!(untouched, Some(SendRefusal::TypedText), "{sample}");
                }
            }
        }
    }

    #[test]
    fn codexs_box_reads_the_same_at_its_highest_effort() {
        let hint = "▌«Ask Codex to do anything»";
        for (input, refusal) in [
            (hint, None),
            ("fix the login bug▌", Some(SendRefusal::TypedText)),
        ] {
            for sample in [codex(input), codex_179(input)] {
                let sample = sample.replace("Sol low", "Sol ultra");
                let mut look = drawn(&sample);
                look.screen.text = look.screen.text.replace('›', "»");
                look.undimmed = look.undimmed.replace('›', "»");
                assert_eq!(
                    look.refusal(Codex, false, typed(SETTLE)),
                    refusal,
                    "{sample}"
                );
            }
        }
    }

    /// An agent can stop drawing its suggestion dim, and an old tmux can't show it.
    /// Taken for a draft, it would refuse every send to an agent nobody has touched.
    #[test]
    fn a_suggestion_that_is_not_dim_takes_a_prompt_until_something_is_typed() {
        for (agent, sample) in boxes("▌Try \"write a test for <filepath>\"") {
            assert_eq!(check(agent, &sample, NOTHING), None, "{sample}");
            let refusal = check(agent, &sample, typed(SETTLE));
            assert_eq!(refusal, Some(SendRefusal::TypedText), "{sample}");
        }
    }

    /// Claude's suggestion looks typed there. Held against the send, it would refuse
    /// every later one: nothing but an Enter would make it go.
    #[test]
    fn without_colour_a_suggestion_holds_a_prompt_off_only_for_a_moment() {
        for (agent, sample) in boxes("▌Try \"write a test for <filepath>\"") {
            // tmux's status line, above or below, is in colour anyway.
            let bar = "[0] 0:claude*           \"host\" 13:20 22-Dec-26";
            let sample = format!("{bar}\n{sample}\n\n{bar}");
            let rows: Vec<&str> = sample.lines().collect();
            let bars = [0, rows.len() - 1];
            let screen = |styled: &[usize]| SendScreen {
                styled: styled.to_vec(),
                ..drawn(&sample)
            };
            let read = |styled: &[usize], since| screen(styled).refusal(agent, true, since);
            for styled in [&[][..], &bars] {
                let read = |since| read(styled, since);
                assert_eq!(read(NOTHING), None, "{sample}");
                assert_eq!(read(typed(SETTLE)), None, "{sample}");
                let recent = Some(SendRefusal::RecentInput);
                assert_eq!(read(typed(Duration::ZERO)), recent, "{sample}");
                // Whoever types unasked shouldn't take it for empty.
                let look = |since| screen(styled).input_box(agent, since);
                assert_eq!(look(typed(SETTLE)), Some(InputBox::Settling), "{sample}");
                assert_eq!(look(NOTHING), Some(InputBox::Empty), "{sample}");
            }
            // The agent's own style, on its box or the first row under it.
            let input = rows.iter().rposition(|row| row.contains('▌')).unwrap();
            let edge = rows[input + 1..].iter().position(|row| !row.is_empty());
            for own in [input, input + 1 + edge.unwrap()] {
                let refusal = read(&[bars[0], own, bars[1]], typed(SETTLE));
                assert_eq!(refusal, Some(SendRefusal::TypedText), "{own}\n{sample}");
            }
        }
        for (agent, sample) in boxes("fix the login bug▌") {
            let screen = SendScreen {
                styled: Vec::new(),
                ..drawn(&sample)
            };
            let refusal = screen.refusal(agent, false, typed(SETTLE));
            assert_eq!(refusal, Some(SendRefusal::TypedText), "{sample}");
        }
    }

    #[test]
    fn the_box_gives_its_text_as_drawn_or_says_that_it_cannot_be_read() {
        let read = |agent, sample: &str, since| drawn(sample).input_box(agent, since);
        let text = |text: &str| Some(InputBox::Text(text.into()));
        for (input, expected) in [
            ("fix the login bug▌", "fix the login bug"),
            (
                "fix the login bug   \n    and add a test▌",
                "fix the login bug\n  and add a test",
            ),
            ("\n  \n  ▌fix it", "\n\nfix it"),
            ("[Pasted text #1 +12 lines]▌", "[Pasted text #1 +12 lines]"),
        ] {
            for (agent, sample) in boxes(input) {
                for since in [typed(SETTLE), typed(Duration::ZERO)] {
                    assert_eq!(read(agent, &sample, since), text(expected), "{sample}");
                }
                let other = if agent == Claude { Codex } else { Claude };
                assert_eq!(read(other, &sample, NOTHING), None, "{sample}");
            }
        }
        for (agent, sample) in empty_boxes() {
            let pasted = SinceEnter {
                pasted: Some(Duration::ZERO),
                ..NOTHING
            };
            let settling = Some(InputBox::Settling);
            assert_eq!(read(agent, &sample, NOTHING), Some(InputBox::Empty));
            assert_eq!(read(agent, &sample, typed(SETTLE)), Some(InputBox::Empty));
            assert_eq!(read(agent, &sample, typed(Duration::ZERO)), settling);
            assert_eq!(read(agent, &sample, pasted), settling);
        }
        // A question, a hidden cursor.
        let hidden = claude("");
        for sample in MENUS.into_iter().chain([hidden.as_str()]) {
            for agent in [Claude, Codex] {
                assert_eq!(read(agent, sample, NOTHING), None, "{sample}");
            }
        }
    }

    #[test]
    fn a_message_is_known_however_the_box_draws_it() {
        for (text, message) in [
            ("continue", "continue"),
            // Wrapped, and with a blank cell after each wide character.
            (
                "weiter mit Phase\nzwei 続 け て",
                "weiter mit Phase zwei 続けて",
            ),
            // An accent of its own, as in a file name from a Mac, and what joins two signs.
            ("lies resume.md", "lies re\u{301}sume\u{301}.md"),
            ("\u{1f469} \u{1f4bb} an", "\u{1f469}\u{200d}\u{1f4bb} an"),
        ] {
            assert!(is_message(text, message), "{text:?}");
        }
        for (text, message) in [
            ("", "continue"),
            ("contin", "continue"),
            ("continue with phase 3", "continue"),
            ("please continue", "continue"),
            // "Delete" is what's left of "do not delete".
            ("删 除", "不要删除"),
            ("prfe alles", "prüfe alles"),
        ] {
            assert!(!is_message(text, message), "{text:?} for {message:?}");
        }
    }

    /// Auto types into any box that reads as empty, and its Enter would pick the choice.
    #[test]
    fn a_question_is_no_input_box_wherever_its_cursor_is() {
        // Claude's request before it creates a file, and its plan, as a pane shows them.
        let rule = "────────────────────────────────────────";
        let edge = "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌";
        let create = format!(
            "❯ write a note\n\n● Write(note.txt)\n\n{rule}\n Create file\n note.txt\n{edge}\n  1 hi\n{edge}\n Do you want to create note.txt?\n ❯ 1. Yes\n   2. Yes, and switch to accept edits\n   3. No\n\n Esc to cancel · Tab to amend"
        );
        let plan = format!(
            "❯ plan it\n\n{rule}\n Ready to code?\n\n Would you like to proceed?\n\n   1. Yes, and auto-accept edits\n   2. Yes, and manually approve edits\n   3. No, keep planning"
        );
        let plans = ["1.", "2.", "3."].map(|choice| {
            let marked = plan.replace(&format!("   {choice}"), &format!(" ❯ {choice}"));
            assert_ne!(marked, plan);
            marked
        });
        let shown = plans.iter().chain([&create]).map(String::as_str);
        for question in MENUS.into_iter().chain(shown) {
            for (row, text) in question.lines().enumerate() {
                for column in [0, 2, 3, 4, text.chars().count()] {
                    let mut screen = drawn(question);
                    screen.screen.cursor_visible = true;
                    screen.screen.cursor_row = i32::try_from(row).unwrap();
                    screen.screen.cursor_column = column;
                    for agent in [Claude, Codex] {
                        let read = screen.input_box(agent, NOTHING);
                        assert_eq!(read, None, "{agent:?} at {row}, {column}: {question}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_label_for_pasted_text_or_an_image_is_a_draft_however_it_is_drawn() {
        for label in [
            "[Pasted Content 1024 chars]",
            "[Pasted text #1 +12 lines]",
            "[Image #1]",
        ] {
            for input in [
                format!("{label}▌"),
                format!("▌{label}"),
                format!("«{label}»▌"),
                format!("▌«{label}»"),
            ] {
                for (agent, sample) in boxes(&input) {
                    assert_eq!(
                        check(agent, &sample, NOTHING),
                        Some(SendRefusal::TypedText),
                        "{sample}"
                    );
                }
            }
        }
    }

    /// Every question looks different, and the next version of an agent brings another.
    /// So a prompt goes only into a box that is there.
    #[test]
    fn only_an_input_box_takes_a_prompt() {
        let others = [
            // Hints with nothing to pick from, and a list with no hints.
            "  Press enter to continue · esc to go back",
            "› 1. Use current Git worktree\n  2. Create new Git worktree",
            "PS C:\\work> ▌",
            "",
        ];
        for sample in others {
            for agent in [Claude, Codex] {
                assert_no_prompt(agent, sample, false);
                // The agent can be ready beside another pane there.
                let through_tmux = drawn(sample).refusal(agent, true, NOTHING);
                assert_eq!(through_tmux, None, "{sample}");
            }
        }
        let menus = MENUS.map(String::from).into_iter();
        for (agent, menu) in menus
            .flat_map(|menu| [(Claude, menu.clone()), (Codex, menu)])
            .chain(plan_approvals().map(|plan| (Claude, plan)))
        {
            assert_no_prompt(agent, &menu, false);
            // The rest of the screen is blank.
            assert_no_prompt(agent, &format!("{menu}\n\n   \n"), false);
            assert_no_prompt(agent, &menu, true);
            let bar = "[0] 0:codex*           \"host\" 13:20 22-Dec-26";
            assert_no_prompt(agent, &format!("{menu}\n\n{bar}"), true);
        }
    }

    /// Claude Code 2.1.358 and Codex 0.180 with a `!` typed or pasted first. The mark is no
    /// longer the prompt's own then.
    fn shell_boxes(input: &str) -> [(Agent, String); 3] {
        let codex = |sample: String| sample.replace("\n› ", "\n! ");
        [
            (
                Claude,
                format!("❯ hi\n\n{RULE}\n! {input}\n{RULE}\n  ! for shell mode"),
            ),
            (Codex, codex(codex_179(input))),
            (
                Codex,
                format!("«› »hi\n\n«• »ok\n\n! {input}\n\n  GPT-6.1-Sol low · Context 98% left"),
            ),
        ]
    }

    /// `ctl send AGENT '!cargo test'` runs a command, and gets its Enter.
    #[test]
    fn a_command_pasted_into_shell_mode_gets_its_enter() {
        for (agent, sample) in shell_boxes("cargo test▌") {
            assert!(
                drawn(&sample).takes_enter(agent, false, "!cargo test"),
                "{sample}"
            );
            let menu = drawn(MODEL_PICKER).takes_enter(agent, false, "!cargo test");
            assert!(!menu, "{agent:?}");
        }
    }

    /// Also with nothing typed after the `!`, and in tmux: the prompt would run as a command.
    #[test]
    fn a_box_in_shell_mode_takes_no_prompt() {
        for (input, text) in [("▌", "!"), ("cargo test▌", "!cargo test"), ("▌ls", "!ls")] {
            for (agent, sample) in shell_boxes(input) {
                for through_tmux in [false, true] {
                    for since in [NOTHING, typed(SETTLE), typed(Duration::ZERO)] {
                        let screen = drawn(&sample);
                        assert_eq!(
                            screen.input_box(agent, since),
                            Some(InputBox::Text(text.into())),
                            "{sample}"
                        );
                        assert_eq!(
                            screen.refusal(agent, through_tmux, since),
                            Some(SendRefusal::TypedText),
                            "{sample}"
                        );
                    }
                }
            }
        }
        // With no edge under it, a row that starts so can be anything.
        for sample in open_boxes("▌") {
            let sample = sample.replace("\n› ", "\n! ");
            assert_no_prompt(Codex, &sample, false);
        }
    }

    /// Neither the paste nor, had it opened since, the Enter goes in.
    fn assert_no_prompt(agent: Agent, sample: &str, through_tmux: bool) {
        let screen = drawn(sample);
        for since in [NOTHING, typed(SETTLE), typed(Duration::ZERO)] {
            let refusal = screen.refusal(agent, through_tmux, since);
            assert_eq!(refusal, Some(SendRefusal::PromptHidden), "{sample}");
        }
        let enter = screen.takes_enter(agent, through_tmux, "a prompt");
        assert!(!enter, "Enter: {sample}");
    }

    #[test]
    fn a_codex_with_no_edge_under_its_prompt_takes_one_only_while_it_is_empty() {
        for input in ["▌«Ask Codex to do anything»", "▌"] {
            for sample in open_boxes(input) {
                assert_eq!(check(Codex, &sample, NOTHING), None, "{sample}");
                assert_eq!(check(Codex, &sample, typed(SETTLE)), None, "{sample}");
                let recent = Some(SendRefusal::RecentInput);
                assert_eq!(check(Codex, &sample, typed(Duration::ZERO)), recent);
                // A shell's prompt can look the same.
                assert_eq!(drawn(&sample).framed_input_box(Codex, NOTHING), None);
            }
        }
        // A menu's choice has the same mark, and could leave the cursor on it.
        for input in [
            "▌3. Skip until next version",
            "3. Skip until next version▌",
            "▌Trust and continue\n  Quit",
            "▌«1. Trust and continue»\n  «2. Quit»",
            "▌«[Image #1]»",
            "fix the login bug▌",
        ] {
            for sample in open_boxes(input) {
                assert_no_prompt(Codex, &sample, false);
            }
        }
        let dim_menu = "  «1. Trust and continue»\n› ▌«2. Quit»\n\n  enter continue · esc quit";
        assert_no_prompt(Codex, dim_menu, false);
    }

    #[test]
    fn enter_goes_to_a_codex_with_no_edge_only_for_the_very_prompt() {
        let takes = |sample: &str, prompt: &str| drawn(sample).takes_enter(Codex, false, prompt);
        for sample in open_boxes("fix the login bug and add\n  a test\n\n  Then stop.▌") {
            assert!(
                takes(&sample, "fix the login bug and add a test\n\nThen stop."),
                "{sample}"
            );
            assert!(!takes(&sample, "fix the login bug"), "{sample}");
        }
        for sample in open_boxes("[Pasted Content 1200 chars]▌") {
            assert!(takes(&sample, &"x".repeat(1200)), "{sample}");
            assert!(!takes(&sample, &"x".repeat(1201)), "{sample}");
        }
        // The prompt isn't there yet, or no longer.
        for sample in open_boxes("▌«Ask Codex to do anything»") {
            assert!(!takes(&sample, "a prompt"), "{sample}");
        }
        // Codex opens a list under a prompt to complete a name in it.
        let list = "› Tidy up with $review▌\n  review        Look over the changes\n  review-docs   Look over the docs\n\n  Press enter to insert or esc to close";
        assert!(takes(list, "Tidy up with $review"), "{list}");
        let elsewhere = list.replace('▌', "");
        assert!(!takes(&elsewhere, "Tidy up with $review"), "{elsewhere}");
        // In tmux the cursor alone tells it from a menu.
        let through_tmux = |sample: &str| drawn(sample).takes_enter(Codex, true, "something");
        assert!(through_tmux(list), "{list}");
        assert!(!through_tmux(&elsewhere), "{elsewhere}");
    }

    #[test]
    fn a_menu_that_is_only_quoted_is_not_one() {
        let menus = MENUS.map(String::from).into_iter().chain(plan_approvals());
        for menu in menus {
            // In a reply above the box.
            let blank = [(Claude, claude("▌")), (Codex, codex("▌"))];
            for (agent, below) in empty_boxes().into_iter().chain(blank) {
                let quoted = format!("{menu}\n\n{below}");
                assert_eq!(check(agent, &quoted, NOTHING), None, "{quoted}");
                // While the agent hides its cursor, muxel goes by the shape in tmux.
                let hidden = drawn(&quoted.replace('▌', ""));
                assert_eq!(hidden.refusal(agent, true, NOTHING), None, "{quoted}");
            }
            // In a draft.
            for (agent, sample) in boxes(&format!("{}▌", menu.replace('\n', "\n  "))) {
                let refusal = check(agent, &sample, typed(SETTLE));
                assert_eq!(refusal, Some(SendRefusal::TypedText), "{sample}");
            }
        }
    }

    /// A prompt is often a numbered list, and the row under the input box can name Esc.
    #[test]
    fn a_numbered_prompt_is_no_menu_over_itself() {
        let working = Some(SendRefusal::Working);
        let claude_rows = [
            (
                "⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt · ← 2 agents",
                working,
            ),
            ("⏸ manual mode on · esc to interrupt · ← 2 agents", working),
            ("⏸ manual mode on · ? for shortcuts · ← for agents", None),
        ];
        let codex_rows = [
            "Waiting for startup  · esc cancel",
            "esc again to edit previous message",
            "GPT-6.1-Sol low · Reply ok · Context 98% left · C:\\work\\demo-app",
            "Daybreak Blue default · Context 98% left · C:\\work\\demo-app · ← for agents",
            "? for shortcuts      98% context left",
        ];
        // Up to a prompt that begins higher up than a menu would.
        for steps in 2..=MENU_ROWS + 3 {
            let steps = (1..=steps).map(|step| format!("{step}. Do this"));
            let prompt = steps.collect::<Vec<_>>().join("\n");
            let input = format!("{}▌", prompt.replace('\n', "\n  "));
            let mut boxes = Vec::new();
            for (row, refusal) in claude_rows {
                boxes.push((
                    Claude,
                    format!("● ok\n\n{RULE}\n❯ {input}\n{RULE}\n  {row}"),
                    refusal,
                ));
            }
            for row in codex_rows {
                boxes.push((Codex, format!("• ok\n\n› {input}\n\n  {row}"), None));
                boxes.push((
                    Codex,
                    format!("• ok\n\n{RULE}\n› {input}\n{RULE}\n  {row}"),
                    None,
                ));
            }
            for (agent, sample, expected) in boxes {
                assert_eq!(
                    drawn(&sample).enter_refusal(agent, false, &prompt),
                    expected,
                    "{sample}"
                );
                // An agent can hide its cursor while it draws.
                for sample in [sample.replace('▌', ""), sample] {
                    let screen = drawn(&sample);
                    assert_eq!(
                        screen.enter_refusal(agent, true, &prompt),
                        expected,
                        "{sample}"
                    );
                    let refusal = screen.refusal(agent, true, typed(SETTLE));
                    assert_ne!(refusal, Some(SendRefusal::PromptHidden), "{sample}");
                }
            }
        }
    }

    /// Codex's status line can name a branch, or say what the conversation is about.
    #[test]
    fn a_status_line_with_a_menus_keys_in_it_does_not_make_the_box_a_menu() {
        let empty = codex_179("▌«Ask Codex to do anything»").replace("main", "fix-enter-esc");
        assert_eq!(check(Codex, &empty, NOTHING), None, "{empty}");
        // While Codex hides its cursor, muxel goes by the shape in tmux.
        let hidden = drawn(&empty.replace('▌', ""));
        assert_eq!(hidden.refusal(Codex, true, NOTHING), None, "{empty}");

        let draft = codex("fix the login bug\n  and add a test▌")
            .replace("· Reply ok ·", "· Fix enter and esc ·");
        let refusal = check(Codex, &draft, NOTHING);
        assert_eq!(refusal, Some(SendRefusal::TypedText), "{draft}");
    }

    #[test]
    fn a_draft_that_looks_like_the_lower_edge_of_codexs_box_is_still_a_draft() {
        for input in [
            "▌\n  Why do I have 5% context left?",
            "▌\n\n  Why do I have 5% context left?",
            "▌\n\n  Fix the login bug.",
            "▌\n  ────────────────────\n  Keep the line above.",
            "▌\n\n  ────────────────────\n  98% context left",
        ] {
            for sample in [codex(input), codex_179(input)] {
                let refusal = check(Codex, &sample, typed(SETTLE));
                assert_eq!(refusal, Some(SendRefusal::TypedText), "{sample}");
            }
            // Without an edge that muxel knows, it's at least never empty for sure.
            for sample in open_boxes(input) {
                let read = drawn(&sample).input_box(Codex, typed(SETTLE));
                assert!(
                    matches!(read, None | Some(InputBox::Settling)),
                    "{read:?}\n{sample}"
                );
            }
        }
        // Over a status line muxel doesn't know, a send doesn't go in either.
        let [_, status] = open_boxes("▌\n  Why do I have 5% context left?");
        assert_no_prompt(Codex, &status, false);
    }

    #[test]
    fn a_pasted_conversation_in_codexs_box_is_still_a_draft() {
        let input = "Why did this stop?\n  › run the tests\n\n  • Done.\n\n  › ▌";
        for sample in [codex(input), codex_179(input)] {
            let refusal = check(Codex, &sample, typed(SETTLE));
            assert_eq!(refusal, Some(SendRefusal::TypedText), "{sample}");
        }
    }

    #[test]
    fn a_card_that_can_be_typed_past_takes_a_prompt() {
        let recap = format!(
            "  Your 2026 Codex Recap\n\n› Watch now\n  Don’t ask again for 2026\n\n  ↑↓ choose · enter select · esc dismiss · type to continue\n\n{RULE}\n› ▌«Ask Codex to do anything»\n{RULE}\n  my-status · main\n  ← for agents · ? for shortcuts"
        );
        assert_eq!(check(Codex, &recap, NOTHING), None, "{recap}");
    }

    #[test]
    fn in_tmux_a_box_that_cannot_be_read_holds_a_prompt_off_only_for_a_moment() {
        for (agent, sample) in [
            // It hides its cursor while it draws.
            (Claude, claude("ls")),
            (
                Codex,
                "› ▌something\n\n  a footer muxel doesn't know".into(),
            ),
        ] {
            let check = |since| drawn(&sample).refusal(agent, true, since);
            assert_eq!(check(NOTHING), None, "{sample}");
            assert_eq!(check(typed(SETTLE)), None, "{sample}");
            let recent = Some(SendRefusal::RecentInput);
            assert_eq!(check(typed(Duration::ZERO)), recent, "{sample}");
        }
    }

    #[test]
    fn a_prompt_left_without_its_enter_is_in_the_way_until_its_box_is_empty() {
        let left = Some(SendRefusal::LeftoverPaste);
        let pasted = |age| SinceEnter {
            pasted: Some(age),
            ..typed(age)
        };
        for (agent, sample) in boxes("the first prompt▌") {
            assert_eq!(check(agent, &sample, pasted(SETTLE * 100)), left);
            // A box muxel can't read.
            let hidden = drawn(&sample.replace('▌', ""));
            assert_eq!(hidden.refusal(agent, true, pasted(SETTLE * 100)), left);
        }
        for (agent, sample) in empty_boxes() {
            // Perhaps the box from before the paste.
            assert_eq!(check(agent, &sample, pasted(Duration::ZERO)), left);
            assert_eq!(check(agent, &sample, pasted(SETTLE)), None);
        }
    }

    /// A terminal over a program that only echoes its input.
    fn terminal() -> (Arc<TerminalSession>, PtyReceiver) {
        terminal_in(false)
    }

    /// [`terminal`], optionally delivering control input through tmux.
    fn terminal_in(through_tmux: bool) -> (Arc<TerminalSession>, PtyReceiver) {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            ["/d", "/q", "/c", "more"].map(String::from).to_vec(),
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
        let spec = if through_tmux {
            spec.with_tmux_input(crate::TmuxInputRoute::new(
                "codex",
                true,
                |_: &[String], _: Option<&[u8]>| {
                    Err(std::io::Error::other("nothing is typed here"))
                },
            ))
        } else {
            spec
        };
        TerminalSession::spawn(spec, 80, 24).unwrap()
    }

    /// Codex's empty box, as 0.167.2 writes it.
    const EMPTY_CODEX: &str = "\x1b[?2004h\x1b[2J\x1b[H\x1b[1m›\x1b[22m \x1b[2mAsk Codex to do anything\x1b[22m\x1b[3;3HGPT-6.1-Sol low · Context 100% left\x1b[1;3H\x1b[?25h";

    #[test]
    fn a_terminal_tells_a_dim_placeholder_from_typed_text() {
        let (session, _output) = terminal();
        session.process_output(EMPTY_CODEX.as_bytes());
        let read = || session.send_screen().refusal(Codex, false, typed(SETTLE));
        assert_eq!(read(), None);
        // No dim anywhere, as in a terminal without colour.
        let plain = EMPTY_CODEX.replace("\x1b[2mAsk", "Ask");
        session.process_output(plain.as_bytes());
        assert_eq!(read(), None);
        for colour in ["\x1b[36m", "\x1b[48;5;236m", "\x1b[2m"] {
            let status_line = format!("{colour}GPT");
            session.process_output(plain.replace("GPT", &status_line).as_bytes());
            assert_eq!(read(), Some(SendRefusal::TypedText), "{colour:?}");
            session.process_output(b"\x1b[m");
        }
        // A tmux status line in colour or dim, over an agent without.
        for style in ["\x1b[30;42m", "\x1b[2m"] {
            let bar = format!("\x1b[H{style}[0] 0:codex*\x1b[m\r\n");
            let below = plain
                .replace("\x1b[H", &bar)
                .replace("\x1b[3;3H", "\x1b[4;3H")
                .replace("\x1b[1;3H", "\x1b[2;3H");
            session.process_output(below.as_bytes());
            assert_eq!(read(), None, "{style:?}");
        }
        session.kill();
    }

    /// Where the console may hide that an agent takes pastes, its box is enough. Elsewhere
    /// it can be what the agent left on the screen.
    #[test]
    fn a_box_counts_without_paste_mode_only_where_the_console_can_hide_that() {
        let (session, _output) = terminal();
        let refusal = |may_hide_modes| {
            let screen = session.send_screen_in(may_hide_modes);
            screen.refusal(Codex, false, NOTHING)
        };
        session.process_output(EMPTY_CODEX.replace("\x1b[?2004h", "").as_bytes());
        assert_eq!(refusal(true), None);
        assert_eq!(refusal(false), Some(SendRefusal::PromptHidden));
        session.process_output(EMPTY_CODEX.as_bytes());
        assert_eq!(refusal(false), None);
        session.kill();
    }

    /// Codex 0.180 outside its fullscreen view, with its draft open in an editor that has a
    /// window of its own. It turns paste mode off and leaves its last frame up, with the
    /// cursor in the box. When the editor closes, it throws away what was typed meanwhile.
    #[test]
    fn a_codex_that_waits_for_an_editor_takes_no_prompt() {
        let (session, _output) = terminal();
        let refusal = || session.send_screen_in(false).refusal(Codex, false, NOTHING);
        let hint = "Save and close external editor to continue.";
        let frame = format!(
            "\x1b[?2004h\x1b[2J\x1b[H{RULE}\r\n› \x1b[2mAsk Codex to do anything\x1b[22m\r\n{RULE}\r\n  {hint}\x1b[2;3H\x1b[?25h"
        );
        session.process_output(frame.as_bytes());
        assert_eq!(refusal(), None);
        session.process_output(b"\x1b[?2004l\x1b[?1004l\x1b[?25h");
        assert_eq!(refusal(), Some(SendRefusal::PromptHidden));
        session.kill();
    }

    /// Through tmux on Windows, a visible draft stays refused when an older tmux drops
    /// bracketed paste while an editor is open, instead of falling through to tmux's
    /// unread-screen fallback. Direct sends still refuse as prompt_hidden when the
    /// console passes modes on.
    #[test]
    fn a_codex_draft_that_waits_for_an_editor_is_still_refused_through_tmux() {
        let hint = "Save and close external editor to continue.";
        let frame = |body: &str, col: usize| {
            format!(
                "\x1b[?2004h\x1b[2J\x1b[H{RULE}\r\n› {body}\r\n{RULE}\r\n  {hint}\x1b[2;{col}H\x1b[?25h"
            )
        };
        let empty = frame("\x1b[2mAsk Codex to do anything\x1b[22m", 3);
        let draft = frame("draft", 8);
        let check = |through_tmux: bool, shown: &str| {
            let (session, _output) = terminal_in(through_tmux);
            assert_eq!(session.delivers_through_tmux(), through_tmux);
            session.process_output(shown.as_bytes());
            session.process_output(b"\x1b[?2004l\x1b[?1004l\x1b[?25h");
            let refusal = session
                .send_screen_in(false)
                .refusal(Codex, through_tmux, NOTHING);
            session.kill();
            refusal
        };
        assert_eq!(check(false, &empty), Some(SendRefusal::PromptHidden));
        assert_eq!(check(false, &draft), Some(SendRefusal::PromptHidden));
        assert_eq!(check(true, &empty), None);
        assert_eq!(
            check(true, &draft),
            cfg!(windows).then_some(SendRefusal::TypedText),
        );
    }

    /// The screen muxel reads leaves out what takes up no cell.
    #[test]
    fn a_prompt_with_characters_of_no_width_gets_its_enter() {
        let (session, _output) = terminal();
        for prompt in ["Fix cafe\u{301}.txt", "Explain the ⚠\u{fe0f} in the log"] {
            let shown = format!("\x1b[?2004h\x1b[2J\x1b[H› {prompt}\x1b[?25h");
            session.process_output(shown.as_bytes());
            let takes = |prompt| session.send_screen().takes_enter(Codex, false, prompt);
            assert!(takes(prompt), "{prompt}");
            assert!(!takes("another prompt"), "{prompt}");
        }
        session.kill();
    }

    #[test]
    fn a_key_counts_until_the_next_enter_and_esc_or_the_mouse_never() {
        let (session, _output) = terminal();
        let since = || {
            let since = session.since_enter();
            (since.typed.is_some(), since.pasted.is_some())
        };
        session.write_input(b"\x1b");
        session.report_mouse_button(2, 0, 1, true, false, false, false);
        assert_eq!(since(), (false, false));

        session.write_input(b"x");
        assert_eq!(since(), (true, false));
        session.write_input(b"\x1b");
        assert_eq!(since(), (true, false));
        session.mark_turn_submitted();
        session.write_input(b"\r");
        assert_eq!(since(), (false, false));

        let write = |input| {
            let write = session.control_write(input);
            assert!(matches!(write.ready(), Some(Ok(()))));
        };
        write(crate::ControlInput::Paste("a prompt".into()));
        assert_eq!(since(), (true, true));
        write(crate::ControlInput::Submit);
        assert_eq!(since(), (false, false));
        session.kill();
    }
}
