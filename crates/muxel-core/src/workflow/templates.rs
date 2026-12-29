//! Starter workflows: a ready prompt, a review prompt and a schedule for a job
//! people commonly leave to an agent.
//!
//! The prompts are agent-facing English and carry no verdict instruction: the
//! engine adds that to every review itself (see `prompts::review_prompt`).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{DayMask, Isolation, OnPass, ReviewStep, StepAgent, TimeOfDay, Trigger, Workflow};

/// Monday only.
const MONDAY: DayMask = DayMask(0b0000_0001);
/// Sunday only.
const SUNDAY: DayMask = DayMask(0b0100_0000);

/// A starter workflow to build from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum WorkflowTemplate {
    /// Run the tests every night and fix what fails.
    NightlyTestFixer,
    /// Bring the project's dependencies up to date every Monday.
    DependencyUpdate,
    /// Fix documentation that no longer matches the code.
    DocsDriftCheck,
    /// Look for security problems every Sunday and fix the clear ones.
    SecuritySweep,
}

impl WorkflowTemplate {
    /// Every template, in the order to offer them.
    pub const ALL: [WorkflowTemplate; 4] = [
        WorkflowTemplate::NightlyTestFixer,
        WorkflowTemplate::DependencyUpdate,
        WorkflowTemplate::DocsDriftCheck,
        WorkflowTemplate::SecuritySweep,
    ];

    /// What the author is asked.
    pub fn author_prompt(self) -> &'static str {
        match self {
            WorkflowTemplate::NightlyTestFixer => concat!(
                "Run this project's test suite the way its README, CI config or build files say to. ",
                "If everything passes, change nothing and say so in one line. ",
                "If tests fail, find the root cause of each failure and fix it: fix the code when the code is wrong and the test when the test is wrong. ",
                "Never delete, skip or weaken a test to make it pass. ",
                "Keep the change minimal, re-run the full suite until it passes, then commit with a message naming each failure and its cause. ",
                "Don't push. ",
                "If a failure needs a person's decision, leave it failing and explain it at the end.",
            ),
            WorkflowTemplate::DependencyUpdate => concat!(
                "Update this project's dependencies with its own package manager. ",
                "Apply patch and minor updates; apply a major update only when its changelog shows no breaking change that affects this code. ",
                "Update the lockfile, build, and run the tests. ",
                "If an update breaks something and the fix isn't small and obvious, revert that one update. ",
                "Commit with a message listing each package's old and new version and anything held back, with the reason. ",
                "Don't push.",
            ),
            WorkflowTemplate::DocsDriftCheck => concat!(
                "Compare this project's documentation (README, docs, CLI help, examples) with what the code does now. ",
                "Start from the last two weeks of commits, then check the commands, flags, config keys and paths the docs name. ",
                "Fix every place the docs are wrong or miss a user-visible change. ",
                "Change only documentation, never code. ",
                "Verify each command or example you touch. ",
                "If nothing drifted, change nothing and say so. ",
                "Commit with a message listing what was out of date. ",
                "Don't push.",
            ),
            WorkflowTemplate::SecuritySweep => concat!(
                "Do a security sweep of this project. ",
                "Trace where untrusted input enters (network, files, arguments, environment, IPC) and follow it. ",
                "Look for injection, missing authentication or authorization, secrets in code or logs, unsafe deserialization, unsafe file handling and vulnerable dependencies. ",
                "Fix only issues with a clear, small, low-risk fix, with a test where practical, and commit them. ",
                "Don't push. ",
                "List everything you didn't fix at the end, most severe first: file:line, the attack path, and the fix you recommend.",
            ),
        }
    }

    /// What the review step is asked, before the engine's own instructions.
    pub fn review_prompt(self) -> &'static str {
        match self {
            WorkflowTemplate::NightlyTestFixer => concat!(
                "These changes claim to fix failing tests. ",
                "Run the test suite yourself. ",
                "Request changes if any test still fails, if a test was deleted, skipped or weakened, or if a fix changes behaviour beyond what the failing test needed.",
            ),
            WorkflowTemplate::DependencyUpdate => concat!(
                "These changes update dependencies. ",
                "Check the manifest and lockfile agree, the build and tests pass, and nothing unrelated changed. ",
                "For each major bump, read its changelog for breaking changes that touch this code. ",
                "Check new or changed packages for known vulnerabilities and unexpected transitive dependencies. ",
                "Request changes on a broken build or test, an unexplained major bump, or a suspicious package.",
            ),
            WorkflowTemplate::DocsDriftCheck => concat!(
                "These changes update documentation. ",
                "Confirm each changed statement against the code by reading the implementation or running the command. ",
                "Request changes if any statement is wrong, if code was changed, or if an example doesn't run.",
            ),
            WorkflowTemplate::SecuritySweep => concat!(
                "These changes claim to fix security issues. ",
                "For each, confirm the issue was real with a plausible attack path, the fix closes it without changing behaviour for legitimate input, and its test fails without the fix. ",
                "Look for anything the change newly exposes. ",
                "Request changes if a fix is incomplete, wrong or risky.",
            ),
        }
    }

    /// When it runs, which days, whether it waits for the project to change and
    /// how many fix rounds it may spend.
    fn shape(self) -> (TimeOfDay, DayMask, bool, u8) {
        match self {
            WorkflowTemplate::NightlyTestFixer => (
                TimeOfDay { hour: 2, minute: 0 },
                DayMask::EVERY_DAY,
                true,
                2,
            ),
            WorkflowTemplate::DependencyUpdate => {
                (TimeOfDay { hour: 3, minute: 0 }, MONDAY, false, 2)
            }
            WorkflowTemplate::DocsDriftCheck => {
                (TimeOfDay { hour: 4, minute: 0 }, DayMask::WEEKDAYS, true, 1)
            }
            WorkflowTemplate::SecuritySweep => (TimeOfDay { hour: 3, minute: 0 }, SUNDAY, true, 1),
        }
    }

    /// A switched-off workflow of this template on `project_id`, with the author
    /// and its one review step both on `preset_id`.
    pub fn build(
        self,
        name: impl Into<String>,
        project_id: Uuid,
        preset_id: Option<Uuid>,
    ) -> Workflow {
        let (time, days, only_when_changed, max_fix_rounds) = self.shape();
        let mut workflow = Workflow::new(name, project_id);
        workflow.prompt = self.author_prompt().to_string();
        workflow.author.preset_id = preset_id;
        workflow.reviews = vec![ReviewStep {
            id: Uuid::new_v4(),
            name: "Review".to_string(),
            agent: StepAgent {
                preset_id,
                ..StepAgent::default()
            },
            prompt: self.review_prompt().to_string(),
        }];
        workflow.max_fix_rounds = max_fix_rounds;
        workflow.isolation = Isolation::Worktree;
        workflow.schedule.trigger = Trigger::At { times: vec![time] };
        workflow.schedule.days = days;
        workflow.only_when_changed = only_when_changed;
        workflow.max_runs_per_day = 1;
        // Pushing to a remote is for the user to switch on, never a default.
        workflow.on_pass = OnPass::Nothing;
        workflow.enabled = false;
        workflow
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::WorkflowTemplate;
    use crate::AgentPreset;
    use crate::workflow::{DayMask, Isolation, OnPass, TimeOfDay, Trigger, Workflow};

    fn build(template: WorkflowTemplate, preset: &AgentPreset) -> Workflow {
        template.build("Template", Uuid::new_v4(), Some(preset.id))
    }

    fn at(hour: u8) -> Trigger {
        Trigger::At {
            times: vec![TimeOfDay { hour, minute: 0 }],
        }
    }

    #[test]
    fn all_lists_four_distinct_templates() {
        assert_eq!(WorkflowTemplate::ALL.len(), 4);
        for (index, template) in WorkflowTemplate::ALL.iter().enumerate() {
            for other in &WorkflowTemplate::ALL[index + 1..] {
                assert_ne!(template, other);
                // Each is a different job.
                assert_ne!(template.author_prompt(), other.author_prompt());
                assert_ne!(template.review_prompt(), other.review_prompt());
            }
        }
    }

    #[test]
    fn every_template_builds_a_valid_workflow_that_is_off() {
        let preset = AgentPreset::claude();
        for template in WorkflowTemplate::ALL {
            let workflow = template.build("My workflow", Uuid::new_v4(), Some(preset.id));
            assert_eq!(workflow.name, "My workflow", "{template:?}");
            assert!(!workflow.enabled, "{template:?}");
            assert_eq!(workflow.reviews.len(), 1, "{template:?}");
            assert!(workflow.after.is_none(), "{template:?}");
            let problems = workflow.validate(
                std::slice::from_ref(&preset),
                std::slice::from_ref(&workflow),
            );
            assert_eq!(problems, vec![], "{template:?}");
        }
    }

    #[test]
    fn a_template_builds_what_it_says() {
        let preset = AgentPreset::claude();
        let project = Uuid::new_v4();
        for template in WorkflowTemplate::ALL {
            let workflow = template.build(String::from("Owned name"), project, Some(preset.id));
            assert_eq!(workflow.project_id, project);
            assert_eq!(workflow.prompt, template.author_prompt());
            assert_eq!(workflow.author.preset_id, Some(preset.id));
            let review = &workflow.reviews[0];
            assert_eq!(review.name, "Review");
            assert_eq!(review.prompt, template.review_prompt());
            assert_eq!(review.agent.preset_id, Some(preset.id));
            assert!(!review.id.is_nil());
            assert_eq!(workflow.isolation, Isolation::Worktree);
            assert_eq!(workflow.on_pass, OnPass::Nothing);
            assert_eq!(workflow.max_runs_per_day, 1);
            assert!(!workflow.task_on_changes && !workflow.keep_panes);
        }
        // Two builds are two workflows.
        let a = build(WorkflowTemplate::SecuritySweep, &preset);
        let b = build(WorkflowTemplate::SecuritySweep, &preset);
        assert_ne!(a.id, b.id);
        assert_ne!(a.reviews[0].id, b.reviews[0].id);
        // With no preset chosen, neither step has one, and validation says so.
        let bare = WorkflowTemplate::DocsDriftCheck.build("Bare", project, None);
        assert_eq!(bare.author.preset_id, None);
        assert_eq!(bare.reviews[0].agent.preset_id, None);
        assert_eq!(
            bare.validate(&[preset], std::slice::from_ref(&bare)).len(),
            2
        );
    }

    #[test]
    fn each_template_has_its_own_schedule_and_flags() {
        let preset = AgentPreset::claude();
        let fixer = build(WorkflowTemplate::NightlyTestFixer, &preset);
        assert_eq!(fixer.schedule.trigger, at(2));
        assert!(fixer.schedule.days.is_every_day());
        assert!(fixer.only_when_changed);
        assert_eq!(fixer.max_fix_rounds, 2);

        let update = build(WorkflowTemplate::DependencyUpdate, &preset);
        assert_eq!(update.schedule.trigger, at(3));
        assert_eq!(update.schedule.days, DayMask(0b0000_0001));
        assert!(update.schedule.days.allows(0) && !update.schedule.days.allows(6));
        assert!((1..=6).all(|day| !update.schedule.days.allows(day)));
        assert!(!update.only_when_changed);
        assert_eq!(update.max_fix_rounds, 2);

        let docs = build(WorkflowTemplate::DocsDriftCheck, &preset);
        assert_eq!(docs.schedule.trigger, at(4));
        assert_eq!(docs.schedule.days, DayMask::WEEKDAYS);
        assert!(docs.only_when_changed);
        assert_eq!(docs.max_fix_rounds, 1);

        let security = build(WorkflowTemplate::SecuritySweep, &preset);
        assert_eq!(security.schedule.trigger, at(3));
        assert_eq!(security.schedule.days, DayMask(0b0100_0000));
        assert!(security.schedule.days.allows(6));
        assert!((0..=5).all(|day| !security.schedule.days.allows(day)));
        assert!(security.only_when_changed);
        assert_eq!(security.max_fix_rounds, 1);
    }

    #[test]
    fn no_prompt_mentions_the_verdict() {
        // The engine adds the verdict instruction to every review itself.
        for template in WorkflowTemplate::ALL {
            for text in [template.author_prompt(), template.review_prompt()] {
                assert!(!text.to_uppercase().contains("VERDICT"), "{template:?}");
            }
        }
    }

    #[test]
    fn prompts_are_single_paragraphs_with_clean_ends() {
        for template in WorkflowTemplate::ALL {
            for text in [template.author_prompt(), template.review_prompt()] {
                assert!(!text.is_empty() && text == text.trim(), "{template:?}");
                assert!(!text.contains('\n'), "{template:?}");
                assert!(!text.contains("  "), "{template:?}");
            }
        }
    }
}
