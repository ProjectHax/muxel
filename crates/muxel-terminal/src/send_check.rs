//! What an unforced `muxel ctl send` to Claude or Codex would run into: a list of
//! choices open instead of the input box, or text already in it. Startup input
//! and the checks after Enter have their own readers in [`crate::startup`].

use crate::startup::{CODEX_MARKERS, Screen, codex_footer};
use std::ops::Range;
use std::time::Duration;

/// How long after a key or paste an input box that looks empty may still be the
/// one from before it: an agent can draw what it was given late.
const SETTLE: Duration = Duration::from_secs(3);

/// The row Codex draws in place of its status line after Esc in an empty box.
const CODEX_ESC_HINT: &str = "esc again to edit previous message";

/// How both agents begin the label they show in place of pasted text or an image.
const PASTE_LABELS: [&str; 2] = ["[Pasted ", "[Image #"];

/// Most rows a menu's highlighted choice can be above its key hints.
const MENU_ROWS: usize = 24;

/// Why an unforced `muxel ctl send` types nothing into Claude or Codex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendRefusal {
    /// A list of choices is open where the input box goes: Enter would pick one.
    Menu,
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
}

/// What an agent's input box holds, as its screen shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputBox {
    /// Blank, or holding only the agent's own suggestion, as far as can be told.
    Empty,
    /// Looks empty, but may not show the last key, paste or output yet.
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
    /// Whether anything is drawn dim.
    pub dim: bool,
    /// The rows with colour in them.
    pub coloured: Vec<usize>,
}

impl SendScreen {
    /// Where the input box can't be read, a send still goes in, as long as nothing was
    /// typed just now. Through tmux, tmux's own status line can be the last row.
    pub(crate) fn refusal(
        &self,
        agent: Agent,
        through_tmux: bool,
        since: SinceEnter,
    ) -> Option<SendRefusal> {
        let rows: Vec<&str> = self.screen.text.lines().map(str::trim_end).collect();
        let above_status = &rows[..rows.len().saturating_sub(1)];
        let input_box = self.input_box(agent, since);
        // A menu takes the place of the input box.
        if input_box.is_none() && (menu_open(&rows) || (through_tmux && menu_open(above_status))) {
            return Some(SendRefusal::Menu);
        }
        let found = match input_box {
            Some(InputBox::Text(_)) => Some(SendRefusal::TypedText),
            Some(InputBox::Settling) => Some(SendRefusal::RecentInput),
            Some(InputBox::Empty) => None,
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

    /// Whether a menu opened over the prompt a send has just pasted, for the look
    /// before its Enter. A list that Codex opens under the prompt, to complete a
    /// name in it, can look like one, but the cursor stays in the prompt. Over a
    /// menu Codex hides it.
    pub(crate) fn menu_over_prompt(&self, agent: Agent, through_tmux: bool) -> bool {
        let list = agent == Agent::Codex && self.screen.cursor_visible;
        !list && self.refusal(agent, through_tmux, SinceEnter::default()) == Some(SendRefusal::Menu)
    }

    /// What the agent's input box holds, or `None` if it can't be read.
    pub(crate) fn input_box(&self, agent: Agent, since: SinceEnter) -> Option<InputBox> {
        let rows = match agent {
            Agent::Claude => self
                .screen
                .claude_input_rows(true)
                .or_else(|| self.screen.claude_input_rows(false)),
            Agent::Codex => codex_input_rows(&self.screen),
        }?;
        let prefix = self.screen.text.lines().nth(rows.start).map_or(0, indent);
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
        let typed = since.typed.is_some();
        let empty = if since.recent() || since.undrawn && typed {
            InputBox::Settling
        } else {
            InputBox::Empty
        };
        if drawn.trim().is_empty() {
            return Some(empty);
        }
        // Only an agent that can draw its suggestion dim tells it from a draft. It shows
        // that in the box and its lower edge: colour elsewhere can be a tmux status line.
        // That is hardly ever dim, and Codex draws no more than that on some terminals.
        let can_dim = self.dim
            || self
                .coloured
                .iter()
                .any(|row| (rows.start..=rows.end).contains(row));
        // A label is the user's however it is drawn.
        let label = PASTE_LABELS.iter().any(|label| drawn.contains(label));
        let at_start = usize::try_from(self.screen.cursor_row) == Ok(rows.start)
            && self.screen.cursor_column == prefix + 2;
        // An agent leaves the cursor before its suggestion, and draws it dim where it
        // can. A draft looks the same but for the dim, with the cursor at its start.
        let suggestion =
            at_start && (!(typed && can_dim) || inside(&self.undimmed).trim().is_empty());
        Some(if suggestion && !label {
            empty
        } else {
            InputBox::Text(drawn.trim_end().to_owned())
        })
    }
}

/// Codex's input box: from the last prompt mark at the screen's edge (an earlier
/// one is a message already sent) to its lower edge, with the cursor inside. That is
/// the line Codex draws there since 0.179, or else the top of its status lines.
/// Text in the box can look like any of these, but starts two columns in.
fn codex_input_rows(screen: &Screen) -> Option<Range<usize>> {
    if !screen.cursor_visible || !screen.bracketed_paste {
        return None;
    }
    let rows: Vec<&str> = screen.text.lines().collect();
    let prompt = |row: &&str| row.starts_with(CODEX_MARKERS) && highlighted(row).is_some();
    let top = rows.iter().rposition(prompt)?;
    let below = &rows[top + 1..];
    let edge = below
        .iter()
        .position(|row| indent(row) == 0 && rule(row))
        .or_else(|| {
            let status = below
                .iter()
                .rposition(|row| codex_footer(row) || row.trim() == CODEX_ESC_HINT)?;
            let blank = below[..status]
                .iter()
                .rposition(|row| row.trim().is_empty());
            Some(blank.map_or(status, |blank| blank + 1))
        })?;
    let input = top..top + 1 + edge;
    usize::try_from(screen.cursor_row)
        .is_ok_and(|cursor| input.contains(&cursor))
        .then_some(input)
}

/// Whether the screen ends in a menu: a highlighted choice, another choice in
/// line with it, and under them, as the last thing on screen, what Enter and
/// Esc do. Claude's numbered choices need only Esc there, as in its permission
/// requests. An agent always draws a row of its own under its input box, so a
/// menu quoted in a reply or a draft is never the last thing on screen.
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
fn rule(row: &str) -> bool {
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
        InputBox, MENU_ROWS, SETTLE, SendRefusal, SendScreen, SinceEnter,
    };
    use crate::session::{CommandSpec, PtyReceiver, TerminalSession};
    use crate::startup::Screen;
    use std::sync::Arc;
    use std::time::Duration;

    const RULE: &str =
        "────────────────────────────────────────────────────────────────────────────────";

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
        SendScreen {
            screen: Screen {
                text,
                cursor_column,
                cursor_row,
                cursor_visible: cursor.is_some(),
                bracketed_paste: true,
            },
            undimmed,
            dim: true,
            coloured: Vec::new(),
        }
    }

    /// Claude Code 2.1.322 after a `/model` it kept.
    fn claude(input: &str) -> String {
        format!(
            "❯ /model\n  ⎿  Kept model as Sonnet 5.5\n\n{RULE}\n❯ {input}\n{RULE}\n  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt"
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
            let read = |coloured: &[usize], since| {
                let screen = SendScreen {
                    dim: false,
                    coloured: coloured.to_vec(),
                    ..drawn(&sample)
                };
                screen.refusal(agent, true, since)
            };
            for coloured in [&[][..], &bars] {
                let read = |since| read(coloured, since);
                assert_eq!(read(NOTHING), None, "{sample}");
                assert_eq!(read(typed(SETTLE)), None, "{sample}");
                let recent = Some(SendRefusal::RecentInput);
                assert_eq!(read(typed(Duration::ZERO)), recent, "{sample}");
            }
            // The agent's own colour, on its box or the first row under it.
            let input = rows.iter().rposition(|row| row.contains('▌')).unwrap();
            let edge = rows[input + 1..].iter().position(|row| !row.is_empty());
            for own in [input, input + 1 + edge.unwrap()] {
                let refusal = read(&[bars[0], own, bars[1]], typed(SETTLE));
                assert_eq!(refusal, Some(SendRefusal::TypedText), "{own}\n{sample}");
            }
        }
        for (agent, sample) in boxes("fix the login bug▌") {
            let screen = SendScreen {
                dim: false,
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
        // A question, a box in Claude's shell mode, a hidden cursor.
        let shell_mode = format!("{RULE}\n! ls▌\n{RULE}\n  ! for shell mode");
        let hidden = claude("");
        for sample in MENUS.into_iter().chain([shell_mode.as_str(), &hidden]) {
            for agent in [Claude, Codex] {
                assert_eq!(read(agent, sample, NOTHING), None, "{sample}");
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

    #[test]
    fn an_open_menu_takes_no_prompt() {
        for menu in MENUS {
            for agent in [Claude, Codex] {
                assert_eq!(
                    check(agent, menu, NOTHING),
                    Some(SendRefusal::Menu),
                    "{menu}"
                );
                // The rest of the screen is blank.
                let screen = format!("{menu}\n\n   \n");
                assert_eq!(
                    check(agent, &screen, NOTHING),
                    Some(SendRefusal::Menu),
                    "{menu}"
                );
                let in_tmux = format!("{menu}\n\n[0] 0:codex*           \"host\" 13:20 22-Dec-26");
                assert_eq!(
                    drawn(&in_tmux).refusal(agent, true, NOTHING),
                    Some(SendRefusal::Menu),
                    "{in_tmux}"
                );
            }
        }
    }

    #[test]
    fn a_list_under_the_pasted_prompt_is_no_menu_over_it() {
        for menu in MENUS {
            for agent in [Claude, Codex] {
                assert!(drawn(menu).menu_over_prompt(agent, false), "{menu}");
            }
        }
        let list = "› Tidy up with $review▌\n  review        Look over the changes\n  review-docs   Look over the docs\n\n  Press enter to insert or esc to close";
        assert!(!drawn(list).menu_over_prompt(Codex, false), "{list}");
        // Without the cursor there it could be either, and gets no Enter.
        let hidden = list.replace('▌', "");
        assert!(drawn(&hidden).menu_over_prompt(Codex, false), "{hidden}");
        for (agent, sample) in boxes("a prompt▌") {
            assert!(!drawn(&sample).menu_over_prompt(agent, false), "{sample}");
        }
    }

    #[test]
    fn a_menu_that_is_only_quoted_is_not_one() {
        for menu in MENUS {
            // In a reply above the box, also while the agent hides its cursor.
            let blank = [(Claude, claude("▌")), (Codex, codex("▌"))];
            for (agent, below) in empty_boxes().into_iter().chain(blank) {
                let quoted = format!("{menu}\n\n{below}");
                assert_eq!(check(agent, &quoted, NOTHING), None, "{quoted}");
                let hidden = quoted.replace('▌', "");
                assert_eq!(check(agent, &hidden, NOTHING), None, "{hidden}");
            }
            // In a draft.
            for (agent, sample) in boxes(&format!("{}▌", menu.replace('\n', "\n  "))) {
                let refusal = check(agent, &sample, typed(SETTLE));
                assert_ne!(refusal, Some(SendRefusal::Menu), "{sample}");
            }
        }
    }

    /// A prompt is often a numbered list, and the row under the input box can name Esc.
    #[test]
    fn a_numbered_prompt_is_no_menu_over_itself() {
        let claude_rows = [
            "⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt · ← 2 agents",
            "⏸ manual mode on · esc to interrupt · ← 2 agents",
            "⏸ manual mode on · ? for shortcuts · ← for agents",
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
            let input = format!("{}▌", steps.collect::<Vec<_>>().join("\n  "));
            let mut boxes: Vec<(Agent, String)> = Vec::new();
            for row in claude_rows {
                boxes.push((
                    Claude,
                    format!("● ok\n\n{RULE}\n❯ {input}\n{RULE}\n  {row}"),
                ));
            }
            for row in codex_rows {
                boxes.push((Codex, format!("• ok\n\n› {input}\n\n  {row}")));
                boxes.push((Codex, format!("• ok\n\n{RULE}\n› {input}\n{RULE}\n  {row}")));
            }
            for (agent, sample) in boxes {
                // An agent can hide its cursor while it draws.
                for sample in [sample.replace('▌', ""), sample] {
                    let screen = drawn(&sample);
                    assert!(!screen.menu_over_prompt(agent, false), "{sample}");
                    let refusal = screen.refusal(agent, false, typed(SETTLE));
                    assert_ne!(refusal, Some(SendRefusal::Menu), "{sample}");
                }
            }
        }
    }

    /// Codex's status line can name a branch, or say what the conversation is about.
    #[test]
    fn a_status_line_with_a_menus_keys_in_it_does_not_make_the_box_a_menu() {
        let empty = codex_179("▌«Ask Codex to do anything»").replace("main", "fix-enter-esc");
        assert_eq!(check(Codex, &empty, NOTHING), None, "{empty}");
        // While Codex hides its cursor.
        let hidden = empty.replace('▌', "");
        assert_eq!(check(Codex, &hidden, NOTHING), None, "{hidden}");

        let draft = codex("fix the login bug\n  and add a test▌")
            .replace("· Reply ok ·", "· Fix enter and esc ·");
        let refusal = check(Codex, &draft, NOTHING);
        assert_eq!(refusal, Some(SendRefusal::TypedText), "{draft}");
    }

    #[test]
    fn a_draft_that_looks_like_the_lower_edge_of_codexs_box_is_still_a_draft() {
        for input in [
            "▌\n  Why do I have 5% context left?",
            "▌\n  ────────────────────\n  Keep the line above.",
        ] {
            for sample in [codex(input), codex_179(input)] {
                let refusal = check(Codex, &sample, typed(SETTLE));
                assert_eq!(refusal, Some(SendRefusal::TypedText), "{sample}");
            }
        }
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
    fn a_card_that_can_be_typed_past_and_half_a_menu_take_a_prompt() {
        let recap = format!(
            "  Your 2026 Codex Recap\n\n› Watch now\n  Don’t ask again for 2026\n\n  ↑↓ choose · enter select · esc dismiss · type to continue\n\n{RULE}\n› ▌«Ask Codex to do anything»\n{RULE}\n  my-status · main\n  ← for agents · ? for shortcuts"
        );
        for screen in [
            recap.as_str(),
            // Hints with nothing to pick from, and a list with no hints.
            "  Press enter to continue · esc to go back",
            "› 1. Use current Git worktree\n  2. Create new Git worktree",
            "",
        ] {
            assert_eq!(check(Codex, screen, NOTHING), None, "{screen}");
        }
    }

    #[test]
    fn a_box_that_cannot_be_read_holds_a_prompt_off_only_for_a_moment() {
        for (agent, sample) in [
            (Claude, format!("{RULE}\n! ls▌\n{RULE}\n  ! for shell mode")),
            (
                Codex,
                "› ▌something\n\n  a footer muxel doesn't know".into(),
            ),
        ] {
            assert_eq!(check(agent, &sample, NOTHING), None, "{sample}");
            assert_eq!(check(agent, &sample, typed(SETTLE)), None, "{sample}");
            assert_eq!(
                check(agent, &sample, typed(Duration::ZERO)),
                Some(SendRefusal::RecentInput),
                "{sample}"
            );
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
            let hidden = sample.replace('▌', "");
            assert_eq!(check(agent, &hidden, pasted(SETTLE * 100)), left);
        }
        for (agent, sample) in empty_boxes() {
            // Perhaps the box from before the paste.
            assert_eq!(check(agent, &sample, pasted(Duration::ZERO)), left);
            assert_eq!(check(agent, &sample, pasted(SETTLE)), None);
        }
    }

    /// A terminal over a program that only echoes its input.
    fn terminal() -> (Arc<TerminalSession>, PtyReceiver) {
        #[cfg(windows)]
        let spec = CommandSpec::program(
            "cmd.exe",
            ["/d", "/q", "/c", "more"].map(String::from).to_vec(),
        );
        #[cfg(unix)]
        let spec = CommandSpec::program("/bin/cat", vec![]);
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
        // A tmux status line in colour, over an agent without.
        let below = plain
            .replace("\x1b[H", "\x1b[H\x1b[30;42m[0] 0:codex*\x1b[m\r\n")
            .replace("\x1b[3;3H", "\x1b[4;3H")
            .replace("\x1b[1;3H", "\x1b[2;3H");
        session.process_output(below.as_bytes());
        assert_eq!(read(), None);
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
