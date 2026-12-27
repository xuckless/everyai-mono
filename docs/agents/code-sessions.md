# Code sessions: drivers, approvals, forks, workflows, handoff

How a Code session runs whatever agent leads it. Read it before touching the session controller, a driver, the MCP host,
approvals, forks or workflows. Our own agent loop is in [everyai-harness.md](everyai-harness.md). Paths are under
`frontend/lib/features/code/`.

## The pieces

- `code_providers.dart`: `CodeSessionController` (one per open session), `codeSessionsProvider` (the list), stop,
  delete, forks, statuses. It is very large; search it by symbol.
- `harness/harness.dart`: `Harness`, `HarnessSession`, `SessionSpec`, and one small interface per optional ability
  (`SteersRuns`, `RemembersApprovals`, `KillsOwnProcesses`, `StopsHelpers`, `ReadsRecentEvents`, `AttachesBriefed`,
  `RefreshesPlanLimits`).
- `harness/events.dart`: `HarnessEvent`s decoded from **OpenHands-shaped** JSON (`MessageEvent`,
  `ActionEvent{action:{kind}}`, `ObservationEvent`, `ConversationStateUpdateEvent`). The OpenHands harness itself is
  gone, but the remote mirror, the stored event files and the transcript depend on these shapes, and `mcp_config` and
  skills keep OpenHands JSON.
- `domain/transcript.dart`: `TranscriptBuilder` folds events into items. `NoticeItem.fatal` separates failures from
  notes: only a fatal last item makes a run read Failed (`endedOnFailure`).
- `drivers/`: `HarnessDriver` (info, `DriverCap`s, detection, models), `driver_registry.dart` (`everyai`, `claude-code`,
  `codex`, `opencode`, `gemini` and the other ACP agents, `registry:<id>`, `acp:<cmd>`, `terminal:<cmd>`),
  `driver_policy.dart` (what the app does when a cap is missing).
- `host/`: a loopback MCP server that gives outside agents our tools.
- Sessions are stored in Preferences `code.sessions`; each works in its own git worktree and branch with a checkpoint
  per turn (`git/`). Rewind works for every agent that has `DriverCap.rewind`.

## Owner's decisions about outside agents

- EveryAI switches harnesses and offers tools. **Outside agents keep their own modes, approvals, habits and words.** No
  mode notes, workflow nudges or security rules are sent to them.
- **EveryAI spends nothing on a session it doesn't lead** (`domain/no_spend.dart`): no utility model, no decide, no
  summary. `/btw` and `/learn` are refused with a reason, `/goal` asks the lead to judge itself, `/commit` and `/pr`
  drafts are written without a model.
- Every CLI runs on the user's own install and sign-in; we never reuse or store its tokens. Claude Code, Gemini CLI and
  Cursor need the user's consent first (`needsConsent`; Settings → Code → Harnesses).
- Commits and PRs from any session carry no AI credit; the briefing says so for CLIs without a switch.

## Drivers

| Driver | Protocol | Notes |
|---|---|---|
| `claude/` | `claude -p` stream-json | Asks arrive as `can_use_tool`; no hook of ours. An interrupt followed at once by a message must ignore the stopped turn's late `result` |
| `codex/` | `codex app-server` JSON-RPC | Presets are its own. The sandbox stays on in all but Full Access. Reattaches idle after it stops |
| `opencode/` | `opencode serve` | Children are listed again on attach, so a subagent's waiting request isn't lost |
| `acp/` | Agent Client Protocol | One pinned profile per agent in `acp_agents.dart`; all modes listed. Cursor asks questions itself (`nativeQuestions`) and reports no usage, so ours is an estimate (≈) |
| `terminal/` | A pty | Fallback for CLIs with no protocol |

- The briefing (`drivers/briefing/session_skill.dart`) is short on purpose: our tools, startable workflows, the commit
  rule, the working directory and the notice nonce. Skills are exported per session.
- App messages to a lead are wrapped in `<everyai-notice nonce>` so content can't fake them.
- ACP stop reasons (`acpStopOutcome`): `max_tokens` and `max_turn_requests` are Done with a note, `refusal` and `error`
  are Failed, `cancelled` is Paused.
- `registry_install/` adds agents from the ACP registry with pinned versions and checksums; nothing runs during install.
- `environments/`: a project can live in WSL, a container, a VM or over SSH (`ExecEnv`); drivers, git and process scans
  are wrapped through its bridge. The EveryAI harness and terminal drivers run on the host only.
- `repo_configs/`: a repo's own CLI config can pre-allow tools or start programs. The user sees a one-time note per
  project and harness, remembered by a digest of the files; the config is still followed.
- Tests replay recorded wire fixtures (`frontend/test/support/replay_transport.dart`,
  `frontend/test/fixtures/drivers/`). Codex's fixtures came from its schema and are marked unverified.

## The MCP host

- One bearer token per session, renewed on reopen (the old one is revoked) and dead with the session.
- Tools: `ask_user_question`, `present_plan`, `memory`, `saved_plans`, `check`, `bug_check`, `diff_stats`,
  `diagnostics`, `goal_check`, `run_script` (no model calls when EveryAI isn't the lead), `fork` / `check_forks` /
  `answer_fork` / `message_fork` / `stop_fork`, `run_workflow`, `workflow_agents`, `end_workflow`, `screenshot`,
  `browser`, `app`, `app_run`, `security_alert`, `report_issue`.
- `check` and `bug_check` run commands, so they always go through approval; the rest are trusted. Workflow agents get
  only `workflowHostTools`.

## Modes and approvals

- `AgentMode`: Ask, Auto-edit, Plan, Auto, Full auto, Bypass. On the **EveryAI harness**: Auto runs as Full auto; the
  floor and the user's deny rules hold in every mode except Bypass; tool-level guards hold even in Bypass
  ([security.md](security.md)).
- On an **outside lead**, its own mode list shows. Auto is its own reviewer (Claude's `auto`, Codex's
  `approvalsReviewer: auto_review`); Full auto and Bypass are its own skip-permissions mode. The first such pick asks
  once per harness (`SkipPermissionsConsent`).
- An outside lead's asks go to the user's card. "For this session" and "Always" go back to the CLI's own mechanism
  (`domain/native_approvals.dart`); nothing is written to EveryAI's rules.
- EveryAI-harness order (`domain/permissions.dart`): client tools to their own UI → floor → deny rules → Plan refuses
  writes → reads run → dangerous calls ask → allow rules → the mode. `domain/shell_readonly.dart` classifies shell
  commands with a quote-aware allowlist; extend it with tests, never loosen it. Plan mode also runs planning commands
  (`isPlanningShell`).
- One decision per call id. Approvals say why they ask. MCP calls from the user's own servers ask except in Full auto.
- Questions and plans are held inside the tool call until the user answers.

## Session states

- `SessionLink`: connecting, live, reconnecting, broken. `SessionNotice`: `BudgetReached` stops the session,
  `SendFailed` doesn't and never replaces it, `ProcessesNotClosed` fails the session.
- `codeFailedRunsProvider` (`code.failed_runs`) keeps Failed across a close. Retry after an idle failure sends a
  carry-on turn, because there is nothing to resume.
- `StepHold` (none, pausing, paused): Pause holds after the current step. EveryAI pauses between steps; other leads have
  their next call held.
- **Stop** ends the turn and everything the session started except the lead CLI. **Stop all** also ends its forks and
  workflow runs, and drops their reports so nothing wakes the lead. **Delete** also removes the CLI's own copy and
  records the id in `code.deleted_conversations`. Details: [processes.md](processes.md).
- Session git buttons send prompts (`domain/git_requests.dart`): Commit, Create PR and Merge locally are user turns; the
  second Merge press fast-forwards the base.

## Forks

- One `ForkBook` (`domain/fork_state.dart`) per lead, a sealed `ForkState` per call, moves checked by `forkEdge`. Forks
  always run in the background and report as a `<task-notification>`; at most 4 at once (`maxConcurrentSubagents`).
- A fork's questions go to the lead first (`answer_fork`); approvals and consents always go to the user. A fork that
  works again after its report sends a follow-up report.
- `EVERYAI_SESSION` is the process tag (`procTag`), separate from the billing tag, so stopping a fork ends only its own
  processes.
- Left-over fork worktrees are pruned at launch unless they hold unsaved work (`forks/orphan_forks.dart`).

## Workflows

- `workflows/`: `workflow.js` files run in Deno with `agent`, `parallel`, `pipeline`, `phase`. Bundled:
  `frontend/assets/workflows/ultra.js`, `bugfix.js`, `security_review.js`; project ones in `.everyai/workflows/*.js`
  need digest trust. Their tests skip without Deno, which once hid a parse error, so run them with `DENO_BIN` set. Max
  is a skill (`frontend/assets/skills/everyai-max/`), ended with `end_workflow`.
- `workflow_state.dart` holds the one lifecycle (diagram at the top). Every run ends through the same `ShutdownStep`s,
  each cut off after `stepTimeout`, and returns the session to no workflow. Refused moves are recorded, not applied.
- `run_workflow` only proposes: the user starts it from `ProposalCard` with an estimate (`workflow_estimate.dart`). Past
  the estimate, or off track, the run pauses for the user. Caps (`WorkflowCaps`): 150 agents, 6 at once, $25 of EveryAI
  spend. **There is no wall-time cap** (owner).
- After 7 minutes without progress the lead is told, after 7 more the user is.
- A worker of an outside lead takes the lead's mode, skip-permissions included. A read-only role there is advice, not
  enforced.
- Runs are journaled and resume at app start.

## Handoff, resume, automations, checks

- `handoff/`: the next agent gets the conversation in its own format where possible (`handoff/native/`: Claude Code,
  Codex, OpenCode), else facts plus `.everyai/handoffs/<stem>.md`. A turn cut off by a limit goes over as `<cut-turn>`.
  No model call.
- `resume/`: earlier sessions of Claude Code, Codex, OpenCode, Gemini and ACP agents, read-only from their own stores.
- `automations/`: scheduled sessions (cron, `code.schedules`) and webhook sessions (`code.webhooks`), started through
  the same path as a new session. Full auto and Bypass need a separate confirmation there.
- `checks/`: after a lead's turn, a formatter check and lint run on the files it changed and failures go with the next
  message; `runtime_profiles.dart` keeps how long commands take.
- `migration/`: "Bring over from other tools" reads other tools' config and runs nothing.
- `session_notifications.dart`: a "Finished" notification waits for the session's forks and workflows.
- A session waiting on a usage limit resumes only when the user presses Resume.

## The session screen

- `ui/session_view.dart` with a five-tab panel (Session, Diff, Preview, Files, Processes) from `ui/console/` and
  `ui/panes/`, and a bottom drawer for terminals only. Under the composer: harness, model, effort, mode, workflow.
- `/usage` text from any harness is parsed by `domain/plan_report.dart` into bars; what it can't parse stays a note.

## Traps

- Every wait can outlive its session. Check the generation or the link state after an await.
- Late events from a stopped turn are normal in every protocol; count or number turns, don't trust order.
- Prompt changes state their reason in the commit body (see the eval gate in [AGENTS.md](../../AGENTS.md)).
- Tests known to be flaky under full-suite load: `code_lead_switch_test`, `workflow_controller_test` (pass alone).

## Never verified

Real turns through most outside drivers (Cursor was checked live once; Claude Code probes covered queue, steer and one
workflow); a real usage-limit handoff; a real registry install; workflows on outside agents end to end; pausing on a
real run; environments other than through fakes and containers.
