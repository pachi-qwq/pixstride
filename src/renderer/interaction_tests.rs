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
    shared.activate_view(1, (image.width, image.height));
    shared.set_view_mode(crate::app::ViewMode::NativePixels);
    Ok((window, wake, shared, renderer))
}

/// 回读缓冲按 `target_pixels` 的保证紧密打包（每行取 desc.Width*4），这里按客户区宽度取像素。
fn level_at(actual: &[u8], x: u32, y: u32) -> u8 {
    let pixel = &actual[(((y * CLIENT + x) * 4) as usize)..][..4];
    assert_eq!(
        pixel[0], pixel[2],
        "灰阶回读被换了色序 pixel=({x},{y}) got={pixel:?}"
    );
    assert_eq!(
        pixel[3], 255,
        "不透明图的 alpha 不该是 {}/255 pixel=({x},{y})",
        pixel[3]
    );
    pixel[0]
}

/// 一步要施加的显示操作（作用在**当前**方向之上，与按键顺序一致）。
#[derive(Clone, Copy, Debug)]
enum Key {
    /// 顺时针 90° 一次。两次就是 180°，四次回到恒等。
    Rotate,
    /// 水平镜像一次（对合运算）。
    Flip,
}

/// 标签、这一步新按的键、源纹素表（按行优先的显示顺序展开）。
type OrientationStep = (&'static str, &'static [Key], Texels);
type Texels = [u8; SOURCE_TEXELS];

/// 镜像与 180° 之后，屏幕上每个像素必须来自对应位置的源纹素。
///
/// 源网格与期望表（行优先，数字是源纹素编号）：
/// ```text
/// 源 4×3   0  1  2  3      恒等   [0,1,2,3,  4,5,6,7,  8,9,10,11]
///          4  5  6  7      180°   [11,10,9,8, 7,6,5,4,  3,2,1,0]
///          8  9 10 11      镜像H  [3,2,1,0,  7,6,5,4,  11,10,9,8]
///                          H+180  [8,9,10,11, 4,5,6,7,  0,1,2,3]
/// ```
/// 读法：180° 是行列都反；水平镜像只反列；先镜像再转 180° 等于只反行（竖直镜像）。
///
/// 为什么没有 90°/270°：`VSTile` 用同一个 `corner` 同时插值 position 与 uv，而 90°/270° 要求
/// uv 的两根轴跟着交换，两角矩形表达不出来。第一版把 90° 也写进来了，回读实测给出
/// `173 200 227 / 123 150 177 / …`——整块画面被按轴转置混合（期望 170 的位置读到 173），
/// 与"只是某个方向分支忘了接"完全不同。因此 R 键没接进生产分派，90°/270° 的正确性目前只在
/// CPU 几何层钉着（`view_transform.rs` 的 quad 与 EXIF 等价性测试）。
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
        gif_poster: None,
        _charge: None,
    });
    let image_levels: Vec<u8> = (0..SOURCE_TEXELS as u8).map(source_level).collect();
    let (_window, _wake, shared, renderer) = renderer_with_image(&image)?;

    let steps: [OrientationStep; 6] = [
        ("恒等", &[], [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
        (
            "H 水平镜像",
            &[Key::Flip],
            [3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8],
        ),
        (
            "H 两次回到恒等",
            &[Key::Flip],
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        ),
        (
            "R 两次 180°",
            &[Key::Rotate, Key::Rotate],
            [11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
        ),
        (
            "R 再两次回到恒等",
            &[Key::Rotate, Key::Rotate],
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        ),
        (
            "恒等下 H+180° 等于竖直镜像",
            &[Key::Flip, Key::Rotate, Key::Rotate],
            [8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3],
        ),
    ];
    let mut matched = 0usize;
    for (label, keys, table) in steps {
        for key in keys {
            match key {
                Key::Rotate => shared.rotate_view(true),
                Key::Flip => shared.flip_view(),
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
        for dy in 0..SOURCE_H {
            for dx in 0..SOURCE_W {
                let at = (dy * SOURCE_W + dx) as usize;
                let want = source_level(table[at]);
                let got = level_at(&actual, BLOCK_LEFT + dx, BLOCK_TOP + dy);
                assert_eq!(
                    got, want,
                    "{label} 之后显示像素 ({dx},{dy}) 应显示源纹素 {}（亮度 {want}），实际 {got}",
                    table[at],
                );
                matched += 1;
            }
        }
        // 画面块左上一格必须是棋盘底色：证明上面读到的块确实落在手算的偏移上，
        // 而不是整幅都被图片盖住导致"读哪儿都对"。
        let outside = level_at(&actual, BLOCK_LEFT - 1, BLOCK_TOP);
        assert!(
            !image_levels.contains(&outside),
            "{label}：块外像素亮度 {outside} 落在源图亮度集合里，画面块的位置/尺寸假设不成立"
        );
    }
    println!(
        "VIEW orientation pixels={matched} cases={} orientations=\"identity,mirror,mirror^2,180,180^2,mirror+180\" source={SOURCE_W}x{SOURCE_H} client={CLIENT}x{CLIENT} block=({BLOCK_LEFT},{BLOCK_TOP}) (90/270 excluded: uv axes need a swap the current quad representation cannot express)",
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
        gif_poster: None,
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
