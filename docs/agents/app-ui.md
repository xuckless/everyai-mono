# App UI

The Flutter app's shell, design system, settings and onboarding. Read it before building or changing any screen. Chat's
own UI is in [chat-and-artifacts.md](chat-and-artifacts.md), the session view in [code-sessions.md](code-sessions.md),
the Board in [board.md](board.md). Paths are under `frontend/lib/`.

## One design on every OS

- Tokens: `EveryTheme` (`core/theme/every_theme.dart`: dark, light, Pure black), type in `EveryType` (`theme.type`, with
  `.medium`, `.semibold`, `.mono`, `.tint()`), brand colours in `everyai_brand.dart`. No literal colours or font sizes
  in screens (the slides canvas, PDF export and device bezels are the exceptions). `accent` is for text, links and
  icons; filled buttons use `primary`/`onPrimary`.
- Widgets: the kit in `core/ui/kit.dart` (`KitTabs`, `KitCard`, `KitLabel`, `showKitDialog`, `QuietTrigger`), and
  `KitGroupedList` in `core/ui/adaptive.dart`, which folds a settings page's flat children into cards. `KitListEditor`
  (`core/ui/list_editor.dart`) edits lists; never use comma- or line-separated text fields.
- The `Adaptive*` wrappers in `core/ui/adaptive*.dart` render the kit on every OS. One Material root supplies plumbing
  only; the per-platform design languages are gone, so don't add platform-styled branches.
- Menus are `AdaptiveMenuButton` / `AnchoredPopover` + `PopoverRow` everywhere; `MenuTrigger` for value pickers. Labels
  are sentence case, never ALL CAPS. Keep copy short.
- Motion: `core/motion/motion.dart` (curves, entrances without timers, `StateSwap`) and `ambient.dart` (glows, one
  `AmbientClock`). Loops run only under `Motion.loops`; ambient motion is off in tests
  (`test/flutter_test_config.dart`). Motion follows the system's reduced-motion setting; there is no app switch.
- `core/ui/glass.dart` gives glass without a `BackdropFilter` per card.
- Fonts are Geist and Geist Mono; icons are Lucide. Logos: `core/ui/logos.dart` (`Logo.vendor`, `.harness`, `.app`,
  drawn by `LogoTile`), files in `assets/logos/` from Lobe Icons (MIT); no logo falls back to a monogram.
- The owner's `brand/` folder is untracked and the source of truth for brand assets. `EveryMarkActivity` is the animated
  mark.
- Shortcut hints come from `Host.enterKeys` (symbols on Apple, text elsewhere).

## Shell, routes, windows

- `app/shell.dart` (sidebar, banners, launch providers), `app/router.dart` (go_router),
  `features/history/ui/sidebar.dart` (Chat | Code switch; projects fold, each session shows its harness's logo with a
  status dot).
- The app reopens where it was closed: `restorableLocation` decides which routes are saved in Preferences
  `app.last_location`. An `INITIAL_LOCATION` define wins.
- `/chat/new` redirects to `/chat/<id>`, so code that waits for a landing path must accept any chat page (`landedOn`).
- Off desktop, `/code` and `/code/s/:id` show the remote-control screens.
- Windows and Linux draw their own title bar (`core/platform/window_caption.dart`): `WindowButtonsOverlay` above every
  route, a 36pt `WindowCaption` drag strip, `WindowResizeEdges`. A full-window screen outside the shell needs
  `WithWindowCaption`, and a layout must keep `windowCaptionHeight` free at the top. macOS keeps its traffic lights
  (`Host.hasTrafficLights`).
- Quit goes through `app/app_quit.dart`; see [processes.md](processes.md).

## Settings

- A modal (`features/settings/ui/settings_modal.dart`, `showSettings(context, section:, anchor:, args:)`); a drill-down
  on narrow windows. `settings_registry.dart` holds `SettingsSection`, the search index (`settingsEntries`) and
  `SettingsAnchor` targets: a new setting needs an entry there to be found by search. Old `/settings/*` routes redirect.
- Code settings are layered: Global, Project ("Just me" is `settings.local.json`), Session. The catalog is
  `features/code/settings/setting_defs.dart`; files are `.everyai/settings.json` and `settings.local.json`, written
  atomically by `writeLayer` with unknown keys kept. A project file can deny, never allow: allow rules live in the app's
  own store.
- Settings pages have one-line intros, not paragraphs.

## Onboarding, updates notes

- `features/onboarding/`: shown once (`onboarding.accepted` holds the version it was accepted in; any value counts). It
  ends by accepting `TERMS-DEV.md`, whose text is also `devBuildTerms`; keep both the same.
- `features/updates/domain/whats_new.dart` `releaseNotes`: shown once after an update and in Settings → About. Add an
  entry with every version bump.

## State

- Riverpod 3. Preferences is a string map (`core/preferences.dart`); keys are namespaced (`code.board.columns`). Chat
  history is Drift (`core/db/`); after a schema change run `dart run build_runner build`.
- Lifecycles are explicit: a sealed class or enum with a transition diagram in its doc comment, a generation number for
  answers that can land late, and one in-flight future for actions that can be clicked twice. Don't add loose booleans.
- Web build: anything that reaches `dart:ffi` must sit behind a conditional import; `dart:io` compiles, `dart:ffi`
  doesn't. `frontend/web/sqlite3.wasm` and `drift_worker.js` come from the drift release; replace them when drift is
  upgraded.

## Traps

- Horizontal scrollers inside a `SelectionArea` can break selection for the whole chat (a drag starting there trips
  Flutter's edge auto-scroll assertion). Wrap rows of links in `SelectionContainer.disabled`.
- `IntrinsicColumnWidth` tables ask inline math for `computeDryBaseline`, which flutter_math_fork lacks. The Markdown
  package wraps math in `_DryBaseline`; keep it (test: `packages/everyai_markdown/test/math_layout_test.dart`).
- `AnchoredPopover` positions from the trigger's rect: a trigger that is removed or faded on hover sends it to a corner.
- A queued-message or approval row that disappears moves the next one under the pointer; guard double clicks.
- Wrapping widgets only while active changes the tree and drops state. Keep one structure and make the effect a no-op.

## Checking the UI

- `flutter test tool/readme_shots/shots_test.dart && tool/readme_shots/to_webp.sh` (from `frontend/`) renders the real
  screens with demo data into `docs/readme/*.webp`. Rerun it after UI changes; it makes no model calls.
- Never verified: most of the overhaul on real Windows and Linux machines, iOS type sizes, and the custom title bar
  outside widget tests and a Fedora screenshot.
