# Live views, the browser and the `app` tool

How agents and the user see and drive running software. Read it before touching `frontend/lib/features/code/live/` or
`frontend/lib/features/code/ui/panes/`.

## The rules everything here follows

- **One driver at a time.** `LiveControl` (`live_session.dart`) is agentDriving, userDriving or agentWaiting. Every view
  is watch-only while the agent has it, and `LiveDriverBar` has the only Take control / Give back. Check
  `control.mayAct()` in anything that acts on a page.
- **Pictures have frame ids** (`frames.dart`, `FrameBook`): coordinates belong to a frame and are refused when the
  geometry changed. Element lists have `ref_N`-style refs.
- **Heavy resources come from a capped pool** ([processes.md](processes.md)): a full pool queues, never evicts.
- Everything a page or app says is untrusted text ([security.md](security.md)).

## The browser

- `BrowserPage` (`browser_page.dart`) is the interface for the agent tool, the Preview, sign-ins and the login wall.
  `backendFor` picks:
  - **OS webview** on macOS and Windows (`WebviewBrowser`; flutter_inappwebview). Agent actions are scripts in the
    content world `everyai`, so there are no native `<select>` lists, user-gesture APIs or cross-origin iframes, and a
    "full page" picture is the viewport. The macOS side is `WebviewBridge` in
    `frontend/macos/Runner/MainFlutterWindow.swift`.
  - **Chrome stream** (`StreamedPage`: headless Chrome over CDP) on Linux, under `flutter test`, and with
    `EVERYAI_BROWSER=chrome`. Electron apps use the same path. Chrome for Testing is pinned in `chrome_pin.dart`.
- `LiveBrowsers.forSession(id)` is the one page a session's agent, host tool and Preview share. It outlives runs and has
  at most 8 tabs.
- Sign-ins are per session: a jar of cookies and local storage (`browser_jar.dart`), sealed with a key in the keychain,
  saved while running, at close and at quit, deleted with the session. IndexedDB and sessionStorage aren't covered.
  "Sign in in a window" and the project profile are Chrome only.
- The login wall (`login_wall.dart`) holds the agent's call on a sign-in page until the user signs in or skips.
- Saved logins (`agent_logins.dart`): `LoginPolicy` has four switches, all on by default: use without asking, type into
  password and payment fields, authenticator codes, fill on any site. `fill_login` rechecks who drives and the site of
  the focused document right before typing. Values are scrubbed from results and never put on a command line.

## The `app` tool

One spec (`app_tool_spec.dart`) for the EveryAI harness and the MCP host; the work is in
`frontend/lib/features/code/harness/everyai/app_tools_io.dart`. `AppSources` finds apps in the session's shell output.

| Source | How | Needs |
|---|---|---|
| Flutter | VM service: semantics tree, taps, reload, logs. Evaluated expressions must be one line | A debug run in the session's shells |
| React Native | Metro → CDP; walks fibers through the DevTools hook | Metro |
| Electron | CDP on its own window | `--remote-debugging-port`; the address must belong to a session process |
| iOS Simulator | AXe (`ios_simulator_io.dart`), downloaded on first use and checked | macOS, Xcode |
| Android | adb + uiautomator; scrcpy 5 for the view (decoded to a texture on macOS, screenshots elsewhere) | The Android SDK |
| Desktop windows | A helper per OS (`desktop_helper_io.dart`) | See below |
| TUI | `bash_output {screen: true}` | — |

- **macOS:** `everyai-ax` (`frontend/tool/ax_helper/`, build with `frontend/tool/build_ax_helper.sh`). Accessibility
  first; the real pointer and keyboard only when that can't do it, after the one-time `RealInput` consent.
- **Linux:** `everyai_x11.py`, python3 and Xlib, pictures and coordinates only. Each session gets its own Xvfb
  (`nested_display_io.dart`) when it is installed, and input there needs no consent.
- **Windows:** `everyai_win.cs`, compiled on first use by .NET Framework 4's `csc.exe`; keep it **C# 5**.
- The helper sources are in `frontend/assets/helpers/`. Real input goes only to the app's own windows, waits while the
  user is active, and skips password managers. Password fields follow the `LoginPolicy` switch.
- Devices: one session holds a device at a time. Named with no device of its own, a session may take the one free
  running device.

## Environment overrides

`EVERYAI_BROWSER`, `EVERYAI_CHROME`, `EVERYAI_AX_HELPER`, `EVERYAI_DESKTOP_HELPER`, `EVERYAI_AXE`, `EVERYAI_ADB`,
`EVERYAI_SCRCPY_SERVER`, `EVERYAI_NESTED_DISPLAY=0`, `EVERYAI_REAL_INPUT=1|0`.

## Traps

- Pages of one Chrome that share a window: only the front tab paints. Each session's page gets its own window.
- Key codes come from the physical key (`key_map.dart`), not the character.
- Screencast frames are acknowledged on their own socket, or the picture freezes after a tab switch.
- A uiautomator dump takes about 2 s; reuse the tree the last action read.
- Raising an app that is already frontmost closes Tk's pop-up lists.

## Checking it

- `frontend/tool/live_apps/webview_rig.dart` (macOS): the webview backend, step by step. 31 of 33 steps passed; the two
  hover steps couldn't move the pointer.
- `frontend/tool/desktop_helpers/check_linux.sh` (container) and `check_windows_compiles.sh`.

## Never verified

Anything here on a real Windows machine (the helper is compile-checked only); React Native and Electron on real apps
apart from one Electron project; Google sign-in and passkeys in the webview; filling a login on a real device. Linux
desktop control was checked by the owner.
