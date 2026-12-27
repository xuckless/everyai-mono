# The EveryAI harness

Our own agent loop, inside the app, for any model on the user's key or a local model. Read it before touching prompts,
tools, compaction or retries. Paths are under `frontend/lib/features/code/`; most of it is `harness/everyai/`.

## Where things are

| Part | File |
|---|---|
| Loop, sessions on disk (`everyai-sessions/<id>/` in app data) | `everyai_harness_io.dart` |
| Model client, retries | `llm.dart` (`GatewayClient`, `RetryPolicy`) |
| Prompt | `prompt_io.dart`, `settings/agent_prompt.dart`; per family `model_family.dart` |
| Tools | `tools_io.dart` (specs, `actionKinds`), `shell_io.dart`, `apply_patch.dart`, `script_io.dart`, `screen_tools_io.dart`, `app_tools_io.dart`, `mcp_io.dart`, `lsp_io.dart` |
| Guards | `exfil.dart`, `scrub.dart`, `package_check.dart`, `untrusted_tools.dart` ([security.md](security.md)) |
| Project instructions | `settings/context_files.dart` |
| Compaction | `domain/compaction.dart` |

## How it behaves

- **Effort levels:** Efficient and Thorough (`HarnessTier`). Max, Ultra, Bug fix and Security review are workflows, not
  tiers ([code-sessions.md](code-sessions.md)).
- **Families:** Claude, GPT, Gemini and others get their own notes. GPT gets `apply_patch` instead of edit and write.
  The family changes on a model switch only across vendors, so the cached prefix survives.
- **Light profile:** a local model with a window of 32K or less gets the short prompt and `lightTools`.
- **Retries:** 8 attempts, backoff with jitter, `Retry-After` honoured. Never after a tool call began streaming. The
  user sees Retry now / Stop.
- **Parallelism:** read-only calls run together; anything that writes runs alone.
- **Shell:** commands and background shells are in the registry ([processes.md](processes.md)). `bash_input` asks like a
  command. Long output spills to `.everyai/spill/`.
- **Writes:** `write` has `mode: "append"`, with about 300 lines per call advised. A cut-off write gets escalating
  advice.
- **Loop guard:** the third identical call isn't run.
- **run_script:** TypeScript in Deno with no permissions and a capped, read-only bridge. Model calls inside depend on
  the tier (`settings/script_caps.dart`).
- **Compaction:** old tool output is cleared first (over 40K tokens, down to 20K, keeping the current turn and the last
  3 steps), then summarised. The plan, todos, touched files and skills are injected again.
- **Instruction files:** `AGENTS.override.md`, else `AGENTS.md`, else `CLAUDE.md` per directory, **32,000 characters in
  total** in the prompt; nested files arrive as hints (8,000 each). They pass an injection scan that drops lines.
- **Project notes:** `.everyai/plans/` and `.everyai/memory.md` load into new sessions. A memory file tracked by git is
  ignored, since a repository could plant one.
- **Files the app adds** to a project (`.everyai/uploads`, `spill`, `handoffs`, `plans`) are excluded through git's
  exclude file, not `.gitignore`.
- **LSP:** `diagnostics`, with servers from PATH or pinned npm installs (`frontend/assets/lsp/`). Nothing from the repo
  runs. MCP and language servers stop after 10 idle minutes, on Stop and on delete.
- **MCP servers** (`domain/mcp_servers.dart`): a local command needs consent to the exact command, args and env; tool
  lists are pinned by digest, and changed tools stay out until consent again.
- Notebooks: `read` shows cells and `notebook_edit` edits by cell id.

## Prompt rules

- The prompt must stay byte-stable for a session: no timestamps, volatile content last ([api-v1.md](api-v1.md)).
- Every prompt or tool-description change states its reason in the commit body. The eval scenarios are in
  `frontend/tool/agent_eval/` and call real models; run them only when asked.
- Prompts are written in our own words, never copied.

## Without a model

`EveryAISession.runToolDirectly` runs a tool through the real harness; `frontend/tool/live_apps/process_rig.dart` uses
it. `harness/fake_harness.dart` is the scripted demo session (`demo://` projects), used by tests and screenshots.

## Never verified

LSP and notebooks on a real session, compaction quality on long runs, and most model families besides Claude (Gemini and
Kimi were run a few times, early).
