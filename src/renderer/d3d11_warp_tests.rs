//! WARP 回退底线的验收用例（不建窗口、不建 SwapChain、不抢焦点）。
//!
//! 产品说法是「硬件 D3D11 起不来时回退 WARP 软件渲染」，也就是远程桌面、-headless CI、
//! 驱动损坏或虚拟机里没有真实 GPU 的机器仍然能看图。此前支撑这句话的全是
//! `#[ignore]` 的 Release GPU 探针（需要 HWND 与 SwapChain），普通 `cargo test`
//! 里**没有任何一条**证明 WARP 这条路可用。这条用例只问到回退真正需要的三件事：
//! 能建出设备、特性等级够我们用的 shader、能建出产品实际用到的两类纹理。

use super::*;
use windows::Win32::Graphics::{
    Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_DEFAULT,
        D3D11_USAGE_STAGING,
    },
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
};

/// 产品上传像素时用的那一格纹理形状：BGRA8 + SHADER_RESOURCE（见 `upload_one`）。
const TILE_EDGE: u32 = 256;
const ATLAS_EDGE: u32 = 2048;

#[test]
fn warp_device_is_reachable_without_a_hardware_adapter() -> Result<()> {
    // 这条断言在完全没有真 GPU 的机器上也必须成立，否则回退那句话是空的。
    let (device, level, context) = create_device_with_driver(D3D_DRIVER_TYPE_WARP)
        .expect("WARP 设备建不出来：软件渲染回退不成立");
    assert!(
        level.0 >= D3D_FEATURE_LEVEL_11_0.0,
        "WARP 交出的特性等级低于 11_0：{:?}",
        level.0
    );
    // shader 侧要求 11_0/11_1（build.rs 编到 vs_4_1/ps_4_1），回退后这条线不能塌。
    assert!(
        level.0 <= D3D_FEATURE_LEVEL_11_1.0,
        "WARP 报告了预期之外的特性等级：{:?}",
        level.0
    );
    drop(context);
    drop(device);
    Ok(())
}

#[test]
fn warp_supports_the_two_texture_shapes_the_renderer_asks_for() -> Result<()> {
    // 1) 像素上传那一格：DEFAULT + BGRA8 + SHADER_RESOURCE，还要能建 SRV；
    // 2) 回读那一格：STAGING + CPU_ACCESS_READ，还要能 Map。
    // 这两格是 GPU 探针与正常渲染共同依赖的形状，WARP 撑不住就等于回退后不能出图。
    let (device, _level, context) = create_device_with_driver(D3D_DRIVER_TYPE_WARP)?;

    let pixels = vec![0x40u8; (ATLAS_EDGE as usize) * (ATLAS_EDGE as usize) * 4];
    let upload_desc = D3D11_TEXTURE2D_DESC {
        Width: ATLAS_EDGE,
        Height: ATLAS_EDGE,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let row_pitch = ATLAS_EDGE * 4;
    let mut upload = None;
    // SAFETY: `pixels` 在本调用期间存活且至少有 ATLAS_EDGE*ATLAS_EDGE*4 字节，与
    // SysMemPitch 一致；upload_desc 是栈上值类型；upload 是本次调用独占的输出槽。
    unsafe {
        device.CreateTexture2D(
            &upload_desc,
            Some(&D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: row_pitch,
                SysMemSlicePitch: 0,
            }),
            Some(&mut upload),
        )
    }?;
    let upload = upload.expect("WARP 建不出上传纹理");
    let mut view = None;
    // SAFETY: `upload` 是本测试刚建出的有效纹理 COM 引用；view 是本次调用独占的输出槽；
    // 传 None 表示由 D3D 按纹理自身的形状建默认 SRV。
    unsafe { device.CreateShaderResourceView(&upload, None, Some(&mut view)) }?;
    view.expect("WARP 建不出 SRV");

    let readback_desc = D3D11_TEXTURE2D_DESC {
        Width: TILE_EDGE,
        Height: TILE_EDGE,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut readback = None;
    // SAFETY: readback_desc 是栈上值类型；initial data 传 None 表示不写入；
    // readback 是本次调用独占的输出槽。
    unsafe { device.CreateTexture2D(&readback_desc, None, Some(&mut readback)) }?;
    let readback = readback.expect("WARP 建不出回读纹理");
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: context 与 readback 同属本线程刚建出的 WARP 设备；subresource 0 存在；
    // mapped 在本栈帧内可写，且 Unmap 前不跨线程逃逸。
    unsafe { context.Map(&readback, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }?;
    assert!(!mapped.pData.is_null(), "WARP 回读 Map 给了空指针");
    assert!(
        mapped.RowPitch >= TILE_EDGE * 4,
        "回读行距小于纹理行宽：{}",
        mapped.RowPitch
    );
    // SAFETY: 与上面那次 Map 成对——同一 context、同一纹理、同一 subresource 0，
    // 且此刻没有人再持有 mapped.pData。
    unsafe { context.Unmap(&readback, 0) };
    Ok(())
}

#[test]
fn driver_type_names_are_the_ones_the_diagnostics_panel_prints() -> Result<()> {
    // 诊断面板与冷启动日志直接把这个名字交给用户；写反了会把软件渲染报成硬件。
    assert_eq!(driver_type_name(D3D_DRIVER_TYPE_WARP), "WARP");
    assert_eq!(driver_type_name(D3D_DRIVER_TYPE_HARDWARE), "hardware");
    Ok(())
}
