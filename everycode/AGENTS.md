# AGENTS.md: everycode

everycode is a terminal workspace for the coding agents you already run: Claude Code, Codex, OpenCode, Antigravity and
any ACP agent. Rust and Ratatui, one binary. The rules of the repository's [AGENTS.md](../AGENTS.md) apply here too
(commits, secrets, copying); this file adds what is particular to everycode.

## Rules

- **Stay thin.** No agent loop, no provider client, no LSP, no text editor, no Gemini CLI. Harnesses do the work;
  everycode shows it and steers it. Code and diffs are read-only here; editing opens `skink` or `$EDITOR`.
- **Harnesses keep their own words.** Models, modes, efforts and commands pass through as the harness names them.
  `None` means "its default". Never invent a list a harness could have told us.
- **As good as a GUI.** Everything works by mouse and by keyboard, every area has a right-click menu, and it works the
  same over SSH. Nothing slow runs on the interface thread (`jobs.rs`).
- **Never lose the user's words.** A message that can't go out is back in the input. A stop or a failure holds the
  queue; it doesn't drop it.
- **Never touch real files silently.** Context links only point at things that exist and never replace a real file.
  Transcripts of other programs are read, never written.
- **Port before inventing.** [Skink](https://github.com/xuckless/skink) for terminal interface pieces, T3 Code for
  adapter behaviour, OpenCode for layout. Permissive code only, credited in the file's header and in
  `../THIRD_PARTY_NOTICES.md`.
- **Code style:** the `caveman-code` skill. Tables over branches, one enum per lifecycle, no single-use helpers, no dead
  code. `unsafe` is forbidden.
- **Tests** never touch the real home folder, a real harness or the network. Extend a table before adding a test.
- **Commits** are small, with a short message that says what changed.

## Crates

| Crate | What | Start at |
|---|---|---|
| `ec-context` | Harness files on disk: detection, the shared store and its links, past sessions, handoff briefs, preferences | `lib.rs` |
| `ec-harness` | The contract every harness is driven through, and the adapters | `lib.rs`: its five rules are what the interface relies on |
| `ec-proc` | Every process everycode starts, and its end | `lib.rs`: start programs only with `command` or `Part` (clippy enforces it) |
| `ec-tui` | The interface | `lib.rs`, then `app.rs` |
| `ec-cli` | The `everycode` command | `args.rs` |

In `ec-tui`, state and drawing are apart:

- `session.rs` folds `HarnessEvent`s into one conversation: turn phase, queue, open requests, entries. No drawing.
- `transcript.rs` lays entries out as `Row`s, caches them, and does scrolling, selection and clicks.
- `tab.rs` is a session plus what is open around it. `app.rs` holds the tabs and performs `Action`s; `input.rs` decides
  who gets a key or a click; `view.rs` draws and records each clickable area in `App::hits`.
- `rail.rs` and `board.rs` show all agents; both are drawn from `App::cards()`.

## Where to add things

| To add | Edit |
|---|---|
| A command | A row in `COMMANDS` and an arm in `App::run`. The palette, completion, menus' key hints and help follow |
| A key | A row in `BINDINGS` (`action.rs`) |
| A menu entry | `menubar.rs` or `context_menu.rs`; it carries an `Action` |
| A harness | An adapter that keeps the contract, a row in `adapter_for`, detection in `ec-context` |
| A command-line flag | A row in `args.rs`; the help is made from it |

## Check

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace     # or cargo test --workspace
```

To try it without touching your own setup, give it another home: `HOME=$(mktemp -d) cargo run -- --no-sync`. Harnesses
won't be signed in there. A real prompt spends the user's quota, so ask first.
