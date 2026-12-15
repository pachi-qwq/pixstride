[English](viewer-ui.md) | [简体中文](../zh-CN/viewer-ui.md)

<!-- doc-id: viewer-ui; revision: 10; status: active -->

# Native viewer interface

This page describes the Windows 11 native interface layer: which surfaces the program owns, how the
approved design (`Pixstride-界面设计.html`, SHA-256 prefix `6c4a1e61`) maps onto Win32, and what has
been measured rather than assumed. It covers the viewer shell only. The settings window — its three
native tabs, apply contract, content-driven sizing, and canvas feedback layer — is in
[the settings window and canvas feedback layer](settings.md). Decode, cache and rendering contracts
stay in [architecture](architecture.md) and the stage documents.

## Application manifest

`app.manifest` is embedded at link time by `build.rs` through `link.exe` (`/MANIFEST:EMBED` and
`/MANIFESTINPUT`). Before it existed, the released executable carried no manifest resource at all, so
the process loaded comctl32 v5 and buttons, list boxes, combo boxes and scrollbars drew with the
classic bevel. The manifest declares three things:

1. `Microsoft.Windows.Common-Controls` 6.0.0.0, which is what makes controls look native on Windows
   10 and 11.
2. `requestedExecutionLevel level="asInvoker"`, matching the previous implicit behaviour: the program
   never requests elevation.
3. `longPathAware`, so paths longer than `MAX_PATH` reach the same code paths the tests exercise.

DPI awareness is deliberately absent from the manifest. `app::run` calls
`SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)` and treats failure as a
startup error; a manifest that set awareness first would make that call fail.

## Surfaces

| Surface | Implementation | Notes |
| --- | --- | --- |
| Window frame and caption | Win32 overlapped window, DWM | Title bar carries file name, pixel size, zoom, position and active state (omits default smooth scaling; displays Crisp pixels only when no-smoothing mode is active) |
| Menu bar | `SetMenu` with real `HMENU` | Five top-level dropdowns: File, Settings, Browse, View, Reading |
| Canvas | D3D11 swap chain, `FLIP_DISCARD` | No text drawing. Empty launch shows only the checkerboard; photos keep their own colours |
| Canvas feedback layer | Child windows (`STATIC`, `BUTTON`, `msctls_progress32`) | Composited by DWM above the swap chain for delayed loading progress, paused animation controls, and recoverable failures |
| Settings, image info, jump, recent, boundary, recycle | Memory dialog templates (`DialogBoxIndirectParamW`, `CreateDialogIndirectParamW`) | Settings uses native `SysTabControl32`, `EnableThemeDialogTexture` child host, and `SysListView32`; details in [the settings window and canvas feedback layer](settings.md) |

The canvas never gains a text path. Progress and status therefore reach the user through the title
bar plus the child-window feedback layer. The checkerboard (`src/checker.rs`) keeps its two dark-grey
levels (`#262626` / `#2e2e2e`) and strict screen-space zoom/pan invariance, while `cell_px_for_screen`
adapts cell width to the current monitor's physical resolution and DPI (quantized to multiples of 4
within 24–96 px, e.g. 32 px on 1080p at 100% and 60 px on 4K at 175%) and updates automatically on
monitor or DPI changes.

Hovering across the menu bar opens each top-level dropdown normally. `WM_INITMENUPOPUP` is not used
to intercept the Settings dropdown or open a modal dialog mid-hover; the first item inside the
Settings dropdown opens the Settings window.

## One-layer canvas context menu

Right-click on the canvas lists exactly nine commands in this order, each with its current key
binding in the accelerator column: Previous, Next, Jump to image…, Fit to Window, Actual Pixels 1:1,
Rotate right 90°, Copy Image, Image info…, Move to Recycle Bin. There is no second level and no
"More actions"; the remaining commands live in the menu bar.

`menu_commands()` is the only source for these rows and it maps to the existing `WindowAction`
values, so the context menu, the menu bar and the keyboard cannot diverge in meaning. Command ids
occupy the range from 400, kept apart from the menu bar ranges (1, 20–39, 100–107, 200–219, 250–279,
300–319) so that one `WM_COMMAND` never has two readings. The accelerator column is produced by
`InputBindings::binding_text`, which resolves a user rebind first, then the built-in default, and
returns nothing for an unbound command. `default_key_labels_agree_with_the_live_mapping` compares the
displayed default keys against the real `key_action` table, because those two used to be maintained
by hand.

## Comic reading

Choose a direction from **Reading** to read left to right or right to left. Press **D** to toggle
double-page view. If reading was off, this starts left to right at fit width. The cover stands
alone. The next two pages appear as `2–3 / 180` or `3–2 / 180` in screen order. **Shift+D** pairs
the first two pages when the scan has no cover. **Ctrl+Shift+D** toggles a gap of four image
pixels before zoom. All three shortcuts can be reassigned.

With the default wheel binding, scroll to an edge and continue in the same direction for two
notches. A pause longer than 500 ms resets the count. Scrolling down opens the next page or
spread at the top. Scrolling up returns to the bottom of the previous one. Hold Ctrl to zoom.

The viewer learns page sizes as it decodes nearby images in a folder or archive. A page whose
width exceeds 1.15 times its height after EXIF correction stands alone. Pairing starts again on
the next page. The loader decodes the companion alongside the main page, then preloads up to
two more pages. Both textures share one transform and a 256 MiB GPU image cache while
double-page view is enabled. If the pair cannot fit, advance one page at a time.
The separate Release test `release_spread_gpu_pixels` checks both directions, zoom, pan and
cache eviction by reading back the rendered pixels and counting cached texture bytes.

## Appearance

Pixstride uses standard Win32 comctl32 v6 controls and Windows system colours (`GetSysColor` and
`GetSysColorBrush`) for all standalone dialogs and the menu bar instead of a custom in-app dark mode
or dialog skinning layer. All native dialogs — Settings, Image info, Jump, Recent, Boundary,
Keyboard & mouse, and Recycle confirmation — follow the active Windows visual style directly. Only
the bottom-left canvas overlay (`src/window/notice.rs`) sitting directly over the dark checkerboard
uses a darkroom charcoal HUD treatment under standard themes, reverting completely to system colours
and standard buttons under Windows High Contrast.
Text on that charcoal surface is built with `ANTIALIASED_QUALITY` (grayscale) instead of the system
ClearType default: ClearType lays one grey coverage ramp out across the red, green and blue subpixels,
and light glyphs over a dark fill turn that offset into coloured fringing at the glyph edges. Two cases
keep the system quality untouched — Windows High Contrast, because that quality is the user's own
accessibility choice and the card falls back to system colours there anyway, and font smoothing turned
off, because then nothing is subpixel-blended and there is no fringe left to remove.
`window::font::dark_surface_quality` makes that decision, and the resulting quality is part of the
overlay's font cache key so a High Contrast toggle cannot leave the old handles and their measured line
heights in place. `dark_card_text_draws_without_subpixel_fringing` measures a line of white text on the
card's real surface: 0 fringed pixels through the production path, and a forced ClearType control in the
same test must stay above 0 so the first assertion cannot pass by measuring nothing. The control measured
1664 and 1876 on the development machine — its magnitude follows the system message font, which is why the
assertion only requires a positive number instead of comparing against one.

Where a control paints custom row layouts (such as the two-column Image info list and the
Jump/Recent list) or secondary hint text (`WM_CTLCOLORSTATIC`), it queries `GetSysColor` /
`GetSysColorBrush` directly rather than keeping a hand-built palette; under standard themes,
readable secondary labels blend `COLOR_WINDOWTEXT` with the surface colour instead of reusing
disabled `COLOR_GRAYTEXT`, and under Windows High Contrast they fall back strictly to system
foreground colours. All dialogs and owner-drawn controls share one font helper
(`src/window/font.rs`): `message_font` reads Windows' `SPI_GETNONCLIENTMETRICS` message font
directly across all locales without overriding the face name, preserves the system's font-smoothing
quality when smoothing is enabled, and switches automatically whenever the user changes the Windows
system font. `apply_edit_padding` gives single-line and multiline `EDIT` controls DPI-scaled inner
margins (`EM_SETMARGINS` / `EM_SETRECTNP`). `WM_SETTINGCHANGE` and `WM_THEMECHANGED` trigger
relayout and repaint so system appearance, font, or language changes apply without a restart.

## Language

Text lives in two tables that share one `Locale`: `src/i18n.rs` (`TextKey`, `LanguageChoice`) holds
wording that must be identical across entries — menu labels, action names, title-bar state words,
and key-binding options — and `src/page_text.rs` (`PageKey`) holds page-local sentences.
`LanguageChoice` is `system`, `zh-CN` or `en`, persisted under `language`; `system` resolves through
`GetUserDefaultUILanguage`. A key that has no English half is a compile error, not a runtime
fallback, and cross-checks assert that the context menu and the menu bar render the same command with
the same string in **both** languages.

What is intentionally not translated: file names, paths, extension names, values read from EXIF, the
`Pixstride` brand, and the strings written into the registry ("Pixstride 图片", `MUIVerb`) — those
describe system-wide ownership and must not change with the UI language. User-facing decode, WIC,
large-image stage, and settings or key-binding save errors follow the active locale; remaining
low-level `anyhow::Context` chains appear only inside collapsible diagnostic detail text.

## Default applications

The Default apps tab of the settings window lists all eleven supported extensions from
`crate::image::ASSOCIATION_EXTENSIONS` in a two-column native `SysListView32` and shows, per
extension, who actually opens it today: this application, another app named by Windows, or "Unknown"
when the query fails. The lookup chain is read-only (`HKCU\...\{ext}\UserChoice`, then
`IQueryAssociations`, then `AssocQueryString`); the program never writes a default-app key from this
tab. Confirming a change hands control to Windows through
`ms-settings:defaultapps?registeredAppUser=Pixstride`, and the list is re-queried when the dialog is
re-activated, so a cancelled dialog leaves the real ownership on screen.

The Explorer right-click entry (`shell\Pixstride.OpenImage`) is managed separately on the same tab.
It is reversible and only removes keys that carry our own ownership marker.

## Image information

Image info is a modeless window so that browsing can continue while it is open, and the main loop
routes its keyboard messages through `IsDialogMessageW`. The file name spans the full inner width
with the basic-info and GPS toggle buttons arranged horizontally underneath. Basic facts render
immediately; camera data is read on a worker thread from `src/image/exif.rs` and posted back. A
generation guard discards any result whose generation is older than the image now on screen, which
is what makes fast flipping safe. When the last image in a folder is deleted, both the canvas and
any open Image info window clear immediately and reject late EXIF replies from the deleted image.
Four states are distinct on screen — reading, no record, unreadable record, partially recorded — and
every one of them keeps the basic block accessible. Whether the File info section starts expanded or
collapsed follows `info_file_default` (`auto` by default: expands automatically when EXIF has no
record, cannot be read, or contains 4 or fewer fields, and collapses when EXIF has 5 or more fields;
manual toggling overrides the current image and resets on image or setting change). The footer holds
only the copy-shortcut hint and the Close button without redundant local-read filler text. `0 EV` is
a valid value and is displayed; GPS appears
only when latitude and longitude are both finite, collapsed by default. Expanding a section clamps
the window back into the monitor work area when needed, and when the row list hits its work-area
height cap, its client height rounds down to an integer multiple of row height so the bottom row is
never clipped in half.

## Jump and recent lists

Open Jump to image (`choose_jump`) with `Ctrl+G`. Its native `SysTabControl32` always offers
**Current folder** (`Ctrl+1`) and **Open path** (`Ctrl+2`). Typing or pasting an absolute drive
path in Current folder switches to Open path. With no image loaded, the dialog starts in Open path.

Jump to image is the only choice dialog with a resizable frame: `WS_THICKFRAME` and `WS_MAXIMIZEBOX`
replace `DS_MODALFRAME`, so it can be dragged to a new size and maximised. Its default client area is
560 DIP wide with the list band capped at 360 DIP (about 12 visible rows, measured row height
deciding the exact count); Recent folders and the other choice dialogs keep their 436 DIP width and
240 DIP band unchanged. `WM_GETMINMAXINFO` clamps the window from below — width is the narrowest that
still leaves the count line and both buttons unclipped, height is the top band plus the minimum list
band plus the bottom band — and from above to the monitor work area. Every `WM_SIZE` and
`WM_DPICHANGED` re-lays the controls out from those anchors: the list absorbs the vertical delta, the
tab strip, filter label and filter box follow the width, the count line and the Cancel / Open buttons
stay anchored to the bottom, and the empty-state block stays centred in the list band. The size in use
when a drag or a maximise ends is written to `settings.ini` as `jump_window` (DIP `width x height`) and
is read back on the next open; unreadable values silently fall back to the default size, and Restore
defaults clears the key. `release_jump_resize_probe` drives a real dialog through several sizes and
reports the measured control rectangles.

If Everything is running when the dialog opens, **Search everywhere** (`Ctrl+3`) searches its local
index for images and ZIP/CBZ archives. Start Everything and reopen the dialog if the tab is missing.
`Ctrl+Tab` cycles through the available tabs. Type a keyword, check the parent folder to distinguish
identical names, then press Enter or double-click a result to open it. The list shows up to 200 matches.
An empty field sends no query.

A worker owns a message-only window for the lifetime of the search session. It waits 80 ms after
the last edit before sending a [local Everything query](https://www.voidtools.com/support/everything/sdk/ipc_c_example/)
via `WM_COPYDATA`. The send timeout is 300 ms. Only the latest query can populate the list.
Closing the dialog stops the worker and waits for it to exit. Pixstride runs as `asInvoker` and
uses the existing index without installing a service.

In Current folder mode, the `EDIT` box filters as you type. Lists up to
`ACCESSIBLE_ROW_LIMIT` (512 entries, covering every Recent folders list and ordinary folders) keep
`LBS_HASSTRINGS` so screen readers can read each item directly, while larger folders or archives
switch to virtualization (`LBS_NODATA` plus owner draw with `LB_SETCOUNT`) so 20,000 entries do not
push 20,000 `LB_ADDSTRING` calls through dialog initialisation. In Open path mode, directory
listings are cached per parent folder (folders first, then supported images and ZIP/CBZ archives,
prefix hits ranked before substring hits) and bare `Tab` completes the longest common prefix or
selected folder/file path. Both the search/path input and the full-name detail box receive DPI-scaled
inner padding (`EM_SETMARGINS` / `EM_SETRECTNP`). Filtering normalises case and treats `\` and `/`
as equivalent so archive member paths match either spelling; composition events from an input method
suppress filtering until the candidate is committed. Whether the full-name detail band opens is
decided by measured pixel width (catching wide CJK names under 36 characters), and clearing a
zero-match filter restores both the list and the detail band. Home, End, PageUp, PageDown and the
arrows move within the filtered set, and the selection maps back to the original index. Mouse-wheel
scrolling runs through a subclassed offscreen double-buffered painter with per-width folded UTF-16
row caching, 32-bit scrollbar tracking, and a `DwmFlush` VSync pacer that matches the monitor's
native refresh rate (60/120/144/240 Hz) without polling while idle. `probe_jump_twenty_thousand`
records the timings and asserts that End lands on entry 19999.

Recent folders distinguish same-named directories by showing the shortest suffix that is unique among
the entries, joined with ` › `, and keep the full path in the detail block.

## Recycle confirmation

The confirmation names the action on both buttons instead of using Yes / No, puts the default focus
on Cancel, shows the full path and states the consequence (restorable from the Windows Recycle Bin).
The destructive button is the only path that deletes. Deleting is refused whenever the selected
image is still loading and not yet presented on canvas, preventing accidental removal of an unseen
target; removing the final image in a folder clears the rendered frame back to the checkerboard.

## Verification

`scripts/gate_nofocus.ps1` (which locks the foreground and runs `scripts/verify_pr.ps1` in a child
process) is the repository gate; never run `verify_pr.ps1` directly, because it would take focus from
the user. Native evidence is produced by a `Capture-Pixstride.ps1` harness kept outside the
repository in the local bench log directory, which drives the program with posted messages only,
sandboxes `LOCALAPPDATA` so real user settings are untouched, and captures windows with
`PrintWindow(PW_RENDERFULLCONTENT)`. Measured against four controls, that capture path returns the
real client area for this program's D3D11 swap chain, so canvas screenshots are admissible evidence
here; the desktop BitBlt path is not, because coordinates and physical pixels disagree under DPI
virtualization.

Manual acceptance that automation must not perform, because it would steal focus or mutate host state:
the Explorer right-click entry in a real shell menu, clipboard paste into another application, and
recycle-bin restore from the shell UI.

## Known limits

* `settings.ini` values are case-sensitive: `True` is not `true` and silently yields the default.
  Legacy `theme=` keys from older builds are ignored on load and omitted when saving. The active
  keys, accepted values and defaults are listed in
  [the settings window and canvas feedback layer](settings.md).
* Pixstride intentionally does not ship a custom Win32 dark mode for native dialogs or the menu bar;
  the measured Windows 11 native control boundaries behind this choice are documented in
  [the settings window and canvas feedback layer](settings.md).
