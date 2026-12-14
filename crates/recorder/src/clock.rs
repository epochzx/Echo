//! The one clock everything is timed on: Windows' performance counter, in 100 ns units.
//! Screen frames and audio packets both arrive stamped on it, which is what keeps picture
//! and sound together.

use std::sync::OnceLock;

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// 100 ns units in a second, the unit of every timestamp here.
pub const SECOND: i64 = 10_000_000;

pub fn now() -> i64 {
    let mut count = 0;
    let _ = unsafe { QueryPerformanceCounter(&mut count) };
    from_qpc(count)
}

/// Turns a performance counter reading (`QueryPerformanceCounter`, or DXGI Desktop
/// Duplication's `LastPresentTime` / `LastMouseUpdateTime`) into 100 ns units on the same
/// clock as [`now`].
pub fn from_qpc(count: i64) -> i64 {
    static FREQUENCY: OnceLock<i64> = OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
        let mut frequency = 0;
        // Cannot fail on any Windows this runs on.
        let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
        frequency.max(1)
    });
    // Split so the multiplication cannot overflow however long the PC has been up.
    count / frequency * SECOND + count % frequency * SECOND / frequency
}
