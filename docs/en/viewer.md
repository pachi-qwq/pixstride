[English](viewer.md) | [简体中文](../zh-CN/viewer.md)

<!-- doc-id: viewer; revision: 7; status: active -->

# Viewer UI

The viewer is a native Win32 application. It uses `DialogBoxIndirectParamW` for modal dialogs
and `CreateDialogIndirectParamW` for modeless ones. The main window is a standard overlapped
window with a menu bar. All controls are themed through `EnableThemeDialogTexture`.

## Windows icons

The main window and dialogs use the Pixstride application icon. At 175% scaling (168 DPI),
the small and large icons use the 28 and 56 pixel frames.

After upgrading or moving `pixstride.exe`, open **Settings → Default apps** in Pixstride and
click **Open Windows Default apps…** again. This registers the current executable and icons
for your account, then opens Windows Settings. Choose Pixstride for each extension you want
to change. Registration alone leaves your defaults unchanged.

JPEG, PNG, GIF, WebP, BMP, TIFF and APNG have separate icons. The pairs `.jpg` and `.jpeg`,
and `.tif` and `.tiff`, each share an icon. The older `Pixstride.Image` association still opens
files and uses the generic image icon after registration. The ICO and CUR association uses
`%1` so Windows can show each file’s own icon.

Pixstride registers the same handler for each extension in **Open with** and **Default apps**.
If Windows still uses the old generic icon, choose Pixstride again for that extension in
**Default apps**. Re-registering removes only Pixstride’s old empty `REG_NONE` candidate from
`OpenWithProgids` when a format-specific handler replaces it. The old handler stays available
for existing defaults. Pixstride never writes `UserChoice`.

The generic and format-specific handlers all set `AllowSilentDefaultTakeOver`. Windows ignores
them when automatically choosing a handler for a public file type. You can still choose Pixstride
in **Open with**. See [Microsoft’s ProgID documentation](https://learn.microsoft.com/en-us/windows/win32/shell/fa-progids).

## Window sizes

The Jump to Image dialog has a default client area of 980 by 903 pixels at 168 DPI with
20 files. At 1.5x scaling the client area becomes 1470 by 1354. When maximised the file list
reaches 3784 by 1784. The minimum client area is 352 by 300 DIP
(`src/window/choice.rs:5500`).

The new `jump_window` setting (`src/settings.rs:35-37`) stores the DIP size the user last
left the dialog at. It writes to `settings.ini` only when the drag ends. Other selection
dialogs keep their original sizes. The test
`jump_dialog_gets_a_taller_list_and_a_wider_frame_than_the_other_dialogs`
(`src/window/choice.rs:5317`) pins this invariant.

The gate probe `probe-jump-resize` drives a real window through four resize steps (minimum,
1.5x, 2x, work area) and confirms all 10 controls stay inside the client area with the list
height strictly increasing at each step.

## Navigation

Directory navigation uses the Loader thread to scan adjacent files. The CPU cache holds
decoded pixels. The GPU cache holds uploaded textures. Adjacent files are preloaded in the
direction of navigation.

## View modes

`ViewTransform` (`src/view_transform.rs`) provides three view modes:

- **Fit.** The image scales to fit the client area. The base zoom is computed from the image
  and client dimensions.
- **100%.** One image pixel maps to one screen pixel.
- **User zoom.** The wheel adjusts zoom between 0.01 and 64.0, anchored at the cursor.

Left-drag pans. The pan is clamped to prevent the image from leaving the viewport entirely.

## Fullscreen

F11 enters borderless fullscreen. Esc exits. The implementation uses `WINDOWPLACEMENT` and
`MonitorFromWindow` / `GetMonitorInfoW` to restore the original window position and size
(`src/window/fullscreen.rs`). The window style drops `WS_SYSMENU` during fullscreen and
restores it on exit. `DXGI_MWA_NO_ALT_ENTER` and `DXGI_MWA_NO_WINDOW_CHANGES` prevent the
D3D runtime from interfering.

## Two-page reading

Comic files (ZIP, CBZ) support two-page spread reading. The spread geometry uses the taller
page as the logical canvas height. Page width is computed from aspect ratio to keep
interaction and drawing on the same page edge (`src/view_transform.rs:13-18`). Edge turns
advance to the next or previous spread when the cursor reaches the left or right margin.

## Jump to Image

The Jump to Image dialog lists files in the current directory. An optional Everything search
integration (`src/search/everything.rs`) adds recursive search. The dialog uses
`LBS_NODATA` with `LB_SETCOUNT` for large directories and virtualises the list above
`ACCESSIBLE_ROW_LIMIT`.

## Settings

Settings are stored in `%LOCALAPPDATA%\Pixstride\settings.ini`. The `jump_window` key is
written by a dedicated single-key update path (`src/settings.rs:391-399`) that does not
require the caller to hold the full `Preferences` struct.

The dialog has four tabs: General, Large-image cache, Default apps, and About. The cache tab was
added between General and Default apps, and About stays last. Tab order is not persisted; the dialog
opens on whichever tab its caller passes (`show` in `src/window/settings.rs`), which is General for
the menu, Alt+S and the canvas entry, and the cache tab for the over-budget prompt. Reordering tabs
therefore cannot read back a stale index.

The Large-image cache tab has five rows: a read-only cache location with a Browse button
(`IFileOpenDialog` with `FOS_PICKFOLDERS`), a limit dropdown offering 2, 4, 8 and 10 GiB, a
cleanup dropdown offering never, 30, 90 and 180 days, a checkbox asking before an oversized image
builds its cache, and a current-usage readout next to a Clear cache button. The location box shows the root that is actually in effect, not merely the one you
picked: when `PIXSTRIDE_TILE_CACHE` is set the two differ, and showing a path the program is not
using would be a lie. The limit dropdown inserts the current value when it is valid but not one of
the four offered steps, because a dropdown showing 4 GiB while 3 GiB is in effect is worse than a
five-item list. The usage readout reuses `file_size_label` from the image information window so the
two surfaces cannot disagree, and it reports "could not read" separately from "nothing cached" —
rendering an unreadable size as 0 B would tell you the cache is empty when it is not.

Clearing asks for confirmation with the default on No, states how much and how many entries will go,
and says that only folders this application wrote are removed. When the readout is already empty no
confirmation is shown at all; when it could not be read the confirmation still appears, because in
that case we do not know whether anything is there. Deletion goes through the same ownership rules
as expiry cleanup, and entries that are busy or of unknown ownership are reported as retained
rather than silently dropped.

Each tab's Restore defaults button restores only that tab's keys. The cache tab therefore has its
own `RestoreScope::LargeCache` rather than sharing `General`: folding it into General would make
the General confirmation list four items that are not visible on that tab. The confirmation heading
names the current tab, which it did not used to do.

## DPI awareness

The process sets `DPI_AWARENESS_CONTEXT_PER_MONITOR_AVE_V2` through
`SetProcessDpiAwarenessContext`. The application handles `WM_DPICHANGED` to resize the
window and re-layout controls. The checker background cell adapts to the monitor's physical
resolution and the window DPI: 32 screen pixels is the 1080p @ 100% base, the value rounds to
4-pixel steps within 24 to 96, and 48 and 60 pixels were measured on a 4K panel at 96 and 168
DPI. Panning and image zoom never change the cell size or its phase, as the
`probe-checker-background-gpu-pixels` gate step confirms.

## Internationalisation

UI strings use `GetUserDefaultUILanguage` to select the language. The translation tables
live in `src/i18n.rs` and `src/page_text.rs`. Key labels come from
`InputBindings::binding_text` (`src/window/input_bindings.rs`), which reads the live key
mapping. The test `default_key_labels_agree_with_the_live_mapping` confirms the labels
match.
