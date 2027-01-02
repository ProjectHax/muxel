//! Undo keeps a terminal's launch alive and reopens a page at its last address.

use super::*;
use muxel_core::control::AgentState;
use muxel_core::recoverable_close::{
    CloseClass, CloseDecision, CloseFacts, CloseReason, CloseStage, ExpiredCloseSync, HeldLaunch,
    HeldView, LayoutWait, UndoLaunch, close_class, close_reason, decide, departure_finalizes,
    exit_proves_closed, expired_close_sync, held_launch, may_finalize, rehide_held,
    session_may_outlive, undo_launch,
};
use muxel_terminal::ShellCloseCheck;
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
    /// Pages reopen from the saved address and have no launch to check.
    page: bool,
    pub facts: CloseFacts,
    pub forced: bool,
    from_control: bool,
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

pub(super) struct ClientCount {
    target: SessionTarget,
    count: Option<usize>,
}

/// What an accepted close does with one pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AcceptedClose {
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

    fn close_tmux_site(
        &self,
        iid: Uuid,
        cx: &App,
    ) -> Option<(integrations::RepoLoc, SessionTarget)> {
        let inst = self.workspace.instance(iid)?;
        if inst.kind != InstanceKind::Terminal
            || inst.literal_argv
            || !self.close_ends_session(iid, cx)
        {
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
    pub(super) fn close_session_may_outlive(&self, inst: &Instance, cx: &App) -> bool {
        if !self.close_ends_session(inst.id, cx) {
            return false;
        }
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

    #[cfg(test)]
    pub(super) fn close_facts(&self, iid: Uuid, cx: &App) -> CloseFacts {
        self.close_facts_in(iid, cx, &ShellCloseCheck::default())
    }

    /// A provider can report Ready with a draft or a question in place of
    /// the prompt. Read the box without consuming any pending send receipt.
    pub(super) fn close_input_refusal(
        &self,
        iid: Uuid,
        cx: &App,
    ) -> Option<(muxel_core::control::ErrorCode, Option<&'static str>)> {
        use muxel_core::control::{ErrorCode, PROMPT_HIDDEN, RECENT_INPUT, TYPED_TEXT};
        use muxel_core::pane_work::LaunchWork;
        use muxel_terminal::InputBox;

        let view = self.terminal_view(iid)?.read(cx);
        if view.exited() || view.session().launch_work() != LaunchWork::Agent {
            return None;
        }
        Some(match view.input_box() {
            Some(InputBox::Empty) => return None,
            Some(InputBox::Settling) => (ErrorCode::DraftPresent, Some(RECENT_INPUT)),
            Some(InputBox::Text(_)) => (ErrorCode::DraftPresent, Some(TYPED_TEXT)),
            None if view.runtime_snapshot().draft_latched => {
                (ErrorCode::DraftPresent, Some(TYPED_TEXT))
            }
            None => (ErrorCode::Blocked, Some(PROMPT_HIDDEN)),
        })
    }

    pub(super) fn close_facts_in(
        &self,
        iid: Uuid,
        cx: &App,
        shell_check: &ShellCloseCheck,
    ) -> CloseFacts {
        let inst = self.workspace.instance(iid);
        let view = self.terminal_view(iid).map(|view| view.read(cx));
        let work = self.close_work(inst, view, shell_check);
        let awaiting_reply = inst.is_some_and(|inst| {
            self.control_turns.get(&iid).is_some_and(|turn| {
                turn.awaiting_reply(
                    Some(work.status),
                    &inst.activity,
                    chrono::Local::now().timestamp_millis(),
                )
            })
        });
        let another_tmux_client = self.close_tmux_site(iid, cx).is_some_and(|(_, target)| {
            self.close_client_counts
                .get(&iid)
                .filter(|count| count.target == target)
                .and_then(|count| count.count)
                .is_none_or(|count| count > 1)
        });
        CloseFacts {
            status: work.status,
            evidence: work.evidence,
            attributable: work.attributable,
            awaiting_reply,
            another_tmux_client,
            session_may_outlive: inst.is_some_and(|inst| self.close_session_may_outlive(inst, cx)),
            launch_id: view.map(|view| view.session().id),
            binding_rev: view.map_or(0, |view| view.session().binding_revision()),
            input_rev: view.map_or(0, |view| view.session().input_rev()),
            completion_rev: view.map_or(0, TerminalView::launch_completion_revision),
            shell_marks: work.shell_marks,
            shell_child: work.shell_child,
        }
    }

    /// A close someone just asked for. It replaces any request these panes were
    /// part of, and a file answer given for that request no longer counts.
    pub(super) fn request_recoverable_close(&mut self, ids: Vec<Uuid>, cx: &mut Context<Self>) {
        self.outdate_unaccepted_worktree_answers(&ids);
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
        let Some(probe) = self.close_client_probe(&ids, cx) else {
            self.plan_close_request(ids, cx);
            return;
        };
        let token = Uuid::new_v4();
        for &iid in &ids {
            self.close_requests.insert(iid, token);
        }
        cx.notify();
        let (workspace, asker) = (self.current_workspace, self.asker());
        cx.spawn(async move |this, cx| {
            let counts = probe.await;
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
                this.on_behalf_of(asker, cx, |this, cx| this.plan_close_request(current, cx));
            });
        })
        .detach();
    }

    /// A fresh client count for each session this close would end. The caller
    /// checks that the workspace still owns the request before using the counts.
    pub(super) fn close_client_probe(
        &self,
        ids: &[Uuid],
        cx: &App,
    ) -> Option<impl std::future::Future<Output = Vec<(Uuid, ClientCount)>> + use<>> {
        let jobs: Vec<_> = ids
            .iter()
            .filter_map(|&id| {
                self.close_tmux_site(id, cx)
                    .map(|(loc, target)| (id, loc, target))
            })
            .collect();
        if jobs.is_empty() {
            return None;
        }
        Some(close_probes::collect(
            cx.background_executor().clone(),
            jobs,
            |(iid, loc, target)| async move {
                let count = integrations::attached_tmux_clients(&loc, &target).ok();
                (iid, ClientCount { target, count })
            },
        ))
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
        reasons: &[(Uuid, CloseReason)],
        cx: &mut Context<Self>,
    ) {
        let message = reasons
            .iter()
            .map(|&(iid, reason)| {
                let inst = self.workspace.instance(iid).unwrap();
                if reason == CloseReason::Background
                    && let Some(work) = self
                        .terminal_view(iid)
                        .and_then(|view| view.read(cx).background_work())
                {
                    return tf(
                        "{name} is still running {work}.",
                        &[
                            ("name", inst.display_name()),
                            ("work", &super::background_label(work)),
                        ],
                    );
                }
                tf(
                    "{name} · {reason}",
                    &[
                        ("name", inst.display_name()),
                        (
                            "reason",
                            super::recoverable_close_ui::close_reason_text(reason).as_ref(),
                        ),
                    ],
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
        let mut steps = Vec::new();
        let mut reasons = Vec::new();
        let mut needs_confirmation = false;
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
                if admission == CloseAdmission::Requested
                    && let Some(reason) = close_reason(facts)
                {
                    reasons.push((iid, reason));
                }
                match decide(facts, self.settings.confirm_close_terminal) {
                    _ if admission == CloseAdmission::IdleOnly
                        && close_class(facts) != CloseClass::Quiet =>
                    {
                        AcceptedClose::Stays
                    }
                    CloseDecision::Immediate => AcceptedClose::Now,
                    CloseDecision::Hold { forced } => AcceptedClose::Hold {
                        forced: forced || admission == CloseAdmission::Confirmed,
                        facts,
                    },
                    CloseDecision::Ask if admission == CloseAdmission::Confirmed => {
                        AcceptedClose::Hold {
                            forced: true,
                            facts,
                        }
                    }
                    CloseDecision::Ask => {
                        needs_confirmation = true;
                        AcceptedClose::Stays
                    }
                }
            };
            steps.push((iid, step));
        }
        if admission == CloseAdmission::Requested && needs_confirmation {
            self.ask_close_request(ids, &reasons, cx);
            return;
        }
        self.settle_worktree_answers(&steps);
        let going = steps.iter().filter(|(_, s)| *s != AcceptedClose::Stays);
        let going: Vec<_> = going.map(|(iid, _)| *iid).collect();
        let typing = self.windows_typing_in(&going);
        self.apply_close_steps(steps, None, cx);
        self.go_on_in_the_next_pane(typing);
    }

    /// This is a new close, so a file answer from a different close cannot
    /// authorize it. Nobody here chose to go on typing in the next pane.
    pub(super) fn accept_control_close(
        &mut self,
        steps: Vec<(Uuid, AcceptedClose)>,
        caller: String,
        cx: &mut Context<Self>,
    ) -> Vec<Uuid> {
        let ids: Vec<_> = steps.iter().map(|&(iid, _)| iid).collect();
        self.outdate_unaccepted_worktree_answers(&ids);
        for &iid in &ids {
            #[cfg(not(target_os = "linux"))]
            if let Some(page) = self.browser_view(iid) {
                page.read(cx).keep_other_page_focused(cx);
            }
            self.guard_popout_handoff(iid, cx);
        }
        self.apply_close_steps(steps, Some(caller), cx);
        ids
    }

    fn apply_close_steps(
        &mut self,
        steps: Vec<(Uuid, AcceptedClose)>,
        caller: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut holds = Vec::new();
        for (iid, step) in steps {
            match step {
                AcceptedClose::Now => self.close_instance_inner(iid, "close", cx),
                AcceptedClose::Hold { forced, facts } => holds.push((iid, forced, facts)),
                AcceptedClose::Stays => {}
            }
        }
        if !holds.is_empty() {
            self.hold_closes_with_facts(holds, caller, cx);
        }
    }

    /// A file answer covers a close only if that close takes every pane it counted.
    /// Otherwise it ends here, and the worktree asks again when its last pane goes.
    fn settle_worktree_answers(&mut self, steps: &[(Uuid, AcceptedClose)]) {
        let mut ended = Vec::new();
        for (&project, answers) in &mut self.deferred_worktree_dispose {
            for (&wid, answer) in answers.iter_mut().filter(|(_, answer)| !answer.accepted) {
                // A captured pane removed since the answer without a local close
                // (a peer closed it through the shared layout) left first. The
                // panes still open can't cover what it wrote, so the last one asks
                // again. Keep covers that too.
                if answer.needs_its_close()
                    && answer
                        .choice
                        .close_after
                        .iter()
                        .any(|&iid| self.workspace.instance(iid).is_none())
                {
                    answer.outdate();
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
                } else if !answer.outdated {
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
                    from_control: group.caller.is_some(),
                    project: pid,
                    page: inst.kind == InstanceKind::Browser,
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
            // A native webview belongs to its window. Capture the page even
            // when a redirect committed since the last sync, then drop the view.
            if let Some(page) = self.browser_view(iid) {
                #[cfg(not(target_os = "linux"))]
                let address = page.read(cx).current_url(cx);
                #[cfg(target_os = "linux")]
                let address = page.read(cx).url().to_owned();
                if let Some(inst) = self.workspace.instance_mut(iid) {
                    inst.browser_url = Some(address);
                }
                self.browsers.remove(&iid);
            }
            self.terminal_restarts.cancel(iid);
            self.terminal_launching.remove(&iid);
            self.bump_session_binding_generation(iid);
            self.clear_notifications_for(iid);
            self.readings.queue.retain(|&queued| queued != iid);
            self.stop_reading(iid, cx);
            // Undo brings the pane back, but not the search in it.
            if self.term_search.as_ref().is_some_and(|s| s.pane == iid) {
                self.end_term_search(cx);
            }
            if let Some(view) = self.terminal_view(iid) {
                view.read(cx).session().hold_input();
            }
            self.cancel_pending_control_startup(iid);
            self.release_maximize(&[iid]);
            let pid = self.closing.get(&iid).map(|held| held.project);
            let mut survivor = None;
            if let Some(project) = pid.and_then(|pid| self.workspace.project_mut(pid)) {
                let layout = project.layout.as_ref();
                survivor = layout.and_then(|l| l.surviving_active_after_remove(iid));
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
                self.active_instance = self.active_after_close(pid, survivor);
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
        self.project_panes_changed(cx);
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
        self.interrupt_worktree_answers(|answered| {
            answered.close_after.iter().any(|iid| gone.contains(iid))
        });
        for iid in gone {
            muxel_store::append_event_log(&format!("close: a peer closed held pane [{iid}]"));
            self.forget_close(iid);
        }
        let active = self.active_instance.and_then(|iid| self.closing.get(&iid));
        if let Some(pid) = active.map(|held| held.project) {
            self.active_instance = self.active_after_close(Some(pid), None);
        }
    }

    pub(super) fn undo_close(&mut self, gid: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.close_groups.iter().position(|group| group.id == gid) else {
            return;
        };
        // The pane goes back to the window showing its project, else to the main
        // window. A project shows in one window at a time.
        let pid = self
            .close_group_focus(&self.close_groups[index])
            .and_then(|iid| self.workspace.instance(iid))
            .map(|instance| instance.project_id);
        let owner = pid
            .and_then(|pid| self.project_window(pid))
            .or(self.main_window);
        if let Some(owner) = owner
            && owner.window_id() != window.window_handle().window_id()
        {
            let app = cx.weak_entity();
            cx.defer(move |cx| {
                Self::update_in_window(&app, owner, cx, |app, window, cx| {
                    app.undo_close(gid, window, cx);
                    window.activate_window();
                });
            });
            return;
        }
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
            let asker = self.asker();
            cx.spawn(async move |this, cx| {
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
                let waited = this.update(cx, |app, cx| {
                    let mut groups = app.close_groups.iter_mut();
                    let Some(group) = groups.find(|group| group.id == gid && group.undoing) else {
                        return false;
                    };
                    group.undoing = false;
                    cx.notify();
                    true
                });
                // The window that asked may have closed. The wait is over even
                // if no other one takes the pane, so Undo can be tried again.
                if waited.unwrap_or(false) {
                    Self::in_project_or_main(&this, pid, cx, |app, window, cx| {
                        app.on_behalf_of(asker, cx, |app, cx| app.undo_close(gid, window, cx));
                    });
                }
            })
            .detach();
            cx.notify();
            return;
        }
        let (focus, restored) = self.release_close_group(index, cx);
        self.show_close_list = false;
        // Recreate pages before focusing one. A batch can span project windows.
        for (iid, held) in &restored {
            if !held.page {
                continue;
            }
            let (iid, pid) = (*iid, held.project);
            if self
                .project_window(pid)
                .is_some_and(|owner| owner.window_id() != window.window_handle().window_id())
            {
                let app = cx.weak_entity();
                cx.defer(move |cx| {
                    Self::in_project_or_main(&app, Some(pid), cx, |app, window, cx| {
                        if app
                            .workspace
                            .instance(iid)
                            .is_some_and(|inst| inst.kind == InstanceKind::Browser)
                        {
                            app.spawn_project_pane(iid, window, cx);
                            cx.notify();
                        }
                    });
                });
            } else {
                self.spawn_project_pane(iid, window, cx);
            }
        }
        if let Some(iid) = focus
            && self.asker().is_none()
        {
            if let Some(pid) = self.workspace.instance(iid).map(|i| i.project_id)
                && !self.in_own_window(pid)
            {
                self.workspace.active_project = Some(pid);
            }
            self.focus_instance_with_attendance(iid, true, window, cx);
        }
        for (iid, held) in restored {
            if held.page {
                continue;
            }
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
                        self.focus_instance_with_attendance(iid, true, window, cx);
                    }
                }
                UndoLaunch::Restart => {
                    // Restart took the terminal down already, which would say that
                    // this pane isn't in the session.
                    self.failed_launches.owe_restart(iid);
                    self.restart_agent(iid, window, cx);
                }
            }
        }
        self.persist();
        cx.notify();
    }

    /// The project whose window brings close `gid` back.
    pub(super) fn close_group_project(&self, gid: Uuid) -> Option<Uuid> {
        let group = self.close_groups.iter().find(|group| group.id == gid)?;
        let iid = self.close_group_focus(group)?;
        Some(self.workspace.instance(iid)?.project_id)
    }

    /// The pane Undo focuses: the one that had focus, else the first it brings
    /// back.
    fn close_group_focus(&self, group: &CloseGroup) -> Option<Uuid> {
        let returns =
            |iid: &Uuid| group.members.contains(iid) && self.workspace.instance(*iid).is_some();
        group
            .focus
            .filter(returns)
            .or_else(|| group.members.iter().copied().find(returns))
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
        let focus = self.close_group_focus(&group);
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
        self.project_panes_changed(cx);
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
            // Pages have no terminal work to recheck. Like confirmed closes,
            // they needn't wait for another member's remote probe.
            let ready: Vec<_> = self
                .close_groups
                .iter()
                .find(|g| g.id == gid)
                .into_iter()
                .flat_map(|g| &g.members)
                .copied()
                .filter(|iid| {
                    self.closing
                        .get(iid)
                        .is_some_and(|held| held.forced || held.page)
                })
                .collect();
            for iid in ready {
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
                    let (loc, target) = self.close_tmux_site(iid, cx)?;
                    let inst = self.workspace.instance(iid)?;
                    if self.control_state(inst, cx) == Some(AgentState::Exited)
                        && !self.close_session_may_outlive(inst, cx)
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
                if !self.held_close_can_finish(iid, held, now, cx) {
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

    fn held_close_can_finish(
        &self,
        iid: Uuid,
        held: &HeldClose,
        now: CloseFacts,
        cx: &App,
    ) -> bool {
        held.forced
            || held.page
            || exit_proves_closed(now)
            || (may_finalize(held.facts, now, false)
                && (!held.from_control || self.close_input_refusal(iid, cx).is_none()))
    }

    pub(super) fn departure_can_finish(&self, iid: Uuid, held: &HeldClose, cx: &App) -> bool {
        if held.forced || held.page {
            return true;
        }
        let before = held.facts;
        if close_class(before) != CloseClass::Quiet {
            return false;
        }
        let Some(launch) = before.launch_id else {
            return false;
        };
        let check = ShellCloseCheck::at_departure(launch, before.shell_child);
        let now = self.close_facts_in(iid, cx, &check);
        self.held_close_can_finish(iid, held, now, cx)
    }

    /// On departure, finish forced closes and recheck quiet closes in
    /// unshared countdowns. Restore other panes so the next visit reopens them.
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
            if finalize && let Some(group) = self.close_groups.iter().find(|g| g.id == gid) {
                for iid in group.members.clone() {
                    if self.closing.get(&iid).is_some_and(|held| {
                        held.group == gid && self.departure_can_finish(iid, held, cx)
                    }) {
                        self.close_instance_inner(iid, "close (countdown)", cx);
                    }
                }
            }
            if let Some(index) = self.close_groups.iter().position(|g| g.id == gid) {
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
            // Not right here: on X11, gpui holds its client borrowed while it asks
            // whether the window may close, and quitting borrows it again.
            cx.spawn(async move |_, cx| cx.update(|cx| cx.quit()))
                .detach();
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
            if self.committing_worktrees.contains_key(&wid) {
                continue;
            }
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
                .and_then(|choices| choices.get(&wid))
                .is_some_and(|answer| members.iter().all(|iid| answer.covers(*iid)))
            {
                continue;
            }
            let question = self.worktree_question(worktree);
            let Some((question, _)) = question.ok().filter(|(_, work)| !work.is_none()) else {
                // There is no disposal question to authorize killing a busy
                // terminal. Use the usual confirmation and recoverable hold. If
                // git couldn't say, the worktree is kept once its panes are gone.
                continue;
            };
            if self.keeps_for_browser(wid) {
                continue;
            }
            self.ask_about_worktree(WorktreeDispose {
                close_rest: ids
                    .iter()
                    .copied()
                    .filter(|iid| !member_ids.contains(iid))
                    .collect(),
                close_after: members,
                ..question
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
    /// Until that has asked again, the answer keeps the folder.
    pub(super) fn take_worktree_dispose(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<WorktreeDispose> {
        let choice = self.pending_worktree_dispose.pop_front()?;
        // The next question needs its own message even when the worktree
        // we just answered for disappeared and no Git action will run.
        cx.notify();
        let captured: HashSet<_> = choice.close_after.iter().copied().collect();
        if self
            .workspace
            .instances_using(choice.wid)
            .iter()
            .any(|iid| !captured.contains(iid))
        {
            let ids = choice.close_after.iter().chain(&choice.close_rest);
            let ids = ids.copied().collect();
            let answers = self.deferred_worktree_dispose.entry(choice.project_id);
            answers
                .or_default()
                .insert(choice.wid, WorktreeAnswer::outdated(choice));
            self.continue_close_request(ids, cx);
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
            if self.asker().is_some() {
                // The dialog for its name would open on the desktop.
                let why = t("This file has no name yet. Save it in muxel on the desktop.");
                self.add_event(NotifKind::Error, t("Save failed"), why);
                cx.notify();
                return;
            }
            let dir = self
                .workspace
                .instance(iid)
                .and_then(|inst| self.workspace.project(inst.project_id))
                .map(|project| project.root_path.clone())
                .unwrap_or_default();
            let Some(picked) = self.file_dialog(|| cx.prompt_for_new_path(&dir, None)) else {
                return;
            };
            let since = self.kept_panes.len();
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(path))) = picked.await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let (iid, rest) = this.close_now(iid, rest, since);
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
        let is_remote = in_project
            && self
                .workspace
                .instance(iid)
                .and_then(|inst| self.workspace.project(inst.project_id))
                .is_some_and(|project| project.is_remote());
        if let Some(reason) = editor.read(cx).save_block().cloned() {
            return self.refuse_save(iid, reason, cx);
        }
        if is_remote && editor.read(cx).remote_pending() {
            self.add_event(
                NotifKind::Error,
                t("Save failed"),
                t("This file hasn't loaded from the remote host yet.").to_string(),
            );
            cx.notify();
            return;
        }
        let text = editor.read(cx).text(cx);
        let was_untitled = editor.read(cx).path().is_none();
        let expected = text.clone();
        let known = editor.read(cx).known_text();
        let kept_over = editor.read(cx).kept_over();
        let saved_path = path.clone();
        let loc = self
            .workspace
            .instance(iid)
            .filter(|_| in_project)
            .and_then(|inst| self.repo_loc(inst.project_id));
        if is_remote && !matches!(loc, Some(integrations::RepoLoc::Remote(_))) {
            self.add_event(
                NotifKind::Error,
                t("Save failed"),
                t("The remote host for this project is not configured.").to_string(),
            );
            cx.notify();
            return;
        }
        let (since, asker) = (self.kept_panes.len(), self.asker());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match loc {
                        Some(loc @ integrations::RepoLoc::Remote(_)) => {
                            let path = path.to_string_lossy();
                            integrations::save_remote_text(
                                &loc,
                                &path,
                                &known,
                                kept_over.as_ref(),
                                &text,
                            )
                        }
                        _ if in_project => {
                            let mut known = known.lock().unwrap_or_else(|e| e.into_inner());
                            let kept_over = kept_over.as_ref();
                            integrations::save_local_text(&path, &mut known, kept_over, &text)
                        }
                        _ => std::fs::write(path, text)
                            .map(|()| None)
                            .map_err(anyhow::Error::from),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !is_remote && matches!(result, Ok(None)) {
                    this.worktree_writes.push(saved_path.clone());
                }
                let (iid, rest) = this.close_now(iid, rest, since);
                if this
                    .close_editor(iid)
                    .is_none_or(|current| current != &editor)
                {
                    return;
                }
                match result {
                    Ok(Some(change)) => this.refuse_stale_save(iid, change, cx),
                    Ok(None) if editor.read(cx).text(cx) == expected => {
                        editor.update(cx, |editor, cx| {
                            if was_untitled {
                                editor.saved_as(saved_path.clone(), expected.clone(), cx);
                            } else {
                                editor.mark_saved(&expected, cx);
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
                        this.on_behalf_of(asker, cx, |this, cx| {
                            this.continue_close_request(rest, cx)
                        });
                    }
                    Ok(None) => {
                        if !was_untitled {
                            editor.update(cx, |editor, cx| editor.mark_saved(&expected, cx));
                        }
                        this.add_event(
                            NotifKind::Error,
                            t("Editor changed while saving"),
                            t("The pane stays open with your newer changes."),
                        )
                    }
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
    use super::CloseGroup;
    use muxel_core::recoverable_close::{CloseStage, departure_finalizes};
    use std::collections::HashMap;
    use std::time::Instant;
    use uuid::Uuid;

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
}
