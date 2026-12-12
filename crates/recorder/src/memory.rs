//! What this process holds, read for the tests that measure it.

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::BOOL;

/// Windows' `PROCESS_MEMORY_COUNTERS_EX`, which the bindings keep behind a feature
/// nothing else here needs.
#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    size: u32,
    page_faults: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged_pool: usize,
    quota_paged_pool: usize,
    quota_peak_non_paged_pool: usize,
    quota_non_paged_pool: usize,
    pagefile: usize,
    peak_pagefile: usize,
    private: usize,
}

windows_core::link!("kernel32.dll" "system" fn K32GetProcessMemoryInfo(process: HANDLE, counters: *mut MemoryCounters, size: u32) -> BOOL);

fn counters() -> MemoryCounters {
    let mut counters = MemoryCounters::default();
    let size = size_of::<MemoryCounters>() as u32;
    unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size)
            .ok()
            .unwrap();
    }
    counters
}

/// This process's private bytes, in MB: the figure `bench.ps1` and Task Manager's
/// "Commit size" give. Memory asked for counts whether or not it was ever written to.
pub fn private() -> f64 {
    counters().private as f64 / (1024.0 * 1024.0)
}

/// The most private bytes this process has held at once since it started, in MB.
pub fn peak() -> f64 {
    counters().peak_pagefile as f64 / (1024.0 * 1024.0)
}

/// This process's working set, in MB: what of its memory is in the PC's memory now,
/// the pages it shares with other programs included.
pub fn working_set() -> f64 {
    counters().working_set as f64 / (1024.0 * 1024.0)
}
