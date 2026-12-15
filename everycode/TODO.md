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
- [x] **4.3 Single-binary release & SSH verification:** release binary ~1.6 MiB, ~1 ms startup; TUI verified under a local pty and over a real `ssh -tt localhost` session (banner renders, OSC-52 copy sequence emitted through the pty, SGR right-click opens context menus, Ctrl-Q exits cleanly).
- [x] **4.4 `THIRD_PARTY_NOTICES.md` audit:** ensure all ported MIT/Apache code from Skink, OpenCode, and T3 Code has clean attribution entries.

---

## 6. Audit & Comparison vs. T3 Code (`pingdotgg/t3code`) (2026-12-15)

Honest comparison of our current orchestration & CLI adapters against T3 Code,
showing **what to port from T3 Code**, **what to intentionally skip** (to stay
thin), and **exact copy/port targets**.

### 6.1 Architecture Comparison: T3 Code vs. `everycode`

| Dimension | T3 Code (`pingdotgg/t3code`) | `everycode` (Current) | Decision |
|---|---|---|---|
| **Orchestration core** | Event-sourced server (`CommandService` → `ProviderRuntimeEvent` → `EventSink` SQLite tx → `Projections` → `Effect Workers` → WebSocket) + `ProviderSessionReaper`. | Direct in-memory `poll_events()` drained each TUI tick into `LiveSession`. | **Keep thin in-memory loop** (no SQLite event store, no WebSocket server). **Port only:** richer `HarnessEvent` variants + a tiny idle-process reaper so background tabs don't leak orphan child processes. |
| **Adapter contract** | `ProviderAdapter.ts` + `ProviderService`: `startSession`, `sendTurn`, `steer`, `interrupt`, `respondApproval`, `respondUserInput`, `listModels`, `compact`, `fork`, `rollbackThread`, `readRateLimits`, `stopSession`. | `HarnessAdapter` (`ec-harness/src/lib.rs`): `start_session`, `send_prompt`, `set_model`, `set_effort`, `set_mode`, `respond_approval`, `interrupt`, `poll_events`. | **Port the missing control methods** (`list_models` / `Catalog`, `compact`, `fork`, `rollback`, `steer`, `read_rate_limits`, `respond_user_input`) gated by `Capabilities`. Skip Effect-TS DI/registry layers. |
| **Claude Code** | `ClaudeAdapter.ts` (`@anthropic-ai/claude-agent-sdk` `query()`): persistent bidirectional NDJSON (`--input-format stream-json --output-format stream-json`), `canUseTool` interactive approvals, `AskUserQuestion`, live `setModel`/`setEffort`/clean restart preserving `--resume`, `interrupt`, `/compact`, `modelUsage` + context window. | `claude.rs`: one-shot `claude -p --output-format stream-json` per turn. `supports_approvals: false` (`Ask`/`manual` auto-denies!), no steering, no `/compact`, no `AskUserQuestion`, no model list. | **Port bidirectional stream-json protocol** (`control_request` / `control_response` for `can_use_tool`, `interrupt`, `set_model`, `set_permission_mode`) + `modelUsage` / context window parsing. |
| **Codex CLI** | `CodexAdapter.ts` / `CodexAdapterV2.ts` (`codexAppServer`): `model/list`, `thread/start`, `thread/resume`, `thread/fork`, `thread/revert` (`CheckpointRollbackService` + `resolveCodexRollbackTurnCount`), `thread/compact/start`, `turn/start`, `turn/steer`, separate `approvalPolicy` + `sandboxPolicy`, `account/rateLimits/read`, `modelContextWindow`. | `codex.rs`: `initialize`, `thread/start`/`resume`, `turn/start`, `turn/interrupt`, basic approvals, basic token usage. Collapses `Ask`/`AutoEdit`/`Plan` into `"on-request"`. Missing `model/list`, `sandboxPolicy`, `compact`, `fork`, `rollback`, `steer`, `rateLimits`, `modelContextWindow`. | **Port full `codex app-server` RPC coverage** (all JSON-RPC over our existing stdio transport — ~250 LOC total). |
| **OpenCode & ACP** | `packages/provider-opencode` + `packages/provider-acp`: exposes `availableModels`, `availableModes`, `availableCommands`, `session/set_config_option` (effort/thinking), permissions, usage metadata. | `acp.rs` parses `availableModels`/`availableModes`/`availableCommands` **but drops them** (never reaches TUI; commands dumped as plain notice). `set_effort` ignored; `supports_usage: false`. | **Port catalog & config-option wiring** from `acp.rs` into `HarnessEvent::Catalog` + `session/set_config_option`. |
| **Context, memory, skills & handoff** | Git worktrees + checkpoints; **no unified symlink hub** across harnesses. | `ec-context`: canonical `~/.everycode/` + `.everycode/`, adopt-first shallow symlinks, `.git/info/exclude`, cross-harness recall & handoff. | **Our moat — keep & deepen** (`/skills`, `/mcp`, `@memory`/`@scratch`/`@recall`). |

### 6.2 Exact T3 Code Porting Target Map (`pingdotgg/t3code`, MIT)

| T3 Code File / Component | `everycode` Target | Exact Logic to Port |
|---|---|---|
| `apps/server/src/provider/ProviderAdapter.ts` | `crates/ec-harness/src/lib.rs` | Unified `Capabilities` flags + optional control methods (`compact`, `fork`, `rollback`, `steer`, `read_rate_limits`, `respond_user_input`) + `HarnessEvent::{Catalog, RateLimits, UserInputRequest, Compacted, Rewound}`. |
| `apps/server/src/provider/Layers/ClaudeAdapter.ts` | `crates/ec-harness/src/claude.rs` | Persistent bidirectional `claude --input-format stream-json --output-format stream-json --verbose --include-partial-messages`; handle inbound `control_request` (`can_use_tool` → `ApprovalRequest`, `AskUserQuestion` → `UserInputRequest`); send `control_response`; send outbound `control_request` (`interrupt`, `set_model`, `set_permission_mode`); clean restart on effort change preserving `--resume`; parse `modelUsage` + `contextWindow` + `cache_creation_input_tokens`. |
| `apps/server/src/provider/Layers/CodexAdapter.ts` (+ `CodexAdapterV2`, `resolveCodexRollbackTurnCount`) | `crates/ec-harness/src/codex.rs` | Map `Mode` to `(approvalPolicy, sandboxPolicy)` (`Plan`→`read-only`, `Ask`/`AutoEdit`→`workspace-write`, `FullAuto`→`danger-full-access`); call `model/list` on Ready; wire `thread/compact/start`, `thread/fork`, `thread/rollback` (turn-count rollback), `turn/steer`, `account/rateLimits/read`; extract `modelContextWindow` from `thread/tokenUsage/updated`. |
| `packages/provider-acp` & `packages/provider-opencode` | `crates/ec-harness/src/acp.rs`, `opencode.rs` | Emit `HarnessEvent::Catalog { models, modes, commands, config_options }` from `session/new` & `available_commands_update`; wire `set_effort` → `session/set_config_option`; match `Mode` against advertised `availableModes`; parse usage metadata when present. |
| `ProviderSessionReaper` (T3 server) | `crates/ec-harness/src/process.rs` / `ec-tui/src/app.rs` | Reap idle background harness processes cleanly on tab close, idle timeout, or clean exit (no orphan `codex app-server` / `claude` / `acp` processes). |

### 6.3 Concrete Bugs Found in Current `everycode`
1. **Effort & Mode pickers don't apply to live tabs (`ec-tui/src/app.rs:933-948`):**
   `PickerKind::Effort` and `PickerKind::Mode` only update `self.cfg` and never call `live.set_effort(e)` / `live.set_mode(m)`.
2. **`/model` picker has no models (`ec-tui/src/app.rs:381-396`):**
   Only shows `"default (harness default)"` + manually typed string. `AcpAdapter::models()` is never exposed to the TUI; Codex never calls `model/list`; Claude has no curated/settings list.
3. **Resetting model to default (`ec-tui/src/app.rs:774-779`):**
   `set_model_value("")` returns early without clearing `live.cfg.model`.
4. **`/compact` is a silent no-op stub (`ec-tui/src/app.rs:712-718`):**
   Prints `"compact requested (harness keeps context)"` and sends nothing to any adapter.
5. **Claude `Ask` mode auto-denies tools (`ec-harness/src/claude.rs:57-64, 305`):**
   One-shot `claude -p --permission-mode manual` cannot prompt interactively.
6. **Unknown native slash commands rejected (`ec-tui/src/app.rs:849-851`):**
   `/review`, `/init`, `/goal`, `/plan`, custom `.claude/commands/*`, and ACP `available_commands_update` commands cannot be invoked.

---

## 7. Phase 5 — T3-Grade Orchestration & Full CLI Parity (Roadmap)

*Order: fix broken wiring first (5.1), then upgrade the adapter contract & all 4
adapters to match T3 Code's control surface (5.2–5.5), then expose the full
controls in `ec-tui` (5.6–5.7), then live-verify against real binaries (5.8).*

- [x] **5.1 Fix immediate TUI wiring bugs (quick win, 1 commit):**
  - Call `live.set_effort(e)` and `live.set_mode(m)` from `PickerKind::Effort` / `PickerKind::Mode` in `app.rs`.
  - Clear `live.cfg.model` on `set_model_value("")`.
- [x] **5.2 Upgrade `HarnessAdapter` contract & events (port `ProviderAdapter.ts`):**
  - Extend `Capabilities` (`supports_compact`, `supports_fork`, `supports_rollback`, `supports_steer`, `supports_rate_limits`, `supports_user_input`).
  - Add `HarnessEvent::{Catalog, RateLimits, UserInputRequest, Compacted, Rewound}` and extend `UsageSnapshot` (`context_window`, `context_used`, `cache_write_tokens`).
  - Add defaulted trait methods: `compact`, `fork`, `rollback`, `steer`, `read_rate_limits`, `respond_user_input`, `stop`.
- [x] **5.3 Upgrade `CodexAdapter` (port `CodexAdapter.ts` / `CodexAdapterV2`):**
  - Separate `approvalPolicy` + `sandboxPolicy` for `Ask` / `AutoEdit` / `Plan` / `FullAuto`.
  - Call `model/list` on Ready and emit `HarnessEvent::Catalog`.
  - Wire `thread/compact/start`, `thread/fork`, `thread/rollback`, `turn/steer`, `account/rateLimits/read`, and `modelContextWindow`.
- [x] **5.4 Upgrade `ClaudeAdapter` (port `ClaudeAdapter.ts` bidirectional stream-json):**
  - Switch from one-shot `claude -p` to persistent bidirectional `--input-format stream-json --output-format stream-json`.
  - Handle inbound `control_request` (`can_use_tool` → `ApprovalRequest`, `AskUserQuestion` → `UserInputRequest`) and send `control_response`.
  - Wire outbound `control_request` (`interrupt`, `set_model`, `set_permission_mode`), `/compact`, clean restart preserving `--resume` on effort change, and `modelUsage`/`contextWindow` parsing.
  - Populate initial Claude model catalog (`sonnet`, `opus`, `haiku`, active `system/init` model, `~/.claude/settings.json`).
- [x] **5.5 Upgrade `AcpAdapter` & `OpenCodeAdapter` (port `provider-acp` / `provider-opencode`):**
  - Emit `HarnessEvent::Catalog` from `session/new` (`availableModels`, `availableModes`, `configOptions`) and `available_commands_update`.
  - Wire `set_effort` → `session/set_config_option` when advertised; map `Mode` onto advertised `availableModes`.
  - Parse usage metadata when present in ACP updates/results.
- [x] **5.6 Expose full controls & native commands in `ec-tui`:**
  - Populate `/model`, `/mode`, and `Ctrl+K` pickers dynamically from `HarnessEvent::Catalog` (live per-tab models, modes, and agent commands).
  - Add `/usage` breakdown modal (tokens, cache hit %, context-window bar, cost, Codex/Claude rate-limit windows).
  - Wire `/compact`, `/fork`, `/rewind`, mid-run steering, and `UserInputRequest` (question card) into `session_view.rs` & `app.rs`.
  - Forward unrecognized `/<cmd>` (or advertised agent commands) to the active harness instead of rejecting them; add built-in `/clear`, `/resume`, `/diff`, `/skills`, `/mcp`, `/doctor`, `/login`.
- [x] **5.7 Idle process reaper (port `ProviderSessionReaper` idea):**
  - Ensure closing a tab, switching harness, or quitting cleanly terminates child processes (`codex app-server`, bidirectional `claude`, `acp`) with graceful SIGINT → timeout → kill.
- [x] **5.8 Live end-to-end verification against real binaries:**
  - Run one real prompt + `/model` + `/effort` + `/mode` + `/usage` + `/compact` + approval + `/handoff` cycle against installed `claude`, `codex`, `opencode`, and `agy` binaries, plus SSH verification (Phase 4.3).
  - Done 2026-12-15: one-shot turns verified on all four binaries (bidirectional Claude incl. catalog + modelUsage; Codex model/list catalog; OpenCode config-options/commands catalog; Antigravity commands), typed `/harness`+`/model` flows and `/usage` modal driven in tmux, SSH verified (see 4.3). Approval round-trips are covered by fake-binary integration tests; a live trigger could not be produced on the real binaries (Claude weekly quota exhausted during testing, Codex sandbox permits the test commands without escalation, OpenCode plan mode self-denies without a permission round-trip). ACP agents sent no usage_update in live runs, so usage stays zero there.

---

## 8. T3 Code Micro-Optimizations & Edge-Case Port List

High-leverage, low-LOC (~20–60 lines each) hardening details distilled from
`pingdotgg/t3code` (MIT) issues and adapter utilities:

- [x] **8.1 Env-aware provider home normalization (`ec-context/src/{store,detect,recall}.rs`):**
  Respect `CLAUDE_CONFIG_DIR` (instead of hardcoding `~/.claude`) and `CODEX_HOME` (instead of `~/.codex`) for detection, symlink projection, and transcript recall — supports split personal/work accounts and shadow homes.
- [x] **8.2 Transient retry warnings vs. fatal errors (`ec-harness/src/{codex,claude}.rs`):**
  Map Codex error notifications with `willRetry: true` to `HarnessEvent::Notice` (warning) instead of `HarnessEvent::Error` so transient retries don't clear `busy` or abort the turn.
- [x] **8.3 429 / rate-limit cooldown fallback parsing (`ec-harness/src/{claude,codex}.rs`):**
  When a 429 / `rate_limit` frame arrives with `resetAt: null`, extract any cooldown/retry-after timestamp from the error text and surface a clean countdown notice.
- [x] **8.4 Cap huge `fileChange` & tool outputs (`ec-harness/src/{codex,claude,acp}.rs`):**
  Cap per-tool `ToolResult.output` (e.g., 32 KiB + `… [truncated N bytes]`) so lockfile/build diffs never cause memory spikes or Ratatui frame drops (T3 `#12758`).
- [x] **8.5 Bounded `stderr` capture on spawn/exit failure (`ec-harness/src/process.rs`):**
  Capture and truncate the tail of child `stderr` (`truncate(stderr, 2000)`) so failed launches/auth errors show the real reason cleanly instead of silent exits or terminal floods.
- [x] **8.6 Codex reasoning summary/text dedupe (`ec-harness/src/codex.rs`):**
  Deduplicate when Codex streams both `reasoning_summary_text` and `reasoning_text` for the same item, matching Claude's streamed-block dedupe.
- [x] **8.7 Context-fill warning in status bar (`ec-tui/src/session_view.rs`):**
  When `context_used / context_window >= 80%`, highlight `ctx 84% · /compact` in yellow so users compact before hitting a context wall or cache cliff.
- [x] **8.8 Large paste → scratchpad file (`ec-tui/src/paste.rs`):**
  When a clipboard paste exceeds ~150 lines / 8 KiB, save it to `.everycode/scratch/paste-<ts>.txt` and insert `@.everycode/scratch/paste-<ts>.txt` instead of bogging down the composer.
- [x] **8.9 Session-scoped vs. full-repo diff toggle (`ec-tui/src/diff_view.rs`):**
  Snapshot `HEAD` / touched files when a tab opens so the diff split pane can toggle between "this session's changes" and "all repo changes".
- [x] **8.10 Native session title sanitization (`ec-context/src/recall.rs`):**
  Ported T3 Code's `sanitizeThreadTitle` (`textGenerationUtils.ts`) + preamble filter (`# AGENTS.md instructions`, `<command-name>`, `<environment_context>`, `<system-reminder>`, `<USER_REQUEST>`) + Claude `custom-title`/`summary` priority.
