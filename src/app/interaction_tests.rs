//! 视图交互的输入契约：虚拟键 → 动作这张表，以及表之后的状态真的被键改到了没有。
//!
//! 分三层写，缺一不可：
//! 1. 表本身是纯函数，逐条判定，含"哪些键**不该**有动作"；
//! 2. 键落到 `Shared` 之后的方向语义（群的性质、切图复位、缩放锚点不变性）；
//! 3. 真实 HWND 上走 `WM_KEYDOWN → WindowAction → Shared`，这样"键接上了"不是我读代码读出来的。
//!
//! 屏幕像素级的旋转证据在 `src/renderer/interaction_tests.rs`（回读正式绘制的 Render Target）。

use super::*;
use crate::i18n::TextKey;
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{
            VK_0, VK_1, VK_C, VK_DELETE, VK_F, VK_H, VK_HOME, VK_LEFT, VK_N, VK_NEXT, VK_O,
            VK_OEM_COMMA, VK_OEM_PERIOD, VK_PRIOR, VK_R, VK_RIGHT, VK_TAB,
        },
        WindowsAndMessaging::{SendMessageW, WM_KEYDOWN},
    },
};

/// 虚拟键码取法与 `src/window.rs` 一致：`VK` 包装的是 u16，调用点写成 `VK_R.0`。
fn vk(code: u16) -> u32 {
    u32::from(code)
}

#[test]
fn key_table_binds_orientation_keys_and_leaves_every_existing_key_alone() {
    // 既有键的语义一字未改（这几条同时是"重构键分派为纯函数"的回归护栏）。
    assert_eq!(
        window::key_action(vk(VK_LEFT.0), false, false, false),
        Some(WindowAction::Previous)
    );
    assert_eq!(
        window::key_action(vk(VK_RIGHT.0), true, false, true),
        Some(WindowAction::Next)
    );
    assert_eq!(
        window::key_action(vk(VK_F.0), false, true, true),
        Some(WindowAction::Fit)
    );
    assert_eq!(
        window::key_action(vk(VK_1.0), false, false, false),
        Some(WindowAction::NativePixels)
    );
    assert_eq!(
        window::key_action(vk(VK_0.0), false, false, false),
        Some(WindowAction::ResetView)
    );
    assert_eq!(
        window::key_action(vk(VK_HOME.0), false, false, false),
        Some(WindowAction::First)
    );
    assert_eq!(
        window::key_action(vk(VK_PRIOR.0), false, false, false),
        Some(WindowAction::PagePrevious)
    );
    assert_eq!(
        window::key_action(vk(VK_NEXT.0), false, false, false),
        Some(WindowAction::PageNext)
    );
    assert_eq!(
        window::key_action(vk(VK_O.0), true, false, false),
        Some(WindowAction::Open)
    );
    // Space 只在未按住 Ctrl 的首次按下时切换播放，自动重复不算。
    assert_eq!(
        window::key_action(0x20, false, false, false),
        Some(WindowAction::ToggleAnimation)
    );
    assert_eq!(window::key_action(0x20, false, false, true), None);

    // 新增的镜像键：H，且 Shift+H 与 H 同义（不给同一个动作编第二条语义）。
    assert_eq!(
        window::key_action(vk(VK_H.0), false, false, false),
        Some(WindowAction::FlipHorizontal)
    );
    assert_eq!(
        window::key_action(vk(VK_H.0), false, true, false),
        Some(WindowAction::FlipHorizontal)
    );

    // 旋转键：R 顺时针、Shift+R 逆时针。与 H 那条相反，这里 Shift **是**语义的一部分，
    // 两个方向必须是两个不同动作（写成同一个，下面第二条照样绿而用户已经失灵）。
    // 过去这里断言的是 None——因为 GPU 的 uv 表示画不出交换轴的旋转；`swap_uv` 接上之后
    // 这两条翻成正向验收，配套的像素证据在 renderer::d3d11::interaction_tests。
    assert_eq!(
        window::key_action(vk(VK_R.0), false, false, false),
        Some(WindowAction::RotateClockwise)
    );
    assert_eq!(
        window::key_action(vk(VK_R.0), false, true, false),
        Some(WindowAction::RotateCounterClockwise)
    );
    assert_ne!(
        window::key_action(vk(VK_R.0), false, false, false),
        window::key_action(vk(VK_R.0), false, true, false),
        "Shift+R 与 R 落到了同一个动作上"
    );

    // Ctrl+C 复制位图：只在按住 Ctrl 时成立，Shift 不参与，自动重复不触发。
    assert_eq!(
        window::key_action(vk(VK_C.0), true, false, false),
        Some(WindowAction::CopyImage)
    );
    assert_eq!(
        window::key_action(vk(VK_C.0), true, true, false),
        Some(WindowAction::CopyImage)
    );
    assert_eq!(window::key_action(vk(VK_C.0), true, false, true), None);
    // 没有 Ctrl 的裸 C 不得复制（那是文本框里的普通输入键）。
    assert_eq!(window::key_action(vk(VK_C.0), false, false, false), None);

    // N 切换取样模式：不区分 Shift，但不吃 Ctrl，也不吃自动重复。
    assert_eq!(
        window::key_action(vk(VK_N.0), false, false, false),
        Some(WindowAction::ToggleSampling)
    );
    assert_eq!(
        window::key_action(vk(VK_N.0), false, true, false),
        Some(WindowAction::ToggleSampling)
    );
    assert_eq!(window::key_action(vk(VK_N.0), true, false, false), None);
    assert_eq!(window::key_action(vk(VK_N.0), false, false, true), None);

    // Delete 只在"无修饰 + 首次按下"时成立：Ctrl/Shift 让给宿主，自动重复绝不允许
    // 按住一次就连着一串文件进回收站——这是本分支唯一有破坏性的按键，门槛必须最高。
    assert_eq!(
        window::key_action(vk(VK_DELETE.0), false, false, false),
        Some(WindowAction::DeleteImage)
    );
    assert_eq!(
        window::key_action(vk(VK_DELETE.0), true, false, false),
        None
    );
    assert_eq!(
        window::key_action(vk(VK_DELETE.0), false, true, false),
        None
    );
    assert_eq!(
        window::key_action(vk(VK_DELETE.0), false, false, true),
        None
    );
    // 菜单里的"移入回收站"必须与 Delete 是同一个动作（同一张语义表，不另造一套）。
    // 按文案键查而不是按数字 ID：ID 由表内位置推导，插一行就全体位移。
    assert_eq!(
        window::menu_action(TextKey::ContextRecycle),
        window::key_action(vk(VK_DELETE.0), false, false, false),
        "菜单的移入回收站与 Delete 不是同一个动作"
    );
    // 顺时针那项在右键九项里，直接对表；逆时针已挪到主菜单，这里只钉住按键侧的语义，
    // 并确认两个方向不是同一个动作（写成同一个，前一条断言照样绿）。
    assert_eq!(
        window::menu_action(TextKey::ContextRotate),
        window::key_action(vk(VK_R.0), false, false, false),
        "菜单的顺时针旋转与 R 不是同一个动作"
    );
    let clockwise = window::key_action(vk(VK_R.0), false, false, false);
    let counterclockwise = window::key_action(vk(VK_R.0), false, true, false);
    assert_eq!(clockwise, Some(WindowAction::RotateClockwise));
    assert_eq!(counterclockwise, Some(WindowAction::RotateCounterClockwise));
    assert_ne!(
        clockwise, counterclockwise,
        "两个旋转方向共用了一个动作，Shift+R 等于失灵"
    );

    // `.` / `,` 逐帧步进：不区分 Shift，但不吃 Ctrl，也不吃自动重复
    //（单帧步进的用途是看清差异，连发只会让人看不清停在哪一帧）。
    assert_eq!(
        window::key_action(vk(VK_OEM_PERIOD.0), false, false, false),
        Some(WindowAction::FrameStepForward)
    );
    assert_eq!(
        window::key_action(vk(VK_OEM_COMMA.0), false, true, false),
        Some(WindowAction::FrameStepBackward)
    );
    assert_eq!(
        window::key_action(vk(VK_OEM_PERIOD.0), false, false, true),
        None
    );
    assert_eq!(
        window::key_action(vk(VK_OEM_COMMA.0), true, false, false),
        None
    );

    // 三条"必须没有动作"：Ctrl 让给宿主、自动重复不反复镜像、未绑定键不生效。
    // 旋转同样只认首次按下：按住 R 会在几秒内把画面转成幻灯片（键表上方的说明就是这条）。
    assert_eq!(window::key_action(vk(VK_R.0), true, false, false), None);
    assert_eq!(window::key_action(vk(VK_R.0), true, true, false), None);
    assert_eq!(window::key_action(vk(VK_H.0), false, false, true), None);
    assert_eq!(window::key_action(vk(VK_R.0), false, false, true), None);
    assert_eq!(window::key_action(vk(VK_R.0), false, true, true), None);
    for (control, shift, repeat) in [
        (false, false, false),
        (true, false, false),
        (false, true, true),
    ] {
        assert_eq!(
            window::key_action(vk(VK_TAB.0), control, shift, repeat),
            None
        );
    }
}

#[test]
fn orientation_is_view_only_state_and_resets_with_a_new_selection() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    shared.resize(800, 600);
    shared.set_image_generation(1);
    assert!(shared.claim_image_generation(1));
    assert!(
        shared
            .activate_view(1, (400, 200), ViewOrientation::IDENTITY)
            .is_some()
    );
    assert_eq!(
        shared.current_snapshot().orientation,
        ViewOrientation::IDENTITY
    );

    // 四次顺时针回到恒等：R 的四阶性由键序列本身验证，而不是只验证常量表。
    for _ in 0..3 {
        shared.rotate_view(true);
    }
    assert_ne!(
        shared.current_snapshot().orientation,
        ViewOrientation::IDENTITY
    );
    shared.rotate_view(true);
    assert_eq!(
        shared.current_snapshot().orientation,
        ViewOrientation::IDENTITY
    );

    // 两次镜像回到恒等（H 是自己逆元）。
    shared.flip_view();
    shared.flip_view();
    assert_eq!(
        shared.current_snapshot().orientation,
        ViewOrientation::IDENTITY
    );

    // D4 不可交换：先转再翻 与 先翻再转 必须落在两个不同元素上。
    // 顺序 A = H∘R；用"逆序撤销各自逆元"回到恒等（H 自逆、R 的逆是反转），再走顺序 B = R∘H。
    shared.rotate_view(true);
    shared.flip_view();
    let rotated_then_flipped = shared.current_snapshot().orientation;
    shared.flip_view();
    shared.rotate_view(false);
    assert_eq!(
        shared.current_snapshot().orientation,
        ViewOrientation::IDENTITY,
        "按逆序撤销自己走过的两步应当回到恒等，回不去说明合成或逆元写错了"
    );
    shared.flip_view();
    shared.rotate_view(true);
    let flipped_then_rotated = shared.current_snapshot().orientation;
    assert_ne!(
        rotated_then_flipped, flipped_then_rotated,
        "旋转与镜像可交换，说明 composed() 的外乘内被写反了"
    );
    // 每个元素都必须是合法的带符号置换：4 次转 + 2 次翻的任意组合都不能退化出零行或重复行。
    assert_ne!(rotated_then_flipped, ViewOrientation::IDENTITY);
    assert_ne!(flipped_then_rotated, ViewOrientation::IDENTITY);

    // 方向不改已接受图片的尺寸记录：那是"图本身"的属性，不是显示属性。
    assert_eq!(
        shared.viewed_image().map(|(_, size)| size),
        Some((400, 200))
    );

    // 新选择把方向连同额外 Zoom/Pan 一起复位。
    shared.rotate_view(true);
    assert_ne!(
        shared.current_snapshot().orientation,
        ViewOrientation::IDENTITY
    );
    shared.set_image_generation(2);
    assert!(shared.claim_image_generation(2));
    assert!(
        shared
            .activate_view(2, (300, 500), ViewOrientation::IDENTITY)
            .is_some()
    );
    assert_eq!(
        shared.current_snapshot().orientation,
        ViewOrientation::IDENTITY
    );
    Ok(())
}

/// 带原生方向时，R / Shift+R / H 都作用在**已经转正的画面**上：结果 = `user ∘ base`。
///
/// 顺序反过来（`base ∘ user`）会画错，而 D4 不可交换——现有全部交互用例的起点都是恒等方向，
/// 恒等在两个顺序下结果相同，所以那批用例抓不到写反。这里的期望按"先把画面转正、再按屏幕按键"
/// 手写：base=2（水平镜像）后按 R 是**显示 7**（副对角转置），写成显示 5 就是顺序反了。
#[test]
fn user_keys_compose_over_the_native_direction_not_under_it() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    shared.resize(800, 600);
    let codes = |s: &Shared| s.current_snapshot().orientation.exif_code();

    // base = EXIF 2（镜像）：打开即镜像，R 之后是 7 而不是 5。
    shared.set_image_generation(1);
    assert!(shared.claim_image_generation(1));
    shared.activate_view(1, (400, 200), ViewOrientation::from_exif(2).unwrap());
    assert_eq!(codes(&shared), 2, "打开后应停在原生方向上");
    shared.rotate_view(true);
    assert_eq!(
        codes(&shared),
        7,
        "R 必须作用在转正后的画面上：user ∘ base = 7，写成 base ∘ user 才会是 5"
    );
    // 逆着按回去：Shift+R 是 R 的逆元，回到原生方向而不是恒等。
    shared.rotate_view(false);
    assert_eq!(codes(&shared), 2);
    // 在转正的画面上再镜像 = 显示 1（镜像自己抵消），base ∘ user 同样给 1，所以这条不区分顺序，
    // 留着是为了说明"抵消"仍然成立，真正的判据是上面那条。
    shared.flip_view();
    assert_eq!(codes(&shared), 1);
    shared.flip_view();
    assert_eq!(codes(&shared), 2);

    // base = EXIF 6（竖拍）：R → 3、再 R → 8、四次 R 回到 6（不是回到 1）。
    shared.set_image_generation(2);
    assert!(shared.claim_image_generation(2));
    shared.activate_view(2, (400, 200), ViewOrientation::from_exif(6).unwrap());
    assert_eq!(codes(&shared), 6);
    for expected in [3u16, 8, 1, 6] {
        shared.rotate_view(true);
        assert_eq!(
            codes(&shared),
            expected,
            "从 EXIF 6 起算的第 {expected} 档不符"
        );
    }
    // H 落在转正后的画面上：显示 6 再镜像是 5（`composed(FLIP, ROTATE_90)`）。
    shared.flip_view();
    assert_eq!(codes(&shared), 5, "镜像必须叠在当前朝向上");
    shared.flip_view();
    assert_eq!(codes(&shared), 6);

    // base = EXIF 8：Shift+R 再转 90° 逆时针 = 累计 180° ⇒ 显示 3。
    shared.set_image_generation(3);
    assert!(shared.claim_image_generation(3));
    shared.activate_view(3, (400, 200), ViewOrientation::from_exif(8).unwrap());
    shared.rotate_view(false);
    assert_eq!(codes(&shared), 3);
    Ok(())
}

/// 切图与 `0` 都复位到**原生方向**：竖拍的超大 JPEG 不会被拍回横图。
///
/// 静态路径（base 恒为恒等）的复位落点仍是恒等，与历史逐字相同；这条同时钉住"复位值取自
/// `Viewed::base`"而不是写死的 `IDENTITY`。
#[test]
fn reset_and_new_selection_land_on_the_native_direction() -> Result<()> {
    let base = ViewOrientation::from_exif(6).unwrap();
    let (shared, _wake) = tests::test_shared()?;
    shared.resize(800, 600);
    shared.set_image_generation(1);
    assert!(shared.claim_image_generation(1));
    shared.activate_view(1, (4000, 3000), base);
    assert_eq!(
        shared.current_snapshot().orientation,
        base,
        "打开 EXIF 6 的图必须先转正"
    );
    // 用户转、翻、缩放、平移之后按 0：回到原生方向那一档。
    shared.rotate_view(true);
    shared.flip_view();
    shared.zoom_at(3.0, (120.0, 90.0));
    shared.pan_by(40.0, -12.0);
    assert_ne!(shared.current_snapshot().orientation, base);
    shared.reset_view();
    let after = shared.current_snapshot();
    assert_eq!(after.orientation, base, "0 键把竖图拍回横图了");
    assert_eq!((after.zoom, after.pan), (1.0, (0.0, 0.0)));
    assert_eq!(after.view_mode, ViewMode::Fit);
    // 切图复位：同一张图重开也停在原生方向。
    shared.rotate_view(true);
    shared.set_image_generation(2);
    assert!(shared.claim_image_generation(2));
    shared.activate_view(2, (4000, 3000), base);
    assert_eq!(shared.current_snapshot().orientation, base);
    // 换到一张没有方向的图（静态路径的 base = 恒等）：复位落点跟着换，不残留上一张的方向。
    shared.set_image_generation(3);
    assert!(shared.claim_image_generation(3));
    shared.activate_view(3, (800, 600), ViewOrientation::IDENTITY);
    assert_eq!(
        shared.current_snapshot().orientation,
        ViewOrientation::IDENTITY
    );
    // 还没接受任何图片时按 0，仍然是恒等，不 panic 也不借用上一张的方向。
    let (fresh, _wake) = tests::test_shared()?;
    fresh.resize(640, 480);
    fresh.rotate_view(true);
    fresh.reset_view();
    assert_eq!(
        fresh.current_snapshot().orientation,
        ViewOrientation::IDENTITY
    );
    Ok(())
}

/// 两条接受路径的尺寸口径不对称，而**用户看到的尺寸必须一致**：
/// 瓦片路径交原生尺寸 + EXIF 方向，静态路径交已烘焙尺寸 + 恒等。
///
/// 标题栏、Fit/100% 的基础倍率与缩放锚点都按复合后的显示尺寸算。传反了会怎样：瓦片路径交显示
/// 尺寸，Fit 会按错的边长算倍率（下面那条 scale 断言就是量这个的）；静态路径交非恒等 base，
/// 同一张图就被转了两次。
#[test]
fn the_two_accept_paths_keep_their_documented_asymmetry() -> Result<()> {
    let native = (4000u32, 3000u32);
    let client = (1000u32, 750u32);
    let exif6 = ViewOrientation::from_exif(6).unwrap();
    // 瓦片入口：金字塔是解码序，所以 source 是原生尺寸、base 是 EXIF 方向。
    let (tiles, _wake) = tests::test_shared()?;
    tiles.resize(client.0, client.1);
    tiles.set_image_generation(1);
    assert!(tiles.claim_image_generation(1));
    tiles.activate_view(1, native, exif6);
    assert_eq!(
        tiles.viewed_image(),
        Some((1, native)),
        "瓦片路径交给视图的必须是原生尺寸"
    );
    assert_eq!(
        tiles.viewed_display_size(),
        Some((3000, 4000)),
        "标题栏必须报复合后的显示尺寸（竖图就是竖的）"
    );
    // 静态入口：像素已按 EXIF 烘焙，所以 source 已经是显示尺寸、base 恒为恒等。
    let (still, _wake) = tests::test_shared()?;
    still.resize(client.0, client.1);
    still.set_image_generation(1);
    assert!(still.claim_image_generation(1));
    still.activate_view(1, (3000, 4000), ViewOrientation::IDENTITY);
    assert_eq!(still.viewed_image(), Some((1, (3000, 4000))));
    assert_eq!(
        still.viewed_display_size(),
        Some((3000, 4000)),
        "同一个文件的两条入口必须报出同一个标题尺寸"
    );
    // Fit 的基础倍率按复合后的显示尺寸算：竖幅 3000×4000 在 1000×750 里由高度封顶。
    let transform = crate::view_transform::ViewTransform::oriented;
    let fit = transform(native, client, ViewMode::Fit, 1.0, (0.0, 0.0), exif6).expect("几何应有效");
    assert_eq!(fit.scale, 750.0 / 4000.0);
    // 若把 base 配成恒等（漏掉方向），倍率就变成按横幅算的 1000/4000——这正是传反的症状。
    let wrong = transform(
        native,
        client,
        ViewMode::Fit,
        1.0,
        (0.0, 0.0),
        ViewOrientation::IDENTITY,
    )
    .expect("几何应有效");
    assert_eq!(wrong.scale, 1000.0 / 4000.0);
    assert_ne!(fit.scale, wrong.scale);
    // 缩放锚点也走同一条复合几何：光标下那个**原图点**在缩放前后必须仍在光标下。
    let geometry = crate::view_transform::ViewGeometry::new(native, client, ViewMode::Fit, exif6);
    let point = (480.0, 610.0);
    let (zoom, pan) =
        crate::view_transform::zoom_at_oriented(geometry, 1.0, (0.0, 0.0), 2.0, point)
            .expect("锚点缩放应有效");
    let before = transform(native, client, ViewMode::Fit, 1.0, (0.0, 0.0), exif6).unwrap();
    let after = transform(native, client, ViewMode::Fit, zoom, pan, exif6).unwrap();
    let stays = |view: crate::view_transform::ViewTransform| {
        view.view_to_source(view.client_to_image(point))
    };
    near(stays(after), stays(before));
    Ok(())
}

/// `near` 的本地替身：本模块没有引入 view_transform 的测试辅助函数。
fn near(actual: (f64, f64), expect: (f64, f64)) {
    assert!(
        (actual.0 - expect.0).abs() < 1e-6 && (actual.1 - expect.1).abs() < 1e-6,
        "几何不符：{actual:?} vs {expect:?}"
    );
}

/// 旋转后的滚轮缩放仍以光标处那个**画面点**为不动点。
///
/// 判据不读任何内部字段：先在当前几何下算出某个源像素中心落在客户区哪里，把它当光标位置缩放，
/// 再用缩放后的几何算同一个源像素中心——两点必须重合。恒等方向之外的每一档都必须成立，
/// 否则锚点算的是"原图坐标"而不是"看到的画面"，旋转后一滚就飘。
#[test]
fn wheel_zoom_keeps_the_picture_point_under_the_cursor_for_every_orientation() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    let source = (400.0, 200.0);
    let client = (800u32, 600u32);
    for turns in 0..4usize {
        for mirror in [false, true] {
            shared.resize(client.0, client.1);
            shared.set_image_generation(100 + turns as u64 * 2 + u64::from(mirror));
            let generation = shared.image_generation();
            assert!(shared.claim_image_generation(generation));
            assert!(
                shared
                    .activate_view(
                        generation,
                        (source.0 as u32, source.1 as u32),
                        ViewOrientation::IDENTITY,
                    )
                    .is_some()
            );
            for _ in 0..turns {
                shared.rotate_view(true);
            }
            if mirror {
                shared.flip_view();
            }
            let snapshot = shared.current_snapshot();
            let before = crate::view_transform::ViewTransform::oriented(
                (source.0 as u32, source.1 as u32),
                client,
                snapshot.view_mode,
                snapshot.zoom,
                snapshot.pan,
                snapshot.orientation,
            )
            .map(|view| {
                let center = (source.0 - 0.5, source.1 - 0.5);
                view.image_to_client(view.source_to_view(center))
            })
            .context("恒等方向下几何构造失败，锚点判据无从谈起")?;
            shared.zoom_at(1.37, before);
            let snapshot = shared.current_snapshot();
            let after = crate::view_transform::ViewTransform::oriented(
                (source.0 as u32, source.1 as u32),
                client,
                snapshot.view_mode,
                snapshot.zoom,
                snapshot.pan,
                snapshot.orientation,
            )
            .map(|view| {
                let center = (source.0 - 0.5, source.1 - 0.5);
                view.image_to_client(view.source_to_view(center))
            })
            .context("缩放后几何构造失败")?;
            let drift = ((after.0 - before.0).hypot(after.1 - before.1)).abs();
            assert!(
                drift < 1e-6,
                "转 {turns} 次再镜像 {mirror}：缩放把光标下的画面点带走了 {drift} 物理像素"
            );
        }
    }
    Ok(())
}

/// Ctrl+C 的取源必须跟着"被接受的那一代"走：过期解码不能把上一张图塞进剪贴板，
/// 缓存淘汰之后要老实说"没有可复制的画面"，而不是继续交出旧像素。
#[test]
fn clipboard_source_tracks_the_accepted_generation_and_dies_with_the_pixels() -> Result<()> {
    let (shared, _event) = tests::test_shared()?;
    let root = std::env::temp_dir().join(format!("pixstride-clip-{}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    let make = |name: &str, marker: u8| -> Result<Arc<DecodedImage>> {
        let path = root.join(name);
        std::fs::write(&path, [marker])?;
        Ok(Arc::new(DecodedImage {
            source: crate::image::SourceIdentity::read(&path)?,
            width: 1,
            height: 1,
            format: crate::image::PixelFormat::Bgra8Premultiplied,
            stride: 4,
            pixels: vec![marker; 4],
            animation_poster: None,
            _charge: None,
        }))
    };
    let first = make("first.png", 11)?;
    let second = make("second.png", 22)?;

    // 还没上图：没有可复制的东西。
    assert!(shared.displayed_image().is_none());

    shared.set_image_generation(1);
    shared.set_image(1, Arc::clone(&first), Instant::now(), false);
    assert_eq!(
        shared.displayed_image().map(|image| image.pixels[0]),
        Some(11),
        "接受第一代之后就该能取到它"
    );

    // UI 已经走到第二代，第一代那份迟到的解码必须被拒，剪贴板取源也不许被它改写。
    shared.set_image_generation(2);
    shared.set_image(1, Arc::clone(&first), Instant::now(), false);
    assert_eq!(
        shared.displayed_image().map(|image| image.pixels[0]),
        Some(11)
    );
    shared.set_image(2, Arc::clone(&second), Instant::now(), false);
    assert_eq!(
        shared.displayed_image().map(|image| image.pixels[0]),
        Some(22),
        "第二代被接受后取源必须跟着换"
    );

    // 淘汰模拟：渲染线程把待办取走（image_update 里的强引用随之释放），本地 Arc 也丢掉，
    // 此时只剩 PendingState 里那个 Weak。它必须升级失败——宁可报"没有可复制的画面"，
    // 也不许替缓存多攥一份像素（那会让 CPU 预算看不见自己在占内存）。
    drop(shared.take_pending().image);
    drop(first);
    drop(second);
    assert!(
        shared.displayed_image().is_none(),
        "像素已经被释放，却还能取到一份可复制的图，说明这里攥的是强引用"
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

/// 步进意图是一个**单槽邮箱**：不排队、不累积、恢复播放或切图即作废，且只有暂停态才给出。
/// 这几条共同保证"按住 . 不会在恢复播放后突然连跳 N 帧"，也不引入第二套帧队列。
#[test]
fn frame_step_intent_is_a_single_slot_mailbox() -> Result<()> {
    let (shared, _event) = tests::test_shared()?;

    // 动画不可用时步进完全不接管：不能凭空把一次按键变成一次暂停。
    shared.step_frame(FrameStep::Forward);
    assert!(shared.take_animation_step().is_none());
    assert!(
        !shared.animation_paused(),
        "没有动画时步进不该把播放改成暂停"
    );

    // 声明动画可用之后，步进先接管为暂停，并留下一格意图。
    shared.set_image_generation(3);
    shared.animation_available(3, true);
    shared.step_frame(FrameStep::Forward);
    assert!(shared.animation_paused(), "步进必须把播放接管为暂停");
    assert_eq!(
        shared.take_animation_step(),
        Some(FrameStep::Forward),
        "刚按下的方向必须能被渲染线程取走"
    );
    assert!(
        shared.take_animation_step().is_none(),
        "取走即清空：同一按键不得被后续每一帧重复消费"
    );

    // 连按只保留最新方向（单槽覆盖，而不是排成无界队列）。
    shared.step_frame(FrameStep::Forward);
    shared.step_frame(FrameStep::Backward);
    assert_eq!(shared.take_animation_step(), Some(FrameStep::Backward));

    // 恢复播放作废未消费的意图。
    shared.step_frame(FrameStep::Forward);
    shared.toggle_animation_pause();
    assert!(!shared.animation_paused());
    assert!(
        shared.take_animation_step().is_none(),
        "恢复播放后残留意图必须作废，否则下一次暂停会突然跳一帧"
    );

    // 切图同样作废。
    shared.animation_available(3, true);
    shared.toggle_animation_pause();
    shared.step_frame(FrameStep::Forward);
    shared.set_image_generation(4);
    assert!(
        shared.take_animation_step().is_none(),
        "换了一张图还留着上一张的步进意图"
    );

    // 非暂停态不给出意图（上面的 step_frame 已把状态改成暂停，这里显式回到播放）。
    shared.toggle_animation_pause();
    assert!(!shared.animation_paused());
    assert!(shared.take_animation_step().is_none());
    Ok(())
}

#[test]
fn real_key_presses_rotate_and_flip_through_the_production_path() -> Result<()> {
    use crate::image::{ImageBudget, worker::ImageLoader};
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    shared.set_ui_ready_event(loader.ready_handle());
    let mut context = Box::new(WindowContext {
        shared: Arc::clone(&shared),
        close_started: false,
        drag_position: None,
        fullscreen: Default::default(),
        preferences: Default::default(),
        reader: Default::default(),
        input: Default::default(),
        appearance: crate::theme::ResolvedAppearance::default(),
        info_window: None,
        notices: Default::default(),
        alert: None,
        action: None,
        navigation: UiNavigation::default(),
    });
    let hwnd = window::create_main_window(&mut context)?;
    // 闭包存在的唯一理由是收尾（停 loader、销毁 HWND）必须在断言失败时也执行；
    // 写成声明后立刻调用，是为了不把清理放进依赖正常路径的 Drop 里。
    let mut run = || -> Result<()> {
        shared.resize(800, 600);
        shared.set_image_generation(1);
        assert!(shared.claim_image_generation(1));
        assert!(
            shared
                .activate_view(1, (640, 360), ViewOrientation::IDENTITY)
                .is_some()
        );
        assert_eq!(
            shared.current_snapshot().orientation,
            ViewOrientation::IDENTITY
        );

        // R 走真实消息通路必须真的改方向：这里验的是"wparam → key_action → WindowAction →
        // Shared 快照"这条链，像素级证据在 renderer::d3d11::interaction_tests。
        // 期望写成 EXIF 编号（1 正常 / 6 顺时针 90° / 3 转 180°），因为 `exif_code` 是外部约定，
        // 拿 rotated_cw() 的返回值当期望值就等于用被测函数自证。
        // Shift+R 不在这里按：`WM_KEYDOWN` 的修饰键读的是 GetKeyState（线程键盘态），
        // 合成消息改不动它，而真去注入 Shift 会打扰用户正在用的程序。逆时针那一支由上面的
        // 键表用例（key_action 的 shift 分支）与像素用例（270° 那一步）分别钉住。
        let mut press_r = || {
            // SAFETY: 只向本测试线程刚创建、仍存活的 HWND 同步发送值类型消息；
            // LPARAM 为 0 表示首次按下（无自动重复前缀）。
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_KEYDOWN,
                    Some(WPARAM(vk(VK_R.0) as usize)),
                    Some(LPARAM(0)),
                );
            }
            super::process_window_action(&mut context, &loader, hwnd);
        };
        for (press, expected_exif) in [(1, 6), (2, 3), (3, 8), (4, 1)] {
            press_r();
            assert_eq!(
                shared.current_snapshot().orientation.exif_code(),
                expected_exif,
                "第 {press} 次按下 R 之后显示方向不是 EXIF {expected_exif}"
            );
        }
        // 按住不放的自动重复不得再转：四转回到恒等之后，重复消息必须什么都不做。
        // SAFETY: 同上，只是把 lparam bit 30 置起来表示这是自动重复。
        unsafe {
            SendMessageW(
                hwnd,
                WM_KEYDOWN,
                Some(WPARAM(vk(VK_R.0) as usize)),
                Some(LPARAM(1 << 30)),
            );
        }
        super::process_window_action(&mut context, &loader, hwnd);
        assert_eq!(
            shared.current_snapshot().orientation.exif_code(),
            1,
            "自动重复的 R 仍然转了画面"
        );

        // H 与 Shift 无关，两次一循环，同样走真实消息通路。
        for press in 1..=2 {
            // SAFETY: 同上。
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_KEYDOWN,
                    Some(WPARAM(vk(VK_H.0) as usize)),
                    Some(LPARAM(0)),
                );
            }
            super::process_window_action(&mut context, &loader, hwnd);
            let flipped = shared.current_snapshot().orientation != ViewOrientation::IDENTITY;
            assert_eq!(flipped, press < 2, "第 {press} 次按下 H 之后镜像状态不符");
        }
        Ok(())
    };
    let result = run();
    shared.request_shutdown();
    loader.request_stop();
    loader.join()?;
    // SAFETY: 本线程拥有该 HWND，且所有使用者已退出。
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
    }
    result
}
