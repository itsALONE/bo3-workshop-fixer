use std::time::{SystemTime, UNIX_EPOCH};

/// Format a byte count into a clean human-readable string (e.g., "142.3 MB").
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Format current local-ish HH:MM:SS timestamp without pulling in chrono/time crates.
/// Uses Win32 `GetLocalTime` on Windows for accurate local clock, with UTC fallback on non-Windows.
pub fn current_time_hms() -> String {
    #[cfg(windows)]
    {
        if let Some((h, m, s)) = win32_local_hms() {
            return format!("{h:02}:{m:02}:{s:02}");
        }
    }

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

#[cfg(windows)]
fn win32_local_hms() -> Option<(u16, u16, u16)> {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTimeWin {
        w_year: u16,
        w_month: u16,
        w_day_of_week: u16,
        w_day: u16,
        w_hour: u16,
        w_minute: u16,
        w_second: u16,
        w_milliseconds: u16,
    }

    unsafe extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
    }

    let mut st = SystemTimeWin::default();
    // SAFETY: `st` is a valid, properly aligned `SYSTEMTIME` struct passed to Win32 `GetLocalTime`.
    unsafe {
        GetLocalTime(&mut st);
    }
    Some((st.w_hour, st.w_minute, st.w_second))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_cleanly() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(10 * 1024 * 1024), "10.0 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }

    #[test]
    fn formats_timestamp_shape() {
        let ts = current_time_hms();
        assert_eq!(ts.len(), 8);
        assert_eq!(&ts[2..3], ":");
        assert_eq!(&ts[5..6], ":");
    }
}
