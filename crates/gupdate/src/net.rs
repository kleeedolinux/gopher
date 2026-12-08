//! HTTPS GET through WinHTTP: system proxy settings, certificate validation left on,
//! redirects followed (WinHTTP never follows an https -> http redirect), hard time limits.
use std::ffi::c_void;
use std::io::Write;
use std::time::{Duration, Instant};

use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Networking::WinHttp::*;
use gcore::{pcw, w};

pub const AGENT: &str = "gopher-updater";

#[derive(Debug, Clone, PartialEq)]
pub enum NetError {
    /// No connection, DNS, TLS, timeout...
    Offline(String),
    /// HTTP 403 / 429: GitHub rate limiting - try later.
    RateLimited,
    /// HTTP 404.
    NotFound,
    Http(u32),
    /// The answer is larger than we accept, or could not be stored.
    Local(String),
}

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn offline(what: &str) -> NetError {
    NetError::Offline(format!("{what}: {}", gcore::windows::core::Error::from_thread().message()))
}

/// Split "https://host/path?query". Only https is accepted.
fn split_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    (!host.is_empty() && !host.contains(['@', ':', ' '])).then_some((host, path))
}

/// GET `url`, feeding the body to `sink`. `total` limits the whole request, `max` the body
/// size. `progress(received, content_length)` is called as data arrives (length 0 = unknown).
pub fn get(url: &str, total: Duration, max: u64, sink: &mut dyn Write, progress: &mut dyn FnMut(u64, u64)) -> Result<(), NetError> {
    let (host, path) = split_url(url).ok_or_else(|| NetError::Local(format!("bad url {url}")))?;
    let start = Instant::now();
    unsafe {
        let agent = w(AGENT);
        let session = Handle(WinHttpOpen(pcw(&agent), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(offline("open"));
        }
        // resolve 10 s, connect 10 s, send 30 s, each receive 30 s; `total` caps the lot.
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 30_000);
        let host_w = w(host);
        let conn = Handle(WinHttpConnect(session.0, pcw(&host_w), 443, 0));
        if conn.0.is_null() {
            return Err(offline("connect"));
        }
        let (verb, path_w) = (w("GET"), w(path));
        let req = Handle(WinHttpOpenRequest(conn.0, pcw(&verb), pcw(&path_w), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err(offline("request"));
        }
        let headers: Vec<u16> = "Accept: application/vnd.github+json, application/octet-stream, */*\r\n".encode_utf16().collect();
        WinHttpSendRequest(req.0, Some(&headers), None, 0, 0, 0).map_err(|e| NetError::Offline(format!("send: {}", e.message())))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|e| NetError::Offline(format!("receive: {}", e.message())))?;

        let number = |what: u32| -> Option<u32> {
            let (mut v, mut n) = (0u32, 4u32);
            WinHttpQueryHeaders(req.0, what | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut v as *mut u32 as *mut c_void), &mut n, std::ptr::null_mut()).ok().map(|_| v)
        };
        match number(WINHTTP_QUERY_STATUS_CODE) {
            Some(200) => {}
            Some(403) | Some(429) => return Err(NetError::RateLimited),
            Some(404) => return Err(NetError::NotFound),
            Some(code) => return Err(NetError::Http(code)),
            None => return Err(offline("status")),
        }
        let length = number(WINHTTP_QUERY_CONTENT_LENGTH).unwrap_or(0) as u64;
        if length > max {
            return Err(NetError::Local("answer too large".into()));
        }
        let mut buf = vec![0u8; 64 * 1024];
        let mut got = 0u64;
        loop {
            if start.elapsed() > total {
                return Err(NetError::Offline("timed out".into()));
            }
            let mut n = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut n).map_err(|e| NetError::Offline(format!("read: {}", e.message())))?;
            if n == 0 {
                break;
            }
            got += n as u64;
            if got > max {
                return Err(NetError::Local("answer too large".into()));
            }
            sink.write_all(&buf[..n as usize]).map_err(|e| NetError::Local(format!("write: {e}")))?;
            progress(got, length);
        }
        if length != 0 && got != length {
            return Err(NetError::Offline("connection closed early".into()));
        }
    }
    Ok(())
}

/// GET a small text document (API answers, the .sha256 file): 60 s, 4 MB at most.
pub fn get_text(url: &str) -> Result<String, NetError> {
    let mut body: Vec<u8> = Vec::new();
    get(url, Duration::from_secs(60), 4 << 20, &mut body, &mut |_, _| {})?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(split_url("https://api.github.com/repos/a/b"), Some(("api.github.com", "/repos/a/b")));
        assert_eq!(split_url("https://github.com"), Some(("github.com", "/")));
        assert_eq!(split_url("http://github.com/x"), None);
        assert_eq!(split_url("https://user@evil/x"), None);
        assert_eq!(split_url("https:///x"), None);
    }
}
