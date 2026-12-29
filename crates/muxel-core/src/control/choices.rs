//! An agent's question as buttons, for somebody who has no arrow keys at hand: a phone.

use super::{
    QUESTION_REACH, QuestionOption, SELECT_GLYPHS, indent, is_rule, option_line, option_rows,
    text_above, unbox,
};

/// A question with something to choose, read off an agent's screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choices {
    pub text: String,
    pub choices: Vec<Choice>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    /// What to type for it. Without one it takes the arrow keys and Enter.
    pub key: Option<char>,
    pub label: String,
    /// What the question says about it.
    pub more: String,
    /// The question's cursor is on it.
    pub selected: bool,
    /// Where several can be taken: whether this one is.
    pub ticked: Option<bool>,
}

impl Choice {
    /// Whether the agent then waits for words.
    pub fn wants_words(&self) -> bool {
        let label = self.label.to_lowercase();
        label.starts_with("type ") || label.contains("tell claude") || label.contains("tell codex")
    }
}

/// How many rows of a question are shown above its choices, as a change to a file has.
const TEXT_REACH: usize = 40;
/// The columns at a screen's right edge that agents leave empty.
const MARGIN: usize = 1;

/// The question at the bottom of a blocked agent's screen, `cols` wide, if it has at least two
/// choices and a cursor on one of them. `own` is as for [`super::question_on`].
pub fn choices_on(screen: &str, own: bool, cols: usize) -> Option<Choices> {
    let lines: Vec<&str> = screen.lines().collect();
    let bottom = lines.iter().rposition(|line| !line.trim().is_empty())?;
    let can_be = |(_, choices): &(usize, Vec<Choice>)| {
        choices.len() > 1 && choices.iter().any(|choice| choice.selected)
    };
    // With the cursor on `Submit`, below choices with numbers, that looks like one without.
    let (first, choices) = plain(&lines, bottom, cols)
        .filter(can_be)
        .or_else(|| numbered(&lines, option_rows(&lines, bottom, own), cols).filter(can_be))?;
    Some(Choices {
        text: text(&lines, first),
        choices,
    })
}

fn is_blank(line: &str) -> bool {
    unbox(line).is_empty() || is_rule(line)
}

/// A row's text without the cursor, and whether that is there.
fn without_cursor(line: &str) -> (bool, &str) {
    let row = unbox(line);
    match row.strip_prefix(SELECT_GLYPHS) {
        Some(rest) => (true, rest.trim_start()),
        None => (false, row),
    }
}

fn numbered(
    lines: &[&str],
    rows: Vec<(usize, QuestionOption)>,
    cols: usize,
) -> Option<(usize, Vec<Choice>)> {
    let first = rows.first()?.0;
    let mut choices = Vec::new();
    let mut after = None;
    for (at, (row, option)) in rows.iter().enumerate() {
        let next = rows.get(at + 1).map(|(row, _)| *row);
        let column = indent(lines[*row]) + option.key.len() + 2;
        let (ticked, label) = tick(&option.label);
        let mut choice = Choice {
            key: option.key.parse().ok(),
            label: label.to_string(),
            more: option.description.clone().unwrap_or_default(),
            selected: option.selected,
            ticked,
        };
        let below = lines[row + 1..next.unwrap_or(lines.len())]
            .iter()
            .take_while(|line| !is_blank(line));
        let mut before = lines[*row];
        for line in below {
            // Below the last one can be the keys, or what sends all that is ticked.
            let sends = ticked.is_some() && indent(line) == column;
            if next.is_none() && (sends || indent(line) < column) {
                after = sends.then_some(*line);
                break;
            }
            choice.goes_on(before, line, cols);
            before = line;
        }
        choices.push(choice);
    }
    choices.extend(after.map(|line| {
        let (selected, label) = without_cursor(line);
        Choice {
            label: label.to_string(),
            selected,
            ..Choice::default()
        }
    }));
    Some((first, choices))
}

/// Choices without numbers, as Claude has them for whether it can trust a folder: rows that
/// start in one column, with the cursor in front of one, and below them the key that takes it.
fn plain(lines: &[&str], bottom: usize, cols: usize) -> Option<(usize, Vec<Choice>)> {
    let reach = bottom.saturating_sub(QUESTION_REACH);
    let keys = (reach..=bottom).rev().find(|&i| {
        let line = lines[i].to_lowercase();
        line.contains("enter to confirm") || line.contains("enter to select")
    })?;
    let last = (reach..keys).rev().find(|&i| !is_blank(lines[i]))?;
    let cursor = (reach..=last)
        .rev()
        .take_while(|&i| !is_blank(lines[i]))
        .find(|&i| without_cursor(lines[i]).0)?;
    let column = indent(lines[cursor]);
    let first = (reach..=cursor)
        .rev()
        .take_while(|&i| !is_blank(lines[i]) && indent(lines[i]) >= column)
        .last()?;
    let mut choices: Vec<Choice> = Vec::new();
    for i in first..=last {
        if option_line(lines[i]).is_some() || indent(lines[i]) < column {
            return None;
        }
        let (selected, label) = without_cursor(lines[i]);
        if indent(lines[i]) == column {
            choices.push(Choice {
                label: label.to_string(),
                selected,
                ..Choice::default()
            });
        } else {
            choices.last_mut()?.goes_on(lines[i - 1], lines[i], cols);
        }
    }
    Some((first, choices))
}

/// `[✔] Cheese` → ticked, "Cheese".
fn tick(label: &str) -> (Option<bool>, &str) {
    let boxes = [
        ("[ ] ", false),
        ("[✔] ", true),
        ("[✓] ", true),
        ("[x] ", true),
        ("☐ ", false),
        ("☑ ", true),
        ("☒ ", true),
    ];
    boxes
        .iter()
        .find_map(|(mark, on)| Some((Some(*on), label.strip_prefix(mark)?.trim_start())))
        .unwrap_or((None, label))
}

impl Choice {
    /// Add the row `line`, below `before`: the rest of the label if that had no room for more,
    /// or else what is said about it.
    fn goes_on(&mut self, before: &str, line: &str, cols: usize) {
        let row = unbox(line);
        let end = before.trim_end().trim_end_matches(['│', '┃', '║']);
        let end = end.trim_end().chars().count();
        let word = row.split_whitespace().next().unwrap_or("").chars().count();
        let wrapped = end + 1 + word > cols.saturating_sub(MARGIN);
        let text = if self.more.is_empty() && wrapped {
            &mut self.label
        } else {
            &mut self.more
        };
        // A path is cut anywhere once it is longer than a row.
        let cut = end + MARGIN >= cols
            && (text.split_whitespace().next_back()).is_some_and(|word| word.contains(['/', '\\']));
        if !cut && !text.is_empty() {
            text.push(' ');
        }
        text.push_str(row);
    }
}

/// What stands above the choices, from the line that the question is drawn under. A question
/// about a command has that between two dashed lines, which don't end it.
fn text(lines: &[&str], first: usize) -> String {
    let dashed = |line: &str| line.contains(['╌', '╍', '┄', '┅', '┈', '┉']);
    let top = (first.saturating_sub(TEXT_REACH)..first)
        .rev()
        .find(|&i| is_rule(lines[i]) && !dashed(lines[i]));
    let Some(top) = top else {
        return text_above(lines, first);
    };
    let rows: Vec<&str> = lines[top + 1..first]
        .iter()
        .map(|line| if is_blank(line) { "" } else { line.trim_end() })
        .collect();
    let left = rows.iter().filter(|row| !row.is_empty());
    let left = left
        .map(|row| row.chars().take_while(|c| c.is_whitespace()).count())
        .min();
    let mut text = String::new();
    for row in rows {
        if row.is_empty() && (text.is_empty() || text.ends_with("\n\n")) {
            continue;
        }
        text.extend(row.chars().skip(left.unwrap_or(0)));
        text.push('\n');
    }
    if text.is_empty() {
        return text_above(lines, first);
    }
    text.truncate(text.trim_end().len());
    text
}

#[cfg(test)]
mod tests {
    use super::{Choice, Choices, choices_on};

    /// Rows as Claude Code 2.1.358 draws them in a pane with 46 columns, in tmux with its bar.
    const BAR: &str = "[muxel_Dem<1.3>\"✳ Claude Code\" 21:31 28-Dec-26";

    fn read(screen: &str) -> Choices {
        choices_on(&format!("❯ go on\n\n{screen}\n{BAR}\n"), true, 46).expect("a question")
    }

    fn labels(question: &Choices) -> Vec<(Option<char>, &str, &str)> {
        let choices = question.choices.iter();
        choices
            .map(|one| (one.key, one.label.as_str(), one.more.as_str()))
            .collect()
    }

    fn cursor(question: &Choices) -> Option<usize> {
        question.choices.iter().position(|choice| choice.selected)
    }

    #[test]
    fn a_question_is_read_with_what_it_says_about_each_choice() {
        let question = read(
            "──────────────────────────────────────────────
  Ask · Drink

  Which drink should the demo use?
  ❯ 1. Tea (Recommended)
       Green tea from the usual place,
       brewed for three minutes.
    2. Coffee
       A flat white, with oat milk if there
       is any.
    3. Water
       Still, at room temperature.
    4. Type something else

  enter to select · esc to cancel",
        );
        assert_eq!(
            question.text,
            "Ask · Drink\n\nWhich drink should the demo use?"
        );
        assert_eq!(
            labels(&question),
            [
                (
                    Some('1'),
                    "Tea (Recommended)",
                    "Green tea from the usual place, brewed for three minutes."
                ),
                (
                    Some('2'),
                    "Coffee",
                    "A flat white, with oat milk if there is any."
                ),
                (Some('3'), "Water", "Still, at room temperature."),
                (Some('4'), "Type something else", ""),
            ]
        );
        assert_eq!(cursor(&question), Some(0));
        assert!(question.choices.iter().all(|one| one.ticked.is_none()));
        let words: Vec<bool> = question.choices.iter().map(Choice::wants_words).collect();
        assert_eq!(words, [false, false, false, true]);
    }

    #[test]
    fn several_can_be_ticked_and_then_sent() {
        let card = |cheese: &str, submit: &str, keys: &str| {
            format!(
                "──────────────────────────────────────────────
  Ask  Drink ✔   Toppings   Submit

  Which toppings do you want on it?
  {cheese}
           A lot of it.
    2. [ ] Olives
           Black ones.
    3. [✔] Mushrooms
           Fresh, not from a tin.
    4. [ ] Type something else
  {submit}

  {keys} · esc to cancel"
            )
        };
        let question = read(&card("❯ 1. [ ] Cheese", "     Next", "space to toggle"));
        assert_eq!(
            labels(&question),
            [
                (Some('1'), "Cheese", "A lot of it."),
                (Some('2'), "Olives", "Black ones."),
                (Some('3'), "Mushrooms", "Fresh, not from a tin."),
                (Some('4'), "Type something else", ""),
                (None, "Next", ""),
            ]
        );
        let ticked: Vec<_> = question.choices.iter().map(|one| one.ticked).collect();
        let [on, off] = [Some(true), Some(false)];
        assert_eq!(ticked, [off, off, on, off, None]);
        assert_eq!(cursor(&question), Some(0));
        let question = read(&card("  1. [✔] Cheese", "❯    Submit", "enter to confirm"));
        assert_eq!(question.choices.len(), 5);
        assert_eq!(question.choices[0].ticked, on);
        assert_eq!(question.choices[4].label, "Submit");
        assert_eq!(cursor(&question), Some(4));
    }

    #[test]
    fn a_request_is_read_with_its_command_and_whole_choices() {
        let question = read(
            "──────────────────────────────────────────────
 Bash command
 Create a file and list the folder

╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 touch made-by-claude.txt &&
   ls -la
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌

 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and always allow access to /home/me
      /projects/a-long-name/that/goes/on/and/o
      n/Demo_70d30091
      from this project
   3. No

 tab to amend · esc to cancel",
        );
        assert_eq!(
            question.text,
            "Bash command\nCreate a file and list the folder\n\ntouch made-by-claude.txt &&\n  \
             ls -la\n\nDo you want to proceed?"
        );
        assert_eq!(
            labels(&question),
            [
                (Some('1'), "Yes", ""),
                (
                    Some('2'),
                    "Yes, and always allow access to \
                     /home/me/projects/a-long-name/that/goes/on/and/on/Demo_70d30091",
                    "from this project"
                ),
                (Some('3'), "No", ""),
            ]
        );
    }

    #[test]
    fn choices_without_numbers_take_the_arrow_keys() {
        let card = "──────────────────────────────────────────────
 Trust this repository?

 │ /home/me/projects/Demo
 │ Opened from
 │ /home/me/worktrees/Demo_70d30091

 Files here can run code without asking.
 Learn more

 ❯ No, exit
   Yes, I trust this repository

 enter to confirm · esc to cancel";
        let question = read(card);
        assert_eq!(
            labels(&question),
            [
                (None, "No, exit", ""),
                (None, "Yes, I trust this repository", ""),
            ]
        );
        assert_eq!(cursor(&question), Some(0));
        assert!(question.text.starts_with("Trust this repository?\n\n"));
        assert!(question.text.contains("/home/me/projects/Demo\n"));
        // A list in what was said before isn't what is asked.
        let steps = format!("● Steps:\n\n  1. Build\n  2. Test\n\n{card}");
        assert_eq!(read(&steps), question);
        let moved = card.replace("❯ No", "  No").replace("  Yes", "❯ Yes");
        assert_eq!(cursor(&read(&moved)), Some(1));
    }

    #[test]
    fn a_plan_is_approved_or_answered_in_words() {
        let question = read(
            "  ❯ xplan
  Ready to code?
  Here is Claude's plan:

  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
   Plan

   1. Write the file
   2. Test it
  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌

  ──────────────────────────────────────────
   Would you like to proceed?

   ❯ 1. Yes, and use auto mode
     2. Yes, manually approve edits
     3. Tell Claude what to change
        shift+tab to approve with this
        feedback

   ctrl+g to edit in Vim · …-bachman.md ·
   esc to cancel",
        );
        assert_eq!(question.text, "Would you like to proceed?");
        assert_eq!(
            labels(&question),
            [
                (Some('1'), "Yes, and use auto mode", ""),
                (Some('2'), "Yes, manually approve edits", ""),
                (
                    Some('3'),
                    "Tell Claude what to change",
                    "shift+tab to approve with this feedback"
                ),
            ]
        );
        let words: Vec<bool> = question.choices.iter().map(Choice::wants_words).collect();
        assert_eq!(words, [false, false, true]);
    }

    #[test]
    fn what_has_no_choices_is_left_to_the_terminal() {
        for screen in [
            "Overwrite config.toml? (y/n)",
            "● Steps:\n  1. Build\n  2. Test\n\nContinue? (y/n)",
            "❯ only one\n\nenter to confirm",
            "❯ ",
            "",
        ] {
            assert_eq!(choices_on(screen, true, 46), None, "{screen:?}");
        }
    }

    #[test]
    fn other_agents_choices_are_read_too() {
        let codex = "  Run it?\n\n› 1. Yes, proceed (y)\n  2. No, and tell Codex what to do \
                     differently (esc)\n\n  Press enter to confirm or esc to cancel\n";
        let question = choices_on(codex, true, 80).unwrap();
        assert_eq!(question.text, "Run it?");
        assert!(!question.choices[0].wants_words() && question.choices[1].wants_words());
        let beside = "  Which one?\n\n  › 1. Alpha  Do Alpha.\n    2. Beta   Do Beta.\n\n  tab to \
                      add notes | enter to submit answer | esc to interrupt\n";
        let question = choices_on(beside, true, 80).unwrap();
        assert_eq!(
            labels(&question),
            [
                (Some('1'), "Alpha", "Do Alpha."),
                (Some('2'), "Beta", "Do Beta.")
            ]
        );
    }
}
