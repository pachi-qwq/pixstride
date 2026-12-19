//! P7 删除路径的句柄共享证据：回收站搬运的本质是改名（同卷）或复制+删除（跨卷），
//! 两者都要求**所有存活句柄**授予 `FILE_SHARE_DELETE`。这些用例只用临时文件与同卷改名，
//! **不碰真回收站、不碰剪贴板**，因此默认跑、可进门禁。
//!
//! 三条用例互不冗余：
//! - 守卫位放开后 rename 成功（正向，产品行为）；
//! - 旧守卫位（1）下同一 rename 必须失败（负向对照，证明判据有牙，不是环境恒真）；
//! - WIC OnDemand 句柄存活时 rename 必失败、drop 后成功（这是删除流必须"先静默会话
//!   再重试 shell"的实证，也是 `app.rs::delete_current_image` 执行序的存在理由）。

use anyhow::Result;
use std::fs::{self, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, IWICBitmapDecoder, IWICImagingFactory, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::PCWSTR;

fn temp_root(tag: &str) -> Result<std::path::PathBuf> {
    // 独占命名统一走 `scratch_root`（理由见 `image::formats_tests::Scratch`）。
    // 顺带改为尊重 `PIXSTRIDE_TEST_ROOT`：回收站/共享删除语义与目录位置无关，
    // 但探针产物落进取证目录才是这套隔离环境本来的目的。
    Ok(crate::large::stream::tests::scratch_root(&format!(
        "pixstride-{tag}"
    )))
}

fn widen(path: &std::path::Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn rename(a: &std::path::Path, b: &std::path::Path) -> std::result::Result<(), u32> {
    let (wa, wb) = (widen(a), widen(b));
    unsafe {
        MoveFileExW(
            PCWSTR(wa.as_ptr()),
            PCWSTR(wb.as_ptr()),
            MOVEFILE_REPLACE_EXISTING,
        )
    }
    .map_err(|error| error.code().0 as u32)
}

/// 测试内的 `?` 落点：把 HRESULT 装回 anyhow 继续跑断言。
fn rename_ok(a: &std::path::Path, b: &std::path::Path) -> Result<()> {
    rename(a, b).map_err(|code| anyhow::anyhow!("改名失败 hr=0x{code:08X}"))
}

/// 正向：以守卫共享位打开并**保持句柄存活**，同卷改名必须成功。
/// 变异检验：把 `SOURCE_SHARE_MODE` 改回 1，这条立刻红。
#[test]
fn guard_share_mode_permits_rename_while_alive() -> Result<()> {
    for mode in [super::SOURCE_SHARE_MODE, super::SOURCE_SHARE_MODE_RW] {
        let root = temp_root(&format!("share-ok-{mode}"))?;
        let file = root.join("source.bin");
        fs::write(&file, b"pixstride")?;
        let guard = OpenOptions::new().read(true).share_mode(mode).open(&file)?;
        let result = rename(&file, &root.join("moved.bin"));
        drop(guard);
        assert_eq!(
            result,
            Ok(()),
            "共享位 {mode} 下存活句柄不该卡同卷改名，实际 {result:?}"
        );
        assert!(root.join("moved.bin").exists(), "改名必须真的生效");
        let _ = fs::remove_dir_all(&root);
    }
    Ok(())
}

/// 负向对照：旧守卫位（只放 FILE_SHARE_READ）下同一操作**必须失败**，且错误码
/// 是 ERROR_SHARING_VIOLATION（0x20）。没有这条，正向用例可能被环境恒真洗绿。
#[test]
fn read_bit_without_delete_blocks_rename() -> Result<()> {
    let root = temp_root("share-block")?;
    let file = root.join("source.bin");
    fs::write(&file, b"pixstride")?;
    let guard = OpenOptions::new().read(true).share_mode(1).open(&file)?;
    let error = rename(&file, &root.join("moved.bin"))
        .expect_err("只放 READ 的存活句柄必须挡住改名——挡不住说明这条判据没牙");
    assert_eq!(
        error & 0xFFFF,
        32,
        "期望 ERROR_SHARING_VIOLATION(32)，实际 0x{error:08X}"
    );
    // 释放句柄后同一改名必须立刻成功：证明失败原因就是这个句柄，不是别的。
    drop(guard);
    rename_ok(&file, &root.join("moved.bin"))?;
    let _ = fs::remove_dir_all(&root);
    Ok(())
}

/// WIC 内部句柄不归我们配置：OnDemand 解码器存活期间改名**必须失败**，drop 之后成功。
/// 这条钉住删除流"先 cancel 动画会话、再带重试做 shell 操作"的执行序的存在意义。
#[test]
fn wic_ondemand_decoder_blocks_rename_until_dropped() -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let root = temp_root("wic-block")?;
    let file = root.join("probe.png");
    // 1×1 不透明红的最小合法 PNG（逐字节手拼，IHDR/IDAT/IEND 齐备）。
    let png: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0xE2, 0x26, 0x41, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    fs::write(&file, png)?;
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
    let wide = widen(&file);
    let decoder: IWICBitmapDecoder = unsafe {
        factory.CreateDecoderFromFilename(
            PCWSTR(wide.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    }?;
    let mut width = 0u32;
    let mut height = 0u32;
    unsafe {
        let frame = decoder.GetFrame(0)?;
        let _ = frame.GetSize(&mut width, &mut height);
    }
    let target = root.join("wic-moved.png");
    let error = rename(&file, &target)
        .expect_err("WIC OnDemand 解码器存活时改名必须失败，否则删除流就不需要先静默会话");
    assert_eq!(
        error & 0xFFFF,
        32,
        "期望 ERROR_SHARING_VIOLATION(32)，实际 0x{error:08X}"
    );
    drop(decoder);
    rename_ok(&file, &target)?;
    let _ = fs::remove_dir_all(&root);
    Ok(())
}

/// `temp_root` 的同 tick 独占性：32 线程栅栏同刻申请，路径两两不同且真实存在，收尾删净。
#[test]
fn temp_roots_are_exclusive_under_one_clock_tick() {
    const THREADS: usize = 32;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                temp_root("race")
            })
        })
        .collect();
    let paths: Vec<std::path::PathBuf> = handles
        .into_iter()
        .map(|h| h.join().unwrap().unwrap())
        .collect();
    let distinct: std::collections::HashSet<&std::path::PathBuf> = paths.iter().collect();
    assert_eq!(
        distinct.len(),
        paths.len(),
        "同刻申请的 temp_root 出现共享目录"
    );
    for path in &paths {
        assert!(path.is_dir());
    }
    for path in &paths {
        let _ = fs::remove_dir_all(path);
    }
}
