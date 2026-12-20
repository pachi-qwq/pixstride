//! 只读检查显式指定目录中的相机文件，记录正式加载线程实际交付的像素。

use super::super::{is_camera_path, orientation, require_sensor_decoder, select_sensor_decoder};
use crate::image::{
    self, ComMta, DecodedImage, ImageBudget, ImageContent, SourceIdentity,
    worker::{ImageLoader, LoaderMessage},
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows::{
    Win32::{Foundation::GENERIC_READ, Graphics::Imaging::WICDecodeMetadataCacheOnDemand},
    core::PCWSTR,
};

/// 独立查询 WIC 的帧尺寸与方向。缺少方向标签时另记缺失，避免把默认值当作实测值。
fn sensor_frame(path: &Path) -> Result<(u32, u32)> {
    let factory = image::wic_factory()?;
    let wide = image::wide_nul(path);
    // SAFETY: wide 在打开期间保持 NUL 结尾。工厂、解码器、帧和元数据接口均在当前 MTA 内使用。
    let (container, clsid, frame, format, tag, mut width, mut height) = unsafe {
        let opened = factory.CreateDecoderFromFilename(
            PCWSTR(wide.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        );
        if let Ok(decoder) = &opened {
            println!("  WIC default={:?}", decoder.GetContainerFormat()?);
        }
        let decoder = select_sensor_decoder(&factory, path, opened)?;
        let clsid = decoder.GetDecoderInfo()?.GetCLSID()?;
        let container = decoder.GetContainerFormat()?;
        println!("  WIC container={container:?} clsid={clsid:?}");
        let frame = decoder.GetFrame(0)?;
        let format = frame.GetPixelFormat()?;
        let tag = frame
            .GetMetadataQueryReader()
            .ok()
            .and_then(|reader| image::gif::integer(&reader, "/ifd/{ushort=274}").ok());
        let (mut width, mut height) = (0, 0);
        frame.GetSize(&mut width, &mut height)?;
        (container, clsid, frame, format, tag, width, height)
    };
    let applied = orientation(&frame);
    println!("  WIC frame={width}x{height} format={format:?} tag={tag:?}");
    require_sensor_decoder(container, clsid)?;
    println!("  RAW applied={applied}");
    if applied >= 5 {
        std::mem::swap(&mut width, &mut height);
    }
    Ok((width, height))
}

fn describe(image: &DecodedImage) -> String {
    format!(
        "{}x{} crc32={:08x}",
        image.width,
        image.height,
        crc32fast::hash(&image.pixels)
    )
}

fn probe(path: &Path) -> Result<()> {
    crate::large::cache::ensure_local(path)?;
    let source = SourceIdentity::read(path)?;
    let (shared, _wake) = crate::app::tests::test_shared()?;
    shared.set_image_generation(1);
    let mut loader = ImageLoader::start(ImageBudget::default(), shared)?;
    let start = Instant::now();
    loader.request_identity(1, path.to_owned(), start, vec![], None);
    let mut preview = None;
    let result = loop {
        ensure!(
            start.elapsed() < Duration::from_secs(90),
            "等待相机文件解码超时"
        );
        match loader.try_receive() {
            Some(LoaderMessage::IdentityResolved {
                result,
                generation,
                path,
                requested_at,
                preloads,
            }) => {
                loader.request_decode(crate::app::ResolvedSelection {
                    generation,
                    path,
                    requested_at,
                    preloads,
                    identity: result.map_err(anyhow::Error::msg)?,
                });
            }
            Some(LoaderMessage::RawPreview { image, .. }) => {
                ensure!(
                    image.source.content == ImageContent::RawPreview
                        && source.same_revision(&image.source),
                    "预览来源不符"
                );
                println!("  PREVIEW {}", describe(&image));
                preview = Some(image);
            }
            Some(LoaderMessage::Current { result, .. }) => break result,
            Some(LoaderMessage::Large { .. }) => anyhow::bail!("超出普通显影预算，已转到大图路径"),
            _ => std::thread::sleep(Duration::from_millis(2)),
        }
    };
    loader.request_stop();
    loader.join()?;
    if preview.is_none() {
        println!("  PREVIEW none");
    }
    let sensor = sensor_frame(path);
    if let Err(error) = &sensor {
        println!("  WIC unavailable={error:#}");
    }
    let (image, hit) = result.map_err(anyhow::Error::msg)?;
    ensure!(!hit && image.source == source, "未取得当前文件的新解码结果");
    ensure!(
        image.pixels.len() == image.width as usize * image.height as usize * 4,
        "显影像素不完整"
    );
    println!("  CURRENT {}", describe(&image));
    let (width, height) = sensor?;
    ensure!(
        (image.width, image.height) == (width, height),
        "显影尺寸与方向不符"
    );
    if let Some(preview) = preview {
        ensure!(
            preview.pixels != image.pixels,
            "最终像素与内嵌预览完全相同，显影未证实"
        );
    }
    Ok(())
}

#[test]
#[ignore = "只读检查 PIXSTRIDE_CAMERA_SAMPLES 目录中的本地相机样本"]
fn probe_directory() -> Result<()> {
    let _com = ComMta::initialize()?;
    let dir = PathBuf::from(
        std::env::var_os("PIXSTRIDE_CAMERA_SAMPLES").context("请指定 PIXSTRIDE_CAMERA_SAMPLES")?,
    );
    ensure!(dir.is_absolute(), "相机样本目录须为绝对路径");
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && is_camera_path(&entry.path()) {
            paths.push(entry.path());
        }
    }
    paths.sort();
    ensure!(!paths.is_empty(), "目录中没有相机样本");
    let mut verified = 0;
    for path in &paths {
        println!("SAMPLE {}", path.file_name().unwrap().to_string_lossy());
        match probe(path) {
            Ok(()) => verified += 1,
            Err(error) => println!(
                "  UNVERIFIED {}",
                format!("{error:#}").replace(&*path.to_string_lossy(), "<sample>")
            ),
        }
    }
    println!("CAMERA files={} verified={verified}", paths.len());
    ensure!(
        verified == paths.len(),
        "部分相机文件未能核实显影，详见逐文件输出"
    );
    Ok(())
}
