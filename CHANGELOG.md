# Changelog

All notable changes to muxel are documented here. This project adheres to
[Semantic Versioning](https://semver.org).

## [Unreleased]

### Added
- **Give an outside pane its own system prompt** — `muxel ctl new` takes
  `--system-prompt TEXT` or `--system-prompt-file PATH`, with or without
  `--prompt`. It replaces the preset's system prompt for that pane, stays with
  it across restarts and is shown in full on the approval card. It works with
  agents that take instructions apart from the conversation, such as Claude,
  Codex, Grok and Muse. If the agent couldn't be given the text, muxel refuses
  the request with the reason instead of opening a pane without it.
- **Choose where a runner opens, and make it ask for details** — each runner
  has an **Open in** setting: a new tab, a left pane or a right pane, which
  stays the default. With **Require input** on, the run dialog opens with the
  keyboard in its details field, and the task can't start until you type
  something, also from the command palette or a worktree. Both settings are in
  the desktop app and the web panel, and work for shared library runners too.

### Fixed
- **Codex gets a preset's system prompt exactly as written** — text such as
  `42`, or a quoted phrase followed by `#`, could reach Codex changed or cut
  short.
- **A failed launch no longer shows the agent's whole command line** — on
  Windows, the log and the pane repeated all of it, instructions included. They
  now name the program and give the reason.

## [0.4.8] — 2026-12-29

### Added
- **Pick a text size for each device in the web panel** — Settings → **This
  browser** has a new **Terminals and code** size with a sample to look at, for
  the text in terminals, files and diffs. Each phone, tablet or computer
  remembers its own. Two fingers on a terminal still change it too.

### Fixed
- **Text in the web panel is no longer far too large** — the panel took over
  the font size and zoom of muxel on your desktop, which are meant for that
  screen. A phone could show only a few words on a line, and in a laptop's
  browser the text could jump to almost twice its size when you clicked into a
  terminal. Every device now starts at a size that suits its own screen,
  whatever is set on the desktop.
- **A due reminder no longer covers the web panel's menu on a phone** — its
  card lay over the lower part of the menu, so you had to answer the reminder
  before you could get to Settings. The card now waits until the menu is
  closed, and the menu lists the reminder at the top meanwhile. Tapping the
  menu button a second time also closes the menu, where it used to do nothing.

### Changed
- **More room for your projects in the web panel's menu on a phone** — the
  dashboard, changes, memory and the other views are behind one **Views**
  button at the bottom, and folded away again each time you open the menu. A
  number on the button tells you when something in there needs you. Settings
  stays right beside it, also when you hold the phone sideways.
- **Getting around the web panel on a phone or tablet is easier** — the tabs at
  the bottom stay in every view, so your panes are always one tap away, and the
  title bar says which view you're in. Files open for reading, and **Edit**
  brings up the keyboard when you want to change something. Small buttons are
  larger under a finger, and settings no longer squeeze their text into a
  narrow column on a tablet.

## [0.4.7] — 2026-12-29

### Added
- **Use muxel from a browser, on this computer or another one** — the new **web
  panel** shows the workspace you have open in a browser, laid out like muxel
  itself: the sidebar, tabs and splits, and live terminals you can type in. You
  can open, split and close agents, run tasks, snippets, loops and workflows,
  look at changes and commit them, edit files, and use Chat, Workflows, Memory
  and Reminders. Pages an agent serves on `localhost` open there too, and the
  browser's own microphone and speakers work for dictation and reading aloud. A
  browser picks its own project and pane, so using it never moves what you're
  looking at on the desktop. muxel's own preferences and your Cloud account can
  only be changed on the desktop. Nothing else has to be installed. It is off
  until you turn it on in Settings → Remote → **Web panel**.
- **Answer your agents from your phone** — on a small screen the web panel
  shows one pane at a time in the phone's own width, so nothing is cut off,
  with a message field and a row of the keys a phone's keyboard lacks. When an
  agent stops at a question, its choices are buttons, and a tap only answers
  the question it was shown for. Swipe to go to the next pane, scroll back with
  a finger, and change the text size with two.
- **You decide who gets into the web panel** — it listens only on this computer
  until you pick another address and port. Turning it on asks for a password,
  which you can skip, and a list of allowed addresses and networks, such as
  `192.168.1.0/24`, keeps everyone else from getting any answer. It uses HTTPS,
  with a certificate that muxel makes or one of your own, and plain HTTP only
  if you allow it. Setting a new password signs every browser out. On Linux,
  Settings has the firewall command that opens the ports. Anyone who can open
  the panel can run commands as you, so keep the password on whenever other
  devices can reach it.
- **Files that an agent on an SSH host links to open with a click** — agents on
  a host weren't told how to link to files, and a click on a path they printed
  looked for it on your own computer. Text, code and Markdown now open in the
  editor at the right line, pictures show as pictures, and web pages and PDFs
  open as a preview. If you go on working elsewhere while the host answers, the
  file opens without taking the keyboard.
- **A new agent in a remote project gets its own worktree** — with **Create a
  git worktree** on, an agent in a project on an SSH host started in the main
  checkout, and nothing said so. The worktree is now made on the host, and
  stays in the sidebar when its last pane closes. If a worktree can't be made,
  for a project on your own computer too, no agent starts and a notification
  says why, where it used to go to work in the main checkout. Windows hosts
  can't have one yet. Thanks to [@railapex](https://github.com/railapex)
  ([#294](https://github.com/ProjectHax/muxel/pull/294)).
- **Scripts can pin a prompt to one conversation** — a script that reads an
  agent's conversation and then sends to it could type into another one, if the
  agent had been cleared or had resumed something else in between. `muxel ctl
  status`, `panes` and `show` now name the conversation, and `muxel ctl send
  --session-id` types only while the agent is still in it. Thanks to
  [@railapex](https://github.com/railapex)
  ([#261](https://github.com/ProjectHax/muxel/pull/261)).
- **Let an agent have Cmd+A and Cmd+C on macOS** — **Forward agent editing
  shortcuts**, in an agent's settings, passes them on as keys that an agent can
  use to select and copy its draft. It is off by default, and only for agents
  that know these keys. Text you select in the terminal is still copied first,
  and other shortcuts with Cmd no longer type their letter into the terminal.
  Thanks to [@YauheniPo](https://github.com/YauheniPo)
  ([#196](https://github.com/ProjectHax/muxel/pull/196)).
- **The licenses of everything in muxel** — **Open-source licenses**, at the
  end of the list in Settings, opens the notices of every package muxel is made
  of. `muxel --licenses` prints them.

### Fixed
- **muxel asks before it drops text you haven't saved** — quitting, switching
  to another workspace, and removing a project or a workspace threw away what
  you had typed in an editor, without a word. The question now names each file
  with unsaved text. An editor with unsaved text also stays open when its pane
  is closed on another computer that shares the project, and when its project
  moves back to a minimized window. Thanks to
  [@railapex](https://github.com/railapex)
  ([#290](https://github.com/ProjectHax/muxel/pull/290),
  [#308](https://github.com/ProjectHax/muxel/pull/308),
  [#314](https://github.com/ProjectHax/muxel/pull/314),
  [#315](https://github.com/ProjectHax/muxel/pull/315)).
- **Saving no longer goes over what an agent just wrote** — when a file had
  changed on disk while you were editing it, a save wrote your text over the
  change, and the pane looked saved. It now writes nothing and shows **Reload**
  and **Keep mine**, as files on a host already did. An empty editor also can't
  empty a file that it can't show any more. Thanks to
  [@railapex](https://github.com/railapex)
  ([#251](https://github.com/ProjectHax/muxel/pull/251),
  [#272](https://github.com/ProjectHax/muxel/pull/272)).
- **Renaming a file can't replace another one** — a name that was taken in the
  file browser replaced the other file without asking. It is now refused. The
  editor of a renamed file keeps its unsaved edits, and saves to the new name
  on Windows as well. Thanks to [@railapex](https://github.com/railapex)
  ([#249](https://github.com/ProjectHax/muxel/pull/249)).
- **Deleting a worktree says what goes with it** — a worktree could be listed
  as clean when git couldn't read it, when the branch it came from was gone, or
  when an agent had switched branches in it, and **Delete** then took its
  commits along. The question now counts the files and commits that aren't in
  the project yet, and gives the reason when muxel can't tell. A worktree that
  git refuses to remove stays in the list. On Windows and macOS, commits on a
  branch that git spells with other capitals are no longer overlooked. Thanks
  to [@railapex](https://github.com/railapex)
  ([#280](https://github.com/ProjectHax/muxel/pull/280),
  [#281](https://github.com/ProjectHax/muxel/pull/281)).
- **Deleting one worktree leaves the others alone** — muxel also cleaned up
  every worktree whose folder git couldn't find at that moment. With one
  repository used from Windows and from WSL, or a worktree on a drive that
  wasn't connected, that broke worktrees with work in them. Thanks to
  [@railapex](https://github.com/railapex)
  ([#266](https://github.com/ProjectHax/muxel/pull/266)).
- **What you choose for a worktree happens only when you mean it** — a
  **Discard** that you had answered for one close could be carried out by a
  later one, after you had gone on working there. An answer now belongs to its
  own close. **Discard** pressed with the keyboard asks once more. And the box
  for the commit message starts empty for each worktree, where it held the
  message of the one before. Thanks to [@railapex](https://github.com/railapex)
  ([#297](https://github.com/ProjectHax/muxel/pull/297),
  [#316](https://github.com/ProjectHax/muxel/pull/316),
  [#321](https://github.com/ProjectHax/muxel/pull/321)).
- **A workflow run doesn't take a submodule's commits with it** — a run that
  seemed to have changed nothing had its worktree removed by force, along with
  what an agent had committed in a submodule there. Such a worktree now stays,
  and a notification says how to remove it. After five of them the workflow
  waits until you have discarded one. Thanks to
  [@railapex](https://github.com/railapex)
  ([#278](https://github.com/ProjectHax/muxel/pull/278)).
- **A merge that a hook refuses keeps what you had staged** — undoing it
  dropped everything that was staged, also what you or an agent had added while
  the hook ran. If the merge can't be taken back without that, muxel now leaves
  it open, touches nothing and says how to go on. Thanks to
  [@railapex](https://github.com/railapex)
  ([#268](https://github.com/ProjectHax/muxel/pull/268)).
- **Git's conflict markers no longer end up in a commit** — **Commit all**, the
  Commit dialog and workflow runs could commit a file that was still in
  conflict. muxel now looks for the markers first, commits nothing, and names
  the files. Thanks to [@railapex](https://github.com/railapex)
  ([#286](https://github.com/ProjectHax/muxel/pull/286)).
- **Discard and Add to git take only the file you chose** — a file named
  `[id].tsx` could take its neighbours along when you added it. And if a
  project's folder became a repository of its own while **Discard** was asking,
  the answer could delete another file with the same name. Thanks to
  [@railapex](https://github.com/railapex)
  ([#287](https://github.com/ProjectHax/muxel/pull/287),
  [#311](https://github.com/ProjectHax/muxel/pull/311)).
- **Actions on a host's worktree stay off this computer** — for a worktree on
  an SSH host, **Discard changes…**, **Discard worktree…** and **Push branch**
  ran on this computer instead, if a repository was at the same path here. They
  now say that the worktree is on the host. Thanks to
  [@railapex](https://github.com/railapex)
  ([#245](https://github.com/ProjectHax/muxel/pull/245)).
- **Delete, Save and Run act on the item you picked** — when a Cloud sync or
  another window changed a list in Settings while a question or an editor was
  open, the action went to whatever had moved into that place. You could delete
  a different runner than the one named, or have a password tried on another
  host. Thanks to [@railapex](https://github.com/railapex)
  ([#242](https://github.com/ProjectHax/muxel/pull/242)).
- **When a pane closes by itself, your typing doesn't go to the next one** — if
  an agent ended while you were typing to it, the rest of your sentence went to
  the agent beside it, Enter included. It now goes nowhere until you pick a
  pane, and shortcuts go on working. When you close a pane yourself, the next
  one has the keyboard right away. Thanks to
  [@railapex](https://github.com/railapex)
  ([#283](https://github.com/ProjectHax/muxel/pull/283),
  [#328](https://github.com/ProjectHax/muxel/pull/328)).
- **Keys meant for a dialog don't reach the terminal behind it** — with a
  reminder or the shortcut list in front, letters and Escape went to the agent
  below. A held Enter or Escape closed a question and then carried on in the
  terminal, Tab could reach and press buttons behind the palette, and text from
  an input method or the emoji panel slipped past a question. All of that now
  stays with the dialog. A reminder that comes up while you are typing waits
  until you pause. Thanks to [@railapex](https://github.com/railapex)
  ([#298](https://github.com/ProjectHax/muxel/pull/298),
  [#322](https://github.com/ProjectHax/muxel/pull/322),
  [#325](https://github.com/ProjectHax/muxel/pull/325),
  [#329](https://github.com/ProjectHax/muxel/pull/329)).
- **A pane you pick is ready to type in** — after a click on a project, a
  notification or an agent in the Dashboard, you had to click into the pane as
  well. The pane now has the keyboard as soon as it shows. The same goes for
  panes that you pop out or dock, or click while their project is being
  restored, and for the details field of **Run task**. Closing the command
  palette or Find in project gives the keyboard back to where you were typing.
  Shortcuts also work while a pane still says “Starting terminal…”. Thanks to
  [@railapex](https://github.com/railapex)
  ([#257](https://github.com/ProjectHax/muxel/pull/257),
  [#258](https://github.com/ProjectHax/muxel/pull/258),
  [#264](https://github.com/ProjectHax/muxel/pull/264),
  [#299](https://github.com/ProjectHax/muxel/pull/299),
  [#303](https://github.com/ProjectHax/muxel/pull/303)).
- **An SSH password goes only where it belongs** — the password prompt could
  show in the main window while the agent behind it had the keyboard, so the
  password was typed into the agent. The prompt now has the keyboard. A
  password you typed is also used only for the host it was asked for, even if
  that host is changed in Settings meanwhile. Thanks to
  [@railapex](https://github.com/railapex)
  ([#275](https://github.com/ProjectHax/muxel/pull/275),
  [#320](https://github.com/ProjectHax/muxel/pull/320)).
- **Snippets and commands from the palette go to the pane you opened it on** —
  if that agent ended while the palette was open, the text, or **Restart
  agent**, went to the one beside it. A snippet is now not sent, and a
  notification says so. Thanks to [@railapex](https://github.com/railapex)
  ([#285](https://github.com/ProjectHax/muxel/pull/285),
  [#302](https://github.com/ProjectHax/muxel/pull/302)).
- **Dictation ends when you let go, and reaches the agent you spoke to** —
  letting go of the key in another app left the microphone on, and what you
  said there ended up in your agent's prompt. Leaving muxel now ends the
  recording, and **Stop** turns the microphone off at once. Your words go to
  the agent you were speaking to, not to the one beside it if yours has ended.
  A server that stops answering ends the dictation with an error, where it said
  “Transcribing…” until you restarted muxel. Thanks to
  [@railapex](https://github.com/railapex)
  ([#243](https://github.com/ProjectHax/muxel/pull/243),
  [#306](https://github.com/ProjectHax/muxel/pull/306)).
- **Auto types only into an empty input box** — **Auto** could answer a
  permission question with Yes, send your half-written prompt with `continue`
  on its end, or type into a shell after the agent had ended. It now looks at
  the input box first, and tells you after a minute when it is waiting, and
  why. Thanks to [@railapex](https://github.com/railapex)
  ([#324](https://github.com/ProjectHax/muxel/pull/324)).
- **Agents in tmux show what they're doing** — Codex in tmux, as on most SSH
  hosts, was always shown as idle, also while it was asking for approval.
  Working, blocked and done now show, and you are notified. In a tmux session
  you had imported, questions from Codex and Claude show as blocked too, and so
  do the ones that the newest Claude asks. Thanks to
  [@railapex](https://github.com/railapex)
  ([#270](https://github.com/ProjectHax/muxel/pull/270),
  [#323](https://github.com/ProjectHax/muxel/pull/323)).
- **A split in tmux isn't taken for the agent** — with a second program beside
  an agent in the same tmux window, a question there marked the agent as
  blocked, and muxel could type into the split or resume its conversation. It
  now reads and types only in the agent's own pane. Thanks to
  [@railapex](https://github.com/railapex)
  ([#269](https://github.com/ProjectHax/muxel/pull/269),
  [#292](https://github.com/ProjectHax/muxel/pull/292)).
- **Detaching from tmux leaves the agent running** — pressing tmux's detach
  key, or taking the session over from another computer, closed the pane a few
  seconds later and ended the agent. The pane now stays and says that it is
  detached, and **Restart** goes back to it. Thanks to
  [@railapex](https://github.com/railapex)
  ([#271](https://github.com/ProjectHax/muxel/pull/271)).
- **Restart doesn't end an agent that's still at work** — when a pane couldn't
  connect to its tmux session, **Restart** ended that session first. It now
  connects to it again. Thanks to [@railapex](https://github.com/railapex)
  ([#254](https://github.com/ProjectHax/muxel/pull/254)).
- **A dropped connection doesn't start the work over** — each time a pane on a
  host reconnected, muxel typed its startup task into the agent that was still
  running there. A loop could also start a second agent beside the first, or
  end one in the middle of its work. Thanks to
  [@railapex](https://github.com/railapex)
  ([#262](https://github.com/ProjectHax/muxel/pull/262),
  [#277](https://github.com/ProjectHax/muxel/pull/277)).
- **Popped-out agents call you, and reconnect** — an agent in a window of its
  own finished or asked something without a notification or a chime, and after
  a lost connection its window stayed dead. It now behaves like a docked one.
  It is also told when you are looking at it and when you aren't, once each
  time. Thanks to [@railapex](https://github.com/railapex)
  ([#259](https://github.com/ProjectHax/muxel/pull/259),
  [#276](https://github.com/ProjectHax/muxel/pull/276),
  [#293](https://github.com/ProjectHax/muxel/pull/293)).
- **A crash isn't called a finish** — an agent that crashed rang the chime for
  finishing, had its last reply read aloud again and was shown as done. It now
  shows as ended. Thanks to [@railapex](https://github.com/railapex)
  ([#310](https://github.com/ProjectHax/muxel/pull/310)).
- **A running agent isn't replaced because of words on its screen** — if “No
  conversation found” was written in a conversation that Grok, Oh My Pi or an
  agent you added yourself had just resumed, muxel could throw the agent out
  for a new one. Thanks to [@railapex](https://github.com/railapex)
  ([#307](https://github.com/ProjectHax/muxel/pull/307)).
- **Claude conversations are followed to the background** — after
  `/background`, a restart opened the conversation as it was before the move,
  and after `/fork` it opened the copy, although you had stayed in the
  original. The pane now goes with you. Conversations in a project folder that
  is a link to another place are found as well. Thanks to
  [@railapex](https://github.com/railapex)
  ([#284](https://github.com/ProjectHax/muxel/pull/284),
  [#305](https://github.com/ProjectHax/muxel/pull/305)).
- **A host without tmux works** — a new pane there waited for the host forever,
  and **Restart** always failed. The pane now says that tmux is missing, and
  once you turn tmux off for the host, panes start and restart. Thanks to
  [@railapex](https://github.com/railapex)
  ([#267](https://github.com/ProjectHax/muxel/pull/267)).
- **Two computers sharing a project don't close each other's panes** — a pane
  you had just opened could close again when the other computer's layout came
  in, and closing a pane that ran without tmux ended the other computer's
  agent. Adding a folder again that you had removed also no longer closes what
  you opened in it. Thanks to [@railapex](https://github.com/railapex)
  ([#296](https://github.com/ProjectHax/muxel/pull/296),
  [#300](https://github.com/ProjectHax/muxel/pull/300),
  [#301](https://github.com/ProjectHax/muxel/pull/301)).
- **Loops and workflows don't talk over you** — a loop closed its pane while
  you were still typing a message to Claude or Codex in it. It now waits, for
  up to 30 minutes. A workflow that asks for a fix no longer types into a menu
  or a question. It tells you that the run is waiting for you, and goes on once
  you have answered. Thanks to [@railapex](https://github.com/railapex)
  ([#279](https://github.com/ProjectHax/muxel/pull/279),
  [#319](https://github.com/ProjectHax/muxel/pull/319)).
- **Four shortcuts work that only typed a character** — in a terminal,
  Ctrl+Shift with `]`, `[`, `,` or `/`, for the next and the previous pane,
  Settings and the list of shortcuts, typed that character's shifted form
  instead. The lists now show them as `Ctrl+}`, `Ctrl+{`, `Ctrl+<` and
  `Ctrl+?`. Thanks to [@railapex](https://github.com/railapex)
  ([#250](https://github.com/ProjectHax/muxel/pull/250)).
- **Full-screen programs aren't left cut off** — when a pane had been narrow
  for a moment, Claude and other full-screen programs could stay cut off at
  that width until they redrew everything. Thanks to
  [@railapex](https://github.com/railapex)
  ([#256](https://github.com/ProjectHax/muxel/pull/256)).
- **Links open what they show** — a web address in one tmux pane could take in
  text from the pane beside it, which a click then sent to that website. On a
  Mac, a link to a folder now shows it in Finder, as opening it could start an
  app. And holding Ctrl or Cmd over some links with an accented letter near the
  start could crash muxel. Thanks to [@railapex](https://github.com/railapex)
  ([#248](https://github.com/ProjectHax/muxel/pull/248),
  [#255](https://github.com/ProjectHax/muxel/pull/255),
  [#318](https://github.com/ProjectHax/muxel/pull/318)).
- **An imported tmux session with an accent in its name is the one you get** —
  muxel could start a new session and say that it had attached to yours. The
  iPhone app also lists the agents of hosts that don't use UTF-8 correctly.
  Thanks to [@railapex](https://github.com/railapex)
  ([#260](https://github.com/ProjectHax/muxel/pull/260)).
- **Find skills doesn't tick skills you already have** — after switching to a
  project where you had edited one of the skills found, its checkmark could
  carry over, and **Install** replaced your edits. Skills that are already
  there now stay unticked, and so do the ones you unticked yourself. Thanks to
  [@railapex](https://github.com/railapex)
  ([#327](https://github.com/ProjectHax/muxel/pull/327)).
- **Worktrees get different names** — on Windows and macOS only nine names ever
  came up, all starting with amber, fresh or rapid. Thanks to
  [@railapex](https://github.com/railapex)
  ([#253](https://github.com/ProjectHax/muxel/pull/253)).
- **Notifications stay in their workspace** — an agent's entry came along when
  you switched to another workspace, where clicking it led nowhere. Thanks to
  [@railapex](https://github.com/railapex)
  ([#263](https://github.com/ProjectHax/muxel/pull/263)).
- **The disk being busy no longer freezes muxel** — every Cloud sync, and
  moving or resizing the window, could wait for the disk to finish a save.
  During a heavy build that could stop muxel for seconds. A sync now writes
  only what changed.
- **A workflow run whose worktree takes too long to make leaves nothing
  behind** — a slow checkout, such as a large Git LFS download, left its branch
  and a locked worktree that git refused to remove.
- **A very narrow terminal no longer freezes** — one column wide, with a wide
  character on its screen, it used up all memory.

### Changed
- **muxel does much less while nothing is happening** — it redrew its window
  every second and asked git about every worktree every ten seconds, whether
  anything had changed or not. It now redraws when there is something new,
  counts a worktree's changes when something happened in it, and reads the
  Changes panel when a file changes and only while you can see it. With many
  panes in the sidebar, each redraw takes less work too. The first letter you
  type after clicking a busy pane shows without a delay. Thanks to
  [@railapex](https://github.com/railapex)
  ([#247](https://github.com/ProjectHax/muxel/pull/247),
  [#252](https://github.com/ProjectHax/muxel/pull/252),
  [#274](https://github.com/ProjectHax/muxel/pull/274),
  [#282](https://github.com/ProjectHax/muxel/pull/282),
  [#304](https://github.com/ProjectHax/muxel/pull/304),
  [#309](https://github.com/ProjectHax/muxel/pull/309),
  [#312](https://github.com/ProjectHax/muxel/pull/312),
  [#317](https://github.com/ProjectHax/muxel/pull/317)).
- **Links in rendered Markdown open in the editor** — a link to a file in a
  README did nothing, or was handed to the system, which could start a program.
  Files now open in the editor, at the line the link names, and in a remote
  project they come from the host. Web and mail links open as before, and for
  anything else a notification shows the address. Thanks to
  [@railapex](https://github.com/railapex)
  ([#246](https://github.com/ProjectHax/muxel/pull/246)).
- **`muxel ctl send` types only into an input box it can see** — a prompt sent
  while an agent was showing a menu was lost, and its Enter picked a choice,
  such as Codex's **Update now**. It could also go out together with a message
  you were still writing. Such a send is now refused, with a reason that says
  whether to try again or to leave it to you; `--force` still types anyway. If
  tmux or its host doesn't answer in time, nothing is typed either. Scripts
  should be ready for the new code `draft_present`. Thanks to
  [@railapex](https://github.com/railapex)
  ([#273](https://github.com/ProjectHax/muxel/pull/273),
  [#288](https://github.com/ProjectHax/muxel/pull/288)).

## [0.4.6] — 2026-12-23

### Added
- **Chat with a model, without an agent's tools** — the new **Chat** button
  opens a chat laid out like the ones on the web: your chats on the left, the
  conversation and message box on the right. It runs the CLIs you have already
  signed in to (Claude, Codex, opencode, Grok and Pi), and you pick the CLI,
  the model and how much it thinks under the message box, even in the middle
  of a chat. It is for conversation only: the model gets no file, shell or MCP
  tools, and sees only the text files and images you attach. Replies appear as
  they are written, with Stop, Retry and copy buttons, and web search is a
  switch per chat that starts off (Pi has none). Chats are saved on this
  computer, where you can search, rename, delete and pick them up again. Chat
  can have a window of its own, and Settings → Chat sets what every model is
  told first.
- **PDFs open as PDFs** — opening a PDF from the file browser, Ctrl+P, a
  changed file or a terminal link used to put it in a text editor, blank or
  full of garbage, where saving would have overwritten it. It now opens in the
  built-in browser on macOS and Windows, and in your system's PDF viewer on
  Linux or when the built-in browser is off. A remote project's PDF, up to
  64 MB, is copied over first, and its page says so while you wait. Thanks to
  [@0xc0nn1e](https://github.com/0xc0nn1e) ([#219](https://github.com/ProjectHax/muxel/pull/219)).
- **Make files and folders in the file browser** — two buttons at the top of
  the file browser, and its right-click menus, now make a new file or folder.
  Type the name right in the tree, or a path like `docs/notes.md` to make the
  folders it needs too. A name that's taken is refused, never replaced, and a
  new file opens at once. **Create** in Ctrl+P works the same way; it used to
  open an empty editor with no file behind it. Folders with nothing in them
  now show in the tree, and the box you rename in is wide enough to read. It
  works in remote projects as well. Thanks to
  [@0xc0nn1e](https://github.com/0xc0nn1e) ([#233](https://github.com/ProjectHax/muxel/pull/233)).
- **A Save button on editor panes** — in the pane's header, and in the title
  bar of a popped-out editor. `Cmd+S` now saves on macOS too, and the save
  shortcuts work in popped-out editors, which used to ignore them. Thanks to
  [@0xc0nn1e](https://github.com/0xc0nn1e) ([#232](https://github.com/ProjectHax/muxel/pull/232)).
- **Move a remote project to another folder** — Settings → Projects showed a
  remote project's folder as if it were on this computer, and **Change…**
  could only make the path shown wrong. It now shows the directory on the host
  as a text field, with the host's name, and **Verify** checks over SSH that
  the directory exists. Saving moves the project there: new panes start in the
  new directory, and panes already open stay where they are. Thanks to
  [@0xc0nn1e](https://github.com/0xc0nn1e) ([#220](https://github.com/ProjectHax/muxel/pull/220)).
- **"Don't ask again" when closing a busy terminal** — the question muxel asks
  before it closes a busy terminal now has a checkbox that turns it off. Later
  closes go straight to the 15-second Undo countdown, and Settings turns the
  question back on. Thanks to [@freddysae0](https://github.com/freddysae0)
  ([#235](https://github.com/ProjectHax/muxel/pull/235)).
- **Scripts can ask what the running muxel supports** — `muxel ctl
  capabilities` lists the newer commands and options, so a script can check
  before it relies on one. Thanks to [@railapex](https://github.com/railapex)
  ([#222](https://github.com/ProjectHax/muxel/pull/222)).

### Fixed
- **Removing a worktree can't take an agent's work with it** — after **Merge
  into…**, muxel offered to remove the worktree whatever else was in it, and
  **Remove** deleted files the agent hadn't committed and commits it had made
  since. Closing a worktree's last pane could delete work without asking when
  git reported an error, when the agent had switched to another branch, or
  when the commits were in a submodule. muxel now removes a worktree without
  asking only when all of its work is safe somewhere else, looks again just
  before it does, and otherwise keeps it and tells you what is still only
  there. **Merge & close** no longer aborts a merge you're halfway through in
  the project, and neither it nor **Commit & close** commits a conflict that
  isn't marked resolved. **Discard** still throws the work away when you ask.
  Thanks to [@railapex](https://github.com/railapex)
  ([#225](https://github.com/ProjectHax/muxel/pull/225), [#231](https://github.com/ProjectHax/muxel/pull/231)).
- **One typo no longer costs you your settings or your layout** — when muxel
  couldn't read its settings file, it started with the defaults, showed the
  first-run terms again and then saved over the file. A workspace layout it
  couldn't read opened empty, and the next save wiped every project and pane
  in it. The terms screen now shows the file and the line where reading it
  stopped, so you can quit, fix it and get everything back. If you go on
  instead, muxel first keeps a copy of the damaged file and tells you where it
  is. With muxel Cloud on, settings lost this way are no longer deleted from
  your account and your other computers. Thanks to
  [@railapex](https://github.com/railapex) ([#224](https://github.com/ProjectHax/muxel/pull/224), [#228](https://github.com/ProjectHax/muxel/pull/228)).
- **The editor won't save over a file it can't show** — an image, text in
  another encoding or a file over 8 MB opened as an empty editor, and saving
  then emptied the file. The pane now says why the file can't be edited and
  refuses to save over it. Remote files are safer as well: a connection that
  drops during a save no longer leaves half a file, a file that changed on the
  host since you opened it isn't overwritten until you choose **Reload** or
  **Keep mine**, and remote files up to 8 MB can be edited, where the limit
  was 2 MB. A save that fails is now reported. Thanks to
  [@0xc0nn1e](https://github.com/0xc0nn1e) ([#232](https://github.com/ProjectHax/muxel/pull/232)).
- **What you type stays in the window you're using** — with a project open in
  a second window, a search typed into the command palette, Find in project or
  the Broadcast bar could go to an agent in the main window instead, and Enter
  sent it as a prompt. After switching windows with Alt+Tab, Tab, Close Pane,
  Restart and Clear Terminal could act on the agent in the window you had
  left. Each window now has its own active pane, and coming back to it makes
  that pane active again. **Focus next agent needing attention** always brings
  the agent into view, and words you dictate still reach their agent if you
  have moved on, without pulling you back to it. Thanks to
  [@railapex](https://github.com/railapex) ([#237](https://github.com/ProjectHax/muxel/pull/237)).
- **Notifications keep coming with the main window minimized** — if you
  minimized the main window, or closed it to the tray, and then closed the
  last other window, muxel went quiet: no notifications or chimes, a dead tray
  icon, and reminders, loops, workflows and Cloud sync all waiting until you
  brought it back. It now carries on. Thanks to
  [@railapex](https://github.com/railapex) ([#238](https://github.com/ProjectHax/muxel/pull/238)).
- **Only you answer an agent's question about trusting a folder** — in a new
  folder, Codex and Grok ask whether to trust it before anything else. muxel
  took that for an idle agent, so a loop, a startup task or `muxel ctl send`
  could type into the question and press Enter, which answered yes for you.
  These questions, and Claude's and Antigravity's, now show as blocked. muxel
  types nothing into them and tells you which task wasn't started, so you can
  answer and run it again. Thanks to [@railapex](https://github.com/railapex)
  ([#229](https://github.com/ProjectHax/muxel/pull/229)).
- **An agent you closed stays closed when another computer wakes up** — if you
  closed a pane of a shared remote project while another of your computers was
  asleep, that computer started the agent again when it reconnected, and it
  ran on with no pane until it turned up as a new one. The computer that is
  reconnecting now checks that the pane still exists first. After the host
  itself restarts, your agents still come back. Update muxel on every computer
  that shares the project.
- **Diffs and the Commit dialog open at once** — clicking a changed file or
  choosing **Commit…** froze all of muxel until git answered, which on an SSH
  host that had stopped responding could take a long time, and then said there
  were no changes. Both now open straight away, load in the background, and
  say what went wrong if git fails. A diff over 2 MB could also crash muxel
  when it was cut in the middle of an accented letter or an emoji. Thanks to
  [@railapex](https://github.com/railapex) ([#239](https://github.com/ProjectHax/muxel/pull/239)).
- **The palette runs a command once** — pressing Enter in the command palette
  ran the command twice, so **New window** opened two windows, a snippet was
  pasted twice, and anything you switched on was switched straight off again.
  Thanks to [@railapex](https://github.com/railapex) ([#223](https://github.com/ProjectHax/muxel/pull/223)).
- **The window's X works on the terms screen and the workspace picker** — on
  Windows and macOS it did nothing there, and neither did Alt+F4. The picker's
  own **Quit** button did the opposite, and stopped every running pane without
  asking. Closing the window now quits when nothing is running, and asks first
  when something is. Thanks to [@railapex](https://github.com/railapex)
  ([#226](https://github.com/ProjectHax/muxel/pull/226)).
- **Buttons stay in reach in a small window or with large text** — the terms,
  the workspace picker and the Quit and Restart questions could grow taller
  than the window and push their buttons off the bottom. What is above the
  buttons now scrolls instead. Thanks to [@railapex](https://github.com/railapex)
  ([#240](https://github.com/ProjectHax/muxel/pull/240)).
- **A `$` in a prompt reaches the agent as you wrote it on newer Linux
  systems** — from systemd 258 on, a prompt or system prompt passed to an
  agent when it started could have `$NAME` replaced with that variable's
  value, a secret one included, or lose the word altogether. muxel now tells
  systemd to leave it alone, on this computer and on remote Linux hosts.
  Thanks to [@railapex](https://github.com/railapex) ([#236](https://github.com/ProjectHax/muxel/pull/236)).
- **A dragged tab lands where the marker is** — a tab dragged to the right
  landed one place past the blue marker. Thanks to
  [@railapex](https://github.com/railapex) ([#230](https://github.com/ProjectHax/muxel/pull/230)).
- **A pane opened just as another closes starts on macOS** — macOS could take
  the new pane's terminal away at that moment, and the pane failed to start
  with "Bad file descriptor" or "Device not configured". muxel now tries again
  with another one.
- **Bringing a project back to the main window closes its own window** —
  choosing **Bring back to main window** from inside the project's window left
  it open, showing the project twice.
- **Going straight back to a workspace works** — a workspace you had just left
  could be refused as open in another window.

### Changed
- **Crowded tabs stay readable** — with many tabs in a pane, the selected tab
  and the + button could end up out of reach. Tabs now keep enough room to
  read the start of their names, and a **⌄** button counts the ones out of
  view and lists them all, so you can jump to one. Scroll the row with the
  mouse wheel; it stays where you left it when you switch projects or maximize
  a pane. Thanks to [@railapex](https://github.com/railapex)
  ([#221](https://github.com/ProjectHax/muxel/pull/221), [#230](https://github.com/ProjectHax/muxel/pull/230)).
- **A new Codex pane is started with its task** — `muxel ctl new` typed the
  task into Codex once it recognised the input box, and with a custom status
  line, or while Codex was showing a card, it never did and the task was
  dropped. A Codex that muxel starts directly on your computer now gets the
  task as it launches, and holds on to it while it asks about trust or a
  login. While Codex runs, the task is part of its command line, which other
  programs on the computer can read. Tasks for Codex in tmux or over SSH, and
  slash commands, are still typed. Thanks to
  [@railapex](https://github.com/railapex) ([#241](https://github.com/ProjectHax/muxel/pull/241)).
- **`muxel ctl` says when a new pane is still starting** — a new pane read as
  `idle` before its program had drawn anything, and a prompt sent at that
  moment could sit in the agent's box without being submitted. It now reads
  `starting`, for up to a minute, and `send`, `keys` and `answer` are refused
  until it has drawn unless you use `--force`. Thanks to
  [@railapex](https://github.com/railapex) ([#227](https://github.com/ProjectHax/muxel/pull/227)).
- **`muxel ctl` refuses a request it can't follow in full** — a program that
  writes its own requests could ask for a safeguard this muxel doesn't have,
  and the prompt was typed without it. A request with a command, field or
  version muxel doesn't know is now refused, and nothing is typed. A script
  that sends extra fields muxel used to ignore needs to drop them. Thanks to
  [@railapex](https://github.com/railapex) ([#222](https://github.com/ProjectHax/muxel/pull/222)).

## [0.4.5] — 2026-12-15

### Added
- **Oh My Pi is a built-in agent** — `omp`, the pi fork, now has its own
  preset beside pi, with optional model and thinking-level overrides. muxel's
  instructions go into its system prompt instead of being typed in as a first
  turn, and a pane reopens its conversation after a restart. omp doesn't save
  a conversation until you send it a first message, so a pane you never typed
  into would otherwise fail to reopen with "Session not found"; muxel checks
  for the saved conversation first and, when there isn't one, starts the pane
  fresh under the same id. Oh My Pi also appears in Settings → Skills, reading
  the same skill folders omp itself does, and existing installs get the preset
  on upgrade.
- **Give each project its own text color** — right-click a project in the
  sidebar and choose **Text color…**, or open Settings → Projects, to pick a
  color for its name from a palette, sliders or a hex value. The color shows
  in the sidebar and on the All Agents dashboard and is saved with the
  workspace; **Reset** puts the theme's color back.

### Fixed
- **Remote files open with their contents in the editor** — opening a file of
  a remote project could show an empty editor, with no error. On a Windows
  client, the file tree asked the host for a path with backslashes in it,
  like `/home/me/proj\src\main.rs`, which a Mac or Linux host doesn't have, and
  the read quietly came back empty. On any client, an editor pane restored at
  startup or when switching projects read your own disk instead of the remote
  host and stayed blank, and opening the same file again reused that blank
  pane. Saving one would have overwritten the remote file with nothing. Now
  the file tree keeps the host's forward slashes, every remote editor pane
  fetches its file from the host whether it's new, restored or reopened, and
  anything you type while it loads is kept. If the file can't be read, the
  pane says so, and muxel won't save a remote file — by hand or when you close
  the pane — until its contents have arrived. Thanks to
  [@0xc0nn1e](https://github.com/0xc0nn1e) ([#217](https://github.com/ProjectHax/muxel/pull/217)).
- **A timed-out `muxel ctl send` can't run later** — when `muxel ctl send`
  gave up waiting for the app to pick it up, the request could stay queued,
  and once the app caught up it typed the command and pressed Enter anyway. A
  script that retried after the timeout could then run the command twice. Now
  a request that times out before muxel starts on it is dropped for good, and
  the caller is told so (`host_unavailable`, reason `expired_before_start`),
  so retrying is safe. If muxel had already started on it, the timeout means
  it may still finish, so check the pane before retrying. Thanks to
  [@railapex](https://github.com/railapex) ([#218](https://github.com/ProjectHax/muxel/pull/218)).

## [0.4.4] — 2026-12-11

### Fixed
- **Auto-continue's message gets sent on Windows** — auto-continue typed its
  message and pressed Enter in the same instant, and Windows could hand both to
  the agent as a single paste; pi, for one, then left the message sitting in
  its prompt, never sent. Auto-continue now types the message and presses Enter
  a moment later, the way `muxel ctl send` does, and skips the Enter if the
  pane was closed, restarted or typed into in between, or muxel is quitting.
- **Antigravity panes on Windows find their conversation in a fraction of a
  second** — on Windows, muxel learns which conversation each Antigravity pane
  has open, so it can reopen it after a restart, by asking Windows which
  program holds each of Antigravity's conversation files. Antigravity leaves a
  file behind for every conversation it has ever closed, and muxel checked
  them all, so with a few hundred old conversations one pass took more than a
  minute. On a local NTFS drive, files nobody has open are now set aside
  almost instantly, and the same pass takes under a fifth of a second. Thanks
  to [@railapex](https://github.com/railapex) ([#214](https://github.com/ProjectHax/muxel/pull/214)).
- **Local dictation on Windows on ARM says it's unavailable before recording**
  — the Local dictation engine can't run on Windows on ARM, but muxel still
  recorded your audio and downloaded the speech model before saying it
  couldn't transcribe it. Settings → Dictation now greys out **Local** there,
  hides its model controls and explains how to switch to **Provider**, and a
  saved Local choice stops before the microphone opens or anything downloads.
  muxel doesn't switch you to Provider by itself, because Provider sends your
  recording to the endpoint you've set up. Thanks to
  [@railapex](https://github.com/railapex) ([#216](https://github.com/ProjectHax/muxel/pull/216)).
- **Browser pop-ups and editor jumps in a second project window stay there**
  — when a web page in a second project window opened a new window, its page
  was put in the main window instead of in the new pane. Following a file link
  to a line, reloading a file that changed on disk, and picking a Find result
  were also handled through the main window, so they could fail to update an
  editor in a second project window or in its own pop-out. Each now goes
  through the window the pane belongs to, and when the page asked for is
  already open in a pop-out, that pop-out comes to the front with its project
  window behind it. Thanks to [@railapex](https://github.com/railapex)
  ([#213](https://github.com/ProjectHax/muxel/pull/213)).
- **Issue numbers underline without moving the pointer** — the first time you
  held Ctrl (Cmd on macOS) over `#123` in a project, the number could stay
  plain until you moved the pointer, if muxel finished looking up the
  project's GitHub remote at just the wrong moment. It now underlines as soon
  as the lookup finishes. Thanks to [@railapex](https://github.com/railapex)
  ([#208](https://github.com/ProjectHax/muxel/pull/208)).

### Changed
- **Closing a terminal tells you why it's asking** — when muxel couldn't be
  sure a terminal was idle, its close question only said so, and a line typed
  at a shell prompt but never run closed after the countdown as if the pane
  were idle. The question now gives a reason beside each pane, such as "shell
  is running a command", "waiting for an answer", "program is running" or
  "muxel can't see the work in this pane". A pane closes straight into the
  15-second Undo countdown only when muxel has seen it at rest: the agent says
  it's idle or done, or the shell is at its prompt with nothing typed and
  nothing running under it. A few cases still count down without asking, with
  the reason on the Undo chip: a line typed but not run, a prompt muxel
  couldn't read or a process check that didn't answer, a shell without prompt
  marks that has nothing running, an agent whose only sign of being done was a
  bell, and an agent that says it's working while it starts up. Everything
  else asks. Before a countdown you didn't confirm runs out, muxel reads the
  pane again and turns the chip into **Close / Keep** if work has started
  since, and quitting or switching workspaces makes the same check and keeps
  that pane for next time. **Close only the idle ones** closes just the panes
  muxel has seen at rest. Thanks to [@railapex](https://github.com/railapex)
  ([#211](https://github.com/ProjectHax/muxel/pull/211)).
- **Restart now waits for what muxel is in the middle of** — **Restart now**
  in the update dialog saved and relaunched at once, dropping input muxel was
  part-way through typing (a `muxel ctl send` that had pasted but not yet
  pressed Enter, a startup prompt waiting for its program, input queued for
  tmux panes) and cutting off a pane that was still starting. It now asks
  first when a restart would interrupt something, and lists it: pending input
  and the pane it belongs to, terminals muxel can't vouch for as idle (with
  the reasons Close gives), a pane still launching, each running workflow by
  name, and any close still waiting on your answer. In a quiet workspace one
  click still restarts. Once you confirm, pending input is stopped and a
  waiting `ctl` command gets a reply, as with Quit; launches already under way
  get a few seconds to finish, and keys typed meanwhile are refused rather
  than typed into a pane that's about to go away. If anything doesn't settle,
  or the new version doesn't start, muxel stays open, and the update dialog
  says what happened and lists the input it cancelled so you can send it
  again. Quit and Restart also now list a workflow fix or an auto-continue
  that has typed its message and is about to press Enter, and confirming
  holds that Enter back. Thanks to [@railapex](https://github.com/railapex)
  ([#209](https://github.com/ProjectHax/muxel/pull/209), [#210](https://github.com/ProjectHax/muxel/pull/210)).
- **muxel you build yourself no longer updates itself from the official
  releases** — a muxel compiled from source, including a distro package built
  with the usual `cargo build --release`, checked muxel's public releases
  after launch and every day, and choosing **Download** could replace it with
  the published build, dropping your own changes on the next launch. Now only
  the official builds from muxel's GitHub Releases check for updates. Other
  builds hide the update button and never contact the release feed, leaving
  updates to you or your package manager. `muxel --update-channel` says which
  kind of build you have. Thanks to [@railapex](https://github.com/railapex)
  ([#212](https://github.com/ProjectHax/muxel/pull/212)).

## [0.4.3] — 2026-12-02

### Added
- **Workflows: scheduled agent runs that another agent reviews** — a new
  **Workflows** button in the hotbar. A workflow runs a prompt on an author
  agent in a project: by hand, every so many minutes or hours, or at set times
  on the days you pick. Each run gets a new git worktree, or works in the
  project folder. Up to five review steps, each with its own agent, model,
  effort and prompt, then read what the author changed and give a verdict; when
  a review wants changes, the author is sent back to fix them, up to a limit
  you set. A run whose reviews all pass can open a draft pull request, and one
  that still needs changes can file a muxel Cloud task. A workflow can skip a
  run when the project hasn't changed, stop at a daily limit, and start after
  another workflow finishes. Each workflow is a panel showing its schedule, its
  steps, the run in progress and the runs before it, with Run now, Stop, View
  changes and Pause all. Four starter templates give you something to edit,
  and `muxel ctl workflow` lists, runs, stops and switches them. Steps run on
  Claude, Codex, Grok or Antigravity. Workflows run only while muxel is open.
  With muxel Cloud they sync between your computers, arriving switched off, and
  each computer keeps its own switch and run history. A team can share one too:
  a teammate's workflow runs nothing on your computer until you've been shown
  all of it, picked a project and switched it on, and a change by the team
  switches it off again until you approve it. A workflow can also run shell
  commands (install dependencies before the author starts, run the tests before
  a review, publish at the end): each runs without a terminal in the run's
  folder and hands what it prints to the next step, a failing one can end the
  run, and a team's commands are shown in full before you can switch the
  workflow on. A workflow's panel now says at a glance how it stands: its
  outline is heavier and takes the colours the panes use for their agents while
  a run works or waits on you, and when the last run failed, still wants
  changes or passed, with the step concerned marked the same way.
- **Open an issue by its number** — in a project that is a GitHub checkout,
  hold Ctrl (Cmd on macOS) over `#123` in a terminal and it underlines; click
  it and issue 123 opens, or the pull request with that number, since GitHub
  sends you there. `owner/repo#45` opens issue 45 in the repository it names.
  Typing `#123` in the command palette offers **Open issue #123** and shows
  where it leads before you open it. The issue tracker comes from the
  project's `upstream` remote first, then `github`, then `origin`, so a fork
  links to the project it came from. Links open in the built-in browser when
  it is on, otherwise in your system browser. Things that only look like issue
  numbers, such as `#include`, `#fff` or a number glued to a word, stay plain
  text, and nothing links in an SSH pane, in a folder without a GitHub remote,
  or for GitHub Enterprise hosts. Thanks to [@railapex](https://github.com/railapex)
  ([#207](https://github.com/ProjectHax/muxel/pull/207)).
- **Choose the shell new panes open** — Settings → General has a new
  **Default shell command**, such as `fish -l` or `pwsh -NoLogo`. New local
  panes whose preset leaves Program blank (Shell, or PowerShell on Windows) run
  it, directly or inside local tmux, with the preset's Extra arguments after
  the command's own. Panes opened with `muxel ctl new` use it too. Clear the
  field to go back to the system shell.

### Fixed
- **Closing an idle PowerShell pane on Windows no longer asks** — muxel had no
  way to tell an idle PowerShell prompt from a running command, so closing any
  PowerShell pane asked for confirmation every time. The PowerShell muxel
  starts now marks its prompt, so an idle pane closes straight into the Undo
  countdown, while one running a command, a background job or other background
  work still asks. Your profile and prompt theme load as before. cmd,
  PowerShell started with a script or `-Command`, and a theme that replaces the
  prompt after startup keep asking, as they did. Thanks to
  [@railapex](https://github.com/railapex) ([#205](https://github.com/ProjectHax/muxel/pull/205)).
- **Restart now no longer leaves you with nothing running** — clicking
  **Restart now** in the update dialog quit muxel even when the updated muxel
  was missing or failed to start, so a bad update left nothing open and no
  message. It also skipped the last workspace save that Quit makes, so a
  terminal closed just before restarting could come back. Restart now checks
  that the new muxel has started; if it hasn't, the update dialog stays open,
  says why and lets you try again. Once it has, muxel quits the way Quit does,
  and the new muxel waits for the old one to let go of the workspace before
  opening it. The check runs in the muxel you are updating from, so it first
  protects the update after this one. Thanks to
  [@railapex](https://github.com/railapex) ([#202](https://github.com/ProjectHax/muxel/pull/202)).
- **Text you type stays in the pane you're typing into** — text that arrived
  just after you switched panes could still land in the pane you had left,
  until the window redrew. With an input method, popping a terminal out or
  docking it could carry a half-composed preview into its new window. The
  preview now clears when a pane loses focus, its window goes to the
  background or it moves to another window, and late text meant for the old
  pane is dropped instead of being typed anywhere. The candidate window
  follows the cursor of the pane that has focus. Thanks to
  [@railapex](https://github.com/railapex) ([#203](https://github.com/ProjectHax/muxel/pull/203)).
- **`muxel ctl send` finishes when the pointer passes over the pane** — in a
  pane whose program asks to hear about mouse movement, such as tmux with the
  mouse on, moving the pointer over the pane between the paste and the Enter
  made `ctl send` stop with `input_changed`, leaving the prompt pasted but not
  sent. Plain pointer movement no longer counts as someone editing the prompt.
  A key, a paste, a click, a drag or a scroll still makes `send` hold back its
  Enter, because the program may have acted on it. Thanks to
  [@railapex](https://github.com/railapex) ([#201](https://github.com/ProjectHax/muxel/pull/201)).
- **Unbound Command shortcuts on macOS don't type letters** — pressing Command
  with a letter that has no shortcut, such as Cmd+B, typed the plain letter
  into the terminal. Those keys now do nothing.
- **A task edit could be lost when muxel Cloud read everything again** — after
  a full re-read (a new team key, for instance), a task you had edited on this
  computer and that hadn't been sent yet was marked as sent. The edit never
  reached your other computers, and a later change from one of them could
  replace it. The edit is now sent.

### Changed
- **Quit tells you what muxel is still typing** — muxel types into panes in
  steps spread over time: `muxel ctl send` pastes a prompt and presses Enter a
  moment later, a pane with a startup prompt waits for its program before
  typing, and input for tmux panes waits its turn. Quitting dropped whatever
  was half done without a word, and a script waiting on `ctl send` saw its
  connection close. The Quit dialog now lists each pending input with its
  pane, and confirming stops them cleanly. A waiting `ctl` command gets a
  reply first: `departing` when nothing was typed, or `input_changed` when some
  of it may already be in the pane. With nothing pending, the dialog reads as
  before. Thanks to [@railapex](https://github.com/railapex)
  ([#206](https://github.com/ProjectHax/muxel/pull/206)).

## [0.4.2] — 2026-11-28

### Added
- **Run any git command from a project's menu** — the project git menu has a
  new **Git command…** entry. Type a command, with or without the leading
  `git` (`log --oneline -10`, `rebase --continue`, …), and it runs in the
  project's repository, on the host for a remote project. The dialog shows the
  output and exit code and stays open for the next command; Copy output copies
  all of it, and closing the dialog while a command runs reports its result as
  a notification. The line is split into arguments but never handed to a
  shell, so `&&`, `|` and `$(…)` reach git as plain text. No terminal is
  attached, so an editor git would open keeps the message git prefilled, and a
  password prompt fails instead of waiting forever. When git runs on Windows,
  type paths with their usual backslashes and put words with spaces or
  apostrophes in double quotes. Thanks to [@railapex](https://github.com/railapex)
  for the Windows path handling ([#199](https://github.com/ProjectHax/muxel/pull/199)).
- **A worktree's diff shows everything it changed since its branch** — a
  worktree's diff showed only the edits not yet committed, so once an agent
  committed its work there, the diff and the Changes panel's Worktrees tab went
  blank. muxel now remembers the branch each worktree was made from and
  compares with it the way a pull request does: the worktree's commits and its
  uncommitted edits, without what that branch gained since. The Worktrees tab
  lists the committed files above the uncommitted ones, and merging the
  worktree into its branch refreshes the diff. A worktree made before this
  release compares with the project's current branch.
- **Agents on Windows report their status** — on Windows, Claude and
  Antigravity panes never received the status reports those agents send,
  because the console host built into Windows swallowed the exchange that turns
  reporting on. Their working, blocked and done states fell back to reading the
  screen, and `muxel ctl send` never got a receipt. Windows installers, portable
  zips and in-app updates now carry Microsoft's newer console host, the same
  one VS Code and Zed ship, and panes use it. If Windows refuses to start it,
  muxel falls back to the built-in host; set `MUXEL_SYSTEM_CONSOLE=1` to always
  use the built-in one. Updating from inside muxel 0.4.1 brings only the new
  muxel itself, so the console host arrives with the following update, or right
  away if you run the installer or unpack the full zip. Thanks to
  [@railapex](https://github.com/railapex) ([#183](https://github.com/ProjectHax/muxel/pull/183)).
- **Choose the terminal cursor shape** — Settings → Appearance has a new
  **Terminal cursor** choice of Block, Bar or Underline. Programs that set the
  cursor themselves, like an editor switching to a bar in insert mode, now get
  the shape they ask for. The cursor covers both cells of a wide character, and
  a pane without focus shows a hollow block.

### Fixed
- **Local dictation no longer crashes muxel** — on Linux x86_64, stopping a
  dictation with the Local engine crashed the whole app on any CPU without
  AVX-512, such as an AMD Ryzen 5000. The release's speech model runtime was
  compiled for the build server's CPU; every release build now targets any
  x86-64 CPU with AVX2 (Intel since 2013, AMD since 2015). An older CPU gets an
  error naming what it lacks and pointing to the Provider engine, instead of a
  crash.
- **Typing with an input method waits until the text is finished** —
  composing text with an input method, for Chinese, Japanese or Korean or with
  dead keys, sent every in-between step to the program in the pane, so it
  received half-built characters. The text being composed now shows at the
  cursor, the candidate window opens beside it, and only the finished text is
  sent. Combining accents are kept, and wide characters such as CJK and wide
  emoji draw at their full width instead of squeezed into one cell.
- **Windows paths in a preset's Extra arguments keep their backslashes** —
  saving a Windows preset turned `-File C:\tools\init.ps1` into
  `-File C:toolsinit.ps1`, because the preset editor read Extra arguments with
  Unix shell rules. On Windows it now keeps drive and network path separators,
  accepts single or double quotes around an argument with spaces, and reopens
  showing what you saved. A path already saved without its backslashes can't be
  recovered, so type it again. Thanks to [@railapex](https://github.com/railapex)
  ([#194](https://github.com/ProjectHax/muxel/pull/194)).
- **A preset with no Program passes its Extra arguments to the shell** — with
  Program left blank, a pane opens your default shell, but the preset's Extra
  arguments were dropped, so the built-in PowerShell preset ignored its own.
  They now reach the shell when the pane opens and after a restart, without the
  model and effort settings that only an agent understands; a pane saved by an
  earlier version is tidied up when the workspace loads. tmux and SSH panes
  still open their own shell without them. Because saved arguments now take
  effect, a path damaged by the backslash bug above can keep a PowerShell pane
  from starting until you correct or clear its Extra arguments. Thanks to
  [@railapex](https://github.com/railapex) ([#194](https://github.com/ProjectHax/muxel/pull/194),
  [#198](https://github.com/ProjectHax/muxel/pull/198)).
- **Shortcuts stay quiet behind a dialog** — with "Close pane?" or the Quit
  question showing, a key with a shortcut still acted on what was behind it:
  Tab and Shift+Tab were typed into the terminal, the clear-scrollback and
  terminal-search shortcuts went to the pane, and shortcuts that open, close or
  move panes ran. Now, while a dialog is up in any muxel window, Escape cancels
  it, the Quit shortcut still quits, and every other key is ignored. Answer a
  dialog's buttons with a click; Tab then Enter no longer answers the
  confirmations in floating Settings or the workspace selector. A text field
  drawn above a dialog, like the SSH password prompt, keeps its keys. Thanks to
  [@railapex](https://github.com/railapex) ([#190](https://github.com/ProjectHax/muxel/pull/190)).
- **Antigravity panes under tmux show idle and done** — Antigravity's status
  reports don't make it through tmux, and its idle screen redraws itself every
  couple of seconds, so a tmux Antigravity pane read working most of the time
  and never read done. muxel now reads Antigravity's footer instead: working
  while it shows `esc to cancel`, done when the turn ends, and blocked at one of
  its cards.
- **Codex's tools can tell which pane they're in** — with Codex set to give its
  tools only a short list of environment variables
  (`shell_environment_policy.inherit = "core"` or `"none"`), a `muxel ctl`
  command Codex ran couldn't tell which pane it came from: a task pane couldn't
  report on its task, and with `--user-data-dir` the command reached your
  default profile instead. muxel now hands a local Codex pane's id, and the
  isolated profile's location, to Codex's tools directly. Thanks to
  [@railapex](https://github.com/railapex) ([#192](https://github.com/ProjectHax/muxel/pull/192)).
- **A moved file shows as one rename in Changes** — moving a tracked file and
  adding it under its new name with `git add -N` listed it twice in the Changes
  panel: once under the new name with no source, and again as a stray row with
  the start of the old path cut off. It's now one rename row showing both
  names. Thanks to [@railapex](https://github.com/railapex)
  ([#191](https://github.com/ProjectHax/muxel/pull/191)).
- **Settings → Skills text stays inside its card** — long skill titles and
  descriptions ran past the edge of their rows. Recommended skills now stack
  their title and description across the full width, with the link and Install
  button on a row below.

### Changed
- **Only a task pane's own agent can report on its task** — with outside
  control off, another program running as you that knew a task pane's id could
  update that pane's task with `muxel ctl task`. Each task pane launch now gets
  a secret of its own in its environment, and only the agent in that pane can
  use `ctl task` on its task, in a direct or a local tmux pane. A task pane
  that was already running in tmux before the upgrade is told to relaunch, and
  an agent that hides the pane's environment from its tools gets a message
  saying so. Thanks to [@railapex](https://github.com/railapex)
  ([#193](https://github.com/ProjectHax/muxel/pull/193)).
- **`muxel ctl new` refuses a model or effort the preset can't use** — on a
  preset with no Program, `--model` and `--effort` were accepted and shown on
  the approval card, then had nothing to apply to. They're now refused, and the
  help text says an override needs a Program. Thanks to
  [@railapex](https://github.com/railapex) ([#198](https://github.com/ProjectHax/muxel/pull/198)).

### iOS companion app (distributed via TestFlight / App Store, not in these downloads)
- Watched projects show working, needs-input and finished agents on the home
  screen, read from the live screen without resizing the desktop's window, and
  pick up prompts started on the desktop and newly created panes on their own.
  A shell pane reads working while a command runs and notifies you when the
  prompt returns.
- Tapping a notification opens its project with that agent's tab in front,
  whether the app was open, in the background or not running.
- The Live Activity keeps the most recently busy projects and agents at the
  top, keeps projects with the same name on separate lines, and drops a deleted
  project right away.
- A one-tap menu in the project header switches between projects and agents,
  and a project opens on its cached layout at once.
- Terminal text draws in its own colors instead of all white, and the character
  under the cursor stays readable.
- Typing while scrolled up leaves scrollback first, so the keys reach the agent
  instead of tmux, and a **Jump to bottom** pill brings you back.
- A failed SSH connect says why: the name doesn't resolve, the port refused the
  connection, there's no route to the host, the connection timed out, or the
  login took too long. If cellular data is off for muxel it says so, and on
  cellular a home-network address is named as reachable only through a VPN.
- Grok's question card reads as needs input, and Antigravity reads working and
  idle from its footer, as on the desktop.
- Pasting `user@host:port` into a host's Hostname field fills in User and Port.

## [0.4.1] — 2026-11-21

### Added
- **muxel Cloud: end-to-end encrypted sync, teams and tasks** — an optional
  paid account, under Settings → muxel Cloud. Sign in by confirming a short
  code in your browser, and your runners, loops, snippets, hosts and
  identities (never passwords or SSH keys), appearance, keybindings and tasks
  sync between your computers, each category Off, Upload, Download or Both.
  Item contents are encrypted and signed on your computer before they're sent,
  so the service can't read them; another computer unlocks with the Recovery
  Key shown once at your first sign-in. Teams share runners, snippets and loops
  as their own section of the drop-downs. A shared loop arrives switched off,
  and running anything a teammate shared asks first. Your muxel hands a team's
  keys only to members you've approved, so the server can't quietly add
  someone. The new Tasks panel tracks personal and team tasks; Start with
  agent opens a pane on a task, and that agent reports its progress back with
  `muxel ctl task`. Teammates can opt in to seeing what each other's agents are
  working on, never their prompts or output. Pausing sync stops it at once,
  including a sync already under way, and Export my data saves everything
  decrypted, even after a plan ends. Without an account, nothing changes.
- **Antigravity panes show when they need you** — an Antigravity pane read
  idle while it waited at a permission or question card, so nothing told you
  it needed an answer, and `muxel ctl send` to it was never confirmed. muxel
  now reads Antigravity's own status reports: the pane shows working, blocked
  and done like a Claude or Codex pane, and raises a notification when it's
  waiting. Where those reports don't arrive (under tmux, or on the stock
  Windows console), the pane still reads blocked while one of Antigravity's
  cards is on screen.
- **Antigravity picks up its own conversation on Windows** — a local
  Antigravity pane on Windows now reopens the conversation it was holding when
  the pane or muxel restarts, instead of starting a new one, even with two
  panes in the same folder. A startup task given to an Antigravity pane runs
  once, and isn't replayed on restart.
- **A notification's full text on hover** — the NOTIFICATIONS feed cuts each
  row to one line, so the end of a long message, often a path in an error,
  could only be read in the developer console. Hovering a row now shows its
  title and detail in full. Thanks to [@railapex](https://github.com/railapex)
  ([#187](https://github.com/ProjectHax/muxel/pull/187)).

### Fixed
- **Changes work in a project opened below its repository's root** — open a
  project in a folder inside a larger repository, say one crate of a
  workspace, and the Changes panel listed its files but nothing done to them
  worked: Stage and Unstage failed, Discard changed nothing, the diff came up
  empty, committing failed, and Open file opened a file that wasn't there. The
  file browser marked none of the folder's files as changed. Every action now
  works on the file listed, whether it's inside the folder or elsewhere in the
  repository, and the file browser marks the folder's changes. Discard also
  takes a file's name literally now, so discarding a file named like
  `[ab].txt` no longer reverts a changed `a.txt` beside it. Thanks to
  [@railapex](https://github.com/railapex) ([#189](https://github.com/ProjectHax/muxel/pull/189)).
- **Windows hosts pass Test connection** — testing a Windows SSH host, and the
  check before a remote project on one opens, failed with "'true' is not
  recognized as an internal or external command" although the login worked.
  muxel now sends a Windows host a check its shell understands. Thanks to
  [@railapex](https://github.com/railapex) ([#188](https://github.com/ProjectHax/muxel/pull/188)).
- **Next and previous tab or pane stay in a project window** — in a project
  shown in its own window, Next Tab, Previous Tab, Next Pane and Previous Pane
  moved through the main window's project instead. They now move through the
  project in the window you pressed them in. Thanks to
  [@railapex](https://github.com/railapex) ([#184](https://github.com/ProjectHax/muxel/pull/184)).
- **One project, one window** — when the main window gave up its project,
  because it moved to its own window or was removed, the main window could
  switch to a project another window was already showing, and both drew its
  panes. It now picks a project with no window of its own, and brings that
  project's panes, files and default agent along properly. Thanks to
  [@railapex](https://github.com/railapex) ([#180](https://github.com/ProjectHax/muxel/pull/180)).
- **Typing in a project window's page address bar sticks** — in a project
  window, whatever you typed into a web page's address bar was replaced about
  once a second. It now stays put while you type. Thanks to
  [@railapex](https://github.com/railapex) ([#179](https://github.com/ProjectHax/muxel/pull/179)).
- **Links that open a new window work in a popped-out page** — in a page popped
  out into its own window, a link meant for a new window (Ctrl+click,
  middle-click or a `target=_blank` link) opened nothing, and clicking into the
  page didn't take the keyboard back from its address bar. Such a link now
  opens in the project's window and brings it forward. Thanks to
  [@railapex](https://github.com/railapex) ([#178](https://github.com/ProjectHax/muxel/pull/178)).
- **`muxel ctl send` confirms a multi-paragraph prompt to Claude** — a prompt
  with a blank line, sent to a Claude pane that reports its status, came back
  with no receipt, and as a startup task it failed after a minute while Claude
  was already working on it. Claude starting the turn now counts as the
  receipt. Thanks to [@railapex](https://github.com/railapex)
  ([#175](https://github.com/ProjectHax/muxel/pull/175)).
- **`muxel ctl wait` can follow an unconfirmed startup task** — when a
  startup task's Enter went in but nothing confirmed it, every wait on the
  pane failed at once, even while the agent worked on what was probably the
  task. A wait now follows that turn and reports how it ends, and says the
  task was unconfirmed. Thanks to [@railapex](https://github.com/railapex)
  ([#176](https://github.com/ProjectHax/muxel/pull/176)).

## [0.4.0] — 2026-11-19

### Added
- **Antigravity and Gemini CLI presets** — Google's Antigravity CLI (`agy`)
  and Gemini CLI (`gemini`) are now built-in presets, each with an optional
  model override, plus a reasoning-effort override for Antigravity. Both start
  with the tool's own configured defaults and never submit an automatic first
  turn; pick a past conversation back up with the tool's own `/resume`. An
  existing install gains the two presets on upgrade without touching presets
  you've edited or deleted. Antigravity also joins Settings → **Skills**, with
  its user and project skills folders, and the skills bundled with it are shown
  but never changed. Antigravity, Gemini CLI, Codex, Muse Code and Hermes now
  have icons of their own.

### Fixed
- **A remote project offers the agents its host has installed** — the
  new-agent menus hide presets whose program isn't installed, but for a remote
  project they checked this computer rather than the host the agents run on.
  An agent installed only on the host, like pi, Amp or Codex, was hidden, while
  one that happened to be installed locally was offered. Each time muxel
  connects to a host it now asks which agents the host can launch, using the
  same login-shell `PATH` remote panes start with, so npm, nvm and other
  per-user installs count. Until a host has answered, every agent is offered.
- **Reopening a popped-out page brings its window forward** — a file, diff or
  browser page popped out into its own window was invisible to muxel's check
  for one already open. Clicking a link to that file, opening the same diff
  again or opening the same URL docked a second copy while the first sat in its
  window. muxel now finds the popped-out one, reloads it as before, jumps to the
  linked line, and brings its window to the front. A browser page is matched by
  the page it's on now rather than the one it was popped out on, and a
  popped-out page you've navigated re-docks and restores at the page it ended
  on. In remote projects a file is reused only from a project on the same host,
  so two hosts with the same path no longer share an editor. Thanks to
  [@railapex](https://github.com/railapex) ([#171](https://github.com/ProjectHax/muxel/pull/171)).
- **Discarding a worktree says when its folder was left behind** — on Windows,
  git can't delete a worktree's folder while a running program has it open or
  as its current folder. Discarding the worktree, or closing the last pane of
  one whose work had landed, then dropped the worktree and its branch from git
  but left the folder on disk without a word, and nothing would ever try again.
  muxel now checks what's actually left and says so in the notifications feed:
  a folder you can delete once the program using it has exited, a worktree git
  refused to remove (a locked one, say) with git's own error, or a branch git
  kept. Thanks to [@railapex](https://github.com/railapex)
  ([#172](https://github.com/ProjectHax/muxel/pull/172)).
- **Codex no longer gets a task typed over its update menu** — when a newer
  Codex is out, Codex starts on its update prompt, and a Run task, a loop or a
  `muxel ctl new --prompt` task was typed straight into that menu, Enter
  included. ctl tasks were meant to skip the menu already, but didn't. Every
  Codex launch muxel types a task into now starts with Codex's update check
  off; a launch with nothing to type, or a resumed one, still checks. This needs
  Codex 0.64.0 or later, and a Codex started through a wrapper such as
  `wsl.exe -e codex` isn't covered. Thanks to
  [@railapex](https://github.com/railapex) ([#173](https://github.com/ProjectHax/muxel/pull/173)).
- **Merge into offers only the project's own branches** — once one project's
  Worktrees tab had loaded, another project's worktree rows offered the first
  project's branches under **Merge into…** until their own arrived. 0.3.9 listed
  this as fixed too early; it's fixed now. In a remote project on Windows,
  **Open file** in Changes built a path with a backslash the host couldn't read
  and opened an empty editor; it now opens the file on the host. And renaming a
  remote project no longer hides its Changes list, while moving it to another
  folder no longer leaves the old folder's list up. Thanks to
  [@railapex](https://github.com/railapex) ([#174](https://github.com/ProjectHax/muxel/pull/174)).
- **Saved-password SSH connects on macOS ride out a refused terminal** —
  connecting with a saved password could fail with "Failed to get a pseudo
  terminal" while a manual Reconnect a moment later worked: macOS occasionally
  refuses, for a moment, the local terminal muxel's password helper types into.
  Nothing has reached the host at that point, so muxel now retries up to three
  times over about a second and a half. Real connection and password failures
  are reported as before.
- **No typing hitch when Undo runs out on Windows** — when a closed shell's
  Undo countdown ended, muxel looked at what the shell was running on the UI
  thread, a pause of 20–40 ms that could land while you typed in another pane.
  That check now runs in the background and Undo stays available while it
  does. A pane whose shell changed during the check asks you to Close or Keep it
  instead of closing. Thanks to [@railapex](https://github.com/railapex)
  ([#170](https://github.com/ProjectHax/muxel/pull/170)).
- **`muxel ctl` keeps "busy" apart from a working agent** — since 0.3.9, `busy`
  also means muxel is already serving all the ctl connections it takes, but the
  help for `muxel ctl send` still said `--force` overrides "busy", which can't
  help there. The help now names, by code, each refusal `--force` gets past. A
  caller refused as busy now reads that answer even when it's slow to send its
  request, including on Windows, and refused callers no longer hold up the
  connections being served. Thanks to [@railapex](https://github.com/railapex)
  ([#169](https://github.com/ProjectHax/muxel/pull/169)).

## [0.3.9] — 2026-11-18

### Added
- **Agents can set reminders, and muxel rings when they're due** — ask an agent
  to remind you of something ("remind me to check the deploy at 3pm") and it
  adds the reminder to the project's `.muxel/REMINDERS.md`. When it comes due,
  muxel brings its window forward with a popup, or sends a desktop notification
  if you'd rather, and can keep playing a sound until you deal with it. Each
  reminder can be dismissed, snoozed for 5 minutes, 15 minutes or an hour, or
  silenced. A bell on the project row opens that project's reminders, where you
  can also add one yourself with a time like `15m`, `14:30` or `tomorrow 9am`;
  the hotbar's **Reminders** button and a bell in the title bar show every
  project's, and the bell turns into a count while anything is due. Reminders
  work in remote SSH projects too, keep the moment you meant when the host is in
  another time zone, and one that came due while muxel was closed goes off at
  the next launch. Turn them on per project, or for every new project, in
  Settings → Projects; the popup, notification and sound are under Settings →
  Notifications → Reminders.
- **One Skills page for every agent's skills** — Settings → **Skills** lists the
  skills each agent you have installed can use (Claude Code, Codex, opencode,
  Amp, Grok, pi, Hermes, Gemini CLI, Cursor, Copilot CLI and Factory Droid), on
  this computer or a saved SSH host, for your user or for one project. **Add
  skills** installs from GitHub or any git repository, or in one click from a
  recommended list: security reviews from Cloudflare and Trail of Bits, the
  Superpowers workflow, and Anthropic's skill creator, MCP builder and document
  skills. An install can go to every agent or only the ones you pick, and each
  skill's **Available to** switches change that later; because several agents
  also read each other's skills folders, the page shows who will actually see
  it. **Check for updates** compares each skill with its source, and
  **Remove…** deletes it from every agent. Skills synced from claude.ai or
  bundled with an agent are never changed, and stay hidden until you show them.
  Skills installed with the `skills` command-line tool show their source here
  and can be updated from either.

### Changed
- **npm's `.cmd` agent launchers count as agents on Windows** — a preset whose
  program was `codex.cmd` or `claude.cmd`, as npm installs them, was treated as
  a plain shell: `muxel ctl send` refused it unless "Also allow typing into
  shell panes" was on, the Allow policy for `muxel ctl new` asked before opening
  it, and closing it went by its shell prompt instead of the agent's status. The
  same preset with plain `codex` was treated as an agent, though it starts the
  very same file. A `.cmd` or `.bat` ending is now ignored the way `.exe` is; a
  launcher with a name of its own, like `claude-wrapper.cmd`, still isn't an
  agent. Thanks to [@railapex](https://github.com/railapex)
  ([#164](https://github.com/ProjectHax/muxel/pull/164)).
- **Shared memory and the accomplishment log are switched on in Settings →
  Projects** — their Enable and Disable items left the project's right-click
  menu, which has **Open reminders** in their place. Both can still be turned
  on per project, or for every new project, in Settings → Projects.

### Fixed
- **Changes shows the project you switched to** — the Changes view reads git
  status in the background and showed the result in whichever project was
  active when it came back. Switching projects while a read was running, which
  is easy on a remote project where one takes seconds, put the first project's
  files in the second one's list, where Stage, Unstage and Discard act on the
  second project's repository. Even with no read running, the old project's list
  stayed up until the new one's arrived. A result now lands only in the project
  it was read for, and the list shows Loading until that project's own files
  are in. The Worktrees tab's **Merge into** menu could show another project's
  branches the same way, and no longer does. Thanks to
  [@railapex](https://github.com/railapex) ([#162](https://github.com/ProjectHax/muxel/pull/162)).
- **Keys typed while a confirmation shows stay out of the terminal** — while
  "Close pane?", "Remove project?", a changed host key warning or the Quit
  dialog was up, the pane behind it kept the keyboard: whatever you typed went
  into its terminal, Enter included, and the Esc you pressed to dismiss the
  dialog reached the agent as an interrupt. Keys now stop at the dialog, in
  popped-out windows too, and Esc cancels it. Enter deliberately doesn't
  confirm, because some of these dialogs open on their own, like a changed host
  key found while reconnecting, and a keypress meant for the pane mustn't accept
  one. Thanks to [@railapex](https://github.com/railapex)
  ([#163](https://github.com/ProjectHax/muxel/pull/163)).
- **tmux no longer types `6c0;2501;1` into your panes, with any tmux** — the fix
  in 0.3.6 only helped tmux 3.6 and newer. With older tmux, or whenever any
  computer attached to the same tmux session answered slowly, such as a second
  machine reattaching to every pane as it wakes from sleep, the stray text could
  still appear at an agent's prompt. tmux learns nothing from those answers, so
  panes running in tmux no longer give them, and there is nothing left to
  arrive late. Update muxel on every computer that attaches to the same panes,
  since the late answer can come from any of them.
- **A shell that starts something during Undo isn't closed under it** — after
  you closed a quiet shell, anything it started or ran while its pane waited out
  the 15 seconds of Undo was closed with it when the time ran out, without
  asking. muxel now checks the shell again before the close is final and asks
  you to Close or Keep it if anything changed. On Windows, a shell at its prompt with a program it started still
  running, such as a GUI app or a background job, now asks before closing
  instead of offering Undo, as on Linux and macOS; Git Bash and WSL are
  recognised, so it's the real shell behind them that's checked. Thanks to
  [@railapex](https://github.com/railapex) ([#168](https://github.com/ProjectHax/muxel/pull/168)).
- **`muxel ctl show` and `answer` read more question cards** — a Claude question
  whose card draws a line above its last option, "Chat about this", listed only
  that last option, and `muxel ctl answer` refused 1, 2 and 3. Grok's question
  cards listed no options at all, and Codex's and Grok's options came back with
  their description run into the option's name. All three list every option
  now, with its description apart from its name. Thanks to
  [@railapex](https://github.com/railapex) ([#159](https://github.com/ProjectHax/muxel/pull/159),
  [#160](https://github.com/ProjectHax/muxel/pull/160),
  [#167](https://github.com/ProjectHax/muxel/pull/167)).
- **`muxel ctl` says so when nothing was typed** — some refusals made before any
  input carried no error code, so `muxel ctl send` reported `unconfirmed`, as if
  the prompt might have gone in: a send to a shell pane without "Also allow
  typing into shell panes", to an agent whose launch fell back to a shell, or to
  a pane that closed first. These now report `not_delivered`. muxel serves 16
  ctl connections at once; one more used to be dropped, which printed "muxel
  isn't running", and is now answered `busy`, so a send on it is
  `not_delivered` too. And `muxel ctl keys` on a pane not kept
  in tmux replied before its keys were pressed, so a pane that restarted partway
  still read as having received them all; it now replies after the last one,
  with `keys_partly_pressed` when the pane stopped taking them. Thanks to
  [@railapex](https://github.com/railapex) ([#156](https://github.com/ProjectHax/muxel/pull/156),
  [#157](https://github.com/ProjectHax/muxel/pull/157),
  [#158](https://github.com/ProjectHax/muxel/pull/158)).
- **A default preset saved by name shows as the default** — a `default_preset`
  in `config.toml` that names a preset rather than giving its id, as older and
  hand-edited settings do, started muxel with that preset, but the preset menu
  starred nothing and Settings → General showed no default. Both show it now.
  Thanks to [@railapex](https://github.com/railapex)
  ([#155](https://github.com/ProjectHax/muxel/pull/155)).
- **File, diff and browser tabs have their own icons** — they showed the shell
  icon on their tabs, their sidebar rows, the All agents list and in search. A
  file now shows the files icon, a diff the diff icon and a browser page a
  globe. Thanks to [@railapex](https://github.com/railapex)
  ([#165](https://github.com/ProjectHax/muxel/pull/165)).
- **Double, curly, dotted and dashed underlines continue under spaces** — text
  with one of these underlines had a gap at every space; plain underlines were
  already unbroken. Thanks to [@railapex](https://github.com/railapex)
  ([#152](https://github.com/ProjectHax/muxel/pull/152)).
- **A draft in Codex can't change its pane's status** — with working or blocked
  markers added to a Codex preset, typing one of those words into Codex's
  prompt without sending it changed the pane's status. muxel now leaves Codex's
  input box out when matching markers, as it already did for Claude's. Thanks
  to [@railapex](https://github.com/railapex)
  ([#161](https://github.com/ProjectHax/muxel/pull/161)).

## [0.3.8] — 2026-11-15

### Added
- **Settings is redesigned, and can float in a window of its own** — Settings
  was sixteen sections in one long list, with help text squeezed into the
  labels and three different ways of saving on one screen. Its sections now sit
  under five headings, every setting has its name and a line about it beside
  its control, and a search field finds settings, shortcuts and saved items.
  Changes apply as you make them: text fields apply on Enter or when you leave
  them, **Revert changes** undoes what you changed, and **Done** closes it.
  Appearance picks a theme from swatches above a live preview, and Keybindings
  lists actions by name with click-to-record, a filter, conflict warnings and a
  reset for each shortcut; a rebound shortcut's old keys now stop working at
  once instead of at the next launch. A button in the Settings header moves it
  into a window of its own and back again, and muxel remembers which you chose.
  Behavior, Sounds, Speech and Remotes are now called General, Notifications,
  Dictation and Hosts.
- **The done chime can ring for the pane you're watching** — the done chime
  only rang for panes you weren't looking at, so an agent you were watching
  finished in silence, which is easy to miss if you glance away for a moment.
  Settings → Notifications → **Chime for** now offers **Every pane**, which also
  rings once per turn when the agent in front of you finishes. The default stays
  **Background panes only**, and the blocked chime still never rings for the
  pane you're looking at.

### Changed
- **Diff panes refresh when their files change** — a diff pane on screen ran
  git every second and a half whether anything had changed or not. It now
  watches the files its diff depends on and refreshes once writes to them
  settle, so an idle diff pane costs almost nothing: on Windows, one went from
  about 220 process starts a minute to 6. Writes to files git doesn't track,
  such as a build filling `target/`, start no git at all. A pane still refreshes
  every 30 seconds in case the system missed an event, and goes on refreshing
  every second and a half in a repository it can't watch reliably, such as one
  with submodules or, on Linux, one with more than 4,096 folders. On
  Windows, while a diff pane is open, the folders above its folder can't be
  renamed. Thanks to [@railapex](https://github.com/railapex)
  ([#148](https://github.com/ProjectHax/muxel/pull/148)).

### Fixed
- **Copying works after a double or triple click in rendered Markdown** —
  selecting a word or paragraph in a Markdown file's rendered view with a double
  or triple click and pressing Ctrl+C left the clipboard as it was, however
  often you pressed it. The selection now copies, and Ctrl+Insert copies in a
  popped-out editor pane too. Thanks to [@railapex](https://github.com/railapex)
  ([#146](https://github.com/ProjectHax/muxel/pull/146)).
- **Grok 1.0.77 shows as working** — Grok 1.0.77 changed the spinner in its
  window title, and muxel didn't recognise the new one: the pane read idle
  through every turn, no finish was reported, the pane could be named after a
  spinner frame, and a message sent with `muxel ctl send` came back unconfirmed
  after a minute. The new spinner now counts as working, beside the old one.
  Thanks to [@railapex](https://github.com/railapex)
  ([#147](https://github.com/ProjectHax/muxel/pull/147)).
- **Claude's input box is found under its usage notice** — Claude Code 2.1.323
  can draw its usage notice into the top edge of its input box. While the notice
  showed, and after Claude erased it, muxel lost track of the box, so a draft
  you'd typed could change the pane's status, and `muxel ctl new --prompt`
  couldn't find the box to type its prompt into. The box is found in both cases
  now. Thanks to [@railapex](https://github.com/railapex)
  ([#150](https://github.com/ProjectHax/muxel/pull/150)).
- **`muxel ctl new --prompt` reaches Codex 0.167** — the prompt is typed once
  Codex shows its empty input box, but muxel didn't recognise that box on Codex
  0.167, whose status line ends with "← for agents", or on a model whose name
  has no version number. The prompt waited about 35 seconds and was then
  reported as not delivered, with nothing typed. Both are recognised now.
  Thanks to [@railapex](https://github.com/railapex)
  ([#151](https://github.com/ProjectHax/muxel/pull/151)).

## [0.3.7] — 2026-11-13

### Added
- **Open a second muxel window with New Window** — two muxel windows could
  already run side by side, but on macOS there was no way to start the second
  one: launching the app again only brought the running copy forward. **New
  Window** (`Ctrl+Shift+N`, `Cmd+N` and the File and Dock menus on macOS, the
  command palette, or the workspace selector) now starts another muxel that
  opens on the workspace selector, or straight into the workspace you pick with
  the selector's new-window button. The windows share one workspace list: a
  workspace made in one shows up in the others, one open elsewhere is marked in
  use and can't be deleted, and `muxel ctl` run in a pane reaches the window
  that holds that pane.
- **Choose whether new agents open as tabs or panes** — since 0.3.6 the
  toolbar's agent button and `Ctrl+Alt+1–9` add a new agent as a tab in the
  focused pane. If you liked each agent in a pane of its own, Settings →
  Behavior → **New agents open** now offers **In a new pane**, which opens it to
  the right of the focused pane. The default stays **In a new tab**.
- **The notifications section folds away** — every new notification added a row
  above PROJECTS, so the project list kept shifting down while agents ran.
  Clicking the NOTIFICATIONS header now collapses the section to one line with
  the count and the clear-all button; notifications keep arriving and are there
  when you expand it, and the choice is saved with the workspace. Thanks to
  [@ithielnor](https://github.com/ithielnor) ([#142](https://github.com/ProjectHax/muxel/pull/142)).
- **One runaway process no longer takes a whole pane down, on Linux** — when the
  kernel killed a process for using too much memory, systemd stopped everything
  that shared its group, so one runaway test binary took down its agent, its
  tmux session and sometimes the desktop session muxel was started from. Each
  local pane now runs in a systemd scope of its own, so a killed process takes
  nothing else with it, and the notifications feed says which pane it was. The
  pane memory limit from 0.3.6, which was Windows-only, now applies on Linux too:
  a pane's processes can use 16 GB together by default before Linux stops the
  largest one. If you run large builds, links or local models in a pane, raise
  it or turn it off in Settings → Behavior. Panes on a remote Linux host also get
  a scope of their own there, without a limit. This needs a systemd user session;
  without one, panes start as before.

### Changed
- **Diff panes refresh only while you can see them** — every open diff pane ran
  `git diff` every second and a half, even behind another tab, and the refresh
  button, reopening a diff and restoring diff panes at startup all ran git while
  the window waited. A diff pane now refreshes only while it's on screen, and as
  soon as it comes into view, so a hidden one is current once you look at it.
  Every refresh runs in the background, and a popped-out diff pane now refreshes
  on its own, which it never did. On Windows a hidden diff pane went from about
  210 process starts a minute to none. Thanks to
  [@railapex](https://github.com/railapex) ([#143](https://github.com/ProjectHax/muxel/pull/143)).

### Fixed
- **A scheduled loop on the Claude preset keeps track of its run** — a loop
  lost its run as soon as it fired, because Claude's pane starts a moment after
  the loop records it. A loop set to close its pane when done never closed it,
  the runtime limit never applied, and the next fire could open a second copy
  beside the first. The run now follows its pane through that start, closes it
  once the turn finishes, even a short turn that ends between two of the loop's
  checks, and skips a fire while the last one is still running. Claude loops are
  now bound by the 30-minute runtime limit like every other loop, so a turn
  still going at 30 minutes is stopped. Thanks to
  [@railapex](https://github.com/railapex) ([#144](https://github.com/ProjectHax/muxel/pull/144)).
- **A turn you didn't type shows as working** — when a Claude, Codex, Grok or
  Muse turn started without muxel typing it, such as a message from another
  session, a scheduled wakeup or a prompt sent from Remote Control, the pane and
  sidebar kept showing done or idle for the whole turn, and its time wasn't
  counted. Such a turn now shows **working** and counts as work like any other.
  Thanks to [@railapex](https://github.com/railapex) ([#145](https://github.com/ProjectHax/muxel/pull/145)).
- **Remote panes keep their full size after a reconnect** — after many remote
  tmux panes on one host reconnected at once, some showed only the top or bottom
  of their agent and stayed that way. Each pane opened its own ssh session to
  reclaim its window size, the host refused the ones past its session limit, and
  a refused pane never tried again. A host's panes now reclaim their sizes in one
  ssh call, and one that can't reach its host retries.
- **Remote Claude panes no longer flicker between working and done** — a
  Claude turn on a remote host is read from its spinner row, and muxel
  recognised only one of the glyphs that row cycles through. Most reads saw the
  turn end, so the pane flashed between working and done for the whole turn.
  Every frame of the spinner now reads as working.

## [0.3.6] — 2026-11-10

### Added
- **Copy rendered Markdown as rich text** — copying from a rendered Markdown pane
  gave plain text, so pasting an agent-written email or report into Outlook,
  Gmail or a document lost every heading, list and table. A rendered Markdown
  pane now has a **Copy as rich text** button, also in the Ctrl+P palette, that
  copies the whole document with its headings, lists, links, code and bordered
  tables intact; apps that only take plain text get the Markdown source. Local
  images become an `[Image: …]` placeholder and links to files beside the
  document become plain text. Thanks to
  [@railapex](https://github.com/railapex) ([#130](https://github.com/ProjectHax/muxel/pull/130)).
- **Finished agents you've already looked at dim** — a finished agent looked the
  same whether or not you had read its result, so after a few turns you couldn't
  tell which panes had something new. An unread Done stays solid green; once you
  focus its pane, its sidebar and dashboard icons dim and its sidebar pill turns
  to a green outline. Thanks to
  [@ithielnor](https://github.com/ithielnor) ([#123](https://github.com/ProjectHax/muxel/pull/123)).
- **A memory limit for each process in a pane, on Windows** — one runaway
  process in a pane could use up all of the machine's memory until other
  programs, muxel included, crashed. Each process a local pane starts can now
  commit at most 16 GB by default; one that asks for more is refused, which
  usually stops it, and the notification feed says which process hit the limit.
  Settings → Behavior sets it to Off, 8, 16, 32 or 64 GB for panes started
  afterwards. This is on by default, so if you run large Java heaps, optimized
  links or local models in a pane, you may need to raise it. Thanks to
  [@railapex](https://github.com/railapex) ([#133](https://github.com/ProjectHax/muxel/pull/133)).

### Changed
- **New agents open as a tab, and what a pane opens lands beside it** — the
  toolbar's agent button and `Ctrl+Alt+1–9` added a new column every time, and a
  file, diff or page opened from a pane joined the nearest pane of the same kind,
  which could be several columns away. A new agent now opens as a tab in the
  focused pane, and `muxel ctl new` run from a pane joins that pane's group; the
  split commands still split. A link, a pane's diff button, an HTML preview or a
  page's new-window link now opens in the pane next to it, splitting once if
  there isn't one. In a project window on another monitor, the toolbar and
  shortcuts now act on that window rather than the main one, links in popped-out
  terminals open, and a file already open in another project is brought into
  view. Thanks to
  [@railapex](https://github.com/railapex) ([#129](https://github.com/ProjectHax/muxel/pull/129)).
- **Closing a split gives its space back to the pane it came from** — closing a
  pane spread its space across every pane left, which skewed the whole layout.
  Its space now goes back to the pane it was split from, so the others stay where
  they were, and Undo puts the exact layout back. Dragging a divider past a pane
  already at its minimum size now keeps going and shrinks the panes beyond it,
  where it used to stop. Layouts saved before this release don't know which pane
  each came from, so a closed pane there gives its space to its neighbour. Thanks
  to [@railapex](https://github.com/railapex) ([#132](https://github.com/ProjectHax/muxel/pull/132)).
- **An agent stays Working while its subagents run** — a Claude or Grok turn that
  ended with subagents still working showed Done, played the done chime and let
  `ctl wait` return, though the agent wasn't finished. Now a pane stays Working
  while the agent lists subagents (for at most three hours) and reads Done a few
  seconds after they clear. Background shells and monitors, like a dev server,
  don't hold the turn; they show beside the status instead (`done · 3m · 1
  shell`), and a pane with any listed counts as busy when you close it, since
  closing ends them. `ctl wait --turn` stops when the agent's own turn ends. muxel reads this
  from what the agent shows on screen, so a change to its interface can stop it
  working. Thanks to
  [@railapex](https://github.com/railapex) ([#136](https://github.com/ProjectHax/muxel/pull/136)).
- **`muxel ctl` says whether a prompt actually arrived** — `ctl send` and
  `ctl new --prompt` now report whether the prompt was submitted, is waiting in
  the agent's input, wasn't delivered, or can't be confirmed, along with the
  command to run next, so an orchestrating agent knows whether to send again.
  `ctl new --prompt` replies as soon as the pane exists instead of waiting up to
  a minute and a half (`--wait-delivery` waits for the outcome), and it stops at a
  trust, update or login menu instead of typing into it. On Windows, pasting into
  Codex 0.167 or newer keeps line breaks, blank lines and non-ASCII text, and tabs
  become spaces; snippets and dictation report a refused paste instead of
  pressing Enter on nothing. Thanks to
  [@railapex](https://github.com/railapex) ([#137](https://github.com/ProjectHax/muxel/pull/137)).
- **muxel notices a new Claude conversation at once** — after `/clear`,
  `/resume` or `/fork`, muxel could take up to two seconds to follow a Claude
  pane to its new conversation, and idle Claude panes kept checking for one. It
  now watches the folder where Claude records sessions and follows the switch
  almost immediately, and falls back to checking if the watch fails. Thanks to
  [@railapex](https://github.com/railapex) ([#127](https://github.com/ProjectHax/muxel/pull/127)).
- **The window stays smoother with many tabs** — terminals in tabs you couldn't
  see still redrew the window whenever they printed; in a 56-tab workspace, six
  hidden terminals streaming output took about a quarter of the UI's time. They
  no longer redraw until shown. The pane strip's buttons are cheaper to draw, and
  a terminal whose program never prints stops showing its "Starting terminal…"
  spinner after a minute instead of keeping the window redrawing. Thanks to
  [@railapex](https://github.com/railapex) ([#124](https://github.com/ProjectHax/muxel/pull/124),
  [#125](https://github.com/ProjectHax/muxel/pull/125),
  [#126](https://github.com/ProjectHax/muxel/pull/126)).
- **Branch names cost far fewer git and ssh runs** — with nothing changing,
  muxel now starts git about once every three minutes instead of four times a
  minute, and a checkout still shows up in the branch label within about a
  second. A remote project reads its branch and branch list in one ssh call
  instead of two, and a failed read keeps the last branch shown instead of
  clearing it. A brand-new repository shows its branch before the first commit,
  and the switch-branch menu no longer offers a detached HEAD, rebase or bisect
  as if it were a branch. A remote host now needs git 1.9 or newer for branch
  names; an older one gets a notice. Thanks to
  [@railapex](https://github.com/railapex) ([#128](https://github.com/ProjectHax/muxel/pull/128),
  [#138](https://github.com/ProjectHax/muxel/pull/138)).
- **The opt-in profiler times frames and git runs** — with `MUXEL_PROFILE` set,
  the profiler now breaks slow frames down by drawing phase and window region,
  and records every git command muxel runs, so a slow window or a busy poll can
  be traced. A profile archive that can't be deleted no longer stops the log.
  Thanks to [@railapex](https://github.com/railapex) ([#126](https://github.com/ProjectHax/muxel/pull/126),
  [#128](https://github.com/ProjectHax/muxel/pull/128)).

### Fixed
- **tmux no longer types `6c0;2501;1` into your panes** — with tmux 3.6 or newer,
  usually on a remote host, stray text like `6c0;2501;1` could appear at an
  agent's prompt, for instance when many panes reconnected at once after the
  machine woke. tmux asks the terminal a few questions when it attaches or
  resizes and gives up after five seconds; muxel held its answers behind one it
  replied to only when the window got to it, so they arrived late and tmux typed
  them in as if you had. muxel now answers at once.
- **Terminals start at their pane's size** — new, restored and hidden-tab
  terminals started at 80×24 or last session's size and resized when first
  drawn, so PowerShell, for one, drew your first command on top of its prompt.
  Terminals now start at the size their pane is laid out at, waiting at most a
  quarter of a second for it. Thanks to
  [@railapex](https://github.com/railapex) ([#139](https://github.com/ProjectHax/muxel/pull/139)).
- **Closing a shell with work in the background asks first, on Linux and
  macOS** — a shell sitting at its prompt with a job running behind it (`sleep 30
  &`), or one that had `exec`'d into another program, counted as idle, so closing
  it skipped the question and killed that work once Undo ran out. Those shells
  now ask. A shell that switched to another shell (`exec zsh` in `.bashrc`), a
  prompt's own helper processes, and a shell whose binary a package upgrade
  replaced still close without asking. Thanks to
  [@railapex](https://github.com/railapex) ([#134](https://github.com/ProjectHax/muxel/pull/134)).
- **An editor reloading from disk stays out of your way** — when an agent
  rewrote a file you had open, the reload moved keyboard focus into the editor,
  so what you were typing into a terminal went into the file. Focus now stays
  where it was, the scroll position is kept, a reload waits while you're
  composing text with an input method, and closing or popping out an editor
  treats text you're still composing as unsaved. Thanks to
  [@railapex](https://github.com/railapex) ([#131](https://github.com/ProjectHax/muxel/pull/131),
  [#135](https://github.com/ProjectHax/muxel/pull/135)).
- **Closing panes and cleaning up worktrees is safer** — choosing Commit, Merge,
  Discard or Keep for a worktree could end a busy agent at once; those answers
  now get the same confirmation and Undo countdown as any other close, and the
  worktree's files are removed only after its tmux session is confirmed gone. If
  muxel quits partway through closing a tmux pane, it finishes the close next
  time without touching a new session that has since taken the same name, and
  `ctl status`, `show`, `screen` and `wait` keep working on a pane that's being
  closed. Thanks to
  [@railapex](https://github.com/railapex) ([#116](https://github.com/ProjectHax/muxel/pull/116)).
- **`muxel ctl` input reaches the right tmux pane** — a tmux pane scrolled back in
  copy mode took a pasted prompt without submitting it while `ctl` reported
  success; that's now refused and your scroll position is left alone. A new
  agent also remembers its own tmux pane, so input still reaches it after panes
  are moved or split. Thanks to
  [@railapex](https://github.com/railapex) ([#115](https://github.com/ProjectHax/muxel/pull/115)).
- **`.gitignore` stays unmodified** — muxel added `.muxel/` to a project's
  `.gitignore` even when git already ignored it through `.git/info/exclude` or a
  global excludes file, leaving `.gitignore` modified after every agent launch.
  It now asks git first. Thanks to
  [@ithielnor](https://github.com/ithielnor) ([#122](https://github.com/ProjectHax/muxel/pull/122)).

## [0.3.5] — 2026-11-03

### Added
- **muxel chimes when an agent finishes or needs you** — an agent in a pane you
  weren't looking at finished its turn, or stopped on a question, in silence. Now
  it rings: a rising two-note chime when it finishes, and a brighter double knock
  when it's waiting on you. Only agents ring; a shell finishing a command never
  does. A pane that rang stays quiet for that alert until you've looked at it, or
  five minutes pass, so an agent going back and forth between working and done
  doesn't keep ringing, and alerts that land together play as one chime.
  Settings → Sounds turns each alert on or off, plays it, sets the volume, and
  lets you use your own sound (WAV, AIFF, MP3, OGG, FLAC or M4A, cut short after
  10 seconds); a file that can't be played falls back to the built-in chime. On
  Linux, the desktop notification for the same moment no longer plays a sound of
  its own on top.

### Fixed
- **Idle shells no longer flash working once a minute** — every local shell runs
  inside tmux, whose status bar shows a clock. When the minute turned, tmux
  redrew that bar in every pane, and every idle shell showed as working for two
  seconds. A redraw that only touches the top or bottom row of the screen no
  longer counts as activity. That also covers a seconds clock in your own tmux
  config, tmux on a remote host, and agents whose status muxel reads from their
  output.
- **muxel no longer starts git every second for every project** — keeping branch
  names current ran two git commands for every local project every second,
  whether anything had changed or the folder was a repository at all: eight
  processes a second with four projects open, nonstop, and on Windows each one
  also started a console host and an antivirus scan. muxel now runs git only when
  a project's branches actually change on disk, with a once-a-minute check for
  what it can't see. Worktree change counts refresh every 10 seconds, and at once
  after a git action from muxel, and the check for which agents are installed
  reruns only when a folder on your PATH or the preset list changes.
- **muxel's background git reads no longer get in an agent's way** — the reads
  behind branch names, change counts and the diff views could refresh a
  repository's index, taking its lock while an agent was staging or committing
  in the same repository, so the agent's own git command could fail on the lock.
  Those reads now never write the index, in local and remote projects and in the
  iOS app; what muxel does on your behalf, like commit and merge, locks as usual.
  A remote host with Git older than 2.15 behaves as before. Thanks to
  [@railapex](https://github.com/railapex) ([#120](https://github.com/ProjectHax/muxel/pull/120)).
- **A popped-out terminal follows theme changes** — changing the theme recolored
  only the terminals in the main window; a popped-out one kept its old colors,
  including the ones it reports to programs that ask. It now changes with the
  rest. Pop-out windows also no longer redraw for every unrelated change in muxel,
  like sidebar updates or activity in other panes — only when something they show
  changes. Thanks to
  [@railapex](https://github.com/railapex) ([#117](https://github.com/ProjectHax/muxel/pull/117)).

### Changed
- **Grok panes on Windows cost far less to watch** — to follow which conversation
  a Grok pane holds, muxel listed every process on the system on each check,
  around 30 ms a time on a typical machine. It now reuses that list for up to 30
  seconds while nothing about the session changes, and looks again at once when
  Grok's session record or the pane's process changes, so switching conversations
  is still noticed. Thanks to
  [@railapex](https://github.com/railapex) ([#119](https://github.com/ProjectHax/muxel/pull/119)).
- **The opt-in profiler keeps days of history** — with `MUXEL_PROFILE` set, each
  profiler log stopped at 2 MB with a single backup, so a busy session lost its
  history within half an hour and there was nothing to compare from one day to
  the next. Logs now roll over by size and at midnight into dated files, keeping
  14 days and up to 256 MiB per log by default (`MUXEL_PROFILE_KEEP_DAYS` and
  `MUXEL_PROFILE_MAX_BYTES` change that). Repeated idle lookups are counted
  instead of logged one by one, which cuts the UI log by about three quarters, and
  quiet terminal work is summed every 30 seconds; terminal records move from v8
  to v9, so anything that parses them needs updating. Panes no longer inherit the
  profiler's settings, so a muxel started inside a pane doesn't write into its
  parent's logs. Thanks to
  [@railapex](https://github.com/railapex) ([#118](https://github.com/ProjectHax/muxel/pull/118),
  [#121](https://github.com/ProjectHax/muxel/pull/121)).

## [0.3.4] — 2026-10-29

### Added
- **Closing a terminal can be undone** — closing a live terminal no longer kills
  it straight away. The tab goes, the program keeps running out of sight for 15
  seconds, and a chip in the title bar offers **Undo** (also Ctrl+Alt+Z), which
  brings back the same process in its old tab position with its draft, scrollback,
  and focus. An idle agent, or a shell at its prompt, just counts down; an agent
  that is working, waiting on you, or still starting asks first and says what it's
  doing, and a confirmed close still gets the Undo. Closing several tabs at once
  gives one countdown and one Undo, and if some are busy, one prompt lists them
  with **Close all** or **Close only the idle ones**. If an agent you closed
  without being asked starts working before the countdown ends, it isn't closed:
  the chip turns into **Close / Keep**. In a project whose layout is shared with
  another machine or the iOS app, a countdown that runs out finishes only once
  muxel has read the shared layout again, so a close that finishes after the
  laptop wakes doesn't overwrite changes made elsewhere while it slept; when that
  layout can't be read, it asks Close or Keep instead. Quitting or switching
  workspaces keeps a pane that is waiting on your decision, and it reopens next
  time. "Ask before closing terminals" is now **Ask before closing a busy
  terminal**, and the separate editor and git-diff confirmations are gone: an
  editor with unsaved changes always offers Save / Don't Save, and a clean
  editor or diff closes at once. Thanks to
  [@railapex](https://github.com/railapex) ([#114](https://github.com/ProjectHax/muxel/pull/114)).
- **Agents tell muxel their own status** — Claude Code and Codex, and Grok when
  set up for it, now report directly whether they're working, waiting on you, or
  finished, instead of muxel guessing from their titles and screen text, where a
  quoted prompt or an old spinner row could read as status. A prompt you can see
  on screen still shows the pane as waiting on you even if the agent says it's
  working, so a missed permission prompt still notifies. Shells, opencode, Amp,
  and panes kept in tmux keep the detection they had. Once Claude reports, its
  pane keeps its conversation name even though Claude drops the status mark from
  its title. On Windows, Claude reports only through a recent OpenConsole; under
  the built-in console it keeps the old detection, while Codex reports everywhere.
  Thanks to
  [@railapex](https://github.com/railapex) ([#110](https://github.com/ProjectHax/muxel/pull/110)).
- **New projects can start with shared memory and the accomplishment log** — both
  could only be turned on one project at a time from its sidebar menu.
  Settings → Projects now has a **New projects** group that turns either one on
  for every project you add from then on, local or remote. Existing projects keep
  their own choice, and both are off by default.
- **Opening a folder another machine works in brings back its panes** — opening a
  folder locally always started a fresh agent pane, even when another machine or
  the iOS app already had panes saved there with their agents still running in
  tmux on this computer; they only came back through Import. With tmux mode on,
  the new project now takes that saved layout and attaches to the running agents.

### Changed
- **The Grok Bot settings page is now Outside control** — the page sets up any
  agent or script that drives muxel through `muxel ctl`, but its name and text
  spoke only to Grok Bot. Its steps now speak of "the agent", with Grok Bot kept
  as the worked example, and errors that send you there name Settings → Outside
  control.

### Fixed
- **Outside tools can't type tmux commands into an agent pane** — for a pane kept
  in tmux, locally or on a remote host, `muxel ctl` typed into the tmux window
  rather than the agent, so keys like Ctrl+B C reached tmux itself: they opened a
  shell inside an agent pane, and later input landed in that shell without the
  shell permission ever being checked. Prompts and keys now go straight to the
  agent's own tmux pane, and stay with it after you split or open windows. If
  muxel can't find the agent's pane it refuses and types nothing. On a remote host
  this goes over muxel's background SSH connection; a host that only takes
  interactive logins refuses `ctl` input instead of having it typed through the
  window. A pane that is closing refuses it too. Thanks to
  [@railapex](https://github.com/railapex) ([#113](https://github.com/ProjectHax/muxel/pull/113)).
- **`muxel ctl send` doesn't paste into an agent that just got busy** — `send`
  checked the pane when the request arrived, then waited before pasting, and an
  agent that started working in between got the prompt anyway; a second sender
  could also mistake a turn still awaiting its reply for idle. The pane is now
  checked again right before the paste, and a turn awaiting its reply counts as
  busy. Every failure after the paste says the text was pasted, so a script knows
  not to send it twice. `send`, `answer`, and `keys` refuse the calling agent's
  own pane unless `--force`, `muxel ctl help COMMAND` explains a command, and a
  `-h` after a command is refused rather than typed into the agent. Thanks to
  [@railapex](https://github.com/railapex) ([#107](https://github.com/ProjectHax/muxel/pull/107)).
- **A pane another machine just opened no longer vanishes when this one wakes** —
  while a laptop slept, another machine closed a pane and opened a new agent. On
  waking, the laptop saw its own copy of the ended session exit, closed that pane
  too, and stamped the close as the newest change, so its stale layout was pushed
  over the shared one and the new pane disappeared everywhere while its agent
  kept running. That close now counts as older than anything another machine did
  meanwhile, and a push no longer drops panes another machine opened: it takes
  them in first, attached to their running agents.
- **Reconnecting no longer opens a second pane on a running agent** — after a
  restart moved a pane's tmux session, another machine reconnecting could adopt
  the same running agent into a second pane, and closing either pane killed the
  agent. Every pane on a host now counts as owning its session, and closing a pane
  leaves the agent running while another pane still shows it; the iOS app does
  the same.
- **A machine coming back takes the newer shared layout** — a machine that had
  changed nothing could reconnect with its old copy, keep it, and push it over
  the host's, pointing panes back at tmux servers and conversations they had
  moved on from, which the next restart then resumed. A machine with no changes
  of its own since it last synced now takes the host's layout.
- **A pane whose folder is missing creates it** — a pane whose folder didn't exist
  on its host, because it was deleted or the layout came from another machine,
  started its program somewhere else, usually your home folder. muxel now creates
  the folder first, and a local one that can't be created stops the launch with
  the reason instead.
- **Text typed into Claude's prompt no longer sets the pane's status** — a draft
  or paste containing "Do you want to proceed?" read as a live permission prompt
  and turned the pane blocked. Claude's input box is now left out of status
  reading, while real permission prompts and Claude's working indicator still
  count. Grok's question card now shows the pane as waiting on you. Thanks to
  [@railapex](https://github.com/railapex) ([#111](https://github.com/ProjectHax/muxel/pull/111)).
- **Restoring Claude panes no longer stalls the window** — when a Claude pane's
  conversation wasn't under its folder, after `/cd`, a worktree move, or a
  `/resume` into another project, muxel searched every Claude project on the
  thread that draws the window, once per pane. Each pane now remembers where its
  conversation is, and any search runs in the background. Thanks to
  [@railapex](https://github.com/railapex) ([#108](https://github.com/ProjectHax/muxel/pull/108)).
- **`muxel ctl new --prompt` gives tmux panes their first task** — a pane opened
  this way under tmux started without its task, and a refused or failed launch
  left the caller waiting; the task now arrives, and a launch that can't happen
  answers the caller. Thanks to
  [@railapex](https://github.com/railapex) ([#109](https://github.com/ProjectHax/muxel/pull/109)).
- **`muxel ctl send` submits long Codex prompts that wrap at a hyphen** — on
  Windows, when Codex wrapped a prompt right after a hyphen, `send` couldn't
  recognise it and never pressed Enter again, so the whole prompt sat in Codex's
  composer. That retry now fires. Thanks to
  [@railapex](https://github.com/railapex) ([#112](https://github.com/ProjectHax/muxel/pull/112)).

## [0.3.3] — 2026-10-26

### Added
- **Other tools can open panes in muxel** — `muxel ctl new PROJECT` lets a script
  or another agent open a tab or split in a project, from one of your presets or
  from a command it spells out, with its own folder, tab name, and, for presets
  set up for them, model and effort. `--prompt` gives the new agent its first task:
  muxel waits until the agent is ready to take it, types it once, and reports
  whether the agent actually accepted it instead of assuming so. It is off by
  default: turn on **Outside terminal creation** in Settings → Grok Bot, next to
  the existing outside-control setting. **Ask** shows a card for each request with
  who says they're asking, what it will run, where, and the whole task, and waits
  up to two minutes for you to click Allow once or Deny. **Allow** opens your
  agent presets (Claude, Codex, Grok, opencode, Amp, and the other built-in agents)
  without a click; shells, other programs, and spelled-out commands still ask
  every time, and also need "Also allow typing into shell panes". New panes open
  in the background so they don't take your keystrokes, unless the caller asks
  for focus and you approved it with a click. A pane opened from a spelled-out
  command comes back stopped after a restart, with a **Run again** button, and
  its task is never typed twice. Thanks to
  [@railapex](https://github.com/railapex) ([#96](https://github.com/ProjectHax/muxel/pull/96)).
- **Muse Code panes resume their own conversation** — restarting a Muse Code pane
  started a new conversation, and you had to find the old one with `/resume`
  yourself. Each Muse pane on this computer now remembers the conversation it was
  in and picks it back up after a restart, even with several in one folder. The
  status dot follows Muse working and finishing, a permission prompt shows the
  pane as blocked, and file links, shared memory, and your custom instructions
  reach Muse when the session starts, without sending it a turn. A Muse preset
  you saved with startup instructions turned off can opt in by choosing **At
  session start**. Thanks to
  [@railapex](https://github.com/railapex) ([#84](https://github.com/ProjectHax/muxel/pull/84)).

### Changed
- **Better built-in Review and Security Review prompts** — both runners now tell
  the agent not to edit anything on its own (they start in auto mode, so an agent
  could otherwise start "fixing" things), and they look past `git diff`: staged
  changes and new files count, and in a clean worktree they review the branch's
  commits instead of reporting nothing. Findings come back verified, worst first,
  each with file:line, a concrete failure or attack scenario, and a fix, and the
  agent says so plainly when there's nothing to report. Security Review lays its
  findings out as a table ranked by priority, each with a recommendation (fix now,
  fix later, or accept the risk), then suggests which to fix and asks you; it fixes
  only the ones you pick. Run-time details you type take priority over the
  defaults. If you never edited these prompts, upgrading replaces them; an edited
  prompt keeps your text.
- **Outside tools need the shell permission to type into anything but an agent** —
  with "Also allow typing into shell panes" off, `muxel ctl` could still type into
  a preset that runs `ssh`, `wsl.exe`, `python`, `node`, or anything else that
  isn't a plain shell, and into the shell a pane falls back to when its agent
  fails to start. Typing into those now needs that setting too; a pane whose
  agent starts again normally goes back to the agent rules. If you run an agent
  that isn't one of muxel's built-in presets, outside tools now need the setting
  to type into it as well. Thanks to
  [@railapex](https://github.com/railapex) ([#100](https://github.com/ProjectHax/muxel/pull/100)).

### Fixed
- **`muxel ctl send` tells you whether the agent took the prompt** — `send`
  reported success as soon as it pressed Enter, even when the prompt never went
  in: Codex on Windows sometimes takes that Enter as a new line in its composer,
  and the prompt sat there until someone pressed Enter by hand. For Codex, Claude,
  and Grok, `send` now watches for about ten seconds for the agent to show it
  accepted the prompt, and its reply says whether it did, or that it couldn't tell.
  Once Enter is in, the reply is never an error, so a script isn't led to paste
  the same prompt twice. When muxel can see that Codex on Windows turned the Enter
  into a blank line, it presses Enter once more; it never pastes the text again.
  Thanks to
  [@railapex](https://github.com/railapex) ([#106](https://github.com/ProjectHax/muxel/pull/106)).
- **Switching conversations no longer finishes the old one or closes your pane** —
  after a `/resume` in a running agent, output from around the switch could mark a
  turn done or notify you for the conversation you had just left. Status now holds
  until the new conversation shows its own state, and in the meantime `muxel ctl`
  treats the pane as busy. A scheduled loop whose pane switched conversations,
  including a fresh Claude pane's first `/resume`, now lets go of that pane instead
  of closing it under you when the loop is set to exit. Thanks to
  [@railapex](https://github.com/railapex) ([#94](https://github.com/ProjectHax/muxel/pull/94), [#99](https://github.com/ProjectHax/muxel/pull/99)).
- **Restoring Codex panes no longer stalls the window** — a restored Codex pane
  muxel hadn't learned a conversation for searched Codex's history on the thread
  that draws the window, which could freeze muxel with a large history. Those
  panes now start fresh, and panes with a known conversation resume exactly that
  one. Local Codex panes under tmux, where Codex's title never reached muxel, now
  learn their conversation too. Thanks to
  [@railapex](https://github.com/railapex) ([#91](https://github.com/ProjectHax/muxel/pull/91)).
- **A Codex pane doesn't resume the wrong conversation** — when the newest Codex
  conversation file for a folder couldn't be read, muxel picked an older one, and
  the pane resumed a conversation you weren't in. It now starts fresh instead.
  Thanks to
  [@railapex](https://github.com/railapex) ([#102](https://github.com/ProjectHax/muxel/pull/102)).
- **Panes move to muxel's own tmux server without a second agent** — a session an
  earlier muxel left on your default tmux server now moves to muxel's own server
  on its next start, but only once muxel has confirmed the old one is gone and
  nothing of the same name is already running there. If something is, the pane
  stops and says so rather than starting a second copy of the agent. A restart
  that can't save which server owns its session now stops with an error instead of
  quietly reattaching the old agent, and a restart no longer finishes against a
  session another muxel sharing the project just moved, where pressing Restart
  again could kill it. A layout shared with a newer muxel or the iOS app is no
  longer thrown away when it names a tmux server this version doesn't know.
  Thanks to
  [@railapex](https://github.com/railapex) ([#95](https://github.com/ProjectHax/muxel/pull/95), [#101](https://github.com/ProjectHax/muxel/pull/101)).
- **Remote panes reconnect instead of starting over every second** — once a remote
  tmux pane's connection had been dropping long enough, muxel started a fresh
  reconnect attempt every second, and each one threw away the lookup the last had
  started, so a slow host never got reconnected and was asked the same question
  every second. An attempt in progress now keeps its place, and one stuck for more
  than a minute gives way to a new one. Thanks to
  [@railapex](https://github.com/railapex) ([#103](https://github.com/ProjectHax/muxel/pull/103)).
- **Panes no longer inherit the environment of whatever restarted muxel's tmux
  server** — tmux points every pane at its own server, so an agent in a muxel pane
  that ran `tmux kill-server` and then `tmux new-session` stopped every session, then
  started muxel's server again with the agent's own environment. Every pane muxel
  reopened there inherited that environment: a different home directory, so shells
  came up without your configuration, along with settings like `GIT_EDITOR=true` and
  the agent's own variables. muxel now marks the tmux server it starts. When it finds
  one it didn't start, it gives that server muxel's environment before opening a pane
  there, and notes what it removed in the event log (local panes, tmux 3.1 or newer).
  A bare `tmux` command run inside one of muxel's panes does still reach muxel's
  server.
- **A closed pane lets go right away on macOS** — on macOS, a closed pane could keep
  its process and terminal until some unrelated program muxel had started around
  the same time, such as git, ssh, or another pane's shell, exited. Closing a pane
  now lets it go promptly every time.

## [0.3.2] — 2026-10-20

### Added
- **A log of what your agents got done** — turn it on for a project (its right-click
  menu, or Settings → Projects) and every agent you start there records each feature
  it adds, bug it fixes, or refactor, performance, docs, or test improvement it
  finishes, as one line in `.muxel/ACCOMPLISHMENTS.md`. Agents add to the log without
  ever reading it, so it costs them almost nothing, and an agent can correct an entry
  later — when a fix turns out to be partial, say — and muxel replaces the original,
  which keeps its date and shows when it was updated. muxel dates each line, drops
  repeats, and keeps 14 days of history by default (anywhere from 1 to 90 in
  Settings → Projects), pruning older entries on its own. A check button on the
  project row opens the log by day, with search and a box to add your own; an
  overview shows every project's log together, in the main window or popped out
  into a window of its own. It works for projects on SSH hosts too.
- **A hotbar for full views** — a bar along the bottom of the window opens the agent
  dashboard, the active project's git changes, its shared memory, its files, or every
  project's accomplishments in place of your panes, filling everything beside the
  project sidebar. The button for what's open is drawn filled, the bar says what
  you're looking at, and clicking the button again takes you back to your panes.
  Switching projects in the sidebar switches the changes, memory, and files views
  along with it.
- **Run a second muxel with settings of its own** — `muxel --user-data-dir DIR` keeps
  that muxel's settings, workspaces, saved passwords, and tmux sessions in DIR, apart
  from your usual setup, on Windows as well as macOS and Linux: a way to try a build
  or a configuration without touching your real one. `muxel ctl` typed in one of its
  panes reaches that muxel; from outside, pass the same flag before `ctl`. Files in
  your projects and your agents' own logins stay where they are. Its local tmux panes
  need tmux 3.2 or newer. Thanks to
  [@railapex](https://github.com/railapex) ([#93](https://github.com/ProjectHax/muxel/pull/93)).
- **Scripts can tell why `muxel ctl` refused** — refusals now carry a stable code
  beside the English message, so a script can tell a busy agent from an exited one or
  an unreachable host without matching text. `panes`, `status`, and a successful
  `send` also report an id for the pane's current run, which changes whenever muxel
  starts a new process for it, and `send --launch-id` refuses to type into a pane that
  has restarted since you looked, even with `--force`. Thanks to
  [@railapex](https://github.com/railapex) ([#83](https://github.com/ProjectHax/muxel/pull/83)).

### Fixed
- **Shared memory keeps its dates and prunes itself** — muxel only tidied a project's
  memory when you opened its memory panel. Entries agents added stayed undated until
  then, so the file grew without limit, old entries were never removed, and the next
  time you opened the panel every entry added since got that day's date. The 40-entry
  limit then broke the tie by title, deleting everything past the first 40
  alphabetically. Memory is now maintained in the background: a new entry is dated
  within about a minute of an agent writing it (within about ten minutes of an agent's
  turn ending, on an SSH host), entries are listed newest first, unpinned ones are
  removed 30 days after they were added, and a safety limit of 200 removes the oldest
  first. Pinning, deleting, or adding an entry in the panel no longer erases entries
  an agent wrote while it was open, and a memory file that can't be read is reported
  instead of being treated as empty and saved over. On the first run, entries muxel
  had already dated more than 30 days ago are removed, as that rule always intended;
  pinned entries are kept.
- **One title bar on Linux** — on X11, and on Wayland desktops that draw their own
  window frames such as KDE Plasma, muxel's windows showed a second title bar above
  muxel's own. muxel now draws its title bar, window controls, and resize border
  itself on every Linux desktop.
- **Your agents survive another program crashing tmux** — on some systems, such as
  RHEL 10 with tmux 3.3a, another tool reading a pane's contents could crash the tmux
  server muxel's sessions lived on, taking every agent with it. muxel now keeps its
  sessions on a tmux server of its own, and still reattaches sessions an earlier
  version left on the default one. `muxel --version` and `--help` also answer without
  starting the app.
- **Same-named tmux sessions stay apart** — a session on muxel's tmux server and one
  of the same name on your own tmux were treated as one, so closing or restarting the
  pane killed both. muxel now remembers which server each pane's session is on and
  only touches that one, through restarts, closes, and quitting, and the iOS app does
  the same. Thanks to
  [@railapex](https://github.com/railapex) ([#92](https://github.com/ProjectHax/muxel/pull/92)).
- **`muxel ctl send` no longer submits what you were typing** — `send` pastes its
  prompt and presses Enter a moment later, and anything typed into the pane in between
  went out with it. muxel now holds back Enter if the pane got any input in that
  moment, leaves the text for you to look at, and reports `input_changed`.
  Thanks to
  [@railapex](https://github.com/railapex) ([#79](https://github.com/ProjectHax/muxel/pull/79)).
- **`muxel ctl` reaches popped-out panes** — a pane popped out into its own window was
  listed by `ctl panes` but reported as not running, and `wait` could time out after
  its agent had already finished or asked a question. Popped-out panes now answer like
  docked ones. Thanks to
  [@railapex](https://github.com/railapex) ([#81](https://github.com/ProjectHax/muxel/pull/81)).
- **A busy pane can't eat memory or stall closing** — a pane printing faster than the
  window could draw kept everything it printed in memory, and closing it could hang on
  output nobody would read. Each pane now holds a bounded amount, closing a pane always
  lets it go, and on macOS a closing pane stops waiting on its output promptly.
  Thanks to
  [@railapex](https://github.com/railapex) ([#88](https://github.com/ProjectHax/muxel/pull/88)).
- **Popped-out panes keep their loops and restarts straight** — popping out a
  scheduled loop's pane made muxel lose track of it, so its cleanup was skipped and
  the next run could overlap it; restarting a popped-out pane left the old process
  running beside the new one; and switching workspaces with a popped-out pane or
  project window open could crash muxel. All three now behave as they do for docked
  panes. Thanks to
  [@railapex](https://github.com/railapex) ([#90](https://github.com/ProjectHax/muxel/pull/90)).
- **A renamed Codex pane still resumes its conversation** — renaming a Codex
  conversation changed the name muxel used to find it again, so a renamed pane could
  lose its way back after a restart. muxel now follows the conversation's id, which a
  rename doesn't touch. Thanks to
  [@railapex](https://github.com/railapex) ([#78](https://github.com/ProjectHax/muxel/pull/78)).
- **Typing stays responsive while muxel looks for agent conversations** — muxel
  searched for a Codex pane's conversation files on the same thread that handles your
  typing and drawing, so one pane still waiting for its conversation could stall the
  whole window for a tenth of a second at a time, again and again. These lookups now
  run in the background. Thanks to
  [@railapex](https://github.com/railapex) ([#82](https://github.com/ProjectHax/muxel/pull/82)).
- **Pasted and dropped file paths are quoted for the pane's shell** — on Windows,
  pasting or dropping a file into a PowerShell pane used quoting that PowerShell still
  expanded, so some names didn't arrive as written. Paths are now quoted for the shell
  the pane runs — PowerShell, Cmd, Git Bash, or another POSIX shell — and a name that
  shell can't represent is refused with a notice instead of being pasted partway.
  Thanks to
  [@railapex](https://github.com/railapex) ([#80](https://github.com/ProjectHax/muxel/pull/80)).
- **Curly apostrophes stay literal on Windows hosts** — a path or text containing a
  curly apostrophe (’) could break the PowerShell command muxel ran on a remote
  Windows host, and Windows' built-in voice choked on it too. Both now keep it as
  written. Thanks to
  [@railapex](https://github.com/railapex) ([#77](https://github.com/ProjectHax/muxel/pull/77)).
- **Option-, Ctrl-, and Cmd-Backspace delete a word or a line** — all three deleted a
  single character. Option+Backspace (Alt on Windows and Linux) and Ctrl+Backspace
  now delete the previous word, and Cmd+Backspace the whole line, as they do in
  iTerm2 and Warp. Thanks to
  [@freddysae0](https://github.com/freddysae0) ([#86](https://github.com/ProjectHax/muxel/pull/86)).

## [0.3.1] — 2026-10-15

### Added
- **Paste screenshots and files into an agent on another machine** — pasting an
  image into a remote pane did nothing. muxel hands an image paste to the agent,
  which reads the clipboard itself, and over SSH that is the host's clipboard,
  which never has your screenshot. Files copied in Finder or dropped on the pane
  fared no better, because their paths name files on your computer. In a remote
  pane, muxel now copies a pasted image, or the files you paste or drop, to the host
  first and pastes their path there instead, so Claude Code attaches a pasted
  screenshot just as it does locally. They go to a folder on the host that only you
  can read, and are cleared after a week. An image Claude won't take, such as the
  TIFF that copying from Preview gives, is sent as a PNG. Folders and files over
  25 MB aren't copied, and the notification feed says which. Pasting text is
  unchanged.
- **A Muse Code preset** — Meta's Muse Code joins the built-in agents. It launches
  the `muse` you have installed, with Muse's own default model and reasoning effort
  unless you set them in the preset, and muxel types nothing into it on startup.
  Muse's own resume works as usual, but muxel doesn't yet pick a Muse conversation
  back up when the pane restarts. The upgrade adds the preset without bringing back
  built-in presets you had deleted, which earlier upgrades did. Thanks to
  [@railapex](https://github.com/railapex)
  ([#76](https://github.com/ProjectHax/muxel/pull/76)).
- **An agent can tell which pane it is in** — a program in a muxel pane on this
  computer now gets `MUXEL_INSTANCE_ID` set to its pane's id, so an agent or script
  can check its own status or read its own screen with `muxel ctl` instead of
  guessing which pane is its own by name. A pane kept in tmux gets it from tmux 3.2
  on. Before, only some local Claude panes had it, and a new tmux pane could inherit
  another pane's id from the tmux server — the id muxel uses to match a Claude
  conversation to its pane, so a conversation could be recorded against the wrong
  one. Remote panes are kept from picking one up at all. Thanks to
  [@railapex](https://github.com/railapex)
  ([#72](https://github.com/ProjectHax/muxel/pull/72)).

### Fixed
- **A remote pane you close stays closed** — closing a remote pane sometimes
  brought it straight back a few seconds later, agent and all. muxel re-reads the
  layout it shares on the host every few seconds, and a read that started just
  before your close was saved there, but finished after, still listed the pane.
  muxel took that stale copy for a change made on another machine and put the pane
  back. Reconnecting could do the same from a list of the host's sessions fetched a
  moment before the agent was stopped. A re-read that started before muxel's own
  save is now thrown away, and a pane you close isn't brought back for as long as
  muxel stays open. A slow connection made this far more likely, which is the next
  fix.
- **No more "Session open refused by peer" with many remote agents** — muxel shared
  one SSH connection per host between all of that host's panes and its own
  background work (git, layout sync), and SSH servers allow ten sessions on one
  connection by default. With eight or nine agents on a host, background work
  overlapping a pane opening went over the limit: the pane printed "Session open
  refused by peer" and had to open a slower connection of its own. Panes now share
  connections at most eight to each, muxel's background work has a connection of
  its own, and connecting brings up every connection a project's panes are about to
  use before they start. Background checks also wait for the previous one to
  finish, so a slow host no longer piles them up.
- **muxel stays responsive on macOS however many notifications you leave unread** —
  on macOS the window stopped responding after a few hours with several agents
  running, while the agents carried on in the background. Every desktop
  notification left behind a check that ran twice a second on the thread that draws
  the window, for as long as the notification stayed in Notification Center, and
  they added up. Notifications are now sent without waiting on them. Clicking one
  still brings muxel to the front, but no longer switches to the agent's pane.
  Thanks to [@freddysae0](https://github.com/freddysae0)
  ([#74](https://github.com/ProjectHax/muxel/pull/74)), who tracked it down in
  [#73](https://github.com/ProjectHax/muxel/issues/73).
- **Markdown with images and line breaks no longer crashes muxel** — showing a
  rendered Markdown file with a line break before an inline image in the same
  paragraph, including a linked HTML image, closed muxel. These now render. The
  interface library update that fixes it brings a handful of other upstream
  interface fixes with it. Thanks to [@railapex](https://github.com/railapex)
  ([#75](https://github.com/ProjectHax/muxel/pull/75)).
- **A remote pane alone in its tmux session follows its own size** — over SSH,
  Claude's prompt could show cut-off text and odd line wrapping. A newly attached
  remote pane stayed at the size its session was created at, often 80 columns,
  until you typed, whenever any other tmux client was attached on that host — this
  computer's own other panes included. A remote pane now only stays out of the
  window size when someone else is attached to the same session, which is the case
  that rule is there for.
- **Restoring a project never starts a pane twice, and on Windows starts agents in
  pairs** — clicking a project again while its agents were starting could launch
  the same pane a second time; a pane that is already starting is now left to
  finish. On Windows, opening a project started its agents four at a time, all
  loading at once. They now start in pairs, each pair waiting until the last has
  drawn and gone quiet, or five seconds have passed. Thanks to
  [@railapex](https://github.com/railapex)
  ([#71](https://github.com/ProjectHax/muxel/pull/71)).
- **Windows: a pane notices when its program exits** — a program could exit while
  its pane went on showing it as running and refused typing and resizing. muxel now
  watches the program itself rather than waiting for its output to close, and still
  shows everything it printed before it ended. Thanks to
  [@railapex](https://github.com/railapex)
  ([#69](https://github.com/ProjectHax/muxel/pull/69)).
- **Windows: `muxel ctl` only talks to a muxel that is running, and prints its
  replies** — after muxel had been killed, `muxel ctl` could still find its old
  address and send your command, and its access token, to whatever program had
  taken that port since. It now checks that muxel is actually running first. Run
  from a command prompt, the release build now prints its replies there as well,
  where before nothing appeared; they can show up just after the prompt returns.
  Thanks to [@railapex](https://github.com/railapex)
  ([#70](https://github.com/ProjectHax/muxel/pull/70)).

### iOS companion app (distributed via TestFlight / App Store, not in these downloads)
- An agent started from the phone no longer picks up another pane's id. On a host
  whose tmux server was first started inside a muxel pane, it inherited that pane's
  id, as desktop's remote panes did before this release; the phone now clears it
  before starting a session, the same way.

## [0.3.0] — 2026-10-10

### Added
- **Team libraries share snippets, run tasks and loops from a git repository** — a
  team that wanted the same snippets, review prompts or scheduled checks had to copy
  them into everyone's settings by hand and keep every copy in step. Settings →
  Libraries now takes a git repository's URL, and optionally a branch. It clones the
  repository with the git access you already have, then pulls it when muxel starts
  and every five minutes after that; **Pull now** fetches on demand. The repository
  holds a single `muxel-library.toml` listing its snippets, runners and loops, and
  each library's items appear in their own section of the Snippets, Run task and
  Loops drop-downs, after your own. Library items are read-only in muxel, so you
  change them in the repository, but **Make a local copy** turns any one of them
  into a private item you can edit. A mistake in the file skips only the item it is
  in: the library's details in Settings list each skipped item and why, and
  everything else still loads. **Re-sync from repository** puts a library back to
  exactly what the repository holds, asking first only when that would throw away
  local changes, and saying how many. Thanks to
  [@freddysae0](https://github.com/freddysae0)
  ([#68](https://github.com/ProjectHax/muxel/pull/68)).
- **Nothing from a team library runs until you have read it** — a library is
  someone else's text arriving on your machine, and a loop runs unattended, so
  shared loops arrive switched off. Turning one on shows everything it will do and
  asks which project it runs in, plus which of your agents to use when the library
  doesn't name one. Any later change to the loop other than its name switches it
  off again until you have looked. A shared runner shows its full prompt and asks
  before its first run, and again each time the library changes it. Invisible and
  control characters are stripped from everything a library provides, so what you
  are shown is what gets typed, and a library can't make muxel open any file outside
  its own copy of the repository.

### Fixed
- **A loop always runs the agent it was set up with** — a loop saved with the agent
  "Current" didn't keep an agent of its own: each time it fired, it ran whatever was
  selected in the toolbar at that moment. Loops fire unattended, so that could be a
  different agent from the one you set it up with, and if a shell happened to be
  selected, the prompt was typed into it and each line ran as a command. A loop
  whose agent preset had been deleted quietly fell back the same way. A new loop now
  starts on the toolbar's agent and the loop editor no longer offers "Current", so
  every loop names a real agent. A loop saved as "Current" before this, or whose
  agent was deleted, is switched off with a note in the feed when it is next due
  instead of firing, and its editor opens on the toolbar's agent so a single save
  puts it right. Run tasks, which you start by hand, can still use "Current", but
  one whose agent was deleted now says so rather than running a different one.
  Thanks to [@freddysae0](https://github.com/freddysae0) for reporting it
  ([#67](https://github.com/ProjectHax/muxel/issues/67)).
- **Long Run task, Snippets and Loops lists no longer run off the window** — these
  drop-downs grew with their lists, so a long one could reach past the bottom of a
  short window, leaving its last items out of reach. They now stop at 60% of the
  window's height and scroll, with the title, and the Loops drop-down's "New loop…",
  staying in place, and each one opens scrolled to the top. The list of sections in
  Settings scrolls too when the window is too short to show them all.

### Changed
- **Settings are saved in a single step** — muxel used to rewrite its settings file
  in place, so a crash or power cut in the middle of a save could leave the file cut
  short, and muxel would then start on default settings. It now writes the new
  settings beside the old ones and swaps them in at once, so the file always holds
  either the old version or the new one, never part of each. A settings file that is
  a symlink is written through to the file it points to, and keeps its permissions.

## [0.2.9] — 2026-10-08

### Added
- **Auto-continue types the message you choose** — a pane's **Auto** toggle always
  typed `continue` when an agent stalled with work still to do. The message is now
  yours: Settings → Behavior → Auto-continue message sets it for every pane, and
  right-clicking a pane's **Auto** button gives that one pane its own, in a popup
  pre-filled with what it types now. A pane's message stays with it across restarts
  until the pane is closed, and leaving it blank goes back to the default. It is
  kept to one line, since Enter follows it, and the button's tooltip shows exactly
  what it will type. While a pane is on with a message of its own, its button reads
  **Auto\***, so a custom message is hard to forget.

### Fixed
- **Waking a laptop no longer floods the feed with reconnect messages** — a laptop
  that slept with many remote panes open had every pane's connection drop at once,
  and each one posted its own "connection lost — reconnecting…" and then its own
  "reconnected": two lines per running agent, pushing everything else out of the
  feed. A host's panes now share a single entry that counts them back as they
  reattach and reads "reconnected" once the last one is back. It is updated in place
  rather than added again, so the feed keeps one line per host, and a pane that
  drops a minute after the others joins the same outage instead of starting a new
  one. Dismiss it and it stays dismissed until the next outage.
- **Every language is fully translated again** — the translations had fallen well
  behind the interface: about 350 strings, including the newest reconnect messages,
  showed in English in all 24 of muxel's languages, and seven more could never be
  translated because the tool that gathers them misread their quotation marks and
  line breaks. All of them are translated now, and every release checks that each
  language is complete before it is built, so they can't fall behind again.

## [0.2.8] — 2026-10-06

### Fixed
- **A laptop reconnecting no longer resizes a session you're using on another
  computer** — attaching to a tmux session gives the window the attaching
  computer's size, so every time a remote pane reconnected, the session snapped to
  that machine's pane. The lid-shut hold in 0.2.6 only covered a laptop asleep in a
  bag: one left open on a desk, with its display asleep or simply unattended, still
  yanked the window size out from under you whenever its Wi-Fi blipped, and the agent
  inside redrew at the wrong size. A remote pane now reconnects without taking the
  window size while another computer is attached, and takes part again the moment
  you type, paste, click or scroll in a terminal on that machine — from then on the
  window follows whoever used it last. A pane alone in its session sizes it as
  before. This needs tmux 3.2 or newer on the host; older tmux reconnects the old
  way.
- **Text copied from an agent on macOS keeps its accents and symbols** — copying
  non-ASCII text out of an agent in a tmux pane put garbage on the clipboard:
  `aprobación` came back as `aprobaci√≥n`. The tmux server muxel starts inherited
  the app's environment, which on macOS has no locale, so every agent inside ran
  without one and the system clipboard read their UTF-8 as an old Mac encoding. The
  server now starts with a UTF-8 locale when none is set. A tmux server that is
  already running keeps its old environment until it next starts, after a reboot
  for instance. Thanks to [@freddysae0](https://github.com/freddysae0)
  ([#65](https://github.com/ProjectHax/muxel/pull/65)).
- **Runners on Grok type their task in seconds, not after half a minute** — a
  runner waits for the agent's screen to settle before it switches modes and types
  its prompt, but Grok's welcome screen animates its logo for as long as it is
  shown, so it never settled and the runner sat out its full 30-second limit first —
  long enough to look like it never typed at all. Grok now waits a fixed three
  seconds after it first draws, the way opencode already does; its prompt is ready
  well before then. Existing Grok presets pick up the delay once, unless you've set
  your own.

## [0.2.7] — 2026-10-05

### Added
- **The muxel menu on macOS has Quit and the usual Hide items** — the "muxel" menu
  in the menu bar was empty, so there was no way to quit from it, and none of the
  items every Mac app carries were there either. It now has Services, Hide muxel
  (Cmd+H), Hide Others (Option+Cmd+H), Show All and Quit muxel (Cmd+Q). Quitting
  from the menu asks the same confirmation as Cmd+Q, and now brings the main window
  forward to ask it — a Quit from the menu bar, or Cmd+Q from a popped-out window,
  could otherwise put the question in a main window that was minimized to the tray
  or buried behind others, where nobody could see it.

### Fixed
- **A browser pane whose page can't load no longer crashes muxel on macOS** — a
  browser pane pointed at an address that couldn't be reached (a typo in the host,
  a site that no longer exists, or simply being offline) crashed muxel a few
  seconds after it started. The pane is reopened on every launch, so muxel then
  crashed every time it was opened, until the saved workspace was edited by hand.
  A page that fails to load now just leaves the pane where it is, and muxel carries
  on. Thanks to [@freddysae0](https://github.com/freddysae0)
  ([#63](https://github.com/ProjectHax/muxel/pull/63)).
- **Remote agents' prompts no longer fill up with "0;2501;1c"** — every time a
  remote pane reattached, tmux on the host asked muxel's terminal to identify
  itself, and muxel only answered once it got round to drawing that pane: late for
  a pane in the background, and later still whenever the window was busy. tmux
  stops waiting after about five seconds and hands a late answer to the agent as if
  it had been typed, so a stray `0;2501;1c` landed in the prompt — and since the
  session outlives reconnects, another copy piled up with every late reattach.
  muxel now answers these questions the moment they arrive, whether or not the pane
  is on screen. Programs that ask the terminal several questions in a row still get
  their answers in the order they asked.
- **A new project's first agent starts in tmux** — with tmux turned on, opening a
  folder as a new project launched its first pane outside tmux, so that one agent
  stopped when muxel quit and couldn't be attached to from another machine. It only
  moved into tmux the next time muxel started. The first pane now starts in its own
  tmux session, like every pane after it.

## [0.2.6] — 2026-09-28

### Fixed
- **A laptop waking with its lid shut no longer resizes a remote session under
  whoever is using it** — a closed laptop still wakes in the background for power
  and network housekeeping, and muxel keeps working through those wakes. A remote
  pane whose connection had dropped during sleep was reattached there and then, and
  attaching resizes the tmux window on the host — so a session someone was using
  from another machine jumped size, with nobody at the laptop at all. A remote
  reattach now waits while the lid is shut and no external display is in use, on
  macOS, Linux and Windows alike. The drop is still noticed, so the pane reads
  "reconnecting…" rather than looking dead, and the first moment the lid opens it
  reattaches immediately rather than serving out a backoff. A laptop closed with an
  external display attached does not sleep, so it reconnects exactly as before, and
  local panes are untouched.
- **The cursor stops flickering while an agent is working** — an agent hides its
  cursor to redraw and shows it again immediately afterwards, and muxel draws
  whatever has arrived so far. When that pair landed in separate reads, the frame
  drawn between them had no cursor, so the cursor appeared to blink at random —
  only ever while output was flowing, and more often through tmux or on a machine
  busy enough to split the reads. A frame that has just hidden the cursor now waits
  a moment for the show that follows, so the cursorless frame is never drawn.
  Nothing is guessed at: a program that really did mean to hide its cursor sends no
  show, and the waiting frame hides it, only that much later.

## [0.2.5] — 2026-09-27

### Added
- **Take over an agent you started outside muxel** — a project's right-click menu has
  **Import…**, which looks for agents running, or last run, outside muxel and lists
  what that project can take over. A tmux session is the best case: muxel attaches a
  pane to it, the agent keeps running exactly as it was, and the pane survives a
  restart — that works whatever is inside, including agents that cannot resume a
  conversation at all. An agent running outside tmux cannot have its terminal taken
  over, so muxel offers to resume its conversation in a new pane instead and says so
  in the row, because the one you started keeps running on it too. A past
  conversation with nothing on it simply reopens where it left off. Each row says
  what that agent was working on, which is what tells two sessions in the same folder
  apart, and anything a pane already holds is left out, so importing can never put
  two panes on one agent. Sessions elsewhere on the machine are listed as well,
  tagged as outside the project, so you can pull one in on purpose. Remote projects
  are searched over the connection they already have.
- **muxel installs on NixOS** — `nix run github:ProjectHax/muxel` runs it,
  `nix profile install` keeps it, and a NixOS or home-manager configuration can pull
  it in through the flake's overlay. There is a development shell too, which is what
  lets a checkout build there at all: nothing on NixOS puts the Wayland, Vulkan,
  fontconfig and WebKit pieces where a build expects to find them. Linux, x86_64 and
  aarch64.
- **muxel offers to install tmux when it is missing** — without tmux, local agents
  still run but do not survive closing muxel, and nothing said why. The first launch
  that finds tmux missing now offers to install it and shows the exact commands
  before anything runs. Only the install itself is elevated, through the desktop's
  own password dialog; on a Mac it uses Homebrew as you, and a Mac without Homebrew
  is pointed at it. The package manager's output streams into the dialog, which can
  be hidden while it works, and a failure shows what went wrong along with a command
  to paste into a terminal yourself. The offer is made once, and **Install tmux…**
  in Settings opens it again.

### Fixed
- **A conversation Claude moved still resumes** — Claude can carry a conversation
  into another project directory when its working directory changes, or when you
  pick a conversation belonging to somewhere else. muxel only ever looked where the
  pane had started, decided the conversation had been deleted, and opened the pane
  blank on a new one. It now finds a conversation by its own id wherever it has
  moved to, and starts Claude in the directory Claude recorded for it — which
  matters, because Claude refuses to resume a conversation from anywhere else. A
  conversation is given up on only once muxel has confirmed it is really gone: a
  session store it could not read leaves the pane's conversation alone rather than
  quietly replacing it.
- **Reading a pane can no longer take every local agent down with it** — finding an
  agent's last reply, for read-aloud or for an outside tool driving muxel, asked tmux
  for the pane's scrollback. On some tmux builds that request crashes the tmux
  server, and one server holds every local session, so a single read killed every
  agent at once — and with something reading repeatedly, agents were relaunched and
  killed again before any of them could finish starting. muxel now reads a pane from
  its own terminal, which keeps far more than any of those callers ask for, so tmux
  is not asked at all. Remote panes have always worked this way.
- **The Linux `.deb` installs on the current Ubuntu and Debian** — it asked for
  library names that both distributions have since retired, so it refused to install
  on Ubuntu 24.04 and Debian 13 while working fine on older releases. It now names
  the current and the previous names together, so one package installs on all of
  them. The `.rpm` was never affected.

## [0.2.4] — 2026-09-24

### Added
- **Another agent can drive the agents running in muxel** — turn on "Allow outside
  tools to control muxel" and a program on the same computer — xAI's Grok Bot, a
  script, or another coding agent — can work your agents through the new `muxel ctl`
  command. It can list your projects, the pane layout and every agent with its
  status, read an agent's last prompt and reply and the question it is stuck on, send
  it a prompt, answer that question, press keys, and wait for its turn to end. Every
  command answers in JSON. It is off by default and only listens on this computer,
  behind a fresh token kept in a file only you can read. It won't type into an agent
  that is busy or waiting on a question, only picks an answer the question actually
  offers, and leaves shell panes alone unless you separately allow them, since typing
  into a shell is running commands.
- **A Grok Bot page in Settings walks through the setup** — four steps: turn
  outside control on, with a live status showing whether it is listening; allow Grok
  Bot to run commands on this computer; copy the skill that teaches it the commands
  and the rules; and **Test**, which runs the same `muxel ctl` command Grok Bot will
  and shows what muxel answered, or why it couldn't. One copied skill works on every
  computer you use: it says how to find muxel on each, and every answer names the
  computer that gave it. On Linux it works from the .deb, the .rpm and the AppImage
  alike.
- **Agents shared between computers take turns** — a remote project opened on two
  computers, or a local tmux project another computer has attached to, can be
  reached by more than one muxel. Before typing into such an agent, muxel checks
  whether another muxel is partway through a turn with it and refuses if so, naming
  the computer that has it, so two machines never type into the same agent at once.
- **Pause, resume and start over reading aloud, pane by pane** — every agent pane
  now has its own read-aloud controls in its header: the speaker starts reading,
  then becomes pause and resume, with start over and stop beside it. Each pane keeps
  its own place, so reading another pane pauses the one that was speaking, and coming
  back to it picks up at the start of the sentence it stopped in. A tab that is being
  read shows a badge that pauses or resumes it without switching to it.
  `Ctrl+Shift+R` reads, pauses and resumes the focused pane, `Ctrl+Alt+R` starts it
  over, and `Ctrl+Alt+S` stops whatever is speaking; all three are in the `Ctrl+P`
  palette.

### Changed
- **Projects on the same host share one connection from the start** — opening
  several remote projects on one host together, as a workspace does at launch, used
  to open a separate SSH connection for each and announce "Connected to …" once per
  project. The first project now connects and the rest wait for it and share its
  connection, and the notice appears once per host.

### Fixed
- **Closing a remote pane on a Mac ends the agent running there** — on a host whose
  login shell is zsh, which every Mac uses by default, the command muxel sends to end
  a closed pane's tmux session failed before it could run. The agent kept running on
  the host after you closed its pane or quit muxel. The session name is now quoted so
  zsh leaves it alone, and the session really ends.
- **muxel no longer mistakes another app's AppImage for its own** — on Linux, a
  muxel installed from the .deb or .rpm but started from inside another AppImage
  app, such as a shell in a terminal emulator shipped as an AppImage, picked up that
  app's AppImage details and believed it was that file. Updating muxel then
  overwrote the other app with muxel. muxel now treats itself as an AppImage only
  when it is actually running from one.

## [0.2.3] — 2026-09-22

### Added
- **muxel can read an agent's last reply aloud** — a speaker button in the toolbar
  (or `Ctrl+Shift+R`, or *Read the last reply aloud* in the `Ctrl+P` palette) reads
  the focused agent's last reply out loud; press it again to stop. It reads only the
  model's own words — by default its final message, which is usually the summary of
  what it just did, or the whole last turn if you prefer — and never code: fenced
  blocks, diffs, commands, tool calls and their output are skipped, and markdown,
  emoji and symbols are flattened so nothing is read out as punctuation. A local
  Claude pane is read from Claude's own record of the conversation, so the reply is
  exact even after it has scrolled off screen; other agents are read from the
  terminal's scrollback, or from tmux's history for a tmux pane. When there is
  nothing to read it says so out loud, so the button works without looking at the
  screen.
- **Replies can be read automatically as agents finish** — a new Settings → Read
  Aloud page can read each reply the moment the focused pane's agent finishes, or
  any agent's, queued one at a time so they never talk over each other; a plain shell
  is never read. The same page shows or hides the toolbar button, chooses between the
  final message and the whole turn, can say the agent's name first, and caps a
  reading at about 30 seconds, a minute or three minutes, stopping at the end of a
  sentence. It can also say "link" instead of spelling out a URL, say only a file's
  name instead of its whole path, and read a table row by row or skip it.

### Changed
- **The voice settings live under Read Aloud, with a speaking rate and a voice
  picker** — the choice of synthesizer that used to sit under Speech has moved to the
  Read Aloud page beside everything else about how muxel talks. A speaking rate from
  0.5× to 2× now applies to the system and provider voices, and the system voice no
  longer has to be the OS default: on macOS and Windows you pick any installed voice
  from a list of those in your interface language, and on Linux you type its name.

### Fixed
- **A pane you move on a shared project stays where you put it** — on a project
  whose layout is shared with another machine or the iOS app, a pane added on one
  device and then moved snapped back to where it was first created. When muxel
  picked up the other device's layout it filled in a few details of its own for the
  new pane and wrote the layout back a couple of seconds later, without checking
  whether it had changed in the meantime. A move made in that window was overwritten
  by the older layout — which then looked newer than the move, so the other device
  took the older layout too. muxel now re-reads the shared layout before writing and
  takes a newer change from the other device instead of overwriting it. The details
  a machine fills in by itself, such as which tmux session a pane runs in, are still
  shared but no longer count as an edit, so they can never outrank a real move,
  split, rename or new pane.

## [0.2.2] — 2026-09-22

### Fixed
- **A remote agent you close stays closed** — closing a remote pane told the host to
  kill the pane's tmux session and never checked the result, and that one instruction
  cannot answer the question on its own: it fails the same way whether the session was
  already gone or the request never landed at all. A kill that lost a race with the
  connection the pane was tearing down, or hit a brief network blip, left the agent
  running on the host with nothing pointing at it — and the next time muxel connected
  to that host it found a muxel session no pane owned and adopted it straight back into
  a pane. The close looked like it had worked right up until muxel restarted and undid
  it. muxel now confirms with the host that the session is really gone. A close it
  cannot confirm is remembered and retried over the following half-minute, and anything
  still unfinished is finished on the next connect to that host, aimed at the session's
  real name even if you renamed the host in between. Until a close is confirmed, muxel
  refuses to adopt that session back into a pane, so an agent you closed stays closed
  across a restart even if the host never becomes reachable again. Unconfirmed closes
  are listed in the developer log.
- **Restarting a remote agent no longer reattaches the one already running** — closing
  and restarting both decided whether to stop the agent on the host by looking at
  whether that host was *currently* set to run its panes in tmux. Turning that setting
  off after a pane had already launched skipped the remote stop entirely and aimed the
  local one at a session name that only ever existed on the host, so nothing was
  stopped anywhere. muxel now decides from whether the host has tmux at all, which
  cannot change out from under a running pane. Restart also says when it could not stop
  the agent, rather than reattaching to the agent that was still running and presenting
  it as a fresh start.

## [0.2.1] — 2026-09-15

### Added
- **Remote projects can live on a Windows machine** — muxel's remote support
  assumed Linux or macOS on the far side, so pointing it at a Windows PC running
  OpenSSH failed everywhere: panes closed the moment they opened, the file browser
  came back empty, and layout sync failed without saying so. A remote host can now
  be marked as Windows, and panes, the file browser, editing and saving files,
  layout sync, project memory, the project scan, git, and the connection test all
  work there as they do on Linux. Nothing needs setting up on the Windows side
  beyond turning on its SSH server, whichever shell that server hands commands to.
  Panes run PowerShell, pwsh, or Cmd, chosen per host, with your profile loaded so
  tools installed through npm or winget are on the path. Windows has no tmux, so a
  pane there lasts as long as its connection; when muxel reconnects it relaunches
  the pane and the agent picks up its saved conversation. Hosts you already had
  keep behaving exactly as before. Windows host support is new, so reports from
  real Windows setups are welcome.

### Fixed
- **Restart really restarts an agent running in tmux** — Restart stopped only the
  terminal's connection to tmux, not the agent inside it, so the agent kept running
  in its session and the relaunch simply reattached to it. Nothing restarted, and an
  updated agent never took effect. Restart now stops the agent and its tmux session,
  on this machine or a remote host, and relaunches in place: an agent that can
  resume comes back on the same conversation, while shells and other programs start
  fresh. It is also on a tab's right-click menu as **Restart agent** for agents that
  can resume, and the toolbar's Restart is now disabled on editor, diff, and browser
  panes, where it would have covered them with a terminal.
- **Panes started from another device show up without a restart** — an agent
  started from the iOS app, or from muxel on another machine opening this one as a
  remote project, didn't appear in this window until the next launch, and one
  closed elsewhere lingered. Changes from other devices now arrive within a few
  seconds: new panes appear attached to their running sessions, closed ones go
  away, and every pane both sides share keeps its live terminal. A pane another
  machine started is attached to the session it is already running in, instead of
  launching a second copy of the agent beside it.
- **"Layout sync" errors stop piling up** — a remote project's layout was pushed to
  the host after every resize and every agent turn, and each failed push raised an
  error of its own. Two machines on the same project also never looked in sync, so
  they kept pushing at each other. Pushes now happen only when the layout really
  changes, a run of failures is reported once, and retries carry on quietly in the
  background.
- **Remote Claude panes keep their conversation** — before resuming, muxel looked
  for a remote Claude pane's conversation on this machine's disk rather than the
  host's, never found it, and started the pane on a new conversation. The check now
  runs only for local projects.
- **Opening a project that is already open no longer adds a second copy** — picking
  a folder that was already a project in the workspace, or creating a remote project
  for a host and directory already open, quietly added a duplicate beside the
  original. muxel now refuses and says the project is already open: in the
  notification feed for a folder, and inline in the new remote project dialog, which
  stays open so you can pick a different directory. A symlinked or trailing-slash
  spelling of the same folder counts as the same project, and on a Windows host so
  do differences in letter case or slash direction.
- **Selecting an agent while a pane is maximized brings that agent up** — with a
  pane maximized, choosing another agent in the sidebar focused it behind the
  maximized pane, out of sight, so your typing went somewhere you couldn't see. The
  maximize now moves to the agent you pick — from the sidebar, a notification, or
  the tray, in the same project or another.
- **A maximized pane keeps all its tabs** — maximizing a pane with several tabs
  showed only one of them in its tab bar, so reaching the others meant restoring
  first. The whole tab group now comes along: every tab stays in the bar, switching
  tabs keeps the pane maximized, and closing or popping out the tab you're looking
  at leaves the pane maximized on the next one. Browser panes in other windows also
  stop disappearing while something is maximized.

### iOS companion app (distributed via TestFlight / App Store, not in these downloads)
- Panes started on the desktop now appear on the phone within about six seconds
  instead of up to fifteen, and a pane closed on the desktop drops its terminal on
  the phone rather than lingering until the app quits.

## [0.2.0] — 2026-09-10

### Fixed
- **A long-running window stops running out of file handles** — after a day of
  use, panes could fail to start with "Too many open files", and once that
  happened nothing new would launch at all: not an agent, not a shell, not even
  the fallback shell muxel falls back to when a launch fails. Every terminal was
  holding on to its file handles after its pane was gone, so each remote pane
  that reconnected after a dropped SSH connection quietly consumed a few more —
  a single day of flaky Wi-Fi was enough to exhaust the whole window. Terminals
  now release everything when their pane closes. muxel also raises its own
  open-file limit at startup, because macOS starts apps launched from Finder or
  the Dock with a limit far below what a workspace full of panes needs.
- **Splits keep their proportions when tabs come and go** — adding, reordering, or
  closing a tab could rebuild the pane it lived in, snapping a carefully sized split
  back to its defaults — including a narrow column kept aside for files and diffs.
  Resizing the window was no kinder: sidebars stretched and shrank along with the
  panes, and making the window small for a moment could save the squeezed width as
  if you had chosen it. Tab changes now leave the surrounding layout alone. The
  project, file, and tool sidebars keep the width you gave them while the center
  splits share out the remaining space in proportion, and a sidebar squeezed by a
  small window returns to its own width once there is room again. Dragging a divider
  is still how you change a size, and double-clicking a center divider still evens
  out its split.
- **Claude panes in narrow splits stop reporting Done while background work runs** —
  newer versions of Claude keep working after the main line says it has finished,
  listing the shells and helper agents still running in a footer at the bottom of
  the screen. In a narrow pane, such as a tmux split, that footer wraps across lines
  and muxel missed it: the pane dropped to Done while the work carried on, then
  flipped back to Working with a second notification as soon as more output arrived.
  muxel now reads the footer even when it wraps, and keeps the pane Working until it
  no longer reports anything running. Claude's progress line is also recognized when
  a narrow pane cuts off the end of it.
- **Reopening a Codex pane no longer freezes muxel** — before resuming a saved Codex
  conversation, muxel checks that it still exists. When it couldn't find the
  conversation by name, it opened and read through every conversation Codex had ever
  saved — on a history of around 900 conversations and 2 GB, the whole window
  stopped responding for more than ten seconds while the pane started. The check now
  looks at names only and finishes in a fraction of a second, so a missing or stale
  conversation is no longer the slowest case.

### Changed
- **Freeze and typing-lag reports can show where the time went** — the opt-in
  profiler (`MUXEL_PROFILE=1`) could say that a keystroke was slow to appear or that
  the window stalled, but not why. It now breaks a slow keystroke into its stages —
  the program answering, muxel reading and parsing the output, and the redraw — and
  names what the app was busy with during a freeze: restoring the workspace,
  switching projects, launching an agent, or drawing the window. On Windows it also
  records which window held keyboard focus, embedded browser panes included, so a
  report can show where your typing went when it seemed to vanish. The logs hold
  timings and counts only — no keystrokes, terminal text, commands, URLs, titles, or
  file paths — and nothing is recorded unless profiling is switched on.

## [0.1.9] — 2026-08-28

### Added
- **Open files follow changes made outside muxel** — an agent writing a file you
  already had open left you reading a stale copy until you closed the tab and
  opened it again. Editors now notice when a file changes on disk and refresh
  themselves, keeping your cursor and scroll position where they were. If you had
  unsaved edits of your own, nothing is overwritten: the editor keeps your text and
  offers **Reload** or **Keep mine** so the choice stays yours. A file that is
  deleted or becomes unreadable stays open with a warning instead of vanishing, and
  Markdown panes now remember whether you were reading the raw or rendered view when
  you pop them out into their own window.

### Fixed
- **A pane comes back on the conversation you switched it to** — Claude and Codex
  can change conversations in place with `/resume`, but muxel only ever remembered
  the one a pane started with. Restarting the app reopened the old conversation, or
  a blank one. A pane now learns about a switch as it happens and restores the
  conversation you were actually in, and it only accepts a new one after confirming
  that conversation belongs to that pane's directory and isn't already open in a
  sibling pane — so two panes on the same folder no longer steal each other's
  history.
- **Claude and Grok panes stop reporting Done while they are still working** — both
  agents changed the shape of what they publish, and muxel was reading the older
  form. Claude's newer spinner went unrecognized, a pane waiting on a permission
  prompt looked idle rather than blocked, and both agents return to an idle title
  while background shells and commands are still running. muxel now reads the
  current spinners, marks a pane blocked when it is genuinely waiting on you, and
  keeps a pane Working while it reports background work of its own — settling to
  Done only once that work is really finished.
- **A finished notification clears when the agent picks the work back up** — a
  card saying an agent was done stayed in the feed after that pane started another
  turn, so the sidebar said Working while the notification still said finished. A
  pane's cards are now cleared when it goes back to work; other panes and general
  app notifications are untouched.
- **Task runners hand Codex the task instead of an empty prompt** — running Review,
  Security Review, or any task of your own against Codex opened a pane and then sat
  there at a blank prompt, because the task was being passed as a hidden instruction
  the agent never acted on. The task is now typed and submitted as a normal first
  turn, and the pane is still yours for follow-up once it finishes.
- **Windows tools that take an empty argument start again** — Windows drops empty
  values when passing them between processes, so an option written as `--tools ""`
  arrived at the agent with its value missing and the agent exited before its
  interface came up. Empty arguments now survive the trip intact, keeping every
  later argument in the right position.

## [0.1.8] — 2026-08-20

### Added
- **A Git Bash preset on Windows** — Git for Windows' `bash.exe` now sits beside the
  PowerShell and Cmd presets, launched as an interactive login shell so the MSYS
  tools that are the reason to run it are actually on `PATH`. Panes stay in the
  project or worktree they were opened from instead of dropping to `$HOME`. muxel
  locates it from a real Git install — a `MUXEL_GIT_BASH` override, the root of
  whichever `git.exe` is on `PATH`, the standard per-machine and per-user install
  locations, or Scoop — and never from a bare `bash`, which on Windows is the WSL
  launcher rather than Git Bash. The preset stays hidden in the picker until it
  resolves to a real program.

### Fixed
- **Codex panes report the right status on Codex 0.147** — Codex changed the shape
  of the terminal title it publishes, so muxel's parser rejected every frame and
  fell back to watching raw terminal output. Typing in the pane read as the agent
  working. muxel now understands the current format, including both Action Required
  frames, so idle, working, and blocked are accurate again.
- **A browser pane reopens on the page you left it on** — a URL typed into the
  address bar was never written to the pane's saved state, so Recently Closed and a
  restart both brought back the page before it.
- **A remote pane keeps trying to reconnect after your laptop wakes** — the retry
  was cancelled rather than delayed when the first reattach failed, which is exactly
  what happens while Wi-Fi is still coming back: the pane sat on "Waiting for the
  host…" until you restarted it by hand. Retries now back off from 5s to 30s and
  continue for as long as the host is away, and the repeated "process exited"
  notifications during a single outage are suppressed.

### Changed
- **The interface framework moves to the merged upstream work** — muxel's GPUI and
  gpui-component pins now track the accepted upstream implementations of control
  identifiers and TextView link handling instead of the revisions muxel had been
  carrying, which also brings in seven weeks of upstream interface fixes.

## [0.1.7] — 2026-08-05

### Added
- **Opening a file, diff, or web page joins the pane that already holds that kind
  of thing** — a citation used to split off a new pane every time, so reading three
  files left you with three columns. Default opens now land in the nearest pane of
  the same type, turning it into a reading lane beside your agent. Explicit **New
  Tab** and **New Pane** commands still place exactly where you asked.
- **Middle-click a terminal link to open it without leaving the terminal** — the
  link opens in a background muxel tab and your keyboard focus stays in the agent,
  so you can queue up a reference mid-sentence. Right-clicking a link now offers
  **Open link**, **Open in new tab**, and **Copy link** instead of passing the click
  through to the PTY as a paste.
- **muxel returns you to the pane you were last using in each project** — switching
  projects and coming back landed on the first pane in the layout, not the one you
  were working in. The remembered pane is per project and falls back safely if it
  was closed.
- **`Ctrl+C` and `Ctrl+Insert` copy the selection outside terminals** — rendered
  Markdown, image and resource views, and settings fields now copy the exact
  selected text, whitespace included. A focused terminal keeps `Ctrl+C` as
  interrupt.
- **Split buttons create in one click** — the pane's split buttons now clone the
  agent you are looking at rather than requiring a press-and-hold, and right-click
  opens the picker when you want a different agent. The pane `+` button opens the
  agent picker for that tab group.

### Fixed
- **Creating an agent pane no longer stalls the window** — PTY creation and child
  startup ran before the new tab could paint, which on Windows read as a freeze.
  The tab now appears and takes focus first while startup runs on a worker; a
  launch superseded by a closed or replaced tab is discarded instead of attaching
  to nothing.
- **A child command can no longer rename your agent pane or fake its status** —
  every process sharing a pane's terminal can emit a title, and those events carry
  no sender identity, so an `npm` script could overwrite the pane name or push it
  to "working". Titles are now accepted only in the exact shape their agent
  publishes, and local Codex `/rename` names are read from Codex's own session
  index keyed by that pane's session id.
- **A finished agent keeps its completion after you look at it** — focusing a pane
  marked its notification read *and* reset the lifecycle badge to idle, discarding
  when the turn actually finished. Reading the notification and the lifecycle state
  are now separate, and a restored pane keeps its original completion age through
  startup instead of being overwritten by boot noise.
- **Claude stays "working" while reviewing** — during review and orchestration
  Claude leaves its title in the idle shape while the screen still shows `esc to
  interrupt`. That visible marker is honored again, so those panes no longer read
  idle mid-turn.
- **Dragging the last tab out of a pane no longer shrinks where it lands** — the
  vanishing pane's width was redistributed across the whole layout instead of
  following the tab, so the column you dropped onto got narrower. Its width now
  transfers to the destination.
- **Terminals redraw at their final size after a divider drag** — a responsive TUI
  could stay drawn at its old dimensions until a keypress or scroll woke it. Only
  the terminals under the resized split are woken, once the drag settles.
- **Resizing the window while a workspace restores no longer compounds the lag**
  (Windows) — background terminal launches were admitted during the modal
  move/size loop and competed with resize painting. They now pause while that loop
  is active and resume when it ends.
- **A page can no longer open non-web URLs through a browser pane** — `target=_blank`
  and `window.open` requests are accepted only for `http` and `https`, so page
  content cannot reach `file://` or OS protocol handlers. Those requests also stay
  in the project that raised them rather than following whichever project is
  active by the time they arrive.
- **Packaged agent executables stop showing up as pane names** — a launcher path
  like `codex-win32-x64.exe` was adopted as the pane title; it names an
  implementation binary, not a conversation.

### Changed
- **A Codex pane keeps the session it was bound to** — 0.1.6 followed a `/resume`
  inside the running TUI and re-bound the pane. Because terminal titles do not
  identify which process emitted them, that same path let any child process
  redirect the pane's saved session. Binding is now captured once and never
  replaced, so a conversation switched inside Codex will reopen as the originally
  bound one after a restart.
- **A completed turn stays `done` until the agent works again** — it used to drop
  back to idle as soon as you looked at the pane, which erased the only signal that
  a turn had finished. New work or a new prompt replaces it.
- **The toolbar's global split buttons are gone** — pane creation lives on the
  panes themselves, where it can act on the pane you mean.

### iOS companion app (distributed via TestFlight / App Store, not in these downloads)
- The Swift pane-tree port matches the desktop's new collapsed-pane width
  transfer, so a tab dragged out of its last pane sizes the same on both.

## [0.1.6] — 2026-07-31

### Added
- **Click a file citation in terminal output to open it** — agents cite files
  constantly, and reading them meant retyping the path. A cited file now opens in
  an editor pane at the referenced line and column. Links are reconstructed across
  the soft wraps and hanging indents a TUI introduces, so a path broken over two
  rows still opens as one target instead of a row-local fragment, and Markdown
  labels (including Grok's rendered `label (file:///path)` form) resolve to their
  destination. Terminal `OSC 8` hyperlinks stay authoritative unless the visible
  text strictly extends a truncated URI, and UNC/network paths are refused.
- **Opening the same file or URL twice reuses its pane** — a second citation for a
  file you already have open focuses that tab rather than stacking another copy of
  it. A clean buffer refreshes from disk first (a dirty one is left alone, never
  silently replaced) and jumps to the newest requested position. Browser panes
  reuse only on the exact canonical URL, so two pages on one domain stay separate,
  and equivalent spellings of a path resolve to one resource.
- **Agent panes show what the agent is actually doing** — Claude, Codex, and Grok
  publish a semantic terminal title, and muxel now reads lifecycle state from it
  instead of treating any output as work; screen markers remain a fallback for
  older or customized clients. A long tool call no longer drifts into `done`
  because one frame stopped animating. Completion, attendance, and idle timestamps
  persist, so a finished agent you never looked at still reads `done · age` after a
  restart, recently idle panes show minutes or hours, and old attended ones fade to
  `stale · days`. A pane that hasn't drawn yet shows `loading` rather than a
  manufactured state.
- **Agent names survive a restart** — the changing title a program reports is now
  persisted (debounced, and flushed on quit), so restored panes keep the name you
  recognize instead of falling back to the preset name. A manual rename stays a
  separate override that always wins; clearing it reveals the latest auto-title.
  Bare session UUIDs and startup noise like `cmd.exe` are never adopted as names.
- **Browser panes gained an open-in-system-browser button**, copy shortcuts that
  work inside the page, and tab labels that show a local file's name.

### Fixed
- **Opening a workspace no longer freezes the window** — restoring a workspace
  created every terminal on the UI thread, so a handful of agent panes could stop
  painting long enough for Windows to show "Not Responding". The selected layout
  now paints first, the pane you can see starts first, and the rest are admitted in
  bounded waves off the UI thread. Panes that haven't drawn yet show a loading
  spinner. A launch that is superseded or cancelled kills its child rather than
  leaving it orphaned, and a pane's saved session is marked started only once its
  terminal actually exists — so a cancelled launch can't turn a fresh pane into a
  false resume.
- **Right-clicking a project no longer freezes the window** — the project menu
  enumerated git branches synchronously, so a slow `git` call stalled the message
  pump. Branch lists are now cached by the existing background refresh and the menu
  reads only that.
- **Scrolling one agent no longer slides every pane sideways** — once enough panes
  are open that the pane area scrolls horizontally, rolling the wheel over a
  terminal to read back through its output also dragged the whole strip left and
  right. gpui redirects a vertical wheel onto whichever single axis a container
  scrolls, and the pane strip scrolls only on X. It now takes real horizontal
  input — its scrollbar, a sideways trackpad swipe, or `Shift`+wheel — so a plain
  wheel belongs to the pane under the pointer.
- **Two Codex panes in one project stop resuming each other's conversation** —
  muxel recovered a Codex session by picking the newest rollout matching the
  working directory, so concurrent panes aliased onto one conversation. Each pane
  now binds to the UUID Codex publishes for it, and a `/resume` inside the running
  TUI updates that binding. A saved id that has since disappeared starts fresh
  instead of stealing a sibling's transcript.
- **A Grok `/resume` survives a restart** — switching conversations inside a
  running Grok pane left muxel bound to the conversation it started with, so a
  restart reopened the wrong one. muxel now follows the switch and reopens what you
  were actually in. (Local Windows panes; remote and tmux panes are unchanged.)
- **Duplicating a pane no longer shares the original's conversation** — Duplicate
  copied the resumable session id, so two live agents could write branches into one
  transcript and only one pane came back after a restart. A duplicate now starts
  its own conversation and keeps your manual name.
- **Terminal color queries can't leak into an agent's prompt** — a reply generated
  after the TUI stopped listening could appear as typed text. Replies are now
  produced on the PTY reader thread, while the program is still waiting.
- **Clicking into a browser pane behaves** — the address bar reliably accepts
  clicks and typing after the page has held focus, right-click menus survive, and
  a `file://` page no longer crashes the pane.
- **Renaming a pane opens a usable editor** — the rename field is full width with
  the current value selected, and the click that opened it can no longer commit it
  immediately.

### Changed
- **Grok receives muxel's capability instructions as launch rules** — they were
  typed into the prompt shortly after startup, which could append to and submit a
  question you had already begun typing. They now go in via Grok's `--rules` flag
  at launch. Existing Grok presets are migrated on upgrade; a runner or loop keeps
  its one-shot typed prompt, since that's a task rather than durable rules.

## [0.1.5] — 2026-07-24

### Fixed
- **Typing stays smooth under multi-agent load (Windows soft lag)** — the present
  pump that cured multi-second freezes could still make input feel mushy after a
  few minutes (settings fields included; cursor vanished until keys caught up).
  The pump is now dirty-gated with adaptive 16–64 ms backpressure and paints the
  foreground window first; background terminals repaint at ~4 Hz, with extra
  coalesce on large paste/stream batches. Opt-in profilers (`MUXEL_PROFILE=1`)
  remain available for the next archaeology dig.
- **Type-while-stream no longer thrash-paints the focused terminal** — paste into
  a busy agent and steer in the same pane used to schedule a full terminal paint
  on every PTY batch. Muxel now uses alacritty grid damage for partial draw-list
  rebuilds and a paint-priority policy: recent-input response (~8 ms cadence) beats
  stream frames (~30 Hz focused, ~4 Hz background). See
  `docs/terminal-paint-architecture.md`.

### Added
- **Remote sessions survive a dropped connection, and reattach on launch** — a lost
  SSH connection (Wi-Fi blip, laptop sleep, host reboot) used to freeze a remote pane
  on a dead socket, so muxel never noticed and the session read as "exited" when you
  reopened. Every SSH connection now keeps itself alive with periodic probes
  (`ServerAliveInterval`, ~60s to detect a drop; set per host in Settings → Remotes,
  blank = 20s default, `0` disables), so a drop is *detected*: the pane shows
  **"Connection lost — reconnecting…"** instead of "exited" — its tmux session is
  still running on the host — and muxel retries on its own until the host is reachable
  and reattaches the agent where it left off. On startup it also reconnects the tmux
  panes of *every* remote project in the background (not just the active one), so
  agents left running on your hosts come back automatically; hosts needing an
  unsaved password are skipped and reconnect when opened.

### Changed
- **Auto-continue also nudges on a soft "I'd hold here" check-in** — a message that
  parks but still offers more work ("I'd hold here unless you want that scaled run.",
  "if you want me to, I can…") now counts as a check-in and gets a `continue`, the
  same as an explicit "Shall I continue?". A message that instead declares it's out
  of work ("nothing further I can do") still stops it — completion is checked first.

## [0.1.4] — 2026-07-18

### Added
- **Auto-continue keeps a stalled agent going** — an agent that plans several phases
  sometimes finishes the first and stops, waiting, with its todo list still
  half-unchecked. Each agent pane now has an **Auto** toggle: while it's on, muxel
  watches the pane and types `continue` (and Enter) whenever the agent goes idle
  with unfinished tasks visible — Claude's `☐` checkboxes or an "N pending" count.
  It also nudges when the agent voluntarily stops to check in ("My recommendation is
  to pause here.", "Shall I continue?"), even with no todo list on screen. "Idle" is
  judged by the screen going still, not by a status guess, so it won't fire over an
  agent that's plainly mid-work (spinner still turning), and it keys the *next* nudge
  off the agent producing something new, so it keeps a multi-phase plan going even
  when the agent finishes a phase and re-pauses in a blink. It won't
  nudge a finished agent, won't answer a permission prompt (that needs a real
  decision from you), and — if `continue` fires a few times and the screen never
  changes at all, i.e. a dead loop — stands down on its own and tells you rather
  than hammering forever. A responsive agent that keeps answering with fresh work
  (even when its tasks are blocked and no checkbox moves) is not given up on — but
  once the agent says it has nothing left it can do ("no responsible work left",
  "nothing further I can do"), auto-continue stops and tells you, so a finished
  agent isn't nudged in circles. Off again after a restart.

## [0.1.3] — 2026-07-14

### Added
- **Wake every agent with a spoken command** — an opt-in toggle in Settings → Speech:
  say the wake phrase (default *"wake up daddy's home"*) into the mic and muxel walks
  every agent pane of every project in turn, relaunching each one whose process isn't
  running, then lands back on the pane you started from. Panes still running are left
  alone, and a pane whose launch previously failed outright is genuinely retried
  rather than skipped. Nothing is drawn over the workspace — the sweep moves through
  the real panes, so you watch them come back — and the tally lands in the
  notifications feed. The transcript that triggers it is treated as a command, not
  dictation: it is never typed into an agent. Matching ignores case, punctuation and
  surrounding filler, so however whisper hears it ("Wake up, Daddy's home!") it fires,
  and the phrase itself is editable.
- **Browser panes get a Forward button, and Reload reloads the page you are on** —
  Reload was injected JavaScript (`location.reload()`), which fails exactly where a
  refresh matters most: error pages, `about:blank`, and sites with a strict content
  security policy. It now uses the webview's native reload, which refreshes the
  document you are actually on — several links deep, if that is where you are —
  rather than the pane's original URL. Forward joins the existing Back beside it.
- **The pane area scrolls horizontally when the panes don't fit** — a pane will not
  shrink below a usable terminal width, so side-by-side panes add up and a layout is
  not guaranteed to fit the window it opens in: open one built on a large monitor
  (typically by pulling it from a remote host that had one) on a smaller display and
  it needs more width than there is. The surplus panes used to lay out past the right
  edge of the window, where they were invisible and unreachable — no scrollbar, no
  clipping. The pane area now scrolls across them instead. Panes still shrink to fill
  a window they do fit in, and scrolling only begins once they can shrink no further,
  so a window that was always big enough is unchanged.

### Fixed
- **Clicking into a browser pane makes it the active pane** — on macOS and Windows the
  embedded webview is a real child window stacked above the rest of the UI, so the OS
  consumed the click and muxel never saw it: the pane kept its old highlight, and a
  Ctrl+V went to whichever pane was focused before — usually pasting into a terminal.
  The page now reports its own clicks, so clicking one focuses its pane and hands it
  the keyboard. muxel's own shortcuts keep working until you click into a page.
- **Remote panes on a Mac host no longer die with `command not found: tmux`** — sshd
  runs a remote command through a shell that is neither login nor interactive, so it
  reads no profile and gets sshd's bare default `PATH`
  (`/usr/bin:/bin:/usr/sbin:/sbin`). A Mac's tmux comes from Homebrew — on Apple
  silicon `/opt/homebrew/bin/tmux` — which is on none of those, so every remote pane
  against such a host closed the instant it opened, shell and agent alike. muxel now
  names the standard prefixes (Homebrew, MacPorts, Linuxbrew, snap, `~/.local/bin`,
  Nix) when it runs `tmux` on a host, for panes, session listing, and session
  teardown alike. They are *appended* to the remote `PATH`, so a host that already
  finds tmux keeps using the exact binary it uses today. The iOS companion app,
  which builds the same commands, is fixed with it.
- **muxel builds again against a current clang** — `whisper-rs` 0.14's bindgen
  mis-sized a whisper.cpp struct under clang 22 (Homebrew's current), so its own
  generated layout assertion failed the build (`attempt to compute
  1_usize - 264_usize`) and no build could complete on such a machine, whatever it
  was building. Upgraded to `whisper-rs` 0.16, whose bindings clang 22 generates
  correctly; local speech-to-text moves to the whisper.cpp it wraps.
- **Icons render for a Windows account that can't read the builder's profile** — in
  debug builds, rust-embed loaded gpui-component's icons from the cargo checkout on
  disk rather than from the binary. A secondary Windows identity (a standard
  AgentWorker account launched via `runas`) cannot read the primary user's profile,
  so those icons never loaded and the title-bar min/max/close controls — and others
  besides — rendered as empty gray plates. Debug builds now bake the icons in, the
  way release builds always did. Thanks to
  [@railapex](https://github.com/railapex)
  ([#11](https://github.com/ProjectHax/muxel/pull/11)).

## [0.1.2] — 2026-07-12

### Added
- **Add an SSH host straight from "New remote project"** — the dialog's host list
  now ends with an **Add host** button (and the empty state leads with it) that
  jumps to Settings → Remotes with a fresh host editor open, so you can add a host
  without leaving to hunt through settings first.
- **The file browser shows git status, and can stage from the tree** — every row now
  carries its git mark (`?` untracked, `A` staged, `M` modified, `D` deleted, `!`
  conflicted), and a **folder carries the strongest status beneath it**, so a
  collapsed folder still tells you something inside it has never been added. Right-
  click a row with anything to stage for **Add to git**; on a folder it stages
  everything under it. Local and remote alike — for a remote project the `git add`
  runs on the host.
- **Remote projects pick their running agents back up** — a tmux session is only
  ever reachable *through* an instance, by name, so an instance that goes away
  strands the agent still running inside it: invisible to muxel, holding the host's
  resources, and impossible to get back. Opening a remote project now lists muxel's
  sessions on the host and re-attaches a pane to any in that project's tree that no
  instance owns, resuming the agent mid-conversation instead of starting a second
  one beside it. Sessions are attributed by their working directory, not their name
  (the name's slug may be the project's or the host's), and only muxel's own
  sessions are ever taken.
- **Dictation tells you when the microphone is blocked, and offers a way in** — a
  macOS app that has been denied the microphone isn't told so: CoreAudio hands it
  silence, which muxel could only report as "no speech captured". Dictation now
  asks macOS for the permission status up front and, when access is denied, says so
  and offers an **Open Settings** button that opens Privacy & Security →
  Microphone. The button appears only when the OS says access is denied — an app
  that has never *requested* the microphone isn't listed on that screen at all, so
  offering it for a merely-absent mic would send you to an empty list.

### Changed
- **"Open shared memory" opens the memory panel** — the project menu item (and the
  command palette's *Open memory*) opened `MEMORY.md` as raw markdown in an editor
  pane. Both now open the docked memory panel beside the sidebar, where entries are
  listed, searchable, pinnable, and editable. The raw file is still one click away,
  from the panel's own "Open MEMORY.md in editor" button.

### Fixed
- **The file browser hid every dot-folder on a local project, and truncated big
  trees** — dotfiles *are* project files (`.github`, `.cargo`, `.gitignore`,
  `.muxel`), but the local walk used the `ignore` crate's default of skipping hidden
  entries, so none of them appeared — while the same project opened over SSH, listed
  with `git ls-files`, showed them all along. (On muxel's own repo: 249 files locally
  vs 255 remotely.) Both sides now list them, and `.git` itself stays out. The
  per-project cap also rose from 10,000 files to 100,000: past the old limit a folder
  whose files all fell beyond the cut simply vanished, which reads as a broken browser
  rather than a limit. The tree is still gitignore-aware, as documented.
- **Shared memory showed as off on a remote project that was plainly using it** —
  `.muxel/MEMORY.md` lives at the project root on the host, and every agent working
  there (desktop's panes, the iOS app's) reads and writes that one file — but the
  *enabled* flag never left the machine it was switched on from. So a project whose
  host had shared memory in active use still showed the toggle off elsewhere. The
  flag now travels with the project in the layout doc peers already exchange, and a
  doc written before it existed says "no opinion" rather than "off" — muxel then
  infers it from the evidence (the host has a memory file, so memory is in use) and
  records the answer for every peer. iOS carries the field through untouched, so it
  can't erase an opinion desktop recorded.
- **A re-attached tmux pane opened with mangled spacing until you typed** — the PTY
  was always opened at 80×24 and only resized once the pane had been laid out. A
  program starting fresh doesn't care (it draws after the resize), but a `tmux
  attach` does: the session's agent painted its UI long ago, so tmux replays it at
  80×24, and the agent redraws only when something prompts it to — a keystroke. Panes
  now remember the grid they last rendered at and reopen at that size, so nothing has
  to resize after the first paint. A new tab takes its size from the pane it joins
  (tabs share bounds), which also covers a session adopted from a host.
- **Remote panes made a new tmux session every launch instead of re-attaching, and
  orphaned the old one** — an instance's session name was resolved two different
  ways. When tmux is enabled muxel *records* `muxel_<project>_<id>` on the instance,
  and the iOS app launches from exactly that recorded name; the desktop's remote
  path ignored it and recomputed `muxel_<host>_<id>`. So the same instance ran under
  two names: the desktop attached to neither the session iOS had created nor the one
  it had left behind itself, minting a duplicate each time — and its teardown, which
  killed the *recomputed* name, never reaped the session it was actually running, so
  they piled up on the host. Every site that launches, checks or kills a session now
  resolves it one way (`tmux::session_for`): the name recorded on the instance wins,
  and a canonical one is derived only when it has none — the same rule iOS follows.
  Quit-time cleanup also no longer skips remote panes that inherit tmux from the
  host default rather than carrying a recorded name.
- **A remote agent pane connected, then instantly quit with `[exited]`** — while a
  remote *shell* pane worked fine. tmux `execvp`s the program it is given with the
  environment of the tmux **server**, which on a remote host is forked from a
  non-interactive ssh command — so its `PATH` is sshd's bare default
  (`/usr/local/bin:/usr/bin:…`). Agents live in a user prefix (`~/.local/bin`, an
  nvm dir) that only a shell profile adds, so `-- claude` died with ENOENT the
  moment the pane opened: the window closed, the session died with it, and ssh
  exited 0 — which muxel read as "finished cleanly" and auto-closed the pane. A
  shell pane escaped it because tmux starts *its* default shell as a login shell.
  Remote programs now run through the user's login shell (`$SHELL -ilc 'exec …'`),
  resolving on the same `PATH` they'd get on that host by hand — the fix the iOS app
  already carried. Applies to remote panes with and without tmux.
- **Every remote action failed on macOS with "keyword controlpath extra arguments
  at end of line"** — scanning a host for projects, remote panes, remote git. ssh
  reads each `-o` argument as a line of `ssh_config` and splits the value on
  whitespace, so muxel's unquoted `-o ControlPath=…` broke apart: the connection
  multiplexing socket lives under the platform data dir, and on macOS that is
  `~/Library/Application Support/…`. ssh rejected the command before connecting.
  The value is now quoted when it contains whitespace.
- **Splitting a tab out into its own pane didn't work on its own pane** — dragging
  a tab onto a pane edge pulls it out into a new split, but doing so on the tab's
  *own* pane was a no-op when the tab was the pane's first one (the drop anchor is
  the first tab, and moving a tab beside itself bailed out). It now splits the tab
  out beside its siblings, so you can peel any tab off into a new pane in place.
- **Garbled glyphs in tmux panes on macOS** — box-drawing and agent glyphs (an
  agent's `⏵⏵ auto mode`, Claude's prompt box) came out as `_` or blanks, and no
  redraw would repair them. tmux picks its UTF-8 mode from `LC_ALL`/`LC_CTYPE`/
  `LANG`, and when those say nothing its client rewrites every non-ASCII cell as
  `_` on the way to the terminal — so the damage was done before muxel ever saw
  the bytes, which is why the pane content itself (`capture-pane`) was fine. macOS
  is where it bites: a GUI app inherits no locale (`launchctl getenv LANG` is
  empty), so a muxel opened from Finder passed none to its children. The tmux
  client is now launched with `-u` (forced UTF-8, and it covers remote panes, whose
  locale belongs to the far host), and local children get a UTF-8 `LANG` when they
  would otherwise inherit no locale at all. A locale you *have* set is never
  overridden.
- **Dictation on a Mac with no microphone reported "microphone error: query
  default input config"** — on a machine with no audio input (a Mac mini or Mac
  Studio with nothing plugged in), CoreAudio still answers the default-input-device
  query, handing back a device that then fails every call made on it. muxel took
  that phantom device to mean a mic existed, so instead of saying there was no
  microphone it surfaced the internal failure of the next call. It now decides
  whether a mic exists from the *enumerated* inputs and says **no microphone found
  — connect an input device**. Dictation also fails at the moment you press the mic
  rather than after you've spoken: the device is opened up front, so a missing mic
  no longer shows "Recording…" for a capture that was never running.

## [0.1.1] — 2026-07-11

### Added
- **Browser is now a preset** — a built-in **Browser** preset opens a web-browser
  pane; pick it anywhere you pick an agent (the new-pane dropdown or the
  hold-a-split-button chooser). Its homepage is configurable in Settings → Agents
  (default `duckduckgo.com`; a bare domain gets `https://`), and you can add more
  browser presets. Embedded pane on macOS/Windows; a separate browser window on
  Linux.
- **Speech-to-text dictation** — a toolbar mic button (`Ctrl+Shift+M` toggle, or
  hold `Ctrl+Shift+H` for push-to-talk) records the microphone and types the
  transcript into the focused agent's prompt, unsubmitted for review (optional
  auto-submit). Pick the engine in Settings → Speech: **Local** whisper.cpp runs
  offline on this machine (the model downloads once on first use), or a
  **Provider** — any OpenAI-compatible `/audio/transcriptions` endpoint (OpenAI,
  Groq, self-hosted) via base URL + model + a keychain-stored API key. Provider
  mode uploads audio to that endpoint; local mode stays on-device.

### Fixed
- **In-app updater on macOS** — the update dialog's download button was dead and
  fetched nothing; it now downloads and applies the macOS build correctly.
- **Linux: stale AppImage mounts no longer accumulate** — a muxel instance run
  from an AppImage that crashed or was killed left behind a dead squashfuse mount
  under `/tmp/.mount_muxel-*`. As leftovers piled up, any filesystem scan (e.g. a
  desktop system monitor's periodic `df`) would stall in the kernel FUSE layer on
  the dead mounts, surfacing on Wayland as a periodic cursor stutter that got
  worse the longer the machine stayed up. muxel now reaps these dead mounts on
  startup (leaving live mounts from other running instances alone).

## [0.1.0] — 2026-07-10

### Added
- **Grok session resume** — the built-in Grok preset now sets `--session-id` /
  `--resume` like Claude, so a Grok pane reopens its prior conversation after a
  muxel restart. Existing Grok presets pick up the flags on seed upgrade (unless
  you already set your own).
- **Codex preset + session resume** — built-in Codex agent preset. Codex mints its
  own session id (no create-time flag), so muxel starts bare, then on restart
  captures the latest `~/.codex/sessions` rollout for the project cwd and launches
  `codex resume <id>`. Resume support now allows `resume_flag` without
  `session_id_flag` for agent-minted CLIs.

### Changed
- **Ctrl+click reuses a project's browser pane** — opening a link navigates the
  browser already open in that project instead of stacking another native webview
  beside it. A popped-out browser keeps its own window and is left alone.
- **Popped-out project windows open with the sidebar hidden** — the window exists to
  show one project on its own monitor, so the project list starts out of the way. Its
  title bar now carries the same sidebar toggle the main window has (the minimal bar it
  used before had none), and Ctrl+Shift+B works there too. Each window remembers its own
  sidebar state: hiding it in a project window no longer hides it in the main window.

### Fixed
- **Opening a workspace or a link with a browser pane aborted on Windows**
  (`0xc0000409`) — WebView2 builds its controller by running a nested Win32
  message pump. Built inline, that pump re-entered gpui while `App`'s `RefCell`
  was still mutably borrowed by the update creating the pane, so the first
  foreground task it ran (a terminal's PTY reader) panicked with "RefCell already
  borrowed". The webview is now built by awaiting wry's `build_as_child_async`,
  which never pumps, from a task that holds no borrow.
- **Browser panes can be popped out** — pop-out silently re-docked a browser pane
  instead of detaching it. A native webview belongs to the window that created it,
  so the pane is now re-created in the pop-out window at the same URL, and rebuilt
  in the main window when docked back.
- **Native webviews outlived their workspace** — switching workspaces dropped the
  editors but kept every `BrowserView`, leaving orphaned WebView2 children under
  instance ids the new workspace would reuse.
- **Ctrl+S (and other plain Ctrl+letter) reached muxel instead of the agent** —
  `SaveFile` was bound globally, so Claude's stash never saw `0x13`. Plain
  `ctrl-<letter>` app bindings now default to `!Terminal` (agents get C0);
  muxel chrome stays on `ctrl-shift-*`. `Ctrl+T` new-tab remains global;
  Settings → terminal passthrough still covers other shapes.
- **Shift+Enter newline in agent TUIs (Grok, etc.)** — bare CR cannot carry
  modifiers, so Shift/Alt+Enter now send `ESC CR` (the sequence those agents
  already treat as a soft newline). Plain Enter is still CR.
- **Terminal image paste and file drop** — Alt+letter is sent as ESC+letter so
  Claude Code's Alt+V image paste works; plain Ctrl+V is host-side smart paste
  (text/paths into the PTY; images forwarded as 0x16 for agents like Grok);
  drag-and-drop pastes shell-quoted paths into the focused terminal; Shift+Insert
  pastes and Ctrl+Insert copies.
- **Terminal file links on Windows** — `file://` URIs used a broken drive encoding
  (`file://D%3A%5C…`), so Ctrl+click looked like a no-op. URIs are now
  `file:///D:/…`, local files open in a muxel editor pane, OSC 8 bare paths
  resolve against the pane cwd, and Ctrl/Cmd down re-hit-tests so the underline
  appears without a mouse move.
- **Terminal mouse reporting for agent TUIs** — when an app enables mouse mode
  (Grok, Claude, vim, …), clicks, drags, and motion are forwarded as SGR/X10
  events so the app receives them (focus the prompt, scroll its own content).
  Hold Shift for local text selection. Wheel reporting was already present;
  button press/release and motion complete it.
- **An agent's `pkill` could kill every agent in every project** — tmux forks its server
  from the first client that needs one and the server keeps that client's command line.
  Since 0.0.9 made local panes default to tmux, that first client was a pane's
  `tmux new-session -A -s muxel_<project>_… -c <project root>`, so the *shared* server's
  argv carried a project name. One server hosts every session, so an agent running
  `pkill -f <project>` to clear its dev server SIGKILLed the server and, with it, every
  muxel session and every agent inside them.
  muxel now starts the server itself from a command line naming no project
  (`tmux start-server ; set -s exit-empty off`, restored on quit), and drops the
  redundant `-c <project root>` from each pane's client. Such a `pkill` can now reach
  only that pane's own tmux client — the session and its agent keep running, and the
  pane **reattaches automatically** instead of leaving a tombstone. The same guard runs
  on remote hosts, from both the desktop's SSH panes and the iOS companion, since a host
  has one tmux server shared by everything on it.
- **A killed tmux session no longer strands the pane** — when the session or the whole
  server dies (the client reports a bare exit 1, no signal), muxel recreates the session
  and relaunches the agent with `--resume <session id>`, restoring the conversation from
  its transcript; only the tmux scrollback is lost. A deliberate `tmux kill-session`, and
  an agent exiting on its own, both leave the client at 0 and still close/tombstone as
  before. The feed and `muxel.log` distinguish *reattached* (the tmux session survived)
  from *session restored* (it didn't, and the agent was resumed).
- **"Close terminal?" opened on the wrong monitor** — pane confirmations always drew in
  the main window, so closing a pane in a project window popped the prompt up over on
  the main window's display, leaving the project window looking frozen. A confirmation
  about a pane (**Close terminal?**, **Close other tabs?**, **Close tabs to the side?**)
  now renders in the window showing that pane and raises it. Everything else (settings,
  git-panel and host-key dialogs) is main-window chrome and stays put.
- **Closing a popped-out project window quit the whole app** (Linux) — the window drew
  the *first-run* title bar, whose close button quits outright because nothing is
  running yet at that point. Its X now closes only that window, and the project returns
  to the main window and is selected there, exactly as **Bring back to main window**
  does. macOS and Windows were unaffected (the OS draws the close button), and the
  return-to-main step now runs on every close path, so all three behave alike.

## [0.0.9] — 2026-07-09

### Changed
- **Local panes use tmux by default** — "New agents run in a tmux session" now defaults
  **on** wherever `tmux` is installed, so a local pane survives a muxel restart and
  reattaches, the way remote panes already did. On a host without tmux the toggle greys
  out (reading "tmux not installed") and nothing changes; your saved preference is left
  alone, so installing tmux later restores your choice rather than silently flipping it.
  Windows is unaffected — muxel's tmux integration is unix-only.

### Fixed
- **A killed pane was reported as a crash** — the OS gives a signalled child no
  exit code of its own, and `portable-pty` substitutes `1`, so a pane that was
  SIGKILLed or hung up was indistinguishable from one that called `exit(1)`. The
  signal name was available and thrown away. muxel now records it: `muxel.log`
  gets `signal=Killed`, and the tombstone reads "process killed — signal Killed"
  rather than "process exited — code 1". This is what tells "muxel closed the
  PTY" (`Hangup`) apart from "something killed the agent" (`Killed`).
- **An agent's `pkill` could wipe out every pane in its project** — with shared
  memory enabled, muxel appended the project's *absolute* path to each agent's
  `--append-system-prompt`, and that lands in the process's argv, which is what
  `pkill -f <pattern>` matches. So an agent running a routine `pkill -f myproject`
  to clear its dev server also SIGKILLed every muxel pane in that project,
  including its own — all in the same second, looking exactly like a mass crash.
  The prompt now refers to `.muxel/MEMORY.md` relative to the agent's working
  directory, naming nothing. (Agents in a worktree, whose cwd isn't the project
  root, still get the absolute path since a relative one wouldn't resolve; local
  agents also still receive it out-of-band via `$MUXEL_MEMORY_FILE`, which argv
  matching can't see.)
- **Windows: npm agents (Codex, etc.) fail to spawn with os error 193** — npm
  installs an extension-less `#!/bin/sh` shim next to `agent.cmd`. portable-pty's
  PATH search returns the shim first, and CreateProcessW rejects it as not a
  valid Win32 application. muxel now resolves bare program names preferring
  PATHEXT (`.cmd`/`.exe`) and skipping shebang shims before spawn. The same
  resolution fixes a bare program name whose only PATH match is such a shim,
  which failed with os error 2 (file not found).
- **Linux AppImage failed to start on modern distros** — the AppImage bundled a
  copy of GLib (and the rest of the GTK/WebKit dependency closure) from the
  Ubuntu 22.04 build runner. It shadowed the host's newer GLib, so the host's
  own `libgtk-3` → `libjson-glib` could not resolve `g_once_init_leave_pointer`
  and the app died at startup on any glib ≥ 2.80 system (RHEL 10, Fedora 40+,
  Ubuntu 24.04). muxel links the *system* GTK/WebKitGTK, so the whole stack now
  comes from the host — which also drops ~60 MB of bundled GTK/WebKit libraries
  (ICU, GStreamer, Pango, Cairo, …) that were never loaded.

### iOS companion app (distributed via TestFlight / App Store, not in these downloads)
- Broad polish pass: side-by-side agents on iPad, git worktree support, a richer launch
  flow, and file/diff viewers. Cross-project sidebar status is now batched into one
  round trip per host, with running/blocked count badges on project rows, a unified
  "can't reach host" state with a reconnect overlay, and pull-to-refresh.
- Fixed: an unknown pane kind (e.g. a browser pane) no longer makes a workspace
  unreadable, and the foreground poll loop resumes when the app becomes active again,
  so status dots and the Live Activity no longer go stale after backgrounding.

## [0.0.8] — 2026-07-06

### Added
- **Multi-monitor project windows** — right-click a project → **Open on display N**
  to give it its own full muxel window (sidebar + toolbar + panes) on that monitor;
  switch projects and panes there just like the main window. One window per project:
  selecting a project already open elsewhere **raises** its window instead of stealing
  it. Each window's monitor and exact position/size are saved **in the workspace**, so
  reopening restores every window where it was — dragging a window to another monitor
  updates its pin, and a disconnected monitor keeps the pin for when it returns.
  **Bring back to main window** (or closing the window) returns the project.
- **Built-in browser** — preview links an agent prints, or a locally hosted dev site,
  without leaving muxel and without bundling Chromium: it uses the OS webview (WKWebView
  on macOS, WebView2 on Windows, WebKitGTK on Linux), so it stays light on disk and
  memory. On macOS/Windows a ctrl+clicked URL opens as an in-pane browser (address bar,
  Back, Reload; the URL persists and restores with the workspace); on Linux it opens as
  a separate muxel-managed browser window, falling back to the system browser if WebKit
  isn't installed. Toggle it in **Settings → Behavior** (default on; off routes every
  link to the system browser).
- **Ctrl+click terminal links** — ctrl+click (⌘ on macOS) a URL or file path an agent
  printed to open it; ctrl+hover underlines the target and shows a pointing-hand cursor.
  OSC 8 hyperlinks are honored, and file paths (`./src/x.rs:42`, `~/…`, absolute) resolve
  against the pane's working directory and open in your system default app.
- **Fullscreen mode** — `F11` (rebindable) toggles OS fullscreen with the sidebar fully
  hidden; a floating edge pill brings it back without leaving fullscreen, and `F11` again
  restores your previous sidebar state.
- **Reconnect a dropped SSH project** — when a remote project's connection fails, the
  pane area shows the error with **Reconnect** (re-runs the connect, re-syncs the layout,
  respawns panes) and **Scan for projects** (opens the wizard on that host and scans it);
  both are also in the project's right-click menu.
- **Quit-time tmux cleanup** — when muxel-launched tmux sessions exist, the quit dialog
  offers two opt-in checkboxes (off by default), **Also kill local tmux sessions** and
  **Also kill remote tmux sessions**; the kills are fire-and-forget, so quitting never
  waits on a slow host.

### Changed
- **Panes never vanish on an abnormal exit** — auto-close-on-exit now requires a *clean*
  exit (code 0). A crash, unknown exit code, or transient PTY read error keeps the pane
  as a tombstone: the final screen stays under a banner with the exit code, with a feed
  error and a desktop notification when unattended, and Restart relaunches in place.
- **Closing a pane always kills its tmux session** — local or remote. A *dropped* SSH
  connection exits abnormally and tombstones instead of auto-closing, so its remote
  session stays alive for reconnect; only a deliberate close tears tmux down.
- **Renamed agents show only their custom name** in the sidebar (previously the live
  agent title was appended after it).

### Fixed
- **Reliable child reaping** — the PTY reader retries `EINTR` instead of declaring the
  child dead, carries real read errors into the exit event, and always reaps the child
  (fixing permanent zombie processes and leaked PTY file descriptors). Every exit and
  close is recorded in a new durable event log (`muxel.log`, 1 MB rotation), since the
  GUI often runs with stderr discarded.

### iOS companion app (distributed via TestFlight / App Store, not in these downloads)
- App Store submission prep, and the Live Activity now ends when the app is fully closed.

## [0.0.7] — 2026-07-02

### Added
- **Self-maintaining project memory** — the flat `.muxel/MEMORY.md` becomes a
  structured, greppable memory muxel maintains automatically: one `## Title` section
  per fact with a machine meta line, ordered most-relevant-first, with un-pinned
  entries auto-purged after 30 days and capped (least-recently-used eviction). A
  legacy flat file is imported, never lost. The project row's memory button opens a
  docked, resizable side panel (like the file browser) — search, pin/unpin, add,
  delete, open raw — with its width persisted per workspace. Local and remote (SSH)
  projects; local agents also get `MUXEL_MEMORY_FILE` / `MUXEL_MEMORY_DIR`.
- **Reusable SSH login identities** — a named credential (user + auth + key/password)
  defined once in Settings → Identities and referenced by many hosts, so a shared
  login is entered, stored, and rotated in one place. The host editor gains a
  credentials picker; deleting an identity detaches its hosts.
- **Snippets** — reusable text typed into an already-running pane (unlike runners,
  which spawn a new agent). Send one from the toolbar Snippets dropdown, the command
  palette, or a terminal tab's right-click menu; each snippet chooses whether it
  auto-submits. Managed in Settings → Snippets.
- **Developer console** — `F12` opens a popped-out error log (opt-in in settings).
- **tmux scrollback** — launching a tmux session now turns on tmux mouse mode, so the
  scroll wheel reaches tmux copy-mode history instead of only the visible screen
  (remote, remote-tmux, and local tmux-mode projects).
- **Scan for remote projects** — the new-remote-project wizard can scan a host for
  `.muxel/workspace.json` markers and list the found roots; click one to fill the path.
- **Local ↔ mobile peering** — a local project with tmux enabled mirrors its layout to
  `<root>/.muxel/workspace.json` (newer-wins), so the new iOS companion can SSH into
  the machine and drive the same panes.
- **"Ollama Code" preset** — runs a coding agent backed by an Ollama model via
  `ollama launch <agent> --model <model>` (seeded as opencode + `glm-5.2:cloud`;
  editable in the preset's args).
- **Reorder projects** — right-click a project → **Move up** / **Move down**
  (alongside drag-to-reorder).
- **More keyboard shortcuts** — `Ctrl+Shift+G` toggles the "new agents get a git
  worktree" switch, and `Ctrl+Alt+1`–`Ctrl+Alt+9` open a new pane running the Nth
  agent preset. Both rebindable.
- **Open project memory anytime** — right-click a project → **Open shared memory** (or
  a command-palette entry), even when memory injection is off (the file is created on
  demand).
- **SSH compression** — an opt-in per-host `Compression=yes`, worth it on slow links.

### Changed
- **Single instance per workspace** — the instance lock is now per-workspace, so two
  muxel windows can run side by side on different workspaces; opening a workspace
  another window already holds is refused in the selector with an inline "in use" note.
- **Notifications while focused** — a desktop notification is no longer shown while
  muxel's own window is focused (the in-app NOTIFICATIONS feed still records it).
- **Untouched shell panes close without a prompt** — closing a default-shell pane
  idle at its prompt (no foreground command, only tab) skips the confirmation; a
  running command, another tab, or an agent still asks.
- **SSH defaults** — every ssh invocation now sets `ConnectTimeout=15` (an unreachable
  host fails promptly instead of hanging ~2 min) and `IdentitiesOnly=yes` when an
  explicit key file is set (so ssh doesn't exhaust the server's `MaxAuthTries` before
  the right key). Both overridable per host.
- **Changed host key** — a changed remote host key raises an actionable dialog
  (stored vs presented SHA256 fingerprints side by side) with a destructive
  **Trust new key** that clears the stale entry and retries the operation, instead of
  a silent SSH refusal.
- **Quote-aware preset args** — `--flag "two words"` now stays a single argument;
  unbalanced quotes degrade to space-splitting with a warning.
- **Active-tab styling** — the active tab is marked with a thin theme-accent underline
  in the pane header, plus minor sidebar spacing polish.

### Fixed
- **Agent detection on Linux GUI / AppImage launches** — a desktop-entry or AppImage
  launch inherits a minimal `PATH`; muxel now reconstructs `~/.local/bin`,
  `~/.opencode/bin` (opencode's installer default), Linuxbrew, and friends, so agents
  are detected and spawnable the same as from a terminal (matching the existing macOS
  fix).
- **Spurious "done" notifications** — marker-less terminals (plain shells, agents with
  no markers) no longer flip to "done" on incidental output such as a focus-change
  repaint when you click the pane; they reach "done" only from the bell or process
  exit.
- **No crash when the fallback shell fails to spawn** — the pane shows the failure in
  place (Restart retries) and the error lands in the notifications feed, instead of
  panicking.
- **Silent save failures surfaced** — a failed local save (workspace, settings,
  memory, layout backup) is now reported in the notifications feed + dev console
  rather than lost.
- **Terminal cursor** — muxel no longer paints the terminal cursor while the app has
  hidden it.

### iOS companion app (new — distributed via TestFlight / App Store, not in these downloads)
- A native **SwiftUI iOS app** that connects over SSH and **peers with desktop muxel**
  — it reads/writes the same per-project `.muxel/workspace.json` and uses muxel's exact
  tmux session naming, so the phone drives the same sessions. Remote-only.
- A live **SSH PTY terminal** (SwiftTerm) with a themeable identity, an accessory key
  row (Esc / Ctrl / Tab / arrows / paste), pinch-to-zoom, OSC-52 copy, and tmux-backed
  scrollback; a collapsible, resizable sidebar of hosts/projects; status badges;
  on-device background **notifications** plus a **Live Activity** status bar (Lock
  Screen + Dynamic Island).
- **Security**: SSH **key + password** auth and shared login identities, secrets in the
  **Keychain**, **trust-on-first-use** host keys with a changed-key prompt, jump hosts,
  and an optional App Lock. Licensed GPL-3.0 with an App Store (GPLv3 §7) exception.

## [0.0.6] — 2026-06-26

### Added
- **System tray** — a "Minimize to the system tray on close" setting: closing the
  window iconifies muxel to a tray icon instead of quitting. The tray menu lists
  every agent with its live status and the most recent notifications; clicking an
  entry restores muxel and focuses that project + pane, and "Quit" exits. Linux
  (StatusNotifierItem), Windows, and macOS.
- **Jump to project** — `Ctrl+1`–`Ctrl+9` switches to the Nth project in the
  sidebar (rebindable; shown in the `Ctrl+Shift+/` cheat sheet).

### Changed
- **Working-tree diff opens as a tab** — a pane's "View changes" (and the project /
  worktree diffs) now opens the read-only diff as a new tab in the pane it's
  diffing, instead of splitting off a separate pane.
- **Agent status detection** — Claude's working state is read from its
  "esc to interrupt" status line (reliable through long "Computing…" phases)
  rather than an output-activity timer, and a finished turn shows **done** (held
  until you attend the pane) even when the agent never rang the bell.

### Fixed
- **Session resume** — a deleted or expired session no longer hangs the pane. muxel
  checks whether the session still exists on disk before resuming (and recovers
  from a "No conversation found" hang or a non-zero exit), starting a fresh session
  instead.

## [0.0.5] — 2026-06-26

### Added
- **Git diff panel** — a toolbar toggle opens a right-side panel listing the
  active project's changed files, color-coded by status. Click a file to open its
  diff in a dedicated window with a remembered Split / Unified toggle: Unified is
  a colored diff whose text is selectable + copyable, Split is a side-by-side view
  (green/red, line numbers). Per-file Stage / Unstage / Discard / Open, plus
  commit-all with a message. Works for local and remote (SSH) projects.
- **Worktrees tab** — alongside the changed files, list a project's git
  worktrees, browse each one's changes, merge a worktree into a chosen branch, and
  delete a worktree (local or remote) once no instance is using it.
- **Terminal mouse modes** — three global copy/paste behaviors for terminal
  panes: copy/paste keys, a right-click menu, or copy-on-select.
- **PowerShell and Cmd presets on Windows** — the shell launcher offers
  PowerShell and Cmd as first-class options.
- **Drag-install on macOS** — the DMG now includes an Applications shortcut.

### Changed
- **Agent recovery** — when an instance exits with an invalid or failed session,
  muxel automatically respawns a fresh instance of the same type instead of
  leaving the pane dead.

### Fixed
- **Notification click** — clicking a muxel desktop notification now raises the
  existing muxel window via its app association, instead of popping a second
  "muxel is ready" notification.

## [0.0.4] — 2026-06-25

### Added
- **Localization** — the UI is translated into 24 languages, auto-detected from
  your OS locale on startup with a Settings → Appearance → Language picker that
  switches live (no restart). Untranslated strings fall back to English; a
  `scripts/translate.py` generator (re)builds the catalogs.
- **Session resume** — agents that support it (Claude) resume their previous
  conversation when a pane is relaunched, via a stable per-pane session id.
- **Single instance per workspace** — opening a workspace already open in another
  muxel window shows an "already open" screen instead of clobbering its shared
  layout and settings.

### Changed
- **Profiles are now "workspaces"** — renamed throughout the UI, with the active
  workspace name shown in the title bar. Existing `profiles.json` / `profiles/`
  migrate automatically.
- **Agent launcher button** — shows just the agent's name (dropped the "New:"
  prefix).
- **Editor close** — closing an editor with no unsaved changes no longer prompts.

### Fixed
- **Session resume reliability** — a relaunched agent resumes its own session
  unconditionally instead of probing the (possibly not-yet-flushed) on-disk session
  file, fixing the intermittent "didn't resume" / "Session ID already in use".

## [0.0.3] — 2026-06-25

### Added
- **Quit shortcuts** — `Cmd+Q` / `Ctrl+Q` quits muxel; a second `Cmd+Q` quits even
  while the close-confirm dialog is up.
- **macOS clipboard** — `Cmd+C` / `Cmd+V` copy and paste in terminal panes.

### Changed
- **Update dialog** — shows the release's full changelog rendered as markdown, in a
  bigger, resizable window.

### Fixed
- **Modal input passthrough** — clicks, scroll, and hover no longer fall through a
  dialog's backdrop to the panes behind it.
- **macOS agent detection** — reconstruct the GUI-launch `PATH` (Homebrew,
  `~/.local/bin`) so agents are found when muxel is launched from Finder/Dock, not
  only from a terminal.
- **Windows agent detection** — find agents installed as `.exe` / `.cmd` / `.bat`
  via `PATHEXT` (e.g. npm-shimmed `claude`).
- **Windows console flashes** — suppress the cmd-window flash from background
  `git` / `ssh` calls (`CREATE_NO_WINDOW`).
- **Windows stack overflow** — raise the main-thread stack to 8 MiB, fixing a crash
  when launching an agent.

## [0.0.2] — 2026-06-24

### Added
- **`Ctrl+T` / `Ctrl+Shift+T` clone the active pane** — a new tab or split spawns a
  fresh instance of whatever agent you're on (a shell from a shell, grok from grok)
  instead of the toolbar's "new agent" selector. Falls back to the selector if the
  pane has no matching preset.
- **"Git diff" in the project right-click menu** — open a project's working-tree
  diff directly.
- **Review-and-commit by file** — stage and commit individual changed files.

### Changed
- **Shell panes show their working directory** — the sidebar, tabs, and pop-out
  window title now show a shell's cwd instead of the raw `user@host:dir`. Agent
  titles are unchanged.
- **Clicking a desktop notification jumps to its pane** — raises muxel and switches
  to the project + pane that fired it.
- **Selecting a pane from the sidebar focuses its terminal** — you can type
  immediately instead of the pane only highlighting.
- **Richer git notifications** — push/pull/fetch/stash report the result detail, not
  just success/failure.
- **The file browser follows a newly created project.**
- **The main window has an explicit title** — fixes "Unknown" in the window switcher
  / taskbar (notably under the AppImage).

### Fixed
- **AppImage no longer poisons spawned build tools** — the AppImage runtime's env
  leakage (`APPDIR`/`APPIMAGE`/a self-referential `MAKE`/mount-path
  `PATH`/`LD_LIBRARY_PATH`) is stripped from shells muxel spawns, so cmake/make and
  friends build normally instead of relaunching muxel.
- **SSH connection test distinguishes a wrong remote path** from a generic
  connection failure.
- **Terminal no longer garbles during pane drags** — resize is deferred while a pane
  or divider is being dragged.
- **Remote-project button no longer clips** in a narrow sidebar.

### Project
- "Sponsor" button via GitHub Sponsors + Stripe (ProjectHax org).
- New README banner.

## [0.0.1] — 2026-06-24

Initial public release.

[Unreleased]: https://github.com/ProjectHax/muxel/compare/v0.1.7...HEAD
[0.1.7]: https://github.com/ProjectHax/muxel/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/ProjectHax/muxel/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/ProjectHax/muxel/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/ProjectHax/muxel/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/ProjectHax/muxel/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/ProjectHax/muxel/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/ProjectHax/muxel/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/ProjectHax/muxel/compare/v0.0.9...v0.1.0
[0.0.9]: https://github.com/ProjectHax/muxel/compare/v0.0.8...v0.0.9
[0.0.8]: https://github.com/ProjectHax/muxel/compare/v0.0.7...v0.0.8
[0.0.7]: https://github.com/ProjectHax/muxel/compare/v0.0.6...v0.0.7
[0.0.6]: https://github.com/ProjectHax/muxel/compare/v0.0.5...v0.0.6
[0.0.5]: https://github.com/ProjectHax/muxel/compare/v0.0.4...v0.0.5
[0.0.4]: https://github.com/ProjectHax/muxel/compare/v0.0.3...v0.0.4
[0.0.3]: https://github.com/ProjectHax/muxel/compare/v0.0.2...v0.0.3
[0.0.2]: https://github.com/ProjectHax/muxel/compare/v0.0.1...v0.0.2
[0.0.1]: https://github.com/ProjectHax/muxel/releases/tag/v0.0.1
