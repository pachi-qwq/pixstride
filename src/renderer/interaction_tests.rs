//! 显示方向的屏幕像素证据：镜像与 180° 之后，屏幕上每个像素必须来自对应位置的源纹素。
//!
//! 这不是"某个字段被改过"的检查：走正式绘制路径（`draw_content` + `target_pixels`）读出真实
//! Render Target，再与**按定义手写的**坐标表逐位比对，期望表不调用被测换算函数。
//!
//! 为什么客户区取 16×16 而不是贴着图片的 4×3：DXGI 的 Back Buffer 有尺寸下限，
//! `resize_resources(4, 3)` 不会给出可按 4×3 线性索引的回读缓冲，第一版就是栽在这里
//! （它假设缓冲宽度等于客户区宽度，于是第二行读到的是第一行的续字节）。这里让图片在 1:1
//! 下居中落在手算的整数偏移上，每个显示像素精确对应一个源纹素中心，不含插值歧义。

use super::*;
use crate::image::gif_tests::Directory;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
};
use windows::core::w;

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: 隐藏 STATIC 窗口由本测试线程创建，Renderer 及其 GPU 引用先于 guard 析构。
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// 源图 4×3，每个纹素一个互不相同的亮度。选灰阶是因为源缓冲与回读之间存在 R/B 次序换算，
/// 灰阶让这个次序不参与判定。
const SOURCE_W: u32 = 4;
const SOURCE_H: u32 = 3;
const SOURCE_TEXELS: usize = (SOURCE_W * SOURCE_H) as usize;
/// 客户区取正方形且明显大于画面块，既避开 Back Buffer 的尺寸下限，又留下可判定的背景边界。
const CLIENT: u32 = 16;
/// 1:1 下画面块左上角 = `floor((客户区 - 显示尺寸) / 2)`，这四种朝向都是 (6,6)。
/// 数由测试按定义自己算，不调用被测的几何函数。
const BLOCK_LEFT: u32 = (CLIENT - SOURCE_W) / 2;
const BLOCK_TOP: u32 = (CLIENT - SOURCE_H) / 2;

fn source_level(index: u8) -> u8 {
    (10 + 20 * u16::from(index)) as u8
}

fn renderer_with_image(
    image: &Arc<DecodedImage>,
) -> Result<(Window, crate::app::WakeEvent, Arc<Shared>, Renderer)> {
    let (shared, wake) = crate::app::tests::test_shared()?;
    // SAFETY: STATIC 为系统类，不携带外部指针；窗口隐藏，只由本线程拥有并在 Renderer 之后销毁。
    let window = Window(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("view orientation pixels"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            64,
            48,
            None,
            None,
            None,
            None,
        )
    }?);
    let mut renderer = Renderer::new(window.0, &shared, Instant::now())?;
    // 与 view_tests 同一时序：第一次绑定用的是 Swap Chain 的 HWND 初始尺寸，
    // 必须再调一次才真的 ResizeBuffers 到本专项的客户区。
    renderer.resize_resources(1, 1, false, &shared)?;
    shared.resize(CLIENT, CLIENT);
    renderer.resize_resources(CLIENT, CLIENT, false, &shared)?;
    shared.set_image_generation(1);
    renderer.upload_image(Arc::clone(image), true, &shared)?;
    renderer.selection_generation = Some(1);
    shared.activate_view(1, (image.width, image.height), ViewOrientation::IDENTITY);
    shared.set_view_mode(crate::app::ViewMode::NativePixels);
    Ok((window, wake, shared, renderer))
}

/// 回读一个像素的**完整四通道**（BGRA 存储）。这里返回整个 tuple 而不是某一个通道：
/// 本分支出过"只比一个通道"的漏判（只坏 G 通道的旧版照样绿），所以判定单位就是 RGBA 全等。
/// 灰阶源让 R/B 次序不参与判定，这是有意的——本用例要钉的是方向与轴向，不是色序。
fn pixel_at(actual: &[u8], x: u32, y: u32) -> [u8; 4] {
    let pixel = &actual[(((y * CLIENT + x) * 4) as usize)..][..4];
    let mut out = [0u8; 4];
    out.copy_from_slice(pixel);
    assert_eq!(
        out[0], out[2],
        "灰阶回读被换了色序 pixel=({x},{y}) got={out:?}"
    );
    out
}

/// 某个源纹素应当显示成的完整 RGBA 值（不透明灰阶：三通道同值 + alpha 255）。
fn rgba_of_texel(index: u8) -> [u8; 4] {
    let level = source_level(index);
    [level, level, level, 255]
}

/// 一步要施加的显示操作（作用在**当前**方向之上，与按键顺序一致）。
#[derive(Clone, Copy, Debug)]
enum Key {
    /// 顺时针 90° 一次。两次就是 180°，四次回到恒等。
    Rotate,
    /// 水平镜像一次（对合运算）。
    Flip,
    /// 视图复位（0 键），把方向放回恒等。D4 非交换，所以"先镜像再转"与"先转再镜像"
    /// 必须各自从恒等起步比对；没有这一步，后一条用例测的就是前一条的残留状态。
    Reset,
}

/// 标签、这一步新按的键、旋转后的**显示**宽高、源纹素表（按行优先的显示顺序展开）。
/// 显示宽重要显式给：90°/270° 之后块是 3×4 而不是 4×3，行跨度跟着变，
/// 拿源图尺寸去索引期望表就会把两行读成一行。
type OrientationStep = (&'static str, &'static [Key], (u32, u32), Texels);
type Texels = [u8; SOURCE_TEXELS];

/// 八个显示方向里 D4 的这六种按键组合，屏幕上每个像素必须来自对应位置的源纹素。
///
/// 源网格与期望表（行优先，数字是源纹素编号；90°/270° 的块是 3 宽 4 高）：
/// ```text
/// 源 4×3     0  1  2  3        恒等   [0,1,2,3,  4,5,6,7,  8,9,10,11]   4×3
///            4  5  6  7        镜像H  [3,2,1,0,  7,6,5,4,  11,10,9,8]   4×3
///            8  9 10 11        R 一次 [8,4,0,    9,5,1,    10,6,2,   11,7,3]  3×4
///                               R 两次 [11,10,9,8, 7,6,5,4,  3,2,1,0]   4×3
///                               R 三次 [3,7,11,   2,6,10,    1,5,9,    0,4,8]  3×4
///                               H 再 R [11,7,3,   10,6,2,    9,5,1,    8,4,0]  3×4
///                               R 再 H [0,4,8,    1,5,9,     2,6,10,   3,7,11] 3×4
/// ```
/// 读法：180° 是行列都反；水平镜像只反列；顺时针 90° 把源图左列自下而上抬成显示顶行
/// （`new[r][c] = old[H-1-c][r]`）；先镜像再旋转与先旋转再镜像不同——D4 非交换，
/// 这两行同时绿才证明按键顺序真的作用在"当前画面"上。
///
/// 这一支为什么值得逐位钉：`VSTile`/`VSTileArray` 用同一个 `corner` 同时插值 position 与 uv，
/// 而 90°/270° 要求 uv 的两根轴跟着交换。上一轮没有交换开关时，接上 R 实测得到
/// `173 200 227 / 123 150 177 / …`——整块画面被按轴转置混合（期望 170 的位置读到 173），
/// 那是表示上限而不是接线遗漏。现在 shader 按 `swap_uv` 对 uv 取 `corner.yx`，
/// 所以这里读到的必须逐位等于上表，而不是"看起来转了"。
#[test]
fn orientation_reaches_the_screen_as_reordered_pixels() -> Result<()> {
    let dir = Directory::new()?;
    let path = dir.0.join("view-orientation.bmp");
    std::fs::write(&path, b"view-orientation-fixture")?;
    let pixels: Vec<u8> = (0..SOURCE_TEXELS as u32)
        .flat_map(|index| {
            let level = source_level(index as u8);
            [level, level, level, 255]
        })
        .collect();
    let image = Arc::new(DecodedImage {
        source: SourceIdentity::read(&path)?,
        width: SOURCE_W,
        height: SOURCE_H,
        stride: SOURCE_W * 4,
        format: PixelFormat::Bgra8Premultiplied,
        pixels,
        animation_poster: None,
        _charge: None,
    });
    let image_levels: Vec<u8> = (0..SOURCE_TEXELS as u8).map(source_level).collect();
    let (_window, _wake, shared, renderer) = renderer_with_image(&image)?;

    let steps: [OrientationStep; 9] = [
        ("恒等", &[], (4, 3), [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
        (
            "H 水平镜像",
            &[Key::Flip],
            (4, 3),
            [3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8],
        ),
        (
            "H 两次回到恒等",
            &[Key::Flip],
            (4, 3),
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        ),
        // 顺时针 90°：源图左列自下而上变成显示顶行。这一支是 swap_uv 的直接证据。
        (
            "R 一次 90°",
            &[Key::Rotate],
            (3, 4),
            [8, 4, 0, 9, 5, 1, 10, 6, 2, 11, 7, 3],
        ),
        (
            "R 两次 180°",
            &[Key::Rotate],
            (4, 3),
            [11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
        ),
        // 第三次按下 R 等于逆时针 90°：与 Shift+R 同一个方向，这里按顺序按键到达它。
        (
            "R 三次 270°",
            &[Key::Rotate],
            (3, 4),
            [3, 7, 11, 2, 6, 10, 1, 5, 9, 0, 4, 8],
        ),
        (
            "R 四次回到恒等",
            &[Key::Rotate],
            (4, 3),
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        ),
        // D4 非交换：先镜像再转，与先转再镜像必须给出不同的画面。
        (
            "H 再 R",
            &[Key::Reset, Key::Flip, Key::Rotate],
            (3, 4),
            [11, 7, 3, 10, 6, 2, 9, 5, 1, 8, 4, 0],
        ),
        (
            "R 再 H",
            &[Key::Reset, Key::Rotate, Key::Flip],
            (3, 4),
            [0, 4, 8, 1, 5, 9, 2, 6, 10, 3, 7, 11],
        ),
    ];
    let mut matched = 0usize;
    for (label, keys, display, table) in steps {
        for key in keys {
            match key {
                Key::Rotate => shared.rotate_view(true),
                Key::Flip => shared.flip_view(),
                // 复位会把模式一并带回"适应窗口"（0 键本来就这么定义），
                // 而本用例的前提是 1:1 下每个显示像素对一个源纹素，所以复位后立刻设回原像素模式。
                // 漏掉这一步的话画面会被 Fit 放大，读到的就是插值中间灰度而不是源纹素——
                // 实测红在 "H 再 R 之后显示像素 (0,0) 应显示源纹素 11（亮度 230），实际 157"。
                Key::Reset => {
                    shared.reset_view();
                    shared.set_view_mode(crate::app::ViewMode::NativePixels);
                }
            }
        }
        let snapshot = shared.current_snapshot();
        assert_eq!(
            (snapshot.width, snapshot.height),
            (CLIENT, CLIENT),
            "{label}：客户区不是预期的 {CLIENT}×{CLIENT}"
        );
        renderer.draw_content(&snapshot)?;
        let actual = renderer.target_pixels()?;
        assert_eq!(
            actual.len(),
            (CLIENT * CLIENT * 4) as usize,
            "{label}：回读缓冲 {:#x} 字节与客户区尺寸不符，下面按 CLIENT 索引的假设不成立",
            actual.len(),
        );
        let (display_w, display_h) = display;
        assert_eq!(
            (display_w * display_h) as usize,
            SOURCE_TEXELS,
            "{label}：期望表的尺寸与源图不符"
        );
        for dy in 0..display_h {
            for dx in 0..display_w {
                let at = (dy * display_w + dx) as usize;
                let want = rgba_of_texel(table[at]);
                let got = pixel_at(&actual, BLOCK_LEFT + dx, BLOCK_TOP + dy);
                assert_eq!(
                    got, want,
                    "{label} 之后显示像素 ({dx},{dy}) 应逐通道等于源纹素 {} 的 RGBA {want:?}，实际 {got:?}",
                    table[at],
                );
                matched += 1;
            }
        }
        // 画面块左上一格必须是棋盘底色：证明上面读到的块确实落在手算的偏移上，
        // 而不是整幅都被图片盖住导致"读哪儿都对"。
        let outside = pixel_at(&actual, BLOCK_LEFT - 1, BLOCK_TOP);
        assert!(
            !image_levels.contains(&outside[0]),
            "{label}：块外像素亮度 {} 落在源图亮度集合里，画面块的位置/尺寸假设不成立",
            outside[0]
        );
        // 块外那一格必须**是不透明的棋盘**：alpha 为 0 意味着混合状态被动过，
        // 那是方向改动不该触碰的东西。
        assert_eq!(
            outside[3], 255,
            "{label}：块外像素 alpha={}，棋盘背景不该随方向改变混合状态",
            outside[3]
        );
    }
    // 缩放锚点在旋转态下也必须咬住同一个源纹素：先转到 90°，读出锚点那一格的纹素，
    // 再切最近邻（消除插值，让"锚点没漂"成为可逐位判定的事）并以该格中心为锚放大 2 倍。
    // 锚点漂了的话，这里读到的会是邻格纹素——而 CPU 几何层的
    // `zoom_anchor_and_resize_hold_the_rotated_picture_still` 只看数字，看不到画上去的东西。
    shared.reset_view();
    shared.set_view_mode(crate::app::ViewMode::NativePixels);
    shared.rotate_view(true);
    let anchor_texel = 5; // 90° 表 row1 = [9,5,1] 的中格，屏幕坐标 (7,7)
    let anchor_pixel = rgba_of_texel(anchor_texel);
    let before = renderer.target_pixels()?;
    assert_eq!(
        pixel_at(&before, 7, 7),
        anchor_pixel,
        "旋转后放大前，锚点格就不是预期的纹素，下面那条锚点断言无从谈起"
    );
    drop(before);
    shared.toggle_sampling();
    shared.zoom_at(2.0, (7.5, 7.5));
    let zoomed = shared.current_snapshot();
    renderer.draw_content(&zoomed)?;
    let actual = renderer.target_pixels()?;
    assert_eq!(
        actual.len(),
        (CLIENT * CLIENT * 4) as usize,
        "锚点复查时回读缓冲尺寸不符：{:#x}",
        actual.len()
    );
    assert_eq!(
        pixel_at(&actual, 7, 7),
        anchor_pixel,
        "以屏幕 (7.5,7.5) 为锚放大 2 倍之后，锚点格里已不是原来那个源纹素"
    );
    matched += 1;
    println!(
        "VIEW orientation pixels={matched} cases={} orientations=\"identity,mirror,mirror^2,90,180,270,360,mirror+90,90+mirror\" source={SOURCE_W}x{SOURCE_H} client={CLIENT}x{CLIENT} block=({BLOCK_LEFT},{BLOCK_TOP}) uv_axis_swap=shader rotated_zoom_anchor=texel{anchor_texel}",
        steps.len(),
    );
    drop(renderer);
    Ok(())
}

/// 回读缓冲里 `[left,top)` 到 `(right,bottom)` 的灰阶（三通道相同），按行优先展开。
/// `width` 必须显式传入：这个用例要读的不是 `CLIENT`，把行宽写死就又犯第一版那个错。
fn levels(actual: &[u8], width: u32, rect: (u32, u32, u32, u32)) -> Vec<u8> {
    let mut out = Vec::new();
    for y in rect.1..rect.3 {
        for x in rect.0..rect.2 {
            let pixel = &actual[(((y * width + x) * 4) as usize)..][..4];
            assert_eq!(
                pixel[0], pixel[2],
                "灰阶回读被换了色序 pixel=({x},{y}) got={pixel:?}"
            );
            out.push(pixel[0]);
        }
    }
    out
}

/// N 键的两端都要有证据：放大时两种取样**必须**画出不同像素（否则切换是空的），
/// 1:1 时**必须**逐字节相同（否则切换动到了不该动的东西）。
///
/// 2×2 源图放大 4 倍后，双线性会在纹素边界算出源图里不存在的中间灰度，最近邻只会复制原纹素；
/// 1:1 时屏幕像素中心正对纹素中心，两者读到同一个纹素。默认那张双线性采样器是历史对象本身，
/// 因此第二条也就是"默认路径没被改动"的像素级证明。
#[test]
fn nearest_sampling_differs_when_magnified_and_matches_at_one_to_one() -> Result<()> {
    let dir = Directory::new()?;
    let path = dir.0.join("view-sampler.bmp");
    std::fs::write(&path, b"view-sampler-fixture")?;
    let source_levels = [20u8, 90, 160, 230];
    let pixels: Vec<u8> = source_levels
        .iter()
        .flat_map(|level| [*level, *level, *level, 255])
        .collect();
    let image = Arc::new(DecodedImage {
        source: SourceIdentity::read(&path)?,
        width: 2,
        height: 2,
        stride: 8,
        format: PixelFormat::Bgra8Premultiplied,
        pixels,
        animation_poster: None,
        _charge: None,
    });
    let (_window, _wake, shared, mut renderer) = renderer_with_image(&image)?;
    assert!(
        !shared.current_snapshot().nearest,
        "默认必须仍是双线性：取样模式只能由 N 改"
    );

    // 放大 4 倍：画面占客户区 [2,10)×[2,10)，四周是棋盘背景，只比内部 64 个像素。
    shared.resize(12, 12);
    shared.zoom_at(4.0, (6.0, 6.0));
    renderer.resize_resources(12, 12, false, &shared)?;
    renderer.draw_content(&shared.current_snapshot())?;
    let bilinear = levels(&renderer.target_pixels()?, 12, (2, 2, 10, 10));
    assert!(
        shared.toggle_sampling(),
        "第一次按 N 必须进入最近邻，返回值就是当前档"
    );
    renderer.draw_content(&shared.current_snapshot())?;
    let nearest = levels(&renderer.target_pixels()?, 12, (2, 2, 10, 10));

    let close = |a: u8, b: u8| (i32::from(a) - i32::from(b)).abs() <= 2;
    let differing = bilinear
        .iter()
        .zip(&nearest)
        .filter(|(a, b)| !close(**a, **b))
        .count();
    // 双线性里"源图不存在的灰度"数量：这就是它真在插值的证据。
    let interpolated = bilinear
        .iter()
        .filter(|level| !source_levels.iter().any(|c| close(**level, *c)))
        .count();
    // 最近邻必须只产出源图里有的灰度，一个外来值都没有。
    let foreign = nearest
        .iter()
        .filter(|level| !source_levels.iter().any(|c| close(**level, *c)))
        .count();
    assert_eq!(bilinear.len(), 64);
    assert_eq!(nearest.len(), 64);
    assert!(
        differing >= 4,
        "两种取样在 4× 放大下几乎重合，说明切换根本没生效：differing={differing}"
    );
    assert!(
        interpolated > 0,
        "双线性没产生源图里不存在的中间灰度，说明它没在插值：interpolated={interpolated}"
    );
    assert_eq!(
        foreign, 0,
        "最近邻产出了源图里不存在的灰度，说明绑上的不是点采样：foreign={foreign}"
    );

    // 1:1：屏幕像素中心正对纹素中心，不透明图的回读必须逐字节相同。
    assert!(!shared.toggle_sampling(), "再按一次 N 回到双线性");
    shared.set_view_mode(crate::app::ViewMode::NativePixels);
    shared.resize(6, 6);
    renderer.resize_resources(6, 6, false, &shared)?;
    let plain = shared.current_snapshot();
    assert!(!plain.nearest && (plain.width, plain.height) == (6, 6));
    renderer.draw_content(&plain)?;
    let at_one_to_one = renderer.target_pixels()?;
    assert!(shared.toggle_sampling());
    let turned = shared.current_snapshot();
    assert!(turned.nearest, "标题栏之外还得能被读出来：切换要进快照");
    renderer.draw_content(&turned)?;
    let at_one_to_one_nearest = renderer.target_pixels()?;
    assert_eq!(
        at_one_to_one, at_one_to_one_nearest,
        "不透明图 1:1 时两种取样出现像素差异，说明默认那张被动过了"
    );
    println!(
        "VIEW sampler magnified_pixels=64 differing={differing} bilinear_interpolated={interpolated} nearest_foreign={foreign} one_to_one_identical_bytes={}",
        at_one_to_one.len(),
    );
    drop(renderer);
    Ok(())
}
