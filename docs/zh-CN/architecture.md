[English](../en/architecture.md) | [简体中文](architecture.md)

<!-- doc-id: architecture; revision: 1; status: active -->

# 架构

Pixstride 跑三个线程。UI 线程拥有 Win32 消息循环。渲染线程（Render Thread）拥有全部
D3D11 资源和交换链。Loader 线程通过 WIC 解码图片。大图额外有一个 Tile Worker 从磁盘
瓦片金字塔读取。

## 线程职责

UI 线程创建窗口、分发输入，通过共享状态结构体向渲染线程发送意图（`src/app.rs:215`）。
渲染线程在同一把锁下读取这些意图并驱动 `Present`。Loader 线程接收文件路径，返回解码后
的像素。除渲染线程外，没有任何线程接触 D3D11 资源。

## 共享状态与代际标记

UI 与渲染线程共享一个 `Shared` 结构体。图片携带一个代际计数器。用户打开新文件时，代际
递增。渲染线程拒绝代际过期的工作。`src/diagnostics.rs` 中有三个计数器跟踪 GPU 探针的
认领尝试、拒绝、以及携带工作的拒绝。开发机上探针记录 310 次认领、零拒绝，因此过期工作
路径目前判为未观测到（`src/diagnostics.rs`，计数器 `GpuProbeClaimAttempt`、
`GpuProbeClaimRejected`、`GpuProbeClaimRejectedWithWork`）。

## 资源上限

默认额度是工程初值，不是格式或 WIC 的理论上限。

| 额度 | 默认值 | 来源 |
|---|---|---|
| CPU 图片缓存 | 512 MiB | `src/image.rs:97` |
| GPU 图片缓存 | 512 MiB | `src/image.rs:98` |
| 对开 GPU 额度（主图、邻页、预载纹理） | 256 MiB | `src/view_transform.rs:11` |
| 瓦片边长 | 1024 px（也支持 512、2048） | `src/large/cache.rs:55` |
| 磁盘瓦片金字塔格式 | `PXSTILE1` 魔数 | `src/large/cache.rs:19` |

大图有独立额度。瓦片金字塔存在磁盘上。渲染线程把瓦片上传到 `Texture2DArray` 图集，
每帧一次 `DrawInstanced`（`src/renderer/tiles.rs:1-7`）。

## 像素契约

所有解码像素走 `GUID_WICPixelFormat32bppPBGRA`（32 位预乘 BGRA）。每种内容类型有独立
标签：`Static`、`GifPosterV1`、`GifAnimationV1`、`WebPAnimationV1`、`ApngAnimationV1`
（`src/image.rs:109-122`）。一条流水线的帧不能冒用另一条流水线的标签进缓存。

## 视图几何

`ViewTransform`（`src/view_transform.rs`）统一图像边界与客户区物理像素。先算 Fit 基础
倍率，再叠加用户 Zoom，最后加客户区像素单位的 Pan。像素中心位于 `(x + 0.5, y + 0.5)`。
Zoom 范围 0.01 到 64.0（`src/view_transform.rs:7-8`）。Pan 上限 10^15，防止无限累加
但不限制可见边缘。
