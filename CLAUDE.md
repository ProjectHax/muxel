# CLAUDE.md

## What muxel is

muxel is a GPUI-based multi-agent terminal multiplexer (built on Zed's GPUI +
gpui-component): a tiled, tabbed workspace for running coding agents (Claude,
opencode, Amp, …) and shells side by side, with first-class git worktrees, agent
status tracking, and notifications. See `FEATURES.md` for the full feature list.

It's a native desktop GUI app (not a TUI) — each pane embeds a real terminal
emulator running a PTY child process.

## Architecture

Cargo workspace; the main crates (they depend downward only):

- `crates/muxel-core` — the **pure** domain model: the pane layout tree
  (`PaneNode`), agent presets (`AgentPreset`), worktree naming, tmux arg helpers,
  and the persisted `Workspace` / `Project` / `Instance` / `Settings` types. No UI,
  no I/O — fully unit-tested. Most logic that *can* live here, should.
- `crates/muxel-store` — persistence: workspaces, `workspace.json`, and settings,
  loaded/saved under the platform config/data dirs (XDG on Linux).
- `crates/muxel-terminal` — the PTY child + `alacritty_terminal` emulator
  (`TerminalSession`, `session.rs`), its GPUI view + custom paint element
  (`TerminalView`/`TerminalElement`, `view.rs`/`element.rs`), and agent status
  detection (`AgentStatus`, `classify`).
- `crates/muxel-web` — the web panel's server and its page (`ui/`, TypeScript; built
  into `dist`, which is committed). No GPUI. Read `docs/web-panel.md` before changing
  it, above all its security rules.
- `crates/ztracing` — a few lines in place of Zed's GPL-licensed crate of that name,
  which `gpui` asks for; see its `lib.rs`.
- `crates/muxel` — the GPUI application (`app.rs`, the large `MuxelApp` entity):
  window, sidebar, toolbar, pane rendering, settings UI (`settings_view.rs`),
  editor (`editor.rs`), git/tmux side effects (`integrations.rs`), and embedded
  assets (icons, themes) wired up in `main.rs`.

`ios/` — a separate **Swift/SwiftUI iOS companion app** (remote-only; peers with
desktop muxel over SSH/tmux). It is **not** a cargo crate — the `cargo` gate does
not build it. It re-implements a versioned slice of `muxel-core`'s *remote protocol*
(tmux session naming, `RemoteLayout` `.muxel/workspace.json`, `classify`/markers); if
you change those Rust contracts, update the matching Swift port. See `ios/README.md`.

### Key concepts

- **Pane tree** — a project's layout is `Option<PaneNode>`: `Leaf(LeafData {
  tabs: Vec<Uuid>, active })` (a tab group) or `Split { direction, sizes,
  children }`. Mutations (`split`, `add_tab`, `move_tab_to`, `move_into_split`,
  `move_pane_beside`, `remove`, …) are pure functions in `pane.rs` with tests.
- **Instance vs terminal** — an `Instance` is persisted metadata (id, program,
  worktree, …); the live `TerminalView`/PTY is owned by the app, keyed by instance
  id in `MuxelApp.terminals`. Runtime-only state (e.g. `AgentStatus`) is **not**
  persisted.
- **Back-compat persistence** — every new field on a persisted struct gets
  `#[serde(default)]` so older `workspace.json` / settings still load.
- **Adding a built-in preset** — bump `PRESET_SEED_VERSION` **and** add an
  `if self.preset_seed_version < N` step to `Settings::seed_builtin_presets`
  (`muxel-core/src/lib.rs`) that adds just the new preset, by name and only if it's
  missing (Muse Code's v18 step is the model). Bumping alone only reaches installs
  older than v17: earlier catch-ups are deliberately not replayed, so a user's
  deleted presets and edited fields survive the upgrade.
- **Web panel parity** — a new palette command, `ConfirmAction`, settings section or
  shortcut needs an entry in `crates/muxel/src/app/web/parity.rs`: the panel has it,
  or leaves it to the desktop for a reason. Anything else a user can do goes in the
  table in `docs/web-panel.md`.
- **GPUI patterns** — render builds an element tree with `div()…`; handlers use
  `cx.listener(|this, ev, window, cx| …)`; the terminal is a custom `Element`
  (manual layout/paint). Mouse `on_drag_move` fires for all listeners — guard with
  `ev.bounds.contains(&ev.event.position)`.
- **Native webview overlay rule** — browser panes (`browser.rs`) are native child
  windows that draw ABOVE all gpui content. `MuxelApp::any_overlay_open` must list
  **every** modal/palette/menu/drag flag; when you add a new overlay, add its flag
  there or the webview will float over it.

## Building & testing a feature

cargo is installed via rustup (`~/.cargo/bin/cargo`).

Run this gate after any change, and fix everything before considering it done:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings   # warnings are errors
cargo test --workspace                                   # unit/integration tests
cargo build -p muxel                                     # the GUI binary
scripts/check-secrets.sh --all                           # secret scan (.betterleaks.toml)
```

- **Where tests go** — pure logic in `muxel-core` (pane ops, worktree, presets,
  settings seeding) is unit-tested there; prefer extracting decision logic into
  pure, testable functions (e.g. `classify` in `view.rs`). `muxel-terminal` has
  integration-style tests that spawn a real PTY.
- **gpui `#[test]` gotcha** — in a file that does `use gpui::*`, `#[test]`
  resolves to gpui's attribute macro. In test modules, import only what you need
  (`use super::{Foo, bar}`) instead of `use super::*` so the built-in `#[test]` is
  used.

### Verifying GUI changes

Unit tests can't see the UI, so for anything visual:

- **Smoke test** (does it launch without panicking?) — run the binary against an
  isolated workspace for a few seconds; "ok" means it stayed up:

  ```sh
  s=$(mktemp -d)
  ./target/debug/muxel --user-data-dir "$s" >/dev/null 2>&1 & pid=$!
  sleep 5
  if kill -0 $pid 2>/dev/null; then echo ok; kill $pid; else wait $pid; echo "exited early: $?"; fi
  rm -rf "$s"
  ```

  `--user-data-dir DIR` puts settings in `DIR/config` and state in `DIR/data` on
  Windows, macOS and Linux. Panes inherit `MUXEL_USER_DATA_DIR`; from outside,
  use `muxel --user-data-dir "$s" ctl …`. Preset environment variables cannot
  replace the isolated root or control policy. Browser website data persists
  beneath the root on Windows. AppImage cleanup must preserve the selected root
  even beneath or alongside its mount; isolated macOS/Linux browser views use
  nonpersistent storage that ends with each view. Isolated ctl refuses a foreign
  `MUXEL_CONTROL`. Linux helper failures refuse links, presets and restored
  browser panes without opening the system browser. Local tmux panes require
  tmux 3.2+ for per-session isolation;
  older versions show an upgrade error without launching a fallback shell.
  Retrying the pane after upgrading tmux probes support again.

- **Interactive** — `scripts/dev.sh` runs muxel against an isolated sandbox
  (`.muxel-dev/`) so testing never touches the real workspace. A fresh workspace shows
  the first-run welcome dialog; accepted-terms / window geometry / layout live
  under the sandbox's data dir. Args go to cargo (`--release`); anything after `--`
  goes to muxel. It passes `--user-data-dir .muxel-dev` on every OS (Windows via
  Git Bash). Agent login/config and project-local files retain their usual paths.
- State each visual behavior that needs a human's eyes — the harness can build and
  smoke-test, but can't see colors/layout.

## Licenses of dependencies

muxel is also sold under a commercial license, so a dependency must be permissively
licensed. After any change to `Cargo.lock` other than muxel's own version, run
`python3 scripts/licenses.py`, which refuses other licenses and writes
`crates/muxel/assets/licenses.txt`. CI fails when that file is out of date. The web
panel's page has its own list, written by its build.

## Features doc

`FEATURES.md` (repo root) is the canonical catalogue of user-facing features.
**When you add or change a user-facing feature, update `FEATURES.md` in the same
change** — add or edit its entry under the right category (sentence or two each;
add a new `##` category if none fits).

## Releasing

A release is a version-bump commit (`Cargo.toml`, `Cargo.lock`, and a
`CHANGELOG.md` entry) followed by a `vX.Y.Z` tag, which
`.github/workflows/release.yml` builds. **Before the bump commit, run the
translation script** and commit the catalogs it updates:

```sh
python3 scripts/translate.py   # needs the `claude` CLI; translates only new strings
```

The release workflow refuses to build a tag whose catalogs are incomplete
(`translate.py --check`), so skipping this means deleting and re-pushing the tag.

## Git commits

- Never put personal email, phone, home paths, API keys, or session URLs in commits.
- Run `scripts/check-secrets.sh --staged` (or wire it into a `pre-commit` hook) to catch leaked credentials before committing; CI runs `scripts/check-secrets.sh --all` with `.betterleaks.toml` (Betterleaks v2).
- Do not append `Claude-Session:`, `Co-Authored-By:`, or other attribution trailers unless I explicitly ask.
- Before committing, run `git config user.email` and confirm it is the project's intended commit identity (not a personal address).
- Commit messages: subject + body only — no tooling metadata or session links.
