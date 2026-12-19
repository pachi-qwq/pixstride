//! 对话框布局在高 DPI 下的验收用例（纯算式，不开窗口、不取焦点）。
//!
//! `Skeleton` 的 `scale` 参数就是为运行时物理像素空间准备的（`Skeleton::runtime` 传的是
//! 窗口 DPI，结果直接喂 `MoveWindow`），但既有布局用例一律只用 `scale = 96` 的设计 DIP 跑。
//! 也就是说 Per-Monitor V2 下 125%/150%/175%/200%/250%/300% 的排布**从未被自动核对过**：
//! `dip` 的取整误差是按控件逐个累积的，只在 96 下看不出问题。
//! 这里钉住三件用户能看见的事：控件不许掉出客户区、底部那一排不许互相压到、
//! DPI 换算往返要能回到原设计值。

use super::*;

/// 本轮要核对的 DPI 档：100% 与 Windows 缩放菜单里的常用档，外加 125/143/168 这类
/// 分数缩放和 400% 这个边界。低于 96 的输入另有一档兜底断言（见换算往返那条用例）。
const SCALES: [i32; 10] = [96, 120, 125, 143, 144, 168, 192, 240, 288, 384];

/// 一条配置：是否有筛选框、是否跳转框、是否需要详情带。
#[derive(Clone, Copy, Debug)]
struct Shape {
    search: bool,
    path_jump: bool,
    detail: bool,
}

const SHAPES: [Shape; 4] = [
    Shape {
        search: true,
        path_jump: false,
        detail: true,
    },
    Shape {
        search: true,
        path_jump: false,
        detail: false,
    },
    Shape {
        search: false,
        path_jump: false,
        detail: false,
    },
    Shape {
        search: true,
        path_jump: true,
        detail: true,
    },
];

/// 按 DPI 放大后的实测行高/标签行高：真实调用方给的是当前 DPI 下量出来的像素，
/// 布局必须在这套单位里自洽，而不是假设 96。
fn row_height(dpi: i32) -> i32 {
    dip(29, dpi)
}

fn label_line(dpi: i32) -> i32 {
    dip(25, dpi)
}

fn skeleton(shape: Shape, dpi: i32) -> Skeleton {
    Skeleton::new(
        shape.search,
        shape.path_jump,
        shape.detail,
        label_line(dpi),
        dpi,
    )
}

/// 逐条控件矩形报名字，失败时能一眼看出是哪一格掉出去了。
fn named_rects(geometry: &Geometry) -> [(&'static str, [i32; 4]); 9] {
    [
        ("list", geometry.list),
        ("count", geometry.count),
        ("cancel", geometry.cancel),
        ("open", geometry.open),
        ("detail_label", geometry.detail_label),
        ("detail_value", geometry.detail_value),
        ("notice_title", geometry.notice_title),
        ("notice_hint", geometry.notice_hint),
        ("clear", geometry.clear),
    ]
}

#[test]
fn every_control_stays_inside_the_client_area_at_all_supported_dpi() {
    for shape in SHAPES {
        for dpi in SCALES {
            let chain = skeleton(shape, dpi);
            for rows in [0usize, 3, 24, 20_000] {
                let space = chain.default(rows, row_height(dpi));
                let tag = format!("shape={shape:?} dpi={dpi} rows={rows}");
                assert!(space.width > 0 && space.height > 0, "{tag} 客户区尺寸非正");
                for (name, rect) in named_rects(&space) {
                    let [x, y, w, h] = rect;
                    // 不适用的格子是零尺寸占位（详情带被隐藏等），只核对真实存在的格子。
                    if w == 0 && h == 0 {
                        continue;
                    }
                    assert!(w > 0 && h > 0, "{tag} {name} 尺寸为 {rect:?}");
                    assert!(x >= 0 && y >= 0, "{tag} {name} 落在负坐标：{rect:?}");
                    assert!(
                        x + w <= space.width,
                        "{tag} {name} 右边掉出客户区：{} > {}",
                        x + w,
                        space.width
                    );
                    assert!(
                        y + h <= space.height,
                        "{tag} {name} 底边掉出客户区：{} > {}",
                        y + h,
                        space.height
                    );
                }
            }
        }
    }
}

#[test]
fn the_bottom_row_never_collides_at_any_dpi() {
    // 底部那一排是横向最挤的一组：计数行左锚、取消与打开右锚。
    // 分数缩放的取整最容易让它们在 143/168 这类档位上贴到一起来。
    for shape in SHAPES {
        for dpi in SCALES {
            let chain = skeleton(shape, dpi);
            for rows in [0usize, 5, 400] {
                let space = chain.default(rows, row_height(dpi));
                let tag = format!("shape={shape:?} dpi={dpi} rows={rows}");
                assert!(
                    space.open[2] >= dip(BUTTON_WIDTH, dpi),
                    "{tag} 打开按钮被压窄：{}",
                    space.open[2]
                );
                assert!(
                    space.cancel[0] > space.open[0] + space.open[2],
                    "{tag} 取消没有落在打开右边：open={:?} cancel={:?}",
                    space.open,
                    space.cancel
                );
                assert!(
                    space.count[0] + space.count[2] <= space.open[0],
                    "{tag} 计数行压到按钮：count={:?} open={:?}",
                    space.count,
                    space.open
                );
                assert!(
                    space.list[1] + space.list[3] <= space.count[1],
                    "{tag} 列表压到计数行：list={:?} count={:?}",
                    space.list,
                    space.count
                );
                assert!(
                    space.cancel[0] + space.cancel[2] <= space.width,
                    "{tag} 取消按钮右缘越过客户区：{:?} width={}",
                    space.cancel,
                    space.width
                );
            }
        }
    }
}

#[test]
fn a_crushed_window_still_keeps_the_empty_state_and_buttons_inside() {
    // 用户把跳转框拉到最小，或从 300% 拖到 100% 屏：布局要在最小客户区上仍然自洽。
    for shape in SHAPES {
        for dpi in SCALES {
            let chain = skeleton(shape, dpi);
            let [min_width, min_height] = chain.min_client();
            let tag = format!("shape={shape:?} dpi={dpi}");
            assert!(
                min_width > 0 && min_height > 0,
                "{tag} 最小客户区非正：{min_width}x{min_height}"
            );
            let body = (min_height - chain.list_top() - chain.foot_band()).max(0);
            let space = chain.layout(min_width, body);
            // `layout` 与 `min_client` 把同一段底部留白拆成不同的 `dip` 调用，取整会差 1 像素；
            // 这里只钉住「差得不超过 1 像素」，超出来说明两条路的锚点真的分叉了。
            assert!(
                (space.height - min_height).abs() <= 1,
                "{tag} 最小尺寸下高度对不上：layout {} vs min_client {}",
                space.height,
                min_height
            );
            for (name, rect) in named_rects(&space) {
                let [x, y, w, h] = rect;
                if w == 0 && h == 0 {
                    continue;
                }
                assert!(x >= 0 && y >= 0, "{tag} {name} 负坐标：{rect:?}");
                assert!(
                    x + w <= space.width && y + h <= space.height,
                    "{tag} {name} 掉出客户区：{rect:?} vs {}x{}",
                    space.width,
                    space.height
                );
            }
            // 行区下限：筛到 0 条时空态那一组必须还落在行区里，否则用户看不到「没有结果」。
            let floored = chain.layout(min_width, chain.min_body());
            assert!(
                floored.notice_hint[1] + floored.notice_hint[3]
                    <= floored.list[1] + floored.list[3] + 1,
                "{tag} 空态那一组超出行区：hint={:?} list={:?}",
                floored.notice_hint,
                floored.list
            );
        }
    }
}

#[test]
fn minimum_client_size_never_shrinks_as_dpi_grows() {
    for shape in SHAPES {
        let mut previous: Option<(i32, i32)> = None;
        for dpi in [96, 120, 144, 168, 192, 240, 288, 384] {
            let [width, height] = skeleton(shape, dpi).min_client();
            let current = (width, height);
            if let Some(old) = previous {
                assert!(
                    current.0 >= old.0 && current.1 >= old.1,
                    "shape={shape:?} dpi={dpi} 的最小客户区反而缩小：{current:?} < {old:?}"
                );
            }
            previous = Some(current);
        }
    }
}

#[test]
fn dpi_round_trips_back_to_the_design_value_for_every_anchor() {
    // `dip`/`undip` 互逆这条性质决定了「记住窗口尺寸」能不能稳定落盘：
    // 记的是 DIP，读出来按 DPI 放大，再存回去必须回到同一个数，否则每换一次屏幕窗口就漂几像素。
    let anchors = [
        DIALOG_WIDTH,
        JUMP_WIDTH,
        MARGIN_X,
        TOP_MARGIN,
        BOTTOM_MARGIN,
        BUTTON_WIDTH,
        BUTTON_HEIGHT,
        COUNT_MIN_WIDTH,
        LIST_MAX_BODY,
        JUMP_LIST_MAX_BODY,
        NOTICE_MIN_BODY,
    ];
    for dpi in [96, 120, 144, 168, 192, 216, 240, 288, 312, 336, 360, 384] {
        for value in anchors {
            let physical = dip(value, dpi);
            assert!(
                physical >= value,
                "{value} 在 dpi={dpi} 下反而缩小：{physical}"
            );
            assert_eq!(
                undip(physical, dpi),
                value,
                "{value} 经 dpi={dpi} 往返后变成 {}",
                undip(physical, dpi)
            );
        }
    }
    // 低于 96 的 DPI 一律按 96 处理：不能把控件缩到设计稿以下。
    for dpi in [0, 48, 72, 95] {
        assert_eq!(dip(100, dpi), 100, "dpi={dpi} 应当被夹到 96 下限");
        assert_eq!(undip(100, dpi), 100, "dpi={dpi} 的反向换算没有按 96 处理");
    }
}

#[test]
fn visible_row_cap_and_list_height_follow_the_scaled_row_height() {
    // 行高按 DPI 放大后，钉住的可见行数应当在各档 DPI 上保持一致；
    // 若换算口径不一致，200% 屏上会莫名其妙少两三行。
    for dpi in SCALES {
        let row = row_height(dpi);
        let cap = visible_row_cap(row, dpi, LIST_MAX_BODY);
        assert!(cap >= 1, "dpi={dpi} 行高 {row} 下可见行上限为 {cap}");
        // 参照档（100%）钉住的行数，在其它 DPI 上必须一样：行高与行区上限吃的是同一套
        // `dip` 换算，任何一侧口径不同就会让用户在 200% 屏上少看见两三行。
        let reference = visible_row_cap(row_height(96), 96, LIST_MAX_BODY);
        assert_eq!(
            cap, reference,
            "dpi={dpi} 的可见行上限与 100% 档不一致（{cap} vs {reference}）"
        );
        // 不可筛的列表按行数收，不能一上来就顶到上限留一段死白；
        // 可筛的那一款行区有空态下限，三行时按下限走（见下面 0 条那一档）。
        let three = list_height(3, row, false, dpi, LIST_MAX_BODY);
        assert_eq!(
            three,
            3 * row + dip(LIST_PAD_Y, dpi) * 2,
            "dpi={dpi} 三行的高度不对"
        );
        let three_filtered = list_height(3, row, true, dpi, LIST_MAX_BODY);
        assert!(
            three_filtered >= dip(NOTICE_MIN_BODY, dpi),
            "dpi={dpi} 可筛列表三行时低于空态下限：{three_filtered}"
        );
        // 筛到 0 条时行区要落到空态下限。
        let empty = list_height(0, row, true, dpi, LIST_MAX_BODY);
        assert!(
            empty >= dip(NOTICE_MIN_BODY, dpi),
            "dpi={dpi} 空列表的行区低于空态下限：{empty}"
        );
        // 超过上限就钉住，并且由 `WS_VSCROLL` 出滚动条。
        let many = list_height(20_000, row, true, dpi, LIST_MAX_BODY);
        assert!(
            many >= cap * row,
            "dpi={dpi} 行区上限低于可见行数：{many} < {}",
            cap * row
        );
    }
}
