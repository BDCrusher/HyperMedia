<p align="center">
  <img src="docs/assets/hypermedia.svg" alt="HyperMedia logo" width="112" />
</p>
<h1 align="center">HyperMedia</h1>
<p align="center"><strong>Your music, videos and photos. One native player.</strong><br/>Fast playback, a compact library and an interface that stays out of the way.</p>
<p align="center">
  <a href="https://github.com/BDCrusher/HyperMedia/actions"><img src="https://img.shields.io/badge/Windows-x64%20%7C%20ARM64%20in%20development-2676b5?style=flat-square" alt="Windows"></a>
  <img src="https://img.shields.io/badge/built%20with-Rust-F7843B?style=flat-square&logo=rust" alt="Rust">
  <a href="LICENSE"><img src="https://img.shields.io/badge/source-MIT-596a72?style=flat-square" alt="MIT source"></a>
</p>

> **Early public development.** Windows x64 and ARM64 public builds are being validated.

## A media player that feels at home

- **Music** — browse your local library, search, queue tracks, create playlists.
- **Video** — native and software decoding paths, playback controls, subtitles, frame stepping and hardware acceleration on supported configurations.
- **Images** — view common and advanced image formats, animated pictures and metadata; convert supported formats locally.
- **Designed for low overhead** — limited playback caches, on-demand media views, no browser renderer for the main interface, optional support downloaded only when requested.

## Benchmarks

An early matched development test: 1080p60 HEVC Main 10 video on a Ryzen 7 7800X3D and RTX 4070 SUPER (two verified playback trials per app).

| Player | RAM ↓ | VRAM ↓ | CPU work ↓ |
| --- | ---: | ---: | ---: |
| **HyperMedia** | **109 MB** | 160 MB | 1.75× |
| VLC | 168 MB | 216 MB | 1.16× |
| Screenbox | 235 MB | 195 MB | 1.50× |
| Windows Media Player | 251 MB | **124 MB** | **1.00×** |

Lower is better. CPU work is relative to the lowest measured player (1×); memory is shown in binary MB (MiB). One development test, not a universal comparison. [Full methodology and trial measurements](docs/benchmarks.md).

## Downloads and compatibility

| Platform | Status |
| --- | --- |
| Windows 11 x64 | Local development and playback testing |
| Windows 11 ARM64 | Native build and CI validation in progress |
| Windows 10 x64 | Broader compatibility testing pending |

Official public build artifacts will be attached to tagged [GitHub releases](https://github.com/BDCrusher/HyperMedia/releases) by CI once verified. Optional format support is available separately through [project-downloads](https://github.com/BDCrusher/project-downloads/releases).

## Build from source

HyperMedia uses Rust and native Windows/GPUI rendering. On Windows, install the Rust MSVC toolchain and Visual Studio C++ Build Tools. See the build instructions and workflow as the public build pipeline is finalized.

```powershell
cargo build --locked --release -p rf-app --bin directlook
```

The current workspace retains shared RustyFiles-derived crates and historical internal binary names. The public ZIP will contain `hypermedia.exe` at its root.

## Credits

HyperMedia builds on the MIT-licensed [RustyFiles](https://github.com/gelenmedya/rustyfiles) project by Özer Güzel and contributors, with third-party libraries and assets credited in their respective directories. Additional dependency licenses and notices are preserved in the source tree.

## License

See [LICENSE](LICENSE) for the upstream MIT license and each component's accompanying notices for its own terms.




