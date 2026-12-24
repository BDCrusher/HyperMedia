//! Preserve AAC packets and their ISO BMFF timeline when extracting an audio track.
use anyhow::{Context, Result, ensure};
use filmcraft_isobmff::{
    Brand, ByteSource, CodecConfig, Mp4Writer, TrackConfig, TrackKind, WriteSample,
    WriterOptions,
};
use std::{cell::Cell, fs::{File, OpenOptions}, io::{BufWriter, Write}, path::Path};

const MAX_MEDIA: u64 = 8 << 30;
const MAX_MOVIE_BOX: u64 = 32 << 20;
const MAX_SAMPLES: u32 = 1_500_000;
const MAX_BOXES: usize = 8192;
const MAX_PACKET: u32 = 1 << 20;

struct Budget<'a> {
    file: &'a File,
    len: u64,
    left: Cell<usize>,
}
impl ByteSource for Budget<'_> {
    fn len(&self) -> u64 { self.len }
    fn read_at(&self, at: u64, bytes: &mut [u8]) -> std::io::Result<()> {
        let left = self.left.get().checked_sub(bytes.len().max(32))
            .ok_or_else(|| std::io::Error::other("MP4 metadata budget exhausted"))?;
        self.left.set(left);
        ByteSource::read_at(self.file, at, bytes)
    }
}

#[derive(Clone, Copy)]
struct Atom { kind: [u8; 4], body: u64, end: u64 }
fn u32_at(source: &impl ByteSource, offset: u64) -> Result<u32> {
    let mut b = [0; 4];
    source.read_at(offset, &mut b)?;
    Ok(u32::from_be_bytes(b))
}
fn boxes(source: &impl ByteSource, mut at: u64, end: u64, seen: &mut usize) -> Result<Vec<Atom>> {
    let mut out = Vec::new();
    while at < end {
        ensure!(*seen < MAX_BOXES && end - at >= 8, "Invalid or oversized MP4 box table");
        *seen += 1;
        let mut head = [0; 8];
        source.read_at(at, &mut head)?;
        let mut body = at + 8;
        let size = match u32::from_be_bytes(head[..4].try_into()?) {
            0 => end - at,
            1 => {
                ensure!(end - body >= 8, "Truncated extended MP4 box");
                let mut ext = [0; 8];
                source.read_at(body, &mut ext)?;
                body += 8;
                u64::from_be_bytes(ext)
            }
            n => u64::from(n),
        };
        let stop = at.checked_add(size).context("MP4 box length overflow")?;
        ensure!(stop >= body && stop <= end, "MP4 box exceeds its parent");
        out.push(Atom { kind: head[4..].try_into()?, body, end: stop });
        at = stop;
    }
    Ok(out)
}
fn preflight(source: &impl ByteSource) -> Result<Vec<Atom>> {
    let mut seen = 0;
    let top = boxes(source, 0, source.len(), &mut seen)?;
    ensure!(!top.iter().any(|x| &x.kind == b"moof"), "AAC stream copy supports non-fragmented files only");
    let mut movies = top.iter().filter(|x| &x.kind == b"moov");
    let movie = movies.next().context("MP4 movie header missing")?;
    ensure!(movies.next().is_none() && movie.end - movie.body <= MAX_MOVIE_BOX, "Invalid or oversized MP4 movie header");
    let children = boxes(source, movie.body, movie.end, &mut seen)?;
    ensure!(!children.iter().any(|x| &x.kind == b"mvex"), "AAC stream copy supports non-fragmented files only");
    let mut total = 0u32;
    // Bound the demuxer's sample allocations for every track, including tracks
    // being dropped. Malformed or unusual box layouts fail closed.
    for track in children.iter().filter(|x| &x.kind == b"trak") {
        for media in boxes(source, track.body, track.end, &mut seen)?.into_iter().filter(|x| &x.kind == b"mdia") {
            for minf in boxes(source, media.body, media.end, &mut seen)?.into_iter().filter(|x| &x.kind == b"minf") {
                for table in boxes(source, minf.body, minf.end, &mut seen)?.into_iter().filter(|x| &x.kind == b"stbl") {
                    let entries = boxes(source, table.body, table.end, &mut seen)?;
                    let mut sizes = entries.iter().filter(|x| matches!(&x.kind, b"stsz" | b"stz2"));
                    let size = sizes.next().context("MP4 sample size table missing")?;
                    ensure!(sizes.next().is_none() && size.end - size.body >= 12, "Invalid MP4 sample size table");
                    let count = u32_at(source, size.body + 8)?;
                    total = total.checked_add(count).context("MP4 sample count overflow")?;
                    ensure!(total <= MAX_SAMPLES, "MP4 sample table exceeds the stream-copy limit");
                    for e in entries.iter().filter(|e| matches!(&e.kind, b"stts" | b"ctts")) {
                        ensure!(e.end - e.body >= 8, "Truncated MP4 timing table");
                        let count = u32_at(source, e.body + 4)?;
                        ensure!(u64::from(count) <= (e.end - e.body - 8) / 8, "Truncated MP4 timing entries");
                        let mut samples = 0u32;
                        for row in 0..count {
                            let run = u32_at(source, e.body + 8 + u64::from(row) * 8)?;
                            samples = samples.checked_add(run).context("MP4 timing count overflow")?;
                            ensure!(samples <= total, "MP4 timing table exceeds its sample budget");
                        }
                    }
                }
            }
        }
    }
    ensure!(total > 0, "MP4 has no sample table");
    let media: Vec<_> = top.into_iter().filter(|x| &x.kind == b"mdat").collect();
    ensure!(!media.is_empty() && media.len() <= 64, "Too many or no MP4 media data regions");
    Ok(media)
}

pub(super) fn export(source: &Path, output: &Path) -> Result<()> {
    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut open, 1);
    let file = open.open(source)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && (32..MAX_MEDIA).contains(&meta.len()), "Choose a regular MP4, MOV or M4A file under 8 GiB");
    let budget = Budget { file: &file, len: meta.len(), left: Cell::new(64 << 20) };
    let media = preflight(&budget)?;
    let doc = filmcraft_isobmff::open(&budget)?;
    let mut audio = doc.tracks.iter().filter(|t| t.kind == TrackKind::Audio && t.enabled);
    let t = audio.next().context("No enabled audio track in this file")?;
    ensure!(audio.next().is_none(), "AAC stream copy currently requires exactly one enabled audio track");
    ensure!(t.entries.len() == 1 && !t.samples.is_empty() && t.references.is_empty(), "Unsupported AAC track structure");
    let entry = &t.entries[0];
    let CodecConfig::Aac(aac) = &entry.codec else { anyhow::bail!("The audio track is not AAC") };
    ensure!(&entry.format.0 == b"mp4a" && entry.data_reference_index == 1
        && entry.audio.is_some() && !aac.asc.is_empty() && matches!(aac.object_type, 2 | 5 | 29),
        "Unsupported or protected AAC track");
    // Roll/preroll hints are not written by this muxer; the original edit list
    // and all priming samples survive. Reject other groups rather than guess.
    ensure!(t.sample_groups.iter().all(|g| matches!(&g.grouping_type.0, b"roll" | b"prol")),
        "AAC track uses unsupported sample groups");
    ensure!(doc.timescale > 0 && t.timescale > 0 && t.edits.len() <= 16
        && t.edits.iter().all(|e| e.media_rate == 0x10000 && e.media_time >= -1),
        "AAC timeline has unsupported edits or scale");

    let mut end = 0i64;
    for s in &t.samples {
        let stop = s.offset.checked_add(u64::from(s.size)).context("AAC packet offset overflow")?;
        ensure!(s.dts == end && s.pts == s.dts && (1..=MAX_PACKET).contains(&s.size)
            && s.duration > 0 && s.description_index == 1
            && media.iter().any(|m| s.offset >= m.body && stop <= m.end),
            "AAC packet data or timing cannot be preserved");
        end = end.checked_add(i64::from(s.duration)).context("AAC timestamp overflow")?;
    }
    let mut opts = WriterOptions::new(Brand::Mp4);
    opts.movie_timescale = doc.timescale;
    opts.metadata = doc.metadata.entries.into_iter()
        .filter(|(k,v)| matches!(k.as_str(), "cnam" | "cART" | "calb" | "cgen" | "cday" | "ccmt")
           && v.len() < 4096)
        .take(32).collect();
    let mut cfg = TrackConfig::new(entry.clone(), t.timescale);
    cfg.language = t.language.clone();
    cfg.edits = t.edits.clone();
    let mut target = Mp4Writer::new(BufWriter::new(OpenOptions::new().write(true).create_new(true).open(output)?), opts)?;
    let track = target.add_track(cfg)?;
    let mut buffer = Vec::new();
    for s in &t.samples {
        buffer.resize(s.size as usize, 0);
        ByteSource::read_at(&file, s.offset, &mut buffer)?;
        target.write_sample(track, WriteSample {
            data: &buffer, duration: s.duration, composition_offset: 0, is_sync: s.is_sync,
        })?;
    }
    let mut out = target.finish()?;
    out.flush()?;
    Ok(())
}

