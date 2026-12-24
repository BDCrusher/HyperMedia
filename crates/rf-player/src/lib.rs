//! Önizleme için saf Rust oynatıcı: FilmCraft çözücüleriyle açma ve çözme, ses çıkışı, video çizimi.

mod audio_out;
mod clock;
mod convert;
pub mod diagnostics;
mod player;
mod present;
mod presentation;
mod source;
mod resource_cache;
pub use resource_cache::available_memory;
pub mod network_http;
mod stream;
mod tempo;

pub use audio_out::{AudioSink, NullSink, wasapi_sink, wasapi_sink_event};
pub use clock::Clock;
pub use convert::to_bgra;
pub use player::{Player, PlayerState};
pub use presentation::{FrameCapture, Presentation, PresentationFrame};
#[cfg(windows)]
pub use presentation::{NativeVideoPlanes, VideoSurface, VideoSurfaceResource, VideoSurfaceSource};
pub use present::{Presenter, render_offscreen};
pub use filmcraft_media::{AUDIO_EXTENSIONS, VIDEO_EXTENSIONS};
pub use source::{Frame, Media, Planes, can_open, open, with_preview_stop};
pub use stream::{HttpReader, head as stream_head, open_stream};

pub use stream::{open_network_stream, open_random_access, HlsPlaylist};
#[cfg(target_os = "windows")]
pub mod adaptive;

#[cfg(windows)]
#[allow(dead_code)]
mod annexb;
#[cfg(windows)]
#[allow(dead_code)]
mod biplanar;
#[cfg(windows)]
#[allow(dead_code)]
mod media_foundation;
#[cfg(windows)]
pub use media_foundation::configure_test_device;
#[cfg(windows)]
mod local_p010;
#[cfg(windows)]
pub use local_p010::LocalP010;
