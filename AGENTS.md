# AGENTS.md

What an agent needs before working in this repository. Details are in [`docs/agents/`](docs/agents/); open the file for
the part you touch (table below) and don't load the rest.

## What EveryAI is

A **harness and orchestrator for every coding agent**: Claude Code, Codex, OpenCode, ACP agents and our own EveryAI
harness in one native workspace, with our workflows, checks, rewind and tools on top.

- **BYOK:** users bring their own keys and subscriptions. EveryAI spends nothing on a session it doesn't lead.
- **Local AI:** models on the user's computer run Chat and the EveryAI harness.
- Outside agents keep their **native feel**: their own modes, approvals and words.
- OpenRouter is plumbing, not the product. Billing is parked.

It is an alpha. Public docs: [README](README.md), [roadmap](docs/ROADMAP.md), [Code roadmap](docs/CODE_ROADMAP.md),
[architecture](docs/ARCHITECTURE.md), [contributing](CONTRIBUTING.md), [changelog](CHANGELOG.md).

## Rules (the owner's; don't break them)

- **Commits:** author as your own git identity (the owner's agents commit as `xuckless` with the GitHub noreply
  address). **No Claude or AI identifiers** anywhere in commits or PRs: no Co-Authored-By, no "Generated with", no
  session links. Claude is never added as a collaborator.
- **Branches:** `main` takes pull requests only, and each needs the owner's review. The owner works on a branch of their
  own (`everyai-revamp` so far). Collaborators branch off `main` and open a PR. One commit per finished phase or step.
- **Secrets:** never commit `.env` or keys; `.env.example` is the template. The OpenRouter and Anthropic keys live in
  the **repo-root `.env`**. Don't scrub history; a secret that got in is untracked instead.
- **Anole gaps** ([Anole](https://github.com/xuckless/anole) is the owner's Zig web framework): build the tooling in
  `backend-exp` first, then open a PR to `xuckless/anole` with a neutral description. **Ask the user before tackling any
  new gap** beyond the SSE client and migrations.
- **Prototype:** production guardrails aren't required yet. Large passes run best-effort: write blockers to `TODO.md`
  and move on.
- **Eval gate:** every prompt or tool-description change states its reason in the commit body and must not regress the
  live Code scenarios (`frontend/tool/agent_eval/`) or the SVG set (`frontend/tool/svg_eval/`). **Suspended by the owner
  since 2026-10-30** for the prototype phase: skip prompt tests and live evals. An agent asked to run an "EVAL GATE"
  returns at once with status `blocked` and summary "skipped by user (prototype phase)". Still state the reason.
- **Live model calls:** avoid them unless an item can't be built without one, such as a protocol spike.
- **Copying:** only permissive code (MIT, Apache, BSD), with an entry in `THIRD_PARTY_NOTICES.md`. Prompts are always
  rewritten in our own words. Never copy Anthropic's proprietary docx/pdf/pptx/xlsx skills. Don't copy code from Open
  WebUI, LobeChat, Cherry Studio or Dify, and don't depend on the Remotion or tldraw SDKs.
- **The user commits too.** New commits or a brief `.git/index.lock` from them are expected: retry, keep going, and
  never touch or revert their files. They may add items to `TODO.md` while you work: read it again before editing,
  change only your own item's line, and don't pick up the new items.
- **Long runs:** kill stray processes you started (servers, zig, flutter) and watch disk use. `.zig-cache` grows without
  bound; clear it when it is large.
- **Owner's files:** plans under `~/.claude/plans/`, the root `TODO*.md` files and `brand/` are local notes and assets,
  never committed. The task board is the GitHub Project.

## The repository

| Path | What |
|---|---|
| `frontend/` | The Flutter app: Code workspace, drivers, MCP host, workflows, Chat, artifacts, remote control |
| `frontend/packages/everyai_markdown/` | The streaming Markdown renderer |
| `backend-exp/` | The `/v1` server in Zig on Anole. Also ships inside the app for local models and own keys |
| `everycode/` | A Rust and Ratatui TUI over the same agents. It has its own [AGENTS.md](everycode/AGENTS.md); read that instead of the files below |
| `packaging/` | Linux packages, updater signing, the `get.everyai.dev` install scripts |
| `scripts/` | `dev.sh` (local backend and app), `launch.sh` (app against the deployed server) |
| `docs/` | Public docs, `docs/agents/` (these notes), `docs/research/` (old research), `docs/vault/` (a spec) |

In `frontend/lib/`: `app/` is the shell, router and quit; `core/` is shared (theme, UI kit, motion, processes, security,
network, database); `features/<name>/` holds `data/`, `domain/`, `ui/` and a `*_providers.dart`. Code is
`features/code/`. Stack: Flutter 3.47, Riverpod 3, Drift, go_router; Zig 0.17, Anole 0.5.1 with SQLite.

## Read this when you touch…

| You touch | Read |
|---|---|
| A `/v1` route, SSE event, tool schema, provider key, the relay, prompt caching, any backend code | [api-v1.md](docs/agents/api-v1.md), [backend-exp/README.md](backend-exp/README.md) |
| Any screen, the design system, settings, onboarding, navigation, the title bar | [app-ui.md](docs/agents/app-ui.md) |
| Chat, artifacts, figures, slides, exports, skills, memory, slash commands | [chat-and-artifacts.md](docs/agents/chat-and-artifacts.md) |
| Sessions, drivers, the MCP host, approvals, modes, forks, workflows, handoff, automations | [code-sessions.md](docs/agents/code-sessions.md) |
| Our own agent loop: prompts, tools, retries, compaction, LSP, MCP servers | [everyai-harness.md](docs/agents/everyai-harness.md) |
| The Board, the Plan lane, Race | [board.md](docs/agents/board.md) |
| The Preview, the browser tool, logins, the `app` tool, devices, desktop windows | [live-apps-and-browser.md](docs/agents/live-apps-and-browser.md) |
| Anything that starts, stops or lists a process, shells, quit | [processes.md](docs/agents/processes.md) |
| Ollama and other local servers, the bundled backend | [local-models.md](docs/agents/local-models.md) |
| Outside text, secrets, git on cloned repos, the vault | [security.md](docs/agents/security.md) |
| Versions, signing, updates, install scripts, servers, the web app | [releases-and-hosting.md](docs/agents/releases-and-hosting.md), [deploy](backend-exp/deploy/README.md) |
| Why something is the way it is | `rg` in [history.md](docs/agents/history.md), an archive; don't load it whole |

## Build, test, format

```sh
scripts/dev.sh macos                 # backend on :8080 + the app (also: web, ios-sim, ios, <device id>, e.g. linux)
scripts/launch.sh                    # the app against the deployed server; "build <target>" builds it unsigned

cd frontend
flutter pub get && flutter analyze
flutter test                         # or one file: flutter test test/features/code/board_test.dart
dart format -l 120 <changed files>   # the project's width

cd backend-exp
zig build run                        # http://localhost:8080, API docs at /docs; no .env needed
zig build test                       # unit tests and in-memory routes against a fake OpenRouter
zig fmt src

cd everycode
cargo build && cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt
```

- Run the checks for the part you changed. After touching imports in `frontend/lib/features/code/` also run
  `flutter build web --wasm`: unit tests don't catch a broken web build.
- The Markdown package has its own tests: `flutter test` in `frontend/packages/everyai_markdown`.
- Tests that need Deno skip without it: `frontend/tool/fetch_deno.sh` prints its path; pass it as `DENO_BIN`.
- After changing a Drift table, run `dart run build_runner build` in `frontend/`.
- After UI changes, rerun the README screenshots ([app-ui.md](docs/agents/app-ui.md)).
- There is no CI on pull requests. The workflows only build, so what you didn't run wasn't checked: say so.

## Decisions that shape everyday work

- **An account is optional** and sign-in is by email link only. The app must work signed out.
- **Users' provider keys go only to the bundled local server.** The hosted server refuses them. Nothing may fall back to
  the hosted server with a key or a local-model chat.
- **Billing stays off** (`BILLING_ENABLED`). Don't wire it back without the owner.
- **No model call of ours in a session an outside agent leads.** Its modes and approvals are its own.
- **Guardrails live in the tools**, in every mode, not in approval cards.
- **Lifecycles are explicit state machines**: a sealed type or enum with a diagram, checked transitions, and a
  generation number for late answers. No loose booleans.
- **Every process goes through `ProcessSupervisor`**, and "stopped" is shown only when it was verified.
- **Board agents have no count caps and no spend gates.** Workflows have no wall-time cap.
- **One EveryAI design on every OS**: `EveryTheme` tokens and kit widgets, no literal colours or font sizes, no
  per-platform styling.
- **The computer runs every Code session.** Phones, tablets and the web are remote controls.
- **Chat history stays on the device.**
- **System prompts and tool schemas are byte-stable** so provider caches hit. Volatile content goes last.
- **The vault is dev-only** until an external security review.

## Gotchas

- Plain `dart format lib` rewraps every file to 80 columns. Always pass `-l 120` and only your files.
- Code that reaches `dart:ffi` (flutter_pty, ffi packages) must sit behind a conditional import
  (`if (dart.library.ffi) '…_io.dart'`). `dart:io` compiles on the web; `dart:ffi` doesn't.
- `frontend/lib/features/code/code_providers.dart` has nearly 9,000 lines. Search it by symbol.
- Zig 0.17: `**` array repetition is gone (use `@splat` and concat), `std.ArrayList` is unmanaged, and handlers need the
  `(*App, *anole.Request)` parameters even when unused.
- Anole: `testing.Response.json(T)` takes no allocator; the test client type is
  `anole.testing.Client(anole.Server(App))`. `anole.client(req).fetch(url, .{ … })` is the convenience client; the core
  `http.fetch` with `.stream = true` streams.
- There is one `.gitignore`, at the root. Scope rules with a path prefix instead of adding nested files.
- The app's data is in the OS app-support folder under `dev.alidirect.everyai`. Rigs and tests must use a temp folder,
  never the user's.
- macOS is the daily driver. Windows and Linux builds have had little real use: don't claim they work without checking.

## Releasing

In short: bump `frontend/pubspec.yaml` (and its `+N`), `appVersion`, `TERMS-DEV.md`, the README badge, `docs/ROADMAP.md`
and `dev-builds.yml`; add a `CHANGELOG.md` section and a `releaseNotes` entry; tag `v<version>` on `main`; then publish
the draft release and bump the Homebrew cask by hand. Steps and traps:
[releases-and-hosting.md](docs/agents/releases-and-hosting.md).

## Keeping these notes true

- When you finish a step, correct this file and the matching `docs/agents/` file **in the same change**. State how
  things are now; delete what stopped being true instead of adding a correction below it.
- Add one short dated line at the end of [history.md](docs/agents/history.md) per finished step. No play-by-play: git
  has it.
- Keep this file under 250 lines and 14 KB. Every agent loads it, and EveryAI's own harness reads at most 32,000
  characters of instruction files. Detail belongs in `docs/agents/`.
- `CLAUDE.md` is a local, gitignored symlink to this file, for Claude Code. Create it with `ln -s AGENTS.md CLAUDE.md`;
  never commit it or turn it into a copy.
- What comes next is in [docs/ROADMAP.md](docs/ROADMAP.md) and [docs/CODE_ROADMAP.md](docs/CODE_ROADMAP.md). Keep them
  current too.
