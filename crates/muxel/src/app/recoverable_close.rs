//! A hidden terminal keeps its launch alive until Undo or explicit finalization.

use super::*;
use muxel_core::control::AgentState;
use muxel_core::recoverable_close::{
    CloseDecision, CloseEvidence, CloseFacts, CloseStage, ExpiredCloseSync, HeldLaunch, HeldView,
    LayoutWait, UndoLaunch, decide, departure_finalizes, exit_proves_closed, expired_close_sync,
    held_launch, may_finalize, rehide_held, session_may_outlive, shell_close_evidence, undo_launch,
};
use muxel_terminal::{ShellCloseCheck, TerminalStatusReason};
use std::borrow::Cow;

pub(super) const CLOSE_GRACE: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
pub(super) enum CloseDeparture {
    Quit,
    Workspace(Uuid),
}

pub(super) struct HeldClose {
    pub group: Uuid,
    pub project: Uuid,
    pub facts: CloseFacts,
    pub forced: bool,
    pub launch: HeldLaunch,
    pub restart_lease: Option<RestartLease>,
}

pub(super) struct CloseGroup {
    pub id: Uuid,
    pub members: Vec<Uuid>,
    pub deadline: Instant,
    pub undo_until: i64,
    /// Monotonic and wall-clock time remaining while Restart prepares.
    paused_countdown: Option<(Duration, i64)>,
    pub needs_decision: bool,
    pub checking: bool,
    /// Explicit Close is waiting for a fresh layout read, then skips the work check.
    pub finalizing: bool,
    pub undoing: bool,
    /// The deadline was seen passed, or Close was clicked: that moment and
    /// each shared project's read mark. Wait for a later read of each.
    pub sync_marks: Option<(Instant, Vec<(Uuid, u64)>)>,
    /// The decision is whether to close without reading the shared layout.
    pub layout_unread: bool,
    pub layouts: HashMap<Uuid, Option<PaneNode>>,
    /// Each project's live layout just before and just after this close hid
    /// its panes. Undo puts the first back while the second is still live.
    pub hides: HashMap<Uuid, recoverable_layout::LiveHide>,
    pub focus: Option<Uuid>,
    pub caller: Option<String>,
}

impl CloseGroup {
    fn pause_countdown(&mut self, now: Instant, wall_now: i64) {
        if self.stage() == CloseStage::CountingDown
            && !self.finalizing
            && self.paused_countdown.is_none()
        {
            self.paused_countdown = Some((
                self.countdown_remaining(now),
                self.undo_until.saturating_sub(wall_now).max(0),
            ));
        }
    }

    pub fn countdown_remaining(&self, now: Instant) -> Duration {
        self.paused_countdown.map_or_else(
            || self.deadline.saturating_duration_since(now),
            |(remaining, _)| remaining,
        )
    }

    /// Waiting to read what peers did to the shared layout, before expiry or
    /// an explicit Close can finish.
    pub fn syncing(&self) -> bool {
        self.sync_marks.is_some() && !self.checking && !self.needs_decision && !self.undoing
    }

    pub fn stage(&self) -> CloseStage {
        if self.undoing {
            CloseStage::Undoing
        } else if self.needs_decision {
            CloseStage::AwaitingDecision
        } else if self.checking || self.syncing() {
            CloseStage::Checking
        } else {
            CloseStage::CountingDown
        }
    }
}

/// The close evidence behind an agent's status badge. A program's own report
/// is provider-owned, like a hook; `decide` still treats only an Idle or Done
/// report as quiet. An error report ends the turn without saying the program
/// is idle, so it asks.
fn reason_close_evidence(reason: TerminalStatusReason) -> CloseEvidence {
    match reason {
        TerminalStatusReason::ProcessExit => CloseEvidence::Process,
        TerminalStatusReason::ProgramStatus(_) => CloseEvidence::Program,
        TerminalStatusReason::ProgramStatusError => CloseEvidence::Quiet,
        TerminalStatusReason::ProviderHook => CloseEvidence::Hook,
        TerminalStatusReason::ProviderTitle => CloseEvidence::Title,
        TerminalStatusReason::ProviderScreen | TerminalStatusReason::BackgroundWork => {
            CloseEvidence::Screen
        }
        TerminalStatusReason::BlockedMarker | TerminalStatusReason::WorkingMarker => {
            CloseEvidence::Output
        }
        TerminalStatusReason::Bell => CloseEvidence::Bell,
        TerminalStatusReason::RecentOutput => CloseEvidence::Output,
        TerminalStatusReason::Quiet => CloseEvidence::Quiet,
    }
}

/// Whether the close prompt should name a pane's listed work: only when that is
/// why the pane counts as busy. A pane waiting for input or working in the
/// foreground says so instead.
fn listed_work_is_why_busy(status: AgentStatus, reason: TerminalStatusReason) -> bool {
    matches!(status, AgentStatus::Idle | AgentStatus::Done)
        || reason == TerminalStatusReason::BackgroundWork
}

/// A close kills what runs beside a finished turn, so it counts as busy and asks.
fn close_state(
    state: AgentState,
    background: Option<muxel_core::control::BackgroundWork>,
) -> AgentState {
    match state {
        AgentState::Idle | AgentState::Done if background.is_some() => AgentState::Working,
        state => state,
    }
}

pub(super) struct ClientCount {
    target: SessionTarget,
    count: Option<usize>,
}

/// What an accepted close does with one pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcceptedClose {
    Now,
    Hold {
        forced: bool,
        facts: CloseFacts,
    },
    /// Left open: "Close only the idle ones" skipped it, or it has unsaved edits.
    Stays,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseAdmission {
    Requested,
    Confirmed,
    IdleOnly,
}

impl MuxelApp {
    pub(super) fn is_closing(&self, iid: Uuid) -> bool {
        self.closing.contains_key(&iid)
    }

    pub(super) fn closing_until(&self, iid: Uuid) -> Option<i64> {
        let held = self.closing.get(&iid)?;
        let group = self.close_groups.iter().find(|g| g.id == held.group)?;
        let wall_now = chrono::Local::now().timestamp_millis();
        let until = group
            .paused_countdown
            .map_or(group.undo_until, |(_, remaining)| {
                wall_now.saturating_add(remaining)
            });
        (group.stage() == CloseStage::CountingDown
            && !group.countdown_remaining(Instant::now()).is_zero()
            && wall_now < until)
            .then_some(until)
    }

    pub(super) fn pause_close_countdowns(&mut self) {
        let now = Instant::now();
        let wall_now = chrono::Local::now().timestamp_millis();
        for group in &mut self.close_groups {
            group.pause_countdown(now, wall_now);
        }
    }

    pub(super) fn resume_close_countdowns(&mut self) {
        let now = Instant::now();
        let wall_now = chrono::Local::now().timestamp_millis();
        for group in &mut self.close_groups {
            if let Some((remaining, wall_remaining)) = group.paused_countdown.take() {
                group.deadline = now + remaining;
                group.undo_until = wall_now.saturating_add(wall_remaining);
            }
        }
    }

    pub(super) fn closing_control_error(&self, iid: Uuid) -> Option<muxel_core::control::Error> {
        let held = self.closing.get(&iid)?;
        let group = self.close_groups.iter().find(|g| g.id == held.group)?;
        if let Some(until) = self.closing_until(iid) {
            return Some(muxel_core::control::Error::closing(until));
        }
        let (reason, message) = match group.stage() {
            CloseStage::Undoing => (
                "restoring",
                "the pane is being restored. Wait for restoration before sending input",
            ),
            CloseStage::AwaitingDecision => (
                "awaiting_decision",
                "the pane is waiting for Close / Keep. Choose Keep in muxel before sending input",
            ),
            CloseStage::Checking => (
                "checking",
                "the pane is being checked before close. Use Undo in muxel before sending input",
            ),
            CloseStage::CountingDown => (
                "counting_down",
                "the pane is held for closing. Use Undo in muxel before sending input",
            ),
        };
        Some(
            muxel_core::control::Error::new(muxel_core::control::ErrorCode::Closing, message)
                .with_reason(reason),
        )
    }

    pub(super) fn project_has_closes(&self, pid: Uuid) -> bool {
        self.closing.values().any(|held| held.project == pid)
    }

    fn close_tmux_site(&self, iid: Uuid) -> Option<(integrations::RepoLoc, SessionTarget)> {
        let inst = self.workspace.instance(iid)?;
        if inst.literal_argv {
            return None;
        }
        let name = inst.tmux_session.as_ref()?;
        let project = self.workspace.project(inst.project_id)?;
        let loc = self.repo_loc(project.id)?;
        Some((
            loc,
            SessionTarget::new(name.clone(), inst.tmux_socket.clone()),
        ))
    }

    /// Whether closing this pane kills a tmux session, here or on its host,
    /// which may still be running the agent whatever the local client shows.
    /// The same panes `teardown_closed_instance` kills or ledgers a session for.
    pub(super) fn close_session_may_outlive(&self, inst: &Instance) -> bool {
        let remote_unix = match self.workspace.project(inst.project_id) {
            Some(project) if project.is_remote() => Some(
                self.remote_host_for_instance(inst.id)
                    .is_some_and(|host| !host.os.is_windows()),
            ),
            Some(_) => None,
            None => return false,
        };
        session_may_outlive(inst.literal_argv, remote_unix, inst.tmux_session.is_some())
    }

    pub(super) fn close_facts(&self, iid: Uuid, cx: &App) -> CloseFacts {
        self.close_facts_in(iid, cx, &ShellCloseCheck::default())
    }

    fn close_facts_in(&self, iid: Uuid, cx: &App, shell_check: &ShellCloseCheck) -> CloseFacts {
        let inst = self.workspace.instance(iid);
        let mut state = inst
            .and_then(|inst| self.control_state(inst, cx))
            .unwrap_or(AgentState::NotRunning);
        let view = self.terminal_view(iid).map(|view| view.read(cx));
        let snapshot = view.map(TerminalView::runtime_snapshot);
        let attributable = view.zip(snapshot).is_some_and(|(view, snapshot)| {
            snapshot.is_attributable_to(view.session().binding_revision())
        });
        let mut shell_marks = 0;
        let evidence = if let Some(view) = view {
            if !muxel_core::is_known_agent_program(inst.and_then(|inst| inst.program.as_deref())) {
                let program = inst.and_then(|inst| inst.program.as_deref());
                let via_client = inst.is_some_and(|inst| {
                    inst.tmux_session.is_some()
                        || self
                            .workspace
                            .project(inst.project_id)
                            .is_some_and(Project::is_remote)
                });
                let (foreground, shell) = view.session().shell_close_probe(shell_check);
                shell_marks = shell.marks;
                shell_close_evidence(program, via_client, foreground, shell.idle)
            } else if !attributable {
                CloseEvidence::Settling
            } else {
                reason_close_evidence(view.runtime_snapshot().reason)
            }
        } else {
            CloseEvidence::Settling
        };
        if evidence == CloseEvidence::ShellPrompt && state != AgentState::Exited {
            state = AgentState::Idle;
        }
        state = close_state(state, snapshot.and_then(|snapshot| snapshot.background));
        let awaiting_reply = inst.is_some_and(|inst| {
            self.control_turns.get(&iid).is_some_and(|turn| {
                turn.awaiting_reply(
                    Some(state),
                    &inst.activity,
                    chrono::Local::now().timestamp_millis(),
                )
            })
        });
        let another_tmux_client = self.close_tmux_site(iid).is_some_and(|(_, target)| {
            self.close_client_counts
                .get(&iid)
                .filter(|count| count.target == target)
                .and_then(|count| count.count)
                .is_none_or(|count| count > 1)
        });
        CloseFacts {
            status: state,
            evidence,
            attributable: attributable || evidence == CloseEvidence::ShellPrompt,
            awaiting_reply,
            another_tmux_client,
            session_may_outlive: inst.is_some_and(|inst| self.close_session_may_outlive(inst)),
            launch_id: view.map(|view| view.session().id),
            binding_rev: view.map_or(0, |view| view.session().binding_revision()),
            input_rev: view.map_or(0, |view| view.session().input_rev()),
            completion_rev: view.map_or(0, TerminalView::launch_completion_revision),
            shell_marks,
        }
    }

    /// A close someone just asked for. It replaces any request these panes were
    /// part of, and a file answer given for that request ends with it.
    pub(super) fn request_recoverable_close(&mut self, ids: Vec<Uuid>, cx: &mut Context<Self>) {
        self.drop_unaccepted_worktree_answers(&ids);
        self.continue_close_request(ids, cx);
    }

    /// The next step of a request already under way, such as after a file answer.
    /// Query real client counts off the UI thread. A failed probe is busy/unknown.
    pub(super) fn continue_close_request(&mut self, ids: Vec<Uuid>, cx: &mut Context<Self>) {
        let ids: Vec<_> = ids
            .into_iter()
            .filter(|id| !self.is_closing(*id) && self.workspace.instance(*id).is_some())
            .collect();
        if ids.is_empty() {
            return;
        }
        let jobs: Vec<_> = ids
            .iter()
            .filter_map(|&id| {
                self.close_tmux_site(id)
                    .map(|(loc, target)| (id, loc, target))
            })
            .collect();
        if jobs.is_empty() {
            self.plan_close_request(ids, cx);
            return;
        }
        let token = Uuid::new_v4();
        for &iid in &ids {
            self.close_requests.insert(iid, token);
        }
        cx.notify();
        let workspace = self.current_workspace;
        cx.spawn(async move |this, cx| {
            let counts = close_probes::collect(
                cx.background_executor().clone(),
                jobs,
                |(iid, loc, target)| async move {
                    let count = integrations::attached_tmux_clients(&loc, &target).ok();
                    (iid, ClientCount { target, count })
                },
            )
            .await;
            let _ = this.update(cx, |this, cx| {
                // A member closed another way, or taken over by a newer request,
                // leaves this batch; the others still get their decision. Cancel
                // and workspace switch clear every token, so nothing remains.
                let current: Vec<_> = ids
                    .into_iter()
                    .filter(|iid| this.close_requests.get(iid) == Some(&token))
                    .collect();
                for iid in &current {
                    this.close_requests.remove(iid);
                }
                cx.notify();
                if this.current_workspace != workspace || current.is_empty() {
                    return;
                }
                this.close_client_counts.extend(counts);
                this.plan_close_request(current, cx);
            });
        })
        .detach();
    }

    fn plan_close_request(&mut self, ids: Vec<Uuid>, cx: &mut Context<Self>) {
        if let Some(&iid) = ids.iter().find(|&&iid| {
            self.close_editor(iid)
                .is_some_and(|editor| editor.read(cx).is_dirty(cx))
        }) {
            self.request_confirm(
                t("Save changes before closing?"),
                t("Save your changes, or close without saving."),
                t("Save"),
                ConfirmAction::SaveEditorBeforeClose { iid, rest: ids },
                cx,
            );
            return;
        }
        let Some(ids) = self.preflight_close_worktrees(ids, cx) else {
            return;
        };
        self.admit_close_request(ids, CloseAdmission::Requested, cx);
    }

    fn ask_close_request(
        &mut self,
        ids: Vec<Uuid>,
        busy: &[(Uuid, CloseFacts)],
        cx: &mut Context<Self>,
    ) {
        let message = busy
            .iter()
            .map(|&(iid, facts)| {
                let inst = self.workspace.instance(iid).unwrap();
                if facts.session_may_outlive
                    && matches!(
                        facts.status,
                        AgentState::Exited | AgentState::NotRunning | AgentState::Failed
                    )
                {
                    return tf(
                        "{name}'s tmux session may still be running.",
                        &[("name", inst.display_name())],
                    );
                }
                if let Some(work) = self.terminal_view(iid).and_then(|view| {
                    let view = view.read(cx);
                    let runtime = view.runtime_snapshot();
                    view.background_work()
                        .filter(|_| listed_work_is_why_busy(runtime.status, runtime.reason))
                }) {
                    return tf(
                        "{name} is still running {work}.",
                        &[
                            ("name", inst.display_name()),
                            ("work", &super::background_label(work)),
                        ],
                    );
                }
                let state = match facts.status {
                    AgentState::Working => t("working"),
                    AgentState::Idle | AgentState::Done => {
                        return tf(
                            "Muxel cannot confirm that {name} is idle.",
                            &[("name", inst.display_name())],
                        );
                    }
                    AgentState::Blocked => t("waiting for input"),
                    AgentState::Exited => t("exited"),
                    AgentState::Starting => t("starting"),
                    AgentState::NotRunning => t("not running"),
                    AgentState::Failed => t("unable to start"),
                };
                tf(
                    "{name} is {status}.",
                    &[("name", inst.display_name()), ("status", state.as_ref())],
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let label = if ids.len() > 1 {
            t("Close all")
        } else {
            t("Close")
        };
        self.request_confirm(
            t("Close terminals?"),
            message,
            label,
            ConfirmAction::CloseBatch(ids),
            cx,
        );
    }

    /// Only the dialog's Close and Close only idle buttons enter here.
    pub(super) fn accept_close_request(
        &mut self,
        ids: Vec<Uuid>,
        idle_only: bool,
        cx: &mut Context<Self>,
    ) {
        let admission = if idle_only {
            CloseAdmission::IdleOnly
        } else {
            CloseAdmission::Confirmed
        };
        self.admit_close_request(ids, admission, cx);
    }

    fn admit_close_request(
        &mut self,
        ids: Vec<Uuid>,
        admission: CloseAdmission,
        cx: &mut Context<Self>,
    ) {
        let shell_check = ShellCloseCheck::default();
        self.admit_close_with_facts(ids, admission, cx, |app, iid, cx| {
            app.close_facts_in(iid, cx, &shell_check)
        });
    }

    pub(super) fn admit_close_with_facts(
        &mut self,
        ids: Vec<Uuid>,
        admission: CloseAdmission,
        cx: &mut Context<Self>,
        mut read: impl FnMut(&Self, Uuid, &App) -> CloseFacts,
    ) {
        // Decide every pane first. Closing one can finish its worktree, and a file
        // answer has to know by then whether this close takes all its panes.
        let ask_busy =
            admission == CloseAdmission::IdleOnly || self.settings.confirm_close_terminal;
        let mut steps = Vec::new();
        let mut busy = Vec::new();
        for &iid in &ids {
            let Some(inst) = self.workspace.instance(iid) else {
                continue;
            };
            if self.is_closing(iid) {
                continue;
            }
            let step = if inst.kind != InstanceKind::Terminal {
                if self
                    .close_editor(iid)
                    .is_some_and(|editor| editor.read(cx).is_dirty(cx))
                {
                    AcceptedClose::Stays
                } else {
                    AcceptedClose::Now
                }
            } else {
                let facts = read(self, iid, cx);
                match decide(facts, ask_busy) {
                    CloseDecision::Immediate => AcceptedClose::Now,
                    CloseDecision::Hold { forced } => AcceptedClose::Hold { forced, facts },
                    CloseDecision::Ask if admission == CloseAdmission::Confirmed => {
                        AcceptedClose::Hold {
                            forced: true,
                            facts,
                        }
                    }
                    CloseDecision::Ask => {
                        busy.push((iid, facts));
                        AcceptedClose::Stays
                    }
                }
            };
            steps.push((iid, step));
        }
        if admission == CloseAdmission::Requested && !busy.is_empty() {
            self.ask_close_request(ids, &busy, cx);
            return;
        }
        self.settle_worktree_answers(&steps);
        let mut holds = Vec::new();
        for (iid, step) in steps {
            match step {
                AcceptedClose::Now => self.close_instance_inner(iid, "close", cx),
                AcceptedClose::Hold { forced, facts } => holds.push((iid, forced, facts)),
                AcceptedClose::Stays => {}
            }
        }
        self.hold_closes_with_facts(holds, None, cx);
    }

    /// A file answer covers a close only if that close takes every pane it counted.
    /// Otherwise it ends here, and the worktree asks again when its last pane goes.
    fn settle_worktree_answers(&mut self, steps: &[(Uuid, AcceptedClose)]) {
        let mut ended = Vec::new();
        for (&project, answers) in &mut self.deferred_worktree_dispose {
            for (&wid, answer) in answers.iter_mut().filter(|(_, answer)| !answer.accepted) {
                // A captured pane removed since the answer without a local close
                // (a peer closed it through the shared layout) left first. The
                // panes still open can't cover what it wrote.
                if answer
                    .choice
                    .close_after
                    .iter()
                    .any(|&iid| self.workspace.instance(iid).is_none())
                {
                    ended.push((project, wid));
                    continue;
                }
                let open: Vec<_> = answer
                    .choice
                    .close_after
                    .iter()
                    .copied()
                    .filter(|&iid| {
                        self.workspace.instance(iid).is_some() && !self.closing.contains_key(&iid)
                    })
                    .collect();
                // Another request's answer. Its own close decides it.
                if !open
                    .iter()
                    .any(|iid| steps.iter().any(|(step, _)| step == iid))
                {
                    continue;
                }
                let takes_all = open.iter().all(|iid| {
                    steps
                        .iter()
                        .any(|(step, close)| step == iid && *close != AcceptedClose::Stays)
                });
                if takes_all {
                    answer.accepted = true;
                } else {
                    ended.push((project, wid));
                }
            }
        }
        for (project, wid) in ended {
            self.take_deferred_worktree_dispose(project, wid);
            muxel_store::append_event_log(&format!(
                "close: dropped the file answer for worktree [{wid}]; this close doesn't take every pane it counted"
            ));
        }
    }

    #[cfg(test)]
    pub(super) fn hold_closes(
        &mut self,
        ids: Vec<(Uuid, bool)>,
        caller: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<Uuid> {
        let shell_check = ShellCloseCheck::default();
        let holds = ids
            .into_iter()
            .filter(|(iid, _)| !self.is_closing(*iid) && self.workspace.instance(*iid).is_some())
            .map(|(iid, forced)| (iid, forced, self.close_facts_in(iid, cx, &shell_check)))
            .collect();
        self.hold_closes_with_facts(holds, caller, cx)
    }

    fn hold_closes_with_facts(
        &mut self,
        ids: Vec<(Uuid, bool, CloseFacts)>,
        caller: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<Uuid> {
        let durable = self.workspace_with_closes_restored();
        let now = Instant::now();
        let wall_now = chrono::Local::now().timestamp_millis();
        let mut group = CloseGroup {
            id: Uuid::new_v4(),
            members: Vec::new(),
            deadline: now + CLOSE_GRACE,
            undo_until: wall_now + CLOSE_GRACE.as_millis() as i64,
            paused_countdown: None,
            needs_decision: false,
            checking: false,
            finalizing: false,
            undoing: false,
            sync_marks: None,
            layout_unread: false,
            layouts: HashMap::new(),
            hides: HashMap::new(),
            focus: self.active_instance,
            caller,
        };
        if self.restart_preparing {
            group.pause_countdown(now, wall_now);
        }
        for (iid, forced, facts) in ids {
            if self.is_closing(iid) {
                continue;
            }
            let Some(inst) = self.workspace.instance(iid) else {
                continue;
            };
            let pid = inst.project_id;
            // An attach in flight is not a restart: Undo attaches again.
            let launch = held_launch(
                self.terminal_restarts.contains(iid),
                self.terminal_launching
                    .get(&iid)
                    .map(|ticket| ticket.reason),
            );
            let restart_lease = self.terminal_restarts.lease(iid);
            group.layouts.entry(pid).or_insert_with(|| {
                durable
                    .project(pid)
                    .and_then(|project| project.layout.clone())
            });
            let hide = group.hides.entry(pid).or_insert_with(|| {
                let live = self
                    .workspace
                    .project(pid)
                    .and_then(|project| project.layout.clone());
                recoverable_layout::LiveHide {
                    before: live,
                    after: None,
                }
            });
            if let Some(popout) = self.popouts.get(&iid) {
                // Undo docks it where it would redock.
                Self::restore_popout_layout(&mut hide.before, iid, popout.redock);
                Self::restore_popout_layout(
                    group.layouts.get_mut(&pid).unwrap(),
                    iid,
                    popout.redock,
                );
            }
            // Publish inert membership before removing any layout/window ownership.
            self.closing.insert(
                iid,
                HeldClose {
                    group: group.id,
                    project: pid,
                    facts,
                    forced,
                    launch,
                    restart_lease,
                },
            );
            group.members.push(iid);
        }
        if group.members.is_empty() {
            return None;
        }
        let gid = group.id;
        let members = group.members.clone();
        self.close_groups.push(group);
        // They leave their layouts now, in this order.
        self.close_history.retain(|iid| !members.contains(iid));
        self.close_history.extend(&members);
        for iid in members {
            self.close_requests.remove(&iid);
            self.terminal_restarts.cancel(iid);
            self.terminal_launching.remove(&iid);
            self.bump_session_binding_generation(iid);
            self.clear_notifications_for(iid);
            self.readings.queue.retain(|&queued| queued != iid);
            self.stop_reading(iid, cx);
            if let Some(view) = self.terminal_view(iid) {
                view.read(cx).session().hold_input();
            }
            self.cancel_pending_control_startup(iid);
            self.release_maximize(&[iid]);
            if let Some(held) = self.closing.get(&iid)
                && let Some(project) = self.workspace.project_mut(held.project)
            {
                remove(&mut project.layout, iid);
            }
            if let Some(popout) = self.popouts.remove(&iid) {
                if let PaneView::Terminal(view) = popout.view {
                    self.terminals.insert(iid, view);
                }
                let handle = popout.window;
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
            if self.active_instance == Some(iid) {
                self.active_instance = self.workspace.active().and_then(Project::first_instance);
            }
        }
        if let Some(group) = self.close_groups.iter_mut().find(|group| group.id == gid) {
            for (pid, hide) in &mut group.hides {
                hide.after = self
                    .workspace
                    .project(*pid)
                    .and_then(|project| project.layout.clone());
            }
        }
        self.persist();
        cx.notify();
        Some(gid)
    }

    fn restore_popout_layout(layout: &mut Option<PaneNode>, iid: Uuid, anchor: RedockAnchor) {
        match anchor {
            RedockAnchor::Tab { sibling, index } if add_tab_at(layout, sibling, iid, index) => {}
            RedockAnchor::Split {
                anchor,
                dir,
                before,
            } if split_beside(layout, anchor, dir, iid, before) => {}
            _ => {
                if let Some(anchor) = layout.as_ref().and_then(PaneNode::first_instance) {
                    split_beside(layout, anchor, SplitDirection::Horizontal, iid, false);
                } else {
                    *layout = Some(PaneNode::leaf(iid));
                }
            }
        }
    }

    pub(super) fn workspace_with_closes_restored(&self) -> Workspace {
        let mut workspace = self.workspace.clone();
        for project in &mut workspace.projects {
            self.restore_held_layout(project.id, &mut project.layout);
        }
        workspace
    }

    /// Put every held pane of project `pid` back into `layout`, where the
    /// durable document keeps it until its close is final. Newest close first,
    /// so each undoes onto the layout its own hide left.
    fn restore_held_layout(&self, pid: Uuid, layout: &mut Option<PaneNode>) {
        for group in self.close_groups.iter().rev() {
            let Some(original) = group.layouts.get(&pid) else {
                continue;
            };
            let ids: HashSet<_> = group
                .members
                .iter()
                .filter(|iid| {
                    self.closing.contains_key(iid) && self.workspace.instance(**iid).is_some()
                })
                .copied()
                .collect();
            recoverable_layout::restore_hidden(
                layout,
                group.hides.get(&pid),
                original,
                &ids,
                &self.close_history,
            );
        }
    }

    /// Forget the closes no held snapshot holds any more. Their order can't
    /// change a restore.
    fn prune_close_history(&mut self) {
        let held: HashSet<_> = self
            .close_groups
            .iter()
            .flat_map(|group| group.layouts.values())
            .flatten()
            .flat_map(PaneNode::collect_instances)
            .collect();
        self.close_history.retain(|iid| held.contains(iid));
    }

    /// The project as the saved and shared documents hold it: a held pane is
    /// still in its place until its close is final, so nothing a peer sees
    /// changes while it can be undone.
    pub(super) fn durable_project(&self, pid: Uuid) -> Option<Cow<'_, Project>> {
        let project = self.workspace.project(pid)?;
        if !self.project_has_closes(pid) {
            return Some(Cow::Borrowed(project));
        }
        let mut project = project.clone();
        self.restore_held_layout(pid, &mut project.layout);
        Some(Cow::Owned(project))
    }

    /// The layout document layout sync compares and pushes for `pid`.
    pub(super) fn sync_capture(&self, pid: Uuid, now: u64) -> Option<RemoteLayout> {
        let project = self.durable_project(pid)?;
        Some(RemoteLayout::capture(&project, &self.workspace, now))
    }

    fn held_in_project(&self, pid: Uuid) -> Vec<Uuid> {
        self.close_groups
            .iter()
            .flat_map(|group| &group.members)
            .copied()
            .filter(|iid| {
                self.closing
                    .get(iid)
                    .is_some_and(|held| held.project == pid)
            })
            .collect()
    }

    /// Before a peer layout is adopted over project `pid`: show its held panes
    /// in the layout, still held, so the adoption treats them as the panes the
    /// shared document lists. [`Self::rehide_held_panes`] hides them again.
    pub(super) fn show_held_panes(&mut self, pid: Uuid) {
        let Some(layout) = self
            .durable_project(pid)
            .map(|project| project.layout.clone())
        else {
            return;
        };
        if let Some(project) = self.workspace.project_mut(pid) {
            project.layout = layout;
        }
    }

    /// After an adoption: hide the held panes the adopted layout still lists,
    /// and make it their place to come back to. A held pane it dropped was
    /// closed by the peer, and the adoption already dropped it here too.
    pub(super) fn rehide_held_panes(&mut self, pid: Uuid) {
        let held = self.held_in_project(pid);
        if held.is_empty() {
            return;
        }
        let Some(project) = self.workspace.project_mut(pid) else {
            return;
        };
        let durable = project.layout.clone();
        let mut gone = Vec::new();
        // Hide them close by close, oldest first, so each close's before and
        // after are the adopted layout's.
        for group in &mut self.close_groups {
            if let Some(original) = group.layouts.get_mut(&pid) {
                *original = durable.clone();
            }
            let members: Vec<_> = group
                .members
                .iter()
                .copied()
                .filter(|iid| held.contains(iid))
                .collect();
            let before = project.layout.clone();
            gone.extend(rehide_held(&mut project.layout, &members));
            if let Some(hide) = group.hides.get_mut(&pid) {
                hide.before = before;
                hide.after = project.layout.clone();
            }
        }
        self.prune_close_history();
        for iid in gone {
            muxel_store::append_event_log(&format!("close: a peer closed held pane [{iid}]"));
            self.forget_close(iid);
        }
        if self.active_instance.is_some_and(|iid| self.is_closing(iid)) {
            self.active_instance = self.workspace.active().and_then(Project::first_instance);
        }
    }

    pub(super) fn undo_close(&mut self, gid: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_main_window(window) {
            if let Some(main) = self.main_window {
                let weak = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = main.update(cx, |_, window, cx| {
                        if let Some(app) = weak.upgrade() {
                            app.update(cx, |app, cx| app.undo_close(gid, window, cx));
                        }
                    });
                });
            }
            return;
        }
        let Some(index) = self.close_groups.iter().position(|group| group.id == gid) else {
            return;
        };
        if self.close_groups[index].undoing {
            return;
        }
        let leases: Vec<_> = self.close_groups[index]
            .members
            .iter()
            .filter_map(|iid| {
                self.closing
                    .get(iid)?
                    .restart_lease
                    .clone()
                    .filter(RestartLease::is_in_flight)
            })
            .collect();
        if !leases.is_empty() {
            self.close_groups[index].undoing = true;
            cx.spawn_in(window, async move |this, cx| {
                while leases.iter().any(RestartLease::is_in_flight) {
                    if !this
                        .read_with(cx, |app, _| {
                            app.close_groups
                                .iter()
                                .any(|group| group.id == gid && group.undoing)
                        })
                        .unwrap_or(false)
                    {
                        return;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                }
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(group) = app
                        .close_groups
                        .iter_mut()
                        .find(|group| group.id == gid && group.undoing)
                    {
                        group.undoing = false;
                        app.undo_close(gid, window, cx);
                    }
                });
            })
            .detach();
            cx.notify();
            return;
        }
        let (focus, restored) = self.release_close_group(index, cx);
        self.show_close_list = false;
        if let Some(iid) = focus {
            if let Some(inst) = self.workspace.instance(iid) {
                self.workspace.active_project = Some(inst.project_id);
            }
            self.focus_instance(iid, window, cx);
        }
        for (iid, held) in restored {
            let view = match self.terminal_view(iid) {
                Some(view) if !view.read(cx).exited() => HeldView::Running,
                Some(_) => HeldView::Ended,
                None if self.failed_launches.contains_key(&iid) => HeldView::Ended,
                None => HeldView::Missing,
            };
            match undo_launch(held.launch, view) {
                UndoLaunch::Resume => {}
                UndoLaunch::Launch(reason) => {
                    self.spawn_terminal_for(iid, reason, window, cx);
                    if focus == Some(iid) {
                        self.focus_instance(iid, window, cx);
                    }
                }
                UndoLaunch::Restart => self.restart_agent(iid, window, cx),
            }
        }
        self.persist();
        cx.notify();
    }

    /// End a group's hold: its panes go back where they were, take input again,
    /// and are no longer closing. Returns the pane to focus and what each held.
    fn release_close_group(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> (Option<Uuid>, Vec<(Uuid, HeldClose)>) {
        let group = self.close_groups.remove(index);
        let ids: HashSet<_> = group
            .members
            .iter()
            .filter(|iid| self.workspace.instance(**iid).is_some())
            .copied()
            .collect();
        let focus = group
            .focus
            .filter(|iid| ids.contains(iid))
            .or_else(|| group.members.iter().copied().find(|iid| ids.contains(iid)));
        for (&pid, original) in &group.layouts {
            if let Some(project) = self.workspace.project_mut(pid) {
                recoverable_layout::restore_hidden(
                    &mut project.layout,
                    group.hides.get(&pid),
                    original,
                    &ids,
                    &self.close_history,
                );
            }
        }
        // Back in their layouts, so no longer closed.
        self.close_history.retain(|iid| !ids.contains(iid));
        self.prune_close_history();
        let mut restored = Vec::new();
        for iid in group.members {
            if let Some(held) = self.closing.remove(&iid) {
                self.cancel_deferred_worktree_closes(&[iid]);
                // A pane brought back is no longer going away. A disposal
                // question that counted it must ask again before it acts.
                for pending in &mut self.pending_worktree_dispose {
                    pending.close_after.retain(|&member| member != iid);
                }
                if let Some(view) = self.terminal_view(iid) {
                    view.read(cx).session().resume_input();
                }
                if let Some(auto) = self.auto.get_mut(&iid) {
                    auto.rebaseline();
                }
                restored.push((iid, held));
            }
        }
        if self.close_groups.is_empty() {
            self.show_close_list = false;
        }
        (focus, restored)
    }

    pub(super) fn undo_latest_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(group) = self.close_groups.last() {
            self.undo_close(group.id, window, cx);
        }
    }

    pub(super) fn expire_closes(&mut self, now: Instant, cx: &mut Context<Self>) {
        let due: Vec<_> = self
            .close_groups
            .iter()
            .filter(|g| {
                !g.needs_decision
                    && !g.checking
                    && !g.undoing
                    && (g.finalizing || (g.paused_countdown.is_none() && now >= g.deadline))
            })
            .map(|g| g.id)
            .collect();
        for gid in due {
            match self.close_layout_sync(gid, now) {
                ExpiredCloseSync::Finish => {}
                ExpiredCloseSync::Wait => continue,
                ExpiredCloseSync::Ask => {
                    self.ask_close_without_layout(gid);
                    continue;
                }
            }
            if self
                .close_groups
                .iter()
                .any(|g| g.id == gid && g.finalizing)
            {
                self.finish_close_group(gid, cx);
                continue;
            }
            // A confirmed close is final at its deadline. It must not wait for
            // unrelated quiet members' remote client-count probes.
            let forced: Vec<_> = self
                .close_groups
                .iter()
                .find(|g| g.id == gid)
                .into_iter()
                .flat_map(|g| &g.members)
                .copied()
                .filter(|iid| self.closing.get(iid).is_some_and(|held| held.forced))
                .collect();
            for iid in forced {
                self.close_instance_inner(iid, "close (confirmed countdown)", cx);
            }
            let jobs: Vec<_> = self
                .close_groups
                .iter()
                .find(|g| g.id == gid)
                .into_iter()
                .flat_map(|g| g.members.iter())
                .filter_map(|&iid| {
                    self.closing.get(&iid).filter(|held| !held.forced)?;
                    let (loc, target) = self.close_tmux_site(iid)?;
                    let inst = self.workspace.instance(iid)?;
                    if self.control_state(inst, cx) == Some(AgentState::Exited)
                        && !self.close_session_may_outlive(inst)
                    {
                        return None;
                    }
                    Some((iid, loc, target))
                })
                .collect();
            let Some(group) = self.close_groups.iter().find(|group| group.id == gid) else {
                continue;
            };
            let shells: Vec<_> = group
                .members
                .iter()
                .filter_map(|&iid| {
                    let inst = self.workspace.instance(iid)?;
                    if muxel_core::is_known_agent_program(inst.program.as_deref()) {
                        return None;
                    }
                    let view = self.terminal_view(iid)?.read(cx);
                    let session = view.session();
                    (!view.exited() && session.needs_expiry_snapshot()).then(|| session.clone())
                })
                .collect();
            if jobs.is_empty() && shells.is_empty() {
                self.finish_close_expiry(gid, &ShellCloseCheck::at_expiry(&[]), cx);
                continue;
            }
            if let Some(group) = self.close_groups.iter_mut().find(|g| g.id == gid) {
                group.checking = true;
            }
            cx.spawn(async move |this, cx| {
                let executor = cx.background_executor().clone();
                let counts = close_probes::collect(
                    executor.clone(),
                    jobs,
                    |(iid, loc, target)| async move {
                        let count = integrations::attached_tmux_clients(&loc, &target).ok();
                        (iid, ClientCount { target, count })
                    },
                )
                .await;
                let shell_check = if shells.is_empty() {
                    ShellCloseCheck::at_expiry(&[])
                } else {
                    close_probes::collect(executor, vec![shells], |shells| async move {
                        ShellCloseCheck::at_expiry(&shells)
                    })
                    .await
                    .pop()
                    .unwrap_or_else(|| ShellCloseCheck::at_expiry(&[]))
                };
                let _ = this.update(cx, |this, cx| {
                    if !this.close_groups.iter().any(|g| {
                        g.id == gid
                            && g.checking
                            && !g.undoing
                            && !g.finalizing
                            && !g.needs_decision
                    }) {
                        return;
                    }
                    this.close_client_counts.extend(counts);
                    this.finish_close_expiry(gid, &shell_check, cx);
                });
            })
            .detach();
        }
        if !self.close_groups.is_empty() {
            cx.notify();
        }
    }

    /// Where an expired group stands on the layout-shared projects it
    /// touches. The first call marks where their reads must begin and asks for
    /// a poll now.
    fn close_layout_sync(&mut self, gid: Uuid, now: Instant) -> ExpiredCloseSync {
        let Some(group) = self.close_groups.iter().find(|g| g.id == gid) else {
            return ExpiredCloseSync::Wait;
        };
        if group.sync_marks.is_none() {
            let mut projects: Vec<Uuid> = group
                .members
                .iter()
                .filter_map(|iid| self.closing.get(iid).map(|held| held.project))
                .filter(|&pid| self.project_syncs_layout(pid))
                .collect();
            projects.sort_unstable();
            projects.dedup();
            let marks: Vec<_> = projects
                .into_iter()
                .map(|pid| {
                    let reads = self.layout_reads.get(&pid).copied().unwrap_or_default();
                    (pid, reads.mark())
                })
                .collect();
            self.close_layout_poll |= !marks.is_empty();
            if let Some(group) = self.close_groups.iter_mut().find(|g| g.id == gid) {
                group.sync_marks = Some((now, marks));
            }
        }
        let Some((since, marks)) = self
            .close_groups
            .iter()
            .find(|g| g.id == gid)
            .and_then(|g| g.sync_marks.as_ref())
        else {
            return ExpiredCloseSync::Wait;
        };
        // A project gone or no longer shared has nothing to overwrite. Reads
        // begin only for a connected project with a place to read.
        expired_close_sync(
            marks
                .iter()
                .filter(|(pid, _)| self.project_syncs_layout(*pid))
                .map(|&(pid, mark)| LayoutWait {
                    mark,
                    reads: self.layout_reads.get(&pid).copied().unwrap_or_default(),
                    readable: self.remote_synced.contains(&pid) && self.repo_loc(pid).is_some(),
                }),
            now.saturating_duration_since(*since),
        )
    }

    /// The shared layout can't be read to finish this close on top of it, so
    /// Close (which pushes regardless) or Keep is the user's call.
    fn ask_close_without_layout(&mut self, gid: Uuid) {
        let Some(group) = self.close_groups.iter_mut().find(|g| g.id == gid) else {
            return;
        };
        group.needs_decision = true;
        group.layout_unread = true;
        let members = group.members.clone();
        for iid in members {
            muxel_store::append_event_log(&format!(
                "close: couldn't read the shared layout to finish closing [{iid}]"
            ));
        }
    }

    fn finish_close_expiry(
        &mut self,
        gid: Uuid,
        shell_check: &ShellCloseCheck,
        cx: &mut Context<Self>,
    ) {
        self.finish_close_expiry_with_facts(gid, cx, |app, iid, cx| {
            app.close_facts_in(iid, cx, shell_check)
        });
    }

    pub(super) fn finish_close_expiry_with_facts(
        &mut self,
        gid: Uuid,
        cx: &mut Context<Self>,
        mut read: impl FnMut(&Self, Uuid, &App) -> CloseFacts,
    ) {
        let Some(group) = self.close_groups.iter().find(|g| g.id == gid) else {
            return;
        };
        if group.undoing {
            return;
        }
        // Closing a member prunes this list and saves the workspace. That save
        // can outlast another member's snapshot or overlap a new shell mark.
        for iid in group.members.clone() {
            let Some(held) = self.closing.get(&iid).filter(|held| held.group == gid) else {
                continue;
            };
            if self.workspace.instance(iid).is_some() {
                let now = read(self, iid, cx);
                if !exit_proves_closed(now) && !may_finalize(held.facts, now, held.forced) {
                    continue;
                }
            }
            self.close_instance_inner(iid, "close (countdown)", cx);
        }
        if let Some(group) = self.close_groups.iter_mut().find(|g| g.id == gid) {
            group.needs_decision = true;
            group.checking = false;
        }
        cx.notify();
    }

    pub(super) fn finalize_close_group(&mut self, gid: Uuid, cx: &mut Context<Self>) {
        let Some(group) = self.close_groups.iter_mut().find(|group| group.id == gid) else {
            return;
        };
        // A prior expiry read may predate suspend. A new explicit decision
        // requires a read begun after the click. A labelled override for an
        // unreadable layout remains an explicit choice to proceed without it.
        if !group.layout_unread {
            group.sync_marks = None;
            group.needs_decision = false;
            group.checking = false;
            group.finalizing = true;
            match self.close_layout_sync(gid, Instant::now()) {
                ExpiredCloseSync::Wait => {
                    cx.notify();
                    return;
                }
                ExpiredCloseSync::Ask => {
                    self.ask_close_without_layout(gid);
                    cx.notify();
                    return;
                }
                ExpiredCloseSync::Finish => {}
            }
        }
        self.finish_close_group(gid, cx);
    }

    fn finish_close_group(&mut self, gid: Uuid, cx: &mut Context<Self>) {
        let Some(index) = self.close_groups.iter().position(|group| group.id == gid) else {
            return;
        };
        let members = self.close_groups[index].members.clone();
        for iid in members {
            self.close_instance_inner(iid, "close (countdown)", cx);
        }
        if self.close_groups.is_empty() {
            self.show_close_list = false;
        }
        self.persist();
        cx.notify();
    }

    /// Leaving the workspace: finish unshared running countdowns, and keep the
    /// panes of a group still being checked, waiting for Close / Keep, or being
    /// restored. A kept pane is back in its layout, so the save reopens it.
    pub(super) fn finalize_all_closes(&mut self, cx: &mut Context<Self>) -> bool {
        let had_closes = !self.close_groups.is_empty();
        let was_preserving = self.preserve_close_worktrees;
        self.preserve_close_worktrees = true;
        let groups: Vec<_> = self
            .close_groups
            .iter()
            .map(|group| (group.id, departure_finalizes(group.stage())))
            .collect();
        for (gid, finalize) in groups {
            // Leaving cannot wait on a window's polling loop. If no fresh read
            // is available, restore the panes and save them for the next visit.
            if let Some(group) = self.close_groups.iter_mut().find(|g| g.id == gid) {
                group.sync_marks = None;
            }
            let finalize =
                finalize && self.close_layout_sync(gid, Instant::now()) == ExpiredCloseSync::Finish;
            if finalize {
                self.finish_close_group(gid, cx);
            } else if let Some(index) = self.close_groups.iter().position(|g| g.id == gid) {
                for (iid, _) in self.release_close_group(index, cx).1 {
                    if let Some(inst) = self.workspace.instance(iid) {
                        muxel_store::append_event_log(&format!(
                            "close: kept \"{}\" [{iid}], its close was not decided",
                            inst.display_name()
                        ));
                    }
                }
            }
        }
        self.preserve_close_worktrees = was_preserving;
        // Commit, Merge and Discard run only through a hold's own final close,
        // never on the way out. Files stay, and a pane-less worktree stays visible.
        let abandoned: std::collections::HashSet<Uuid> = self
            .deferred_worktree_dispose
            .drain()
            .flat_map(|(_, choices)| choices.into_keys())
            .collect();
        self.workspace
            .detach_unused_worktrees(|worktree| abandoned.contains(&worktree.id));
        had_closes
    }

    /// The first held pane of project `pid` whose close is not just counting
    /// down. Removing the project would kill it before anyone decided.
    pub(super) fn project_close_undecided(&self, pid: Uuid) -> Option<Uuid> {
        self.close_groups
            .iter()
            .filter(|group| !departure_finalizes(group.stage()))
            .flat_map(|group| &group.members)
            .copied()
            .find(|iid| {
                self.closing
                    .get(iid)
                    .is_some_and(|held| held.project == pid)
            })
    }

    pub(super) fn finalize_project_closes(&mut self, pid: Uuid, cx: &mut Context<Self>) {
        let members: Vec<_> = self
            .closing
            .iter()
            .filter(|(_, held)| held.project == pid)
            .map(|(&iid, _)| iid)
            .collect();
        for iid in members {
            self.close_instance_inner(iid, "close (project)", cx);
        }
    }

    pub(super) fn save_closes_for_quit(&mut self, cx: &mut Context<Self>) {
        self.interrupt_pending_input(cx);
        // Every way of quitting passes here, and none can be taken back from here.
        self.interrupt_workflows(None, cx);
        // Stopping the runs set the flags that have their commands killed within a
        // few milliseconds, which quitting can beat: kill what is still running now.
        // Leaving a workspace (the other caller of `interrupt_workflows`) does not
        // need it: the app goes on, and the flags are enough.
        crate::workflow_command::kill_all_running();
        self.finalize_all_closes(cx);
        // Save failures are reported, but must not make an explicit Quit a no-op.
        self.try_persist();
    }

    pub(super) fn quit_after_closes(&mut self, cx: &mut Context<Self>) {
        if !self.restart_committed {
            self.save_closes_for_quit(cx);
        }
        self.close_tmux_kills.retain(|task| !task.is_ready());
        if self.close_tmux_kills.is_empty() && !self.pending_inputs.writing_replies() {
            cx.quit();
        } else {
            self.begin_close_departure(CloseDeparture::Quit, cx);
        }
    }

    pub(super) fn begin_close_departure(&mut self, action: CloseDeparture, cx: &mut Context<Self>) {
        if !matches!(self.close_departure, Some(CloseDeparture::Quit)) {
            self.close_departure = Some(action);
        }
        if self.close_departure_task.is_some() {
            return;
        }
        self.close_departure_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(ready) = this.update(cx, |app, _| {
                    app.close_tmux_kills.retain(|task| !task.is_ready());
                    if !app.close_tmux_kills.is_empty()
                        || (matches!(app.close_departure, Some(CloseDeparture::Quit))
                            && app.pending_inputs.writing_replies())
                    {
                        return None;
                    }
                    if let Some(task) = app.close_departure_task.take() {
                        task.detach();
                    }
                    Some(app.close_departure.take())
                }) else {
                    return;
                };
                if let Some(action) = ready {
                    match action {
                        Some(CloseDeparture::Quit) => {
                            let _ = this.update(cx, |app, cx| app.quit_after_closes(cx));
                        }
                        Some(CloseDeparture::Workspace(id)) => {
                            Self::in_project_or_main(&this, None, cx, |app, window, cx| {
                                app.enter_workspace(id, window, cx)
                            });
                        }
                        None => {}
                    }
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
            }
        }));
        cx.notify();
    }

    pub(super) fn cancel_close_departure(&mut self) {
        if matches!(self.close_departure, Some(CloseDeparture::Workspace(_))) {
            self.close_departure = None;
        }
    }

    pub(super) fn close_editor(&self, iid: Uuid) -> Option<&Entity<EditorView>> {
        self.editors
            .get(&iid)
            .or_else(|| match &self.popouts.get(&iid)?.view {
                PaneView::Editor(editor) => Some(editor),
                _ => None,
            })
    }

    pub(super) fn forget_close(&mut self, iid: Uuid) {
        self.close_requests.remove(&iid);
        self.close_client_counts.remove(&iid);
        if self.closing.remove(&iid).is_some() {
            self.close_persist_pending = true;
        }
        for group in &mut self.close_groups {
            group.members.retain(|&member| member != iid);
        }
        self.close_groups.retain(|group| !group.members.is_empty());
        // Going final keeps the place it took when held. A pane closed at once
        // leaves now, after every close held so far.
        if !self.close_history.contains(&iid) {
            self.close_history.push(iid);
        }
        self.prune_close_history();
        if self.close_groups.is_empty() {
            self.show_close_list = false;
        }
    }

    /// Ask about files before planning the terminal's busy check and Undo hold.
    /// Returns the ids to plan here, or `None` once a disposal question owns them.
    pub(super) fn preflight_close_worktrees(
        &mut self,
        ids: Vec<Uuid>,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Uuid>> {
        // A pane opened in a worktree after its question was shown is not part
        // of that answer. It gets its own prompt and countdown instead.
        let uncaptured: HashSet<_> = ids
            .iter()
            .copied()
            .filter(|&iid| {
                self.workspace
                    .instance(iid)
                    .and_then(|instance| instance.worktree_id)
                    .is_some_and(|wid| {
                        self.pending_worktree_dispose
                            .iter()
                            .any(|d| d.wid == wid && !d.close_after.contains(&iid))
                    })
            })
            .collect();
        // Repeating a close the question already covers joins it, and the rest
        // of that request waits for the answer, as it did the first time.
        if let Some(pending) = self
            .pending_worktree_dispose
            .iter_mut()
            .find(|d| ids.iter().any(|iid| d.close_after.contains(iid)))
        {
            for &iid in &ids {
                if !uncaptured.contains(&iid)
                    && !pending.close_after.contains(&iid)
                    && !pending.close_rest.contains(&iid)
                {
                    pending.close_rest.push(iid);
                }
            }
            cx.notify();
            let now: Vec<_> = ids
                .into_iter()
                .filter(|iid| uncaptured.contains(iid))
                .collect();
            return (!now.is_empty()).then_some(now);
        }
        let selected: HashSet<_> = ids.iter().copied().collect();
        let worktrees: Vec<_> = ids
            .iter()
            .filter(|iid| !uncaptured.contains(iid))
            .filter_map(|iid| self.workspace.instance(*iid)?.worktree_id)
            .collect();
        for wid in worktrees {
            let members = self.workspace.instances_using(wid);
            let member_ids: HashSet<_> = members.iter().copied().collect();
            if !members
                .iter()
                .all(|iid| selected.contains(iid) || self.is_closing(*iid))
            {
                continue;
            }
            let Some(worktree) = self.workspace.worktree(wid) else {
                continue;
            };
            if self
                .deferred_worktree_dispose
                .get(&worktree.project_id)
                .is_some_and(|choices| choices.contains_key(&wid))
            {
                continue;
            }
            let root = self
                .workspace
                .project(worktree.project_id)
                .map(|project| project.root_path.clone())
                .unwrap_or_default();
            let path = worktree.path.clone();
            let changed = integrations::worktree_change_count(&path);
            let unmerged = integrations::repo_head(&root).map_or(0, |base| {
                integrations::worktree_unmerged_count(&path, &base)
            });
            if changed == 0 && unmerged == 0 {
                // There is no disposal question to authorize killing a busy
                // terminal. Use the usual confirmation and recoverable hold.
                continue;
            }
            self.pending_worktree_dispose.push_back(WorktreeDispose {
                project_id: worktree.project_id,
                wid,
                name: worktree.name.clone(),
                color: worktree.color,
                path,
                branch: worktree.branch.clone(),
                changed,
                unmerged,
                base_label: integrations::repo_current_branch(&integrations::RepoLoc::Local(
                    root.clone(),
                ))
                .unwrap_or_else(|| "base".into()),
                root,
                close_rest: ids
                    .iter()
                    .copied()
                    .filter(|iid| !member_ids.contains(iid))
                    .collect(),
                close_after: members,
            });
            if let Some(main) = self.main_window {
                let _ = main.update(cx, |_, window, _| window.activate_window());
            }
            cx.notify();
            return None;
        }
        Some(ids)
    }

    /// A pane opened after the question was shown was never part of its answer.
    /// Re-plan the captured selection rather than touching that pane's worktree.
    pub(super) fn take_worktree_dispose(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<WorktreeDispose> {
        let choice = self.pending_worktree_dispose.pop_front()?;
        let captured: HashSet<_> = choice.close_after.iter().copied().collect();
        if self
            .workspace
            .instances_using(choice.wid)
            .iter()
            .any(|iid| !captured.contains(iid))
        {
            self.continue_close_request(
                choice
                    .close_after
                    .into_iter()
                    .chain(choice.close_rest)
                    .collect(),
                cx,
            );
            cx.notify();
            return None;
        }
        Some(choice)
    }

    pub(super) fn save_editor_before_close(
        &mut self,
        iid: Uuid,
        rest: Vec<Uuid>,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.close_editor(iid).cloned() else {
            return;
        };
        let Some(path) = editor.read(cx).path().map(Path::to_path_buf) else {
            let dir = self
                .workspace
                .instance(iid)
                .and_then(|inst| self.workspace.project(inst.project_id))
                .map(|project| project.root_path.clone())
                .unwrap_or_default();
            let Some(picked) = self.file_dialog(|| cx.prompt_for_new_path(&dir, None)) else {
                return;
            };
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(path))) = picked.await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this
                        .close_editor(iid)
                        .is_some_and(|current| current == &editor)
                    {
                        // The dialog picked a path on this machine. Write it
                        // here, as Save As does, even in a remote project.
                        this.save_close_editor_path(iid, rest, path, false, cx);
                    }
                });
            })
            .detach();
            return;
        };
        self.save_close_editor_path(iid, rest, path, true, cx);
    }

    /// `in_project`: `path` is the editor's own, in the project (over SSH for
    /// a remote one). Otherwise it is a local path picked in a save dialog.
    fn save_close_editor_path(
        &mut self,
        iid: Uuid,
        rest: Vec<Uuid>,
        path: PathBuf,
        in_project: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.close_editor(iid).cloned() else {
            return;
        };
        let text = editor.read(cx).text(cx);
        let was_untitled = editor.read(cx).path().is_none();
        let expected = text.clone();
        let saved_path = path.clone();
        let loc = self
            .workspace
            .instance(iid)
            .filter(|_| in_project)
            .and_then(|inst| self.repo_loc(inst.project_id));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match loc {
                        Some(loc @ integrations::RepoLoc::Remote(_)) => {
                            integrations::write_remote_file(&loc, &path.to_string_lossy(), &text)
                        }
                        _ => std::fs::write(path, text).map_err(anyhow::Error::from),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .close_editor(iid)
                    .is_none_or(|current| current != &editor)
                {
                    return;
                }
                match result {
                    Ok(()) if editor.read(cx).text(cx) == expected => {
                        editor.update(cx, |editor, cx| {
                            if was_untitled {
                                editor.set_path(saved_path.clone(), cx);
                            } else {
                                editor.mark_saved(cx);
                            }
                        });
                        if let Some(inst) = this.workspace.instance_mut(iid) {
                            if was_untitled {
                                inst.title = saved_path
                                    .file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| t("Untitled").to_string());
                            }
                            inst.editor_path = Some(saved_path);
                        }
                        this.persist();
                        this.continue_close_request(rest, cx);
                    }
                    Ok(()) => this.add_event(
                        NotifKind::Error,
                        t("Editor changed while saving"),
                        t("The pane stays open with your newer changes."),
                    ),
                    Err(error) => {
                        this.add_event(NotifKind::Error, t("Save failed"), error.to_string())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{CloseGroup, close_state, listed_work_is_why_busy, reason_close_evidence};
    use muxel_core::control::AgentState;
    use muxel_core::recoverable_close::{
        CloseDecision, CloseFacts, CloseStage, decide, departure_finalizes,
    };
    use muxel_terminal::{AgentStatus, ProgramStatusKind, TerminalStatusReason};
    use std::collections::HashMap;
    use std::time::Instant;
    use uuid::Uuid;

    fn facts(status: AgentState, reason: TerminalStatusReason) -> CloseFacts {
        CloseFacts {
            status,
            evidence: reason_close_evidence(reason),
            attributable: true,
            awaiting_reply: false,
            another_tmux_client: false,
            session_may_outlive: true,
            launch_id: None,
            binding_rev: 0,
            input_rev: 0,
            completion_rev: 0,
            shell_marks: 0,
        }
    }

    /// A dev server past its hold reads done, and a close would still kill it.
    #[test]
    fn a_close_asks_while_anything_runs_beside_a_finished_turn() {
        let shell = muxel_core::control::BackgroundWork {
            shells: 1,
            ..Default::default()
        };
        let program = TerminalStatusReason::ProgramStatus(None);
        let ask = |state, background| {
            decide(facts(close_state(state, background), program), true) == CloseDecision::Ask
        };
        assert!(!ask(AgentState::Done, None), "a finished turn counts down");
        assert!(ask(AgentState::Done, Some(shell)));
        assert!(ask(AgentState::Idle, Some(shell)));
    }

    #[test]
    fn program_reports_are_quiet_only_when_idle_or_done() {
        let report = TerminalStatusReason::ProgramStatus(None);
        for status in [AgentState::Idle, AgentState::Done] {
            assert_eq!(
                decide(facts(status, report), true),
                CloseDecision::Hold { forced: false },
                "{status:?}"
            );
        }
        let blocked = TerminalStatusReason::ProgramStatus(Some(ProgramStatusKind::Question));
        for (status, reason) in [
            (AgentState::Working, report),
            (AgentState::Blocked, blocked),
        ] {
            assert_eq!(decide(facts(status, reason), true), CloseDecision::Ask);
        }
        // An error report shows Done, but it is no proof the program is idle.
        assert_eq!(
            decide(
                facts(AgentState::Done, TerminalStatusReason::ProgramStatusError),
                true
            ),
            CloseDecision::Ask
        );
    }

    #[test]
    fn a_close_waiting_on_the_shared_layout_is_an_undecided_check() {
        let mut group = CloseGroup {
            id: Uuid::new_v4(),
            members: Vec::new(),
            deadline: Instant::now(),
            undo_until: 0,
            paused_countdown: None,
            needs_decision: false,
            checking: false,
            finalizing: false,
            undoing: false,
            sync_marks: None,
            layout_unread: false,
            layouts: HashMap::new(),
            hides: HashMap::new(),
            focus: None,
            caller: None,
        };
        assert_eq!(group.stage(), CloseStage::CountingDown);
        assert!(!group.syncing());
        // Waiting for a read: departure and project removal must preserve it.
        group.sync_marks = Some((Instant::now(), vec![(Uuid::new_v4(), 3)]));
        assert!(group.syncing());
        assert_eq!(group.stage(), CloseStage::Checking);
        assert!(!departure_finalizes(group.stage()));
        // Once read, the check, decision and Undo keep their own stages.
        for (checking, needs_decision, undoing, stage) in [
            (true, false, false, CloseStage::Checking),
            (false, true, false, CloseStage::AwaitingDecision),
            (false, true, true, CloseStage::Undoing),
        ] {
            group.checking = checking;
            group.needs_decision = needs_decision;
            group.undoing = undoing;
            assert_eq!(group.stage(), stage);
            assert!(!group.syncing(), "{stage:?}");
            assert!(!departure_finalizes(stage), "{stage:?}");
        }
    }

    #[test]
    fn the_close_prompt_names_listed_work_only_when_it_makes_the_pane_busy() {
        use TerminalStatusReason::{BackgroundWork, BlockedMarker, ProviderScreen, ProviderTitle};
        for (status, reason, named) in [
            (AgentStatus::Done, ProviderTitle, true),
            (AgentStatus::Idle, ProviderTitle, true),
            (AgentStatus::Working, BackgroundWork, true),
            (AgentStatus::Working, ProviderScreen, false),
            (AgentStatus::Blocked, BlockedMarker, false),
        ] {
            assert_eq!(
                listed_work_is_why_busy(status, reason),
                named,
                "{status:?} by {reason:?}"
            );
        }
    }
}
