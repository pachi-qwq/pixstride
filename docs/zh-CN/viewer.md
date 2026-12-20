[English](../en/viewer.md) | [简体中文](viewer.md)

<!-- doc-id: viewer; revision: 7; status: active -->

# 查看器界面

查看器是 Win32 原生应用。模态对话框用 `DialogBoxIndirectParamW`，非模态用
`CreateDialogIndirectParamW`。主窗口是标准重叠窗口带菜单栏。所有控件通过
`EnableThemeDialogTexture` 主题化。

## Windows 图标

主窗口和对话框使用 Pixstride 程序图标。系统缩放为 175%（168 DPI）时，小图标和大图标
分别使用 28 和 56 像素的图像。

升级或移动 `pixstride.exe` 后，打开 Pixstride 的「设置 → 默认应用」，再次点击
「前往 Windows 设置设为默认…」。这会为当前用户重新登记程序路径和图标，然后打开
Windows 设置。请按扩展名逐项选择 Pixstride。登记本身不会更改默认应用。

JPEG、PNG、GIF、WebP、BMP、TIFF 和 APNG 各有专用图标。`.jpg` 和 `.jpeg` 共用一个图标，
`.tif` 和 `.tiff` 也共用一个。旧关联 `Pixstride.Image` 仍可打开文件，重新登记后使用通用图片图标。
ICO 和 CUR 的格式关联用 `%1` 让 Windows 显示文件自身的图标。

Pixstride 在「打开方式」和「默认应用」中为同一扩展名登记相同的候选。
若 Windows 仍显示旧的通用图标，请在「默认应用」里为该扩展名重新选择 Pixstride。
重新登记时，只有当格式专用候选替代通用候选，程序才会移除 `OpenWithProgids` 下
旧版写入的零字节 `REG_NONE` 值。旧别名仍供已有默认关联使用。Pixstride 从不写入 `UserChoice`。

通用别名和格式专用项都设置 `AllowSilentDefaultTakeOver`。Windows 自动确定公共文件类型的
默认程序时会忽略这些项，用户仍能在「打开方式」中选择。详见
[Microsoft 的 ProgID 文档](https://learn.microsoft.com/en-us/windows/win32/shell/fa-progids)。

## 窗口尺寸

跳转对话框默认客户区 980×903 像素（168 DPI，20 个文件）。1.5 倍后客户区 1470×1354。
最大化后文件列表 3784×1784。最小客户区 352×300 DIP（`src/window/choice.rs:5500`）。

新键 `jump_window`（`src/settings.rs:35-37`）存用户上次用完时的 DIP 尺寸，只在拖拽
结束时落盘。其它选择对话框保持原尺寸。测试
`jump_dialog_gets_a_taller_list_and_a_wider_frame_than_the_other_dialogs`
（`src/window/choice.rs:5317`）钉住这条不变量。

门禁探针 `probe-jump-resize` 驱动真窗口过四档缩放（最小、1.5 倍、2 倍、工作区），
确认全部 10 个控件在客户区内，列表高度逐档严格增加。

## 导航

目录导航用 Loader 线程扫描相邻文件。CPU 缓存存解码像素，GPU 缓存存已上传纹理。
相邻文件按导航方向预载。

## 视图模式

`ViewTransform`（`src/view_transform.rs`）提供三种视图模式：

- **Fit。** 图像缩放适配客户区。基础倍率按图像和客户区尺寸计算。
- **100%。** 一个图像像素对应一个屏幕像素。
- **用户缩放。** 滚轮在 0.01 到 64.0 之间调节倍率，锚定在鼠标指针位置。

左键拖拽平移。平移有上限，防止图像完全离开视口。

## 全屏

F11 进入无边框全屏，Esc 退出。实现用 `WINDOWPLACEMENT` 和 `MonitorFromWindow` /
`GetMonitorInfoW` 恢复原窗口位置和大小（`src/window/fullscreen.rs`）。全屏期间窗口
样式去掉 `WS_SYSMENU`，退出时恢复。`DXGI_MWA_NO_ALT_ENTER` 和
`DXGI_MWA_NO_WINDOW_CHANGES` 阻止 D3D 运行时干扰。

## 双页阅读

漫画文件（ZIP、CBZ）支持双页对开阅读。对开几何以较高的一页为逻辑画布高度。页宽
按宽高比计算，让交互与绘制共用同一条页边（`src/view_transform.rs:13-18`）。光标到达
左或右边缘时翻页到上一或下一对开。

## 跳转到图片

跳转对话框列出当前目录的文件。可选集成 Everything 搜索（`src/search/everything.rs`）
实现递归查找。大目录用 `LBS_NODATA` 加 `LB_SETCOUNT`，超过 `ACCESSIBLE_ROW_LIMIT`
时虚拟化列表。

## 设置

设置存在 `%LOCALAPPDATA%\Pixstride\settings.ini`。`jump_window` 键由专用单键更新
路径写入（`src/settings.rs:391-399`），调用方不需要持有完整 `Preferences` 结构体。

对话框有四页：常规、大图缓存、默认应用、关于。缓存页插在常规与默认应用之间，
关于仍然最后。页顺序没有落盘；打开时停在哪一页由调用方传入
（`src/window/settings.rs` 的 `show`）：菜单、Alt+S 与画布入口传「常规」，
超限询问传「大图缓存」。调整页顺序因此也不会读回一个过时的下标。

大图缓存页有五行：只读的缓存位置加一颗浏览按钮（`IFileOpenDialog` 配
`FOS_PICKFOLDERS`）、提供 2 / 4 / 8 / 10 GiB 的上限下拉、提供 从不清理 / 30 / 90 / 180 天
的清理下拉、一颗「首次打开超限大图时先询问」的复选行，以及当前占用读数旁边的清空缓存按钮。位置框显示的是**实际生效**的根目录，
不只是用户选的那个：设了 `PIXSTRIDE_TILE_CACHE` 时两者不一致，
显示一个程序并没在用的路径等于撒谎。当前上限合法但不在提供的四档里时，
上限下拉会把它插进去——显示 4 GiB 而实际生效 3 GiB，比列表多一项更糟。
占用读数复用图片信息窗的 `file_size_label`，两处因此不会对不上；
它把「读不出来」与「还没有缓存」分开报，把读不出来的容量显示成 0 B
等于告诉用户缓存是空的，而事实并非如此。

清空前会确认，默认落点是「否」，确认框写清要删多少、几份，并说明只删本产品自己写的目录。
读数本来就是空的时候不弹确认框；读数**读不出来**的时候仍然弹，
因为那时我们并不知道有没有东西。删除走与过期清理同一套归属规则，
正被占用或归属不明的条目按「保留」如实报出，不静默丢掉。

每页的「恢复默认」只恢复该页自己的键。缓存页因此有独立的
`RestoreScope::LargeCache`，不与 `General` 共用：并进去会让常规页的确认框
列出四个该页根本看不见的项。确认框标题会点名当前页，早先不会。

## DPI 感知

进程通过 `SetProcessDpiAwarenessContext` 设置
`DPI_AWARENESS_CONTEXT_PER_MONITOR_AVE_V2`。应用处理 `WM_DPICHANGED` 调整窗口大小
和重排控件。棋盘底格子按显示器物理分辨率与窗口 DPI 自适应：以 1080p@100% 的 32 屏幕像素
为基准，按 4 像素步进圆整，范围 24～96；4K 屏在 96 与 168 DPI 下实测为 48 和 60 像素。
平移和图片缩放不会改变格宽与相位，由门禁 `probe-checker-background-gpu-pixels` 确认。

## 国际化

界面字符串用 `GetUserDefaultUILanguage` 选语言。翻译表在 `src/i18n.rs` 和
`src/page_text.rs`。键标签来自 `InputBindings::binding_text`
（`src/window/input_bindings.rs`），读实时键映射。测试
`default_key_labels_agree_with_the_live_mapping` 确认标签与映射一致。
