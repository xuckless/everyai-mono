# AGENTS.md — `everycode` working rules & coding principles

`everycode` is a thin Rust + Ratatui orchestration CLI/TUI for distributed coding
harnesses (Claude Code, Codex, OpenCode, ACP agents). It lives inside
`everyai-mono/everycode/` and inherits all repo-root rules from `../AGENTS.md`
(especially commit hygiene: no AI identifiers in commits or PRs, and permissive
MIT/Apache/BSD code only with entries in `THIRD_PARTY_NOTICES.md`).

## Core Coding Principles (non-negotiable)

1. **Use the `caveman-code` coding skill.**
   Write direct, minimal, high-signal Rust. No speculative abstractions, no
   boilerplate layers, no dead code, no bloat.
2. **Port first — look at the reference code and follow its logic.**
   Do not reinvent solved UI or orchestration mechanics from scratch. Inspect
   the proven implementations first and port their logic cleanly into Rust:
   - **Skink** (`/home/xuckl/Dev/skink`, MIT/Apache-2.0):
     - Context-aware right-click menus (`crates/skink-ui/src/context.rs`, `menu.rs`)
     - Tabs, splits, and pane management (`tabs.rs`, `splits.rs`, `panes.rs`)
     - Top bar, menus, and chrome (`menu.rs`, `title.rs`, `screen.rs`)
     - Inline diffs, review hunks, and code view (`aiview.rs`, `gitui.rs`, `review.rs`, `view.rs`)
     - Pickers, themes, and OSC-52 SSH clipboard (`picker.rs`, `theme.rs`, `clip.rs`)
     - Wire-agnostic `AgentController` vocabulary and ACP client (`crates/skink-ai/src/agent.rs`, `acp/`)
   - **OpenCode** (MIT):
     - Overall TUI layout (chat stream, composer, status bar, side drawer)
     - Start-a-new-chat home screen
     - The way a new tab/session starts (backed by Skink's tab bar)
   - **T3 Code** (MIT):
     - Thin orchestration wrappers around existing ADEs/harnesses (Claude Code, Codex, OpenCode, ACP)
     - Normalized controls for `model`, `effort`, `mode`, `usage`, approvals, and session lifecycle
3. **Keep it thin.**
   - Do **not** build an agent loop, tool-execution engine, LSP, DAP, Lua
     scripting, or full rope text editor.
   - Wrap the harnesses you already run; unify only what actually matters:
     1. One chat & control bar (`model`, `effort`, `mode`, `usage`, approvals).
     2. One canonical store for **contexts, memories, skills, notes, plans, and
        scratchpads**, projected into each harness via **shallow symlinks** (never
        manual file copying; repo-local shims go into `.git/info/exclude`).
     3. Read-only cross-harness **previous-chat recall** (search/handoff from
        native transcript directories without converting session schemas).
4. **Wire context-aware right-clicks everywhere.**
   Right-clicking any region must open a focused, context-aware menu:
   - Tab bar: new tab, duplicate/fork, close, close others, switch harness
   - Chat message / code block: copy (OSC-52), copy code, open in diff/code view,
     send to another harness, save to memory/scratchpad
   - Tool / diff row: expand/collapse, view full diff, open file, approve/reject
   - Context / memory / skill item: open, edit, reveal symlink target, toggle/resync
   - Composer: paste, attach file/context, insert recall handoff, clear
5. **Make a TUI that is in no way worse than a GUI (Skink's ideology).**
   - First-class mouse support (click, scroll, drag selection, clickable top bar
     and tabs, right-click menus).
   - Zero modal friction: standard keys (`Ctrl+C`, `Ctrl+V`, `Ctrl+Z`, `Ctrl+W`,
     `Ctrl+T`, `Ctrl+Q`).
   - Crisp diffs and syntax-readable code views.
   - Single fast native binary that works identically locally and over SSH.
6. **Rust discipline (from Skink).**
   - `unsafe_code = "forbid"` across the workspace.
   - `cargo clippy --workspace --all-targets -- -D warnings` must stay clean.
   - Keep binary size and startup latency small; avoid heavy transitive crates.
7. **Commits: small, incremental, and clean.**
   - Commit work incrementally — small commits are encouraged (one logical
     change per commit).
   - Commit messages must be small and functional (short, direct summary of
     what changed; no filler).
   - Never write session links, attributions, `Co-Authored-By`, "Generated
     with", or any other AI identifiers or metadata in commits or PRs.

## Crate Map

- `crates/ec-context`: canonical `~/.everycode/` + `.everycode/` store, shallow
  symlink sync/status, `.git/info/exclude` management, read-only cross-harness
  transcript recall.
- `crates/ec-harness`: thin harness adapters (Claude Code, Codex, OpenCode, ACP)
  behind one normalized controller/event interface (`model`, `effort`, `mode`,
  `usage`, approvals).
- `crates/ec-tui`: Ratatui UI combining Skink's GUI-grade terminal chrome
  (tabs, top bar, menus, context-aware right-clicks, diffs/code view, pickers,
  themes, SSH clipboard) with OpenCode's chat & new-chat layout.
- `crates/ec-cli`: `everycode` binary (`everycode`, `sync`, `status`, `recall`).
