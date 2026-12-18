# Commandeer v2

A keyboard-first command palette for Windows, rewritten as a fully native
program: Rust + Win32 (`windows` crate), Direct2D/DirectWrite for drawing, no
WebView, no Tauri, no JavaScript. Windows 10/11 only. v1 (Tauri + React) lives
in `C:\dev\commandeer`; [`docs/v2-scope.md`](docs/v2-scope.md) records which v1
features were kept and which were removed on purpose.

## Features

- **Palette**: global toggle hotkey (default `Ctrl+Space`), Game Mode with its
  own hotkey (default `Alt+Space`, `Ctrl+G` toggles Game Mode inside the
  palette), tray icon. Fuzzy filtering ranked with frecency, list and grid
  layouts, a detail pane, breadcrumbs, toasts / HUD. Step kinds: list, text
  input with live preview, slider, form, confirmation, hotkey capture and a
  volume-mixer slider list. Escape backs out one level.
- **Scripts**: a scripts folder (`.ps1`, `.bat`/`.cmd`, `.lnk`, `.exe`;
  sub-folders become folders) with Raycast/Vicinae header directives: title,
  description, icon, keywords, `needsConfirmation`, 1–3 arguments, modes
  `fullOutput` / `compact` / `inline` / `silent` / `terminal`, `refreshTime`
  for live inline output. Commandeer never creates or seeds the folder.
- **Tools**: Time Zone Converter (also `@time 4pm bst to est` inline), Notes
  (add, remove, copy).
- **System**: Enable Dark / Light Mode, Kill Process (list and `kill <name>`),
  Set Volume per output device, Toggle Mute, Volume Mixer, System Stats panel
  (CPU, RAM, GPU).
- **Screenshot**: freeze the screen, drag a region, freehand marker with undo,
  Alt colour picker (Alt-click copies hex); saved as PNG to
  `Pictures\Screenshots` and copied to the clipboard. Own hotkey (default `Insert`).
- **Window management**: Alt-drag to move, Alt + right-drag to resize any
  window (raise on grab, fullscreen games ignored, hover indicator, smart edge
  selection, tiled-neighbour resize, Aero-Snap on move).
- **AI usage panels**: Claude, Codex and Antigravity (5-hour / weekly quota,
  reset countdowns); bars turn warning at 75 % and danger at 90 %.
- **Look and settings**: 27 colour themes plus user themes
  (`<data>\themes\*.json`) with live preview, scale, window transparency,
  toggle / game / screenshot hotkeys, scripts directory, open data / scripts
  folder, start at login, per-panel toggles, reset to defaults, test
  screenshot capture, quit, about.

## Build, run, test

```powershell
cargo build                     # debug
cargo build --release           # target\release\commandeer.exe
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

`crates/app/build.rs` embeds the application manifest (per-monitor-v2 DPI
awareness, Common Controls v6, `asInvoker`) through the MSVC linker and, when
the Windows SDK's `rc.exe` is found (`%RC%`, `PATH` or the newest Windows Kit),
the icon and version info. Without `rc.exe` the build still succeeds with a
warning; only the exe icon is missing (the tray icon is embedded separately).

Run `target\release\commandeer.exe`. It starts hidden with a tray icon and a
short "Commandeer is running" HUD. Useful switches:

| Command line | Effect |
| --- | --- |
| *(none)* | first launch: start; later launches: toggle the palette |
| `--quit` | quit the running instance (clean: tray, hotkeys, Alt-drag released) |
| `--autostart` | used by the start-at-login entry: start hidden, no HUD |
| `commandeer://…` | deep link, see below |

Set `COMMANDEER_KEEP_OPEN=1` to keep the palette open when it loses focus
(development and screenshots only).

Crate examples: `cargo run -p commandeer-ui --example demo` (palette with fake
data, also renders screenshots off-screen), `-p commandeer-system --example
probe` (read-only system probe), `-p commandeer-scripts --example list [DIR]`,
`-p commandeer-usage --example panels`, `-p commandeer-windowdrag --example
smoke`, `-p commandeer-screenshot --example auto` (scripted capture).

## Crate map

| Crate | Purpose |
| --- | --- |
| `crates/core` | Shared contract: `Item` / `Step` / `Panel` model, `Ctx` + `UiHandle`, config store, themes, paths, small shell helpers. Draws nothing. |
| `crates/ui` | The palette window: Direct2D rendering, input, navigation stack, fuzzy ranking + frecency, toasts and HUD. |
| `crates/app` | `commandeer.exe`: startup, single instance + deep links, tray, global hotkeys, config-driven services, the Settings provider, logging. |
| `crates/scripts` | Scripts folder → commands (metadata parsing, execution modes, inline live output). |
| `crates/system` | Volume, volume mixer, processes, dark/light mode, System Stats panel. |
| `crates/screenshot` | Region capture overlay, annotation, PNG encode, clipboard. |
| `crates/windowdrag` | Alt-drag move/resize (low-level mouse hook + mover thread). |
| `crates/usage` | Claude / Codex / Antigravity usage panels, Notes, Time Zone Converter. |

## Threading model

- **Main (UI) thread**: owns the palette window, the HUD and the hidden host
  window (tray icon, `RegisterHotKey`, `WM_COPYDATA` from second launches) and
  runs the one message loop. COM is initialised STA here.
- **Worker threads**: every callback in the model (`Provider::commands`,
  `search`, item actions, step loaders, slider changes, `Panel::refresh`,
  live outputs, `on_highlight`, `on_exit`) runs on a short-lived worker and may
  block. Callbacks talk back only through `Ctx` (`ctx.ui.*` posts a message
  and returns; `ctx.config.update` persists and notifies).
- **Config listeners** run on whichever thread changed the config. The app's
  listener only posts to the host window (hotkey re-registration happens on
  the main thread), spawns a thread for Alt-drag on/off, and writes the `Run`
  key for start at login.
- **Own threads** in feature crates: the Alt-drag hook and mover threads, the
  screenshot capture/overlay thread, the shell-icon loader.

## Data locations

| Path | Contents |
| --- | --- |
| `%APPDATA%\Commandeer` | `config.json`, `notes.json` (v1 notes are imported once), `frecency.json`, `themes\*.json` |
| `%LOCALAPPDATA%\CommandeerCache` | `commandeer.log` (rotated to `commandeer.old.log` past 1 MiB; crates' stderr goes there too), usage-panel caches |
| `%USERPROFILE%\commandeer\scripts` | default scripts folder (configurable) |
| `%USERPROFILE%\Pictures\Screenshots` | saved screenshots |
| `HKCU\Software\Classes\commandeer` | `commandeer://` protocol, rewritten on startup only when it points elsewhere |
| `HKCU\…\CurrentVersion\Run`, value `Commandeer` | start at login (written only when the setting changes) |

## Deep links

| URL | Action |
| --- | --- |
| `commandeer://open` (or a bare / unknown `commandeer://…`) | show the palette |
| `commandeer://screenshot` | start a region capture |
| `commandeer://command/<id>` | show the palette and navigate to root item `<id>`: folders/steps open, leaf actions are only selected — a link never runs an action |
| `commandeer://run/<id>` | legacy alias of `command/<id>` |

`<id>` may be percent-encoded (`builtin%3Asettings`). Examples:
`commandeer://command/builtin:settings`, `commandeer://command/volume:mixer`.

## Known gaps and untested items

Verified on this machine: release build starts; a second launch toggles the
palette; `commandeer://command/builtin:settings` opens Settings (also on a
cold start); `--quit` exits cleanly; a hotkey held by another app produces a
clear error toast while the other hotkey keeps working; manifest, icon and
version info are embedded.

Not exercised for real (no input is synthesised during automated testing):

- Alt-drag move/resize with a real mouse, Aero-Snap and tiled-neighbour
  resizing, the hover indicator, fullscreen-game detection.
- Mixed-DPI multi-monitor setups (palette placement, HUD, screenshot overlay
  across monitors with different scaling).
- Real mouse use in the palette (hover highlight, scrolling, clicking rows,
  form dropdowns, mixer sliders); keyboard input was tested through posted
  messages in the UI crate.
- The screenshot overlay with real mouse/keyboard (tested by its scripted
  runner), and the screenshot hotkey (it was held by v1 during testing).
- Tray icon clicks and the tray menu, the `TaskbarCreated` re-add after an
  Explorer restart, logoff (`WM_ENDSESSION`) cleanup.
- Pressing the global hotkeys; Game Mode hotkey switching in practice.
- Start at login (never toggled during testing).
- Usage panels against live accounts in every error state (rate limits,
  expired logins).

Coexistence with v1 (both installed on one machine):

- v2 rewrites `HKCU\Software\Classes\commandeer` to its own exe on startup and
  uses the same `Run` value name as v1 (`Commandeer`), i.e. v2 replaces v1's
  protocol handler and autostart entry when enabled.
- `%LOCALAPPDATA%\Commandeer` is v1's per-user install folder
  (`commandeer.exe`, `uninstall.exe`), which is why v2 keeps its log and
  caches in `%LOCALAPPDATA%\CommandeerCache`. A v2 installer must not reuse
  v1's folder blindly.
- Both versions register `Ctrl+Space` / `Insert` style hotkeys; whichever
  starts first wins and the other shows an error toast.

## Follow-ups

- **Automatic updates** (check, download, verify, restart) are in scope but not
  implemented; the "Automatic Updates" setting is hidden until then. This needs
  a decision on release hosting and code signing (v1 used Tauri's signed
  updater). `Config::auto_update` is already persisted.
- An installer / uninstaller (and the folder question above).
- Per-row colour for named icons (v1 tinted e.g. the Claude/Codex rows).
