[English](../en/large-images.md) | [简体中文](large-images.md)

<!-- doc-id: large-images; revision: 2; status: active -->

# 大图

超过 WIC 单帧上限的图片走独立路径。解码器按批读行，写入磁盘瓦片金字塔，渲染线程把
可见瓦片上传到 `Texture2DArray` 图集。

## 瓦片金字塔

磁盘缓存使用 `PXSTILE1` 格式（`src/large/cache.rs:19`）。默认瓦片边长 1024 像素，也
支持 512 和 2048（`src/large/cache.rs:107`）。每块瓦片是源图在某个金字塔层级的一块区域。

Tile Worker（`src/large/worker.rs`）接收渲染线程的请求，通过流式解码器从源文件读行，
把完成的瓦片写到磁盘。渲染线程从磁盘读回瓦片并上传到 GPU。

## 行条带流式解码

流式解码器（`src/large/stream.rs`）按批读行。内存判据看的是产品自己报出来的条带字节数
（`owned_row_bytes`，`src/large/stream.rs:138`），不是进程工作集。

门禁里有两步读这个字段：

- `probe-streaming-memory` 要求两个夹具分别交出 `owned_row_bytes=4161536` 和
  `owned_row_bytes=12615680`。
- `probe-wic-band-memory` 在 1024 边长夹具交出 `524288`，在 3072 边长夹具的两种 EXIF 方向都
  交出 `1572864`。这一步要求每个值都低于 `StreamBudget::row_bytes`，两倍之后仍小于一整幅
  （3072 边长为 37,748,736 字节），从 1024 到 3072 只涨 3 倍而不是 9 倍，并且两种方向逐字节
  相同。全新 target 目录连跑 12 轮全绿。

WIC 那一步原来判的是子进程峰值工作集。冷 target 目录首次运行读到 25,169,920，同一份代码后续
运行只读到 13,800,000 上下，说明它量的是进程而不是条带路径。峰值仍然打印出来，采样失败看得见，
但不再决定这一步的成败。

## 渐进预览

大图在建瓦片金字塔期间显示渐进预览。概览缓冲（`src/large/overview.rs`）写入一块固定
CPU 缓冲，达到发布阈值时快照成 `OverviewFrame`。渲染线程接收 `Reply::PreviewGrow`
消息（`src/renderer/tiles.rs:788`），在棋盘底上画逐渐生长的预览带。

### 探针读数（48000x32000 PNG，冷缓存）

以下数字来自探针
`renderer::d3d11::preview_evidence_tests::release_large_preview_progressive_evidence`，
分支 `feat/large-preview-evidence`。

- 概览首次发布到达画面 17 ms，但那一帧只有 1 行概览（1 屏幕像素，肉眼不可见）。
- 用户能辨认画面的首帧在 728、731、743 ms（三轮，探针时钟）。
- 缓存建完在 10.93、11.26、11.04 s。
- 按真实 Viewer 进程的屏幕量法：首帧 729、766 ms，建完 12.3、12.6、14.7 s。差值
  来自 UI 侧路由。

建图期间画面是棋盘底、进度卡和一块自顶向下生长的预览带。预览带共 17 级台阶，每级
加 32 概览行（约 43 屏幕像素），间隔 0.65 到 0.75 s。17/17 次发布的带边与
`ViewTransform` 算出的位置对上（最差 1.3 像素）。

建图期间的输入是即时生效的，不用等建完。平移跟手，滚轮缩放从粗览带出现在屏幕上那一刻起也跟手：
`zoom_at` 会先把已发布的粗览帧登记成当前视图的像素源（`src/app.rs` 的
`register_preview_source`），不再等 Ready 分支，因为那一帧本身就带着图的原生尺寸和原生方向。
构建期放大的那一档也会保留到瓦片接管——Ready 复用已登记的代际，不会把视图复位成适应窗口。

探针把两半都钉住了：`pan_follows=true`，以及 `zoom_during_build_applied=true`，后者靠对比手势前后
发布的带几何得出，缩放锚点取实测到的带中心。初稿锚在客户区中心，当场判红——第一次可辨认发布时
带只有 44 像素高、贴着图像顶边，绕客户区中心放大 2 倍会把整块带推出屏幕。

## 磁盘缓存的位置、上限与保留时间

三个设置项管着磁盘上的金字塔。它们存在
`%LOCALAPPDATA%\Pixstride\settings.ini`，在「设置 → 大图缓存」里改。

| 键 | 取值 | 默认 | 含义 |
| --- | --- | --- | --- |
| `large_cache_dir` | 绝对路径，或整行不存在 | 不存在 | 缓存根目录。不存在时走 `%LOCALAPPDATA%\Pixstride\tiles-v1`。只有用户选过目录才会写这一行，所以默认值会一直跟着 Windows 账户走。 |
| `large_cache_gib` | 1 到 10 | 2 | 整个缓存根目录的磁盘预算。 |
| `cache_expiry` | `never`、`30d`、`90d`、`180d` | `90d` | 一条没用过的缓存保留多久。 |

坏值按「没设」处理，不夹到边界：相对路径、含 Windows 非法字符的路径、非数字或越界的上限、
认不出的清理档位，一律退回默认。规则与每条的理由写在 `src/settings.rs` 的
`parse_large_cache_dir` 里。

`PIXSTRIDE_TILE_CACHE` 与 `PIXSTRIDE_TILE_CACHE_GIB` 仍然有效，而且优先级更高。顺序是
**环境变量 > 设置 > 默认**，由 `src/large/worker.rs` 的 `resolve` **按构建任务**解析，
所以改完设置在下一张图上就生效，不用重启。环境变量的校验语义没变（正整数、1 到 10），
因为门禁与基准脚本要靠它们注入独立的缓存根目录与预算。

一张图需要的空间超过当前上限时，报错会给出四个用户能据以行动的数字——需要多少字节、
当前上限多少、缓存目录在哪、那一卷还剩多少——外加哪块盘装得下、去哪儿改。
早先的文案只报预算，并告诉读者大于 2 GiB 的首次缓存须负责人批准，那条流程已经不存在了。

### 挑哪块盘

`src/large/volume.rs` 探测本机卷并排序。探测以 0 访问权打开 `\\.\X:` 与
`\\.\PhysicalDriveN`，只查询设备属性，不需要管理员权限。固态由
`IOCTL_STORAGE_QUERY_PROPERTY` 判定：`BusType` 为 `BusTypeNvme`，或
`StorageDeviceSeekPenaltyProperty` 回答 `IncursSeekPenalty == FALSE`。
`STORAGE_DEVICE_DESCRIPTOR` 没有转速字段，所以不存在那样一条判据。
任一 IOCTL 失败就记为未知，绝不猜成固态。

排序是纯函数，因此规则不必依赖那台机器就能单测：固态在前，未知居中，机械在后；
`%LOCALAPPDATA%` 所在盘若已是固态则排第一，不打扰用户既有习惯；同档按可用空间降序；
可用空间达到需要量的 1.25 倍才算合格。多出的余量对应构建路径在该卷上另要的 1 GiB。
可移动介质、网络盘，以及接在可拔总线上的盘（USB、SD、MMC、1394）各自带理由被排除。
`GetDriveTypeW` 会把 USB 固态盘报成 `DRIVE_FIXED`，其描述符里的 `RemovableMedia` 也是
false，所以只有 `BusType` 说得出它是外接的。

### 过期清理

`purge_expired` 一个进程只跑一次，跑在大图 I/O 线程等第一个任务之前，
那一刻该线程正好空闲，也不用新开线程。归属判定与构建路径用的是同一套
`managed_entries` 规则，未知成员一律保留。时间戳不可信的条目——最后写入时间晚于当前时刻——
跳过不删。用的时间戳是缓存目录的最后写入时间，与 `clean_for_build` 淘汰旧缓存的口径一致。
没有用 NTFS 的最后访问时间：自 Vista 起它的更新默认是关闭的，
读到的可能是一个几年没动过的数字。清理失败只记日志，绝不影响看图。

## 已知缺口

- 设备丢失（Device Lost）后瓦片金字塔没有重建通路。
- 首次完整建缓存慢（48000x32000 PNG 需 10 到 15 s）。
- 视口尾部延迟没有归因。
- 长时间稳定性未测。
