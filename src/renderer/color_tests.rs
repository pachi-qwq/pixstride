//! 不建窗口或交换链，直接读取正式 PSMain 绘制的一行颜色。
use super::*;
use crate::image::{ComMta, gif_tests::Directory, orientation_tests::decode};
use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*};

fn ramp(codes: Option<[u8; 4]>, samples: &[[u16; 4]]) -> Result<DecodedImage> {
    let dir = Directory::new()?;
    let path = dir.0.join("ramp.png");
    let mut enc = png::Encoder::new(std::fs::File::create(&path)?, samples.len() as u32, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Sixteen);
    let mut writer = enc.write_header()?;
    if let Some(codes) = codes {
        writer.write_chunk(png::chunk::cICP, &codes)?;
    }
    writer.write_image_data(
        &samples
            .iter()
            .flatten()
            .flat_map(|v| v.to_be_bytes())
            .collect::<Vec<_>>(),
    )?;
    writer.finish()?;
    decode(&path)
}

fn readback(image: &DecodedImage, format: DXGI_FORMAT) -> Result<Vec<u8>> {
    let (device, _, ctx, driver) = create_device()?;
    let srv = upload_static_texture(&device, image)?;
    let sampler = create_point_sampler(&device)?;
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: image.width,
        Height: 1,
        ArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let mut target = None;
    let mut rtv = None;
    let mut vs = None;
    let mut ps = None;
    let mut cb = None;
    let constants = QuadConstants {
        destination: [-1., 1., 1., -1.],
        tile_uv: [0., 0., 1., 1.],
        swap_uv: color_flags(
            false,
            image.format,
            format == DXGI_FORMAT_R16G16B16A16_FLOAT,
        ),
    };
    let buffer = D3D11_BUFFER_DESC {
        ByteWidth: std::mem::size_of::<QuadConstants>() as u32,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        ..Default::default()
    };
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: (&raw const constants).cast(),
        ..Default::default()
    };
    // SAFETY: 这些 COM 对象只由本测试线程持有。常量覆盖整个缓冲，着色器字节码来自本次构建。
    let target = unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut target))?;
        let target = target.unwrap();
        device.CreateRenderTargetView(&target, None, Some(&mut rtv))?;
        device.CreateVertexShader(VERTEX_SHADER, None, Some(&mut vs))?;
        device.CreatePixelShader(PIXEL_SHADER, None, Some(&mut ps))?;
        device.CreateBuffer(&buffer, Some(&data), Some(&mut cb))?;
        target
    };
    // SAFETY: 当前线程独占 ctx，绑定的资源都来自同一设备，切片在同步调用结束前有效。
    unsafe {
        ctx.OMSetRenderTargets(Some(&[rtv]), None);
        ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
            Width: image.width as f32,
            Height: 1.,
            MaxDepth: 1.,
            ..Default::default()
        }]));
        ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.VSSetShader(vs.as_ref(), None);
        ctx.PSSetShader(ps.as_ref(), None);
        ctx.VSSetConstantBuffers(0, Some(std::slice::from_ref(&cb)));
        ctx.PSSetConstantBuffers(0, Some(&[cb]));
        ctx.PSSetShaderResources(0, Some(&[Some(srv)]));
        ctx.PSSetSamplers(0, Some(&[Some(sampler)]));
        ctx.Draw(6, 0);
        ctx.ClearState();
    }
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    let mut staging = None;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: 两张纹理格式和尺寸一致，Map 成功后只复制 RowPitch 内的首行，随后解除映射。
    let bytes = unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging = staging.unwrap();
        ctx.CopyResource(&staging, &target);
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let len = image.width as usize
            * if format == DXGI_FORMAT_R8G8B8A8_UNORM {
                4
            } else {
                8
            };
        assert!(len <= mapped.RowPitch as usize);
        let row = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), len).to_vec();
        ctx.Unmap(&staging, 0);
        row
    };
    println!("{} {format:?} {bytes:02x?}", driver_type_name(driver));
    Ok(bytes)
}

#[test]
fn png16_gpu_distinguishes_adjacent_codes() -> Result<()> {
    let _com = ComMta::initialize()?;
    let image = ramp(None, &[[32768, 2, 0, 65535], [32769, 3, 0, 65535]])?;
    assert_eq!(
        readback(&image, DXGI_FORMAT_R16G16B16A16_UNORM)?,
        [0, 128, 2, 0, 0, 0, 255, 255, 1, 128, 3, 0, 0, 0, 255, 255]
    );
    Ok(())
}

#[test]
fn pq_gpu_preserves_hdr_white_and_maps_to_sdr() -> Result<()> {
    let _com = ComMta::initialize()?;
    // ST 2084 的 0、100、1000、10000 nit 中性灰及 BT.2020 红色。
    let gray = |x| [x, x, x, 65535];
    let image = ramp(
        Some([9, 16, 0, 1]),
        &[
            gray(0),
            gray(33297),
            gray(49271),
            gray(65535),
            [33297, 0, 0, 65535],
        ],
    )?;
    assert_eq!(image.format, PixelFormat::Rgba16Pq2020);
    let hdr = readback(&image, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
    let half = |i: usize| u16::from_le_bytes([hdr[i * 2], hdr[i * 2 + 1]]);
    // FP16 位模式分别表示 0、1.25、12.5、125。留出 PQ 量化和 GPU pow 的舍入差。
    for (i, code) in [0, 0x3d00, 0x4a40, 0x57d0].into_iter().enumerate() {
        for c in 0..3 {
            assert!(half(i * 4 + c).abs_diff(code) <= 4, "{hdr:02x?}");
        }
        assert_eq!(half(i * 4 + 3), 0x3c00);
    }
    assert!(half(16) > 0x4000 && half(17) > 0x8000 && half(18) > 0x8000);
    let sdr = readback(&image, DXGI_FORMAT_R8G8B8A8_UNORM)?;
    for (p, code) in sdr.chunks_exact(4).zip([0, 188, 245, 254]) {
        assert!(p[..3].iter().all(|v| v.abs_diff(code) <= 1), "{sdr:?}");
        assert_eq!(p[3], 255);
    }
    assert_eq!(&sdr[16..], &[255, 0, 0, 255]);
    Ok(())
}

#[test]
fn hlg_is_not_misread_as_srgb_or_pq() -> Result<()> {
    let _com = ComMta::initialize()?;
    assert!(ramp(Some([9, 18, 0, 1]), &[[32768; 4]]).is_err());
    Ok(())
}
