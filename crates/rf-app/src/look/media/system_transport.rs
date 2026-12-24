//! Per-window Windows Now Playing and hardware media-key commands.
use std::{path::PathBuf, sync::Mutex, time::{Duration, Instant}};
use futures::{StreamExt, channel::mpsc};
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Media::{
        MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
        SystemMediaTransportControls as Controls, SystemMediaTransportControlsButton as Button,
        SystemMediaTransportControlsButtonPressedEventArgs as ButtonEvent,
        SystemMediaTransportControlsTimelineProperties as Timeline,
    },
    Win32::{Foundation::HWND, System::WinRT::ISystemMediaTransportControlsInterop},
    core::{HSTRING, factory},
};

use super::{FileKind, MediaApp, Repeat, file_kind};

enum Action { Button(Button), Seek(f64) }

pub(super) struct Session {
    controls: Controls,
    button_token: i64,
    seek_token: Option<i64>,
    _reception: Task<()>,
    track: Option<(PathBuf, String, String)>,
    buttons: (bool, bool),
    playback: MediaPlaybackStatus,
    last_timeline: Option<(Instant, f64)>,
    rate: f64,
}

impl Session {
    fn start(window: &Window, cx: &mut Context<MediaApp>) -> anyhow::Result<Self> {
        let handle = HasWindowHandle::window_handle(window).map_err(|err| anyhow::anyhow!("window handle: {err:?}"))?;
        let RawWindowHandle::Win32(raw) = handle.as_raw() else { anyhow::bail!("not a Windows window") };
        // SAFETY: GPUI owns a live Win32 HWND for this window; the interface only binds an OS media session.
        let controls: Controls = unsafe {
            factory::<Controls, ISystemMediaTransportControlsInterop>()?.GetForWindow(HWND(raw.hwnd.get() as _))?
        };
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsStopEnabled(true)?;
        let (sender, mut receiver) = mpsc::channel(16);
        let buttons = Mutex::new(sender.clone());
        let button_token = controls.ButtonPressed(&TypedEventHandler::<Controls, ButtonEvent>::new(move |_, event| {
            if let Some(event) = event.as_ref() && let Ok(button) = event.Button() && let Ok(mut sender) = buttons.lock() {
                let _ = sender.try_send(Action::Button(button));
            }
            Ok(())
        }))?;
        let seeks = Mutex::new(sender);
        let seek_token = controls.PlaybackPositionChangeRequested(&TypedEventHandler::<Controls, PlaybackPositionChangeRequestedEventArgs>::new(move |_, event| {
            if let Some(event) = event.as_ref() && let Ok(at) = event.RequestedPlaybackPosition() && let Ok(mut sender) = seeks.lock() {
                let _ = sender.try_send(Action::Seek(at.Duration as f64 / 10_000_000.));
            }
            Ok(())
        })).ok();
        let reception = cx.spawn(async move |this, cx| {
            while let Some(action) = receiver.next().await {
                if this.update(cx, |app, cx| {
                    let status = app.status(cx);
                    match action {
                        Action::Button(Button::Play) if !status.playing => app.toggle_play(cx),
                        Action::Button(Button::Pause) if status.playing => app.toggle_play(cx),
                        Action::Button(Button::Stop) => {
                            if status.playing { app.toggle_play(cx); }
                            app.seek(0., cx);
                        }
                        Action::Button(Button::Previous) => app.advance(-1, false, cx),
                        Action::Button(Button::Next) => app.advance(1, false, cx),
                        Action::Seek(seconds) if status.duration > 0. => app.seek(seconds / status.duration, cx),
                        _ => {}
                    }
                }).is_err() { break; }
            }
        });
        Ok(Self { controls, button_token, seek_token, _reception: reception,
            track: None, buttons: (false, false), playback: MediaPlaybackStatus::Closed, last_timeline: None, rate: 1. })
    }

    fn update(&mut self, track: Option<(PathBuf, String, String)>, status: rf_player::PlayerState, buttons: (bool, bool), rate: f64) {
        let changed = self.track != track;
        if changed {
            self.track = track;
            let _ = self.controls.SetIsEnabled(self.track.is_some());
            if let Some((path, title, artist)) = &self.track
                && let Ok(display) = self.controls.DisplayUpdater()
            {
                let _ = display.ClearAll();
                if file_kind(path) == FileKind::Music {
                    let _ = display.SetType(MediaPlaybackType::Music);
                    if let Ok(music) = display.MusicProperties() {
                        let _ = music.SetTitle(&HSTRING::from(title));
                        let _ = music.SetArtist(&HSTRING::from(artist));
                    }
                } else {
                    let _ = display.SetType(MediaPlaybackType::Video);
                    if let Ok(video) = display.VideoProperties() { let _ = video.SetTitle(&HSTRING::from(title)); }
                }
                let _ = display.Update();
            }
        }
        if self.buttons != buttons {
            self.buttons = buttons;
            let _ = self.controls.SetIsPreviousEnabled(buttons.0);
            let _ = self.controls.SetIsNextEnabled(buttons.1);
        }
        if self.rate != rate {
            self.rate = rate;
            let _ = self.controls.SetPlaybackRate(rate);
        }
        let playback = if self.track.is_none() { MediaPlaybackStatus::Closed }
        else if status.playing { MediaPlaybackStatus::Playing }
        else { MediaPlaybackStatus::Paused };
        let status_changed = self.playback != playback;
        if status_changed {
            self.playback = playback;
            let _ = self.controls.SetPlaybackStatus(playback);
        }
        let now = Instant::now();
        let position = status.position.clamp(0., status.duration.max(0.));
        if status.duration > 0. && (changed || status_changed
            || timeline_due(self.last_timeline, now, position, status.playing))
            && let Ok(timeline) = Timeline::new()
        {
            self.last_timeline = Some((now, position));
            let time = |seconds: f64| TimeSpan { Duration: (seconds * 10_000_000.) as i64 };
            let _ = timeline.SetStartTime(time(0.));
            let _ = timeline.SetMinSeekTime(time(0.));
            let _ = timeline.SetEndTime(time(status.duration));
            let _ = timeline.SetMaxSeekTime(time(status.duration));
            let _ = timeline.SetPosition(time(position));
            let _ = self.controls.UpdateTimelineProperties(&timeline);
        }
    }
}

// A paused timeline may render once per seek and then stop rendering. Do not
// suppress that single position update just because a pause was just reported.
fn timeline_due(last: Option<(Instant, f64)>, now: Instant, position: f64, playing: bool) -> bool {
    last.is_none_or(|(at, previous)| {
        now.saturating_duration_since(at) >= Duration::from_secs(1)
            || !playing && (position - previous).abs() >= 0.005
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn paused_jump_updates_before_the_regular_playback_interval() {
        let t = std::time::Instant::now();
        let later = t + std::time::Duration::from_millis(20);
        assert!(super::timeline_due(Some((t, 0.25)), later, 2.0, false));
        assert!(!super::timeline_due(Some((t, 0.25)), later, 2.0, true));
        assert!(!super::timeline_due(Some((t, 2.0)), later, 2.0, false));
        assert!(super::timeline_due(None, later, 0.0, false));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.controls.SetIsEnabled(false);
        let _ = self.controls.RemoveButtonPressed(self.button_token);
        if let Some(token) = self.seek_token { let _ = self.controls.RemovePlaybackPositionChangeRequested(token); }
    }
}

impl MediaApp {
    pub(super) fn update_system_transport(&mut self, window: &Window, cx: &mut Context<Self>) {
        let status = self.status(cx);
        if self.system_transport.is_none() && self.current.is_some() && status.duration > 0.
            && self.transport_attempt.is_none_or(|at| at.elapsed() >= Duration::from_secs(8))
        {
            self.transport_attempt = Some(Instant::now());
            match Session::start(window, cx) {
                Ok(session) => {
                    log::debug!("DirectLook Windows Now Playing connected");
                    self.system_transport = Some(session);
                }
                Err(err) => log::debug!("Windows Now Playing unavailable: {err:#}"),
            }
        }
        if self.system_transport.is_none() { return; }
        let track = self.current.as_ref().filter(|_| status.duration > 0.).map(|path| {
            let (title, artist) = if file_kind(path) == FileKind::Music {
                self.now_playing_text(cx)
            } else {
                (crate::look::viewers::file_name(path), String::new())
            };
            (path.clone(), title, artist)
        });
        let repeat_all = self.repeat == Repeat::All && self.order.len() > 1;
        let buttons = (self.cursor > 0 || repeat_all, self.cursor + 1 < self.order.len() || repeat_all);
        if let Some(session) = &mut self.system_transport { session.update(track, status, buttons, self.playback.speed.unwrap_or(1.)); }
    }
}
