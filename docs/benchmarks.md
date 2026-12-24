# Development playback benchmark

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
