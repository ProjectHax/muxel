# The web panel

`crates/muxel-web` serves the open workspace to a browser. The desktop app stays
what runs everything: a browser is one more viewer of it, with a selection of its
own. The page is in `crates/muxel-web/ui`, the app's side in
`crates/muxel/src/app/web`, the pure rules in `muxel-core/src/web.rs`, and its files
in `muxel-store/src/web.rs`.

## Two servers in each window

Every muxel window is a process, and all of them share one port.

- **`window`** answers for the workspace that window has open, on a random loopback
  port. It writes that port and a token to `web.json` in the workspace's folder,
  readable only by the user.
- **`gate`** listens on the port from Settings, in the window that holds
  `web/port.lock`. It does TLS, signing in and the page, and passes
  `/w/{workspace}/…` on to the window that has that workspace open. When the window
  with the port closes, another one gets the lock and starts its gate. Browsers
  connect again, still signed in.

The two prove to each other that they know the token without sending it: each request
carries a nonce and a SHA-256 proof, and so does the answer. A stale `web.json` whose
port some other program took over gets nothing from either side.

## The connection

One WebSocket for each browser.

- **JSON text** carries commands (`FromPage`) and state (`ToPage`). The types are in
  `proto.rs`. State comes in topics; a topic is sent again only when it changed.
- **Binary frames** carry terminals: a kind (0 is a new screen with its size, 1 is
  output), the feed's number, then the bytes.
- A browser says how much it drew. With 1 MiB unconfirmed the feed waits, and a viewer
  that falls too far behind gets a new screen instead of what it missed. The program
  in the pane is never slowed down.

A terminal starts with a snapshot written as escape codes
(`muxel-terminal/src/snapshot.rs`), taken under the lock that parsing holds, so no byte
is missed or repeated. xterm.js must never answer a query itself, because muxel does
already and the reply would be typed into the agent (`ui/src/answers.ts`). It must also
agree with muxel on how wide characters are, so `ui/src/widths.ts` is generated from
the same tables.

Whoever used a pane last decides its size. A browser takes it with `TakeSize`; typing
or clicking in the pane on the desktop takes it back, and so does the browser leaving.
Until a browser takes it, the pane has the other screen's size, and its letters are only as
large as it takes to fit.

**The size of the letters** is each device's own (`ui/src/letters.ts`): 13 px, 11 px on a
phone, or what was chosen there in Settings or with two fingers. It is for terminals, files
and diffs, which have it as `--code-size`. The desktop's size and zoom are never sent, for
they are for its own screen. It is kept in the cookie `muxel-text-size`, which the server
sets once more with the page, because Safari forgets what a script has set after a week.
Relayed pages don't get it (`cookies_for_page`).

A phone shows one pane, and takes its size when that is opened, when the page comes back
to the front and after a lost connection (`TerminalView` in `ui/src/panes.tsx`).

**A phone's keyboard** lies over the page on an iPhone, and only `visualViewport` tells.
`ui/src/screen.ts` turns that into `--free`, `--free-top` and `--free-below`. Whatever is
`fixed` has to use them (`over-page` in `ui/src/style.css`), or it ends up behind the keys.
A text field with letters under 16 px makes an iPhone zoom in, also xterm.js's hidden one.
A file is therefore opened for reading on a touch screen, with the device's letters, and
**Edit** makes it a field with larger ones (`Code.writing`).
xterm.js gives its layers a `z-index`, so what holds a terminal is `isolate`; without that
they take the touches meant for the buttons over it. A page's swipe needs `touch-action`
on the element that scrolls, or the browser takes it for its way back.

**Scrolling back.** Only programs without the mouse are scrolled in the page. Others get
wheel reports, as on the desktop. A finger turns the wheel too (`ui/src/touch.ts`), and
waits for the program to draw before the next turn, for how far one goes is the program's
to decide: five rows in tmux, one in Claude Code. Whether a program is scrolled back can
only be read off the screen: tmux writes `[15/281]` at the top right, Claude Code names the
key that goes to the end. Copy mode would take what is typed as its own keys. So if a
viewer's wheel started it, `TerminalSession::viewer_types` first turns the wheel down to
the end, which leaves it. Copy mode that somebody started with tmux's keys stays.

**An agent's question** is read off its screen by `control::choices_on`, and only while the
agent counts as blocked and the question is surely its own. It is sent with the pane's
status. `Choose` names the question and the choice as they were shown, and is refused if
the screen has something else by then. A choice with a number is typed. For the others muxel
presses an arrow key, waits until the cursor has moved, and presses Enter only once it is on
the right one.

## Doing things for a browser

A command (`app/web/act.rs`) goes through the same code as the desktop's own button.
Two things keep the browser and the desktop apart, and both hang on
`MuxelApp::on_behalf_of`:

- **Focus.** While `asker()` is set, nothing may move the desktop's focus, active
  project or windows. The functions that would (`focus_instance_with_reason`,
  `speak_to`, `place_and_spawn` and a few more) look at it. Work that goes on later
  has to keep `asker()` from before and do the rest in `on_behalf_of` again.
- **Questions.** Each browser has its own place for an open question, which takes the
  place of the desktop's while the app acts for it. So `request_confirm` asks whoever
  started it, and `run_confirm` acts on the answer. An answer names the question it is
  for; one that changed meanwhile is asked again.

What has no question of its own there is not asked on the desktop instead, where it
would take the keyboard: a worktree with work in it is kept (`keeps_for_browser`), and a
name for an untitled file is refused with a note in the notifications.

A task from a shared library shows its prompt before its first run, and again when it
changed. On the desktop that is a dialog of its own, for a browser it is
`ConfirmAction::RunSharedTask`.

A command that opens a pane answers with its id, and the browser goes there. That pane
starts in the browser's size.

The gate has the list of workspaces, for a page that isn't in one yet. `POST
/api/workspaces` makes one, `DELETE /api/workspaces/{id}` deletes one that no window has
open, and `POST /api/workspaces/{id}/open` opens one that is in the list in a window of
its own. The page then asks for that list until the new window is there.

Work that goes on after that, such as git, takes the answer along: `when_done()` hands
out what tells the browser, and it is told when the work is over. How it went is in the
notifications either way; the page shows those with its own `browser` for a moment.

## Asking, and files

What is large, or only wanted now and then, doesn't go over the live connection
(`muxel-web/src/files.rs`, `ui/src/look.ts`):

- **`POST /w/{workspace}/ask`** takes an `Ask` and answers with the `Told` of the same
  name, or with 422 and why not. Answers have an `ETag`, so a page that asks again every
  few seconds is only sent what changed. Nothing is asked for a page that isn't shown.
- **`GET /w/{workspace}/file`** sends a file's bytes, always as a download. The page
  makes a picture or a PDF of them itself, with a type it picked.
- **`POST /w/{workspace}/upload`** makes a new file in a project, or keeps one for an
  agent and pastes its path into the terminal. Nothing that exists is replaced.

A view that shows something the app has asks for it every few seconds, and again right
after a command that may have changed it (`touches` in `ui/src/session.ts`). What the app
only has while its own window shows it, such as every project's reminders, is read
anew when the first browser looks (`app/web/logs.rs`).

What Settings and the Workflows view edit is a draft on the page (`ui/src/drafts.ts`).
`SaveItem` carries the item as it was and as it is now, and the app refuses it if the
saved one is no longer what it was. Secrets never go to the page: `Ask::Password`
says only whether a password is saved, and what is in `self.cloud` is never serialized,
only copied field by field into the types of `proto/tasks.rs`.

An editor pane on the page is its own editor. It shares only the file with the
desktop's: `Ask::Open` gives the text with a version, and `Ask::Save` says which one its
text was made from. If the file holds something else by then, nothing is written and the
page shows the choice between the two.

## Pages of this computer

`muxel-web/src/relay.rs` passes on what a program on this computer serves for it alone.
`POST /api/relay` with such an address answers with a port, one of the eight right above
the panel's. The page shows `https://{same host}:{that port}/…` in a frame. Which page a
port is for is only ever said over the panel's API, never by a request to the port. The
one that nobody used for the longest time makes room for a ninth.

The pages themselves aren't changed. A link in one that spells out `http://localhost:…`
goes past the relay, so it works only in a browser on this computer.

- To the browser, another port is another origin: the page in the frame can't read the
  panel or its storage. It is the same *site*, though, so it shares the panel's cookies
  and `SameSite` doesn't keep it out. That is why half a session isn't enough for
  anything, why the relay takes those cookies out both ways, and why one relayed page may
  only have links to another.
- What an origin has stored, cached or still open stays with it when something else gets
  the port. `web/ports.json` (`ports.rs`) remembers what each port was for: a page gets the
  port it had, a port of a page never becomes the panel's nor the other way round, and one
  goes to another page only when there is none left that no page has had. The browser is
  then told to clear it first. Nothing relayed is cached. When the panel moves to another
  port, every browser is signed out.
- It connects only to loopback addresses, checked on the address and not on the name,
  and refuses the panel's own ports.
- Every request needs a session's cookie. Requests that another site makes are refused,
  and so are changes and WebSockets whose `Origin` isn't this port's. Browsers say where a
  request is from only over HTTPS or on this computer; over plain HTTP from another device
  only the cookie being `SameSite=Strict` stops another site's reads, and nothing does
  without a password.
- `Host`, `Origin` and `Referer` become those the server expects, and `Location` and
  cookies those of the port. Its rules for who may frame it are replaced by "the panel".
- A service worker is refused. It would go on answering when the port is another page's.

## Sound and speech

The browser has the speakers and the microphone, muxel decides everything else.

- A browser says which pane it looks at (`LookAt`), and `app/web/alerts.rs` has an
  `AlertGate` for each. It sends `Chime` and `Notify`; whether to ring or show them is
  that browser's own setting, in its storage. `GET /w/…/sound/{sound}` has the sound.
- `Ask::Reply` has an agent's last reply in pieces. With a voice of muxel's, each piece
  goes to `POST /w/…/speech` for a WAV; with the system's, the browser reads it.
- `POST /w/…/dictate` takes what was said as plain samples (one channel, 16 kHz, 16
  bits). The words are typed into the pane by muxel, so they pass the same checks as on
  the desktop, or are given back for a text field.

## Words

The page asks `/words.json` for muxel's language before it shows anything. What it says
is always `t("…")` with the English in place, which `scripts/translate.py` collects
along with the app's. A test fails for anything else in `t(`.

## Security

Whoever can use the panel can run commands as the user. So:

- With a list of who may connect (`allowed` in `web.toml`), everybody else's connection is
  closed before anything is read from it, on the relay's ports as well. This computer
  itself always may. An entry that can't be read stops the panel: leaving it out could
  leave an empty list, which lets in everybody. It goes by the address that connects, so
  behind a proxy that is the proxy's.
- A request must name this computer in `Host`: an IP address, its own names, or one
  from Settings. This stops DNS rebinding.
- Everything but a plain read, and every WebSocket, must have this panel's own
  `Origin`. A panel without a password is safe from other websites only because of
  these two, so nothing may be let past them.
- A session has two halves, and both must be shown for anything but an icon or a relayed
  page. Browsers
  send the cookie to every port of a computer, so other programs on it may see that
  one. The page keeps the key in its own storage, which only this address and port
  can read, and sends it as `X-Muxel-Key`, or as `?key=` for the live connection.
- Nobody can hold a connection for good: a request has ten seconds to arrive, what is sent
  has a minute to be taken, and each address has only so many places. Read a request's body
  only after checking who sends it.
- The password is stored as an Argon2id hash, and sessions as hashes of their two
  halves. Guessing is slowed down for each address. Changing the password ends
  every session, and connections that are open are checked again every two seconds.
- Without a password the panel stays shut until the user has said on the desktop who
  may do without: this computer, or the network, too. That answer is in `web.toml`, so
  losing the file with the password doesn't open the panel.
- A password doesn't keep out programs that run as the user: they can read the files
  that muxel's windows find each other by. Settings says so.
- The certificate authority muxel makes can sign only for servers, with this computer's
  names or private addresses. Its key never leaves the data folder. A device gets it
  over a connection it can't trust yet, so Settings shows its fingerprint to compare.
- The panel's own settings, outside control and the Cloud account can't be changed
  from a browser.
- Never serve a project's file as a page from the panel's address: it would run with
  the panel's rights. For the same reason Markdown is not put into the page as HTML:
  `ui/src/markdown.tsx` makes elements itself, from a list of what may be.

## Working on it

`dist` is the built page and is committed, so building muxel never needs Node. After a
change in `ui/`:

```sh
cd crates/muxel-web/ui
npm ci --ignore-scripts
npm run check && npm test && npm run build
```

muxel has `dist` built in, debug builds too, so build muxel again to see it. CI builds
the page again and fails when `dist` differs. After a change to `proto.rs`, or an
update of the `unicode-width` crate, generate the TypeScript side again:

```sh
MUXEL_WRITE_TYPES=1 cargo test -p muxel-web
```

Everything bundled must have a permissive licence, since muxel is also sold under a
commercial one. The build stops at any other (`ui/licenses.ts`), and writes the notices
that those licences ask for to `dist/licenses.txt`. The page links to it at the end of
Settings. Code copied into `ui/src` by hand isn't in there by itself.

`aws-lc-rs` must stay out of `Cargo.lock`: rustls panics when two crypto providers are
compiled in, and muxel uses `ring`.

`app/web/parity.rs` lists every palette command, confirmation, settings page and
shortcut, and whether the panel has it. A new one doesn't compile, or fails a test,
until it is in there.

## What the panel has of each part of `FEATURES.md`

A change to one of these belongs in the panel too, or in the last column.

| Section | In the panel | Only on the desktop |
|---|---|---|
| Panes & layout | Splits, dividers, dragging, swapping, maximizing, the bar of views. The size of a terminal is that of whoever used it last | The border style of panes |
| Tabs | All of it | |
| Pop-out windows | Panes in them are listed and used like others | Putting a pane in a window of its own and back |
| Agents | Presets, launching, importing, restarting, sending to all of them, dictation, reading aloud, memory, accomplishments, reminders | The spoken wake command, choosing voices and speech recognition |
| Skills | All of it | |
| Agent status | Labels, colors, the next one that needs you, auto-continue with a message for each pane | The default message of auto-continue |
| Git worktrees | All of it. Closing the last pane keeps a worktree with work in it, for the question what to do with it is the desktop's | |
| Runners, Snippets, Loops | Running and editing, shared ones too | |
| Workflows | Cards, runs, reviews, the editor | |
| Chat | All of it, with dictation | A window of its own, preferences |
| Team libraries | Adding, syncing, sharing, copying | |
| Cloud sync & teams, Tasks | Tasks, and what the team is working on | The account, teams, what is synced, exporting |
| Built-in browser | Pages of this computer beside the panes; other sites in a tab of their own | Pages that are in a pane of the layout |
| Notifications | The list; sounds and the system's notifications for each browser | Which alerts there are, their sounds and volume, the tray, the developer console |
| Outside control | | All of it |
| Terminal | Colors, mouse, links, searching, scrolling back, pasting pictures and files | Fonts and other preferences |
| Editor & tools | Files, diffs, Markdown, pictures, PDFs, finding in files | Showing an HTML file as a page: it would run with the panel's rights |
| Sidebar & projects | Adding, renaming, ordering, colors, git, startup agents | Projects on other monitors, full screen, showing a file in the file manager |
| Remote development | Hosts, identities, remote projects, scanning a host, reconnecting, passwords and changed host keys | Starting a pane that arrived through a shared layout and isn't running: its command is shown there first, as is a file such a pane waits to open |
| iOS companion | | It connects over SSH |
| Workspaces & persistence | Making, opening, switching and deleting | |
| Settings & theming | What the user made: agents, tasks, hosts and so on; the desktop's theme and shortcuts | muxel's preferences and the panel's own settings |
| Localization | The desktop's language | Choosing it |
| Platform & distribution | Updating | Installing tmux, session diagnostics |
