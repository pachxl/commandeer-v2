# Commandeer v2 — scope

v2 is a full rewrite of Commandeer (v1 lives in `C:\dev\commandeer`) as a
**fully native Windows-only** program: Rust + Win32 via the `windows` crate,
Direct2D/DirectWrite for drawing, no WebView, no Tauri, no JavaScript. Linux and
macOS support is dropped.

## Removed from v2 (decided 2026-12-18)

These v1 features are intentionally **not** carried over. Do not re-add them
without an explicit decision.

| Removed feature | v1 location (for reference only) |
| --- | --- |
| Browser bookmarks search | `src/providers/bookmarks.ts`, `commands/bookmarks.rs` |
| File text preview (detail pane preview of file contents) | `read_text_preview` |
| Quick Links (add/remove, templated URLs) | `src/providers/quicklinks.ts` |
| Calculator, inline expression results, currency conversion, exchange rates | `calculator.ts`, `tools.ts` (Calculator), `commands/rates.rs`, `lib/math.ts` |
| System actions: Lock, Sleep, Hibernate, Restart, Shut Down, Log Out, Empty Trash (and their confirmations) | `src/providers/system.ts` (except dark/light mode) |
| Switch Monitor Input (DDC/CI) | `monitorInput.ts`, `commands/monitor_input.rs` |
| Per-monitor Alt+Tab | `commands/alt_tab.rs` |
| UI styles — only the default style stays (Onix glass style and the style chooser are gone) | `lib/styles.ts`, `OnixOpticalShell.tsx`, `useOnixOptics.ts` |
| All clipboard history and paste: history, encryption, Clear History, paste-to-previous | `providers/clipboard.ts`, `commands/clipboard*`, `commands/paste.rs` |
| Search: `@find` global file index, `@search` active-folder search, Everything fallback, web-search fallback, file-search roots settings | `commands/file_index.rs`, `search.rs`, `explorer.rs`, `fileSearch.ts`, `globalFileSearch.ts` |
| Launching installed applications (app list, running badges) | `providers/appLauncher.ts`, `commands/launcher.rs` |
| `Ctrl+K` action panel — and with it pin/unpin, aliases, show/hide in root and per-command hotkeys | `ActionPanel.tsx`, `lib/paletteActions.ts`, `lib/overrides.ts` |

Also gone because v2 is Windows-only: Linux layer-shell palette, COSMIC
shortcut management, macOS permissions/Accessibility/Keychain code, macOS
Alt-drag, and the "Permissions & Diagnostics" settings page.

## Kept in v2

### Palette core
- Global toggle hotkey (default `Ctrl+Space`), Game Mode with its own hotkey
  (default `Alt+Space`); tray icon to open the palette and quit.
- Fuzzy filtering of the palette's own commands, ranked with frecency
  (frequency + recency).
- List and grid layouts, detail pane (metadata + text), breadcrumb of steps.
- Step kinds: list, text input (with live preview), slider, form,
  confirmation, hotkey capture, volume-mixer style slider list.
- Escape backs out one level; search-only commands hidden from the root list.
- Toasts / HUD feedback.
- `commandeer://` deep links (`command/<id>` navigates only, `screenshot`,
  `open`), single instance.

### Scripts
- Scripts directory (PowerShell `.ps1`, `.bat`/`.cmd`, `.lnk` shortcuts,
  executables), sub-folders become folders.
- Raycast/Vicinae header directives: title, description, icon, keywords,
  `needsConfirmation`, arguments 1–3 (text/password/dropdown), modes
  `fullOutput` / `compact` / `inline` / `silent` / `terminal`, `refreshTime`
  for live inline output.

### Tools
- Time Zone Converter.
- Notes: add, remove, copy.

### System
- Enable Dark Mode / Enable Light Mode.
- Kill Process (list + `kill <name>` inline results).
- Volume: Set Volume per output device (slider), Toggle Mute, Volume Mixer
  (per-app volume/mute).
- System Stats panel (CPU, RAM, GPU).

### Screenshot tool
- Freeze screen, drag region, freehand marker annotation with undo, Alt colour
  picker (Alt-click copies hex), save PNG to `Pictures\Screenshots` and copy to
  clipboard. Own hotkey (default `Insert`).

### Window management
- Alt-drag move / Alt+right-drag resize with the full Windows feature set:
  raise on grab, fullscreen games ignored, hover indicator overlay, smart edge
  selection, tiled-neighbour resize, Aero-Snap on move.

### AI usage panels
- Claude, Codex and Antigravity usage panels (5-hour / weekly quota, reset
  countdowns).

### Look and settings
- 27 colour themes (+ user themes from `<data>\themes\*.json`), live preview.
- Scale, window transparency, toggle / game / screenshot hotkeys, scripts
  directory, open data / scripts folder, start at login, automatic updates,
  per-panel toggles, reset to defaults, test screenshot capture.

### Other
- Automatic updates (check, download, verify, restart).
- Seamless v1 → v2 migration: on the first launch v2 closes v1, imports every
  setting that still has a v2 equivalent (config, Game Mode, panel toggles,
  frecency with remapped ids, notes, user themes, usage caches, start at
  login) and takes over the autostart entry; data of the removed features
  above is reported, not imported. See README "Migrating from v1".
