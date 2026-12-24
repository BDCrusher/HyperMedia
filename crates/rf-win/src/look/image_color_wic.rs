//! Optional Windows Imaging Component conversion from an embedded ICC profile.
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppBGRA, IWICBitmapFrameDecode, IWICBitmapSource, IWICImagingFactory,
    WICColorContextProfile,
};

pub(super) fn copy_icc_to_srgb(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    source: &IWICBitmapSource,
    stride: u32,
    buffer: &mut [u8],
) -> windows::core::Result<bool> {
    // Transform the codec's actual pixel format, not an already converted BGRA image.
    unsafe {
        let mut count = 0;
        frame.GetColorContexts(&mut [], &mut count)?;
        if !(1..=8).contains(&count) {
            return Ok(false);
        }
        let mut contexts = (0..count)
            .map(|_| factory.CreateColorContext().map(Some))
            .collect::<windows::core::Result<Vec<_>>>()?;
        frame.GetColorContexts(&mut contexts, &mut count)?;
        let dest = factory.CreateColorContext()?;
        dest.InitializeFromExifColorSpace(1)?; // sRGB
        for profile in contexts.iter().take(count as usize).flatten() {
            if profile.GetType().ok() != Some(WICColorContextProfile) {
                continue;
            }
            let transform = factory.CreateColorTransformer()?;
            if transform
                .Initialize(source, profile, &dest, &GUID_WICPixelFormat32bppBGRA)
                .is_ok()
                && transform
                    .CopyPixels(std::ptr::null(), stride, buffer)
                    .is_ok()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::core::{Interface, PCWSTR};

    #[test]
    fn wic_uses_the_embedded_rgb_profile() {
        let profile = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let path =
            std::env::temp_dir().join(format!("rf-wic-p3-fixture-{}.png", std::process::id()));
        let mut info = png::Info::with_size(1, 1);
        info.color_type = png::ColorType::Rgb;
        info.icc_profile = Some(Cow::Owned(profile));
        let mut out = png::Encoder::with_info(std::fs::File::create(&path).unwrap(), info)
            .unwrap()
            .write_header()
            .unwrap();
        out.write_image_data(&[153, 128, 98]).unwrap();
        out.finish().unwrap();
        let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let result = || -> windows::core::Result<_> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let factory: IWICImagingFactory =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
                let decoder = factory.CreateDecoderFromFilename(
                    PCWSTR(file.as_ptr()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )?;
                let frame = decoder.GetFrame(0)?;
                let source = frame.cast()?;
                let mut pixels = [0; 4];
                let applied = copy_icc_to_srgb(&factory, &frame, &source, 4, &mut pixels)?;
                Ok((applied, pixels))
            }
        }();
        let _ = std::fs::remove_file(path);
        let (applied, rgba) = result.unwrap();
        assert!(applied, "WIC did not accept the embedded ICC profile");
        assert_ne!(&rgba[..3], &[98, 128, 153]);
        assert_eq!(rgba[3], 255);
    }
}
