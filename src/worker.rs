use crate::fixer::{
    COPY_BUFFER_BYTES, DISK_SPACE_HEADROOM_BYTES, FixOutcome, fix_localization_file,
    reclaim_localization_file,
};
use crate::formatting::format_bytes;
use crate::platform::{available_disk_space, is_bo3_running};
use crate::scanner::{MapEntry, ScanOptions, scan_single_map, scan_workshop_dir};
use crate::updater::{self, UpdateInfo};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const BO3_POLL_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug)]
pub enum WorkerCommand {
    Scan {
        root: PathBuf,
        options: ScanOptions,
    },
    FixMaps {
        root: PathBuf,
        maps: Vec<MapEntry>,
        options: ScanOptions,
        use_hardlinks: bool,
    },
    ReclaimMaps {
        root: PathBuf,
        maps: Vec<MapEntry>,
        options: ScanOptions,
    },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderPickTarget {
    Workshop,
    Players,
}

#[derive(Debug)]
pub enum WorkerEvent {
    ScanStarted {
        root: PathBuf,
    },
    ScanFinished {
        root: PathBuf,
        options: ScanOptions,
        maps: Vec<MapEntry>,
        warnings: Vec<String>,
        error: Option<String>,
        duration_ms: u128,
        free_disk_bytes: Option<u64>,
        bo3_running: bool,
    },
    FixStarted {
        total_maps: usize,
        total_files: usize,
        total_bytes: u64,
        is_reclaim: bool,
    },
    FixProgress {
        current_map_title: String,
        current_file_label: String,
        completed_files: usize,
        total_files: usize,
        processed_bytes: u64,
        total_bytes: u64,
        elapsed_ms: u64,
    },
    MapUpdated(MapEntry),
    Log {
        level: LogLevel,
        message: String,
    },
    FixFinished {
        fixed_maps: usize,
        failed_maps: usize,
        processed_files: usize,
        hardlinked_files: usize,
        copied_files: usize,
        physical_bytes_delta: u64,
        cancelled: bool,
        is_reclaim: bool,
        free_disk_bytes: Option<u64>,
        bo3_running: bool,
    },
    FolderPicked {
        target: FolderPickTarget,
        path: Option<PathBuf>,
    },
    /// Emitted by the 3-second background monitor whenever `BlackOps3.exe` starts or exits.
    Bo3ProcessState(bool),
    /// Emitted once on startup if a newer stable GitHub Release is detected.
    UpdateAvailable(UpdateInfo),
}

/// Manages a lightweight background worker thread for scanning, fixing, and reclaiming files,
/// a 3-second Condvar-backed `BlackOps3.exe` monitor, and one-shot off-thread dialogs/update checks.
pub struct BackgroundWorker {
    cmd_tx: Sender<WorkerCommand>,
    event_tx: Sender<WorkerEvent>,
    event_rx: Receiver<WorkerEvent>,
    cancel_flag: Arc<AtomicBool>,
    monitor_stop: Arc<(Mutex<bool>, Condvar)>,
    egui_ctx: egui::Context,
    handle: Option<JoinHandle<()>>,
    monitor_handle: Option<JoinHandle<()>>,
}

impl BackgroundWorker {
    pub fn spawn(egui_ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel_flag);
        let worker_event_tx = event_tx.clone();
        let worker_ctx = egui_ctx.clone();

        let handle = thread::Builder::new()
            .name("bo3-fixer-worker".to_string())
            .spawn(move || {
                worker_loop(cmd_rx, worker_event_tx, worker_cancel, worker_ctx);
            })
            .expect("failed to spawn background worker thread");

        let monitor_stop = Arc::new((Mutex::new(false), Condvar::new()));
        let monitor_stop_ref = Arc::clone(&monitor_stop);
        let monitor_tx = event_tx.clone();
        let monitor_ctx = egui_ctx.clone();

        let monitor_handle = thread::Builder::new()
            .name("bo3-proc-watch".to_string())
            .spawn(move || {
                bo3_process_monitor_loop(monitor_stop_ref, monitor_tx, monitor_ctx);
            })
            .expect("failed to spawn BO3 process monitor thread");

        Self {
            cmd_tx,
            event_tx,
            event_rx,
            cancel_flag,
            monitor_stop,
            egui_ctx,
            handle: Some(handle),
            monitor_handle: Some(monitor_handle),
        }
    }

    /// Run a silent, one-shot off-thread GitHub latest release check via native WinHTTP.
    pub fn spawn_update_check(&self) {
        let tx = self.event_tx.clone();
        let ctx = self.egui_ctx.clone();
        let _ = thread::Builder::new()
            .name("bo3-update-check".to_string())
            .spawn(move || {
                if let Some(info) = updater::check_for_update() {
                    send_event(&tx, &ctx, WorkerEvent::UpdateAvailable(info));
                }
            });
    }

    pub fn request_scan(&self, root: PathBuf, options: ScanOptions) {
        self.cancel_flag.store(false, Ordering::Relaxed);
        let _ = self.cmd_tx.send(WorkerCommand::Scan { root, options });
    }

    pub fn request_fix(
        &self,
        root: PathBuf,
        maps: Vec<MapEntry>,
        options: ScanOptions,
        use_hardlinks: bool,
    ) {
        self.cancel_flag.store(false, Ordering::Relaxed);
        let _ = self.cmd_tx.send(WorkerCommand::FixMaps {
            root,
            maps,
            options,
            use_hardlinks,
        });
    }

    pub fn request_reclaim(&self, root: PathBuf, maps: Vec<MapEntry>, options: ScanOptions) {
        self.cancel_flag.store(false, Ordering::Relaxed);
        let _ = self.cmd_tx.send(WorkerCommand::ReclaimMaps {
            root,
            maps,
            options,
        });
    }

    /// Spawn the native Windows folder picker (`rfd`) off the UI thread so window repaints stay smooth.
    pub fn spawn_folder_picker(&self, target: FolderPickTarget, initial_dir: Option<PathBuf>) {
        let tx = self.event_tx.clone();
        let ctx = self.egui_ctx.clone();
        let title = match target {
            FolderPickTarget::Workshop => "Select Black Ops III Steam Workshop Folder (311210)",
            FolderPickTarget::Players => {
                "Select Black Ops III Config Folder (Call of Duty Black Ops III\\players)"
            }
        };
        let _ = thread::Builder::new()
            .name("bo3-folder-dialog".to_string())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new().set_title(title);
                if let Some(dir) = initial_dir {
                    dialog = dialog.set_directory(dir);
                }
                let picked = dialog.pick_folder();
                send_event(
                    &tx,
                    &ctx,
                    WorkerEvent::FolderPicked {
                        target,
                        path: picked,
                    },
                );
            });
    }

    pub fn request_cancel(&self) {
        self.cancel_flag.store(true, Ordering::Relaxed);
    }

    pub fn try_recv(&self) -> Option<WorkerEvent> {
        self.event_rx.try_recv().ok()
    }

    pub fn shutdown(&mut self) {
        self.cancel_flag.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);

        let (lock, cvar) = &*self.monitor_stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }

        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.monitor_handle.take() {
            let _ = handle.join();
        }
    }
}

fn bo3_process_monitor_loop(
    stop: Arc<(Mutex<bool>, Condvar)>,
    event_tx: Sender<WorkerEvent>,
    ctx: egui::Context,
) {
    let mut last_running = is_bo3_running();
    send_event(&event_tx, &ctx, WorkerEvent::Bo3ProcessState(last_running));

    let (lock, cvar) = &*stop;
    let Ok(mut stopped) = lock.lock() else {
        return;
    };

    while !*stopped {
        let (guard, _) = match cvar.wait_timeout(stopped, BO3_POLL_INTERVAL) {
            Ok(res) => res,
            Err(_) => break,
        };
        stopped = guard;
        if *stopped {
            break;
        }
        drop(stopped);

        let running = is_bo3_running();
        if running != last_running {
            last_running = running;
            send_event(&event_tx, &ctx, WorkerEvent::Bo3ProcessState(running));
        }

        stopped = match lock.lock() {
            Ok(g) => g,
            Err(_) => break,
        };
    }
}

fn send_event(tx: &Sender<WorkerEvent>, ctx: &egui::Context, event: WorkerEvent) {
    let _ = tx.send(event);
    ctx.request_repaint();
}

fn worker_loop(
    cmd_rx: Receiver<WorkerCommand>,
    event_tx: Sender<WorkerEvent>,
    cancel_flag: Arc<AtomicBool>,
    ctx: egui::Context,
) {
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCommand::Scan { root, options } => {
                send_event(
                    &event_tx,
                    &ctx,
                    WorkerEvent::ScanStarted { root: root.clone() },
                );

                let started = Instant::now();
                let free_disk_bytes = available_disk_space(&root);
                let bo3_running = is_bo3_running();

                match scan_workshop_dir(&root, options) {
                    Ok(out) => {
                        send_event(
                            &event_tx,
                            &ctx,
                            WorkerEvent::ScanFinished {
                                root,
                                options,
                                maps: out.maps,
                                warnings: out.warnings,
                                error: None,
                                duration_ms: started.elapsed().as_millis(),
                                free_disk_bytes,
                                bo3_running,
                            },
                        );
                    }
                    Err(err) => {
                        send_event(
                            &event_tx,
                            &ctx,
                            WorkerEvent::ScanFinished {
                                root,
                                options,
                                maps: Vec::new(),
                                warnings: Vec::new(),
                                error: Some(err),
                                duration_ms: started.elapsed().as_millis(),
                                free_disk_bytes,
                                bo3_running,
                            },
                        );
                    }
                }
            }

            WorkerCommand::FixMaps {
                root,
                maps,
                options,
                use_hardlinks,
            } => {
                run_fix_batch(
                    &root,
                    maps,
                    options,
                    use_hardlinks,
                    &event_tx,
                    &cancel_flag,
                    &ctx,
                );
            }

            WorkerCommand::ReclaimMaps {
                root,
                maps,
                options,
            } => {
                run_reclaim_batch(&root, maps, options, &event_tx, &cancel_flag, &ctx);
            }

            WorkerCommand::Shutdown => break,
        }
    }
}

fn run_fix_batch(
    root: &Path,
    maps: Vec<MapEntry>,
    options: ScanOptions,
    use_hardlinks: bool,
    event_tx: &Sender<WorkerEvent>,
    cancel_flag: &AtomicBool,
    ctx: &egui::Context,
) {
    let actionable: Vec<MapEntry> = maps
        .into_iter()
        .filter(|m| m.status.needs_action() && m.files_to_copy > 0)
        .collect();

    if actionable.is_empty() {
        send_event(
            event_tx,
            ctx,
            WorkerEvent::Log {
                level: LogLevel::Info,
                message: "No maps require fixing for the selected prefix.".to_string(),
            },
        );
        send_event(
            event_tx,
            ctx,
            WorkerEvent::FixFinished {
                fixed_maps: 0,
                failed_maps: 0,
                processed_files: 0,
                hardlinked_files: 0,
                copied_files: 0,
                physical_bytes_delta: 0,
                cancelled: false,
                is_reclaim: false,
                free_disk_bytes: available_disk_space(root),
                bo3_running: is_bo3_running(),
            },
        );
        return;
    }

    let total_maps = actionable.len();
    let total_files: usize = actionable.iter().map(|m| m.files_to_copy).sum();
    let total_bytes: u64 = actionable.iter().map(|m| m.bytes_to_copy).sum();

    // Pre-flight check 1: Warn proactively if BlackOps3.exe is running.
    if is_bo3_running() {
        send_event(
            event_tx,
            ctx,
            WorkerEvent::Log {
                level: LogLevel::Warning,
                message: "BlackOps3.exe is currently running — any map currently loaded in-game may be locked.".to_string(),
            },
        );
    }

    // Pre-flight check 2: Upfront volume free-space check when full streaming copy mode is selected.
    if !use_hardlinks
        && let Some(free_bytes) = available_disk_space(root)
        && free_bytes < total_bytes.saturating_add(DISK_SPACE_HEADROOM_BYTES)
    {
        send_event(
            event_tx,
            ctx,
            WorkerEvent::Log {
                level: LogLevel::Error,
                message: format!(
                    "Aborted batch copy: need {} free on drive, but only {} is available. Enable Hardlink Mode (0 B) or free disk space.",
                    format_bytes(total_bytes),
                    format_bytes(free_bytes)
                ),
            },
        );
        send_event(
            event_tx,
            ctx,
            WorkerEvent::FixFinished {
                fixed_maps: 0,
                failed_maps: total_maps,
                processed_files: 0,
                hardlinked_files: 0,
                copied_files: 0,
                physical_bytes_delta: 0,
                cancelled: false,
                is_reclaim: false,
                free_disk_bytes: Some(free_bytes),
                bo3_running: is_bo3_running(),
            },
        );
        return;
    }

    let started = Instant::now();
    send_event(
        event_tx,
        ctx,
        WorkerEvent::FixStarted {
            total_maps,
            total_files,
            total_bytes,
            is_reclaim: false,
        },
    );

    let mode_label = if use_hardlinks {
        "Hardlink Mode (0 B disk, auto-fallback to copy)"
    } else {
        "Full Copy Mode"
    };
    send_event(
        event_tx,
        ctx,
        WorkerEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "Starting {} fix [{}] for {} map(s) ({} file(s), {} logical)...",
                options.prefix.as_str(),
                mode_label,
                total_maps,
                total_files,
                format_bytes(total_bytes)
            ),
        },
    );

    let mut copy_buf = Vec::new();
    let mut completed_files = 0usize;
    let mut hardlinked_files = 0usize;
    let mut copied_files = 0usize;
    let mut processed_bytes = 0u64;
    let mut physical_bytes_written = 0u64;
    let mut fixed_maps = 0usize;
    let mut failed_maps = 0usize;
    let mut was_cancelled = false;
    let mut logged_fallback_notice = false;

    for map in actionable {
        if cancel_flag.load(Ordering::Relaxed) {
            was_cancelled = true;
            break;
        }

        let mut map_had_error = false;
        let mut map_files_done = 0usize;

        for file in &map.files {
            if !file.status.needs_copy() {
                continue;
            }
            if cancel_flag.load(Ordering::Relaxed) {
                was_cancelled = true;
                break;
            }

            // Lazily allocate the 1 MiB copy buffer only if a streaming copy is actually needed!
            if !use_hardlinks && copy_buf.is_empty() {
                copy_buf.resize(COPY_BUFFER_BYTES, 0);
            } else if use_hardlinks && copy_buf.is_empty() {
                // Keep a tiny slice unless fallback needs full buffer; allocate full buffer on demand.
                copy_buf.resize(COPY_BUFFER_BYTES, 0);
            }

            let file_label = format!(
                "{} -> {}",
                file.display_source_rel(),
                file.display_target_rel()
            );

            send_event(
                event_tx,
                ctx,
                WorkerEvent::FixProgress {
                    current_map_title: map.title.clone(),
                    current_file_label: file_label.clone(),
                    completed_files,
                    total_files,
                    processed_bytes,
                    total_bytes,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                },
            );

            let map_title_ref = map.title.clone();
            let file_label_ref = file_label.clone();

            match fix_localization_file(
                file,
                use_hardlinks,
                &mut copy_buf,
                cancel_flag,
                |chunk_bytes| {
                    processed_bytes = processed_bytes.saturating_add(chunk_bytes);
                    send_event(
                        event_tx,
                        ctx,
                        WorkerEvent::FixProgress {
                            current_map_title: map_title_ref.clone(),
                            current_file_label: file_label_ref.clone(),
                            completed_files,
                            total_files,
                            processed_bytes,
                            total_bytes,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        },
                    );
                },
            ) {
                Ok(FixOutcome::Hardlinked { logical_bytes }) => {
                    completed_files += 1;
                    hardlinked_files += 1;
                    map_files_done += 1;
                    let verb = if file.target_size.is_some() {
                        "Replaced stub with hardlink"
                    } else {
                        "Hardlinked"
                    };
                    send_event(
                        event_tx,
                        ctx,
                        WorkerEvent::Log {
                            level: LogLevel::Success,
                            message: format!(
                                "[{}] {}: {} ({}, 0 B disk used)",
                                map.title,
                                verb,
                                file_label,
                                format_bytes(logical_bytes)
                            ),
                        },
                    );
                }
                Ok(FixOutcome::Copied {
                    bytes,
                    fallback_reason,
                }) => {
                    completed_files += 1;
                    copied_files += 1;
                    map_files_done += 1;
                    physical_bytes_written = physical_bytes_written.saturating_add(bytes);

                    if let Some(reason) = fallback_reason
                        && !logged_fallback_notice
                    {
                        logged_fallback_notice = true;
                        send_event(
                            event_tx,
                            ctx,
                            WorkerEvent::Log {
                                level: LogLevel::Warning,
                                message: format!(
                                    "Hardlink unsupported on this volume ({reason}); automatically fell back to safe streaming copy."
                                ),
                            },
                        );
                    }

                    let verb = if file.target_size.is_some() {
                        "Updated copy"
                    } else {
                        "Copied"
                    };
                    send_event(
                        event_tx,
                        ctx,
                        WorkerEvent::Log {
                            level: LogLevel::Success,
                            message: format!(
                                "[{}] {}: {} ({})",
                                map.title,
                                verb,
                                file_label,
                                format_bytes(bytes)
                            ),
                        },
                    );
                }
                Ok(FixOutcome::Cancelled) => {
                    was_cancelled = true;
                    send_event(
                        event_tx,
                        ctx,
                        WorkerEvent::Log {
                            level: LogLevel::Warning,
                            message: format!(
                                "[{}] Cancelled on {} (staging .part file cleaned up).",
                                map.title, file_label
                            ),
                        },
                    );
                    break;
                }
                Err(err_msg) => {
                    map_had_error = true;
                    send_event(
                        event_tx,
                        ctx,
                        WorkerEvent::Log {
                            level: LogLevel::Error,
                            message: format!("[{}] {}", map.title, err_msg),
                        },
                    );
                }
            }
        }

        let (updated_map, scan_warnings) = scan_single_map(&map.path, map.id.clone(), options);
        for w in scan_warnings {
            send_event(
                event_tx,
                ctx,
                WorkerEvent::Log {
                    level: LogLevel::Warning,
                    message: w,
                },
            );
        }
        send_event(event_tx, ctx, WorkerEvent::MapUpdated(updated_map));

        if map_had_error {
            failed_maps += 1;
        } else if !was_cancelled && map_files_done > 0 {
            fixed_maps += 1;
        }

        if was_cancelled {
            break;
        }
    }

    let elapsed_ms = started.elapsed().as_millis() as u64;
    send_event(
        event_tx,
        ctx,
        WorkerEvent::FixProgress {
            current_map_title: String::new(),
            current_file_label: if was_cancelled {
                "Cancelled".to_string()
            } else {
                "Completed".to_string()
            },
            completed_files,
            total_files,
            processed_bytes,
            total_bytes,
            elapsed_ms,
        },
    );

    let summary_level = if failed_maps > 0 {
        LogLevel::Error
    } else if was_cancelled {
        LogLevel::Warning
    } else {
        LogLevel::Success
    };

    let disk_note = if hardlinked_files > 0 && copied_files == 0 {
        format!("0 B extra disk used ({hardlinked_files} hardlinked)")
    } else if hardlinked_files > 0 {
        format!(
            "{} written ({hardlinked_files} hardlinked, {copied_files} copied)",
            format_bytes(physical_bytes_written)
        )
    } else {
        format!("{} written", format_bytes(physical_bytes_written))
    };

    let summary = if was_cancelled {
        format!(
            "Cancelled after {elapsed_ms} ms: {fixed_maps} map(s) fixed, {completed_files} file(s) ({disk_note})."
        )
    } else if failed_maps > 0 {
        format!(
            "Finished with errors in {elapsed_ms} ms: {fixed_maps} fixed, {failed_maps} failed, {completed_files} file(s) ({disk_note})."
        )
    } else {
        format!(
            "Done in {elapsed_ms} ms! Fixed {fixed_maps} map(s), {completed_files} file(s) — {disk_note}."
        )
    };

    send_event(
        event_tx,
        ctx,
        WorkerEvent::Log {
            level: summary_level,
            message: summary,
        },
    );
    send_event(
        event_tx,
        ctx,
        WorkerEvent::FixFinished {
            fixed_maps,
            failed_maps,
            processed_files: completed_files,
            hardlinked_files,
            copied_files,
            physical_bytes_delta: physical_bytes_written,
            cancelled: was_cancelled,
            is_reclaim: false,
            free_disk_bytes: available_disk_space(root),
            bo3_running: is_bo3_running(),
        },
    );
}

fn run_reclaim_batch(
    root: &Path,
    maps: Vec<MapEntry>,
    options: ScanOptions,
    event_tx: &Sender<WorkerEvent>,
    cancel_flag: &AtomicBool,
    ctx: &egui::Context,
) {
    let actionable: Vec<MapEntry> = maps
        .into_iter()
        .filter(|m| m.target_present_count > 0)
        .collect();

    if actionable.is_empty() {
        send_event(
            event_tx,
            ctx,
            WorkerEvent::Log {
                level: LogLevel::Info,
                message: "No generated target files found to reclaim.".to_string(),
            },
        );
        send_event(
            event_tx,
            ctx,
            WorkerEvent::FixFinished {
                fixed_maps: 0,
                failed_maps: 0,
                processed_files: 0,
                hardlinked_files: 0,
                copied_files: 0,
                physical_bytes_delta: 0,
                cancelled: false,
                is_reclaim: true,
                free_disk_bytes: available_disk_space(root),
                bo3_running: is_bo3_running(),
            },
        );
        return;
    }

    let total_maps = actionable.len();
    let total_files: usize = actionable.iter().map(|m| m.target_present_count).sum();
    let total_bytes: u64 = actionable
        .iter()
        .map(|m| m.reclaimable_physical_bytes)
        .sum();

    if is_bo3_running() {
        send_event(
            event_tx,
            ctx,
            WorkerEvent::Log {
                level: LogLevel::Warning,
                message: "BlackOps3.exe is running — open files may not be removable until the game is closed.".to_string(),
            },
        );
    }

    let started = Instant::now();
    send_event(
        event_tx,
        ctx,
        WorkerEvent::FixStarted {
            total_maps,
            total_files,
            total_bytes,
            is_reclaim: true,
        },
    );
    send_event(
        event_tx,
        ctx,
        WorkerEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "Reclaiming {} generated {} file(s) across {} map(s) (~{} physical disk space)...",
                total_files,
                options.prefix.as_str(),
                total_maps,
                format_bytes(total_bytes)
            ),
        },
    );

    let mut removed_files = 0usize;
    let mut removed_links = 0usize;
    let mut removed_copies = 0usize;
    let mut freed_bytes = 0u64;
    let mut cleaned_maps = 0usize;
    let mut failed_maps = 0usize;
    let mut was_cancelled = false;

    for map in actionable {
        if cancel_flag.load(Ordering::Relaxed) {
            was_cancelled = true;
            break;
        }

        let mut map_had_error = false;
        let mut map_removed = 0usize;

        for file in &map.files {
            if file.target_size.is_none() {
                continue;
            }
            if cancel_flag.load(Ordering::Relaxed) {
                was_cancelled = true;
                break;
            }

            let target_rel = file.display_target_rel();
            match reclaim_localization_file(file) {
                Ok(outcome) if outcome.removed => {
                    removed_files += 1;
                    map_removed += 1;
                    if outcome.was_hardlinked {
                        removed_links += 1;
                    } else {
                        removed_copies += 1;
                        freed_bytes = freed_bytes.saturating_add(outcome.physical_bytes_freed);
                    }
                    send_event(
                        event_tx,
                        ctx,
                        WorkerEvent::FixProgress {
                            current_map_title: map.title.clone(),
                            current_file_label: format!("Removed {target_rel}"),
                            completed_files: removed_files,
                            total_files,
                            processed_bytes: freed_bytes,
                            total_bytes,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        },
                    );
                }
                Ok(_) => {}
                Err(err_msg) => {
                    map_had_error = true;
                    send_event(
                        event_tx,
                        ctx,
                        WorkerEvent::Log {
                            level: LogLevel::Error,
                            message: format!("[{}] {}", map.title, err_msg),
                        },
                    );
                }
            }
        }

        let (updated_map, _) = scan_single_map(&map.path, map.id.clone(), options);
        send_event(event_tx, ctx, WorkerEvent::MapUpdated(updated_map));

        if map_had_error {
            failed_maps += 1;
        } else if map_removed > 0 {
            cleaned_maps += 1;
        }
    }

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let level = if failed_maps > 0 {
        LogLevel::Error
    } else if was_cancelled {
        LogLevel::Warning
    } else {
        LogLevel::Success
    };

    send_event(
        event_tx,
        ctx,
        WorkerEvent::Log {
            level,
            message: format!(
                "Reclaim complete in {elapsed_ms} ms: removed {removed_files} {} file(s) ({removed_copies} copies, {removed_links} hardlinks) across {cleaned_maps} map(s), freed {} on disk. Original en_ files untouched.",
                options.prefix.as_str(),
                format_bytes(freed_bytes)
            ),
        },
    );

    send_event(
        event_tx,
        ctx,
        WorkerEvent::FixFinished {
            fixed_maps: cleaned_maps,
            failed_maps,
            processed_files: removed_files,
            hardlinked_files: removed_links,
            copied_files: removed_copies,
            physical_bytes_delta: freed_bytes,
            cancelled: was_cancelled,
            is_reclaim: true,
            free_disk_bytes: available_disk_space(root),
            bo3_running: is_bo3_running(),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{MapStatus, TargetPrefix};
    use std::fs;
    use std::time::Duration;

    #[test]
    fn background_worker_scans_hardlinks_and_reclaims_end_to_end() {
        let root = std::env::temp_dir().join(format!("bo3_worker_v2_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        // Map 1: Missing ea_ (root .ff + snd .sabs)
        let m1 = root.join("200001");
        fs::create_dir_all(m1.join("snd")).unwrap();
        fs::write(m1.join("workshop.json"), r#"{"Title": "Leviathan"}"#).unwrap();
        fs::write(m1.join("zm_leviathan.ff"), b"BASE_DO_NOT_TOUCH").unwrap();
        fs::write(m1.join("en_zm_leviathan.ff"), vec![1u8; 4096]).unwrap();
        fs::write(m1.join("snd").join("en_lev_snd.sabs"), vec![2u8; 8192]).unwrap();

        // Map 2: Stub ea_
        let m2 = root.join("200002");
        fs::create_dir_all(&m2).unwrap();
        fs::write(m2.join("workshop.json"), r#"{"Title": "Town Reimagined"}"#).unwrap();
        fs::write(m2.join("en_zm_town.xpak"), vec![3u8; 16_384]).unwrap();
        fs::write(m2.join("ea_zm_town.xpak"), b"tiny").unwrap();

        let opts = ScanOptions {
            prefix: TargetPrefix::Ea,
            include_sound_banks: true,
        };
        let ctx = egui::Context::default();
        let mut worker = BackgroundWorker::spawn(ctx);

        // 1. Scan
        worker.request_scan(root.clone(), opts);
        let mut scanned_maps = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(WorkerEvent::ScanFinished { maps, error, .. }) = worker.try_recv() {
                assert!(error.is_none());
                scanned_maps = maps;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(scanned_maps.len(), 2);

        // 2. Fix via Full Copy first so physical space is allocated, then test Reclaim, then Hardlink!
        worker.request_fix(root.clone(), scanned_maps, opts, false);
        let mut ready_maps = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(ev) = worker.try_recv() {
                match ev {
                    WorkerEvent::MapUpdated(m) => ready_maps.push(m),
                    WorkerEvent::FixFinished {
                        fixed_maps,
                        copied_files,
                        physical_bytes_delta,
                        ..
                    } => {
                        assert_eq!(fixed_maps, 2);
                        assert_eq!(copied_files, 3);
                        assert_eq!(physical_bytes_delta, 4096 + 8192 + 16_384);
                        break;
                    }
                    _ => {}
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(ready_maps.iter().all(|m| m.status == MapStatus::Ready));

        // 3. Reclaim physical space
        worker.request_reclaim(root.clone(), ready_maps, opts);
        let mut after_reclaim = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(ev) = worker.try_recv() {
                match ev {
                    WorkerEvent::MapUpdated(m) => after_reclaim.push(m),
                    WorkerEvent::FixFinished {
                        is_reclaim,
                        processed_files,
                        physical_bytes_delta,
                        ..
                    } => {
                        assert!(is_reclaim);
                        assert_eq!(processed_files, 3);
                        assert_eq!(physical_bytes_delta, 4096 + 8192 + 16_384);
                        break;
                    }
                    _ => {}
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(
            after_reclaim
                .iter()
                .all(|m| m.status == MapStatus::NeedsFix)
        );

        // 4. Fix via Default Hardlink Mode (0 B extra disk space!)
        worker.request_fix(root.clone(), after_reclaim, opts, true);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut hardlinked_done = false;
        while Instant::now() < deadline {
            if let Some(WorkerEvent::FixFinished {
                fixed_maps,
                hardlinked_files,
                physical_bytes_delta,
                ..
            }) = worker.try_recv()
            {
                assert_eq!(fixed_maps, 2);
                assert_eq!(hardlinked_files, 3);
                assert_eq!(physical_bytes_delta, 0);
                hardlinked_done = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(hardlinked_done);
        assert_eq!(
            fs::read(m1.join("zm_leviathan.ff")).unwrap(),
            b"BASE_DO_NOT_TOUCH"
        );

        worker.shutdown();
        let _ = fs::remove_dir_all(&root);
    }
}
