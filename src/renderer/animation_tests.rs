//! 实际 WIC 输出经生产上传函数进入 D3D11；回读参考来自人工坐标表，不由上传器生成。
use super::*;
use crate::image::{
    ImageBudget,
    animation::{
        apng_fixture, fixture,
        tests::{next, stop, wait_state},
    },
    gif_tests::{Directory, memory},
    memory::CpuMemory,
};
use windows::Win32::Graphics::Direct3D11::*;

#[test]
fn frame_order_rejects_duplicates_gaps_invalid_pass_and_overflow() {
    assert!(valid_frame_order(None, 0, 0, 0, 5));
    assert!(valid_frame_order(Some(4), 5, 0, 1, 5));
    for (last, ordinal, index, pass, frames) in [
        (None, 1, 1, 0, 5),
        (Some(1), 1, 1, 0, 5),
        (Some(1), 3, 3, 0, 5),
        (Some(4), 5, 0, 0, 5),
        (None, 0, 0, 0, 0),
        (Some(u64::MAX), 0, 0, 0, 5),
    ] {
        assert!(!valid_frame_order(last, ordinal, index, pass, frames));
    }
}

/// 暂停中的单帧步进：前进一格、后退一格，端点处夹住不绕回，且帧状态仍然只由 Worker 流水线持有。
///
/// 这里不调用 Renderer，而是驱动真实的有界流水线（WIC 解码 + 合成 + 两 Credit 队列），
/// 断言"发布出来的帧号"逐次 +1 / -1，并且后退重新合成出来的像素与当初顺序经过那一帧逐字节相同。
#[test]
fn paused_stepping_moves_one_frame_each_way_and_clamps() -> Result<()> {
    let dir = Directory::new()?;
    let path = dir.0.join("step.gif");
    fixture::write(&path, [4, 3], &fixture::sample(), Some(1))?;
    let request = Request {
        path: path.clone(),
        selection_generation: 7,
        passes: None,
        background: RestoreBackground::Transparent,
    };
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let key = worker.start(request.clone())?;

    // 顺序播放时先记下每一帧的像素，作为"后退必须复原"的对照。
    let mut seen: Vec<(u32, Vec<u8>)> = Vec::new();
    for ordinal in 0..4 {
        let frame = next(&worker, key)?;
        assert_eq!(frame.ordinal, ordinal, "顺序输出的序号必须逐个推进");
        seen.push((frame.frame_index, frame.pixels().to_vec()));
    }
    assert!(worker.pause(key, true), "Worker 必须接受暂停");
    // 静默窗口钉的是负载无关的三条：不再发布新帧、队列不再变高、额度上限仍是两 Credit。
    // 原先它钉"poll 一个帧都不给"，那是把流水线时序当成契约——两 Credit 预取可能赶在
    // pause 之前把第 4 帧放进队列，poll 于是 legitimately 交出它，机器一忙就红：
    // 基线在 f880f5e 上正是这样偶发变红的（暂停后仍然发布了帧）。
    // 屏幕侧不受这条影响：渲染侧在暂停期间不向 Worker 取帧（`Player::pump` 的 paused 早退），
    // "暂停后不再上屏"的证据在 app::playback_tests 的 AnimationPresented 冻结计数。
    let frozen = worker.snapshot();
    let quiet = std::time::Instant::now();
    while quiet.elapsed() < Duration::from_millis(120) {
        let status = worker.snapshot();
        assert!(
            !matches!(status.phase, Phase::Failed | Phase::Stopped),
            "暂停把 Session 判成了失败：{:?}",
            status.error
        );
        assert_eq!(status.produced, frozen.produced, "暂停之后仍在发布新帧");
        assert!(status.queued <= frozen.queued, "暂停之后队列被填高");
        assert!(status.credit_peak <= 2, "在途额度越过两 Credit 上限");
        std::thread::sleep(Duration::from_millis(5));
    }

    // 前进一帧：已经顺序给出 0..=3，那么步进出来的必须是**第 4 帧**，不是第 3 帧。
    // （这一条原本写着 3，是半成品自带的用例——它从没跑过，所以off-by-one活到了今天。）
    // 无论第 4 帧是暂停前就排好的、还是这一步才发布出来的，交出来的都必须是它，
    // 且其后不再有第二帧：额度按交付结算，见 allow_step。连按不叠加由
    // grant_does_not_stack_while_the_producer_is_held 用发布门控钉死。
    assert!(worker.allow_step(key), "第一次步进申请必须成功");
    let forward = next(&worker, key)?;
    assert_eq!(forward.frame_index, 4, "`.` 必须前进恰好一帧（3 之后是 4）");
    assert_eq!(forward.ordinal, 4, "步进帧的序号也必须跟着走一格");
    assert_eq!(forward.pass, 0);
    // 像素对照不走"和 seen 里某一帧比"——seen 只到第 3 帧。这里另开一条**纯顺序**的
    // 新 Session，把它自己经过的第 4 帧当作参照：步进出来的那一帧必须与顺序播放的同一帧
    // 逐字节相同，这才证明步进复用的是同一条合成路径，而不是又造了一套近似实现。
    let oracle_key = worker.start(Request {
        path: path.clone(),
        selection_generation: 11,
        passes: None,
        background: RestoreBackground::Transparent,
    })?;
    let mut oracle: Vec<(u32, Vec<u8>)> = Vec::new();
    for ordinal in 0..5 {
        let frame = next(&worker, oracle_key)?;
        assert_eq!(frame.ordinal, ordinal, "参照 Session 的顺序输出被打破");
        oracle.push((frame.frame_index, frame.pixels().to_vec()));
    }
    assert_eq!(
        forward.pixels(),
        &oracle[4].1,
        "步进得到的第 4 帧与顺序播放的第 4 帧不是同一张图"
    );
    drop(oracle);
    // 额度已被这一次发布取走：不再有新的输出。
    let (status, frame) = worker.poll(key);
    assert!(
        frame.is_none(),
        "一次步进只能放行一帧，status={:?}",
        status.phase
    );
    drop(forward);

    // 后退一帧：只能重启 Session 从目标帧重新合成。当前位置是第 4 帧，所以目标必须是第 3 帧。
    let back_key = worker.seek(request.clone(), 3)?;
    assert_ne!(back_key, key, "后退使用新的 Session 身份");
    let backward = next(&worker, back_key)?;
    assert_eq!(
        backward.frame_index, 3,
        "`,` 必须后退恰好一帧（4 之后是 3）"
    );
    assert_eq!(backward.ordinal, 3, "后退 Session 的首帧序号就是目标帧");
    assert_eq!(backward.pass, 0);
    assert_eq!(
        backward.pixels(),
        seen[3].1,
        "后退重新合成的像素必须与顺序经过第 3 帧时逐字节相同"
    );
    assert!(worker.poll(back_key).1.is_none(), "后退同样只放行一帧");
    let state = worker.snapshot();
    assert!(
        state.credits <= 2 && state.queued <= 1,
        "步进不得抬高在途上限"
    );
    drop(backward);

    // 端点判定：夹住而不是取模绕回；单帧图不给出目标。
    assert_eq!(stepped_index(0, 5, crate::app::FrameStep::Backward), None);
    assert_eq!(stepped_index(4, 5, crate::app::FrameStep::Forward), None);
    assert_eq!(
        stepped_index(4, 5, crate::app::FrameStep::Backward),
        Some(3)
    );
    assert_eq!(stepped_index(0, 5, crate::app::FrameStep::Forward), Some(1));
    assert_eq!(
        stepped_index(2, 1, crate::app::FrameStep::Forward),
        None,
        "单帧动图没有可步进的帧"
    );
    assert!(valid_frame_order_from(None, 2, 2, 0, 5, 2));
    assert!(
        !valid_frame_order_from(None, 0, 0, 0, 5, 2),
        "从第 2 帧起步的 Session 不能收到 0 号输出"
    );
    assert!(
        !valid_frame_order_from(None, 5, 0, 1, 5, 5),
        "start 必须小于帧数"
    );

    worker.shutdown();
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0, "步进过后 Credit 必须全部归还");
    println!(
        "GIF stepping forward_to=4 backward_to=3 credits_peak={} queued={} frames=5 clamps=both_ends recompose_bytes_identical=true",
        state.credit_peak, state.queued
    );
    Ok(())
}

/// 暂停时队列里已经躺着预取好的那一帧：步进额度必须结算在这帧上，不能再换来一次发布。
///
/// 这是上面那条用例里随机出现的另一支，这里用 `wait_state` 把它变成确定状态，
/// 因此它与负载无关。判据是 `produced`：队列里那一帧本来就计入 produced，
/// 取走它不改变 produced；若额度还被留着，卡在 `publish` 里的下一帧会立刻入队，
/// produced 立刻 +1 —— 去掉 allow_step 的结算分支即可复现。
#[test]
fn paused_grant_is_spent_on_the_queued_frame_not_on_a_prefetch() -> Result<()> {
    let dir = Directory::new()?;
    let path = dir.0.join("queued-step.gif");
    fixture::write(&path, [4, 3], &fixture::sample(), Some(1))?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let key = worker.start(Request {
        path,
        selection_generation: 5,
        passes: None,
        background: RestoreBackground::Transparent,
    })?;
    for ordinal in 0..4 {
        let frame = next(&worker, key)?;
        assert_eq!(frame.ordinal, ordinal, "顺序输出的序号必须逐个推进");
    }
    // 等到预取真的落地，才让"暂停时队列非空"成为前提而不是运气。排队的帧数只取决于
    // 消费者放手引用的快慢（一到两帧，两 Credit 上限），所以后面的判据都相对实测值写。
    wait_state(&worker, |s| s.queued >= 1);
    assert!(worker.pause(key, true), "Worker 必须接受暂停");
    let before = worker.snapshot();
    assert!(before.queued >= 1, "暂停没有覆盖到队列已排队的分支");

    assert!(worker.allow_step(key), "步进申请必须成功");
    // 暂停不回撤已经排队的帧（`pause` 的文档），所以这里把排队的都取走；
    // 取走之后必须一个都不再多，这才是"额度按交付结算"的可观察后果。
    let mut drained = Vec::new();
    let settle = std::time::Instant::now();
    while settle.elapsed() < Duration::from_millis(40) {
        let (status, frame) = worker.poll(key);
        assert!(
            !matches!(status.phase, Phase::Failed | Phase::Stopped),
            "暂停把 Session 判成了失败：{:?}",
            status.error
        );
        match frame {
            Some(frame) => drained.push((frame.frame_index, frame.ordinal, frame.pass)),
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    assert_eq!(
        (drained.first().copied(), drained.len()),
        (Some((4, 4, 0)), before.queued),
        "交出来的必须恰好是暂停前排队的那些帧，首帧为第 4 帧"
    );
    let after = worker.snapshot();
    assert_eq!(
        after.produced, before.produced,
        "额度被预取用掉了：暂停期间又多发布了一帧"
    );
    assert_eq!(after.queued, 0, "排队的帧交完之后就该空了");
    assert!(
        worker.poll(key).1.is_none(),
        "一次步进只放行一帧，之后不该还有输出"
    );

    // 额度已结算，下一次按键必须能重新申领，并恰好推进到紧跟其后的那一帧。
    // 期望值从实测的 drained 尾部推出来：排队两帧时尾部已经是第二轮第 0 帧。
    assert!(worker.allow_step(key), "已花掉的额度不该永久占住单槽");
    let expected = drained
        .last()
        .map(|&(_, ordinal, _)| ordinal + 1)
        .context("drained 不该为空")?;
    let second = next(&worker, key)?;
    assert_eq!(
        (second.frame_index, second.ordinal, second.pass),
        ((expected % 5) as u32, expected, (expected / 5) as u32),
        "第二次步进必须恰好再走一帧（五帧样本，序号跟着轮次走）"
    );
    drop(second);
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0, "步进过后 Credit 必须全部归还");
    println!(
        "GIF paused-grant queued_at_pause={} delivered={} produced_growth=0 second_press_advances=true",
        before.queued,
        drained.len()
    );
    Ok(())
}

/// 生产者被门控卡在"已解码、未发布"时，连按第二下不得叠出第二份额度。
///
/// 这条原来写在大用例的 `allow_step` 之后，成立与否取决于 Worker 有没有及时把额度用掉，
/// 机器一忙就翻。`hold_first_frame_for_test` 把发布这一步冻住，于是"额度未被消费"
/// 成为可断言的确定状态。
#[test]
fn grant_does_not_stack_while_the_producer_is_held() -> Result<()> {
    let dir = Directory::new()?;
    let path = dir.0.join("grant-stack.gif");
    fixture::write(&path, [4, 3], &fixture::sample(), Some(1))?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let (entered, release) = worker.hold_first_frame_for_test();
    let key = worker.start(Request {
        path,
        selection_generation: 3,
        passes: None,
        background: RestoreBackground::Transparent,
    })?;
    entered
        .recv_timeout(Duration::from_secs(5))
        .context("没有等到发布门控进入")?;
    assert!(worker.pause(key, true), "Worker 必须接受暂停");
    let held = worker.snapshot();
    assert_eq!(held.queued, 0, "门控冻住的是发布，此刻不该有已排队的帧");

    assert!(worker.allow_step(key), "第一次申请必须拿到额度");
    assert!(
        !worker.allow_step(key),
        "队列空且额度未被消费时不得叠加：连按不该把在途帧数抬高"
    );

    release
        .send(())
        .map_err(|_| anyhow::anyhow!("发布门控释放失败"))?;
    let frame = next(&worker, key)?;
    assert_eq!(
        (frame.frame_index, frame.ordinal, frame.pass),
        (0, 0, 0),
        "被扣住的第 0 帧必须恰好放行一帧"
    );
    drop(frame);
    let settled = std::time::Instant::now();
    while settled.elapsed() < Duration::from_millis(60) {
        let s = worker.snapshot();
        assert_eq!(s.produced, 1, "一份额度只该带来一次发布");
        assert!(s.credits <= 2 && s.queued <= 1, "暂停中因步进叠加了缓冲");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(worker.poll(key).1.is_none(), "一次额度只放行一帧");
    let peak = worker.snapshot().credit_peak;
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0, "Credit 必须全部归还");
    println!(
        "GIF grant-stack second_grant_refused=true produced_after_release=1 credits_peak={peak}"
    );
    Ok(())
}

#[test]
fn selection_generation_and_session_id_are_independent() {
    let a = SessionKey {
        selection_generation: 7,
        id: 1,
    };
    assert_ne!(
        a,
        SessionKey {
            selection_generation: 8,
            id: 1
        }
    );
    assert_ne!(
        a,
        SessionKey {
            selection_generation: 7,
            id: 2
        }
    );
}

fn readback(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
) -> Result<Vec<u8>> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: texture 是本测试持有的有效 COM 引用，desc 是有效输出。
    unsafe { texture.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    let mut staging = None;
    // SAFETY: staging 尺寸与格式来自源纹理，无初始指针。
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging)) }?;
    let staging = staging.context("缺少 staging")?;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: 当前线程独占 Immediate Context；Map(READ) 等待这份复制完成，不使用 Frame Latency 充当 Fence。
    unsafe {
        context.CopyResource(&staging, texture);
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    }
    let mut result = Vec::new();
    for y in 0..desc.Height as usize {
        // SAFETY: 行数与宽度来自同一纹理描述，Map 成功且 RowPitch 由 D3D11 提供；指针只在 Unmap 前借用。
        result.extend_from_slice(unsafe {
            std::slice::from_raw_parts(
                (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
                desc.Width as usize * 4,
            )
        });
    }
    // SAFETY: 所有行借用已结束，配对成功的 Map。
    unsafe { context.Unmap(&staging, 0) };
    Ok(result)
}

#[test]
#[ignore = "Windows Release 动画 Texture 更新、GPU 回读、Credit 与共享预算诊断"]
fn release_animation_gpu_frames() -> Result<()> {
    memory("playback-gpu-before")?;
    let dir = Directory::new()?;
    let path = dir.0.join("pixels.gif");
    fixture::write(&path, [4, 3], &fixture::sample(), Some(1))?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let key = worker.start(Request {
        path,
        selection_generation: 1,
        passes: std::num::NonZeroU32::new(2),
        background: RestoreBackground::Transparent,
    })?;
    let (device, _, context, _) = create_device()?;
    let mut gpu = GpuFrames::default();
    let mut texture_id = None;
    let oracle = fixture::oracle();
    let mut times = Vec::new();
    // 十帧里保持 alpha 0（即透出 GPU 棋盘）的画布像素总数，用作“CPU 不压底色”的证据计数。
    let mut transparent_pixels = 0usize;
    for ordinal in 0..10 {
        let frame = next(&worker, key)?;
        let mut expected = oracle[ordinal % 5].clone();
        for pixel in expected.as_chunks_mut::<4>().0 {
            if *pixel == [0, 0, 0, 255] {
                pixel.fill(0);
            }
        }
        let source = frame.metadata.source.clone();
        if ordinal == 0 {
            assert!(
                gpu.upload(
                    &device,
                    &context,
                    &frame,
                    &source,
                    512 * 1024 * 1024,
                    512 * 1024 * 1024
                )
                .is_err()
            );
            assert_eq!(gpu.bytes(), 0, "共享总额度不足不应分配资源");
        }
        let at = Instant::now();
        gpu.upload(&device, &context, &frame, &source, 0, 512 * 1024 * 1024)?;
        assert!(gpu.view(&source, Some(1)).is_some());
        assert!(
            gpu.view(&source, Some(2)).is_none(),
            "同一源的新 Generation 不能复用旧 Session 画面"
        );
        times.push(at.elapsed().as_micros());
        let texture = gpu.active.as_ref().unwrap().texture.clone();
        let id = texture.as_raw();
        if let Some(old) = texture_id {
            assert_eq!(id, old, "同尺寸所有帧应复用同一纹理");
        } else {
            texture_id = Some(id);
        }
        // 先释放 CPU 帧，再等待 GPU 回读；证明源像素无需保活到 GPU 执行完成。
        drop(frame);
        let actual = readback(&device, &context, &texture)?;
        assert_eq!(actual, expected, "ordinal={ordinal}");
        // CPU 合成不把任何观看器底色压进画布：恢复区保持 alpha 0（预乘即三通道同零），
        // 可见背景唯一地由 GPU 那张屏幕空间棋盘给出，逐位一致性见 view_tests 的同名回读。
        for (index, pixel) in actual.as_chunks::<4>().0.iter().enumerate() {
            if pixel[3] == 0 {
                assert_eq!(
                    pixel,
                    &[0, 0, 0, 0][..],
                    "ordinal={ordinal} pixel={index} 残留了 CPU 底色"
                );
                transparent_pixels += 1;
            }
        }
    }
    wait_state(&worker, |s| s.phase == Phase::Completed);
    assert_eq!(worker.snapshot().credits, 0);
    assert_eq!(pool.usage().total, 0);
    gpu.retire(&device, &context)?;
    assert_eq!(gpu.bytes(), 48, "退役 Query 完成前仍须计费");
    // 后续 READ Map 是独立测试同步点，确保排在 EVENT Query 后的 GPU 工作已完成。
    let texture = gpu.retired[0].slot.texture.clone();
    readback(&device, &context, &texture)?;
    gpu.collect(&context)?;
    assert_eq!(gpu.bytes(), 0);
    let shutdown = stop(&mut worker)?;
    times.sort_unstable();
    assert!(
        transparent_pixels > 0,
        "动画帧没有出现 alpha 0 像素，透明语义走偏"
    );
    println!(
        "GPU animation exact_pixels=120 uploads=10 texture_objects=1 transparent_pixels={transparent_pixels} payload_peak={} upload_p50_us={} upload_p95_us={} shutdown_us={} credits={} bytes={}",
        gpu.peak,
        times[4],
        times[9],
        shutdown.as_micros(),
        worker.snapshot().credits,
        pool.usage().total
    );
    memory("playback-gpu-after")?;
    Ok(())
}

#[test]
#[ignore = "Windows Release 门控松键竞态：旧进度结果与最新 GPU 探测同批次"]
fn release_stale_progress_keeps_latest_gpu_probe() -> Result<()> {
    use windows::{
        Win32::{
            Foundation::CloseHandle,
            System::Threading::{CreateEventW, WaitForSingleObject},
            UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW},
        },
        core::w,
    };
    struct Notify(HANDLE);
    impl Drop for Notify {
        fn drop(&mut self) {
            // SAFETY: 诊断已 join 唯一 Render Thread，之后没有发布者使用此 UI 通知事件。
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
    let dir = Directory::new()?;
    let path = dir.0.join("poster.gif");
    fixture::write(&path, [4, 3], &fixture::sample(), Some(0))?;
    let _com = crate::image::ComMta::initialize()?;
    let image = Arc::new(crate::image::gif_tests::decode(&path)?);
    let (shared, _event) = crate::app::tests::test_shared()?;
    // SAFETY: 无名 auto-reset event，由此测试保活至 Render join 后。
    let notification = Notify(unsafe { CreateEventW(None, false, false, None) }?);
    shared.set_ui_ready_event(notification.0);
    shared.resize(128, 96);
    shared.set_navigation_generation(3, Some(1));
    shared.set_image(2, Arc::clone(&image), Instant::now(), false);
    shared.request_gpu_probe(crate::app::ResolvedSelection {
        generation: 3,
        path: path.clone(),
        identity: image.source.clone(),
        requested_at: Instant::now(),
        preloads: vec![],
    });
    // SAFETY: 使用系统 STATIC 类，不携带短期 Rust 指针；窗口只由当前测试线程销毁。
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("batch handoff"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            128,
            96,
            None,
            None,
            None,
            None,
        )
    }?;
    let (entered_tx, entered) = std::sync::mpsc::sync_channel(1);
    let (release, gate) = std::sync::mpsc::sync_channel(1);
    let rs = Arc::clone(&shared);
    let raw = hwnd.0 as isize;
    let thread = std::thread::spawn(move || -> Result<()> {
        let mut renderer = Renderer::new(HWND(raw as _), &rs, Instant::now())?;
        renderer.batch_gate = Some((entered_tx, gate));
        renderer.run(&rs)
    });
    let result = (|| -> Result<()> {
        entered.recv_timeout(Duration::from_secs(5))?;
        // Render 已取走同一批次的旧图片 2 与最新探测 3；此时松键只失效图片 2。
        shared.end_navigation_progress();
        assert!(!shared.can_present_image_generation(2));
        release.send(())?;
        // SAFETY: UI 通知事件仍存活，测试超时只标记失败，不改变生产等待策略。
        anyhow::ensure!(
            unsafe { WaitForSingleObject(notification.0, 5000) }
                == windows::Win32::Foundation::WAIT_OBJECT_0,
            "旧进度被拒收时丢失了同批次最新 GPU 探测答复"
        );
        assert!(
            matches!(shared.take_gpu_probe_reply(), Some(GpuProbeReply::Miss(s)) if s.generation == 3)
        );
        Ok(())
    })();
    let _ = release.try_send(());
    shared.request_shutdown();
    let rr = thread
        .join()
        .map_err(|_| anyhow!("批次门控测试 Render panic"))?;
    // SAFETY: Render 已 join，当前测试线程仍拥有窗口。
    unsafe { DestroyWindow(hwnd) }?;
    result?;
    rr?;
    println!(
        "Stale batch handoff: obsolete image rejected, latest GPU probe delivered, no final-target starvation"
    );
    Ok(())
}

/// 渲染线程的内容闸门：只接受**容器自己的**动画标签。三容器各自一条断言，两类不该上屏的
/// 标签（静态图、GIF poster）各一条反例——WebP 帧不能冒充 GIF poster，APNG 帧既不能冒充
/// GIF 帧也不能冒充 WebP 帧：三条流水线的合成语义互不相同，标签错了像素就是错的。
#[test]
fn webp_render_gate_accepts_only_animation_tags() {
    use crate::image::ImageContent;
    assert!(accepted_content(ImageContent::WebPAnimationV1));
    assert!(accepted_content(ImageContent::GifAnimationV1));
    assert!(
        accepted_content(ImageContent::ApngAnimationV1),
        "APNG 帧是第三条容器的合法输出"
    );
    assert!(
        !accepted_content(ImageContent::Static),
        "静态 WebP / 静态 PNG 的内容标签不能过动画闸门"
    );
    assert!(
        !accepted_content(ImageContent::GifPosterV1),
        "poster 标签不能当动画帧上屏"
    );
    assert_eq!(container_tag(ImageContent::WebPAnimationV1), "WebP");
    assert_eq!(container_tag(ImageContent::GifAnimationV1), "GIF");
    assert_eq!(container_tag(ImageContent::ApngAnimationV1), "APNG");
    assert_eq!(container_tag(ImageContent::Static), "unknown-container");
    assert_eq!(
        container_tag(ImageContent::GifPosterV1),
        "unknown-container",
        "poster 不是任何一条动画流水线的容器名"
    );
}

/// 动画 WebP 帧走生产上传函数进 D3D11，回读像素必须与手工期望表逐字节相同。
#[test]
#[ignore = "Windows Release 动画 WebP 的 GPU 上传、RGBA 回读与 Credit 诊断"]
fn release_webp_gpu_frames() -> Result<()> {
    memory("webp-gpu-before")?;
    let (device, _, context, _) = create_device()?;
    // (夹具, 扫描轮数, 每帧手写期望表, 单帧纹理字节 = 画布宽×高×4)。
    // 期望表与 `image::animation::webp_tests` 同源，避免第二真相源。
    let cases: Vec<(&str, u32, Vec<Vec<&str>>, u64)> = vec![
        (
            "webp-anim-basic.webp",
            2,
            vec![
                vec!["RRRR", "RRRR", "RRRR", "RRRR"],
                vec!["RRGG", "RRGG", "RRRR", "RRRR"],
                vec!["RRGG", "RRGG", "BBRR", "BBRR"],
            ],
            64,
        ),
        (
            "webp-anim-dispose.webp",
            1,
            vec![
                vec!["RRRR", "RRRR"],
                vec!["GGRR", "GGRR"],
                vec!["kkBB", "kkBB"],
            ],
            32,
        ),
    ];
    for (name, passes, rows, frame_bytes) in cases {
        let mut uploads = 0usize;
        let mut exact_pixels = 0usize;
        let mut transparent_pixels = 0usize;
        let oracle: Vec<Vec<u8>> = rows
            .iter()
            .map(|r| crate::image::animation::webp_tests::oracle(r))
            .collect();
        let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
        let mut worker = AnimationWorker::new(pool.clone());
        let key = worker.start(Request {
            path: std::path::PathBuf::from("tests/fixtures").join(name),
            selection_generation: 1,
            passes: std::num::NonZeroU32::new(passes),
            background: RestoreBackground::Transparent,
        })?;
        let mut gpu = GpuFrames::default();
        let mut texture_id = None;
        let total = oracle.len() * passes as usize;
        for ordinal in 0..total {
            let frame = next(&worker, key)?;
            assert_eq!(
                frame.metadata.source.content,
                crate::image::ImageContent::WebPAnimationV1,
                "{name} 帧不能顶 GIF 标签上屏"
            );
            let expected = &oracle[ordinal % oracle.len()];
            assert_eq!(
                frame.pixels(),
                &expected[..],
                "{name} ordinal={ordinal} CPU 画布"
            );
            let source = frame.metadata.source.clone();
            gpu.upload(&device, &context, &frame, &source, 0, 512 * 1024 * 1024)?;
            assert!(gpu.view(&source, Some(1)).is_some());
            assert!(
                gpu.view(&source, Some(2)).is_none(),
                "同一源的新 Generation 不能复用旧 Session 画面"
            );
            let texture = gpu.active.as_ref().unwrap().texture.clone();
            let id = texture.as_raw();
            if let Some(old) = texture_id {
                assert_eq!(id, old, "{name} 同尺寸所有帧应复用同一纹理");
            } else {
                texture_id = Some(id);
            }
            drop(frame);
            let actual = readback(&device, &context, &texture)?;
            assert_eq!(
                &actual[..],
                &expected[..],
                "{name} ordinal={ordinal} GPU 回读与本模块画布不符"
            );
            uploads += 1;
            exact_pixels += actual.len() / 4;
            for pixel in actual.as_chunks::<4>().0 {
                if pixel[3] == 0 {
                    assert_eq!(
                        pixel,
                        &[0, 0, 0, 0][..],
                        "{name} ordinal={ordinal} 残留了 CPU 底色"
                    );
                    transparent_pixels += 1;
                }
            }
        }
        wait_state(&worker, |s| s.phase == Phase::Completed);
        assert_eq!(worker.snapshot().credit_peak, 2, "{name} credit_peak");
        assert_eq!(worker.snapshot().credits, 0, "{name} final_credits");
        assert_eq!(pool.usage().total, 0, "{name} 输出释放后不留像素");
        gpu.retire(&device, &context)?;
        assert_eq!(gpu.bytes(), frame_bytes, "{name} 退役 Query 完成前仍须计费");
        let texture = gpu.retired[0].slot.texture.clone();
        readback(&device, &context, &texture)?;
        gpu.collect(&context)?;
        assert_eq!(gpu.bytes(), 0, "{name} 退役完成后 GPU 计费归零");
        stop(&mut worker)?;
        // dispose 样本的恢复区必须留下 alpha 0（棋盘由 GPU 画，CPU 不压底色）；
        // basic 样本每张画布都被第 0 帧整幅盖住，本来就没有透明像素，不能拿它做这条判据。
        if name.contains("dispose") {
            assert!(
                transparent_pixels > 0,
                "{name} 的恢复区没有出现 alpha 0 像素，透明语义走偏"
            );
        }
        println!(
            "WEBP GPU case={name} uploads={uploads} exact_pixels={exact_pixels} \
             transparent_pixels={transparent_pixels} gpu_payload_peak={} credit_peak={} \
             final_credits={} cpu_bytes={}",
            gpu.peak,
            worker.snapshot().credit_peak,
            worker.snapshot().credits,
            pool.usage().total,
        );
    }
    memory("webp-gpu-after")?;
    Ok(())
}

/// APNG 帧走同一条生产上传函数进 D3D11，回读像素必须与手写期望表逐字节相同。
/// 两条夹具各自盯一件事：`blend-alpha` 是 blend_op=OVER 的半透明叠合（`M` 那一格），
/// `opaque-background` 是不透明底上的 SOURCE 覆盖 + dispose=BACKGROUND 的恢复区。
/// 期望表来自 `apng_tests::oracle`，与 `image::animation::apng` 的合成器无关，
/// 不从被测实现反推。
#[test]
#[ignore = "Windows Release APNG 动画的 GPU 上传、RGBA 回读与 Credit 诊断"]
fn release_apng_gpu_frames() -> Result<()> {
    memory("apng-gpu-before")?;
    let (device, _, context, _) = create_device()?;
    let dir = Directory::new()?;
    // (夹具, 扫描轮数, 每帧手写期望表, 单帧纹理字节 = 画布宽×高×4)。
    let cases: Vec<(&str, u32, Vec<Vec<&str>>, u64)> = vec![
        (
            "blend-alpha",
            1,
            vec![
                vec!["RRRR", "RRRR"],
                vec!["MMRR", "MMRR"],
                vec!["kRRR", "kRRR"],
            ],
            32,
        ),
        (
            "opaque-background",
            2,
            vec![
                vec!["RRRR", "RRRR"],
                vec!["GGRR", "GGRR"],
                vec!["kkBB", "kkBB"],
            ],
            32,
        ),
    ];
    for (name, passes, rows, frame_bytes) in cases {
        let mut uploads = 0usize;
        let mut exact_pixels = 0usize;
        let mut transparent_pixels = 0usize;
        let oracle: Vec<Vec<u8>> = rows
            .iter()
            .map(|r| crate::image::animation::apng_tests::oracle(r))
            .collect();
        let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
        let mut worker = AnimationWorker::new(pool.clone());
        let key = worker.start(Request {
            path: apng_fixture::write(&dir.0.join(format!("{name}.apng")), name)?,
            selection_generation: 1,
            passes: std::num::NonZeroU32::new(passes),
            background: RestoreBackground::Transparent,
        })?;
        let mut gpu = GpuFrames::default();
        let mut texture_id = None;
        let total = oracle.len() * passes as usize;
        for ordinal in 0..total {
            let frame = next(&worker, key)?;
            assert_eq!(
                frame.metadata.source.content,
                crate::image::ImageContent::ApngAnimationV1,
                "{name} 帧不能顶 GIF 或 WebP 的标签上屏"
            );
            let expected = &oracle[ordinal % oracle.len()];
            assert_eq!(
                frame.pixels(),
                &expected[..],
                "{name} ordinal={ordinal} CPU 画布"
            );
            let source = frame.metadata.source.clone();
            gpu.upload(&device, &context, &frame, &source, 0, 512 * 1024 * 1024)?;
            assert!(gpu.view(&source, Some(1)).is_some());
            assert!(
                gpu.view(&source, Some(2)).is_none(),
                "同一源的新 Generation 不能复用旧 Session 画面"
            );
            let texture = gpu.active.as_ref().unwrap().texture.clone();
            let id = texture.as_raw();
            if let Some(old) = texture_id {
                assert_eq!(id, old, "{name} 同尺寸所有帧应复用同一纹理");
            } else {
                texture_id = Some(id);
            }
            drop(frame);
            let actual = readback(&device, &context, &texture)?;
            assert_eq!(
                &actual[..],
                &expected[..],
                "{name} ordinal={ordinal} GPU 回读与本模块画布不符"
            );
            uploads += 1;
            exact_pixels += actual.len() / 4;
            for pixel in actual.as_chunks::<4>().0 {
                if pixel[3] == 0 {
                    assert_eq!(
                        pixel,
                        &[0, 0, 0, 0][..],
                        "{name} ordinal={ordinal} 残留了 CPU 底色"
                    );
                    transparent_pixels += 1;
                }
            }
        }
        wait_state(&worker, |s| s.phase == Phase::Completed);
        assert_eq!(worker.snapshot().credit_peak, 2, "{name} credit_peak");
        assert_eq!(worker.snapshot().credits, 0, "{name} final_credits");
        assert_eq!(pool.usage().total, 0, "{name} 输出释放后不留像素");
        gpu.retire(&device, &context)?;
        assert_eq!(gpu.bytes(), frame_bytes, "{name} 退役 Query 完成前仍须计费");
        let texture = gpu.retired[0].slot.texture.clone();
        readback(&device, &context, &texture)?;
        gpu.collect(&context)?;
        assert_eq!(gpu.bytes(), 0, "{name} 退役完成后 GPU 计费归零");
        stop(&mut worker)?;
        // 两条夹具都该出现 alpha 0 的画布像素：一条来自 SOURCE 的擦除，一条来自 BACKGROUND 的恢复。
        assert!(
            transparent_pixels > 0,
            "{name} 没有出现 alpha 0 像素，透明语义走偏"
        );
        println!(
            "APNG GPU case={name} uploads={uploads} exact_pixels={exact_pixels} \
             transparent_pixels={transparent_pixels} gpu_payload_peak={} credit_peak={} \
             final_credits={} cpu_bytes={}",
            gpu.peak,
            worker.snapshot().credit_peak,
            worker.snapshot().credits,
            pool.usage().total,
        );
    }
    // P6 收尾审阅 F5：大画布探针并入本步骤。此前 `--exact` 只选中两条小用例，
    // `exact_pixels=98304` 的局部矩形/OVER/PREVIOUS 判据只在变异回执里手工跑过一次，
    // 没有任何自动化钉住它——步骤名没变、契约没红，正是"步骤存在不等于声明被执行"。
    apng_gpu_large_rectangles()?;
    memory("apng-gpu-after")?;
    Ok(())
}

/// 大画布 APNG 的 GPU 帧回读：256×128、局部矩形刷新 + 半透明 OVER 混合 + PREVIOUS 处置。
/// 期望表**程序化生成**（按坐标判断每个像素落进哪个区域），不是从被测实现反推：
/// 第 0 帧整幅红；第 1 帧左上 128×64 是半透明绿叠红（OVER，`M` 那一格），其余仍是红；
/// 第 2 帧右上 128×64 是蓝（SOURCE），左上已由 PREVIOUS 恢复到红。
/// 由 `release_apng_gpu_frames`（门禁步）与独立 `#[ignore]` 用例共同调用（审阅 F5）。
fn apng_gpu_large_rectangles() -> Result<()> {
    memory("apng-large-before")?;
    let (device, _, context, _) = create_device()?;
    let dir = Directory::new()?;
    let name = "large-rectangles";
    let path = apng_fixture::write(&dir.0.join(format!("{name}.apng")), name)?;

    // 三个常量与 `apng_tests::oracle` 同色：R 红、B 蓝、M 半透明绿叠红。
    const R: [u8; 4] = [0, 0, 255, 255];
    const B: [u8; 4] = [255, 0, 0, 255];
    const M: [u8; 4] = [0, 128, 127, 255];
    const W: u32 = 256;
    const H: u32 = 128;
    // 第 1 帧：左上 128×64 是 M，其余红。
    let frame1 = {
        let mut buf = Vec::with_capacity((W * H * 4) as usize);
        for y in 0..H {
            for x in 0..W {
                let pixel = if x < 128 && y < 64 { M } else { R };
                buf.extend_from_slice(&pixel);
            }
        }
        buf
    };
    // 第 2 帧：右上 128×64 是蓝（左上已恢复红），其余红。
    let frame2 = {
        let mut buf = Vec::with_capacity((W * H * 4) as usize);
        for y in 0..H {
            for x in 0..W {
                let pixel = if x >= 128 && y < 64 { B } else { R };
                buf.extend_from_slice(&pixel);
            }
        }
        buf
    };
    let frame0 = {
        let mut buf = Vec::with_capacity((W * H * 4) as usize);
        for _ in 0..(W * H) {
            buf.extend_from_slice(&R);
        }
        buf
    };

    let expected: [Vec<u8>; 3] = [frame0, frame1, frame2];

    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let key = worker.start(Request {
        path,
        selection_generation: 1,
        passes: std::num::NonZeroU32::new(1),
        background: RestoreBackground::Transparent,
    })?;
    let mut gpu = GpuFrames::default();
    let mut uploads = 0usize;
    let mut exact_pixels = 0usize;
    for (ordinal, want) in expected.iter().enumerate() {
        let frame = next(&worker, key)?;
        assert_eq!(
            frame.metadata.source.content,
            crate::image::ImageContent::ApngAnimationV1,
            "{name} 帧不能顶 GIF 或 WebP 的标签上屏"
        );
        assert_eq!(
            frame.pixels(),
            &want[..],
            "{name} ordinal={ordinal} CPU 画布与程序化期望不符"
        );
        let source = frame.metadata.source.clone();
        gpu.upload(&device, &context, &frame, &source, 0, 512 * 1024 * 1024)?;
        let texture = gpu.active.as_ref().unwrap().texture.clone();
        drop(frame);
        let actual = readback(&device, &context, &texture)?;
        assert_eq!(
            &actual[..],
            &want[..],
            "{name} ordinal={ordinal} GPU 回读与期望不符"
        );
        uploads += 1;
        exact_pixels += actual.len() / 4;
    }
    wait_state(&worker, |s| s.phase == Phase::Completed);
    assert_eq!(worker.snapshot().credit_peak, 2, "{name} credit_peak");
    assert_eq!(worker.snapshot().credits, 0, "{name} final_credits");
    assert_eq!(pool.usage().total, 0, "{name} 输出释放后不留像素");
    stop(&mut worker)?;
    println!(
        "APNG GPU case={name} uploads={uploads} exact_pixels={exact_pixels} \
         gpu_payload_peak={} credit_peak={} final_credits={} cpu_bytes={}",
        gpu.peak,
        worker.snapshot().credit_peak,
        worker.snapshot().credits,
        pool.usage().total,
    );
    memory("apng-large-after")?;
    Ok(())
}
