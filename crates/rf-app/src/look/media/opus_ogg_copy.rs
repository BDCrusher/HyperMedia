//! Extract mono/stereo Opus from a finite Matroska segment without decoding.
use anyhow::{Context, Result, ensure};
use filmcraft_matroska::{Codec, TrackKind};
use opus_pure::{OggOpusWriter, OpusHead, OpusTags, packet::samples_48k};
use std::{
    fs::OpenOptions,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    time::{Duration, Instant},
};

use super::webm_export::{Element, element, read_metadata, source, start, uint, vint};
const CLOCK: u64 = 48_000;
const MAX_SAMPLES: u64 = CLOCK * 2 * 60 * 60;
const CLUSTER: u32 = 0x1f43b675;
const BLOCK: u32 = 0xa1;
const SIMPLE: u32 = 0xa3;
const GROUP: u32 = 0xa0;
const PADDING: u32 = 0x75a2;

const MAX_PACKET: u64 = 32_768;

// RFC 9559 §10.3. Read only inside the Block, and bound both header work and allocation.
fn lace_sizes(r: &mut impl Read, bytes: u64, mode: u8) -> Result<([usize; 256], usize)> {
    let mut sizes = [0usize; 256];
    let mut data = r.take(bytes);
    let mut byte = [0];
    let count = if mode == 0 {
        1
    } else {
        data.read_exact(&mut byte)?;
        ensure!(
            byte[0] > 0,
            "A Matroska lace must have at least two packets"
        );
        usize::from(byte[0]) + 1
    };
    if mode == 4 {
        ensure!(
            data.limit() % count as u64 == 0,
            "Invalid fixed-size Matroska lace"
        );
        let size = data.limit() / count as u64;
        ensure!(
            (1..=MAX_PACKET).contains(&size),
            "Unsupported Opus packet size"
        );
        sizes[..count].fill(size as usize);
    } else {
        let mut total = 0;
        let mut prev = 0;
        for (i, slot) in sizes[..count - 1].iter_mut().enumerate() {
            let size = if mode == 2 {
                let mut size = 0;
                loop {
                    data.read_exact(&mut byte)?;
                    size += u64::from(byte[0]);
                    ensure!(size <= MAX_PACKET, "Unsupported Opus packet size");
                    if byte[0] != 255 {
                        break size;
                    }
                }
            } else {
                let (raw, width, _) = vint(&mut data, false)?;
                if i == 0 {
                    raw
                } else {
                    let bias = (1i64 << (7 * width - 1)) - 1;
                    u64::try_from(prev as i64 + raw as i64 - bias)
                        .context("Negative Matroska lace size")?
                }
            };
            ensure!(
                (1..=MAX_PACKET).contains(&size),
                "Unsupported Opus packet size"
            );
            *slot = size as usize;
            prev = size;
            total += size;
        }
        let last = data
            .limit()
            .checked_sub(total)
            .context("Lace sizes exceed block length")?;
        ensure!(
            (1..=MAX_PACKET).contains(&last),
            "Unsupported Opus packet size"
        );
        sizes[count - 1] = last as usize;
    }
    Ok((sizes, count))
}

fn rounded_ns(samples: u64) -> u64 {
    (samples * 1_000_000_000 + CLOCK / 2) / CLOCK
}

struct Scan {
    count: u32,
    deadline: Instant,
}
impl Scan {
    fn read(&mut self, r: &mut (impl Read + Seek), at: u64, end: u64) -> Result<Element> {
        ensure!(
            self.count < 8_000_000,
            "Matroska block scan exceeded its limit"
        );
        if self.count % 1024 == 0 {
            ensure!(Instant::now() < self.deadline, "Opus copy timed out");
        }
        self.count += 1;
        let e = element(r, at, end)?;
        ensure!(
            !e.unknown,
            "Opus copy requires finite Matroska clusters and blocks"
        );
        Ok(e)
    }
}

struct Packet {
    bytes: Vec<u8>,
    trim: u32,
    samples: u32,
}
struct CopyState<W: Write> {
    out: OggOpusWriter<W>,
    pending: Option<Packet>,
    track: u64,
    scale: u64,
    first_ns: Option<i128>,
    coded_samples: u64,
}
impl<W: Write> CopyState<W> {
    fn block(
        &mut self,
        r: &mut (impl Read + Seek),
        b: Element,
        time: u64,
        padding: i64,
    ) -> Result<()> {
        r.seek(SeekFrom::Start(b.body))?;
        let (track, _, unknown) = vint(r, false)?;
        ensure!(
            track != 0 && !unknown && r.stream_position()? + 3 <= b.end,
            "Malformed Matroska block"
        );
        if track != self.track {
            return Ok(());
        }
        let mut h = [0; 3];
        r.read_exact(&mut h)?;
        let time = (i128::from(time) + i128::from(i16::from_be_bytes([h[0], h[1]])))
            * i128::from(self.scale);
        let zero = *self.first_ns.get_or_insert(time);
        // Matroska timestamps round to the timebase. Never silently close real gaps.
        let want = i128::from(rounded_ns(self.coded_samples));
        ensure!(
            (time - zero - want).abs() <= i128::from(self.scale),
            "The Opus timeline has discontinuities"
        );
        let bytes = b.end - r.stream_position()?;
        let (sizes, count) = lace_sizes(r, bytes, h[2] & 6)?;
        for (i, &size) in sizes[..count].iter().enumerate() {
            let mut bytes = vec![0; size];
            r.read_exact(&mut bytes)?;
            self.packet(bytes, if i + 1 == count { padding } else { 0 })?;
        }
        Ok(())
    }

    fn packet(&mut self, bytes: Vec<u8>, padding: i64) -> Result<()> {
        let samples = samples_48k(&bytes)? as u32;
        self.coded_samples
            .checked_add(u64::from(samples))
            .filter(|&n| n <= MAX_SAMPLES)
            .context("Opus copy exceeds two hours of audio")?;
        self.coded_samples += u64::from(samples);
        ensure!(
            (0..=120_000_000).contains(&padding),
            "Unsupported Opus packet trimming"
        );
        let trim = (padding as u64 * CLOCK + 500_000_000) / 1_000_000_000;
        ensure!(
            rounded_ns(trim).abs_diff(padding as u64) <= 1 && trim < u64::from(samples),
            "Opus trim is not an exact final sample count"
        );
        if let Some(prev) = self.pending.take() {
            ensure!(
                prev.trim == 0,
                "Only final-packet Opus trimming can be copied"
            );
            self.out.write_packet(&prev.bytes)?;
        }
        self.pending = Some(Packet {
            bytes,
            trim: trim as u32,
            samples,
        });
        Ok(())
    }
}

fn group(
    r: &mut (impl Read + Seek),
    e: Element,
    scan: &mut Scan,
) -> Result<(Option<Element>, i64)> {
    let mut at = e.body;
    let mut block = None;
    let mut pad = None;
    while at < e.end {
        let v = scan.read(r, at, e.end)?;
        at = v.end;
        if v.id == BLOCK {
            ensure!(block.replace(v).is_none(), "Duplicate Matroska block");
        } else if v.id == PADDING {
            let sz = (v.end - v.body) as usize;
            ensure!(
                (1..=8).contains(&sz) && pad.is_none(),
                "Invalid Matroska discard padding"
            );
            let mut bytes = [0; 8];
            r.seek(SeekFrom::Start(v.body))?;
            r.read_exact(&mut bytes[8 - sz..])?;
            if bytes[8 - sz] & 0x80 != 0 {
                bytes[..8 - sz].fill(0xff);
            }
            pad = Some(i64::from_be_bytes(bytes));
        }
    }
    Ok((block, pad.unwrap_or_default()))
}

fn head(bytes: &[u8]) -> Result<OpusHead> {
    ensure!(
        bytes.len() == 19 && bytes.starts_with(b"OpusHead") && bytes[8] == 1 && bytes[18] == 0,
        "Opus copy supports the standard mono/stereo mapping"
    );
    let mut h = OpusHead::new(bytes[9], u32::from_le_bytes(bytes[12..16].try_into()?))?;
    h.pre_skip = u16::from_le_bytes(bytes[10..12].try_into()?);
    h.output_gain_q8 = i16::from_le_bytes(bytes[16..18].try_into()?);
    Ok(h)
}

pub(super) fn export(input: &Path, output: &Path) -> Result<()> {
    let mut f = source(input)?;
    let n = f.metadata()?.len();
    let (segment, _) = start(&mut f, n)?;
    let data = read_metadata(&mut f)?;
    let mut audio = data
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio && t.enabled);
    let track = audio.next().context("No Opus audio track")?;
    ensure!(
        audio.next().is_none() && track.encodings.is_empty(),
        "Opus copy needs one unprotected audio track"
    );
    let Codec::Opus { head: bytes } = &track.codec else {
        anyhow::bail!("The audio track is not Opus")
    };
    let h = head(bytes)?;
    let skip = u64::from(h.pre_skip);
    ensure!(
        rounded_ns(skip).abs_diff(track.codec_delay_ns) <= 1,
        "Opus pre-skip and container delay disagree"
    );
    let scale = data.info.timestamp_scale;
    ensure!(
        (1..=1_000_000).contains(&scale),
        "Unsupported Matroska timestamp scale for precise Opus copy"
    );
    let mut r = BufReader::with_capacity(64 * 1024, f);
    let sink = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?,
    );
    let mut st = CopyState {
        out: OggOpusWriter::with_tags(sink, h, OpusTags::new())?,
        pending: None,
        track: track.number,
        scale,
        first_ns: None,
        coded_samples: 0,
    };
    let mut scan = Scan {
        count: 0,
        deadline: Instant::now() + Duration::from_secs(120),
    };
    let mut at = segment.body;
    while at < segment.end {
        let c = scan.read(&mut r, at, segment.end)?;
        at = c.end;
        if c.id != CLUSTER {
            continue;
        }
        let mut pos = c.body;
        let mut time = None;
        while pos < c.end {
            let e = scan.read(&mut r, pos, c.end)?;
            pos = e.end;
            match e.id {
                0xe7 => {
                    ensure!(time.is_none(), "Duplicate Matroska cluster timestamp");
                    time = Some(uint(&mut r, e)?);
                }
                SIMPLE => st.block(&mut r, e, time.context("Matroska cluster time missing")?, 0)?,
                GROUP => {
                    if let (Some(b), p) = group(&mut r, e, &mut scan)? {
                        st.block(&mut r, b, time.context("Matroska cluster time missing")?, p)?;
                    }
                }
                _ => {}
            }
        }
    }
    let p = st.pending.take().context("No Opus packets")?;
    ensure!(
        st.coded_samples - u64::from(p.trim) > skip,
        "Empty trimmed Opus track"
    );
    st.out
        .write_packet_with_duration(&p.bytes, p.samples - p.trim)?;
    st.out.finish()?.flush()?;
    Ok(())
}
