use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::BOOL;

// mirrors windows memory counters struct without extra binding feature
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

// process commit size in mb
pub fn private() -> f64 {
    counters().private as f64 / (1024.0 * 1024.0)
}

// peak process commit size in mb
pub fn peak() -> f64 {
    counters().peak_pagefile as f64 / (1024.0 * 1024.0)
}

// resident working set in mb
pub fn working_set() -> f64 {
    counters().working_set as f64 / (1024.0 * 1024.0)
}
