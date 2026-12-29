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

## Security

Whoever can use the panel can run commands as the user. So:

- A request must name this computer in `Host`: an IP address, its own names, or one
  from Settings. This stops DNS rebinding.
- Everything but a plain read, and every WebSocket, must have this panel's own
  `Origin`. A panel without a password is safe from other websites only because of
  these two, so nothing may be let past them.
- A session has two halves, and both must be shown for anything but an icon. Browsers
  send the cookie to every port of a computer, so other programs on it may see that
  one. The page keeps the key in its own storage, which only this address and port
  can read, and sends it as `X-Muxel-Key`, or as `?key=` for the live connection.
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
commercial one. `aws-lc-rs` must stay out of `Cargo.lock`: rustls panics when two
crypto providers are compiled in, and muxel uses `ring`.

`app/web/parity.rs` lists every palette command, confirmation, settings page and
shortcut, and whether the panel has it. A new one doesn't compile, or fails a test,
until it is in there. The panel is called a Preview while anything is `NotYet`.
