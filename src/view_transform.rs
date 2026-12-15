//! 统一图像边界坐标与客户区物理像素；不持有窗口、纹理或解码资源。
//!
//! 先按 Fit/100% 求基础倍率，再应用用户 Zoom，最后加客户区像素单位的 Pan。
//! 像素中心位于 (x + 0.5, y + 0.5)，原图边界为 [0, width] × [0, height]。

/// 用户附加倍率的范围；不限制 Fit 自身为适配客户区而采用的基础倍率。
pub(crate) const MIN_ZOOM: f64 = 0.01;
pub(crate) const MAX_ZOOM: f64 = 64.0;

/// 对开模式的主图、邻页与预载纹理共用这份额度。
pub(crate) const SPREAD_GPU_BYTES: u64 = 256 * 1024 * 1024;

/// 逻辑画布以较高的一页为准。用整数像素表示页宽，让交互与绘制共用同一条页边。
pub(crate) fn spread_page_width(page: (u32, u32), height: u32) -> u32 {
    (f64::from(page.0) * f64::from(height) / f64::from(page.1.max(1))).round() as u32
}

/// 两张纹理保持各自的原始分辨率，只有视图采用拼排后的宽高。
pub(crate) fn spread_size(primary: (u32, u32), companion: (u32, u32), gap: f32) -> (u32, u32) {
    let height = primary.1.max(companion.1);
    let width = spread_page_width(primary, height)
        .saturating_add(gap.round() as u32)
        .saturating_add(spread_page_width(companion, height));
    (width, height)
}

// 足以覆盖 u32 尺寸在最大 Zoom 下的四角；只防止无限累加，不限制可见边缘。
const MAX_PAN: f64 = 1e15;

/// 模式只决定基础倍率；切图保留模式，F/1 重置额外 Zoom/Pan。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewMode {
    Fit,
    NativePixels,
    FitLargeOnly,
    FitWidth,
    FitHeight,
}

/// 显示方向：只在视图层旋转/翻转，绝不改写磁盘文件，也不重新解码像素。
///
/// 用两行带符号置换矩阵表示 D4 的 8 个元素：``x`` 行给出显示 X 轴取自原图的哪个轴及符号，
/// ``y`` 行同理。平移量不必保存——它由符号和原图尺寸唯一确定（图像必须落在非负的显示框内）。
/// 这套元素与 EXIF Orientation 1..=8、以及 ``image.rs`` 里 ``orientation_transform`` 使用的
/// ``WICBitmapTransformOptions``（先翻转、后旋转）是同一个群：``exif_code`` 给出对应编号，
/// 因此视图方向与解码方向的语义只有一处定义，不存在第二套变换表示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ViewOrientation {
    x: (i8, i8),
    y: (i8, i8),
}

impl ViewOrientation {
    pub(crate) const IDENTITY: Self = Self {
        x: (1, 0),
        y: (0, 1),
    };
    /// 水平镜像（H 键）：显示 X 轴取反，显示 Y 轴不变。
    pub(crate) const FLIP_HORIZONTAL: Self = Self {
        x: (-1, 0),
        y: (0, 1),
    };
    /// 顺时针 90°（R 键）：显示 X 取原图 Y 的反向，显示 Y 取原图 X。
    /// 这两行的非零分量落在不同轴上，即 `swaps_axes()` 为真——宽高互换与 uv 轴交换都由它决定。
    pub(crate) const ROTATE_90: Self = Self {
        x: (0, -1),
        y: (1, 0),
    };
    /// 逆时针 90°（Shift+R 键）。转 180° 没有独立按键，由两次顺时针得到，故不设常量。
    pub(crate) const ROTATE_270: Self = Self {
        x: (0, 1),
        y: (-1, 0),
    };

    /// 在既有方向之上再施加一次显示空间操作，因此 ``R`` 与 ``H`` 的组合结果与用户看到的画面一致。
    fn composed(outer: Self, inner: Self) -> Self {
        let dot = |row: (i8, i8), column: (i8, i8)| row.0 * column.0 + row.1 * column.1;
        // 矩阵乘法按"外乘内"：新矩阵的每一列取自 inner 的两行，不是 inner 的两列。
        // 写反就变成 innerᵀ∘outer，R 两次会转回恒等，方向立刻错乱。
        let first = (inner.x.0, inner.y.0);
        let second = (inner.x.1, inner.y.1);
        let next = Self {
            x: (dot(outer.x, first), dot(outer.x, second)),
            y: (dot(outer.y, first), dot(outer.y, second)),
        };
        // 两个带符号置换矩阵的乘积仍是带符号置换矩阵；这里把不变量显式查出来，
        // 免得将来有人往矩阵里塞进真正的缩放而静默产生非法方向。
        debug_assert!(
            is_signed_permutation(next.x) && is_signed_permutation(next.y) && next.x != next.y,
            "组合结果不再是 D4 元素：{:?} {:?}",
            next.x,
            next.y
        );
        next
    }

    /// 顺时针旋转 90°（R 键）。四次即回到恒等，因为旋转部分是 D4 的 4 阶子群。
    ///
    /// 几何层一直算得出这个方向，画不出来的是 GPU 那一侧：`VSTile`/`VSTileArray` 用同一个
    /// `corner` 同时插值 position 与 uv，而 90°/270° 要求 uv 的两根轴跟着交换（恒等/180°/
    /// 镜像都不交换轴，所以过去只有这三种画得对）。现在 cbuffer 多出一个交换标志，
    /// shader 在该标志非零时对 uv 取 `corner.yx`——见 `renderer::d3d11::QuadConstants`
    /// 与 `renderer::tiles::TileInstance::swap_uv`，两边都由 `swaps_axes()` 供值。
    pub(crate) fn rotated_cw(self) -> Self {
        Self::composed(Self::ROTATE_90, self)
    }

    /// 逆时针旋转 90°（Shift+R 键），等价于顺时针三次。可见性与限制同 `rotated_cw`。
    pub(crate) fn rotated_ccw(self) -> Self {
        Self::composed(Self::ROTATE_270, self)
    }

    /// 沿显示空间的竖直轴镜像：已经旋转过的画面按当前屏幕左右翻转。
    pub(crate) fn flipped_horizontal(self) -> Self {
        Self::composed(Self::FLIP_HORIZONTAL, self)
    }

    /// 显示 X 轴是否取自原图 Y 轴，即 90°/270° 时宽高互换。
    pub(crate) fn swaps_axes(self) -> bool {
        self.x.1 != 0
    }

    /// 显示空间的**增量**映射回原图轴；只给位移量，不给点。
    ///
    /// 增量没有平移，所以不需要图像尺寸：矩阵 `x`/`y` 两行把原图点送到显示点，反方向就是它的
    /// **转置**（带符号置换矩阵的逆即转置），于是这里按列点乘，与 `view_to_source` 去掉平移后
    /// 逐项相同。需要它的是"屏幕拖了多少 → 瓦片网格该往哪个轴推进"这类换算（`renderer::tiles`
    /// 的 `grid_direction`）：`pan` 永远是客户区像素，而瓦片网格的两个轴是原图的 x/y，换轴或镜像
    /// 之后两者不再重合，直接把屏幕增量当网格方向就会预取错轴。
    pub(crate) fn view_delta_to_source(self, delta: (f64, f64)) -> (f64, f64) {
        let (dx, dy) = delta;
        (
            f64::from(self.x.0) * dx + f64::from(self.y.0) * dy,
            f64::from(self.x.1) * dx + f64::from(self.y.1) * dy,
        )
    }

    /// 原图尺寸 → 显示尺寸；Fit/100% 的基础倍率按显示尺寸求，因此 90° 时矩形自动换向。
    pub(crate) fn display_size(self, source: (u32, u32)) -> (u32, u32) {
        if self.swaps_axes() {
            (source.1, source.0)
        } else {
            source
        }
    }

    /// 显示空间点 → 原图点（连续坐标，边缘取 0 与宽高）。矩阵是带符号置换，逆即转置。
    pub(crate) fn view_to_source(self, point: (f64, f64), source: (f64, f64)) -> (f64, f64) {
        let (dx, dy) = point;
        let shift_x = self.translation_x(source);
        let shift_y = self.translation_y(source);
        (
            self.x.0 as f64 * (dx - shift_x) + self.y.0 as f64 * (dy - shift_y),
            self.x.1 as f64 * (dx - shift_x) + self.y.1 as f64 * (dy - shift_y),
        )
    }

    /// 原图点 → 显示空间点。
    pub(crate) fn source_to_view(self, point: (f64, f64), source: (f64, f64)) -> (f64, f64) {
        let (sx, sy) = point;
        (
            self.x.0 as f64 * sx + self.x.1 as f64 * sy + self.translation_x(source),
            self.y.0 as f64 * sx + self.y.1 as f64 * sy + self.translation_y(source),
        )
    }

    /// 显示 X 轴的跨度由该轴取自原图哪个轴决定；符号为负时把图像平移到该跨度的另一端。
    fn translation_x(self, source: (f64, f64)) -> f64 {
        if self.x.0 < 0 {
            source.0
        } else if self.x.1 < 0 {
            source.1
        } else {
            0.0
        }
    }

    fn translation_y(self, source: (f64, f64)) -> f64 {
        if self.y.0 < 0 {
            source.0
        } else if self.y.1 < 0 {
            source.1
        } else {
            0.0
        }
    }

    /// 8 个元素各自对应的 EXIF Orientation 编号，与 ``image.rs`` 的 WIC 映射基准同序。
    ///
    /// 生产代码用它把视图方向写进磁盘索引（`large::cache`），所以它不再是测试专用；
    /// `from_exif` 是它的逆表，两张表一一对应由 `from_exif_inverts_the_eight_element_table` 钉住。
    pub(crate) fn exif_code(self) -> u16 {
        match (self.x, self.y) {
            ((1, 0), (0, 1)) => 1,
            ((-1, 0), (0, 1)) => 2,
            ((-1, 0), (0, -1)) => 3,
            ((1, 0), (0, -1)) => 4,
            ((0, 1), (1, 0)) => 5,
            ((0, -1), (1, 0)) => 6,
            ((0, -1), (-1, 0)) => 7,
            ((0, 1), (-1, 0)) => 8,
            // 矩阵只由 8 个常量与三个组合运算产生，取值恒在上面 8 项之内。
            // 返回 0（不是合法 EXIF 编号）让越界情况在测试里直接失败，而不是伪装成"正常方向"。
            _ => 0,
        }
    }

    /// EXIF Orientation 编号 → 显示方向；`exif_code` 的逆表。
    ///
    /// 超大图的条带行来源永远按**解码序**交付像素，方向不进像素、只进视图，所以从 EXIF 到
    /// `ViewOrientation` 是这条链上唯一的转换点，也是"原生方向"进入渲染与磁盘索引的唯一入口。
    /// 0、9 及以上返回 `None`：宁可让调用方拒绝这张图，也不能把非法值默认成"正常方向"——
    /// 那会让同一份像素在两条路径上被解释成两种朝向，而症状只是"图看起来歪了"。
    pub(crate) fn from_exif(code: u16) -> Option<Self> {
        let orientation = match code {
            1 => Self::IDENTITY,
            2 => Self::FLIP_HORIZONTAL,
            3 => Self {
                x: (-1, 0),
                y: (0, -1),
            },
            4 => Self {
                x: (1, 0),
                y: (0, -1),
            },
            5 => Self {
                x: (0, 1),
                y: (1, 0),
            },
            6 => Self::ROTATE_90,
            7 => Self {
                x: (0, -1),
                y: (-1, 0),
            },
            8 => Self::ROTATE_270,
            _ => return None,
        };
        // 表里的 8 项与 `exif_code` 必须逐字互逆；这条断言把"有人只改一张表"变成运行期就红。
        debug_assert_eq!(orientation.exif_code(), code);
        Some(orientation)
    }
}

/// 是否为单轴的带符号单位向量，即带符号置换矩阵的一行。
fn is_signed_permutation(row: (i8, i8)) -> bool {
    matches!(row, (1, 0) | (-1, 0) | (0, 1) | (0, -1))
}

/// 经过有限值校验的一次几何快照。所有位置和偏移均以物理像素表示。
///
/// 分三层：原图（纹理与 UV 的坐标系）→ 显示（按 `orientation` 交换宽高后的图像框）→ 客户区
/// （Fit/100% 的倍率与 Pan）。旋转只发生在中间这一层，因此文件、解码像素和 GPU 纹理都不动，
/// 而 Fit/100% 的矩形、缩放锚点与 Resize 保持的仍是"看到的画面"。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ViewTransform {
    source: (f64, f64),
    image: (f64, f64),
    orientation: ViewOrientation,
    client: (f64, f64),
    pub(crate) scale: f64,
    pub(crate) offset: (f64, f64),
}

impl ViewTransform {
    /// 恒等方向的构造入口。仅供既有测试与探针复用；正式绘制路径一律走 `oriented`。
    #[cfg(test)]
    pub(crate) fn new(
        image: (u32, u32),
        client: (u32, u32),
        mode: ViewMode,
        zoom: f64,
        pan: (f64, f64),
    ) -> Option<Self> {
        Self::oriented(image, client, mode, zoom, pan, ViewOrientation::IDENTITY)
    }

    /// 零尺寸、非法倍率或非有限 Pan 返回 None，调用方应跳过图像绘制。
    ///
    /// `image` 始终是原图（纹理）尺寸；`orientation` 决定显示宽高是否互换，Fit/100% 的基础倍率
    /// 按显示尺寸求，因此 90°/270° 时适配矩形自动换成竖幅或横幅。
    pub(crate) fn oriented(
        image: (u32, u32),
        client: (u32, u32),
        mode: ViewMode,
        zoom: f64,
        pan: (f64, f64),
        orientation: ViewOrientation,
    ) -> Option<Self> {
        if image.0 == 0
            || image.1 == 0
            || client.0 == 0
            || client.1 == 0
            || !zoom.is_finite()
            || !(MIN_ZOOM..=MAX_ZOOM).contains(&zoom)
            || !valid_pan(pan)
        {
            return None;
        }
        let source = (f64::from(image.0), f64::from(image.1));
        let display = orientation.display_size(image);
        if display.0 == 0 || display.1 == 0 {
            return None;
        }
        let image = (f64::from(display.0), f64::from(display.1));
        let client = (f64::from(client.0), f64::from(client.1));
        let width_ratio = client.0 / image.0;
        let height_ratio = client.1 / image.1;
        let fit = width_ratio.min(height_ratio);
        let base = match mode {
            ViewMode::Fit => fit,
            ViewMode::NativePixels => 1.0,
            ViewMode::FitLargeOnly => fit.min(1.0),
            ViewMode::FitWidth => width_ratio,
            ViewMode::FitHeight => height_ratio,
        };
        let scale = base * zoom;
        let native_alignment =
            mode == ViewMode::NativePixels || (mode == ViewMode::FitLargeOnly && fit >= 1.0);
        let center = if native_alignment {
            // 奇数像素余量留在右/下方。100%、Pan=0 时边界落在整数像素，
            // 避免把一个源像素的中心置于两个屏幕像素中心之间。
            (
                ((client.0 - image.0) * 0.5).floor() + image.0 * 0.5,
                ((client.1 - image.1) * 0.5).floor() + image.1 * 0.5,
            )
        } else {
            (client.0 * 0.5, client.1 * 0.5)
        };
        Some(Self {
            source,
            image,
            orientation,
            client,
            scale,
            offset: (
                center.0 - image.0 * scale * 0.5 + pan.0,
                center.1 - image.1 * scale * 0.5 + pan.1,
            ),
        })
    }

    /// 显示边界坐标映射到客户区；允许图像外的点，用于留白处的缩放锚点。
    /// 恒等方向下显示坐标与原图坐标相同，因此该入口对既有调用方语义不变。
    pub(crate) fn image_to_client(&self, point: (f64, f64)) -> (f64, f64) {
        (
            self.offset.0 + point.0 * self.scale,
            self.offset.1 + point.1 * self.scale,
        )
    }

    /// 客户区物理像素映射到显示坐标；倍率已由构造函数保证为有限正数。
    pub(crate) fn client_to_image(&self, point: (f64, f64)) -> (f64, f64) {
        (
            (point.0 - self.offset.0) / self.scale,
            (point.1 - self.offset.1) / self.scale,
        )
    }

    /// 显示坐标 → 原图坐标（纹理与 UV 用的那一套）。
    pub(crate) fn view_to_source(&self, point: (f64, f64)) -> (f64, f64) {
        self.orientation.view_to_source(point, self.source)
    }

    /// 原图坐标 → 显示坐标。
    pub(crate) fn source_to_view(&self, point: (f64, f64)) -> (f64, f64) {
        self.orientation.source_to_view(point, self.source)
    }

    /// 返回与客户区相交的原图范围；图像完全移出视口时返回 None。
    /// 带符号置换把轴对齐矩形换成轴对齐矩形，因此取两角映射后的包围盒就是原图范围。
    pub(crate) fn visible_image_rect(&self) -> Option<[f64; 4]> {
        let [left, top, right, bottom] = self.visible_display_rect()?;
        let a = self.view_to_source((left, top));
        let b = self.view_to_source((right, bottom));
        Some([
            a.0.min(b.0).clamp(0.0, self.source.0),
            a.1.min(b.1).clamp(0.0, self.source.1),
            a.0.max(b.0).clamp(0.0, self.source.0),
            a.1.max(b.1).clamp(0.0, self.source.1),
        ])
    }

    /// 客户区与原图边界的交叠，用显示坐标表示；完全移出视口时返回 None。
    fn visible_display_rect(&self) -> Option<[f64; 4]> {
        let a = self.client_to_image((0.0, 0.0));
        let b = self.client_to_image(self.client);
        let rect = [
            a.0.clamp(0.0, self.image.0),
            a.1.clamp(0.0, self.image.1),
            b.0.clamp(0.0, self.image.0),
            b.1.clamp(0.0, self.image.1),
        ];
        (rect[2] > rect[0] && rect[3] > rect[1]).then_some(rect)
    }

    /// 把原图矩形映射为 D3D NDC；两个角点各自换算，不做 min/max，因此瓦片的 destination 与
    /// 槽内递增的 tile_uv 始终一一对应。**这只解决符号**：镜像与 180° 靠反向的 destination
    /// 就能画对，而 90°/270° 还要把 uv 的两根轴交换过来，那一步在 shader 的 `swap_uv` 里做，
    /// 不在这里——所以调用方必须同时把 `swaps_axes()` 交给 GPU，缺了它 destination 对、内容轴向错。
    /// Y 轴由向下转为向上。
    pub(crate) fn ndc_rect(&self, rect: [f64; 4]) -> [f32; 4] {
        let a = self.image_to_client(self.source_to_view((rect[0], rect[1])));
        let b = self.image_to_client(self.source_to_view((rect[2], rect[3])));
        [
            (2.0 * a.0 / self.client.0 - 1.0) as f32,
            (1.0 - 2.0 * a.1 / self.client.1) as f32,
            (2.0 * b.0 / self.client.0 - 1.0) as f32,
            (1.0 - 2.0 * b.1 / self.client.1) as f32,
        ]
    }

    /// 普通图只提交可见 Quad 和对应 UV，避免巨大/负偏移成为非法 D3D11 Viewport。
    ///
    /// 两个数组共用同一对屏幕角点：destination 取显示矩形的左上/右下，UV 取这两个点换算回原图
    /// 的位置。因此镜像与 180° 不需要第二个矩形——UV 会自己反向。90°/270° 还差一步：UV 的
    /// **哪一根轴随屏幕 x 变**也要换，这不在矩形里，由调用方按 `swaps_axes()` 置 shader 的
    /// `swap_uv`（见 `renderer::d3d11::QuadConstants`）。
    pub(crate) fn quad(&self) -> Option<[[f32; 4]; 2]> {
        let rect = self.visible_display_rect()?;
        self.quad_in_rect(rect, 0.0, self.source.0)
    }

    /// 在整幅对开的变换里裁出一页。先把两条页边映射到显示空间，再求客户区交集，
    /// 这样旋转或镜像后仍按整幅画布移动，UV 则只覆盖该页自己的纹理。
    pub(crate) fn page_quad(&self, width: u32, right: bool) -> Option<[[f32; 4]; 2]> {
        let width = f64::from(width);
        let x = if right { self.source.0 - width } else { 0.0 };
        let a = self.source_to_view((x, 0.0));
        let b = self.source_to_view((x + width, self.source.1));
        let [left, top, right, bottom] = self.visible_display_rect()?;
        self.quad_in_rect(
            [
                left.max(a.0.min(b.0)),
                top.max(a.1.min(b.1)),
                right.min(a.0.max(b.0)),
                bottom.min(a.1.max(b.1)),
            ],
            x,
            width,
        )
    }

    fn quad_in_rect(&self, rect: [f64; 4], x: f64, width: f64) -> Option<[[f32; 4]; 2]> {
        if rect[2] <= rect[0] || rect[3] <= rect[1] {
            return None;
        }
        let a = self.image_to_client((rect[0], rect[1]));
        let b = self.image_to_client((rect[2], rect[3]));
        let destination = [
            (2.0 * a.0 / self.client.0 - 1.0) as f32,
            (1.0 - 2.0 * a.1 / self.client.1) as f32,
            (2.0 * b.0 / self.client.0 - 1.0) as f32,
            (1.0 - 2.0 * b.1 / self.client.1) as f32,
        ];
        let a = self.view_to_source((rect[0], rect[1]));
        let b = self.view_to_source((rect[2], rect[3]));
        Some([
            destination,
            [
                ((a.0 - x) / width) as f32,
                (a.1 / self.source.1) as f32,
                ((b.0 - x) / width) as f32,
                (b.1 / self.source.1) as f32,
            ],
        ])
    }
}

fn valid_pan(pan: (f64, f64)) -> bool {
    pan.0.is_finite() && pan.1.is_finite() && pan.0.abs() <= MAX_PAN && pan.1.abs() <= MAX_PAN
}

/// 平移量以客户区物理像素相加；仅做数值保护，不把图像边缘夹回窗口。
pub(crate) fn translated_pan(pan: (f64, f64), delta: (f64, f64)) -> Option<(f64, f64)> {
    if !valid_pan(pan) || !delta.0.is_finite() || !delta.1.is_finite() {
        return None;
    }
    Some((
        (pan.0 + delta.0).clamp(-MAX_PAN, MAX_PAN),
        (pan.1 + delta.1).clamp(-MAX_PAN, MAX_PAN),
    ))
}

/// 求一次视图几何所需的固定输入：原图尺寸、客户区、模式与显示方向。
///
/// `zoom`/`pan` 不在这里——那是用户随时可改的视图状态，由调用方单独传入。合并这四元组
/// 是为了让锚点缩放在加入显示方向后仍留在参数上限内，也让几何输入只有一种传法。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ViewGeometry {
    image: (u32, u32),
    client: (u32, u32),
    mode: ViewMode,
    orientation: ViewOrientation,
}

impl ViewGeometry {
    pub(crate) fn new(
        image: (u32, u32),
        client: (u32, u32),
        mode: ViewMode,
        orientation: ViewOrientation,
    ) -> Self {
        Self {
            image,
            client,
            mode,
            orientation,
        }
    }

    /// 按给定 zoom/pan 求几何快照；非法输入返回 None，调用方跳过绘制。
    fn transform(&self, zoom: f64, pan: (f64, f64)) -> Option<ViewTransform> {
        ViewTransform::oriented(
            self.image,
            self.client,
            self.mode,
            zoom,
            pan,
            self.orientation,
        )
    }
}

/// 恒等方向的锚点缩放。正式输入路径用 `zoom_at_oriented`；这里只让既有测试与探针保持五参数写法。
/// 直接委托，避免出现两份会各自漂移的缩放实现。
#[cfg(test)]
pub(crate) fn zoom_at(
    image: (u32, u32),
    client: (u32, u32),
    mode: ViewMode,
    zoom: f64,
    pan: (f64, f64),
    factor: f64,
    point: (f64, f64),
) -> Option<(f64, (f64, f64))> {
    let geometry = ViewGeometry::new(image, client, mode, ViewOrientation::IDENTITY);
    zoom_at_oriented(geometry, zoom, pan, factor, point)
}

/// 带显示方向的锚点缩放。锚点、偏移与限幅全在显示空间里做，因此旋转后的滚轮缩放
/// 仍以光标处的画面为不动点；恒等方向与 `zoom_at` 结果逐位相同。
pub(crate) fn zoom_at_oriented(
    geometry: ViewGeometry,
    zoom: f64,
    pan: (f64, f64),
    factor: f64,
    point: (f64, f64),
) -> Option<(f64, (f64, f64))> {
    if !factor.is_finite() || factor <= 0.0 || !point.0.is_finite() || !point.1.is_finite() {
        return None;
    }
    let old = geometry.transform(zoom, pan)?;
    let next = (zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
    if next == zoom {
        return Some((zoom, pan));
    }
    let base = geometry.transform(next, (0.0, 0.0))?;
    let u = old.client_to_image(point);
    let mapped = base.image_to_client(u);
    let pan = translated_pan((0.0, 0.0), (point.0 - mapped.0, point.1 - mapped.1))?;
    Some((next, pan))
}

/// 恒等方向的 Resize 换算；正式 Resize 路径用 `resized_pan_oriented`。
#[cfg(test)]
pub(crate) fn resized_pan(
    image: (u32, u32),
    old: (u32, u32),
    new: (u32, u32),
    mode: ViewMode,
    zoom: f64,
    pan: (f64, f64),
) -> Option<(f64, f64)> {
    resized_pan_oriented(image, old, new, mode, zoom, pan, ViewOrientation::IDENTITY)
}

/// Resize 将原客户区中心下的画面位置保持在新中心；最小化由调用者保留最后非零尺寸。
/// 保持的是显示空间里的同一个画面点，所以旋转后的窗口改变大小也不会让画面跳回原图坐标。
pub(crate) fn resized_pan_oriented(
    image: (u32, u32),
    old: (u32, u32),
    new: (u32, u32),
    mode: ViewMode,
    zoom: f64,
    pan: (f64, f64),
    orientation: ViewOrientation,
) -> Option<(f64, f64)> {
    let from = ViewTransform::oriented(image, old, mode, zoom, pan, orientation)?;
    // 最小化后恢复到同一尺寸无需逆变换，避免重复恢复积累浮点舍入。
    if old == new {
        return Some(pan);
    }
    let to = ViewTransform::oriented(image, new, mode, zoom, (0.0, 0.0), orientation)?;
    let point = from.client_to_image((f64::from(old.0) * 0.5, f64::from(old.1) * 0.5));
    let mapped = to.image_to_client(point);
    translated_pan(
        (0.0, 0.0),
        (
            f64::from(new.0) * 0.5 - mapped.0,
            f64::from(new.1) * 0.5 - mapped.1,
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    // f64 在本测试的百万级坐标下 ULP 小于 1e-9；1e-7 像素容纳运算次序误差，
    // 仍远小于像素采样容差。循环测试单独给出累计误差上限。
    fn near(a: (f64, f64), b: (f64, f64)) {
        assert!(
            (a.0 - b.0).abs() < 1e-7 && (a.1 - b.1).abs() < 1e-7,
            "{a:?} != {b:?}"
        );
    }

    #[test]
    fn spread_uses_one_height_and_clips_uv_to_each_page() {
        // 5 × 7 放大到 12 高后宽 8.57，取最近的 9。交换主副页不改变画布。
        assert_eq!(spread_size((5, 7), (8, 12), 3.0), (20, 12));
        assert_eq!(spread_size((8, 12), (5, 7), 3.0), (20, 12));
        let view = ViewTransform::new((20, 12), (8, 12), ViewMode::NativePixels, 1.0, (-6.0, 0.0))
            .unwrap();
        assert!(view.page_quad(9, false).is_none());
        assert_eq!(
            view.page_quad(8, true),
            Some([[-1.0, 1.0, 1.0, -1.0], [0.0, 0.0, 1.0, 1.0]])
        );
        let mirrored = ViewTransform::oriented(
            (20, 12),
            (8, 12),
            ViewMode::NativePixels,
            1.0,
            (2.0, 0.0),
            ViewOrientation::FLIP_HORIZONTAL,
        )
        .unwrap();
        assert_eq!(
            mirrored.page_quad(8, true),
            Some([[-1.0, 1.0, 0.0, -1.0], [0.5, 0.0, 0.0, 1.0]])
        );
    }

    #[test]
    fn fit_large_only_preserves_small_pixels_and_fits_large_images() {
        let small = (41, 31);
        let client = (80, 60);
        let native =
            ViewTransform::new(small, client, ViewMode::NativePixels, 1.0, (0.0, 0.0)).unwrap();
        let fit_small =
            ViewTransform::new(small, client, ViewMode::FitLargeOnly, 1.0, (0.0, 0.0)).unwrap();
        assert_eq!((fit_small.scale, fit_small.offset), (1.0, native.offset));
        let large = (160, 80);
        let fit_large =
            ViewTransform::new(large, client, ViewMode::FitLargeOnly, 1.0, (0.0, 0.0)).unwrap();
        assert_eq!((fit_large.scale, fit_large.offset), (0.5, (0.0, 10.0)));
    }

    #[test]
    fn fit_width_and_height_use_rotated_display_dimensions() {
        let rotated = ViewOrientation::from_exif(6).unwrap();
        let width = ViewTransform::oriented(
            (160, 80),
            (100, 80),
            ViewMode::FitWidth,
            1.0,
            (0.0, 0.0),
            rotated,
        )
        .unwrap();
        let height = ViewTransform::oriented(
            (160, 80),
            (100, 80),
            ViewMode::FitHeight,
            1.0,
            (0.0, 0.0),
            rotated,
        )
        .unwrap();
        assert_eq!((width.scale, width.offset), (1.25, (0.0, -60.0)));
        assert_eq!((height.scale, height.offset), (0.5, (30.0, 0.0)));
    }

    #[test]
    fn fit_native_corners_and_oriented_dimensions() {
        let fit =
            ViewTransform::new((400, 200), (1000, 600), ViewMode::Fit, 1.0, (0.0, 0.0)).unwrap();
        assert_eq!(fit.scale, 2.5);
        near(fit.image_to_client((0.0, 0.0)), (0.0, 50.0));
        near(fit.image_to_client((400.0, 200.0)), (1000.0, 550.0));
        let native = ViewTransform::new(
            (400, 200),
            (1001, 601),
            ViewMode::NativePixels,
            1.0,
            (0.0, 0.0),
        )
        .unwrap();
        assert_eq!(native.scale, 1.0);
        near(native.image_to_client((0.5, 0.5)), (300.5, 200.5));
        let oriented =
            ViewTransform::new((200, 400), (1000, 600), ViewMode::Fit, 1.0, (0.0, 0.0)).unwrap();
        assert_eq!(oriented.scale, 1.5);
        near(oriented.offset, (350.0, 0.0));
    }
    #[test]
    fn anchors_inside_outside_and_fractional_wheel_deltas() {
        for mode in [ViewMode::Fit, ViewMode::NativePixels] {
            for p in [(318.0, 177.0), (-500.0, -37.0), (1500.0, 800.0)] {
                let old = ViewTransform::new((48000, 32000), (1101, 761), mode, 1.0, (23.0, -47.0))
                    .unwrap();
                let u = old.client_to_image(p);
                let factor = 1.2f64.powf(15.0 / 120.0);
                let (z, pan) = zoom_at(
                    (48000, 32000),
                    (1101, 761),
                    mode,
                    1.0,
                    (23.0, -47.0),
                    factor,
                    p,
                )
                .unwrap();
                assert!(z > 1.0 && z < 1.2);
                let next = ViewTransform::new((48000, 32000), (1101, 761), mode, z, pan).unwrap();
                near(next.image_to_client(u), p);
            }
        }
    }
    #[test]
    fn round_trips_limits_and_pan_are_stable() {
        let mut zoom = 1.0;
        let mut pan = (42.0, -55.0);
        for _ in 0..2000 {
            (zoom, pan) = zoom_at(
                (4000, 3000),
                (1100, 760),
                ViewMode::Fit,
                zoom,
                pan,
                1.2,
                (113.0, 219.0),
            )
            .unwrap();
            (zoom, pan) = zoom_at(
                (4000, 3000),
                (1100, 760),
                ViewMode::Fit,
                zoom,
                pan,
                1.0 / 1.2,
                (113.0, 219.0),
            )
            .unwrap();
        }
        near(pan, (42.0, -55.0));
        assert!((zoom - 1.0).abs() < 1e-12);
        for z in [MIN_ZOOM, MAX_ZOOM] {
            let f = if z == MIN_ZOOM { 0.1 } else { 10.0 };
            assert_eq!(
                zoom_at((4, 3), (1001, 601), ViewMode::Fit, z, pan, f, (2.0, 3.0)).unwrap(),
                (z, pan)
            );
        }
        near(translated_pan(pan, (13.0, -29.0)).unwrap(), (55.0, -84.0));
    }
    #[test]
    fn resize_keeps_center_source_and_restores_pan() {
        for mode in [ViewMode::Fit, ViewMode::NativePixels] {
            let pan = (133.0, -47.0);
            let next = resized_pan((701, 1400), (1100, 760), (1501, 900), mode, 3.0, pan).unwrap();
            let a = ViewTransform::new((701, 1400), (1100, 760), mode, 3.0, pan).unwrap();
            let b = ViewTransform::new((701, 1400), (1501, 900), mode, 3.0, next).unwrap();
            near(
                a.client_to_image((550.0, 380.0)),
                b.client_to_image((750.5, 450.0)),
            );
            near(
                resized_pan((701, 1400), (1501, 900), (1100, 760), mode, 3.0, next).unwrap(),
                pan,
            );
        }
    }
    #[test]
    fn invalid_geometry_and_extreme_sizes_never_reach_gpu() {
        for z in [0.0, -1.0, f64::NAN, f64::INFINITY, 65.0] {
            assert!(ViewTransform::new((4, 3), (100, 80), ViewMode::Fit, z, (0.0, 0.0)).is_none());
        }
        for (image, client) in [((0, 3), (100, 80)), ((4, 3), (0, 0))] {
            assert!(ViewTransform::new(image, client, ViewMode::Fit, 1.0, (0.0, 0.0)).is_none());
        }
        assert!(translated_pan((0.0, 0.0), (f64::NAN, 0.0)).is_none());
        assert!(
            ViewTransform::new((1, 1), (1, 1), ViewMode::Fit, 1.0, (f64::INFINITY, 0.0)).is_none()
        );
        for image in [(u32::MAX, 1), (1, u32::MAX), (1, 1)] {
            for client in [(1, 1), (u32::MAX, u32::MAX)] {
                let v =
                    ViewTransform::new(image, client, ViewMode::Fit, MIN_ZOOM, (0.0, 0.0)).unwrap();
                assert!(v.scale.is_finite() && v.scale > 0.0);
                assert!(v.quad().unwrap().into_iter().flatten().all(f32::is_finite));
            }
        }
        let v = ViewTransform::new((4, 3), (100, 80), ViewMode::Fit, 1.0, (1e10, 1e10)).unwrap();
        assert!(v.quad().is_none());
    }

    /// 旋转/翻转后的显示方向必须换向 Fit 矩形，并且让 UV 角点反向。
    ///
    /// 这里断言的是真正交给 GPU 的那 32 字节（destination + tile_uv），不是"某个字段被改过"。
    #[test]
    fn display_rotation_swaps_fit_rect_and_reverses_quad_uv() {
        // destination 是 NDC，浮点；UV 在整数倍方向上恰为 0/1，可以逐位比。
        fn ndc(quad: [[f32; 4]; 2]) -> [f32; 4] {
            quad[0]
        }
        fn near_rect(actual: [f32; 4], expected: [f32; 4]) {
            for (index, (actual, expected)) in actual.into_iter().zip(expected).enumerate() {
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "corner={index} actual={actual} expected={expected} in {actual:?} vs {expected:?}"
                );
            }
        }
        // 横图 400×200 放进 1000×600 客户区：恒等方向按宽适配，倍率 2.5，画面高 500（上下各留 50）。
        let flat = ViewTransform::oriented(
            (400, 200),
            (1000, 600),
            ViewMode::Fit,
            1.0,
            (0.0, 0.0),
            ViewOrientation::IDENTITY,
        )
        .unwrap();
        assert_eq!(flat.scale, 2.5);
        assert_eq!(flat.visible_image_rect().unwrap(), [0.0, 0.0, 400.0, 200.0]);
        let flat_quad = flat.quad().unwrap();
        near_rect(ndc(flat_quad), [-1.0, 0.8333333, 1.0, -0.8333333]);
        assert_eq!(flat_quad[1], [0.0, 0.0, 1.0, 1.0]);

        // 顺时针 90°：显示尺寸换成 200×400，于是改按高适配，倍率 1.5，画面宽 300 高 600。
        let cw = ViewTransform::oriented(
            (400, 200),
            (1000, 600),
            ViewMode::Fit,
            1.0,
            (0.0, 0.0),
            ViewOrientation::IDENTITY.rotated_cw(),
        )
        .unwrap();
        assert_eq!(cw.scale, 1.5);
        assert_eq!(cw.offset, (350.0, 0.0));
        // destination 变成竖幅（宽 300 居中在 1000 里、高 600 铺满），UV 换成"左下→右上"。
        let cw_quad = cw.quad().unwrap();
        near_rect(ndc(cw_quad), [-0.3, 1.0, 0.3, -1.0]);
        assert_eq!(cw_quad[1], [0.0, 1.0, 1.0, 0.0]);
        // 整幅可见时原图范围不随方向改变，Tile 选择仍然覆盖全图。
        assert_eq!(cw.visible_image_rect().unwrap(), [0.0, 0.0, 400.0, 200.0]);

        // 逆时针 90°：UV 反过来是"右上→左下"，与顺时针不会退化成同一个矩形。
        let ccw = ViewTransform::oriented(
            (400, 200),
            (1000, 600),
            ViewMode::Fit,
            1.0,
            (0.0, 0.0),
            ViewOrientation::IDENTITY.rotated_ccw(),
        )
        .unwrap();
        assert_eq!(ccw.scale, 1.5);
        near_rect(ndc(ccw.quad().unwrap()), [-0.3, 1.0, 0.3, -1.0]);
        assert_eq!(ccw.quad().unwrap()[1], [1.0, 0.0, 0.0, 1.0]);

        // H：宽高不换向，倍率仍是 2.5，只有 UV 的 u 轴反向。
        let flipped = ViewTransform::oriented(
            (400, 200),
            (1000, 600),
            ViewMode::Fit,
            1.0,
            (0.0, 0.0),
            ViewOrientation::IDENTITY.flipped_horizontal(),
        )
        .unwrap();
        assert_eq!(flipped.scale, 2.5);
        near_rect(ndc(flipped.quad().unwrap()), ndc(flat_quad));
        assert_eq!(flipped.quad().unwrap()[1], [1.0, 0.0, 0.0, 1.0]);

        // 旋转 180°（R 两次）：destination 与恒等相同，UV 两轴同时反向。
        let half = ViewTransform::oriented(
            (400, 200),
            (1000, 600),
            ViewMode::Fit,
            1.0,
            (0.0, 0.0),
            ViewOrientation::IDENTITY.rotated_cw().rotated_cw(),
        )
        .unwrap();
        assert_eq!(half.scale, 2.5);
        near_rect(ndc(half.quad().unwrap()), ndc(flat_quad));
        assert_eq!(half.quad().unwrap()[1], [1.0, 1.0, 0.0, 0.0]);
    }

    /// 每个屏幕像素中心读到哪个原图纹素，必须由显示方向唯一决定。
    ///
    /// 期望表是按 4×2 网格手写的旋转/翻转结果，不由被测换算生成：
    ///
    /// ```text
    /// 0 1 2 3        1 正常  2 水平镜像  3 转 180  4 竖直镜像
    /// 4 5 6 7        5 主对角转置  6 顺时针 90  7 副对角转置  8 逆时针 90
    /// ```
    #[test]
    fn every_display_pixel_reads_the_texel_of_the_rotated_grid() {
        let source = (4u32, 2u32);
        // 按键能到达的全部 8 个方向，以及它对应的 EXIF Orientation 编号。
        let keys: [(u16, ViewOrientation); 8] = [
            (1, ViewOrientation::IDENTITY),
            (2, ViewOrientation::IDENTITY.flipped_horizontal()),
            (3, ViewOrientation::IDENTITY.rotated_cw().rotated_cw()),
            (
                4,
                ViewOrientation::IDENTITY
                    .rotated_cw()
                    .rotated_cw()
                    .flipped_horizontal(),
            ),
            (
                5,
                ViewOrientation::IDENTITY.rotated_cw().flipped_horizontal(),
            ),
            (6, ViewOrientation::IDENTITY.rotated_cw()),
            (
                7,
                ViewOrientation::IDENTITY.rotated_ccw().flipped_horizontal(),
            ),
            (8, ViewOrientation::IDENTITY.rotated_ccw()),
        ];
        let expected: [[u32; 8]; 8] = [
            [0, 1, 2, 3, 4, 5, 6, 7],
            [3, 2, 1, 0, 7, 6, 5, 4],
            [7, 6, 5, 4, 3, 2, 1, 0],
            [4, 5, 6, 7, 0, 1, 2, 3],
            [0, 4, 1, 5, 2, 6, 3, 7],
            [4, 0, 5, 1, 6, 2, 7, 3],
            [7, 3, 6, 2, 5, 1, 4, 0],
            [3, 7, 2, 6, 1, 5, 0, 4],
        ];
        for (code, orientation) in keys {
            assert_eq!(orientation.exif_code(), code, "EXIF 编号与方向矩阵不符");
            let display = orientation.display_size(source);
            // 客户区取显示尺寸，Fit 倍率因此恰为 1，画面左上角落在 (0,0)：屏幕像素与显示像素一一对应。
            let view = ViewTransform::oriented(
                source,
                display,
                ViewMode::Fit,
                1.0,
                (0.0, 0.0),
                orientation,
            )
            .unwrap();
            assert_eq!(view.scale, 1.0);
            let mut actual = Vec::new();
            for y in 0..display.1 {
                for x in 0..display.0 {
                    let point = view.view_to_source((f64::from(x) + 0.5, f64::from(y) + 0.5));
                    let sx = point.0.floor().clamp(0.0, f64::from(source.0 - 1)) as u32;
                    let sy = point.1.floor().clamp(0.0, f64::from(source.1 - 1)) as u32;
                    actual.push(sy * source.0 + sx);
                }
            }
            assert_eq!(
                actual,
                expected[code as usize - 1],
                "orientation={code} 的逐像素取源不符"
            );
        }
    }

    /// 方向与 R/H 的组合律：四次转回恒等、两次镜像回到原状、旋转与镜像不可交换。
    #[test]
    fn rotation_group_laws_hold_for_the_keys() {
        let mut four = ViewOrientation::IDENTITY;
        for _ in 0..4 {
            four = four.rotated_cw();
        }
        assert_eq!(four, ViewOrientation::IDENTITY);
        assert_eq!(
            ViewOrientation::IDENTITY.rotated_cw().rotated_ccw(),
            ViewOrientation::IDENTITY
        );
        assert_eq!(
            ViewOrientation::IDENTITY
                .flipped_horizontal()
                .flipped_horizontal(),
            ViewOrientation::IDENTITY
        );
        // 先转再翻（EXIF 5）与先翻再转（EXIF 7）必须是两个不同结果，否则组合顺序就丢了。
        let rotate_then_flip = ViewOrientation::IDENTITY.rotated_cw().flipped_horizontal();
        let flip_then_rotate = ViewOrientation::IDENTITY.flipped_horizontal().rotated_cw();
        assert_eq!(rotate_then_flip.exif_code(), 5);
        assert_eq!(flip_then_rotate.exif_code(), 7);
        assert_ne!(rotate_then_flip, flip_then_rotate);
        // 三个方向常量的编号与解码侧 EXIF 表同名：6 顺时针、8 逆时针、3 转 180。
        assert_eq!(ViewOrientation::ROTATE_90.exif_code(), 6);
        assert_eq!(
            ViewOrientation::IDENTITY
                .rotated_cw()
                .rotated_cw()
                .exif_code(),
            3
        );
        assert_eq!(ViewOrientation::ROTATE_270.exif_code(), 8);
        assert_eq!(ViewOrientation::FLIP_HORIZONTAL.exif_code(), 2);
    }

    /// `from_exif` 是 `exif_code` 的逆表，而且 8 个编号的几何含义与 EXIF 规范的定义式逐像素一致。
    ///
    /// 两条判据分开写才有意义：只验往返相等，挡不住"两张表一起写反"这种自洽的错；所以还要拿
    /// "存储在第 (x,y) 的像素显示在哪"的定义式核一遍几何——那条 match 是独立写出的，与
    /// `image::orientation_tests::expected`（既有 oracle）同一条定义式，也不由本模块生成。
    #[test]
    fn from_exif_inverts_the_eight_element_table() {
        // 按键能走到的 8 个元素：各自的编号 → from_exif → 必须落回同一个元素。
        let reached = [
            ViewOrientation::IDENTITY,
            ViewOrientation::IDENTITY.flipped_horizontal(),
            ViewOrientation::IDENTITY.rotated_cw().rotated_cw(),
            ViewOrientation::IDENTITY
                .rotated_cw()
                .rotated_cw()
                .flipped_horizontal(),
            ViewOrientation::IDENTITY.rotated_cw().flipped_horizontal(),
            ViewOrientation::IDENTITY.rotated_cw(),
            ViewOrientation::IDENTITY.rotated_ccw().flipped_horizontal(),
            ViewOrientation::IDENTITY.rotated_ccw(),
        ];
        for orientation in reached {
            let code = orientation.exif_code();
            assert!((1..=8).contains(&code), "按键可达元素的编号越界：{code}");
            assert_eq!(
                ViewOrientation::from_exif(code),
                Some(orientation),
                "from_exif({code}) 与按键生成的方向不是同一个元素"
            );
        }
        for code in 1..=8u16 {
            let orientation = ViewOrientation::from_exif(code).unwrap();
            assert_eq!(
                orientation.exif_code(),
                code,
                "from_exif 与 exif_code 不互逆（{code}）"
            );
        }
        // 合法域之外一律 `None`：0、9、42、u16::MAX 都不许被悄悄解释成某个方向。
        for code in [0u16, 9, 42, u16::MAX] {
            assert_eq!(
                ViewOrientation::from_exif(code),
                None,
                "from_exif({code}) 必须拒绝而不是默认成某一档"
            );
        }
        // 几何核对：非方形源图，避免"转 90° 看不出来"的对称陷阱。
        let (w, h) = (5u32, 3u32);
        for code in 1..=8u16 {
            let orientation = ViewOrientation::from_exif(code).unwrap();
            let display = orientation.display_size((w, h));
            for y in 0..h {
                for x in 0..w {
                    let (dx, dy) = match code {
                        2 => (w - 1 - x, y),
                        3 => (w - 1 - x, h - 1 - y),
                        4 => (x, h - 1 - y),
                        5 => (y, x),
                        6 => (h - 1 - y, x),
                        7 => (h - 1 - y, w - 1 - x),
                        8 => (y, w - 1 - x),
                        _ => (x, y),
                    };
                    assert!(
                        dx < display.0 && dy < display.1,
                        "EXIF {code} 的定义式落出显示框之外"
                    );
                    let stored = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                    let shown = orientation.source_to_view(stored, (f64::from(w), f64::from(h)));
                    assert_eq!(
                        shown,
                        (f64::from(dx) + 0.5, f64::from(dy) + 0.5),
                        "EXIF {code} 把存储像素 ({x},{y}) 送到了别处"
                    );
                    assert_eq!(
                        orientation.view_to_source(shown, (f64::from(w), f64::from(h))),
                        stored,
                        "EXIF {code} 的正反换算不闭合"
                    );
                }
            }
        }
    }

    /// 增量映射必须与"两个点各自换算再相减"完全相同，并且不吃图像尺寸（平移不参与增量）。
    ///
    /// 瓦片预取方向用的就是它：`pan` 是客户区像素差，网格方向要的是原图轴上的差。
    #[test]
    fn view_delta_mapping_matches_the_point_mapping() {
        for code in 1..=8u16 {
            let orientation = ViewOrientation::from_exif(code).unwrap();
            for source in [(400.0, 200.0), (1.0, 1.0), (48000.0, 32000.0)] {
                for from in [(0.0, 0.0), (13.5, -7.25), (399.0, 199.0)] {
                    for delta in [(2.5, -1.5), (0.0, 7.0), (-3.0, 0.0)] {
                        let direct = orientation.view_delta_to_source(delta);
                        let a = orientation.view_to_source(from, source);
                        let b = orientation
                            .view_to_source((from.0 + delta.0, from.1 + delta.1), source);
                        assert!(
                            (direct.0 - (b.0 - a.0)).abs() < 1e-9
                                && (direct.1 - (b.1 - a.1)).abs() < 1e-9,
                            "EXIF {code} 的增量映射与逐点映射不符：{direct:?} vs {:?}",
                            (b.0 - a.0, b.1 - a.1)
                        );
                        // 恒等方向的增量映射必须是恒等函数——瓦片路径的历史写法就是这个特例。
                        if code == 1 {
                            assert_eq!(direct, delta);
                        }
                    }
                }
            }
        }
        // 换轴档必须真的把屏幕横向增量送进网格 **y** 轴：这是本次修复的那一格。
        // EXIF 6 的显示 X 取自原图 Y 的反向，所以屏幕往右拖 4 像素 = 原图 y 往回 4。
        let quarter = ViewOrientation::from_exif(6).unwrap();
        assert_eq!(quarter.view_delta_to_source((4.0, 0.0)), (0.0, -4.0));
        // 镜像只差符号，不换轴。
        let mirrored = ViewOrientation::from_exif(2).unwrap();
        assert_eq!(mirrored.view_delta_to_source((4.0, 0.0)), (-4.0, 0.0));
    }

    /// 缩放锚点与 Resize 保持的画面点都在显示空间，旋转后输入不会让画面跳回原图坐标。
    #[test]
    fn zoom_anchor_and_resize_hold_the_rotated_picture_still() {
        for orientation in [
            ViewOrientation::IDENTITY,
            ViewOrientation::IDENTITY.rotated_cw(),
            ViewOrientation::IDENTITY
                .rotated_cw()
                .rotated_cw()
                .flipped_horizontal(),
        ] {
            let image = (701u32, 1400u32);
            let display = orientation.display_size(image);
            let anchor = (f64::from(display.0) * 0.4, f64::from(display.1) * 0.75);
            let (zoom, pan) = zoom_at_oriented(
                ViewGeometry::new(image, (1100, 760), ViewMode::Fit, orientation),
                1.0,
                (0.0, 0.0),
                2.5,
                anchor,
            )
            .unwrap();
            let after =
                ViewTransform::oriented(image, (1100, 760), ViewMode::Fit, zoom, pan, orientation)
                    .unwrap();
            let held = after.client_to_image(anchor);
            let before = ViewTransform::oriented(
                image,
                (1100, 760),
                ViewMode::Fit,
                1.0,
                (0.0, 0.0),
                orientation,
            )
            .unwrap();
            near(held, before.client_to_image(anchor));
            assert_eq!(after.scale, before.scale * 2.5);

            // Resize 之后同一个屏幕中心仍然指向刚才那个画面点。
            let next = resized_pan_oriented(
                image,
                (1100, 760),
                (1501, 900),
                ViewMode::Fit,
                zoom,
                pan,
                orientation,
            )
            .unwrap();
            let moved =
                ViewTransform::oriented(image, (1501, 900), ViewMode::Fit, zoom, next, orientation)
                    .unwrap();
            near(
                moved.client_to_image((750.5, 450.0)),
                after.client_to_image((550.0, 380.0)),
            );
            // 恒等方向的入口与带方向入口在 IDENTITY 上必须逐位一致，避免两套实现漂移。
            assert_eq!(
                ViewTransform::new(image, (1100, 760), ViewMode::Fit, zoom, pan)
                    .unwrap()
                    .offset,
                ViewTransform::oriented(
                    image,
                    (1100, 760),
                    ViewMode::Fit,
                    zoom,
                    pan,
                    ViewOrientation::IDENTITY
                )
                .unwrap()
                .offset
            );
        }
    }
}
