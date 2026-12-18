# Commandeer v2

A keyboard-first command palette for Windows, rewritten as a fully native
program: Rust + Win32 (`windows` crate), Direct2D/DirectWrite for drawing, no
WebView, no Tauri, no JavaScript. Windows 10/11 only. v1 (Tauri + React) lives
in `C:\dev\commandeer`; [`docs/v2-scope.md`](docs/v2-scope.md) records which v1
features were kept and which were removed on purpose.

## Features

- **Palette**: global toggle hotkey (default `Ctrl+Space`), Game Mode with its
  own hotkey (default `Alt+Space`, `Ctrl+G` toggles Game Mode and `Ctrl+,` opens Settings inside the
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
  folder, start at login, per-panel toggles, import from Commandeer v1, reset
  to defaults, test screenshot capture, quit, about.
- **Migration from v1**: the first launch imports every v1 setting, notes,
  command ranking and themes and takes over from v1 — see
  [Migrating from v1](#migrating-from-v1).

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
| `--import-v1` | re-import Commandeer v1's settings, notes, ranking and themes (no takeover); sent to the running instance if there is one |
| `--import-v1 --dry-run [file]` | print the full migration plan as JSON to `file` or stdout; changes nothing (no writes, no process kills, no registry changes) |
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
| `crates/app` | `commandeer.exe`: startup, single instance + deep links, tray, global hotkeys, config-driven services, the Settings provider, logging, the v1 → v2 migration (`src/migrate`: LevelDB/Snappy reader, mapping, takeover). |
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
| `%APPDATA%\Commandeer` | `config.json`, `notes.json`, `frecency.json`, `themes\*.json`, `migration.json` (v1 import marker + report) |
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
- The v1 takeover against the real running v1: closing is tested with a
  dummy `commandeer.exe` process, and the import against the real v1 data
  only through `--import-v1 --dry-run` (the real migration happens on the
  first release launch). `WM_CLOSE` shutting v1 down gracefully is untested
  (the dummy has no windows, so the test exercises the terminate path).

Coexistence with v1 (both installed on one machine):

- The first v2 launch takes over from v1 (see below). After that, v2 rewrites
  `HKCU\Software\Classes\commandeer` to its own exe on every startup and uses
  the same `Run` value as v1 (`Commandeer` — value names are
  case-insensitive, v1 wrote `commandeer`), so v2 replaces v1's protocol
  handler and autostart entry rather than duplicating them.
- `%LOCALAPPDATA%\Commandeer` is v1's per-user install folder
  (`commandeer.exe`, `uninstall.exe`), which is why v2 keeps its log and
  caches in `%LOCALAPPDATA%\CommandeerCache`. A v2 installer must not reuse
  v1's folder blindly.
- If both run at once, both register `Ctrl+Space` / `Insert` style hotkeys;
  whichever starts first wins and the other shows an error toast.

## Migrating from v1

On its first launch (no `%APPDATA%\Commandeer\migration.json` yet) v2 migrates
from v1 before it loads its config or registers anything:

1. **Takeover** (release builds): v1 is closed first so its last settings are
   on disk — processes named `commandeer.exe` whose full path is v1's `Run`
   target, its `commandeer://` handler target,
   `C:\dev\commandeer\bin\commandeer.exe` or
   `%LOCALAPPDATA%\Commandeer\commandeer.exe` (never v2's own exe) get
   `WM_CLOSE`, then `TerminateProcess` after ~2 s; v2 waits for them and their
   WebView2 processes to exit.
2. **Import**: from `%APPDATA%\dev.commandeer` (the legacy
   `dev.commandeer.app` only if that is missing) and v1's WebView2
   localStorage (`%LOCALAPPDATA%\dev.commandeer\EBWebView\Default\Local
   Storage\leveldb`, read from a temp copy by a small built-in LevelDB +
   Snappy reader; v1's files are never written and its LOCK never taken).
3. **Start at login** (release builds): if v1 had its `Run` value, it now
   points at v2.
4. A toast says "Imported your Commandeer v1 settings"; details are in the
   log and in `migration.json` (sources, every setting and where it came
   from, the id mapping, what was skipped and why).

What moves:

| v1 | v2 |
| --- | --- |
| `config.json`: scripts directory (as is), theme, transparency, scale, Alt-drag, automatic updates, toggle / game / screenshot hotkeys (absent = v1's defaults `Ctrl+Space` / `Alt+Space` / `Insert`) | `config.json` |
| localStorage: Game Mode, System Stats / Claude / Codex / Antigravity panel toggles | `game_mode`, `panels` |
| localStorage frecency (ranking) | `frecency.json`, ids remapped: `script:<absolute path>` → `script:<path relative to the scripts folder>`, `folder:<name>` → `script:<name>`, `builtin:screenshot` → `screenshot:take`, old `settings:open` → `builtin:settings`, old `process:kill` → `builtin:kill-process` (merged when two ids meet); ids of removed features, deleted notes and scripts no longer in the folder are dropped |
| `notes.json` | `notes.json` (replaced, same ids) |
| `themes\*.json` | `themes\*.json` |
| Usage-panel caches in localStorage | `%LOCALAPPDATA%\CommandeerCache\*-usage.json` (refetched on first open) |
| `Run` value present | `start_at_login = true` |

Not migrated (the features were removed, see [`docs/v2-scope.md`](docs/v2-scope.md)):
`overrides.json` (pins, aliases, per-command hotkeys — the `Ctrl+K` action
panel), `quicklinks.json`, clipboard history (`clipboard.db`), the file index
(`file_index.db`) and `search_paths`, `rates.json`, `snippets.json`,
`ui_style` (v2 always uses the default style), `per_monitor_alt_tab`, the
web-search toggle, "don't ask again" confirmations, and v1's runtime caches.

Re-running and previewing:

- **Settings → Import Settings from Commandeer v1** (confirmation required) or
  `commandeer.exe --import-v1` re-imports and **overwrites** v2's settings,
  notes, ranking and themes with v1's current data. No takeover: v1 is not
  closed and the `Run` value is only changed through the normal start-at-login
  setting.
- `commandeer.exe --import-v1 --dry-run [file]` prints the full plan as JSON
  (no note contents) and changes nothing.

Debug builds never close v1 or touch the `Run` value: they import (including
`start_at_login`) and mark the takeover as pending, so the first release run
redoes the migration with the full takeover (overwriting what the debug run
wrote).

Rollback: quit v2 (tray → Quit, or `commandeer.exe --quit` with v2's exe),
turn off v2's Settings → Start at Login, then start v1's exe again
(`C:\dev\commandeer\bin\commandeer.exe`) and re-enable its autostart from
v1's settings (or its tray menu). v1 re-registers `commandeer://` when it
starts. v1's data was never modified, so it is exactly as you left it.

## Follow-ups

- **Automatic updates** (check, download, verify, restart) are in scope but not
  implemented; the "Automatic Updates" setting is hidden until then. This needs
  a decision on release hosting and code signing (v1 used Tauri's signed
  updater). `Config::auto_update` is already persisted.
- An installer / uninstaller (and the folder question above).
- Per-row colour for named icons (v1 tinted e.g. the Claude/Codex rows).
