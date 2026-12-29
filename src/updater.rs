use serde::Deserialize;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const GITHUB_API_HOST: &str = "api.github.com";
const GITHUB_LATEST_RELEASE_PATH: &str = "/repos/itsALONE/bo3-workshop-fixer/releases/latest";
const ALLOWED_RELEASE_URL_PREFIX: &str = "https://github.com/itsALONE/bo3-workshop-fixer/";
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Display tag normalized with leading `v` (e.g., `"v1.4.0"`).
    pub tag_name: String,
    /// Verified GitHub release page URL.
    pub html_url: String,
}

#[derive(Debug, Deserialize)]
struct GithubLatestRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// Check GitHub's latest release endpoint once using native Windows WinHTTP (zero TLS/HTTP crates).
/// Returns `Some(UpdateInfo)` only when a newer stable release is found; silently returns `None`
/// on offline state, timeout, HTTP error, rate limit, or parse failure.
pub fn check_for_update() -> Option<UpdateInfo> {
    let body = fetch_latest_release_json()?;
    parse_update_from_json(&body, CURRENT_VERSION)
}

/// Parse GitHub's `/releases/latest` JSON payload and compare its `tag_name` against `current_version`.
pub fn parse_update_from_json(json_body: &str, current_version: &str) -> Option<UpdateInfo> {
    let release: GithubLatestRelease = serde_json::from_str(json_body).ok()?;
    if release.draft || release.prerelease {
        return None;
    }

    let raw_tag = release.tag_name.trim();
    if !is_newer_version(current_version, raw_tag) {
        return None;
    }

    let url = release.html_url.trim();
    if !url.starts_with(ALLOWED_RELEASE_URL_PREFIX) {
        return None;
    }

    let normalized_tag = if raw_tag.starts_with('v') || raw_tag.starts_with('V') {
        format!("v{}", &raw_tag[1..])
    } else {
        format!("v{raw_tag}")
    };

    Some(UpdateInfo {
        tag_name: normalized_tag,
        html_url: url.to_string(),
    })
}

/// Returns `true` iff `candidate` represents a strictly higher SemVer `(major, minor, patch)`
/// than `current`. Handles optional leading `v`/`V` and ignores `-prerelease`/`+build` suffixes
/// on the base numeric comparison (while never treating a prerelease of the same version as newer).
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let Some(cur) = parse_semver_tuple(current) else {
        return false;
    };
    let Some(cand) = parse_semver_tuple(candidate) else {
        return false;
    };
    cand > cur
}

fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn fetch_latest_release_json() -> Option<String> {
    #[cfg(windows)]
    {
        winhttp::https_get_utf8(GITHUB_API_HOST, GITHUB_LATEST_RELEASE_PATH)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
mod winhttp {
    use super::{CURRENT_VERSION, MAX_RESPONSE_BYTES};
    use std::ffi::{OsStr, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    type HInternet = *mut c_void;

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const INTERNET_DEFAULT_HTTPS_PORT: u16 = 443;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_ADDREQ_FLAG_ADD: u32 = 0x2000_0000;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpOpen(
            psz_agent_w: *const u16,
            dw_access_type: u32,
            psz_proxy_w: *const u16,
            psz_proxy_bypass_w: *const u16,
            dw_flags: u32,
        ) -> HInternet;

        fn WinHttpSetTimeouts(
            h_internet: HInternet,
            n_resolve_timeout: i32,
            n_connect_timeout: i32,
            n_send_timeout: i32,
            n_receive_timeout: i32,
        ) -> i32;

        fn WinHttpConnect(
            h_session: HInternet,
            pswz_server_name: *const u16,
            n_server_port: u16,
            dw_reserved: u32,
        ) -> HInternet;

        fn WinHttpOpenRequest(
            h_connect: HInternet,
            pwsz_verb: *const u16,
            pwsz_object_name: *const u16,
            pwsz_version: *const u16,
            pwsz_referrer: *const u16,
            ppwsz_accept_types: *const *const u16,
            dw_flags: u32,
        ) -> HInternet;

        fn WinHttpAddRequestHeaders(
            h_request: HInternet,
            lpsz_headers: *const u16,
            dw_headers_length: u32,
            dw_modifiers: u32,
        ) -> i32;

        fn WinHttpSendRequest(
            h_request: HInternet,
            lpsz_headers: *const u16,
            dw_headers_length: u32,
            lp_optional: *mut c_void,
            dw_optional_length: u32,
            dw_total_length: u32,
            dw_context: usize,
        ) -> i32;

        fn WinHttpReceiveResponse(h_request: HInternet, lp_reserved: *mut c_void) -> i32;

        fn WinHttpQueryHeaders(
            h_request: HInternet,
            dw_info_level: u32,
            pwsz_name: *const u16,
            lp_buffer: *mut c_void,
            lpdw_buffer_length: *mut u32,
            lpdw_index: *mut u32,
        ) -> i32;

        fn WinHttpQueryDataAvailable(
            h_request: HInternet,
            lpdw_number_of_bytes_available: *mut u32,
        ) -> i32;

        fn WinHttpReadData(
            h_request: HInternet,
            lp_buffer: *mut c_void,
            dw_number_of_bytes_to_read: u32,
            lpdw_number_of_bytes_read: *mut u32,
        ) -> i32;

        fn WinHttpCloseHandle(h_internet: HInternet) -> i32;
    }

    struct WinHttpHandle(HInternet);

    impl WinHttpHandle {
        fn new(raw: HInternet) -> Option<Self> {
            if raw.is_null() { None } else { Some(Self(raw)) }
        }
    }

    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an exclusively owned valid WinHTTP handle.
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub(super) fn https_get_utf8(host: &str, path: &str) -> Option<String> {
        let user_agent = to_wide_nul(&format!("bo3-workshop-fixer/{CURRENT_VERSION}"));

        // SAFETY: `user_agent` is NUL-terminated UTF-16. Try Windows 8.1+ AUTOMATIC_PROXY first,
        // falling back to DEFAULT_PROXY if needed.
        let session = WinHttpHandle::new(unsafe {
            WinHttpOpen(
                user_agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                ptr::null(),
                ptr::null(),
                0,
            )
        })
        .or_else(|| {
            WinHttpHandle::new(unsafe {
                WinHttpOpen(
                    user_agent.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    ptr::null(),
                    ptr::null(),
                    0,
                )
            })
        })?;

        // Short, polite timeouts so offline / captive-portal setups exit quickly in the background.
        // SAFETY: `session.0` is a valid WinHTTP session handle.
        unsafe {
            WinHttpSetTimeouts(session.0, 3000, 4000, 4000, 5000);
        }

        let wide_host = to_wide_nul(host);
        // SAFETY: `session.0` is valid and `wide_host` is NUL-terminated UTF-16.
        let connect = WinHttpHandle::new(unsafe {
            WinHttpConnect(
                session.0,
                wide_host.as_ptr(),
                INTERNET_DEFAULT_HTTPS_PORT,
                0,
            )
        })?;

        let verb = to_wide_nul("GET");
        let wide_path = to_wide_nul(path);
        // SAFETY: `connect.0` is valid; `verb` and `wide_path` are NUL-terminated UTF-16.
        let request = WinHttpHandle::new(unsafe {
            WinHttpOpenRequest(
                connect.0,
                verb.as_ptr(),
                wide_path.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        })?;

        let headers = to_wide_nul(
            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n",
        );
        // SAFETY: `request.0` is valid and `headers` is NUL-terminated UTF-16.
        let _ = unsafe {
            WinHttpAddRequestHeaders(
                request.0,
                headers.as_ptr(),
                u32::MAX,
                WINHTTP_ADDREQ_FLAG_ADD,
            )
        };

        // SAFETY: `request.0` is a valid request handle; all optional pointers are null with 0 length.
        let sent =
            unsafe { WinHttpSendRequest(request.0, ptr::null(), 0, ptr::null_mut(), 0, 0, 0) };
        if sent == 0 {
            return None;
        }

        // SAFETY: `request.0` was successfully sent.
        if unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) } == 0 {
            return None;
        }

        let mut status_code: u32 = 0;
        let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
        // SAFETY: `status_code` is a valid 4-byte out buffer matching `WINHTTP_QUERY_FLAG_NUMBER`.
        let queried = unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                ptr::null(),
                (&mut status_code as *mut u32).cast::<c_void>(),
                &mut status_size,
                ptr::null_mut(),
            )
        };
        if queried == 0 || status_code != 200 {
            return None;
        }

        let mut body = Vec::new();
        loop {
            let mut available: u32 = 0;
            // SAFETY: `request.0` has received its response headers.
            if unsafe { WinHttpQueryDataAvailable(request.0, &mut available) } == 0 {
                return None;
            }
            if available == 0 {
                break;
            }

            let remaining_cap = MAX_RESPONSE_BYTES.saturating_sub(body.len());
            if remaining_cap == 0 {
                break;
            }
            let to_read = (available as usize).min(remaining_cap).min(16 * 1024);
            let mut chunk = vec![0u8; to_read];
            let mut read_len: u32 = 0;

            // SAFETY: `chunk` has at least `to_read` writable bytes.
            let ok = unsafe {
                WinHttpReadData(
                    request.0,
                    chunk.as_mut_ptr().cast::<c_void>(),
                    to_read as u32,
                    &mut read_len,
                )
            };
            if ok == 0 || read_len == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read_len as usize]);
        }

        String::from_utf8(body).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("1.3.0", "v1.3.1"));
        assert!(is_newer_version("1.3.0", "v1.4.0"));
        assert!(is_newer_version("1.3.0", "2.0.0"));
        assert!(is_newer_version("1.9.0", "v1.10.0"));

        assert!(!is_newer_version("1.3.0", "v1.3.0"));
        assert!(!is_newer_version("1.3.0", "1.3.0"));
        assert!(!is_newer_version("1.3.0", "v1.2.9"));
        assert!(!is_newer_version("2.0.0", "v1.9.9"));
        assert!(!is_newer_version("1.3.0", "not-a-version"));
    }

    #[test]
    fn parses_valid_release_json_and_rejects_draft_or_foreign_urls() {
        let newer = r#"{
            "tag_name": "v1.4.0",
            "html_url": "https://github.com/itsALONE/bo3-workshop-fixer/releases/tag/v1.4.0",
            "draft": false,
            "prerelease": false
        }"#;
        let info = parse_update_from_json(newer, "1.3.0").unwrap();
        assert_eq!(info.tag_name, "v1.4.0");
        assert_eq!(
            info.html_url,
            "https://github.com/itsALONE/bo3-workshop-fixer/releases/tag/v1.4.0"
        );

        // Same version -> None
        assert!(parse_update_from_json(newer, "1.4.0").is_none());

        // Draft or prerelease -> None
        let prerelease = r#"{
            "tag_name": "v1.5.0-beta.1",
            "html_url": "https://github.com/itsALONE/bo3-workshop-fixer/releases/tag/v1.5.0-beta.1",
            "draft": false,
            "prerelease": true
        }"#;
        assert!(parse_update_from_json(prerelease, "1.3.0").is_none());

        // Unexpected external URL -> rejected
        let bad_url = r#"{
            "tag_name": "v9.9.9",
            "html_url": "https://evil.example.com/download",
            "draft": false,
            "prerelease": false
        }"#;
        assert!(parse_update_from_json(bad_url, "1.3.0").is_none());
    }
}
