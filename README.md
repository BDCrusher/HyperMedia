<div align="center">
  <img src="docs/assets/cover-readable.png" alt="HyperMedia, a native Windows media player, showing its photo library" width="100%" />
  <h1>HyperMedia</h1>
  <p><b>A lightweight media player for Windows.</b><br>
  Music, videos and photos in a single native app, built in Rust.</p>
</div>

<table align="center">
  <tr>
    <td align="center" width="33%"><h3>114 MiB</h3>RAM during 1080p60 playback<br><sub>Windows Media Player: 251 MiB</sub></td>
    <td align="center" width="33%"><h3>0.31 s</h3>to first visible video frame<br><sub>Windows Media Player: 1.38 s</sub></td>
    <td align="center" width="33%"><h3>25 MiB</h3>private RAM while idle<br><sub>Empty library, no media playing</sub></td>
  </tr>
</table>

<p align="center"><sub>Measured on local development builds, Windows 11. <a href="docs/benchmarks.md">Workloads, measurements and limitations</a>.</sub></p>

<p align="center">
  <a href="https://github.com/BDCrusher/HyperMedia/actions/runs/51514956819"><img alt="Native x64 and ARM64 functional tests passed" src="https://img.shields.io/badge/Windows-x64_%7C_ARM64-3d3d44?labelColor=232326"></a>
  <img alt="Written in Rust" src="https://img.shields.io/badge/Rust-native-ff7b38?labelColor=232326&logo=rust">
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-3d3d44?labelColor=232326"></a>
  <a href="https://github.com/BDCrusher/HyperMedia/actions"><img alt="Build and test workflow" src="https://img.shields.io/badge/build%20%26%20test-GitHub%20Actions-3d3d44?labelColor=232326&logo=githubactions"></a>
</p>

<p align="center">
  <a href="https://github.com/BDCrusher/HyperMedia/releases"><img alt="View releases" src="https://img.shields.io/badge/View%20releases-FF873E?style=for-the-badge&logo=windows11&logoColor=white"></a>
  <a href="#build-from-source"><img alt="Build from source" src="https://img.shields.io/badge/Build%20from%20source-232326?style=for-the-badge&logo=rust&logoColor=white"></a>
  <br><sub>Public release packages are not available yet.</sub>
</p>

<table>
  <tr>
    <td width="33%" valign="top"><b>One app for your library</b><br>Bring songs, albums, playlists, photos and videos together. Find and open media without leaving the player.</td>
    <td width="33%" valign="top"><b>A small footprint</b><br>Load media on demand, use native decoders and hardware-accelerated video where supported. Optional components stay separate.</td>
    <td width="33%" valign="top"><b>Made for Windows</b><br>A native UI, keyboard controls, adjustable appearance, and local playback. No browser-based interface required.</td>
  </tr>
</table>

## A closer look

<p align="center"><img src="docs/assets/gallery-readable.png" alt="HyperMedia photo library displaying a demonstration gallery of landscapes and space photography" width="100%"></p>

<sub>Image library</sub>

<p align="center"><img src="docs/assets/photo-viewer-readable.png" alt="HyperMedia photo viewer with native zoom and rotation controls" width="100%"></p>

<sub>Photo viewer. <a href="docs/assets/credits.md">Media credits</a>.</sub>

## Playback performance

<img alt="RAM used by four players during 1080p60 video playback" src="docs/assets/ram-comparison-readable.png" width="100%">

<img alt="Time to first visible video frame" src="docs/assets/startup-comparison-measured.png" width="100%">

<sub>1080p60 HEVC Main 10, Ryzen 7 7800X3D, RTX 4070 SUPER, 32 GB RAM. RAM: three valid runs per player (Media Player: two). Video loading: five or six valid runs per player. Local stable development executable, December 24, 2026. Results vary with the file, system, window size and decoder. This is a limited playback comparison, not an overall performance ranking.</sub>

<details>
<summary><b>How the tests were measured</b></summary>

- Real playback of the same local test video, with motion or playback progress verified.
- Isolated, serial runs, with matched hardware and similar window dimensions.
- RAM is the mean resident working set. First visible frame time is the median of all five or six successful runs per player, rounded. Motion was verified after the first colored frame; two unverified attempts are listed in the raw data.
- Idle memory is private working-set RAM from an empty-library test on an earlier local stable build.
- See the [benchmark notes](docs/benchmarks.md) for exact build identities, other measurements, and limitations.

</details>

### More media examples

**1080p PNG photo** (three real launches per app, Dec 24)

| Viewer | Open time | RAM |
|---|---:|---:|
| **HyperMedia** | **343 ms** | **100 MiB** |
| Windows Photos | 600 ms | 177 MiB |
| ImageGlass | 663 ms | 155 MiB |

**200 JPEG photos:** HyperMedia used 88 MiB browsing the gallery; XnView MP used 117 MiB. XnView used less RAM opening a single 2000×1366 JPEG (75 vs 99 MiB). These results are from separate Dec 24 tests on earlier development builds.

**Latest local build (Dec 25, Rust 1.101.0):** 4K60 HEVC playback used 133 MiB, 48 kHz Opus audio 102 MiB, and animated GIF 90 MiB. Common image thumbnails had a 42 ms median decode time across five gallery trials. These are HyperMedia-only results; matched competitor retesting is pending.

[See measured runs, audio comparisons, build identities and test conditions](docs/benchmarks.md).

## What it does

- **Audio.** Browse and play your local collection, with queues, playlists, shuffle, repeat and support for many audio formats.
- **Video.** Play a wide range of video formats, with hardware acceleration where supported, playback controls and subtitle support.
- **Images.** View and browse a broad range of image formats, including animated media, with familiar photo-viewing tools.
- **Conversion.** Convert supported audio, video and image formats locally, with optional components for additional capabilities.
- **Appearance.** Choose a light, dark or OLED look and customize the window backdrop.
- **Speed test.** Compare real startup times and memory usage against installed video players and photo viewers, then save or copy a local results card.
- **Navigation.** Search your media, use keyboard shortcuts, and move between your library and player without restarting the app.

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
scripts/        Windows build and verification
docs/           Benchmark notes and showcase assets
.github/        CI workflows
```

</details>

## Project status

| Platform | Status |
|---|---|
| Windows 11 · x64 | Current source tested locally; native CI rerun pending |
| Windows 11 · ARM64 | Previous revision passed native CI; current revision pending, real-device GPU testing remains |
| Windows 10 | Compatibility not fully verified |
| Public downloads | Pending |

See the [native build history](https://github.com/BDCrusher/HyperMedia/actions). Automated checks are not a substitute for real-device or format-specific testing.

## Build from source

Install Rust 1.101.0 and the Visual Studio C++ Build Tools on Windows.

```powershell
cargo build --locked --release -p rf-app --bin directlook
```

The native Windows build and verification steps are maintained in [GitHub Actions](https://github.com/BDCrusher/HyperMedia/actions).

## Credits

Built on the MIT-licensed [RustyFiles](https://github.com/gelenmedya/rustyfiles) project by Özer Güzel and contributors. Third-party libraries retain their respective licenses and notices.

<p align="center"><a href="LICENSE">MIT license</a> · <a href="docs/benchmarks.md">Benchmarks</a> · <a href="docs/assets/credits.md">Media credits</a></p>
