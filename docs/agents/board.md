# The Board

`/code/board` (desktop): every session as a card, plus the Plan lane and Race. Read it before touching
`frontend/lib/features/code/board/`. The state diagrams are in the doc comments of the files below; change those and the
code together.

## Files

| File | Holds |
|---|---|
| `board_screen.dart` | The screen, cards, keys, gliding |
| `board_state.dart` | `BoardPhase` and `boardPhase` (the only place a card's phase is decided), warnings |
| `board_providers.dart` | Columns, activity lines, seen and done marks (`boardMarksProvider`), auto-clear, widths |
| `board_work.dart` | `BoardWork`: a session's workflows, forks, subagents and commands on its card |
| `board_triage.dart` | Selection, inspector, sweep, undo, approve all, key map (pure) |
| `board_inspector.dart` | The side pane with a live transcript and composer |
| `board_limits.dart`, `board_snooze.dart` | Plan windows strip; usage-limit states and snoozes |
| `board_pr.dart` | Pull request chips and Merge, through `gh` |
| `board_plan.dart`, `board_planner*.dart`, `board_plan_providers.dart`, `board_plan_view.dart` | Goals, tasks, splitting, starting |
| `board_race.dart` | One prompt on two or more leads, compare, keep one |

Preferences keys all start with `code.board.`.

## Owner's decisions

- **No count caps and no spend gates.** No estimate, confirm or budget step between the Board and a started session, no
  limit on goals, tasks, runners or concurrent sessions. What stays: starts run one at a time (worktrees of one repo),
  one in-place task per project, per-CLI consent, and a race needs two runners.
- The lead resolves what it can; the user sees only consent and decisions. A fork's own questions go to its lead.
- Board agents are as autonomous as possible (`autonomousMode`): Full auto on EveryAI; on an outside lead its
  skip-permissions mode only if `SkipPermissionsConsent` was given before, else Auto-edit. The Board never asks for it.
- Risky calls may be part of Approve all after one confirm that lists them. Questions are never bulk-answered.
- Delegation splits only when pressed. Resume after a limit is offered, never automatic.

## Columns and cards

- Needs you, Running, Done. A lead that is idle while forks, subagents or workflows still work is Running
  (`waitingOnWork`). Dev servers don't count as work. A failed session stays failed whatever still runs.
- Done keeps two days, at most eight cards; older ones clear by themselves and come back if they run again.
- A row or closed card must not open (connect) its session just to draw. Closed sessions show the tail of their event
  file (`ReadsRecentEvents`).
- Keep one widget structure whether an effect is on or off, and one `GlobalKey` per card, or cards lose their state
  while gliding. One `AmbientClock` breathes for the whole Board.
- Looking at a session (its view or the inspector) marks it seen, only once it has connected.
- Board keys work only while the Board has focus. Clicking a card hands the keys to the inspector's composer.
- Approve sends only the calls that were shown and are undecided.

## Pull requests

`boardPrProvider` polls `gh pr view` while a card shows: one sign-in check and one in-flight call per folder and target,
two `gh` calls at once, backing off on failure, none while the app is hidden. Merge shows only on Done cards, asks
first, refuses a dirty folder or a HEAD that isn't the PR's, and merges only that commit (`--match-head-commit`). A
finished PR shows on one card only and never offers Merge.

## Plan lane and Race

- `GoalStage`, `TaskRun`, `RaceStage` and `RunnerRun` are persisted state machines driven app-wide by
  `boardPlanWatchProvider`, so dependents start with the Board closed.
- The session id is chosen **before** the start and saved, so a start the app quit during is recovered, never doubled.
- A dependent task's worktree branches from a handoff commit of the dependency that finished last
  (`GitService.handoffCommit`, `refs/everyai/<slug>/handoff`); the prompt tells it to merge the others.
- Planners run headless on the user's plan. Only Claude Code is read-only without the repo's settings; Codex, OpenCode
  and Gemini load the project's config, and `PlannerCli.guard` says so on screen.
- Keep in a race merges the winner first, then stops the losers and removes their worktrees. **Their branches stay.**
- Cancel and remove always ask: keep them running, or stop them.

## Known gaps

- An in-place dependent is told to merge its dependencies' commits into the user's checkout.
- A stacked dependent's diff is against its handoff commit, so it hides the dependency's work, and a dependency that
  commits later can conflict with the snapshot.

## Never verified

No real split by a CLI, no real race or merge, no real `gh` call. The owner has run a live demo of the Board; the review
fixes since then have only been tested in widgets.
