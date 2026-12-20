[English](../en/architecture.md) | [简体中文](architecture.md)

<!-- doc-id: architecture; revision: 2; status: active -->

# 架构

Pixstride 的 UI 线程运行 Win32 消息循环，渲染线程负责提交 D3D11 命令，文件读写和 CPU
解码交给后台线程。解码或驱动调用阻塞时，UI 线程仍可分发输入消息。

## 线程职责

- UI 线程拥有窗口，通过 `src/app.rs` 的 `Shared` 发布视图请求与待办事项。渲染线程退出后，
  UI 线程才销毁窗口。
- 渲染线程在共享状态锁内读取待处理事项。它拥有 D3D11 设备、即时上下文、纹理和 DXGI
  交换链，负责上传像素并调用 `Present`。
- `ImageLoader` 分别启动解码线程和文件身份线程。解码线程通过 WIC 或格式专用解码器取得 CPU
  像素。文件身份线程负责解析选图，可以在解码尚未结束时工作。见 `src/image/worker.rs`。

播放动画时可启动帧解码线程。收到第一项大图请求时，渲染线程会创建大图工作线程，由它负责
构建和读盘。非隔行 PNG 的流式路径还可以单独开线程解码像素行。这些工作线程交回 CPU 像素，
GPU 资源由渲染线程持有。见[大图](large-images.md)和[动画](animation.md)。

系统支持设备移除通知时，渲染器会在 D3D11 设备上注册事件。设备移除后，事件可唤醒空闲的渲染
线程。`Present` 失败也能触发恢复，无法注册事件时依靠这一途径发现故障。重建时，渲染器在释放
旧交换链前注销旧设备通知，关闭移除事件和帧延迟句柄，再在同一个窗口上创建新资源。恢复最多尝试
三次，两次尝试至少间隔 250 ms。重建后首次 `Present` 返回 `S_OK` 时，渲染器确认设备健康
才重置重建额度。见 `src/renderer/d3d11.rs`、`src/renderer/device_lost.rs` 和[验证](verification.md)。

## 共享状态与代际标记

`RenderSnapshot` 描述最新的视图请求。UI 更新视图时增加快照序号，切换选图时推进选图代际。
渲染器和工作线程用代际拒绝过期结果，防止它们替换当前图片。缓存键 `SourceIdentity` 包含
路径、长度、修改时间及内容标签。文件原地修改后若元数据相同，仍可能命中这个键。
见 `src/app.rs` 和 `src/image.rs`。

`src/diagnostics.rs` 用 `GpuProbeClaimAttempt`、`GpuProbeClaimRejected` 和
`GpuProbeClaimRejectedWithWork` 记录 GPU 缓存探测的认领尝试、拒绝次数和带待办事项的拒绝
次数。开发机有一组探针记录了 310 次认领尝试，未出现拒绝。这个样本没有观察到过期认领，
不能据此排除该时序。

## 资源上限

下表列出应用默认值。格式及解码器也有各自的限制。

| 额度或布局 | 数值 | 来源 |
| --- | --- | --- |
| CPU 像素池 | 512 MiB | `src/image.rs`、`src/image/memory.rs` |
| GPU 图片缓存 | 512 MiB | `src/image.rs` |
| 普通解码的单图上限 | 每边 16,384 像素，解码输出 256 MiB | `src/image.rs` |
| 对开 GPU 额度，含主图、邻页和预载纹理 | 256 MiB | `src/view_transform.rs` |
| 分块边长 | 默认 1024 像素，缓存也接受 512 和 2048 | `src/large/cache.rs` |
| 分块索引 | 魔数 `PXSTILE1`，版本为 3 | `src/large/cache.rs` |

CPU 像素分配只要仍有持有者，就继续占用池额度。缓存淘汰只移除缓存持有的引用，
最后一个持有者释放引用后才回收这份内存。大图构建另计构建器和磁盘额度。渲染线程把视口
需要的分块上传到 `Texture2DArray` 图集，每帧用一次 `DrawInstanced` 绘制分块内容。
见 `src/renderer/tiles.rs`。

## 像素契约

普通 WIC 路径通常请求 `GUID_WICPixelFormat32bppPBGRA`，得到 8 位预乘 BGRA。
其他解码器也可以直接生成同样的布局。普通路径还有 16 位 RGBA 格式，分别标记为 sRGB、
BT.2020 PQ、BT.2020 HLG 或 Display P3。大图路径以预乘 BGRA8 构建分块。普通路径
何时输出高精度像素，见[图片格式](formats.md)。

内容标签说明像素的用途。`Static`、`RawPreview`、`TiffPage` 分别表示静态图片、RAW
预览和选中的 TIFF 页面。`GifPosterV1` 表示 GIF 首帧预览，`GifAnimationV1`、
`WebPAnimationV1`、`ApngAnimationV1` 表示各格式合成后的动画帧。标签属于缓存键，
因此来自同一文件的首帧预览和动画帧也不会共用缓存条目。

## 视图几何

`ViewTransform` 把图像边界映射到窗口客户区的物理像素。它先按视图模式计算基础倍率，
再应用用户缩放倍率，最后加上以客户区像素计的平移量。像素中心位于 `(x + 0.5, y + 0.5)`。
用户缩放倍率为 0.01 到 64.0。平移限制在 10^15 以内以免数值无限累加，画面仍可越过图像
边界。见 `src/view_transform.rs`。
