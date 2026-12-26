# Development playback benchmarks

## December 24, 2026 — local stable memory comparison

These figures are from a local stable development executable, not public release packages or every possible configuration. No CPU optimization experiments were enabled for HyperMedia's stable measurements. The test ran on Windows 11 x64 (Ryzen 7 7800X3D, RTX 4070 SUPER, 32 GB RAM) using the same silent 1080p60 HEVC Main 10 clip as the December 22 run.

- Stable executable SHA-256: `27CF4E9F0AB9C18FDC42E5F0CB32949742660EF80980059251597CB54F7A12C7`.
- Fixture SHA-256: `D9783A783EB69136B768D7626073E4FC164A7B87051FEE327F1DB2790C91A0BB`.
- Visible windows at similar but not identical client dimensions, rotated serial six-second samples with actual playback proof.
- Three valid samples per HyperMedia, VLC and Screenbox, two for Windows Media Player. One Media Player sample failed the measurement harness and was excluded. Media Player's CPU readings also varied markedly, so this run is not a reliable CPU comparison for that app.
- RAM is working set (resident physical pages), private commit is committed private virtual memory, and VRAM is dedicated GPU memory, all in MiB. The averages are grouped by player, then rounded for the front page.
- [Successful trial data](benchmark-2026-12-24.csv) includes the underlying CPU cycle readings as well as memory measurements. CPU cycles measure processor work, not CPU utilization percentage.

| Player | Resident RAM (MiB) | Private commit (MiB) | Dedicated VRAM (MiB) | Valid runs |
| --- | ---: | ---: | ---: | ---: |
| HyperMedia, local stable | **113.8** | **247.7** | 160.0 | 3 |
| VLC | 173.3 | 393.8 | 215.8 | 3 |
| Screenbox | 235.1 | 408.2 | 195.4 | 3 |
| Windows Media Player | 250.8 | 314.6 | **123.5** | 2 |

HyperMedia's strength in this test is memory footprint, not superiority on every resource measure.

### First visible video frame

Two additional rotated test rounds on December 24 used the same local clip, stable executable and Windows 11 hardware. Each player was newly launched (or activated through its packaged file contract), and the timer stopped at the first detected colored picture in its foreground client area. Subsequent picture changes verified motion. Approximate 25 ms polling cadence; no hardware presentation timestamp. Windows and filesystem caches were not flushed. Similar, not identical window sizes. Foreground activity may affect timing.

| Player | Successful sample timings (ms, sorted) | Valid runs | Median (ms) |
| --- | --- | ---: | ---: |
| HyperMedia | 296.1 / 299.3 / 312.9 / 316.7 / 333.2 | 5 | 312.9 |
| VLC | 414.7 / 429.3 / 441.6 / 455.2 / 475 | 5 | 441.6 |
| Screenbox | 505.1 / 519 / 521.7 / 579.7 / 611.1 / 706.1 | 6 | 550.7 |
| Windows Media Player | 1349.2 / 1365.7 / 1382.3 / 1384.5 / 1415.8 / 1467.9 | 6 | 1383.4 |

[All attempts, including two unverified attempts](startup-2026-12-24.csv). One initial HyperMedia and one initial VLC attempt could not establish a visible moving picture and are excluded from the medians, not counted as zero. The earlier limited first-frame readings in the RAM comparison are superseded by these matched visible-pixel runs. Results apply to this clip and system only.

### Audio headline

Separate local full-player test (December 23, 2026), 7.1-channel Ogg Opus, two matched stable playback runs: 34.43 and 34.18 MiB private working-set RAM after the audio memory improvements, compared with 81.68 and 81.31 MiB in the earlier matched HyperMedia build. Measured on the stable audio build SHA-256 `4F5B5E2652837BF0501119517FBAD3CAE065F5615BE55DC48524DDC3750BA6B0`. Both paired seeks and exact audio tests passed. This is a specific audio workload, not a claim that every audio file uses the same memory. Decoder-only memory is not interchangeable with full-player RAM.

### Idle headline

An earlier local stable build SHA-256 `52AC7C4BC6EC09151CDBAAD0D159A67D49F0D6E5217495D47236B10FB8D3ABDC` was measured on December 22, 2026 in an isolated empty Home library, with no media playing. One 8.29-second sample: **24.74 MiB private working set**, 88.22 MiB total resident working set, 73.86 MiB private commit, 16.99 MiB dedicated GPU memory. The headline rounds the private working set to 25 MiB; it is not the total resident working set and is not directly comparable with the video playback headline.

---

## December 22, 2026 — historical development comparison

An initial matched workload comparison on Windows 11 x64, measured December 22, 2026. These are historical **development-build** results, not a benchmark of the latest public commit or a claim about every machine or video format.

## Hardware and workload

- AMD Ryzen 7 7800X3D, NVIDIA RTX 4070 SUPER, 32 GB RAM.
- Local 16-second HEVC Main 10, 1920 × 1080, 60 FPS, 10-bit 4:2:0, silent test clip.
- Fixture SHA-256: `D9783A783EB69136B768D7626073E4FC164A7B87051FEE327F1DB2790C91A0BB`.
- HyperMedia development executable SHA-256: `60EE768237C262B8E6355CD2438E82B9B7DDD0201133517C423977B6EB48900F`.
- VLC 3.0.24 (binary SHA-256 verified); Screenbox 0.25.1.0; Windows Media Player 11.2610.16.0.
- Visible windows, intended 1247 × 721 layout, real client sizes recorded per app. Sessions tested serially; motion/progress had to be verified before measurement. Two successful four-second playback samples per app; Windows Media Player needed a separate corrected verification run on the same clip and build. Earlier unverified samples are excluded, not zeroed.

## Results

| Player | Working set (MiB) ↓ | Private commit (MiB) ↓ | Dedicated GPU (MiB) ↓ | CPU cycles (million/s) ↓ |
| --- | ---: | ---: | ---: | ---: |
| HyperMedia | **109.3** | **248.5** | 160.0 | 253.9 |
| VLC | 168.3 | 401.8 | 215.8 | 168.6 |
| Screenbox | 235.1 | 407.8 | 195.4 | 217.0 |
| Windows Media Player | 251.3 | 320.4 | **123.9** | **144.8** |

Average of the two successful samples per player. Working set includes shared resident pages; private commit measures committed private virtual memory, not physical RAM. GPU figures measure dedicated allocations. CPU cycles measure work rather than percent of total system utilization. This workload favors HyperMedia's memory footprint, but the other players used fewer CPU cycles and Windows Media Player used less dedicated GPU memory. Different client dimensions, driver paths, and short sample windows limit precision. No general speed, quality or battery-life conclusion is drawn.

[Sanitized successful trial measurements](benchmark-2026-12-22.csv). A repeat on a verified public build, additional H.264/HEVC/AV1 and audio/image workloads, and longer runs are planned.


## December 25, 2026 — current Rust 1.101.0 candidate validation

This is a **separate development-build validation** on Windows 11 Home (26300), Ryzen 7 7800X3D, RTX 4070 SUPER, 32 GB installed RAM. Executable SHA-256 `106C89150042BE49FF9C51E3A11AD362EBE89821CBA3C3469E6597BD7C6A6B90` (87,368,192 bytes). Previous candidate5: `613235DA851DA6DC61CD040A58B3CBFA81C1E1EA99D0314CB834DFBDA30FB561`. Matched candidate5/candidate6 tests, clean isolated profiles, serial fresh processes, no experimental options enabled. Median of three completed samples per binary and workload unless noted.

| Full app workload | Previous resident RAM (MiB) | Current resident RAM (MiB) | Current private working set (MiB) |
| --- | ---: | ---: | ---: |
| Empty Home, idle | 78.89 | 78.86 | 24.55 |
| 1080p60 HEVC Main10 | 112.11 | 113.42 | 44.64 |
| 4K60 HEVC Main10 | 132.22 | 133.04 | 64.26 |
| 25 s stereo 48 kHz Ogg Opus (synthetic tones) | 101.36 | 101.50 | 30.52 |
| 25 s stereo 48 kHz Ogg Vorbis (synthetic tones) | 101.11 | 101.05 | 30.24 |
| Animated GIF | 89.65 | 89.99 | 35.07 |
| Lossy 4K WebP, alpha | 137.58 | 140.96 | 82.68 |
| Lossless WebP, alpha | 147.19 | 147.19 | 91.66 |

Video sampled for eight seconds at 1231×713 client size. Both binaries delivered a median of 485 native video frames in each video case. Dedicated GPU memory was unchanged within measurement variation. Static-photo crops were identical; still/animation and exact-frame tests passed. Candidate6 full-app RAM remained close to candidate5 (the lossless WebP full-photo peak varied substantially, so we do not attribute an improvement to changes confined to thumbnails).

Five gallery pairs with **seven synthetic JPG, PNG, GIF and WebP images** verified all 35/35 thumbnail results per binary. Median per-run thumbnail p50: 42.73→41.86 ms; median RAM 85.04→85.71 MiB. Three pairs with four complex JPEG XL images verified 12/12 per binary, median thumbnail time 846.40→872.92 ms. All 190 thumbnail pixel-hash/error checks passed. This is not total page-load time and not an application-to-application comparison.

Raw sanitized trials: [app](candidate6-app-2026-12-25.csv), [gallery](candidate6-gallery-2026-12-25.csv), [video](candidate6-video-2026-12-25.csv). The x64 development executable is the local test build, not evidence of ARM64 hardware resource usage or GitHub CI build performance. No fresh matched cross-app tests were run against this binary.

## December 24, 2026 — integrated speed test and photo workloads

The integrated Settings → Advanced speed test was verified on an earlier local candidate (`F6AF9393193F1EF13ECD4971F1FEF5DC8BC19401951DF65C28435C99E9662698`). Windows 11 Home (26300), Ryzen 7 7800X3D, RTX 4070 SUPER, 32 GB installed RAM. Three verified runs per application, rotated serial order. Video is a silent synthetic 1920×1080 HEVC Main 10 60fps sample, six seconds; photo is a synthetic 1920×1080 color grid. The startup timer includes app activation and visible content detection; RAM is resident working set. These are different workloads from the six-second playback comparison already documented above.

| Media | Player | Median first visible (ms) | Median RAM (MiB) |
| --- | --- | ---: | ---: |
| 1080p60 HEVC video | HyperMedia | 290.8 | 124.7 |
| | VLC | 488.8 | 168.9 |
| | Screenbox | 651.7 | 237.1 |
| | Windows Media Player | 1383.1 | 207.7 |
| 1920×1080 color-grid photo | HyperMedia | 342.9 | 99.8 |
| | ImageGlass | 662.6 | 154.8 |
| | Windows Photos | 599.8 | 177.2 |

[All 21 verified trials](speed-test-2026-12-24.csv). A high Screenbox timing (2366.8 ms) is included, not dropped. Speed test opens real windows and samples memory shortly after confirming the media, not a steady-state long playback benchmark. Windows caches were not flushed.

### XnView MP — static photos and gallery

Separate December 24 matched test, **stable** local HyperMedia `27CF4E9F0AB9C18FDC42E5F0CB32949742660EF80980059251597CB54F7A12C7` versus XnView MP 1.12.4 portable x64. 1200×720 client, four-second static measurement, rotated serial new processes, confirmed visible image. The single stock JPEG (2000×1366) SHA-256 `A7BA90EE93EC64E08A82A144C1DD3479B8FC6AFB9AF9C5BA735764C866696574`.

| Workload | HyperMedia time / resident RAM | XnView MP time / resident RAM |
| --- | ---: | ---: |
| Single JPEG (3 runs each) | 471 ms / 99.4 MiB | 512 ms / 74.5 MiB |
| Same JPEG in 5-photo folder (HM filmstrip on; 3 vs 2 runs) | 474 ms / 114.8 MiB | 481 ms / 74.3 MiB |
| 200 synthetic JPEG gallery (3 runs each) | 88.2 MiB | 117.1 MiB |

[All attempted photo trials](photo-viewers-2026-12-24.csv), including one unverified five-photo XnView run excluded for incorrect rendering geometry. Gallery compares normal default layouts, which show different densities/UI functions; XnView's catalog was already warm. No reliable XnView dedicated VRAM counter. This is no general ranking; photos and gallery favor different apps.

### Historical audio comparison — December 22

An older local HyperMedia development binary (`4DFDDED3DDFCA3F38A89C423E64C9A1A5B2637D0CB937CEE531F609BFFFCC740`) versus VLC 3.0.24 (`63D0D02DF6E466D642B824DC66BE6B5A134BF98B26747FFAC8EC0D879DC180D7`). Actual visible full-player playback of identical local test fixtures; median of two samples, each roughly four seconds after playback proof. Memory advantage in video does not automatically carry over to audio.

| Audio fixture | HyperMedia resident RAM (MiB) | VLC resident RAM (MiB) |
| --- | ---: | ---: |
| WAV | 99.97 | 49.21 |
| MP3 | 100.04 | 50.72 |
| Opus | 104.61 | 50.51 |

Fixture SHA-256 WAV `F1CD97673C4B670B5BB18E9DA2BC3329C0211E2E8900D3E005D372203C038513`; MP3 `5E528F0D66FE2D775D92D71361194DFA7B8F5F5AB2460A907260E84CCF3568A1`; Opus `5F8CD6A937D447232203A6A15214A6B1AE8AE1753D055A456E51AF180183E841`. [All trials, including minimized controls](audio-playback-2026-12-22.csv). Older binary with different defaults, not a direct comparison against current candidate6. Do not use this as a current CPU, startup, or resource ranking.


## December 26, 2026 — latest candidate against installed apps

This matched comparison uses the validated local Rust 1.101.0 x64 executable (87,368,192 bytes), SHA-256 `106C89150042BE49FF9C51E3A11AD362EBE89821CBA3C3469E6597BD7C6A6B90`. Windows 11 Home (26300), Ryzen 7 7800X3D, RTX 4070 SUPER, 32 GB installed RAM. Earlier benchmark sections are retained as separate dated development measurements; do not combine their readings with this run.

The actual Settings → Advanced → Speed test ran from a clean isolated profile. Identical synthetic media, real app windows, rotated serial order, three attempts per app. All 21 attempts verified. Startup includes app launch/file activation and the first visible verified media picture (not isolated decoder performance); RAM is the median sampled main-process resident working set shortly after proof. Windows caches were not flushed, and shared background services are not attributed to each app. Synthetic silent six-second 1920×1080 60fps HEVC Main 10 fixture SHA-256 `7CE8721C951429F0296E3E1D5D18153F317452272A7965A0DE55F3D90E987D25`; photo is a generated 1920×1080 PNG color grid, not personal media.

| Media | Application | First picture (ms) | Resident RAM (MiB) |
| --- | --- | ---: | ---: |
| 1080p60 HEVC | HyperMedia | **289.0** | **118.3** |
| | VLC | 526.0 | 168.2 |
| | Screenbox | 877.8 | 237.7 |
| | Windows Media Player | 1416.4 | 213.2 |
| 1920×1080 PNG | HyperMedia | **259.8** | **99.2** |
| | Windows Photos | 612.2 | 177.1 |
| | ImageGlass | 679.2 | 156.5 |

Medians of all three successful trials per application. [Raw results (all 21)](speed-test-2026-12-26.csv). These are local candidate measurements; native CI uses a different environment. This compares startup and early resident memory, not every resource, format, driver, or playback duration. General audio/video performance claims are not implied.


### Current audio playback: MP3, FLAC and Opus

Same December 26 candidate6 executable (`106C89150042BE49FF9C51E3A11AD362EBE89821CBA3C3469E6597BD7C6A6B90`) and PC, versus VLC 3.0.24 (`63D0D02DF6E466D642B824DC66BE6B5A134BF98B26747FFAC8EC0D879DC180D7`), Screenbox 0.25.1.0 and Windows Media Player 11.2610.16.0. Actual visible full-player playback, fresh serial launches, two rotated trials per app and file, each a four-second sample after the advancing audio clock became visible. HyperMedia and VLC isolated test profiles (no personal library loaded); Store apps used their installed configurations. Audio clock advanced between 3.92 and 4.25 seconds in all 24 trials. Main process resident RAM only; window sizes requested 1247×721 and actual client sizes recorded, not identical. No audio startup-speed claim because UI/clock proof mechanisms differ.

Identical synthetic 25-second 48kHz stereo quiet tone fixtures were generated with FFmpeg `aevalsrc=0.0002*sin(2*PI*327*t)|0.0002*sin(2*PI*419*t):s=48000:d=25`, encoded respectively with libmp3lame, FLAC and libopus. SHA-256: MP3 `E0A98F7F707A0327A432E2707182E3265A5F25B9D18C6BC889D8056E381D876F`; FLAC `2B5E4FA46CAB69D3F08667272FFC7DD5FCD47A69834D5F193D45D88711FED0E0`; Opus `D8C43ECD23D1DD070E6960637ECA554EAB0E1054CA8D0CEA79482170359BD7CE`.

| Audio | HyperMedia RAM (MiB) | VLC RAM (MiB) | Screenbox RAM (MiB) | Windows Media Player RAM (MiB) |
| --- | ---: | ---: | ---: | ---: |
| MP3 | 94.24 | **49.69** | 170.56 | 154.74 |
| FLAC | 93.74 | **49.84** | 170.27 | 152.06 |
| Opus | 97.81 | **49.40** | 170.18 | 154.02 |

Median of two valid runs (24/24 valid). [Raw measurements, including clock proof and client size](audio-playback-2026-12-26.csv). RAM is sampled working set, including shared resident pages. VLC used the least resident RAM in all three audio examples; HyperMedia used less than Screenbox and Windows Media Player. Do not extrapolate to long media, CPU utilization, other audio formats or all systems.


### Single JPEG: dedicated photo viewer comparison

A separate matched December 26 test with the same current HyperMedia candidate6 versus XnView MP 1.12.4 portable x64. Identical public stock 2000×1366 JPEG (Cathedral Group.jpg, SHA-256 `A7BA90EE93EC64E08A82A144C1DD3479B8FC6AFB9AF9C5BA735764C866696574`), same exact 1200×720 client, clean isolated standalone settings, new processes in rotated serial order. After the first verified image, one-second settle and four-second memory sample, then verified the image still matches. Three successful trials per app.

| Viewer | First visible image (ms) | Total resident RAM (MiB) | Private working set (MiB) |
| --- | ---: | ---: | ---: |
| HyperMedia | 342.9 | 100.1 | 45.2 |
| XnView MP | **257.4** | **72.6** | **22.6** |

[All six verified trials](xnview-jpeg-2026-12-26.csv). XnView's first run took 849.5 ms, followed by 257.4 and 254.0 ms; HyperMedia took 407.0, 342.9 and 338.9 ms. Cold filesystem caches were not forced, so the first-run variation is retained. XnView MP was faster by the median and used less RAM in this single-JPEG workload. This does not retest the 200-image gallery from December 24.
