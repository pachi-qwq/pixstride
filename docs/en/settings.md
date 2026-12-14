[English](settings.md) | [简体中文](../zh-CN/settings.md)

<!-- doc-id: settings; revision: 7; status: active -->

# Settings window and canvas feedback layer

This page describes Pixstride's native Settings dialog (three standard Win32 tabs) and the
non-intrusive canvas feedback layer (clean empty launch, delayed loading progress bar, pause-only
animation bar, and recoverable failure notices). Text tables, the manifest, unified system fonts,
and the read-only default-app query chain are in [the native viewer interface](viewer-ui.md).

## Entry point and dialog structure

The Settings item in the menu bar opens a standard Win32 dropdown menu. Its first item opens the
modal Settings dialog (`WindowAction::OpenSettings` in `src/app.rs`); hovering across the menu bar
from File to Browse never triggers a modal popup. The dialog carries only ✕ in its caption and has
no resize border.

The tab strip is a native `SysTabControl32`, so Windows draws the tab strip directly and screen
readers receive standard `ROLE_SYSTEM_PAGETAB` semantics. Inside the tab display rectangle
(`TCM_ADJUSTRECT`), a borderless `DS_CONTROL` child dialog (`page_host`) hosts the controls of the
active tab and calls `EnableThemeDialogTexture(ETDT_ENABLE | ETDT_USETABTEXTURE)` so static labels,
checkboxes, combo boxes, and etched horizontal dividers inherit the tab surface without grey
rectangles.

## What each of the three tabs owns

| Tab | What it owns | Footer |
| --- | --- | --- |
| General 常规 | display language (`system` / 简体中文 / English), folder-edge behaviour (`ask` / `wrap` / `stay`), Image info file-section default (`auto` / `collapsed` / `expanded`) and Interface font (first entry is Follow system, then this machine's font families sorted case-insensitively) as native `CBS_DROPDOWNLIST` comboboxes, four preference checkboxes (remember window position and size, open at actual pixels 1:1, crisp pixels when zoomed in without smoothing, ask before moving to the Recycle Bin), settings file path with inner horizontal padding and tail visible (`...\Pixstride\settings.ini`) and Open folder | left: Keyboard and mouse…; right: Restore defaults |
| Default apps 默认应用 | concise Windows 11 system-settings guidance line, two-column native `SysListView32` (`Format` / `Opens with`, filling full client width) for all 11 supported extensions (cleaning raw legacy ProgIDs such as `jpegfile` to localized fallback names), other-or-unknown filter checkbox with right-aligned summary count, Explorer right-click Open entry (Add / Remove) | left: Open Windows Default apps…; right: Refresh |
| About 关于 | version, license (`MIT OR Apache-2.0`), runtime environment (architecture and Windows internal build) | left: Open repository, Open-source license |

All controls are standard comctl32 v6 buttons, checkboxes, combo boxes, etched dividers, and list
views with no `BS_OWNERDRAW` skinning, no nested group boxes, and no custom `ⓘ` tooltip buttons.

## Changes apply at once; there is no OK button

The dialog has neither OK nor Apply. Changing language, any preference checkbox, or either
combobox (folder-edge behaviour or Image info file-section default) writes `settings.ini`
immediately. Closing the dialog via Esc or the caption ✕
(`IDCANCEL`) keeps every change already saved. If saving to disk fails, the in-memory preference
remains unchanged, the control reverts to the persisted value, and a warning dialog (`MessageBoxW`)
explains why the change was not saved. Switching language updates the process locale immediately,
rebuilds DPI/locale fonts in place, and relabels every control, status line, and ListView column
without destroying the dialog.

Clicking Open-source license opens a local license file when present near the executable; if none
is found, a warning dialog informs the user of the `MIT OR Apache-2.0` license and repository
location instead of silently doing nothing.

Keyboard and mouse… closes Settings first and lets the main loop open the separate input bindings
dialog so two modal dialogs never stack on top of each other.

## Window height follows the active tab

Each tab lays out its own controls at a fixed `SHEET_W` (452 DIP) and computes its natural height
plus the footer band. Two upper bounds apply and the smaller one wins:

1. The work area of the monitor holding the window: `MonitorFromWindow` with
   `MONITOR_DEFAULTTONEAREST`, then `GetMonitorInfoW` for `rcWork`, converted to DIP, minus the
   measured caption and border, minus `WORK_MARGIN` (20 DIP), floored at `MIN_CLIENT_H` (180 DIP)
   so short work areas never fall back to the full cap.
2. The absolute cap `MAX_SHEET_H` (640 DIP).

The work area does not come from `SystemParametersInfoForDpi(SPI_GETWORKAREA)`. Measured on
Windows 11 25H2 on 2026-12-13, that call returns FALSE with `GetLastError` 87. When switching tabs:

* If the new height still fits inside `rcWork`, the top-left corner stays fixed (`SWP_NOMOVE`).
* If the taller tab would extend past `rcWork`, the window shifts cleanly back inside `rcWork` so
  footer buttons never leave the screen.
* Under a tight work area, `Default apps` first shrinks its `SysListView32` down to `LIST_MIN_H`
  (110 DIP). If any tab's content still exceeds the work-area budget, `page_host` enables vertical
  scrolling (`WS_VSCROLL`, scrollbar and mouse wheel) while keeping the tab strip and footer pinned.

Scaling is applied once (`px = dip * dpi / 96` using `GetDpiForWindow`).

## Interface font

The General tab's Interface font row persists as `ui_font`, default `system`. Once another family is
selected, self-drawn text (image info, the jump list, the canvas feedback layer) and the native dialog
controls all use that one face, because font definitions come from a single place:
`window::font::message_font`. Dropdown entries come from `EnumFontFamiliesExW` and **include per-user
fonts registered only under `HKCU\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts`** (those install
without administrator rights); vertical writing faces (family names starting with `@`) and symbol
families are filtered out.

Changing the face applies immediately, no restart needed: the settings dialog re-lays itself out for
the new metrics (the pixel width of a given label changes with the face, so the label column and the
page height are recomputed), the canvas feedback layer's rebuild check includes the active face name,
and the image info window recreates its own fonts when it receives `WM_SETTINGCHANGE`.

If the font is later uninstalled there is no dialog and no error: the original `ui_font` value stays in
`settings.ini` untouched, the runtime check against the enumeration fails so rendering falls back to the
system message font, and the dropdown shows Follow system at the same time — what is on screen is what
the setting says. Reinstalling the font restores the choice on the next start.

This row only swaps the face name. **It never changes the size**: height, weight and character set
always come from the system's `lfMessageFont`.

**The scope has a hard edge.** `ui_font` covers the fonts this app creates itself: the in-app dialogs
and their controls, the image info list, the jump list, and the canvas feedback layer. The menu bar at
the top of the window (`File`, `Settings`, `Browse`, `View`, `Read` and their popup items) and the title
bar are drawn by Windows using the system *menu font*. Win32 exposes no API for an application to set a
menu font, so those two areas do not follow `ui_font`; changing them means changing the system menu
font in Windows settings. This app does not owner-draw its menus and does not draw its own window frame.

The canvas feedback layer is light text on a charcoal surface (`#1E1F22`). ClearType's subpixel blending
always leaves coloured fringes on that combination, so this layer's fonts use grayscale antialiasing
(`ANTIALIASED_QUALITY`) whenever the system is not in high-contrast mode and font smoothing is on: the
same line of white text on the card's actual surface drops from 1664 fringed pixels to 0. In
high-contrast mode nothing is overridden and the quality keeps following whatever the user chose under
accessibility. The same applies when font smoothing is off.

Anti-aliasing quality is not controlled here; the app keeps the system's reported `lfQuality`. Replacing
the classic `CLEARTYPE_QUALITY` with `CLEARTYPE_NATURAL_QUALITY` (which stops snapping advances to the
pixel grid under fractional scaling) was measured at 4K 175% on this machine: for both `Segoe UI` and
`LXGW WenKai Screen` the transition-gray pixel counts and ink coverage came out **identical**, with only
a 2-pixel advance-width drift on Latin runs — which broke width agreement between self-drawn text and
native controls without removing any jaggies. It was therefore not adopted.

## Settings file location and schema

The General tab displays `%LOCALAPPDATA%\Pixstride\settings.ini` in a read-only edit field next to
Open folder, scrolling the view to the end so `...\Pixstride\settings.ini` stays visible while the
full path remains selectable and copyable. If `LOCALAPPDATA` cannot be resolved, the entire
settings-file section (divider, label, path box, and button) is hidden.

Manual editing requires lowercase `true` / `false` for boolean keys; `True` or `False` does not
match and silently falls back to the default. Legacy `theme=` keys written by older builds are
silently ignored on read and omitted on save.

| Key | Accepted values | Default |
| --- | --- | --- |
| `remember_window`, `startup_native_pixels`, `nearest_sampling`, `confirm_recycle`, `sort_reverse` | `true` / `false` | `true`, then `false` for the other four |
| `language` | `system`, `zh-CN`, `en` | `system` |
| `boundary` | `ask`, `wrap`, `stay` | `ask` |
| `info_file_default` | `auto`, `collapsed`, `expanded` | `auto` |
| `ui_font` | `system`, or an installed font family name (may contain spaces, at most 31 UTF-16 code units) | `system` |
| `sort` | `name`, `modified`, `size`, `extension` | `name` |

Unrecognised values fall back to their defaults. Saving rewrites the whole file, so manual comment
lines or extra keys do not persist.

## Restore defaults

Restore defaults appears on the General tab only. Clicking it opens a native `TaskDialogIndirect`
confirmation with `No` as the default button and lists the eight keys it resets (`language`,
`remember_window`, `startup_native_pixels`, `nearest_sampling`, `confirm_recycle`, `boundary`,
`info_file_default`, `ui_font`).
Confirmed resets write to disk first and then update the UI; sort order stays untouched. Default
apps and About have no persisted application preferences to reset.

## Background default-app probe lifecycle

Opening Settings or re-activating the Default apps tab runs the read-only association query on a
worker thread carrying a monotonic generation number. Results are delivered through a lock-guarded
mailbox that rejects stale generations (so an older slow probe can never overwrite a newer probe)
and detaches before `WM_DESTROY`. If thread creation fails, the status updates immediately to an
error notice instead of staying on Checking…. While a probe is in flight, a 500 ms fallback timer
drains the mailbox in case `PostMessageW` fails and stops as soon as results arrive or the dialog
closes.

## Canvas feedback layer

The canvas feedback layer (`src/window/notice.rs`, driven by `src/app.rs::desired_feedback`) uses
native child windows (`STATIC`, `BUTTON`, `msctls_progress32`) placed in the bottom-left corner.
Under standard themes, the floating overlay uses a darkroom charcoal HUD surface calibrated to the
`#262626`/`#2E2E2E` checkerboard (rounded charcoal backing, high-contrast light ink, a single calm
primary accent action, and a 3 DIP semantic left accent strip on alerts) rather than a bright grey
box over the dark viewport; under Windows High Contrast it reverts completely to system colours,
square borders, and standard native buttons. The layer follows four strict rules:

1. **Clean empty launch**: Opening Pixstride with no image shows only the dark-grey checkerboard
   canvas (`src/checker.rs`). There is no centred white panel or empty-state notice card.
2. **Delayed non-blocking loading progress (`400 ms` / `LOADING_NOTICE_DELAY`)**: Fast image decodes
   and cache hits produce no popup. Only when an image decode, archive open, folder scan, or
   large-image cache build remains in flight for at least `400 ms` does a compact bottom-left
   progress notice appear (`PBS_MARQUEE` while indeterminate, determinate range when row/tile counts
   are known). Switching images is never blocked during loading: requesting another image cancels the
   older generation, keeps the previous presented frame visible while waiting, updates the window
   title, and updates the progress notice in place (preserving the card `HWND` across width and
   marquee/counted transitions) if already visible. Archive pages after the first show the archive
   page status and real member name rather than temporary extracted filenames. Any failure clears
   the loading wait immediately so the progress bar never appears after an error.
3. **Pause-only animation bar**: Animated GIF, WebP, and APNG playback displays no persistent
   control bar while playing. When the user pauses playback (via Space or frame stepping), both the
   title bar and a compact native bar (`Previous frame` / `Resume` / `Next frame`) reflect the
   paused state and disappear immediately upon resuming. Mouse-clicking a playback-bar button returns
   keyboard focus to the canvas so Space resumes immediately, while Tab still lets keyboard users
   focus and operate notice buttons.
4. **Recoverable failure notices and zero focus stealing**: Recoverable load, scan, and archive
   failures show a dismissible bottom-left notice carrying a monotonic occurrence token, so
   dismissing one failure never hides a later independent occurrence of the same error. Notices
   clear automatically when the user switches images, opens another file, or presents a new image.
   (Clipboard copy errors continue to report through modal `show_error`.) Every notice window is
   created hidden, revealed with `ShowWindow(SW_SHOWNA)`, and moved with `SWP_NOACTIVATE`; it never
   calls `SetForegroundWindow` or steals focus when appearing.

## Intentional boundaries

**Keyboard and mouse remains a separate modal dialog.** `src/window/input_bindings.rs` manages its
own key-capture flow and conflict checks; it opens from the General tab footer (and the Settings
dropdown) rather than nesting inside a tab page.

**No custom Win32 dark mode.** Measurements on Windows 11 25H2 (2026-12-13) showed that standard
Win32 controls (`CBS_DROPDOWNLIST` closed face, top-level `HMENU` menu bar, and `SysTabControl32`)
have no public dark-mode rendering path in UxTheme. Partial owner-draw skinning leaves mixed light
and dark seams across dialogs, dropdowns, and scrollbars. Keeping the UI on standard native
comctl32 v6 controls avoids mixed seams, preserves native screen-reader roles and keyboard cues, and
lets Windows High Contrast schemes work directly.

## Related documents

* [Native viewer interface](viewer-ui.md): manifest, system colours, text tables, default-app query chain, capture path.
* [Terminology](../TERMINOLOGY.md): the names these documents use consistently.
