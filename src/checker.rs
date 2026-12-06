//! 图像空间棋盘背景的常量与 CPU 参考公式。
//!
//! 正式绘制只有一条路径：`shaders/test_pattern.hlsl` 的 `PSChecker`。它把每个屏幕像素中心经逆仿射
//! 映射回图像坐标，再按格宽取模，因此格子锚定图像空间——平移带动相位、缩放带动格宽。本模块给出与
//! 该 shader 同公式、同量化的 CPU 参考，供 GPU 回读探针与 GIF 透明区断言复用，避免测试各自再抄一份
//! 公式形成第二真相源；常量本身由双向断言（`hlsl_constants_match_rust`）钉住。

/// 棋盘格宽，单位是图像像素。必须与 `shaders/test_pattern.hlsl` 的 `CHECKER_CELL_IMAGE_PX` 一致。
pub(crate) const CHECKER_CELL_IMAGE_PX: u32 = 32;
const _: () = assert!(CHECKER_CELL_IMAGE_PX == 32);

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

/// `CheckerAffine::new` 允许的最大视口中心图像坐标：只为守住 f64 的精确整数域，
/// 超出即认为相位不可信，返回 `None` 交给兜底清屏色。
const ANCHOR_ALIGN_LIMIT: f64 = 1e14;

/// 与 HLSL `cbuffer CheckerView` 同布局的逆仿射常量：两行 `float4`，`(a, b, c, 保留)`。
///
/// `ViewTransform` 是缩放加平移的仿射，逆矩阵仍是同一形状，因此不必引入矩阵库。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CheckerAffine {
    rows: [[f32; 4]; 2],
}

const _: () = assert!(std::mem::size_of::<CheckerAffine>() == 32);

impl CheckerAffine {
    /// 由视图倍率与偏移构造；零客户区、非有限值或超出可精确对齐范围返回 `None`。
    pub(crate) fn new(scale: f64, offset: (f64, f64), client: (u32, u32)) -> Option<Self> {
        if client.0 == 0
            || client.1 == 0
            || !scale.is_finite()
            || scale <= 0.0
            || !offset.0.is_finite()
            || !offset.1.is_finite()
        {
            return None;
        }
        let inverse = 1.0 / scale;
        let period = f64::from(CHECKER_CELL_IMAGE_PX) * 2.0;
        // 锚点取视口中心对应的图像坐标，再向下对齐到 2×格宽。棋盘的奇偶周期恰是 2×格宽，
        // 减去整周期不改变任何格的相位，却把 shader 的输入压回 0 附近：Pan 到 1e9 像素时，
        // 绝对图像坐标已经超出 f32 能分辨 1/32 的范围，锚点相对值仍然精确。
        let center = (
            (f64::from(client.0) * 0.5 - offset.0) * inverse,
            (f64::from(client.1) * 0.5 - offset.1) * inverse,
        );
        if center.0.abs() > ANCHOR_ALIGN_LIMIT || center.1.abs() > ANCHOR_ALIGN_LIMIT {
            return None;
        }
        let anchor = (
            (center.0 / period).floor() * period,
            (center.1 / period).floor() * period,
        );
        // ix' = inverse*px - (offset*inverse + anchor)；y 轴同形，非等比/旋转留出 b、d 两列。
        let rows = [
            [
                inverse as f32,
                0.0f32,
                (-(offset.0 * inverse) - anchor.0) as f32,
                0.0f32,
            ],
            [
                0.0f32,
                inverse as f32,
                (-(offset.1 * inverse) - anchor.1) as f32,
                0.0f32,
            ],
        ];
        rows.iter()
            .flatten()
            .all(|value| value.is_finite())
            .then_some(Self { rows })
    }

    /// 屏幕像素中心（客户区物理像素，中心为 `x + 0.5`）映射到锚点相对图像坐标。
    ///
    /// 这里刻意写成先乘后加、逐次舍入的普通 `f32` 运算：HLSL 侧以 `/Ges`（IEEE 严格模式）编译，
    /// 不会把 mul 与 add 融合成 fma；CPU 侧若用 `mul_add` 会在格边界上差出一个 ULP。
    #[cfg(test)]
    pub(crate) fn image_at(&self, px: f32, py: f32) -> (f32, f32) {
        let [row0, row1] = self.rows;
        (
            (row0[0] * px) + (row0[1] * py) + row0[2],
            (row1[0] * px) + (row1[1] * py) + row1[2],
        )
    }

    /// 该屏幕像素是否落在亮格上。
    #[cfg(test)]
    pub(crate) fn is_light_at(&self, px: f32, py: f32) -> bool {
        let (ix, iy) = self.image_at(px, py);
        light_from_image(ix, iy)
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

/// 图像坐标（f32，shader 实际使用的精度）落在亮格上为 `true`。
///
/// 顺序与 HLSL 表达式一致：先除以格宽、再 `floor`（负坐标按向下取整，`-1` 属于第 `-1` 格），
/// 两轴格号相加后取模 2。格宽是 2 的幂，除法与取模都不引入额外舍入。
#[cfg(test)]
fn light_from_image(ix: f32, iy: f32) -> bool {
    let cell = CHECKER_CELL_IMAGE_PX as f32;
    ((ix / cell).floor() + (iy / cell).floor()) % 2.0 != 0.0
}

/// f64 版的同一公式，只在测试里做交叉校验；生产绘制没有第二条路径。
#[cfg(test)]
pub(crate) fn is_light_at_image(ix: f64, iy: f64) -> bool {
    let cell = f64::from(CHECKER_CELL_IMAGE_PX);
    ((ix / cell).floor() + (iy / cell).floor()) % 2.0 != 0.0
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

    /// 常量必须与 shader 声明同源，否则 GPU 与 CPU 参考会各画各的棋盘。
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
            declared("CHECKER_CELL_IMAGE_PX"),
            Some(CHECKER_CELL_IMAGE_PX as f32)
        );
        assert_eq!(declared("CHECKER_DARK_LEVEL"), Some(CHECKER_DARK_LEVEL));
        assert_eq!(declared("CHECKER_LIGHT_LEVEL"), Some(CHECKER_LIGHT_LEVEL));
        assert!(source.contains("cbuffer CheckerView : register(b1)"));
        assert!(source.contains("float4 PSChecker(CheckerInput input) : SV_Target"));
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

    /// 100% 且整数对齐时，图像空间公式与屏幕仿射公式必须逐格一致：这是 GIF 画布与 GPU 背景同源的前提。
    #[test]
    fn image_space_and_screen_space_formulas_agree_at_native_scale() {
        let affine = CheckerAffine::new(1.0, (0.0, 0.0), (128, 96)).unwrap();
        for y in 0..96u32 {
            for x in 0..128u32 {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                assert_eq!(
                    affine.is_light_at(px, py),
                    is_light_at_image(f64::from(x) + 0.5, f64::from(y) + 0.5),
                    "pixel=({x},{y})"
                );
            }
        }
    }

    /// 负图像坐标的 floor 语义：`-1` 与 `0` 不同格，`-32` 与 `-33` 也不同格。
    #[test]
    fn negative_image_coordinates_keep_floor_semantics() {
        assert!(!is_light_at_image(0.5, 0.5));
        assert!(is_light_at_image(-0.5, 0.5));
        assert!(is_light_at_image(0.5, -0.5));
        assert!(!is_light_at_image(-0.5, -0.5));
        assert!(is_light_at_image(-32.0, 0.5));
        assert!(!is_light_at_image(-33.0, 0.5));
        assert_eq!(
            is_light_at_image(-1e6, 3.5e6),
            is_light_at_image(-1e6 + 64.0, 3.5e6 + 64.0)
        );
    }

    /// 锚点只压缩数值范围，不改变任何像素相对绝对图像坐标的格相位。
    #[test]
    fn anchor_keeps_absolute_phase_under_any_view() {
        // 只取格宽不小于 2 屏幕像素的视图：再小下去格子本身就退化成逐像素抖动，
        // f32 与 f64 在格边界上必然偶发分歧，那不是锚点要解决的问题。
        for (scale, offset, client) in [
            (1.0, (0.0, 0.0), (97, 61)),
            (2.5, (-13.0, 7.0), (97, 61)),
            (0.125, (4096.0, -900.0), (640, 360)),
            (2.125, (1e9, -1e9 + 0.125), (480, 320)),
            (0.5, (13.25, 8.75), (31, 23)),
        ] {
            let affine = CheckerAffine::new(scale, offset, client).unwrap();
            let mut flips = 0usize;
            for y in 0..client.1 {
                for x in 0..client.0 {
                    let px = x as f32 + 0.5;
                    let py = y as f32 + 0.5;
                    let absolute = (
                        (f64::from(px) - offset.0) / scale,
                        (f64::from(py) - offset.1) / scale,
                    );
                    assert_eq!(
                        affine.is_light_at(px, py),
                        is_light_at_image(absolute.0, absolute.1),
                        "scale={scale} offset={offset:?} pixel=({x},{y})"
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

    /// 平移恰好一格时，同一屏幕点的格相位必定翻转；这正是“棋盘跟着程序走”的可测部分。
    #[test]
    fn one_cell_pan_flips_every_pixel() {
        let client = (64, 48);
        let base = CheckerAffine::new(1.0, (0.0, 0.0), client).unwrap();
        let shifted =
            CheckerAffine::new(1.0, (f64::from(CHECKER_CELL_IMAGE_PX), 0.0), client).unwrap();
        for y in 0..client.1 {
            for x in 0..client.0 {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                assert_ne!(base.is_light_at(px, py), shifted.is_light_at(px, py));
            }
        }
    }

    /// 极限缩放仍然给出可用仿射，只是不再断言逐位相位（格子已小于一个屏幕像素）。
    #[test]
    fn extreme_scale_still_yields_an_affine() {
        assert!(CheckerAffine::new(0.0002, (-1e6, 7e5), (400, 300)).is_some());
        assert!(CheckerAffine::new(64.0, (0.0, 0.0), (400, 300)).is_some());
    }

    #[test]
    fn invalid_or_unalignable_geometry_returns_none() {
        for (scale, offset, client) in [
            (0.0, (0.0, 0.0), (10, 10)),
            (f64::NAN, (0.0, 0.0), (10, 10)),
            (1.0, (f64::INFINITY, 0.0), (10, 10)),
            (1.0, (0.0, 0.0), (0, 10)),
            // 锚点超出可精确对齐的范围：不猜相位，交给兜底清屏色。
            (0.01, (1e15, 0.0), (10, 10)),
        ] {
            assert_eq!(
                CheckerAffine::new(scale, offset, client),
                None,
                "scale={scale} offset={offset:?}"
            );
        }
    }
}
