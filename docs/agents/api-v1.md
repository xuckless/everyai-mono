# The `/v1` contract and the backend

What the app and `backend-exp/` (Zig on Anole) agree on, and how the server is laid out. Read it before changing a
route, an SSE event, a header, a tool schema or a prompt on either side. Local mode, webhook signing and endpoint
details are in [backend-exp/README.md](../../backend-exp/README.md).

## Where the code is

| Area | Backend (`backend-exp/src/`) | App (`frontend/lib/`) |
|---|---|---|
| Routes, state, start | `main.zig` (App state, routes, `prepare`: migrate and seed), `config.zig` | `core/net/`, `core/providers.dart` |
| Sign-in | `magic.zig`, `mail.zig` (Resend), `auth.zig` (JWT, refresh, `sk-eai-` keys) | `features/auth/` (`MagicFlow`) |
| Models, Auto | `models.zig`, `auto.zig`, `agents.zig` | `features/models/` |
| Chat loop | `chat.zig`, `modes.zig`, `tools.zig`, `tool_check.zig`, `tool_wait.zig`, `truncation.zig` | `features/chat/data/chat_transport.dart` |
| Web and long reads | `web.zig`, `research.zig`, `summarise.zig`, `net/safe_fetch.zig`, `net/official_sites.zig` | |
| Side jobs | `decide.zig`, `routing.zig` (title, skill, per-job models), `polish.zig` | `core/api/decide_client.dart` |
| Upstreams | `openrouter.zig` (client, stream parsing, `Fake`), `anthropic.zig` (native Messages), `openai_compat.zig`, `byok.zig` + `providers.json` | `features/settings/byok_keys.dart` |
| Gateway, images | `gateway.zig`, `images.zig` | `features/code/gateway_key.dart` |
| Relay, egress, hooks | `remote.zig`, `egress.zig`, `hooks.zig` | `features/remote/`, `features/code/automations/` |
| Bundled server | `local.zig`, `local_models.zig` | `core/local_backend/` |
| Billing, usage | `billing.zig` | `features/billing/`, `features/usage/` |
| Dev only | `devtools.zig`, `vault.zig` | `features/settings/dev_upstream.dart`, `features/vault/` |

SQL migrations are in `src/migrations/`, listed in `migrations.zig`. Tests: `integration_test.zig`, `remote_test.zig`,
`hooks_test.zig`, `local_test.zig`, `usage_test.zig` run routes in memory against `openrouter.Fake`; unit tests sit in
the modules.

## Auth

- An account is **optional**: the app works signed out, and requests carry a token only when signed in. Sign-in is
  **magic link only** (signup, login and Google are 404).
- `POST /v1/auth/magic {email, device_name?}` → 202 `{request_id, request_secret, expires_at, code_length}`. The server
  mails a link and a 6-digit code. The answer is the same for every address. Limits: 10/min per network, 3 per 15 min
  and 10 a day per address, `MAIL_DAILY_CAP` (90) overall (503 `mail_busy`). No mailer in production → 503
  `mail_unavailable`; in development the mail is written to the console.
- The asking device polls `POST /v1/auth/magic/poll {request_id, request_secret}` →
  `{status: pending|approved|redeemed|expired|dead|denied, tokens?}` (tokens once), or sends the typed code to
  `POST /v1/auth/magic/code {request_id, request_secret, code}` → the same shape; 401 `{attempts_left}`; 410 when
  expired, used or dead (5 wrong codes).
- The link opens `GET /auth/l/:token`. A GET changes nothing; `POST /auth/l/:token/approve|deny` needs an Origin or
  Referer equal to `PUBLIC_URL`. Approving signs in the **asking** device, through its poll.
- Tokens: `{access_token, refresh_token, token_type, expires_in, user{id, name, email, plan}}`. Access JWTs last 15
  minutes, refresh tokens 60 days. `POST /v1/auth/refresh {refresh_token}` rotates; reusing the old one is a 401.
- Also: `POST /v1/auth/logout`, `POST /v1/auth/logout_all`, `POST /v1/auth/email {email}` (a link to the new address),
  `GET /v1/auth/sign_ins`, `DELETE /v1/auth/account`, `GET /v1/me`.
- Gateway keys: `POST`/`GET /v1/keys`, `DELETE /v1/keys/:id` (`sk-eai-…`).
- With `DEV_AUTH=true` (the default in development, refused in production except in local mode) a request without
  credentials acts as the seeded `dev-user`. A non-loopback `HOST` then also needs `DEV_AUTH_LAN=true`.

## Models

- `GET /v1/models` → `{object: "list", data: [{id, name, provider, blurb, context_length, input_modalities,
  output_modalities, prompt_per_mtok, completion_per_mtok, free, tools, reasoning, web_search, default, created}]}`. The
  OpenRouter catalog, refreshed hourly, `:batch` left out. Prices are at cost unless billing is on.
- `GET /v1/models/defaults` → `{models: [ids]}` seeds the app's My models list (`defaults` in `models.zig`).
- `everyai/auto` is listed first. The decider picks the mode (only when the request says `chat`), rich answers and a
  tier (`AUTO_FAST_MODEL`, `AUTO_BALANCED_MODEL`, `AUTO_BEST_MODEL`).
- `GET /v1/agents` → `{tiers, models, default}`: the curated Code models with an effort each.

## Chat: `POST /v1/chat/stream`

Request: `{model?, mode, messages: [{role, content}], tools_enabled?, session?, client_tools?, images?, memory?,
skills?, effort?, reply_language?, force_tool?, research_depth?}`.

- `mode` is `chat`, `search`, `research`, `learn` or `summarise`. `effort` is `low|medium|high|max`; `research_depth` is
  `quick|standard|deep`.
- `content` is a string or OpenAI content parts (`text`, `image_url` data URL, `file{filename, file_data}` for PDFs,
  `input_audio`). Bodies up to 32 MiB. A part the model can't take is a 400 `unsupported_modality`.
- `images` lists the chat's images by id (`img_<n>` generated, `upload_<n>` attached). `memory` (≤16 KiB) and `skills`
  (≤32 KiB) are frozen when the chat begins and go in after the constant system prompt.
- `reply_language` ("French"; absent or "auto" follows the user's message) adds one user-role line after the memory and
  skills blocks and pins follow-ups to it.
- `force_tool` forces only the first upstream call of the turn.

SSE events:

| Event | Payload |
|---|---|
| `route` | `{model, mode, tools_enabled}`, first, only for Auto |
| `delta`, `reasoning` | `{text}` |
| `sources` | `{sources: [{url, title, snippet}]}`: **new ones only, append** |
| `tool` | `{id, name, arguments}`: a UI tool for the app to render |
| `tool_wait` | `{id, name, arguments}`: a client-executed tool the turn waits on |
| `tool_status` | `{id, name, status: running\|done\|failed, detail?}` |
| `image` | `{id, image_id, mime, data (base64), prompt, revises?}` |
| `usage` | `{kind, model, prompt_tokens, completion_tokens, cached_tokens, cache_write_tokens, charged_micros}`, one per upstream call. Side calls (follow-ups, decide, research, summarise) count toward cost, not context |
| `followups` | `{questions}` |
| `done`, `error` | `{}`, `{message, retryable, status?}` |

With billing on, a 402 `{message, code: "out_of_credits"}` can come before the stream starts.

### Tools

- UI tools: `create_artifact`, `update_artifact`, `edit_artifact`, `render_svg`, `render_diagram`, `render_chart`,
  `render_widget`, `make_quiz`, `make_flashcards`, `make_slides`, `ask_user`, `suggest_mode`, `security_alert`.
- Run only by the app (`client_only` in `tools.zig`): `memory`, `search_chats`, `load_skill`, `read_skill_file`, `look`,
  `svg_script`.
- Run by the server, never handed over: `web_fetch`, `web_search`, `generate_image`, `research`, `summarise_parts`.
- A UI tool named in `client_tools` comes as `tool_wait` instead of `tool`, and the loop waits for `POST
  /v1/chat/tool_result {call_id, result (string or any JSON), is_error?, images?}` (200 `{ok}`; 404 when no turn of this
  user waits for it). The model gets the result (`Error: …` when `is_error`). `images` (≤6 PNG/JPEG/WebP data URLs, 24
  MiB) reach the model as one user message after the step's tool results, or as a note when it can't see images. After
  `CLIENT_TOOL_TIMEOUT_MS` (300 s) the model gets `Error (timeout): …`. A `tool_status` closes every wait. SSE comments
  keep the stream alive every 15 s.
- App side: `chatClientToolsProvider` (names), `ChatController.resolveTool`, `ChatSessionState.pendingTools`.
- Schemas live in `tools.zig`; `tool_check.zig` validates arguments against them and returns typed errors.

### Search, Research, side jobs

- Search: the model calls `web_search`/`web_fetch` itself. A model without tools gets OpenRouter's web plugin
  (`SEARCH_ENGINE`, `exa`; the native engine only cites sometimes). `web.SearchCache` keeps results per user and chat
  for an hour.
- Research: the user's model leads and the `research` tool runs researchers in parallel with one shared source ledger
  (caps per depth in `research.zig`). `RESEARCH_MODEL` (Sonar) is only the fallback for a model without tools.
- `POST /v1/aux/decide {job?, text, instructions?, questions: [{id, kind: bool|choice|score, prompt, choices?}]}` →
  `{answers: [{id, value}], model, charged_micros}`. A bad reply becomes `"unsure"`; callers must handle it.
- `POST /v1/aux/title`, `POST /v1/aux/skill`, `POST /v1/figures/polish`. Follow-ups, titles and the rest run on
  `UTILITY_MODEL` unless an `AUX_*_MODEL` overrides the job.

## Gateway, images, usage

- `POST /v1/chat/completions`: OpenAI-compatible, `Authorization: Bearer sk-eai-…`, `X-EveryAI-Session` for attribution.
  LiteLLM prefixes (`openai/…`) are stripped. Upstream `Retry-After` is forwarded; Anthropic's 529 comes back as a 503
  with `code: 529`.
- `POST /v1/images {prompt, model?, engine?: raster|vector, n?, quality?, output_format?, input_references?}` →
  `{mime, data, images}`.
- `GET /v1/usage`: the usage page; with `group`, `by=model|kind|provider`, `from` and `to` it returns buckets.
- `GET /v1/usage/session/:id` → `{calls, prompt_tokens, completion_tokens, cached_tokens, cache_write_tokens,
  charged_micros, byok_cost_micros, last_prompt_tokens, last_completion_tokens}` for a chat or a Code session: the
  composer meter and the spend caps read it. `usage_events.provider` is the upstream, `<id>-byok` or `local`.

## BYOK (users' own keys)

- Providers live in `backend-exp/src/providers.json`; the app's `settings/domain/byok_providers.dart` is generated from
  it and `test/features/byok_table_test.dart` fails on drift.
- A key goes out as its provider's `X-Provider-Key-<Id>` header, **to the app's bundled server only**. The hosted server
  answers 400 `keys_not_accepted` to any such header (`byok.Refuse`), and the hosted `ApiClient` drops them.
  `ACCEPT_PROVIDER_KEYS` is for tests and development; production refuses to start with it.
- `SplitTransport`, the titler, Code's `GatewayClient` and the summarizer never fall back to the hosted server
  (`LocalGateway`).
- Routing (`Keys.pick`): Anthropic native for `anthropic/*`, then a `connected` direct provider covering the vendor
  slug, then OpenRouter. Direct providers report no cost, so `billing.charge` prices them from the catalog.
- Only OpenRouter and Anthropic are `connected`. The rest are `saved` ("Saved · not connected yet") and never offered
  until the owner runs `frontend/tool/byok_live_check.dart` (needs `ROUTE_SAVED_PROVIDERS`) and flips them.

## Dev and billing switches

- `GET`/`PUT /v1/dev/upstream {anthropic: "openrouter"|"anthropic", keys: {…}}` (DEV_AUTH only): where `anthropic/*`
  calls go; kept in the `settings` table. Search, Research, follow-ups and images always use OpenRouter.
- Billing is parked behind `BILLING_ENABLED=true` (server) and `--dart-define=BILLING_ENABLED=true` (app,
  `BillingFlag`). Off, `/v1/plans`, `/v1/billing*` and the webhook are 404, prices are at cost, and nothing is charged
  or refused. **Don't wire it back without the owner.** On: `GET /v1/plans`, `GET /v1/billing`, `POST
  /v1/billing/checkout {kind: topup|subscription, amount_cents?, plan?}` → `{url, mock}`, `POST /v1/billing/webhook`.
  `charge`, `startPeriod` and renewals run in one `app.db.transaction`.
- Production refuses to start with a server model key while billing is off, unless `SERVER_KEY_UNMETERED=true`.
- `/v1/vault/blobs` exists only with `VAULT_SYNC_DEV=true`, which production refuses. See [security.md](security.md).

## Remote hosts and the relay

A host is a desktop running Code; clients are devices paired with it. The backend relays WebSocket frames and never
parses a payload; the endpoints encrypt end to end with the public keys exchanged at pairing.

- **No account needed.** The `rh_` (host) and `rd_` (device) tokens are the identity. A host made signed out belongs to
  the reserved user `anonymous`. `POST /v1/remote/hosts/:id/claim` (JWT + `X-Remote-Host-Token`) moves it, its devices
  and pairings to the account (again = 200, another account's = 409); the app claims on every sign-in (`HostClaim`).
- Anonymous limits: `ANON_HOSTS_PER_HOUR` (5) and `ANON_HOSTS_PER_NETWORK` (20) per /24 or /48 (429), removed after
  `ANON_HOST_IDLE_DAYS` (30) without a connection. `DEVICES_PER_HOST` 10 (409).
- `POST /v1/remote/hosts {name, platform?, public_key}` → 201 `{id, name, platform, public_key, host_token}` (token
  shown once). `GET /v1/remote/hosts` (signed in) lists the account's claimed hosts with their approved devices.
- `DELETE /v1/remote/hosts/:id` (host token) and `DELETE /v1/remote/devices/:id` (host or device token) revoke at once:
  live sockets get `revoked` and close (4003 for a client, 4001 for a host).

Pairing (no JWT):

1. The host sends `POST /v1/remote/pair {host_id}` with its token → 201 `{id, code "ABCD-EFGH", host_id, expires_at}`. 8
   symbols without I, O, 0 and 1; 5 minutes; single use. Shown as text and a QR (`everyai://pair?c&h&fp&n`).
2. The client sends `POST /v1/remote/pair/redeem {code, device_name, public_key}` →
   `{id, status: "pending", device_id, device_token, decide_by, host{…}}`. Case, dashes and spaces are ignored; a wrong,
   spent or expired code is a 404.
3. The host gets a `pair_request` notice and decides within 10 minutes with `POST /v1/remote/pair/:id/approve|deny` and
   its `X-Remote-Host-Token`, so a client can't approve itself.
4. The client polls `GET /v1/remote/pair/:id` with `X-Remote-Device-Token` →
   `{status: open|pending|approved|denied|expired}`.

Sockets take their own token in `Authorization: Bearer` or `?token=`, nothing else: `WS /v1/remote/host` (a reconnect
replaces the old socket, which gets `replaced`) and `WS /v1/remote/client/:host_id` (approved devices only). The largest
payload is 4 MiB.

Framing: **binary is data, text is a relay notice (JSON `{type, …}`)**. A client sends and receives bare payloads. Host
frames start with the **4-byte big-endian channel**, which the relay adds and strips.

- To the host: `hello {host_id, clients, pending_pairings}`,
  `client_open {channel, device_id, device_name, public_key}`, `client_close {channel}`,
  `pair_request {pairing_id, decide_by, device}`, `webhook {…}`, `replaced`, `revoked`, `queued {position}`,
  `budget {resets_at}`. It may send `{"type":"close_channel","channel":N}` and
  `{"type":"webhook_ack","delivery_id":"…"}`.
- To a client: `hello {channel, host_online}`, `host_online`, `host_offline` (frames sent meanwhile are dropped),
  `closed`, `revoked`, `queued {position}`, `budget {resets_at}`.

Egress (`egress.zig`): one gate admits every relay socket. `RELAY_MAX_LIVE` (500) at once, the rest wait in one FIFO
queue (close 1013 after 15 min); `RELAY_PER_SUBJECT_LIVE` (16) per subject (1008). Bytes count against the host
(anonymous) or its account (claimed) per UTC day and month (`RELAY_HOST_DAILY_MB`/`RELAY_HOST_MONTHLY_MB` 32/128,
`RELAY_ACCOUNT_DAILY_MB`/`RELAY_ACCOUNT_MONTHLY_MB` 64/256) and the server's month (`EGRESS_MONTHLY_MB` 768), paced to
`EGRESS_RATE_MBPS` (40). Over a quota: `budget {resets_at}`, close 4008, and the app reconnects at the reset.
`QuotaSource` is a vtable so plans can plug in later.

App side (`frontend/lib/features/remote/`): binary payloads are E2E frames (`domain/remote_crypto.dart`): `01|v|eph_c`
init, `02|v|eph_h|tag` accept, `03|counter(8)|ct|tag` data (ChaCha20-Poly1305, per-direction keys from 4 X25519 DHs).
Inside are JSON mirror messages (`domain/remote_protocol.dart`, `Tunnel`): device → host `list`, `open {s}`,
`close {s}`, `act {id, s, kind, args}`; host → device `sessions`, `reset {s}`, `events {s, events}`, `state {s, …}`,
`gone`, `done {id, error?}`. **The computer runs every session**; `host_mirror.dart` runs a device's actions on the
session's own controller, and devices fold with `MirrorFold` into `ui/remote_code.dart`. Sessions start on the computer
only, devices attach pictures and text files only, and a device pairs with one host for now.

Webhooks: `POST`/`GET /v1/hooks`, `DELETE /v1/hooks/:id` (JWT); `POST /v1/hooks/:id` is the public, signed delivery,
queued for the hook's host. It is the one relay notice that is **not** end-to-end encrypted.

## Prompt caching

- The system prompt and tool JSON are compile-time constants in a fixed order with no timestamps. Order: tools, system,
  mode block (its own breakpoint), memory, skills, history. **Volatile content goes last.** Don't add a per-request
  value before the history.
- `anthropic/*` and `google/gemini*` get `cache_control` breakpoints on the system prompt and the last message
  (`CACHE_TTL` 5m). The gateway adds them on the last tool, the system message and the last message when the caller sent
  none (`GATEWAY_CACHE_TTL` 1h). Other providers cache on their own.
- `usage_events` records cached and cache-write tokens. A turn that stops hitting the cache is a regression.

## Traps

- `build.zig` switches off Anole features the server doesn't use (Postgres, SMTP and others). Switch one on before using
  it.
- The app holds requests until `GET /v1/ping` answers (`ApiClient(waitForServer:)`, 90 s) and shows a banner meanwhile.
- Any request-scoped upstream work takes `openrouter.Ctx` (`anole.db.Ctx`, from `ctxOf(req)`); researchers use their
  own.
- The default request deadline is 30 s; slow routes call `req.setTimeout`.
- `/v1/models` isn't behind `anole.cached` on purpose (the app sends Authorization, which that cache skips).
- WebSockets have no idle timeout on purpose: the relay client never pings, so one would cut idle sessions.
- Native web search cites nondeterministically; `exa` always cites. OpenRouter's usage chunk comes last, before
  `[DONE]`, and `: OPENROUTER PROCESSING` comments occur.
- The Anthropic adapter hoists the system message, merges tool blocks, caps breakpoints at 4, drops sampling params,
  prices the model that served, and continues `pause_turn`.
- web_fetch goes through `net/safe_fetch.zig` (SSRF-safe). Don't fetch a user- or model-given URL any other way.

## Never verified

No direct provider besides OpenRouter and Anthropic has been called live. `summarise_parts`, Auto and Research have no
recorded live run. Billing has only run in mock mode and signed-event tests.
