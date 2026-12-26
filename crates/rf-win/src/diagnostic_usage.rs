//! Lightweight, opt-in diagnostics for this process. No filenames, Shell queries or child processes.
//!
//! CPU is expressed as a percentage of one logical core and may exceed 100%. GPU memory is the sum
//! of this PID's adapter instances; engine rates are the busiest matching engine, not GPU-wide rates.

use std::{mem::size_of, ptr, time::Instant};
use windows::Win32::{
    Foundation::FILETIME,
    System::{
        ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
        },
        Threading::{GetCurrentProcess, GetProcessTimes},
    },
};

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct Usage {
    pub cpu_percent_one_logical_core: Option<f64>,
    pub private_commit_bytes: Option<u64>,
    pub working_set_bytes: Option<u64>,
    pub private_working_set_bytes: Option<u64>,
    pub peak_working_set_bytes: Option<u64>,
    pub shared_commit_bytes: Option<u64>,
    pub gpu_dedicated_bytes: Option<u64>,
    pub gpu_shared_bytes: Option<u64>,
    pub gpu_decode_percent: Option<f64>,
    pub gpu_3d_percent: Option<f64>,
    pub gpu_copy_percent: Option<f64>,
}

/// Create only when recording begins. All samples are synchronous; use a background worker.
pub struct Sampler {
    previous_cpu: Option<(Instant, u64)>,
    gpu: Option<GpuQuery>,
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Sampler {
    pub fn new() -> Self {
        Self {
            previous_cpu: read_cpu(),
            gpu: GpuQuery::new(std::process::id()),
        }
    }

    pub fn sample(&mut self) -> Usage {
        let mut usage = Usage::default();
        if let Some(current) = read_cpu() {
            let previous = self.previous_cpu.replace(current);
            usage.cpu_percent_one_logical_core = previous.and_then(|p| cpu_percent(p, current));
        }
        if let Some(memory)=read_memory_extended() {
            usage.private_commit_bytes=Some(memory.PrivateUsage as u64);
            usage.working_set_bytes=Some(memory.WorkingSetSize as u64);
            usage.private_working_set_bytes=Some(memory.PrivateWorkingSetSize as u64);
            usage.peak_working_set_bytes=Some(memory.PeakWorkingSetSize as u64);
            usage.shared_commit_bytes=Some(memory.SharedCommitUsage);
        } else if let Some(memory) = read_memory() {
            usage.peak_working_set_bytes=Some(memory.PeakWorkingSetSize as u64);
            usage.private_commit_bytes = Some(memory.PrivateUsage as u64);
            usage.working_set_bytes = Some(memory.WorkingSetSize as u64);
        }
        if let Some(gpu) = &mut self.gpu {
            gpu.sample(&mut usage);
        }
        usage
    }
}

fn ticks(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

fn read_cpu() -> Option<(Instant, u64)> {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: the pseudo-handle names this process; Windows writes the four initialized values.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }
    .ok()?;
    Some((Instant::now(), ticks(kernel).saturating_add(ticks(user))))
}

fn cpu_percent(previous: (Instant, u64), now: (Instant, u64)) -> Option<f64> {
    let secs = now.0.checked_duration_since(previous.0)?.as_secs_f64();
    if secs < 0.015 {
        return None;
    }
    Some(now.1.checked_sub(previous.1)? as f64 / 100_000.0 / secs)
}

fn read_memory_extended()->Option<PROCESS_MEMORY_COUNTERS_EX2>{
    let cb=size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
    let mut memory=PROCESS_MEMORY_COUNTERS_EX2{cb,..Default::default()};
    // EX2 has the same ABI prefix; older Windows can decline, reported as unavailable.
    unsafe{GetProcessMemoryInfo(GetCurrentProcess(),ptr::from_mut(&mut memory).cast::<PROCESS_MEMORY_COUNTERS>(),cb)}.ok()?;
    Some(memory)
}
fn read_memory() -> Option<PROCESS_MEMORY_COUNTERS_EX> {
    let cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb,
        ..Default::default()
    };
    // SAFETY: EX begins with the original ABI prefix; cb tells Windows how large the allocation is.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            ptr::from_mut(&mut memory).cast::<PROCESS_MEMORY_COUNTERS>(),
            cb,
        )
    }
    .ok()?;
    Some(memory)
}

const MORE_DATA: u32 = 0x8000_07d2;
const FORMAT_DOUBLE: u32 = 0x0000_0200;
const FORMAT_LARGE: u32 = 0x0000_0400;
const MAX_BUFFER_BYTES: u32 = 1024 * 1024;

// PDH's opaque query/counter handles are pointer-width values. A query is uniquely owned here;
// its counters are invalidated when the query closes. No global registration is required.
#[link(name = "pdh")]
unsafe extern "system" {
    fn PdhOpenQueryW(source: *const u16, user: usize, query: *mut usize) -> u32;
    fn PdhAddEnglishCounterW(
        query: usize,
        path: *const u16,
        user: usize,
        counter: *mut usize,
    ) -> u32;
    fn PdhCollectQueryData(query: usize) -> u32;
    fn PdhGetFormattedCounterArrayW(
        counter: usize,
        format: u32,
        size: *mut u32,
        items: *mut u32,
        buffer: *mut Item,
    ) -> u32;
    fn PdhCloseQuery(query: usize) -> u32;
}

#[repr(C)]
union CounterValue {
    wide: i64,
    float: f64,
}

#[repr(C)]
struct Formatted {
    status: u32,
    value: CounterValue,
}

#[repr(C)]
struct Item {
    name: *const u16,
    value: Formatted,
}

struct GpuQuery {
    query: usize,
    dedicated: usize,
    shared: usize,
    engine: usize,
    pid_prefix: Vec<u16>,
    buffer: Vec<u64>,
}

impl GpuQuery {
    fn new(pid: u32) -> Option<Self> {
        let mut query = 0;
        // SAFETY: null requests the local, live data source; output handle is writable.
        if unsafe { PdhOpenQueryW(ptr::null(), 0, &mut query) } != 0 || query == 0 {
            return None;
        }
        let prefix = format!("pid_{pid}_");
        let mut result = Self {
            query,
            dedicated: 0,
            shared: 0,
            engine: 0,
            pid_prefix: prefix.encode_utf16().collect(),
            buffer: Vec::new(),
        };
        // English counter names work with Windows display languages. Scope the wildcard to our PID
        // in the query itself, and independently validate every returned name before using it.
        result.dedicated = result.add(&format!(r"\GPU Process Memory({prefix}*)\Dedicated Usage"));
        result.shared = result.add(&format!(r"\GPU Process Memory({prefix}*)\Shared Usage"));
        result.engine = result.add(&format!(r"\GPU Engine({prefix}*)\Utilization Percentage"));
        (result.dedicated != 0 || result.shared != 0 || result.engine != 0).then_some(result)
    }

    fn add(&self, path: &str) -> usize {
        let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut counter = 0;
        // SAFETY: valid query and NUL-terminated string; output handle is writable.
        (unsafe { PdhAddEnglishCounterW(self.query, path.as_ptr(), 0, &mut counter) } == 0)
            .then_some(counter)
            .unwrap_or(0)
    }

    fn sample(&mut self, into: &mut Usage) {
        // SAFETY: the query remains live and only this mutable sampler collects it.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return;
        }
        into.gpu_dedicated_bytes = self.sum_bytes(self.dedicated);
        into.gpu_shared_bytes = self.sum_bytes(self.shared);
        if let Some((decode, draw, copy)) = self.engine_rates() {
            into.gpu_decode_percent = decode;
            into.gpu_3d_percent = draw;
            into.gpu_copy_percent = copy;
        }
    }

    fn sum_bytes(&mut self, counter: usize) -> Option<u64> {
        let mut total = None::<u64>;
        self.for_counter(counter, FORMAT_LARGE, |_, value| {
            // SAFETY: the query requested PDH_FMT_LARGE and the item status is valid.
            if let Ok(bytes) = u64::try_from(unsafe { value.wide }) {
                total = Some(total.unwrap_or(0).saturating_add(bytes));
            }
        });
        total
    }

    fn engine_rates(&mut self) -> Option<(Option<f64>, Option<f64>, Option<f64>)> {
        let (mut decode, mut draw, mut copy) = (None::<f64>, None::<f64>, None::<f64>);
        self.for_counter(self.engine, FORMAT_DOUBLE, |name, value| {
            // SAFETY: the query requested PDH_FMT_DOUBLE and the item status is valid.
            let pct = unsafe { value.float };
            if !pct.is_finite() || pct < 0.0 {
                return;
            }
            let dest = match engine_kind(name) {
                Some(Engine::Decode) => &mut decode,
                Some(Engine::Draw) => &mut draw,
                Some(Engine::Copy) => &mut copy,
                None => return,
            };
            *dest = Some(dest.unwrap_or(0.0).max(pct));
        });
        (decode.is_some() || draw.is_some() || copy.is_some()).then_some((decode, draw, copy))
    }

    fn for_counter(
        &mut self,
        counter: usize,
        format: u32,
        mut f: impl FnMut(&[u16], &CounterValue),
    ) {
        if counter == 0 {
            return;
        }
        // PDH uses byte sizes and may race new instances. Requery once from size zero on growth.
        // u64 storage ensures correct alignment for both the ABI item structs and UTF-16 names.
        for _ in 0..2 {
            let (mut bytes, mut count) = (0, 0);
            // SAFETY: zero-size query asks PDH for the necessary byte count only.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    counter,
                    format,
                    &mut bytes,
                    &mut count,
                    ptr::null_mut(),
                )
            };
            if status != MORE_DATA || bytes == 0 || bytes > MAX_BUFFER_BYTES {
                return;
            }
            self.buffer
                .resize((bytes as usize).div_ceil(size_of::<u64>()), 0);
            let base = self.buffer.as_mut_ptr().cast::<Item>();
            let capacity = bytes;
            // SAFETY: buffer is writable, adequately aligned and at least capacity bytes long.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, base)
            };
            if status == MORE_DATA {
                continue;
            }
            if status != 0
                || bytes > capacity
                || count as usize > bytes as usize / size_of::<Item>()
            {
                return;
            }
            // SAFETY: validated item count inside this allocation; the API initialized the elements.
            let items = unsafe { std::slice::from_raw_parts(base, count as usize) };
            for item in items {
                // PDH_CSTATUS_VALID_DATA / PDH_CSTATUS_NEW_DATA.
                if item.value.status > 1 {
                    continue;
                }
                let start = item.name as usize;
                let Some(offset) = start.checked_sub(base as usize) else {
                    continue;
                };
                if offset < count as usize * size_of::<Item>()
                    || offset >= bytes as usize
                    || offset % 2 != 0
                {
                    continue;
                }
                // SAFETY: checked the returned offset and UTF-16 alignment; do not scan past the allocation.
                let units =
                    unsafe { std::slice::from_raw_parts(item.name, (bytes as usize - offset) / 2) };
                let Some(end) = units.iter().position(|&u| u == 0) else {
                    continue;
                };
                let name = &units[..end];
                if name.starts_with(&self.pid_prefix) {
                    f(name, &item.value.value);
                }
            }
            return;
        }
    }
}

impl Drop for GpuQuery {
    fn drop(&mut self) {
        // SAFETY: only this owner closes the query, which also closes its counters.
        unsafe { PdhCloseQuery(self.query) };
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Engine {
    Decode,
    Draw,
    Copy,
}

fn engine_kind(name: &[u16]) -> Option<Engine> {
    fn ends_with_kind(name: &[u16], suffix: &[u8]) -> bool {
        let Some(i) = name.len().checked_sub(suffix.len()) else {
            return false;
        };
        name[i..]
            .iter()
            .copied()
            .eq(suffix.iter().copied().map(u16::from))
    }
    if ends_with_kind(name, b"_engtype_VideoDecode") {
        Some(Engine::Decode)
    } else if ends_with_kind(name, b"_engtype_3D") {
        Some(Engine::Draw)
    } else if ends_with_kind(name, b"_engtype_Copy") {
        Some(Engine::Copy)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cpu_uses_one_logical_core_and_can_exceed_one_hundred() {
        let t = Instant::now();
        assert_eq!(
            cpu_percent((t, 10), (t + Duration::from_secs(1), 20_000_010)),
            Some(200.0)
        );
        assert_eq!(cpu_percent((t, 10), (t, 10)), None);
        assert_eq!(cpu_percent((t, 10), (t + Duration::from_secs(1), 9)), None);
    }

    #[test]
    fn rates_use_exact_engine_suffix() {
        let parse = |s: &str| engine_kind(&s.encode_utf16().collect::<Vec<_>>());
        assert_eq!(
            parse("pid_12_luid_0x0_eng_0_engtype_3D"),
            Some(Engine::Draw)
        );
        assert_eq!(
            parse("pid_12_luid_0x0_eng_1_engtype_VideoDecode"),
            Some(Engine::Decode)
        );
        assert_eq!(
            parse("pid_12_luid_0x0_eng_1_engtype_Copy"),
            Some(Engine::Copy)
        );
        assert_eq!(parse("pid_12_luid_0x0_eng_1_engtype_VideoProcessing"), None);
        assert_eq!(parse("pid_12_engtype_CopyOther"), None);
    }

    #[test]
    fn native_process_smoke() {
        let mut sampler = Sampler::new();
        std::thread::sleep(Duration::from_millis(40));
        let sample = sampler.sample();
        assert!(sample.cpu_percent_one_logical_core.is_some());
        assert!(sample.working_set_bytes.is_some_and(|n| n > 0));
        assert!(sample.private_commit_bytes.is_some_and(|n| n > 0));
    }
}
