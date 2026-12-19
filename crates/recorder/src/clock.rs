use std::sync::OnceLock;

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

// 100 ns ticks per second
pub const SECOND: i64 = 10_000_000;

pub fn now() -> i64 {
    let mut count = 0;
    let _ = unsafe { QueryPerformanceCounter(&mut count) };
    from_qpc(count)
}

// converts raw qpc count to 100 ns units
pub fn from_qpc(count: i64) -> i64 {
    static FREQUENCY: OnceLock<i64> = OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
        let mut frequency = 0;
        let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
        frequency.max(1)
    });
    // split to avoid i64 overflow on long uptime
    count / frequency * SECOND + count % frequency * SECOND / frequency
}
