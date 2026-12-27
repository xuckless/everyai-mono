# Local models and the bundled server

Models on the user's computer for Chat and the EveryAI harness, and the copy of the backend inside the app. App code is
in `frontend/lib/features/local_models/` and `frontend/lib/core/local_backend/`; the server's side is "Local mode" in
[backend-exp/README.md](../../backend-exp/README.md).

## The bundled server

- `backend-exp` built with `frontend/tool/build_local_backend.sh` and started in `LOCAL_MODE` on loopback. Every request
  needs the per-launch token (`X-EveryAI-Local`). Nothing is charged.
- It serves local-model and own-key chats, titles and side jobs. **Users' keys go only here.** Nothing falls back to the
  hosted server.
- `BackendPhase` has a final `Closed`: a request during quit must not start a new server. `LOCAL_PARENT_PID` makes it
  exit when the app dies.
- A second EveryAI on the same data folder is refused (`BackendBlocked`), never killed.
- A release needs it: the macOS build phase, the Linux package script and the Windows job in `release.yml` add it.
  `EVERYAI_BACKEND_BIN` overrides the path.

## Servers and models

- Kinds: Ollama, Apple's `fm serve`, LM Studio, llama.cpp, Jan, vLLM, MLX, or one added by hand. Found by probing;
  detection is off in tests (`localDetectionProvider`).
- `domain/server_lifecycle.dart`: `ServerPhase` (stopped, starting, running with an owner, stopping, failed, not
  closed). Scans feed events and never interrupt an action. EveryAI stops at quit only what it started.
- LM Studio's server is launched **detached and untagged**, because `lms` may start the user's own app, which our
  cleanup must not reach. The port decides whether it came up.
- Model states (loaded, ours, …) live in the server (`local_models.zig`) and in `LocalModelStates`. Only Ollama and LM
  Studio can load and unload. Models EveryAI loaded are unloaded at quit.
- `local_model_bridge.dart` turns found models into `local/<name>` catalog entries. The Code harness calls the server
  directly (`LocalRoutes`) and reports its use.
- Packs (`frontend/assets/local_models.json`, refreshed from GitHub `main`) are sized to the hardware scan.

## Defaults and small models

- With Apple's model present, new chats use it. With no key, the smallest local model serves Chat and a coding model
  Code. With no model at all, the EveryAI lead is greyed out and new sessions start on a ready outside agent.
- Apple's model has a small window and no tools; `fm` refuses many request fields, so the server strips them.
- A window of 16K or less, or no tools, gets the light chat prompt without tool definitions. In Code the light profile
  starts at 32K ([everyai-harness.md](everyai-harness.md)).

## Trap

`_m[id] ??= f().whenComplete(() => _m.remove(id))` awaits itself forever: `remove` returns the future. Use a block body.

## Never verified

A real Ollama, LM Studio, vLLM or llama.cpp server; Linux and Windows packages of the bundled server on real machines.
Only Apple's `fm` was run live, for the chat prompt.
