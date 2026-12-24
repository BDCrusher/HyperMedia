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

The same December 24 local playback comparison recorded time from launch/file activation until a first detectable colored video picture. Approximate because the harness polls visible pixels, not a hardware presentation timestamp.

| Player | Three sample timings (ms) | Median |
| --- | --- | ---: |
| HyperMedia, local stable | 813.0 / 527.2 / 514.2 | 527.2 ms |
| Screenbox | 1337.3 / 604.2 / 620.9 | 620.9 ms |
| VLC | Not reliably measured | — |
| Windows Media Player | Not reliably measured | — |

VLC and Media Player had playback-progress proof sufficient for the RAM measurement but no comparable first-frame pixel timing, so no time or zero is imputed. Results depend on OS caching, codecs, graphics driver and sampling resolution.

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
