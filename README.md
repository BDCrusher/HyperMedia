<div align="center">
  <img src="docs/assets/cover.png" alt="HyperMedia, a native Windows media player, showing its OLED photo library" width="100%" />
  <h1>HyperMedia</h1>
  <p><b>A lightweight media player for Windows.</b><br>
  Music, videos and photos in a single native app, built in Rust.</p>
</div>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>114 MiB</h3>RAM during 1080p60 playback<br><sub>VLC: 173 MiB</sub></td>
    <td align="center" width="25%"><h3>52%</h3>less RAM than Screenbox<br><sub>114 vs. 235 MiB</sub></td>
    <td align="center" width="25%"><h3>26%</h3>less VRAM than VLC<br><sub>160 vs. 216 MiB</sub></td>
    <td align="center" width="25%"><h3>34 MiB</h3>RAM playing 7.1 Opus<br><sub>Local full-player test</sub></td>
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

<p align="center"><img src="docs/assets/gallery.png" alt="HyperMedia photo library in OLED black, displaying a demonstration gallery of landscapes and space photography" width="100%"></p>

<sub>Image library · OLED theme · Actual app capture.</sub>

<p align="center"><img src="docs/assets/photo-viewer.png" alt="HyperMedia photo viewer with native zoom and rotation controls" width="100%"></p>

<sub>Photo viewer · zoom, rotate and browse without leaving the library. [Screenshot media credits](docs/assets/credits.md).</sub>

## Memory footprint

<img alt="RAM and VRAM in 1080p60 HEVC playback, compared with VLC, Screenbox and Windows Media Player" src="docs/assets/playback-comparison.png" width="100%">

A matched playback test on one Windows 11 x64 computer. HyperMedia used less resident RAM than the three other players, and less dedicated GPU memory than VLC and Screenbox.

| Player | RAM | VRAM |
|---|---:|---:|
| **HyperMedia** | **114 MiB** | 160 MiB |
| VLC | 173 MiB | 216 MiB |
| Screenbox | 235 MiB | 195 MiB |
| Windows Media Player | 251 MiB | **124 MiB** |

<sub>1080p60 HEVC Main 10, Ryzen 7 7800X3D, RTX 4070 SUPER, 32 GB RAM. Three valid runs per player (Media Player: two). Local stable development executable, December 24, 2026. Results vary with the file, system, window size and decoder. This is a memory comparison, not an overall performance ranking.</sub>

<details>
<summary><b>How the tests were measured</b></summary>

- Real playback of the same local test video, with motion or playback progress verified.
- Isolated, serial runs, with matched hardware and similar window dimensions.
- RAM is the resident working set; VRAM is dedicated GPU memory. Both are averages of the valid runs, in MiB.
- The audio headline is a separate 7.1-channel Ogg Opus test, measured in the complete player.
- See the [benchmark notes](docs/benchmarks.md) for exact build identities, other measurements, and limitations.

</details>

## What it does

- **Music.** Browse tracks, albums and playlists, build a queue, shuffle and repeat, and play your local music collection.
- **Video.** Hardware acceleration on supported formats, subtitles, frame stepping, A–B loops, frame export and a compact player.
- **Photos.** Browse a gallery, open animated images, zoom, rotate, and work with advanced image formats including JPEG XL.
- **Conversion.** Convert supported video, audio and picture files locally, with optional format support for additional workloads.
- **Appearance.** Choose a light, dark or OLED look and customize the window backdrop.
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
| **rf-jxl** | JPEG XL thumbnail encoding |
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
  rf-jxl/       JPEG XL thumbnail encoder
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
| Windows 11 · x64 | Native build and automated functional checks passed |
| Windows 11 · ARM64 | Native GitHub runner build and functional checks passed; real-device GPU testing remains |
| Windows 10 | Compatibility not fully verified |
| Public downloads | Pending |

See the [native build results](https://github.com/BDCrusher/HyperMedia/actions/runs/51514956819). Automated checks are not a substitute for real-device or format-specific testing.

## Build from source

Install Rust and the Visual Studio C++ Build Tools on Windows.

```powershell
cargo build --locked --release -p rf-app --bin directlook
```

The native Windows build and verification steps are maintained in [GitHub Actions](https://github.com/BDCrusher/HyperMedia/actions).

## Credits

Built on the MIT-licensed [RustyFiles](https://github.com/gelenmedya/rustyfiles) project by Özer Güzel and contributors. Third-party libraries retain their respective licenses and notices.

<p align="center"><a href="LICENSE">MIT license</a> · <a href="docs/benchmarks.md">Benchmarks</a> · <a href="docs/assets/credits.md">Media credits</a></p>
