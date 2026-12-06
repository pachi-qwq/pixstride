//! 屏幕空间棋盘背景的常量与 CPU 参考公式。
//!
//! 正式绘制只有一条路径：`shaders/test_pattern.hlsl` 的 `PSChecker`。它把每个屏幕像素中心减去视图偏移，
//! 再按格宽取模，因此格子尺寸恒为 `CHECKER_CELL_SCREEN_PX` 屏幕像素、不随缩放变化，而相位仍跟着平移走：
//! 平移时格子跟着图一起动，缩放时格子大小不变。本模块给出与该 shader 同公式、同量化的 CPU 参考，供 GPU
//! 回读探针与 GIF 透明区断言复用，避免测试各自再抄一份公式形成第二真相源；格宽常量与 `cbuffer` 布局由
//! 双向断言（`hlsl_constants_match_rust`）钉住。
//!
//! 代价是棋盘作为“缩放视觉反馈”的作用减弱（平移反馈完整保留）：图片本身缩放已经是更强的信号，
//! 格子跟着放大反而会在高倍率下糊成大片同色。

/// 棋盘格宽，单位是屏幕物理像素，与视图倍率无关。必须与 `shaders/test_pattern.hlsl` 的
/// `CHECKER_CELL_SCREEN_PX` 一致。
pub(crate) const CHECKER_CELL_SCREEN_PX: u32 = 32;
const _: () = assert!(CHECKER_CELL_SCREEN_PX == 32);

/// 暗格灰阶 `#262626`，写成写入 UNORM 之前的 0-1 f32。
pub(crate) const CHECKER_DARK_LEVEL: f32 = 0x26 as f32 / 255.0;
/// 亮格灰阶 `#2e2e2e`。两档都取深灰，不用亮灰，避免抢走图片本身的对比度。
///
/// 生产绘制只在 shader 里用到暗格（兜底清屏色）与 HLSL 侧的亮格常量；这里的 Rust 值专供测试参考公式，
/// 因此非测试构建允许它未被引用。
#[cfg(test)]
pub(crate) const CHECKER_LIGHT_LEVEL: f32 = 0x2e as f32 / 255.0;
/// 兜底清屏色：背景 quad 因任何原因缺席（几何非法）时画面仍是棋盘暗格那一档灰。
pub(crate) const CHECKER_CLEAR: [f32; 4] = [
    CHECKER_DARK_LEVEL,
    CHECKER_DARK_LEVEL,
    CHECKER_DARK_LEVEL,
    1.0,
];

/// `CheckerAffine::new` 允许的最大视口中心相位坐标：只为了这个量在 f64 与 f32 里都能精确分辨，
/// 超出即认为相位不可信，返回 `None` 交给兜底清屏色。
const ANCHOR_ALIGN_LIMIT: f64 = 1e14;

/// 与 HLSL `cbuffer CheckerView` 同布局的相位偏移：`float2 checker_offset` 加 8 字节补齐，共 16 字节。
///
/// 格子尺寸既然是屏幕空间常量，视图仿射就只剩下平移，不再需要逆缩放，因此每轴只存一个偏移分量。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CheckerAffine {
    /// `(x, y, 补齐, 补齐)`：对齐到锚点之后的视图偏移，单位屏幕像素。
    values: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<CheckerAffine>() == 16);

impl CheckerAffine {
    /// 由视图偏移与客户区尺寸构造；零客户区、非有限值或超出可精确对齐范围返回 `None`。
    ///
    /// 视图倍率不是入参：缩放不进棋盘公式。倍率的合法性由上游 `ViewTransform::new` 保证。
    pub(crate) fn new(offset: (f64, f64), client: (u32, u32)) -> Option<Self> {
        if client.0 == 0 || client.1 == 0 || !offset.0.is_finite() || !offset.1.is_finite() {
            return None;
        }
        let period = f64::from(CHECKER_CELL_SCREEN_PX) * 2.0;
        // 锚点取视口中心的相位坐标，再向下对齐到 2×格宽。棋盘的奇偶周期恰是 2×格宽，减去整周期不改变
        // 任何格的相位，却把 shader 的输入压回 0 附近：Pan 到 1e9 像素时，绝对相位坐标已经超出 f32 能
        // 分辨 1/32 的范围，锚点相对值仍然精确。
        let center = (
            f64::from(client.0) * 0.5 - offset.0,
            f64::from(client.1) * 0.5 - offset.1,
        );
        if center.0.abs() > ANCHOR_ALIGN_LIMIT || center.1.abs() > ANCHOR_ALIGN_LIMIT {
            return None;
        }
        let anchor = (
            (center.0 / period).floor() * period,
            (center.1 / period).floor() * period,
        );
        // shader 算的是 `sx - offset`；把偏移换成 `offset + anchor` 等价于整体减去 anchor，
        // 而 anchor 是 2×格宽的整数倍，奇偶不变。
        let values = [
            (offset.0 + anchor.0) as f32,
            (offset.1 + anchor.1) as f32,
            0.0f32,
            0.0f32,
        ];
        values
            .iter()
            .all(|value| value.is_finite())
            .then_some(Self { values })
    }

    /// 屏幕像素中心（客户区物理像素，中心为 `x + 0.5`）映射到锚点相对相位坐标。
    ///
    /// 这里刻意写成一次普通 `f32` 减法：HLSL 侧以 `/Ges`（IEEE 严格模式）编译，同一坐标同样只是一次
    /// 减法，两边逐位一致；换成先加负偏移或引入乘法都会在格边界上差出一个 ULP。
    #[cfg(test)]
    pub(crate) fn phase_at(&self, px: f32, py: f32) -> (f32, f32) {
        let [offset_x, offset_y, _, _] = self.values;
        (px - offset_x, py - offset_y)
    }

    /// 该屏幕像素是否落在亮格上。
    #[cfg(test)]
    pub(crate) fn is_light_at(&self, px: f32, py: f32) -> bool {
        let (phase_x, phase_y) = self.phase_at(px, py);
        light_from_phase(phase_x, phase_y)
    }

    /// 该屏幕像素回读后的 8-bit 灰阶值。背景不透明且自身不参与混合，所以回读就是这个数。
    #[cfg(test)]
    pub(crate) fn byte_at(&self, px: f32, py: f32) -> u8 {
        if self.is_light_at(px, py) {
            CHECKER_LIGHT_BYTE
        } else {
            CHECKER_DARK_BYTE
        }
    }
}

/// 相位坐标（f32，shader 实际使用的精度）落在亮格上为 `true`。
///
/// 顺序与 HLSL 表达式一致：先除以格宽、再 `floor`（负坐标按向下取整，`-1` 属于第 `-1` 格），
/// 两轴格号相加后取模 2。格宽是 2 的幂，除法与取模都不引入额外舍入。
#[cfg(test)]
fn light_from_phase(phase_x: f32, phase_y: f32) -> bool {
    let cell = CHECKER_CELL_SCREEN_PX as f32;
    ((phase_x / cell).floor() + (phase_y / cell).floor()) % 2.0 != 0.0
}

/// f64 版的同一公式，只在测试里做交叉校验；生产绘制没有第二条路径。
#[cfg(test)]
pub(crate) fn is_light_at_phase(phase_x: f64, phase_y: f64) -> bool {
    let cell = f64::from(CHECKER_CELL_SCREEN_PX);
    ((phase_x / cell).floor() + (phase_y / cell).floor()) % 2.0 != 0.0
}

/// 两档灰回读后的 8-bit 值：CPU 参考与断言共用同一份量化结果，`hlsl_constants_match_rust`
/// 负责证明它们确实是对应 f32 常量落到 UNORM 的结果。
#[cfg(test)]
pub(crate) const CHECKER_DARK_BYTE: u8 = 0x26;
#[cfg(test)]
pub(crate) const CHECKER_LIGHT_BYTE: u8 = 0x2e;

#[cfg(test)]
mod tests {
    use super::*;

    /// 常量与 `cbuffer` 布局必须与 shader 同源，否则 GPU 与 CPU 参考会各画各的棋盘。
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
            declared("CHECKER_CELL_SCREEN_PX"),
            Some(CHECKER_CELL_SCREEN_PX as f32)
        );
        assert_eq!(declared("CHECKER_DARK_LEVEL"), Some(CHECKER_DARK_LEVEL));
        assert_eq!(declared("CHECKER_LIGHT_LEVEL"), Some(CHECKER_LIGHT_LEVEL));
        // 旧名必须彻底消失：任何一侧漏改都会让 Rust 与 HLSL 的格宽各说各话。
        assert!(!source.contains("CHECKER_CELL_IMAGE_PX"));
        assert!(source.contains("cbuffer CheckerView : register(b1)"));
        assert_eq!(
            checker_cbuffer_bytes(source),
            Some(std::mem::size_of::<CheckerAffine>()),
            "`CheckerAffine` 与 `cbuffer CheckerView` 的布局不再同尺寸",
        );
        assert!(source.contains("float4 PSChecker(CheckerInput input) : SV_Target"));
        // 缩放不得进入棋盘公式：shader 里出现视图倍率或除法外的逆缩放即为回退。
        let body = checker_body(source).expect("缺少 PSChecker 函数体");
        assert!(
            !body.contains("inverse") && !body.contains("scale"),
            "PSChecker 仍然引用缩放",
        );
        // 两档灰必须落到不同的 8-bit 值，否则棋盘不可见，逐像素断言也无从区分相位。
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

    /// 防"陈旧构建脚本"守卫。cargo 一旦把 build-script 二进制判为新鲜而跳过它（跨 worktree
    /// 共用 target 时实际发生过），OUT_DIR 里的 .cso 就停留在旧 shader，于是 GPU 回读按旧语义
    /// 报红，而源码级断言与 `cargo build` 全都绿 —— 工具说没事，真相是旧的。
    ///
    /// `include_str!` 由 rustc 现读源文件，摘要文件只会在 build.rs 真的跑过时更新：两者不一致
    /// 即说明 build.rs 被跳过，本测试直接失败。`fnv1a64` 必须与 `build.rs` 里的副本完全一致。
    #[test]
    fn shader_source_is_the_one_that_was_compiled() {
        let source = include_str!("../shaders/test_pattern.hlsl");
        let built = include_str!(concat!(env!("OUT_DIR"), "/shader_source_digest.txt"));
        assert_eq!(
            format!("{:016x}", fnv1a64(source.as_bytes())),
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

    /// 解析 `cbuffer CheckerView` 的成员并算出它的打包字节数；布局不认识即返回 `None`。
    fn checker_cbuffer_bytes(source: &str) -> Option<usize> {
        let block = source
            .split("cbuffer CheckerView : register(b1)")
            .nth(1)?
            .split('{')
            .nth(1)?
            .split('}')
            .next()?;
        let mut total = 0usize;
        for line in block.lines() {
            let declaration = line.split("//").next()?.trim();
            if declaration.is_empty() {
                continue;
            }
            let mut parts = declaration.split_whitespace();
            let size = match (parts.next(), parts.next()) {
                (Some("float2"), Some("checker_offset;")) => 8,
                (Some("float2"), Some("checker_reserved;")) => 8,
                _ => return None,
            };
            total += size;
        }
        Some(total)
    }

    /// 取出 `float4 PSChecker(...)` 的函数体文本，用于对正式绘制路径做源码级约束。
    fn checker_body(source: &str) -> Option<&str> {
        source
            .split("float4 PSChecker(CheckerInput input) : SV_Target")
            .nth(1)?
            .split('}')
            .next()
    }

    /// 视图偏移为 0 时公式就是逐格整数奇偶：这是 GIF 画布 alpha 0 与 GPU 背景同源的前提。
    #[test]
    fn zero_offset_matches_integer_grid_parity() {
        let affine = CheckerAffine::new((0.0, 0.0), (128, 96)).unwrap();
        for y in 0..96u32 {
            for x in 0..128u32 {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                assert_eq!(
                    affine.is_light_at(px, py),
                    is_light_at_phase(f64::from(x) + 0.5, f64::from(y) + 0.5),
                    "pixel=({x},{y})"
                );
            }
        }
    }

    /// 格宽恒为 `CHECKER_CELL_SCREEN_PX` 屏幕像素：横移或纵移 2×格宽同色、移 1×格宽翻色，
    /// 与视图偏移取何值无关。偏移不同代表同一屏幕位置处在不同缩放/平移的视图里，因此这条
    /// 就是“任意缩放格宽恒定”的单元级判据；GPU 侧的同一判据在
    /// `renderer::d3d11::view_tests::release_checker_background_gpu_pixels` 用游宽实测。
    #[test]
    fn cell_width_is_constant_in_screen_pixels() {
        let cell = CHECKER_CELL_SCREEN_PX as f32;
        for offset in [
            (0.0, 0.0),
            (99.0, 59.0),
            (98.5, 58.5),
            (0.25, -0.75),
            (-1234.5, 77.25),
        ] {
            let affine = CheckerAffine::new(offset, (100, 64)).unwrap();
            for y in 0..64u32 {
                for x in 0..100u32 {
                    let px = x as f32 + 0.5;
                    let py = y as f32 + 0.5;
                    let here = affine.is_light_at(px, py);
                    assert_eq!(
                        affine.is_light_at(px + 2.0 * cell, py),
                        here,
                        "offset={offset:?} pixel=({x},{y}) 横移 2×格宽后不同色"
                    );
                    assert_ne!(
                        affine.is_light_at(px + cell, py),
                        here,
                        "offset={offset:?} pixel=({x},{y}) 横移 1×格宽没有翻色"
                    );
                    assert_eq!(
                        affine.is_light_at(px, py + 2.0 * cell),
                        here,
                        "offset={offset:?} pixel=({x},{y}) 纵移 2×格宽后不同色"
                    );
                    assert_ne!(
                        affine.is_light_at(px, py + cell),
                        here,
                        "offset={offset:?} pixel=({x},{y}) 纵移 1×格宽没有翻色"
                    );
                }
            }
        }
    }

    /// 负相位坐标的 floor 语义：`-1` 与 `0` 不同格，`-32` 与 `-33` 也不同格。
    #[test]
    fn negative_phase_coordinates_keep_floor_semantics() {
        assert!(!is_light_at_phase(0.5, 0.5));
        assert!(is_light_at_phase(-0.5, 0.5));
        assert!(is_light_at_phase(0.5, -0.5));
        assert!(!is_light_at_phase(-0.5, -0.5));
        assert!(is_light_at_phase(-32.0, 0.5));
        assert!(!is_light_at_phase(-33.0, 0.5));
        assert_eq!(
            is_light_at_phase(-1e6, 3.5e6),
            is_light_at_phase(-1e6 + 64.0, 3.5e6 + 64.0)
        );
        // 同一件事也必须从 GPU 走的那条 f32 路径成立：偏移为正、屏幕点落在负相位区。
        let affine = CheckerAffine::new((40.0, 40.0), (32, 32)).unwrap();
        for y in 0..32u32 {
            for x in 0..32u32 {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                assert_eq!(
                    affine.is_light_at(px, py),
                    is_light_at_phase(f64::from(px) - 40.0, f64::from(py) - 40.0),
                    "负相位 pixel=({x},{y})"
                );
            }
        }
    }

    /// 锚点只压缩数值范围，不改变任何像素相对绝对相位坐标的格相位。
    #[test]
    fn anchor_keeps_absolute_phase_under_any_view() {
        for (offset, client) in [
            ((0.0, 0.0), (97, 61)),
            ((-13.0, 7.0), (97, 61)),
            ((4096.0, -900.0), (640, 360)),
            ((1e9, -1e9 + 0.125), (480, 320)),
            ((1e9 + 0.5, 1e9), (480, 320)),
            ((13.25, 8.75), (31, 23)),
            ((0.25, -0.75), (64, 48)),
        ] {
            let affine = CheckerAffine::new(offset, client).unwrap();
            let mut flips = 0usize;
            for y in 0..client.1 {
                for x in 0..client.0 {
                    let px = x as f32 + 0.5;
                    let py = y as f32 + 0.5;
                    assert_eq!(
                        affine.is_light_at(px, py),
                        is_light_at_phase(f64::from(px) - offset.0, f64::from(py) - offset.1,),
                        "offset={offset:?} pixel=({x},{y})"
                    );
                    flips += usize::from(affine.is_light_at(px, py));
                }
            }
            // 两档灰都要出现，否则这个视图没验证到相位。
            assert!(
                flips > 0 && flips < (client.0 * client.1) as usize,
                "单一色相视图"
            );
        }
    }

    /// 平移恰好一格（32 屏幕像素）时，同一屏幕点的格相位必定翻转；这正是“棋盘跟着图走”的可测部分。
    #[test]
    fn one_cell_pan_flips_every_pixel() {
        let client = (64, 48);
        let base = CheckerAffine::new((0.0, 0.0), client).unwrap();
        let shifted = CheckerAffine::new((f64::from(CHECKER_CELL_SCREEN_PX), 0.0), client).unwrap();
        for y in 0..client.1 {
            for x in 0..client.0 {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                assert_ne!(base.is_light_at(px, py), shifted.is_light_at(px, py));
            }
        }
    }

    /// 极限平移仍然给出可用的对齐偏移，并且两档灰都还在（格宽与 pan 幅度无关，不会退化成单色）。
    #[test]
    fn extreme_offset_still_yields_an_affine() {
        assert!(CheckerAffine::new((-1e6, 7e5), (400, 300)).is_some());
        assert!(CheckerAffine::new((0.0, 0.0), (400, 300)).is_some());
        for offset in [(1e13, -1e13), (9.99e13, 0.0)] {
            let affine = CheckerAffine::new(offset, (400, 300)).unwrap();
            let mut lit = 0usize;
            for y in 0..300u32 {
                for x in 0..400u32 {
                    lit += usize::from(
                        affine.byte_at(x as f32 + 0.5, y as f32 + 0.5) == CHECKER_LIGHT_BYTE,
                    );
                }
            }
            assert!(
                lit > 0 && lit < 400 * 300,
                "offset={offset:?} 退化成一档灰: {lit}",
            );
        }
    }

    #[test]
    fn invalid_or_unalignable_geometry_returns_none() {
        // 视图倍率的非法值不再由这里把关：`ViewTransform::new` 已经在更上游挡住非有限与非正倍率。
        for (offset, client) in [
            ((f64::INFINITY, 0.0), (10, 10)),
            ((f64::NEG_INFINITY, 0.0), (10, 10)),
            ((f64::NAN, 0.0), (10, 10)),
            ((0.0, f64::NAN), (10, 10)),
            ((0.0, 0.0), (0, 10)),
            ((0.0, 0.0), (10, 0)),
            // 锚点超出可精确对齐的范围：不猜相位，交给兜底清屏色。
            ((1e15, 0.0), (10, 10)),
            ((0.0, -1e15), (10, 10)),
        ] {
            assert_eq!(
                CheckerAffine::new(offset, client),
                None,
                "offset={offset:?} client={client:?}",
            );
        }
    }
}
