//! Reading a reviewer's verdict: the `VERDICT: PASS` or `VERDICT: CHANGES` line a
//! review step writes at the top of its report file and repeats in its reply.
//!
//! A verdict is only ever read from a line that says exactly that. Anything
//! unclear is [`Verdict::Missing`], which the engine never treats as a pass.

use serde::{Deserialize, Serialize};

/// What a review decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Nothing needs fixing.
    Pass,
    /// Something must be fixed before the changes can be merged.
    Changes,
    /// No verdict could be read.
    Missing,
}

/// The markdown and quoting characters that may open a verdict line.
const LEADING_DECORATION: &[char] = &['#', '>', '*', '_', '`', '-', ' '];
/// The markdown characters and punctuation that may close a verdict line.
const TRAILING_DECORATION: &[char] = &['*', '_', '`', '.', ' '];
/// The emphasis marks that may sit around the colon, as in `**VERDICT:** PASS`.
const INNER_DECORATION: &[char] = &['*', '_', '`', ' '];

/// `line` without its leading decoration (markdown heading, quote, list and
/// emphasis marks).
fn strip_leading_decoration(line: &str) -> &str {
    line.trim().trim_start_matches(LEADING_DECORATION)
}

/// `text` without its first `word`, compared ignoring ASCII case.
fn strip_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let head = text.get(..word.len())?;
    head.eq_ignore_ascii_case(word).then(|| &text[word.len()..])
}

/// The verdict a single line states, if it is a verdict line: `VERDICT`, a
/// colon, then `PASS` or `CHANGES` (also `CHANGES REQUESTED` and
/// `CHANGES_REQUESTED`), in any case, with markdown decoration around it or
/// around the colon. The value itself must be exactly one of those words.
fn verdict_line(line: &str) -> Option<Verdict> {
    // Whatever opens the line is not part of it: markdown, or the bullet or
    // border a terminal draws before a reply that was read off the screen.
    let line = line
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .trim_end_matches(TRAILING_DECORATION);
    let rest = strip_word(line, "VERDICT")?
        .trim_start_matches(INNER_DECORATION)
        .strip_prefix(':')?
        .trim_start_matches(INNER_DECORATION);
    if rest.eq_ignore_ascii_case("PASS") {
        Some(Verdict::Pass)
    } else if ["CHANGES", "CHANGES REQUESTED", "CHANGES_REQUESTED"]
        .iter()
        .any(|word| rest.eq_ignore_ascii_case(word))
    {
        Some(Verdict::Changes)
    } else {
        None
    }
}

/// Whether `line` is a verdict line, for text that must not be taken for one.
pub(super) fn is_verdict_line(line: &str) -> bool {
    verdict_line(line).is_some()
}

/// The verdict of a review report file: its first non-blank line must be a
/// verdict line, else [`Verdict::Missing`].
pub fn verdict_from_report(text: &str) -> Verdict {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .and_then(verdict_line)
        .unwrap_or(Verdict::Missing)
}

/// The verdict in an agent's reply: every verdict line in the text must agree.
/// None, or a conflict, is [`Verdict::Missing`].
pub fn verdict_from_reply(text: &str) -> Verdict {
    let mut found = None;
    for verdict in text.lines().filter_map(verdict_line) {
        match found {
            None => found = Some(verdict),
            Some(earlier) if earlier != verdict => return Verdict::Missing,
            Some(_) => {}
        }
    }
    found.unwrap_or(Verdict::Missing)
}

/// One line of a report, for a list of review results: the first non-blank line
/// after the verdict line, or the first non-blank line when the report does not
/// open with one. Its leading decoration is stripped and it is cut to
/// `max_chars` characters, with `…` appended when cut. Empty when there is none.
pub fn report_summary(text: &str, max_chars: usize) -> String {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let Some(first) = lines.next() else {
        return String::new();
    };
    let line = if verdict_line(first).is_some() {
        match lines.next() {
            Some(next) => next,
            None => return String::new(),
        }
    } else {
        first
    };
    cut_chars(strip_leading_decoration(line), max_chars)
}

/// `text` cut to `max_chars` characters, with `…` appended when it was cut.
pub(super) fn cut_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Verdict, cut_chars, report_summary, verdict_from_reply, verdict_from_report};

    #[test]
    fn a_report_starts_with_its_verdict_in_any_accepted_spelling() {
        let pass = [
            "VERDICT: PASS",
            "verdict: pass",
            "Verdict:pass",
            "VERDICT :  PASS",
            "**VERDICT: PASS**",
            "# Verdict: pass",
            "## VERDICT: PASS",
            "> VERDICT: PASS",
            "`VERDICT: PASS`",
            "__VERDICT: PASS__",
            "- VERDICT: PASS",
            "VERDICT: PASS.",
            "  VERDICT: PASS  ",
            "\tVERDICT: PASS",
            // Emphasis around the label or the value only.
            "**VERDICT:** PASS",
            "**Verdict**: pass",
            "VERDICT: **PASS**",
            "VERDICT:* PASS",
            // A reply read off the screen keeps the terminal's bullet or border.
            "\u{25cf} VERDICT: PASS",
            "\u{23fa} VERDICT: PASS",
            "\u{2502} VERDICT: PASS",
        ];
        for line in pass {
            assert_eq!(verdict_from_report(line), Verdict::Pass, "{line:?}");
        }
        let changes = [
            "VERDICT: CHANGES",
            "# Verdict: changes",
            "- VERDICT: CHANGES REQUESTED",
            "VERDICT: CHANGES_REQUESTED",
            "verdict: changes requested",
            "**VERDICT: CHANGES**",
            "`VERDICT: CHANGES`",
            "> **Verdict: Changes Requested**.",
        ];
        for line in changes {
            assert_eq!(verdict_from_report(line), Verdict::Changes, "{line:?}");
        }
    }

    #[test]
    fn leading_blank_lines_and_crlf_line_endings_are_fine() {
        assert_eq!(
            verdict_from_report("\n  \n\nVERDICT: PASS\nLooks good."),
            Verdict::Pass
        );
        assert_eq!(
            verdict_from_report("VERDICT: CHANGES\r\n\r\n1. src/a.rs:3 is wrong.\r\n"),
            Verdict::Changes
        );
        assert_eq!(verdict_from_report("\r\nVERDICT: PASS\r\n"), Verdict::Pass);
        assert_eq!(
            verdict_from_reply("Done.\r\nVERDICT: PASS\r\n"),
            Verdict::Pass
        );
    }

    #[test]
    fn anything_else_is_not_a_verdict() {
        let rejected = [
            "",
            "   ",
            "VERDICT",
            "VERDICT:",
            "VERDICT: ",
            "VERDICT PASS",
            "VERDICT: PASSED",
            "VERDICT: PASSING",
            "VERDICT: PASS or VERDICT: CHANGES",
            "VERDICT: PASS, CHANGES",
            "VERDICT: CHANGE",
            "VERDICT: CHANGES NEEDED",
            "VERDICT: FAIL",
            "VERDICT: Pass with comments",
            "The verdict: pass",
            "My VERDICT: PASS",
            "PASS",
            "1. VERDICT: PASS",
            // Quoted, as in the instruction a reviewer may echo back.
            "\"VERDICT: PASS\"",
            "\"VERDICT: PASS\" or \"VERDICT: CHANGES\".",
            "VERDICT: PASS\" or \"VERDICT: CHANGES\". Use CHANGES if anything",
            "VERDICT: **PASS** with comments",
            "VERDICT\u{ff1a} PASS",
            "VERDICTS: PASS",
            "É: PASS",
        ];
        for line in rejected {
            assert_eq!(verdict_from_report(line), Verdict::Missing, "{line:?}");
            assert_eq!(verdict_from_reply(line), Verdict::Missing, "{line:?}");
        }
    }

    #[test]
    fn a_report_must_open_with_its_verdict() {
        // On the second non-blank line it is not a report's verdict.
        assert_eq!(
            verdict_from_report("# Review\nVERDICT: PASS\n"),
            Verdict::Missing
        );
        assert_eq!(
            verdict_from_report("\nLooks fine.\n\nVERDICT: PASS"),
            Verdict::Missing
        );
        // Blank lines before it do not count as lines.
        assert_eq!(
            verdict_from_report("\n\n\nVERDICT: CHANGES"),
            Verdict::Changes
        );
        assert_eq!(verdict_from_report(""), Verdict::Missing);
        assert_eq!(verdict_from_report("\n \n"), Verdict::Missing);
    }

    #[test]
    fn a_reply_with_agreeing_verdict_lines_has_that_verdict() {
        assert_eq!(
            verdict_from_reply("All good.\nVERDICT: PASS\n"),
            Verdict::Pass
        );
        assert_eq!(
            verdict_from_reply("VERDICT: PASS\nAs written in the report.\n**VERDICT: PASS**"),
            Verdict::Pass
        );
        assert_eq!(
            verdict_from_reply("Two findings.\n\n- VERDICT: CHANGES REQUESTED\nVERDICT: changes"),
            Verdict::Changes
        );
    }

    #[test]
    fn a_reply_with_conflicting_verdict_lines_is_missing() {
        assert_eq!(
            verdict_from_reply("VERDICT: PASS\nOn second thought.\nVERDICT: CHANGES"),
            Verdict::Missing
        );
        assert_eq!(
            verdict_from_reply("VERDICT: CHANGES\nVERDICT: CHANGES\nVERDICT: PASS"),
            Verdict::Missing
        );
    }

    #[test]
    fn a_reply_without_a_verdict_line_is_missing() {
        assert_eq!(verdict_from_reply(""), Verdict::Missing);
        assert_eq!(
            verdict_from_reply("Reviewed it, looks fine to me."),
            Verdict::Missing
        );
        assert_eq!(
            verdict_from_reply("My verdict: pass, with a nit."),
            Verdict::Missing
        );
    }

    #[test]
    fn quoted_instructions_do_not_count_but_a_real_verdict_line_does() {
        let quoted = "Its first line must be exactly \"VERDICT: PASS\" or \"VERDICT: CHANGES\".\n\
                      End your reply with the same verdict line on a line of its own, \
                      such as VERDICT: PASS or VERDICT: CHANGES.\n\
                      Then end with VERDICT: PASS or VERDICT: CHANGES";
        assert_eq!(verdict_from_reply(quoted), Verdict::Missing);
        let with_verdict = format!("{quoted}\n\nI found one bug.\nVERDICT: CHANGES\n");
        assert_eq!(verdict_from_reply(&with_verdict), Verdict::Changes);
    }

    #[test]
    fn a_multi_byte_character_where_the_word_would_end_is_not_a_panic() {
        // Byte 7 of each is inside a character.
        for line in [
            "VERDICé: PASS",
            "VERDIC日本: PASS",
            "日本語日本語: PASS",
            "é",
        ] {
            assert_eq!(verdict_from_report(line), Verdict::Missing, "{line:?}");
        }
    }

    #[test]
    fn verdicts_are_snake_case_in_json() {
        for (verdict, name) in [
            (Verdict::Pass, "pass"),
            (Verdict::Changes, "changes"),
            (Verdict::Missing, "missing"),
        ] {
            let json = serde_json::to_string(&verdict).unwrap();
            assert_eq!(json, format!("\"{name}\""));
            assert_eq!(serde_json::from_str::<Verdict>(&json).unwrap(), verdict);
        }
    }

    #[test]
    fn a_summary_is_the_line_after_the_verdict() {
        let report = "VERDICT: CHANGES\n\n\n**Two bugs in the parser.**\n\n1. src/a.rs:3\n";
        assert_eq!(report_summary(report, 80), "Two bugs in the parser.**");
        let plain = "# VERDICT: PASS\r\n\r\n> Everything checks out.\r\nMore detail.";
        assert_eq!(report_summary(plain, 80), "Everything checks out.");
        // Leading decoration goes; trailing text stays as it is.
        let listed = "VERDICT: PASS\n- _All_ good\n";
        assert_eq!(report_summary(listed, 80), "All_ good");
    }

    #[test]
    fn a_summary_without_a_verdict_line_is_the_first_line() {
        assert_eq!(
            report_summary("\n\n## Findings\nVERDICT: PASS", 80),
            "Findings"
        );
        assert_eq!(report_summary("Just a reply.", 80), "Just a reply.");
        assert_eq!(
            report_summary("Reviewed.\nVERDICT: PASS\nNothing to add.", 80),
            "Reviewed."
        );
    }

    #[test]
    fn a_summary_of_a_report_with_no_body_is_empty() {
        assert_eq!(report_summary("VERDICT: PASS", 80), "");
        assert_eq!(report_summary("VERDICT: PASS\n\n  \n", 80), "");
        assert_eq!(report_summary("", 80), "");
        assert_eq!(report_summary("\n \n\t\n", 80), "");
    }

    #[test]
    fn a_long_summary_is_cut_with_an_ellipsis() {
        let report = "VERDICT: CHANGES\nabcdefghij\n";
        assert_eq!(report_summary(report, 10), "abcdefghij");
        assert_eq!(report_summary(report, 11), "abcdefghij");
        assert_eq!(report_summary(report, 9), "abcdefghi…");
        assert_eq!(report_summary(report, 3), "abc…");
        assert_eq!(report_summary(report, 0), "…");
    }

    #[test]
    fn a_summary_is_cut_on_a_character_boundary() {
        let report = "VERDICT: PASS\nnaïve café 日本語 🙂🙂🙂\n";
        assert_eq!(report_summary(report, 3), "naï…");
        assert_eq!(report_summary(report, 10), "naïve café…");
        assert_eq!(report_summary(report, 12), "naïve café 日…");
        assert_eq!(report_summary(report, 14), "naïve café 日本語…");
        assert_eq!(report_summary(report, 15), "naïve café 日本語 …");
        assert_eq!(report_summary(report, 17), "naïve café 日本語 🙂🙂…");
        assert_eq!(report_summary(report, 18), "naïve café 日本語 🙂🙂🙂");
        assert_eq!(report_summary(report, 40), "naïve café 日本語 🙂🙂🙂");
    }

    #[test]
    fn cut_chars_counts_characters() {
        assert_eq!(cut_chars("abc", 3), "abc");
        assert_eq!(cut_chars("abc", 2), "ab…");
        assert_eq!(cut_chars("日本語", 2), "日本…");
        assert_eq!(cut_chars("", 0), "");
    }
}
