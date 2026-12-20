[English](viewer.md) | [简体中文](../zh-CN/viewer.md)

<!-- doc-id: viewer; revision: 8; status: active -->

# Viewer UI

Press `Ctrl+O` to open an image, a ZIP file, or a CBZ file. You can also choose
**Open image or archive…** from the **File** menu. To open a folder by path, use
[Jump to Image](#jump-to-image).

The shortcuts below use the default bindings. To change them or the mouse controls, choose
**Keyboard and mouse…** from the **Settings** menu.

## Navigation

In normal browsing, use the arrow keys to move through the current folder or archive.

| To do this | Press |
|---|---|
| Go back or forward one image | `Left` or `Right` |
| Go back or forward ten images | `Page Up` or `Page Down` |
| Go to the first or last image | `Home` or `End` |

When you open a standalone multipage TIFF, `Left` and `Page Up` each go back one page.
`Right` and `Page Down` each advance one page. Press `Home` or `End` to reach the first or
last page. Step back from the first page or forward from the last to open the adjacent file
in the folder. Inside a ZIP or CBZ archive, each TIFF counts as one entry.

Use the **Browse** menu to change the sort order or return to a recent folder. The Loader thread scans
the folder, and Pixstride can preload the next and previous images. The CPU cache holds decoded
pixels. The GPU cache holds textures that Pixstride has already uploaded.

## Jump to Image

Choose **Jump to Image…** from **Browse**, or right-click the image and choose the same command.
Press `Ctrl+Tab` to cycle through the available tabs.

- **Current folder** (`Ctrl+1`). Type part of a name to filter the list. In an archive, the list
  shows one entry per image file, including TIFF. When you open a standalone multipage TIFF,
  the list shows page numbers.
- **Open path** (`Ctrl+2`). Type or paste a local folder or image path. Press `Tab` to complete it.
- **Search everywhere** (`Ctrl+3`). Search the Everything index for images and archives.
  If the tab is missing, start Everything and reopen **Jump to Image**.

Select an image and choose **Open**. On **Open path**, double-click a folder to look inside.
If the folder contains images at its top level, select the folder and choose **Open** to
start viewing them.

If a screen reader announces only the row number, check the selected item's read-only details
when available. For up to 512 initial entries (`ACCESSIBLE_ROW_LIMIT`), the Win32 list stores
each row's text. Above that limit, Pixstride draws the rows and updates the count with
`LBS_NODATA` and `LB_SETCOUNT`. The native list then has no row text to read aloud.

## Window sizes

Drag a border of **Jump to Image** to show more files. When you finish the drag, Pixstride saves
the new client size in device-independent pixels (DIP) under `jump_window` in `settings.ini`.
`Preferences::store_jump_window` in `src/settings.rs` updates only that key. Other selection
dialogs keep their own sizes.

The client area excludes the title bar and borders. In a recorded example with 20 files at
168 DPI, it measured 980 × 903 pixels at the default size and 1470 × 1354 pixels after a
1.5× resize. With the window maximized, the **list** measured 3784 × 1784 pixels.

The minimum client size in the layout test with a details area is 352 × 300 DIP.
In `src/window/choice.rs`,
`jump_dialog_gets_a_taller_list_and_a_wider_frame_than_the_other_dialogs` checks that
**Jump to Image** opens wider and shows more rows than other selection dialogs for long lists.
A separate check, `probe-jump-resize`, resizes a real window
to the minimum, 1.5× and 2× that size, then almost the full work area. All 10 controls must
stay inside the client area, and the list must grow taller at each step.

## View modes

Choose a starting scale from **View**. Each choice resets the zoom and pan.

| Command | What you see |
|---|---|
| **Fit to Window** (`F`) | The whole image fills as much of the window as its proportions allow. |
| **Fit large images only** | Small images stay at their original size. Larger images shrink to fit. |
| **Fit to width** or **Fit to height** | One dimension fits the window. Drag to see the rest. |
| **Actual Pixels 1:1** (`1`) | One image pixel occupies one screen pixel at 100%. |

Point at a detail and turn the wheel to zoom around it. Use `+` and `-` to zoom around the
window center. `ViewTransform` in `src/view_transform.rs` multiplies the starting scale by a
zoom factor of 0.01 to 64.0.

Hold the left mouse button and drag to pan. If you lose sight of the image, press `F` to
center it and fit it to the window.

Press `R` to rotate clockwise, `Shift+R` to rotate counterclockwise, or `H` to flip the image
horizontally. Press `0` for **Reset View** to undo rotation and mirroring and fit the image
again. In comic reading mode, reset fits the page to the window width.

## Fullscreen

Press `F11` to hide the menu and window frame and fill the current monitor. Press `Esc` or
`F11` to restore the window. If you disconnected the original monitor, Pixstride fits a
nonmaximized window into the nearest available work area.

The fullscreen code in `src/window/fullscreen.rs` uses `MonitorFromWindow` and `GetMonitorInfoW`
to find the display. It saves `WINDOWPLACEMENT` before entering fullscreen and restores the
window position, size, and styles, including `WS_SYSMENU`, on exit.
`DXGI_MWA_NO_ALT_ENTER` and `DXGI_MWA_NO_WINDOW_CHANGES` keep DXGI from switching modes or
changing the window.

## Two-page reading

Open a folder of images or a comic in ZIP or CBZ format. Standalone multipage TIFFs display
one page at a time.

1. In **Reading**, choose **Comic reading (left to right)** or **Comic reading (right to left)**.
   Pixstride fits the page to the window width. In right-to-left mode, `Left` moves forward.
2. Press `D` for **Double-page view**. The cover starts on its own.
3. If the wrong pages face each other, press `Shift+D` to shift the pairs by one page.
   Use `Ctrl+Shift+D` to show or hide the 4-pixel gap.

In comic mode, the wheel scrolls the page. At the bottom, scroll down two more notches
to advance. At the top, scroll up two notches to go back. The count resets if you change
direction or pause for more than 500 ms. Hold `Ctrl` while you turn the wheel to zoom.

A spread uses the taller page's height and preserves both aspect ratios. Drawing and pointer
input use the same page boundary. Pages wider than 1.15 times their height appear alone.
Choose **Normal browsing** from **Reading** to leave comic mode.

## Windows icons

The main window and top-level dialogs use the application icon inside `pixstride.exe`.
At 175% scaling (168 DPI), Windows can use the 28 × 28 and 56 × 56 pixel frames for the
small and large icons.

### Choose which files open in Pixstride

After an upgrade or a move, start the copy of `pixstride.exe` you want to keep using.

1. Open the **Settings** menu and choose **Windows default apps…**. Pixstride registers the
   current executable and icons for your account, then opens Windows Settings. Your defaults
   stay unchanged until you choose an app in Windows.
2. On Windows 11, Pixstride tries to open its own **Default apps** page. If you see
   **Set default**, you can use it or choose individual file types. On Windows 10, or if
   the shortcut fails, Pixstride opens the general **Default apps** page. Find Pixstride
   there or choose defaults by file type.
3. For example, choose Pixstride for both `.jpg` and `.jpeg` to open either type of JPEG file.
   The two extensions share an icon, but Windows stores a separate choice for each.
4. To check the result, choose **Settings** from Pixstride's **Settings** menu. On the
   **Default apps** tab, choose **Refresh**. The list is read-only. To change another
   association, select **Open Windows Default apps…** on the same tab.

To add a separate File Explorer command without changing defaults, select **Add entry** on
that tab. Pixstride registers the command only for the [11 file extensions](formats.md#decoding-paths)
listed under Decoding paths. In File Explorer, right-click a single image with one of those
extensions. On Windows 11, choose **Show more options**.
Even in English, the command reads **用 Pixstride 打开**, which means "Open with Pixstride."
Use **Remove entry** to remove the command.

### If a file still has the generic icon

JPEG, PNG, GIF, WebP, BMP, TIFF, and APNG each have a format icon. Like the JPEG extensions,
`.tif` and `.tiff` share one icon. For `.ico` and `.cur`, the icon location is `%1` so Windows
can display the file's own icon.

An existing default can still use the older `Pixstride.Image` handler. Files open in
Pixstride but keep the generic icon. After registration, choose Pixstride again for that
extension in **Default apps** to use the format icon.

For each extension, Pixstride registers the same handler in **Open with** and **Default apps**.
When a format handler replaces the generic one, registration removes only the old zero-byte
`REG_NONE` value for `Pixstride.Image` under `OpenWithProgids`.
Pixstride never writes `UserChoice`.

Both the generic and format-specific handlers set `AllowSilentDefaultTakeOver`. Windows skips
them when it automatically selects a handler for a public file type. You can still select
Pixstride in **Open with**.
See [Microsoft's ProgID documentation](https://learn.microsoft.com/en-us/windows/win32/shell/fa-progids).

## Settings

Press `Alt+S` to open the **Settings** menu, then choose **Settings**. The dialog opens on
**General**. It also has tabs for **Large-image cache**, **Default apps**, and **About**.
Pixstride saves preferences in `%LOCALAPPDATA%\Pixstride\settings.ini`. It does not save the
tab order or the last tab you visited. The caller of `show` in `src/window/settings.rs`
chooses the opening tab.

### Manage the large-image cache

On **Large-image cache**, choose **Browse…** to select a folder. The read-only path shows
the folder in use. If `PIXSTRIDE_TILE_CACHE` is set, it takes precedence over your choice.

- **Cache limit** defaults to 2 GiB. Choose 2, 4, 8, or 10 GiB. The list also shows a valid
  saved value between 1 and 10 GiB if it differs from those choices.
- **Cleanup (by build date)** uses the date Pixstride built the cache. Choose 30, 90, or
  180 days, or **Never**. The default is 90 days.
- **Ask before caching an oversized image** is on by default. If you turn it off, Pixstride
  can retry with a higher limit for one build when it detects at least 25% more free space
  than the cache needs.

If the cache would exceed the limit, **Build as suggested** raises it for that build alone.
It leaves the folder and saved limit unchanged. **Open settings** takes you directly to
**Large-image cache**. The environment variable `PIXSTRIDE_TILE_CACHE_GIB` overrides both
the saved limit and the one-time limit.

### Free disk space

Check **Current usage** before you choose **Clear cache**. The confirmation shows the size
and entry count when known. **No** is the default.

- If the cache is empty, Pixstride skips confirmation.
- If Pixstride cannot read the size, it still asks for confirmation. The prompt
  shows zero for both values even though the size and count are unknown.

Choose **Yes** to delete only cache folders that Pixstride can identify as its own.
Manual and automatic cleanup both keep busy entries and entries of uncertain ownership.
After manual cleanup, Pixstride reports what it kept. Your original images stay intact.
The next time you open an affected image, Pixstride rebuilds its cache.

### Restore preferences

**Restore defaults** names the current tab in the confirmation. On **General**, it also
forgets the saved **Jump to Image** size. On **Large-image cache**, it resets only the four
cache preferences (`RestoreScope::LargeCache`). Restoring preferences does not clear the cache.

### Win32 dialog controls

Pixstride uses `DialogBoxIndirectParamW` for modal dialogs and `CreateDialogIndirectParamW`
for modeless ones. The settings page uses `EnableThemeDialogTexture` for the tab background.
**Browse…** opens the Windows folder picker with `IFileOpenDialog` and `FOS_PICKFOLDERS`.
The cache tab and **Image information…** both format sizes with `file_size_label`.

## DPI awareness

When you move a window between displays with different scaling, Pixstride handles
`WM_DPICHANGED` to resize the window and lay out its controls again. It requests per-monitor
scaling with `SetProcessDpiAwarenessContext` and `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.

The transparency checkerboard stays fixed at the top left of the viewing area as you pan
and zoom. Cell width depends on the display resolution and window DPI. At 1080p and 100% scaling,
each cell is 32 screen pixels wide. Width varies in steps of 4 pixels between 24 and 96.

On a 3840 × 2160 display, a hidden-window GPU test measured 48 and 60 pixels with simulated
inputs of 96 and 168 DPI. The test read the render target without moving between physical
monitors. `probe-checker-background-gpu-pixels` checks that pan and zoom preserve the pattern.

## Internationalisation

On **General**, set **Display language** to **English**, **简体中文**, or **Use system language**.
The system option uses `GetUserDefaultUILanguage`. A Chinese Windows display language selects
Simplified Chinese. All other display languages select English.

Pixstride keeps translations in `src/i18n.rs` and `src/page_text.rs`.
`InputBindings::binding_text` in `src/window/input_bindings.rs` reads the current shortcuts.
`default_key_labels_agree_with_the_live_mapping` checks the default labels against the bindings.
