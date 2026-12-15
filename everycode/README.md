# everycode

**A thin Rust + Ratatui orchestration layer for every coding harness you use.**

Instead of building another heavy ADE or maintaining separate setups for Claude
Code, Codex, OpenCode, and ACP agents, `everycode` wraps the harnesses you
already run into one fast terminal workspace:

- **One chat, every harness:** switch harnesses or run them side by side in tabs
  with unified controls for `model`, `effort`, `mode`, `usage`, and approvals.
- **One context hub via shallow symlinks:** keep your project instructions,
  memories, skills, notes, plans, and scratchpads in one place (`~/.everycode/`
  and `.everycode/`) and project shallow symlinks into each harness's native
  paths automatically — no manual copying, and no dirty `.gitignore` files.
- **Cross-harness session recall:** search and pull handoff context from past
  Claude Code, Codex, OpenCode, and Antigravity sessions without converting
  their native formats.
- **A TUI in no way worse than a GUI:** full mouse support, clickable top bar
  and tabs, context-aware right-click menus, inline diffs/code view, pickers,
  and OSC-52 SSH clipboard — built on ideas and primitives ported from
  [Skink](https://github.com/xuckless/skink), OpenCode, and T3 Code.

## Workspace Layout

```text
everycode/
  Cargo.toml
  crates/
    ec-context/   # Canonical store, shallow symlink sync, cross-harness recall
    ec-harness/   # Thin adapters for Claude Code, Codex, OpenCode, and ACP
    ec-tui/       # Ratatui UI (Skink chrome + OpenCode chat layout)
    ec-cli/       # `everycode` CLI binary
```

## Commands

```sh
everycode            # Sync context links (create-only) and open the unified TUI
everycode sync [--dry-run] [--adopt]   # Plan/apply shallow symlinks for context, memory, skills, scratchpads
everycode status     # Show store paths, detected harnesses, skink, and symlink health
everycode recall [query] [--harness H] [--handoff] [--recent N]
                     # Search past sessions across harnesses; --handoff prints a seed packet
everycode --headless [--prompt "..."] [--harness H] [--model M] [--effort E] [--mode M]
                     # No-spend smoke test: sync + detect (with --prompt, one real turn)
```

The TUI home screen opens with the EVERYCODE banner (purple gradient on
black, parent repo and branch in blue), harness/model/effort/mode chips,
and recent sessions across all harnesses. Keys: `Ctrl+T` new tab,
`Ctrl+W` close, `Ctrl+K` commands, `Ctrl+G` draft in `skink`/`$EDITOR`,
`Ctrl+\` diff split, `F10` menu bar, `Ctrl+Q` quit; right-click anywhere
for context actions (including *Hand off to another harness…*).

## Build & Check

```sh
cd everycode
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## License

Dual-licensed under MIT or Apache-2.0. Any ported MIT/Apache code is attributed
in source headers and `../THIRD_PARTY_NOTICES.md`.
