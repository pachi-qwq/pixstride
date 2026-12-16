[English](viewer.md) | [简体中文](../zh-CN/viewer.md)

<!-- doc-id: viewer; revision: 1; status: active -->

# Viewer UI

The viewer is a native Win32 application. It uses `DialogBoxIndirectParamW` for modal dialogs
and `CreateDialogIndirectParamW` for modeless ones. The main window is a standard overlapped
window with a menu bar. All controls are themed through `EnableThemeDialogTexture`.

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

## DPI awareness

The process sets `DPI_AWARENESS_CONTEXT_PER_MONITOR_AVE_V2` through
`SetProcessDpiAwarenessContext`. The application handles `WM_DPICHANGED` to resize the
window and re-layout controls. The checker background cell size is a constant 32 screen
pixels at 100%, 150%, and 200% zoom, confirmed by the
`probe-checker-background-gpu-pixels` gate step.

## Internationalisation

UI strings use `GetUserDefaultUILanguage` to select the language. The translation tables
live in `src/i18n.rs` and `src/page_text.rs`. Key labels come from
`InputBindings::binding_text` (`src/window/input_bindings.rs`), which reads the live key
mapping. The test `default_key_labels_agree_with_the_live_mapping` confirms the labels
match.
