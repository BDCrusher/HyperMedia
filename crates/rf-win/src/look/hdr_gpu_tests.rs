use super::*;
use windows::Win32::Graphics::{
    Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
    Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    },
};

fn verify_offscreen(driver: D3D_DRIVER_TYPE) -> anyhow::Result<()> {
    const WIDTH: u32 = 3;
    const HEIGHT: u32 = 2;
    let mut pixels = Vec::new();
    // Odd width exercises texture row stride. Use scene/reference exposures,
    // an out-of-sRGB primary, partial alpha, and a PQ-encoded highlight.
    pixels.extend_from_slice(&exr_sc_rgb([0., 1., 4.], ExrGamut::Rec709, 80.));
    pixels.extend_from_slice(&exr_sc_rgb([1., 0., 0.], ExrGamut::Rec2020, 80.));
    pixels.extend_from_slice(&sc_rgb([65535, 65535, 65535, 32768], 1, 16));
    pixels.extend_from_slice(&exr_sc_rgb([-0.5, 10., 2.], ExrGamut::DisplayP3, 80.));
    pixels.extend_from_slice(&sc_rgb([32768, 32768, 32768, 65535], 1, 18));
    pixels.extend_from_slice(&sc_rgb([65535, 65535, 65535, 0], 1, 16));
    assert_eq!(&pixels[..4], &[0, 0x3c00, 0x4400, 0x3c00]);
    assert!(pixels[5] & 0x8000 != 0, "wide-gamut color should survive below zero");
    assert_eq!(&pixels[20..], &[0, 0, 0, 0x3c00]);

    unsafe {
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(
            None, driver, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None,
            D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx),
        )?;
        let dev = dev.context("No offscreen D3D11 device")?;
        let ctx = ctx.context("No offscreen D3D11 context")?;
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: WIDTH, Height: HEIGHT, MipLevels: 1, ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT, ..Default::default()
        };
        let mut tex = None;
        dev.CreateTexture2D(&desc, None, Some(&mut tex))?;
        let tex = tex.context("No FP16 texture")?;
        assert!(upload_sc_rgb(&ctx, &tex, &pixels[..4], WIDTH, HEIGHT).is_err());
        upload_sc_rgb(&ctx, &tex, &pixels, WIDTH, HEIGHT)?;

        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        dev.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging = staging.context("No readback texture")?;
        ctx.CopyResource(&staging, &tex);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let mut actual = Vec::new();
        for y in 0..HEIGHT as usize {
            let row = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize).cast::<u16>();
            actual.extend_from_slice(std::slice::from_raw_parts(row, WIDTH as usize * 4));
        }
        ctx.Unmap(&staging, 0);
        assert_eq!(actual, pixels, "FP16 upload/readback must be bit-exact");
    }
    Ok(())
}

#[test]
fn warp_preserves_extended_fp16_pixels() -> anyhow::Result<()> {
    verify_offscreen(D3D_DRIVER_TYPE_WARP)
}

#[test]
#[ignore = "Requires an accessible physical D3D11 GPU, but not an HDR display"]
fn hardware_preserves_extended_fp16_pixels() -> anyhow::Result<()> {
    verify_offscreen(D3D_DRIVER_TYPE_HARDWARE)
}
