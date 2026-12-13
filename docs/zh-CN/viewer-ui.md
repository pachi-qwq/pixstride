[English](../en/viewer-ui.md) | [简体中文](viewer-ui.md)

<!-- doc-id: viewer-ui; revision: 2; status: active -->

# 原生查看器界面

这一页说明 Windows 11 原生界面层：程序自己负责哪些表面、已确认的设计稿
（`Pixstride-界面设计.html`，SHA-256 前缀 `6c4a1e61`）如何落到 Win32，以及哪些结论是实测得到的、
哪些还只是假设。只讲界面外壳：设置窗口的五个标签、生效契约与尺寸伸缩见
[设置窗口与画布提示卡](settings.md)。解码、缓存与渲染契约仍在
[架构](architecture.md) 与各阶段文档里。

## 应用清单

`app.manifest` 在链接期由 `build.rs` 通过 `link.exe`（`/MANIFEST:EMBED` 与 `/MANIFESTINPUT`）嵌入。
在它出现之前，发布出来的可执行文件里没有任何清单资源，进程加载的是 comctl32 v5，按钮、列表、组合框
和滚动条都是经典立体边框。清单声明三件事：

1. `Microsoft.Windows.Common-Controls` 6.0.0.0，这是控件在 Windows 10 与 11 上呈现原生外观的前提。
2. `requestedExecutionLevel level="asInvoker"`，与之前的隐式行为一致：程序从不申请提权。
3. `longPathAware`，让超过 `MAX_PATH` 的路径仍能走到测试覆盖的那几条分支。

清单刻意不写 DPI 感知。`app::run` 调用
`SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)` 并把失败当作启动错误；
若清单先设好，这次调用就会失败。

## 界面表面

| 表面 | 实现 | 说明 |
| --- | --- | --- |
| 窗口边框与标题栏 | Win32 overlapped 窗口 + DWM | 标题栏承载文件名、像素尺寸、缩放、序号与状态 |
| 菜单条 | `SetMenu` 挂真实 `HMENU` | 顶层五项：文件、设置、浏览、查看、阅读 |
| 画布 | D3D11 交换链，`FLIP_DISCARD` | 不做任何文字绘制；棋盘与照片保持原色 |
| 画布反馈层 | 子窗口（`STATIC`、`BUTTON`、`msctls_progress32`） | 由 DWM 合成在交换链之上 |
| 设置、图片信息、跳转、最近文件夹、边界选项、回收站确认 | 内存对话框模板（`DialogBoxIndirectParamW`、`CreateDialogIndirectParamW`） | 设置窗口按五个标签排，标签条自绘；模板辅助见 `docs/development.md`，形态见 [设置窗口与画布提示卡](settings.md) |

画布不会新增文字绘制通路。进度与状态因此只能经标题栏加上子窗口反馈层到达用户，
`src/checker.rs` 的两档灰保持常量。

## 单层画布右键

在画布上右键只有一层九项，顺序固定，每行右侧显示当前按键：上一张、下一张、跳转到图片…、适应窗口、
原始像素 1:1、顺时针旋转 90°、复制图片、图片信息…、移入回收站。没有第二层，也没有「更多操作」；
其余命令留在菜单条里。

`menu_commands()` 是这九行的唯一来源，映射到已有的 `WindowAction` 值，所以右键、菜单条与按键三者在
语义上不可能分叉。命令号从 400 起，与菜单条的号段（1、20–39、100–107、200–219、250–279、300–319）
互不重叠，一条 `WM_COMMAND` 不会有第二种解释。按键列由 `InputBindings::binding_text` 生成：先看用户
改绑，再看内置默认，取消绑定就不显示。`default_key_labels_agree_with_the_live_mapping` 把显示用的默认
键串与真实的 `key_action` 表逐条比对——这两份信息过去是靠人工保持一致的。

## 外观

`src/theme.rs` 只管外观。`ThemeMode` 取值 `system`、`light`、`dark`、`contrast`，写在 `settings.ini`
的 `theme` 键，默认 `system`。高对比度始终优先：Windows 已启用高对比度方案时，任何模式都不得盖掉它，
因为那套配色是用户自己的选择。

强调色取自系统（`DwmGetColorizationColor`，取不到时退回 `#0078D4`），但从不直接用原色：浅色主题把它
压暗 15 %，深色主题向它混入 20 % 白，这样能复现设计稿 `accentTests` 实测表的十二行；叠在上面的文字取
黑与白中对比更高的那个。选中态底色是在表面色上混 16 % 强调色，当强调色淡到与页面分不开时退成实色强调。
单测断言的是算出来的 WCAG 比值（正文 ≥ 12:1、次要文字 ≥ 7:1、强调按钮 ≥ 4.5:1），不是靠眼看配色。

外观落地在三处：

1. 主窗口的 `DWMWA_USE_IMMERSIVE_DARK_MODE`，在窗口首次显示之前设好。
2. `WM_INITMENUPOPUP`：找到本线程的 `#32768` 弹出窗口，同时贴 DWM 属性与 `DarkMode_Explorer`
   子主题。该窗口只在这次回调期间存在。
3. 我们自己对话框的六类 `WM_CTLCOLOR*`，由 `src/window/surface.rs` 的 `Surface` 接管。

`WM_SETTINGCHANGE` 与 `WM_THEMECHANGED` 会重新查询并重新应用，所以在 Windows 里改主题或强调色时，
正在运行的查看器直接跟着变，不需要重启。

## 语言

文案分两张表，共用一个 `Locale`：`src/i18n.rs`（`TextKey`）放**必须跨入口一致**的词——菜单标签、动作名、
标题栏状态段；`src/page_text.rs`（`PageKey`）放只在某个页面出现的句子。`LanguageChoice` 取值 `system`、
`zh-CN`、`en`，写在 `language` 键，`system` 通过 `GetUserDefaultUILanguage` 解析。缺英文的键是编译错误，
不是运行时回退；交叉用例断言右键与菜单条在**两种语言下**都给同一命令同一串字。

刻意不翻译的内容：文件名、路径、扩展名、EXIF 读出的值、`Pixstride` 品牌名，以及写进注册表的字符串
（`Pixstride 图片`、`MUIVerb`）——它们描述的是系统级归属，不该随界面语言变化。诊断用的
`anyhow::Context` 文本目前仍以中文出现在错误详情里，这是已知缺口。

## 默认应用

设置窗口的「默认应用」标签列出 `crate::image::ASSOCIATION_EXTENSIONS` 的全部 11 个扩展名，
逐个显示**当前实际**由谁打开：本应用、Windows 给出的其他应用名，或查询失败时的 `未知`。查询链路
只读（先看 `HKCU\...\{ext}\UserChoice`，再 `IQueryAssociations`，再 `AssocQueryString`），这个标签
不写任何默认应用键。要改动就交给 Windows：`ms-settings:defaultapps?registeredAppUser=Pixstride`；
对话框重新被激活时列表会再查一次，所以用户在 Windows 里取消后，屏幕上留下的仍是真实归属。

资源管理器右键入口（`shell\Pixstride.OpenImage`）在同一个标签里单独管理，可撤销，且只删除带我们
自己归属标记的键。

## 图片信息

图片信息是非模态窗口，打开时仍能继续翻图，主循环用 `IsDialogMessageW` 把键盘消息交给它。基础信息立刻
画出，拍摄数据由工作线程通过 `src/image/exif.rs` 读取后投递回来。代际守卫会丢掉任何比当前画面更旧的
结果，这是快速翻图不出错的前提。四种状态在界面上互不相同：读取中、没有记录、记录不可读、只记录了一部分，
每一种都保留基础信息块。`0 EV` 是有效值并且要显示；GPS 只在经纬度都为有限值时出现，默认收起。

## 跳转与最近列表

「跳转到图片」输入即筛选。输入框是 `EDIT`，列表是虚拟化的（`LBS_NODATA` 加自绘，配合 `LB_SETCOUNT`），
所以两万张图的文件夹或压缩包不会在对话框初始化时灌入两万次 `LB_ADDSTRING`。筛选忽略大小写，并把 `\`
与 `/` 视作等价，包内路径两种写法都能命中；输入法合成期间不筛选，候选上屏后再筛。Home、End、PageUp、
PageDown 与方向键在过滤后的集合内移动，选中项再映射回原始下标。`probe_jump_twenty_thousand` 记录耗时并
断言 End 落在第 19999 项。

「最近文件夹」用最短的唯一后缀区分重名目录，以 ` › ` 连接，完整路径放在详情块里。

## 回收站确认

确认框把动作写进两个按钮，而不是用「是 / 否」，默认焦点在 取消，正文显示完整路径并说明后果（可以从
Windows 回收站还原）。只有破坏性那颗按钮能触发删除。

## 验证

仓库门禁是 `scripts/gate_nofocus.ps1`（它锁定前台并在子进程里跑 `scripts/verify_pr.ps1`）；不要直接跑
`verify_pr.ps1`，那会把焦点从用户手上抢走。原生取证由仓库外的 `Capture-Pixstride.ps1` 完成（放在本地
基准日志目录，不入库）：它只用投递消息驱动程序，把 `LOCALAPPDATA` 覆写到沙箱从而不碰用户真实设置，
并用 `PrintWindow(PW_RENDERFULLCONTENT)` 抓窗口。
四组对照实测表明，这条通路对本程序的 D3D11 交换链能取到**真实客户区**，因此这里的画布截图是可用证据；
桌面 BitBlt 那条不可用，因为 DPI 虚拟化下坐标与物理像素对不上。

以下人工验收项不能交给自动化，因为它们会抢前台或改动宿主状态：真实 shell 菜单里的资源管理器右键入口、
粘贴到其他程序的剪贴板内容、以及在资源管理器界面里做回收站还原。

## 已知限制

* 强调色对 Windows 自己绘制的那部分控件（组合框下拉、滚动条滑块）的影响只有观察结论，没有断言。
* `DwmGetColorizationColor` 在某些主题下返回的是桌面色调而非设置里的强调色；兜底路径被走过，分歧情形没有。
* 深色档下组合框的收起显示区与主窗口菜单条仍是浅色，设置窗口的标签条在读屏里是五颗按钮而不是标签页。
  这三条的原因、实测记录与取舍见 [设置窗口与画布提示卡](settings.md)。
* `settings.ini` 的值区分大小写：`True` 不等于 `true`，会被静默当作默认值。键、取值与默认值见
  [设置窗口与画布提示卡](settings.md)。
