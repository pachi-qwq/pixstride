//! 单透明初始画布合成；Disposal 只作用于上一帧区域，恢复区按真实像素容量计费。
use super::{Pixels, decoder::Patch};
use crate::image::{check_decode_current, memory::CpuMemory};
use anyhow::{Result, ensure};

/// Disposal 2 与空画布要"恢复"成什么。
///
/// 这里刻意不接受任意观看器底色：可见背景是渲染层那张屏幕空间棋盘（尺寸恒 32 屏幕像素、锚在客户区
/// 左上角，既不跟平移也不跟缩放），
/// 唯一真相源在 `shaders/test_pattern.hlsl` 的 `PSChecker`。CPU 侧一旦把某个纯色压进画布，就会与棋盘形成
/// 两套背景，所以 `Viewer` 只能写成 alpha 0，让 GPU 背景原样透出；
/// 逐位一致性由 `renderer::d3d11::view_tests::release_checker_background_gpu_pixels` 回读证明。
#[derive(Clone, Copy)]
pub(super) enum CanvasBackground {
    /// 观看器背景：完全透明，透出屏幕空间棋盘；不写入任何纯色。
    Viewer,
    /// 文件自带的背景色：GIF 的 Logical Screen Background，或 WebP ANIM 块的 Background Color。
    /// 属于文件内容而非观看器背景。
    Solid([u8; 4]),
}

impl CanvasBackground {
    /// 恢复像素时写入的值。WebP 合成器（`webp.rs`）用同一个枚举处理 disposal，
    /// 所以这里的可见性是整个 animation 模块共享的。
    pub(super) fn pixel(self) -> [u8; 4] {
        match self {
            Self::Viewer => [0; 4],
            Self::Solid(color) => color,
        }
    }
}

pub(super) struct Composer {
    pub(super) pixels: Pixels,
    width: u32,
    height: u32,
    background: CanvasBackground,
    previous: Option<([u32; 4], u8, Option<Pixels>)>,
}
impl Composer {
    pub(super) fn new(
        pool: &CpuMemory,
        width: u32,
        height: u32,
        background: CanvasBackground,
    ) -> Result<Self> {
        let (_, len, _) = crate::image::checked_layout(width, height, Default::default())?;
        Ok(Self {
            pixels: Pixels::new(pool, len)?,
            width,
            height,
            background,
            previous: None,
        })
    }
    pub(super) fn reset(&mut self) {
        self.previous = None;
        self.pixels.data.fill(0);
    }
    pub(super) fn apply(
        &mut self,
        patch: &Patch,
        pool: &CpuMemory,
        current: &impl Fn() -> bool,
    ) -> Result<()> {
        let [x, y, w, h] = patch.rect;
        ensure!(
            w > 0
                && h > 0
                && x.checked_add(w).is_some_and(|n| n <= self.width)
                && y.checked_add(h).is_some_and(|n| n <= self.height)
                && u64::from(w) * u64::from(h) * 4 == patch.pixels.data.len() as u64
                && patch.disposal <= 3,
            "局部帧布局非法"
        );
        if let Some((rect, disposal, saved)) = self.previous.take() {
            // 恢复色只取一次：Viewer 是 alpha 0（棋盘由 GPU 画），Solid 是文件自带的背景色。
            let restore = self.background.pixel();
            for row in 0..rect[3] {
                check_decode_current(current)?;
                let at = (((rect[1] + row) * self.width + rect[0]) * 4) as usize;
                let target = &mut self.pixels.data[at..at + (rect[2] * 4) as usize];
                match disposal {
                    2 => {
                        for pixel in target.as_chunks_mut::<4>().0 {
                            pixel.copy_from_slice(&restore);
                        }
                    }
                    3 => {
                        let saved = saved
                            .as_ref()
                            .ok_or_else(|| anyhow::anyhow!("缺少 Restore Previous 区域"))?;
                        let start = (row * rect[2] * 4) as usize;
                        target.copy_from_slice(&saved.data[start..start + target.len()]);
                    }
                    _ => {}
                }
            }
        } // 先释放上一份恢复区，再申请当前恢复区，避免两个恢复 Vec 同时存活。
        let mut saved = if patch.disposal == 3 {
            Some(Pixels::new(pool, patch.pixels.data.len())?)
        } else {
            None
        };
        for row in 0..h {
            check_decode_current(current)?;
            let src = (row * w * 4) as usize;
            let dst = (((y + row) * self.width + x) * 4) as usize;
            let target = &mut self.pixels.data[dst..dst + (w * 4) as usize];
            if let Some(saved) = &mut saved {
                saved.data[src..src + target.len()].copy_from_slice(target);
            }
            for (from, to) in patch.pixels.data[src..src + target.len()]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(target.as_chunks_mut::<4>().0)
            {
                ensure!([0, 255].contains(&from[3]), "GIF Alpha 非二值");
                if from[3] != 0 {
                    to.copy_from_slice(from);
                }
            }
        }
        self.previous = Some((patch.rect, patch.disposal, saved));
        Ok(())
    }
}
