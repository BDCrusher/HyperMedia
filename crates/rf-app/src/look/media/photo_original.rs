use super::*;
use image::ImageEncoder as _;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

const MAX_FILE: u64 = 128 * 1024 * 1024;
const MAX_PIXELS: u64 = 32_000_000;

pub(super) struct OriginalEdit {
    pub(super) path: PathBuf,
    pub(super) length: u64,
    pub(super) modified: std::time::SystemTime,
    pub(super) orientation: Orientation,
    pub(super) crop: Option<((f32, f32), (f32, f32))>,
}

fn local_file(path: &Path) -> anyhow::Result<(std::fs::File, std::fs::Metadata)> {
    anyhow::ensure!(matches!(path.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))),
        "Only local images can be altered in place");
    let entry = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(entry.is_file() && !entry.file_type().is_symlink(), "Original is not a regular file");
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    anyhow::ensure!(meta.len() <= MAX_FILE && !meta.permissions().readonly(), "Original is too large or read-only");
    Ok((file, meta))
}

fn same_version(meta: &std::fs::Metadata, edit: &OriginalEdit) -> anyhow::Result<()> {
    anyhow::ensure!(meta.len() == edit.length && meta.modified()? == edit.modified,
        "The original changed on disk; reload it before saving");
    Ok(())
}

fn read_original(edit: &OriginalEdit) -> anyhow::Result<Vec<u8>> {
    let (file, meta) = local_file(&edit.path)?;
    same_version(&meta,edit)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 == edit.length, "Original changed while reading");
    Ok(bytes)
}

struct PngMetadata {
    kept: Vec<u8>,
    has_exif: bool,
    density: Option<[u8; 9]>,
}

// Restrict in-place editing to still, standard 8-bit RGB/RGBA PNG. Keep raw
// color metadata with the raw raster samples. Refuse unsupported layouts.
fn png_metadata(bytes: &[u8], optimize: bool, geometry_changes: bool) -> anyhow::Result<PngMetadata> {
    anyhow::ensure!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "File is not a PNG");
    let mut cursor = 8usize;
    let mut kept = Vec::new();
    let mut has_exif = false;
    let mut has_xmp = false;
    let mut density = None;
    let mut raster_started = false;
    let mut ended = false;
    while cursor + 12 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[cursor..cursor+4].try_into()?) as usize;
        let end = cursor.checked_add(12).and_then(|i| i.checked_add(size)).filter(|i| *i <= bytes.len())
            .ok_or_else(|| anyhow::anyhow!("Invalid PNG container"))?;
        let name = &bytes[cursor+4..cursor+8];
        match name {
            b"IHDR" => {}
            b"IDAT" => raster_started = true,
            b"IEND" => { ended = end == bytes.len(); break; }
            b"iCCP" | b"gAMA" | b"cHRM" | b"sRGB" | b"sBIT" | b"tEXt" | b"zTXt" | b"iTXt" => {
                let data = &bytes[cursor+8..end-4];
                has_xmp |= matches!(name, b"tEXt" | b"zTXt" | b"iTXt")
                    && data.starts_with(b"XML:com.adobe.xmp\0");
                anyhow::ensure!(kept.len()+end-cursor <= 8*1024*1024, "Image metadata is too large");
                kept.extend_from_slice(&bytes[cursor..end]);
            }
            b"eXIf" if !has_exif && !raster_started && size <= 2*1024*1024 => {
                has_exif = true;
                if optimize { kept.extend_from_slice(&bytes[cursor..end]); }
            }
            b"pHYs" if size == 9 && !raster_started && density.is_none() => {
                let data: [u8; 9] = bytes[cursor+8..end-4].try_into()?;
                anyhow::ensure!(data[8] <= 1, "Invalid PNG pixel-density unit");
                density = Some(data);
            }
            _ => anyhow::bail!("This PNG has layout, animation or HDR metadata that cannot safely be saved in place; save a copy instead"),
        }
        cursor=end;
    }
    anyhow::ensure!(ended,"Truncated PNG or extra data");
    anyhow::ensure!(!has_xmp || optimize || !(geometry_changes || has_exif),
        "This PNG contains XMP layout metadata; save a copy instead");
    Ok(PngMetadata { kept, has_exif, density })
}

fn append_png_chunk(output: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    // The only rebuilt metadata payload is the nine-byte physical-pixel chunk.
    let crc = name.iter().chain(data).fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _|
            (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1)))
    });
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    output.extend_from_slice(name);
    output.extend_from_slice(data);
    output.extend_from_slice(&(!crc).to_be_bytes());
}

pub(super) fn supports_original(path: &Path) -> bool {
    matches!(extension(path).as_str(), "png" | "jpg" | "jpeg" | "webp" | "jxl")
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

fn validate_jpeg_metadata(input: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(input.starts_with(b"\xff\xd8"), "Invalid JPEG signature");
    let mut i=2;
    let mut exif=false;
    while i<input.len() {
        anyhow::ensure!(input[i]==0xff,"Invalid JPEG marker");
        while input.get(i)==Some(&0xff) { i+=1; }
        let marker=*input.get(i).ok_or_else(||anyhow::anyhow!("Truncated JPEG marker"))?;
        i+=1;
        if marker==0xda { return Ok(()); }
        let len=u16::from_be_bytes(input.get(i..i+2).ok_or_else(||anyhow::anyhow!("Truncated JPEG segment"))?.try_into()?) as usize;
        anyhow::ensure!(len>=2 && i+len<=input.len(),"Invalid JPEG segment");
        let segment=&input[i+2..i+len];
        match marker {
            0xe0 if segment.starts_with(b"JFIF\0") && segment.len()==14
                && segment[12..14]==[0,0] && segment[7]==0 && segment[8..12]==[0,1,0,1] => (),
            0xe1 if segment.starts_with(b"Exif\0\0") && !exif => {exif=true;}
            0xe2 if segment.starts_with(b"ICC_PROFILE\0") => (),
            0xe0..=0xef | 0xfe => anyhow::bail!("This JPEG contains metadata or an embedded preview that cannot safely be rewritten; save a copy instead"),
            _ => (),
        }
        i+=len;
    }
    anyhow::bail!("No JPEG scan found")
}

fn validate_webp_metadata(input: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(input.get(..4)==Some(b"RIFF") && input.get(8..12)==Some(b"WEBP"),"Invalid WebP signature");
    let mut i=12;
    while i+8<=input.len() {
        let len=u32::from_le_bytes(input[i+4..i+8].try_into()?) as usize;
        let next=i.checked_add(8).and_then(|n|n.checked_add(len)).and_then(|n|n.checked_add(len&1))
            .filter(|&n|n<=input.len()).ok_or_else(||anyhow::anyhow!("Invalid WebP chunk"))?;
        anyhow::ensure!(matches!(&input[i..i+4],b"VP8 "|b"VP8L"|b"VP8X"|b"ALPH"|b"ICCP"|b"EXIF"),
            "This WebP contains animation or extra metadata; save a copy instead");
        i=next;
    }
    anyhow::ensure!(i==input.len(),"Truncated WebP");
    Ok(())
}

fn transform(bytes: &[u8], dimensions: (u32,u32), stride: usize, orientation: Orientation, crop: Option<Pair>) -> anyhow::Result<(Vec<u8>,u32,u32)> {
    let (w,h)=(dimensions.0 as usize,dimensions.1 as usize);
    let (dw,dh)=orientation.dimensions(w,h);
    let [left,top,right,bottom]=crop_pixels(crop,dw,dh).ok_or_else(||anyhow::anyhow!("Select a non-empty rectangle"))?;
    let (ow,oh)=(right-left,bottom-top);
    anyhow::ensure!(bytes.len()==w*h*stride,"Unexpected pixel layout");
    let mut output=Vec::with_capacity(ow*oh*stride);
    for y in top..bottom {
        for x in left..right {
            let (sx,sy)=orientation.source(x,y,w,h);
            let i=(sy*w+sx)*stride;
            output.extend_from_slice(&bytes[i..i+stride]);
        }
    }
    Ok((output,ow as u32,oh as u32))
}

// Keep the camera metadata, normalize the saved orientation/dimensions, and
// unlink the stale embedded thumbnail. Unrecognized layouts fail before writing.
fn updated_exif(mut bytes: Vec<u8>, width: u32, height: u32) -> anyhow::Result<Vec<u8>> {
    let prefix=if bytes.starts_with(b"Exif\0\0"){6}else{0};
    let buf=&mut bytes[prefix..];
    let little=match buf.get(..4) {
        Some(b"II*\0")=>true,Some(b"MM\0*")=>false,_=>anyhow::bail!("Unsupported EXIF container"),
    };
    let get16=|buf:&[u8],at:usize|->Option<u16>{let x=buf.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little{u16::from_le_bytes(x)}else{u16::from_be_bytes(x)})};
    let get32=|buf:&[u8],at:usize|->Option<u32>{let x=buf.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little{u32::from_le_bytes(x)}else{u32::from_be_bytes(x)})};
    let patch=|buf:&mut [u8],at:usize,value:u32|->Option<()> {
        if get32(buf,at+4)?!=1{return None;}
        match get16(buf,at+2)? {
            3=>{let v=u16::try_from(value).ok()?;let b=if little{v.to_le_bytes()}else{v.to_be_bytes()};buf.get_mut(at+8..at+10)?.copy_from_slice(&b);}
            4=>{let b=if little{value.to_le_bytes()}else{value.to_be_bytes()};buf.get_mut(at+8..at+12)?.copy_from_slice(&b);}
            _=>return None,
        };Some(())
    };
    let process=|buf:&mut[u8], off:usize, primary:bool|->Option<Option<usize>> {
        if off<8{return None;}
        let count=get16(buf,off)? as usize;
        if count>1024{return None;}
        let end=off.checked_add(2+12*count)?;
        buf.get(end..end.checked_add(4)?)?;
        let mut extra=None;
        for idx in 0..count {
            let at=off+2+idx*12;
            match get16(buf,at)? {
                0x0112 if primary=>patch(buf,at,1)?,
                0x0100 if primary=>patch(buf,at,width)?,
                0x0101 if primary=>patch(buf,at,height)?,
                0xa002 if !primary=>patch(buf,at,width)?,
                0xa003 if !primary=>patch(buf,at,height)?,
                0x8769 if primary=>extra=Some(get32(buf,at+8)? as usize),
                // Old strip/thumbnail pointers stored directly in the primary IFD
                // describe a different raster; do not preserve those in this path.
                0x0111|0x0201|0x0202 if primary=>return None,
                _=>(),
            }
        }
        if primary {buf.get_mut(end..end+4)?.fill(0);}
        Some(extra)
    };
    let primary=get32(buf,4).ok_or_else(||anyhow::anyhow!("Invalid EXIF index"))? as usize;
    let exif=process(buf,primary,true).ok_or_else(||anyhow::anyhow!("Unsupported EXIF metadata layout; save a copy instead"))?;
    if let Some(off)=exif {anyhow::ensure!(off!=primary && process(buf,off,false).is_some(),"Unsupported EXIF dimensions");}
    Ok(bytes.split_off(prefix))
}

type EditPixels=(Vec<u8>,u32,u32,image::ColorType,Option<Vec<u8>>,Option<Vec<u8>>,bool);
fn pixels<D: image::ImageDecoder>(mut decoder: D, edit: &OriginalEdit, preserve_exif:bool) -> anyhow::Result<EditPixels> {
    let (w,h)=decoder.dimensions();
    anyhow::ensure!(u64::from(w)*u64::from(h)<=MAX_PIXELS,"Image exceeds the in-place edit size limit");
    let color=decoder.color_type();
    let stride=match color {image::ColorType::Rgb8=>3,image::ColorType::Rgba8=>4,
        image::ColorType::L8=>1,_=>anyhow::bail!("Save a copy for this pixel format")};
    let icc=decoder.icc_profile()?;
    let exif=if preserve_exif {decoder.exif_metadata()?}else{None};
    let native=if exif.is_some(){decoder.orientation()?}else{image::metadata::Orientation::NoTransforms};
    anyhow::ensure!(icc.as_ref().is_none_or(|v|v.len()<=8*1024*1024)
        && exif.as_ref().is_none_or(|v|v.len()<=2*1024*1024),"Image metadata is too large");
    let mut source=vec![0;decoder.total_bytes() as usize];
    decoder.read_image(&mut source)?;
    use image::metadata::Orientation as Native;
    let swaps_axes = matches!(native, Native::Rotate90 | Native::Rotate270 | Native::Rotate90FlipH | Native::Rotate270FlipH)
        ^ (edit.orientation.quarter % 2 == 1);
    let (source,dimensions)=if native!=Native::NoTransforms {
        use image::{DynamicImage as I,ImageBuffer};
        let mut original=match color {
            image::ColorType::Rgb8=>I::ImageRgb8(ImageBuffer::from_raw(w,h,source).ok_or_else(||anyhow::anyhow!("Invalid RGB"))?),
            image::ColorType::Rgba8=>I::ImageRgba8(ImageBuffer::from_raw(w,h,source).ok_or_else(||anyhow::anyhow!("Invalid RGBA"))?),
            image::ColorType::L8=>I::ImageLuma8(ImageBuffer::from_raw(w,h,source).ok_or_else(||anyhow::anyhow!("Invalid grayscale"))?),
            _=>unreachable!(),
        };
        original.apply_orientation(native);
        let size=(original.width(),original.height());
        (original.into_bytes(),size)
    }else{(source,(w,h))};
    let (buf,w,h)=transform(&source,dimensions,stride,edit.orientation,edit.crop)?;
    let exif=exif.map(|bytes|updated_exif(bytes,w,h)).transpose()?;
    Ok((buf,w,h,color,icc,exif,swaps_axes))
}

fn encoded_edit(input: &[u8], edit: &OriginalEdit, optimize: bool) -> anyhow::Result<Vec<u8>> {
    use image::codecs::png::{PngDecoder,PngEncoder,CompressionType,FilterType};
    let cursor=std::io::Cursor::new(input);
    let mut out=Vec::new();
    match extension(&edit.path).as_str() {
        "png" => {
            let geometry_changes = !optimize && (edit.orientation != Orientation::default() || edit.crop.is_some());
            let mut metadata=png_metadata(input,optimize,geometry_changes)?;
            let (buf,w,h,color,_,exif,swaps_axes)=pixels(PngDecoder::new(cursor)?,edit,!optimize)?;
            anyhow::ensure!(optimize || !metadata.has_exif || exif.is_some(),"This PNG EXIF could not be safely read");
            anyhow::ensure!(matches!(color,image::ColorType::Rgb8|image::ColorType::Rgba8),"Save a PNG copy for this pixel format");
            let mut encoder=if optimize { PngEncoder::new_with_quality(&mut out,CompressionType::Best,FilterType::Adaptive) }
                else { PngEncoder::new(&mut out) };
            if let Some(exif) = exif { encoder.set_exif_metadata(exif)?; }
            encoder.write_image(&buf,w,h,color.into())?;
            anyhow::ensure!(out.get(12..16)==Some(b"IHDR"),"Invalid encoder output");
            if let Some(mut density) = metadata.density {
                if swaps_axes {
                    for i in 0..4 { density.swap(i, i+4); }
                }
                append_png_chunk(&mut metadata.kept,b"pHYs",&density);
            }
            out.splice(33..33,metadata.kept);
        }
        "jpg" | "jpeg" if !optimize => {
            validate_jpeg_metadata(input)?;
            let (buf,w,h,color,icc,exif,_)=pixels(image::codecs::jpeg::JpegDecoder::new(cursor)?,edit,true)?;
            anyhow::ensure!(matches!(color,image::ColorType::Rgb8|image::ColorType::L8),"Save a copy for this JPEG pixel format");
            let mut encoder=image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out,95);
            if let Some(icc)=icc {encoder.set_icc_profile(icc)?;}
            if let Some(exif)=exif {encoder.set_exif_metadata(exif)?;}
            encoder.write_image(&buf,w,h,color.into())?;
        }
        "webp" if !optimize => {
            validate_webp_metadata(input)?;
            let decoder=image::codecs::webp::WebPDecoder::new(cursor)?;
            anyhow::ensure!(!decoder.has_animation(),"Save a copy for animated WebP");
            let (buf,w,h,color,icc,exif,_)=pixels(decoder,edit,true)?;
            let mut encoder=image::codecs::webp::WebPEncoder::new_lossless(&mut out);
            if let Some(icc)=icc {encoder.set_icc_profile(icc)?;}
            if let Some(exif)=exif {encoder.set_exif_metadata(exif)?;}
            encoder.write_image(&buf,w,h,color.into())?;
        }
        _ => anyhow::bail!("This format cannot safely be saved in place"),
    }
    Ok(out)
}

pub(super) fn save(edit: OriginalEdit) -> anyhow::Result<PathBuf> {
    save_transaction(edit,false)?.ok_or_else(||anyhow::anyhow!("No changes were saved"))
}


/// Only replace after the exact JPEG XL edit succeeds and we can prove the old
/// source still matches. Windows retains the original file verbatim as backup.
pub(super) fn save_jxl(edit:OriginalEdit)->anyhow::Result<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR,Win32::Storage::FileSystem::{ReplaceFileW,REPLACEFILE_IGNORE_MERGE_ERRORS}};
    use rf_win::look::{jxl_animation_export::{JxlAnimationTransform,save_jxl_orientation_edit},jxl_uint_tiff};
    anyhow::ensure!(extension(&edit.path)=="jxl" && edit.path.is_absolute(),"Choose a local JPEG XL file");
    let before=Sha256::digest(read_original(&edit)?);
    let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let mut base=edit.path.file_name().unwrap_or_default().to_os_string();
    base.push(format!(".directlook-{stamp}-{}",std::process::id()));
    let mut staged_name=base.clone();staged_name.push(".staging.jxl");
    base.push(".bak");
    let staged=edit.path.with_file_name(staged_name);
    let backup=edit.path.with_file_name(base);
    let transform=JxlAnimationTransform{crop:None,clockwise_turns:edit.orientation.quarter,
        flip_horizontal:edit.orientation.horizontal,flip_vertical:edit.orientation.vertical};
    if let Some(((x0,y0),(x1,y1)))=edit.crop {
        jxl_uint_tiff::save_jxl(&edit.path,&staged,Some(([x0,y0,x1,y1],transform)))?;
    } else {
        save_jxl_orientation_edit(&edit.path,&staged,transform)?;
    }
    let replace=(|| -> anyhow::Result<()>{
        anyhow::ensure!(Sha256::digest(read_original(&edit)?)==before,"The original changed on disk; reload it before saving");
        anyhow::ensure!(backup.symlink_metadata().is_err(),"Backup destination is already occupied");
        let wide=|s:&Path|s.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (path,tmp,bak)=(wide(&edit.path),wide(&staged),wide(&backup));
        unsafe {ReplaceFileW(PCWSTR(path.as_ptr()),PCWSTR(tmp.as_ptr()),PCWSTR(bak.as_ptr()),
            REPLACEFILE_IGNORE_MERGE_ERRORS,None,None)}?;
        Ok(())
    })();
    if replace.is_err() {
        let _=std::fs::remove_file(&staged);
        if edit.path.symlink_metadata().is_err() && backup.is_file() {
            let restore=|| -> anyhow::Result<()>{
                let mut input=std::fs::File::open(&backup)?;
                let mut out=std::fs::OpenOptions::new().write(true).create_new(true).open(&edit.path)?;
                std::io::copy(&mut input,&mut out)?;out.sync_all()?;Ok(())
            };
            restore().map_err(|e|anyhow::anyhow!("Replace failed. Original bytes remain in {}: {e}",backup.display()))?;
        }
    }
    replace?;
    Ok(backup)
}

pub(super) fn optimize_png(edit: OriginalEdit) -> anyhow::Result<Option<PathBuf>> {
    save_transaction(edit,true)
}

fn save_transaction(edit: OriginalEdit, optimize: bool) -> anyhow::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR,Win32::Storage::FileSystem::{ReplaceFileW, REPLACEFILE_IGNORE_MERGE_ERRORS}};
    let old=read_original(&edit)?;
    let digest=Sha256::digest(&old);
    let data=encoded_edit(&old,&edit,optimize)?;
    if optimize && data.len()>=old.len() {return Ok(None);}
    let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let mut name=edit.path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".directlook-{stamp}-{}",std::process::id()));
    let mut tmp_name=name.clone();
    tmp_name.push(".tmp");
    name.push(".bak");
    let tmp=edit.path.with_file_name(tmp_name);
    let backup=edit.path.with_file_name(name);
    let mut out=std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let result=(|| -> anyhow::Result<()> {
        out.write_all(&data)?;
        out.sync_all()?;
        drop(out);
        anyhow::ensure!(Sha256::digest(read_original(&edit)?)==digest,"The original changed on disk; reload it before saving");
        anyhow::ensure!(!backup.exists(),"Backup destination is already occupied");
        let wide=|s:&Path| s.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (original,staged,saved)=(wide(&edit.path),wide(&tmp),wide(&backup));
        unsafe { ReplaceFileW(PCWSTR(original.as_ptr()),PCWSTR(staged.as_ptr()),PCWSTR(saved.as_ptr()),
            REPLACEFILE_IGNORE_MERGE_ERRORS,None,None) }?;
        Ok(())
    })();
    if result.is_err() {
        let _=std::fs::remove_file(&tmp);
        if !edit.path.exists() && backup.exists() { let _=std::fs::copy(&backup,&edit.path); }
    }
    result?;
    Ok(Some(backup))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageDecoder as _, metadata::Orientation as Native};

    fn exif(orientation: u16) -> Vec<u8> {
        let mut bytes = b"II*\0\x08\0\0\0".to_vec();
        bytes.extend(4u16.to_le_bytes());
        for (tag, value) in [(0x0100u16, 2u16), (0x0101, 3), (0x0112, orientation), (0x8827, 320)] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(3u16.to_le_bytes()); // TIFF SHORT, one inline value.
            bytes.extend(1u32.to_le_bytes());
            bytes.extend(value.to_le_bytes());
            bytes.extend([0,0]);
        }
        bytes.extend([0;4]);
        bytes
    }

    const RGB: [u8; 18] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18];

    fn png(tags: Option<Vec<u8>>, extra: Option<(&[u8; 4], &[u8])>) -> Vec<u8> {
        let mut bytes=Vec::new();
        let mut encoder=image::codecs::png::PngEncoder::new(&mut bytes);
        if let Some(tags)=tags {encoder.set_exif_metadata(tags).unwrap();}
        encoder.write_image(&RGB,2,3,image::ExtendedColorType::Rgb8).unwrap();
        let mut kept=Vec::new();
        append_png_chunk(&mut kept,b"pHYs",&[0,0,0x0b,0xb8,0,0,0x17,0x70,1]);
        if let Some((kind,data))=extra {append_png_chunk(&mut kept,kind,data);}
        bytes.splice(33..33,kept);
        bytes
    }

    fn edit(quarter:u8)->OriginalEdit {
        OriginalEdit{path:PathBuf::from("fixture.png"),length:0,modified:std::time::UNIX_EPOCH,
            orientation:Orientation{quarter,..Default::default()},crop:None}
    }

    #[test]
    fn png_exif_rotation_preserves_camera_tags_and_density_axes() {
        let input=png(Some(exif(6)),None);
        let output=encoded_edit(&input,&edit(0),false).unwrap();
        let mut dec=image::codecs::png::PngDecoder::new(std::io::Cursor::new(&output)).unwrap();
        assert_eq!(dec.dimensions(),(3,2));
        assert_eq!(dec.orientation().unwrap(), Native::NoTransforms);
        let tags=dec.exif_metadata().unwrap().unwrap();
        assert_eq!(u16::from_le_bytes(tags[18..20].try_into().unwrap()),3);
        assert_eq!(u16::from_le_bytes(tags[30..32].try_into().unwrap()),2);
        assert_eq!(u16::from_le_bytes(tags[54..56].try_into().unwrap()),320);
        assert_eq!(png_metadata(&output,false,false).unwrap().density,Some([0,0,0x17,0x70,0,0,0x0b,0xb8,1]));
        let mut pixels=[0;18];dec.read_image(&mut pixels).unwrap();
        assert_eq!(pixels,[13,14,15,7,8,9,1,2,3,16,17,18,10,11,12,4,5,6]);
    }

    #[test]
    fn lossless_png_optimization_keeps_original_raster_and_orientation() {
        let original_tags=exif(6);
        let input=png(Some(original_tags.clone()),None);
        let output=encoded_edit(&input,&edit(0),true).unwrap();
        let mut dec=image::codecs::png::PngDecoder::new(std::io::Cursor::new(&output)).unwrap();
        assert_eq!(dec.dimensions(),(2,3));
        assert_eq!(dec.exif_metadata().unwrap(),Some(original_tags));
        assert_eq!(dec.orientation().unwrap(),Native::Rotate90);
        assert_eq!(png_metadata(&output,true,false).unwrap().density,png_metadata(&input,true,false).unwrap().density);
        let mut pixels=[0;18];dec.read_image(&mut pixels).unwrap();
        assert_eq!(pixels,RGB);
    }

    #[test]
    fn two_quarter_turns_do_not_swap_png_pixel_density() {
        let input=png(Some(exif(6)),None);
        let output=encoded_edit(&input,&edit(1),false).unwrap();
        let dec=image::codecs::png::PngDecoder::new(std::io::Cursor::new(&output)).unwrap();
        assert_eq!(dec.dimensions(),(2,3));
        assert_eq!(png_metadata(&output,false,false).unwrap().density,png_metadata(&input,false,false).unwrap().density);
    }

    #[test]
    fn png_refuses_hdr_or_stale_xmp_and_invalid_exif() {
        let hdr=png(None,Some((b"cICP",&[9,16,0,1])));
        assert!(encoded_edit(&hdr,&edit(1),false).is_err());
        let xmp=png(Some(exif(1)),Some((b"iTXt",b"XML:com.adobe.xmp\0\0\0\0\0<packet/>")));
        assert!(encoded_edit(&xmp,&edit(1),false).is_err());
        let invalid=png(Some(b"II*\0\xff\xff\xff\xff".to_vec()),None);
        assert!(encoded_edit(&invalid,&edit(1),false).is_err());
    }
}
