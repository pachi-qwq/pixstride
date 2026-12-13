[English](settings.md) | [简体中文](../zh-CN/settings.md)

<!-- doc-id: settings; revision: 1; status: active -->

# Settings window and canvas notice card

This page describes the three surfaces rebuilt on 2026-12-13 to follow Snipaste's design: the settings
window's shape and apply contract, the two forms a hint can take, and the card that sits on the canvas
before an image is open. Palette choices, the text tables and the default-app lookup chain are in
[the native viewer interface](viewer-ui.md). This page covers the shell only, and states the three
things that were either not achievable or deliberately not done.

## One window, one entry point

The 设置 item in the menu bar no longer carries a submenu. Clicking it, pressing `Alt+S`, or selecting
it and pressing Enter all collapse into a single `WindowAction::OpenSettings` in `src/app.rs`; the
project has no second settings window and no second shape of it. The window is a modal dialog titled
Settings with only ✕ in its caption and no resize border.

## What each of the five tabs owns

| Tab | What it owns | Footer |
| --- | --- | --- |
| General 常规 | display language (system / 简体中文 / English), remember window position and size, settings file location | none |
| Interface 界面 | app theme (system / light / dark / high contrast), accent swatch, nearest-neighbour sampling, checkerboard preview for transparency | none |
| Browsing 浏览习惯 | start at actual pixels 1:1, ask before moving to the Recycle Bin, folder-edge behaviour as three radios (ask / loop / stay) | left: Keyboard and mouse… |
| Default apps 默认应用 | which app opens each of the eleven supported extensions, other-or-unknown filter, confirm in Windows, add/remove the Explorer right-click Open entry | left: Confirm in Windows…; right: Check again |
| About 关于 | version, build target and Windows internal build, repository, license | left: Open repository, Open-source license |

One rule drives the layout: one decision per row, rows grouped, each group title sitting on its frame
line. Label and value columns each form one vertical line, and the label column width comes from
measuring that page's own labels. Browsing and Default apps have no label column because every row
carries its own text; their values start at the group frame's inner edge. Switching tabs changes the
window's size but not its position, so the top-left corner stays put.

## Changes apply at once; there is no OK button

The dialog has neither 确定 nor Apply. Theme, language, the four preference checkboxes and the three
folder-edge radios write `settings.ini` the moment they change and repaint this window; closing it
rolls nothing back. When a write fails the in-memory value stays unchanged too, so the screen never
shows a setting that was never stored. Switching language is process-wide: the locale flips first,
then every control is re-labelled in place — destroying and rebuilding the window would drop the tab
order and the list scroll position.

Two ways out: Esc and the caption ✕. Both arrive as `IDCANCEL` and both keep everything already written.

Keyboard and mouse… is the one exception. It closes this dialog and lets the main loop open the input
bindings dialog afterwards, because two nested modal layers would block the viewing itself.

## Window height follows the page

Each tab lays out its own content, so height = natural content height plus the footer band. The five
pages differ in height and the window grows and shrinks as you switch. Two limits apply and the
smaller one wins:

1. The work area of the monitor holding the window: `MonitorFromWindow` with
   `MONITOR_DEFAULTTONEAREST`, then `GetMonitorInfoW` for `rcWork`, converted to DIP, minus the
   measured caption and border, minus `MARGIN_DIP` (24 DIP).
2. The absolute cap `MAX_SHEET_H_DIP` (720 DIP). Width works the same way, clamped between 480 and
   720 DIP.

The work area does not come from `SystemParametersInfoForDpi(SPI_GETWORKAREA)`. Measured on this
machine (Windows 11 25H2) on 2026-12-13, that call returns FALSE with `GetLastError` 87, and
`SystemParametersInfoW` fails the same way. A cap built on it would fall into the fallback branch on
every pass, and the resizing would only look real.

When no monitor can be resolved (invalid handle, or `GetMonitorInfoW` returning FALSE), or the work
area converts to fewer than 200 DIP (untrustworthy values, swallowed by the non-client area), the
absolute cap is used. Never full screen height: that produces a window whose bottom edge you cannot
reach.

On a small display or at high scaling, the work area converted to DIP is often below 720 to begin
with, so the work area becomes the effective cap. Only one page gives ground when it overflows: the
ownership list on Default apps shrinks, down to 96 DIP, and gains a scrollbar. The other four pages
have no designated shrinkable control and keep their natural height rather than cutting text, and an
overflow flag is recorded for the capture harness instead of a silent clip. Scaling is applied once,
`px = dip * dpi / 96`, with `dpi` from `GetDpiForWindow`; the window first appears centred over the
main window, and tab switches pass `SWP_NOMOVE`.

## Two forms of a hint

Body text says only what to do. The sentence that explains why moves into the hover hint on the `ⓘ`
at the end of that row. The test is strict: a sentence moves only when it explains a reason (why the
accent cannot be set here, why photos look coarse once the box is ticked); what a control governs
stays in the body. Moved sentences keep their original wording and their existing i18n keys.

Four rows carry an `ⓘ`: display language, settings file location, accent colour, and
nearest-neighbour sampling.

The mouse is not required. Tabbing to an `ⓘ`, or to any tab in the strip, fires `BN_SETFOCUS`, which
calls `TTM_POPUP` and opens the hint. One tooltip control serves the whole window; `TTM_ADDTOOLW`
registers with `TTF_IDISHWND | TTF_SUBCLASS` against each child's own handle, tip width is clamped
between 360 DIP and the work area minus 40, and background and text use the system tooltip colours
rather than an invented overlay palette. Each `ⓘ` is a 16 DIP owner-drawn button: a 1px ring and the
letter `i`, drawn with `Ellipse` and `DrawTextW`, never an emoji or a symbol glyph.

## Settings file location

The field on the General tab shows the full path: `%LOCALAPPDATA%\Pixstride\settings.ini`. When
`LOCALAPPDATA` cannot be resolved the field is left empty and Open containing folder is hidden with
it; the program will not invent a path to show you. The button opens the folder that contains the
file, not the file.

Manual editing has one pitfall that was measured, not theorised: **boolean values must be lowercase
`true` / `false`**. `True` and `False` match no read branch, so that setting silently falls back to its
default, and neither the window nor the file tells you it was dropped. This was hit on 2026-12-12, and
the `ⓘ` on that row says exactly this.

| Key | Accepted values | Default |
| --- | --- | --- |
| `remember_window`, `startup_native_pixels`, `nearest_sampling`, `confirm_recycle`, `sort_reverse` | `true` / `false` | `true`, then `false` for the other four |
| `theme` | `system`, `light`, `dark`, `contrast` | `system` |
| `language` | `system`, `zh-CN`, `en` | `system` |
| `boundary` | `ask`, `wrap`, `stay` | `ask` |
| `sort` | `name`, `modified`, `size`, `extension` | `name` |

An unrecognised value falls back to its default instead of keeping the broken literal. Saving rewrites
the whole table: comment lines and extra keys you added by hand do not survive, so keep annotated notes
in a separate copy.

## Restore defaults

The Restore defaults button exists on the General, Interface and Browsing tabs only. Pressing it asks
for confirmation first, then writes this program's preference keys back to their defaults and applies
them at once. Default apps and About have no such button: the first is decided by Windows and this
window only ever queries it, and the second is a list of build-time and system facts. Neither page has
a persisted key that could be restored.

## The card on the canvas when nothing is open

An empty canvas is not a white field and not a bare "no image" label. The card answers two questions:
why there is no picture now, and where to click next.

* Nothing opened yet: heading 打开一张图片 (Open an image), body "You can also open ZIP or CBZ comic
  archives."
* The current folder has nothing browsable: heading changes to "No browsable images in this folder."
  and the primary button becomes Open another file…
* Heading and body share one font size; the hierarchy comes from weight 600, not from a larger title,
  and all text is left aligned.
* Both buttons are measured from their own text and sit in the bottom-right corner, the primary one
  (`BS_DEFPUSHBUTTON`) farthest right, with Recent folders… to its left.
* Card width is the measured natural width of the content, clamped between 240 and 420 DIP. The
  available space comes from the main window's client area minus 18 DIP at the sides and 17 DIP
  top and bottom, not from the monitor.

**The card does not take keyboard focus.** This layer calls neither `SetForegroundWindow` nor
`SetFocus`: the card is created invisible, shown with `ShowWindow(SW_SHOWNA)` once its children exist,
and every move passes `SWP_NOACTIVATE`. Its buttons carry `WS_TABSTOP` so they are reachable, but focus
stays where it was when the card appears — viewing a picture from another application does not pull the
foreground back. The other hard rule is that an empty-state card may never appear over a picture:
`desired_kind` checks both whether the canvas already has pixels and the notice kind, so a main-loop
miscount cannot put "Open an image" on top of the user's photo, and
`empty_state_never_shows_with_image` pins that.

## What was not achievable, and what was not attempted

**The keyboard and mouse editor is still a separate dialog.** Snipaste gives it a sixth tab; this
window does not. `src/window/input_bindings.rs` captures its own keystrokes and carries its own
button that writes the factory key set back, so folding it in means rewriting it as a child dialog —
a second refactor, unrelated to the three surfaces named for this round. Its entry is the
Keyboard and mouse… button in the Browsing footer. For the same reason there are no nested second-level
tabs: each page holds three or four groups, and inventing a deeper tab strip would be decoration.

**Two surfaces stay light in the dark theme**: a combo box in its closed state, and the main window's
menu bar. This is a native limit, measured on this machine (Windows 11 25H2) on 2026-12-13. A
`CBS_DROPDOWNLIST` combo box draws its display area through the UxTheme ComboBox class, which has no
dark variant; `SetWindowTheme("DarkMode_Explorer")` reaches the opened list only. For the menu, all
three routes failed: `SetPreferredAppMode` (a private uxtheme export taken by ordinal 135, with no
public name) returns success and the trace shows the previous mode being replaced, yet the menu bar and
popups stay white on dark text; applying `DarkMode_Explorer` to the `#32768` popup window produces no
visible change; applying `DarkMode_Apps` to the top-level window lightens only the menu text while the
background stays white, which reads worse, and that call was reverted. The remaining option is to own
the drawing of the whole menu bar and every combo box, which moves theme response, DPI, screen-reader
behaviour and high contrast onto this project. Both surfaces are dark text on a light field, so they
stay legible, and this round keeps the native appearance.

**The tab strip is owner-drawn buttons, not a property sheet tab control.** Each tab is a `BUTTON`
with `BS_OWNERDRAW`. It sends `BN_CLICKED` on click, and the system button still provides Tab, Enter,
Space and the focus rectangle, so a screen reader can read each tab name out loud — but it announces
five buttons, not tabs, because they are not `ROLE_SYSTEM_PAGETAB`. Left and right arrows and
Home/End are handled by this window in `WM_KEYDOWN`, and they stop at the ends instead of wrapping: in
a modal dialog, wrapping makes the user think the key did nothing. `SysTabControl32` was not chosen
because it cannot draw a dark strip in a dark dialog — the same class of limit this repository already
measured for combo boxes — and because the probe run for it returned an all-black `PrintWindow` capture
in three of four theme and style combinations, which cannot separate "actually light" from "not drawn
at all"; the decision does not rest on data that was never obtained. Owner draw buys a strip that is
controllable and pixel-verifiable in both themes, and the accessibility wording above is its price.

## Related documents

* [Native viewer interface](viewer-ui.md): palette, text tables, default-app query chain, capture path.
* [Terminology](../TERMINOLOGY.md): the names these documents use consistently.
