//! 屏幕空间棋盘背景的常量、屏幕自适应格宽与 CPU 参考公式。
//!
//! 正式绘制只有一条路径：`shaders/test_pattern.hlsl` 的 `PSChecker`。它只看 `SV_Position`
//! 与按当前显示器分辨率/DPI 选定的标量格宽 `checker_cell_px`，原点钉在客户区左上角：
//! 平移不改相位、图片缩放不改格宽。棋盘只回答"这块像素是透明的"——跟着视图跑的格子会和图片本身
//! 争夺注意力；在 1080p/1440p/4K/5K 等不同分辨率与缩放下通过 [`cell_px_for_screen`] 保持
//! 舒适的视觉疏密，既不密集刺眼也不宽松抢戏。本模块给出与该 shader 同公式、同量化的 CPU 参考，
//! 供 GPU 回读探针与 GIF 透明区断言共用。

/// 基准棋盘格宽（1080p @ 100% DPI 下的屏幕物理像素），也是无显示器信息时的回退值。
/// 必须与 `shaders/test_pattern.hlsl` 的 `CHECKER_DEFAULT_CELL_PX` 一致。
pub(crate) const CHECKER_CELL_SCREEN_PX: u32 = 32;
const _: () = assert!(CHECKER_CELL_SCREEN_PX == 32);

/// 自适应棋盘格宽的上下限（屏幕物理像素），确保低分辨率不过碎、超高分辨率不过宽。
pub(crate) const CHECKER_MIN_CELL_PX: u32 = 24;
pub(crate) const CHECKER_MAX_CELL_PX: u32 = 96;

/// 按当前所在显示器的物理分辨率与窗口 DPI 计算屏幕空间棋盘格宽（物理像素，4 的倍数）。
///
/// 兼顾分辨率与系统缩放：以 1080p @ 96 DPI → 32 px 为基准，取按 DPI 折算与按显示器短边折算
/// 的中点并圆整到 4 px 步进，使 1080p@100% 得 32 px、1440p@125% 得 44 px、4K@150% 得 56 px、
/// 4K@175% 得 60 px、4K@200% 得 64 px，所有常见屏幕下都保持舒展克制的视觉密度。
pub(crate) fn cell_px_for_screen(monitor_width: u32, monitor_height: u32, dpi: u32) -> u32 {
    let dpi_px = (CHECKER_CELL_SCREEN_PX * dpi.max(96) + 48) / 96;
    let short_edge = monitor_width.min(monitor_height);
    let target = if short_edge > 0 {
        let res_px = (short_edge.saturating_mul(CHECKER_CELL_SCREEN_PX) + 540) / 1080;
        (dpi_px + res_px).div_ceil(2)
    } else {
        dpi_px
    };
    let quantized = ((target + 2) / 4) * 4;
    quantized.clamp(CHECKER_MIN_CELL_PX, CHECKER_MAX_CELL_PX)
}

/// 暗格灰阶 `#262626`，写成写入 UNORM 之前的 0-1 f32。
pub(crate) const CHECKER_DARK_LEVEL: f32 = 0x26 as f32 / 255.0;
/// 亮格灰阶 `#2e2e2e`。两档都取深灰，不用亮灰，避免抢走图片本身的对比度。
///
/// 生产绘制只在 shader 里用到暗格（清屏色）与 HLSL 侧的亮格常量；这里的 Rust 值专供测试参考公式，
/// 因此非测试构建允许它未被引用。
#[cfg(test)]
pub(crate) const CHECKER_LIGHT_LEVEL: f32 = 0x2e as f32 / 255.0;
/// 清屏色取暗格那一档灰：背景 quad 之前先有一次 Clear，任何一帧都不会露出未定义内容。
pub(crate) const CHECKER_CLEAR: [f32; 4] = [
    CHECKER_DARK_LEVEL,
    CHECKER_DARK_LEVEL,
    CHECKER_DARK_LEVEL,
    1.0,
];

/// 两档灰回读后的 8-bit 值：CPU 参考与断言共用同一份量化结果，`hlsl_constants_match_rust`
/// 负责证明它们确实是对应 f32 常量落到 UNORM 的结果。
#[cfg(test)]
pub(crate) const CHECKER_DARK_BYTE: u8 = 0x26;
#[cfg(test)]
pub(crate) const CHECKER_LIGHT_BYTE: u8 = 0x2e;

/// 屏幕像素中心（客户区物理像素，中心为 `x + 0.5`）在给定格宽下是否落在亮格上。
///
/// 表达式顺序与 HLSL 完全一致：先除以格宽、再 `floor`、两轴格号相加后取模 2。
#[cfg(test)]
pub(crate) fn is_light_at_cell(px: f32, py: f32, cell_px: u32) -> bool {
    let cell = cell_px.max(1) as f32;
    ((px / cell).floor() + (py / cell).floor()) % 2.0 != 0.0
}

/// 基准格宽（32 px）下的亮格判定。
#[cfg(test)]
pub(crate) fn is_light_at(px: f32, py: f32) -> bool {
    is_light_at_cell(px, py, CHECKER_CELL_SCREEN_PX)
}

/// 给定格宽下该屏幕像素回读后的 8-bit 灰阶值。
#[cfg(test)]
pub(crate) fn byte_at_cell(px: f32, py: f32, cell_px: u32) -> u8 {
    if is_light_at_cell(px, py, cell_px) {
        CHECKER_LIGHT_BYTE
    } else {
        CHECKER_DARK_BYTE
    }
}

/// 基准格宽（32 px）下该屏幕像素回读后的 8-bit 灰阶值。
#[cfg(test)]
pub(crate) fn byte_at(px: f32, py: f32) -> u8 {
    byte_at_cell(px, py, CHECKER_CELL_SCREEN_PX)
}

/// f64 版的同一公式，只在测试里做交叉校验；生产绘制没有第二条路径。
#[cfg(test)]
fn is_light_at_f64(px: f64, py: f64) -> bool {
    let cell = f64::from(CHECKER_CELL_SCREEN_PX);
    ((px / cell).floor() + (py / cell).floor()) % 2.0 != 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 常量与 shader 必须同源，否则 GPU 与 CPU 参考会各画各的棋盘。
    ///
    /// 后半段是"视图不得进棋盘"的源码级棘轮：`PSChecker` 只允许读 `SV_Position`。任何一侧把视图量
    /// 加回来（偏移、倍率、仿射、常量缓冲），这条测试立刻红。
    #[test]
    fn hlsl_constants_match_rust() {
        let source = include_str!("../shaders/test_pattern.hlsl");
        let declared = |name: &str| {
            source
                .split(&format!("#define {name}"))
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|head| head.parse::<f32>().ok())
        };
        assert_eq!(
            declared("CHECKER_DEFAULT_CELL_PX"),
            Some(CHECKER_CELL_SCREEN_PX as f32)
        );
        assert_eq!(declared("CHECKER_DARK_LEVEL"), Some(CHECKER_DARK_LEVEL));
        assert_eq!(declared("CHECKER_LIGHT_LEVEL"), Some(CHECKER_LIGHT_LEVEL));
        // 旧名必须彻底消失：任何一侧漏改都会让 Rust 与 HLSL 的格宽各说各话。
        assert!(!source.contains("CHECKER_CELL_IMAGE_PX"));

        let body = checker_body(source).expect("缺少 PSChecker 函数体");
        // 两个轴都必须直接取屏幕坐标本身：出现减号就意味着又引入了某种偏移。
        assert!(
            body.contains("floor(input.position.x / cell)")
                && body.contains("floor(input.position.y / cell)"),
            "PSChecker 不再直接对屏幕坐标取格：{body}",
        );
        for forbidden in ["offset", "scale", "inverse", "mul(", "-"] {
            assert!(
                !body.contains(forbidden),
                "PSChecker 函数体仍含视图量 `{forbidden}`",
            );
        }

        // 棋盘段落只允许标量格宽缓冲 `CheckerParams`，严禁复活视图偏移/仿射绑定。
        let section = source
            .split("// ---- 透明棋盘背景 ----")
            .nth(1)
            .expect("缺少透明棋盘背景一节");
        assert!(section.contains("cbuffer CheckerParams : register(b0)"));
        for forbidden in [
            "checker_offset",
            "checker_reserved",
            "CheckerView",
            "register(b1)",
        ] {
            assert!(
                !section.contains(forbidden),
                "棋盘一节仍含已删除的视图绑定 `{forbidden}`",
            );
        }
        assert!(source.contains("float4 PSChecker(CheckerInput input) : SV_Target"));

        // 两档灰必须落到不同的 8-bit 值，否则棋盘不可见，逐像素断言也无从区分格色。
        assert_eq!(
            (
                (f64::from(CHECKER_DARK_LEVEL) * 255.0).round() as u8,
                (f64::from(CHECKER_LIGHT_LEVEL) * 255.0).round() as u8
            ),
            (CHECKER_DARK_BYTE, CHECKER_LIGHT_BYTE)
        );
        assert_eq!(CHECKER_CLEAR[0], CHECKER_DARK_LEVEL);
        assert_eq!(CHECKER_CLEAR[3], 1.0);
    }

    /// 渲染层不会按视图几何调整棋盘，因此不存在相位状态、常量缓冲或几何兜底。
    ///
    /// 这是"净删"的守卫，不是风格检查——`CheckerAffine` 一旦被重新引入，说明棋盘又跟回了视图。
    #[test]
    fn renderer_holds_no_view_state_for_the_checker() {
        let source = include_str!("renderer/d3d11.rs");
        for forbidden in [
            "CheckerAffine",
            "background_constants",
            "background_cb",
            "checker_desc",
        ] {
            assert!(
                !source.contains(forbidden),
                "渲染层重新出现了棋盘视图状态 `{forbidden}`",
            );
        }
        // 出现以相位可用性为条件的分支就意味着几何兜底路径复活。
        assert!(
            !source.contains("if let Some(affine)"),
            "棋盘背景又变成有条件绘制",
        );
        assert!(
            source.contains("checker::CHECKER_CLEAR"),
            "清屏色不再取自棋盘暗格",
        );
    }

    /// 防"陈旧构建脚本"守卫。cargo 一旦把 build-script 二进制判为新鲜而跳过它（跨 worktree
    /// 共用 target 时实际发生过），OUT_DIR 里的 .cso 就停留在旧 shader，于是 GPU 回读按旧语义
    /// 报红，而源码级断言与 `cargo build` 全都绿 —— 工具说没事，真相是旧的。
    ///
    /// 两道比对：二进制里的源（`include_str!`）必须等于磁盘现读，磁盘现读的摘要必须等于 build.rs
    /// 写出的值。第一道抓"crate 没重编"，第二道抓"build.rs 没重跑"；缺任何一道都会留下一种
    /// 两边一致但全是旧的的状态。`fnv1a64` 必须与 `build.rs` 里的副本完全一致。
    #[test]
    fn shader_source_is_the_one_that_was_compiled() {
        let source = include_str!("../shaders/test_pattern.hlsl");
        // 先跟磁盘现读比对。cargo 只按 mtime 判新鲜：文件被按原时间戳恢复（拷贝、回滚、
        // `Copy-Item` + `Move-Item` 在 Windows 上就会保留原时间戳）时既不重跑 build.rs 也不重编
        // crate，于是 `include_str!` 与 OUT_DIR 摘要一起停在旧内容——两边"自洽地陈旧"，只比对
        // 这两者完全看不出来。实测踩过一次：负例改动被按原时间戳还原后，GPU 仍按旧 shader 画，
        // 摘要断言照样绿。运行时现读把这种状态变成红。
        let on_disk = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/shaders/test_pattern.hlsl"
        ))
        .expect("无法现读 shader 源文件");
        assert_eq!(
            source,
            on_disk.as_str(),
            "测试二进制里的 shader 源与磁盘上的不是同一份：构建被跳过了"
        );
        let built = include_str!(concat!(env!("OUT_DIR"), "/shader_source_digest.txt"));
        assert_eq!(
            format!("{:016x}", fnv1a64(on_disk.as_bytes())),
            built,
            "build.rs 未随 shader 源重新运行，OUT_DIR 里的 .cso 可能是旧的"
        );
    }

    /// 与 `build.rs::fnv1a64` 逐字节一致的 FNV-1a 64 位散列。两份副本任何改动都必须同步，
    /// 否则本守卫会在无关改动上误报（这是有意选择的失败方向：宁可误红，不可漏放旧 shader）。
    fn fnv1a64(bytes: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    /// 取出 `float4 PSChecker(...)` 的函数体文本，用于对正式绘制路径做源码级约束。
    /// （原先还要核对 `cbuffer CheckerView` 的打包字节数，棋盘不再持有常量缓冲，那段核对随之删除。）
    fn checker_body(source: &str) -> Option<&str> {
        source
            .split("float4 PSChecker(CheckerInput input) : SV_Target")
            .nth(1)?
            .split('}')
            .next()
    }

    /// 格色的最终真相是整数网格奇偶：像素中心 `x + 0.5` 除以 32 取 floor 恒等于 `x / 32` 的整数商，
    /// 所以这条不依赖浮点的独立判据必须与 f32 路径逐点相同。这是 GIF 画布 alpha 0 与 GPU 背景同源的前提。
    #[test]
    fn pixel_parity_is_an_integer_grid() {
        for (client, origin) in [
            ((128, 96), (0, 0)),
            ((101, 67), (0, 0)),
            ((64, 48), (37, 19)),
        ] {
            let (left, top) = origin;
            for y in 0..client.1 {
                for x in 0..client.0 {
                    let px = (x + left) as f32 + 0.5;
                    let py = (y + top) as f32 + 0.5;
                    let cell = CHECKER_CELL_SCREEN_PX as i64;
                    let expected =
                        (((x + left) as i64 / cell) + ((y + top) as i64 / cell)) % 2 != 0;
                    assert_eq!(
                        is_light_at(px, py),
                        expected,
                        "pixel=({}, {})",
                        x + left,
                        y + top
                    );
                    assert_eq!(
                        is_light_at(px, py),
                        is_light_at_f64(f64::from(px), f64::from(py)),
                        "f32 与 f64 路径分歧 pixel=({x},{y})",
                    );
                }
            }
        }
    }

    /// 格宽恒为 `CHECKER_CELL_SCREEN_PX` 屏幕像素：横移或纵移 2×格宽同色、移 1×格宽翻色。
    /// GPU 侧的同一判据在 `renderer::d3d11::view_tests::release_checker_background_gpu_pixels`
    /// 用游宽实测，且那里还额外要求三档缩放互不相同的视图下整幅回读逐字节相同。
    #[test]
    fn cell_width_is_constant_in_screen_pixels() {
        let cell = CHECKER_CELL_SCREEN_PX as f32;
        for y in 0..64u32 {
            for x in 0..100u32 {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                let here = is_light_at(px, py);
                assert_eq!(
                    is_light_at(px + 2.0 * cell, py),
                    here,
                    "pixel=({x},{y}) 横移 2×格宽后不同色"
                );
                assert_ne!(
                    is_light_at(px + cell, py),
                    here,
                    "pixel=({x},{y}) 横移 1×格宽没有翻色"
                );
                assert_eq!(
                    is_light_at(px, py + 2.0 * cell),
                    here,
                    "pixel=({x},{y}) 纵移 2×格宽后同色"
                );
                assert_ne!(
                    is_light_at(px, py + cell),
                    here,
                    "pixel=({x},{y}) 纵移 1×格宽没有翻色"
                );
            }
        }
        // 公式没有视图入参，因此"同一屏幕点在任何视图里同色"在这层是恒成立的：它只能由 GPU 回读
        // 证明（平移/缩放快照后逐字节相同），这里不为它写必然通过的测试。
    }

    /// 负坐标的 floor 语义：`-1` 与 `0` 不同格，`-32` 与 `-33` 也不同格。
    ///
    /// `SV_Position` 恒为非负，所以 GPU 路径走不到这一支；保留它是为了让公式本身完备——shader 用的
    /// 就是 `floor`，参考实现若在负值上换了截断，就等于有了两套公式。
    #[test]
    fn negative_coordinates_keep_floor_semantics() {
        assert!(!is_light_at_f64(0.5, 0.5));
        assert!(is_light_at_f64(-0.5, 0.5));
        assert!(is_light_at_f64(0.5, -0.5));
        assert!(!is_light_at_f64(-0.5, -0.5));
        assert!(is_light_at_f64(-32.0, 0.5));
        assert!(!is_light_at_f64(-33.0, 0.5));
        assert_eq!(
            is_light_at_f64(-1e6, 3.5e6),
            is_light_at_f64(-1e6 + 64.0, 3.5e6 + 64.0)
        );
        // f32 路径同样向下取整：截断取整会在单轴为负时把格号多加一。
        assert!(is_light_at(-0.5, 0.5));
        assert!(!is_light_at(-0.5, -0.5));
        assert!(is_light_at(-33.0, 0.5) != is_light_at(-32.0, 0.5));
    }

    /// 两档灰都必须真的出现在视口里，否则逐像素断言与"只有清屏色"无法区分，探针就成了空断言。
    #[test]
    fn both_levels_appear_in_a_probe_viewport() {
        for (width, height) in [(200, 120), (164, 100), (64, 64), (1025, 17)] {
            let mut lit = 0usize;
            for y in 0..height {
                for x in 0..width {
                    lit +=
                        usize::from(byte_at(x as f32 + 0.5, y as f32 + 0.5) == CHECKER_LIGHT_BYTE);
                }
            }
            assert!(
                lit > 0 && lit < (width * height) as usize,
                "{width}x{height} 退化成一档灰: {lit}",
            );
        }
    }

    /// 常见分辨率与 DPI 下棋盘格宽平滑递增且保持 4 px 步进与上下限约束。
    #[test]
    fn screen_cell_px_scales_smoothly_across_common_resolutions_and_dpis() {
        assert_eq!(cell_px_for_screen(1920, 1080, 96), 32);
        assert_eq!(cell_px_for_screen(1920, 1080, 120), 36);
        assert_eq!(cell_px_for_screen(2560, 1440, 96), 40);
        assert_eq!(cell_px_for_screen(2560, 1440, 120), 44);
        assert_eq!(cell_px_for_screen(3840, 2160, 96), 48);
        assert_eq!(cell_px_for_screen(3840, 2160, 144), 56);
        assert_eq!(cell_px_for_screen(3840, 2160, 168), 60);
        assert_eq!(cell_px_for_screen(3840, 2160, 192), 64);
        assert_eq!(cell_px_for_screen(5120, 2880, 192), 76);
        // 竖屏 4K 与横屏 4K 短边相同，格宽一致。
        assert_eq!(
            cell_px_for_screen(2160, 3840, 168),
            cell_px_for_screen(3840, 2160, 168)
        );
        // 极小与极大屏夹在安全区间内。
        assert_eq!(cell_px_for_screen(800, 600, 96), 24);
        assert_eq!(cell_px_for_screen(7680, 4320, 288), 96);
        // 问不到显示器尺寸时退回按 DPI 换算。
        assert_eq!(cell_px_for_screen(0, 0, 168), 56);
    }

    /// 所有自适应格宽（含非 2 的幂如 36、44、56、60）在像素中心 `x + 0.5` 上与整数网格逐点一致。
    #[test]
    fn integer_grid_parity_holds_for_all_adaptive_cell_sizes() {
        for cell in [24u32, 32, 36, 40, 44, 48, 56, 60, 64, 76, 96] {
            for y in 0..160u32 {
                for x in 0..200u32 {
                    let expected = ((x / cell) + (y / cell)) % 2 != 0;
                    assert_eq!(
                        is_light_at_cell(x as f32 + 0.5, y as f32 + 0.5, cell),
                        expected,
                        "cell={cell} pixel=({x},{y})"
                    );
                }
            }
        }
    }
}
