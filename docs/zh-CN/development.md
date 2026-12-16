[English](../en/development.md) | [简体中文](development.md)

<!-- doc-id: development; revision: 50; status: fullscreen-review -->

# 开发状态与检查

仓库包含一个 Win32/D3D11 查看器 Cargo Package。阶段 B 加入 JPEG、PNG、BMP 的 WIC 解码、目录导航和有界
CPU/GPU 缓存。负责人已确认真实图片显示、缩放、键盘导航、原生文件对话框和窗口 Resize 正常。阶段 A–C 均已合并，
阶段 C 提供独立预算的超大图片流式处理（PNG、JPEG、TIFF，容器按魔术字节判定）、磁盘 Tile Pyramid 构建及支持缩放/平移的
视口渲染，六项 Windows 人工验收全部通过。
缓存变量、构建测量、支持的编码和人工检查见[阶段 C](stage-c.md)。项目尚无公开发行版；阶段 D 已合并 EXIF 1–8
修正、GIF 静态首帧、后台 Worker 和 [D1-b2 GIF 播放](stage-d1b2.md)，负责人报告其八项 Windows 人工验收全部通过。
[D3-a1 统一视口几何](stage-d3a1.md) 已通过 PR #10 合并，负责人报告十项 Windows 人工验收全部通过。
[D3-a2 无边框全屏](stage-d3a2.md) 已通过 [PR #12](https://github.com/pachi-qwq/pixstride/pull/12) 合并
（2026-10-27），自动化验证通过、负责人反馈已执行的全屏场景正常且构建进度五项人工验收全部通过；
未覆盖的显示器/DPI 组合仍未验证。此后 [PR #13](https://github.com/pachi-qwq/pixstride/pull/13) 带入
A1 缓存恢复，[PR #14](https://github.com/pachi-qwq/pixstride/pull/14) 带入大图性能与格式覆盖收口
（2026-12-08）。后续阶段 D 范围仍需批准。

本分支的格式覆盖已超出阶段 B 的清单。`is_supported_path` 接受 jpg、jpeg、png、bmp、gif、webp、apng、ico、cur、
tif、tiff、avif、heic、heif；这份清单决定目录里能看到什么、普通解码器可以打开什么，但它不是大图门槛：
`large::stream` 按扩展名把 png、jpg、jpeg、tif、tiff 路由过来，再按魔术字节判定真正的容器，
所以扩展名与内容不符的文件会按内容被流式处理，而不是按名字。WebP 的静态与动图解码**不再依赖 WIC**：
`.webp` 入口走纯 Rust 的 `image-webp` 0.2.5（见[动图 WebP 播放](#动图-webp-播放)），
且拦截以 `RIFF….WEBP` 魔术字节为准——顶着 `.webp` 名字实为 PNG/JPEG 的字节流仍按内容回落到
WIC 嗅探路径解码，不让改错扩展名的图从"能看"退化成"报错"；
所以 windows-latest 这类没有微软商店 WebP Image Extension 的机器也能开箱即用；ICO、TIFF 走既有 WIC 解码路径与预算：
ICO 取容器内面积最大的帧，因为第 0 帧不保证是最大那张；多页 TIFF 取第 0 页。AVIF、HEIC、HEIF 依赖系统可选的
图像扩展，没有注册解码器时返回中文提示，指明是缺组件还是文件头损坏并保留原始 HRESULT，不 panic，
也不会把失败记成结果。实测环境为 Windows 11 build 10.0.26300，已安装 WebpImageExtension 1.2.47.0、
HEIFImageExtension 1.2.70.0 与 AV1VideoExtension 2.0.35.0；WebP 已脱离该扩展，因此这台机器对 WebP 不再
是"装了扩展"的证据来源，其余格式仍不能作为缺少这些组件的机器的证据。动图 WebP 已经能播：它走 GIF 同一条
有界动画管线，但用自己的整幅画布合成器，不借用 GIF 的局部 Patch 语义。静态 WebP 仍然只走普通单帧解码路径，
绝不进动画管线，见[动图 WebP 播放](#动图-webp-播放)。动图 APNG 现在也能播，走的是第三条合成器，
由 `.apng` 扩展名选中；本轮刻意不嗅探后缀是 `.png` 的 APNG，它仍显示为静态默认图，
见[动图 APNG 播放](#动图-apng-播放)。

`tests/fixtures` 下提交的十份 WebP 夹具全部是本仓库自行构造的合成图，声明原创并随仓库许可证覆盖：
两份静态图（144 B 有损 32×32、288 B 无损 16×16 且含透明条）加八份动图，92 B 到 6,124 B。十份都由
`tests/fixtures/make_webp.py` 生成：位流交给脚本钉住的 Pillow 12.3.0 里的 libwebp 编码，动图的
`RIFF`/`VP8X`/`ANIM`/`ANMF` 外层容器由脚本自己逐字节拼装。
`python -B tests/fixtures/make_webp.py --check` 在内存里重算十份再比字节；不一致时用**结构指纹**
（块序列、画布、`ANIM` 背景与 Loop、逐帧偏移/时长/两个 flags 位，无损位流还比解码像素）把
「缺失」「损坏」「编码器漂移」分开，于是换一版 libwebp 不再被当成文件坏了。退出码是
0 一致、1 缺失或损坏（含脚本不认识的 `.webp`）、2 环境不满足（没装 Pillow，或该构建没有 WebP）、
3 编码器漂移、4 脚本自身的检查不成立。`python -B tests/fixtures/make_webp.py --selftest` 用来证明
这几类标签不是摆设：它拿真实输入喂判定器——换 `method` 重编、同尺寸换内容、改 `VP8X` 画布、截断位流——
任何一条被贴错标签就红。判定的上限也一并被测：有损位流没有可比对的像素参照，位翻转若既不改尺寸也不
打断解码，就只能报成漂移。`image::animation::webp_tests` 钉住每份文件的字节数与 SHA-256，
`webp_fixture_table_covers_every_committed_webp` 让目录里出现未登记的 `.webp` 直接变红，而不是等后来的人
手工比对。ICO 与 TIFF 夹具在测试内逐字节生成，因此其余格式不需要提交任何二进制。
真实照片与用户文件一律不入库。

## 动图 WebP 播放

`src/image/animation/` 对每个动画容器只有一个有界生产者。`Metadata`、`FrameOutput`、`Request`、`Snapshot`、
`Phase` 都不带容器专属字段；`Producer` 按入口扩展名选定实现，额度、队列、暂停与发布仍由 Worker 独占，
两种容器一视同仁。GIF 继续用 `decoder.rs` 与 `compose.rs`，行为不变。WebP 用 `webp.rs`：容器由本模块自己解析，
每个 `ANMF` 的帧位流被单独包成一个 still-WebP，交给纯 Rust 的 `image-webp` 解出帧自己的矩形，再按整幅画布
合成——source-over 混合、不混合直接覆盖、恢复背景三种处置都按容器位走，逐帧时长与 Loop 分别取自 `ANMF`
与 `ANIM`。`ImageContent::WebPAnimationV1` 是独立的内容标签，WebP 帧不可能冒充 GIF 动画帧被接受。

这个形状由两条实测决定。在 Windows 11 build 10.0.26300 上，WIC 的 WebP 解码器确实按 `ANMF` 个数报帧，
但它交回的每一帧都是**已经合成好的整幅画布**，而不是帧自己的矩形；而且标了"恢复背景"的帧一律被填成透明，
即使 `ANIM` 块带着不透明的背景色。`image::animation::webp_tests::release_webp_wic_frame_shape` 把这几点
逐条打印出来。改读原始帧位流之后，合成、背景策略与内存归属都留在本仓库里，而不是藏在编解码器里。

帧位流的解码现在与 WIC 解耦：`webp::Decoder::decoded_frame` 把 `ANMF` 里的裸图像块包回完整 RIFF 容器后
交给 `image-webp`，所以帧像素在**任何没有 WebP Image Extension 的机器**上都能解出来。WIC 仅在本机装了该
扩展时用来交叉核对容器 GUID 与帧数（`webp_compositor_matches_wic_canvas`），扩展缺失时核对自动跳过、
核心正确性由手写参考表 100% 覆盖；`PIXSTRIDE_WEBP_NO_WIC` 开关可在本机复现这条"无扩展"路径。

降级判据写成一张**环境无关**的码表（`webp::webp_wic_from_hresult`），因为 CI 报的是
`0x88982F8B`（`WINCODEC_ERR_COMPONENTINITIALIZEFAILURE`，组件初始化失败），而不是
`0x88982F50`（`COMPONENTNOTFOUND`）——只认后者的话真 CI 上会抛错而不是降级，内置解码修好了那 7 条
照样红。三个码（`0x88982F50` / `0x80040154` / `0x88982F8B`）都按 SDK `winerror.h` 原文逐个核过，
且刻意**不**把 `0x88982F60`（`BADIMAGE`，文件本身坏了）算成"环境没扩展"，否则交叉核对会因为一个坏文件
而静默消失。判定结果存在 `Decoder::wic` 上并在跳过交叉核对时打印出来，降级是看得见的而不是无声的。
同一次核查还纠正了 `wic_open_hint` 的一处既有错标：它把 `0x88982F51` 当作 `WINCODEC_ERR_WRONGHEADER`，
而 SDK 里没有这个符号——`0x88982F51` 实为 `IMAGESIZEOUTOFRANGE`（尺寸越界），头损坏的真码是
`0x88982F61`（`BADHEADER`）；旧写法会把"图太大 WIC 不支持"误报成"文件坏了"。
`all_ten_webp_fixtures_decode_without_touching_wic` 进一步把"没走 WIC"钉成结构判据：静态解码的阶段计时里
不许出现 `WicFactoryCreation`/`WicDecoderOpen`/`WicGetFrame`（真 WIC 路径无条件记这三个），所以它在装了
扩展的本机与没装扩展的 CI 上给出同样的结论，而不是靠开关模拟。

额度上界写在 `webp.rs`：`MAX_FILE_BYTES`（结构扫描最多 64 MiB）、`MAX_FRAMES`（10000 帧，超出直接报错，
绝不静默截断）、`MAX_FRAME_BYTES`（单帧解码像素最多 64 MiB）、`MAX_FRAME_DATA_BYTES`（单帧压缩位流最多
16 MiB）。在途上限仍是原来的两个 Credit，准入的最坏工作集是 `3 * canvas + max_patch`，与 GIF 同一形状。
提交夹具上的实测：`webp-anim-medium.webp`（512×256、128 帧）`animation_peak=2097152`，
`webp-anim-large.webp`（2048×1024、4 帧）`animation_peak=33554432`，两条都是 `credit_peak=2`、
`final_credits=0`，与 GIF 的 medium/large 记录值逐字节相同。跑
`image::animation::webp_tests::release_webp_animation_memory`。

播放沿用既有交互：自动播放、`Space` 暂停/继续、`.` 与 `,` 逐帧、Loop 处理、标题栏状态段（提示说"已暂停"，
不区分容器）。前进沿用当前 Session；后退新起一个 Session，由生产者静默合成到目标帧。WebP 刻意**不**缓存
历史画布用于后退：一张画布就是 `width * height * 4` 字节，留着它必然顶穿内存契约依赖的两 Credit 上限。
`app::webp_tests::release_webp_playback_viewer` 用 `webp-anim-slow.webp`（每帧至少一秒、无限循环）驱动真实
窗口；`renderer::d3d11::animation::tests::release_webp_gpu_frames` 让 WebP 帧走生产上传函数进 D3D11，
再回读纹理与手写像素表逐字节比对。

## 动图 APNG 播放

APNG 是同一套接缝上的第三个容器：`src/image/animation/apng.rs` 自己扫块做预检，位流交给仓库里已经钉住
的 `png` 依赖解码。它自带第三种合成器，不复用 `compose.rs`（GIF）或 `webp.rs`（WebP），因为三格在同样几个
问题上的答案都不一样：`fcTL` 的偏移是纯像素；`BLEND_OP` 默认 0 = SOURCE 覆盖（方向与 WebP 的默认相反）；
`DISPOSE_OP_BACKGROUND` 把该帧矩形清成全透明黑 `[0,0,0,0]`，既不是文件的 `bKGD` 也不是观看器底色；
`DISPOSE_OP_PREVIOUS` 回退到那块区域的快照。帧样本是直通 alpha，在解码当口就预乘并进全站 PBGRA 契约。

两种帧数据排布都支持，各有一条夹具：`IDAT` 之前有 `fcTL` 时，`IDAT` 就是第 0 帧，帧数等于
`acTL.num_frames`；没有时 `IDAT` 只是给非动画查看器的回退图，Session 仍然只交回 `acTL.num_frames` 帧
—— 回退图不是动画帧（png-3 §4.9.1 原文 "Otherwise, the static image is not part of the animation"）。
`fcTL` 与 `fdAT` 共用一个从 0 起的序号计数器，跳号即错误。延迟换算规则由本模块定死并写在
`apng::centiseconds`：`den == 0` 按 100 处理，`num == 0` 记 0 并交给既有播放时钟给下限，其余四舍五入后
夹到 `u16::MAX`；WebP 的向上取整是另一格语义，这里不借用。`Metadata.raw_loop` 因为 acTL 的 `num_plays`
是 4 字节而拓宽成 `Option<u32>`，`num_plays = 70000` 的夹具证明它原样到了时钟。

`ImageContent::ApngAnimationV1` 是独立的内容标签；`is_supported_path` 与文件对话框过滤器都列了 `.apng`，
渲染闸门只认三个动画标签。大图路径仍然拒绝 acTL（`large::stream`），改名叫 `.png` 的 APNG 不被嗅探：
它显示静态默认图、不起播，由 `apng_tests::apng_png_suffix_container_is_not_sniffed` 钉住。

`apng.rs` 里的具名上界：`MAX_FILE_BYTES`（64 MiB 容器扫描）、`MAX_FRAMES`（10000，拒绝而不是截断）、
`MAX_FRAME_BYTES`（单帧解码后 64 MiB）、`MAX_FRAME_DATA_BYTES`（单帧压缩位流 16 MiB）。在途上限仍是
GIF 与 WebP 已实测的那条共享的两 Credit，不开第三条额度；最坏工作集是 `3 × canvas + max_patch + max_restore`。
`release_apng_animation_memory` 把同一份 512×256×64 帧的样本量两遍，一遍有 `DISPOSE_OP_PREVIOUS`、一遍没有：
`animation_peak=2097152` 与 `animation_peak=2621440`，差额正好是一整幅画布，这就是"恢复快照进了预算而不是
白拿"的证据；`large`（2048×1024，4 帧）到 `animation_peak=33554432`。两条都报 `credit_peak=2`、
`final_credits=0`。

夹具全部在测试内用 `png` crate 自己的 APNG 写入 API 生成——这与 `tests/fixtures/make_webp.py` 的存在理由
不同：WebP 要有真实 libwebp 位流才谈得上复现，APNG 的位流本来就是 zlib 加块结构，再引一条外部生成路径
只会造出第二个真相源。确定性钉两层：同一段生成代码跑两次逐字节相同，且 `apng_tests::GENERATED` 记录每条
夹具的字节数与 SHA-256（复用 `webp_tests.rs` 里那个最小自实现，不加依赖），
`apng_generated_table_covers_every_fixture` 在清单与生成器的名字集合不再互为全集时报红。探针落盘的文件名
带内容摘要，旧字节不可能被下一轮读到。

## 构建和运行

需要 Windows 10/11 x64、Rust Stable 和 `x86_64-pc-windows-msvc` Target、MSVC C++ Build Tools、
Windows SDK 及 `fxc.exe`。构建脚本会将 HLSL 编译为 DXBC 并写入 Cargo 的 `OUT_DIR`；如果 SDK 自动发现失败，
将 `PIXSTRIDE_FXC` 设置为 `fxc.exe` 完整路径。程序正常运行时不会启动 Shader 编译器。

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --release --locked
cargo doc --no-deps --locked
cargo run --release
```

不带参数时，程序打开空窗，画布显示灰色棋盘背景。传入一个图片路径可打开 JPEG、PNG、BMP、GIF 或动图 WebP
（支持多帧播放、Space 暂停/恢复、`.`/`,` 逐帧）、静态 WebP、ICO 或 TIFF；按 `Ctrl+O` 打开原生文件对话框，
按 Left/Right 浏览当前目录，按 `F` 选择 Fit，按 `1` 选择 1:1 物理像素。
本分支新增 F11 全屏切换和 Esc 退出全屏，以及日常翻图与缩放控件：`Home`/`End` 跳到首张与末张，`PageUp`/`PageDown` 每次翻十张，
`+`/`-` 以视口中心为锚点按 1.25 倍阶梯缩放，`0` 重置为 Fit，默认双击画布可最大化或还原窗口，拖入单张图片或整个文件夹
会通过 `WM_DROPFILES` 直接打开（文件夹取浏览顺序里的第一张）。标题栏按 `file | width×height | zoom% | index/total` 的形式组合显示（文件名、宽×高、缩放百分比、序号/总数），
暂时拿不到的段落直接省略。
播放中的 GIF 用 Space 暂停后，`.` 前进一帧、`,` 后退一帧（`WindowAction::FrameStepForward` /
`FrameStepBackward`）。UI 侧只放一个**最新意图单槽**（`PendingState.animation_step`）：不保存帧号、不排队、
取走即清空，到底第几帧仍然只由 `image::animation` 的有界流水线决定，因此不存在第二套帧队列。
恢复播放或切图都会作废未消费的意图，`take_animation_step` 本身还再判一次暂停态——这两处互为冗余，
实测单独去掉任一处都测不出来，两处一起去掉才让 `frame_step_intent_is_a_single_slot_mailbox` 变红。
前进复用当前 Session 只放行一帧（`allow_step` 已有额度时不再叠加，所以连按不会抬高在途帧数）；
后退必须用新 Session 从目标帧重新合成（`worker.seek`），因此步进出来的帧与顺序播放同一帧**逐字节相同**
（用例另开一条纯顺序 Session 作为独立参照来比像素）。端点夹住而不是取模绕回。
`Delete` 把当前图片**移入回收站**（`WindowAction::DeleteImage`），不是永久删除：`SHFileOperationW` 带
`FOF_ALLOWUNDO | FOF_SILENT | FOF_NOCONFIRMATION`（另加 `FOF_NOERRORUI`，因为失败由程序自己用中文提示，
让系统再弹一个模态框会让用户看到两份并且卡住消息循环）。按键门槛是全分支最高的一档：必须无修饰且首次按下，
Ctrl/Shift 让给宿主，自动重复一律忽略——按住不该连着把一整叠照片送进回收站。顺序固定为**先摘目录列表、
再静默活句柄、然后尝试 shell 删除、最后调度新目标**：第一步反过来做的话中途任何一次重扫都会因为"当前图片不见了"
而报成外部删除，那是误导；第二步不是可选项——正在播放的动画会话（GIF/WebP/APNG）与大图标构建都持有源文件句柄，
WIC 自己开出的解码器句柄甚至没有删除共享位（`image::recycle_share_tests` 实测：`OnDemand` 解码器存活期间同卷改名
报 `ERROR_SHARING_VIOLATION`）。这个执行序由可注入的执行器 `window::recycle_with_quiesce` 固定（静默 → 最多 20 次
尝试、间隔 25 ms），调用点写不出"没静默就删"的顺序；单元测试通过三个闭包观察执行序，不碰真 shell。
静默本身的三件事现在收进一个具名函数 `app::quiesce_delete_target`（代际失效 → 取消预载队列 →
取消动画会话），默认套件的纯单测 `quiesce_delete_target_wires_all_three_silence_steps` 钉住"调用一次
就把三件都做全"——执行器用例钉得住顺序，钉不住闭包内容。超大 JPEG/TIFF 的分带扫描
（`stream::scan_wic_bands`）同样落在这条边界内：`OnDemand` 解码器存活期间 WIC 的内部句柄也不含
`DELETE` 位，扫描期间按下 Delete 靠代际失效让扫描在条带边界退出、再叠加 20 次 × 25 ms 的重试窗口
收敛；若单个大条带的 `CopyPixels` 超过约 500 ms 预算，删除会安全报错、条目放回原位并重新调度，
状态不会损毁。会话的守卫句柄
因此改用 `FILE_SHARE_READ | FILE_SHARE_DELETE`（常量 `image::SOURCE_SHARE_MODE`）：句柄存活期间仍然拒绝改内容，
但不再阻止 shell 改名或删除名字。删除后停在**下一张**，删的是最后一张就停在上一张（不是跳回开头）；删掉唯一一张
则明确进入"目录已空"状态。移入失败时条目**放回原位并重新调度这张图**（会话刚被静默，必须恢复续播），列表不会
凭空少一张。菜单里对应"移入回收站"一项，与 Delete 是同一个动作。`show_error` 同时向 stderr 回显一行，人工验收的
控制台日志能留下错误原文与 shell 错误码。真实回收站通路 `window::tests::release_recycle_removes_a_synthetic_file_without_abort`
标记了 `#[ignore]`，**默认 `cargo test` 绝不碰任何真实文件、也绝不往宿主回收站里塞东西**；显式运行时只操作该用例
自己创建的合成文件。默认套件里的新用例改用自建临时文件的同卷改名钉住同一机制——完全不经过回收站。
右键弹出上下文菜单（`WM_CONTEXTMENU` → `CreatePopupMenu`/`AppendMenuW`/`TrackPopupMenu`）。菜单项来自唯一的一张表
`menu_commands()`，每行是「命令 ID、标签、既有 `WindowAction`」，`WM_COMMAND` 与 `TrackPopupMenu` 的返回值都经
`action_for_command` 这同一个函数解释——所以菜单不可能发明第二套动作语义，想加一项就必须先有一个已存在的动作。
ID 由表内位置决定且必须从 1 起连续，测试会钉住这一点（重号或有洞直接变红）。用 `TPM_NONOTIFY | TPM_RETURNCMD`
而不是需要先 `SetForegroundWindow` 的经典写法：后者会把前台从用户正在用的程序上抢走。lparam 给出的是屏幕坐标，
`(0,0)`（键盘 Menu 键一类来源）会退回真实光标位置。选"取消"或点别处返回 0，不产生任何动作。
`N` 在双线性与最近邻之间切换放大取样（`WindowAction::ToggleSampling`）。实现方式是**第二张采样器对象**
（`point_sampler`，只比默认那张差一个 `Filter`），默认那张的创建与绑定一字未改，所以切到最近邻不可能影响默认路径；
当前档位写在标题栏状态段里（"双线性"或"最近邻"），因为这是静默切换，没有标题就无从确认。取样模式是显示偏好，
**不随切图复位**——连续对比多张图的像素时不该被切图打断。像素级证据：2×2 源图放大 4 倍后两种模式有 48/64 个像素不同、
双线性侧出现 48 个源图里不存在的中间灰度、最近邻侧外来灰度为 0；1:1 时两次回读的 144 字节逐位相同。
`Ctrl+C` 把当前显示的那张解码图按主流查看器交付的格式组合——`CF_BITMAP`、`CF_DIB` 与注册格式 `"PNG"`——放进
剪贴板（`WindowAction::CopyImage`）。复制的是图片本身，不是屏幕截图：棋盘背景、缩放与显示镜像都不参与。
早期版本只交一份 top-down 的 `CF_DIB`，2026-12-09 的人工验收测出的正是被预言的分歧——画图能贴、QQ 拒收。
现在 DIB 走**自下而上**的正统行序——40 字节 BITMAPINFOHEADER，`biHeight` 为正，复制时逐行倒置；
`CreateDIBSection` 建的 HBITMAP 用的就是这同一份字节，两个位图格式按构造像素一致。PNG 负载则把预乘还原回
直通 alpha——这是 PNG 规范的要求，按
`(c*255 + a/2)/a` 舍入：全透明像素归 `[0,0,0,0]`，不透明像素恒等通过。DIB 本身保留解码端的**预乘**语义——
Windows 没有规定 CF_DIB 的 32bpp alpha 该怎么解释，真需要 alpha 的接收端读的是 PNG 那份。PNG 编码失败只降级
为两个位图格式，不让整次复制失败。没有可复制的画面（还没上图、大图还在构建、或缓存已淘汰这份像素）与剪贴板
被别的程序占着时，都会弹出可行动的中文提示，不会静默留下上一张。真实的剪贴板读写用例标记了 `#[ignore]`：
读回时对 `CF_DIB` 与注册格式 `"PNG"` 的负载**逐字节核对**，对 `CF_BITMAP` 只验格式存在且句柄非空
（两种位图格式的像素一致由构造保证，不靠读回）。建区护栏——表头解析、正几何、负载长度与交给
`CreateDIBSection` 的 `BITMAPINFO`——已抽成纯函数 `window::clipboard_dib_section_info`，由默认套件的
`clipboard_dib_section_info_pins_bottom_up_geometry` 与 `clipboard_dib_section_info_rejects_bad_inputs` 钉住：
**默认 `cargo test` 绝不碰宿主剪贴板**。
显示方向有三个键：`H` 沿屏幕竖直轴镜像（`WindowAction::FlipHorizontal`），`R`/`Shift+R` 顺时针与逆时针转 90°
（`RotateClockwise` / `RotateCounterClockwise`）；右键菜单给的是同样三个动作，所以菜单行与按键是一个语义而不是两个。
三者都是纯显示变换——不写文件、不重新解码、不改纹理，只换 UV 的读法。`0` 会把方向连同额外 Zoom/Pan 一起复位，
切到另一张图则回到这张图**自带的方向**，因为 `Shared::activate_view` 连同像素尺寸一起接受这个起点值，
并把新选择当作一次全新视图。静态路径交来的是恒等（它的像素已经烘焙过 EXIF），瓦片路径交来的是随金字塔存下来的
方向，于是竖拍的手机图一打开就是正的，按 `0` 也不会被拍回横图。大图还没激活完就先转，方向仍会被这条规则正当清掉，
瓦片回读探针的时序就是照着这个排的。EXIF 编号变成视图元素只有 `ViewOrientation::from_exif` 这一个入口，
1..=8 之外返回 `None`，谁都不能把一个坏编号默认成"正常方向"。按键继续走既有的
`composed(outer = 用户操作, inner = 当前方向)`，所以结果是 `user ∘ base`；反过来写成 `base ∘ user` 会画错，
而过去每一条交互序列都从恒等起步、两种顺序在那儿恰好相同——
`app::interaction_tests::user_keys_compose_over_the_native_direction_not_under_it` 从 EXIF 2 起算把它钉住，
那里 `user ∘ base` 是 7、`base ∘ user` 是 5。方向的完整 D4 模型（带符号置换矩阵，
与 EXIF Orientation 1..=8 同一个群）在 `src/view_transform.rs`。90°/270° 光有"反向的矩形"不够：
`VSTile` 与 `VSTileArray` 用同一个 `corner` 同时插值 position 与 uv，这两档还要求 uv 的两根轴跟着交换。
于是两套常量缓冲各多出一个槽位——单图是 `QuadConstants::swap_uv`（缓冲从 32 字节变 48 字节），
瓦片是 `TileInstance::swap_uv`（它落在 `slice` 之后本来就不用的对齐空位里，所以 48 字节的元素步长没有动），
取值都来自 `ViewOrientation::swaps_axes()`，shader 在该槽非零时对 uv 改用 `corner.yx` 插值。
没有这个槽位之前硬接键，画面会画成轴向转置的混合（实测期望 170 的位置读到 173），
所以当时宁可不给这个键，也不给一个画错的键。现在
`renderer::d3d11::interaction_tests::orientation_reaches_the_screen_as_reordered_pixels` 把六组按键序列
（0/90/180/270/360，以及先镜像再转、先转再镜像——D4 非交换所以两者不同）逐通道钉住，
并在旋转态下以最近邻取样复核 2 倍缩放的锚点；另有一条被 `#[ignore]` 的 Release 探针
`renderer::d3d11::tests::release_tile_rotation_gpu_readback`，把客户区取成**旋转后的显示尺寸**，
逐位回读瓦片路径的 34,833 个像素，期望值里因此不出现任何居中算术。
`renderer::d3d11::tests::release_tile_exif_orientation_gpu_readback` 是它带方向的双胞胎：生成 EXIF 全部八档 1..8 的
1025 × 769 JPEG，先让金字塔走到 Ready 使原生方向生效，再在原生、`R`、`H`、`H` 接 `R` 四种视图下回读全部四个通道，
每个屏幕像素都按"每步按键的定义式"与已经烘焙过方向的 `decode_wic` 整帧相比，而不是用被测的矩阵算期望。
两条探针现在都是门禁步骤（`probe-tile-rotation-gpu-readback`、`probe-tile-exif-gpu-readback`），
不再依赖有人手动去跑。
窗口把位置与尺寸记在 `%LOCALAPPDATA%\Pixstride` 下的 `state.json`：四个整数（`x`、`y`、`width`、`height`）手写扁平
JSON 而不是引入序列化依赖，这样写出端与解析端只有一条规则。退出时取 `GetWindowPlacement` 的正常态矩形，所以最大化
状态下关掉程序不会记下一个铺满屏幕的坐标。启动时把记下的矩形按当前虚拟桌面钳制回来，并保留 48 像素的可见余量——
拔掉副屏之后窗口还能被拖回来靠的就是这一步；尺寸为 0 或大于整个桌面则放弃恢复。文件缺失、被截断或字段不是数字都
不算错误，直接退回默认窗口位置。测试构建既不读也不写这个文件，因此探针不会在宿主机上留下任何东西。
普通图、GIF 及符合条件的超大图片 Tile（PNG、JPEG、TIFF）
共用鼠标锚点缩放和左键拖动平移。切图保留模式、重置额外 Zoom/Pan；GIF 换帧保留视图。Resize 保持客户区中心下的图像位置。退出时，stdout 输出有界计时样本和缓存计数。
Release 可执行文件为 `target/release/pixstride.exe`。功能范围和限制见 [阶段 B](stage-b.md) 与 [阶段 C](stage-c.md)。

## D3-a1 视图回归

从仓库根目录运行，使用 Git 外独立目录存放生成样本和 Tile 数据。以下探针只使用合成输入，不打开私人压力图片：

```powershell
$env:PIXSTRIDE_TEST_ROOT = [IO.Path]::GetFullPath('..\..\logs\pixstride-d3a1\samples')
$env:PIXSTRIDE_TILE_CACHE = [IO.Path]::GetFullPath('..\..\logs\pixstride-d3a1\tile-cache')
cargo test --release --locked release_view_transform_gpu_pixels -- --ignored --nocapture
cargo test --release --locked release_view_transform_input_and_playback -- --ignored --nocapture
cargo test --release --locked release_frame_admission_survives_stale_selection -- --ignored --nocapture
cargo test --release --locked release_animation_prepare -- --ignored --nocapture
cargo test --release --locked release_prepare_gif_poster_samples -- --ignored --nocapture
cargo test --release --locked release_prepare_gui_samples -- --ignored --nocapture
```

几何探针输出 `pixels_checked=7869`，输入探针核对 120 次变换未新增解码/上传。生成器会输出保留样本的目录。
每个动画测量探针自己补齐所需夹具，所以 `release_animation_prepare` 只是报告而不再是前置条件，
也没有哪一步会重写别的探针正在解码的文件；整套夹具放在 `animation-fixtures/<生成器摘要>/` 下，
该目录由 `release_animation_prepare` 以 `fixture root` 一行打印出来。
人工检查时打开该目录内的 `partial.gif`、Poster 目录的 JPEG/PNG/BMP，以及大图样本输出目录内的 `wide.png`，
用 Ctrl+O 在这些目录间切换。保留独立 Tile 缓存，不要将探针指向既有私人缓存。
验收标准见 [D3-a1](stage-d3a1.md#人工验收与限制)。

## D3-a2 全屏回归

从仓库根目录逐进程执行各专项，使用独立的生成样本和缓存目录。不要使用不受限的 ignored 测试筛选，
其中还包括私人压力探针。

```powershell
$env:PIXSTRIDE_TEST_ROOT = [IO.Path]::GetFullPath('..\..\logs\pixstride-d3a2\samples')
$env:PIXSTRIDE_TILE_CACHE = [IO.Path]::GetFullPath('..\..\logs\pixstride-d3a2\tile-cache')
cargo test --release --locked release_fullscreen_window_lifecycle -- --ignored --nocapture
cargo test --release --locked release_fullscreen_gpu_pixels -- --ignored --nocapture
cargo test --release --locked release_fullscreen_viewer -- --ignored --nocapture
cargo test --release --locked release_fullscreen_hold_navigation -- --ignored --nocapture
cargo test --release --locked release_fullscreen_gif_hold_navigation -- --ignored --nocapture
cargo test --release --locked release_prepare_fullscreen_samples -- --ignored --nocapture
cargo build --release --locked
& '.\target\release\pixstride.exe' (Join-Path $env:PIXSTRIDE_TEST_ROOT 'fullscreen-gui\infinite.gif')
```

生成器在 `fullscreen-gui` 中保留 JPEG/PNG/BMP、有限/无限循环 GIF 和合成的 20000×65 Tile PNG。
用 Ctrl+O 选择这些文件，缓存与私人数据分开。负责人反馈已执行的全屏场景正常，构建进度五项检查通过；
未覆盖的显示器/DPI 场景仍未验证，详见 [D3-a2 验收记录](stage-d3a2.md#windows-人工验收与未覆盖场景)。

## 当前可执行的检查

需要 Git 和 Python 3.11 及以上版本，无需安装 Python 包。在仓库根目录运行：

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

检查器读取已跟踪文件和未被忽略的候选文件，也检查后来被忽略的已跟踪文件。
硬检查覆盖 Markdown 结构、相对链接/锚点、双语入口/修订号/共享字面值、文件大小和已知私人路径/凭据模式。
诊断不会回显匹配到的秘密内容。
图片经来源、隐私和许可人工评审后，可放在 `assets/` 和 `tests/fixtures/`，每个文件不超过 1 MiB。
检查器只约束其文件大小，不解码或扫描二进制元数据；其他位置的图片、私人数据、大型生成文件和缓存
不属于公开输入。

文字检查会识别围栏和缩进代码、行内代码、链接目标、API 标识符、引用的改写示例和 HTML 注释。
中文空格、标点、可疑术语拼写和部分套话只作提示，应按句子判断，不机械替换。
隐私检查仍扫描代码和注释。工具仅实现明确支持的 GFM 子集，不是完整解析器或秘密扫描器，
特殊语法仍需人工核对。

按需运行网络链接检查：

```sh
python -B scripts/check_docs.py --external-links
```

网络检查只验证 HTTP(S) 可达性，不验证外部锚点或技术结论。
明确的 404/410 会使检查失败；认证、限流、超时和请求被阻断时需人工核对。
常规 CI 运行确定性的本地检查，网络步骤按需手动执行。

测试只创建临时文件。默认临时目录不合适时，通过 `PIXSTRIDE_DOC_TEST_ROOT` 指定已存在的仓库外目录。
报告也写在仓库外。`-B` 防止 Python 在工作区生成字节码。

## 免焦点验证门禁

门禁只从一个入口运行：

```powershell
pwsh7 scripts/gate_nofocus.ps1
```

`scripts/gate_nofocus.ps1` 在整个运行期间持有 `LSFW_LOCK`，并把 `scripts/verify_pr.ps1` 作为子进程启动，
探针窗口因此无法把前台从用户当前的应用上抢走。窗口仍可能短暂在 Z 序里冒出来，但键盘焦点留在用户手里；
进程退出即释放该锁。加 `-SkipReleaseProbes` 只跑静态与测试步骤。不需要前台保护时，
`scripts/verify_pr.ps1` 仍可单独运行。

门禁共 23 步：`cargo-fmt`、`cargo-clippy`、`cargo-test`、`docs-check`、`docs-tests`、
`cargo-build-release`，以及十七项 Release 探针（`probe-a1-recovery`、`probe-a1-unattended-viewer`、
`probe-tile-gpu-readback`、`probe-checker-background-gpu-pixels`、`probe-view-transform-gpu-pixels`、
`probe-fullscreen-gpu-pixels`、`probe-fullscreen-viewer`、`probe-tile-rotation-gpu-readback`、
`probe-tile-jpeg-gpu-readback`、`probe-tile-exif-gpu-readback`、`probe-webp-gpu-frames`、
`probe-webp-animation-memory`、`probe-apng-animation-memory`、`probe-apng-gpu-frames`、
`probe-streaming-memory`、`probe-wic-band-memory`、`probe-jump-resize`）。最后一项随可拉伸的跳转框一起
纳入：它把一扇真窗口按四档改尺寸并逐控件回读，门禁只钉三件不会随 DPI 与系统字体漂移的事实——每档都
量到全部 10 个控件、列表高度逐档严格增加、底部那一排的 y 也逐档下移。前一轮新纳六项，把过去只能人工显式跑的瓦片旋转、
超大 JPEG 与动图 WebP 回读收进门禁；本轮再纳 APNG 两条，关掉 P5-REVIEW-C1 记下的"约 2,100 行 APNG
代码在门禁里零守卫"缺口。`probe-streaming-memory` 是重写后才纳入的：旧版量的是子进程
`PeakWorkingSet64` 的两档差值，那是全进程指标、轮间方差近 90%（P4 审阅记过），挂进免焦点门禁等于装一台
随机变红的机器；重写后读的是产品自报的 `owned_row_bytes`（行批池加一份单行预乘缓冲，同进程、确定、可复算），
三轮实测逐字节一致（`4161536 → 12615680`）。纳入之前每条各实测三轮、读数一致，它们只往运行目录写文件，
也不碰宿主剪贴板与回收站——那两条探针按负责人的常驻规矩留在门禁之外。

探针步骤不接受"跑过就算"：这六步除了 `RequireTested`（零用例即红）之外，还要按名字核对
自己打印出的判别字段。旋转探针必须出现 `orientation=90CW`、`uv_axis_swap=shader` 与
`blended=… passed`；JPEG 瓦片探针要四档都是 `worst_delta=0 bad_channels=0`（比的是 RGBA 四通道，
不是单字节）；EXIF 瓦片探针要 32 档 `worst_delta=0`（八档方向全覆盖，因为 5 与 7 是唯一「换轴且镜像」同时置位的组合），**且**至少一档 native 的 `swap=true`
来自源方向而不是按键；WebP GPU 探针要 `exact_pixels=96`、`exact_pixels=24` 与两行
`credit_peak=2 final_credits=0`；WebP 内存探针要 `credit_peak=2`、`queued_peak=2`、`final_credits=0`；
APNG 内存探针要三个 `credit_peak=2`、三个 `final_credits=0`，且三个 case 各报一次 `animation_peak`
（medium `2097152`、medium-previous `2621440`、large `33554432`）——medium 与 medium-previous 是同一画布
同一帧数的两份字节，差别只在有没有 `DISPOSE_OP_PREVIOUS`，`animation_peak` 的差额 `524288` 正好一整幅
画布，证明恢复快照进了预算而不是白拿；APNG GPU 探针要 `exact_pixels=24`、`exact_pixels=48`、
两行 `credit_peak=2 final_credits=0` 与两个 `transparent_pixels` 读数（两条夹具都必须出现 alpha 0 像素，
一条来自 SOURCE 擦除、一条来自 BACKGROUND 恢复）；行批内存探针要两档确定读数
`owned_row_bytes=4161536` 与 `owned_row_bytes=12615680`（后者撞上限后仍不到整幅 134,217,728 的十分之一）；
条带内存探针要 `full_frame_bytes=37748736` 加三个 `peak_working_set` 读数，且最大值低于整幅的一半。
最后这条刻意写成**全进程**指标的上界：峰值工作集含测试二进制自身底噪，所以门禁读作"没有物化整帧"，
不读作"这条路径只占这么多"。`scripts/tests/test_gate_contract.py` 钉住步骤清单、
每个探针步骤都带 `-RequireTested`、以及这些打印字段，所以改个步骤名或删掉一条证据校验，
即使门禁照样打出 19/19 也会红。

棋盘探针不只是"跑过就算"：该步还要求它
打印出的证据齐全（`exact_pixels` 不小于 20000、`pan_invariant` 列表非空、`zoom2_pan32_identical=true`、
`resize_overlap_identical=true`，以及 100%、150%、200% 三档实测格宽都是 32x32）。加这一步之前，
棋盘的不变性只在有人手动跑探针时才被检验，删掉背景绘制或让它重新跟回视图都不会让门禁变红。它在仓库外新建带 GUID 的运行目录，把 `PIXSTRIDE_TEST_ROOT` 和
`PIXSTRIDE_TILE_CACHE` 指过去，清空 `PIXSTRIDE_STRESS_IMAGE` 与 `PIXSTRIDE_APPROVED_LARGE_CACHE`，
每步单独留日志并写出 `verify-report.json`，退出时恢复环境变量。验证根目录不得位于仓库内，也不得包含重解析点。

门禁自身有两个问题在本轮被修掉。第一个决定旧的绿色记录还能代表多少：`probe-view-transform-gpu-pixels` 和
`probe-fullscreen-gpu-pixels` 写的是 `renderer::view_tests::*`，这个模块路径并不存在，而 `cargo test`
在过滤器没有匹配到任何用例时仍然成功退出，这两步因此一直在“零用例 PASS”。路径现已改为
`renderer::d3d11::view_tests::*`，并增加 `RequireTested` 守卫：Release 探针执行零个用例时门禁直接失败。
第二个问题是前台焦点：Viewer 探针走的是真实启动路径，`show_main_window` 原先用 `SW_SHOW`，会把探针窗口激活到
用户的桌面上。`cfg(test)` 下现在改用 `SW_SHOWNOACTIVATE`，正式可执行文件行为不变，门禁再在整个运行期间持有
`LSFW_LOCK`。

## 性能测量杠杆

`scripts/bench_perf.ps1` 以确定的多轮顺序运行合成套件，可用 `-SaveBaseline` / `-CompareBaseline` 存取
JSON 基线。输入全部生成在仓库外的目录，私人极限样本不参与。

`scripts/bench_cold_start.ps1` 测量冷启动首帧耗时：它真正启动 Release 可执行文件（不是 `cfg(test)` 内联），
打开一张生成的小图，统计从进程锚点到首个内容 `Present` 返回的墙钟，重复多次取中位数。应用侧时间线由
`PIXSTRIDE_COLD_START_PROBE` 开启：设置该变量时，程序把 Device 创建、交换链、身份读取、GPU 探测、解码、
上传和首个 Present 共 21 个标记写成 `COLDSTART key=value` 行；未设置时探针完全不生效，正常运行不受影响。
脚本支持同一会话内交替运行两个可执行文件、stdout 去向对照，以及确认指标能区分工作量的灵敏度自检。

这台机器上的两个实测结果：轮间噪声约 ±8.8 ms；一份记录到的剖面里 `D3D11CreateDevice` 占冷启动总耗时
91.2%。二者都是该样本、该机器的实测值，不是新目标。本轮交接清单里那个 25–40 ms 冷启动目标因此不在本文采用：
它假设应用侧裁剪主导首帧耗时，而实测占比并不支持这个前提，也没有达成任何 25–40 ms 的结果。
本轮真正落地的启动改动更窄，而且它是结果：GPU 图片缓存从未暖过时，直接跳过那次答案必然是 Miss 的探测
（`Shared::gpu_cache_ever_warm` 由渲染线程首次插入 `image_cache` 时置位且不再清除），首张图因此少一次
UI → Render → UI 往返。

构建脚本的一次失效驱动了一个守卫。`build.rs` 被 cargo 判定为“新鲜”而跳过时（多个 worktree 共用 `target`
目录真的发生过），嵌入的 DXBC 可能比 HLSL 源更旧：GPU 回读于是报告旧 Shader 的行为，而源码级断言和
`cargo build` 全绿。现在 `build.rs` 把 Shader 源的 FNV-1a 64 位摘要写进输出目录，测试重算摘要并比对。
构建脚本没有重跑时两边对不上，测试直接失败。这个守卫后来又加了第二道比对，因为只比这两者是可以被绕过去的：
按原时间戳恢复被改过的 Shader 会让 cargo 认为一切都是新的，于是 `include_str!` 与摘要文件一起停在旧内容、
彼此自洽，而磁盘上早已是另一份。测试因此在运行时再现读一次文件，与编进二进制的副本不符就判失败。
两个失败方向都手工复现过。`build.rs` 与 `src/checker.rs` 里的两份 `fnv1a64` 必须逐字节一致。

## 合成基准套件实测结果

以下数据来自 Head `117c20e` 上的 `scripts/bench_perf.ps1`，对照保存的 `baseline-trunk.json`：同一台主机、
只用生成样本，逐负载取 p50。最后一列用 trunk 中位数除以本轮中位数，小于 1.00× 只说明这一行值得查。

这张表要按它的实际身份读：一次性、非配对的回归筛网，不是实验。两行在它衡量的代码毫无改动的情况下
自己动了，`decode_1080p_png_total` 从 0.94 倍变 0.98 倍、`decode_1080p_bmp_total` 从 1.25 倍变 1.37 倍，
可见单个比值本身就携带这个量级的噪声。因此"某个改动导致了某一行"这种说法必须靠同会话配对 A/B 成立，
下面两行暖平移就是这么定的；本分支的规矩是现测，不是引用保存下来的基线数字。

| 负载 | p50（µs） | 相对 trunk |
| --- | --- | --- |
| `large_build_4097x2049_total` | 347,471 | 3.37 倍 |
| `large_build_4097x2049` 写入阶段 | 9,103 | 89.48 倍（91 次调用） |
| `large_build_4097x2049` visitor 阶段 | 13,952 | 59.94 倍 |
| `large_build_8193x4097_total` | 1,398,958 | 3.32 倍 |
| `large_build_8193x4097` 写入阶段 | 36,694 | 95.87 倍（284 次调用） |
| `decode_1080p_jpg_exif6_total` | 14,178 | 1,184.69 倍（trunk 为 16,796,553） |
| `decode_1080p_png_total` | 3,836 | 0.98 倍 |
| `decode_1080p_bmp_total` | 2,982 | 1.37 倍 |
| `tile_pan_0ms_cold_pan` | 3,963 | 1.80 倍 |
| `tile_pan_20ms_cold_pan` | 24,339 | 3.54 倍 |
| `tile_pan_0ms_gpu_reuse_pan` | 136 | 0.82 倍 |
| `tile_pan_20ms_gpu_reuse_pan` | 128 | 0.77 倍 |

两行暖 GPU 复用平移仍低于 trunk，136 µs（0.82 倍）与 128 µs（0.77 倍），按实测登记。它们旁边原先写的
解释——透明棋盘背景多出的那次全屏 `Draw(3)`——已经被测量否证。用同一个二进制做配对 A/B（临时加一个
环境变量开关关掉背景绘制）：0 ms 读延迟下变化 −4 µs（12 对，5/12 为正），20 ms 下变化 −22 µs
（10 对，3/10 为正），而该指标每对的散布本身就有 ±50 µs。把这次绘制整段删掉都测不出差别，所以它不可能是
这种量级差距的原因；也没有加“视口被不透明图像铺满就跳过背景”的优化：探针自带的合成样本有三分之一是半透明
的，棋盘在那里本来就看得见，即使这次绘制很贵，触发条件也不成立。这条差距作为“未归因的观测”保留。

`decode_1080p_png_total` 的 0.98 倍同样低于 trunk。本轮没有为它采集受控归因，因此只登记实测短板，
不作解释。

样本数、每轮范围和负载定义保存在 harness 输出里，那些文件留在仓库外。合成套件只是生成样本上的回归筛网：
不测量私人极限样本，不隔离 OS/驱动缓存和桌面调度，也不给出已显示帧或 Input-to-Photon 延迟。
48000 × 32000 的数据单独记录在[阶段 C 极限样本重测](stage-c.md#极限样本重测)。

## 已验证的本地工具链与限制

当前验证环境有 Rust/Cargo 1.96.0、`x86_64-pc-windows-msvc` Target、Visual Studio Build Tools 2022
（MSVC 14.44）和 Windows SDK 10.0.26100.0。项目依赖 `windows` 0.62.2 和 `anyhow` 1.0.104；
`Cargo.lock` 记录了完整解析结果。Release 构建用 SDK 的 FXC 从 `shaders/test_pattern.hlsl` 编译六个 HLSL 入口：
阶段 A 的顶点/像素一对、阶段 C 的 Tile 顶点入口、Tile 图集的实例化一对 `VSTileArray`/`PSTile`
（`vs_4_1`/`ps_4_1`），以及透明背景的 `PSChecker`。

项目负责人在 NVIDIA GeForce RTX 4080 SUPER、Hardware Driver、Feature Level 11.1 的机器上运行 Release 程序，
人工确认阶段 A 生成的棋盘格测试纹理、Left/Right 纹理切换、最大化/最小化/恢复、连续 Resize 和 Alt+F4 关闭正常。
这里的棋盘格测试纹理与[查看器透明背景](stage-d3a1.md#查看器透明背景)不是同一件事。测得 D3D11 初始化
183.236 ms，Device 创建 177.742 ms。完整计时及其限制见[阶段 A 验证](stage-a.md)。冷启动首帧耗时不再是只能
手读的数值：`scripts/bench_cold_start.ps1` 会重复真实进程启动并给出实测噪声，见
[性能测量杠杆](#性能测量杠杆)。跨版本的受控冷/热启动对照、Input-to-Photon、Device Lost 压力测试和长期稳定性
仍未验证。仅通过编译不能证明 GUI 行为正常。

早期环境探针的 Debug Device 创建返回 `0x887A002D`，原因是缺少 SDK 调试组件。当前程序未启用 D3D11 Debug Layer。
安装 Graphics Tools 可能需要管理员权限，须另行批准。此前已核实 PresentMon 2.6.0 CLI 帮助、官方校验值和签名；
实时采集与 WPA 跟踪分析仍未验证。探针日志保存在仓库外。

安装和调研参考 [Rust Windows MSVC 指南](https://doc.rust-lang.org/rustc/platform-support/windows-msvc.html)、
[windows-rs](https://github.com/microsoft/windows-rs)、
[Microsoft 图形工具说明](https://learn.microsoft.com/en-us/windows/ai/directml/dml-debug-layer)、
[WPA](https://learn.microsoft.com/en-us/windows-hardware/test/wpt/windows-performance-analyzer)
和 [PresentMon](https://github.com/GameTechDev/PresentMon)。

## CI 与性能验证

`Rust` 工作流使用 Windows Runner，Job 名为 `rust`。它通过锁文件运行格式检查、Clippy、测试、Release 构建和 Rustdoc。
工作流权限为只读，不发布 Release。本轮没有修改必需状态检查或仓库保护设置。

程序使用 `std::time::Instant` 计时，每类最多保留最近 4096 个样本，分位数采用最近秩法。启动范围结束于
`CreateWindowExW` 返回，不代表首帧已显示；`Present` 耗时也不代表屏显延迟。可用 PresentMon/ETW 观察已显示帧，
用外部方法测量 Input-to-Photon。当前实现与限制见[阶段 A 验证](stage-a.md)、[阶段 B](stage-b.md)、[阶段 C](stage-c.md)、[架构](architecture.md)
和[维护说明](maintenance.md)。
