use crate::formatting::format_bytes;
use crate::platform::{are_hardlinked_together, available_disk_space};
use crate::scanner::{LocalizationFile, is_any_supported_en_file};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// 1 MiB reusable streaming copy buffer: fast sequential I/O with minimal RAM footprint.
pub const COPY_BUFFER_BYTES: usize = 1024 * 1024;
/// Keep at least 16 MiB headroom when writing full copies so we never completely exhaust an OS volume.
pub const DISK_SPACE_HEADROOM_BYTES: u64 = 16 * 1024 * 1024;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
const PROGRESS_BYTE_STEP: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixOutcome {
    /// Linked instantaneously on NTFS using 0 bytes of extra physical disk space.
    Hardlinked { logical_bytes: u64 },
    /// Stream-copied atomically via `<target>.bo3fix.part` + rename.
    Copied {
        bytes: u64,
        /// Populated if Hardlink Mode was enabled but fell back to streaming copy.
        fallback_reason: Option<String>,
    },
    /// Cancelled cleanly; temporary `.bo3fix.part` file was removed.
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReclaimOutcome {
    pub removed: bool,
    pub physical_bytes_freed: u64,
    pub was_hardlinked: bool,
}

/// Fix a single `en_*` localization file into its `<target_prefix>*` counterpart.
///
/// When `use_hardlinks` is `true`:
/// - Attempts an instant, zero-disk-space NTFS hardlink (`std::fs::hard_link`), replacing existing
///   stubs/outdated targets atomically via a temporary sibling hardlink + rename.
/// - Automatically falls back to atomic `.bo3fix.part` streaming copy if hardlinking is unsupported
///   on the target volume (e.g., exFAT, network share, link limit), while immediately reporting
///   genuine target lock errors (e.g., `BlackOps3.exe` holding the file open).
pub fn fix_localization_file<F>(
    file: &LocalizationFile,
    use_hardlinks: bool,
    buf: &mut [u8],
    cancel_flag: &AtomicBool,
    mut on_chunk_bytes: F,
) -> Result<FixOutcome, String>
where
    F: FnMut(u64),
{
    verify_safe_copy_targets(file)?;

    if cancel_flag.load(Ordering::Relaxed) {
        return Ok(FixOutcome::Cancelled);
    }

    if !file.source_path.is_file() {
        return Err(format!(
            "Source file not found: '{}'",
            file.display_source_rel()
        ));
    }

    let mut fallback_reason: Option<String> = None;

    if use_hardlinks {
        match try_atomic_hardlink(file) {
            HardlinkAttempt::Linked => {
                on_chunk_bytes(file.source_size);
                return Ok(FixOutcome::Hardlinked {
                    logical_bytes: file.source_size,
                });
            }
            HardlinkAttempt::TargetLocked(err_msg) => {
                return Err(err_msg);
            }
            HardlinkAttempt::Unsupported(reason) => {
                fallback_reason = Some(reason);
            }
        }
    }

    stream_copy_atomic(file, buf, cancel_flag, fallback_reason, &mut on_chunk_bytes)
}

enum HardlinkAttempt {
    Linked,
    /// Target file exists and is locked / read-only — streaming copy would also fail on rename.
    TargetLocked(String),
    /// Volume or filesystem rejected `hard_link` — safe to fall back to streaming copy.
    Unsupported(String),
}

fn try_atomic_hardlink(file: &LocalizationFile) -> HardlinkAttempt {
    if !file.target_path.exists() {
        return match fs::hard_link(&file.source_path, &file.target_path) {
            Ok(()) => HardlinkAttempt::Linked,
            Err(e) => HardlinkAttempt::Unsupported(describe_io_error(&e)),
        };
    }

    // Target already exists (stub, mismatch, or outdated): stage a sibling hardlink and atomically rename.
    let temp_link = sibling_temp_path(&file.target_path, ".bo3fix.tmp_link");
    let _ = fs::remove_file(&temp_link);

    if let Err(e) = fs::hard_link(&file.source_path, &temp_link) {
        let _ = fs::remove_file(&temp_link);
        return HardlinkAttempt::Unsupported(describe_io_error(&e));
    }

    match fs::rename(&temp_link, &file.target_path) {
        Ok(()) => HardlinkAttempt::Linked,
        Err(e) => {
            let _ = fs::remove_file(&temp_link);
            HardlinkAttempt::TargetLocked(format!(
                "Failed to replace '{}': {}",
                file.display_target_rel(),
                describe_io_error(&e)
            ))
        }
    }
}

fn stream_copy_atomic<F>(
    file: &LocalizationFile,
    buf: &mut [u8],
    cancel_flag: &AtomicBool,
    fallback_reason: Option<String>,
    on_chunk_bytes: &mut F,
) -> Result<FixOutcome, String>
where
    F: FnMut(u64),
{
    // Fast non-destructive write-lock check before copying multi-GB .xpak data if target already exists.
    if file.target_path.exists() {
        OpenOptions::new()
            .write(true)
            .open(&file.target_path)
            .map_err(|e| {
                format!(
                    "Failed to write target '{}': {}",
                    file.display_target_rel(),
                    describe_io_error(&e)
                )
            })?;
    }

    // Per-file free disk space guard before allocating multi-GB `.bo3fix.part` data.
    if let Some(parent) = file.target_path.parent()
        && let Some(free_bytes) = available_disk_space(parent)
    {
        let needed = file.source_size.saturating_add(DISK_SPACE_HEADROOM_BYTES);
        if free_bytes < needed {
            return Err(format!(
                "Not enough free disk space for '{}' (requires {}, available {})",
                file.display_target_rel(),
                format_bytes(file.source_size),
                format_bytes(free_bytes)
            ));
        }
    }

    let mut reader = File::open(&file.source_path).map_err(|e| {
        format!(
            "Failed to open source '{}': {}",
            file.display_source_rel(),
            describe_io_error(&e)
        )
    })?;
    let source_mtime = reader.metadata().ok().and_then(|m| m.modified().ok());

    let part_path = sibling_temp_path(&file.target_path, ".bo3fix.part");
    let mut writer = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&part_path)
        .map_err(|e| {
            format!(
                "Failed to create staging file for '{}': {}",
                file.display_target_rel(),
                describe_io_error(&e)
            )
        })?;

    let mut total_written: u64 = 0;
    let mut unreported_bytes: u64 = 0;
    let mut last_report = Instant::now();

    let stream_res: Result<bool, String> = (|| {
        loop {
            if cancel_flag.load(Ordering::Relaxed) {
                return Ok(true);
            }

            let n = reader.read(buf).map_err(|e| {
                format!(
                    "Read error on '{}': {}",
                    file.display_source_rel(),
                    describe_io_error(&e)
                )
            })?;
            if n == 0 {
                break;
            }

            writer.write_all(&buf[..n]).map_err(|e| {
                format!(
                    "Write error on '{}': {}",
                    file.display_target_rel(),
                    describe_io_error(&e)
                )
            })?;

            let chunk = n as u64;
            total_written = total_written.saturating_add(chunk);
            unreported_bytes = unreported_bytes.saturating_add(chunk);

            if unreported_bytes >= PROGRESS_BYTE_STEP || last_report.elapsed() >= PROGRESS_INTERVAL
            {
                on_chunk_bytes(unreported_bytes);
                unreported_bytes = 0;
                last_report = Instant::now();
            }
        }

        writer.flush().map_err(|e| {
            format!(
                "Flush error on '{}': {}",
                file.display_target_rel(),
                describe_io_error(&e)
            )
        })?;

        if let Some(mtime) = source_mtime {
            let _ = writer.set_modified(mtime);
        }

        Ok(false)
    })();

    // Always close writer handle before renaming or deleting `.bo3fix.part` on Windows.
    drop(writer);

    match stream_res {
        Ok(true) => {
            let _ = fs::remove_file(&part_path);
            Ok(FixOutcome::Cancelled)
        }
        Ok(false) => {
            if let Err(e) = fs::rename(&part_path, &file.target_path) {
                let _ = fs::remove_file(&part_path);
                return Err(format!(
                    "Failed to finalize '{}': {}",
                    file.display_target_rel(),
                    describe_io_error(&e)
                ));
            }
            if unreported_bytes > 0 {
                on_chunk_bytes(unreported_bytes);
            }
            Ok(FixOutcome::Copied {
                bytes: total_written,
                fallback_reason,
            })
        }
        Err(err_msg) => {
            let _ = fs::remove_file(&part_path);
            Err(err_msg)
        }
    }
}

/// Safely remove a generated `ea_*` / `aa_*` localization file ONLY after verifying its matching
/// `en_*` source file exists in the exact same directory. Never touches `en_*` or base `zm_*` files.
pub fn reclaim_localization_file(file: &LocalizationFile) -> Result<ReclaimOutcome, String> {
    verify_safe_reclaim_target(file)?;

    // Also sweep any orphaned staging files for this target if present.
    let _ = fs::remove_file(sibling_temp_path(&file.target_path, ".bo3fix.part"));
    let _ = fs::remove_file(sibling_temp_path(&file.target_path, ".bo3fix.tmp_link"));

    let meta = match fs::metadata(&file.target_path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            return Err(format!(
                "Target '{}' is not a regular file.",
                file.display_target_rel()
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(ReclaimOutcome {
                removed: false,
                physical_bytes_freed: 0,
                was_hardlinked: false,
            });
        }
        Err(e) => {
            return Err(format!(
                "Could not inspect '{}': {}",
                file.display_target_rel(),
                describe_io_error(&e)
            ));
        }
    };

    let was_hardlinked = are_hardlinked_together(&file.source_path, &file.target_path);
    let physical_bytes_freed = if was_hardlinked { 0 } else { meta.len() };

    fs::remove_file(&file.target_path).map_err(|e| {
        format!(
            "Failed to remove '{}': {}",
            file.display_target_rel(),
            describe_io_error(&e)
        )
    })?;

    Ok(ReclaimOutcome {
        removed: true,
        physical_bytes_freed,
        was_hardlinked,
    })
}

fn sibling_temp_path(target_path: &Path, suffix: &str) -> PathBuf {
    let mut os = target_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Hard safety guard ensuring we ONLY ever read `en_*` localization files and ONLY ever write
/// `ea_*` or `aa_*` counterparts with the exact same stem/extension in the same directory.
fn verify_safe_copy_targets(file: &LocalizationFile) -> Result<(), String> {
    if !is_any_supported_en_file(&file.source_name) {
        return Err(format!(
            "Safety block: '{}' is not an en_ localization file.",
            file.source_name
        ));
    }

    let target_bytes = file.target_name.as_bytes();
    let valid_target_prefix = target_bytes.len() > 3
        && (target_bytes[..3].eq_ignore_ascii_case(b"ea_")
            || target_bytes[..3].eq_ignore_ascii_case(b"aa_"));
    if !valid_target_prefix {
        return Err(format!(
            "Safety block: target '{}' does not start with ea_ or aa_.",
            file.target_name
        ));
    }

    if !file.source_name[3..].eq_ignore_ascii_case(&file.target_name[3..]) {
        return Err(format!(
            "Safety block: source '{}' and target '{}' stems do not match.",
            file.source_name, file.target_name
        ));
    }

    if file
        .source_path
        .to_string_lossy()
        .eq_ignore_ascii_case(&file.target_path.to_string_lossy())
    {
        return Err("Safety block: source and target paths are identical.".to_string());
    }

    if file.source_path.parent() != file.target_path.parent() {
        return Err(
            "Safety block: target file must be in the same directory as source file.".to_string(),
        );
    }

    Ok(())
}

/// Extra safety guard before deleting a generated `ea_*`/`aa_*` file during Reclaim Disk Space:
/// enforces all `verify_safe_copy_targets` checks AND verifies the `en_*` source file currently exists.
fn verify_safe_reclaim_target(file: &LocalizationFile) -> Result<(), String> {
    verify_safe_copy_targets(file)?;

    let src_meta = fs::metadata(&file.source_path).map_err(|_| {
        format!(
            "Safety block: refusing to remove '{}' because original '{}' is missing!",
            file.display_target_rel(),
            file.display_source_rel()
        )
    })?;

    if !src_meta.is_file() {
        return Err(format!(
            "Safety block: original '{}' is not a valid file.",
            file.display_source_rel()
        ));
    }

    Ok(())
}

/// Produce human-friendly diagnostics for common Windows file-locking & disk errors.
pub fn describe_io_error(err: &io::Error) -> String {
    match err.raw_os_error() {
        Some(32) | Some(33) => {
            format!("File is in use by another process — close Black Ops III and retry ({err})")
        }
        Some(5) => {
            format!("Access denied — file may be locked by Black Ops III or read-only ({err})")
        }
        Some(112) => format!("Not enough free disk space on target drive ({err})"),
        _ => match err.kind() {
            io::ErrorKind::PermissionDenied => {
                format!("Permission denied or file locked by another process ({err})")
            }
            io::ErrorKind::NotFound => format!("File not found ({err})"),
            _ => err.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{MapStatus, ScanOptions, TargetPrefix, scan_single_map};

    #[test]
    fn hardlink_mode_links_missing_and_replaces_stub_atomically() {
        let dir = std::env::temp_dir().join(format!("bo3_hardlink_fix_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("snd")).unwrap();

        let base_content = b"BASE_MAP_DO_NOT_TOUCH";
        let en_ff_content = b"FULL_EN_FASTFILE_PAYLOAD_1234567890";
        let en_sabl_content = vec![0xCDu8; 64_000];

        fs::write(dir.join("zm_test.ff"), base_content).unwrap();
        fs::write(dir.join("en_zm_test.ff"), en_ff_content).unwrap();
        // Existing Orange stub to replace atomically
        fs::write(dir.join("ea_zm_test.ff"), b"stub").unwrap();
        fs::write(dir.join("snd").join("en_vox.sabl"), &en_sabl_content).unwrap();

        let opts = ScanOptions {
            prefix: TargetPrefix::Ea,
            include_sound_banks: true,
        };
        let (before, _) = scan_single_map(&dir, "8888".to_string(), opts);
        assert_eq!(before.status, MapStatus::IncompleteStub);
        assert_eq!(before.files.len(), 2);

        let cancel = AtomicBool::new(false);
        let mut buf = vec![0u8; 16 * 1024];

        for f in &before.files {
            let outcome = fix_localization_file(f, true, &mut buf, &cancel, |_| {}).unwrap();
            assert_eq!(
                outcome,
                FixOutcome::Hardlinked {
                    logical_bytes: f.source_size
                }
            );
        }

        let (after, _) = scan_single_map(&dir, "8888".to_string(), opts);
        assert_eq!(after.status, MapStatus::Ready);
        assert_eq!(after.hardlinked_count, 2);
        assert_eq!(after.reclaimable_physical_bytes, 0);
        assert_eq!(fs::read(dir.join("zm_test.ff")).unwrap(), base_content);

        // Reclaim removes generated hardlinks while keeping original en_ and base zm_ intact!
        for f in &after.files {
            let rec = reclaim_localization_file(f).unwrap();
            assert!(rec.removed);
            assert!(rec.was_hardlinked);
            assert_eq!(rec.physical_bytes_freed, 0);
        }
        assert!(dir.join("en_zm_test.ff").is_file());
        assert!(dir.join("snd").join("en_vox.sabl").is_file());
        assert!(!dir.join("ea_zm_test.ff").exists());
        assert!(!dir.join("snd").join("ea_vox.sabl").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_streaming_copy_overwrites_stub_syncs_mtime_and_reclaims_bytes() {
        let dir = std::env::temp_dir().join(format!("bo3_copy_fix_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("snd")).unwrap();

        let base_content = b"BASE_MAP_DO_NOT_TOUCH";
        let en_ff_content = b"FULL_EN_FASTFILE_PAYLOAD_1234567890";
        let en_xpak_content = vec![0xABu8; 200_000];

        fs::write(dir.join("zm_test.ff"), base_content).unwrap();
        fs::write(dir.join("en_zm_test.ff"), en_ff_content).unwrap();
        fs::write(dir.join("ea_zm_test.ff"), b"").unwrap();
        fs::write(dir.join("snd").join("en_snd.xpak"), &en_xpak_content).unwrap();

        let opts = ScanOptions {
            prefix: TargetPrefix::Ea,
            include_sound_banks: true,
        };
        let (before, _) = scan_single_map(&dir, "9999".to_string(), opts);
        assert_eq!(before.status, MapStatus::IncompleteStub);

        let cancel = AtomicBool::new(false);
        let mut buf = vec![0u8; 32 * 1024];
        let mut reported = 0u64;

        for f in &before.files {
            if f.status.needs_copy() {
                let res =
                    fix_localization_file(f, false, &mut buf, &cancel, |b| reported += b).unwrap();
                assert_eq!(
                    res,
                    FixOutcome::Copied {
                        bytes: f.source_size,
                        fallback_reason: None,
                    }
                );
            }
        }

        assert_eq!(
            reported,
            (en_ff_content.len() + en_xpak_content.len()) as u64
        );
        assert!(!dir.join("ea_zm_test.ff.bo3fix.part").exists());

        let (after, _) = scan_single_map(&dir, "9999".to_string(), opts);
        assert_eq!(after.status, MapStatus::Ready);
        assert_eq!(after.hardlinked_count, 0);
        assert_eq!(
            after.reclaimable_physical_bytes,
            (en_ff_content.len() + en_xpak_content.len()) as u64
        );

        // Reclaim physical bytes and verify en_ + zm_ files are untouched
        let mut freed = 0u64;
        for f in &after.files {
            let rec = reclaim_localization_file(f).unwrap();
            assert!(rec.removed);
            assert!(!rec.was_hardlinked);
            freed += rec.physical_bytes_freed;
        }
        assert_eq!(freed, (en_ff_content.len() + en_xpak_content.len()) as u64);
        assert_eq!(fs::read(dir.join("zm_test.ff")).unwrap(), base_content);
        assert_eq!(fs::read(dir.join("en_zm_test.ff")).unwrap(), en_ff_content);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safety_guards_reject_base_files_and_missing_en_on_reclaim() {
        let bad = LocalizationFile {
            subdir: None,
            source_path: "C:\\fake\\zm_map.ff".into(),
            target_path: "C:\\fake\\ea_map.ff".into(),
            source_name: "zm_map.ff".into(),
            target_name: "ea_map.ff".into(),
            source_size: 100,
            target_size: None,
            status: crate::scanner::FileStatus::Missing,
            is_hardlinked: false,
            reclaimable_physical_bytes: 0,
            is_sound_bank: false,
        };
        assert!(verify_safe_copy_targets(&bad).is_err());

        // Reclaim must refuse if en_ original does not exist on disk!
        let dir = std::env::temp_dir().join(format!("bo3_reclaim_guard_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let orphan_ea = dir.join("ea_orphan.ff");
        fs::write(&orphan_ea, b"do_not_delete_orphan").unwrap();

        let orphan_entry = LocalizationFile {
            subdir: None,
            source_path: dir.join("en_orphan.ff"),
            target_path: orphan_ea.clone(),
            source_name: "en_orphan.ff".into(),
            target_name: "ea_orphan.ff".into(),
            source_size: 20,
            target_size: Some(20),
            status: crate::scanner::FileStatus::Ready,
            is_hardlinked: false,
            reclaimable_physical_bytes: 20,
            is_sound_bank: false,
        };
        assert!(reclaim_localization_file(&orphan_entry).is_err());
        assert!(orphan_ea.is_file());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handles_windows_file_in_use_gracefully_in_both_modes() {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            let dir = std::env::temp_dir().join(format!("bo3_lock_v2_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();

            let src = dir.join("en_locked.ff");
            let dst = dir.join("ea_locked.ff");
            fs::write(&src, b"payload_bytes").unwrap();
            fs::write(&dst, b"stub").unwrap();

            let _exclusive_lock = OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&dst)
                .unwrap();

            let opts = ScanOptions::default();
            let (map, _) = scan_single_map(&dir, "777".to_string(), opts);
            let cancel = AtomicBool::new(false);
            let mut buf = vec![0u8; 4096];

            for mode in [true, false] {
                let err = fix_localization_file(&map.files[0], mode, &mut buf, &cancel, |_| {})
                    .expect_err("locked file must return clean error");
                assert!(
                    err.contains("in use")
                        || err.contains("Permission denied")
                        || err.contains("Access denied"),
                    "unexpected error message (hardlink={mode}): {err}"
                );
            }

            drop(_exclusive_lock);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn cancellation_cleans_up_part_file_and_preserves_existing_target() {
        let dir = std::env::temp_dir().join(format!("bo3_cancel_v2_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 6 MiB payload (> PROGRESS_BYTE_STEP = 4 MiB) so `on_chunk_bytes` fires mid-stream!
        fs::write(dir.join("en_big.xpak"), vec![0x55u8; 6 * 1024 * 1024]).unwrap();
        fs::write(dir.join("aa_big.xpak"), b"existing_stub").unwrap();

        let opts = ScanOptions {
            prefix: TargetPrefix::Aa,
            include_sound_banks: true,
        };
        let (map, _) = scan_single_map(&dir, "555".to_string(), opts);

        // Trigger cancel after the first 4 KB chunk has been written to `.bo3fix.part`!
        let cancel = AtomicBool::new(false);
        let mut buf = vec![0u8; 4096];
        let outcome = fix_localization_file(&map.files[0], false, &mut buf, &cancel, |_| {
            cancel.store(true, Ordering::Relaxed);
        })
        .unwrap();

        assert_eq!(outcome, FixOutcome::Cancelled);
        assert!(!dir.join("aa_big.xpak.bo3fix.part").exists());
        // Existing target was NOT destroyed or half-overwritten!
        assert_eq!(fs::read(dir.join("aa_big.xpak")).unwrap(), b"existing_stub");

        let _ = fs::remove_dir_all(&dir);
    }
}
