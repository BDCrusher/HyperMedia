// Profiling-only allocator: captures Rust heap requests, not Windows/D3D allocations.
// Do not benchmark performance using this diagnostic build.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
pub struct CountingAllocator;
const BINS: usize = 9;
static LIVE: [AtomicU64; BINS] = [const { AtomicU64::new(0) }; BINS];
static COUNT: [AtomicU64; BINS] = [const { AtomicU64::new(0) }; BINS];
static TOTAL: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
fn bin(n:usize)->usize {match n {0..=64=>0,65..=256=>1,257..=1024=>2,1025..=4096=>3,4097..=16384=>4,16385..=65536=>5,65537..=262144=>6,262145..=1048576=>7,_=>8}}
fn add(n:usize){let b=bin(n);LIVE[b].fetch_add(n as u64,Relaxed);COUNT[b].fetch_add(1,Relaxed);TOTAL.fetch_add(n as u64,Relaxed);CALLS.fetch_add(1,Relaxed);}
fn sub(n:usize){let b=bin(n);LIVE[b].fetch_sub(n as u64,Relaxed);COUNT[b].fetch_sub(1,Relaxed);}
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self,l:Layout)->*mut u8{let p=unsafe {System.alloc(l)};if !p.is_null(){add(l.size())}p}
    unsafe fn alloc_zeroed(&self,l:Layout)->*mut u8{let p=unsafe {System.alloc_zeroed(l)};if !p.is_null(){add(l.size())}p}
    unsafe fn dealloc(&self,p:*mut u8,l:Layout){sub(l.size());unsafe{System.dealloc(p,l)}}
    unsafe fn realloc(&self,p:*mut u8,l:Layout,n:usize)->*mut u8{let q=unsafe{System.realloc(p,l,n)};if !q.is_null(){sub(l.size());add(n)}q}
}
pub fn report(){
    if !rf_core::diagnostics::enabled(){return}
    let live=LIVE.each_ref().map(|x|x.load(Relaxed));
    let count=COUNT.each_ref().map(|x|x.load(Relaxed));
    let names=["alloc.live_le64","alloc.live_le256","alloc.live_le1024","alloc.live_le4096","alloc.live_le16384","alloc.live_le65536","alloc.live_le262144","alloc.live_le1048576","alloc.live_gt1048576"];
    rf_core::diagnostics::gauge("alloc.live_bytes",live.iter().copied().fold(0u64,u64::saturating_add));
    rf_core::diagnostics::gauge("alloc.live_count",count.iter().copied().fold(0u64,u64::saturating_add));
    rf_core::diagnostics::gauge("alloc.total_requested_bytes",TOTAL.load(Relaxed));
    rf_core::diagnostics::gauge("alloc.total_calls",CALLS.load(Relaxed));
    for (key,value) in names.into_iter().zip(live){rf_core::diagnostics::gauge(key,value)}
}