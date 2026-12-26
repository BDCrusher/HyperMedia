#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! DirectLook: Hızlı Bakış, rustyfiles'tan ayrı süreç.

#[cfg(feature = "heap-profile")]
#[global_allocator]
static ALLOCATOR:rf_app::heap_profile::CountingAllocator=rf_app::heap_profile::CountingAllocator;

fn main() {
    rf_app::look::app::main();
}
