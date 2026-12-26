//! Opt-in, bounded diagnostic recorder. Hot paths do nothing but read an atomic when off.
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const MAX_KEYS: usize = 256; // includes on-demand memory breakdown; still bounded
const TIMING_WINDOW: usize = 384;
static ACTIVE: AtomicU64 = AtomicU64::new(0);
static NEXT: AtomicU64 = AtomicU64::new(1);
static STATE: Mutex<Option<Capture>> = Mutex::new(None);

#[derive(Default)]
struct Metric {
    count: Option<u64>,
    gauge: Option<u64>,
    peak: Option<u64>,
    label: Option<String>,
    timings: VecDeque<u64>,
    timing_samples: u64,
    timing_total_ns: u64,
    timing_max_ns: u64,
}
struct Capture {
    id: u64,
    start: Instant,
    stop: Option<Instant>,
    metrics: BTreeMap<&'static str, Metric>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub elapsed_ms: u64,
    pub recording: bool,
    pub metrics: BTreeMap<&'static str, Value>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Value {
    #[serde(skip_serializing_if="Option::is_none")]
    pub count: Option<u64>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub gauge: Option<u64>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub peak: Option<u64>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub durations: Option<Durations>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Durations {
    pub samples: u64,
    pub window_samples: usize,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

impl Metric {
    fn export(&self) -> Value {
        let durations = (!self.timings.is_empty()).then(|| {
            let mut window: Vec<_> = self.timings.iter().copied().collect();
            window.sort_unstable();
            let at = |p: usize| window[(window.len()-1)*p/100] as f64 / 1e6;
            Durations { samples: self.timing_samples, window_samples: window.len(),
                mean_ms: self.timing_total_ns as f64 / self.timing_samples as f64 / 1e6,
                p50_ms: at(50), p95_ms: at(95), max_ms: self.timing_max_ns as f64 / 1e6 }
        });
        Value { count:self.count,gauge:self.gauge,peak:self.peak,label:self.label.clone(),durations }
    }
}

fn state() -> std::sync::MutexGuard<'static, Option<Capture>> { STATE.lock().unwrap_or_else(|p| p.into_inner()) }
fn id() -> u64 { ACTIVE.load(Ordering::Acquire) }

#[inline]
pub fn enabled() -> bool { id() != 0 }

pub fn start() -> u64 {
    let mut g=state();
    let id=NEXT.fetch_add(1,Ordering::Relaxed).max(1);
    *g=Some(Capture { id,start:Instant::now(),stop:None,metrics:BTreeMap::new() });
    ACTIVE.store(id,Ordering::Release);
    id
}

pub fn stop(capture: u64) {
    let mut g=state();
    if let Some(s)=g.as_mut().filter(|s|s.id==capture && s.stop.is_none()) {
        ACTIVE.store(0,Ordering::Release);
        s.stop=Some(Instant::now());
    }
}

pub fn snapshot(capture: u64) -> Option<Summary> {
    // Clone the small bounded samples under the lock; sorting outside avoids blocking decoder work.
    let (elapsed_ms,recording,metrics)={
        let g=state();
        let s=g.as_ref().filter(|s|s.id==capture)?;
        (s.stop.unwrap_or_else(Instant::now).duration_since(s.start).as_millis().min(u64::MAX as u128) as u64,
         s.stop.is_none(),s.metrics.iter().map(|(&k,m)|(k,Metric{
          count:m.count,gauge:m.gauge,peak:m.peak,label:m.label.clone(),timings:m.timings.clone(),
          timing_samples:m.timing_samples,timing_total_ns:m.timing_total_ns,timing_max_ns:m.timing_max_ns
         })).collect::<Vec<_>>())
    };
    Some(Summary {elapsed_ms,recording,metrics:metrics.into_iter().map(|(k,v)|(k,v.export())).collect()})
}

fn record(session: u64,key: &'static str,f: impl FnOnce(&mut Metric)) {
    if session==0 { return; }
    let mut g=state();
    let Some(s)=g.as_mut().filter(|s|s.id==session && s.stop.is_none()) else { return };
    if s.metrics.len()>=MAX_KEYS && !s.metrics.contains_key(key) { return; }
    if key.len()>72 || !key.bytes().all(|c|c.is_ascii_lowercase()||c.is_ascii_digit()||matches!(c,b'.'|b'_')) { return; }
    f(s.metrics.entry(key).or_default())
}
#[inline]
pub fn count(key: &'static str, value: u64) {
    record(id(),key,|m|m.count=Some(m.count.unwrap_or(0).saturating_add(value)))
}
#[inline]
pub fn gauge(key: &'static str,value: u64) {
    record(id(),key,|m|{ m.gauge=Some(value);m.peak=Some(m.peak.unwrap_or(0).max(value)); })
}
/// Metadata labels must be known technical tokens, never arbitrary metadata, titles, or paths.
#[inline]
pub fn label(key: &'static str,value: &str) {
    let session=id();
    if session==0 || value.len()>96 || value.is_empty() ||
        (value != "Unknown / other" && !value.bytes().all(|c|c.is_ascii_alphanumeric()||matches!(c,b' '|b'-'|b'_'|b'('|b')'|b'+'|b'.')))
    { return; }
    record(session,key,|m|if m.label.as_deref()!=Some(value){m.label=Some(value.to_owned())})
}
fn record_timing(session: u64,key: &'static str, ns: u64) {
    record(session,key,|m|{
        if m.timings.len()==TIMING_WINDOW { m.timings.pop_front(); }
        m.timings.push_back(ns);
        m.timing_samples=m.timing_samples.saturating_add(1);
        m.timing_total_ns=m.timing_total_ns.saturating_add(ns);
        m.timing_max_ns=m.timing_max_ns.max(ns);
    })
}
#[inline]
pub fn timing(key: &'static str,ns:u64) { record_timing(id(),key,ns) }

/// Ignores operations that started before recording or finished after its capture ended.
pub struct Span { session: u64, key: &'static str, start: Option<Instant> }
impl Span {
    #[inline]
    pub fn new(key: &'static str) -> Self {
        let session=id();
        Self {session,key,start:(session!=0).then(Instant::now)}
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        if let Some(start)=self.start {
            record_timing(self.session,self.key,start.elapsed().as_nanos().min(u64::MAX as u128) as u64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_epochs_limits_and_private_export() {
        count("off.count",1);
        let before=Span::new("off.timing");
        let one=start();
        drop(before);
        let previous=Span::new("old.timing");
        count("test.hits",2);
        gauge("test.bytes",5);gauge("test.bytes",3);
        label("test.decoder","Media Foundation HEVC");
        label("test.private","C:\\Users\\secret.mp4");
        for _ in 0..510 { timing("test.decode",2_000_000); }
        stop(one);
        count("test.hits",1);
        let x=snapshot(one).unwrap();
        assert!(!x.recording);
        assert_eq!(x.metrics["test.hits"].count,Some(2));
        assert_eq!(x.metrics["test.bytes"].peak,Some(5));
        assert_eq!(x.metrics["test.decode"].durations.as_ref().unwrap().window_samples,TIMING_WINDOW);
        assert_eq!(x.metrics["test.decode"].durations.as_ref().unwrap().samples,510);
        assert_eq!(x.metrics["test.decode"].durations.as_ref().unwrap().p95_ms,2.);
        assert!(!serde_json::to_string(&x).unwrap().contains("secret"));
        assert!(!x.metrics.contains_key("off.timing"));
        let two=start();
        drop(previous);
        stop(one);
        assert!(enabled());
        assert!(snapshot(one).is_none());
        assert!(!snapshot(two).unwrap().metrics.contains_key("old.timing"));
        stop(two);
    }
}

