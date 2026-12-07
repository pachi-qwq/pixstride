//! 把视口映射到金字塔层和逻辑 Tile；不访问文件或 GPU，可独立验证边界与内存上限。

use super::cache::Plan;
use crate::{app::RenderSnapshot, view_transform::ViewTransform};

/// 一次视口需求最多 24 块；过多时选择更粗一层，而不是无界扩展工作队列。
pub(crate) const MAX_VISIBLE: usize = 24;

/// 每块只画一次，缺块时用预览对应的 UV，避免透明图片与底层预览重复混合。
pub(crate) struct Piece {
    pub(crate) id: usize,
    pub(crate) rect: [f32; 4],
    pub(crate) preview_uv: [f32; 4],
}

/// 使用已校验的预览索引计算可见区域；零窗口或图像完全移出视口时返回空列表。
pub(crate) fn pieces(plan: &Plan, snapshot: &RenderSnapshot, preview: usize) -> Vec<Piece> {
    let Some(view) = ViewTransform::oriented(
        (plan.size.width, plan.size.height),
        (snapshot.width, snapshot.height),
        snapshot.view_mode,
        snapshot.zoom,
        snapshot.pan,
        snapshot.orientation,
    ) else {
        return Vec::new();
    };
    let iw = f64::from(plan.size.width);
    let ih = f64::from(plan.size.height);
    let Some([left, top, right, bottom]) = view.visible_image_rect() else {
        return Vec::new();
    };
    let scale = view.scale;
    let initial = (-scale.log2()).floor().max(0.0) as usize;
    let mut level = initial.min(plan.levels.len() - 1);
    loop {
        let l = &plan.levels[level];
        let step = 2f64.powi(level as i32);
        let span = f64::from(plan.edge) * step;
        let x0 = (left / span).floor() as u32;
        let y0 = (top / span).floor() as u32;
        let x1 = ((right / span).ceil() as u32).min(l.columns);
        let y1 = ((bottom / span).ceil() as u32).min(l.rows);
        if u64::from(x1 - x0) * u64::from(y1 - y0) > MAX_VISIBLE as u64
            && level + 1 < plan.levels.len()
        {
            level += 1;
            continue;
        }
        let p = &plan.tiles[preview];
        let mut result = Vec::new();
        for y in y0..y1 {
            for x in x0..x1 {
                let id = l.first + (y * l.columns + x) as usize;
                let t = &plan.tiles[id];
                let a = f64::from(x) * span;
                let b = f64::from(y) * span;
                let c = (a + f64::from(t.width) * step).min(iw);
                let d = (b + f64::from(t.height) * step).min(ih);
                result.push(Piece {
                    id,
                    rect: view.ndc_rect([a, b, c, d]),
                    preview_uv: [
                        (1.0 + a / iw * f64::from(p.width)) as f32 / (p.width + 2) as f32,
                        (1.0 + b / ih * f64::from(p.height)) as f32 / (p.height + 2) as f32,
                        (1.0 + c / iw * f64::from(p.width)) as f32 / (p.width + 2) as f32,
                        (1.0 + d / ih * f64::from(p.height)) as f32 / (p.height + 2) as f32,
                    ],
                });
            }
        }
        return result;
    }
}

/// 沿最近平移方向在视口外沿再加一圈预测瓦片；返回顺序就是权重（越靠前越该先读先传）。
///
/// `direction` 用瓦片网格坐标表示，分量为 -1/0/1；`(0, 0)` 表示没有方向信号，此时不预取，
/// 调用方因此可以原样保持"只读视口"的旧行为。候选只取外沿一格：前侧边权重最高，
/// 斜前方角次之，侧向边最低，背后方向直接丢弃。
pub(crate) fn prefetch(
    plan: &Plan,
    pieces: &[Piece],
    direction: (i32, i32),
    limit: usize,
) -> Vec<usize> {
    if pieces.is_empty() || (direction.0 == 0 && direction.1 == 0) || limit == 0 {
        return Vec::new();
    }
    // 同一视口的所有 Piece 来自同一层，可以直接用第一块定位层与网格。
    let level = &plan.levels[plan.tiles[pieces[0].id].level as usize];
    let (mut x0, mut x1, mut y0, mut y1) = (u32::MAX, 0u32, u32::MAX, 0u32);
    for piece in pieces {
        let tile = &plan.tiles[piece.id];
        x0 = x0.min(tile.x);
        x1 = x1.max(tile.x + 1);
        y0 = y0.min(tile.y);
        y1 = y1.max(tile.y + 1);
    }
    let mut candidates: Vec<(u32, usize)> = Vec::new();
    for y in y0.saturating_sub(1)..=y1.min(level.rows) {
        for x in x0.saturating_sub(1)..=x1.min(level.columns) {
            let outside_x = x < x0 || x >= x1;
            let outside_y = y < y0 || y >= y1;
            // 只考虑外沿一格，视口内部的瓦片由 pieces 自己负责。
            if !(outside_x || outside_y) || x >= level.columns || y >= level.rows {
                continue;
            }
            let edge_x = if x < x0 {
                -1
            } else if x >= x1 {
                1
            } else {
                0
            };
            let edge_y = if y < y0 {
                -1
            } else if y >= y1 {
                1
            } else {
                0
            };
            let score = edge_x * direction.0 + edge_y * direction.1;
            if score <= 0 {
                continue;
            }
            // 同分时离视口框越近越优先，避免角落候选插到正前方之前。
            let gap_x = if x < x0 {
                x0 - x
            } else if x >= x1 {
                x - x1 + 1
            } else {
                0
            };
            let gap_y = if y < y0 {
                y0 - y
            } else if y >= y1 {
                y - y1 + 1
            } else {
                0
            };
            let weight = (score as u32 * 16).saturating_sub(gap_x + gap_y);
            candidates.push((weight, level.first + (y * level.columns + x) as usize));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    candidates.dedup_by(|a, b| a.1 == b.1);
    candidates
        .into_iter()
        .map(|(_, id)| id)
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{RequestOrigin, ViewMode, ViewOrientation},
        large::stream::StreamSize,
    };
    #[test]
    fn viewport_is_bounded_and_native_pan_reaches_edges() {
        let plan = Plan::new(
            StreamSize {
                width: 48000,
                height: 32000,
            },
            1024,
        )
        .unwrap();
        let preview = plan
            .levels
            .iter()
            .find(|l| l.columns == 1 && l.rows == 1)
            .unwrap()
            .first;
        let mut s = RenderSnapshot {
            sequence: 0,
            texture_index: 0,
            width: 1100,
            height: 760,
            requested_at: std::time::Instant::now(),
            request_origin: RequestOrigin::Paint,
            view_mode: ViewMode::Fit,
            zoom: 1.0,
            pan: (0.0, 0.0),
            orientation: ViewOrientation::IDENTITY,
            nearest: false,
        };
        let fit = pieces(&plan, &s, preview);
        assert!(!fit.is_empty() && fit.len() <= MAX_VISIBLE);
        assert!(fit.iter().all(|p| plan.tiles[p.id].level >= 5));
        s.view_mode = ViewMode::NativePixels;
        let center = pieces(&plan, &s, preview);
        assert!(center.iter().all(|p| plan.tiles[p.id].level == 0));
        s.pan = (23450.0, 15620.0);
        assert!(pieces(&plan, &s, preview).iter().any(|p| p.id == 0));
        s.pan = (-23450.0, -15620.0);
        let edge = pieces(&plan, &s, preview);
        assert!(edge.iter().any(|p| {
            let t = &plan.tiles[p.id];
            t.x == 46 && t.y == 31
        }));
        s.width = 0;
        assert!(pieces(&plan, &s, preview).is_empty());
    }

    #[test]
    fn shared_geometry_matches_tile_rects_and_reaches_all_four_corners() {
        let plan = Plan::new(
            StreamSize {
                width: 2049,
                height: 1025,
            },
            512,
        )
        .unwrap();
        let preview = plan
            .levels
            .iter()
            .find(|l| l.columns == 1 && l.rows == 1)
            .unwrap()
            .first;
        let mut s = RenderSnapshot {
            sequence: 0,
            texture_index: 0,
            width: 401,
            height: 301,
            requested_at: std::time::Instant::now(),
            request_origin: RequestOrigin::Paint,
            view_mode: ViewMode::NativePixels,
            zoom: 1.0,
            pan: (0.0, 0.0),
            orientation: ViewOrientation::IDENTITY,
            nearest: false,
        };
        // NativePixels 的独立公式：offset=(-824,-362)+pan；四角分别对齐客户区边缘。
        for (pan, corner) in [
            ((824.0, 362.0), (0, 0)),
            ((-824.0, 362.0), (4, 0)),
            ((824.0, -362.0), (0, 2)),
            ((-824.0, -362.0), (4, 2)),
        ] {
            s.pan = pan;
            let parts = pieces(&plan, &s, preview);
            assert!(!parts.is_empty() && parts.len() <= MAX_VISIBLE);
            assert!(parts.iter().any(|p| {
                let tile = &plan.tiles[p.id];
                tile.level == 0 && (tile.x, tile.y) == corner
            }));
            for p in parts {
                let tile = &plan.tiles[p.id];
                let x = f64::from(tile.x * 512) - 824.0 + pan.0;
                let y = f64::from(tile.y * 512) - 362.0 + pan.1;
                let expected = [
                    (2.0 * x / 401.0 - 1.0) as f32,
                    (1.0 - 2.0 * y / 301.0) as f32,
                    (2.0 * (x + f64::from(tile.width)) / 401.0 - 1.0) as f32,
                    (1.0 - 2.0 * (y + f64::from(tile.height)) / 301.0) as f32,
                ];
                assert_eq!(p.rect, expected);
                assert!(
                    p.preview_uv
                        .iter()
                        .all(|n| n.is_finite() && *n >= 0.0 && *n <= 1.0)
                );
            }
        }
        s.view_mode = ViewMode::Fit;
        s.pan = (0.0, 0.0);
        for z in [0.01, 0.5, 1.0, 2.0, 64.0] {
            s.zoom = z;
            let p = pieces(&plan, &s, preview);
            assert!(!p.is_empty() && p.len() <= MAX_VISIBLE);
            assert!(p.iter().all(|t| t.rect.into_iter().all(f32::is_finite)));
        }
        s.zoom = f64::NAN;
        assert!(pieces(&plan, &s, preview).is_empty());
    }

    /// 用 48000×32000 的原生像素视口做预取断言：网格框固定为列 [22,24)、行 [15,16)。
    fn native_grid() -> (Plan, Vec<Piece>, usize) {
        let plan = Plan::new(
            StreamSize {
                width: 48000,
                height: 32000,
            },
            1024,
        )
        .unwrap();
        let preview = plan
            .levels
            .iter()
            .find(|l| l.columns == 1 && l.rows == 1)
            .unwrap()
            .first;
        let s = RenderSnapshot {
            sequence: 0,
            texture_index: 0,
            width: 1100,
            height: 760,
            requested_at: std::time::Instant::now(),
            request_origin: RequestOrigin::Paint,
            view_mode: ViewMode::NativePixels,
            zoom: 1.0,
            pan: (0.0, 0.0),
            orientation: ViewOrientation::IDENTITY,
            nearest: false,
        };
        let parts = pieces(&plan, &s, preview);
        assert_eq!(parts.len(), 2);
        (plan, parts, preview)
    }

    #[test]
    fn prefetch_without_direction_reads_viewport_only() {
        let (plan, parts, _) = native_grid();
        assert!(prefetch(&plan, &parts, (0, 0), 8).is_empty());
        assert!(prefetch(&plan, &[], (1, 0), 8).is_empty());
        assert!(prefetch(&plan, &parts, (1, 0), 0).is_empty());
    }

    #[test]
    fn prefetch_follows_pan_axis_and_leading_edge_only() {
        let (plan, parts, _) = native_grid();
        let grid = |id: usize| (plan.tiles[id].x, plan.tiles[id].y);
        for piece in &parts {
            assert_eq!(plan.tiles[piece.id].level, 0);
        }
        // 向右推进：只在 x=24 这一列取候选，正对视口的那行权重最高，上下角次之。
        let right = prefetch(&plan, &parts, (1, 0), 8);
        assert_eq!(
            right.iter().map(|id| grid(*id)).collect::<Vec<_>>(),
            vec![(24, 15), (24, 14), (24, 16)]
        );
        // 回头：候选换到 x=21 列，不会与视口重叠。
        let left = prefetch(&plan, &parts, (-1, 0), 8);
        assert_eq!(
            left.iter().map(|id| grid(*id)).collect::<Vec<_>>(),
            vec![(21, 15), (21, 14), (21, 16)]
        );
        // 向下：候选落在 y=16 行，正对视口的两列在前，左右角靠后。
        let down = prefetch(&plan, &parts, (0, 1), 8);
        assert_eq!(
            down.iter().map(|id| grid(*id)).collect::<Vec<_>>(),
            vec![(22, 16), (23, 16), (21, 16), (24, 16)]
        );
        // 视口内部的瓦片永不出现在预取结果里。
        let visible: Vec<usize> = parts.iter().map(|p| p.id).collect();
        for direction in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1)] {
            assert!(
                prefetch(&plan, &parts, direction, 8)
                    .iter()
                    .all(|id| !visible.contains(id))
            );
        }
    }

    #[test]
    fn prefetch_weights_put_the_forward_corner_first_for_diagonal_pan() {
        let (plan, parts, _) = native_grid();
        // 斜向右下时 (24,16) 同时是前侧列与前侧行，点积权重最高；侧后方的角被直接过滤。
        let diagonal = prefetch(&plan, &parts, (1, 1), 8);
        assert_eq!(
            diagonal
                .iter()
                .map(|id| grid_of(&plan, *id))
                .collect::<Vec<_>>(),
            vec![(24, 16), (24, 15), (22, 16), (23, 16)]
        );
        // 预算截断只保留权重最高的候选。
        let top2 = prefetch(&plan, &parts, (1, 0), 2);
        assert_eq!(
            top2.iter()
                .map(|id| grid_of(&plan, *id))
                .collect::<Vec<_>>(),
            vec![(24, 15), (24, 14)]
        );
    }

    fn grid_of(plan: &Plan, id: usize) -> (u32, u32) {
        (plan.tiles[id].x, plan.tiles[id].y)
    }
}
