use std::fs::File;
use std::path::Path;

/// Query free bytes available to the current user on the volume containing `path`.
/// Walks up parent directories if `path` does not exist yet.
pub fn available_disk_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        win32::available_disk_space(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Returns `true` if `BlackOps3.exe` is currently running on the system.
pub fn is_bo3_running() -> bool {
    #[cfg(windows)]
    {
        win32::is_process_running("blackops3.exe")
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Returns `true` if `a` and `b` are NTFS hardlinks pointing to the exact same physical file record.
pub fn are_hardlinked_together(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        win32::are_hardlinked_together(a, b)
    }
    #[cfg(not(windows))]
    {
        let _ = (a, b);
        false
    }
}

/// Open a URL (such as `steam://rungameid/311210` or `https://...`) via the native OS handler.
/// Uses Win32 `ShellExecuteW` on Windows so no intermediate `cmd.exe` window ever flashes.
pub fn open_url(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        win32::shell_execute_open(url)
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        Err("URL launching is only supported on Windows.".to_string())
    }
}

/// Inspect whether a single file has more than 1 hardlink (`nNumberOfLinks > 1`).
#[allow(dead_code)]
pub fn file_link_count(path: &Path) -> Option<u32> {
    #[cfg(windows)]
    {
        let f = File::open(path).ok()?;
        win32::file_identity(&f).map(|id| id.num_links)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    type Handle = *mut c_void;
    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const SW_SHOWNORMAL: i32 = 1;
    const MAX_PATH: usize = 260;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ByHandleFileInformation {
        dw_file_attributes: u32,
        ft_creation_time: FileTime,
        ft_last_access_time: FileTime,
        ft_last_write_time: FileTime,
        dw_volume_serial_number: u32,
        n_file_size_high: u32,
        n_file_size_low: u32,
        n_number_of_links: u32,
        n_file_index_high: u32,
        n_file_index_low: u32,
    }

    const _: () = assert!(std::mem::size_of::<ByHandleFileInformation>() == 52);

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; MAX_PATH],
    }

    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;

        fn GetFileInformationByHandle(
            h_file: Handle,
            lp_file_information: *mut ByHandleFileInformation,
        ) -> i32;

        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> Handle;
        fn Process32FirstW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: Handle,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    pub(super) fn shell_execute_open(target: &str) -> Result<(), String> {
        use std::ffi::OsStr;

        let verb: Vec<u16> = OsStr::new("open")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let wide_target: Vec<u16> = OsStr::new(target)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: Both `verb` and `wide_target` are NUL-terminated UTF-16 buffers valid for the call.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                wide_target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };

        if result > 32 {
            Ok(())
        } else {
            Err(format!("Windows ShellExecuteW failed (code {result})"))
        }
    }

    struct HandleGuard(Handle);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is a valid Win32 snapshot handle owned exclusively by this guard.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct FileIdentity {
        pub volume_serial: u32,
        pub file_index: u64,
        pub num_links: u32,
    }

    pub(super) fn file_identity(file: &File) -> Option<FileIdentity> {
        let mut info = ByHandleFileInformation::default();
        // SAFETY: `file.as_raw_handle()` is an open file handle and `info` is valid writable memory.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        if ok == 0 {
            return None;
        }
        let file_index = ((info.n_file_index_high as u64) << 32) | (info.n_file_index_low as u64);
        Some(FileIdentity {
            volume_serial: info.dw_volume_serial_number,
            file_index,
            num_links: info.n_number_of_links,
        })
    }

    pub(super) fn are_hardlinked_together(a: &Path, b: &Path) -> bool {
        let (Ok(fa), Ok(fb)) = (File::open(a), File::open(b)) else {
            return false;
        };
        let (Some(ida), Some(idb)) = (file_identity(&fa), file_identity(&fb)) else {
            return false;
        };
        ida.num_links >= 2
            && ida.volume_serial == idb.volume_serial
            && ida.file_index == idb.file_index
    }

    pub(super) fn available_disk_space(path: &Path) -> Option<u64> {
        let mut probe = Some(path);
        while let Some(candidate) = probe {
            if candidate.exists() {
                let wide: Vec<u16> = candidate
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let mut free_available: u64 = 0;
                // SAFETY: `wide` is NUL-terminated UTF-16 and `free_available` is a valid u64 out-pointer.
                let ok = unsafe {
                    GetDiskFreeSpaceExW(
                        wide.as_ptr(),
                        &mut free_available,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if ok != 0 {
                    return Some(free_available);
                }
            }
            probe = candidate.parent();
        }
        None
    }

    pub(super) fn is_process_running(exe_name_lower: &str) -> bool {
        // SAFETY: `CreateToolhelp32Snapshot` with `TH32CS_SNAPPROCESS` takes no pointers.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let _guard = HandleGuard(snap);

        let mut entry = ProcessEntry32W {
            dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0u16; MAX_PATH],
        };

        // SAFETY: `snap` is a valid process snapshot handle and `entry.dw_size` is initialized.
        let mut has_entry = unsafe { Process32FirstW(snap, &mut entry) } != 0;
        while has_entry {
            let nul_pos = entry
                .sz_exe_file
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(MAX_PATH);
            let name = String::from_utf16_lossy(&entry.sz_exe_file[..nul_pos]);
            if name.eq_ignore_ascii_case(exe_name_lower) {
                return true;
            }
            // SAFETY: Continuing iteration over the same valid snapshot handle and entry buffer.
            has_entry = unsafe { Process32NextW(snap, &mut entry) } != 0;
        }

        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn queries_available_disk_space_on_temp_dir() {
        let free = available_disk_space(&std::env::temp_dir());
        assert!(
            free.is_some_and(|b| b > 0),
            "expected positive free disk space on temp volume"
        );
    }

    #[test]
    fn detects_hardlinks_vs_independent_copies() {
        let dir = std::env::temp_dir().join(format!("bo3_plat_link_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let src = dir.join("en_test.ff");
        let linked = dir.join("ea_test.ff");
        let copied = dir.join("aa_test.ff");

        fs::write(&src, b"hardlink_identity_payload").unwrap();
        fs::hard_link(&src, &linked).unwrap();
        fs::copy(&src, &copied).unwrap();

        assert!(are_hardlinked_together(&src, &linked));
        assert!(!are_hardlinked_together(&src, &copied));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn process_snapshot_executes_cleanly() {
        // Calling `is_bo3_running` should never panic or fail; also test positive detection via current exe.
        let _ = is_bo3_running();
        #[cfg(windows)]
        {
            let current_exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
            if let Some(name) = current_exe {
                assert!(win32::is_process_running(&name));
            }
        }
    }
}
