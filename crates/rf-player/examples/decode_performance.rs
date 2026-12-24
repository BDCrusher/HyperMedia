use rf_player::{NullSink, Player};
use std::{
    path::Path,
    time::{Duration, Instant},
};
fn main() -> anyhow::Result<()> {
    let mode = std::env::args().nth(1).expect("mode");
    let input = std::env::args().nth(2).expect("synthetic input");
    let path = Path::new(&input);
    let media = rf_player::open(path)?;
    let t = Instant::now();
    let info = media.info().video.as_ref().expect("video");
    let fps = info.frame_rate.as_f64();
    let mut frame_decode = Duration::ZERO;
    let mut frame_convert = Duration::ZERO;
    let start = filmcraft_codecs::hw::hw_stats();
    if mode.starts_with("cache-") {
        if mode == "cache-before" {
            // Consume the OnceLock before rf-player installs the streaming reserve.
            // This preserves the original 64-frame policy on this exact binary.
            filmcraft_codecs::gop::set_streaming_frame_reserve(|_, _| None);
        }
        let first = Instant::now();
        let mut timings = Vec::with_capacity(180);
        let mut peak = 0;
        let mut digest = 0u64;
        let sample = |i: usize| (i as f64 + 0.5) / fps;
        for i in 0..180 {
            let t = Instant::now();
            let f = media.frame_at(sample(i))?;
            if i == 0 {
                println!("first_ms={:.2}", first.elapsed().as_secs_f64() * 1000.0);
            }
            timings.push(t.elapsed().as_secs_f64() * 1000.0);
            let bytes = rf_player::to_bgra(&f, 384, 216);
            digest = bytes.into_iter().fold(digest, |sum, b| sum.rotate_left(11) ^ u64::from(b));
            peak = peak.max(filmcraft_codecs::gop::cached_bytes());
        }
        timings.sort_by(f64::total_cmp);
        let mut seeks = Vec::new();
        for i in [255, 195, 260, 5, 145, 131, 132] {
            let t = Instant::now();
            let f = media.frame_at(sample(i))?;
            seeks.push(t.elapsed().as_secs_f64() * 1000.0);
            let bytes = rf_player::to_bgra(&f, 384, 216);
            digest = bytes.into_iter().fold(digest, |sum, b| sum.rotate_left(11) ^ u64::from(b));
        }
        let end = filmcraft_codecs::hw::hw_stats();
        drop(media);
        println!(
            "mode={mode} peak_decoded_cache_mib={:.1} median_decode_ms={:.2} p95_decode_ms={:.2} seeks_ms={seeks:.1?} hw_frames={} hw_fallbacks={} cache_after_close_mib={:.1} pixels={digest:016x}",
            peak as f64 / (1024.0 * 1024.0),
            timings[90],
            timings[170],
            end.frames - start.frames,
            end.fallbacks - start.fallbacks,
            filmcraft_codecs::gop::cached_bytes() as f64 / (1024.0 * 1024.0),
        );
        return Ok(());
    }
    if mode == "sample" {
        for i in 0..120 {
            let decode = Instant::now();
            let frame = media.frame_at((f64::from(i) + 0.5) / fps)?;
            frame_decode += decode.elapsed();
            let convert = Instant::now();
            std::hint::black_box(rf_player::to_bgra(&frame, 1280, 720));
            frame_convert += convert.elapsed();
        }
        let end = filmcraft_codecs::hw::hw_stats();
        println!(
            "frames=120 fps={:.1} decode_ms/frame={:.2} convert_ms/frame={:.2} elapsed={:.3}s hw_frames={} hw_sessions={} hw_declines={} hw_fallbacks={}",
            fps,
            frame_decode.as_secs_f64() * 1000.0 / 120.0,
            frame_convert.as_secs_f64() * 1000.0 / 120.0,
            t.elapsed().as_secs_f64(),
            end.frames - start.frames,
            end.sessions - start.sessions,
            end.declined - start.declined,
            end.fallbacks - start.fallbacks
        );
    } else {
        let mut p = Player::new(media, Box::new(NullSink::new(48000, 2)));
        let first = Instant::now();
        loop {
            if let Some(f) = p.current_frame() {
                println!(
                    "first={:.3}s pts={:.3}",
                    first.elapsed().as_secs_f64(),
                    f.pts
                );
                break;
            }
            anyhow::ensure!(first.elapsed() < Duration::from_secs(8), "no first frame");
            std::thread::sleep(Duration::from_millis(5));
        }
        p.play();
        let mut previous = -1.0;
        let mut count = 0u32;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if let Some(f) = p.current_frame() {
                if f.pts > previous {
                    previous = f.pts;
                    count += 1;
                    std::hint::black_box(rf_player::to_bgra(&f, 1280, 720));
                }
            }
            std::thread::sleep(Duration::from_millis(3));
        }
        p.pause();
        std::thread::sleep(Duration::from_millis(100));
        let end = filmcraft_codecs::hw::hw_stats();
        println!(
            "displayed={count} expected={:.0} last_pts={previous:.3} elapsed={:.3}s pos={:.3} hw_frames={} hw_sessions={} hw_declines={} hw_fallbacks={}",
            5.0 * fps,
            started.elapsed().as_secs_f64(),
            p.state().position,
            end.frames - start.frames,
            end.sessions - start.sessions,
            end.declined - start.declined,
            end.fallbacks - start.fallbacks
        );
        p.seek(8.5);
        let seek = Instant::now();
        loop {
            if let Some(f) = p.current_frame()
                && (f.pts - 8.5).abs() < 1. / fps
            {
                println!(
                    "paused_seek={:.3}s pts={:.3}",
                    seek.elapsed().as_secs_f64(),
                    f.pts
                );
                break;
            }
            anyhow::ensure!(
                seek.elapsed() < Duration::from_secs(8),
                "no seek frame at 8.5s"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        anyhow::ensure!(!p.state().playing, "was not paused after seeking");
        p.play();
        std::thread::sleep(Duration::from_millis(300));
        anyhow::ensure!(p.state().position > 8.6, "clock did not resume");
    }
    Ok(())
}
