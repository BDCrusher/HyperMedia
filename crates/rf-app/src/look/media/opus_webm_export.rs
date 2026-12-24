//! Native Ogg Opus -> WebM audio stream copy. No PCM decode or re-encode.
use anyhow::{Context, Result, ensure};
use opus_pure::{OggOpusReader, OggPacket};
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write},
    path::Path,
    time::{Duration, Instant},
};
const SCALE_NS: u64 = 500_000;
const CLOCK: u64 = 48_000;
const PER_TICK: u64 = 24;
const MAX_SAMPLES: u64 = 2 * 60 * 60 * CLOCK;
const MAX_INPUT: u64 = 1024 * 1024 * 1024;
const HEADER: &[u8] = &[
    0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 1, 0x42, 0xf7, 0x81, 1, 0x42, 0xf2, 0x81, 4,
    0x42, 0xf3, 0x81, 8, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm', 0x42, 0x87, 0x81, 4, 0x42, 0x85,
    0x81, 2,
];
fn ns(samples: u64) -> u64 {
    (samples * 1_000_000_000 + CLOCK / 2) / CLOCK
}
fn element_len(n: u64) -> [u8; 8] {
    (n | (1_u64 << 56)).to_be_bytes()
}
fn el(out: &mut Vec<u8>, id: u32, body: &[u8]) {
    let id = id.to_be_bytes();
    out.extend_from_slice(&id[id.iter().position(|&b| b != 0).unwrap()..]);
    let len = body.len() as u64;
    let width = (1..=8).find(|w| len < ((1u64 << (7 * w)) - 1)).unwrap();
    out.extend_from_slice(&(len | (1u64 << (7 * width))).to_be_bytes()[8 - width..]);
    out.extend_from_slice(body);
}
fn uint(out: &mut Vec<u8>, id: u32, n: u64) {
    let b = n.to_be_bytes();
    el(out, id, &b[b.iter().position(|&x| x != 0).unwrap_or(7)..]);
}
fn children(out: &mut Vec<u8>, id: u32, make: impl FnOnce(&mut Vec<u8>)) {
    let mut b = Vec::new();
    make(&mut b);
    el(out, id, &b);
}
fn cluster(
    sink: &mut (impl Seek + Write),
    base: u64,
    tick: u64,
    body: &mut Vec<u8>,
    cues: &mut Vec<(u64, u64)>,
) -> Result<()> {
    let pos = sink.stream_position()? - base;
    cues.push((tick, pos));
    sink.write_all(&[0x1f, 0x43, 0xb6, 0x75])?;
    sink.write_all(&element_len(body.len() as u64))?;
    sink.write_all(body)?;
    body.clear();
    Ok(())
}
pub(super) fn export(source: &Path, temp: &Path) -> Result<()> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let input = options.open(source)?;
    let meta = input.metadata()?;
    ensure!(
        meta.is_file() && (47..=MAX_INPUT).contains(&meta.len()),
        "Ogg Opus remux supports local files up to 1 GiB"
    );
    let mut reader =
        OggOpusReader::new(BufReader::new(input)).context("No valid Ogg Opus stream found")?;
    let h = reader.head();
    ensure!(
        h.mapping_family == 0 && (1..=2).contains(&h.channel_count),
        "WebM stream copy supports mono or stereo Ogg Opus"
    );
    let skip = u64::from(h.pre_skip);
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, h.channel_count]);
    head.extend_from_slice(&h.pre_skip.to_le_bytes());
    head.extend_from_slice(&h.input_sample_rate.to_le_bytes());
    head.extend_from_slice(&h.output_gain_q8.to_le_bytes());
    head.push(0);

    let mut sink = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(temp)?);
    sink.write_all(HEADER)?;
    sink.write_all(&[0x18, 0x53, 0x80, 0x67])?;
    let segment_len = sink.stream_position()?;
    sink.write_all(&element_len(0))?;
    let origin = sink.stream_position()?;
    let mut info = Vec::new();
    uint(&mut info, 0x2ad7b1, SCALE_NS);
    el(&mut info, 0x4d80, b"DirectLook");
    el(&mut info, 0x5741, b"DirectLook");
    el(&mut info, 0x4489, &[0; 8]); // last field's f64 payload is patched below.
    let mut header = Vec::new();
    el(&mut header, 0x1549a966, &info);
    let duration_pos = origin + header.len() as u64 - 8;
    children(&mut header, 0x1654ae6b, |tracks| {
        children(tracks, 0xae, |tr| {
            uint(tr, 0xd7, 1);
            uint(tr, 0x73c5, 1);
            uint(tr, 0x83, 2);
            uint(tr, 0x9c, 0);
            el(tr, 0x86, b"A_OPUS");
            el(tr, 0x63a2, &head);
            uint(tr, 0x56aa, ns(skip));
            uint(tr, 0x56bb, 80_000_000);
            children(tr, 0xe1, |audio| {
                el(audio, 0xb5, &(CLOCK as f64).to_be_bytes());
                uint(audio, 0x9f, u64::from(h.channel_count));
            });
        })
    });
    let comments: Vec<_> = [
        ("TITLE", "TITLE"),
        ("ARTIST", "ARTIST"),
        ("ALBUM", "ALBUM"),
        ("ALBUMARTIST", "ALBUM_ARTIST"),
        ("GENRE", "GENRE"),
        ("DATE", "DATE_RELEASED"),
        ("TRACKNUMBER", "PART_NUMBER"),
        ("COMMENT", "COMMENT"),
    ]
    .iter()
    .filter_map(|(from, to)| {
        let value = reader.tags().get(from)?.trim();
        if value.is_empty() || value.len() > 4096 || value.contains('\0') {
            return None;
        }
        Some((*to, value))
    })
    .collect();
    if !comments.is_empty() {
        children(&mut header, 0x1254c367, |tags| {
            children(tags, 0x7373, |tag| {
                children(tag, 0x63c0, |target| {
                    uint(target, 0x68ca, 50);
                });
                for (key, value) in comments {
                    children(tag, 0x67c8, |simple| {
                        el(simple, 0x45a3, key.as_bytes());
                        el(simple, 0x4487, value.as_bytes());
                    });
                }
            })
        });
    }
    sink.write_all(&header)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut samples = 0u64;
    let mut previous_granule = None;
    let mut final_granule = None;
    let mut cues = Vec::new();
    let mut start_tick = 0;
    let mut body = Vec::new();
    let mut block = Vec::new();
    let mut packet = OggPacket::new(Vec::new(), -1, false);
    while reader.read_packet_into(&mut packet)? {
        ensure!(
            Instant::now() < deadline && final_granule.is_none(),
            "Ogg Opus stream exceeded limits or has packets after EOS"
        );
        let duration = opus_pure::packet::samples_48k(&packet.data)? as u64;
        ensure!(
            (120..=5760).contains(&duration) && duration % 120 == 0 && packet.data.len() <= 61_440,
            "Invalid Opus packet"
        );
        let end = samples + duration;
        ensure!(
            end <= MAX_SAMPLES + 5760 + skip,
            "WebM audio remux supports up to two hours"
        );
        let granule =
            u64::try_from(packet.page_granule).context("Opus page has no valid granule")?;
        if let Some(previous) = previous_granule.filter(|&g| g != granule) {
            ensure!(
                previous == samples && granule > previous,
                "Opus timeline has a gap or nonzero origin"
            );
        }
        previous_granule = Some(granule);
        let discard = if packet.end_of_stream {
            ensure!(
                granule > samples
                    && granule <= end
                    && granule > skip
                    && granule - skip <= MAX_SAMPLES,
                "Invalid final Opus granule"
            );
            final_granule = Some(granule);
            end - granule
        } else {
            ensure!(end <= granule, "Opus page ends before its packets");
            0
        };
        let tick = samples / PER_TICK;
        if body.is_empty() || tick - start_tick >= 4000 {
            if !body.is_empty() {
                cluster(&mut sink, origin, start_tick, &mut body, &mut cues)?;
            }
            start_tick = tick;
            uint(&mut body, 0xe7, tick);
        }
        block.clear();
        block.push(0x81);
        block.extend_from_slice(&((tick - start_tick) as i16).to_be_bytes());
        block.push(if discard == 0 { 0x80 } else { 0 });
        block.extend_from_slice(&packet.data);
        if discard == 0 {
            el(&mut body, 0xa3, &block);
        } else {
            children(&mut body, 0xa0, |group| {
                el(group, 0xa1, &block);
                el(group, 0x75a2, &(ns(discard) as i64).to_be_bytes());
            });
        }
        samples = end;
    }
    let granule = final_granule.context("Opus source ended without a complete final audio page")?;
    ensure!(
        reader.into_inner().fill_buf()?.is_empty(),
        "Chained or trailing Ogg streams are not supported"
    );
    cluster(&mut sink, origin, start_tick, &mut body, &mut cues)?;
    let mut index = Vec::new();
    children(&mut index, 0x1c53bb6b, |out| {
        for (t, p) in cues {
            children(out, 0xbb, |cue| {
                uint(cue, 0xb3, t);
                children(cue, 0xb7, |location| {
                    uint(location, 0xf7, 1);
                    uint(location, 0xf1, p);
                });
            });
        }
    });
    sink.write_all(&index)?;
    let end = sink.stream_position()?;
    sink.seek(SeekFrom::Start(segment_len))?;
    sink.write_all(&element_len(end - origin))?;
    sink.seek(SeekFrom::Start(duration_pos))?;
    sink.write_all(&((granule - skip) as f64 / PER_TICK as f64).to_be_bytes())?;
    sink.flush()?;
    sink.get_ref().sync_all()?;
    Ok(())
}
