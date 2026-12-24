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

> **Early public development.** HyperMedia is being prepared as a standalone Windows player and a potential community add-on for RustyFiles. It is not currently listed in the official add-on catalog. ARM64 and public CI builds remain experimental until verified.

<p align="center"><img src="docs/assets/lyrics-preview.png" alt="HyperMedia displaying synchronized embedded lyrics from a synthetic test file" width="900" /></p>
<p align="center"><sub>Native synchronized lyrics, shown with a synthetic test fixture.</sub></p>

## A media player that feels at home

- **Music** — browse your local library, search, queue tracks, create playlists and use the optional offline lyrics engine.
- **Video** — native and software decoding paths, playback controls, subtitles, frame stepping and hardware acceleration on supported configurations.
- **Images** — view common and advanced image formats, animated pictures and metadata; convert supported formats locally.
- **Designed for low overhead** — limited playback caches, on-demand media views, no browser renderer for the main interface, optional support downloaded only when requested.
- **One app, two experiences** — the goal is a standalone HyperMedia theme and a RustyFiles add-on that inherits the host's appearance. These modes are being integrated and tested.

## Downloads and compatibility

| Platform | Status |
| --- | --- |
| Windows 11 x64 | Local development and playback testing |
| Windows 11 ARM64 | Native build and CI validation in progress |
| Windows 10 x64 | Broader compatibility testing pending |

Official public build artifacts will be attached to tagged [GitHub releases](https://github.com/BDCrusher/HyperMedia/releases) by CI once verified. Optional codecs and the embedded lyrics engine are available separately through [project-downloads](https://github.com/BDCrusher/project-downloads/releases). The optional language model is not distributed here.

## Build from source

HyperMedia uses Rust and native Windows/GPUI rendering. On Windows, install the Rust MSVC toolchain and Visual Studio C++ Build Tools. See the build instructions and workflow as the public build pipeline is finalized.

```powershell
cargo build --locked --release -p rf-app --bin directlook
```

The current workspace retains shared RustyFiles-derived crates and historical internal binary names. A separate add-on ZIP will use `hypermedia.exe` at its root, following the [official add-on requirements](https://github.com/gelenmedya/rustyfiles/blob/main/docs/addons.md). No automatic self-updating or startup registration in add-on mode is intended.

## Credits

HyperMedia builds on the MIT-licensed [RustyFiles](https://github.com/gelenmedya/rustyfiles) project by Özer Güzel and contributors, with third-party libraries and assets credited in their respective directories. It is an independent community project, not an official release of RustyFiles. Additional dependency licenses and notices are preserved in the source tree.

## License

See [LICENSE](LICENSE) for the upstream MIT license and each component's accompanying notices for its own terms.
