# muxel — Features

muxel is a GPUI-based, multi-agent terminal multiplexer: run several coding agents
(Claude, opencode, Amp, …) and shells side by side in a tiled, tabbed workspace
with first-class git worktrees, agent status tracking, and notifications.

This file is the canonical catalogue of what muxel can do. **When a user-facing
feature is added or changed, update the matching entry here in the same change**
(see `CLAUDE.md`).

## Panes & layout

- **Hotbar** — a bar along the bottom of the main window opens full views in place
  of the panes: **Dashboard** (every agent's status), **Changes** (the active
  project's git changes, with commit), **Memory** (its shared memory), **Files** (its
  file tree), **Accomplishments** (every project's log), **Reminders** (every
  project's reminders, with a due count on the button while any are ringing),
  **Workflows** (every workflow, with a count on the button while any need you), and
  **Chat** (talking to a model, see [Chat](#chat)). A view fills everything
  right of the project sidebar (docked panels and the git-diff panel step aside);
  switching projects in the sidebar retargets Changes, Memory, and Files. The active
  button is drawn filled with an accent bar above it, the bar names what's showing,
  and clicking the button again returns to the panes.
- **Recursive split layout** — panes form a horizontal/vertical split tree; any
  pane can be split again, nesting freely.
- **Closing gives space back** — a new pane takes half of the pane it was split
  from, and when it goes (closed, its last tab closed, or dragged elsewhere) that
  space returns to the pane it came from, so every other pane is left exactly as
  it was. A pane dragged next to another pane takes half of that pane the same way.
  A pane from a layout saved before this existed gives its space to the pane before
  it (or after it, if it was first). After you close a pane, you go on typing in its next
  tab, or in another pane of that window. If a pane goes by itself, as when its program
  ends or a workflow step finishes in a pop-out, the window that comes forward waits
  for you to pick a pane. This includes a workflow discarding an unchanged worktree.
  You can still save a popped-out file with Ctrl+S. If a text field or a button
  outside the panes goes while you're in it, no pane
  gets what you type until you click somewhere or pick one. Shortcuts keep working. The
  same pane keeps the keyboard when its program is started again after a lost connection.
- **Close pane and Clear scrollback shortcuts** — while another pane is maximized over the
  active one, or a view such as the Dashboard is in its place, these shortcuts do nothing.
- **Resizable splits** — drag the divider between panes; sizes persist per project.
  When the pane you're shrinking reaches its minimum, the drag keeps going and
  shrinks the next pane along, until every pane on that side is at its minimum.
  Cached terminals receive the final size after the drag, so responsive TUIs redraw
  without requiring a keypress or scroll.
- **Terminals start at their pane's size** — a new tab, split, restored pane,
  `muxel ctl new` pane or runner opens its terminal at the size its pane is laid
  out at, including a tab hidden behind another in the same pane, rather than at
  80×24 or at the size it had in a differently sized window last time. A shell
  can draw its first prompt before muxel paints its terminal (a hidden tab always
  does), so a prompt wider than the starting size no longer wraps and then
  reflows when the pane resizes; that reflow made PowerShell draw the first
  command over the prompt. A pane resized while its program starts follows the
  new size. A launch waits for its pane's next layout, bounded at 250 ms. A tab
  opened into a project that isn't on screen starts at the size its pane last
  had. A loop's new pane, a new split in a project that isn't on screen, and a
  pane behind a maximized one can start at their best earlier guess and resize
  once they're drawn.
- **Minimum pane width** — panes can't shrink so narrow that an agent TUI becomes
  unusable (keeps a sane terminal width).
- **Scrollable pane area** — because panes have that minimum width, a layout with
  enough panes side by side needs more width than a small display has — most often
  a layout built on a large monitor and then reopened on a laptop, or pulled from a
  remote host that had one. The pane area scrolls horizontally in that case, so the
  panes that don't fit can still be reached instead of falling off the right edge.
  Panes still shrink to fill a window they do fit in; scrolling only begins once
  they can shrink no further. Drag its scrollbar, swipe a trackpad sideways, or
  hold **Shift** and use the wheel — a plain wheel is left to the pane under the
  pointer, so scrolling an agent's scrollback never drags the strip sideways.
- **Drag-to-dock split (Zed-style)** — drag a tab onto a pane edge to pull it out
  into a new split, or onto the center to add it as a tab; drag a pane by its
  title bar to relocate the whole pane, with a highlighted drop zone.
- **Swap panes** — drop a dragged pane on another pane's center to swap their
  positions.
- **Per-project focus** — switching away from a project and back restores the
  pane that was last focused there, falling back safely if that pane was removed.
- **Missing folders are created** — a pane whose folder doesn't exist on its host
  (the project's, a worktree's or its own launch folder: deleted, or never made on
  the machine a synced layout was opened on) creates it, parents included, before
  starting its program — locally and on a remote host. Before, the program started
  in the home folder instead. A local folder that can't be created stops the
  launch with the reason. A remote Windows pane using cmd still needs its folder
  to exist. A worktree that is gone from a Unix host isn't replaced by an empty folder:
  nothing starts, and Restart looks again.
- **Responsive cold project restore** — opening a project whose agents have not
  started yet paints the selected pane first and admits the remaining terminal
  processes in bounded waves. On Windows the next pair starts only after every
  terminal in the project, including any an earlier activation started or is
  still launching, reaches provider readiness or settles after visible output; a
  terminal holds it for at most five seconds once its process is running, so a
  silent command cannot stall the rest. A launch still running after 20 seconds
  stops holding back the others and keeps showing "Starting terminal…" until its
  process comes up, or until Restart, closing the pane or leaving the project
  supersedes it. Once the process is up, a terminal that has printed nothing
  keeps the spinner for at most a minute and then shows its blank screen, so a
  silent program can't keep the window redrawing. Shortcuts work meanwhile, but
  nothing you type or paste reaches the program. Editors, diffs and browsers open
  without waiting on terminals, and switching projects cancels the old project's
  pending waves.
- **Maximize** — temporarily expand one pane to fill the work area. The whole tab
  group comes along: every tab stays in the tab bar and switching tabs keeps the
  pane maximized, as does closing or popping out the tab being shown while others
  remain. While a pane is maximized, selecting another agent (sidebar,
  notification, tray, `Ctrl+Shift+A`) moves the maximize to it, so that agent
  comes up full-size instead of hiding behind. A file, diff or page that opens in
  another pane ends the maximize, so it shows beside the pane that opened it.
- **Pane cards** — rounded "card" panes with an accent ring + glow on the active
  pane, hover highlight, and a configurable border style.

## Tabs

- **Tabs per pane** — each pane is a tab group; `Ctrl+T` opens a new tab in the
  active pane. A terminal shows its agent's icon and a file, diff or browser
  page a file, diff or globe icon, on its tab, its sidebar row, the All agents
  list and in search.
- **Crowded tabs** keep enough room to read the start of long names. Scroll
  the tab bar with the wheel or drag a tab to either edge to scroll. The
  number beside ⌄ counts tabs partly or fully out of view on either side.
  Narrow panes can show just the number.
  Click it to see every tab in order and choose one to bring it into view.
  The checked tab is the current one. Choosing it again scrolls back to it.
  The bar comes back to where you scrolled it after you switch projects, restore
  a maximized pane or change the panes around it. A wider bar shows as much of
  that place as it can.
- **New agents open as tabs** — the toolbar's agent button and `Ctrl+Alt+1–9`
  add the new agent as a tab in the focused pane, so starting an agent never adds
  a column. Settings → General → **Open in** switches them to **New pane**
  instead, which opens each one in a pane of its own to the right of the
  focused pane. An empty project gets its first pane either way. New Tab, New
  Pane, Split Right/Down, the split buttons and dragging a tab to an edge keep
  doing what they say, whatever the setting. In a per-monitor project window,
  the toolbar and shortcuts act on that window's project.
- **Non-blocking agent creation** — a new agent tab paints and focuses first; PTY
  creation and child startup run on a worker, with stale launches discarded if the
  tab closes or is replaced before startup completes.
- **Direct pane creation controls** — the pane-local tab button opens the agent
  picker and creates the chosen agent in that tab group. Split buttons clone the
  shown pane's agent in one click; right-click opens the alternate-agent picker.
- **Drag & reorder** — drag tab pills to reorder within a pane, move them to other
  panes, or drop at a precise insertion point. The marker shows the gap the tab
  will land in. For an unpinned tab that is never ahead of a pinned one. Drop a
  tab on ⌄ or + to put it last.
- **Pinned tabs** — pin a tab to the leftmost block; pins behave fluidly when
  dragged past unpinned tabs. The copy of a pinned tab isn't pinned, and starts
  right after the block.
- **Tab context menu** — right-click a tab to Rename, Duplicate, Pin/Unpin, Restart
  agent, Close tabs to the left / right, Close others, or Close. Duplicate clears
  copied conversation state so a harness can mint a new session instead of
  deliberately resuming the source. The sidebar has it too: the copy of a pane that
  another window shows opens there, and that window comes to the front. **Restart
  agent** (resume-capable agents only) does what the toolbar Restart does for that
  tab.
- **Restart** — the toolbar Restart (also the tab menu's *Restart agent* and the
  palette's *Restart agent*) stops the pane's process *and* its tmux session,
  local or remote, then relaunches in place in a fresh session. A host doesn't need
  tmux for that. A resume-capable
  agent comes back on its saved conversation, so an updated harness binary takes
  effect without losing it; a shell or other program starts over. It ends
  only the session that the pane's terminal is in. In a pane that isn't connected
  yet, shows a launch error or was detached from its tmux session, it only launches
  again, so an agent still working in that session is there again, also when tmux has
  been turned off since. On Windows,
  a Grok restart first saves any newly discovered conversation. If that save
  fails, the pane keeps running and reports the error.
- **Tab cycling** — keyboard shortcuts cycle to the next/previous tab.

## Pop-out windows

- **Detach a pane** — pop a pane out into its own OS window without terminating it.
  Terminals and editors move across; a browser pane is re-created in the new window
  at the same URL (a native webview belongs to the window that built it). There it
  works as a docked one does: its URL follows its navigation, its new-window links
  open as tabs in its project's window, and a click into the page takes the focus
  from its address bar.
- **Independent refresh** — popouts follow their own pane's title, status and
  content, theme changes, their own close state and whether they are
  reconnecting. Unrelated app updates, including sidebar and other panes'
  activity, do not request a popout render.
- **Alerts** — an agent in its own window calls you as a docked one does, with a
  card, a desktop notification and a chime. Bringing its window to the front takes
  the card away, and nothing alerts while that window is in front.
- **When its program ends** — a popped-out terminal is treated like a docked one,
  in its own window. A dropped connection reconnects there, a crash leaves the
  final screen under a "process exited" strip, and a clean exit closes the window
  when close-on-exit is on, but not while you are dictating for it. Without tmux it
  also stays while another computer has the pane docked: that one has a terminal of
  its own there, which would close too. With close-on-exit on, docking the ended pane
  can still close that one. A terminal
  that comes back has the old one's size, and the keyboard only if the old one had
  it. You can pop a pane out or dock it while it reconnects: it comes back
  wherever it is by then. One that can't be started at all docks, because the
  error and Restart are in the app's window. It goes behind the tab in front there
  and leaves you the keyboard. If you were in its own window, it's in front there
  instead, and what you type goes nowhere until you restart it or pick another pane.
  To start an ended program again yourself, dock its pane, select it, then use
  Restart, or Run again for a command you gave muxel as it is.
- **Re-dock in place** — a popped-out pane remembers where it came from; the Dock
  button returns it to its original location, and what you type goes on there if
  it's in view. Re-docking a working agent clears that pane's stale finished or
  needs-input card. If another computer's layout still has the pane docked, that place
  says it's open in its own window, and the Dock button puts it there. The window goes
  on when that computer takes the pane out of the layout again.
- **Auto-continue and read-aloud** — a pane keeps its **Auto** setting and a
  paused reading when it moves to its own window and back. The window's title
  bar also has an **Auto** switch.
- **Recoverable terminal close** — a closed terminal stays alive, hidden, for
  15 seconds. The title-bar chip or Ctrl+Alt+Z restores its tabs and live process
  in the window showing its project, and raises that window when you undo from
  another one. With confirmation enabled,
  a verified idle terminal gets Undo. The countdown shows a reason for a draft,
  an unreadable line or an inconclusive child check at a marked prompt, an
  interactive local shell with no marks and a completed child check that found
  nothing, a bell with no later text, or a known agent that reports working
  during startup before muxel sees a submitted turn. Other live terminals ask.
  This includes a running command from a preset, a missing prompt in a shell
  that supplies marks, a waiting question, a launch in progress, an outstanding
  ctl reply, a provider switch still settling, and shells whose work muxel
  can't see. A right prompt already drawn on the row doesn't count as typed
  text. **Close only the idle ones** takes verified idle panes. At expiry, an
  unforced close asks Close / Keep if the launch,
  binding, input, completion or prompt changed, work is now visible, the
  startup report still says working, or a required process check still has no
  answer. Confirming Close all gives every
  member Undo and skips the work recheck. Turning off busy confirmation also
  gives uncertain and busy closes a forced countdown. The question itself has
  a **Don't ask again** checkbox: answering Close or Close only the idle ones
  with it ticked turns that setting off, and Settings turns it back on.
  On Linux and macOS, foreground ownership and an empty process tree can
  identify the direct default shell at its prompt. Background jobs and an
  `exec` into a program that isn't a shell ask before closing. On BSD, a
  foreground process group other than the shell's shows that a command is
  running even without process identification. With no such evidence and no
  prompt marks, an unidentified shell still asks. A child on a
  terminal of its own, such as a zpty prompt worker, doesn't count. A child
  of an SSH client, such as ProxyJump, does. An agent's OSC 7501 idle or
  finished report counts as quiet. In a shell, an earlier program's idle
  report cannot vouch for an unmarked prompt or hide a running command. A
  program error, quiet activity alone, and output or marker activity alone
  ask for confirmation.
  Batch closes offer Close all, Close only the idle ones, or Cancel. A
  file answer needs the close to take every pane of its worktree, so leaving
  one open drops the answer and that worktree asks again later. So does one
  exiting or closed by a peer before the close is accepted, unless the answer is
  **Keep**. Once accepted, **Discard**, **Commit** and **Merge** run only when every
  pane they were given for has really closed through that close, and no other pane
  has been in the worktree since. A close can end another way: a peer or a workflow
  closes a pane before the countdown is over, or its tmux session stays or can't be
  ended. The answer then becomes **Keep**. The worktree is listed as kept once its
  last pane has left, and the feed says that nothing was done with its files. If
  another pane was in there, or a closed one came back, muxel asks again as the last
  pane closes, and keeps the worktree if git shows no work to ask about.
  Queued input, written to the terminal or sent through tmux, is cancelled
  across close and Undo, and hidden panes leave ctl listings; writes refuse
  with `closing`. Reads by id or name (`status`, `show`, `screen`, `wait`)
  still work. `undo_until` is present only during the countdown; checks,
  Close / Keep and restoration report their state without an expired deadline.
  If the pane disappears while `wait` polls or collects its result, `wait`
  returns `exited` with an explanation. On Windows, muxel adds invisible prompt
  and command-start marks to the interactive PowerShell it launches. PowerShell
  loads your profile before installing the helper. It uses plain `-Command` text so it is
  readable in a process listing. PowerShell omits its startup banner for this
  kind of launch. Close offers Undo at an idle prompt and asks while a command
  runs. An unfinished job, an extra runspace or an event subscriber makes the
  prompt report busy, including an idle runspace kept by a prompt module.
  Close checks child processes again at expiry. Work that starts inside
  PowerShell after the last prompt can escape that check.
  The helper leaves the prompt and line reader alone in constrained language
  mode. A theme that replaces the prompt later can also stop supplying the marks.
  The wrapper skips cmd, scripted PowerShell and exact-argument launches.
  A PowerShell command or script launch without `-NoExit` counts as a job,
  including in-process work, as do script-file launches in other shells.
  When a shell starts with a command and stays open afterward (PowerShell
  `-NoExit`, cmd `/K`, fish `-C`, or nu `--execute`), Close asks about the
  command until it sees a marked prompt or the program reports its status.
  A tmux pane that only looks dead here (never connected, a
  failed restart, a detached client) asks too, since closing it kills a
  session that may still run its agent; its client exiting mid-countdown also
  turns into Close / Keep. Undo reattaches a pane whose launch or reconnect was
  in flight, and restarts only a pane whose restart was queued. A held pane
  stays in the shared layout until its close is final, so other machines and
  the iOS app keep syncing, and their edits are adopted, while it counts down.
  A countdown that runs out finishes only after the next read of the shared
  layout, showing "Checking before close…" until then, so edits a peer made
  while this machine slept are adopted, not overwritten. When that layout
  can't be read (its host is offline or reconnecting, or no read lands within
  30 seconds), the close asks Close or Keep instead. Explicit Close also waits
  for a read begun after the click; a Close offered because the layout cannot
  be read explicitly proceeds without it.
- **Resource and worktree close** — dirty editors offer Save / Don't Save /
  Cancel; clean editors, diffs and browsers close immediately. The last pane of
  a muxel worktree with changes or unmerged commits asks what to do with its files,
  then follows the same busy confirmation and countdown with Undo as other
  terminals. Commit / Merge / Discard / Keep run only after the close finishes
  and tmux teardown is confirmed; Undo, Cancel, Quit, switching workspace or a
  failed tmux kill cancels the file action and keeps the files, with the worktree
  listed in the sidebar. A
  pane opened in that worktree while its question is showing gets its own
  prompt and countdown, and a pane brought back by Undo leaves the question.
  Client checks show progress, beside any running countdown, with their own
  Cancel; a batch member closed during the check leaves the others to their
  decision. Ordinary saves preserve held panes for crash recovery; workspace
  switch and quit (or logout) finish unshared forced countdowns. For an
  unconfirmed quiet pane they recheck its current work and revisions using
  the shell process answer from admission. They keep panes that changed or
  still need a decision, and shared closes that need a fresh layout read. A layout is shared
  for a remote project and whenever the tmux setting is on, which is the default,
  so unshared means a local project with that setting off. An explicit Close of a
  shared pane also waits for the next layout read. They also keep a pane
  still being checked or waiting for Close / Keep, which reopens next time.
  Local tmux closes save a pending kill before teardown and retry it on project
  activation after layout reconciliation. A pane that reappeared or now shows
  that session cancels its retry. Retries match the original close's generation
  token; a same-name replacement is kept, and unverified legacy closes are
  cancelled without killing. The event log records the retained target; Import
  keeps its existing server-discovery scope and excludes pending kills on that host.
  Local worktree cleanup waits for confirmed session death. A remote close keeps
  its worktree on the host, listed as kept in the sidebar, and logs why. Legacy worktrees are kept when
  dirty, unmerged, still shared by another pane, or when git can't tell.
  Removing a project never waits on those kills. One already running finishes in
  the background and an older unconfirmed one gets a last try, but nothing retries
  after that. A session that survives keeps running, the removal says so, and
  Import lists it. A held pane's file answer is dropped, and its files stay.
  Removing a project waits for that decision. If that save fails, the first
  switch stops with a notice and the next one leaves anyway; the pane reopens
  next time. Saving an untitled editor on close writes the path picked in the
  save dialog on this machine, as Save As does.
- **Workspace changes** — switching workspaces closes the previous workspace's
  pop-out and per-monitor project windows without interrupting the switch. Its
  editors close too, so with unsaved text in one, choosing or creating another
  workspace asks first and names them. If there's newer text when you say yes, it
  asks again. Deleting the workspace you're in asks about them the same way.

## Agents

- **Built-in agent presets** — Shell, Claude, opencode, Amp (ampcode), Grok
  (x.ai), Muse Code (Meta), Antigravity (Google `agy`), Gemini CLI (`gemini`),
  Hermes, Ollama, **Ollama Code**, Pi, Oh My Pi (`omp`), and a **Browser**
  preset, each with its own icon. On Windows the default shell is
  **PowerShell**, with **Cmd** and
  **Git Bash** offered as additional presets (instead of the single "Shell"). A
  preset is either a terminal agent or a **Browser** (opens a browser pane at its
  homepage) — switch the type and edit the fields in Settings → Agents.
  With Program blank, a shell muxel launches directly receives only Extra
  arguments, while a tmux or SSH pane opens its own shell without them.
- **Custom default shell command** — Settings → General → Default shell command
  accepts a shell executable with quoted arguments (for example, `fish -l` or
  `pwsh -NoLogo`). New local panes opened from the UI or `ctl new` whose preset
  leaves Program blank (such as **Shell**, or **PowerShell** on Windows) run
  that command, directly or inside local tmux, with the preset's **Extra
  arguments** following the command's own arguments. Clearing the field restores
  the system shell for new panes.
- **Git Bash on Windows** — when Git for Windows is installed, a **Git Bash**
  preset runs its `bash.exe` as an interactive login shell, so the pane gets the
  MSYS tools (`ls`, `grep`, `ssh`, …) rather than a bare shell. muxel finds bash
  by walking the standard install locations, the root of whichever `git.exe` is on
  `PATH` (so a custom install directory works), and Scoop's app directory; set
  `MUXEL_GIT_BASH` to point at a portable install. It never resolves a bare
  `bash`, which on Windows is the WSL launcher rather than Git Bash. Panes open in
  the project or worktree directory instead of jumping to your home directory, and
  the preset is hidden when Git isn't installed.
- **Ollama Code** — runs a coding agent backed by an Ollama model via
  `ollama launch <agent> --model <model>` (seeded as `ollama launch opencode
  --model glm-5.2:cloud`); change the agent or model in the preset's args.
- **Muse Code** — launches Meta's installed `muse` CLI, with optional model and
  reasoning-effort overrides. It uses Muse's configured defaults otherwise.
  Local retained sessions bind to their pane through Muse's root lifecycle
  hooks and resume the exact conversation after restart, including panes in
  the same folder. The status dot follows Muse's spinner and completion title,
  with permission notifications marking a blocked turn. Running terminals listed
  below the prompt appear as a shell count beside the status. A finished reply
  can show **done** while they run. If Muse reports the reply finished but leaves
  a spinner in the title, five seconds without output or a title update clears
  the stale spinner from the status. Where the title can't
  be read (under tmux, or on a remote host) the dot follows output activity,
  and local hooks still mark blocked and finished turns. Hook records are read
  in the background. SessionStart context
  delivers file-link, memory and custom instructions without submitting a turn.
  Hooks are configured per launch outside the project; existing user, project
  and managed hooks are preserved. Only permission notifications invoke the
  notification helper, whose work is limited to one second and exits successfully
  on unavailable data or blocked I/O. Windows uses the native binary selected by
  the installed launcher. Custom hook overrides and nonstandard batch wrappers
  keep their own configuration; automatic capture requires the native hook route.
  Strict managed-hook schemas also launch with their configuration unchanged.
  Positional input after `--` is preserved when configuring hooks.
  Reattaching to a surviving local tmux pane retains its hook binding; a new
  process rotates it. Closing a pane removes its generated hook metadata.
- **Antigravity** — launches Google's installed `agy` CLI, with optional model
  (`--model`) and reasoning-effort (`--effort`) overrides. It leaves `agy`'s
  configured defaults in effect otherwise. Startup instruction injection is
  disabled for ordinary launches. An admitted outside startup task runs once
  as an interactive launch argument and is confirmed by Antigravity's Working
  report. Antigravity keeps its folder trust prompt ahead of the task.
  On Windows, a local pane
  keeps the conversation its own Antigravity process was last seen holding.
  On restart it opens that conversation with the same preset arguments.
- **Gemini CLI** — launches Google's installed `gemini` CLI, with an optional
  model (`--model`) override. It leaves Gemini CLI's configured defaults in
  effect otherwise. Startup instruction injection is disabled so panes never
  submit an automatic turn. Resume through Gemini CLI's own `/resume` or
  `gemini --resume`; automatic conversation capture on pane restart is not yet
  integrated.
- **Oh My Pi** — launches the installed `omp` CLI (a pi fork), with optional
  model (`--model`) and thinking-level (`--thinking`) overrides. muxel's
  instructions are appended to its system prompt (`--append-system-prompt`),
  so no turn is typed in. A pane reopens its conversation after a restart
  (`--session-id`, then `--resume`). omp saves nothing until the first
  message, so a local pane that never got one starts again under the same id
  instead of failing to resume. Status comes from its spinner and its bell at
  the end of a turn.
- **Configurable launch** — per agent: program, model + model flag, effort +
  effort flag, extra args, environment variables,
  system-prompt injection
  (via a CLI flag or by typing it in at startup), and a runner startup delay
  (ms to wait after the agent's first output before a runner types — for slow
  starters like opencode, and for Grok, whose animated welcome screen never goes
  quiet; 0 = auto-wait until output goes quiet).
  Single or double quotes group extra arguments on every desktop. On Windows,
  drive and UNC paths keep their backslashes. Outside single quotes, each pair
  of backslashes immediately before a double quote gives one backslash, and
  an odd extra backslash makes the quote literal. Unix uses the same shell-style
  escapes as the iOS companion. An unbalanced quote falls back to splitting
  on whitespace and adds a feed warning.
- **Installed-binary autodetect** — agents whose binary isn't on `PATH` are hidden
  from the new-agent menus and marked "not installed" in settings; they reappear
  automatically once installed. A GUI launch reconstructs the bin dirs the desktop
  environment otherwise omits — on macOS a Dock/Finder launch restores Homebrew and
  `~/.local/bin`; on Linux a desktop-entry / AppImage launch restores `~/.local/bin`,
  `~/.opencode/bin` (opencode's installer default), Linuxbrew, and friends — so
  agents are detected and spawnable the same as from a terminal. A remote
  project's menus list the agents installed on its host instead, looked up on
  the login-shell `PATH` its panes launch with each time muxel connects to it;
  until the host has answered, every agent is offered.
- **Graceful launch failure** — if an agent can't be spawned, the pane falls back
  to a shell showing the underlying error instead of crashing. If even the
  fallback shell can't start, the pane shows the failure in place (the toolbar
  Restart retries) and the error lands in the NOTIFICATIONS feed.
  Outside-created panes show the requested program's launch failure directly;
  their approved command is never replaced with a shell.
- **Pane identity for Codex tools** — eligible local Codex launches pass the
  pane ID and any required isolated profile route to tool processes under
  restricted inheritance. The profile paths appear in launch arguments, as
  they already do for isolated tmux. Preset and other inherited values stay
  out of those arguments. The Codex include allowlist can still filter the
  forwarded values.
- **Session resume** — resume-capable agents reopen their prior conversation after
  a muxel restart. Two shapes, both configurable per preset:
  - **Host-minted** (Claude, Grok, Oh My Pi): `session_id_flag` + `resume_flag` —
    muxel launches with `--session-id` the first time and `--resume` on restart.
  - **Agent-minted** (Codex): only `resume_flag` (`resume`) — first launch is bare;
    muxel captures the UUID Codex publishes for that pane and stores its rollout path.
    Local tmux panes read their own `pane_title` from the recorded tmux socket on a
    background worker. A title that tmux passes on doesn't count for this, as a tmux
    client can show another session. When it names another conversation than the saved
    one, after `/resume` for example, muxel asks tmux again, by the number tmux gave
    the session, as that stays through a rename.
    Before relaunch, muxel checks a saved rollout path and uses `codex resume <id>`.
    A restored pane that needs history gets one background lookup before its
    launch, never on the UI thread and never twice per pane in a run: a saved
    UUID with no saved path is confirmed by its dated directory, then by one walk
    of `~/.codex/sessions`; a started pane without a UUID binds the newest rollout
    recorded in its directory that no other pane owns, unless its own tmux
    session still runs (title capture binds that one exactly) or an unbound
    sibling in that directory still runs, in this app or in tmux, since that
    sibling's conversation would look like the newest one. The launch waits for
    the lookup at most two seconds; an unbound pane whose lookup finds nothing,
    is skipped, or runs out of time starts fresh, and Import can still find an
    older conversation.
    An unreadable rollout that could change the chosen conversation leaves
    discovery unresolved, including shortened title hints and Import; confirmed
    subagent rollouts remain excluded. In restore and Import, a confirmed
    subagent also excludes its unreadable compression siblings.
    Discovery checks equally recent candidates before binding a pane, keeps
    verified newer conversations when an older candidate is unresolved, and can
    use a readable copy when a compression sibling cannot be read.
    The immutable
    `thread-id` title field preserves that binding across conversation renames; shortened
    UUIDs resolve in their timestamp's local day directory, with one neighboring day
    checked near a date boundary. Only matching filenames are opened to validate the
    pane's directory and top-level thread identity; subagent rollouts never rebind
    a pane. Multiple Codex
    panes can share a project without resuming one another's conversations.
  **Conversation switches stick** — an agent can swap its conversation inside a live
  pane (`/resume`, `/clear`, a fork) without restarting the PTY, and muxel rebinds the
  pane to what's actually on screen instead of the conversation it launched. Local
  Claude panes learn the switch from a process-local `SessionStart` hook keyed to the
  pane; directly launched Codex panes learn it from a later OSC title. Both are accepted only after the
  new UUID's own on-disk session proves it real and no sibling pane already owns it —
  terminal titles carry no sender identity, so an unverified one cannot rebind a pane.
  A Claude conversation is matched by UUID across Claude's whole store rather than only
  the pane's own directory, so one moved by `/cd`, a worktree change, or a `/resume`
  that reached into another project is still found and still resumes; it has to sit
  directly inside that store, which is what stops a stray path from rebinding a pane,
  and `/clear` or a fork may announce its new UUID before Claude has written the first
  record. When Claude Code moves a conversation to a background session
  (`/background`, or the left arrow on an empty prompt), it goes on there under a
  new UUID, and the pane follows it: within thirty seconds while muxel runs, or at
  the next launch. The pane reads that from the end of the old transcript, so a
  Claude version that stops noting it there leaves the pane where it was. It also
  stays there when another pane has the new conversation, while Claude can't open that
  one (before its first message only the background session has it), and when you went
  back to the old one with `/resume`, also after muxel was closed. `/background` ends
  Claude, but the pane stays open, also with **Close a pane when its process exits**
  on, and Restart opens the conversation in it. A pane
  whose conversation is in a background session opens it with `claude attach`,
  with the flags the session already has. If that fails, the pane says so and
  Restart resumes the conversation in the pane instead. Closing the pane leaves
  the session running; `claude agents` lists it. A `/fork` copy runs in a background
  session too, and leaves the pane in the original conversation. A `/clear`,
  `/resume` or `/branch` inside a background session isn't followed. Restart opens
  the session itself. If that fails, or once Claude no longer lists it, Restart opens
  the conversation from before.
  A Codex pane stays tied to its own directory. Remote Claude panes keep their
  starter binding. Claude bindings save the exact transcript path. Launch checks that
  path once and reads its current working directory on a worker; a pending hook's
  validated cwd still takes precedence for that launch. Legacy or moved
  transcripts share one fallback search per launch batch, with the found path saved
  for later launches. Launch preflight lists the hook directory once per batch and
  reads only panes with a pending record. Read-aloud and control reads use the saved
  transcript path. Recurring Codex rollout discovery, Claude hook validation and
  Grok's process lookup run in the background. A newer Claude hook supersedes an
  older pending launch, and consumed hook records cannot revive a discarded or
  expired conversation. A missing Claude store permits fresh launches; a hook
  record read error affects only that pane; an error listing the hook directory
  refuses the batch. Preset edits during restore continue the
  launch automatically. Each pane keeps one pending lookup across pop-out and
  docking. Failed Codex hints retry with a delay that grows from
  one to thirty seconds, even while the day directory changes. A sibling-owned
  tmux title is reread under backoff so a later unowned title can bind; its
  rollout validation is cached only while the same sibling owns it. Other
  sibling-owned hints wait until ownership or binding changes. Launch,
  directory, hint or binding changes reset the delay. The name index is reread
  in full on a worker when its size or modification time changes; unchanged
  indexes take one stat. A Claude pane reads its hook record when a watcher on
  the hook directory reports it written, so `/clear` or `/resume` rebinds at
  once, and otherwise every thirty seconds, for events a watcher loses. A
  record that can't be adopted or read yet is retried every two seconds. Where
  the watcher can't start, reports an error, stops, or loses its directory (it,
  or the directory above it, was removed or renamed), Claude retries
  unresolved results with backoff, as Grok does, for the rest of the run.
  Discovery continues in popped-out terminals. A result applies only when
  the pane still has the same launch, binding and directory, and no sibling owns it.
  On Windows, an accepted Grok conversation stays reserved to its pane even
  while its metadata save is pending.
  A saved Claude conversation is abandoned only once muxel has confirmed its
  transcript is really gone — a session store it couldn't read leaves the pane's
  resume id alone — and the pane then quietly starts fresh.
  A saved Codex conversation is abandoned when its validated saved rollout
  path and compression sibling are both absent or non-files, when a complete walk
  of the rollout store does not find it, or when Codex itself reports that the
  exact resumed ID is missing soon after launch. Under local tmux that message
  leaves with tmux's screen, so a `codex resume` whose rollout muxel could not
  confirm, launched into a tmux session that was not running, counts as failed
  when its client exits cleanly within ten seconds: the pane starts fresh
  instead of closing. Such an early exit cannot be told from any other early
  Codex exit there, so it gives up the unconfirmed id. Reattaching a running
  session, a confirmed rollout, and remote panes keep close-on-exit; a remote
  resume is never checked locally, and telling its failure from a quick quit
  would need another round trip to the host. An invalid path, unreadable or
  missing store, unfinished walk, or other early failure keeps the id and
  attempts resume.
  A conversation of any other agent that muxel can't look up is given up once the
  agent has ended soon after launch, with an error or with "No conversation found".
  While it runs, the words on its screen don't count: they can be from the
  conversation.
  Remote Codex panes never check the local session store. Archived Codex sessions
  require unarchiving in Codex before they can resume.
  Before a local Claude relaunch, pending hook records are handled through the
  newest binding before resume arguments are chosen. If a recovered binding
  cannot be saved, or a pending record cannot be read, launch stops and the
  record remains available for retry; failing only to remove a record whose
  binding was saved is logged and the pane launches, unless a newer record waits
  behind it. A record that can't be adopted yet (a `/clear` before Claude
  creates its project directory) is kept and retried until it validates or a
  newer one replaces it, as long as the process that wrote it runs: a relaunch
  that starts a new process drops it, while reattaching a live tmux session
  keeps it.
- **Broadcast** — `Ctrl+Shift+I` opens a broadcast bar; type a line and Enter (or
  Send) writes it + a newline to every agent pane in the active project at once.
- **Speech-to-text dictation** — a toolbar mic button (or `Ctrl+Shift+M` to
  toggle, or hold `Ctrl+Shift+H` to push-to-talk) records the microphone and
  types the transcript into the prompt of the agent that was **focused** when you
  began, left unsubmitted so you can review before pressing Enter (or enable
  auto-submit). Going to another
  app while you hold the key ends the recording once you've been away for about
  half a second, and so does clicking Settings in its own window or a popped-out
  pane. Switching workspaces, or deleting the one you're in, drops what you said,
  also while it's being transcribed. Opening the workspace selector drops a
  recording, since nothing there shows that the microphone is on. Two engines,
  chosen in Settings → Dictation: **Local** runs whisper.cpp entirely on your
  machine (the model downloads once on first use), or a **Provider** — any
  OpenAI-compatible `/audio/transcriptions` endpoint (OpenAI, Groq, a self-hosted
  server) via a base URL + model + API key stored in the OS keychain. Provider
  mode uploads your recorded audio to that endpoint; local mode never leaves the
  machine. A server that stays silent for five minutes ends the dictation with an
  error and loses the recording. macOS asks for microphone permission on first
  use. If the mic can't be used you're told as soon as you press the button, rather
  than after speaking: no input device says so plainly, and a *blocked* mic (which
  macOS otherwise reports only as silence) comes with an **Open Settings** button
  that opens the OS microphone privacy screen. The words go to the agent you spoke to,
  or to another one you pick before you stop. A plain click picks one. A click with
  the link key (`Ctrl`, or `Cmd` on macOS) is for links and picks nobody, unless you hold
  that key to talk, as part of `Ctrl+Shift+H`: then a click picks the agent, and opens no
  link. If you are somewhere else by the time
  they are there, as in a search or a file, the keyboard stays with you. If your agent
  has ended, or doesn't run yet, no other one gets them: they wait in Notifications,
  with a **Copy** button, until you dismiss them. If it fails while another window than
  the main one is in front, Notifications says so too. Dictation settings disable **Local** when
  the build omits the default `local-whisper` Cargo feature or runs on Windows
  ARM64. Choose **Provider** explicitly to dictate in those builds.
- **Spoken wake command** — an opt-in toggle in Settings → Dictation: say the wake
  phrase (default *"wake up daddy's home"*) into the mic and muxel walks every
  agent pane of every project in turn, relaunching each one whose process isn't
  running, then lands back on the pane you started from. Nothing is drawn over the
  workspace — the sweep moves through the real panes, so you watch them come back.
  A pane detached from its tmux session goes back to it, also when tmux has been
  turned off since. Panes still running are left untouched, and the transcript that triggers it is
  treated as a command: it isn't typed into any agent. Matching ignores case,
  punctuation and surrounding filler, so however whisper hears it ("Wake up,
  Daddy's home!") it fires; the phrase itself is editable. A project shown in a
  second window keeps its own focus — its dead panes are relaunched without
  stealing it. The result lands in the notifications feed either way.
- **Spoken report** (optional) — with the wake command on, a second toggle has muxel
  greet you with what it found ("Good evening. Two agents are offline. Bringing
  them back online.") and sign off when the sweep finishes ("All systems online.
  Standing by."). The greeting is timed to land before the panes start moving. Turn
  it off and the wake command runs silently.
- **Read aloud (accessibility)** — a speaker button in the toolbar (or
  `Ctrl+Shift+R`, or *Read the last reply aloud* in the `Ctrl+P` palette) reads the
  **focused** agent's last reply out loud. It reads only the model's own words — its final message (usually the summary of what it did) by
  default, or the whole last turn — and **never code**: fenced blocks, diffs,
  commands, tool calls and their output are skipped, and markdown, emoji and
  symbols are flattened so nothing is read out as punctuation. For a local Claude
  pane the reply comes from Claude's own session transcript, so it's exact even
  after it has scrolled off screen; for other agents (Codex, Gemini, …) muxel finds
  it in the terminal's scrollback, which muxel keeps 10,000 lines of per pane. When
  there's nothing to read, it says so out loud, so the button is usable without
  looking at the screen.
- **Pause, resume and start over, per pane** — every agent pane has its own
  read-aloud controls in its header (and the toolbar's act on the focused pane):
  the speaker reads, then becomes **pause** / **resume**, with **start over** and
  **stop** beside it. Each pane keeps its own place: reading another pane pauses the
  one speaking, which resumes where it left off — at the start of the sentence it
  paused in — whenever you come back to it. A tab being read shows a speaker (or
  pause) badge that pauses or resumes it without switching to it. `Ctrl+Shift+R`
  reads / pauses / resumes the focused pane, `Ctrl+Alt+R` starts it over, and
  `Ctrl+Alt+S` stops whatever is speaking; all three are in the `Ctrl+P` palette.
- **Read Aloud settings** — Settings → Read aloud: show or hide the read-aloud buttons;
  final message vs. whole turn; **auto-read** when the focused pane's agent (or any
  agent) finishes, queued one reply at a time (shells are never auto-read, nor is a Codex
  that muxel started in tmux, where the screen can be another window's, nor another
  agent there while a window or a zoomed split is in front of it); say the
  agent's name first; a length limit (about 30 s / 1 min / 3 min) that stops at the
  end of a sentence; say "link" instead of spelling out URLs; say only a path's file
  name; read tables row by row or skip them; and the voice itself (below).
- **The voice** — Settings → Read aloud picks the synthesizer, in the same three
  flavours as dictation:
  - **System** (default) — the voice the OS already ships (`say` on macOS, SAPI on
    Windows, `spd-say`/`espeak` on Linux). No model, no key, no network, works on a
    fresh install. Pick any installed voice from a list of those in your UI language
    (macOS and Windows; on Linux, type its name).
  - **Local** — **Kokoro-82M**, a neural voice run on your machine, with six
    English reads to pick from. The model downloads once (~89 MB) the first time it
    speaks and nothing leaves the machine after that. Speech is streamed a sentence
    at a time, so it starts talking in about a second. Only in builds made with the
    `voice-local` cargo feature.
  - **Provider** — any OpenAI-compatible `/audio/speech` endpoint, reusing the base
    URL and keychain API key the Speech section already stores; the voice and model
    (e.g. `onyx` / `tts-1`) are yours to set. What it reads is sent to that endpoint.

  A **speaking rate** control (0.5×–2×) applies to the System and Provider voices,
  and a **Test voice** button speaks a sample line. Every engine degrades rather than
  fails: a provider that errors, a model that won't download, or a machine with no
  audio device at all falls back to the system voice, and failing even that, stays
  quiet. (The local voice, like local whisper, is unavailable on Windows-on-ARM; use a
  Provider there.)
- **Shared project memory** — opt-in per project: agents are told (via their system
  prompt) to `grep` and add durable lessons to a `.muxel/MEMORY.md` file shared
  across every agent and run in that project. muxel creates the file, git-ignores
  `.muxel/`, and works for local and remote SSH projects (the file lives in the
  project's working dir on whichever host). Local agents also get its path in a
  `MUXEL_MEMORY_FILE` env var. Enable it on a project in Settings → Projects; a
  memory button on the project row opens the manager. Plain
  shells are skipped.
  Settings → Projects → **New projects** can turn it on for every project added later.
- **Self-maintaining memory** — each fact is one `##` section carrying a machine
  meta line (id, dates, tags). muxel maintains the file **on its own**, with or
  without the memory panel open: a section an agent adds is stamped within about a
  minute of being written (local projects; remote ones within ~10 minutes of an
  agent's turn ending, or at the daily pass), and every memory-enabled project is
  maintained once a day. It keeps the file **newest-first** (📌 pinned entries on
  top) and **auto-purges** un-pinned entries 30 days after they were added; a safety
  cap of 200 un-pinned entries evicts the oldest first, never an arbitrary pick among
  same-day entries. A file that can't be read is reported, never treated as empty,
  so nothing is saved over it. A legacy flat `MEMORY.md` is imported, not lost, on
  first open.
- **Memory panel** — the project row's memory button toggles a docked, resizable
  second-sidebar panel (like the file browser, sharing its slot; width persists per
  workspace): search/grep the entries, add one (title + note + tags), pin/unpin
  (pinned entries are exempt from purge and cap), delete (with confirm), or open the
  raw `MEMORY.md` in the editor. Each change is applied to the file as it is on disk
  when saved, so sections agents added while the panel was open are kept. Entries
  load and persist over SSH for remote projects too.
- **Accomplishment log** — opt-in per project (Settings → Projects): agents are told to append one line to `.muxel/ACCOMPLISHMENTS.md` each
  time they finish a feature, fix, refactor, or perf/docs/test improvement —
  `- date | type | summary | agent | #key` — with a shell append, **never reading the
  file**, so logging costs agents almost nothing. **Entries can be corrected**: if a
  result later changes (more got fixed, part was reverted), the agent appends a
  line with the same `#key` (grepping for it if needed, still not reading the file)
  and muxel folds it into the original, which keeps its date and shows "updated"
  with the correction's day. muxel fills in the agent's name, stamps undated lines,
  keys unkeyed ones (so any entry can be corrected), drops duplicates, and prunes
  entries whose last change is older than the history window
  (**14 days** by default, 1–90 in Settings → Projects) **on its own**: a background
  pass maintains every log-enabled project once a day (at startup and after each day
  rollover), with or without a view open, and changing the window re-prunes them
  all. Remote projects are maintained once their host is connected (pruning never
  opens a connection by itself). muxel rewrites the file only when something
  actually changes. Works for local and remote SSH projects; local agents also get
  the path in `MUXEL_ACCOMPLISHMENTS_FILE`.
  Settings → Projects → **New projects** can turn it on for every project added later.
- **Accomplishments panel** — a check button on the project row opens a docked,
  resizable panel (sharing the file-browser/memory slot) listing the log by day,
  newest first, with colored type tags, per-type totals, search, delete, and a
  quick-add box (`fix: what was done`). It updates live while open: local logs are
  watched by file stamp, and remote ones refresh when an agent finishes a turn.
- **All-projects accomplishments** — the title-bar check button (or the palette's
  "Show accomplishments") swaps the pane area for an overview of every log-enabled
  project, grouped by day and then project, with type and project filters and
  search. It can **pop out** into its own window, to keep on another monitor.

- **Reminders** — opt-in per project (Settings → Projects, or **New projects** to turn
  it on for every project added later): when you ask an agent to remind you of
  something, it appends one line to `.muxel/REMINDERS.md` —
  `- YYYY-MM-DD HH:MM ±HHMM | message | agent | #key` — with a shell append, never
  reading the file. The time carries its UTC offset (agents compute it with `date`), so
  a remote host in another zone still means the moment you meant. Appending the same
  `#key` again moves a reminder, and `- cancel | #key` removes it. muxel folds those,
  keys and sorts the file soonest-first, and keeps any line whose time it can't read
  (flagged in the panel) rather than deleting it. Works for local and remote SSH
  projects; local agents also get the path in `MUXEL_REMINDERS_FILE`. Plain shells are
  skipped.
- **Reminder alerts** — watching costs almost nothing: each second muxel only compares
  the cached due times against the clock; local files are `stat`ed every 15 s and
  re-read only when they change; remote files are re-read when an agent finishes a
  turn there (and once a day while the host is connected), never over a connection
  opened just for reminders. Right before a reminder rings, muxel re-reads its file
  once so one cancelled elsewhere doesn't go off. A due reminder alerts with a
  **popup** in muxel that brings its window forward, or a **desktop notification**
  (Settings → Notifications → Reminders), and optionally a sound that **repeats until
  you stop it**. What you were typing in another program when the popup came forward
  doesn't end up in a terminal. Esc hides the popup, a moment after you stop typing. Each
  reminder can be **dismissed** (its line is removed from the file; in the popup only with
  the mouse)
  or **snoozed** 5 min, 15 min or 1 h; **Silence** stops the sound and keeps the
  reminder. A bell in the title bar (shown while any project has reminders on) opens
  the all-projects Reminders view; while anything is due it turns into an alarm showing
  how many, which reopens the popup, with a button beside it to silence the sound. A
  reminder that came due while muxel was closed goes off at the next launch.
- **Reminders panel** — a bell button on the project row (also "Open reminders" in its
  right-click menu and the palette) opens a docked, resizable panel (sharing the
  file-browser/memory/accomplishments slot) listing the project's reminders soonest
  first with their time and how far off it is, highlighting due ones with
  dismiss/snooze, plus delete and a quick-add: a message and a time like `15m`, `2h`,
  `14:30`, `3pm`, `tomorrow 9am` or `2026-12-01 09:00`. It can open the raw
  `REMINDERS.md` in the editor.
- **All-projects reminders** — the hotbar's **Reminders** button (or the title-bar bell)
  swaps the pane area for every reminders-enabled project's reminders, grouped by
  project, soonest first, with the same dismiss/snooze/delete and a quick-add that adds
  to the active project.

## Skills

- **One skill manager for every agent** — Settings → Skills lists the Agent
  Skills (`SKILL.md` folders) that each installed agent can use: Claude Code,
  Codex, opencode, Amp, Grok, Antigravity (`agy`), pi, Oh My Pi (`omp`), Hermes,
  Gemini CLI, Cursor, Copilot CLI and Factory Droid. Agents count as installed
  when their program is on `PATH` or their config folder exists. Each skill
  shows the icons of the agents that load it, its description, source, license
  and every folder it's installed in.
- **This computer, SSH hosts, user or project** — the Machine picker switches to
  any saved SSH host (one connection over its existing ControlMaster; Windows
  hosts included), and the Scope picker switches between user-level skills and
  one project's (`<project>/.claude/skills`, `.agents/skills`, …).
- **Install from GitHub** — enter `owner/repo`, `owner/repo@skill`, a GitHub URL
  (also `…/tree/<branch>/<folder>`) or any git URL. muxel clones it with your git
  login, finds its skills the way the `skills` CLI does (`skills/`, agents'
  skills folders, Claude plugin marketplaces), and previews each with its
  license, a warning when it ships scripts, and whether it replaces one you have.
  A search keeps running when you switch machines or projects. The preview
  checks only missing skills you haven't explicitly unchecked.
- **For all agents or only some** — an install targets every detected agent or
  the ones you pick. One real copy is kept (in `~/.agents/skills` when every
  agent that reads that folder is included, as the `skills` CLI does) and the
  other agents get a symlink to it (a copy on Windows). Each skill's **Available
  to** switches move it between agents later; since several agents also read
  each other's folders, the page shows who will actually see it.
- **One-click recommended skills** — curated installs grouped by Security
  (Cloudflare's security audit, Trail of Bits' differential review, supply-chain
  auditor and Semgrep rule creator), Workflow (Superpowers and its debugging,
  TDD and brainstorming skills), Building (Anthropic's skill creator, MCP
  builder, frontend design, web app testing) and Documents (PDF, Word, Excel,
  PowerPoint).
- **Updates and removal** — **Check for updates** compares each skill's git tree
  with its repository (one clone per source) and marks changed ones; **Update**
  rewrites it in place. **Remove…** deletes a skill from every agent's folder.
  Skills synced from claude.ai and those bundled with Codex, Grok, Antigravity
  or Hermes are never changed; they're hidden from the list until you click
  **Show built-in**.
- **Works with the `skills` CLI** — muxel reads and writes the CLI's
  `~/.agents/.skill-lock.json`, so skills installed by either tool show their
  source and update in both; muxel also keeps a `.muxel-skill.json` record in
  each skill it installs, which travels with project and remote installs.

## Agent status

- **Program Status Protocol** — direct PTY panes answer an OSC 7501 capability
  query before a following DA query. Claude, Codex, Grok, Muse and Antigravity
  panes take their reports as status. Working, blocked (including permission, question, or
  auth kind), and finished states come from the agent while its root report is
  current; a shell, opencode or Amp pane ignores reports, since anything printed
  there can carry one. A blocked prompt on screen or in the agent's title still
  shows **blocked** while the report says Working. A finished Codex turn also
  reaches **done** when its submitted Working turn reports Idle; protocol `error`
  uses the existing **done** badge with its error source retained. A Working
  report before any prompt while the launch starts up, such as Codex's while it
  resumes a session, keeps a restored **done**. Past the startup wait, a Working
  report is a turn even when muxel typed nothing, so a turn started by another
  session's message, a scheduled wakeup or a remote prompt shows **working**
  and counts as work. Clear, provider switch, shell prompt,
  process exit, or relaunch returns an unfinished pane to its existing fallback
  detection. Both local and remote tmux panes continue using that fallback
  because tmux does not forward OSC 7501 reports. Once Claude has reported in a
  launch, its glyph-less title names the pane for the rest of that launch without
  supplying lifecycle status; a title in the current root report takes precedence.

  Local Codex panes stay **working** while a direct child agent is running, for
  up to three hours after the foreground reply. muxel checks uncompressed session
  logs and allows five seconds for the parent to wake after a child finishes.
  Only a confirmed running child delays completion. An incomplete read leaves
  the last confirmed state alone. A pane without children finishes immediately.
  After `/resume`, only children of the newly validated conversation count, even
  when tmux keeps the same terminal session.

  An Antigravity Working report after Enter can confirm `ctl send`.
  With no reports, as under tmux, an Antigravity pane reads its footer instead:
  **working** while `esc to cancel` sits under the composer, **done** when the
  turn ends, and blocked at a trust, command, file-edit, or question card, with
  or without a custom status line under the footer. Its idle screen's periodic
  repaint no longer reads as work.
  Windows installers, portable zips, and in-app updates include Microsoft's
  OpenConsole host so direct panes can receive these reports. If Windows rejects
  creation of the bundled console, muxel retries with the built-in host; set
  `MUXEL_SYSTEM_CONSOLE=1` to force the system host from startup.
- **Real lifecycle badges** — each pane shows **working**, **idle**, **blocked**,
  or **done**, color-coded (blue / gray / amber / green) on the tab pill, sidebar
  icon, dashboard, and notification dots. A **done** you haven't looked at stays
  bright green; once you focus its pane, its sidebar and dashboard icons dim and
  its sidebar pill turns to a green outline, so unread finishes stand out. A pane
  whose program crashed, was killed or gave no exit code shows an amber **ended**
  there instead, and the tray menu says the same. While muxel reconnects a pane it
  stays **done**. Screen checks, markers included, skip
  Claude's input box, so a typed or pasted draft doesn't set a Claude pane's
  status, while permission forms and hints outside the box still do. The box is
  still found when Claude draws its usage notice into the box's top rule, and
  after the notice leaves that rule cut short. A draft can
  still count, as before, where muxel can't pick out the box whole: a rule drawn
  below it, a draft line that lands on the box's edge, or bash mode's `!` prompt.
  Grok's unanswered question card reports **blocked** in a pane without a tmux
  status bar. A Codex approval or question, and a Claude form with numbered
  choices, reports **blocked** from the screen as well, for a pane whose tmux passes
  on neither their status reports nor their titles. That includes a question with
  several to tick and a plan to approve, whichever choice the cursor is on. A menu you
  opened yourself, such as Claude's `/model`, isn't taken for one. A marker-based agent
  whose turn finishes is held at **done** until the agent works again — even if it never rang the bell —
  and that completion survives a muxel restart. Focusing the pane marks its
  notification read without rewriting lifecycle state or age. Sidebar badges include
  coarse age while work is blocked or done, show recent idle activity briefly
  (`idle · 12m`), omit ordinary middle age, and call out panes idle for three days
  or more (`stale · 4d`). Long pane titles ellipsize before the badge instead of
  pushing status out of the sidebar. Title-derived lifecycle and automatic-name
  updates on known agent panes are accepted only from that provider's semantic
  title shape; existing marker, bell, and process-exit signals still apply.
  Provider-owned screen rows can add precise state that titles omit: Claude
  permission forms report **blocked**. Subagents listed by Claude's footer or
  Grok's panel hold a finished turn at **working** (`working · subagents`) for up
  to three hours, with no done alert or Recent move until the listing clears; a
  released turn isn't held again until new foreground work runs. Shell and monitor
  listings show beside the status (`done · 3m · 1 shell`) without delaying
  completion. Grok's task, watcher and subagent counts work with both square
  and rounded input boxes, including with a custom status line.
  Older Claude's `command still running` row reads **working** unless
  a current empty footer is drawn below it. Closing a pane asks while anything is
  listed, `ctl status` and `ctl wait` report it as `background`, plain `ctl wait`
  waits out subagent holds (`--turn` doesn't), and `ctl send` still delivers to a
  held pane once its status belongs to the current conversation.
  When Claude leaves a shell running and still reports **working**, muxel shows
  **done** after three seconds with a finished reply above the live prompt
  and no interrupt hint in its footer. A report, Enter or a covered prompt
  restarts those three seconds. Returning to the bottom of scrollback checks
  again even if Claude has gone quiet. The same finish can return without a
  second alert. Two identical replies count separately when work was visible
  between them.
  Claude's visible foreground progress row also preserves **working** when a
  narrow tmux pane truncates the usual interrupt marker. Brief
  Grok redraw gaps do not forge completion. Panes judged by output activity
  (shells, and agents whose titles can't be read) ignore a tmux status bar's
  repaints, so its clock turning over doesn't flash an idle shell to **working**.
  Ambiguous waiting rows do not claim
  active work. tmux keeps an agent's title to itself, and Codex tells its state nowhere
  else. So for an agent that muxel started in tmux, muxel turns `set-titles` on, locally
  and on a host, and Codex's **working**, **blocked** and **done** show there as they do
  without tmux. It's always the title of the pane the agent runs in, also while a split
  has the focus. In front of it tmux writes where that pane is on the screen, so muxel
  reads the agent's own pane and not a split beside it, for the state as for `ctl show`
  and read-aloud. While another window, a zoomed split or tmux's copy mode covers the
  agent, the pane keeps the state it had, until the agent's title tells a new one.
  Both options are set for that session alone, where they take the place of your own
  `set-titles` and `set-titles-string`. No other session's options change, and a session
  that you made yourself and imported keeps its own, unless you have linked or moved a
  pane that muxel started for an agent into it. With options of its own muxel reads the whole
  screen, as it does while the window is larger than the pane. The session's number and
  name go in front, too, so that muxel knows whose title it is: if you switch that tmux
  client to another session, the pane keeps the state it had until you switch back. But if
  that session sends no title, which is tmux's default, muxel reads its screen as the
  agent's. If you turn `set-titles` off by hand while the agent runs, or set a
  `set-titles-string` of your own, muxel goes by what tmux told last until the pane
  attaches again. A second terminal that you attach to the session shows all of that in
  its title. Such a title only sets what you see: it doesn't confirm a `ctl send`, muxel
  doesn't take the conversation from it, and closing the pane asks whatever it says. A
  question that only the title tells of, or that something covers in tmux, opens no `ctl
  answer`. If an agent ends beside a split in the middle of a turn, the pane reads
  **idle** and `ctl` calls it `exited`. Local Codex `/rename` values are read
  from its session index by the pane's captured session UUID. The index is checked
  for changes and reread in full when it changes; truncating it rebuilds the names. Child commands
  such as `npm` cannot replace the session name or forge a title-derived state
  transition. Remote Codex panes retain the provider's structural title fallback.
- **Per-agent detection markers** — status is inferred from on-screen TUI markers
  (e.g. Claude's "esc to interrupt" spinner, a permission prompt), with built-in
  defaults per agent and **editable working/blocked markers per preset**. On a
  Claude pane, built-in and edited lists alike match outside its input box,
  alongside Claude's own status-row and permission-form parsers. On a Codex pane,
  markers added to its preset skip its editor, from the `›` prompt down to the
  footer below it, so a draft can't match them even while the cursor is hidden;
  without that footer, as in a menu, the whole screen is read. The status row
  reads Working on every frame of its spinner, with or without an arrow before the
  token count, so a remote Claude pane doesn't flash Done between frames.
- **Heuristic fallback** — agents without markers fall back to bell + output
  activity. They reach **done** only from the bell or process exit, never from a
  quiet spell — so an incidental redraw (e.g. a focus repaint when you click the
  pane) can't fake a finished turn.
- **Event-driven status snapshots** — terminal output, semantic titles, bells,
  process exit, resize invalidation, and exact quiet/debounce deadlines update one
  per-launch runtime snapshot. Sidebar and render reads never rescan the terminal
  or mutate lifecycle state. When an agent switches conversations in place (a
  `/resume`), evidence from around the switch can't complete a turn or notify:
  the pane shows the agent's current state until the new conversation's own
  evidence arrives, and the Enter that picked the conversation doesn't count as
  a turn in it. During uncertainty, `ctl` treats the pane as Working: ordinary
  sends are refused and `wait` keeps waiting; `send --force` retains its override.
  If no fresh evidence arrives after the switch, a timer settles an idle pane
  so it accepts sends again; an old prompt or
  activity row still on screen stays uncertain until it goes or a new title
  confirms it.
  An old busy title retires after five seconds of silence when no new submission,
  fresh title, screen marker or bell sustains it. This returns to Idle without
  reporting a completed turn.
  A Grok conversation switch releases old loop ownership even if saving fails.
  A confirmed provider switch clears the previous conversation's automatic name,
  including a switch back to the same UUID between reads; a transcript path
  upgrade alone keeps the name.
  Each pane uses its own discovery history, so another pane's refresh cannot
  discard its valid current title.
  The snapshot carries a launch id and
  provider-binding, input and sequence revisions; without provider hooks its coverage remains
  explicitly limited to visible terminal evidence.
- **Auto-continue** — an agent that lays out a multi-phase plan sometimes finishes
  the first phase and just stops, waiting, with the todo list still half-unchecked.
  Each agent pane has an **Auto** toggle in its header: while it's on, muxel watches
  the pane and, whenever the agent goes idle with work still to do, types `continue`
  and presses Enter for you. In Claude and Codex, also when you started them from a
  shell or at a host, it types only into an input box that it has read as empty, and
  presses Enter only when its message is all that's in there. So it doesn't answer
  their questions, send a prompt that you're still writing or type into a shell.
  With some custom launchers muxel can't read the input box. Auto still
  protects unsent text and checks the whole screen for a highlighted numbered
  choice before typing and again before Enter. It can miss other questions.
  If it has waited for a minute, a notification says for what, and
  it goes on by itself. Enter follows the text after a short pause, so an
  agent that reads text and Enter arriving together as a paste (pi under Windows'
  console, for one) still submits it. If you press a key in the pane first, or the
  message doesn't show up in the box within about three seconds, there's no Enter,
  and the message is yours to send. Change what it types in Settings → General
  → Auto-continue message (kept to one line; blank restores `continue`), and
  right-clicking a pane's **Auto** button gives that one pane its own, in a popup
  pre-filled with what it types now. A pane's message stays with it, across
  restarts, until the pane is closed; blank goes back to the default. While
  auto-continue is on with a pane's own message, its button reads **Auto\***. It fires when it can see pending work — Claude's `☐`
  checkboxes or an "N pending" count — or when the agent voluntarily stops to check
  in ("My recommendation is to pause here.", "Shall I continue?", "I'd hold here
  unless you want that scaled run."), so a plan keeps moving without you babysitting
  it. "Idle" is judged by the screen going still
  rather than by a status guess, so it won't fire over an agent that's plainly
  mid-work (spinner still turning) even if its "working" marker isn't recognized;
  and the *next* nudge keys off the todo list actually moving, so it follows a
  multi-phase plan even when a phase finishes and the agent re-pauses in a blink. It
  never nudges a genuinely-finished agent, and never answers a permission prompt
  (that needs your real yes/no). In tmux it types only while the agent has the
  keyboard, and not while a split, another window or copy mode has it. If the keyboard
  goes elsewhere before its Enter and isn't back within those three seconds, the text
  stays in the agent's input box. When an agent with work left has waited for the
  keyboard for a minute, a notification says so, and Auto goes on once the agent has it
  back. While Claude says it will continue automatically after a usage limit,
  Auto stays on, sends nothing and doesn't count the pause as a stall.
  If `continue` fires a few times and the screen never changes at all — a dead loop,
  like an agent erroring out the instant it resumes — it stands down on its own and posts a notification rather than
  hammering forever; but an agent that keeps answering with fresh work (even when
  its remaining tasks are blocked on you and no checkbox moves) is left running.
  When the agent says it's out of work it can do ("no responsible work left",
  "nothing further I can do"), auto-continue stops and notifies you rather than
  nudging a finished agent in circles. Runtime-only: it's off again after a restart.

## Git worktrees

- **First-class worktrees** — named, color-coded git worktrees shared by one or
  more panes; toggle "create a git worktree" when spawning. In a remote (SSH) project
  the worktree is made on the host, in `~/.local/share/muxel/worktrees`, where the iOS
  app makes its own. The pane opens once it is there, and leaves you the keyboard if you
  type on meanwhile. When git can't make one, here or on a host, no agent starts and the
  feed says why: a repository without a commit has nothing to start one from, and a
  Windows host can't have one yet. What git has made by then stays, as when its
  `post-checkout` hook fails. In a folder that isn't a git repository, or without git
  on this computer, the agent starts without a worktree.
- **Read-only git displays** — background polling, change counts, branch labels,
  and diffs disable optional git locks locally and over SSH. Reading a pane's
  repository does not refresh its index or contend with an agent staging files.
- **Inheritance** — a new tab or split joins its pane's worktree; a duplicate
  inherits the source's; otherwise a fresh worktree is created (toggle on).
- **Visual coding** — the pane outline + glow tint to the worktree color, a name
  badge on a uniform pane, a per-tab color dot, and a matching dot in the sidebar.
- **Sidebar grouping** — panes are grouped under colored worktree subheaders;
  rename a worktree inline or from the context menu.
- **Dispose flow** — when a worktree's last pane closes (or its agent exits), a
  clean worktree is removed silently unless another local pane uses its folder.
  This includes a Claude conversation that will resume there, even after a move.
  A workflow keeps a clean worktree if someone opened another tab in it.
  For outstanding work a modal offers **Commit & close**,
  **Merge & close**, **Discard**, or **Keep**. Each worktree has a commit message of its
  own. If you keep one, or cancel closing its panes, what you typed is there when muxel
  asks about its files again, until it's committed, the worktree is removed or muxel
  quits. All but Keep also remove files git ignores, including ignored clones.
  After Undo, Discard keeps the worktree if git lists another repository or
  a changed submodule, or if the check fails. Choose **Resolve** to review it
  and discard it immediately. Merge & close needs the
  project on the branch it names and the worktree on its own, and keeps a worktree that
  still holds other work. Commit & close needs a branch checked out in the worktree, to
  hold the commit. Neither commits a conflict that isn't marked resolved.
  A merge that a hook refuses is undone, here
  and in the Changes panel, and what was staged in the project meanwhile stays. If
  undoing it would lose any of that, the merge stays open and the feed names the
  files. Git before 2.33 can't tell the two apart, so there a copy of all that was
  staged goes into the stash. A worktree with submodules is kept, since they can hold
  commits of their own, and so is one whose drive is away. A click on Discard acts
  at once. Pressed with the keyboard it asks once more, since that key can have been
  meant for something else.
- **Unmerged-commit detection** — the dispose flow also catches commits not yet in
  the base branch (not just uncommitted changes), so committed work isn't silently
  orphaned; Merge lands them on the base. It counts those on the worktree's branch
  and on whatever an agent checked out there instead. With no branch checked out in
  the project, they count unless another branch or a tag has them. A worktree git can't check
  is kept, and the feed says why. A workflow run that found no changes checks the
  same way before it removes its worktree.
- **Kept worktrees** — "kept" (detached) worktrees stay in the sidebar and can be
  resumed (spawn a new agent into them) or resolved later. **Resolve…** leaves one alone
  while a pane uses it, also one that is still closing. One on an SSH host is merged or
  deleted from the Changes panel's Worktrees tab.
- **Review workflow** — each worktree of a local project shows its uncommitted-change count.
  muxel looks every ten seconds while a pane in the worktree prints and every thirty
  while nothing does, and at once after a save there, or after Stage, Unstage, Discard
  or Keep. A collapsed project's worktrees are counted when it's opened again.
  Right-click for **View changes** (opens the git-diff pane), **Review** /
  **Security Review** (spawns that runner *inside* the worktree to review its
  diff), **Discard changes** (reset the worktree to its base, keeping it), or
  **Discard worktree** (close its panes + delete the worktree and branch, unless
  git has the worktree locked). A review of a worktree that another window shows
  starts there, and that window comes to the front.
- **GitHub PRs** — when the `gh` CLI is installed, the worktree menu also offers
  **Push branch**, **Create PR…** (push + open the PR-create page), and **Open PR**
  (open the branch's PR in a browser); these run off the main thread and toast the
  result. For a worktree of a remote project, these, **View changes** and the two
  discards do nothing but say that it is on the host.

## Runners

- **One-click task launchers** — predefined runners (e.g. Review, Security Review)
  spawn an agent that auto-types a task prompt. The toolbar "Run task" dropdown
  lists them; click to run, or the pencil to edit one in Settings → Runners. Each
  runner can be configured to open in a **New tab**, **Left pane**, or **Right pane**
  (default), and can optionally mark run-time input as **required** — preventing
  launch until text is entered and auto-focusing the details input box when opened.
  The dialog's details field has the keyboard: Enter runs the task (once required
  input is present), and Esc closes the dialog and gives the keyboard back to the
  pane you were in. Details you cancelled are still there when you open the same
  task again. Those for an agent that couldn't start, because git made no worktree
  for it, are there when you open that task in the same project.
- **Built-in reviews that don't edit unasked** — the built-in Review and Security
  Review prompts tell the agent not to edit, stage, or commit; cover staged,
  unstaged, and untracked work (or the branch's own commits when the tree is
  clean); and ask for verified findings, worst first, with file:line, a failure or
  attack scenario, and a fix. Security Review ranks its findings in a table with a
  recommendation for each, suggests which to fix, and asks you — then fixes only
  the ones you pick. An upgrade refreshes only prompts you never edited.
- **From the command palette** — a runner picked there runs without details (or opens
  the run dialog focused on the input box when input is required), in the project of
  the window you opened the palette in, also if that has no pane left.
- **Templated prompts** — `{{input}}` is substituted with run-time details.
- **Auto mode** — send a configurable number of Shift+Tab presses (then Enter) at
  startup to reach auto-accept mode.
- **Ephemeral + restore-safe** — on app restore a runner re-types its prompt but
  does not auto-submit. An agent that tmux kept running gets nothing typed.
- **Shared runners** — runners from a team library appear in their own section of
  the "Run task" dropdown (see *Team libraries*).

## Snippets

- **Type saved text into an existing pane** — reusable snippets (a managed list in
  Settings → Snippets) are typed straight into an already-running pane, unlike
  runners (which spawn a new agent). Each snippet records whether it **auto-submits**
  (presses Enter) or just drops the text into the input for you to review.
- **Three ways to send** — the toolbar **Snippets** dropdown, the command palette
  (*Send snippet: …*), or right-click a terminal tab → **Send snippet** (sends to that
  specific pane). The first two send to what ran in the active pane when you opened
  them, or was still starting there. If muxel has seen that end, restart or reconnect
  by the time you pick, nothing is typed anywhere, and the notifications say so.
  Multi-line text goes in via a bracketed-paste-aware insert so it won't submit on its
  own newlines.
- **Shared snippets** — snippets from a team library appear in their own section of
  the Snippets dropdown (see *Team libraries*).

## Loops

- **Scheduled task launchers** — run a saved prompt on a chosen agent in a chosen
  project on a timer: every N minutes, every N hours, or daily at a local time.
- **Runs the agent it names** — a loop keeps its own agent, starting with the one
  selected in the toolbar when you create it, and never runs "whatever is selected"
  when it fires (a shell there would run the prompt as commands). A loop whose
  agent preset was deleted, or one saved as "Current" before this, is switched off
  with a note in the feed instead; its editor opens on the toolbar's agent, so one
  save fixes it. A run task whose preset was deleted says so rather than running
  another agent.
- **Unattended firing** — when due, a loop spawns a fresh agent as its own new
  pane appended at the end of its project's layout, types the prompt, optionally
  sends auto-mode Shift+Tab presses, and respects the agent's startup delay (so
  opencode and Grok work). The pane is **visible but not focused** and never switches your
  active project — a loop firing on a timer can't interrupt what you're typing.
- **Provider startup input** — runners, TypeIn presets and loops type their
  task once the agent's output has gone quiet (or after the preset's startup
  delay), and at the 30-second cap if it never does, for any agent. If Claude,
  Codex, Grok or Antigravity is asking whether to trust the folder, muxel types
  nothing more, leaves the question to you, and a notification says the task
  wasn't started. Answer it, close that pane, then run the task again. A loop
  starts no new run by itself until that pane is closed or 30 minutes have
  passed, but **Run now** works, and that pane stays open even if the loop
  closes panes after a run. A key or paste at the prompt, even an arrow or a
  history search, stops the pending task with one notification. Clicking into
  the pane or navigating a recognized trust or permission card leaves the task
  pending. After you answer with Enter or a numbered choice, the next key or
  paste stops startup even if the card is still on screen. If you only answer
  and the card has cleared when startup is ready, the task goes ahead.
  If you press a key after muxel pastes the task, it leaves Enter to you.
  Other recognized questions still on screen also stop startup. The exception
  is Claude's mode question after muxel's own Shift+Tab, which its next Enter
  answers.
  For an agent that muxel started in tmux, the task is also given up when a split, another
  window or copy mode has the keyboard, which would get the keys. The notification says
  whether the task was typed by then.
  When muxel starts a pane again, after a dropped connection or a restart, tmux may
  still run its agent. That one has had its input, so nothing is typed into it,
  and nothing either if tmux doesn't say.
  A `ctl new --prompt` task is stricter. A Codex that muxel starts directly on
  this computer gets it as Codex's own prompt argument, whatever its footer or
  status line looks like. It counts as submitted once Codex has saved it in its
  own session file, under `CODEX_HOME` where that is set, which takes a few
  seconds from the start of the turn. Codex has 90 seconds, not counting the time
  it says it is starting, as it does while it waits for slow MCP servers. After
  that the task is `unconfirmed`, though Codex may be working on it, so look at
  the pane before sending it again. Codex holds
  the task while it asks about folder trust or a login. muxel answers nothing and
  types nothing, and `prompt_delivery` stays `prompt_pending` with `blocked_by`
  until someone does. Restarting the pane before then loses the task, and
  `startup_error` says so. Closing the pane loses it too, unless Undo brings the
  pane back. So does quitting muxel, and the restored pane doesn't mention it, so
  Quit, Tray Quit and an update's **Restart now** ask first and list the pane's
  startup prompt. A task that quotes such a menu isn't taken for
  one once Codex has named its conversation in the title, which it does before it shows the
  task. Where an administrator's managed config sets Codex's title, it names none,
  and the task stays unconfirmed. Declining trust makes Codex drop the task, which
  muxel then reports as unconfirmed. A first message with other words never counts
  as the task, nor does one in another folder. A task passed this way is part of
  the command line, which other programs on the computer can read while Codex runs.
  `pkill -f` matches those words too: with "restart npm run dev" as the task,
  `pkill -f "npm run dev"` also stops that Codex.
  Codex still has its task typed under tmux or SSH, through a Windows batch
  wrapper, when muxel can't find its program file on Windows, with a permission
  mode picked by Shift+Tab, with preset arguments that bring a prompt, a
  subcommand, or a word after a flag muxel doesn't know, when the task is
  too long for a command line, when it holds a control character other than a
  tab or a line break, when it opens with a slash command such as
  `/review`, which Codex runs only from its composer, and when it opens with `!`,
  which Codex runs as a shell command and doesn't save as a message. A workflow
  step's prompt is typed too.
  A typed task waits for Claude's editable
  composer and bracketed-paste mode, Codex's live editor (under its model
  status line, `? for shortcuts` or context-left footer; the status line may
  open with a model id or with a display name and its effort, `Daybreak Blue
  low`, and may end with Codex's `← for agents` hint; a display name with no
  digit and no effort after it isn't recognised without one of the other two)
  and Ready title, or
  Grok's semantic idle state after its configured startup delay. In a tmux
  pane muxel reads the provider's title through tmux (`#{pane_title}`) while that
  task waits. Codex folder-trust menus receive no
  task input; readiness failure leaves the provider running and reports
  `startup_error` through `ctl status` and `show`. If you have split that tmux
  window, the task goes by the title of the pane the agent was started in. muxel
  asks for that pane's title for the conversation a Codex pane resumes, too. But if
  your tmux config has `set-titles` on and passes the pane's title on, muxel goes by
  that one, and it can be a split's. It doesn't for an agent that it started in tmux. For
  a slash command or `!`
  typed into a Codex that muxel started directly, it adds that a word in front
  sends it as an ordinary task.
  Permission text inside Claude's pasted task does not block its submission.
  `ctl wait` keeps a newly created task pending through startup and paste, then
  confirms submission only from a fresh provider turn (a Working title, or an
  OSC 7501 report of a Working turn begun after the Enter) or rendered user
  row.
  Enter admission alone stays pending. Codex can receive one extra Enter after
  five seconds only if the exact task is visible on one ASCII editor row with
  its cursor at the end and no new user row; ambiguous reflow gets no retry. Task text
  is never pasted twice. Grok and Claude do not inherit that retry. After sixty
  seconds without acceptance, `ctl wait` reports `submission_failed`, with an
  explanation in `startup_error`, unless the task went in (its
  `prompt_delivery` says `enter_admitted`, or `launched_with_task` for one passed
  as a launch argument) and the wait sees the pane working
  or blocked after the failure. That turn may be the task, so the wait follows
  it. It may also be another turn, so `startup_error` stays in the reply. A
  turn seen while the task was still pending doesn't count, and restarting the
  pane ends the wait, since the next agent never had the task. Reconnecting to an
  agent that kept running in tmux doesn't. On a remote host muxel can't tell, so it
  takes the agent for the same one until you restart the pane. A task still to be
  typed when its pane restarts or reconnects isn't sent, and the wait ends as
  `submission_failed`. Providers without
  a verified input/acceptance protocol (including Muse) refuse controller
  startup tasks without typing.
  A task's input stops if the pane is replaced, someone types, the writer fails,
  or readiness times out; it never replays a submitted task automatically.
- **Post-run policy** — leave the agent running, or exit it once it finishes its
  turn (with a max-runtime safety cap). A still-running loop won't stack a second
  copy. Nor does one whose agent may go on in tmux after somebody detached it, the
  connection was lost or the pane was restarted, until tmux says that the session
  has ended, the pane is closed or the cap is reached. Attaching to it again
  doesn't change that, and its pane isn't closed after a turn there. Exiting ends the
  tmux session, so if something else runs there at that moment, such as a split you
  opened, the pane is left open as if you had set that. A loop whose
  agent starts through a deferred launch (Claude's launch check) is tracked from
  the moment it fires and adopts only the terminal that launch installs; if the
  pane is relaunched first or the launch starts nothing, the run ends without
  closing anything. A launch that fails and
  leaves a fallback shell showing the error holds the loop until the runtime
  cap, so a missing program can't open a pane at every fire. A run finishes
  once the agent has been seen working after the loop's prompt (checked every
  second) and is idle again, so a short turn closes an Exit pane at the next
  loop check and later scheduled runs can fire. Working already under way when
  the prompt goes in, such as an agent still starting up, doesn't count until
  it stops. A terminal whose work shows only as output is checked at each loop
  check rather than every second, since a command can print and then run
  silently. A turn shorter than about a second, or one that runs inside
  startup's working, can go unseen and then waits for the cap. An Exit pane stays
  open while something you typed to Claude or Codex there isn't sent, and the loop
  doesn't run again before you have sent or deleted it. At the cap it does, and that
  pane stays. muxel can't read the input box of other agents. For any agent
  that lists background work, Exit waits for that work too. At the 30-minute
  cap the loop can run again and a pane with work still running stays open.
  Cleanup requires current attributable evidence from the launch and
  conversation known before the first submitted turn: the one muxel launched
  the pane into (a Claude loop's minted session id), or the first one an agent
  such as Codex names. A later first identity cannot establish which
  conversation received that prompt. Switching conversations, or reopening
  its pane outside tmux, stops tracking the old run without closing the new one. At the
  runtime cap, uncertain or unidentified runs stop tracking without closing the
  pane, so later scheduled runs can fire. If a prompt preceded the agent naming
  its conversation, even an Exit-policy loop leaves its pane open for a human
  to close.
- **Managed from the main window** — a toolbar "Loops" dropdown lists your loops:
  click one to run it now, the pencil to edit it in Settings → Loops, or "New
  loop…" to create one. Schedules survive restarts (a daily-at whose time passed
  while closed fires once on next launch). Loops fire only while muxel is running.
- **Scrolling dropdown lists** — in the Run task, Snippets and Loops dropdowns a
  long list (private and library items alike) scrolls within up to 60% of the
  window height, while the title and the "New loop…" footer stay in place.
- **Shared loops** — loops from a team library appear in their own section of the
  Loops dropdown, switched off until you turn them on (see *Team libraries*).

## Workflows

- **Author, then reviewers** — define a workflow in the Workflows view or in
  Settings → Workflows: a prompt an author agent runs on a project, followed by up
  to five review steps. Each review has its own agent, model, effort and prompt,
  and checks the author's changes. A step can use a Claude, Codex, Grok or
  Antigravity agent.
- **Fix rounds** — a run may send the author back to fix what a review found, up
  to a number you set (0 to 5) per workflow. If the author is a Claude or
  Codex agent and is asking you something, or doesn't show its input box, the run
  tells you and waits: the fix goes in once you have answered and the author is idle,
  or the run ends at the step's time limit, which counts the wait. Text you leave in
  the author's input box holds the fix back as well. A pane stays open when the run is
  done with it if you typed something there and didn't send it. So does the reviewer's
  if you typed into it after its verdict. If you type after a fix is pasted,
  muxel doesn't press Enter, and the run ends needing your attention.
- **Schedule** — run by hand, every N minutes or hours, or at one or more times of
  day, on the days you pick (single days, every day, or weekdays).
- **Only when changed, and a daily limit** — skip a run when the project's latest
  commit hasn't changed since the last one, and cap how many runs a day may start.
- **Chain after another workflow** — also run after another workflow finishes or
  passes review. A choice that would make workflows run after each other in a
  circle is not offered.
- **Worktree or in place** — each run gets a new git worktree, or works in the
  project folder itself. If git finds no changes while the author has background
  work running, muxel checks again until it finds changes, the work ends or the
  step times out. Changes can go to review with a server still running.
  Even with **Keep panes open**, a server that makes no changes can keep the
  step waiting until its time limit (one hour by default). Cleanup leaves
  panes with background work open, along with an author that has started
  working again or is waiting for an answer.
  A worktree in which a run changed nothing is removed again,
  unless submodules are set up in it, since they can hold commits of their own.
  **Discard worktree…** in the sidebar removes it then. With five worktrees left
  from earlier runs, the workflow starts no more. The feed says so once: merge what
  you need from them, then discard some.
- **Draft pull request on pass** — when every review passes, open a draft pull
  request for the run's changes (a worktree run with at least one review). If a file
  is still in conflict and git finds conflict markers in it, nothing is committed or
  pushed. The run's details in the Workflows view say why a pull request couldn't be
  opened.
- **Task on changes** — when a review still wants changes at the end of a run,
  file a task for it (a muxel Cloud feature).
- **Keep the run's panes open** — leave a run's panes where they are once it ends.
- **Command steps** — beside the agents, a workflow can run shell commands (up to
  ten): install dependencies before the author starts, run the tests before a
  review, publish at the end of a run. Each command runs without a terminal in the
  run's folder (in your login shell on macOS and Linux, in `cmd.exe` on Windows;
  the first line only), and what it prints goes to the next step: to the next
  command's standard input, or, when an agent follows it, into that agent's prompt.
  A command sits before the author (once), before a review step (every time that
  review starts, so again after a fix round), or at the end of the run (once, after
  every review has passed, before anything is published). Each has an optional
  name (the first line of the command stands in for it), a time limit of 1 to 120
  minutes (10 by default) and a switch, **Stop the run if it fails**: off, the run
  goes on and the next step is told how the command ended; on, a failing command
  ends the run as failed. The editor's step list shows the pipeline in the order a
  run does it, commands as rows of their own with a terminal icon; **Add command**
  puts a new one before the step shown, or after the command shown. A command can be
  moved among those that run at the same point, and removing a review step moves
  its commands to the next review, or to the end of the run. The panel shows each
  command as a chip in the same order, lights it while it runs ("Running …" in the
  status line), and a run's history lists each command with its name, how it ended
  (`exit 0`, the exit code, timed out, could not start, stopped), how long it took
  and, when the run is opened, what it printed. A run a command ended names that
  command. Commands synced between your computers arrive with the workflow, which a
  sync switches off on the receiving computer when it adds a command or changes
  what one runs or where, until you have looked at it again.
- **One editor** — a workflow is created and edited in the Workflows view itself:
  **Edit** on a panel, **New workflow** or a starter template opens its editor in
  place of the panels, with a way back at the top and **Save workflow** and
  **Cancel** pinned below. Going back with changes you haven't saved asks first;
  leaving for another view and coming back finds the editor as you left it. Edit one
  step at a time; a save with a problem stays open and says what to fix first.
  Duplicate copies a workflow, switched off. Delete asks first, and is refused while
  the workflow has a run in progress. A new workflow starts on the toolbar's agent,
  or on the first agent that can run a workflow when the toolbar's can't. Settings →
  Workflows has the same editor, beside a list of your workflows with their project,
  schedule, and an "off" mark when one isn't enabled, and saves from its footer.
- **Workflows view** — the hotbar's **Workflows** button shows a panel per
  workflow, each the same fixed size, laid out from the left and wrapping onto the
  next row (narrower only in a window too narrow for one): its project, its
  schedule and when it runs next, its steps (agents, with the model a step
  overrides, and commands) as a row of chips in the order a run does them, the run
  in progress with its phase and how long it has run (or "Waiting on you" when its
  agent needs input), the last result with when it ended and what it changed, and
  the runs before it, each opening to its steps. Workflows that need you come
  first, and the button counts them. The panel's outline says how it stands, in
  the colours the panes use for their agents and heavier than the plain line (the
  panel never changes size for it): the theme's working colour while a run's step
  works, its warning colour while that step waits on you for a permission or a
  question, its danger colour when the last run failed or needs you, warning when
  it still wanted changes, and its success colour when it passed, each until you
  dismiss it. The chip of the step concerned takes the same colour: the step that
  is running or waiting, the agent step or command that went wrong, the review that
  still wants changes. **Run now**, **Stop** (asks first), **Open pane**, **View
  changes**, **Open PR**, **Dismiss** (for a result that needs you, and for one that
  passed) and **Edit** (which opens the editor in this view) sit on the panel, a
  switch turns its schedule on or off, and **Pause all** holds back every
  schedule. A workflow whose project is open in another workspace is shown dimmed
  and read-only, below the rest.
- **Starter templates** — four ready-made workflows to start from: Nightly test
  fixer, Dependency update, Docs drift check and Security sweep. Pick one from
  **From template** in the Workflows view's header, or from the list on the view's
  empty page, and its editor opens in the view; or from Settings → Workflows when no
  workflow is selected, and it opens there. It is added to the active project
  switched off, with the toolbar's agent as its author and its reviewer (the first
  agent that can run a workflow, for both, when the toolbar's can't), to read or
  change before you turn it on.
- **Command palette** — `Ctrl+P` offers *Show workflows (all projects)*, *New
  workflow…* (which opens its editor in the Workflows view), *Pause all workflows*
  (*Resume workflows* while paused) and *Run workflow: …* for each workflow of
  this workspace that has no run going or waiting.
- **From the command line** — `muxel ctl workflow` lists, runs, stops, enables and
  pauses workflows. They run only while muxel is running, in the window that has
  the project open.
- **Team workflows** — with permission to edit team settings, a workflow's editor
  offers **Share with team**. The team's copy has the prompt, the agents, the
  review steps, the command steps, the schedule and the limits, and leaves out the
  project, pull requests, tasks and chaining. Nothing a teammate wrote runs until
  you switch it on, from the team's section of Settings → Workflows (below your own
  list) or from its card, after seeing all of it (every prompt in full, each step's
  agent, model and effort, every command in full under "Commands this workflow runs
  on your computer" with where it runs, its time limit and whether it stops the run
  when it fails, the schedule and limits) and picking a project, an agent for any
  step whose agent you don't have, and whether to open draft pull requests and file
  tasks. It always runs in a new worktree. When the team changes it, it is switched
  off with a notification saying what changed, and stays off until you review and
  switch it on again; a run already going finishes with what you approved. Its
  card names the team and says why it is off, with **Review…** in place of Edit and
  **Remove…** in place of delete (it asks first, and is refused during a run);
  its history and kept worktrees stay until you remove it.

## Chat

- **Chat view** — the hotbar's **Chat** button opens a chat with a model, laid out like
  a web chat: your chats on the left, the conversation and message box on the right. It
  runs the CLIs you have already signed in to (**Claude**, **Codex**, **opencode**,
  **Grok** and **Pi**) in their JSON modes. "Show chat" in the command palette opens it
  too.
- **For talking only** — a chat's model gets no file, shell or MCP tools, and its CLI
  runs in an empty folder. If a CLI reports using a tool it wasn't given, muxel ends the
  reply and names the tool. A chat reads only what you attach.
- **Pick who answers** — choose the CLI, the model (searchable, or type a name with
  "Custom model…") and how much it thinks, under the message box. Models and thinking
  levels come from the CLI itself where it can list them. You can change any of them in
  the middle of a chat: a CLI that is new to it is told what was said before, up to about
  200 KB of the latest messages.
- **Replies** — are shown as they are written, as formatted markdown with highlighted
  code. Code and messages have copy buttons, and a model's thinking folds away. Codex and
  opencode send whole paragraphs at a time, so theirs arrive in larger steps. **Stop**
  ends a reply and keeps what has come. **Retry** answers the last message again, with
  what is picked now.
- **Web search** — a switch per chat, off to begin with, lets the model search and read
  the web, and the reply lists what it looked up. Pi has no web search.
- **Attachments** — attach text files (up to 400 KB each) and images (up to 5 MB) with
  the paperclip, by dropping them in, or by pasting. Grok takes no images here, and
  neither do models that can't see.
- **History** — chats are saved on this computer, in muxel's data folder, and can be
  picked up again after a restart. All workspaces and windows share one list. Search it by
  title or by what was said, and rename or delete a chat from its row. Deleting removes
  muxel's copy; a CLI may keep its own.
- **Its own window** — pop Chat out from its header, or with "Open chat in its own window"
  in the palette, to keep it beside your panes.
- **System prompt** — Settings → Chat sets what every model is told before your messages.

## Team libraries

- **Shared libraries from a git repo** — Settings → Libraries adds a git repository
  by URL (optional branch, editable display name). muxel clones it into its data
  dir and keeps it read-only, using your existing git auth. Selecting a library in
  the list shows its URL, branch, last successful pull, item counts, and any errors
  or skipped items; the list marks a library with an error (red dot) or an
  operation in progress (…).
- **Automatic updates** — each library is pulled with `git pull --ff-only` at launch
  and every 5 minutes. **Pull now** updates it on demand, **Re-sync from
  repository** resets the clone to the remote branch, and **Remove** deletes the
  library. Re-sync first checks the clone (offline, read-only): with no local
  changes it starts right away; otherwise it asks, saying how many modified or
  untracked files and local commits will be lost.
- **One file per library** — a `muxel-library.toml` at the repo root holds
  `[[snippets]]`, `[[runners]]` and `[[loops]]`. An agent is named by its preset
  name; a runner without one runs *Current*, and a loop without one runs the
  preset you pick when you turn it on.
- **In the toolbar dropdowns** — library items appear in the Snippets, Run task and
  Loops dropdowns in a section per library, after your private items.
- **Read-only, with local copies** — library items can't be edited in muxel; change
  them in the repo. **Make a local copy** creates an independent private copy that
  is no longer synced.
- **Safe shared loops and runners** — shared loops arrive switched off; turning one
  on shows its full content and asks for a project, plus an agent from your
  presets if the loop doesn't name one. It switches off again when any field other
  than its name changes. A shared loop never runs on *Current*: if its agent no
  longer resolves (preset renamed or deleted), its next run switches it off and
  says why. A shared runner shows its full prompt for confirmation before the
  first run of each new version.
- **Sanitized text** — the names, texts, prompts and preset names of library items,
  and the parts of a library file quoted in messages, have control characters
  (except newlines and tabs) and invisible formatting characters removed.

## Cloud sync & teams

- **muxel Cloud sign-in** — Settings → muxel Cloud signs in to an optional paid
  account at cloud.muxel.sh. You can confirm the computer in your browser with a
  short code, or paste an API key from the panel. The first sign-in creates the
  account's encryption keys and shows a Recovery Key once. Another computer
  unlocks with that key, and you can replace the key later. The token and the
  unlock key live in the OS keychain. A locked keychain is reported and never
  treated as being signed out. Each `--user-data-dir` profile has its own
  keychain entries.
- **End-to-end encrypted settings sync** — runners, loops, workflows, snippets,
  hosts and identities (never passwords or SSH keys), appearance, keybindings
  and tasks sync between your computers. Each category can be Off, Upload,
  Download or Both. Items are encrypted and signed on the computer before
  they're sent, so the server can't read their contents (it does see metadata
  such as sizes, timestamps and team names). Presets travel by name and loops
  and workflows by project (git remote). A loop or workflow that arrives from
  another computer starts switched off. A workflow's on/off switch and its run
  history stay on each computer, and an update that changes where or how a
  workflow runs (it could now do more, or its project isn't on this computer)
  switches it off there until you look. If the muxel Cloud server doesn't take
  workflows yet, they stay on this computer and the Cloud page says so.
- **Multi-window safe** — one window per profile runs the sync (Sync now; the
  check interval is adjustable). Every window saves settings through a
  per-item three-way merge with `config.toml`, and reloads when another window
  saves. A stale window can't revert pulled changes, and pausing sync in any
  window pauses it everywhere, stopping a sync already under way before its
  next request. Replacing the Recovery Key and Export my data still work
  while paused, since you ask for each one; signing in or unlocking switches
  sync back on. Workflows are picked up between windows with or without an
  account: one saved or pulled in a window appears in the others within a
  second, and a window never writes an older list over it.
- **Lost settings aren't deletions** — when `config.toml` is damaged or missing
  and muxel saves default settings in its place, sync doesn't delete what they
  lack from your account or your other computers. The next sync reads it back, as
  on a new computer: loops and workflows arrive switched off, and a synced option
  replaces one you changed meanwhile. If you put the repaired file back after such a
  sync, it neither deletes nor reverts what was synced since. Another window that still has the settings keeps them and
  saves them again, and a window left on the defaults then saves and syncs nothing
  until you start it again, which the feed tells you.
- **Teams** — the Cloud page lists your teams and your role in each. It says
  when you're waiting for a team admin to approve you and share the team's
  keys. When a member loses a role's access, the next admin sync rotates that
  key, so they can't read anything shared afterwards, and their muxel drops
  the team's shared settings. What they shared stays with the team: the muxel of a
  teammate who may edit it signs it again under the current key, so new
  devices and later joiners can still read it.
- **Approving team members** — muxel doesn't take the server's word for who is
  in a team. The first time a computer sees a team it trusts the members it
  finds there. Anyone who joins later is listed under "Team members to
  approve" on the Cloud page, with their key fingerprint, and a notification
  says so once. An admin's muxel shares the team's keys with a member only
  after the admin approves them, including when keys are replaced. Everyone's
  muxel uses keys only from admins they approved. A member whose encryption
  key changed is flagged and has to be approved again, and so is someone who
  left and came back. Declining keeps them listed, so it can be undone. Each
  computer keeps its own approvals.
- **Team or private workspaces** — under "This workspace", a workspace works
  for one of your teams or stays private. Only a team's workspaces show its
  shared runners, snippets and loops, its tasks (with a switch to hide them),
  and its activity. Your own settings sync in every workspace.
- **Shared runners, snippets, loops and workflows** — a team's shared items appear as a
  section of the Run task, Snippets and Loops drop-downs, just like a team
  library. A shared loop arrives switched off. Running a shared runner or
  turning on a shared loop asks first, and asks again whenever the team
  changes it. "Make a local copy" works too. With permission to edit team
  settings, a personal runner, snippet, loop or workflow's editor offers "Share with
  team", "Update team copy" and "Stop sharing". A team's workflows arrive
  switched off, and are switched on only after you have seen all of them (see
  Workflows).
- **Team activity** — "Share what I'm working on" (off by default) lets
  teammates see each agent's project, status and branch. They also see the
  task it was started on, if that's a team task. Prompts and terminal output
  are never shared, and each project can opt out. The Tasks panel's Team view
  shows what everyone is working on, and dims entries that are out of date.
- **Export your data** — Settings → muxel Cloud → Export my data… saves
  everything the account can read as one JSON file: your synced settings and
  tasks, and your teams' shared items and tasks. It's decrypted on this
  computer, since the server can't read it. It works even after a plan has
  ended, so your data is never locked in. The file isn't encrypted.

## Tasks

- **Tasks panel** — tasks are a muxel Cloud feature. Signed in and unlocked,
  on a plan that includes sync, the list-checks button at the right of the
  toolbar opens a Tasks panel in the right-hand slot it shares with Git diff.
  Without a plan, the button, the panel and `muxel ctl task` are hidden. Saved
  tasks aren't deleted, and come back with the plan. The panel's width is
  remembered per workspace. The button shows how many open tasks are yours.
  The panel groups tasks into Mine, In progress, Not started and Done. Click a
  task to see its notes, add a note, take it, mark it blocked or done, close it
  without finishing it, or reopen it. Personal tasks sync between your
  computers. In a workspace bound to a team, the team's tasks appear as your
  role allows: an Assignee sees only their own. Buttons your role can't use
  are hidden.
- **Assigning and deleting tasks** — with permission to assign tasks
  (Manager, Admin, Owner), "Assign…" picks any teammate whose role can see
  tasks, or Unassigned. With permission to delete tasks (Manager, Admin, Owner;
  always for your own personal tasks), "Delete" removes a task for good, after
  confirming, on every computer and for every teammate. That includes an
  Assignee who only sees their own tasks. A task that's merely hidden from
  you, such as one reassigned away, is never deleted.
- **New-task alerts** — when muxel Cloud brings in a task from your other
  computers or a teammate, muxel plays its own chime and shows a desktop
  notification with the new tasks' titles. Settings → Notifications → New tasks
  turns each one on or off and can swap in your own sound. A new device's first
  sync, and a team's backlog when a workspace is first bound to it, stay quiet.
- **Start with agent** — opens the toolbar's agent beside the active pane, in
  the task's project, with the task as its prompt. The task is taken, and the
  pane is linked to it. The link closes with the pane.
- **Automatic progress** — a linked pane's status changes become notes: working
  moves the task to In progress, and waiting for input moves it to Blocked.
  So do its OSC 7501 progress reports. Nothing marks a task done
  automatically.
- **`muxel ctl task`** — `list`, `show`, `take` and
  `progress TASK TEXT [--percent N] [--status in_progress|blocked|done]`. TASK
  is an id or its first characters. An agent started on a task is told to
  report progress this way. With outside control off, a live local task pane
  can use these commands on its own task, including when it runs in local tmux.
  The exception needs the pane's environment to reach the agent's tools.
  Relaunch older task panes to get a launch proof. The CLI sends the proof from
  the pane's environment, and muxel saves only its hash. Reading the profile
  and knowing a pane's id is insufficient to act as that pane. A program that can
  read its environment, control its tmux pane, or alter the state muxel trusts
  can still act with its authority. Muxel trusts write access to the tmux server
  during enrolment.

## Built-in browser

- **System webview, not bundled Chromium** — preview links agents print (or a
  locally hosted dev site) without leaving muxel. Uses the OS engine (WKWebView on
  macOS, WebView2 on Windows, WebKitGTK on Linux), so it's light on disk and memory.
- **macOS/Windows: an embedded pane** — ctrl+click a URL and it opens as a browser
  tab beside the terminal, with an address bar and Back / Forward / Reload buttons;
  Reload refreshes the page you are actually on (several links deep, if that's where
  you are), not the pane's original URL. The URL persists and restores with the
  workspace. Clicking into the page makes it the active pane — so paste and the
  toolbar act on the browser, not on whichever pane you were in before — and hands
  it the keyboard. A page loading or coming back with the workspace leaves the
  keyboard where it is. Enter in the address bar goes to the page once it is
  ready if you are still in that pane. A page can open a sign-in popup in
  front before you click into it.
  The toolbar can open the current page in the system browser. Native page context
  menus remain usable, and WebView2 stores its profile under muxel's app-data
  directory rather than beside the executable. On Windows, other panes can
  respond while WebView2 sets up copy shortcuts. If you submit another address
  during startup, only the latest one loads.
- **Linux: a separate browser window** — gpui can't embed WebKitGTK, so links open
  in a muxel-managed browser window (a crash-isolated `muxel --browser` process);
  if WebKit isn't installed it falls back to the system browser with a note.
- **Browser as a preset** — the built-in **Browser** preset opens a web-browser
  pane; pick it anywhere you pick an agent (the toolbar's agent dropdown, or
  hold a pane's split / `+` button and choose it). Configure its homepage — and
  add more browser presets with their own homepages — in **Settings → Agents**
  (default `duckduckgo.com`; a bare domain gets `https://`). On macOS/Windows it's
  an embedded pane in the layout; on Linux it opens in a separate browser window.
- **Optional** — Settings → General → "Open links in the built-in
  browser" (default on); off routes every link to the system browser.

## Notifications

- **Desktop notifications** — fired when an agent finishes a turn or needs attention
  (a blocked prompt / the terminal bell), but only while muxel's window isn't
  focused — no toast pops over the app you're already looking at (the in-app feed
  still records it). Clicking the notification raises the window showing the pane
  that fired it, and focuses that pane, even behind a full view such as the
  Dashboard. Starting a conversation with `/new` or `/clear` can leave the last
  Done badge in place without announcing or reading that reply again.
- **Sound alerts** (Settings → Notifications) — a chime when an agent finishes, and a
  different one when it's blocked waiting on you, in a pane you aren't looking at
  (even while muxel is focused, so another pane's agent can call you over). Set
  **Chime for** to **Every pane** and the done chime also rings when the agent in
  the pane you're watching finishes, once per turn; the blocked chime stays
  background-only. Agents only — a shell finishing a command never chimes. The built-in sounds are
  synthesized by muxel (a rising two-note chime for done, a double knock for
  blocked); either can be replaced with your own WAV, AIFF, MP3, OGG, FLAC or M4A
  file (Play to preview, cut to 10 s; a file that won't play falls back to the
  built-in), with on/off per alert and a volume setting. No spam: an alert must
  hold for a moment before it rings, a pane then stays quiet for that alert until
  you've looked at it (or five minutes pass) however often it flips between working
  and done, and alerts that land together play as one chime. The desktop toast for
  the same event stays silent so the two never double up.
- **In-app NOTIFICATIONS sidebar** — a category above PROJECTS collecting agent
  events **and** all app messages (git results, SSH connections, and save errors —
  workspace, settings, workspace list, project memory, and layout backups —
  everything that used to be a pop-up toast goes here instead; persistent save
  failures report once per cause, not on every autosave). Agent rows are
  click-to-navigate (jump to the pane + dismiss) and go when you switch workspaces;
  all rows are individually dismissable, with a clear-all. Collected even when desktop notifications are off.
  Dictated words that no agent got have a Copy button, are kept in memory only, and
  stay when you click the row or switch workspaces.
  Each row shows one line of title and one of detail; hovering it shows both in
  full, so a long message (a path in an error) can be read without the developer
  console. Click the NOTIFICATIONS header to collapse the section to one line showing how
  many notifications it holds, so incoming notifications stop pushing PROJECTS
  down; the choice is remembered per workspace.
- **Controls** — an enable/disable toggle and a "send test notification" button.
- **Workflow alerts** (Settings → Notifications → Workflows) — two switches, both on
  by default: a **chime** when a workflow run stops for you (a review wants changes,
  an agent asks a question, or a step could not go on), and a **desktop
  notification** when a run finishes or needs you. The chime uses the volume above.
- **Reminder alerts** (Settings → Notifications → Reminders) — choose whether a due
  reminder opens a **popup** (and brings muxel forward) or sends a **desktop
  notification**, whether a sound **repeats until stopped**, and which sound plays
  (a built-in rising four-note chime, or your own file). See *Reminders* under Agents.
- **System tray** (Settings → General → "Minimize to the system tray on close") —
  closing the window iconifies muxel to a tray icon instead of quitting. The tray
  menu lists every agent with its live status and the most recent notifications;
  clicking one restores muxel and focuses that project + pane. "Show muxel"
  restores the main window, whichever other windows are open. Tray Quit exits
  immediately when no input is pending and no editor has unsaved text. Otherwise
  it opens the Quit confirmation.
  Linux uses StatusNotifierItem (needs an AppIndicator/SNI
  host — standard on KDE, the AppIndicator extension on GNOME); Windows/macOS
  use the notification-area / status-bar item. (Stock GPUI can only iconify, so
  the window still appears in the taskbar; restoring from the tray is best-effort
  on Wayland — the dash always works.)
- **Developer console** (Settings → General → "Developer console", toggled with F12) —
  an opt-in popped-out window logging errors as they happen. A failed agent launch
  shows the program it tried, the working directory, and the OS error/code; git, save,
  and SSH errors land here too. Timestamped, newest first, selectable/copyable, with a
  Clear button. F12 is a no-op until the setting is enabled.

## Outside control (`muxel ctl`)

- **Let another agent drive muxel** — Settings → Outside control → "Allow outside
  tools to control muxel" (off by default) lets a program on the same computer — an
  orchestrating agent such as xAI's Grok Bot, a script, another coding agent — work
  the agents running in muxel through the `muxel ctl` command: list projects, the
  pane layout and every agent (program, model, worktree, focus), see each one's
  status (starting / working / blocked / done / idle / exited), read its last prompt
  and last reply, send it a prompt, answer the question it is blocked on, and press
  keys. Every command prints JSON. A pane reads `starting` until its program
  draws something, for at most a minute after launch. `send`, `keys` and
  `answer` refuse until then, because an agent can drop an Enter that arrives
  while it initializes. `send --force` and `keys --force` type as soon as the
  pane has a terminal.
- **Open a web page from another tool** — `muxel ctl open PROJECT URL` accepts
  http and https addresses without user names or passwords when outside control
  and the built-in browser are enabled. On Windows and macOS a new tab joins
  the caller's group in that project or the project's current group. The tab
  shows the site's name. Muxel creates the webview and loads the page only
  when the tab is in front and its window is active. This includes the first
  tab of an empty project. A matching tab keeps its state and position.
  The reply includes `agent`, `uuid` and `waiting`, true while the new tab
  awaits its first view. Reopening a workspace restores its pages as usual.
  On Linux a separate browser window opens. Both IDs are null and
  `waiting` is false. If the helper fails to start,
  `ctl open` returns an error and leaves the system browser alone.
- **Close panes from another tool** — `muxel ctl close AGENT... [--force]`
  closes only the named terminals, pages and editors. If one refuses, all
  stay open. A file closes immediately unless it has unsaved text, which
  refuses even with `--force`. Undo reopens a page at its last address, as
  when moving a page between windows. Page history and form entries are lost.
  Closing a background page leaves the keyboard with the current page.
  Terminals require the same permissions as typing.
  Running terminals and pages share one 15-second Undo
  countdown that names the caller. An exited pane with no session left closes
  immediately. Busy or uncertain panes require `--force`, which skips the final
  work check for those panes. Quiet panes still get checked. Without `--force`,
  an agent needs a visibly empty input box at admission and expiry. `focused`,
  `active` and `.` require a pane with the keyboard in an active muxel window,
  including a pop-out. When another app is in front or a web page has the
  keyboard, name the pane explicitly. Refusals follow caller order
  and distinguish `unknown_agent` from `ambiguous_agent`. When the last pane
  closes, muxel can remove a clean, fully merged worktree. It asks what to do
  with unmerged work or changed files, even with `--force`.
- **Open panes from another tool** — `muxel ctl new PROJECT` opens a tab using
  that project's toolbar preset. Run from one of that project's panes, the tab
  joins the caller's own group; otherwise it joins the focused group.
  `--model M` and `--effort E` select per-pane values for plain and prompt
  launches, retained on restart. The preset needs a Program and the corresponding
  flag must be configured and absent from Extra args. Literal argv also rejects
  these options (`parameter_unsupported`). Values are 1–64 characters from
  `[A-Za-z0-9._:/@+-]` without a leading `-`. Ask displays the choices before
  directory details; preset overrides remain Allow-eligible. Flag templates
  containing `{}` substitute
  the value into one argument. New Claude presets use `--effort`; new Codex
  presets use `--config=model_reasoning_effort={}`. Existing presets are unchanged.
  Parameterized creation uses control protocol v3, and a system prompt v4, so
  older hosts refuse it;
  plain creation and status polling remain v2. Hosts require the exact command version.
  Choose `--preset NAME` (or its id), or pass
  `-- PROGRAM ARGS...` to launch literal argv, including spaces, quotes and empty
  arguments. `--prompt TEXT` (or `--prompt -` for stdin) submits a user task
  through the existing one-shot runner path for a configured non-shell terminal
  preset. This replaces the preset's configured system prompt with the task;
  preset arguments are kept. The first turn is exactly the task, without
  trailing whitespace (at most 10,000 characters, so the approval card can show
  all of it). Automatic
  file-link and memory instructions use the preset's separate flag/config
  transport when available, and are omitted for TypeIn-only presets.
  The task text is discarded after first launch.
  Remote tmux owner discovery keeps the task pending until that same launch
  can prepare its terminal; refused ownership or launch permission cancels it.
  Restart, restore and resume neither re-type nor resubmit it, including launches without a resumable
  conversation. A duplicate of the pane starts without it, and the phone never
  types or submits it. Literal, shell and browser launches refuse prompts with
  `prompt_unsupported`. `--system-prompt TEXT` (`-` for stdin) or
  `--system-prompt-file PATH` gives the pane the caller's own instructions in
  place of the preset's system prompt, with or without `--prompt`. muxel's
  file-link, memory and similar instructions follow them. They are limited to
  10,000 characters, shown whole on the approval card, saved with the pane and
  passed again on restart as a preset's are. The preset must run an agent and
  pass instructions apart from the conversation (Claude, Codex, Grok, Muse and
  Oh My Pi do), and its Extra args must not set them already; otherwise the reply is
  `parameter_unsupported`. So is a launch that couldn't carry the text, before
  anyone is asked to approve it: a Windows batch-file agent given characters
  `cmd.exe` reads as syntax (muxel's accomplishments and reminders instructions
  hold some too), a command line too long for Windows or tmux, or a Muse whose
  settings can't take muxel's hook. If that changes later, the pane says why
  instead of starting without the text. Line breaks become spaces, except for Muse.
  The text is on the agent's command line while it runs, which other programs on
  the computer can read, even when it came from stdin or a file. To keep it
  private, put it in a file and have the system prompt name that file. With tmux
  on, it is also saved in the project's `.muxel/workspace.json`, as a preset's is.
  The phone keeps it there but never types or applies it, so an agent the phone
  starts again runs without it. `--cwd`
  accepts an existing absolute directory, including a linked worktree outside
  the project root; it defaults to the root. Automatic memory and accomplishments
  instructions still address the project's files when the launch directory differs.
  `--name` sets a fixed display name and `--label` sets a stable address.
  Both accept 1–100 visible characters, as does `--from`. All three reject
  control, bidi, zero-width and line-separator characters.
  `--split right|down` creates a pane.
  Creation preserves the selected tab, focus,
  project and window by default, without raising the window. `--focus` selects
  the new pane, its project and window only when the request was approved with
  a click; under Allow the pane opens in the background as usual, so a request
  can't move keystrokes the user is typing into it, and the reply's `focused`
  says which happened. `--background` remains accepted as a
  compatibility no-op. JSON uses `focus` (default false); the legacy `background`
  field is accepted and ignored. The JSON reply identifies the pane and launch.
  ALL outside creation requires both "Allow outside tools to control muxel" and
  the separate **Outside terminal creation** policy in Settings → Outside control.
  It defaults to **Off**. **Ask** requires a click for each request; **Allow**
  opens only presets whose program is a known agent provider (the built-in agent
  presets' programs — Claude, Codex, Grok, opencode, Amp, Muse, Antigravity,
  Gemini CLI, Hermes, Ollama, pi, omp — by executable name, ignoring case and a
  `.exe`, `.cmd` or `.bat` suffix, so npm's `codex.cmd` shim is Codex) without a
  click, when it is given as an absolute
  path or found through absolute `PATH` entries. Any other program, such as
  `ssh host`, `wsl.exe`, `python` or `node`, and a relative path or `PATH`
  entry, which the caller's `--cwd` could supply, still Asks under Allow.
  All literal argv, including agent argv, and shell-classified
  presets/defaults also require "Also allow typing into shell panes". Configured
  non-literal presets not classified as shells need only the first two grants.
  Literal argv and shell presets always Ask, even under Allow. All three grants
  default off; upgrades do not infer creation permission from older
  control/command grants. Users enable the required settings themselves.
  The existing shell/non-shell classifier is a soft policy for trusted configured
  presets, not an executable allowlist.
  Commands run as the host muxel process with its permissions and environment,
  outside the caller's sandbox; coding agents and configurable presets are not a
  security sandbox. Creation is checked at admission and rechecked at mutation
  time before executable discovery, placement, persistence or spawning.
  Quitting, deletion and remote projects refuse
  creation. Literal launches on Windows require a native executable (installed
  Codex resolves to its packaged executable); batch wrappers cannot preserve
  arbitrary argv. Literal launches bypass preset rewriting and tmux wrapping.
  Built-in output markers still track work and permission prompts without
  modifying the command or injecting startup input.
  They restore stopped; project selection, Restart and wake never replay their
  opening brief. The pane's explicit **Run again** action reruns the saved argv.
  The sidebar labels an unspawned restored literal pane as **stopped**. Retained
  exited terminals keep their **done** badge and completion age.
  Literal panes never claim or clean up tmux sessions, including stale peer
  metadata. A layout written back by an older peer that doesn't know them
  cannot clear a pane's literal argv, launch directory or outside-creation
  marks. Phone duplicates keep them stopped without assigning a tmux session;
  closing them still removes their layout entry and owned worktree normally.
  Launch directories are stored separately from owned worktrees, so closing a
  pane never deletes its cwd and migration never registers it as owned.
  Without `--prompt`, preset and default launches keep toolbar injection, resume and hooks.
  `new` opens terminal panes; browser presets (including a browser default) are
  not supported yet and receive a refusal.
  Ask answers admission immediately with a pending request UUID; the CLI polls
  once a second and prints the final reply. `--no-wait` returns the pending ID for
  scripts to poll with `ctl new-status ID`. The floating card shows declared
  caller/pane information (`--from LABEL` and `MUXEL_INSTANCE_ID`), the
  destination project, preset with the program and arguments it runs, cwd,
  pane name and the whole system prompt and prompt, or full literal argv. Long details scroll,
  with arguments shown one per line, including empty arguments. Every value
  shows control, bidi and zero-width characters as visible escapes
  (`\u{202e}`); leading or repeated blank lines, long blank runs and stacked
  combining marks in the prompt are counted (`\n×3`) rather than drawn.
  Labels are not authenticated identities. **Allow once** / **Deny** require
  mouse clicks. Both buttons stay disabled for 750 ms after each card appears,
  and double-clicks are ignored. Mouse-down and release must belong to the same
  armed card, so a held press cannot transfer across expiry. Scrolling stays in
  the card; keyboard input remains in the terminal. Cards appear in FIFO order
  with a waiting count and an OS
  notification, and native browser views yield to them.
  Approvals expire 120 seconds after admission (`approval_timeout`), including
  time behind another card; denial returns `approval_denied`. Turning creation
  or outside control off refuses every pending request and removes its card.
  With outside control off, the server stays up only while a local
  task pane is live. It answers authenticated, scoped `ctl task` requests
  and `new-status` polls. After the server closes, polling callers receive
  `host_unavailable` after connection retries. Connection, host-availability
  and `busy` failures retry up to three times against the same UUID; the CLI never reissues creation.
  Exhausted retries, uncoded status errors and a status check muxel doesn't support
  name the UUID to query with `new-status` and advise against repeating `new`
  while the original may still wait.
  Finished replies remain available for ten minutes (latest 256); at most 64
  approvals wait, and approvals do not survive a host restart. Creation requests
  use protocol v2, v3 when selecting model/effort, or v4 with a system prompt, so older hosts refuse
  unsupported fields.
  Turning creation off leaves existing panes and typing permissions unchanged
  and does not cancel launches already admitted for spawning. Deferred requests
  still recheck the current grant. Human toolbar creation is unaffected.
- **Reads what the agent actually said** — `show` returns the last prompt and the
  model's last reply the way read-aloud finds them (a local Claude pane's session
  transcript, otherwise the pane's scrollback). `show --full` and whole-turn
  read-aloud include Claude's earlier messages even when a tool call separates
  them from a short final message. That short reply must match the current
  answer in the pane. For a blocked agent, `show` also gives the
  question with its numbered options read off the screen (each option's
  label, and the description Codex and Grok print beside it). In tmux, where only its
  title says that a Codex asks, or a card that tmux doesn't place in the agent's own pane,
  `show` gives no question and `answer` refuses, because the
  one on the screen can be another split's: bring the agent's own pane to the front in
  tmux and answer it there. A Claude form that one of the preset's markers tells of
  is still answered there. `answer` also refuses while muxel's tmux client is in another
  session, whose question would be the one on the screen. `wait` blocks
  until the agent's turn ends — it finishes, asks something, or exits — then
  returns the same, so a caller can `send` then `wait` without polling. An answer
  to a question counts as a turn too, so `answer` then `wait` works the same way.
- **Refuses what would go wrong** — `send` won't type into an agent that is
  working, waiting on a question, or still in the grace after a submitted control
  turn (unless forced). It checks again at paste after the shared tmux claim settles.
  When Claude, Codex, Grok or Antigravity asks whether to trust a folder, the
  agent reads `blocked` with `blocked_by: folder_trust`. A yes is saved in the
  provider's own settings, so it is for a person: `send` and `answer` refuse with
  `reason: folder_trust` unless forced, and `send` looks again just before Enter.
  Under tmux it is read past tmux's status bar. A question quoted in a transcript
  doesn't count. Muse's question isn't recognized yet.
  `send`, `answer`, and `keys` also refuse a call from the target pane itself unless
  forced. An older host ignores the caller ID. `answer` only picks an option
  the prompt actually offers, numbered rows such as Claude's `1. Yes` or Grok's
  `1 (○) Alpha`, and a pane that isn't running says so rather than
  swallowing the input. Shell panes are off limits unless "Also allow typing into
  shell panes" is on too, since typing into a shell is running commands. That
  setting also grants `new` shell preset/default and all literal argv launches
  when the separate outside terminal-creation grant is enabled. Existing shell
  writes require global control and this command grant even when creation is off.
  Turning "Also allow typing into shell panes" off refuses subsequent control
  writes to every literal argv pane, even agent-looking or interpreter programs,
  and every program outside the known built-in agent providers, including SSH
  and WSL shell presets. Existing-pane writes recognize known agents by executable
  name the same way, including custom paths, `.cmd` shims and agents in remote
  projects.
  An agent that falls back to a shell after a failed launch requires the same
  shell-input grant, including restored panes. A successful agent relaunch uses
  the agent policy again.
  Configured non-literal known agents remain controllable while outside control is on;
  disabling all outside control is a separate setting. Delayed Enter and keys
  recheck the shell-input grant and terminal/session availability before writing.
  Revocation does not stop processes
  or undo input already delivered.
  After pasting, `send` withholds Enter with `input_changed` if muxel observes
  another input attempt for the pane. Of forwarded pointer events, only motion
  with no button held lets Enter proceed. Closing or restarting the pane also
  withholds Enter. On success, `sent: true` records local admission. Check
  `submission_confirmed` for provider acceptance. A failure that typed nothing
  (before a paste, or a paste tmux refused) releases only its own tmux claim;
  once a prompt or key may have reached the agent it keeps the claim under the
  normal aging rules.
  Timeout, command failure or older tmux can also leave the claim in place.
- **Typed through tmux, not its client** — for a pane kept in tmux, local or
  over SSH, every `ctl` write (`send`'s paste and Enter and its one Codex retry,
  `answer`, `keys`, and a `new --prompt` task) goes to the pane's own tmux pane
  through tmux itself: the prompt as one paste from a muxel-named buffer
  (`paste-buffer -p`, bracketed when the agent asked for it, text read from
  standard input and never parsed as a tmux command), keys with `send-keys` (a
  character outside ASCII as a raw paste of that character). muxel can't see
  whether the agent's pane asked for bracketed paste, so the paste is the same
  bytes either way, the ones tmux's own paste sends: each line break a CR, and
  no ESC, so a prompt can never end the bracket early or start a sequence.
  Nothing goes through the attached tmux client, so tmux's prefix, `prefix2`,
  the user's `bind -n` keys and extended-key encodings in ctl input reach the
  agent as text and never open a window or run a tmux command, and agent panes
  need no shell grant. A newly created agent records its initial tmux pane id
  before starting the program; reattaching keeps that record. Input stays with
  that id even after `join-pane`, `move-pane`, or default-command splits.
  Older or adopted sessions fall back to the lowest pane id (which must have
  a start command for an agent). The first ctl write caches the id for the
  terminal's life. If it can't be found or has gone, input
  is refused with `tmux_pane_unresolved` and nothing is typed, never
  redirected; after a failed lookup the next waits 2 seconds, doubling to at
  most 2 minutes, so a host that can't be reached isn't asked again on every
  write. Writes to one pane stay in order; `keys` replies once tmux has taken
  every key, and a press that fails after earlier ones went in is
  `keys_partly_pressed`. A remote pane takes ctl input only over SSH commands
  run beside its terminal: where the host refuses them, input is refused rather
  than typed through the client, and without a shared SSH connection each
  command, and so each key press, makes its own login. Panes not kept in tmux
  take the same input as PTY bytes, as before; their `keys` reply likewise comes
  after the last press, and a pane that restarts between presses gets
  `keys_partly_pressed`. This needs tmux 2.1 or later on
  a remote host; local tmux panes already need 3.2.
  A pane in copy mode refuses input with `tmux_pane_in_mode`, preserving the
  user's scroll position. Leave copy mode before retrying. When the server
  reports version 2.4 or newer, the check and write share tmux's command queue.
  Older servers, and servers that cannot report their version, use a separate
  check before every write. That adds a round trip and leaves a small race if
  the user enters copy mode between the check and Enter. Stock 2.2 and 2.3 also
  use this legacy path because the server-version format arrived in 2.4.
  If copy mode begins after a
  prompt was pasted, the Enter failure carries `pasted: true`; inspect the
  screen before retrying. An unanswered Enter sets the same local turn guard
  as an acknowledged Enter, since it may already have started the agent.
- **Popped-out terminals** — `ctl` keeps reading their status and screen and can
  send input when they move to a separate window or dock again. Their activity
  timestamps stay current, so `wait` recognizes completed or blocked turns.
  Activity and attendance follow the same conversation attribution as docked
  terminals; redocking uncertain state preserves existing attention cards.
  On Windows, Grok conversation discovery follows the live terminal in either
  window. It reads Grok's registry on every discovery poll, reusing process
  ancestry for up to 30 seconds while registrations and pane PID/launches are
  unchanged. Registry or pane-process changes refresh ancestry immediately;
  steady polling avoids repeatedly enumerating every process on the machine.
  Scheduled loops stay tracked across popout and redock.
  Restart docks a popped-out terminal before replacing its process.
- **Workflows from the command line** — `muxel ctl workflow list` and
  `status WORKFLOW [--runs N]` report each of your workflows, its schedule, the
  run in progress and its last runs; `run`, `stop`, `enable`, `disable`, `pause`
  and `resume` act on them. `run`, `enable` and `resume` need outside creation
  set to Allow, and `run` respects Pause all and the daily limit. A refusal
  names its reason (`already_running`, `paused`, `daily_limit`,
  `project_not_open`, …). Workflows a team shared are not listed.
- **A send looks first** — before an unforced `ctl send` types into Claude or
  Codex, muxel lets the pane catch up with its output and looks at what is where
  the prompt would go. It types nothing while something is in the way:
  - Claude shows `esc to interrupt` below the input box (`working`). A send checks
    the live footer before pasting and again before Enter, even if the pane still
    shows **done**. If work resumes after the paste, muxel withholds Enter and
    reports `pasted: true`. Check the box before sending anything else. Auto
    also holds back its delayed Enter while the interrupt hint is present.
  - Its input box isn't on the screen (`blocked`, with the reason `prompt_hidden`).
    The agent is starting, say, or a menu, a permission request or another question is
    there instead, and Enter would pick an answer. muxel waits half a second for the
    box before it refuses. If the box is gone once the prompt was pasted, the Enter is
    withheld: `pasted: true` says that the prompt is in the agent and wasn't sent. So
    it is at a question muxel knows only from the agent's title or report (`blocked`
    without that reason). In a pane too low for the whole box, muxel can't read it and
    refuses too. `--force` types anyway. In tmux the agent can be ready while another
    window is in front of it or a split has the cursor, so there a missing box doesn't
    stop it. It refuses at a menu, a permission request or a plan to approve that it
    knows by its shape, and when Codex's title says that it asks.
  - Text is in the box, and Enter would submit both (`draft_present`). The reason
    `typed_text` means your half-written message, say, or a pasted image. A box in
    shell mode (`!`) counts too, even with nothing after the `!`: a prompt sent there
    would run as a command. A `send` that itself starts with `!` runs as one. The
    agent's own dim suggestion doesn't count. `leftover_paste` means the prompt of
    an earlier send, whose Enter was withheld: it is or may be there still. That
    lasts until the next Enter, or until muxel has seen the box empty. While muxel
    can't read the box, the reason is `prompt_hidden` instead.
  - The box may be behind (`draft_present`, with the reason `recent_input`): a key
    or paste went in during the last three seconds or is still on its way, or what
    the agent wrote since isn't on screen yet. `send` waits up to four seconds for
    that to pass, so one right after `ctl keys` goes in. A script can try again.

  While another `send` from this muxel hasn't pressed its Enter, the refusal is
  `claimed_elsewhere`. In tmux a leftover prompt and recent input refuse also where
  muxel can't read the box. Text with the cursor before it that isn't dim
  counts as the agent's own suggestion until something is typed, and in a terminal
  without colour always. `--force` passes all of these. Shells and other agents
  take a `send` as before.
- **Ask first whether a send would go in** — `ctl status` gives each terminal a
  `send`: `admitted`, or the `code` an unforced `send` would be refused with at that
  moment, and its `reason` if it has one. It goes by what the pane shows and doesn't
  ask tmux whether another muxel has claimed the agent. `send` looks again, and
  does ask.
- **Scripted control** — `ctl` exposes refusal codes and launch IDs, and
  `send --launch-id ID` checks the launch again before pasting. Its success
  receipt confirms writer admission with `pasted: true` (for a pane kept in
  tmux, that tmux pasted it into the agent's tmux pane).
  A send failure once its paste may have gone in reports `pasted: true`: a writer
  failure, or a paste tmux didn't answer, may have left partial input. A paste
  tmux refused, or one refused as `tmux_pane_unresolved`, typed nothing and has
  no `pasted`. Through tmux, a `keys` or `answer` failure once a key may have
  gone in reports `pasted: true` too. `working` with `reason: just_submitted`
  identifies the prior turn's grace when the pane has a provider status or
  configured screen marker. Activity-only panes can accept consecutive sends.
  `ctl help COMMAND` shows command help; `-h` and `--help` after a command refuse
  with exit 2 so a script cannot mistake help for a sent prompt. `--` before
  literal text keeps those words as prompt text. Unknown verbs suggest a nearby
  command.
  Codex, Claude and Grok sends then observe fresh provider acceptance for about
  sixty seconds (three more after a retry) and report `submission_confirmed` and
  `enter_retries`. Unknown acceptance is reported as false with an
  `unconfirmed_reason` (`timed_out`, `input_changed`, `interrupted`, or
  `retry_unanswered` when tmux didn't answer for the retry Enter). Once
  Enter is in, the app produces this receipt even if the connection worker
  has already timed out. An OSC 7501
  report of a Working turn begun after the Enter counts as a receipt (a turn
  already running at the Enter doesn't, however often it reports), so a Claude
  that reports its turns, whose title then has no status glyph, confirms a
  multi-paragraph prompt too. muxel doesn't wait when the pane can't show a
  receipt — an unsupported provider, or neither a readable idle status title nor OSC 7501
  status reports (tmux hides both) with a Grok, multi-paragraph or repeated
  prompt — and reports null. Turning outside control off stops the
  later Enters and keys of `send`, `answer` and `keys`. Only Windows Codex may
  receive one extra Enter after five seconds, with the same launch and permission,
  no intervening local input (including mouse reports), and an exact fully
  visible ASCII prose draft in its idle composer. A compact composer frame
  captured before paste and an added blank cursor line must prove that its
  first Enter was consumed, with no resize or later title change. Learning the
  first provider thread does not cancel the confirmation. Switch and input
  protection covers muxel-observed changes;
  another tmux client's input is untracked. Wrapped prose is supported;
  clipped, multiline, Unicode,
  completion or ambiguous drafts are left for inspection. Claude and Grok get no
  automatic retry. Text is never pasted again, and an unconfirmed receipt does
  not authorize resending it.
- **Sends that stay in one conversation** — `launch_id` stays the same when an
  agent changes conversation by itself (`/clear`, `/resume`, a new thread), so a
  script that read one conversation could type into the next. `status`, `panes`
  and `show` give a `session_id` while muxel can confirm which conversation the
  agent is in, and `send --session-id ID` types only while it's still that one.
  muxel checks just before pasting and again before Enter, and `--force` never
  bypasses it. With `--launch-id` too, both must hold. `show` gives the id only
  beside a prompt and reply that are sure to be from that conversation, so a send
  that answers them can be pinned to it. What the agent said before a `/clear` can
  still be on its screen, or be the last prompt muxel sent it, and stands there
  without an id. The id is back once `show` has a prompt and a reply from the new
  conversation; for a Codex that takes a restart and a new prompt. What a refusal
  says to do next:
  - `session_mismatch`, `reason` `conversation_unconfirmed` — muxel can't tell
    yet, as for a moment after the agent changes conversation. Try again in a few
    seconds.
  - `session_mismatch`, `reason` `conversation_changed` — the agent is in another
    conversation. Read `status` and decide. With `pasted: true`, muxel lost track
    of the conversation after the paste, also if the agent has come back since.
    Enter is withheld and the text may be in its input box: look at the pane first,
    then decide.
  - `parameter_unsupported` — muxel can never tell for this agent. Send without
    `--session-id`, or don't send.

  Only a Claude or Codex that muxel runs directly on this computer can be
  confirmed. Any other agent is refused with the `reason` `unsupported_agent`, a
  remote one with `remote_project` and one kept in tmux with `tmux_delivery`. A
  Codex names its thread in the window title muxel sets up for it, and a new
  thread has no `session_id` until its first prompt. A Claude runs muxel's
  `SessionStart` hook, which also notes a fresh start. One given its own
  `--settings` doesn't run it (`own_settings`), and one whose hooks are turned
  off stays unconfirmed, since muxel would never hear it leave. So does one whose
  conversation is in a background session. muxel can act only on a change the
  agent has reported: a prompt sent in the moment around the
  report can still land in the new conversation's box, and be submitted there.
- **Follow a desktop theme on this computer** — With muxel running and Outside
  control enabled, have your desktop hook call `muxel ctl theme tokyo-night`
  for a bundled theme or `muxel ctl theme --file PATH [NAME]` for a JSON theme
  set like the bundled files (up to 16 themes and 1 MiB). Give a name if the
  file contains several themes. Names ignore case, spaces and hyphens. Run
  the hook again after changing the file. Muxel reads it again at startup
  and keeps the Settings colours if it fails.
  The main window and its pop-outs change together. Other muxel windows
  sharing the data directory follow the saved choice and read the file
  independently. The choice stays out of synced settings and shared layouts.
  `muxel ctl theme` shows the active name and source. To clear the saved
  choice, pick a theme in Settings or run `muxel ctl theme --clear`.
- **Pane labels** — `muxel ctl new PROJECT --label TEXT` gives a pane a label
  that stays usable as an address when the agent changes its title. You can
  also set a fixed display name with `--name TEXT`. `muxel ctl label AGENT TEXT`
  changes a saved label, and omitting TEXT clears it. Both `status` and
  `panes` report labels. Shared SSH layouts keep them across desktop and iOS
  edits. Older versions of muxel drop labels when they save. Duplicates start
  without a label. Use `project/label` or a pane ID to distinguish matches.
  Labels cannot start with `-`, contain `/` or look like an ID or `pane<ID>`
  address. That includes UUIDs in braces or with a `urn:uuid:` prefix.
  `active`, `focused` and `.` are reserved.
  ID lookups ignore labels. A project prefix still selects by name, so
  `repo/1234` looks for a pane named `1234` in `repo`. If a name and label
  match different panes, muxel asks for an ID.
- **Pane origins** — `status`, `panes` and the agent in `show` include
  `created_at`, `opened_by` (the session's pane UUID) and `opened_at` when
  known. Times are Unix milliseconds. A live pane in the same project can
  be the parent of a `ctl new` pane, even from a pop-out. Pass `--top-level`
  to leave the parent unset. A duplicate starts with its own creation time
  and no parent. Files, diffs and pages remember the last session that
  opened them. Opening one from the project tree preserves that link.
  Shared layouts carry the creation time. Opener details stay local.
- **Unread activity** — `last_spoke_at` is the last finish or request for
  input in Unix milliseconds. `is_unread` stays true through a subsequent
  turn until you visit the pane. The app records activity once a second,
  so these fields can lag the terminal by a second.
- **Ask what the running muxel supports** — `muxel ctl capabilities` lists the
  commands and options that need a request version above 1, each with that
  version. These include `theme` (v16), `new`, `new.model`, `new.effort`,
  `new.top_level` (v18), `new.system_prompt` (v4), `new.label` (v14), `new_status`, `label` (v14),
  `send.launch_id`, `send.session_id`, `close` (v9) and `open` (v17).
  Check for a versioned option in this list before using it. A request that uses
  several carries the highest of their versions. The list says nothing of what
  the settings allow or whether an agent is ready. It needs outside control on,
  but no workspace open, and muxel looks at no pane to answer. A muxel from
  before this command fails it, and the CLI asks nothing else instead.
- **Requests muxel can't honor in full are refused** — a program may write the
  JSON itself rather than run `muxel ctl`. A command muxel doesn't know, a field
  it doesn't know in or beside one it does (`new`'s options included), or a
  `version` other than the one the command and its fields need is refused as
  `unsupported_request`, with `reason` `unknown_command`, `unknown_field` or
  `version`, before the app sees the request. A guard from a newer muxel, or one
  written in the wrong place, is therefore never dropped while its prompt is
  typed. The refusal names no version to retry at: sending the request without
  the guard would do something else.
  Replies may gain fields and codes, so read past the ones you don't know.
- **Delivery outcomes and next commands** — `send` and `new --prompt` report
  `submitted`, `pending_in_composer`, `not_delivered`, or `unconfirmed`, with a
  `next` command when more action is needed. Existing receipt fields remain.
  All unsubmitted outcomes recommend read-only screen inspection. A pending
  receipt describes the draft observed at that time and cannot guard a later
  Enter; never paste the task again after uncertain delivery. Startup pending
  proof preserves exact whitespace; ambiguous layout stays unconfirmed. A failed
  `send` or `new --prompt` is `not_delivered` only when a coded refusal came
  before any input; other commands' failures carry no outcome. Typing into a
  shell or literal-argv pane without the shell grant is refused
  `command_permission_required`, into an agent whose launch fell back to a
  shell `not_running`, and into a pane that closed before its input went in
  `exited`. muxel serves 16 ctl connections at once; one more is answered
  `busy` before its request is read, so a task sent on it is `not_delivered`.
  When more than four callers are refused at once, the rest can lose that answer
  and have their tasks reported `unconfirmed`. Nothing is typed either way.
  A send watches for its receipt for ten seconds, a second longer for each
  thousand characters past the first, up to a minute. Agent IDs also accept the
  `pane<ID>` spelling when no agent has that name. Short IDs need at least
  four hexadecimal digits. Hyphens don't count.
- **Control request timeouts** — After enqueueing a request, the host waits
  90 seconds for the app to reply. If the timeout wins before the app starts,
  `host_unavailable` with `reason: expired_before_start` guarantees that the
  request did nothing and cannot run later. A failed approval poll concerns
  only that poll. Use `new-status` with the same ID. Once the app takes the
  request, `reply_timeout` leaves it free to finish. A lost reply or a shorter
  client timeout also leaves the outcome uncertain. A missing `pasted` field
  on these errors tells you nothing about delivery. Inspect the target before
  repeating any action.
- **Startup input waits for the provider** — a `new --prompt` task waits for a
  real editable composer and provider acceptance, or goes to a local Codex or
  Antigravity as a launch argument and waits for its turn. The reply comes once the pane
  exists, with the task submitted, refused, or `prompt_pending` and a `status`
  command to follow; `--wait-delivery` reads until it settles, for up to 90
  seconds. Known folder trust, update and login menus stop typed delivery as soon
  as they appear, with `blocked_by` and a short `screen_excerpt`. A Codex launched
  with its task holds it at a trust or login menu, so the reply keeps
  `prompt_pending` beside them and `ctl wait` ends as `blocked`. Trust prompts are
  never answered automatically. `--no-wait` returns before approval with a
  polling command. Status exposes the same delivery facts.
  A newly started Codex that muxel recognises by its program name and will
  give a startup task (this one, a Run task's or a loop's) launches with
  its update check off, so its update menu never takes the task. A resumed
  Codex, one with no task and one run through a wrapper such as
  `wsl.exe -e codex` keep the check; a preset that sets
  `check_for_update_on_startup` keeps its own value; Codex before 0.64.0
  ignores the setting.
- **Windows Codex multiline control** — native presets disable heuristic paste
  bursts only after a version probe verifies the matching input codec. The
  probe runs once per Codex executable (again after it changes) on its own
  thread; a launch waits for it at most two seconds, and a slower probe still
  answers later launches. Older versions and failed probes receive no automatic
  paste-burst override. With verified, configured
  Codex 0.167 or newer, native control and clipboard paste preserve line breaks,
  blank lines and Unicode; CRLF becomes one newline. Clipboard and startup text
  turn tabs into spaces to the next four-column stop. Other control characters,
  and tabs in ctl input, refuse the whole paste before any write.
  Clipboard refusals appear in the error feed; ordinary clipboard ESC
  sanitization remains. Saved snippets and dictated transcripts also report
  paste failures and cancel automatic submission. Unverified
  multiline controller input reports `unsupported_input`; explicitly disabled
  bursts without a verified codec also
  refuse advanced clipboard text. Literal argv is never changed.
- **Never touches your sessions to read them** — every read (`screen`, `show`,
  `wait`, and read-aloud) is answered from muxel's own terminal buffer, which holds
  10,000 lines per pane — five times the most any of these commands will return. It
  never shells out to `tmux capture-pane`, which costs a subprocess on every poll
  and, on tmux builds that abort on it (RHEL 10's stock tmux among them), takes the
  whole tmux server down and every local agent with it. An agent can therefore be
  polled as fast as its driver likes without being disturbed. The one thing tmux
  alone knew — a pane's history from before muxel attached to an adopted session —
  fills back in as the pane produces output.
- **An agent can find its own pane** — programs muxel starts directly on this
  computer, including shells, receive `MUXEL_INSTANCE_ID` set to the pane's id,
  which `muxel ctl` takes as AGENT. An agent or script inside a pane
  can check its own status or read its own screen without guessing at its name.
  If a local UI command cannot start, its fallback shell receives the same
  pane id without copying the failed command's transport variables.
  A pane kept in tmux gets it when muxel creates its session, from tmux 3.2 on
  (which can hand a new session's program a variable). On older tmux it goes
  without, rather than inheriting another pane's id from the tmux server. Remote
  panes go without too: muxel keeps the
  variable off the ssh client, which an ssh `SendEnv` setting could forward, and
  clears it from the remote tmux server, which a muxel pane on that host may have
  started. The iOS app clears it the same way before every session it creates. A
  session muxel reattaches to or adopts keeps the environment it started with.
- **Local and owner-only** — the running app listens on a random loopback port and
  writes it, with a fresh random token, to `control.json` in muxel's data directory,
  readable only by the user; nothing is reachable from the network, and a request
  without the token is refused. Quitting closes the listener. With outside
  control off it stays up only while a local task pane is live.
  Before connecting, `muxel ctl` checks that the process that wrote `control.json`
  is still running, so a file left behind by a muxel that was killed isn't
  trusted. The check goes by process id alone, so if that id has since gone to
  another process, the file still passes. On Linux and macOS that is any process;
  on Windows it is one the user may open, such as one of their own.
- **With several windows open** — each muxel window also writes its endpoint
  into the folder of the workspace it has open, so `muxel ctl` run in a pane
  reaches the window holding that pane, not whichever window started last.
  Outside tools reach the window that wrote `control.json` most recently while
  it has a workspace open; otherwise (it's still on the workspace selector, or
  it has closed) they reach the window with a workspace that published last.
- **Settings → Outside control** — a setup page that walks through connecting
  another agent in four steps: turn on outside control (with a live status: on and
  listening, starting, or off), let the agent run commands on this computer (with
  where to allow it in Grok Bot's own settings), copy the skill (with a preview of
  exactly what gets pasted), and **Test**, which runs the same `muxel ctl` command
  the agent will and shows what muxel answered — or why it couldn't. It also shows
  this computer's muxel command, with a copy button, and links to Grok Bot's
  documentation.
- **Instructions for the other agent** — `muxel ctl skill` (or Settings → Outside
  control → "Copy skill") produces a ready-made skill: the commands, what each status
  means, and the rules — one prompt at a time, `wait` after `send`, and permission
  prompts left to the user unless they've said otherwise. Paste it into Grok Bot
  (whose "Execution on Local Computer" setting must allow it to run commands here)
  or any agent that can run shell commands.
- **Works across several computers** — one skill serves every computer the agent
  works on: it names the muxel binary it was copied from, and otherwise says how to
  find muxel there (the running app records its own path in `control.json`, whose
  location it gives for macOS, Linux and Windows, then the usual install places and
  the `PATH`). Every reply carries `host`, the computer whose muxel answered, so an
  agent working with several computers can tell which one it reached.
- **However muxel was installed on Linux** — `muxel ctl` works from the .deb or
  .rpm (`/usr/bin/muxel`), the tarball or install script, and the AppImage, which
  is run with `ctl` like any command (`muxel-linux-x86_64.AppImage ctl panes`); a
  running AppImage records the `.AppImage` file, not its temporary mount, as its
  path. It needs no display, so it runs from an agent's background shell. The skill
  covers the usual snags: an AppImage without FUSE (`APPIMAGE_EXTRACT_AND_RUN=1`), a
  caller's `LD_LIBRARY_PATH` that doesn't suit muxel (`env -u LD_LIBRARY_PATH`),
  and a caller whose home or `XDG_DATA_HOME` differs from muxel's (`MUXEL_CONTROL=`
  pointing at its `control.json`). CI checks that `muxel ctl` starts from each
  release package.
- **At a Windows prompt too** — muxel is a GUI program on Windows, which Windows
  gives no console, so `muxel ctl` attaches to the console of the Command Prompt or
  PowerShell it was typed in to print its reply there; piped and redirected output
  goes where it was sent, as before.
- **Shared agents take turns** — an agent can be reached from more than one muxel:
  a remote project opened on several computers, or a local tmux project another
  computer attached to. Before typing, muxel checks a marker on the agent's tmux
  session — which every muxel attached to it reads — and refuses while another
  muxel's turn with it is still open ("muxel on *host* is using this agent"),
  then marks it as its own. Two muxels that reach an idle agent at the same moment
  settle it between them: only one types. If tmux doesn't say in time who is using it,
  nothing is typed and the reply says so. A marker left by a muxel that quit or
  crashed lapses once the agent is seen to finish, or when its grace period runs
  out. `show` reports it as `controller`: which computer last typed into the agent
  this way, whether that was this muxel, and whether its turn is still open.
  `send --force` overrides it, publishing its marker after the paste within two
  seconds or withholding Enter. Within one muxel, a second `send` to an agent is
  refused until the first one's Enter is in (for a pane kept in tmux, until tmux
  has taken it, since the paste and Enter are tmux commands too). muxel checks
  once per host whether its tmux can compare markers (2.6 or later); older tmux
  overwrites the marker and reads it back instead, and leaves it to lapse rather
  than clearing it.

## Terminal

- **alacritty-based emulator** — full VTE terminal with truecolor support.
- **Bounded output backpressure** — each pane's reader-to-UI queue admits at most
  256 KiB / 64 chunks. A noisy child pauses at that boundary and resumes as the
  pane drains. While the pane is open (its session lives and the pane keeps
  reading), terminal bytes and the final exit event stay in order and none are
  dropped to protect memory. The UI separately holds one bounded drain batch
  while parsing it. Closing a pane never waits on its queue, and output not yet
  shown is discarded. Failed Windows launches also release output backpressure
  before closing their terminal. On macOS and Linux muxel sends the program one
  SIGHUP.
  If the pane was still reading the program's terminal when it closed, muxel
  kills a program still running about five seconds after that SIGHUP. A program
  that had already closed its terminal is not force-killed, as before. The
  operating system's own hangup when the pane's terminal closes is separate and
  outside muxel's control, so a program is not guaranteed those five seconds.
- **Per-process memory limit (Windows)** — each local pane's process tree runs in
  its own job object, and every process in it can commit at most 16 GB by default
  (Settings → General: Off, 8, 16, 32 or 64 GB; a change applies to panes started
  after it). A process that asks for more is refused, which usually stops it, so
  a single runaway doesn't take the machine down in the common case. It's no
  guarantee: when less memory is free than the limit, or several large
  processes share what is free, memory can still run out. The default fits
  typical developer tools; large Java heaps, optimized links and local model
  runners can need more. When Windows reports a hit (best effort), the
  notifications feed names the process when it can, its PID, and whether it
  stopped. The limit is per process, so a pane running many large processes at
  once (parallel compilers) is unaffected. Processes started in the pane's first
  instant are covered; programs started from a pane still outlive it and stay
  under its limit. A child that asks to break away from the job, and processes a
  remote host or tmux server runs, aren't covered. If Windows can't apply the
  limit, the pane starts without one and the reason is logged.
- **Per-pane memory limit (Linux)** — each local pane runs in a systemd scope of
  its own, and the same Settings → General choice (16 GB by default) limits how
  much memory the pane's processes use together, plus up to a quarter of that in
  swap. When they reach it, Linux stops the largest of them and the rest of the
  pane, its agent included, keeps running. Even with the limit off, a process
  stopped because the whole computer ran out of memory takes nothing else with
  it: previously systemd could stop everything sharing its group, such as the
  tmux server's scope or the desktop session muxel was started from. The
  notifications feed reports each such stop and whether the pane's limit or the
  computer ran out. A change applies to panes started after it. It needs a
  systemd user session; without one (or with `MUXEL_PANE_SCOPE=0`) panes start
  as before. The program gets its arguments as they were given, a `$` in a task
  or prompt included. A pane on a remote Linux host (from the desktop or the iOS
  app) also runs in a scope of its own there when the host has a systemd user
  session, so a process killed there for memory no longer takes the agent and
  its tmux session with it; the limit and the feed report apply only to local
  panes.
- **Selection & clipboard** — mouse text selection and copy/paste (`⌘C`/`⌘V` on
  macOS, `Ctrl+Shift+C`/`Ctrl+Shift+V` elsewhere). A global Settings → General
  choice picks the mouse copy/paste style: **right-click copy/paste** (default —
  right-click copies the selection, or pastes when nothing is selected), a
  **right-click Copy/Paste menu**, or **copy on select** (selecting copies
  immediately; right-click pastes). **Paste**: plain `Ctrl+V` is host-side smart
  paste — text and file paths go into the PTY; an image is forwarded as raw
  Ctrl+V (`0x16`) so agents that read the OS clipboard (Grok) can attach it.
  Claude Code on Windows uses `Alt+V` (sent as `ESC v`) for images.
  `Shift+Insert` pastes and `Ctrl+Insert` copies. File **drag-and-drop** pastes
  shell-quoted paths into the focused terminal. File clipboard and drop paths
  use the pane's launch shell (PowerShell, cmd or POSIX, including Git Bash) for
  one parse outside existing quotes. Manual shell switches and other input
  grammars are not detected or protected. Unknown Windows programs receive
  double-quoted text, with no shell-safety guarantee. Cmd refuses percent/exclamation filenames;
  cmd and the fallback refuse embedded double quotes and trailing backslashes.
  Invalid/control-character paths are refused in every format with a
  notification, without inserting part of the file list.
- **Pasting images and files into a remote pane** — an agent on an SSH host (in
  tmux or not) can read neither this machine's clipboard nor its files, so in a
  remote pane a pasted image, or files copied in a file manager or dropped on the
  pane, are first copied to the host and their paths *there* are pasted instead —
  remote Claude Code attaches a pasted screenshot just as it would locally. Files
  land in `~/.cache/muxel/paste` (owner-only; the user's temp folder on a Windows
  host) and are cleared after a week. An image an agent won't take (a TIFF, as
  copying from Preview gives, or a BMP) goes as a PNG. Folders and files over 25 MB
  aren't copied, and the notification feed says which. Text pastes as it always
  has. Uploaded paths use the original terminal's launch shell and the same
  filename guard; a completion for a replaced or closed terminal is discarded.
  Moving the terminal into its own window or re-docking it keeps that destination.
  Windows agent panes receive generic quoted path text; only a shell pane uses
  the configured host shell's format.
- **Mouse reporting** — when an app enables mouse mode (Grok, Claude, vim, …),
  clicks, drags, and motion are forwarded as SGR/X10 mouse events so the app can
  focus its prompt, scroll its own pane, set the cursor, etc. Hold **Shift** to
  force local text selection instead. The wheel already forwarded to mouse-aware
  apps; button reports complete that path.
- **Scrollback** — history with a draggable overlay scrollbar; clear it via
  `Ctrl+Shift+K` or the tab's "Clear scrollback" menu item. The mouse wheel
  scrolls history, or — for full-screen apps that enable mouse reporting
  (opencode, grok, vim, tmux) — is forwarded to the app so it scrolls its own
  content (tmux mouse mode is turned on automatically for tmux-backed panes).
- **Scrollback search** — `Ctrl+Shift+F` (while a terminal is focused) opens a
  search bar that highlights matches and jumps through them (Enter / ↑ / ↓),
  scanning the full history. A project's own window opens the bar there. It goes on
  searching the terminal it was opened on when you click another pane, until that
  terminal closes or restarts. A popped-out pane has no search bar.
- **Clickable links** — `Ctrl`/`Cmd`+click opens what's under the cursor: an
  `http(s)` URL, an OSC 8 hyperlink (e.g. `ls --hyperlink` or agent markdown
  links), a literal Markdown inline link, a `file://` URI, or a **file path**
  (Windows/Unix absolute, `~/`, or relative to the pane's working directory).
  Local and remote SSH files open in a muxel editor pane (code, Markdown, and
  images), while HTML and PDF open in the built-in browser if it's on (remote
  HTML and PDF files copy over SSH into muxel's data folder first, reusing their
  preview tab). Remote agents receive the same file-link citation guidance as
  local ones, plain remote paths verify existence on the host in the background
  without blocking hover or probing the local disk, and a late SSH reply opens
  in the background if you moved elsewhere meanwhile. A local folder opens in
  the system's file manager, but on a Mac Finder only shows it, because an app
  is a folder there and opening it would start it. Only paths that exist are
  clickable, and a trailing `:line:col` or `#L12C4` is understood. A web address
  ends at the line that tmux draws between two panes.
  `Ctrl`/`Cmd`+hover underlines the link and shows a pointing-hand cursor
  (Ctrl/Cmd down re-hit-tests without requiring a mouse move).
- **Issue numbers are links** — when the folder the pane started in is a local
  git checkout whose chosen remote is on GitHub, `Ctrl`/`Cmd`+hover and
  `Ctrl`/`Cmd`+click on `#12` or `acme/widgets#12` in its output open that issue
  (or pull request) on github.com, whether or not the program printed a link
  (plain middle-click and right-click are unchanged). The repository is the one
  the pane started in (`cd` to another repository does not change it), picked
  across all remotes as `gh` picks its default: `gh-resolved`, else `upstream`,
  `github`, `origin`, or the first remote — if that remote isn't on GitHub,
  there are no issue links. Hex colours with a letter or a leading zero (`#fff`,
  `#000`) aren't numbers.
- **Links in new tabs** — middle-clicking a terminal link opens it without stealing
  focus in any window; browser target=_blank, window.open, Ctrl+click, and
  middle-click requests stay in the source project and open as Muxel tabs, a
  popped-out terminal's or page's in its project's window. Right-clicking a terminal link
  (hyperlinks, `file://` URLs, and clickable file paths) opens link actions — including
  **Copy link** and **Copy link text**, the text on screen, whole even where it wraps —
  instead of pasting through the PTY; when text is highlighted in right-click
  copy/paste mode, right-clicking copies the selection directly without opening the
  context menu.
- **Focus reporting** — forwards focus in/out to the PTY (DECSET 1004) so agents
  know when their pane is active.
- **IME composition** — in-progress CJK / dead-key IME preedit text renders
  inline at the terminal cursor with the OS candidate window positioned there,
  and only the final committed text is written to the PTY. Moving focus, deactivating
  the window, popping out the pane, or docking it clears muxel's inline composition
  preview. A terminal that keeps focus in an inactive window can still receive
  committed text. Text the platform delivers to the previous pane's handler before
  the next frame is discarded without redirection.
- **Terminal cursor shapes** — respects program cursor-shape escapes (DECSCUSR
  `CSI Ps SP q` and `OSC 50;CursorShape=`), sizes the cursor to two cells on wide
  characters, draws unfocused block cursors as hollow outlines, and lets you
  choose the default cursor shape (Block, Bar, or Underline) in Settings →
  Appearance.
- **OSC-52 clipboard** — programs in the terminal (including over SSH/tmux) can
  copy to the system clipboard via `OSC 52`; clipboard *reads* are answered with
  an empty reply, so a remote can probe for support but never see your clipboard.
- **Color queries** — answers `OSC 10/11/12` and `OSC 4` color queries from the
  active theme's terminal palette, so TUIs detect dark/light mode correctly (and
  the answer always matches what's painted).
- **Prompt query replies** — device-attributes (`DA1`/`DA2`), status, text-area
  size (`CSI 18 t`), color and OSC-52 read queries are answered directly on the
  PTY reader thread, while the asker is still waiting, even when the UI is busy
  or backgrounded. A late reply is read as typing (tmux forwards one into the
  pane, so an agent's prompt fills with `6c0;2501;1c`; tmux 3.6+ asks for
  the size on every resize, just before its device-attributes queries). tmux
  panes, local or over SSH, get no device-attributes reply at all: tmux learns
  nothing from muxel's, and a reply delayed by a busy or sleeping machine (a
  peer reattaching as it wakes) can't miss tmux's window if none is sent.
  Replies keep query order: anything asked after a cursor-position or mode
  report waits for that report to go first.
- **Exit codes** — a pane's child exit status is captured, so close-on-exit and
  session-resume recovery can tell a clean `exit` from a crash (a deliberate quit
  no longer triggers resume recovery). On Windows, process exit is observed
  independently of the console's output pipe, so a dead child cannot leave a
  pane looking live and accepting input forever. Final output is drained before
  the exit banner appears.
- **Crash tombstones** — a pane whose process dies abnormally (non-zero exit, or
  the PTY failing outright) is never auto-closed: it keeps its final screen under
  a "process exited — code N" banner, fires an error in the NOTIFICATIONS feed
  (plus a desktop notification when unattended), and Restart relaunches in place
  (resuming a resume-capable agent's conversation). It isn't told as a finish as
  well: no "finished" entry, no chime, and its last reply isn't read aloud. A
  question the agent was still asking leaves the feed. A click on the error goes to
  the pane. The error stays until you click or dismiss it, even if the pane closes.
  Only a clean exit (code 0) qualifies for auto-close. A tmux client ends that way
  too when somebody presses tmux's detach key, or takes the session over with
  `attach -d`. So a pane in tmux closes only once tmux has said that its session
  is gone. If that runs on, or nothing answers, the pane stays and says so, and
  Restart attaches to it again. A pane that closes by itself never ends a tmux
  session. A process that was *killed*
  is named as such — "process killed — signal Hangup/Killed/Terminated" — instead
  of being reported as a crash, since the OS gives a signalled child no exit code
  of its own and it would otherwise be indistinguishable from `exit(1)`.
- **Event log** — pane lifecycle events (every exit with its code and signal, every
  close, auto-closes, PTY read errors) are appended to `muxel.log` in the data dir
  (rotated at 1 MB), so "why did this pane disappear?" is answerable even when
  the app runs with stderr discarded.
- **Content inset** — a small margin around the grid so a too-wide TUI truncates
  inside the pane rather than against the border.
- **Key routing** — `Tab` / `Shift+Tab` go to the focused terminal rather than
  moving UI focus. `Shift+Enter` / `Alt+Enter` send `ESC CR` so agent TUIs
  (Grok, etc.) can insert a soft newline; plain `Enter` stays CR (submit).
  `Alt/Option+Backspace` sends `ESC DEL` (delete word), `Ctrl+Backspace` sends
  `Ctrl+W` (delete word) and `Cmd+Backspace` (macOS) sends `Ctrl+U` (delete to
  line start), matching iTerm2's natural text editing and Warp. Unhandled macOS
  `Cmd` chords do not fall through as literal text.
- **Tab stays in a dialog** — with the command palette, Find in project or a dialog open,
  `Tab` / `Shift+Tab` go round inside the one in front, and not on to the buttons it covers.
  With one that has nothing to go to, such as the list of shortcuts, they still go on
  from a text field or a button behind it.
- **Agent draft shortcuts (macOS)** — enable **Forward agent editing shortcuts**
  in Settings → Agents and launch a pane from that preset. `Cmd+A` sends
  Shift+F1 (xterm F13) and `Cmd+C` sends Ctrl+Insert. Enable this only for agents
  that handle both keys. A selection made in muxel's terminal keeps priority for
  `Cmd+C`. The setting is off by default and also works through tmux.
- **Agent-first plain Ctrl+letter** — muxel app shortcuts that are plain
  `Ctrl+A`…`Ctrl+Z` (no Shift) do **not** fire while a terminal is focused, so
  agents receive them as normal C0 chords (Claude `Ctrl+S` stash, shell
  `Ctrl+R`, …). Muxel chrome prefers `Ctrl+Shift+*`. Exceptions that stay global
  in a terminal: `Ctrl+T` (new tab). `Ctrl+P` is special-cased (palette only when
  no terminal is focused). Extra chords can still be listed under Settings →
  Keybindings → terminal passthrough.
- **Ctrl+P shared with the agent** — the command palette is on `Ctrl+Shift+P`
  (always), while `Ctrl+P` opens it only when no terminal is focused — so a focused
  agent (e.g. opencode) receives it. Deselect the pane (click the toolbar) and
  `Ctrl+P` reaches muxel again.

## Editor & tools

- **Code editor pane** — open and edit files in a pane. The pane's Save button or
  `Ctrl+S` (rebindable; also `Cmd+S` on macOS) saves, docked or popped out, and
  `Ctrl+Shift+S` saves as. What a file holds decides, not its name: UTF-8 text up to
  8 MB can be edited. Anything else (a photo, a program, text in another encoding
  such as Big5) is never saved over, and its pane says why it can't be edited. A
  file over 8 MB also says so in a dialog when it's opened or saved. A save that
  fails is reported in the notifications feed and leaves the pane unsaved.
- **Multiple cursors** — `Alt+click` adds a cursor in the editor. `Alt+Shift+drag`
  selects a rectangular block. Typing edits all selected lines at once.
  Popping the file out into a new window keeps only one cursor.
- **File browser** — a second, toggleable sidebar (the project row's **files**
  button) showing the project's files as an expandable, gitignore-aware folder
  tree with a search box; click a file to open it in an editor. Resizable; width
  persists. Right-click a row for: copy path, copy relative path, reveal in the OS
  file manager, rename on disk, and open a terminal in that directory. A name
  that another file or folder has is refused, and a file open in the editor keeps
  its unsaved edits under its new name.
- **New files and folders** — two buttons at the top of the file browser, or a
  right-click on its blank space, add one to the project's folder; right-clicking a
  folder, or a file for the folder it's in, adds one there. Its name is typed in the
  tree: `Enter` makes it, `Esc` or clicking away doesn't. A path such as
  `docs/notes.md` makes the folders it's missing. A name that's taken is refused,
  never replaced, and one that leads out of the project or starts at `~` is too.
  A new file opens at once, Markdown in Raw, and the `Ctrl+P`
  palette's **＋ Create** makes its file the same way. Works on remote projects too,
  where a folder with no files in it shows only until the browser moves to another
  project.
- **Git marks in the browser** — each row carries its git status: `?` for a file git
  hasn't been told about, `A` staged, `M` modified, `D` deleted, `!` conflicted.
  Folders carry the strongest status beneath them, so a collapsed folder still shows
  that something inside is unadded. Right-click anything with something to stage for
  **Add to git** (a folder stages everything under it) — works on remote projects
  too, where the `git add` runs on the host.
- **Markdown & image rendering** — `.md`/`.markdown` files render as formatted
  markdown and image files (`png`, `jpg`, `gif`, `webp`, `bmp`, `svg`, …) render as
  images, both by default, with a header **Raw / Rendered** toggle to view the
  source (e.g. an SVG's XML or the markdown text). Remote SSH images (up to 64 MB,
  plus editable remote SVGs) are fetched over SSH into memory and rendered without
  reading the local disk. A photo has no source text, so it is view-only and has no
  toggle. Paragraphs combining inline images and line breaks render without
  crashing, including linked HTML images.
- **Links in rendered Markdown** — a click on a link to a file (`docs/setup.md`,
  `../src/main.rs#L10`, `main.rs:10:5`) opens it in the editor, starting from the folder
  of the Markdown file and going to the line. A middle-click opens it without taking
  the keyboard. A remote project's links open from its host, at the top of a file that
  isn't open yet, and don't take the keyboard either if you went elsewhere before the
  host answered. Web and mail links go to the system. muxel doesn't
  open anything else, such as a network share or another app's address: a
  notification names it. The same goes for a file that isn't there or that its host
  can't read, a folder, and a PDF that would need another program. A heading in a link is
  left out, and so is a line in another Markdown file, which opens rendered: both
  open at the top. This holds wherever muxel renders Markdown.
  A chat, the release notes and a diff have no folder to start from, so only their
  web and mail links open.
- **PDF viewing** — opening a `.pdf` (from the file browser, Ctrl+P, a Changes row
  or a terminal link) shows it in the built-in browser, whose system webview renders
  PDFs on macOS and Windows; on Linux, or with the built-in browser off, it opens in
  the system's PDF viewer. A remote project's PDF (up to 64 MB) is first copied over
  SSH into muxel's data folder, and opening it again fetches a fresh copy; copies not
  fetched for a week are removed. Its page opens at once, showing the copy fetched
  before or a note that the PDF is on its way. If the PDF can't be read, the page says
  so (or keeps the earlier copy) and the failure is reported in the notifications feed.
  The page syncs like any pane: another desktop sharing the project shows its own copy
  (fetching it if needed), and on Linux the pane offers to open it in the PDF viewer.
- **Copy as rich text** — a rendered Markdown pane's header has a **Copy as rich
  text** button (also in the Ctrl+P palette) that copies the whole document as
  formatted HTML, with the Markdown source as the plain-text fallback. Pasting into
  Outlook, Gmail or a word processor keeps headings, lists, bold, links, code and
  bordered tables; task items show ☐/☑, web images come along, and local images
  become an `[Image: alt]` placeholder to insert by hand. Links to files beside the
  document become their text; links within it keep their targets. Raw HTML keeps
  only the elements and attributes mail understands and only web and mail links;
  script and style tags paste as text, as GitHub shows them.
- **Rendered-text copy parity** — Ctrl+C and Ctrl+Insert copy the exact selected
  text in rendered Markdown, images, and settings fields without intercepting Ctrl+C
  from a focused terminal.
- **Resource reuse** — opening a file that already has an editor tab focuses
  that tab and reloads it from disk (or over SSH) when its buffer is clean; dirty
  buffers are never overwritten. File links can jump to `#L12C4`, and HTML links
  (local or remote over SSH) open in the browser preview while HTML source panes
  offer a **Preview** action.
- **External file freshness** — open local text files, including rendered Markdown,
  update within 500 ms when another tool writes them. Refresh keeps cursor and scroll
  position and leaves keyboard focus where it was, so an agent rewriting an open file
  doesn't pull your typing into it. Automatic refresh waits for IME composition to
  finish. Cancellation that restores the clean text allows refresh; committed text
  stays local. Dirty buffers show
  **Reload / Keep mine** instead of being overwritten. A save reads the file again
  first, so it can't replace what an agent wrote a moment ago: it writes nothing and
  shows the same choice, also for **Save** in the question that closing asks. A file
  that was only touched, or holds the pane's own text, asks nothing, and a pane
  without edits takes the new text. Explicit **Reload** reads the file once more and
  discards local edits, including any active composition; they stay if there is no text
  to take. Closing asks to save composing text,
  and popping out preserves it as unsaved. Deleted or unreadable files remain open
  with a warning; saving over one that can no longer be read as text waits for its
  **Keep open**, which counts for the version it was shown with; only with a file too
  large to read, a save can't tell which version it is.
  An empty pane is never saved over such a file. If the file never held any text,
  **Keep open** shows why it can't be read instead; if you emptied one that did, the
  pane stays unsaved. The same behavior works in main, secondary, and popped-out editor
  windows.
- **Resources open beside their pane** — a file, diff or web page opened from a
  pane (a terminal link, a pane's diff button, an HTML **Preview**, a page's
  new-window link) opens as a tab in the pane next to it, whatever that pane
  holds: the one on its right, or on its left when it sits at the right edge. A
  link goes beside the pane it was clicked in, even one that didn't have focus.
  A pane with no neighbour in its row splits once, and its later opens join that
  new column. Opens with no pane behind them (the file browser, palette, find
  panel, sidebar or git panel) join the nearest pane of the same type instead,
  and so do links from a popped-out terminal or page, which has left the layout;
  those open in the window showing its project. A middle-click or **Open in
  new tab** places the resource the same way and leaves focus where it is in
  every window, even when the file jumps to a line or reloads. A file already
  open anywhere (a remote one, on the same SSH host), or a page already showing
  in the same project, is refreshed and
  focused where it is: a popped-out one's own window comes to the front;
  otherwise the window showing its project does, or the main window switches to
  that project. When that's another window, the one the
  link was clicked in keeps its own focus. A resource focused in the main window is
  shown even when the Dashboard or another hotbar view covered the panes. Explicit New
  Tab and New Pane commands still use the requested placement. Opening a
  resource as a tab preserves the surrounding split geometry, including narrow
  resource columns.
- **Resize preferences** — project, file/memory, and right-hand tool sidebars keep
  their preferred logical-pixel widths as the window changes size. The center
  splits redistribute proportionally at every level. Temporary minimum-size
  clamps do not save over those widths or proportions; enlarging the window or
  reopening a sidebar restores its preference. Divider dragging updates the
  preference, and double-clicking a center divider makes its split equal.
- **Git diff panel** — a toolbar button (far right) toggles a collapsible
  right-side panel with two tabs:
  - **Files** — the active project's changed files (added / modified / deleted /
    renamed / untracked, color-coded). Click a file to open its diff in a dedicated
    OS window, which opens at once and shows the diff when git answers, or why it
    couldn't. It has its own title bar and a **Split / Unified toggle** (remembered):
    **Unified** is a colored diff (green additions / red deletions) whose text is
    selectable + copyable (read-only); **Split** is a side-by-side view (old left /
    new right, aligned, changed rows tinted green/red with line numbers) for quick
    at-a-glance reading. Re-clicking focuses the existing window. Per-file context menu:
    View diff, Stage, Unstage (not for a file in conflict), Discard (with
    confirmation; it takes nothing if the project's folder has got a repository of its
    own since the list was read), Open file. A footer commits **all** changes with a
    message. A project opened in a folder below its repository's root lists the whole
    repository's changes, as git does, and every action works on the file listed,
    inside the folder or not.
  - **Worktrees** — every worktree of the active project, expandable to its changed
    files (same rows + diff windows): what it committed since leaving the branch it
    was made from (its diffs run from where the two meet; View diff and Open file
    only), then what it hasn't committed, or what git said when it couldn't list
    either. For one of a remote project, no files are listed. Per worktree:
    **Merge into…** any branch
    (checks it out + merges, then offers to remove a local worktree when all of its
    work is in that branch and it has no submodules set up), and **Delete** the
    worktree + its branch (enabled only when no instance is loaded in it). muxel
    looks in it first. The question then names the branch and says how many commits and
    uncommitted files aren't in the project yet, also when another branch is checked
    out in the worktree, and whether it has submodules or other repositories in it, or
    that muxel couldn't check, as on a host. The worktree stays in the list until git
    has removed it, unless git can't read it, and no pane of that worktree opens
    meanwhile.
  Works for local and remote (SSH) projects; panel width persists per workspace.
  While the panel is on screen, docked or as the **Changes** view, the Files list of
  a project on this computer refreshes once something it shows has changed: a file
  edited, added or deleted, a commit, another branch, an edited `.gitignore`. A build
  into a folder that git ignored at the last refresh doesn't wake it, unless a `.git`
  appears or goes there, and it looks every thirty seconds anyway. On Windows, while
  the list is open the folders above the project can't be renamed. The Worktrees
  list, a remote project and a repository with submodules refresh 1.5 s after the
  last read. Each refreshes as soon as it can after a git
  action in muxel or a project switch (for a workflow's commit, at the next
  one-second check).
  Covered by another view it starts no git, and refreshes as soon as it's shown again.
  Until that list is there, its rows are only to look at.
- **Git diff pane** — a simpler read-only pane showing the working-tree diff for a
  directory. From a pane's diff button it opens as a tab beside that pane; from
  the project menu or a worktree's **View changes** it joins the nearest diff
  tab, if there is one. A muxel worktree's diff compares it with the branch it was
  made from, from where the two meet, as a pull request does: the worktree's
  commits and its uncommitted edits, without what that branch gained since. A
  worktree made before muxel recorded its branch compares with the project's
  current branch. While it's on screen, docked or popped out, it refreshes
  when a tracked file under its folder changes or HEAD's branch (or a worktree's
  base branch) moves, once the
  writes have been quiet for 0.3 s (at most 2 s into a steady stream, and at
  most once a second), and keeps your scroll position. New untracked files and
  build output don't wake it, and it re-checks every 30 s anyway, re-reading
  which files are tracked if HEAD or the index changed unreported. Where the
  folder can't be watched (a checkout with more than 4096 tracked folders on
  Linux, a repository with submodules, or git pointed elsewhere by `GIT_DIR`),
  it refreshes every 1.5 s instead. A pane hidden behind another tab, another
  view or a maximized pane runs no git, and refreshes as soon as it's shown if
  it may be stale. The ↻ button, reopening and popping out never wait on git.
  On Windows, while the pane is open the folders above its folder can't be
  renamed.
- **Command palette / global search** — quick navigation and search across the
  workspace. Typing an issue number (`#12`, `acme/widgets#12`) offers **Open
  issue**, in the GitHub repository of the session it was opened on, as a link from it.
  *Close pane*, *Restart agent*, *Clear scrollback*, *Copy as rich text* and reading
  aloud are for the pane that was active when you opened it, also if you go to another
  window and back. If the pane has closed or restarted when you pick, no other one gets
  the command, and the notifications say so. The palette closes when you go to another
  pane or project in the main window, or when another pane there becomes the active one.
  The first three also leave it alone while another tab, a maximized pane or the
  Dashboard hides it. The notification then names it, so that you can pick it first.
  While the palette is open, the shortcuts of *Close pane*, *Clear scrollback*, *Save* and
  reading aloud work only if that pane is the active one. After a visit to another window
  it needn't be. In *Find in project* they work only on a pane of the main window.
- **Find in project** — search within the active project.

## Sidebar & projects

- **Empty-workspace onboarding** — a fresh workspace shows a centered get-started
  screen (the muxel mark, an **Add a project** folder picker, a **New remote
  project (SSH)** shortcut into the wizard, and the keyboard-shortcuts chord) in
  the work area until the first project is added.
- **Project list** — projects with live per-agent status rows; collapse a project.
  Removing one closes its panes, so the question names each editor in it with unsaved
  text.
- **Project text color** — customize each project's label text color via a color
  picker (palette swatches, HSLA sliders, and hex input, with one-click reset to
  the theme default) from the sidebar context menu (**Text color…**) or
  Settings → Projects; colors persist per project in the workspace and apply to
  the sidebar and All Agents dashboard.
- **Branch label** — each project row shows its git repo's current branch with a
  branch icon (refreshed live), including a new repo's branch before its first
  commit, spelled as the switch-branch menu spells it. A local repo's branch
  comes from the git run that lists its branches, which runs when its HEAD or
  branch files change and otherwise every five minutes (every minute where
  those files can't show what git reads, as with `GIT_DIR` set).
- **Project git** — right-click a git project for: git diff (opens the diff pane;
  local projects), switch branch (submenu), new branch, commit, pull, push, fetch,
  and stash / pop / drop stash; each runs off the main thread and toasts its
  result. **Commit…** opens at once, lists the changed files when git has read
  them, and says so when git can't. Destructive actions (switching with a dirty tree, pop/drop stash) ask
  first.
- **Git command** — the project git menu's **Git command…** runs any git command
  you type (`log --oneline -10`, `rebase --continue`, …; a leading `git` is
  optional) in the project's repo, on the host for a remote project, and shows
  its output and exit code in the dialog, which stays open for the next one.
  When git runs on Windows, type paths with their usual backslashes (e.g. `add src\app.rs`).
  A backslash escapes only a double quote, so use double quotes around words
  containing spaces or apostrophes (e.g. `add "my file.txt"` or `commit -m "it's done"`).
  The line is split into arguments but never runs in a shell, so
  `&&`, `|` and `$(…)` reach git as plain text. No terminal is attached: an editor
  git opens accepts the message it prefilled and a credential prompt fails
  instead of waiting. Closing the dialog mid-run reports the result as a
  notification.
- **Reviewed commit** — the commit dialog lists every changed/untracked file with
  a checkbox (all checked by default); only the checked files are committed, so
  stray files are never swept in. The button shows the count (e.g. *Commit (3)*),
  and a clean tree just toasts “Nothing to commit”. Neither this nor **Commit all** in
  the Changes panel commits a file that git lists as in conflict while git still finds
  conflict markers in it. When **Commit all** fails, you get your message back if the
  same project is open and the message box is empty.
- **Reorder & rearrange** — reorder projects by dragging a row, or right-click a
  project → **Move up** / **Move down** (disabled at the ends) for an explicit,
  discoverable alternative; the order persists. Swap/move instances between panes
  from the sidebar.
- **Instance names** — muxel persists each program's changing auto-title after a
  short debounce, so restored panes and resume views keep their useful names.
  Custom inline names remain a separate override; clearing one falls back to the
  latest auto-title. Rename opens with the current value selected in a full-width
  editor and commits on Enter or blur without the opening click prematurely
  saving it. Bare session UUIDs and transient startup titles such as `cmd.exe`
  or the agent executable name are never used as display names.
- **Resizable sidebar** — drag to resize (up to half the window); width persists.
- **Fullscreen mode** — `F11` (rebindable) toggles OS fullscreen with the sidebar
  fully hidden. A floating pill at the left edge brings the sidebar back without
  leaving fullscreen; `F11` again exits and restores the previous sidebar state.
- **Multi-monitor** — right-click a project → **Open on display N** to give it a
  full muxel window (toolbar + panes) on that monitor; switch projects and panes
  there like in the main window. It opens with the **sidebar hidden** — the window
  exists to show one project, so the project list starts out of the way; its title
  bar's toggle (or Ctrl+Shift+B) brings the sidebar back for that window alone.
  One window per project: selecting a project that's open elsewhere **raises** its
  window instead of stealing it, and picking one of its agents (sidebar,
  dashboard, palette) focuses it there. Coming back to a window, by `Alt+Tab` or
  its title bar, makes its own pane the active one again: the one with its
  keyboard, or the one used last there if you had clicked the toolbar. So
  shortcuts and toolbar buttons act on the agent in front of you. A palette you
  opened from another window is still for the agent there. A dictation
  started in another window still goes to the agent it was started for, and ends
  on it, in its own window. That window comes to the front if you're still in
  muxel when the words arrive, and didn't go on somewhere else in between. Where the desktop won't let muxel bring another
  window forward, as Wayland may, what you type goes to no agent until you click
  one.
  Every project window's monitor + exact position/size is saved **in the
  workspace**, so reopening the workspace restores each window right where it
  was — dragging a window to another monitor updates its pin, and a
  disconnected monitor keeps the pin for when it returns. **Bring back to
  main window** or closing the window returns the project, with the unsaved text in
  its editors, also while the main window is minimized. Heavy chrome
  (settings, command palette, notification feed) stays in the main window, which
  is raised automatically when needed, and what you type next goes into the
  palette, Find in project or the Broadcast bar there. That bar writes to the
  agents in the main window. But a confirmation about a *pane*
  ("Close terminal?", "Close other tabs?") opens in the window showing that
  pane, and raises it, so the prompt is never stranded on another monitor.
- **No auto-created project** — start empty; add projects via a folder picker.
- **No duplicate projects** — opening a folder that's already a project in this
  workspace is refused with an “already open” error instead of adding a second
  copy. The same goes for remote projects (same host + directory): the
  new-remote-project wizard stays open and says so inline. Symlinked or
  trailing-slash spellings of the same path count as the same project, and on
  Windows hosts so do differences in case or separator.
- **Startup agents** — save the project's open agents as a startup set (preset +
  worktree flag) and relaunch them in one click from the project menu.

## Remote development (SSH)

- **Remote projects** — create a project that lives on a remote host over SSH
  (the project list's network button → pick a host, enter the remote directory,
  optionally verify it). Shells and agents then run on the remote, in a pane that
  behaves exactly like a local one. Local muxel still owns the UI, layout, and
  settings. Settings → Projects shows a remote project's directory, and the host it
  runs on, as a text field with a **Verify** button that checks over SSH that the
  directory exists; **Save project** moves the project there. New panes start in
  it, while panes already open stay where they are; a directory another project
  already uses is refused.
- **Import an agent you started outside muxel** — a project's right-click menu has
  **Import…**, which scans for agents running, or last run, outside muxel and lists
  what this project can take over. A **tmux session** is the best case: muxel
  attaches a pane to it, the agent keeps running exactly as it is, and the pane
  survives a restart — this works for any program, including opencode and Amp,
  which can't resume a conversation. An agent **running outside tmux** can't have
  its terminal taken over at all, so muxel offers to resume its conversation in a
  new pane instead and says plainly in the row that the one you started keeps
  running on it too. A **past conversation** with nothing running on it is the clean
  case: muxel starts the agent and resumes where it left off. Rows are ordered with
  the project's own first, then the ones muxel can genuinely attach to, then the
  most recently used; sessions elsewhere on the machine are still listed, tagged
  "outside this project", so you can pull one in deliberately. Each row says what
  that agent was working on, which is what tells two sessions in the same directory
  apart: a live pane's own title (`Quest changes review`), or, for a conversation,
  the summary the agent wrote for it — falling back to the prompt it opened with,
  unwrapped from the slash command that carried it. A pane that hasn't been given
  anything to do yet says nothing, rather than filling the row with the agent's own
  name. Anything a pane
  already holds — a session or a conversation — is left out, so importing can never
  put two panes on one agent. If a pane has got the conversation since the list was
  made, Import opens that pane. A session's name is read as it is, accents included,
  even on a host that gives SSH commands no UTF-8 locale. Works for remote projects
  over their existing SSH connection; Windows hosts have no tmux and no
  conversations to find.

- **Running agents are picked back up** — opening a remote project looks for muxel
  tmux sessions still alive on the host in that project's tree, and re-attaches a
  pane to any the workspace no longer has an instance for. An agent whose workspace
  was lost keeps running on the host with nothing pointing at it; this brings it
  back mid-conversation, exactly where it was, rather than starting a second one
  beside it. It adopts only muxel's own sessions, only within the project, and never
  one a pane already owns or one you deliberately closed — your own tmux is left
  alone. A pane already owns its session even when its saved record names the
  wrong tmux server, as a copy of the layout from before a restart moved the
  session does, and a pane in another project on the same host (one nested in
  this project's folder, say) owns its own, so neither comes back as a second
  pane on the same agent. A project connecting in the background leaves your
  active pane and keyboard alone. If you pick a tab or open the command palette
  while a host connects, you can keep typing there when it finishes.
- **Closing a remote agent really stops it** — closing a remote pane kills its tmux
  session on the host, and muxel *confirms* the session is gone rather than assuming
  the kill landed. A kill that fails (a blip, a host that is busy or briefly
  unreachable) is retried over the following half-minute, and anything still
  unfinished is finished on the next connect to that host — aimed at the session's
  real name, even if the host has been renamed since. Until it is confirmed dead, the
  close is remembered, so a session whose kill is still in flight is never adopted
  back into a pane: a closed agent stays closed across a muxel restart. A confirmed
  close is still remembered for the rest of the run, so a connect that listed the
  host's sessions a moment before the kill landed can't bring the pane back either.
  Unconfirmed closes are listed in the developer log. On a host without tmux no session
  can run, so the close is done at once. Only where tmux was removed and left a socket
  behind can muxel not tell. Closing or quitting a terminal that was started without
  tmux ends no session. Another computer can run the same pane in one, and it goes on.
  A worktree that such a session may be working in is kept, whatever was chosen for its
  files.
  Discovery and import retain the session's socket as well as its name. Attach,
  restart, close and quit use that owner, leaving a same-named session on another
  socket alone. Older panes resolve their owner before teardown. Claim cleanup
  includes any socket discovery in its two-second deadline and reaps timed-out
  commands before returning.
  Recorded named sockets round-trip across desktop and phone, including names a
  newer peer introduced, without dropping the rest of a shared layout. A restart
  whose owner cannot be saved or confirmed stops with an error instead of silently
  reattaching the old agent.
  A legacy close saves its selected server before the first kill and keeps that
  owner through lost replies, retries and reconnect cleanup. Only one restart
  per pane can resolve and stop a session at a time; stale completions from a
  closed pane or a previous workspace cannot overwrite its new owner. A pending
  restart follows its project back to the main window if its original window
  closes. The iOS companion serializes all layout changes with ownership binding,
  verifies saved pane membership before attachment even for an unchanged owner,
  preserves an already saved owner when a stale attachment disagrees, and rebuilds
  that attachment once from the refreshed layout. It discards stale publication
  after a project switch. Its host status sweep
  includes recorded named sockets and uses the same session as attachment.
- **Remote Windows hosts** — a saved host can be marked **Windows**, and muxel then
  speaks PowerShell to it instead of `sh`: panes, the file browser, editor saves,
  layout sync, the memory file, project scan, remote git, and the connection test
  all work the same as on a Linux host. Every command muxel sends is encoded so it
  reads identically whether the host's OpenSSH `DefaultShell` is `cmd.exe` (the
  Windows default) or PowerShell — there is nothing to configure on the far side
  beyond enabling the SSH server. Interactive panes run PowerShell, pwsh 7+, or
  `cmd.exe`, chosen per host, and load your profile so agents installed by npm or
  winget are on `PATH`.
  Paths, file contents and arguments retain literal apostrophes, including
  smart quotes; the same quoting handles Windows system speech text and voices.
  The one real difference: Windows has no tmux, so a pane there lasts as long as
  its SSH connection rather than outliving it. On reconnect muxel relaunches the
  pane and the agent resumes its saved conversation, so the thread survives even
  though the process does not — and the tmux options are hidden for Windows hosts
  rather than offered and quietly ignored.
- **Scan for remote projects** — in the new-remote-project wizard, "Scan for
  projects" searches the host for existing muxel projects (`.muxel/workspace.json`
  markers, heavy dirs pruned) and lists the found roots; clicking one fills in the
  directory and name so you can open it without typing the path. Mirrors the iOS
  companion app's host scan.
- **SSH host library** — Settings → Hosts manages saved hosts with the common
  options: hostname/alias, port, user, auth (ssh-agent, key file, or password),
  ProxyJump, agent forwarding, host-key policy, keepalive, compression (for slow
  or high-latency links), and extra `-o` options. Two safe defaults are applied
  automatically: a `ConnectTimeout` so an unreachable host fails promptly instead
  of hanging a pane, and `IdentitiesOnly` when an explicit key file is set (so ssh
  doesn't offer every agent key first and trip the server's `MaxAuthTries`) — both
  overridable via a matching extra `-o`. A "Test connection" button verifies a host.
- **Changed host key dialog** — when a host's key no longer matches `known_hosts`
  (a reinstalled server — or a man-in-the-middle), connection tests, project
  connects, and remote git operations raise an actionable dialog instead of a raw
  OpenSSH error: the stored and newly presented `SHA256:` fingerprints side by
  side (mirroring the iOS companion's prompt) with a destructive **Trust new
  key** button that removes the stale entry via `ssh-keygen -R` (hashed entries
  and `[host]:port` forms included) and retries — the reconnect then re-pins the
  new key through ssh's `accept-new`. Cancel keeps refusing. Host-key state lives
  entirely in OpenSSH's `known_hosts`; muxel keeps no key store of its own.
- **Login identities** — Settings → Identities defines reusable logins (a name +
  user + auth + key file or keychain password). A host can reference an identity
  instead of entering credentials inline, so one login is defined once and shared by
  many hosts (and rotated in one place). Selecting an identity on a host hides its
  inline credential fields; the password is stored once in the keychain under the
  identity and reused across every host that references it. Deleting an identity
  falls its hosts back to inline/ssh-agent.
- **Secure passwords** — saved SSH passwords are stored in the OS keychain (Secret
  Service / macOS Keychain / Windows Credential Manager), never in muxel's config,
  and fed to ssh via `sshpass`. Password auth requires `sshpass` (Linux/macOS only;
  the panel warns when it's missing) — Windows uses key-file or ssh-agent auth,
  which work everywhere. A password you type is only used for the address and login
  it was asked for. If those change while the prompt is open, muxel asks again when
  the new ones need a password that isn't saved. It always asks in its main window,
  whichever of its windows needs the password. The prompt has the keyboard there, and
  a pane whose restart on a host finishes meanwhile doesn't take it. The command
  palette, Find in project and Broadcast won't open while the password prompt is up.
- **Resilient sessions** — remote panes default to a persistent tmux session on
  the host, so a dropped connection is survivable: reconnecting re-attaches the
  still-running agent. If the SSH client for a remote project cannot start (or
  its host is not configured), the pane shows the error and never opens a local
  shell. Closing a pane whose SSH launch or remote tmux lookup failed leaves the
  host's tmux session alone, and a runner or loop keeps its task text for Restart
  without sending it on reopen.
  A host without tmux starts nothing in that pane, which says so:
  install tmux there or turn the host's "Persistent tmux session" off, and restart the
  pane. A host's panes share multiplexed SSH connections across all
  of its projects, at most 8 panes to a connection — under sshd's default limit of
  10 sessions per connection, past which the host refuses the next one ("Session
  open refused by peer") and the pane has to open a connection of its own. muxel's
  own git, layout-sync and tmux calls ride a separate connection, so a background
  poll never takes a pane's place. Projects opening together (a workspace, launch)
  wait for the first to connect instead of each opening its own, that connect brings
  up every connection its panes are about to use, and "Connected to …" is shown once
  per host rather than once per project.
  Launching a tmux session (remote, or a local tmux-mode project) enables tmux
  `mouse on`, so the pane's scroll wheel scrolls tmux's own copy-mode history
  instead of just the visible screen.
- **Survives a dropped connection** — every SSH connection keeps itself alive with
  periodic probes (`ServerAliveInterval`), so a drop (Wi-Fi blip, laptop sleep, host
  reboot) is *detected* — roughly a minute of silence — instead of the pane freezing
  on a dead socket forever. A dropped remote tmux pane, docked or in its own window,
  then shows **"Connection lost — reconnecting…"** (not "exited"), because its
  session is still running on the host,
  and muxel keeps retrying on its own — backing off to one attempt every 30s, for as
  long as the outage lasts — until the host is reachable and reattaches the agent
  right where it left off. Resuming a laptop whose Wi-Fi isn't up yet just costs a
  retry or two. After a reboot of the host a docked pane's agent starts again and
  resumes its conversation, and a docked pane that was closed on another computer
  meanwhile normally disappears. A pane already in its own window can start again here
  after a host reboot or after somebody closes it elsewhere. One popped out during an
  outage can stay stopped after a later reboot. Restarting muxel can open it again.
  An owner lookup or terminal launch already recovering a pane keeps
  its place across retry ticks; an attempt still pending after 60 seconds yields
  to a new attempt so a hung worker cannot stall recovery forever.
  The notification feed reports an outage once per host, not per pane:
  one entry counts the panes still reconnecting and turns into "reconnected" when
  they're all back, so waking with a dozen agents running is one line, not two dozen
  (dismiss it and it stays dismissed until the next outage). On a laptop, a drop
  noticed while the lid is shut (a Power Nap, maintenance or wake-timer wake in your
  bag) waits for the lid to open before
  reattaching — attaching resizes the host's tmux window, which would otherwise yank
  it out from under you if you're using that session from another machine. Working
  lid-down on an external display reconnects as usual. Works on macOS, Windows, and
  Linux with systemd-logind or elogind. (Tune or disable the probe per host in
  Settings → Hosts → Keepalive; blank uses a 20s default, `0` turns it off.)
- **Reconnecting never resizes someone else's session** — a remote tmux pane joining
  a session another client is already attached to stays out of the window size
  (tmux 3.2+'s `ignore-size`), so a laptop reconnecting on a desk, asleep or
  unattended can't resize a session you're using from another computer. Once you
  type, paste, click or scroll in a terminal on that machine, its panes take part in
  the size again, and the window follows whoever used it last, as tmux always does.
  A host's panes take the size back together in one ssh, and one that can't reach
  its host tries again shortly instead of staying cropped to another client's size.
  A pane alone in its session attaches normally and always follows its own size;
  with tmux older than 3.2 on the host, panes attach the old way.
- **Reattaches everything on launch** — on startup muxel reconnects the tmux panes of
  *every* remote project in the background, not just the one you had open, so agents
  left running on your hosts come back automatically. Hosts that would need a password
  you haven't saved are skipped (no password storm) and reconnect when you open them.
- **Roaming layouts** — a remote project's pane layout is mirrored to the host at
  `<remote_root>/.muxel/workspace.json`, so opening the same project from another
  machine restores the whole session (the tmux-backed panes re-attach to their
  still-running agents). muxel pushes the layout as you rearrange panes and, on
  connect, loads whichever copy — local or remote — is newer; the replaced copy is
  kept as a one-level backup on each side. A machine coming back after changing
  nothing takes the host's copy whenever it differs from the one it last saw, so
  its old copy never overwrites what other machines recorded meanwhile — which
  conversation each pane is in, which tmux server its session runs on. A machine
  waking from sleep that finds a pane's session ended (another machine closed it)
  closes the pane without counting that as a newer change, so it takes the host's
  layout instead of pushing its old one over panes opened meanwhile. When both
  machines changed the layout while apart, the newer change wins, but panes that
  either of them opened in the meantime are kept, attached to their running agents,
  rather than dropped. Automatic
  for every remote project; no setup required. **Changes sync live**: while connected, each side re-reads the
  shared file every few seconds and applies a peer's changes in place — panes a peer
  adds appear, attached to their running tmux sessions; panes it closes go away;
  renames carry over — without restarting any pane both sides share. Only real
  layout changes are pushed: a pane's size and agent status are per-machine and never
  trigger one. A re-read that started before this machine's own push is thrown away
  rather than mistaken for a peer's change, so a pane you just closed never pops back
  on a slow connection. A failing push is reported once (not on every retry) and
  retried in the background. **Unsaved text stays**: an editor with unsaved text whose
  pane is closed or popped out on another machine stays open here, and a note in the
  feed names the file. From then on only this machine has the pane. A restart keeps the
  pane, but not the unsaved text. If the pane comes back there, it opens here as well,
  as a second editor of the file, and the second of the two to save asks before it
  overwrites the first. Reconnecting a project keeps unsaved text too.
- **Shareable local projects** — a *local* project also mirrors its layout to
  `<root>/.muxel/workspace.json` (and git-ignores `.muxel/`) when tmux mode is on,
  so its panes are tmux sessions a peer can attach to. The iOS companion app can
  then SSH into the machine, read that file, and bring up / drive the same panes —
  the desktop didn't need to be opened as a "remote" project. The shared
  `tmux_session` name keeps a pane addressing the same session from either side.
  Panes a peer creates over SSH — the iOS app, or muxel on another machine that
  opened this one as a remote project — show up in the local window within a few
  seconds, attached to the peer's tmux session (found by the pane id at the end of
  the session name when the peer didn't record one). Opening a folder that another
  machine already has as a remote project (or the iOS app works in) brings up its
  saved panes, attached to their running agents, instead of a fresh pane. If none were
  left open there, it starts with a fresh one, and the panes you open are saved from
  then on. A folder like that which was already open when muxel was updated to do this
  still loses its panes once, on your next visit or at the next start.
- **A shared layout starts nothing by itself** — the layout file lies in the
  project's folder, where a repository you cloned, or anyone who can write there,
  can put one. So a pane this computer only knows from that file is attached to its
  tmux session while that runs, and that is all: its command is not started, nothing
  is typed into it, and none of its variables reach a program on this computer. When
  its session isn't running, the pane shows the command, its folder and any
  instructions for its agent, with **Start it here** (from then on it is a pane of
  this computer like any other) and **Look for it again** (another computer may have
  started it since). A pane you opened here stays yours unless the file changes what
  starting it would run. A diff pane from the file only runs git in the project's
  own folder, and a page from it only opens from the web. A worktree or pane folder
  from the file is left out when git would take it for a repository of its own (a
  folder laid out as one, with no `.git` entry, whose settings git would follow),
  and so is a branch name that git would read as an option. An HTML file's page, and
  an editor or folder on a file server (`\\host\share`), wait too: the pane names the
  file and opens it with **Open it here**.
- **iOS companion** — the iOS app (`ios/`) peers with a desktop over SSH/tmux;
  its features are listed under **iOS companion** below.
- **Reconnect on failure** — when a remote project's SSH connection fails (or
  drops), the pane area shows the error with **Reconnect** (re-runs the connect
  pre-flight, re-syncs the layout, respawns panes) and **Scan for projects**
  (opens the wizard preset to that host and scans it) buttons; both are also in
  the project's right-click menu, so a live-but-flaky connection can be retried
  without reselecting the project.
- **Remote git** — the branch label and the project git menu (switch/new branch,
  commit, pull, push, fetch, stash, and any typed git command) operate on the
  remote repo over the shared connection; remote status is polled off the UI thread. Every 5 s one ssh call
  reads a remote project's branch and its branch list together, which needs
  git 1.9 or newer on the host; where the host's git can't list them, an error
  notice says so with git's message, once per host until a poll where every
  read on that host succeeded. A read that fails, git's or ssh's, keeps the
  branch last shown, with no expiry, until a read succeeds. The switch-branch
  menu lists branches only, with no line for a detached HEAD, a rebase or a
  bisect.
- **Remote files** — the file browser lists a remote project's files over SSH
  (gitignore-aware via `git ls-files`, else `find`); opening a file reads it over
  SSH into the editor (up to 8 MB, as for a local file) and Ctrl+S writes it back.
  A save reads the file again first: if it changed on the host since it was opened,
  nothing is written and the pane offers **Reload / Keep mine**. The host receives
  the whole text before it touches the file, so a dropped connection never leaves
  half of one, and what you type during an upload stays unsaved. Open-in-terminal
  opens a remote shell in that directory.

## Web panel

- **muxel in a browser** — Settings → Remote → **Web panel** serves the open workspace
  to a browser on this computer, or on another device such as a phone. It is off by
  default. It shows the sidebar with its projects, worktrees, panes and their status,
  tabs and splits, and live terminals with colors, links, mouse and scrollback, in
  muxel's own theme and language. You can type, paste and click in every terminal, and a
  click on a file, a page or an issue that one names opens it.
- **Scrolling back there** — with the wheel, or with a finger, which also throws the text
  along. It works the same in tmux, and in agents that scroll their own transcript.
  **Scroll to bottom** shows while you look at something older. Whatever you type goes to
  the program at the end, also when tmux had scrolled back in its copy mode.
- **On a phone** — one pane at a time, in the phone's own width, so that nothing is cut
  off; the desktop takes the size back with a click or a key. A message field below the
  terminal corrects and dictates like any other, and a row of keys has what a phone's
  keyboard lacks. Swiping sideways goes to the next pane, and the tabs at the bottom lead
  back to the panes from every view. The menu shows the projects; **Views** at its bottom
  unfolds the dashboard, changes, memory and the others. Files open for reading, with
  **Edit** to type in them. The page keeps above the keyboard. Added to the home screen it
  opens full screen, as an app of its own.
- **Text size on each device** — the page's Settings → **This browser** has the size of the
  text in terminals, files and diffs, and two fingers on a terminal change it too. Each
  device keeps its own, whatever size and zoom the desktop has.
- **Answering agents from a phone** — while an agent waits with a question, its choices
  are buttons over the terminal: permission requests with the command they are about,
  questions with what the agent says about each choice, several to tick with **Submit**,
  and whether to trust a folder. A tap answers only the question it was shown for. The
  card can be hidden to read what is under it.
- **Who can connect to it** — besides a password, a list of allowed addresses and
  networks, such as `192.168.1.0/24` or `192.168.1.0/255.255.255.0`. Anyone else gets no
  answer at all, neither from the panel nor from the web pages it passes on. On Linux,
  Settings has the `firewall-cmd` or `ufw` command that opens the ports, for just those
  on the list if there is one.
- **Running agents from there** — open agents, tabs and splits, in a new git worktree or
  one that was kept; duplicate, restart, rename, pin and close panes, with the same
  countdown and **Undo** as on the desktop; drag tabs and panes to another place, and
  drag the dividers. Switch **Auto** on for an agent, with a message of its own if you
  like, and save or launch a project's startup agents. Run tasks, snippets, loops and
  workflows, also those from shared libraries, stop or pause workflows, and send one
  message to the agents you pick. Questions such as "Close terminals?" are asked in the
  browser that caused them.
  Closing the last pane of a worktree there never deletes work: a worktree that still
  has some is kept. The password of an SSH host is asked for there as well.
- **Git from there** — the project's git menu, a **Changes** panel with the changed files
  of the project and of each worktree, diffs in one column or side by side, staging,
  discarding, and commits of everything or of the files you tick. Worktrees can be
  pushed, merged, taken back to their base and deleted, with the same questions as on
  the desktop. Making or opening a pull request gives a link to GitHub.
- **Files from there** — a **Files** panel with the project's tree, git's marks and
  searching by name or by what is in the files; new files and folders, renaming,
  downloads, and uploads by picking or dropping files. An editor pane edits text with
  syntax colors, shows Markdown formatted and pictures as pictures, and copies Markdown
  as rich text. PDFs open in the browser's own viewer. A save never replaces what an
  agent wrote meanwhile: you choose which one stays. What you typed stays while you
  look at other panes, until the page is closed.
- **Pictures and files for an agent** — paste or drop them on a terminal, or attach them
  from its menu or the phone's key bar: muxel keeps the file for a week and pastes its
  path.
- **Every view from there** — **Chat** with its history, models and attachments;
  **Workflows** as cards with their runs, and an editor for their steps, schedule and
  reviews; a project's shared **Memory**; **Accomplishments** and **Reminders** of every
  project, with an alarm in the browser when one is due; and, with muxel Cloud,
  **Tasks** and what your team is working on.
- **Editing what you made** — the browser's Settings edits agents, tasks, snippets, loops,
  workflows, skills, shared libraries, SSH hosts and identities, and each project's
  options. A save is refused if the same thing was changed on the desktop meanwhile, and
  what you typed stays. muxel's own preferences, the panel's settings, outside control
  and the Cloud account can only be changed on the desktop.
  The licenses of the open-source software in the page are linked below its sections.
- **Projects and workspaces from there** — add a project from a folder of the muxel
  computer or of an SSH host, import agents that run outside muxel, and create, open and
  delete workspaces.
- **Web pages of this computer from there** — a page that is served on the computer muxel
  runs on, such as a site an agent works on at `localhost:3000`, opens beside the panes
  on whatever device you are using: from a link, a browser pane, the globe in the
  toolbar, or by its address. muxel passes it on at one of the eight ports above the
  panel's own, to signed-in browsers only, live reload included. Any other site opens in
  a tab of its own. Only `http://` pages work, and one that calls a second local server
  by its full `localhost` address can't reach it from another device.
- **Alerts there** — each browser can ring when an agent finishes or waits for you, for
  reminders and for new tasks, with muxel's own sounds, and show them as the system's
  notifications while you look at something else. It knows which pane you are looking at
  there, so only the others are news. Both are switched on for each browser in its
  Settings → **This browser**.
- **Dictation and reading aloud there** — the microphone in the toolbar, or on the
  phone's key bar, takes what you say in the browser and types it to the agent in front,
  or into a chat; the speech recognition is the one that the desktop has set. An agent's
  last reply can be read aloud from the browser's speakers, paused and gone on with, or
  read by itself when it is done. It uses the voice set on the desktop; the **System**
  voice is the browser's own there. Browsers only allow the microphone and
  notifications over HTTPS or on the computer itself.
- **Updates from there** — the page says when a new muxel is out, shows what changed,
  downloads it and restarts muxel, after a question if that interrupts something. The
  page comes back by itself.
- **Finding your way** — a palette finds panes, files and commands, a view shows every agent in
  every project, the bell lists notifications, and a terminal can be searched. The
  desktop's keyboard shortcuts work there too, as you have set them, except those a
  browser keeps for itself. Ctrl+? lists them.
- **A view of its own** — a browser picks its own project and pane, so using it never
  moves the desktop's focus. Opening a project there starts its panes, as it does on
  the desktop.
- **On a phone** — one pane at a time fills the screen, with a bar of the keys that an
  on-screen keyboard lacks: Esc, Tab, Ctrl, Alt, arrows and more.
- **Size follows use** — a terminal has the size of the screen it was last used on. The
  desktop draws one that a browser is using smaller, to fit its pane, with a button
  that sizes it for the pane again. Clicking or typing in it does the same, and so does
  closing the browser.
- **Address and port** — it listens on this computer only (`127.0.0.1`, port 8722)
  until you choose all networks, one of this computer's addresses, or an address you
  type. Other names it is opened by can be added; requests for any other name are
  refused. A firewall must also let the next eight ports through (8723 to 8730) for
  web pages of this computer.
- **Password** — turning the panel on asks for one, which you can skip. Repeated wrong
  guesses are slowed down. Without a password, opening the panel to a network needs an
  extra confirmation. A password keeps out other people and devices, not programs that
  run as you. Setting a new password signs every browser out, and Settings
  lists the browsers that are signed in, with **Sign everyone out**.
- **HTTPS** — always on, with a certificate muxel makes or your own files. A device
  stops warning about muxel's certificate once it is installed there from
  `/certificate.crt`; Settings shows its fingerprint to compare first. **Also allow
  plain HTTP** answers HTTP on the same port; without it, HTTP requests are sent on to
  HTTPS.
- **Several windows** — every muxel window shares the one port. The panel lists
  every workspace; choosing one that isn't open opens a muxel window for it on the
  computer. When the window that had the port closes, another one takes over.
- **Who is connected** — a globe in the desktop's title bar shows while a browser has
  the workspace open, and names it.

## iOS companion

- **Background status monitoring** — watched projects get read-only tmux
  monitors (up to 6 per host, working agents first) that read the live screen
  without resizing the desktop's window or using `capture-pane`, so working,
  needs-input and finished states show on the home screen. A prompt started on
  the desktop or a newly created pane is picked up automatically. Grok's
  question card reads as needs input even though it still shows Grok's `[stop]`
  marker. Antigravity reads working from its `esc to cancel` footer, idle
  between turns despite its periodic repaint, and needs input at its cards. A "working" state left behind when the desktop quit mid-turn expires
  after 10 minutes with no pane output. States are also read on a host that gives
  SSH commands no UTF-8 locale.
- **Watching projects** — swipe a project to **Watch**/**Unwatch** it, pin it
  to **Auto-watch on launch**, or turn on **Auto-watch working projects** in
  Settings to scan every project at launch and watch the busy ones (**Scan &
  watch active projects now** runs it on demand). Unwatching stops the
  background monitors but leaves terminal tabs you opened connected.
- **Shell command tracking** — a shell pane is working while any foreground
  command runs (kernel job control, then tmux's current command) and finishes
  (with a notification) when the prompt returns.
- **Notification deep links** — tapping an agent notification opens its project
  and focuses that agent's tab, whether the app was in the foreground, the
  background or not running.
- **Live Activity** — the Lock Screen / Dynamic Island shows one line per
  project with a dot per agent, the projects and agents that worked most
  recently pinned to the top. Projects with the same name stay on separate
  lines, and a deleted project (or one under a removed host) leaves it right
  away.
- **Quick switching** — a one-tap menu in the project header switches between
  projects and agents, and cached layouts open a project's tabs immediately.
- **Scrollback** — scrolling up enters tmux scrollback, with a **Jump to
  bottom** pill to return. Typing while scrolled up leaves scrollback first and
  holds the keys until it has, so they reach the agent instead of tmux.
- **Pasting SSH targets** — pasting `user@host:port` (or `ssh user@host`) into a
  host's Hostname field fills User and Port. Typed text is split when you leave
  the field or save, never on each keystroke.
- **Shared tmux servers** — attaching only raises tmux's `default-terminal` from
  the 8-color `screen`/`tmux` defaults, so a value you set yourself is kept.
- **Discovery fallback** — when no configured agent shows up in the usual tmux
  servers, the app searches through your login shell and the tmux socket
  folders. While that finds nothing (all agents stopped), it waits a minute
  between tries.

## Workspaces & persistence

- **Workspaces** — multiple workspaces, each with its own projects + layout; a startup workspace
  selector. Closing the window there, or its Quit button, quits at once when no
  workspace is open and nothing is running. Otherwise muxel asks first, back in
  the open workspace if there is one.
- **Multiple windows** — **New Window** (`Ctrl+Shift+N`, rebindable; also `Cmd+N`
  on macOS, the macOS **File** and Dock menus, the command palette and the
  workspace selector) opens another muxel window, so two workspaces can be worked
  in at once on macOS, Windows and Linux. It opens on the workspace selector, a
  little offset from the window that opened it. In a window that already has a
  workspace, the selector's ↗ button beside another workspace opens that one in a
  new window instead of switching. Each window is its own muxel process with the
  same `--user-data-dir`, so closing or quitting one leaves the others running,
  and each keeps its own tray icon.
- **Single instance per workspace** — each workspace is locked while open, so two
  muxel windows can run side by side on **different** workspaces but never the same
  one (which would clobber its layout). The selector marks workspaces another
  window has open as "in use" and won't delete them; picking one is refused with an
  inline note, so pick a different one or close the other window. Workspaces
  created in one window are listed in the others, and changes to the workspace
  list never drop one another window just made. The lock releases when you switch
  workspaces or on exit (even a crash), so no stale lock blocks the next launch.
- **Full restore** — pane layout, split sizes, window geometry, and sidebar width
  are persisted and restored on launch.
- **A layout that can't be read is kept** — when a workspace's saved layout is
  damaged, or a newer muxel wrote it in a form this one can't read, muxel copies
  it beside the original, opens the workspace empty and says in NOTIFICATIONS
  and `muxel.log` where the copy is. The original is only replaced once you add
  something. A newer muxel's layout that this one can read opens as usual, and
  the next save drops what this one doesn't know. A blank file, as a power cut
  can leave, is only reported. If another program has the file open, or it can't
  be copied, the workspace isn't opened, nothing is changed, and the selector
  says why.
- **Settings that can't be read are kept** — when `config.toml` has a typo or
  other damage, muxel starts with default settings, and the terms screen shows
  the file and the line where reading it stopped, but none of its text, so it can
  be fixed and loaded by starting muxel again. The first save after that copies
  the damaged file beside the new one and says in NOTIFICATIONS where the copy is.
  If a good file is there by then, because it was fixed or put there or another
  program let go of it, muxel saves nothing over it and asks to be started again.
  Workflows open in another window stay there. A damaged list of workspaces is
  copied the same way before it is replaced.
- **Separate user data dir** — `muxel --user-data-dir DIR` puts settings in
  `DIR/config`, state and the control endpoint in `DIR/data`, and credentials in
  a separate keychain service on Windows, macOS and Linux. This separates Muxel
  profiles for testing or a second instance; it is not a security sandbox.
  `DIR` holds the control bearer token, workspace and settings and must be private
  to the intended OS account. On Windows, these files inherit `DIR`'s ACL;
  `--user-data-dir` does not impose an owner-only ACL.
  Outside tools pass the same flag before `ctl`, and panes
  inherit the root even when a preset sets empty or foreign profile variables.
  AppImage cleanup retains the selected root even when its path shares the
  runtime mount's prefix.
  An isolated run refuses a foreign `MUXEL_CONTROL` endpoint. Browser website
  data persists under `DIR/data/webview2` on Windows; isolated macOS and Linux
  browser views use nonpersistent storage, discarded when each view closes.
  If Linux's browser helper cannot start, links, browser presets and restored
  browser panes report failure instead of opening the system browser.
  Local tmux panes require tmux 3.2+ to pass the root and endpoint per session;
  older versions show an upgrade error without launching a fallback shell.
  Restarting the pane after upgrading tmux checks support again.
  Each isolated root uses its own tmux socket locally and over SSH. Discovery,
  reattachment, claims, restart, close and quit stay on that socket, including
  when older or peer metadata names another server. The regular profile keeps the `mxl` socket and reattaches legacy
  default-socket sessions. Version and help exit without initializing a profile.
  Relative paths and `--user-data-dir=DIR` work; empty, repeated or malformed
  forms are refused before startup. The flag can also precede Linux browser-helper
  commands. Child agents still use their normal
  login/config and project files; profiler paths retain their usual locations.
  Credentials are not migrated from the default profile; if a root cannot be
  resolved when first used, its fallback keychain name may differ from a later
  resolved name.

## Settings & theming

- **Settings window** — sixteen sections in five labelled groups, each with an
  icon and (for the list sections) a count: *Application* (Appearance, General,
  Editor, Keybindings), *Alerts and voice* (Notifications, Dictation, Read
  aloud), *Agents and automation* (Agents, Runners, Snippets, Loops, Libraries,
  Outside control), *Remote* (Hosts, Identities) and *Workspace* (Projects).
  Every section is built from the same rows: a setting's name and one line about
  it on the left, its control on the right (a switch, a segmented control, a
  menu, a stepper or a field), grouped under headings.
- **Search settings** — the field above the section list finds a setting by its
  name, description or group, a shortcut by its action or keys, and a saved
  agent, runner, snippet, loop, host, identity or project by name. Matching
  settings are shown with their controls, so they can be changed from the
  results; the section list shows how many matched in each section.
- **Changes apply as you make them** — a switch, choice or number takes effect
  and is saved at once; a text field applies when you leave it or press Enter
  (and on closing the window). **Revert changes** puts settings, agent presets
  and the theme back to how they were when the window opened, and stays open;
  **Done**, the close button, a click outside the dialog and the Settings
  shortcut all keep the changes. List items (an agent, runner, snippet, loop,
  host, identity or project) are still saved explicitly: while one is open the
  footer names it and offers **Discard changes** and **Save**.
- **Floating Settings window** — the button beside Close moves Settings out of
  the main window into an OS window of its own, which can sit outside muxel, on
  another monitor, or beside the panes a change affects; the main window stays
  usable behind it. The same button docks it back as a dialog. The choice is
  remembered, so Settings opens the same way next time. Docked, the dialog
  still drags by its header and resizes from its corner.
- **Themes** — 39 themes (37 in 22 bundled sets such as Catppuccin, Gruvbox,
  Tokyo Night, Solarized, Ayu and Everforest, plus the two defaults), picked from
  swatches that show each theme's own colours, above a preview pane drawn in the
  current theme, terminal font and pane border. Settings derives its own colours
  from the active theme and corrects any that would be hard to read (secondary
  text, borders, the selected section, switches), which a test checks for every
  theme.
- **Sizing** — whole-app zoom plus independent UI, terminal, and code/diff font
  sizes. On Linux, the default monospace font prefers installed `Source Code Pro`
  before falling back to `DejaVu Sans Mono`, `Liberation Mono`, and `Noto Sans Mono`.
- **Keybindings** — every shortcut listed by what it does, grouped, with its
  keys drawn as key caps. Click one and press the new keys to rebind it (Esc
  cancels); the old keys stop working at once. A shortcut that differs from its
  default says so and has a reset button, **Reset all** restores every default,
  and two actions bound to the same keys where both apply are flagged. The
  `Alt+1–9` (jump to a pane's Nth tab), `Ctrl+1–9` (switch to the Nth project)
  and `Ctrl+Alt+1–9` (open the Nth agent preset as a tab in the focused pane)
  ranges each show as one row and take their modifiers from any number chord. A
  filter narrows the list by action or key. Next and previous pane are on
  `Ctrl+}` and `Ctrl+{` and go through every tab of the project, and Settings is
  on `Ctrl+<`: Ctrl with the keys that type that character, if they need no
  `AltGr`. Also: a cheat-sheet overlay (`Ctrl+?`), `Ctrl+Shift+G` to toggle the
  "new agents get a git worktree" switch, `Ctrl+Shift+A` to focus the next agent
  needing attention (blocked, then done) in whichever project it's in, even
  behind a full view such as the Dashboard, and `Cmd+Q` (`Ctrl+Q` elsewhere) to
  quit from any focus.
- **Behavior** — immediate-save appearance, confirm destructive actions, quit
  confirmation, "Ask before closing a busy terminal" (on by default; see
  Recoverable terminal close), and auto-close a pane when its process exits
  **cleanly** (an abnormal exit always leaves a tombstone pane instead). While
  a confirmation or the Quit question shows, muxel intercepts key-down
  events in that window before they reach the pane or trigger a shortcut. This
  applies in the main window, project windows, pop-outs, and floating Settings.
  On Windows and Wayland, holding Enter or Escape in the dialog won't repeat
  that key into the terminal after it closes. On macOS, ordinary Enter is
  protected but Escape can still reach the terminal. On X11, both keys can
  still get through.
  Esc cancels, the quit shortcut still quits, and clicking a button answers.
  Text that comes without a key, from an input method, the emoji panel or the
  system's voice typing, doesn't reach a terminal meanwhile. A text box behind
  the question still takes it.
  A text field drawn over the dialog, such as the SSH password prompt, keeps
  its keys while it has focus, and the window's shortcuts work as usual
  meanwhile. If nothing has focus, the main and project workspace roots take
  it so shortcuts work after dismissal. Releasing a push-to-hold dictation
  chord still ends the recording. A due reminder and the shortcut list take the
  keyboard from the terminal behind them. It changes hands at once when you did it, by
  opening the dialog or closing it, and after a pause when it happened by itself: a
  reminder that comes up while you type leaves you typing in the terminal until you've
  stopped for a moment (750 ms). One that brings muxel in front of another program has the
  keyboard at once, and Tab, Enter, Space and Esc do nothing in it before that pause. Then
  Tab goes round its buttons, except Dismiss, and Enter or Space presses one. Esc closes
  the one in front. You then go on in the terminal you were in, or in the next one if you
  closed it. If it ended by itself, nobody gets what you type until you pick a pane. If no
  pane had the keyboard before, none has it after. Shortcuts work meanwhile,
  and one that goes to another pane takes the keyboard there. What a terminal does with a
  key itself, such as paste, doesn't. A toolbar button or a text field that has the
  keyboard keeps it, also one in a pane, such as a page's address.
- **Local tmux by default** — General → "Run in a tmux session" defaults **on**
  whenever `tmux` is installed, so local panes survive a muxel restart and reattach
  (matching remote panes); the toggle greys out and has no effect when tmux isn't
  found. tmux is unix-only, so this never applies on Windows.
- **Installs tmux for you** — on the first launch without tmux (macOS/Linux) muxel
  offers to install it, showing the exact commands first. On Linux it picks the
  distro's package manager from `/etc/os-release` (apt, dnf/yum, zypper, pacman,
  apk, xbps, emerge, eopkg) and elevates only the install: none when already root
  or with passwordless sudo, else the desktop's own polkit password prompt, else a
  sudo password muxel asks for once and doesn't keep. On macOS it runs
  `brew install tmux` as you (Homebrew refuses root). NixOS, rpm-ostree systems,
  and a Mac without Homebrew get instructions and a *Check again* button instead.
  The output streams into the dialog, which can be hidden while it runs; a failure
  offers the command to paste into a terminal. Offered once — *Install tmux…*
  under Settings' tmux toggle opens it again.
- **Agents survive a stray `pkill`** — muxel starts the tmux server itself, from a
  command line naming no project, so an agent running `pkill -f <project>` (to clear
  its own dev server) can't match the *shared* server and kill every session with it.
  Its socket is named `mxl` rather than `muxel` for the same reason: a `pkill -f
  muxel` stops muxel's windows but leaves the agents running in tmux.
- **A tmux server of its own** — muxel keeps its sessions on a private tmux socket
  (`tmux -L mxl`), on this computer and on remote hosts alike, so nothing outside
  muxel that runs a bare `tmux` command can reach them: not your own tmux, and not
  another tool's `tmux capture-pane`, which on builds that abort on it (RHEL 10's
  stock tmux) used to take down the server and every agent in it. A command run
  *inside* a muxel pane is different: tmux points every pane at its own server, so a
  bare `tmux kill-server` typed there still stops muxel's. To look at a session by
  hand, use `tmux -L mxl ls` and `tmux -L mxl attach -t muxel_…`. Upgrading stops
  nothing: a pane whose session is still running on the default server from an
  earlier muxel reattaches to it there (closing the pane still stops it), and its
  next session starts on muxel's own after both servers confirm the old session is
  gone and `mxl` has no session of that exact name. A namesake on `mxl` is left alone
  and the pane keeps its default-server binding but stops, then attaches by itself
  once another muxel sharing the project's layout assigns it the new owner (or
  after you stop that session and restart the pane); retry cannot recreate a
  second agent on Default, and Restart checks for the namesake before it stops
  anything. Once moved, a pane stays on `mxl` whatever an older copy of the layout
  says. A session still running on the default server reattaches even when `mxl`
  gives an unexpected answer. An imported session also stays on its recorded owner
  while running.
  Desktop and phone save an allowed migration
  before launching; a failed probe or save cannot authorize it.
  Reconnecting also retries pending closes on their recorded named servers;
  absence from the standard-server inventory does not forget an unconfirmed close.
  Such a `pkill` reaches only that pane's tmux client: the session and the agent keep
  running, and muxel **reattaches the pane automatically** — you see it blink, not die.
  Local and remote alike (SSH panes and the iOS companion do the same), since a host
  has one tmux server shared by every session on it.
- **New panes start from muxel's environment** — a tmux pane's program starts from
  the tmux server's environment, which tmux copies from whatever started the server.
  When that isn't muxel (an agent that kills the server and then runs `tmux
  new-session` to try something, say), muxel notices before opening a pane there and
  gives the server muxel's own environment back, so new panes don't inherit that
  command's home directory, editor setting, or agent variables. The event log notes
  what was removed. Local panes, with tmux 3.1 or newer.
- **Killed tmux sessions come back** — if the tmux session (or the whole server) dies
  anyway, the pane doesn't tombstone: muxel recreates the session and relaunches the
  agent with `--resume`, so a resume-capable agent picks its conversation back up where
  it left off (tmux scrollback is the only casualty). A deliberate `tmux kill-session`,
  and an agent simply quitting, still close the pane normally. The feed says which
  happened — *reattached* (session survived) or *session restored* (agent resumed).
- **tmux lifecycle** — closing a **pane** kills its tmux session (local or
  remote), unless another pane still shows that session: then it keeps running
  for that pane, and closing the last pane on it stops it. A *dropped* SSH
  connection never auto-closes — it leaves a tombstone pane, keeping the remote
  session reconnectable. Quitting the **app** leaves
  sessions alive by design (they reattach next launch): when any exist, the quit
  dialog offers two checkboxes — **Also kill local tmux sessions** and **Also
  kill remote tmux sessions** — both off by default; the kills are
  fire-and-forget (remote ones reuse the warm SSH connection), so quitting never
  waits on a slow host.
- **Unsaved text on Quit** — the confirmation names each editor with unsaved text
  and its project, whichever window it's in. If there's newer text when you say
  yes, it asks again.
- **Pending input on Quit** — the confirmation lists any input muxel is still
  preparing or typing, including control sends and keys, dictation, remote upload
  pastes, startup prompts, auto-continue messages and workflow fix prompts
  waiting for Enter, the wake sweep, and queued tmux input. Confirming
  interrupts the operations registered at that moment. A tmux job already in
  progress may finish. The worker drops later jobs before typing them.
  A control caller gets `departing` if nothing was typed. If some input may
  have reached the pane, it gets `input_changed` with `pasted: true` and
  should inspect the pane before retrying.

## Localization

- **Many languages** — the UI auto-detects your OS locale on startup and can be
  switched live from Settings → Appearance → Language (no restart). Any
  untranslated string falls back to English.
- **Translation catalogs** — bundled per-language JSON under `assets/i18n/`,
  (re)generated by `scripts/translate.py`, which drives the `claude` (sonnet) or
  `opencode` CLI in batches of 25 and keeps technical terms / product names (tmux,
  SSH, git, worktree, Claude, …) and `{placeholder}` tokens untranslated.
  `python3 scripts/translate.py --check` keeps the catalog in sync with the code.

## Platform & distribution

- **Opt-in session diagnostics** — `MUXEL_PROFILE=1` records background
  session lookup hits, outcome changes and slow calls, with per-minute counts
  and maximum durations for all discovery polls. Launch-time resume lookups
  always log. Local `git` runs get a record (which poll ran it, the
  subcommand, its time, and whether it printed the same as last time), except
  team-library jobs, and records a saturated queue drops are only counted.
  Both profiler logs keep stable live paths and dated history
  (14 local dates and 256 MiB per family by default, tunable with
  `MUXEL_PROFILE_KEEP_DAYS` and `MUXEL_PROFILE_MAX_BYTES`). Quiet terminal
  intervals aggregate totals and maxima over 30 seconds. Records contain fixed
  labels, timings and short pane ids, with no
  terminal content, session ids, titles or paths. A git record carries unsalted
  64-bit FNV-1a hashes of its folder and its whole command line instead, so a
  guessed path can be checked against them.
- **Profiler isolation** — muxel's profiler settings, including future knobs, stay with the
  process that enabled them. Panes, runners and helper commands start without
  those settings; a nested muxel can enable its own profiler independently.
- **Opt-in focus diagnostics** — the UI profiler correlates GPUI focus-path
  loss with redraw requests and native Windows ownership. WebView children
  must descend from a registered Muxel window; unrelated WRY apps remain
  external. Records use fixed class buckets and opaque pane/project UUIDs,
  with no terminal text, URLs, titles, or paths.
- **Cross-platform** — Linux (x86_64 + arm64), macOS (Intel + Apple Silicon), and
  Windows (x86_64 + arm64).
- **One title bar on every Linux desktop** — muxel's windows draw their own title
  bar, window controls, resize border, and shadow (client-side decorations), so an
  X11 window manager or a decorating Wayland compositor (such as KDE) doesn't add a
  second title bar above muxel's.
- **macOS menu bar** — the **muxel** application menu has Services, Hide muxel
  (`Cmd+H`), Hide Others (`Option+Cmd+H`), Show All, and Quit muxel (`Cmd+Q`).
  Quit asks for confirmation just like `Cmd+Q`, raising the window first so the
  question shows even when muxel is minimized to the tray.
- **Desktop integration** — app icon and a `.desktop` launcher entry (also the
  notification icon).
- **Licenses of what is in muxel** — **Open-source licenses** below the sections of
  Settings opens the notices of every package muxel is made of, the web panel's page
  included. `muxel --licenses` prints them.
- **`muxel --version` and `--help`** — print the version (`-V`) or a short usage
  and exit, without opening a window, so asking the binary for its version never
  starts a second muxel that would take over the running one's `muxel ctl`
  endpoint and window position.
- **Linux: self-cleaning AppImage mounts** — a muxel instance run from an
  AppImage that crashes or is SIGKILLed can't unmount its squashfuse mount, and a
  dead leftover mount makes any filesystem scan (a desktop monitor's periodic
  `df`) stall in the kernel FUSE layer — a periodic Wayland cursor stutter that
  worsens the longer the machine is up. On launch muxel reaps such dead
  `/tmp/.mount_muxel-*` leftovers (leaving live mounts from other running
  instances alone), so they can't accumulate.
- **In-app updates** — official release builds check for updates and show an
  update button in the title bar. Source builds, including distro packages built
  with the default settings, omit the button and skip release checks and downloads.
  `muxel --update-channel` reports the compiled policy without opening a window.
  On supported installs an official build
  fetches the latest GitHub Release and self-replaces in place (the AppImage, the
  portable binary, the Windows `.exe`, or the macOS `.app`). **Restart now**
  asks for confirmation when work or input could be interrupted. For local
  terminals that will stop on restart, the question lists every pane Close
  could not verify idle, with the same reasons. This includes panes that
  resumed work during Undo. A quiet workspace restarts with one click,
  including one with workflows defined but
  idle. Running workflows appear by name, even during a command with no pane.
  Restart holds new runs and steps through handoff. A failed restart lets a
  prepared step continue. Close open file pickers first. Restart cancels pending
  input, including startup tasks carried in a child process's arguments.
  Quit also lists those tasks until the child starts. If Restart cancels such
  a launch and then fails, the pane opens without the cancelled task.
  The update dialog shows the current wait. Launches and
  editor moves have 5 seconds to finish, queued terminal writes have 2 seconds,
  and cleanup already underway has 10 seconds. Muxel saves the workspace
  before launching the replacement. On Windows and Linux the OS spawn result
  is the launch verdict. On macOS the launcher has up to 10 seconds to confirm
  that it accepted the request. New input stays held through that verdict.
  A timeout or failure keeps the workspace open, lists cancelled input and
  restores the remaining time on Undo countdowns. Once the replacement starts,
  muxel handles pending closes as it does on Quit. It rechecks unconfirmed
  quiet panes, keeps those whose work changed, and saves under the workspace
  lock. The replacement waits up to 30 seconds for that lock before opening
  its first window. If this wait expires, the workspace selector shows the reason.
  Package-managed installs get the right upgrade command instead. The update
  dialog shows the release's full changelog rendered as markdown, and is
  resizable.
- **Windows installer** — a basic per-user Inno Setup installer (`.exe`, no
  admin) with a Start Menu shortcut and an uninstaller; it installs to a
  user-writable location so the in-app auto-updater keeps working without
  elevation. A portable `.zip` is also published.
- **Packaging & CI** — release packaging per OS/arch on native runners (.deb /
  .rpm / AppImage / .tar.gz for Linux, .dmg / .zip for macOS, an installer .exe +
  .zip for Windows) and continuous integration. The macOS `.dmg` opens to the
  standard drag-onto-Applications layout (the app beside an Applications
  shortcut). Windows builds are Authenticode-signed; macOS builds are
  Developer-ID-signed + notarized when an Apple cert is configured (else ad-hoc
  signed).
