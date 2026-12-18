//! 视图状态与真实 Win32 输入/渲染线程回归；隐藏窗口不冒充人工 GUI 验收。
use super::*;
use crate::view_transform::ViewTransform;

#[test]
fn accepted_selection_resets_view_but_frames_and_stale_results_do_not() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    shared.resize(1001, 601);
    shared.set_image_generation(1);
    shared.activate_view(1, (400, 200), ViewOrientation::IDENTITY);
    shared.set_view_mode(ViewMode::NativePixels);
    shared.zoom_at(2.0, (123.0, 77.0));
    shared.pan_by(13.0, -17.0);
    let before = shared.current_snapshot();
    shared.activate_view(1, (400, 200), ViewOrientation::IDENTITY);
    let after = shared.current_snapshot();
    assert_eq!(
        (before.zoom, before.pan, before.sequence),
        (after.zoom, after.pan, after.sequence)
    );
    assert_eq!(shared.image_generation(), 1);
    shared.set_image_generation(2);
    // 加载期间旧图仍有原视图；过期结果无权重置它。
    assert!(
        shared
            .activate_view(1, (400, 200), ViewOrientation::IDENTITY)
            .is_none()
    );
    assert_eq!(shared.current_snapshot().pan, before.pan);
    shared.activate_view(2, (200, 400), ViewOrientation::IDENTITY);
    let s = shared.current_snapshot();
    assert_eq!(s.view_mode, ViewMode::NativePixels);
    assert_eq!((s.zoom, s.pan), (1.0, (0.0, 0.0)));
    shared.zoom_at(1.2, (60.0, 90.0));
    shared.pan_by(f64::NAN, f64::INFINITY);
    assert!(shared.current_snapshot().pan.0.is_finite());
    Ok(())
}

#[test]
fn resize_and_minimize_preserve_source_center_and_user_mode() -> Result<()> {
    for mode in [ViewMode::Fit, ViewMode::NativePixels] {
        let (shared, _wake) = tests::test_shared()?;
        shared.resize(1000, 600);
        shared.activate_view(0, (701, 1400), ViewOrientation::IDENTITY);
        shared.set_view_mode(mode);
        shared.zoom_at(3.0, (123.0, 77.0));
        shared.pan_by(37.0, -59.0);
        let source_center = |s: &RenderSnapshot| {
            ViewTransform::new((701, 1400), (s.width, s.height), s.view_mode, s.zoom, s.pan)
                .unwrap()
                .client_to_image((f64::from(s.width) * 0.5, f64::from(s.height) * 0.5))
        };
        let old = shared.current_snapshot();
        let point = source_center(&old);
        // 只使用物理客户区尺寸；150%/200% 不会改变 NativePixels 的一比一倍率。
        for client in [(1500, 900), (2000, 1200), (1000, 600)] {
            shared.resize(0, 0);
            shared.resize(client.0, client.1);
            let s = shared.current_snapshot();
            let now = source_center(&s);
            assert!((now.0 - point.0).abs() < 1e-7 && (now.1 - point.1).abs() < 1e-7);
            assert_eq!(s.view_mode, mode);
        }
        assert!((shared.current_snapshot().pan.0 - old.pan.0).abs() < 1e-7);
        shared.set_view_mode(ViewMode::Fit);
        assert_eq!(
            (
                shared.current_snapshot().zoom,
                shared.current_snapshot().pan
            ),
            (1.0, (0.0, 0.0))
        );
    }
    Ok(())
}

#[test]
fn progress_geometry_uses_existing_generation_watermark() -> Result<()> {
    let (shared, _wake) = tests::test_shared()?;
    shared.resize(800, 600);
    shared.set_navigation_generation(3, Some(1));
    assert!(shared.claim_image_generation(1));
    shared.activate_view(1, (100, 200), ViewOrientation::IDENTITY);
    shared.pan_by(37.0, 13.0);
    assert!(shared.claim_image_generation(2));
    shared.activate_view(2, (500, 300), ViewOrientation::IDENTITY);
    assert_eq!(shared.current_snapshot().pan, (0.0, 0.0));
    shared.pan_by(27.0, 19.0);
    assert!(
        shared
            .activate_view(1, (100, 200), ViewOrientation::IDENTITY)
            .is_none()
    );
    assert_eq!(shared.current_snapshot().pan, (27.0, 19.0));
    shared.end_navigation_progress();
    assert!(
        shared
            .activate_view(2, (500, 300), ViewOrientation::IDENTITY)
            .is_none()
    );
    shared.activate_view(3, (400, 200), ViewOrientation::IDENTITY);
    assert_eq!(shared.image_generation(), 3);
    assert_eq!(shared.current_snapshot().pan, (0.0, 0.0));
    Ok(())
}

/// 冷建期（粗览已发布、瓦片金字塔还没接管）滚轮缩放必须落地，而且要活到瓦片接管之后。
///
/// 缺陷现象：`zoom_at` 只认 `view_image`，而大图路径只在 `Reply::Ready` 分支登记像素源，
/// 于是十几秒的构建期里滚轮请求被整条丢掉——平移照常跟手（`pan_by` 不需要像素源尺寸），
/// 用户看到的是「图出来了但放大不了，要等建完才能缩放」。
///
/// 判据是**发布帧的几何真的变了**，不是计数器变了：构建期屏幕上那块粗览 quad 的目标矩形由
/// `ViewTransform::oriented(source, viewport, mode, zoom, pan, orientation)` 算出
/// （`renderer::tiles::preview_instance` 用的就是这一条），所以这里按同一函数比对缩放前后的
/// 带矩形。粗览帧由 Builder 的 sink 走生产入口 `publish_overview` 交进单槽信箱，
/// 与真实冷建期完全同源，没有为用例另开一条状态。
#[test]
fn wheel_zoom_lands_while_the_large_preview_is_still_growing() -> Result<()> {
    use crate::large::{overview::OverviewFrame, stream::StreamSize};
    use std::sync::Arc;

    let (shared, _wake) = tests::test_shared()?;
    shared.resize(1000, 700);
    shared.set_image_generation(7);
    shared.set_view_mode(ViewMode::Fit);
    // 48k 档的几何口径：采样因子 8 → 概览 600×400 行，本帧已扫完 200 行（= 1600 源行）。
    let source = StreamSize::new(4800, 3200);
    let (factor, columns, rows, total) = (8u32, 600u32, 200u32, 400u32);
    shared.publish_overview(
        7,
        Arc::new(OverviewFrame {
            source,
            factor,
            width: columns,
            height: total,
            rows,
            bytes: vec![0; columns as usize * rows as usize * 4],
        }),
    );
    // 冷建期：瓦片金字塔还没建完，此刻没有任何已登记的像素源。
    assert_eq!(shared.viewed_image(), None);

    // 粗览带在 NDC 里的目标矩形：与 `preview_instance` 的算法逐字同源。
    let band = |view: &RenderSnapshot| -> [f32; 4] {
        let scanned = (u64::from(rows) * u64::from(factor)).min(u64::from(source.height)) as f64;
        ViewTransform::oriented(
            (source.width, source.height),
            (view.width, view.height),
            view.view_mode,
            view.zoom,
            view.pan,
            view.orientation,
        )
        .expect("客户区与源尺寸都非零，视图变换必须有效")
        .ndc_rect([0.0, 0.0, f64::from(source.width), scanned])
    };

    let before = shared.current_snapshot();
    let band_before = band(&before);
    shared.zoom_at(2.0, (500.0, 350.0));
    let after = shared.current_snapshot();
    assert_ne!(
        after.zoom, before.zoom,
        "冷建期滚轮缩放请求被丢弃：粗览信箱里有当前代际 7 的帧（屏幕上已经有像素源），\
         zoom 却停在 {}，用户要等瓦片建完才能放大",
        after.zoom
    );
    assert_ne!(
        band(&after),
        band_before,
        "snapshot.zoom 变了但发布帧的粗览几何没变：quad 仍画在 {band_before:?}"
    );

    // 像素源已按粗览的**原生几何**登记，于是 Ready 分支同世代同几何的那次登记不再复位视图：
    // 构建期放大的那一档活到瓦片接管，而不是建完就弹回 Fit（那等于白缩放十几秒）。
    assert_eq!(shared.viewed_image(), Some((7, (4800, 3200))));
    shared.activate_view(7, (4800, 3200), ViewOrientation::IDENTITY);
    let ready = shared.current_snapshot();
    assert_eq!(
        (ready.zoom, ready.pan),
        (after.zoom, after.pan),
        "瓦片接管把构建期的缩放抹掉了：{:?} → {:?}",
        (after.zoom, after.pan),
        (ready.zoom, ready.pan)
    );

    // 对照：信箱空了（Ready 会清）之后的普通图片缩放路径与历史逐字一致。
    shared.clear_overview();
    shared.set_image_generation(8);
    shared.activate_view(8, (400, 200), ViewOrientation::IDENTITY);
    let small = shared.current_snapshot();
    shared.zoom_at(2.0, (100.0, 100.0));
    assert!((shared.current_snapshot().zoom - small.zoom * 2.0).abs() < 1e-9);
    Ok(())
}

/// 冷建期间屏幕上那块渐进粗览必须由**这张图自己的**原生尺寸与原生方向 fit 出来。
///
/// 缺陷现象：切图只走 `set_navigation_generation`，它不复位视图；大图路径又只在 `Reply::Ready`
/// 登记像素源，于是十几秒的构建期里粗览一直按上一张图的缩放、平移和方向画——竖拍的超大 JPEG
/// 整段构建期都是歪的。这里走 Builder 的真实入口 `publish_overview`，再取渲染线程拿去画这一帧
/// 的那份批次快照（`take_pending().snapshot`），判据落在带矩形上而不是字段被改过：
/// 矩形用与 `renderer::tiles::preview_instance` 同一条 `ViewTransform::oriented` 算出。
///
/// 后半条同样重要：登记只在第一帧发生，粗览继续生长的每一帧都**不**得复位用户已经做过的
/// 缩放与旋转，Ready 接管时那一档也必须活着（`Shared::activate_view` 对同世代同几何幂等）。
#[test]
fn the_cold_build_band_is_fit_to_its_own_image_not_to_the_previous_one() -> Result<()> {
    use crate::large::{overview::OverviewFrame, stream::StreamSize};
    use std::sync::Arc;

    let (shared, _wake) = tests::test_shared()?;
    shared.resize(1000, 700);
    // 上一张图：普通 PNG（静态路径 base 恒为恒等），用户放大过、拖过、也按 R 转过。
    shared.set_image_generation(6);
    shared.activate_view(6, (400, 260), ViewOrientation::IDENTITY);
    shared.zoom_at(2.0, (500.0, 350.0));
    shared.pan_by(37.0, -19.0);
    shared.rotate_view(true);
    let previous = shared.current_snapshot();
    assert!(
        previous.zoom > 1.0
            && previous.pan != (0.0, 0.0)
            && previous.orientation != ViewOrientation::IDENTITY,
        "前置条件不成立：上一张图的视图没有被用户改过，这条用例量不到东西"
    );

    // 切到一张 EXIF 8 的超大 JPEG：金字塔还在冷建，画面上只有自顶向下生长的粗览。
    let source = StreamSize::oriented(4800, 3200, 8)?;
    let (factor, columns, rows, total) = (8u32, 600u32, 200u32, 400u32);
    let frame = |rows: u32| {
        Arc::new(OverviewFrame {
            source,
            factor,
            width: columns,
            height: total,
            rows,
            bytes: vec![0; columns as usize * rows as usize * 4],
        })
    };
    shared.set_image_generation(7);
    shared.publish_overview(7, frame(rows));
    // Builder 先写信箱、再发 `Reply::PreviewGrow`；渲染线程本轮唤醒做的第一件事就是取批次快照，
    // 所以这里取到的就是接下来 `draw_build_preview` 要用的那一份。
    let drawn = shared.take_pending().snapshot;

    assert_eq!(
        shared.viewed_image(),
        Some((7, (4800, 3200))),
        "冷建期粗览已经上屏，像素源却没按这张图的原生几何登记：视图还属于代际 {:?}",
        shared.viewed_image().map(|(generation, _)| generation)
    );
    assert_eq!(
        (drawn.zoom, drawn.pan),
        (1.0, (0.0, 0.0)),
        "冷建期粗览沿用了上一张图的缩放与平移：zoom={} pan={:?}",
        drawn.zoom,
        drawn.pan
    );
    assert_eq!(
        drawn.orientation,
        source.orientation(),
        "冷建期粗览沿用了上一张图的方向：显示 EXIF {}，这张图的原生方向是 EXIF {}",
        drawn.orientation.exif_code(),
        source.exif_orientation()
    );

    // 带矩形必须落在这张图原生方向的 fit 上：期望值由原生几何独立算出，不读 `drawn` 的字段。
    let band = |view: &RenderSnapshot| {
        ViewTransform::oriented(
            (source.width, source.height),
            (view.width, view.height),
            view.view_mode,
            view.zoom,
            view.pan,
            view.orientation,
        )
        .expect("客户区与源尺寸都非零，视图变换必须有效")
        .ndc_rect([
            0.0,
            0.0,
            f64::from(source.width),
            f64::from(rows) * f64::from(factor),
        ])
    };
    let expected = ViewTransform::oriented(
        (source.width, source.height),
        (1000, 700),
        ViewMode::Fit,
        1.0,
        (0.0, 0.0),
        source.orientation(),
    )
    .expect("原生方向的 fit 必须有效")
    .ndc_rect([
        0.0,
        0.0,
        f64::from(source.width),
        f64::from(rows) * f64::from(factor),
    ]);
    assert_eq!(
        band(&drawn),
        expected,
        "构建期带矩形不在原生 fit 上：{:#?} ≠ {:#?}",
        band(&drawn),
        expected
    );
    assert_ne!(
        band(&drawn),
        band(&previous),
        "登记后带矩形仍停在上一张图视图下的位置，屏幕上看不出任何变化"
    );

    // 粗览生长的后续帧不得复位用户手势：登记一次之后就是幂等读取。
    shared.zoom_at(1.8, (500.0, 350.0));
    shared.rotate_view(true);
    let mine = shared.current_snapshot();
    assert_ne!((mine.zoom, mine.pan), (1.0, (0.0, 0.0)));
    for grown in [260u32, 320, 400] {
        shared.publish_overview(7, frame(grown));
        let kept = shared.take_pending().snapshot;
        assert_eq!(
            (kept.zoom, kept.pan, kept.orientation),
            (mine.zoom, mine.pan, mine.orientation),
            "粗览长到第 {grown} 行时把用户构建期的手势复位了"
        );
    }
    // Ready 分支交同一份 (原生尺寸, 原生方向)：登记幂等，那一档活到瓦片接管之后。
    shared.activate_view(7, (4800, 3200), source.orientation());
    let ready = shared.current_snapshot();
    assert_eq!(
        (ready.zoom, ready.pan, ready.orientation),
        (mine.zoom, mine.pan, mine.orientation),
        "瓦片接管抹掉了构建期里的缩放与方向"
    );
    Ok(())
}

/// 冷建期间按 `0`，方向要复位到**这张图**的原生方向，而不是恒等或上一张图的方向。
///
/// `reset_view` 的复位值取自 `Viewed::base`；构建期还没有任何登记时它读到的仍是上一张图
/// （普通图的 base 就是恒等），于是竖拍的超大 JPEG 按 0 之后被拍回横图。这条只按 `pan_by`
/// 与 `rotate_view` 制造偏移——不调 `zoom_at`，否则 `register_preview_source` 会先把像素源
/// 补上，用例就量不到"构建期没登记"这个现场。
#[test]
fn reset_key_during_a_cold_build_lands_on_this_image_s_native_direction() -> Result<()> {
    use crate::large::{overview::OverviewFrame, stream::StreamSize};
    use std::sync::Arc;

    let (shared, _wake) = tests::test_shared()?;
    shared.resize(900, 600);
    let native = StreamSize::oriented(3000, 2000, 8)?;
    let band_rows = 120u32;
    let frame = Arc::new(OverviewFrame {
        source: native,
        factor: 4,
        width: 750,
        height: 500,
        rows: band_rows,
        bytes: vec![0; 750 * band_rows as usize * 4],
    });
    // 上一张普通图：base 恒为恒等，用户按了一次 R 并拖动画面的 pan。
    shared.set_image_generation(6);
    shared.activate_view(6, (500, 300), ViewOrientation::IDENTITY);
    shared.rotate_view(true);
    shared.pan_by(-60.0, 25.0);
    // 冷建期：EXIF 8 的大图粗览已发布，渲染线程已经取走批次快照。
    shared.set_image_generation(7);
    shared.publish_overview(7, Arc::clone(&frame));
    shared.take_pending();
    // 用户在构建期又转了一档、拖了一段，画面彻底离开原生方向。
    shared.rotate_view(true);
    shared.pan_by(80.0, -40.0);
    let before = shared.current_snapshot();
    assert_ne!(
        before.orientation,
        native.orientation(),
        "前置条件不成立：按 0 之前画面已经停在原生方向上，复位与否都看不出区别"
    );

    shared.reset_view();
    let reset = shared.current_snapshot();
    assert_eq!(
        reset.orientation,
        native.orientation(),
        "冷建期按 0 把方向复位成 EXIF {}，而这张图的原生方向是 EXIF {}",
        reset.orientation.exif_code(),
        native.exif_orientation()
    );
    assert_eq!((reset.zoom, reset.pan), (1.0, (0.0, 0.0)));
    assert_eq!(reset.view_mode, ViewMode::Fit);

    // 对照：普通图片（静态路径 base = 恒等）按 0 的落点与历史逐字相同，不被这次改动带偏。
    shared.clear_overview();
    shared.set_image_generation(8);
    shared.activate_view(8, (640, 480), ViewOrientation::IDENTITY);
    shared.rotate_view(true);
    shared.reset_view();
    assert_eq!(
        shared.current_snapshot().orientation,
        ViewOrientation::IDENTITY,
        "普通图片按 0 仍应回到恒等"
    );
    Ok(())
}

#[test]
#[ignore = "Windows Release：生产鼠标坐标、GIF 视口持续性、普通图/Tile 导航与空闲"]
fn release_view_transform_input_and_playback() -> Result<()> {
    use crate::image::{animation::fixture, gif_tests::Directory};
    use windows::Win32::{
        Foundation::{HWND, LPARAM, POINT, WPARAM},
        Graphics::Gdi::ClientToScreen,
        System::Threading::WaitForSingleObject,
        UI::WindowsAndMessaging::*,
    };
    let dir = Directory::new()?;
    gif_tests::ordinary_files(&dir.0)?;
    let mut frames = fixture::sample();
    for f in &mut frames {
        f.delay = 3;
    }
    fixture::write(&dir.0.join("motion.gif"), [4, 3], &frames, Some(0))?;
    crate::large::stream::tests::generate(&dir.0.join("large.png"), 20000, 65)?;
    let (shared, _wake) = tests::test_shared()?;
    let mut loader = ImageLoader::start(ImageBudget::default(), Arc::clone(&shared))?;
    shared.set_ui_ready_event(loader.ready_handle());
    let animation = loader.take_animation();
    let mut context = Box::new(WindowContext {
        shared: Arc::clone(&shared),
        close_started: false,
        drag_position: None,
        fullscreen: Default::default(),
        preferences: Default::default(),
        reader: Default::default(),
        input: Default::default(),
        info_window: None,
        notices: Default::default(),
        alert: None,
        action: None,
        navigation: UiNavigation::default(),
    });
    let hwnd = window::create_main_window(&mut context)?;
    let rs = Arc::clone(&shared);
    let raw = hwnd.0 as isize;
    let render = thread::spawn(move || renderer::render_thread_with_animation(raw, rs, animation));
    let count = |counter| shared.metrics.lock().unwrap().counter(counter);
    let present_count = || shared.metrics.lock().unwrap().sample_count(Metric::Present);
    let quiet = |c: &mut WindowContext| {
        let at = Instant::now();
        tests::pump(c, &loader, hwnd, || {
            at.elapsed() >= Duration::from_millis(220)
        })
    };
    fn packed(x: i32, y: i32) -> LPARAM {
        LPARAM((u32::from(x as i16 as u16) | (u32::from(y as i16 as u16) << 16)) as isize)
    }
    fn send(hwnd: HWND, msg: u32, w: usize, l: LPARAM) {
        // SAFETY: 测试只向本线程创建且仍存活的 HWND 同步发送值类型消息，不传递外部指针。
        unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(l)) };
    }
    let result = (|| -> Result<()> {
        // 隐藏窗口置于负屏幕坐标；不改变显示器设置或操作其他应用。
        // SAFETY: HWND 属于本线程，尺寸为有效正值，系统同步复制参数。
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                -1400,
                -800,
                700,
                500,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }?;
        request_open(&mut context, &loader, hwnd, dir.0.join("motion.gif"))?;
        tests::pump(&mut context, &loader, hwnd, || {
            count(Counter::AnimationPresented) >= 7
        })?;
        let generation = context.navigation.generation;
        let sessions = count(Counter::AnimationStarted);
        shared.set_view_mode(ViewMode::NativePixels);
        let before = shared.current_snapshot();
        let mut point = POINT { x: 123, y: 77 };
        // SAFETY: 有效 HWND 和栈上 POINT，转换不会移动真实鼠标。
        assert!(unsafe { ClientToScreen(hwnd, &mut point) }.as_bool());
        assert!(point.x < 0 && point.y < 0);
        let ox = ((f64::from(before.width) - 4.0) * 0.5).floor();
        let oy = ((f64::from(before.height) - 3.0) * 0.5).floor();
        send(hwnd, WM_MOUSEWHEEL, 15usize << 16, packed(point.x, point.y));
        let s = shared.current_snapshot();
        assert!(s.zoom > 1.0 && s.zoom < 1.2);
        let u = (123.0 - ox, 77.0 - oy);
        let v =
            ViewTransform::new((4, 3), (s.width, s.height), s.view_mode, s.zoom, s.pan).unwrap();
        let anchor = v.image_to_client(u);
        assert!((anchor.0 - 123.0).abs() < 1e-7 && (anchor.1 - 77.0).abs() < 1e-7);
        let p0 = s.pan;
        send(hwnd, WM_LBUTTONDOWN, 1, packed(50, 60));
        send(hwnd, WM_MOUSEMOVE, 1, packed(63, 41));
        assert_eq!(shared.current_snapshot().pan, (p0.0 + 13.0, p0.1 - 19.0));
        send(hwnd, WM_CAPTURECHANGED, 0, LPARAM(0));
        let pan = shared.current_snapshot().pan;
        send(hwnd, WM_MOUSEMOVE, 1, packed(900, 900));
        assert_eq!(shared.current_snapshot().pan, pan);
        let stable = shared.current_snapshot();
        let p = count(Counter::AnimationPresented);
        tests::pump(&mut context, &loader, hwnd, || {
            count(Counter::AnimationPresented) >= p + 10
        })?;
        assert_eq!(
            (
                shared.current_snapshot().zoom,
                shared.current_snapshot().pan
            ),
            (stable.zoom, stable.pan)
        );
        assert_eq!(shared.image_generation(), generation);
        assert_eq!(
            count(Counter::AnimationStarted),
            sessions,
            "几何输入/Loop 不重启 Session"
        );
        let pauses = count(Counter::AnimationPaused);
        shared.toggle_animation_pause();
        tests::pump(&mut context, &loader, hwnd, || {
            count(Counter::AnimationPaused) > pauses
        })?;
        shared.zoom_at(1.2, (80.0, 70.0));
        shared.pan_by(-11.0, 17.0);
        let paused = shared.current_snapshot();
        quiet(&mut context)?;
        shared.resize(0, 0);
        shared.resize(paused.width, paused.height);
        shared.animation_dialog(true);
        shared.animation_dialog(false);
        assert!(shared.animation_control().2.user_paused);
        assert_eq!(
            (
                shared.current_snapshot().zoom,
                shared.current_snapshot().pan
            ),
            (paused.zoom, paused.pan)
        );
        shared.toggle_animation_pause();
        let p = count(Counter::AnimationPresented);
        tests::pump(&mut context, &loader, hwnd, || {
            count(Counter::AnimationPresented) >= p + 3
        })?;
        assert_eq!(
            (
                shared.current_snapshot().zoom,
                shared.current_snapshot().pan
            ),
            (paused.zoom, paused.pan)
        );
        assert_eq!(count(Counter::AnimationStarted), sessions);
        shared.set_view_mode(ViewMode::NativePixels);
        for name in [
            "a.jpg",
            "b.png",
            "c.bmp",
            "large.png",
            "motion.gif",
            "a.jpg",
        ] {
            send(hwnd, WM_LBUTTONDOWN, 1, packed(1, 2));
            schedule_selection(&mut context, &loader, dir.0.join(name));
            assert!(context.drag_position.is_none());
            let generation = context.navigation.generation;
            tests::pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == generation
            })?;
            let s = shared.current_snapshot();
            assert_eq!(
                (s.view_mode, s.zoom, s.pan),
                (ViewMode::NativePixels, 1.0, (0.0, 0.0))
            );
        }
        quiet(&mut context)?;
        let copies = shared
            .metrics
            .lock()
            .unwrap()
            .sample_count(Metric::WicCopyPixels);
        let uploads = shared
            .metrics
            .lock()
            .unwrap()
            .sample_count(Metric::ImageTextureUpload);
        for i in 0..120 {
            let n = present_count();
            let factor = if i % 2 == 0 { 1.2 } else { 1.0 / 1.2 };
            shared.zoom_at(factor, (123.0, 77.0));
            shared.pan_by(1.0, -1.0);
            tests::pump(&mut context, &loader, hwnd, || present_count() > n)?;
        }
        assert_eq!(
            shared
                .metrics
                .lock()
                .unwrap()
                .sample_count(Metric::WicCopyPixels),
            copies
        );
        assert_eq!(
            shared
                .metrics
                .lock()
                .unwrap()
                .sample_count(Metric::ImageTextureUpload),
            uploads
        );
        quiet(&mut context)?;
        let n = present_count();
        let wakes = count(Counter::AnimationRenderWake);
        quiet(&mut context)?;
        assert_eq!(present_count(), n);
        assert_eq!(count(Counter::AnimationRenderWake), wakes);
        send(hwnd, WM_LBUTTONDOWN, 1, packed(1, 2));
        send(hwnd, WM_KILLFOCUS, 0, LPARAM(0));
        assert!(context.drag_position.is_none());
        send(hwnd, WM_LBUTTONDOWN, 1, packed(1, 2));
        send(hwnd, WM_CANCELMODE, 0, LPARAM(0));
        assert!(context.drag_position.is_none());
        println!(
            "VIEW input negative_screen=true fractional_delta=15 navigation_cases=6 static_transform_steps=120 decode_reupload=0 extra_sessions=0 idle_extra_present=0"
        );
        Ok(())
    })();
    shared.request_shutdown();
    loader.request_stop();
    let rr = render.join().map_err(|_| anyhow!("视口渲染线程 panic"))?;
    loader.join()?;
    if let Some(done) = shared.animation_done_handle() {
        // SAFETY: Shared 持有完成事件直到清理结束；这是测试期限，不承诺抢占 WIC。
        assert_eq!(unsafe { WaitForSingleObject(done, 5000) }, WAIT_OBJECT_0);
    }
    shared.join_completed_animation()?;
    // SAFETY: Render 已 join，所有 HWND 使用者退出；WindowContext 仍存活。
    unsafe { DestroyWindow(hwnd) }?;
    println!("{}", shared.metrics_report());
    result?;
    rr
}
