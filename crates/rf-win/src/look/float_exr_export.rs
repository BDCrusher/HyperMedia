//! Write a flattened scene-linear OpenEXR still or make an exact source copy.
use super::{MAX_INPUT, MAX_SOURCE_PIXELS, exr_gamut, exr_layout, jxl_float};
use anyhow::{Context, Result, bail, ensure};
use exr::{meta::attribute::Chromaticities, prelude::*};
use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_PIXELS: usize = MAX_SOURCE_PIXELS as usize;
const MAX_EXR_INPUT: u64 = 384 * 1024 * 1024;
const MAX_JXL_PIXELS: usize = 32_000_000;
const EXR_MAGIC: [u8; 4] = *b"\x76\x2f\x31\x01";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct StagingFile(Option<PathBuf>);
impl Drop for StagingFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn reserve_stage(path: &Path) -> Result<(StagingFile, File)> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_nanos());
    for _ in 0..64 {
        let serial = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            ".directlook-exr-{}-{epoch:x}-{serial:x}.tmp",
            std::process::id()
        );
        let candidate = dir.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(output) => return Ok((StagingFile(Some(candidate)), output)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).context("Could not stage OpenEXR output beside the destination");
            }
        }
    }
    bail!("Could not reserve an unused OpenEXR staging file")
}

fn save_new(target: &Path, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    let target = std::path::absolute(target).context("Invalid OpenEXR output path")?;
    if target.symlink_metadata().is_ok() {
        bail!("Output already exists; choose a different name");
    }
    let (mut stage, mut output) = reserve_stage(&target)?;
    write(&mut output)?;
    output
        .sync_all()
        .context("Could not flush OpenEXR output")?;
    drop(output);
    // Holding the lock-free create-new semantics at commit time protects
    // a file another viewer creates while this one encodes its output.
    crate::fileops::rename_no_replace(stage.0.as_deref().unwrap(), &target)
        .context("Could not publish the OpenEXR output without overwriting")?;
    stage.0 = None;
    Ok(())
}

fn open_source(path: &Path) -> Result<File> {
    // FILE_SHARE_READ: don't allow another writer or a rename while we verify
    // and read from the same source handle. Never request source write access.
    let file = OpenOptions::new().read(true).share_mode(1).open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "OpenEXR source is not a regular file"
    );
    Ok(file)
}

/// Check signature and attribute framing without requiring any sample decoder.
fn validate_container_header(input: &mut File, len: u64) -> Result<()> {
    const HEADER_BUDGET: u64 = 64 * 1024 * 1024;
    const REQUIRED: [&[u8]; 8] = [
        b"channels",
        b"compression",
        b"dataWindow",
        b"displayWindow",
        b"lineOrder",
        b"pixelAspectRatio",
        b"screenWindowWidth",
        b"screenWindowCenter",
    ];
    let mut r = BufReader::new(input);
    let mut prefix = [0; 8];
    r.read_exact(&mut prefix)
        .context("Could not read the original OpenEXR signature")?;
    ensure!(
        prefix[..4] == EXR_MAGIC,
        "Exact copy requires an original OpenEXR file"
    );
    let version = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
    ensure!(
        matches!(version & 255, 1 | 2),
        "Unrecognized OpenEXR container version"
    );
    let multipart = version & (1 << 12) != 0;
    let read_token = |r: &mut BufReader<&mut File>, buf: &mut Vec<u8>| -> Result<()> {
        buf.clear();
        r.take(256).read_until(0, buf)?;
        ensure!(
            buf.pop() == Some(0),
            "Invalid or truncated OpenEXR attribute token"
        );
        Ok(())
    };
    let mut name = Vec::new();
    let mut kind = Vec::new();
    let mut parts = 0;
    loop {
        read_token(&mut r, &mut name)?;
        if name.is_empty() {
            ensure!(multipart && parts > 0, "OpenEXR has no header");
            break;
        }
        parts += 1;
        ensure!(parts <= 1024, "OpenEXR copy exceeds the header part budget");
        let mut required = 0u16;
        let mut attribute_count = 0;
        loop {
            attribute_count += 1;
            ensure!(
                attribute_count <= 4096,
                "OpenEXR copy exceeds the part attribute budget"
            );
            read_token(&mut r, &mut kind)?;
            ensure!(!kind.is_empty(), "OpenEXR attribute has no type");
            let mut size = [0; 4];
            r.read_exact(&mut size)?;
            let size = u64::from(u32::from_le_bytes(size));
            let end = r
                .stream_position()?
                .checked_add(size)
                .filter(|&n| n <= len && n <= HEADER_BUDGET)
                .context("OpenEXR attribute extends beyond its file or header budget")?;
            if let Some(index) = REQUIRED.iter().position(|&tag| tag == name.as_slice()) {
                let framed = match index {
                    0 => kind == b"chlist" && size >= 19,
                    1 => kind == b"compression" && size == 1,
                    2 | 3 => kind == b"box2i" && size == 16,
                    4 => kind == b"lineOrder" && size == 1,
                    7 => kind == b"v2f" && size == 8,
                    _ => kind == b"float" && size == 4,
                };
                let bit = 1 << index;
                ensure!(
                    framed && required & bit == 0,
                    "Invalid required OpenEXR header attribute"
                );
                required |= bit;
            }
            r.seek(SeekFrom::Start(end))?;
            read_token(&mut r, &mut name)?;
            if name.is_empty() {
                break;
            }
        }
        ensure!(
            required == (1u16 << REQUIRED.len()) - 1,
            "Incomplete OpenEXR part header"
        );
        if !multipart {
            break;
        }
    }
    ensure!(
        r.stream_position()? < len,
        "No data follows the OpenEXR headers"
    );
    r.seek(SeekFrom::Start(0))?;
    Ok(())
}

pub(super) fn copy_original(source: &Path, target: &Path) -> Result<()> {
    let mut input = open_source(source)?;
    let len = input.metadata()?.len();
    validate_container_header(&mut input, len)?;
    save_new(target, |output| {
        let copied =
            io::copy(&mut input, output).context("Could not copy original OpenEXR bytes")?;
        ensure!(copied == len, "Original OpenEXR size changed during copy");
        Ok(())
    })
}

fn rec709() -> Chromaticities {
    Chromaticities {
        red: Vec2(0.640, 0.330),
        green: Vec2(0.300, 0.600),
        blue: Vec2(0.150, 0.060),
        white: Vec2(0.3127, 0.329),
    }
}

fn jxl_color([rx, ry, gx, gy, bx, by, wx, wy]: [f32; 8]) -> Chromaticities {
    Chromaticities {
        red: Vec2(rx, ry),
        green: Vec2(gx, gy),
        blue: Vec2(bx, by),
        white: Vec2(wx, wy),
    }
}

fn encode(
    output: &mut File,
    w: u32,
    h: u32,
    icc: Chromaticities,
    neutral: Option<Vec2<f32>>,
    white: f32,
    alpha: bool,
    pixel: impl Fn(u32, u32) -> [f32; 4] + Sync,
) -> Result<()> {
    ensure!(
        w > 0
            && h > 0
            && (w as usize)
                .checked_mul(h as usize)
                .is_some_and(|v| v <= MAX_JXL_PIXELS),
        "Float OpenEXR exceeds the export pixel budget"
    );
    exr_gamut(Some(icc), neutral)?;
    ensure!(
        white.is_finite() && white > 0. && white <= 10_000.,
        "Invalid OpenEXR reference white luminance"
    );

    let mut attr = LayerAttributes::default();
    attr.adopted_neutral = neutral;
    attr.white_luminance = Some(white);
    let size = (w as usize, h as usize);
    let invalid_samples = AtomicBool::new(false);
    // Float32 tuples choose FLOAT channel storage. Write losslessly to the
    // seekable staging file to avoid a second whole-image output allocation.
    let at = |p: Vec2<usize>| {
        let value = pixel(p.0 as u32, p.1 as u32);
        if value[..3].iter().all(|v| v.is_finite()) && (0. ..=1.).contains(&value[3]) {
            value
        } else {
            invalid_samples.store(true, Ordering::Relaxed);
            [0.; 4]
        }
    };
    if alpha {
        let layer = Layer::new(
            size,
            attr,
            Encoding::SMALL_LOSSLESS,
            SpecificChannels::rgba(|p| {
                let [r, g, b, a] = at(p);
                (r, g, b, a)
            }),
        );
        let mut image = Image::from_layer(layer);
        image.attributes.chromaticities = Some(icc);
        image.write().to_unbuffered(output)?;
    } else {
        let layer = Layer::new(
            size,
            attr,
            Encoding::SMALL_LOSSLESS,
            SpecificChannels::rgb(|p| {
                let [r, g, b, _] = at(p);
                (r, g, b)
            }),
        );
        let mut image = Image::from_layer(layer);
        image.attributes.chromaticities = Some(icc);
        image.write().to_unbuffered(output)?;
    }
    ensure!(
        !invalid_samples.load(Ordering::Relaxed),
        "OpenEXR contains non-finite RGB or invalid alpha"
    );
    Ok(())
}

/// Writes only the selected visible frame, without round-tripping through SDR.
pub(super) fn save_jxl_animation_frame(source: &Path, index: usize, target: &Path) -> Result<()> {
    ensure!(
        !target.symlink_metadata().is_ok(),
        "Output already exists; choose a different name"
    );
    let file = open_source(source)?;
    let len = file.metadata()?.len();
    ensure!(len <= MAX_INPUT, "Float JPEG XL exceeds the byte budget");
    let mut input = Vec::new();
    input
        .try_reserve_exact(len as usize)
        .context("Could not allocate input buffer for Float OpenEXR export")?;
    file.take(MAX_INPUT + 1).read_to_end(&mut input)?;
    ensure!(
        input.len() as u64 <= MAX_INPUT,
        "Float JPEG XL exceeds the byte budget"
    );
    let jxl = jxl_float::decode_animation_frame(&input, index)
        .context("Could not decode the selected native scene-linear JPEG XL frame")?;
    drop(input);
    save_float_jxl(&jxl, target)
}

/// Numeric, display-oriented auxiliary plane. No gamut, gamma, alpha,
/// min/max visualization or 8-bit preview conversion is applied.
pub(super) fn save_jxl_data_plane(source: &Path, plane: usize, frame: usize, target: &Path) -> Result<()> {
    let p = super::super::jxl_inspect::extra_samples(source, plane, frame)?;
    ensure!(p.samples.iter().all(|v| v.is_finite()), "JPEG XL plane contains non-finite samples");
    let mut attr = LayerAttributes::named("JXL data plane");
    use exr::meta::attribute::AttributeValue;
    for (key, value) in [
        ("directlookJxlFrame", frame as i32 + 1),
        ("directlookJxlPlane", plane as i32 + 1),
 
    ] {
        attr.other.insert(key.into(), AttributeValue::I32(value));
    }
    if let Some((bits, exp, shift)) = p.source_layout {
        for (key, value) in [
            ("directlookJxlSourceBits", bits), ("directlookJxlSourceExponentBits", exp),
            ("directlookJxlSourceSamplingShift", shift),
        ] {
            attr.other.insert(key.into(), AttributeValue::I32(value as i32));
        }
    }
    attr.other.insert("directlookJxlPlaneType".into(), AttributeValue::Text(p.kind_name.into()));
    save_new(target, |output| {
        let channels = SpecificChannels::build()
            .with_channel("Y")
            .with_pixel_fn(|Vec2(x, y)| (p.samples[y * p.width + x],));
        let layer = Layer::new((p.width, p.height), attr, Encoding::SMALL_LOSSLESS, channels);
        Image::from_layer(layer).write().to_unbuffered(output)?;
        Ok(())
    })
}

/// Export a single frame's named auxiliary channels in one Float32 EXR.
pub(super) fn save_all_jxl_data_planes(source: &Path, frame: usize, target: &Path) -> Result<()> {
    use exr::meta::attribute::{AttributeValue, Text};
    let planes = super::super::jxl_inspect::all_extra_samples(source, frame)?;
    let size = (planes[0].width, planes[0].height);
    let mut attr = LayerAttributes::named("JPEG XL data planes");
    attr.other.insert("directlookJxlFrame".into(), AttributeValue::I32(frame as i32 + 1));
    let mut channels = smallvec::SmallVec::new();
    for p in planes {
        ensure!(p.samples.iter().all(|v| v.is_finite()), "JPEG XL plane contains non-finite samples");
        let suffix: String = p.source_name.as_deref().unwrap_or(p.kind_name).chars()
            .take(32).map(|c| if c.is_ascii_alphanumeric() {c} else {'_'}).collect();
        let prefix = format!("P{:02}", p.index + 1);
        let name = format!("{prefix}_{suffix}");
        attr.other.insert(Text::from(format!("{prefix}_type").as_str()), AttributeValue::Text(p.kind_name.into()));
        if let Some((bits, exp, shift)) = p.source_layout {
            for (key, value) in [("bits", bits), ("exponent", exp), ("sampling_shift", shift)] {
                attr.other.insert(Text::from(format!("{prefix}_{key}").as_str()), AttributeValue::I32(value as i32));
            }
        }
        channels.push(AnyChannel::new(Text::from(name.as_str()), FlatSamples::F32(p.samples)));
    }
    save_new(target, |output| {
        let layer = Layer::new(size, attr, Encoding::SMALL_LOSSLESS, AnyChannels::sort(channels));
        Image::from_layer(layer).write().to_unbuffered(output)?;
        Ok(())
    })
}

fn save_float_jxl(jxl: &jxl_float::FloatJxl, target: &Path) -> Result<()> {
    save_new(target, |output| {
        encode(
            output,
            jxl.rgba.width(),
            jxl.rgba.height(),
            jxl_color(jxl.chromaticities),
            None,
            jxl_float::REFERENCE_WHITE,
            jxl.has_alpha,
            |x, y| jxl.rgba.get_pixel(x, y).0,
        )
    })
}

pub(super) struct SequenceExport {
    pub(super) path: PathBuf,
    pub(super) frames: usize,
}

/// Own exactly one empty sibling directory. Track only our own generated files
/// so a partial encode cannot delete an unrelated entry or leave a final folder.
struct SequenceStage {
    dir: PathBuf,
    files: Vec<PathBuf>,
    moved: bool,
}

impl Drop for SequenceStage {
    fn drop(&mut self) {
        if !self.moved {
            for path in &self.files { let _=std::fs::remove_file(path); }
            let _=std::fs::remove_dir(&self.dir);
        }
    }
}

impl SequenceStage {
    fn reserve(parent:&Path)->Result<Self>{
        let epoch=SystemTime::now().duration_since(UNIX_EPOCH).map_or(0,|t|t.as_nanos());
        for _ in 0..64 {
            let n=TEMP_SEQUENCE.fetch_add(1,Ordering::Relaxed);
            let dir=parent.join(format!(".directlook-float-sequence-{}-{epoch:x}-{n:x}",std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(())=>return Ok(Self{dir,files:Vec::new(),moved:false}),
                Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>(),
                Err(e)=>return Err(e).context("Could not create the Float32 export folder"),
            }
        }
        bail!("Could not reserve a Float32 export folder")
    }

    fn publish(mut self, source:&Path)->Result<PathBuf>{
        let parent=self.dir.parent().context("Invalid Float32 export directory")?;
        for attempt in 1..=200 {
            let mut name=source.file_stem().unwrap_or(source.as_os_str()).to_os_string();
            name.push(" - Float32 frames");
            if attempt>1{name.push(format!(" {attempt}"));}
            let target=parent.join(name);
            if target.symlink_metadata().is_ok(){continue;}
            match crate::fileops::rename_no_replace(&self.dir,&target) {
                Ok(())=>{self.moved=true;return Ok(target);},
                Err(e) if e.kind()==io::ErrorKind::AlreadyExists||target.symlink_metadata().is_ok()=>(),
                Err(e)=>return Err(e).context("Could not publish the Float32 frame folder"),
            }
        }
        bail!("No unused Float32 output folder name")
    }
}

pub(super) fn save_jxl_float_sequence(source:&Path)->Result<SequenceExport>{
    let source=std::path::absolute(source)?;
    let parent=source.parent().context("JPEG XL source has no parent folder")?;
    let file=open_source(&source)?;
    let len=file.metadata()?.len();
    ensure!(len<=MAX_INPUT,"Float JPEG XL exceeds the byte budget");
    let mut data=Vec::new();
    data.try_reserve_exact(len as usize).context("Could not allocate JPEG XL input")?;
    file.take(MAX_INPUT+1).read_to_end(&mut data)?;
    ensure!(data.len() as u64<=MAX_INPUT,"Float JPEG XL exceeds the byte budget");
    let mut stage=SequenceStage::reserve(parent)?;
    let mut entries=Vec::new();
    let profile=jxl_float::visit_sequence(&data,|frame,rgba|{
        let name=format!("frame-{:05}.exr",frame.index+1);
        let path=stage.dir.join(&name);
        save_float_jxl(rgba,&path)?;
        stage.files.push(path);
        entries.push(serde_json::json!({
            "file":name,
            "frame":frame.index+1,
            "duration_ticks":frame.ticks,
            "name":frame.name.chars().filter(|v|!v.is_control()).take(512).collect::<String>(),
        }));
        Ok(())
    }).context("Could not export this Float32 JPEG XL sequence")?;
    let frames=entries.len();
    let timing=serde_json::json!({
        "format":"DirectLook Float32 OpenEXR sequence",
        "tick_rate":{"numerator":profile.timing.tps_numerator,"denominator":profile.timing.tps_denominator},
        "loop_count":profile.timing.num_loops,
        "source_has_timecodes":profile.timing.have_timecodes,
        "source_bits_per_sample":profile.bit_depth,
        "source_exponent_bits":profile.exponent_bits,
        "source_orientation":profile.orientation,
        "frames":entries,
    });
    let json=stage.dir.join("timing.json");
    save_new(&json,|out|{serde_json::to_writer_pretty(out,&timing)?;Ok(())})?;
    stage.files.push(json);
    let path=stage.publish(&source)?;
    Ok(SequenceExport{path,frames})
}


pub(super) fn save(source: &Path, target: &Path) -> Result<()> {
    if target.symlink_metadata().is_ok() {
        bail!("Output already exists; choose a different name");
    }
    let mut file = open_source(source)?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    file.seek(SeekFrom::Start(0))?;
    let limit = if magic == EXR_MAGIC {
        MAX_EXR_INPUT
    } else {
        MAX_INPUT
    };
    let len = file.metadata()?.len();
    ensure!(len <= limit, "Float source exceeds the byte budget");
    let mut input = Vec::new();
    input
        .try_reserve_exact(len as usize)
        .context("Could not allocate input buffer for Float OpenEXR export")?;
    file.take(limit + 1).read_to_end(&mut input)?;
    ensure!(
        input.len() as u64 <= limit,
        "Float source exceeds the byte budget"
    );

    if magic == EXR_MAGIC {
        let (rgb, profile, alpha) = exr_layout::decode(&input, true, MAX_PIXELS)?;
        drop(input);
        let icc = profile.chromaticities.unwrap_or_else(rec709);
        // Float OpenEXR stores associated color. Keep emissive RGB at zero alpha.
        save_new(target, |output| {
            encode(
                output,
                rgb.width(),
                rgb.height(),
                icc,
                profile.adopted_neutral,
                profile.white_luminance.unwrap_or(80.),
                alpha.is_some(),
                |x, y| {
                    let [r, g, b] = rgb.get_pixel(x, y).0;
                    [
                        r,
                        g,
                        b,
                        alpha.as_ref().map_or(1., |a| a.get_pixel(x, y).0[0]),
                    ]
                },
            )
        })
    } else {
        let jxl = jxl_float::decode(&input)
            .context("Float EXR export needs a supported scene-linear JPEG XL or OpenEXR source")?;
        drop(input);
        save_float_jxl(&jxl, target)
    }
}
