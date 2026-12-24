//! JPEG XL export of the composed playback canvases of animated WebP.
use super::*;
use image_webp::{LoopCount, WebPDecoder};

pub(super) fn export(
    file: File,
    len: u64,
    target: &Path,
    bin: &Path,
    large: bool,
    lossy_quality: Option<u8>,
    effort: Option<u8>,
) -> Result<bool> {
    // WebPDecoder is also used by WebpStream. Decode sequentially into the
    // original-size canvas, without thumbnail resizing, ICC conversion or
    // playback's minimum frame duration.
    let mut decoder = WebPDecoder::new(BufReader::with_capacity(64 * 1024, file))?;
    if !decoder.is_animated() || decoder.num_frames() < 2 {
        return Ok(false);
    }
    let (w, h) = decoder.dimensions();
    let plays = match decoder.loop_count() {
        LoopCount::Forever => 0,
        LoopCount::Times(count) => u32::from(count.get()),
    };
    let mut source = Source::basic(w, h, 8, false, plays)?;
    let count = usize::try_from(decoder.num_frames())?;
    ensure!(
        (2..=if large { 8192 } else { MAX_FRAMES }).contains(&count),
        "JPEG XL animation exceeds the frame-count limit for this conversion mode"
    );
    let work = u64::from(w) * u64::from(h) * count as u64;
    ensure!(
        large || work <= 1 << 30,
        "WebP exceeds the JPEG XL conversion work limit"
    );

    // Keep the WebP source profile and orientation rather than applying
    // either transform to the pixels. Exactly one orientation is signaled
    // by the JPEG XL codestream. EXIF/XMP bytes remain useful as side data.
    decoder.set_memory_limit((len as usize).min(4 << 20));
    source.icc = decoder.icc_profile()?.filter(|value| !value.is_empty());
    if let Some(exif) = decoder.exif_metadata()? {
        let raw = exif.strip_prefix(b"Exif\0\0").unwrap_or(&exif);
        if let Ok(data) = exif::Reader::new().read_raw(raw.to_vec()) {
            source.orientation = data
                .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                .and_then(|field| field.value.get_uint(0))
                .filter(|value| (1..=8).contains(value))
                .unwrap_or(1) as i32;
            let mut box_data = vec![0; 4];
            box_data.extend_from_slice(raw);
            source.boxes.push((*b"Exif", box_data));
        } else {
            bail!("Invalid WebP EXIF metadata cannot be preserved in JPEG XL");
        }
    }
    if let Some(xmp) = decoder.xmp_metadata()? {
        source.boxes.push((*b"xml ", xmp));
    }
    decoder.set_memory_limit(128 << 20);

    let alpha = decoder.has_alpha();
    let pixels = (w as usize) * (h as usize);
    let expected = pixels * if alpha { 4 } else { 3 };
    ensure!(
        decoder.output_buffer_size() == Some(expected),
        "Invalid animated WebP output dimensions"
    );
    let mut native = vec![0u8; expected];
    let mut opaque = Vec::new();
    if !alpha {
        opaque.try_reserve_exact(pixels * 4)?;
    }

    // WebP stores integral milliseconds; JXL's 1000 ticks/s timebase
    // preserves every positive duration exactly, including 1-19 ms.
    let timing = Timing {
        rate: (1000, 1),
        ticks: Vec::new(),
    };
    let api = Api::open(bin)?;
    let mut encoder = Encoder::new(&api)?;
    encoder.lossy_quality = lossy_quality;
    // Large animations trade compression density, not pixel fidelity, for speed.
    // Incremental draining keeps only one full canvas queued in libjxl.
    if work * 4 > MAX_FRAME_BYTES {
        encoder.effort = 1;
        encoder.budget = Duration::from_secs(300);
    }
    if large {
        encoder.budget = Duration::from_secs(3600);
    }
    encoder.configure_effort(effort, bin)?;
    let format = encoder.setup(&source, &timing)?;
    let (stage, mut dst) = Stage::new(target)?;
    let mut written = 0u64;
    let disk = target.parent();
    let cap = if large { u64::MAX } else { MAX_OUTPUT };
    for index in 0..count {
        encoder.live()?;
        let ticks = decoder.read_frame(&mut native)?;
        ensure!(
            ticks > 0,
            "A zero-duration WebP frame cannot stay visible at its exact duration in JPEG XL"
        );
        let rgba = if alpha {
            native.as_slice()
        } else {
            opaque.clear();
            for rgb in native.chunks_exact(3) {
                opaque.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            opaque.as_slice()
        };
        encoder.add(&format, rgba, ticks)?;
        encoder.drain_output(&mut dst, &mut written, index + 1 == count, cap, disk)?;
    }
    ensure!(written > 0, "No JPEG XL animation output");
    dst.sync_all()?;
    drop(dst);
    crate::fileops::rename_no_replace(&stage.0, target)
        .context("Could not save JPEG XL animation without overwriting")?;
    Ok(true)
}
