use filmcraft_codecs::AudioFileSource;
use filmcraft_media::MediaSource;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let arg = std::env::args().nth(1).expect("synthetic fixture path");
    let path = Path::new(&arg);
    if std::fs::metadata(path)?.len() > 64 * 1024 * 1024 {
        return long(path);
    }
    let data = Arc::<[u8]>::from(std::fs::read(path)?);
    let name = path.file_name().unwrap().to_str().unwrap();
    let begin = Instant::now();
    let eager = AudioFileSource::decode(name, data.clone())?;
    let old_ms = begin.elapsed().as_secs_f64() * 1000.;
    let received = Arc::new(AtomicU64::new(0));
    let bytes = received.clone();
    let tracked = data.clone();
    let begin = Instant::now();
    let active = rf_player::open_random_access(name, tracked.len() as u64, move |pos, out| {
        let pos = usize::try_from(pos).unwrap();
        bytes.fetch_add(out.len() as u64, Ordering::Relaxed);
        out.copy_from_slice(&tracked[pos..pos + out.len()]);
        Ok(())
    })?;
    let open_ms = begin.elapsed().as_secs_f64() * 1000.;
    let open_bytes = received.load(Ordering::Relaxed);
    let rates = [44_100, 48_000, 32_000, 96_000];
    let mut max_dev = 0_f32;
    let mut max_last_dev = 0_f32;
    for rate in rates {
        let travel = [
            -37_i64, 0, 1024, 47_957, 49_000, 105_859, 569_021, 391_683, 174_576, 0, 4354, 6144,
            2740,
        ];
        let end = (eager.info().duration.seconds() * rate as f64).ceil() as i64;
        for start in travel.into_iter().chain([end - 500, end - 1, end, end + 3]) {
            let count = 2048;
            let actual = active.audio(start, count, rate)?;
            let want = eager.audio(start, count, rate)?;
            anyhow::ensure!(
                actual.len() == want.channels.len() * count,
                "wrong output length"
            );
            let diff = actual
                .iter()
                .zip(0..)
                .map(|(&x, i)| {
                    (x - want.channels[i % want.channels.len()][i / want.channels.len()]).abs()
                })
                .fold(0_f32, f32::max);
            if start >= end - 500 {
                max_last_dev = max_last_dev.max(diff);
            } else {
                max_dev = max_dev.max(diff);
            }
        }
    }
    println!(
        "{name}: eager={old_ms:.1}ms stream={open_ms:.1}ms startup bytes={open_bytes}/{} duration={} vs {} max_dev={max_dev:.8} eof_dev={max_last_dev:.8}",
        data.len(),
        active.duration(),
        eager.info().duration.seconds()
    );
    anyhow::ensure!(
        max_dev <= 2e-5,
        "streaming samples exceed max error ({max_dev})"
    );
    anyhow::ensure!(max_last_dev <= 2e-5, "EOF padding differs ({max_last_dev})");
    anyhow::ensure!(
        open_bytes <= 128 * 1024
            && (data.len() < 128 * 1024 || open_bytes < (data.len() as u64) / 2),
        "read too much media on open"
    );
    Ok(())
}

fn long(path: &Path) -> anyhow::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    use std::sync::Mutex;
    use std::time::Duration;
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let reader = Mutex::new(file);
    let total = Arc::new(AtomicU64::new(0));
    let seen = total.clone();
    let now = Instant::now();
    let name = path.file_name().unwrap().to_str().unwrap();
    let media = rf_player::open_random_access(name, size, move |pos, buf| {
        let mut file = reader.lock().unwrap();
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(buf)?;
        seen.fetch_add(buf.len() as u64, Ordering::Relaxed);
        Ok(())
    })?;
    let opened = total.load(Ordering::Relaxed);
    let first = media.audio(0, 1024, 48000)?;
    let ms = now.elapsed().as_secs_f64() * 1000.;
    anyhow::ensure!(
        first.iter().any(|x| x.abs() > 1e-4),
        "silent or missing first audio"
    );
    anyhow::ensure!(opened <= 128 * 1024, "too many open bytes");
    let end = (media.duration() * 48000.).round() as i64;
    let beg = Instant::now();
    let mid = media.audio(end * 4 / 5, 2048, 48000)?;
    let seek_ms = beg.elapsed().as_secs_f64() * 1000.;
    anyhow::ensure!(mid.iter().any(|x| x.abs() > 1e-4), "silent long seek");
    anyhow::ensure!(first == media.audio(0, 1024, 48000)?, "inexact rewind");
    let mut p = rf_player::Player::new(media, Box::new(rf_player::NullSink::new(48000, 2)));
    p.set_loop(true);
    p.seek(end as f64 / 48000. - 0.1);
    p.play();
    let clock = Instant::now();
    loop {
        let state = p.state();
        if state.position > 0.02 && state.position < 1.0 && state.playing {
            break;
        }
        anyhow::ensure!(
            clock.elapsed() < Duration::from_secs(10),
            "long audio repeat did not wrap"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    println!(
        "{name}: {size} bytes, open={opened} bytes, first={ms:.3} ms, far seek={seek_ms:.1} ms, repeat passed"
    );
    Ok(())
}
