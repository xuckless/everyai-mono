# Chat, artifacts, skills and memory

The Chat half of the app: turns, figures, documents, slides, exports, plus the skills, memory and slash commands Chat
shares with Code. The wire format is in [api-v1.md](api-v1.md). Paths are under `frontend/lib/features/`.

## Chat

- `chat/chat_providers.dart` (the controller), `chat/data/chat_transport.dart` (SSE), `chat/domain/message.dart`
  (parts), `chat/ui/`. History is local only (Drift: conversations, messages, parts, blobs). To see what a model sent,
  read a copy of `everyai.sqlite` in the app-support folder.
- `SplitTransport` sends local-model and own-key turns to the bundled server and never falls back to the hosted one.
- A turn starts as `TurnPhase.Starting(turn)`, numbered. Stop during it ends the turn as a stopped answer that Retry can
  resend; nothing typed is lost. Check the number after every await in `_beforeTurn`.
- What UI tools made in earlier turns is sent back to the model (`toolOutputsByMessage`). Without it the model
  re-creates its artifacts.
- Titles come from the backend after the first reply (`chat/data/chat_titles.dart`, `renameIf` keeps a user's rename).
- Site favicons load through DuckDuckGo's icon service, so cited sites aren't contacted. Remote Markdown images load on
  tap. Links that carry data show the host and warn (`chat/ui/link_gate.dart`).
- Question cards (`questions/`, shared with Code): 1–4 questions, single or multi select, always an "Other" field. An
  option ending " (Recommended)" gets a tag.

## Artifacts and figures

- `artifacts/domain/artifact.dart`: `Visual` is a decoded tool call and `artifactsIn(messages)` groups calls by id into
  versions. There are no artifact tables; history stays in message parts.
- `edit_artifact` edits are exact find-and-replace, applied by the server and again by the app (`applyArtifactEdits`).
- Figures (`domain/figures.dart`): `render_svg`, `svg_script`, `render_chart` and `render_diagram` with an `id` are
  versioned artifacts. `![caption](figure:id)` in Markdown expands at render and export time.
- Charts: one spec (`domain/chart_spec.dart`) serves `render_chart` and fenced `chart` blocks; fl_chart draws it in the
  app, `export/chart_svg.dart` for exports.
- Slides (`domain/slide_spec.dart`): every layout compiles to positioned elements on a 960×540 canvas.
- Checks (`checks/`): `svg_lint`, `slide_lint`, offscreen `capture`, and `Looker` (`look.dart`) behind the `look` tool.
  Mermaid and math are drawn in a hidden webview. Linux has none, so there Mermaid and HTML show their source and open
  in the browser.
- `script/`: `svg_script` runs TypeScript in Deno with no permissions, 15 s, with vendored d3-shape and Rough.js
  (`assets/svg_script/`). Desktop only.
- Exports (`export/`): `doc_model` → PDF, Word; `pptx_writer` writes native elements with speaker notes. PDFs use the
  bundled Noto Sans.
- HTML and widgets run in a sandbox with a CSP meta tag first; send-back from a widget needs the user's confirmation.
- Agent rig: `frontend/tool/figure_rig/look_rig_test.dart` (calls.json in, `look.txt` and pictures out).

## Memory, skills, slash commands, agents

- Memory (`memory/`) is local; the `memory` and `search_chats` tools run in the app. It is never given system authority.
- Skills (`skills/`): the agentskills format (`SKILL.md`); bundled ones in `frontend/assets/skills/` are Apache-2.0.
  Chat loads them with `load_skill` / `read_skill_file`; Code exports them per session. Project skills need digest
  trust, and inline `!cmd` lines are escaped.
- Slash (`slash/`): one `/` popover in both composers; project commands are `.everyai/commands/*.md` behind a trust
  gate. `/learn` makes a skill; `/teach` is Learn mode.
- Agent library (`agents/`): `.everyai/agents/*.md` plus `assets/agents/`; project agents need digest trust.

## Never verified

No live model run of the figure and slide tools since they were built (agents drove them through the rig), and the SVG
eval set in `frontend/tool/svg_eval/` was never run.
