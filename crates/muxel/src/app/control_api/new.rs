//! The mutation-time boundary for outside pane creation. Tests compile this same
//! method against an inert host so refusal cannot reach placement or spawning.

use super::*;

impl MuxelApp {
    pub(super) fn creation_decision(&self, instance: &Instance) -> ctl::CreationDecision {
        let class = if instance.literal_argv {
            ctl::LaunchClass::Literal
        } else if launches_known_agent(instance) {
            ctl::LaunchClass::Agent
        } else if readaloud::is_agent_program(instance.program.as_deref()) {
            // `ssh host`, `wsl.exe`, an interpreter: not a shell by name, but
            // not an agent muxel knows either, so a person decides. So does a
            // known agent found by a relative path, which the caller's `--cwd`
            // could supply.
            ctl::LaunchClass::Program
        } else {
            ctl::LaunchClass::Shell
        };
        ctl::creation_decision(
            self.settings.control_enabled,
            self.settings.control_allow_new,
            self.settings.control_allow_shells,
            class,
        )
    }

    /// Resolve without selecting, persisting, discovering an executable or
    /// spawning anything. Used both for admission and the final mutation check.
    pub(super) fn prepare_control_new(
        &self,
        pid: Uuid,
        options: &ctl::NewOptions,
    ) -> CtlResult<Instance> {
        if !self.settings.control_enabled {
            return Err(ctl::creation_refusal(ErrorCode::ControlDisabled));
        }
        if self.settings.control_allow_new == ctl::CreationPolicy::Off {
            return Err(ctl::creation_refusal(ErrorCode::CreationDisabled));
        }
        if self.confirm_quit || self.show_quit_confirm || self.restart_preparing {
            return Err("muxel is quitting or restarting".into());
        }
        if self.current_workspace.is_none()
            || self.workspace_busy.is_some()
            || self.confirm.as_ref().is_some_and(|confirm| {
                matches!(confirm.action,
                ConfirmAction::DeleteWorkspace(id) if Some(id) == self.current_workspace)
            })
        {
            return Err("the workspace is closing or being deleted".into());
        }
        if self.confirm.as_ref().is_some_and(
            |confirm| matches!(confirm.action, ConfirmAction::DeleteProject(id) if id == pid),
        ) {
            return Err("the project is being deleted".into());
        }
        let project = self
            .workspace
            .project(pid)
            .ok_or("the project has closed")?;
        if project.is_remote() {
            return Err("`new` does not support remote projects yet".into());
        }
        let secondary = self.secondary_windows.iter().find(|s| s.pid == pid);
        let default_index =
            if self.workspace.active_project == Some(pid) || secondary.is_some_and(|s| s.active) {
                self.current_preset
            } else {
                project
                    .default_preset
                    .and_then(|id| self.presets.iter().position(|p| p.id == id))
                    .or_else(|| self.settings.default_preset_index(&self.presets))
                    .unwrap_or(0)
            };
        let mut instance = options.instance(project, &self.presets, default_index)?;
        instance.apply_default_shell_command(project, &self.settings.default_shell_command);
        if let ctl::CreationDecision::Refuse(code) = self.creation_decision(&instance) {
            return Err(ctl::creation_refusal(code));
        }
        let cwd = instance.launch_dir.as_ref().expect("new always sets cwd");
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err("--cwd must be an existing absolute directory".into());
        }
        Ok(instance)
    }

    /// Whether the agent would get the caller's system prompt. Asked before the
    /// card, so nobody approves a pane that can't open, and again as it opens.
    /// The caller isn't approved yet: the reply says nothing about this
    /// computer, and the log has the rest.
    pub(super) fn check_control_new_launch(&self, instance: &Instance) -> CtlResult<()> {
        let Some(text) = &instance.control_instructions else {
            return Ok(());
        };
        let refuse = |why: &str, detail: &str| {
            log::warn!("`ctl new --system-prompt` refused: {why} ({detail})");
            Err(ctl::Error::new(
                ErrorCode::ParameterUnsupported,
                format!("this --system-prompt can't reach the agent: {why}"),
            ))
        };
        let project = self.workspace.project(instance.project_id);
        let launch = resolve_agent_launch(instance, project, false);
        let Some(program) = launch.program else {
            return Ok(());
        };
        if muxel_core::muse::is_program(Some(&program)) {
            if !muxel_terminal::muse_config_supported(&program) {
                return refuse(
                    "Muse runs through a Windows batch file here, which can't take the hook that carries it",
                    &program,
                );
            }
            let hooks = muxel_store::data_dir()
                .ok_or_else(|| anyhow::anyhow!("no data folder"))
                .and_then(|dir| {
                    crate::session_binding::muse_hooks_check(&dir, &launch.env, &launch.args)
                });
            if let Err(error) = hooks {
                return refuse(
                    "muxel can't add its hook to Muse's settings; muxel's log says why",
                    &format!("{error:#}"),
                );
            }
        }
        const TOO_LONG: &str = "it and muxel's own instructions make too long a command line; shorten it, or put the instructions in a file and have it name that file";
        // As `place_and_spawn_with_focus` decides.
        if self.use_tmux && self.tmux_available {
            // Leaves room for what muxel wraps around the agent's command.
            const PLANNED_BYTES: usize = 14_000;
            let bytes = muxel_core::tmux::command_bytes(
                std::iter::once(program.as_str()).chain(launch.args.iter().map(String::as_str)),
            );
            if bytes > PLANNED_BYTES {
                return refuse(TOO_LONG, &format!("{bytes} bytes for tmux"));
            }
            return Ok(());
        }
        use muxel_terminal::{LaunchArgs, LaunchMisfit};
        let is_codex = muxel_core::is_codex_program(&program);
        let caller_batch_syntax = text
            .chars()
            .any(|ch| !ch.is_whitespace() && muxel_terminal::BATCH_SYNTAX.contains(&ch))
            || (is_codex
                && (text.contains("'''")
                    || text
                        .chars()
                        .any(|ch| !ch.is_whitespace() && ch.is_control())));
        match muxel_terminal::launch_misfit(&program, &launch.args, LaunchArgs::Planned) {
            None => Ok(()),
            // `'''` or non-whitespace control characters make Codex's value
            // fall back to a double-quoted TOML string.
            Some(LaunchMisfit::BatchSyntax) if caller_batch_syntax => refuse(
                "the agent runs through a Windows batch file; remove \" % & | < > ^ and ''' from it, or put the instructions in a file and have it name that file",
                &program,
            ),
            Some(LaunchMisfit::BatchSyntax) => refuse(
                "the agent runs through a Windows batch file, which can't take muxel's own instructions for this project or the preset's Extra args; turn off accomplishments and reminders for the project, or point the preset at the agent's .exe",
                &program,
            ),
            Some(LaunchMisfit::BatchLength | LaunchMisfit::Length) => refuse(TOO_LONG, &program),
        }
    }

    pub(super) fn control_new(
        &mut self,
        pid: Uuid,
        options: ctl::NewOptions,
        approved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> CtlResult<Value> {
        // Current settings and lifecycle still govern an approved request.
        let mut instance = self.prepare_control_new(pid, &options)?;
        if self.creation_decision(&instance) == ctl::CreationDecision::Ask && !approved {
            return Err(
                "this terminal creation requires a click in muxel; retry the command".into(),
            );
        }
        let secondary = self.secondary_windows.iter().find(|s| s.pid == pid);
        let expected_window = secondary.map(|s| s.handle).or(self.main_window);
        if expected_window
            .is_none_or(|handle| handle.window_id() != window.window_handle().window_id())
        {
            return Err("the project's window changed; retry the command".into());
        }
        let project = self
            .workspace
            .project(pid)
            .ok_or("the project has closed")?;
        let cwd = instance.launch_dir.as_ref().expect("new always sets cwd");
        if instance.literal_argv {
            let program = instance
                .program
                .as_deref()
                .expect("literal launch has program");
            let relative = Path::new(program);
            let program =
                if relative.is_relative() && (program.contains('/') || program.contains('\\')) {
                    cwd.join(relative).to_string_lossy().into_owned()
                } else {
                    program.to_string()
                };
            instance.program = Some(
                muxel_terminal::literal_program_for_spawn(&program)
                    .map_err(|error| error.to_string())?,
            );
        }
        self.check_control_new_launch(&instance)?;
        // A pane's own request opens in its group, where the agent asking can
        // be seen beside what it started; any other caller gets the group the
        // user has focused. The caller's id is declared, not verified, so it
        // counts only as the approval card shows it, a live terminal, and only
        // among this project's own groups.
        let in_project = |iid: &Uuid| {
            project
                .layout
                .as_ref()
                .is_some_and(|l| l.leaf_containing(*iid).is_some())
        };
        let target = options
            .requesting_pane
            .filter(|iid| self.terminals.contains_key(iid) && in_project(iid))
            .or_else(|| self.active_instance.filter(in_project))
            .or_else(|| project.preferred_instance());
        let iid = instance.id;
        // Taking focus moves the user's keystrokes (a password, say) into the
        // new pane, so only a request the user just clicked to approve may.
        // Under Allow, `--focus` opens it in the background like any other.
        let focused = options.focus && approved;
        let mut result = json!({
            "id": ctl::short_id(iid), "uuid": iid,
            "project": project.name, "project_id": pid,
            "focused": focused,
            "cwd": cwd,
            "program": instance.program.clone().unwrap_or_else(|| CommandSpec::shell().program),
            "args": instance.args,
        });
        // A popped-out terminal still belongs to its project, even though
        // it has no tab group to place the new pane in.
        let opener = options.requesting_pane.filter(|&id| {
            !options.top_level
                && self.caller_running(id, cx)
                && self
                    .workspace
                    .instance(id)
                    .is_some_and(|i| i.project_id == pid)
        });
        instance.record_opener(opener, chrono::Utc::now().timestamp_millis());
        if options.prompt.is_some() {
            ctl::PromptDelivery::pending(&iid.to_string()).apply(&mut result);
        }
        let placement = match options.placement {
            ctl::NewPlacement::Tab => PlacementMode::Tab,
            ctl::NewPlacement::Right => PlacementMode::Split(SplitDirection::Horizontal),
            ctl::NewPlacement::Down => PlacementMode::Split(SplitDirection::Vertical),
        };
        // Placement may reserve or even launch immediately. Publish pending work
        // in the same UI transaction, before either path can consume the task.
        if let Some(prompt) = options.prompt.as_ref() {
            self.control_turns
                .insert(iid, ControlTurn::startup(prompt.trim_end().to_string()));
        }
        if !focused {
            self.place_and_spawn_with_focus(
                pid,
                instance,
                placement,
                target,
                Some(WorktreeChoice::None),
                false,
                window,
                cx,
            );
        } else {
            self.select_project(pid, window, cx);
            self.place_and_spawn_with_focus(
                pid,
                instance,
                placement,
                target,
                Some(WorktreeChoice::None),
                true,
                window,
                cx,
            );
            window.activate_window();
        }
        if self.workspace.instance(iid).is_none() {
            self.control_turns.remove(&iid);
            return Err("the target pane is no longer in the project's layout".into());
        }
        Ok(result)
    }
}
