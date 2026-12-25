//! Gather the facts needed to close a terminal pane.

use super::{Instance, InstanceKind, MuxelApp, TerminalView, activity_state};
use muxel_core::control::AgentState;
use muxel_core::pane_work::{LaunchWork, PaneFacts, Report, close_reading, non_agent_facts};
use muxel_core::recoverable_close::CloseEvidence;
use muxel_terminal::{ShellCloseCheck, TerminalStatusCoverage, TerminalStatusReason};

pub(super) struct CloseWork {
    pub(super) status: AgentState,
    pub(super) evidence: CloseEvidence,
    pub(super) attributable: bool,
    pub(super) shell_marks: u64,
    pub(super) shell_child: Option<bool>,
}

fn report_source(
    reason: TerminalStatusReason,
    session: &muxel_terminal::TerminalSession,
) -> CloseEvidence {
    match reason {
        TerminalStatusReason::ProgramStatus(_) => CloseEvidence::Program,
        TerminalStatusReason::ProgramStatusError => CloseEvidence::ProviderError,
        TerminalStatusReason::ProviderHook => CloseEvidence::Hook,
        TerminalStatusReason::ProviderTitle if session.titles_are_passed_on() => {
            CloseEvidence::Quiet
        }
        TerminalStatusReason::ProviderTitle => CloseEvidence::Title,
        TerminalStatusReason::ProviderScreen => CloseEvidence::Screen,
        TerminalStatusReason::BackgroundWork => CloseEvidence::Background,
        TerminalStatusReason::BlockedMarker | TerminalStatusReason::WorkingMarker => {
            CloseEvidence::Marker
        }
        TerminalStatusReason::Bell if session.bell_is_current() => CloseEvidence::Bell,
        TerminalStatusReason::Bell => CloseEvidence::Output,
        TerminalStatusReason::RecentOutput => CloseEvidence::Output,
        TerminalStatusReason::ProcessExit | TerminalStatusReason::Quiet => CloseEvidence::Quiet,
    }
}

impl MuxelApp {
    pub(super) fn close_work(
        &self,
        instance: Option<&Instance>,
        view: Option<&TerminalView>,
        shell_check: &ShellCloseCheck,
    ) -> CloseWork {
        let facts = self.close_pane_facts(instance, view, shell_check);
        let (status, evidence, attributable) = close_reading(&facts);
        let (shell_marks, shell_child) = match facts {
            PaneFacts::Shell { facts, .. } => (facts.reading.marks, facts.child),
            _ => (0, None),
        };
        CloseWork {
            status,
            evidence,
            attributable,
            shell_marks,
            shell_child,
        }
    }

    fn close_pane_facts(
        &self,
        instance: Option<&Instance>,
        view: Option<&TerminalView>,
        shell_check: &ShellCloseCheck,
    ) -> PaneFacts {
        let Some(instance) = instance.filter(|instance| instance.kind == InstanceKind::Terminal)
        else {
            return PaneFacts::NotRunning;
        };
        let id = instance.id;
        if self.failed_launches.contains_key(&id) {
            return PaneFacts::Failed;
        }
        let Some(view) = view else {
            return if self.terminal_launching.contains_key(&id) {
                PaneFacts::Starting
            } else {
                PaneFacts::NotRunning
            };
        };
        if self.reconnecting.contains_key(&id) {
            return PaneFacts::Starting;
        }
        if view.exited() {
            return PaneFacts::Exited;
        }

        let session = view.session();
        let launch = session.launch_work();
        let known_agent = launch == LaunchWork::Agent;
        let runtime = view.runtime_snapshot();
        let report = || Report {
            level: activity_state(runtime.status),
            source: report_source(runtime.reason, session),
            attributable: runtime.is_attributable_to(session.binding_revision()),
            background: runtime.background.is_some(),
            startup_working: known_agent
                && super::unprompted_report_working(
                    &runtime,
                    session.has_submitted_turn(),
                    self.in_startup_window(id),
                ),
        };
        if known_agent {
            return PaneFacts::Agent(report());
        }
        let report = (runtime.coverage != TerminalStatusCoverage::ActivityOnly).then(report);
        let prompt_by_foreground = cfg!(unix) && launch == LaunchWork::DefaultShell;
        non_agent_facts(launch, report, || {
            session.shell_close_facts(shell_check, prompt_by_foreground)
        })
    }
}
