# everycode — Engineering Spec & Implementation Roadmap

> **What `everycode` is:** A thin Rust + Ratatui orchestration CLI/TUI for
> distributed coding harnesses (**Claude Code**, **Codex CLI**, **OpenCode**,
> **Antigravity / ACP**). One native-grade terminal workspace that unifies
> harness controls (`model`, `effort`, `mode`, `usage`, approvals), projects
> shared contexts/memories/skills/notes/scratchpads via **shallow symlinks**,
> and enables one-click **cross-harness session handoff**.

---

## 1. Honest Engineering Assessment

### Why this can actually beat existing ADEs
1. **The real pain today isn't "running an agent" — it's fragmentation.**
   Power users bounce between Claude Code, Codex, OpenCode, and Antigravity in
   the same repo. Every harness has its own instructions file, skills folder,
   memory directory, scratchpad, and session log. Solving that with **shallow
   symlinks + read-only recall** gives immediate daily value even before the TUI
   opens.
2. **You already own the hard 70% of a GUI-grade TUI.**
   [Skink](/home/xuckl/Dev/skink) (MIT/Apache-2.0) already solved Ratatui mouse
   hit-testing, context-aware right-click menus, top menu bar + dropdowns,
   tab bar, split panes with draggable dividers, fuzzy pickers, themes, git
   diffs, OSC-52 SSH clipboard, and a wire-agnostic ACP client. Starting from
   Skink's proven primitives + OpenCode's chat layout + T3 Code's thin adapter
   design beats any Electron/web ADE on speed, SSH usability, and focus.
3. **Shelling out to `skink` (or `$EDITOR`) keeps `everycode` razor-thin.**
   Not embedding a rope editor, LSP, DAP, tree-sitter WASM, or Lua runtime
   cuts ~80% of the code and maintenance tax while keeping editing better than
   any embedded textarea.

### The 3 traps that will kill this project if we aren't disciplined
1. **Protocol churn tax:** Claude Code, Codex, and OpenCode change CLI flags,
   effort tiers, and JSON event shapes frequently. *Mitigation:* keep every
   adapter strictly isolated in one file (`claude.rs`, `codex.rs`, `opencode.rs`,
   `acp.rs`), parse defensively with `#[serde(other)]` / unknown-event passthrough,
   and probe capabilities at runtime rather than hardcoding fragile lists.
2. **Symlink footguns:** Auto-linking over an existing hand-edited `CLAUDE.md`
   or `~/.claude/skills/foo` would destroy user work. *Mitigation:* adopt-first
   policy, never overwrite a real non-symlink file without explicit confirmation,
   and put repo-local generated links in `.git/info/exclude` instead of dirtying
   `.gitignore`.
3. **Accidental ADE bloat:** If `ec-tui` starts re-implementing file editing,
   git porcelain, or agent loops, it turns back into a 100K-line app.
   *Mitigation:* code & diff panes are **strictly read-only** secondary split
   views; all editing and long-form prompt drafting shells out to `skink` / `$EDITOR`.

---

## 2. Locked Product Decisions (Client Spec)

| Decision | Locked Choice |
|---|---|
| **v1 Harnesses** | **Claude Code** (`stream-json`), **Codex CLI** (`codex app-server` JSON-RPC), **OpenCode** (`serve` / ACP), **Antigravity & generic ACP**. **Explicitly NO Gemini CLI.** |
| **Symlink Hub Policy** | **Adopt-first:** adopt existing canonical files (e.g. `AGENTS.md`) and project shallow symlinks to the rest. **Never clobber** an existing real file without explicit user confirmation. |
| **Code & Diff Panes** | **Read-only** code viewer & git diff panes as secondary views using **Skink's split-pane layout**. Editing files or drafting long prompts shells out to **`skink`** (fallback: `$EDITOR`). |
| **Sessions & Handoff** | **One native harness session per tab** (native resume). One-click / right-click **"Hand off to another harness"** opens a new tab pre-seeded with a compact handoff summary. Plus `/recall` to search past sessions across all harnesses. |
| **UI Ideology** | **A TUI in no way worse than a GUI (Skink's ideology):** full mouse support, top menu bar, tabs, splits, context-aware right-click menus everywhere, standard non-modal keys, SSH OSC-52 clipboard. |
| **Coding & Git Style** | `caveman-code` skill, `unsafe_code = "forbid"`, small incremental commits with short functional messages, zero AI attributions/session links. |

### Explicit Non-Goals (Do Not Build)
- No built-in LLM loop, provider HTTP client, or tool-execution sandbox.
- No text editor buffer, LSP client, DAP debugger, tree-sitter WASM, or Lua scripting.
- No Gemini CLI adapter.
- No converting one harness's native session transcript into another harness's internal format.
- No web server, Electron shell, cloud sync, or billing.

---

## 3. Porting & Copy Target Matrix

Every module below has an explicit upstream reference. **Inspect the reference
file first and follow its proven design** (attribute MIT/Apache code in file
headers and `../THIRD_PARTY_NOTICES.md`).

### A. From Skink (`/home/xuckl/Dev/skink`, MIT/Apache-2.0 — Direct Rust Port)

| Skink Source | `everycode` Target | What to Port | What to Leave Behind |
|---|---|---|---|
| `crates/skink-ai/src/agent.rs` | `crates/ec-harness/src/types.rs` | Wire-free `AgentId`, `SessionId`, `TurnId`, `AgentSpec`, `AgentEvent` vocabulary | Editor-specific refactor/prompter types |
| `crates/skink-ai/src/lib.rs`, `acp/`, `local.rs` | `crates/ec-harness/src/acp.rs` | `AgentController` non-blocking poll seam + lightweight ACP stdio client | `skink-core::Backend` coupling |
| `crates/skink-ui/src/context.rs` | `crates/ec-tui/src/context_menu.rs` | Data-driven `CONTEXT_MENUS` table, `Spot`, `When` predicates, `ContextMenu` overlay | Editor/LSP/DAP `Spot`s and `When`s |
| `crates/skink-ui/src/menu.rs` | `crates/ec-tui/src/menubar.rs` | Top menu bar (`Entry`, `e()`, `w()`, `SEP`, submenus, `Dropdown`, narrow `≡` fold, `F10`) | Editor-only menu items |
| `crates/skink-ui/src/tabs.rs` | `crates/ec-tui/src/tabs.rs` | Tab bar, pinning, close / close-others / reopen-closed, clickable status breadcrumbs | `skink_core::ViewState` |
| `crates/skink-ui/src/splits.rs`, `panes.rs` | `crates/ec-tui/src/splits.rs` | Split-pane tree (`Axis`, `Divider`, `Drag`, `PaneRect`, mouse resize, focus switching) | Multi-cursor / editor buffer bindings |
| `crates/skink-ui/src/picker.rs` | `crates/ec-tui/src/picker.rs` | Fuzzy-search modal picker (for `/model`, `/effort`, `/mode`, `/harness`, `/recall`, `/context`) | Symbol/LSP picker modes |
| `crates/skink-ui/src/theme.rs`, `clip.rs` | `crates/ec-tui/src/theme.rs`, `clip.rs` | Theme palette + OSC-52 clipboard (local + over SSH) | Theme editor UI |
| `crates/skink-ui/src/aiview.rs`, `git.rs`, `gitui.rs`, `review.rs` | `crates/ec-tui/src/diff_view.rs`, `code_view.rs` | Virtual diff rows (`VRow`), line-fit/hard-wrap helpers, read-only code & git hunk rendering | Full git staging/commit UI (keep read-only) |
| `crates/skink-ui/src/handoff.rs` | `crates/ec-tui/src/editor_exec.rs` | Pattern for suspending TUI cleanly, invoking `skink <file>:<line>` (or `$EDITOR`), and resuming | Nested IPC server (not needed for v1) |

### B. From T3 Code (`pingdotgg/t3code`, MIT — Port Logic to Rust)

| T3 Code Reference | `everycode` Target | Logic to Port |
|---|---|---|
| `apps/server/src/provider/Layers/ClaudeAdapter.ts` | `crates/ec-harness/src/claude.rs` | Spawning `claude -p --output-format stream-json --verbose`, session `--resume`, `--model`, `--effort` / reasoning flags, permission/mode flags, parsing stream-json tool/delta/usage events, clean interrupt (`SIGINT`). |
| `apps/server/src/provider/Layers/CodexAdapter.ts` | `crates/ec-harness/src/codex.rs` | Spawning `codex app-server` JSON-RPC over stdio, thread/turn lifecycle, `model` & `reasoning_effort` selection, approval policy & interactive approval replies, token usage & rate-limit snapshots. |
| `packages/provider-opencode` | `crates/ec-harness/src/opencode.rs` | Driving `opencode` via its server/ACP interface: session creation/resume, model/agent selection, streaming parts, usage. |
| `packages/provider-acp` | `crates/ec-harness/src/acp.rs` | Generic ACP adapter (for Antigravity and any ACP-compliant binary) merged with `skink-ai`'s ACP client. |
| Shared provider contract | `crates/ec-harness/src/lib.rs` | Unified capability matrix (`supports_effort`, `supports_mode`, `supports_usage`, `supports_resume`), normalized `HarnessEvent` stream, and live control requests. |

### C. From OpenCode (`anomalyco/opencode`, MIT — Port Layout & UX Flows to Ratatui)

| OpenCode Reference | `everycode` Target | Layout & UX to Port |
|---|---|---|
| `packages/opencode/src/cli/cmd/tui/routes/home` | `crates/ec-tui/src/home.rs` | **Start-a-new-chat screen:** centered minimal header (repo + branch + synced context badge), prominent composer, quick selectors for `harness`, `model`, `effort`, `mode`, and recent sessions list (across all harnesses). |
| `packages/opencode/src/cli/cmd/tui/routes/session` | `crates/ec-tui/src/session_view.rs` | **Active chat layout:** clean vertical message timeline (user prompts, markdown assistant replies, collapsible reasoning blocks, compact tool-call rows, inline diff previews), bottom composer with `/commands` & `@mentions`, and live status strip (`harness · model · effort · mode · tokens/cost`). |
| New-tab / new-session flow | `crates/ec-tui/src/tabs.rs` + `home.rs` | `Ctrl+T` or clicking `+` in Skink's tab bar opens a fresh OpenCode-style Home screen inside a new tab; submitting the first message spawns/binds that tab's native harness session. |

---

## 4. Technical Specs

### 4.1 `ec-context`: Canonical Store & Shallow Symlink Map

```text
~/.everycode/                    # Global canonical store
  manifest.toml                  # Link rules, detected harnesses, user overrides
  instructions.md                # Global user instructions
  memory/                        # Global persistent memory notes
  skills/                        # Canonical SKILL.md folders
  scratch/                       # Global scratchpads & notes

<repo>/.everycode/               # Repo-local canonical store
  manifest.toml                  # Repo link overrides (optional)
  instructions.md                # Canonical project rules (or adopts existing AGENTS.md)
  memory/                        # Project memory notes
  skills/                        # Repo-specific skills
  plans/                         # Plans & specs
  scratch/                       # Repo scratchpads
```

**Shallow symlink projections (adopt-first, never clobber real files):**

| Category | Canonical Source | Projected Symlink Targets |
|---|---|---|
| Project rules | `<repo>/AGENTS.md` (if exists) else `<repo>/.everycode/instructions.md` | `<repo>/CLAUDE.md`, `<repo>/AGENTS.md` (if not source), `<repo>/.opencode/instructions.md` |
| Repo skills | `<repo>/.everycode/skills/<name>` (and adopts existing `.claude/skills/*`, `.opencode/skill/*`) | `<repo>/.claude/skills/<name>`, `<repo>/.opencode/skill/<name>`, `<repo>/.agents/skills/<name>` |
| Global skills | `~/.everycode/skills/<name>` (and adopts existing `~/.claude/skills/*`, `~/.agents/skills/*`, `~/.codex/skills/*`) | `~/.claude/skills/<name>`, `~/.agents/skills/<name>`, `~/.codex/skills/<name>` |
| Project memory | `<repo>/.everycode/memory/` (adopts `~/.claude/projects/<slug>/memory` if present) | `~/.claude/projects/<slug>/memory` |
| Plans & scratchpads | `<repo>/.everycode/plans/`, `<repo>/.everycode/scratch/` | Referenced in `instructions.md` header / `@memory` / `@scratch` picker |

- All repo-local generated symlinks are appended to `<repo>/.git/info/exclude`
  under a `# everycode-managed` block so `.gitignore` stays untouched.
- **Conflict rule:** If a target path is already a real file/directory with
  different content, `sync` reports `Conflict` and skips it. `everycode sync --adopt`
  imports it into the canonical store and replaces it with a symlink.

### 4.2 `ec-context`: Read-Only Cross-Harness Recall
No format conversion. Read native transcript directories in place:
- **Claude Code:** `~/.claude/projects/<encoded-cwd>/*.jsonl`
- **Codex CLI:** `~/.codex/sessions/**/*.jsonl`
- **OpenCode:** `~/.local/share/opencode/` (SQLite/JSON)
- **Antigravity:** `~/.gemini/antigravity-cli/brain/*/.system_generated/logs/transcript.jsonl`

Outputs a `SessionSummary` (`harness`, `session_id`, `repo`, `timestamp`,
`title`, `recent_turns`) and generates a compact **Handoff Packet** (markdown:
goal, decisions made, files touched, open next steps) used by:
1. `everycode recall [query]` CLI command
2. `/recall` picker inside the TUI
3. Right-click → **"Hand off to another harness…"** on any tab or message

### 4.3 `ec-harness`: Unified Adapter Contract
```rust
pub trait HarnessAdapter: Send {
    fn kind(&self) -> HarnessKind;
    fn capabilities(&self) -> Capabilities;
    fn start_session(&mut self, cfg: SessionConfig) -> Result<SessionHandle, HarnessError>;
    fn send_prompt(&mut self, id: &SessionId, text: &str) -> Result<(), HarnessError>;
    fn set_model(&mut self, id: &SessionId, model: &str) -> Result<(), HarnessError>;
    fn set_effort(&mut self, id: &SessionId, effort: Effort) -> Result<(), HarnessError>;
    fn set_mode(&mut self, id: &SessionId, mode: Mode) -> Result<(), HarnessError>;
    fn respond_approval(&mut self, id: &SessionId, req_id: &str, decision: Approval) -> Result<(), HarnessError>;
    fn interrupt(&mut self, id: &SessionId) -> Result<(), HarnessError>;
    fn poll_events(&mut self) -> Vec<HarnessEvent>;
}
```
Normalized controls exposed in one bar & command set:
`/harness`, `/model`, `/effort` (`low|medium|high|max`), `/mode` (`ask|auto-edit|plan|full-auto`), `/usage`, `/compact`, `/resume`, `/recall`, `/handoff`, `/sync`, `/edit` (launch `skink` for long prompt).

### 4.4 `ec-tui`: Context-Aware Right-Click Matrix (Ported from Skink's `context.rs`)

| `Spot` | Right-Click Actions |
|---|---|
| `Tab` | New tab, Rename tab, Pin/Unpin, Hand off to another harness…, Open diff split, Close tab, Close other tabs |
| `Message` | Copy message (OSC-52), Copy as markdown, Hand off from here to another harness…, Save excerpt to memory, Save to scratchpad |
| `CodeBlock` | Copy code, Open in code viewer split, Open file in `skink`, Save snippet to scratchpad |
| `ToolRow` | Expand/Collapse output, Open touched file in code split, View diff in split, Approve / Deny (when pending) |
| `DiffHunk` | Copy hunk, Open file at line in `skink`, Ask active harness about this hunk |
| `ContextItem` | Open in code split, Edit in `skink`, Reveal symlink target, Resync link |
| `Composer` | Paste, Draft prompt in `skink` (`Ctrl+G`), Attach `@file` / `@memory` / `@recall`, Clear |
| `StatusBar` | Switch harness…, Switch model…, Switch effort…, Switch mode…, Show usage breakdown, Run `sync` |

---

## 5. Phased Implementation Roadmap (Small Incremental Commits)

### Phase 0 — Workspace & Docs
- [x] Create 4-crate Rust workspace (`ec-context`, `ec-harness`, `ec-tui`, `ec-cli`)
- [x] Write `AGENTS.md`, `README.md`, and detailed `TODO.md`
- [x] Verify clean `cargo check` and `cargo clippy` baseline

### Phase 1 — `ec-context`: Shallow Symlink Hub & Cross-Harness Recall
*Goal: Immediately usable CLI (`everycode sync`, `status`, `recall`) across all harnesses today.*
- [x] **1.1 Store & manifest:** canonical path resolution (`~/.everycode/`, `<repo>/.everycode/`), `manifest.toml` load/init, git root & slug detection.
- [x] **1.2 Symlink engine:** adopt-first link planner (`Ok`, `Create`, `Adopt`, `Broken`, `Conflict`), safe symlink creation, atomic `.git/info/exclude` managed block.
- [x] **1.3 Harness detector:** probe `PATH` & config dirs for `claude`, `codex`, `opencode`, `agy`/`acp`, and `skink`.
- [x] **1.4 `sync` & `status` CLI commands:** wire `everycode sync [--dry-run] [--adopt]` and `everycode status` in `ec-cli` with unit tests on tempdirs.
- [x] **1.5 Read-only transcript readers:** lightweight parsers for Claude JSONL, Codex JSONL, OpenCode storage, and Antigravity JSONL.
- [x] **1.6 `recall` & handoff generator:** `everycode recall [query] [--harness ...] [--handoff]` emitting compact handoff markdown.

### Phase 2 — `ec-harness`: Thin Multi-Harness Orchestration
*Goal: Drive Claude Code, Codex, OpenCode, and Antigravity/ACP from one Rust trait & event stream.*
- [x] **2.1 Core types & trait:** port wire-free vocabulary from `skink-ai/src/agent.rs` + T3 Code's `Capabilities`, `Effort`, `Mode`, `UsageSnapshot`, `HarnessEvent`, and `HarnessAdapter`.
- [x] **2.2 ACP & OpenCode adapters:** port `skink-ai/src/acp` + `local.rs` into `ec-harness/src/acp.rs`; add `opencode.rs` wrapper (OpenCode + Antigravity/ACP working).
- [x] **2.3 Claude Code adapter:** port T3 Code's `ClaudeAdapter.ts` logic into `claude.rs` (`claude -p --output-format stream-json`, `--resume`, `--model`, `--effort`, usage parsing, interrupt).
- [x] **2.4 Codex CLI adapter:** port T3 Code's `CodexAdapter.ts` logic into `codex.rs` (`codex app-server` JSON-RPC, model/effort/approvals, streaming deltas, usage).
- [x] **2.5 Pre-launch context sync & smoke test:** auto-run non-destructive `ec-context::sync` before spawning a session; add headless CLI smoke test (`everycode --headless` / integration tests with fake stdio binaries).

### Phase 3 — `ec-tui`: GUI-Grade Ratatui Chrome (Port Skink + OpenCode)
*Goal: A terminal UI in no way worse than a GUI.*
- [x] **3.1 Terminal loop, theme & clipboard:** add `ratatui` + `crossterm` + `unicode-width`; port `theme.rs` and OSC-52 `clip.rs` from Skink.
- [x] **3.2 Top menu bar & tab bar:** port Skink's `menu.rs` (top bar, dropdowns, submenus, `≡` fold, `F10`) and `tabs.rs` (pinned/unpinned tabs, `+` new tab, close/reopen, mouse clicks).
- [x] **3.3 OpenCode Home screen (new-tab flow):** port OpenCode's `routes/home` layout into `home.rs` — centered repo/context badge, composer, quick `harness`/`model`/`effort`/`mode` chips, recent cross-harness sessions. Start screen opens with a block-letter EVERYCODE ASCII banner: purple gradient on black, parent repo + branch in blue (compact fallback on narrow terminals).
- [x] **3.4 OpenCode Session view & composer:** port `routes/session` into `session_view.rs` — streaming markdown transcript, collapsible reasoning, compact tool rows, approval banners, live usage/cost bar, `/` commands & `@` mentions.
- [x] **3.5 Fuzzy picker:** port Skink's `picker.rs` for `/model`, `/effort`, `/mode`, `/harness`, `/recall`, and `/context` (memory/skills/scratchpads).
- [x] **3.6 Secondary Code Viewer & Diff panes (Skink splits):** port `splits.rs` + `panes.rs` + read-only `aiview.rs`/`git.rs` diff rendering so any file or git diff opens in a resizable split pane beside the chat.
- [x] **3.7 `skink` / `$EDITOR` shell-out:** suspend TUI cleanly to edit any file/memory/scratchpad or draft a long prompt (`Ctrl+G`) in `skink` (fallback `$EDITOR`), then reload and resume seamlessly.
- [x] **3.8 Context-aware right-click menus everywhere:** port Skink's `context.rs` (`Spot` + `When` + `Dropdown`) and wire every spot in Section 4.4, including **"Hand off to another harness…"** on tabs and messages.

### Phase 4 — Cross-Harness Handoff, Polish & Release
- [x] **4.1 One-click / right-click handoff:** summarize active tab's transcript via `ec-context`, open a new tab on the chosen target harness, and pre-seed the initial prompt with the handoff packet.
- [x] **4.2 GUI-parity keybindings:** `Ctrl+T` new tab, `Ctrl+W` close tab, `Ctrl+C/V/Z`, `Ctrl+K` command palette, `Ctrl+G` draft prompt in `skink`, `Ctrl+\` toggle diff/code split, `F10` menu bar, `Ctrl+Q` quit.
- [ ] **4.3 Single-binary release & SSH verification:** `cargo build --release` is 1.4 MiB with ~1 ms startup and the TUI renders correctly under a real pty (purple banner, blue repo line, Ctrl-Q exits clean); mouse/right-click & OSC-52 over a real SSH session are **not yet verified**.
- [x] **4.4 `THIRD_PARTY_NOTICES.md` audit:** ensure all ported MIT/Apache code from Skink, OpenCode, and T3 Code has clean attribution entries.
