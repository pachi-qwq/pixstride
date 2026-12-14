[English](../en/viewer-ui.md) | [简体中文](viewer-ui.md)

<!-- doc-id: viewer-ui; revision: 7; status: active -->

# 原生查看器界面

这一页说明 Windows 11 原生界面层：程序自己负责哪些表面、已确认的设计稿
（`Pixstride-界面设计.html`，SHA-256 前缀 `6c4a1e61`）如何落到 Win32，以及哪些结论是实测得到的、
哪些还只是假设。只讲界面外壳：设置窗口的三个原生标签页、生效契约、尺寸伸缩与画布反馈层见
[设置窗口与画布反馈层](settings.md)。解码、缓存与渲染契约仍在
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
| 窗口边框与标题栏 | Win32 overlapped 窗口 + DWM | 标题栏承载文件名、像素尺寸、缩放、序号与生效状态（默认平滑模式不附后缀，仅开启像素格模式时显示「像素格」） |
| 菜单条 | `SetMenu` 挂真实 `HMENU` | 顶层五项下拉菜单：文件、设置、浏览、查看、阅读 |
| 画布 | D3D11 交换链，`FLIP_DISCARD` | 不做任何文字绘制；无图启动时只保留干净棋盘，照片保持原色 |
| 画布反馈层 | 子窗口（`STATIC`、`BUTTON`、`msctls_progress32`） | 由 DWM 合成在交换链之上，仅承载慢加载进度、暂停态动图控制条与可恢复失败提示 |
| 设置、图片信息、跳转、最近文件夹、边界选项、回收站确认 | 内存对话框模板（`DialogBoxIndirectParamW`、`CreateDialogIndirectParamW`） | 设置窗口采用原生 `SysTabControl32`、`EnableThemeDialogTexture` 子页面宿主与 `SysListView32`；细节见 [设置窗口与画布反馈层](settings.md) |

画布不会新增文字绘制通路。进度与状态因此只能经标题栏加上子窗口反馈层到达用户。
`src/checker.rs` 保持 `#262626` 与 `#2e2e2e` 两档深灰以及屏幕空间缩放/平移不变性，同时由
`cell_px_for_screen` 按当前显示器的物理分辨率与 DPI 自适应棋盘格边长（按 4 像素步进、夹在
24–96 像素之间，例如 1080p@100% 为 32 像素、4K@175% 为 60 像素），跨屏或 DPI 变更时自动更新。

鼠标在菜单条上划过时，每个顶层菜单都按原生方式正常展开。程序不再在 `WM_INITMENUPOPUP` 里拦截
「设置」下拉菜单或中途弹出模态窗口；设置对话框由「设置」下拉菜单的第一项打开。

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

Pixstride 对所有独立对话框与菜单条直接使用标准 Win32 comctl32 v6 控件与 Windows 系统色
（`GetSysColor` 与 `GetSysColorBrush`），不提供应用内深色模式，也不在对话框原生控件上叠加自绘换肤层。
设置、图片信息、跳转、最近文件夹、边界选项、快捷键与鼠标、回收站确认全部遵循当前 Windows 视觉样式。
仅浮在深灰画布之上的左下角反馈层（`src/window/notice.rs`）在常规主题下采用暗房炭灰表面以协调画布亮度，
并在开启 Windows 高对比度时完整退回系统色与标准按钮。
这块炭灰底面上的文字用 `ANTIALIASED_QUALITY`（灰度）建字体，不沿用系统的 ClearType：ClearType 是把同一条
灰度覆盖斜坡按红绿蓝三条子像素错开铺出来的，浅字配深底时这个错位就表现为字边缘的彩色毛边。两种情况刻意不改
——开启 Windows 高对比度时那一档质量本就是用户在辅助功能里为自己定的，何况卡片在这种主题下退回系统色；
系统关闭字体平滑时不存在子像素混合，也就没有彩边可去。判断落在 `window::font::dark_surface_quality`，
选出的质量档同时进这块浮层的字体缓存键，切换高对比度就不会沿用旧字体句柄和停在旧度量上的行高。
`dark_card_text_draws_without_subpixel_fringing` 在卡片实际底色上量一行白字：生产通路彩边 0 个像素，
同一用例里强制 ClearType 的对照组必须大于 0（本机两轮实测 1664 与 1876，绝对值随系统消息字体变化，
所以只断言正数、不比数字），否则那条 0 就是空转出来的。

需要自定义行布局的控件（例如两列式「图片信息」列表和「跳转到图片 / 最近文件夹」列表）以及次要
说明文本（`WM_CTLCOLORSTATIC`）直接向 `GetSysColor` / `GetSysColorBrush` 取色，不再维护手工
调色板；常规主题下正常可读的次级文字由 `COLOR_WINDOWTEXT` 与底色混合得到，不借用禁用态的
`COLOR_GRAYTEXT`，Windows 开启高对比度时则严格退回系统前景色。所有对话框与自绘控件共用
`src/window/font.rs` 字体源：`message_font` 跨语言直接读取 Windows `SPI_GETNONCLIENTMETRICS`
消息字体，不再硬编码覆盖字体名称，开启字体平滑时保留系统平滑质量，用户更换 Windows 系统字体后自动切换。
单行与多行 `EDIT` 控件统一通过 `apply_edit_padding`（`EM_SETMARGINS` / `EM_SETRECTNP`）设置按 DPI
换算的内边距。`WM_SETTINGCHANGE` 与 `WM_THEMECHANGED` 会触发重排与重绘，系统外观、字体或界面语言变化时无需重启。

## 语言

文案分两张表，共用一个 `Locale`：`src/i18n.rs`（`TextKey`、`LanguageChoice`）放**必须跨入口一致**的
词——菜单标签、动作名、标题栏状态段与键鼠选项；`src/page_text.rs`（`PageKey`）放只在某个页面出现的
句子。`LanguageChoice` 取值 `system`、`zh-CN`、`en`，写在 `language` 键，`system` 通过
`GetUserDefaultUILanguage` 解析。缺英文的键是编译错误，不是运行时回退；交叉用例断言右键与菜单条在
**两种语言下**都给同一命令同一串字。

刻意不翻译的内容：文件名、路径、扩展名、EXIF 读出的值、`Pixstride` 品牌名，以及写进注册表的字符串
（「Pixstride 图片」、`MUIVerb`）——它们描述的是系统级归属，不该随界面语言变化。面向用户的解码、
WIC、大图阶段及设置/键鼠保存错误均已随当前语言本地化，其余底层 `anyhow::Context` 链路只留在
可展开的诊断详情中。

## 默认应用

设置窗口的「默认应用」标签用两列原生 `SysListView32` 列出 `crate::image::ASSOCIATION_EXTENSIONS` 的
全部 11 个扩展名，逐个显示**当前实际**由谁打开：本应用、Windows 给出的其他应用名，或查询失败时的
「未知」。查询链路只读（先看 `HKCU\...\{ext}\UserChoice`，再 `IQueryAssociations`，再
`AssocQueryString`），这个标签不写任何默认应用键。要改动就交给 Windows：
`ms-settings:defaultapps?registeredAppUser=Pixstride`；对话框重新被激活时列表会再查一次，所以用户在
Windows 里取消后，屏幕上留下的仍是真实归属。

资源管理器右键入口（`shell\Pixstride.OpenImage`）在同一个标签里单独管理，可撤销，且只删除带我们
自己归属标记的键。

## 图片信息

图片信息是非模态窗口，打开时仍能继续翻图，主循环用 `IsDialogMessageW` 把键盘消息交给它。文件名
占满内容全宽，「文件信息」与「位置信息」开关按钮横向并排在其下方。基础信息立刻画出，拍摄数据由
工作线程通过 `src/image/exif.rs` 读取后投递回来。代际守卫会丢掉任何比当前画面更旧的结果，这是快速
翻图不出错的前提。删除目录最后一张图片后，画布与已打开的图片信息窗口都会立即清空，并拦截旧图在途
EXIF 回写。四种状态在界面上互不相同：读取中、没有记录、记录不可读、只记录了一部分，每一种都保留
文件信息开关。「文件信息」分段默认展开还是收起遵循 `info_file_default`（默认为 `auto`：EXIF
无记录、不可读或字段不超过 4 条时默认展开，达到 5 条及以上时默认收起；当前图手动切换后以本次操作为准，
切图或修改设置后重置）。页脚只保留复制快捷键提示与「关闭」按钮，不再放置多余说明。`0 EV` 是有效值并且要显示；GPS 只在经纬度都为有限值时出现，默认收起。展开分段时若窗体
将超出显示器工作区会自动平移回工作区内；列表高度触及工作区上限时，客户区高度向下取整到行高的整数倍，
避免最后一行在底边被截断一半。

## 跳转与最近列表

「跳转到图片」（`choose_jump`）在顶部提供原生 `SysTabControl32` 双标签，在**当前文件夹**与**按路径打开**之间切换
（支持 `Ctrl+Tab`、`Ctrl+1`、`Ctrl+2`，或在筛选框键入/粘贴绝对磁盘路径时自动切换），无图启动时也可直接打开并进入
路径模式。在当前文件夹模式下，输入框为 `EDIT` 并输入即筛选；条目数不超过 `ACCESSIBLE_ROW_LIMIT`（512 条，覆盖全部
「最近文件夹」和常规目录）时保留 `LBS_HASSTRINGS` 使读屏逐行朗读，超过该上限才切换为虚拟化
（`LBS_NODATA` 加自绘，配合 `LB_SETCOUNT`），从而避免两万张图的文件夹或压缩包在初始化时灌入两万次
`LB_ADDSTRING`。在按路径打开模式下，按父目录缓存列出的子目录与受支持图片/ZIP/CBZ 压缩包（目录优先、前缀命中排在子串命中前），
按 `Tab` 可补全最长公共前缀或当前选中目录/文件路径；搜索框与完整名称只读框均通过 `EM_SETMARGINS` / `EM_SETRECTNP`
设置按 DPI 换算的内边距。筛选忽略大小写，并把 `\` 与 `/` 视作等价，包内路径两种写法都能命中；输入法合成期间
不筛选，候选上屏后再筛。是否展开「完整名称」详情带按像素宽度实测判定（宽中文名即使不足 36 字也能
触发），从 0 匹配点「清除筛选」后会恢复列表与详情带可见。Home、End、PageUp、PageDown 与方向键在
过滤后的集合内移动，选中项再映射回原始下标。列表子类接管离屏双缓冲绘制、按宽度缓存的折叠 UTF-16 行文、
32 位滚动条拖动与 `DwmFlush` 垂直同步节拍器，滚轮滑动按显示器原生刷新率（60/120/144/240 Hz）平滑推进，
静止时零轮询占用。`probe_jump_twenty_thousand` 记录耗时并断言 End 落在第 19999 项。

「最近文件夹」用最短的唯一后缀区分重名目录，以 ` › ` 连接，完整路径放在详情块里。

## 回收站确认

确认框把动作写进两个按钮，而不是用「是 / 否」，默认焦点在 取消，正文显示完整路径并说明后果（可以从
Windows 回收站还原）。只有破坏性那颗按钮能触发删除。当选中图片仍在加载且尚未在画布上呈现时，删除
会被拒绝以防误删未见目标；删掉目录中最后一张图片后会把画面清回干净棋盘。

## 验证

仓库门禁是 `scripts/gate_nofocus.ps1`（它锁定前台并在子进程里跑 `scripts/verify_pr.ps1`）；不要直接跑
`verify_pr.ps1`，那会把焦点从用户手上抢走。原生取证由仓库外的 `Capture-Pixstride.ps1` 完成（放在本地
基准日志目录，不入库）：它只用投递消息驱动程序，把 `LOCALAPPDATA` 覆写到沙箱从而不碰用户真实设置，
并用 `PrintWindow(PW_RENDERFULLCONTENT)` 抓窗口。四组对照实测表明，这条通路对本程序的 D3D11 交换链能
取到**真实客户区**，因此这里的画布截图是可用证据；桌面 BitBlt 那条不可用，因为 DPI 虚拟化下坐标与
物理像素对不上。

以下人工验收项不能交给自动化，因为它们会抢前台或改动宿主状态：真实 shell 菜单里的资源管理器右键入口、
粘贴到其他程序的剪贴板内容、以及在资源管理器界面里做回收站还原。

## 已知限制

* `settings.ini` 的值区分大小写：`True` 不等于 `true`，会被静默当作默认值。旧版本遗留的 `theme=` 键
  在读取时静默忽略，保存时不再写出。当前生效的键、取值与默认值见 [设置窗口与画布反馈层](settings.md)。
* Pixstride 不为 Win32 原生对话框和菜单条提供自定义深色模式；Windows 11 原生控件在这方面的实测边界见
  [设置窗口与画布反馈层](settings.md)。
