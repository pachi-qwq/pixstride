[English](viewer-ui.md) | [简体中文](../zh-CN/viewer-ui.md)

<!-- doc-id: viewer-ui; revision: 2; status: active -->

# Native viewer interface

This page describes the Windows 11 native interface layer: which surfaces the program owns, how the
approved design (`Pixstride-界面设计.html`, SHA-256 prefix `6c4a1e61`) maps onto Win32, and what has
been measured rather than assumed. It covers the viewer shell only. The settings window — its five
tabs, apply contract and content-driven sizing — is in [the settings window and canvas notice
card](settings.md). Decode, cache and rendering contracts stay in [architecture](architecture.md)
and the stage documents.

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
| Window frame and caption | Win32 overlapped window, DWM | Title bar carries file name, pixel size, zoom, position and state |
| Menu bar | `SetMenu` with real `HMENU` | Five top-level items: 文件, 设置, 浏览, 查看, 阅读 |
| Canvas | D3D11 swap chain, `FLIP_DISCARD` | No text drawing. The checkerboard and the photo keep their own colours |
| Canvas feedback layer | Child windows (`STATIC`, `BUTTON`, `msctls_progress32`) | Composited by DWM above the swap chain |
| Settings, image info, jump, recent, boundary, recycle | Memory dialog templates (`DialogBoxIndirectParamW`, `CreateDialogIndirectParamW`) | The settings window lays five tabs on an owner-drawn strip; template helper in `docs/development.md`, shape in [the settings window and canvas notice card](settings.md) |

The canvas never gains a text path. Progress and status therefore reach the user through the title
bar plus the child-window feedback layer, and the checkerboard (`src/checker.rs`) stays a constant.

## One-layer canvas context menu

Right-click on the canvas lists exactly nine commands in this order, each with its current key
binding in the accelerator column: 上一张, 下一张, 跳转到图片…, 适应窗口, 原始像素 1:1,
顺时针旋转 90°, 复制图片, 图片信息…, 移入回收站. There is no second level and no
`更多操作`; the remaining commands live in the menu bar.

`menu_commands()` is the only source for these rows and it maps to the existing `WindowAction`
values, so the context menu, the menu bar and the keyboard cannot diverge in meaning. Command ids
occupy the range from 400, kept apart from the menu bar ranges (1, 20–39, 100–107, 200–219, 250–279,
300–319) so that one `WM_COMMAND` never has two readings. The accelerator column is produced by
`InputBindings::binding_text`, which resolves a user rebind first, then the built-in default, and
returns nothing for an unbound command. `default_key_labels_agree_with_the_live_mapping` compares the
displayed default keys against the real `key_action` table, because those two used to be maintained
by hand.

## Appearance

`src/theme.rs` owns appearance and nothing else. `ThemeMode` is `system`, `light`, `dark` or
`contrast`, persisted in `settings.ini` under `theme`; the default is `system`. High contrast always
wins: if Windows has a high-contrast scheme active, no mode may override it, because that scheme is
the user's own choice.

The accent colour comes from the system (`DwmGetColorizationColor`, falling back to
`#0078D4`) and is never used raw. The light theme darkens it by 15 % and the dark theme mixes 20 %
white into it, which reproduces all twelve rows of the design's measured `accentTests` table; the
text drawn on top is whichever of black or white has the higher contrast. Selection colours mix 16 %
accent into the surface colour and fall back to a solid accent when the accent is too pale to differ
from the page. Unit tests assert the resulting WCAG ratios (body text ≥ 12:1, secondary text ≥ 7:1,
accent buttons ≥ 4.5:1) rather than trusting an eyeballed palette.

Theme application reaches three places:

1. `DWMWA_USE_IMMERSIVE_DARK_MODE` on the main window, set before the window is first shown.
2. `WM_INITMENUPOPUP`, which finds this thread's `#32768` popup window and applies both the DWM
   attribute and the `DarkMode_Explorer` sub-theme. The popup only exists during that callback.
3. `Surface` (`src/window/surface.rs`) for the six `WM_CTLCOLOR*` classes of our own dialogs.

`WM_SETTINGCHANGE` and `WM_THEMECHANGED` re-query and re-apply, so changing the theme or accent in
Windows updates a running viewer without a restart.

## Language

Text lives in two tables that share one `Locale`: `src/i18n.rs` (`TextKey`) holds wording that must
be identical across entries — menu labels, action names, title-bar state words — and
`src/page_text.rs` (`PageKey`) holds page-local sentences. `LanguageChoice` is `system`, `zh-CN` or
`en`, persisted under `language`; `system` resolves through `GetUserDefaultUILanguage`. A key that
has no English half is a compile error, not a runtime fallback, and cross-checks assert that the
context menu and the menu bar render the same command with the same string in **both** languages.

What is intentionally not translated: file names, paths, extension names, values read from EXIF, the
`Pixstride` brand, and the strings written into the registry (`Pixstride 图片`, `MUIVerb`) — those
describe system-wide ownership and must not change with the UI language. Diagnostic
`anyhow::Context` strings still surface in Chinese inside error detail text; that is a known gap.

## Default applications

The Default apps tab of the settings window lists all eleven supported extensions from
`crate::image::ASSOCIATION_EXTENSIONS` and shows, per extension, who actually opens it today: this
application, another app named by Windows, or `未知` when the query fails. The lookup chain is
read-only (`HKCU\...\{ext}\UserChoice`, then `IQueryAssociations`, then `AssocQueryString`); the
program never writes a default-app key from this tab. Confirming a change hands control to Windows
through `ms-settings:defaultapps?registeredAppUser=Pixstride`, and the list is re-queried when the
dialog is re-activated, so a cancelled dialog leaves the real ownership on screen.

The Explorer right-click entry (`shell\Pixstride.OpenImage`) is managed separately on the same tab.
It is reversible and only removes keys that carry our own ownership marker.

## Image information

Image info is a modeless window so that browsing can continue while it is open, and the main loop
routes its keyboard messages through `IsDialogMessageW`. Basic facts render immediately; camera data
is read on a worker thread from `src/image/exif.rs` and posted back. A generation guard discards any
result whose generation is older than the image now on screen, which is what makes fast flipping safe.
Four states are distinct on screen — reading, no record, unreadable record, partially recorded — and
every one of them keeps the basic block visible. `0 EV` is a valid value and is displayed; GPS appears
only when latitude and longitude are both finite, collapsed by default.

## Jump and recent lists

Jump-to-image filters as you type. The input is an `EDIT` and the list is virtualized
(`LBS_NODATA` plus owner draw with `LB_SETCOUNT`), so a 20,000-entry folder or archive does not push
20,000 `LB_ADDSTRING` calls through dialog initialisation. Filtering normalises case and treats `\`
and `/` as equivalent so archive member paths match either spelling; composition events from an
input method suppress filtering until the candidate is committed. Home, End, PageUp, PageDown and the
arrows move within the filtered set, and the selection maps back to the original index.
`probe_jump_twenty_thousand` records the timings and asserts that End lands on entry 19999.

Recent folders distinguish same-named directories by showing the shortest suffix that is unique among
the entries, joined with ` › `, and keep the full path in the detail block.

## Recycle confirmation

The confirmation names the action on both buttons instead of using 是 / 否, puts the default focus on
取消, shows the full path and states the consequence (restorable from the Windows Recycle Bin). The
destructive button is the only path that deletes.

## Verification

`scripts/gate_nofocus.ps1` (which locks the foreground and runs `scripts/verify_pr.ps1` in a child
process) is the repository gate; never run `verify_pr.ps1` directly, because it would take focus from
the user. Native evidence is produced by a
`Capture-Pixstride.ps1` harness kept outside the repository in the local bench log directory, which
drives the program with posted messages only, sandboxes `LOCALAPPDATA` so real user settings are
untouched, and captures windows with `PrintWindow(PW_RENDERFULLCONTENT)`. Measured against four controls, that capture path
returns the real client area for this program's D3D11 swap chain, so canvas screenshots are admissible
evidence here; the desktop BitBlt path is not, because coordinates and physical pixels disagree under
DPI virtualization.

Manual acceptance that automation must not perform, because it would steal focus or mutate host state:
the Explorer right-click entry in a real shell menu, clipboard paste into another application, and
recycle-bin restore from the shell UI.

## Known limits

* The accent colour's effect on native control parts that Windows paints itself (combo box dropdown,
  scroll thumbs) is verified only by observation, not by assertion.
* `DwmGetColorizationColor` can return the desktop tint rather than the exact Settings accent on some
  themes; the fallback path is exercised, but the divergent case is not.
* `settings.ini` values are case-sensitive: `True` is not `true` and silently yields the default.
  The keys, accepted values and defaults are listed in
  [the settings window and canvas notice card](settings.md).
* In the dark theme a combo box's closed display area and the main window's menu bar stay light, and
  the settings tab strip reads to a screen reader as five buttons rather than tabs. Cause, measured
  records and the tradeoff for all three are in
  [the settings window and canvas notice card](settings.md).
