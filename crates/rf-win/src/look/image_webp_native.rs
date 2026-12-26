//! Guarded native lossy WebP still decoding, with existing Rust metadata/resize path retained.
use image::RgbaImage;
use std::sync::OnceLock;

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("HYPERMEDIA_TEST_LIBWEBP").as_deref() != Some(std::ffi::OsStr::new("0"))
            && supported_cpu()
    })
}

fn supported_cpu() -> bool {
    #[cfg(all(windows, target_arch = "x86_64"))]
    { std::is_x86_feature_detected!("avx2") }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    { false }
}

// Only accept one ordinary VP8 still; lossless and all animated layouts stay on
// their original paths. Bounds are checked before examining chunk payloads.
pub(super) fn lossy_still(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" { return false; }
    let Some(end) = (u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize).checked_add(8) else { return false; };
    if end != bytes.len() { return false; }
    let mut pos = 12usize;
    let mut vp8 = false;
    while pos < end {
        let Some(h) = bytes.get(pos..pos.saturating_add(8)) else { return false; };
        let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
        let Some(next) = pos.checked_add(8).and_then(|x| x.checked_add(len)).and_then(|x| x.checked_add(len & 1)) else { return false; };
        if next > end { return false; }
        match &h[..4] {
            b"VP8 " if !vp8 && len > 0 => vp8 = true,
            b"VP8 " | b"VP8L" | b"ANIM" | b"ANMF" => return false,
            b"VP8X" if len != 10 || bytes[pos+8] & 2 != 0 => return false,
            _ => {}
        }
        pos = next;
    }
    vp8
}
/// Read only chunk headers first. Never allocate/read the lossless or animated
/// payload just to discover that it must use the existing streaming decoder.
pub(super) fn read_lossy_still(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::{Read,Seek,SeekFrom};
    if !enabled() { return None; }
    let mut f=std::fs::File::open(path).ok()?;
    let end=f.metadata().ok()?.len();
    if end<12 || end>64*1024*1024 {return None}
    let mut h=[0u8;12];f.read_exact(&mut h).ok()?;
    if &h[..4]!=b"RIFF" || &h[8..]!=b"WEBP" || 8+u64::from(u32::from_le_bytes(h[4..8].try_into().ok()?))!=end{return None}
    let mut pos=12u64;let mut vp8=false;
    // Bound pathological header traversal. Ordinary stills have very few chunks.
    for _ in 0..64 {
        if pos==end {break}
        if pos.checked_add(8)?>end{return None}
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut ch=[0u8;8];f.read_exact(&mut ch).ok()?;
        let len=u64::from(u32::from_le_bytes(ch[4..].try_into().ok()?));
        let next=pos.checked_add(8)?.checked_add(len)?.checked_add(len&1)?;
        if next>end{return None}
        match &ch[..4] {
            b"VP8 " if !vp8 && len>0 => vp8=true,
            b"VP8 " | b"VP8L" | b"ANIM" | b"ANMF" => return None,
            b"VP8X" => { if len!=10{return None} let mut flag=[0u8;1];f.read_exact(&mut flag).ok()?;if flag[0]&2!=0{return None} },
            _=>{}
        }
        pos=next;
    }
    if !vp8 || pos!=end{return None}
    f.rewind().ok()?;
    let mut bytes=Vec::with_capacity(end as usize);
    f.take(end+1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64==end && lossy_still(&bytes)).then_some(bytes)
}
pub(super) fn decode(bytes: &[u8], dimensions: (u32,u32)) -> Option<RgbaImage> {
    if !enabled() || !lossy_still(bytes) { return None; }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let (w,h) = dimensions;
        let count = u64::from(w).checked_mul(u64::from(h))?;
        if w == 0 || h == 0 || count > 16_777_216 || bytes.len() > 64 * 1024 * 1024 { return None; }
        let (mut actual_w,mut actual_h) = (0i32,0i32);
        // Read the size with the native decoder as well before handing over our buffer.
        unsafe {
            if WebPGetInfo(bytes.as_ptr(),bytes.len(),&mut actual_w,&mut actual_h)==0 || (actual_w,actual_h)!=(w as i32,h as i32) { return None; }
        }
        let len = usize::try_from(count.checked_mul(4)?).ok()?;
        let mut rgba = vec![0u8;len];
        // The C decoder writes directly into the Rust-owned buffer; no extra full-size raster copy.
        let threaded=count>=2_000_000 && std::env::var_os("HYPERMEDIA_TEST_WEBP_THREADS").as_deref()==Some(std::ffi::OsStr::new("1"));
        let ret = unsafe { if threaded && hm_webp_threaded(bytes.as_ptr(),bytes.len(),rgba.as_mut_ptr(),rgba.len(),(w*4) as i32)!=0 {
            rgba.as_mut_ptr()
        } else { WebPDecodeRGBAInto(bytes.as_ptr(),bytes.len(),rgba.as_mut_ptr(),rgba.len(),(w*4) as i32) } };
        if ret != rgba.as_mut_ptr() { return None; }
        if std::env::var_os("HYPERMEDIA_TEST_CODEC_TRACE").is_some(){eprintln!("codec-route: libwebp-lossy");}
        RgbaImage::from_raw(w,h,rgba)
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    { let _ = dimensions; None }
}

#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "C" {
    fn hm_webp_threaded(data:*const u8,size:usize,out:*mut u8,len:usize,stride:i32)->i32;
    fn WebPGetInfo(data:*const u8,data_size:usize,width:*mut i32,height:*mut i32)->i32;
    fn WebPDecodeRGBAInto(data:*const u8,data_size:usize,out:*mut u8,out_size:usize,stride:i32)->*mut u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    fn riff(tag:&[u8;4],payload:&[u8])->Vec<u8>{
        let mut data=b"RIFF0000WEBP".to_vec();
        data.extend_from_slice(tag);data.extend_from_slice(&(payload.len() as u32).to_le_bytes());data.extend_from_slice(payload);
        if payload.len()&1!=0{data.push(0);}
        let len=(data.len()-8)as u32;data[4..8].copy_from_slice(&len.to_le_bytes());data
    }
    #[test]fn only_lossy_still(){assert!(lossy_still(&riff(b"VP8 ",b"x")));assert!(!lossy_still(&riff(b"VP8L",b"x")));assert!(!lossy_still(&riff(b"ANIM",b"x")));assert!(!lossy_still(&riff(b"VP8 ",b"")));let mut b=riff(b"VP8 ",b"x");b.pop();assert!(!lossy_still(&b));}
}

