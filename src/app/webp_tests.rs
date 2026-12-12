//! 用正式 ImageLoader、消息状态与 Render Thread 验证**动画 WebP** 的起播、Space 暂停、
//! `.`/`,` 逐帧、Loop 边界与静态隔离。隐藏窗口自动化不等同于负责人目视验收。

use super::*;
use crate::diagnostics::Counter;
use crate::image::gif_tests::{Directory, memory};
use crate::image::worker::ImageLoader;
use std::path::PathBuf;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

fn count(shared: &Shared, counter: Counter) -> u64 {
    shared.metrics.lock().unwrap().counter(counter)
}

/// 夹具是仓库内提交的合成文件；拷进测试目录后再选，避免把仓库路径交给生产导航逻辑。
fn copy_fixture(dir: &Directory, name: &str) -> Result<PathBuf> {
    let source = PathBuf::from("tests/fixtures").join(name);
    let target = dir.0.join(name);
    std::fs::copy(&source, &target)
        .with_context(|| format!("复制夹具 {} 失败", source.display()))?;
    Ok(target)
}

fn quiet(
    context: &mut Box<WindowContext>,
    loader: &ImageLoader,
    hwnd: windows::Win32::Foundation::HWND,
) -> Result<()> {
    let at = Instant::now();
    tests::pump(context, loader, hwnd, || {
        at.elapsed() >= Duration::from_millis(220)
    })
}

#[test]
#[ignore = "Windows Release 正式 WebP 动画播放、Space 暂停、`.`/`,` 逐帧、Loop 与静态隔离集成诊断"]
fn release_webp_playback_viewer() -> Result<()> {
    memory("webp-viewer-before")?;
    let dir = Directory::new()?;
    // 4x2 画布、3 帧、ANIM loop=2 → 应播出 3 轮共 9 帧（第 1 帧带 dispose）。
    let animated = copy_fixture(&dir, "webp-anim-dispose.webp")?;
    // 4 帧、每帧 ≥1 秒、ANIM loop=0（无限）。步进判据必须用它：快样本会在按键之前自己播完，
    // 播完后 `animation_available=false`，`step_frame` 按既有语义直接丢弃意图。
    let slow = copy_fixture(&dir, "webp-anim-slow.webp")?;
    let single = copy_fixture(&dir, "webp-anim-single.webp")?;
    let statics = [
        copy_fixture(&dir, "formats-webp-lossy-32.webp")?,
        copy_fixture(&dir, "formats-webp-lossless-alpha-16.webp")?,
    ];
    let (shared, _event) = tests::test_shared()?;
    let mut loader = ImageLoader::start(crate::image::ImageBudget::default(), Arc::clone(&shared))?;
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
        appearance: crate::theme::ResolvedAppearance::default(),
        info_window: None,
        notices: Default::default(),
        alert: None,
        action: None,
        navigation: UiNavigation::default(),
    });
    let hwnd = crate::window::create_main_window(&mut context)?;
    shared.resize(640, 480);
    let rs = Arc::clone(&shared);
    let raw = hwnd.0 as isize;
    let render =
        thread::spawn(move || crate::renderer::render_thread_with_animation(raw, rs, animation));
    let result = (|| -> Result<()> {
        // ---- 自动播放与 Loop 边界 ----
        let started = count(&shared, Counter::AnimationStarted);
        let presented = count(&shared, Counter::AnimationPresented);
        schedule_selection(&mut context, &loader, animated.clone());
        tests::pump(&mut context, &loader, hwnd, || {
            count(&shared, Counter::AnimationCompleted) > 0
        })
        .context("等待动画 WebP 自动播完一轮")?;
        assert_eq!(
            count(&shared, Counter::AnimationStarted) - started,
            1,
            "动画 WebP 必须自己起播，不需要任何 GIF 之外的按键"
        );
        assert_eq!(
            count(&shared, Counter::AnimationPresented) - presented,
            9,
            "3 帧 × loop 2（即 3 轮）应播出 9 帧；WebP 不复用 poster，所以每轮第 0 帧也算一次上屏"
        );
        // 播完之后不能有空转唤醒。
        let wakes = count(&shared, Counter::AnimationRenderWake);
        let presents = count(&shared, Counter::AnimationPresented);
        quiet(&mut context, &loader, hwnd)?;
        assert_eq!(
            count(&shared, Counter::AnimationRenderWake),
            wakes,
            "结束后仍有周期唤醒"
        );
        assert_eq!(count(&shared, Counter::AnimationPresented), presents);

        // ---- 播完之后按键不再推进（loop 结束的既有语义）----
        let done = count(&shared, Counter::AnimationPresented);
        shared.step_frame(FrameStep::Forward);
        quiet(&mut context, &loader, hwnd)?;
        assert_eq!(
            count(&shared, Counter::AnimationPresented),
            done,
            "有限 loop 跑完后不得再被步进推走"
        );

        // ---- Space 暂停 / 恢复 ----
        schedule_selection(&mut context, &loader, slow.clone());
        let base = count(&shared, Counter::AnimationPresented);
        tests::pump(&mut context, &loader, hwnd, || {
            count(&shared, Counter::AnimationPresented) > base
        })
        .context("等待慢速动画播出第一帧")?;
        let pauses = count(&shared, Counter::AnimationPaused);
        context.action = Some(WindowAction::ToggleAnimation);
        process_window_action(&mut context, &loader, hwnd);
        tests::pump(&mut context, &loader, hwnd, || {
            count(&shared, Counter::AnimationPaused) > pauses
        })
        .context("等待 Space 暂停生效")?;
        assert!(
            shared.animation_control().2.user_paused,
            "Space 必须落到用户暂停"
        );
        let frozen = count(&shared, Counter::AnimationPresented);
        quiet(&mut context, &loader, hwnd)?;
        assert_eq!(
            count(&shared, Counter::AnimationPresented),
            frozen,
            "暂停期间不得继续上屏"
        );

        // ---- `.` 前进一格 / `,` 后退一格 ----
        shared.step_frame(FrameStep::Forward);
        tests::pump(&mut context, &loader, hwnd, || {
            count(&shared, Counter::AnimationPresented) > frozen
        })
        .context("等待 `.` 步进一帧")?;
        let after_forward = count(&shared, Counter::AnimationPresented);
        assert_eq!(after_forward - frozen, 1, "一次 `.` 只推进一帧");
        quiet(&mut context, &loader, hwnd)?;
        assert_eq!(count(&shared, Counter::AnimationPresented), after_forward);

        shared.step_frame(FrameStep::Backward);
        tests::pump(&mut context, &loader, hwnd, || {
            count(&shared, Counter::AnimationPresented) > after_forward
        })
        .context("等待 `,` 后退一帧")?;
        let after_backward = count(&shared, Counter::AnimationPresented);
        assert_eq!(
            after_backward - after_forward,
            1,
            "一次 `,` 只回退一帧（后退走重新合成的新 Session）"
        );
        quiet(&mut context, &loader, hwnd)?;
        assert_eq!(
            count(&shared, Counter::AnimationPresented),
            after_backward,
            "后退之后仍然停在暂停态，不得自己播下去"
        );
        assert!(
            shared.animation_control().2.user_paused,
            "步进不改写用户的暂停意图"
        );

        // 恢复播放：从后退到的那一帧继续往前。
        let resumes = count(&shared, Counter::AnimationPresented);
        context.action = Some(WindowAction::ToggleAnimation);
        process_window_action(&mut context, &loader, hwnd);
        tests::pump(&mut context, &loader, hwnd, || {
            count(&shared, Counter::AnimationPresented) > resumes + 1
        })
        .context("等待恢复播放后继续上屏")?;

        // ---- 单帧动画容器与静态 WebP 都不起播 ----
        for (path, label) in std::iter::once((single.clone(), "单帧 WebP"))
            .chain(statics.iter().cloned().map(|p| (p, "静态 WebP")))
        {
            let started = count(&shared, Counter::AnimationStarted);
            schedule_selection(&mut context, &loader, path);
            let generation = context.navigation.generation;
            tests::pump(&mut context, &loader, hwnd, || {
                shared.metrics.lock().unwrap().presented_generation() == generation
            })
            .with_context(|| format!("等待 {label} 上屏"))?;
            quiet(&mut context, &loader, hwnd)?;
            assert_eq!(
                count(&shared, Counter::AnimationStarted),
                started,
                "{label} 不得进入动画流水线"
            );
            assert!(
                !shared.animation_control().2.available,
                "{label} 不该把动画入口打开"
            );
        }
        println!(
            "WEBP VIEWER loop_presents=9 forward_step=1 backward_step=1 pause_freeze=verified \
             single_or_static_sessions=0 started_total={} presented_total={}",
            count(&shared, Counter::AnimationStarted) - started,
            count(&shared, Counter::AnimationPresented) - presented,
        );
        Ok(())
    })();
    shared.request_shutdown();
    loader.request_stop();
    let rr = render
        .join()
        .map_err(|_| anyhow!("WebP 播放渲染线程 panic"))?;
    loader.join()?;
    if let Some(done) = shared.animation_done_handle() {
        // SAFETY: Shared 持有 Completion，事件活到等待结束；诊断期限不承诺 WIC 可被抢占。
        anyhow::ensure!(
            unsafe { WaitForSingleObject(done, 5000) } == windows::Win32::Foundation::WAIT_OBJECT_0,
            "动画清理超时"
        );
    }
    shared.report_animation_completion();
    assert!(shared.join_completed_animation()?);
    // SAFETY: 所有会访问 HWND 的线程已退出，WindowContext 仍存活，当前线程拥有窗口。
    unsafe { DestroyWindow(hwnd) }?;
    result?;
    rr?;
    // 退出后的额度回收由上面 `report_animation_completion()` 打印的
    // `animation_bytes=/credits=/shared_cpu_peak=/animation_peak=` 行给出证据；
    // 此处不能再取 `loader.animation()`——工作器早在 `take_animation()` 时移交给了 Render Thread。
    memory("webp-viewer-after")?;
    Ok(())
}
