//! What this copy of Windows can do, by its build number.
//!
//! `RtlGetVersion` reads the real build number even without an application manifest, where
//! `GetVersionExW` reports Windows 8.

use std::sync::OnceLock;

/// Windows build where borderless `Windows.Graphics.Capture` (`IsBorderRequired`) and
/// per-process WASAPI loopback (`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`) arrived:
/// Windows Server 2022 and Windows 11. Consumer Windows 10 ends at 19045.
pub const BORDERLESS_CAPTURE: u32 = 20348;
pub const PROCESS_LOOPBACK: u32 = 20348;

/// This PC's Windows build number (19045 on Windows 10 22H2, 22000 and up on Windows 11).
pub fn build() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(query_build)
}

/// Whether Windows can capture without drawing its yellow capture border.
pub fn supports_borderless_capture() -> bool {
    has_borderless_capture(build())
}

/// Whether Windows can capture one program's sound alone, or everything except it.
pub fn supports_process_loopback() -> bool {
    has_process_loopback(build())
}

fn has_borderless_capture(build: u32) -> bool {
    build >= BORDERLESS_CAPTURE
}

fn has_process_loopback(build: u32) -> bool {
    build >= PROCESS_LOOPBACK
}

fn query_build() -> u32 {
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }

    let mut info = OsVersionInfo {
        size: size_of::<OsVersionInfo>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    let status = unsafe { RtlGetVersion(&raw mut info) };
    if status == 0 { info.build } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_10_lacks_borderless_capture_and_process_loopback() {
        for win10 in [18362, 19041, 19044, 19045] {
            assert!(!has_borderless_capture(win10), "build {win10}");
            assert!(!has_process_loopback(win10), "build {win10}");
        }
        for win11 in [20348, 22000, 22621, 22631, 26100] {
            assert!(has_borderless_capture(win11), "build {win11}");
            assert!(has_process_loopback(win11), "build {win11}");
        }
    }

    #[test]
    fn this_pc_reports_a_real_windows_build_number() {
        assert!(build() >= 10_240, "unexpected build {}", build());
    }
}
