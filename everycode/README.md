# everycode

**One terminal for all your coding agents.** Claude Code, Codex, OpenCode, Antigravity and any ACP agent, side by side,
with your own accounts and their own models, modes and commands.

- **All agents in one place.** A list on the left shows who needs you, who is working and who is done. Approve from the
  list, or open the board (`Ctrl+B`) for all of them at once.
- **One task, several agents.** Pick two or more harnesses on the start screen and send. Each works in its own git
  worktree; `/land` brings the one you like back into your checkout, uncommitted, for you to review.
- **Move work between them.** `/handoff codex` carries a session over with a summary. `/review claude` has another agent
  check the work.
- **Pick up any session.** `Ctrl+R` searches past sessions of every harness, with their conversation, and goes on where
  they stopped.
- **Keep typing.** Messages line up while an agent works; `Ctrl+S` sends one into the running turn.
- **One set of instructions, skills and memory** for every harness, through links that never replace a real file.
- **Mouse and keyboard**, right-click menus, diffs with highlighting, and a clipboard that works over SSH.

## Install

```sh
cd everycode
cargo install --path crates/ec-cli
```

You need at least one harness installed and signed in. `everycode doctor` shows what was found.

## Use

```sh
everycode                              # open it here
everycode fix the failing tests        # open it and send this
everycode -H codex -m <model>          # start with a harness and model
everycode run "summarise this diff"    # one prompt, no interface; for scripts
everycode sessions auth bug            # find past sessions
everycode sync --dry-run               # what would be linked
everycode doctor                       # harnesses, links, terminal
```

`everycode run` writes the answer to stdout and everything else to stderr. It refuses what the harness asks permission for
unless you pass `--yes`.

| Key | |
|---|---|
| `Enter` / `Shift+Enter`, `Ctrl+J` | Send / new line |
| `Ctrl+S` | Send into the running turn |
| `Esc` | Stop the agent |
| `Ctrl+T`, `Ctrl+W` | New agent, close |
| `Ctrl+N` | Next agent that needs you |
| `Alt+1`…`9` | Go to an agent |
| `Ctrl+B` | Board |
| `Ctrl+K` | Everything it can do |
| `Ctrl+R` | Past sessions |
| `Ctrl+D` | Changed files |
| `Ctrl+F` | Find in the conversation |
| `Shift+Tab` | Next permission mode |
| `F1` | All keys and commands |

## Where things are kept

| | |
|---|---|
| `~/.everycode/` | Your skills and instructions, preferences (`state.toml`), worktrees |
| `<repo>/.everycode/` | This project's skills, memory and scratch files; made when first used |

Conversations stay where each harness keeps them.

## License

MIT or Apache-2.0. Ported code is credited in file headers and in [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md).
