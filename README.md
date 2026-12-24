<p align="center">
  <img src="docs/assets/hypermedia.svg" alt="HyperMedia" width="110" />
</p>
<h1 align="center">HyperMedia</h1>
<p align="center"><strong>A fast, native media player for Windows.</strong><br/>Music, videos and pictures in one place.</p>
<p align="center">
  <a href="https://github.com/BDCrusher/HyperMedia/actions"><img src="https://img.shields.io/badge/Windows-x64%20%7C%20ARM64%20testing-2676b5?style=flat-square" alt="Windows"></a>
  <img src="https://img.shields.io/badge/Rust-F7843B?style=flat-square&logo=rust" alt="Rust">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-596a72?style=flat-square" alt="MIT"></a>
</p>

<p align="center"><img src="docs/assets/gallery.png" alt="HyperMedia image library" width="960" /></p>

## What it does

- **Music.** Browse your songs, albums and playlists. Queue tracks and play your local collection.
- **Videos.** Play common formats with subtitles, precise seeking and hardware acceleration where supported.
- **Pictures.** Browse photos, animated images and advanced image formats. Zoom, rotate and inspect files.
- **Convert.** Convert supported media on your PC.
- **Lightweight.** Native Rust interface, on-demand loading and optional format support.

<p align="center"><img src="docs/assets/photo-viewer.png" alt="HyperMedia photo viewer" width="960" /></p>

## Benchmarks

1080p, 60 FPS, HEVC 10-bit video. Ryzen 7 7800X3D, RTX 4070 SUPER. Early development test.

| Player | RAM | VRAM | Extra CPU work |
| --- | ---: | ---: | ---: |
| **HyperMedia** | **109 MB** | 160 MB | +75% |
| VLC | 168 MB | 216 MB | +16% |
| Screenbox | 235 MB | 195 MB | +50% |
| Windows Media Player | 251 MB | **124 MB** | **0%** |

Lower is better. Extra CPU work compares each app with the least CPU-intensive player in this test; 0% means the reference, not zero processor usage. [Test details and measurements](docs/benchmarks.md). Image-viewing comparisons with ImageGlass and Windows Photos will be added after matched testing.

## Download

Windows 11 x64 is in development testing; native ARM64 and Windows 10 compatibility are being verified. Public builds appear in [Releases](https://github.com/BDCrusher/HyperMedia/releases) once verified. Optional format support is available through [project-downloads](https://github.com/BDCrusher/project-downloads/releases).

## Build

Install Rust and the Visual Studio C++ Build Tools on Windows, then:

```powershell
cargo build --locked --release -p rf-app --bin directlook
```

See [Actions](https://github.com/BDCrusher/HyperMedia/actions) for native Windows builds and test results.

## Credits

Built on the MIT-licensed [RustyFiles](https://github.com/gelenmedya/rustyfiles) project by Özer Güzel and contributors. Third-party libraries retain their own notices. [Screenshot media credits](docs/assets/credits.md).

[License](LICENSE)
