//! On-demand diagnostics. No network, permanent settings, media names, or paths in reports.
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{h_flex, v_flex, Disableable, Selectable, Sizable};
use gpui_kit::*;
use rf_core::diagnostics as recorder;
use rf_player::diagnostics as player;
use rf_win::diagnostic_usage::{Sampler, Usage};
use serde::Serialize;
use std::io::{BufWriter, Write};
use std::path::{Component, PathBuf, Prefix};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{MediaApp, Page, view::press_button};
use crate::theme::Palette;
const USER_SECONDS: u64 = 30;
const MAX_SECONDS: u64 = 180;

// A thread may wake from park_timeout before the deadline (spurious wake/unpark).
// Recheck monotonic time so even under decode load there are no sampling bursts.
fn wait_until_sample(deadline: Instant, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        let remaining=deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return; }
        thread::park_timeout(remaining);
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section { #[default] Video, Images, Usage }

#[derive(Serialize, Default)]
struct PlaybackTotals {
    decoded_frames: u64, fed_samples: u64, cache_hits: u64, cache_misses: u64,
    cache_evictions: u64, skipped_samples: u64, decoder_restarts: u64,
    decode_ns: u64, cached_bytes: u64, max_cached_bytes_sampled: u64,
    hw_frames: u64, hw_sessions: u64, hw_declines: u64, hw_fallbacks: u64,
}

impl PlaybackTotals {
    fn delta(a: player::Snapshot, b: player::Snapshot, peak:u64) -> Self {
        macro_rules! d { ($n:ident) => { b.$n.saturating_sub(a.$n) }; }
        Self { decoded_frames:d!(decoded_frames),fed_samples:d!(fed_samples),cache_hits:d!(cache_hits),
            cache_misses:d!(cache_misses),cache_evictions:d!(cache_evictions),skipped_samples:d!(skipped_samples),
            decoder_restarts:d!(decoder_restarts),decode_ns:d!(decode_ns),cached_bytes:b.cached_bytes,max_cached_bytes_sampled:peak,
            hw_frames:d!(hw_frames),hw_sessions:d!(hw_sessions),hw_declines:d!(hw_declines),hw_fallbacks:d!(hw_fallbacks) }
    }
}

#[derive(Serialize)]
struct Report {
    schema: u32,
    app_version: &'static str,
    #[serde(flatten)] trace: recorder::Summary,
    usage: Usage,
    playback: PlaybackTotals,
    #[cfg(feature = "heap-profile")]
    heap_profile: crate::heap_profile::Snapshot,
}

struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    _observer: Task<()>,
}
impl Worker {
    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker)=&self.thread { worker.thread().unpark(); }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.request_stop();
        if let Some(worker)=self.thread.take() { let _=worker.join(); }
    }
}

#[derive(Default)]
pub(super) struct Diagnostics {
    worker: Option<Worker>,
    latest: Option<Arc<Report>>,
    series: Vec<(u64,Usage)>,
    section: Section,
}

fn open_local_report(path:PathBuf) -> std::io::Result<std::fs::File> {
    let local=matches!(path.components().next(),Some(Component::Prefix(p))
        if matches!(p.kind(),Prefix::Disk(_) | Prefix::VerbatimDisk(_)));
    if !local || !path.is_absolute() || !path.extension().is_some_and(|x|x.eq_ignore_ascii_case("jsonl")) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput,"require an absolute local .jsonl path"));
    }
    std::fs::OpenOptions::new().create_new(true).write(true).open(path)
}

const VIDEO_CADENCE_TIMINGS: &[(&str, &str)] = &[
    ("video.active_poll_wait_wall", "Playing poll wait (8 ms requested)"),
    ("video.active_poll_spacing", "Time between UI playback polls"),
    ("video.selected_picture_pts_step", "Media timestamp step of selected pictures"),
    ("video.queue_to_selection_wall", "Decoded queue to player selection"),
    ("video.bgra_worker_start_delay", "CPU conversion queue wait"),
    ("video.bgra_scale_convert", "CPU scale and color conversion"),
    ("video.bgra_completion_to_ui", "Converted pixels back to UI"),
    ("video.image_ready_to_gpui_submit", "Image ready to GPUI submission"),
    ("video.active_gpui_submit_spacing", "Time between playing image submissions"),
];

fn fmt_mib(value:Option<u64>)->String {
    value.map(|n|format!("{:.1} MiB",n as f64/1_048_576.)).unwrap_or_else(||"Unavailable".into())
}
fn fmt_pct(value:Option<f64>)->String { value.map(|n|format!("{n:.1}%")).unwrap_or_else(||"Unavailable".into()) }

impl Diagnostics {
    fn running(&self) -> bool { self.worker.is_some() && self.latest.as_ref().is_none_or(|r|r.trace.recording) }

    fn export(&self) -> Option<String> {
        #[derive(Serialize)] struct AppUsage<'a> { elapsed_ms:u64, usage:&'a Usage }
        #[derive(Serialize)] struct Share<'a> { report:&'a Report,usage_history:Vec<AppUsage<'a>> }
        let report = self.latest.as_deref()?;
        let usage_history=self.series.iter().map(|(elapsed_ms,usage)|AppUsage{elapsed_ms:*elapsed_ms,usage}).collect();
        serde_json::to_string_pretty(&Share{report,usage_history}).ok()
    }
}

impl MediaApp {
    pub(super) fn diagnostics_autostart(&mut self,cx:&mut Context<Self>) {
        let Some(path)=std::env::var_os("DIRECTLOOK_DIAGNOSTICS_OUT") else {return};
        let seconds=std::env::var("DIRECTLOOK_DIAGNOSTICS_SECONDS").ok().and_then(|s|s.parse::<u64>().ok()).unwrap_or(USER_SECONDS).clamp(2,MAX_SECONDS);
        match open_local_report(path.into()) {
            Ok(out)=> self.diagnostics_start(seconds,Some(out),cx),
            Err(_)=> log::warn!("DirectLook diagnostics output refused; use a new local .jsonl file."),
        }
    }

    fn diagnostics_start(&mut self,seconds:u64,out:Option<std::fs::File>,cx:&mut Context<Self>) {
        use futures::StreamExt;
        if self.diagnostics.running(){return;}
        self.diagnostics.worker.take();
        player::install(player::Sink{enabled:recorder::enabled,count:recorder::count,gauge:recorder::gauge,timing:recorder::timing,label:recorder::label});
        let start_counter=player::snapshot();
        let epoch=recorder::start();
        self.report_thumbnail_cache();
        self.report_memory_breakdown(cx);
        self.diagnostics.latest=None;
        self.diagnostics.series.clear();
        let stop=Arc::new(AtomicBool::new(false));
        let worker_stop=stop.clone();
        let (sender,mut receiver)=futures::channel::mpsc::unbounded::<Arc<Report>>();
        let result=thread::Builder::new().name("DirectLook diagnostics".into()).spawn(move||{
            let mut file=out.map(BufWriter::new);
            let mut sampler=Sampler::new();
            let mut peak=start_counter.cached_bytes;
            let end=Instant::now()+Duration::from_secs(seconds.clamp(2,MAX_SECONDS));
            let mut due=Instant::now();
            loop{
                wait_until_sample(due.min(end),&worker_stop);
                let finished=worker_stop.load(Ordering::Acquire)||Instant::now()>=end;
                if finished { recorder::stop(epoch); }
                let usage=sampler.sample();
                let now=player::snapshot();
                peak=peak.max(now.cached_bytes);
                // Capture requested heap before duplicating the bounded report map.
                #[cfg(feature = "heap-profile")]
                let heap_profile=crate::heap_profile::snapshot();
                let Some(trace)=recorder::snapshot(epoch) else { break };
                let report=Arc::new(Report{schema:1,app_version:env!("CARGO_PKG_VERSION"),trace,usage,playback:PlaybackTotals::delta(start_counter,now,peak),#[cfg(feature = "heap-profile")] heap_profile});
                if let Some(dest)=file.as_mut(){
                    let written=serde_json::to_writer(&mut *dest,report.as_ref()).is_ok()
                        && dest.write_all(b"\n").is_ok()&&dest.flush().is_ok();
                    if !written { file=None;log::warn!("DirectLook diagnostics output write failed."); }
                }
                if sender.unbounded_send(report).is_err()||finished {break;}
                // Do not catch up missed ticks: sampling itself takes time.
                due=Instant::now()+Duration::from_secs(1);
            }
            recorder::stop(epoch);
        });
        match result {
            Err(_) => { recorder::stop(epoch);self.message=Some("Couldn't start Diagnostics.".into()); }
            Ok(thread) => {
                let observer=cx.spawn(async move |this,cx|{
                    while let Some(report)=receiver.next().await {
                        if this.update(cx,|app,cx|{
                            if app.diagnostics.series.len()>=MAX_SECONDS as usize+4 { app.diagnostics.series.remove(0); }
                            app.diagnostics.series.push((report.trace.elapsed_ms,report.usage));
                            app.diagnostics.latest=Some(report);
                            app.report_memory_breakdown(cx);
                            if app.page==Page::Settings && !app.expanded { cx.notify(); }
                        }).is_err(){break;}
                    }
                });
                self.diagnostics.worker=Some(Worker{stop,thread:Some(thread),_observer:observer});
            }
        }
        cx.notify();
    }

    fn report_memory_breakdown(&self,cx:&App) {
        if !recorder::enabled(){return}
        let photo=self.photo.as_ref().and_then(|(_,photo)|match photo {
            super::Photo::Ready(image)=>Some(image),super::Photo::Loading(image)=>image.as_ref(),super::Photo::Failed=>None});
        self.photo_view.report_memory_metrics(photo);
        self.report_thumbnail_cache();
        if let Some(media)=&self.media{media.read(cx).report_memory_metrics();}
        else {
            for key in ["memory.container_sample_tables_heap_bytes","memory.audio_packet_index_heap_bytes","memory.video_presentation_index_heap_bytes",
                "memory.video_queue_cpu_referenced_bytes","memory.video_queue_metadata_heap_bytes","memory.video_current_cpu_referenced_bytes",
                "memory.video_visual_current_pixels_bytes","memory.video_visual_previous_pixels_bytes","memory.music_cover_pixels_bytes",
                "memory.music_backdrop_pixels_bytes","memory.music_waveform_heap_bytes","memory.native_decode_order_heap_bytes"] {
                recorder::gauge(key,0);
            }
        }
    }

    pub(super) fn diagnostics_settings(&self,p:Palette,cx:&mut Context<Self>)->Div {
        let d=&self.diagnostics;
        let status=if d.running() {
            let secs=d.latest.as_ref().map_or(0,|r|r.trace.elapsed_ms/1000);
            format!("Recording · {secs}s")
        } else if let Some(r)=&d.latest {
            format!("Recorded {:.1}s",r.trace.elapsed_ms as f64/1000.)
        } else { "Off".into() };
        let line=|name:&str,value:String| h_flex().w_full().justify_between().items_center().flex_wrap().gap_2()
            .child(div().text_sm().child(name.to_owned()))
            .child(div().text_sm().text_color(p.text_secondary).child(value));
        let mut details=v_flex().gap_2();
        if let Some(r)=&d.latest {
            match d.section {
                Section::Usage=>{
                    let u=&r.usage;
                    details=details.child(line("CPU (% of one logical core)",fmt_pct(u.cpu_percent_one_logical_core)))
                        .child(line("Private commit",fmt_mib(u.private_commit_bytes)))
                        .child(line("Total RAM (physical working set)",fmt_mib(u.working_set_bytes)))
                        .child(line("Private RAM",fmt_mib(u.private_working_set_bytes)))
                        .child(line("Peak total RAM",fmt_mib(u.peak_working_set_bytes)))
                        .child(line("Shared commit",fmt_mib(u.shared_commit_bytes)))
                        .child(line("Dedicated GPU memory",fmt_mib(u.gpu_dedicated_bytes)))
                        .child(line("Shared GPU memory",fmt_mib(u.gpu_shared_bytes)))
                        .child(line("GPU video decode / 3D / copy",format!("{} / {} / {}",fmt_pct(u.gpu_decode_percent),fmt_pct(u.gpu_3d_percent),fmt_pct(u.gpu_copy_percent))))
                        .child(line("Samples in report",d.series.len().to_string()));
                    #[cfg(feature = "heap-profile")]
                    {
                        details=details.child(line("Rust heap: live requested",fmt_mib(Some(r.heap_profile.live_requested_bytes))))
                            .child(line("Rust heap: lifetime peak requested",fmt_mib(Some(r.heap_profile.lifetime_peak_requested_bytes))))
                            .child(line("Live Rust allocations",r.heap_profile.live_allocations.to_string()))
                            .child(div().text_xs().text_color(p.text_secondary).child("Profiling build only: requested Rust heap bytes exclude Windows, driver allocations, allocator overhead, and GPU memory. Allocation counting affects timing; compare clean builds separately."));
                    }
                    for (key,title) in [("memory.container_sample_tables_heap_bytes","Container sample tables"),
                       ("memory.audio_packet_index_heap_bytes","Audio packet index"),
                       ("memory.video_presentation_index_heap_bytes","Video timestamp index"),
                       ("memory.native_decode_order_heap_bytes","Native decode order index"),
                       ("memory.video_queue_cpu_referenced_bytes","Queued CPU frame pixels"),
                       ("memory.video_current_cpu_referenced_bytes","Current CPU frame pixels"),
                       ("memory.video_visual_current_pixels_bytes","Current video render pixels"),
                       ("memory.photo_retained_unique_pixels_bytes","Photo pixels (unique retained)"),
                       ("thumb.cache_cpu_pixel_bytes","Library thumbnail pixels"),
                       ("memory.music_cover_pixels_bytes","Music cover pixels"),
                       ("memory.music_backdrop_pixels_bytes","Music background pixels"),
                       ("memory.music_waveform_heap_bytes","Music waveform")] {
                        if let Some(bytes)=r.trace.metrics.get(key).and_then(|m|m.gauge) {
                            details=details.child(line(title,fmt_mib(Some(bytes))));
                        }
                    }
                    details=details.child(div().text_xs().text_color(p.text_secondary).child("Component figures are requested heap or referenced pixel bytes (some references may share allocations). Do not sum these as process RAM."));
                    let recent:Vec<_>=d.series.iter().rev().take(8).filter_map(|(_,u)|u.cpu_percent_one_logical_core).collect();
                    if !recent.is_empty(){
                        let mean=recent.iter().sum::<f64>()/recent.len() as f64;
                        let high=recent.into_iter().fold(0.0f64,f64::max);
                        details=details.child(line("Recent CPU average / peak",format!("{mean:.1}% / {high:.1}%")));
                    }
                    details=details.child(div().text_xs().text_color(p.text_secondary).child("CPU is normalized to one logical core. GPU engine figures are the busiest matching engine, not total GPU usage."));
                }
                Section::Video=>{
                    let stats=&r.playback;
                    let counter = |key: &str| r.trace.metrics.get(key).and_then(|m| m.count).unwrap_or(0);
                    let timing = |key: &str| r.trace.metrics.get(key).and_then(|m| m.durations.as_ref())
                        .map(|m| format!("{:.1} / {:.1} ms ({} samples)", m.p50_ms, m.p95_ms, m.samples));
                    let wall = counter("video.clock_continuous_wall_ns");
                    if wall > 0 {
                        let game_clock = 100.0 * counter("video.clock_continuous_media_ns") as f64 / wall as f64;
                        details=details.child(line("Media clock vs wall time",format!("{game_clock:.0}% over {:.1}s of sampled playback",wall as f64/1e9)));
                    }
                    for (key, title) in VIDEO_CADENCE_TIMINGS {
                        if let Some(value)=timing(key) { details=details.child(line(title,value)); }
                    }
                    let polls=counter("video.active_polls");
                    if polls > 0 {
                        details=details.child(line("Active polls / no picture / same picture",format!("{polls} / {} / {}",
                            counter("video.active_polls_no_picture"),counter("video.active_polls_same_picture"))));
                        let foreground=counter("video.playing_polls_foreground");
                        let background=counter("video.playing_polls_background");
                        if foreground+background > 0 {
                            details=details.child(line("Playing polls: foreground / background",format!("{foreground} / {background}")));
                        }
                        details=details.child(line("Selected for conversion / ready / submitted to GPUI",format!("{} / {} / {}",
                            counter("video.selected_for_conversion"),counter("video.images_ready"),counter("video.images_submitted_to_gpui"))));
                    }
                    details=details.child(line("Decoded pictures / hardware outputs",format!("{} / {}",stats.decoded_frames,stats.hw_frames)))
                        .child(line("Decoded frame cache (current / sampled peak)",format!("{} / {}",fmt_mib(Some(stats.cached_bytes)),fmt_mib(Some(stats.max_cached_bytes_sampled)))))
                        .child(line("Decoder cache hits / misses / evictions",format!("{} / {} / {}",stats.cache_hits,stats.cache_misses,stats.cache_evictions)))
                        .child(line("Hardware declines / fallbacks",format!("{} / {}",stats.hw_declines,stats.hw_fallbacks)))
                        .child(div().text_xs().text_color(p.text_secondary).child("Timing rows show median / P95. GPUI submission means the app received an image, not that the monitor displayed it. A normal media clock with slow polls points to scheduling rather than the playback clock."));
                }
                Section::Images=>{}
            }
            if d.section != Section::Usage {
                let match_key=|key:&&str| match d.section {
                    Section::Video=> (key.starts_with("video.")||key.starts_with("audio."))
                        && !VIDEO_CADENCE_TIMINGS.iter().any(|(k,_)|k==key)
                        && !matches!(*key,"video.clock_continuous_wall_ns" | "video.clock_continuous_media_ns"
                            | "video.active_polls" | "video.active_polls_no_picture" | "video.active_polls_same_picture"
                            | "video.playing_polls_foreground" | "video.playing_polls_background"
                            | "video.selected_for_conversion" | "video.images_ready" | "video.images_submitted_to_gpui"),
                    Section::Images=>key.starts_with("thumb.")||key.starts_with("image.")||key.starts_with("catalog."),
                    Section::Usage=>false,
                };
                let metrics=r.trace.metrics.iter().filter(|(key,_)|match_key(key));
                let mut seen=0;
                for (key,m) in metrics {
                    let value=if let Some(t)=&m.durations {
                        format!("{:.2} ms median · {:.2} ms P95 · {} samples",t.p50_ms,t.p95_ms,t.samples)
                    } else if let Some(label)=&m.label {label.clone()}
                    else if let Some(g)=m.gauge {
                        if key.contains("bytes"){format!("{} (peak {})",fmt_mib(Some(g)),fmt_mib(m.peak))}
                        else {format!("{g} (peak {})",m.peak.unwrap_or(g))}
                    } else {m.count.unwrap_or(0).to_string()};
                    if seen < 32 {
                        let pretty=key.replace('.', " · ").replace('_'," ");
                        details=details.child(line(&pretty,value));
                    }
                    seen+=1;
                }
                if seen==0 { details=details.child(div().text_xs().text_color(p.text_secondary).child("No events for this view yet. Use media while recording.")); }
                if seen>32 { details=details.child(line("Additional metrics in copied report",(seen-32).to_string())); }
            }
        } else {
            details=details.child(div().text_sm().text_color(p.text_secondary).child("Start recording, then play a video or browse images. Return here to copy the report."));
        }
        v_flex().gap_2()
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Diagnostics"))
            .child(v_flex().w_full().gap_3().p_3().rounded(px(5.))
                .border_1().border_color(p.border).bg(p.tile_bg)
                .child(h_flex().w_full().gap_2().items_center().justify_between().flex_wrap()
                    .child(div().text_sm().text_color(p.text_secondary).child(status))
                    .child(h_flex().gap_1().flex_wrap()
                        .child(press_button("diagnostics-toggle",self,cx).small().ghost()
                            .label(if d.running(){"Stop recording"}else{"Record 30 s"})
                            .on_click(cx.listener(|app,_,_,cx| {
                                if app.diagnostics.running(){if let Some(worker)=&app.diagnostics.worker{worker.request_stop();}}
                                else {app.diagnostics_start(USER_SECONDS,None,cx);}
                            })))
                        .child(press_button("diagnostics-copy",self,cx).small().ghost()
                            .label("Copy report").disabled(d.latest.is_none())
                            .on_click(cx.listener(|app,_,_,cx|if let Some(json)=app.diagnostics.export(){
                                cx.write_to_clipboard(ClipboardItem::new_string(json));
                                app.message=Some("Diagnostic report copied.".into());cx.notify();
                            })))))
                .child(div().text_xs().text_color(p.text_secondary).child("Only collects while recording. Reports contain no file names or paths and are never sent automatically."))
                .child(h_flex().gap_1().flex_wrap().children([
                    ("diag-view-video","Video",Section::Video),
                    ("diag-view-images","Images & thumbnails",Section::Images),
                    ("diag-view-usage","Usage",Section::Usage)
                ].into_iter().map(|(id,label,section)|press_button(id,self,cx).small().ghost().label(label).selected(d.section==section)
                .on_click(cx.listener(move|app,_,_,cx|{app.diagnostics.section=section;cx.notify();})))))
                .child(details))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn early_unparks_do_not_trigger_samples() {
        use super::{thread, AtomicBool, Ordering, Instant, Duration};
        let stop=AtomicBool::new(false);
        let now=Instant::now();
        let deadline=now+Duration::from_millis(45);
        thread::current().unpark();
        super::wait_until_sample(deadline,&stop);
        assert!(Instant::now()>=deadline);
        stop.store(true,Ordering::Release);
        super::wait_until_sample(Instant::now()+Duration::from_secs(60),&stop);
    }
    #[test]
    fn refuses_nonlocal_output_or_nonreport_extensions() {
        assert!(super::open_local_report("relative.jsonl".into()).is_err());
        assert!(super::open_local_report(r"\\example.invalid\share\score.jsonl".into()).is_err());
        assert!(super::open_local_report(r"C:\NotADiagnosticReport.txt".into()).is_err());
    }

    #[test]
    fn cumulative_decoder_totals_do_not_count_work_before_capture() {
        let a=super::player::Snapshot{decoded_frames:50,cached_bytes:125,..Default::default()};
        let b=super::player::Snapshot{decoded_frames:60,cached_bytes:75,..Default::default()};
        let v=super::PlaybackTotals::delta(a,b,125);
        assert_eq!(v.decoded_frames,10);
        assert_eq!(v.cached_bytes,75);
        assert_eq!(v.max_cached_bytes_sampled,125);
    }
}

