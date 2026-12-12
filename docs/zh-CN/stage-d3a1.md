[English](../en/stage-d3a1.md) | [简体中文](stage-d3a1.md)

<!-- doc-id: view-transform; revision: 7; status: view-transform-merged -->

# D3-a1：统一缩放、平移与视口几何

D3-a1 已通过 [PR #10](https://github.com/pachi-qwq/pixstride/pull/10) 合并，Squash Commit 为
`614ce9fcf2303b8b9ea3266c096c4c921b0a6948`。普通图片、GIF Poster/动画帧及超大 PNG Tile
共用下述几何；负责人报告 Windows 人工验收 10/10 项通过。
本页保留原始验证、受控性能数据和限制。

## 原有缺陷与修改边界

基线 `751023f06d255427614db837fb68f227e80676a4` 的 `RenderSnapshot` 已携带 `zoom` 和 `pan`，
但普通 `Renderer::draw` 调用 `fit_viewport` 时只传尺寸和模式，居中 Viewport 忽略这两个字段。
GIF 播放也使用普通绘制路径。相对地，`large::view::pieces` 通过另一套倍率/偏移公式消费它们。
滚轮输入已经保留小数 Delta，但未读取鼠标位置。

`src/view_transform.rs` 现在集中维护纯 f64 `ViewTransform`。普通 Renderer 复用既有 Tile Quad Shader，
增加一个 32 字节常量缓冲，并使用覆盖客户区的 D3D11 Viewport。先裁剪图像矩形和对应 UV，再转换为 f32 NDC，
避免将负 Pan 或巨大图像坐标作为非法 D3D11 Viewport。Tile 选块共用变换，保留原有 LOD、边界像素、
低分辨率回退、有界请求和磁盘格式。

## 坐标与视图规则

原图坐标描述像素边界：`[0, width] × [0, height]`，像素中心为 `(x + 0.5, y + 0.5)`。
客户区坐标使用物理像素。EXIF 使用解码后已应用方向的尺寸，GIF 使用 Logical Screen，Tile 始终使用原图尺寸。

| 状态 | 规则 |
|---|---|
| Fit 基础倍率 | `min(client_width / image_width, client_height / image_height)`；完整放入窗口，也允许放大小图。 |
| NativePixels 基础倍率 | 1.0，与显示器 DPI 无关。重置时边界对齐整数像素，奇数像素余量留在右/下方。 |
| 有效倍率 | 基础倍率乘额外 Zoom；Zoom 仍为 0.01–64，Fit 本身不受此范围限制。 |
| Pan | 缩放后以客户区物理像素平移。不按图像边缘 Clamp，F/1 可重新居中；±10^15 仅为防止无限累加的数值保护。 |
| 非法几何 | 零尺寸、非有限值和非法 Zoom 返回 `None`，绘制/Tile 选块跳过无效几何。 |
| F / 1 | 选择模式，重置额外 Zoom/Pan，并结束当前拖动。 |
| 新图片 | 保留模式，在接受新图片/预览时重置额外 Zoom/Pan；加载期间旧图保留原视图。 |
| GIF 换帧/Loop | 保留视图、文件选择 Generation 和 Session，几何输入不重启播放。 |
| Resize | 重新计算 Fit 基础倍率，把旧客户区中心下的原图位置保持在新中心。 |
| 最小化 | 保留最后非零客户区尺寸；恢复同一尺寸时精确保留 Pan。 |

变换关系为 `p = offset + u × scale`。滚轮缩放先求 `u = (p − offset) / scale`，
再计算 `new_offset = p − u × new_scale`。Pan 使用实际限幅后的新倍率，达到倍率上下限后继续滚动不会移动图像。
鼠标位于留白处时也使用同一规则。锚点缩放后的小数 Pan 可能使像素边界落在客户区像素之间；按 `1` 可恢复整数对齐，
一个源像素对应一个客户区物理像素。

Win32 滚轮提供有符号屏幕坐标，`window.rs` 对两个分量作符号扩展，经 `ScreenToClient` 转换，
再应用 `1.2^(Delta/120)`，不丢弃小于 120 的 Delta。平移仍使用左键拖动。
Capture 丢失、失焦、取消、DPI 迁移、F/1、切图或关闭均清除拖动起点。API 依据见 Microsoft
[WM_MOUSEWHEEL](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-mousewheel) 与
[ScreenToClient](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-screentoclient)。

## 状态与资源所有权

`Shared::activate_view` 在既有 pending-state Mutex 内确认接受的 Generation 和最终尺寸，
复用导航水位与进度区间拒收旧候选，并返回最新快照，避免上传后恢复旧输入。交接只有尺寸，UI 数学不读取文件，也不接收 COM 资源。
GIF 换帧不调用此方法。静态 GPU 命中走同一入口，不重新解码或上传图片。

D3D11 对象仍由现有 Render Thread 独占。视图变化只更新 Quad 常量，不替换当前 SRV，不增加 Worker、计时器或渲染循环。
普通单图仍为 256 MiB，CPU/GPU 共享额度仍各为 512 MiB；动画 CPU 256 MiB、GPU 128 MiB 子额度仍在总额内。
“Stage C 预算及缓存格式不变”只说这次视图改动没有碰它们。本仓库后续的工作确实改了阶段 C 的磁盘布局，
当前格式以[阶段 C 的磁盘金字塔一节](stage-c.md#c2-磁盘金字塔)为准。固定 32 字节管线缓冲不属于图片载荷。

## 连续平移期间的呈现

双缓冲 Flip Discard 交换链、帧延迟可等待对象和最大帧延迟 1 在本轮之前就存在，这里没有新增任何延迟设置。
变的是某一帧用哪一组 `Present` 参数。

创建 Swap Chain 时先查询 `DXGI_FEATURE_PRESENT_ALLOW_TEARING`。Driver 报告支持时，交换链带
`DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING` 创建，`ResizeBuffers` 原样传回这组协商标志，等待对象位与撕裂位在 resize
之后仍然有效。处于连续平移手势内的那一帧改用 `Present(0, DXGI_PRESENT_ALLOW_TEARING)`；其余帧仍旧调用
`Present(1, 0)`，缩放、切图、GIF 调度和首帧都仍在 vsync 呈现。手势判定是纯函数：必须支持撕裂、存在上一次内容
Present、Snapshot 序号已前进、`pan` 相对上次有变化，且距上次 Present 不超过 `PAN_GESTURE_GAP`
（100 ms，约相当于 10 fps 下限）。移动停下后，下一次变化就是离散变化，回到 vsync。未协商到支持时绝不传入该标志，
否则会返回 `DXGI_ERROR_INVALID_CALL`，此时呈现行为与改动前完全一致；单次运行的协商结果会打印为
`DXGI tearing negotiation: supported=...`。

省下的是一个垂直消隐区间。带可等待对象、最大帧延迟为 1 时，按 vsync 呈现的离散变化最多要等一个 vblank 才可能上屏。
画面本就在移动时撕裂不可见，脱离 vsync 呈现就省掉这次等待。这是协商结果而不是保证：本轮没有测量已显示帧时序，
也没有测量 Input-to-Photon，`Present` 返回仍是应用侧事件。

## 查看器透明背景

透明区域原先只清成单一底色，平移或缩放时没有任何视觉反馈。现在渲染内容之前会先铺满一次棋盘：
一个全屏三角形走 `PSChecker`，不绑纹理、不改变 SRV/Sampler，也不绑常量缓冲，用 `#262626` 和 `#2e2e2e`
两档深灰，避免图案与图片抢对比度。清屏色取暗格那一档，任何一帧都不会露出未定义内容。

格子恒为 32 屏幕像素（`CHECKER_CELL_SCREEN_PX`），原点钉在客户区左上角；Shader 只读 `SV_Position`，
所以平移不会挪动图案、缩放不会改变格宽。棋盘只回答“这块像素是透明的”，刻意不跟视图。
这是最终语义，而且每一步都是先测后改：最初的实现把图案锚定在图像空间，实测 100% 下是 32 屏幕像素、
200% 下变成 64，也就是格子随放大而变大，于是改成屏幕空间恒定尺寸但仍跟随平移；剩下的那点平移耦合
随后也去掉了——会跟着图跑的棋盘是在和图片抢注意力。去掉耦合是删代码而不是加代码：`CheckerAffine`、
它的 `cbuffer`、那块缓冲、每帧一次 `UpdateSubresource`，以及“几何非法就退回纯色清屏”的分支全部消失，
改动涉及的三个文件净减 147 行，其中实现部分 106 行、测试部分 41 行，背景绘制从此无条件。
代价照实说：棋盘彻底不再承担平移或缩放的视觉反馈，
这个信号由图片自身的移动与缩放提供。

背景是画出来的，不是烘进去的。GIF 透明区保持 alpha 0，在 GPU 上合成到棋盘之上；`CanvasBackground::Viewer`
这个合成状态的含义就是“交给查看器背景”，不允许携带固定颜色。Logical Screen 背景、GIF 透明索引和这层查看器背景
仍是三个不同概念，[D1-b1](stage-d1b1.md) 已有说明。`src/checker.rs` 提供与 Shader 同公式的 CPU 参考，
回读测试不再各自抄一份；另有断言把 HLSL 常量钉在 Rust 常量上，并禁止任何视图量重新进入 `PSChecker`。
200 × 120 视口的 GPU 回读在平移 (32, 0)、(0, 32)、(37, −11)、(1000, −987.5) 之后，在 100% / 150% / 200%
三档缩放（三档的视图偏移互不相同）之后，以及在 resize 到 164 × 100 之后，都是逐字节相同，格边界仍落在
距客户区原点 32 的整数倍上。这次全屏绘制的代价用同一个二进制的配对 A/B 量过：完全跳过它，0 ms 读延迟下
暖 GPU 复用平移变化 −4 µs、20 ms 下变化 −22 µs，而该指标每对的散布就有 ±50 µs，所以这次多出来的 `Draw(3)`
不是[开发文档](development.md#合成基准套件实测结果)里那行暖平移差距的原因。

## 验证证据

自动化使用生成的可公开安全样本和真实 Windows WIC/D3D11 资源，未读取私人极限 PNG 或其缓存。
隐藏窗口测试不等于人工验收。

| 检查 | 证据 |
|---|---|
| 纯几何 | Fit/100%、EXIF 后非正方形尺寸、四角、Pan、图内/图外锚点、小数 Delta、限幅、Resize 及 2,000 次缩放往返，坐标容差 10^-7 像素。 |
| 选择状态 | 同图确认保留视图，新接受的选择/进度图片重置视图，旧 Generation 无权重置新几何。最小化/恢复及物理客户区尺寸变化保持观察中心。 |
| GPU 几何 | 独立双线性/Alpha 公式核对 7,869 个 Render Target 像素，覆盖六种普通视图、两轮共十个 WIC 合成 GIF 帧；RGBA8 通道容差为 2。SRV 身份与纹理载荷不变。 |
| Win32 联动 | 负屏幕坐标、Delta 15、左键拖动及 Capture/失焦取消、六次普通图/GIF/Tile 选择、GIF Loop/暂停/恢复、最小化/对话框标记及 120 次变换。变换期间新增 WIC CopyPixels 和图片纹理上传均为零；门控 220 ms 静态空闲观察期新增 Present 和渲染唤醒均为零。 |
| 既有路径 | 选定的 17 项 Release 探针全部通过，覆盖 EXIF、GIF Poster/播放/Delay/Loop/Credit、过期结果、缓存、导航、合成大 PNG、Tile 接缝和关闭；Tile GPU 回读另核对 17,425 个像素。 |

首轮 GPU 探针误用请求的测试宽度解释初始 HWND 尺寸的 Back Buffer。明确同步缓冲尺寸后通过，像素参考和容差未变。
这是探针前置条件错误，不能据此归因于驱动。

长按回归还在本分支和未修改基线上发现已有呈现等待缺陷。超时快照显示 Generation 31 已接受并上传，最后 Present 却停在 25–27。
候选在取走 DXGI 帧就绪通知后失效时，跳过 Present 会丢掉这次准入，下一张可能无限等待。
现在 Render Thread 保留一次已取得的准入，直到 Present；工作通知仍优先，空闲仍无限等待。
确定性无信号事件测试及连续 20 轮慢解码长按均通过，未扩大超时。此准入不是 GPU Fence，API 依据见
[GetFrameLatencyWaitableObject](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_3/nf-dxgi1_3-idxgiswapchain2-getframelatencywaitableobject)。

## Release 受控测量

同一机器（RTX 4080 SUPER、Feature Level 11.1、Rust 1.96.0）对每类负载交替运行三轮基线与分支进程，
均使用 `--release --locked`、相同生成样本和输入序列。下表为每轮 P50/P95 的范围，不是合并样本后的分位数。
未隔离 OS/驱动缓存和桌面调度。

| 负载 / 指标 | 每轮样本数 | 基线 P50 / P95（ms） | 分支 P50 / P95（ms） |
|---|---|---|---|
| 静态 GPU 命中，选择 → Present 返回 | 110 | 0.300–0.322 / 5.787–5.917 | 0.279–0.342 / 6.311–6.816 |
| 静态 CPU 命中，选择 → Present 返回 | 100 | 0.480–0.491 / 5.380–6.694 | 0.440–0.518 / 5.383–6.714 |
| 局部帧 GIF Deadline Lateness | 60 | 7.401–8.112 / 14.279–14.673 | 7.385–8.208 / 14.241–15.016 |
| 中等 GIF Deadline Lateness | 60 | 6.270–7.983 / 14.268–14.803 | 7.107–7.836 / 14.649–14.789 |
| 局部帧 GIF GPU 上传提交 | 60 | 0.049 / 0.067–0.072 | 0.049–0.053 / 0.063–0.083 |

静态 GPU 命中 P95 在对应轮次中高出 0.394–0.905 ms，三轮不足以确定原因。静态渲染命令准备 P95 从 6–8 增至 8–10 µs。
缓存命中断言仍证明没有重复 WIC 解码。GIF 专项无 Underflow/失败，输出和资源保持有界。
这些结果提供功能回归证据，不能据此声称延迟优化。

独立的 8193 × 4097 Tile 探针两轮访问五个位置；五次暖 GPU 命中视口完成 P50/P95 为 113/123 µs，
没有额外 Tile 读取或上传。Tile CPU 驻留峰值 63,197,532 字节，GPU 载荷 93,206,000 字节，均在既有限制内。
本次包含冷构建，不能与历史 Stage C 数据作严格前后对照。

本轮的合成平移对照（含冷平移）连同暖 GPU 复用的回退一起记录在
[开发文档](development.md#合成基准套件实测结果)。改动之后没有在真实样本上重测那 53 次视口平移，
因此历史的 4.433 ms P50 与低于 1.5 ms 的目标在这里都不更新，边界见
[阶段 C](stage-c.md#极限样本重测)。

## 静态 GPU 命中延迟复测

五组未插桩的配对运行未稳定复现 D3-a1 的 P95 上升。[Issue #11](https://github.com/pachi-qwq/pixstride/issues/11)
的 D3-a1 与基线配对差值在本轮依次为 +275、+2、−604、+124 和 −162 µs。上文保留原始对照。

复测沿用 RTX 4080 SUPER 与 D3D11 Feature Level 11.1。每轮启动一个新的 Release 进程，
用合成 BMP 预热 GPU 缓存，再测量 110 次 GPU 命中选择。选择延迟排除了冷启动。
基线 `751023f`、D3-a1 `614ce9f` 和当前代码 `70c9ade` 轮换运行顺序。
两份历史构建均使用 `SW_SHOWNOACTIVATE`。原探针采用默认的窗口显示方式，实际前台状态、
刷新率和桌面调度未记入原始记录。

| 未插桩构建 | P50 范围（µs） | P95 范围（µs） | 每轮 P95 的中位数（µs） |
|---|---:|---:|---:|
| `751023f` | 312–350 | 6397–6859 | 6650 |
| `614ce9f` | 318–369 | 6252–6697 | 6652 |
| `70c9ade` | 285–944 | 6497–6771 | 6679 |

另用两份历史插桩构建，按选择代际记下单调时间戳。两侧交替运行，各五轮，每轮 110 条完整记录。
下表按最近秩法计算每轮 P50 和 P95，再取各轮范围。单位为 µs。

| 阶段 | `751023f` P50 / P95 | `614ce9f` P50 / P95 |
|---|---:|---:|
| 选择开始到 UI 发布 | 151–177 / 257–356 | 165–190 / 270–409 |
| UI 发布到渲染线程从等待中返回 | 6–7 / 9–12 | 6–7 / 10–12 |
| 渲染线程唤醒到接受选择 | 5 / 7–9 | 5 / 8–10 |
| 接受选择到开始绘制 | 2–3 / 5972–6754 | 3 / 6329–6602 |
| 返回 FrameReady 的 DXGI 等待 | 1 / 5970–6752 | 1 / 6326–6599 |
| 开始绘制到调用 Present | 4 / 6–7 | 4–5 / 7–10 |
| 调用 Present 到返回后采样 | 71–78 / 110–174 | 73–85 / 108–171 |
| 选择开始到 Present 返回后采样 | 318–338 / 6379–7004 | 330–356 / 6647–6919 |

返回后采样使用既有的 Present 指标采样位置，位于调用返回并通过成功检查之后。
DXGI 这一行包含在接受选择到开始绘制的区间里。它统计等待调用实际返回 FrameReady 的耗时。
沿用保留的帧准入时无需等待新的 FrameReady 信号，非阻塞检查仍计入绘制前区间。每个构建取 30 个尾部样本，
DXGI 等待占总耗时的中位数分别为 95.6% 和 95.9%。这定位了本轮的慢样本，原始差值的原因仍待确认。
有插桩时每轮 P95 的中位数分别偏移 −35 µs 和 +93 µs。这里包含轮间波动，无法单独估计固定插桩开销。

[逐轮数据](../../scripts/issue-11/measurements.tsv) 包含两组运行。用独立检出目录应用对应版本的测试补丁，
见 [基线](../../scripts/issue-11/751023f.patch) 和 [D3-a1](../../scripts/issue-11/614ce9f.patch)。
复现未插桩组时，用 `git apply --include=src/window.rs <patch>` 只应用窗口显示改动。
将 `PIXSTRIDE_TEST_ROOT` 设为检出目录外的可写目录，再执行：

```powershell
cargo test --release --locked app::tests::release_navigation_cache_probe -- --exact --ignored --nocapture
```

在同一显示器上交替启动新进程。下一轮可让每个版本交替采用默认窗口显示与无激活方式，
同时记录实际前台状态、刷新率和遮挡状态。每份记录都区分保留准入与新的 FrameReady 等待，
以验证原始差值是否与窗口状态有关。

当前探针验证 100 次暖缓存选择没有重复 WIC 解码或纹理上传。独立的 DXGI 准入和长按导航探针覆盖
过期选择拒绝、准入保留和导航进度。静态空闲探针验证没有周期性 Present 或渲染唤醒。
此次跟进只改了测试和证据，计时终点是应用侧的 Present 返回。

## 人工验收与限制

项目负责人反馈“都正常”，以下十项 Windows 人工验收记录为 **10/10 通过**。
这是负责人提供的真实桌面操作结果，不是新增的自动化测量或像素级证明：

1. JPEG、PNG、BMP 的滚轮缩放及左键拖动。
2. 图像细节在连续放大/缩小时保持在鼠标下方，包含留白锚点。
3. F/1 往返，100%、150%、200% DPI 下检查 100% 像素对应。
4. 切换不同尺寸/宽高比图片，保留模式，接受新图时重置额外视图。
5. GIF 播放中缩放/平移，Logical Screen 保持稳定。
6. GIF 暂停/恢复及 Loop 后视图不跳变。
7. 使用生成的 Tile PNG，检查 Fit/100% 和其他倍率下四角、中心及接缝。
8. Resize、最小化/恢复、Alt+Tab，以及不同显示器/DPI 间移动。
9. 长按/反向、Ctrl+O/取消、拖动时丢失 Capture、加载中关闭。
10. 静态空闲无持续异常 CPU 占用和周期刷新。

本次未单独记录具体显示器/DPI 组合，完整组合覆盖、极端物理输入设备及长期稳定性仍未验证。自由 Pan 可将图像完全移出窗口，F/1 可恢复。
WIC 取消、Device Lost 恢复、资源耗尽、Stage C 首次构建及视口长尾限制仍保留。
计时均为应用侧事件，Present 返回不代表屏幕显示完成或 Input-to-Photon。

`release_view_transform_gpu_pixels` 和 `release_view_transform_input_and_playback` 通过
`PIXSTRIDE_TEST_ROOT` 存放生成输入。复测命令和样本位置见[开发文档](development.md#d3-a1-视图回归)。
