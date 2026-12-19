use std::ffi::c_void;

use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_REDIRECTS,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{Error, HSTRING, PCWSTR, w};

pub struct Answer {
    pub status: u32,
    pub body: Vec<u8>,
}

// winhttp timeouts ms: resolve, connect, send, receive
const PATIENCE: (i32, i32, i32, i32) = (5_000, 5_000, 10_000, 15_000);

// https get capped at max bytes, bearer key disables redirects and never enters errors
pub fn get(address: &str, key: Option<&str>, most: usize) -> Result<Answer, String> {
    let (host, path) = parts(address).ok_or_else(|| format!("not an https address: {address}"))?;
    let failed = |step: &str| format!("{step} {host}: {}", Error::from_thread().message());
    unsafe {
        let session = Handle::of(WinHttpOpen(
            w!("Echo"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))
        .ok_or_else(|| failed("starting a request to"))?;
        let (find, reach, send, wait) = PATIENCE;
        WinHttpSetTimeouts(session.0, find, reach, send, wait)
            .map_err(|_| failed("starting a request to"))?;
        let server = Handle::of(WinHttpConnect(
            session.0,
            &HSTRING::from(host),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ))
        .ok_or_else(|| failed("reaching"))?;
        let request = Handle::of(WinHttpOpenRequest(
            server.0,
            w!("GET"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))
        .ok_or_else(|| failed("asking"))?;
        let lines: Option<Vec<u16>> = key.map(|key| {
            format!("Authorization: Bearer {key}\r\n")
                .encode_utf16()
                .collect()
        });
        if key.is_some() {
            WinHttpSetOption(
                Some(request.0.cast_const()),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(&WINHTTP_DISABLE_REDIRECTS.to_ne_bytes()),
            )
            .map_err(|_| failed("asking"))?;
        }
        WinHttpSendRequest(request.0, lines.as_deref(), None, 0, 0, 0)
            .map_err(|_| failed("asking"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|_| failed("hearing from"))?;

        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast::<c_void>()),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|_| failed("hearing from"))?;

        let mut body = Vec::new();
        let mut piece = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                piece.as_mut_ptr().cast(),
                piece.len() as u32,
                &mut read,
            )
            .map_err(|_| failed("hearing from"))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&piece[..read as usize]);
            if body.len() > most {
                return Err(format!("{host} sent more than {most} bytes"));
            }
        }
        Ok(Answer { status, body })
    }
}

// splits plain https url, rejects custom ports or userinfo
fn parts(address: &str) -> Option<(&str, &str)> {
    let rest = address.strip_prefix("https://")?;
    let (host, path) = match rest.find(['/', '?', '#']) {
        Some(end) => (&rest[..end], &rest[end..]),
        None => (rest, "/"),
    };
    let plain = !host.is_empty()
        && host
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || letter == '.' || letter == '-');
    (plain && path.starts_with('/')).then_some((host, path))
}

struct Handle(*mut c_void);

impl Handle {
    fn of(handle: *mut c_void) -> Option<Self> {
        (!handle.is_null()).then_some(Self(handle))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_https_address_is_asked() {
        assert_eq!(
            parts("https://www.steamgriddb.com/api/v2/search/autocomplete/Roblox"),
            Some(("www.steamgriddb.com", "/api/v2/search/autocomplete/Roblox"))
        );
        assert_eq!(
            parts("https://cdn2.steamgriddb.com"),
            Some(("cdn2.steamgriddb.com", "/"))
        );
        for other in [
            "http://www.steamgriddb.com/api",
            "https://",
            "https://user@example.com/file",
            "https://example.com:8443/file",
            "https://example.com?file",
            "file:///C:/Windows/win.ini",
            "www.steamgriddb.com/api",
        ] {
            assert_eq!(parts(other), None, "{other}");
        }
        assert!(get("http://example.com/", None, 1024).is_err());
    }

    #[test]
    #[ignore = "goes online: needs ECHO_TEST_ADDRESS"]
    fn fetches_an_address() {
        let address = std::env::var("ECHO_TEST_ADDRESS").expect("ECHO_TEST_ADDRESS");
        let key = std::env::var("ECHO_TEST_MADE_UP_KEY").ok();
        let answer = get(&address, key.as_deref(), 32 * 1024 * 1024).expect("an answer");
        println!("status {}, {} bytes", answer.status, answer.body.len());
        let start = String::from_utf8_lossy(&answer.body[..answer.body.len().min(120)]);
        println!("{start}");
    }
}
