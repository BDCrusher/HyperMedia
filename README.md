<img src="docs/assets/cover-readable.png" alt="HyperMedia, a native Windows media player, showing its photo library" width="100%" />

<p align="center"><b>A lightweight media player for Windows.</b><br>
  Music, videos and photos in a single native app, built in Rust.</p>

<table align="center">
  <tr>
    <td align="center" width="33%"><h3>118 MiB</h3>RAM shortly after opening 1080p60 video<br><sub>Windows Media Player: 213 MiB</sub></td>
    <td align="center" width="33%"><h3>0.29 s</h3>to first visible video frame<br><sub>Windows Media Player: 1.42 s</sub></td>
    <td align="center" width="33%"><h3>25 MiB</h3>private RAM while idle<br><sub>Empty library, no media playing</sub></td>
  </tr>
</table>

<p align="center"><sub>Measured on the latest local development build, Windows 11. <a href="docs/benchmarks.md">Workloads, measurements and limitations</a>.</sub></p>

<p align="center">
  <a href="https://github.com/BDCrusher/HyperMedia/actions"><img alt="Windows x64 and ARM64" src="https://img.shields.io/badge/Windows-x64_%7C_ARM64-3d3d44?labelColor=232326"></a>
  <img alt="Written in Rust" src="https://img.shields.io/badge/Rust-native-ff7b38?labelColor=232326&logo=rust">
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-3d3d44?labelColor=232326"></a>
  <a href="https://github.com/BDCrusher/HyperMedia/actions"><img alt="Build and test workflow" src="https://img.shields.io/badge/build%20%26%20test-GitHub%20Actions-3d3d44?labelColor=232326&logo=githubactions"></a>
</p>

<p align="center">
  <a href="https://github.com/BDCrusher/HyperMedia/releases"><img alt="View releases" src="https://img.shields.io/badge/View%20releases-FF873E?style=for-the-badge&logo=windows11&logoColor=white"></a>
  <a href="#build-from-source"><img alt="Build from source" src="https://img.shields.io/badge/Build%20from%20source-232326?style=for-the-badge&logo=rust&logoColor=white"></a>
  <br><sub>Public release packages are not available yet.</sub>
</p>

## How fast

<img src="docs/assets/current-speed-test.svg" alt="HyperMedia, VLC, Screenbox and Windows Media Player video startup and RAM; HyperMedia, Windows Photos and ImageGlass photo startup and RAM" width="100%">

<sub>December 26, 2026 • Ryzen 7 7800X3D, RTX 4070 SUPER, 32 GB RAM, Windows 11. Median of three verified launches per app. Synthetic 1080p60 HEVC Main 10 video and 1920×1080 PNG photo. Latest local Rust 1.101.0 development candidate. Lower is better; results vary by system, media and decoder.</sub>

HyperMedia's Advanced → Speed test opens installed players and photo viewers with identical synthetic media and produces a shareable report.

<details>
<summary><b>How the test was measured</b></summary>

- Real media windows, serial rotated launches; three verified readings for every application.
- Startup is elapsed launch time to a verified visible picture, not isolated decoder time. RAM is resident process memory shortly after picture verification, not long-term playback peak.
- All 21 trials passed. No new data was mixed with earlier comparisons.
- See [detailed benchmarks](docs/benchmarks.md) for exact test files, build identity, raw measurements and separate steady-state playback, audio and gallery tests.

</details>


<details>
<summary><b>Audio playback, JPEG and other media tests</b></summary>

### Audio playback (current matched test)

| 48 kHz stereo audio | HyperMedia | VLC | Screenbox | Windows Media Player |
| --- | ---: | ---: | ---: | ---: |
| MP3 | 94.2 MiB | 49.7 MiB | 170.6 MiB | 154.7 MiB |
| FLAC | 93.7 MiB | 49.8 MiB | 170.3 MiB | 152.1 MiB |
| Opus | 97.8 MiB | 49.4 MiB | 170.2 MiB | 154.0 MiB |

The same December 26 candidate, playing actual synthetic audio. Median resident RAM over two verified four-second playback samples per app and format. VLC remains lighter for these audio-only examples. [Full data](docs/benchmarks.md).

On a separate stock 2000×1366 JPEG, the dedicated XnView MP viewer opened it in 257 ms and used 73 MiB RAM; HyperMedia measured 343 ms and 100 MiB. The median includes all three successful launches per app, including an 850 ms first run for XnView. See the [detailed measurements](docs/benchmarks.md).

The same local build played 4K60 HEVC with a median 133 MiB resident RAM. Common image thumbnails had a median decode time of 42 ms across five gallery trials. These are HyperMedia-only measurements; see the full notes for format and device limitations.

</details>

## What it does

- **Audio.** Browse and play your local collection, with queues, playlists, shuffle, repeat and support for many audio formats.
- **Video.** Play a wide range of video formats, with hardware acceleration where supported, playback controls and subtitle support.
- **Images.** View and browse a broad range of image formats, including animated media, with familiar photo-viewing tools.
- **Conversion.** Convert supported audio, video and image formats locally, with optional components for additional capabilities.
- **Appearance.** Choose a light, dark or OLED look and customize the window backdrop.
- **Speed test.** Compare real startup times and memory usage against installed video players and photo viewers, then save or copy a local results card.
- **Navigation.** Search your media, use keyboard shortcuts, and move between your library and player without restarting the app.

<img alt="HyperMedia photo library with sample landscapes and space photography" src="docs/assets/gallery-readable.png" width="100%">

_The library, with a clear thumbnail grid and quick navigation between media types._

<img alt="HyperMedia photo viewer with zoom and rotation controls" src="docs/assets/photo-viewer-readable.png" width="100%">

_The viewer, with a clean media canvas and direct controls. [Media credits](docs/assets/credits.md)._

## Install

See the [releases page](https://github.com/BDCrusher/HyperMedia/releases). The tagged x64 installer and architecture-specific portable ZIPs are being tested. They will be available after the checks pass. Normal standalone setup does not require administrator privileges.

## Build from source

Install Rust 1.101.0 and the Visual Studio C++ Build Tools on Windows.

```powershell
cargo build --locked --release -p rf-app --bin directlook
```

The native Windows build and verification steps are maintained in [GitHub Actions](https://github.com/BDCrusher/HyperMedia/actions).

## Keyboard actions

<p>The default controls adapt to the current page or media type. See Settings for the full list and customizable shortcuts.</p>

| Key | Action | Key | Action |
|---|---|---|---|
| <kbd>1</kbd> – <kbd>4</kbd> | Home, Music, Images, Videos | <kbd>5</kbd> – <kbd>8</kbd> | Network, Queue, Playlists, Settings |
| <kbd>Tab</kbd> | Toggle sidebar | <kbd>Ctrl</kbd> + <kbd>F</kbd> | Search |
| <kbd>Space</kbd> | Play or pause | <kbd>F11</kbd> | Fullscreen |
| <kbd>←</kbd> / <kbd>→</kbd> | Seek or navigate | <kbd>PgUp</kbd> / <kbd>PgDn</kbd> | Previous or next track |
| <kbd>,</kbd> / <kbd>.</kbd> | Previous or next frame | <kbd>Shift</kbd> + <kbd>S</kbd> | Save video frame |
| <kbd>V</kbd> | Toggle subtitles | <kbd>Ctrl</kbd> + <kbd>M</kbd> | Compact video window |
| <kbd>Ctrl</kbd> + <kbd>O</kbd> | Open files | <kbd>Esc</kbd> | Close or go back |

## Under the hood

| Component | What it does |
|---|---|
| **Rust + GPUI Kit** | Native window, library, settings and playback interface |
| **FilmCraft** | Media containers, format parsing and software decoding |
| **Direct3D 11 + Media Foundation** | Supported hardware video decoding and presentation on Windows |
| **WASAPI** | Native audio output |
| **Image pipeline** | Image decoding, rendering and thumbnail caching |
| **On-demand loading** | Media and library data loaded as needed, rather than keeping everything resident |

<details>
<summary><b>Project layout</b></summary>

```text
crates/
  rf-app/       Native app, media library and interface
  rf-player/    Media decoding, playback and GPU output
  rf-core/      Shared application logic
  rf-win/       Windows platform integration
  rf-dialog/    Native dialogs
  rf-jxl/       Thumbnail encoding
  rustdecoder/  Media metadata and format support
vendor/         Pinned dependencies and renderer patches
installer/      Standalone setup source
scripts/        Windows build and verification
docs/           Benchmark notes and showcase assets
.github/        CI workflows
```

</details>

## Status

| Platform | Status |
|---|---|
| Windows 11 · x64 | Local playback, speed test and setup verification passed; tagged CI running |
| Windows 11 · ARM64 | Previous revision passed native CI; tagged CI running, real-device GPU testing remains |
| Windows 10 | Compatibility not fully verified |
| Public downloads | Pending |

See the [native build history](https://github.com/BDCrusher/HyperMedia/actions). Automated checks are not a substitute for real-device or format-specific testing.

## Thanks

Built on the MIT-licensed [RustyFiles](https://github.com/gelenmedya/rustyfiles) project by Özer Güzel and contributors. Third-party libraries retain their respective licenses and notices.

<p align="center"><a href="LICENSE">MIT license</a> · <a href="docs/benchmarks.md">Benchmarks</a> · <a href="docs/assets/credits.md">Media credits</a></p>
