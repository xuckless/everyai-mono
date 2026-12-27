# Processes: ownership, stopping, pools

The owner's rule: **every process EveryAI starts is owned, its shown state is true, and "not closed" fails loudly.**
Read this before starting, stopping or listing any process. Code: `frontend/lib/core/process/`.

## Starting

- Never call `Process.start`, `Process.run`, `Process.killPid` or `Pty.start` outside `core/process/`.
  `test/core/process/raw_spawn_guard_test.dart` fails on any; its allowlist is empty, keep it so.
- `ProcessSupervisor.instance`:
  - `spawn(SpawnSpec)`: a long-lived child with an owner (app, `SessionOwner`, probe, `TerminalOwner`), a `ProcessKind`
    and an optional polite first stop.
  - `runBounded`: a short command with a time and output limit → Finished, TimedOut, Cancelled, StartFailed or Refused.
    It never throws. Git, gh and CLI calls use the `runShort` helper on top. There is no sync version.
  - `launchDetached`: something of the user's that must outlive us (reveal in Finder, LM Studio's `lms`). Untagged and
    never swept.
  - `spawnPty` (`pty_spawn_io.dart`): every terminal.
- Each child leads its own session, started through `everyai-exec` (`frontend/tool/exec_helper/main.c`, dev build
  `frontend/tool/build_exec_helper.sh`), else perl, else `setsid`. Children carry `EVERYAI_APP`, `EVERYAI_OWNER`,
  `EVERYAI_CHILD`; session shells and CLIs carry `EVERYAI_SESSION`, which finds orphans that left the tree.

## Stopping

- `stop`, `stopOwner` and `killTree(pid, expectedStart:)` return a `KillOutcome`: `Ended`, `Survived` or `ScanFailed`.
  **Read it.** Only `Ended` may be shown as stopped. A pid is signalled only when its start time matches.
- `ChildState` (`child_state.dart`) is the lifecycle, moved only by `nextChildState`. An unreadable process table is
  said as such, never shown as "nothing running".
- A ledger and a watchdog per run (`processes/` in app data) end children after a crash; the next launch sweeps what is
  left.

| Action | Ends | Keeps |
|---|---|---|
| Stop (session) | Turn, shells, MCP and language servers, browser page (sign-ins kept), display, simulators it booted, pool leases | The lead CLI (`stopKeepsKinds`), workflow scripts, the user's terminal tabs |
| Stop all | The same plus forks and workflow runs | The lead CLI |
| Delete | Everything of the session and its descendants (`SessionTeardown`) | The session itself, and its worktree, if anything survived |
| Quit | `app/app_quit.dart`: bounded steps in order, then every child; writes `quit.json` | Detached launches |

Each step is bounded (10 s for Stop). Survivors put `ProcessesNotClosed` on the session.

## Limits

- `pool.dart` and `live_pool.dart`: browsers, simulators and emulators are capped by RAM and cores (`autoCapacity`;
  Settings → Processes changes them). FIFO, never evicts an idle holder, nudges it instead. An agent's call waits 20 s,
  then gets its place in the queue as its result.
- At most 16 background shells per session, and a process budget per session (`budget.dart`, default the larger of 400
  and 16 per core, `code.process_budget`) that stops a runaway session.

## Shells and the Processes tab

- `features/code/shells/`: `ShellRegistry` has an entry per command (`cmd_N`, `bg_N`) with its raw log on disk.
  Background shells run in a pty, or in pipes when flutter_pty doesn't load, as under `flutter test`. The terminal falls
  back to a bundled Nerd Font, so Powerline prompts draw.
- The Processes tab groups by shell, and lists Docker and Podman containers and ports. Terminal tabs belong to
  `TerminalOwner`, so an agent's Stop never ends them; deleting the session does.
- Settings → Processes (`features/processes/`) shows every owned process with its true state.

## Traps

- Every public supervisor call runs in `Zone.root` and answers in the caller's zone. Widget tests' fake time doesn't
  drive its timers, so tests of real stops wait in real time.
- A write to a dead child's stdin raises in the caller's zone; handle it.
- `stopListener` (outside servers) touches only loopback listeners whose command matches the server kind.
- The app sees processes through `ps`, or `/proc` on Linux; macOS hides the environment of some orphans
  (`maybeEscaped`).
- `child_processes.dart` is an old shim; new code uses the supervisor.

## Not done

A cap on running sessions; displays and streams through the pool (their capacities exist but nothing asks for a slot);
the slot of a crashed browser; a lead switch awaiting the old lead's close; closing a fork's CLI on `stop_fork`;
per-session stop of Android devices.

## Verified

- macOS (2026-11-12): `frontend/tool/live_apps/process_rig.dart` 12/12 and `process_rig_life.sh` 4/4: Stop, Stop all,
  delete, pool, shell cap, budget, quit, SIGTERM, SIGKILL, sweep.
- Linux (2026-11-12, arm64 container): the process tests, both launchers, the watchdog, the sweep and Xvfb.
- **Never:** Windows (compile-safe only: no groups, no start times, `taskkill /T /F`), a real Linux desktop session, a
  `claude` or `codex` lead's Stop, and the UI of Settings → Processes.
