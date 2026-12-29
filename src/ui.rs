use crate::formatting::{current_time_hms, format_bytes};
use crate::keybinds::{self, KeybindsInspection, PRESET_KEYS, RestartKeybindConfig};
use crate::platform;
use crate::scanner::{FileStatus, MapEntry, MapStatus, ScanOptions, TargetPrefix};
use crate::steam::{self, DetectionSource};
use crate::updater::UpdateInfo;
use crate::worker::{BackgroundWorker, FolderPickTarget, LogLevel, WorkerEvent};
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Id, Key, Layout,
    Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// High-Contrast Obsidian & BO3 Ember Palette
// ---------------------------------------------------------------------------
const BG_APP: Color32 = Color32::from_rgb(13, 15, 20);
const BG_PANEL: Color32 = Color32::from_rgb(19, 23, 31);
const BG_SURFACE: Color32 = Color32::from_rgb(26, 31, 41);
const BG_ROW_ALT: Color32 = Color32::from_rgb(17, 20, 27);
const BG_ROW_HOVER: Color32 = Color32::from_rgb(28, 34, 46);
const BG_DRAWER: Color32 = Color32::from_rgb(15, 18, 25);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(40, 48, 63);
const BORDER_ACTIVE: Color32 = Color32::from_rgb(71, 85, 109);

const TEXT_PRIMARY: Color32 = Color32::from_rgb(241, 245, 249);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(148, 163, 184);
const TEXT_MUTED: Color32 = Color32::from_rgb(100, 116, 139);

const ACCENT_ORANGE: Color32 = Color32::from_rgb(234, 88, 12);
const ACCENT_ORANGE_BRIGHT: Color32 = Color32::from_rgb(249, 115, 22);
const DANGER_RED: Color32 = Color32::from_rgb(220, 38, 38);

const STATUS_GREEN: Color32 = Color32::from_rgb(34, 197, 94);
const STATUS_GREEN_BG: Color32 = Color32::from_rgb(15, 41, 27);
const STATUS_GREEN_BORDER: Color32 = Color32::from_rgb(28, 84, 53);

const STATUS_YELLOW: Color32 = Color32::from_rgb(250, 204, 21);
const STATUS_YELLOW_BG: Color32 = Color32::from_rgb(48, 38, 13);
const STATUS_YELLOW_BORDER: Color32 = Color32::from_rgb(112, 88, 22);

const STATUS_ORANGE: Color32 = Color32::from_rgb(251, 146, 60);
const STATUS_ORANGE_BG: Color32 = Color32::from_rgb(53, 29, 13);
const STATUS_ORANGE_BORDER: Color32 = Color32::from_rgb(133, 66, 22);

const STATUS_CYAN: Color32 = Color32::from_rgb(56, 189, 248);
const STATUS_CYAN_BG: Color32 = Color32::from_rgb(14, 38, 54);
const STATUS_CYAN_BORDER: Color32 = Color32::from_rgb(24, 78, 110);

const STATUS_GRAY: Color32 = Color32::from_rgb(148, 163, 184);
const STATUS_GRAY_BG: Color32 = Color32::from_rgb(27, 32, 42);
const STATUS_GRAY_BORDER: Color32 = Color32::from_rgb(52, 61, 78);

const MAX_LOG_ENTRIES: usize = 500;
const MAP_ROW_HEIGHT: f32 = 54.0;
const SEARCH_INPUT_ID: &str = "bo3_map_search_input";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterTab {
    All,
    NeedsFix,
    StubsOnly,
    Ready,
    NoLoc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortColumn {
    Status,
    Title,
    Size,
}

#[derive(Debug, Clone)]
struct LogEntry {
    timestamp: String,
    level: LogLevel,
    message: String,
}

#[derive(Debug, Clone, Default)]
struct FixProgressState {
    active: bool,
    cancelling: bool,
    current_map_title: String,
    current_file_label: String,
    completed_files: usize,
    total_files: usize,
    processed_bytes: u64,
    total_bytes: u64,
    elapsed_ms: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct StatusCounts {
    total: usize,
    ready: usize,
    needs_fix_missing: usize,
    incomplete_stub: usize,
    no_localization: usize,
    actionable_bytes: u64,
    actionable_files: usize,
    reclaimable_maps: usize,
    reclaimable_files: usize,
    reclaimable_physical_bytes: u64,
    hardlinked_files: usize,
}

impl StatusCounts {
    const fn actionable_maps(self) -> usize {
        self.needs_fix_missing + self.incomplete_stub
    }
}

#[derive(Debug, Clone)]
struct ReclaimModalTarget {
    maps: Vec<MapEntry>,
    file_count: usize,
    physical_bytes: u64,
    hardlink_count: usize,
}

#[derive(Debug, Default)]
struct UiViewCache {
    dirty: bool,
    counts: StatusCounts,
    filtered_indices: Vec<usize>,
}

#[derive(Debug)]
enum RowAction {
    Fix(MapEntry),
    ReclaimSingle(MapEntry),
    OpenExplorer(PathBuf),
    OpenSteamWorkshop(String),
    CopyText(String, &'static str),
    ToggleExpand(String),
}

#[derive(Debug, Clone)]
struct KeybindsModalState {
    open: bool,
    players_path_input: String,
    detection_label: String,
    config: RestartKeybindConfig,
    inspection: KeybindsInspection,
    feedback: Option<(LogLevel, String)>,
}

pub struct Bo3FixerApp {
    worker: BackgroundWorker,
    steam_root: Option<PathBuf>,
    steam_library_root: Option<PathBuf>,
    workshop_path_input: String,
    active_workshop_path: PathBuf,
    path_exists_cached: bool,
    detection_label: String,

    scan_options: ScanOptions,
    /// Instant zero-disk-space NTFS hardlink mode (ON by default, auto-falls back to copy).
    use_hardlinks: bool,

    maps: Vec<MapEntry>,
    expanded_map_ids: HashSet<String>,
    scan_error: Option<String>,
    suggested_nested_path: Option<PathBuf>,
    free_disk_bytes: Option<u64>,
    bo3_running: bool,
    bo3_launch_cooldown_until: Option<Instant>,
    available_update: Option<UpdateInfo>,

    is_scanning: bool,
    browse_dialog_open: bool,
    progress: FixProgressState,
    last_run_badge: Option<(String, Color32, Color32, Color32)>,
    reclaim_modal: Option<ReclaimModalTarget>,
    keybinds_modal: KeybindsModalState,

    filter_tab: FilterTab,
    sort_column: SortColumn,
    sort_ascending: bool,
    search_query: String,
    focus_search_next_frame: bool,
    view_cache: UiViewCache,

    logs: Vec<LogEntry>,
    log_drawer_open: bool,
    log_unread_errors: usize,
    log_auto_scroll: bool,
    log_scroll_to_bottom: bool,
}

impl Bo3FixerApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_windows_fonts(&cc.egui_ctx);
        apply_dark_theme(&cc.egui_ctx);

        let detection = steam::detect_bo3_workshop_dir();
        let initial_path = detection.path.clone();
        let path_exists_cached = initial_path.is_dir();
        let initial_path_str = initial_path.to_string_lossy().into_owned();
        let detection_label = detection.source.short_badge().to_string();

        let (players_dir, players_src) = steam::resolve_bo3_players_dir(
            &initial_path,
            detection.library_root.as_deref(),
            detection.steam_root.as_deref(),
        );
        let initial_keybinds_inspection = keybinds::inspect_players_dir(&players_dir);
        let initial_keybinds_cfg = config_from_inspection(&initial_keybinds_inspection);
        let keybinds_modal = KeybindsModalState {
            open: false,
            players_path_input: players_dir.to_string_lossy().into_owned(),
            detection_label: players_src.short_badge().to_string(),
            config: initial_keybinds_cfg,
            inspection: initial_keybinds_inspection,
            feedback: None,
        };

        let worker = BackgroundWorker::spawn(cc.egui_ctx.clone());

        let mut app = Self {
            worker,
            steam_root: detection.steam_root.clone(),
            steam_library_root: detection.library_root.clone(),
            workshop_path_input: initial_path_str,
            active_workshop_path: initial_path.clone(),
            path_exists_cached,
            detection_label,
            scan_options: ScanOptions::default(),
            use_hardlinks: true,
            maps: Vec::new(),
            expanded_map_ids: HashSet::new(),
            scan_error: None,
            suggested_nested_path: None,
            free_disk_bytes: None,
            bo3_running: false,
            bo3_launch_cooldown_until: None,
            available_update: None,
            is_scanning: false,
            browse_dialog_open: false,
            progress: FixProgressState::default(),
            last_run_badge: None,
            reclaim_modal: None,
            keybinds_modal,
            filter_tab: FilterTab::All,
            sort_column: SortColumn::Status,
            sort_ascending: true,
            search_query: String::new(),
            focus_search_next_frame: false,
            view_cache: UiViewCache {
                dirty: true,
                ..Default::default()
            },
            logs: Vec::new(),
            log_drawer_open: false,
            log_unread_errors: 0,
            log_auto_scroll: true,
            log_scroll_to_bottom: false,
        };

        if let Some(steam_root) = &detection.steam_root {
            app.push_log(
                LogLevel::Info,
                format!("Detected Steam installation at {}", steam_root.display()),
            );
        }
        match detection.source {
            DetectionSource::RegistryLibraryVdf => {
                app.push_log(
                    LogLevel::Success,
                    format!(
                        "Located BO3 Workshop (App 311210) via libraryfolders.vdf: {}",
                        initial_path.display()
                    ),
                );
            }
            DetectionSource::SteamLibraryExists => {
                app.push_log(
                    LogLevel::Info,
                    format!(
                        "Located existing BO3 Workshop folder: {}",
                        initial_path.display()
                    ),
                );
            }
            DetectionSource::DefaultFallback => {
                app.push_log(
                    LogLevel::Warning,
                    format!(
                        "App 311210 not found in Steam VDF; using default path: {}",
                        initial_path.display()
                    ),
                );
            }
        }

        app.trigger_scan();
        app.worker.spawn_update_check();
        app
    }

    const fn is_busy(&self) -> bool {
        self.is_scanning || self.progress.active
    }

    fn refresh_cached_path_exists(&mut self) {
        self.path_exists_cached = PathBuf::from(self.workshop_path_input.trim()).is_dir();
    }

    fn mark_view_dirty(&mut self) {
        self.view_cache.dirty = true;
    }

    fn ensure_view_cache(&mut self) {
        if !self.view_cache.dirty {
            return;
        }

        let mut c = StatusCounts {
            total: self.maps.len(),
            ..Default::default()
        };

        for m in &self.maps {
            c.hardlinked_files += m.hardlinked_count;
            if m.target_present_count > 0 {
                c.reclaimable_maps += 1;
                c.reclaimable_files += m.target_present_count;
                c.reclaimable_physical_bytes = c
                    .reclaimable_physical_bytes
                    .saturating_add(m.reclaimable_physical_bytes);
            }

            match m.status {
                MapStatus::Ready => c.ready += 1,
                MapStatus::NeedsFix => {
                    c.needs_fix_missing += 1;
                    c.actionable_bytes = c.actionable_bytes.saturating_add(m.bytes_to_copy);
                    c.actionable_files += m.files_to_copy;
                }
                MapStatus::IncompleteStub => {
                    c.incomplete_stub += 1;
                    c.actionable_bytes = c.actionable_bytes.saturating_add(m.bytes_to_copy);
                    c.actionable_files += m.files_to_copy;
                }
                MapStatus::NoLocalization => c.no_localization += 1,
            }
        }

        let needle = self.search_query.trim().to_lowercase();
        let mut indices: Vec<usize> = self
            .maps
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                let tab_ok = match self.filter_tab {
                    FilterTab::All => true,
                    FilterTab::NeedsFix => m.status.needs_action(),
                    FilterTab::StubsOnly => m.status == MapStatus::IncompleteStub,
                    FilterTab::Ready => m.status == MapStatus::Ready,
                    FilterTab::NoLoc => m.status == MapStatus::NoLocalization,
                };
                tab_ok && (needle.is_empty() || m.search_key.contains(&needle))
            })
            .map(|(i, _)| i)
            .collect();

        let sort_col = self.sort_column;
        let asc = self.sort_ascending;
        indices.sort_by(|&ia, &ib| {
            let a = &self.maps[ia];
            let b = &self.maps[ib];
            let ord = match sort_col {
                SortColumn::Status => a
                    .status
                    .cmp(&b.status)
                    .then_with(|| a.search_key.cmp(&b.search_key)),
                SortColumn::Title => a.search_key.cmp(&b.search_key),
                SortColumn::Size => {
                    let sa = if a.bytes_to_copy > 0 {
                        a.bytes_to_copy
                    } else {
                        a.total_en_bytes
                    };
                    let sb = if b.bytes_to_copy > 0 {
                        b.bytes_to_copy
                    } else {
                        b.total_en_bytes
                    };
                    sb.cmp(&sa).then_with(|| a.search_key.cmp(&b.search_key))
                }
            };
            if asc { ord } else { ord.reverse() }
        });

        self.view_cache.counts = c;
        self.view_cache.filtered_indices = indices;
        self.view_cache.dirty = false;
    }

    fn push_log(&mut self, level: LogLevel, message: String) {
        if self.logs.len() >= MAX_LOG_ENTRIES {
            let excess = self.logs.len() + 1 - MAX_LOG_ENTRIES;
            self.logs.drain(0..excess);
        }
        if level == LogLevel::Error {
            // Auto-open log drawer on errors so critical feedback is never missed.
            self.log_drawer_open = true;
            self.log_unread_errors = 0;
        } else if !self.log_drawer_open && level == LogLevel::Warning {
            self.log_unread_errors += 1;
        }
        self.logs.push(LogEntry {
            timestamp: current_time_hms(),
            level,
            message,
        });
        if self.log_auto_scroll {
            self.log_scroll_to_bottom = true;
        }
    }

    fn trigger_scan(&mut self) {
        if self.is_busy() {
            return;
        }
        self.refresh_cached_path_exists();
        let path = PathBuf::from(self.workshop_path_input.trim());
        self.active_workshop_path = path.clone();
        self.scan_error = None;
        self.suggested_nested_path = None;
        self.is_scanning = true;
        self.worker.request_scan(path, self.scan_options);
    }

    fn start_fix_maps(&mut self, maps: Vec<MapEntry>) {
        if self.is_busy() || maps.is_empty() {
            return;
        }
        self.progress.active = true;
        self.progress.cancelling = false;
        self.worker.request_fix(
            self.active_workshop_path.clone(),
            maps,
            self.scan_options,
            self.use_hardlinks,
        );
    }

    fn prompt_reclaim(&mut self, maps: Vec<MapEntry>) {
        if self.is_busy() {
            return;
        }
        let eligible: Vec<MapEntry> = maps
            .into_iter()
            .filter(|m| m.target_present_count > 0)
            .collect();
        if eligible.is_empty() {
            return;
        }
        let file_count = eligible.iter().map(|m| m.target_present_count).sum();
        let physical_bytes = eligible.iter().map(|m| m.reclaimable_physical_bytes).sum();
        let hardlink_count = eligible.iter().map(|m| m.hardlinked_count).sum();

        self.reclaim_modal = Some(ReclaimModalTarget {
            maps: eligible,
            file_count,
            physical_bytes,
            hardlink_count,
        });
    }

    fn open_browse_dialog(&mut self) {
        if self.is_busy() || self.browse_dialog_open {
            return;
        }
        let current = PathBuf::from(self.workshop_path_input.trim());
        let initial_dir = if current.is_dir() {
            Some(current)
        } else {
            current.parent().filter(|p| p.is_dir()).map(PathBuf::from)
        };
        self.browse_dialog_open = true;
        self.worker
            .spawn_folder_picker(FolderPickTarget::Workshop, initial_dir);
    }

    fn open_players_browse_dialog(&mut self) {
        if self.browse_dialog_open {
            return;
        }
        let current = PathBuf::from(self.keybinds_modal.players_path_input.trim());
        let initial_dir = if current.is_dir() {
            Some(current)
        } else {
            current.parent().filter(|p| p.is_dir()).map(PathBuf::from)
        };
        self.browse_dialog_open = true;
        self.worker
            .spawn_folder_picker(FolderPickTarget::Players, initial_dir);
    }

    fn open_keybinds_modal(&mut self) {
        // Re-resolve players path automatically if current players path does not exist yet
        // (e.g., user changed Workshop folder to another drive).
        let current = PathBuf::from(self.keybinds_modal.players_path_input.trim());
        if !current.is_dir() {
            let (resolved, src) = steam::resolve_bo3_players_dir(
                &self.active_workshop_path,
                self.steam_library_root.as_deref(),
                self.steam_root.as_deref(),
            );
            if resolved.is_dir() || self.keybinds_modal.detection_label != "Manual" {
                self.keybinds_modal.players_path_input = resolved.to_string_lossy().into_owned();
                self.keybinds_modal.detection_label = src.short_badge().to_string();
            }
        }
        self.refresh_keybinds_inspection(true);
        self.keybinds_modal.feedback = None;
        self.keybinds_modal.open = true;
    }

    fn refresh_keybinds_inspection(&mut self, sync_inputs_if_active: bool) {
        let dir = PathBuf::from(self.keybinds_modal.players_path_input.trim());
        let insp = keybinds::inspect_players_dir(&dir);
        if sync_inputs_if_active && insp.has_any_active_bind() {
            self.keybinds_modal.config = config_from_inspection(&insp);
        }
        self.keybinds_modal.inspection = insp;
    }

    fn open_path_in_explorer(&mut self, path: &Path) {
        match Command::new("explorer").arg(path).spawn() {
            Ok(_) => self.push_log(
                LogLevel::Info,
                format!("Opened Explorer: {}", path.display()),
            ),
            Err(e) => self.push_log(
                LogLevel::Error,
                format!("Failed to open folder '{}': {e}", path.display()),
            ),
        }
    }

    fn open_steam_workshop_page(&mut self, workshop_id: &str) {
        let url = format!("steam://url/CommunityFilePage/{workshop_id}");
        match platform::open_url(&url) {
            Ok(()) => self.push_log(
                LogLevel::Info,
                format!("Opened Steam Workshop page for ID {workshop_id}."),
            ),
            Err(e) => self.push_log(
                LogLevel::Error,
                format!("Failed to launch Steam URL '{url}': {e}"),
            ),
        }
    }

    fn launch_bo3(&mut self) {
        if self.bo3_running {
            return;
        }
        let url = "steam://rungameid/311210";
        match platform::open_url(url) {
            Ok(()) => {
                self.bo3_launch_cooldown_until = Some(Instant::now() + Duration::from_secs(4));
                self.push_log(
                    LogLevel::Info,
                    "Launching Black Ops III via Steam (steam://rungameid/311210)...".to_string(),
                );
            }
            Err(e) => self.push_log(
                LogLevel::Error,
                format!("Failed to launch Black Ops III via Steam: {e}"),
            ),
        }
    }

    fn open_update_release_page(&mut self, url: &str) {
        match platform::open_url(url) {
            Ok(()) => self.push_log(LogLevel::Info, format!("Opened GitHub Release page: {url}")),
            Err(e) => self.push_log(
                LogLevel::Error,
                format!("Failed to open browser for '{url}': {e}"),
            ),
        }
    }

    fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        if self.reclaim_modal.is_some() {
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.reclaim_modal = None;
            }
            return;
        }

        if self.keybinds_modal.open {
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.keybinds_modal.open = false;
            }
            return;
        }

        let ctrl_f = ctx.input(|i| i.modifiers.command && i.key_pressed(Key::F));
        if ctrl_f {
            self.focus_search_next_frame = true;
        }

        if ctx.input(|i| i.key_pressed(Key::F5)) && !self.is_busy() {
            self.trigger_scan();
        }

        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if !self.search_query.is_empty() {
                self.search_query.clear();
                self.mark_view_dirty();
            } else if !self.expanded_map_ids.is_empty() {
                self.expanded_map_ids.clear();
            } else if self.log_drawer_open {
                self.log_drawer_open = false;
            }
        }
    }

    fn poll_worker_events(&mut self) {
        while let Some(event) = self.worker.try_recv() {
            match event {
                WorkerEvent::Bo3ProcessState(running) => {
                    self.bo3_running = running;
                    if running {
                        self.bo3_launch_cooldown_until = None;
                    }
                }
                WorkerEvent::UpdateAvailable(info) => {
                    self.push_log(
                        LogLevel::Info,
                        format!(
                            "Update available: {} (click the Update pill in the footer to open GitHub Releases).",
                            info.tag_name
                        ),
                    );
                    self.available_update = Some(info);
                }
                WorkerEvent::FolderPicked { target, path } => {
                    self.browse_dialog_open = false;
                    if let Some(selected) = path {
                        match target {
                            FolderPickTarget::Workshop => {
                                self.workshop_path_input = selected.to_string_lossy().into_owned();
                                self.detection_label = "Manual".to_string();
                                self.refresh_cached_path_exists();
                                self.push_log(
                                    LogLevel::Info,
                                    format!("Selected workshop folder: {}", selected.display()),
                                );
                                self.trigger_scan();
                            }
                            FolderPickTarget::Players => {
                                let resolved = steam::resolve_picked_players_dir(&selected);
                                self.keybinds_modal.players_path_input =
                                    resolved.to_string_lossy().into_owned();
                                self.keybinds_modal.detection_label = "Manual".to_string();
                                self.keybinds_modal.feedback = None;
                                self.refresh_keybinds_inspection(true);
                                self.push_log(
                                    LogLevel::Info,
                                    format!("Selected BO3 players folder: {}", resolved.display()),
                                );
                            }
                        }
                    }
                }
                WorkerEvent::ScanStarted { root } => {
                    self.is_scanning = true;
                    self.push_log(
                        LogLevel::Info,
                        format!(
                            "Scanning {} (prefix {}, audio={})...",
                            root.display(),
                            self.scan_options.prefix.as_str(),
                            if self.scan_options.include_sound_banks {
                                "on"
                            } else {
                                "off"
                            }
                        ),
                    );
                }
                WorkerEvent::ScanFinished {
                    root,
                    options,
                    maps,
                    warnings,
                    error,
                    duration_ms,
                    free_disk_bytes,
                    bo3_running,
                } => {
                    self.is_scanning = false;
                    self.free_disk_bytes = free_disk_bytes;
                    self.bo3_running = bo3_running;
                    self.path_exists_cached = error.is_none();

                    for w in warnings {
                        self.push_log(LogLevel::Warning, w);
                    }

                    if let Some(err) = error {
                        self.maps.clear();
                        self.expanded_map_ids.clear();
                        self.scan_error = Some(err.clone());
                        self.suggested_nested_path = None;
                        self.mark_view_dirty();
                        self.push_log(LogLevel::Error, err);
                    } else {
                        self.scan_error = None;
                        self.maps = maps;
                        self.suggested_nested_path = if self.maps.is_empty() {
                            steam::suggest_nested_workshop_dir(&root)
                        } else {
                            None
                        };
                        self.mark_view_dirty();
                        self.ensure_view_cache();
                        let counts = self.view_cache.counts;
                        self.push_log(
                            LogLevel::Info,
                            format!(
                                "Scanned {} map(s) in {} ms ({}): {} ready ({} linked), {} missing, {} stub/outdated, {} no loc.",
                                counts.total,
                                duration_ms,
                                options.prefix.as_str(),
                                counts.ready,
                                counts.hardlinked_files,
                                counts.needs_fix_missing,
                                counts.incomplete_stub,
                                counts.no_localization
                            ),
                        );
                    }
                }
                WorkerEvent::FixStarted {
                    total_maps,
                    total_files,
                    total_bytes,
                    is_reclaim,
                } => {
                    self.progress = FixProgressState {
                        active: true,
                        cancelling: false,
                        current_map_title: String::new(),
                        current_file_label: if is_reclaim {
                            format!("Reclaiming {total_maps} map(s)...")
                        } else {
                            format!("Preparing {total_maps} map(s)...")
                        },
                        completed_files: 0,
                        total_files,
                        processed_bytes: 0,
                        total_bytes,
                        elapsed_ms: 0,
                    };
                }
                WorkerEvent::FixProgress {
                    current_map_title,
                    current_file_label,
                    completed_files,
                    total_files,
                    processed_bytes,
                    total_bytes,
                    elapsed_ms,
                } => {
                    self.progress.current_map_title = current_map_title;
                    self.progress.current_file_label = current_file_label;
                    self.progress.completed_files = completed_files;
                    self.progress.total_files = total_files;
                    self.progress.processed_bytes = processed_bytes;
                    self.progress.total_bytes = total_bytes;
                    self.progress.elapsed_ms = elapsed_ms;
                }
                WorkerEvent::MapUpdated(updated) => {
                    if let Some(slot) = self.maps.iter_mut().find(|m| m.id == updated.id) {
                        *slot = updated;
                        self.mark_view_dirty();
                    }
                }
                WorkerEvent::Log { level, message } => {
                    self.push_log(level, message);
                }
                WorkerEvent::FixFinished {
                    fixed_maps,
                    failed_maps,
                    processed_files,
                    hardlinked_files,
                    copied_files,
                    physical_bytes_delta,
                    cancelled,
                    is_reclaim,
                    free_disk_bytes,
                    bo3_running,
                } => {
                    self.progress.active = false;
                    self.progress.cancelling = false;
                    self.progress.completed_files = processed_files;
                    if let Some(free) = free_disk_bytes {
                        self.free_disk_bytes = Some(free);
                    }
                    self.bo3_running = bo3_running;

                    let badge = if cancelled {
                        (
                            format!("Cancelled ({fixed_maps} done)"),
                            STATUS_YELLOW,
                            STATUS_YELLOW_BG,
                            STATUS_YELLOW_BORDER,
                        )
                    } else if failed_maps > 0 {
                        (
                            format!("{fixed_maps} ok, {failed_maps} err"),
                            STATUS_ORANGE,
                            STATUS_ORANGE_BG,
                            STATUS_ORANGE_BORDER,
                        )
                    } else if is_reclaim {
                        let txt = if physical_bytes_delta > 0 {
                            format!("Freed {}", format_bytes(physical_bytes_delta))
                        } else {
                            format!("Unlinked {hardlinked_files}")
                        };
                        (txt, STATUS_CYAN, STATUS_CYAN_BG, STATUS_CYAN_BORDER)
                    } else if hardlinked_files > 0 && copied_files == 0 {
                        (
                            format!("Linked {fixed_maps} • 0 B"),
                            STATUS_CYAN,
                            STATUS_CYAN_BG,
                            STATUS_CYAN_BORDER,
                        )
                    } else {
                        (
                            format!(
                                "Copied {copied_files} ({})",
                                format_bytes(physical_bytes_delta)
                            ),
                            STATUS_GREEN,
                            STATUS_GREEN_BG,
                            STATUS_GREEN_BORDER,
                        )
                    };
                    self.last_run_badge = Some(badge);
                    self.mark_view_dirty();
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Compact 2-Row Top Toolbar
    // -----------------------------------------------------------------------
    fn render_top_toolbar(&mut self, ui: &mut egui::Ui) {
        let busy = self.is_busy();
        let counts = self.view_cache.counts;

        egui::Panel::top("top_controls_panel")
            .frame(
                egui::Frame::new()
                    .fill(BG_PANEL)
                    .inner_margin(Margin::symmetric(14, 10))
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE)),
            )
            .show(ui, |ui| {
                // ROW 1: Brand + Workshop Path Bar + Browse/Rescan + Prefix Segmented Switch
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    draw_bo3_tally_mark(ui);
                    ui.label(
                        RichText::new("BO3 FIXER")
                            .size(15.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );

                    let (badge_fg, badge_bg, badge_border, badge_text) = if self.path_exists_cached
                    {
                        (
                            STATUS_GREEN,
                            STATUS_GREEN_BG,
                            STATUS_GREEN_BORDER,
                            self.detection_label.as_str(),
                        )
                    } else {
                        (
                            STATUS_ORANGE,
                            STATUS_ORANGE_BG,
                            STATUS_ORANGE_BORDER,
                            "Missing",
                        )
                    };
                    draw_pill(ui, badge_text, badge_fg, badge_bg, badge_border);

                    // Right-anchored Prefix Switch + Browse/Rescan/Keybinds/Launch BO3; Path Edit fills center
                    let right_reserved = 548.0;
                    let path_width = (ui.available_width() - right_reserved).max(120.0);

                    let (enter_pressed, edited) = ui
                        .add_enabled_ui(!busy, |ui| {
                            let resp = ui.add_sized(
                                [path_width, 28.0],
                                egui::TextEdit::singleline(&mut self.workshop_path_input)
                                    .font(egui::TextStyle::Monospace)
                                    .hint_text(
                                        r"C:\Program Files (x86)\Steam\steamapps\workshop\content\311210",
                                    ),
                            );
                            (
                                resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)),
                                resp.changed(),
                            )
                        })
                        .inner;

                    if edited {
                        self.detection_label = "Custom".to_string();
                        self.refresh_cached_path_exists();
                    }
                    if enter_pressed {
                        self.trigger_scan();
                    }

                    let browse_btn = egui::Button::new(
                        RichText::new(if self.browse_dialog_open {
                            "..."
                        } else {
                            "Browse"
                        })
                        .size(12.0)
                        .color(TEXT_PRIMARY),
                    )
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(66.0, 28.0));

                    if ui
                        .add_enabled(!busy && !self.browse_dialog_open, browse_btn)
                        .on_hover_text("Select Steam's workshop\\content\\311210 directory")
                        .clicked()
                    {
                        self.open_browse_dialog();
                    }

                    let scan_btn = egui::Button::new(
                        RichText::new(if self.is_scanning {
                            "Scanning"
                        } else {
                            "Rescan"
                        })
                        .size(12.0)
                        .color(TEXT_PRIMARY),
                    )
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(68.0, 28.0));

                    if ui
                        .add_enabled(!busy, scan_btn)
                        .on_hover_text("Rescan workshop directory (F5)")
                        .clicked()
                    {
                        self.trigger_scan();
                    }

                    let binds_active = self.keybinds_modal.inspection.has_any_active_bind();
                    let binds_locked = self.keybinds_modal.inspection.all_existing_read_only();
                    let mut kb_job = egui::text::LayoutJob::default();
                    if binds_active {
                        kb_job.append(
                            "● ",
                            0.0,
                            egui::TextFormat {
                                font_id: egui::FontId::proportional(9.5),
                                color: if binds_locked {
                                    STATUS_GREEN
                                } else {
                                    STATUS_YELLOW
                                },
                                ..Default::default()
                            },
                        );
                    }
                    kb_job.append(
                        "Keybinds",
                        0.0,
                        egui::TextFormat {
                            font_id: egui::FontId::proportional(12.0),
                            color: if self.keybinds_modal.open {
                                Color32::WHITE
                            } else {
                                TEXT_PRIMARY
                            },
                            ..Default::default()
                        },
                    );
                    let keybinds_btn = egui::Button::new(egui::WidgetText::from(kb_job))
                        .fill(if self.keybinds_modal.open {
                            Color32::from_rgb(35, 42, 56)
                        } else {
                            BG_SURFACE
                        })
                        .stroke(Stroke::new(
                            1.0,
                            if self.keybinds_modal.open {
                                ACCENT_ORANGE_BRIGHT
                            } else if binds_active && binds_locked {
                                STATUS_GREEN_BORDER
                            } else {
                                BORDER_SUBTLE
                            },
                        ))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(80.0, 28.0));

                    if ui
                        .add(keybinds_btn)
                        .on_hover_text(
                            "Configure BO3 fast_restart & map_restart keybinds in players\\bindings_0.cfg & bindings_1.cfg",
                        )
                        .clicked()
                    {
                        self.open_keybinds_modal();
                    }

                    let launching_cooldown = match self.bo3_launch_cooldown_until {
                        Some(until) => {
                            let now = Instant::now();
                            if now < until {
                                ui.ctx().request_repaint_after(until - now);
                                true
                            } else {
                                self.bo3_launch_cooldown_until = None;
                                false
                            }
                        }
                        None => false,
                    };

                    if draw_launch_bo3_button(ui, self.bo3_running, launching_cooldown).clicked() {
                        self.launch_bo3();
                    }

                    // Right-aligned Segmented Target Prefix Switch
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.add_enabled_ui(!busy, |ui| {
                            let mut new_prefix = None;
                            for prefix in [TargetPrefix::Aa, TargetPrefix::Ea] {
                                let selected = self.scan_options.prefix == prefix;
                                let btn = egui::Button::new(
                                    RichText::new(prefix.short_label())
                                        .size(12.0)
                                        .strong()
                                        .color(if selected {
                                            Color32::WHITE
                                        } else {
                                            TEXT_SECONDARY
                                        }),
                                )
                                .fill(if selected { ACCENT_ORANGE } else { BG_SURFACE })
                                .stroke(Stroke::new(
                                    1.0,
                                    if selected {
                                        ACCENT_ORANGE_BRIGHT
                                    } else {
                                        BORDER_SUBTLE
                                    },
                                ))
                                .corner_radius(CornerRadius::same(6))
                                .min_size(Vec2::new(92.0, 28.0));

                                if ui
                                    .add(btn)
                                    .on_hover_text(format!(
                                        "Target localization prefix: {}",
                                        prefix.display_name()
                                    ))
                                    .clicked()
                                    && !selected
                                {
                                    new_prefix = Some(prefix);
                                }
                            }

                            if let Some(p) = new_prefix {
                                self.scan_options.prefix = p;
                                self.push_log(
                                    LogLevel::Info,
                                    format!("Switched target prefix to {}.", p.display_name()),
                                );
                                self.trigger_scan();
                            }
                        });
                    });
                });

                ui.add_space(8.0);

                // ROW 2: Clickable Status Filter Pills + Search + Mode Chips + Reclaim + Fix All CTA
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let actionable_count = counts.actionable_maps();

                    self.render_filter_pill(
                        ui,
                        FilterTab::All,
                        &format!("All ({})", counts.total),
                        None,
                    );
                    self.render_filter_pill(
                        ui,
                        FilterTab::NeedsFix,
                        &format!("Needs Fix ({actionable_count})"),
                        if actionable_count > 0 {
                            Some(STATUS_YELLOW)
                        } else {
                            None
                        },
                    );
                    if counts.incomplete_stub > 0 || self.filter_tab == FilterTab::StubsOnly {
                        self.render_filter_pill(
                            ui,
                            FilterTab::StubsOnly,
                            &format!("Stubs ({})", counts.incomplete_stub),
                            Some(STATUS_ORANGE),
                        );
                    }
                    self.render_filter_pill(
                        ui,
                        FilterTab::Ready,
                        &format!("Ready ({})", counts.ready),
                        Some(STATUS_GREEN),
                    );
                    if counts.no_localization > 0 || self.filter_tab == FilterTab::NoLoc {
                        self.render_filter_pill(
                            ui,
                            FilterTab::NoLoc,
                            &format!("No Loc ({})", counts.no_localization),
                            Some(STATUS_GRAY),
                        );
                    }

                    ui.separator();

                    // Instant Search Box with Ctrl+F focus & crisp vector clear button
                    let search_resp = ui.add_sized(
                        [185.0, 28.0],
                        egui::TextEdit::singleline(&mut self.search_query)
                            .id(Id::unique(SEARCH_INPUT_ID))
                            .hint_text("Search map or ID (Ctrl+F)"),
                    );
                    if self.focus_search_next_frame {
                        search_resp.request_focus();
                        self.focus_search_next_frame = false;
                    }
                    if search_resp.changed() {
                        self.mark_view_dirty();
                    }
                    if !self.search_query.is_empty() && draw_icon_clear_button(ui).clicked() {
                        self.search_query.clear();
                        self.mark_view_dirty();
                    }

                    // Compact Mode Toggle Chips: Hardlink (0 B) + Audio (.sabl/.sabs)
                    ui.add_enabled_ui(!busy, |ui| {
                        if toggle_chip(
                            ui,
                            "Hardlink",
                            self.use_hardlinks,
                            STATUS_CYAN,
                            "Instant 0-byte NTFS hardlink mode (ON by default).\nFixes multi-GB .xpak maps in milliseconds using 0 B extra SSD space.\nAutomatically falls back to safe streaming copy if unsupported on drive.",
                        )
                        .clicked()
                        {
                            self.use_hardlinks = !self.use_hardlinks;
                        }

                        if toggle_chip(
                            ui,
                            "Audio",
                            self.scan_options.include_sound_banks,
                            ACCENT_ORANGE_BRIGHT,
                            "Also scan and fix localized voiceover/sound bank files (en_*.sabl / en_*.sabs) in map root and snd\\.",
                        )
                        .clicked()
                        {
                            self.scan_options.include_sound_banks =
                                !self.scan_options.include_sound_banks;
                            self.trigger_scan();
                        }
                    });

                    // Right-aligned Action CTAs: Primary Fix All / Cancel + Reclaim Space
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;

                        if self.progress.active {
                            let cancel_btn = egui::Button::new(
                                RichText::new(if self.progress.cancelling {
                                    "Stopping..."
                                } else {
                                    "Cancel"
                                })
                                .size(12.5)
                                .strong()
                                .color(Color32::WHITE),
                            )
                            .fill(DANGER_RED)
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(136.0, 29.0));

                            if ui
                                .add_enabled(!self.progress.cancelling, cancel_btn)
                                .clicked()
                            {
                                self.progress.cancelling = true;
                                self.worker.request_cancel();
                                self.push_log(
                                    LogLevel::Warning,
                                    "Cancellation requested; cleaning up staging file..."
                                        .to_string(),
                                );
                            }
                        } else {
                            let can_fix_all = !busy && actionable_count > 0;
                            let cta_label = if actionable_count > 0 {
                                if self.use_hardlinks {
                                    format!("Fix All ({actionable_count}) • 0 B")
                                } else {
                                    format!(
                                        "Fix All ({actionable_count}) • {}",
                                        format_bytes(counts.actionable_bytes)
                                    )
                                }
                            } else {
                                "All Ready".to_string()
                            };

                            let fix_all_btn = egui::Button::new(
                                RichText::new(cta_label).size(12.5).strong().color(
                                    if can_fix_all {
                                        Color32::WHITE
                                    } else {
                                        TEXT_MUTED
                                    },
                                ),
                            )
                            .fill(if can_fix_all {
                                ACCENT_ORANGE
                            } else {
                                BG_SURFACE
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if can_fix_all {
                                    ACCENT_ORANGE_BRIGHT
                                } else {
                                    BORDER_SUBTLE
                                },
                            ))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(142.0, 29.0));

                            let hover_msg = if actionable_count > 0 {
                                format!(
                                    "Process {} file(s) ({} logical) across {} map(s) for {} ({})",
                                    counts.actionable_files,
                                    format_bytes(counts.actionable_bytes),
                                    actionable_count,
                                    self.scan_options.prefix.as_str(),
                                    if self.use_hardlinks {
                                        "Instant NTFS Hardlink, 0 B extra disk"
                                    } else {
                                        "Full Streaming Copy"
                                    }
                                )
                            } else {
                                "Every map with en_ localization files is ready!".to_string()
                            };

                            if ui
                                .add_enabled(can_fix_all, fix_all_btn)
                                .on_hover_text(hover_msg)
                                .clicked()
                            {
                                let to_fix: Vec<MapEntry> = self
                                    .maps
                                    .iter()
                                    .filter(|m| m.status.needs_action())
                                    .cloned()
                                    .collect();
                                self.start_fix_maps(to_fix);
                            }

                            // Reclaim Disk Space button
                            if counts.reclaimable_files > 0 {
                                let reclaim_label = if counts.reclaimable_physical_bytes > 0 {
                                    format!(
                                        "Reclaim {}",
                                        format_bytes(counts.reclaimable_physical_bytes)
                                    )
                                } else {
                                    format!("Unlink ({})", counts.reclaimable_files)
                                };
                                let reclaim_btn = egui::Button::new(
                                    RichText::new(reclaim_label)
                                        .size(12.0)
                                        .color(TEXT_SECONDARY),
                                )
                                .fill(BG_SURFACE)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(6))
                                .min_size(Vec2::new(0.0, 29.0));

                                if ui
                                    .add_enabled(!busy, reclaim_btn)
                                    .on_hover_text(format!(
                                        "Safely remove {} generated {} file(s) across {} map(s) (original en_ files are verified first and never touched).",
                                        counts.reclaimable_files,
                                        self.scan_options.prefix.as_str(),
                                        counts.reclaimable_maps
                                    ))
                                    .clicked()
                                {
                                    let all_maps = self.maps.clone();
                                    self.prompt_reclaim(all_maps);
                                }
                            }
                        }
                    });
                });

                // Conditional Slim Banner: Nested 311210 Suggestion OR Running BlackOps3.exe Notice
                if let Some(nested) = self.suggested_nested_path.clone() {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(STATUS_YELLOW_BG)
                        .stroke(Stroke::new(1.0, STATUS_YELLOW_BORDER))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Detected BO3 Workshop subfolder inside selection: {}",
                                        nested.display()
                                    ))
                                    .size(11.5)
                                    .color(STATUS_YELLOW),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add_enabled(
                                            !busy,
                                            egui::Button::new(
                                                RichText::new("Switch to 311210")
                                                    .size(11.5)
                                                    .strong()
                                                    .color(Color32::BLACK),
                                            )
                                            .fill(STATUS_YELLOW)
                                            .corner_radius(CornerRadius::same(4)),
                                        )
                                        .clicked()
                                    {
                                        self.workshop_path_input =
                                            nested.to_string_lossy().into_owned();
                                        self.detection_label = "Resolved".to_string();
                                        self.trigger_scan();
                                    }
                                });
                            });
                        });
                } else if self.bo3_running {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(STATUS_ORANGE_BG)
                        .stroke(Stroke::new(1.0, STATUS_ORANGE_BORDER))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 4))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(
                                    "BlackOps3.exe is running — maps currently loaded in-game may be locked by Windows until you exit to desktop.",
                                )
                                .size(11.5)
                                .color(STATUS_ORANGE),
                            );
                        });
                }
            });
    }

    fn render_filter_pill(
        &mut self,
        ui: &mut egui::Ui,
        tab: FilterTab,
        label: &str,
        dot_color: Option<Color32>,
    ) {
        let active = self.filter_tab == tab;
        let fill = if active {
            Color32::from_rgb(35, 42, 56)
        } else {
            BG_PANEL
        };
        let stroke = if active {
            Stroke::new(1.0, ACCENT_ORANGE_BRIGHT)
        } else {
            Stroke::new(1.0, BORDER_SUBTLE)
        };
        let fg = if active { TEXT_PRIMARY } else { TEXT_SECONDARY };

        let text = if let Some(dot) = dot_color {
            let mut job = egui::text::LayoutJob::default();
            job.append(
                "● ",
                0.0,
                egui::TextFormat {
                    font_id: egui::FontId::proportional(9.5),
                    color: dot,
                    ..Default::default()
                },
            );
            job.append(
                label,
                0.0,
                egui::TextFormat {
                    font_id: egui::FontId::proportional(12.0),
                    color: fg,
                    ..Default::default()
                },
            );
            egui::WidgetText::from(job)
        } else {
            egui::WidgetText::from(RichText::new(label).size(12.0).color(fg))
        };

        let btn = egui::Button::new(text)
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(0.0, 27.0));

        if ui.add(btn).clicked() && !active {
            self.filter_tab = tab;
            self.mark_view_dirty();
        }
    }

    // -----------------------------------------------------------------------
    // Collapsible 34 px Status & Throughput Footer + Expandable Log Drawer
    // -----------------------------------------------------------------------
    fn render_bottom_footer_and_logs(&mut self, ui: &mut egui::Ui) {
        // 1. Always-on sleek 34 px status footer at the very bottom
        egui::Panel::bottom("compact_status_footer")
            .exact_size(36.0)
            .frame(
                egui::Frame::new()
                    .fill(BG_PANEL)
                    .inner_margin(Margin::symmetric(14, 6))
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;

                    // Left: Live progress bar + throughput OR latest log summary
                    if self.is_scanning || self.progress.active {
                        let fraction = if self.is_scanning {
                            0.0
                        } else if self.progress.total_bytes > 0 {
                            (self.progress.processed_bytes as f32
                                / self.progress.total_bytes as f32)
                                .clamp(0.0, 1.0)
                        } else if self.progress.total_files > 0 {
                            (self.progress.completed_files as f32
                                / self.progress.total_files as f32)
                                .clamp(0.0, 1.0)
                        } else {
                            1.0
                        };

                        let pb_text = if self.is_scanning {
                            "Scanning...".to_string()
                        } else {
                            format!("{:.0}%", fraction * 100.0)
                        };
                        ui.add_sized(
                            [130.0, 18.0],
                            egui::ProgressBar::new(fraction)
                                .fill(ACCENT_ORANGE)
                                .animate(true)
                                .text(
                                    RichText::new(pb_text)
                                        .size(10.5)
                                        .strong()
                                        .color(Color32::WHITE),
                                ),
                        );

                        let rate_note = if !self.is_scanning && self.progress.elapsed_ms > 100 {
                            let secs = self.progress.elapsed_ms as f64 / 1000.0;
                            let bps = (self.progress.processed_bytes as f64 / secs) as u64;
                            format!(" • {}/s", format_bytes(bps))
                        } else {
                            String::new()
                        };

                        let live_msg = if self.is_scanning {
                            "Scanning Steam Workshop folders...".to_string()
                        } else if self.progress.current_map_title.is_empty() {
                            format!(
                                "{}/{} files ({} / {}){} — {}",
                                self.progress.completed_files,
                                self.progress.total_files,
                                format_bytes(self.progress.processed_bytes),
                                format_bytes(self.progress.total_bytes),
                                rate_note,
                                self.progress.current_file_label
                            )
                        } else {
                            format!(
                                "{}/{} files ({} / {}){} — {} ({})",
                                self.progress.completed_files,
                                self.progress.total_files,
                                format_bytes(self.progress.processed_bytes),
                                format_bytes(self.progress.total_bytes),
                                rate_note,
                                self.progress.current_map_title,
                                self.progress.current_file_label
                            )
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(live_msg).size(11.5).color(TEXT_PRIMARY),
                            )
                            .truncate(),
                        );
                    } else if let Some(last) = self.logs.last() {
                        let dot_color = match last.level {
                            LogLevel::Info => TEXT_MUTED,
                            LogLevel::Success => STATUS_GREEN,
                            LogLevel::Warning => STATUS_YELLOW,
                            LogLevel::Error => DANGER_RED,
                        };
                        ui.label(RichText::new("●").size(10.0).color(dot_color));
                        ui.add(
                            egui::Label::new(
                                RichText::new(&last.message)
                                    .size(11.5)
                                    .color(TEXT_SECONDARY),
                            )
                            .truncate(),
                        );
                    } else {
                        ui.label(RichText::new("Ready.").size(11.5).color(TEXT_MUTED));
                    }

                    // Right: Drive Free Space + Collapsible Log Drawer Toggle (vector chevron!)
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;

                        if draw_logs_toggle_button(
                            ui,
                            self.log_drawer_open,
                            self.logs.len(),
                            self.log_unread_errors,
                        )
                        .on_hover_text("Toggle scrollable activity log drawer")
                        .clicked()
                        {
                            self.log_drawer_open = !self.log_drawer_open;
                            if self.log_drawer_open {
                                self.log_unread_errors = 0;
                                self.log_scroll_to_bottom = true;
                            }
                        }

                        if let Some(free) = self.free_disk_bytes {
                            ui.label(
                                RichText::new(format!("Drive Free: {}", format_bytes(free)))
                                    .size(11.5)
                                    .monospace()
                                    .color(TEXT_MUTED),
                            );
                        }

                        if !self.progress.active
                            && let Some((ref txt, fg, bg, border)) = self.last_run_badge
                        {
                            draw_pill(ui, txt, fg, bg, border);
                        }

                        if let Some(update) = self.available_update.clone()
                            && draw_update_pill(ui, &update.tag_name)
                                .on_hover_text(format!(
                                    "New release {} is available — click to open GitHub Releases",
                                    update.tag_name
                                ))
                                .clicked()
                        {
                            self.open_update_release_page(&update.html_url);
                        }
                    });
                });
            });

        // 2. Optional resizable Activity Log Drawer when toggled open
        if self.log_drawer_open {
            egui::Panel::bottom("activity_log_drawer")
                .resizable(true)
                .default_size(155.0)
                .min_size(100.0)
                .max_size(340.0)
                .frame(
                    egui::Frame::new()
                        .fill(BG_PANEL)
                        .inner_margin(Margin::symmetric(14, 8))
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE)),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("ACTIVITY LOG")
                                .size(11.0)
                                .strong()
                                .color(TEXT_MUTED),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Clear").size(11.0).color(TEXT_SECONDARY),
                                    )
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(4)),
                                )
                                .clicked()
                            {
                                self.logs.clear();
                                self.log_unread_errors = 0;
                            }
                            ui.checkbox(&mut self.log_auto_scroll, "Auto-scroll");
                        });
                    });

                    ui.add_space(4.0);

                    egui::Frame::new()
                        .fill(BG_APP)
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            let max_h = ui.available_height().max(40.0);
                            egui::ScrollArea::vertical()
                                .id_salt("activity_log_scroll")
                                .auto_shrink([false, false])
                                .max_height(max_h)
                                .show(ui, |ui| {
                                    if self.logs.is_empty() {
                                        ui.label(
                                            RichText::new("No activity logged.")
                                                .size(11.5)
                                                .color(TEXT_MUTED),
                                        );
                                    } else {
                                        for entry in &self.logs {
                                            let (tag, color) = match entry.level {
                                                LogLevel::Info => ("INFO", TEXT_SECONDARY),
                                                LogLevel::Success => {
                                                    ("OK  ", Color32::from_rgb(74, 222, 128))
                                                }
                                                LogLevel::Warning => ("WARN", STATUS_YELLOW),
                                                LogLevel::Error => {
                                                    ("ERR ", Color32::from_rgb(248, 113, 113))
                                                }
                                            };
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                ui.label(
                                                    RichText::new(format!("[{}]", entry.timestamp))
                                                        .size(11.0)
                                                        .monospace()
                                                        .color(TEXT_MUTED),
                                                );
                                                ui.label(
                                                    RichText::new(tag)
                                                        .size(11.0)
                                                        .monospace()
                                                        .strong()
                                                        .color(color),
                                                );
                                                ui.label(
                                                    RichText::new(&entry.message).size(11.5).color(
                                                        if entry.level == LogLevel::Info {
                                                            TEXT_PRIMARY
                                                        } else {
                                                            color
                                                        },
                                                    ),
                                                );
                                            });
                                        }
                                    }
                                    if self.log_scroll_to_bottom {
                                        ui.scroll_to_cursor(Some(Align::BOTTOM));
                                        self.log_scroll_to_bottom = false;
                                    }
                                });
                        });
                });
        }
    }

    // -----------------------------------------------------------------------
    // Interactive Sortable & Expandable Map Table
    // -----------------------------------------------------------------------
    fn render_map_table(&mut self, ui: &mut egui::Ui) {
        let busy = self.is_busy();
        let mut pending_action: Option<RowAction> = None;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG_APP)
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ui, |ui| {
                if let Some(err) = &self.scan_error {
                    render_empty_card(ui, "Steam Workshop Folder Not Found", err);
                    let browse_clicked = ui.vertical_centered(|ui| {
                        ui.add_space(12.0);
                        ui.add_enabled(
                            !busy && !self.browse_dialog_open,
                            egui::Button::new(
                                RichText::new("Browse for 311210 Folder")
                                    .size(13.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACCENT_ORANGE)
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(200.0, 34.0)),
                        )
                        .clicked()
                    });
                    if browse_clicked.inner {
                        self.open_browse_dialog();
                    }
                    return;
                }

                if self.maps.is_empty() {
                    if self.is_scanning {
                        ui.centered_and_justified(|ui| {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("Scanning workshop maps...")
                                        .size(14.0)
                                        .color(TEXT_SECONDARY),
                                );
                            });
                        });
                    } else {
                        render_empty_card(
                            ui,
                            "No Workshop Maps Found",
                            &format!(
                                "No numeric map subfolders were found inside:\n{}\n\nSelect Steam's `steamapps\\workshop\\content\\311210` directory.",
                                self.active_workshop_path.display()
                            ),
                        );
                    }
                    return;
                }

                if self.view_cache.filtered_indices.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(64.0);
                        ui.label(
                            RichText::new("No maps match your current filter")
                                .size(15.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("Switch filter pills or press Esc to clear search.")
                                .size(12.5)
                                .color(TEXT_SECONDARY),
                        );
                        ui.add_space(12.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Reset Filters").size(12.5).color(TEXT_PRIMARY),
                                )
                                .fill(BG_SURFACE)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            self.filter_tab = FilterTab::All;
                            self.search_query.clear();
                            self.mark_view_dirty();
                        }
                    });
                    return;
                }

                // Sortable Column Header Bar
                let mut clicked_sort: Option<SortColumn> = None;
                egui::Frame::new()
                    .fill(BG_PANEL)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius {
                        nw: 7,
                        ne: 7,
                        sw: 0,
                        se: 0,
                    })
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        let total_w = ui.available_width();
                        let col_status = 152.0;
                        let col_actions = 170.0;
                        let col_files = 240.0_f32.min((total_w * 0.29).max(175.0));
                        let col_title =
                            (total_w - col_status - col_actions - col_files - 24.0).max(160.0);

                        ui.horizontal(|ui| {
                            if sortable_header(
                                ui,
                                col_status,
                                "STATUS",
                                self.sort_column == SortColumn::Status,
                                self.sort_ascending,
                            ) {
                                clicked_sort = Some(SortColumn::Status);
                            }
                            if sortable_header(
                                ui,
                                col_title,
                                "MAP TITLE / WORKSHOP ID",
                                self.sort_column == SortColumn::Title,
                                self.sort_ascending,
                            ) {
                                clicked_sort = Some(SortColumn::Title);
                            }
                            if sortable_header(
                                ui,
                                col_files,
                                &format!(
                                    "LOCALIZATION ({})",
                                    self.scan_options.prefix.as_str()
                                ),
                                self.sort_column == SortColumn::Size,
                                self.sort_ascending,
                            ) {
                                clicked_sort = Some(SortColumn::Size);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new("ACTIONS")
                                        .size(11.0)
                                        .strong()
                                        .color(TEXT_MUTED),
                                );
                            });
                        });
                    });

                if let Some(col) = clicked_sort {
                    if self.sort_column == col {
                        self.sort_ascending = !self.sort_ascending;
                    } else {
                        self.sort_column = col;
                        self.sort_ascending = true;
                    }
                    self.mark_view_dirty();
                    self.ensure_view_cache();
                }

                // Viewport-Culled Scrollable Table supporting inline expandable file drawers!
                egui::Frame::new()
                    .fill(BG_APP)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius {
                        nw: 0,
                        ne: 0,
                        sw: 7,
                        se: 7,
                    })
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("map_list_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                let clip = ui.clip_rect();
                                let row_w = ui.available_width();

                                for (vis_idx, &map_idx) in
                                    self.view_cache.filtered_indices.iter().enumerate()
                                {
                                    let map = &self.maps[map_idx];
                                    let is_expanded = !map.files.is_empty()
                                        && self.expanded_map_ids.contains(&map.id);
                                    let drawer_h = if is_expanded {
                                        (map.files.len() as f32 * 24.0) + 18.0
                                    } else {
                                        0.0
                                    };
                                    let total_item_h = MAP_ROW_HEIGHT + drawer_h;

                                    // Fast O(1) viewport culling for off-screen rows
                                    let next_y = ui.cursor().min.y;
                                    if next_y + total_item_h < clip.min.y - 40.0
                                        || next_y > clip.max.y + 40.0
                                    {
                                        ui.allocate_exact_size(
                                            Vec2::new(row_w, total_item_h),
                                            Sense::hover(),
                                        );
                                        continue;
                                    }

                                    render_single_map_row(
                                        ui,
                                        map,
                                        vis_idx,
                                        is_expanded,
                                        busy,
                                        self.use_hardlinks,
                                        self.scan_options.prefix,
                                        &mut pending_action,
                                    );

                                    if is_expanded {
                                        render_inline_file_drawer(ui, map);
                                    }
                                }
                            });
                    });
            });

        if let Some(action) = pending_action {
            match action {
                RowAction::Fix(map) => self.start_fix_maps(vec![map]),
                RowAction::ReclaimSingle(map) => self.prompt_reclaim(vec![map]),
                RowAction::OpenExplorer(path) => self.open_path_in_explorer(&path),
                RowAction::OpenSteamWorkshop(id) => self.open_steam_workshop_page(&id),
                RowAction::CopyText(text, label) => {
                    ui.ctx().copy_text(text.clone());
                    self.push_log(
                        LogLevel::Info,
                        format!("Copied {label} to clipboard: {text}"),
                    );
                }
                RowAction::ToggleExpand(id) => {
                    if !self.expanded_map_ids.remove(&id) {
                        self.expanded_map_ids.insert(id);
                    }
                }
            }
        }
    }

    fn render_reclaim_modal(&mut self, ctx: &egui::Context) {
        let Some(target) = self.reclaim_modal.clone() else {
            return;
        };

        let mut confirm = false;
        let mut cancel = false;

        egui::Modal::new(Id::unique("reclaim_disk_space_modal")).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.label(
                RichText::new("Reclaim Generated Localization Files?")
                    .size(15.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!(
                    "This will remove {} generated `{}` file(s) across {} map(s).",
                    target.file_count,
                    self.scan_options.prefix.as_str(),
                    target.maps.len()
                ))
                .size(12.5)
                .color(TEXT_SECONDARY),
            );
            ui.add_space(6.0);

            egui::Frame::new()
                .fill(BG_APP)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "• Physical SSD space to free: {}",
                            format_bytes(target.physical_bytes)
                        ))
                        .size(12.0)
                        .strong()
                        .color(STATUS_GREEN),
                    );
                    if target.hardlink_count > 0 {
                        ui.label(
                            RichText::new(format!(
                                "• NTFS hardlinks to unlink: {} (0 B physical)",
                                target.hardlink_count
                            ))
                            .size(11.5)
                            .color(STATUS_CYAN),
                        );
                    }
                    ui.label(
                        RichText::new(
                            "• Safety guarantee: Original `en_*` and base `zm_*` files are verified first and NEVER deleted.",
                        )
                        .size(11.5)
                        .color(TEXT_SECONDARY),
                    );
                });

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let confirm_btn = egui::Button::new(
                        RichText::new("Reclaim Now")
                            .size(12.5)
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(ACCENT_ORANGE)
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(112.0, 30.0));

                    if ui.add(confirm_btn).clicked() {
                        confirm = true;
                    }

                    let cancel_btn = egui::Button::new(
                        RichText::new("Cancel").size(12.5).color(TEXT_PRIMARY),
                    )
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(84.0, 30.0));

                    if ui.add(cancel_btn).clicked() {
                        cancel = true;
                    }
                });
            });
        });

        if cancel {
            self.reclaim_modal = None;
        } else if confirm {
            self.reclaim_modal = None;
            self.progress.active = true;
            self.progress.cancelling = false;
            self.worker.request_reclaim(
                self.active_workshop_path.clone(),
                target.maps,
                self.scan_options,
            );
        }
    }

    fn render_keybinds_modal(&mut self, ctx: &egui::Context) {
        if !self.keybinds_modal.open {
            return;
        }

        let mut close_requested = false;
        let mut browse_players = false;
        let mut open_players_explorer = false;
        let mut refresh_needed = false;
        let mut apply_requested = false;
        let mut unlock_requested = false;

        egui::Modal::new(Id::unique("bo3_fast_restart_keybinds_modal")).show(ctx, |ui| {
            ui.set_width(510.0);

            // Header
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Fast Restart Keybinds")
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(
                            "Edits players\\bindings_0.cfg & bindings_1.cfg cleanly (no memory injection)",
                        )
                        .size(11.5)
                        .color(TEXT_SECONDARY),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if draw_icon_clear_button(ui)
                        .on_hover_text("Close (Esc)")
                        .clicked()
                    {
                        close_requested = true;
                    }
                });
            });

            ui.add_space(10.0);

            // 1. BO3 players\ Folder Path Row
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("BO3 players\\ Folder:")
                        .size(12.0)
                        .strong()
                        .color(TEXT_SECONDARY),
                );
                let (b_fg, b_bg, b_border, b_txt) =
                    if self.keybinds_modal.inspection.players_dir_exists {
                        (
                            STATUS_GREEN,
                            STATUS_GREEN_BG,
                            STATUS_GREEN_BORDER,
                            self.keybinds_modal.detection_label.as_str(),
                        )
                    } else {
                        (
                            STATUS_ORANGE,
                            STATUS_ORANGE_BG,
                            STATUS_ORANGE_BORDER,
                            "Not Found",
                        )
                    };
                draw_pill(ui, b_txt, b_fg, b_bg, b_border);
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let path_w = (ui.available_width() - 134.0).max(200.0);
                let resp = ui.add_sized(
                    [path_w, 27.0],
                    egui::TextEdit::singleline(&mut self.keybinds_modal.players_path_input)
                        .font(egui::TextStyle::Monospace)
                        .hint_text(r"...\steamapps\common\Call of Duty Black Ops III\players"),
                );
                if resp.changed() {
                    self.keybinds_modal.detection_label = "Custom".to_string();
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    refresh_needed = true;
                }

                let browse_btn = egui::Button::new(
                    RichText::new(if self.browse_dialog_open {
                        "..."
                    } else {
                        "Browse"
                    })
                    .size(11.5)
                    .color(TEXT_PRIMARY),
                )
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(5))
                .min_size(Vec2::new(62.0, 27.0));

                if ui
                    .add_enabled(!self.browse_dialog_open, browse_btn)
                    .clicked()
                {
                    browse_players = true;
                }

                let folder_btn =
                    egui::Button::new(RichText::new("Folder").size(11.5).color(TEXT_PRIMARY))
                        .fill(BG_SURFACE)
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(5))
                        .min_size(Vec2::new(58.0, 27.0));

                if ui
                    .add_enabled(
                        self.keybinds_modal.inspection.players_dir_exists,
                        folder_btn,
                    )
                    .on_hover_text("Open players\\ folder in Windows Explorer")
                    .clicked()
                {
                    open_players_explorer = true;
                }
            });

            ui.add_space(10.0);

            // 2. Live Config Status Summary Card
            egui::Frame::new()
                .fill(BG_APP)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    let insp = &self.keybinds_modal.inspection;
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("STATUS")
                                .size(10.5)
                                .strong()
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(4.0);

                        if insp.has_any_active_bind() {
                            let mut parts = Vec::new();
                            if let Some(k) = insp.active_fast_restart_key() {
                                parts.push(format!("{k}=fast_restart"));
                            }
                            if let Some(k) = insp.active_map_restart_key() {
                                parts.push(format!("{k}=map_restart"));
                            }
                            draw_pill(
                                ui,
                                &format!("Active: {}", parts.join(", ")),
                                STATUS_GREEN,
                                STATUS_GREEN_BG,
                                STATUS_GREEN_BORDER,
                            );
                        } else {
                            draw_pill(
                                ui,
                                "No Restart Binds Active",
                                STATUS_GRAY,
                                STATUS_GRAY_BG,
                                STATUS_GRAY_BORDER,
                            );
                        }

                        if insp.all_existing_read_only() {
                            draw_pill(
                                ui,
                                "Read-Only",
                                STATUS_CYAN,
                                STATUS_CYAN_BG,
                                STATUS_CYAN_BORDER,
                            );
                        } else if insp.any_read_only() {
                            draw_pill(
                                ui,
                                "Partial Read-Only",
                                STATUS_YELLOW,
                                STATUS_YELLOW_BG,
                                STATUS_YELLOW_BORDER,
                            );
                        } else if insp.any_cfg_exists() {
                            draw_pill(
                                ui,
                                "Writable",
                                STATUS_GRAY,
                                STATUS_GRAY_BG,
                                STATUS_GRAY_BORDER,
                            );
                        }

                        if insp.any_backup_exists() {
                            draw_pill(
                                ui,
                                ".bak Saved",
                                STATUS_CYAN,
                                STATUS_CYAN_BG,
                                STATUS_CYAN_BORDER,
                            );
                        }
                    });

                    ui.add_space(6.0);
                    for file in &insp.files {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&file.file_name)
                                    .size(11.5)
                                    .monospace()
                                    .color(TEXT_PRIMARY),
                            );
                            if !file.exists {
                                draw_micro_tag(ui, "Not Found", STATUS_ORANGE, STATUS_ORANGE_BG);
                            } else if file.read_only {
                                draw_micro_tag(ui, "Read-Only (Locked)", STATUS_CYAN, STATUS_CYAN_BG);
                            } else {
                                draw_micro_tag(ui, "Writable", STATUS_GRAY, BG_SURFACE);
                            }

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let detail = match (
                                    file.fast_restart_key.as_deref(),
                                    file.map_restart_key.as_deref(),
                                ) {
                                    (Some(f), Some(m)) => {
                                        format!("fast_restart={f}  •  map_restart={m}")
                                    }
                                    (Some(f), None) => format!("fast_restart={f}"),
                                    (None, Some(m)) => format!("map_restart={m}"),
                                    (None, None) => "default binds".to_string(),
                                };
                                ui.label(
                                    RichText::new(detail)
                                        .size(11.0)
                                        .monospace()
                                        .color(TEXT_SECONDARY),
                                );
                            });
                        });
                    }
                });

            ui.add_space(10.0);

            // 3. Keybind Configuration Controls
            egui::Frame::new()
                .fill(BG_APP)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    render_keybind_picker_row(
                        ui,
                        "fast_restart_key_combo",
                        "Fast Restart",
                        "fast_restart  (instant round 1 reset)",
                        &mut self.keybinds_modal.config.fast_restart_enabled,
                        &mut self.keybinds_modal.config.fast_restart_key,
                    );
                    ui.add_space(8.0);
                    render_keybind_picker_row(
                        ui,
                        "map_restart_key_combo",
                        "Map Restart",
                        "map_restart  (full map & script reload)",
                        &mut self.keybinds_modal.config.map_restart_enabled,
                        &mut self.keybinds_modal.config.map_restart_key,
                    );
                    self.keybinds_modal.config.sanitize();
                });

            let validation_err = self.keybinds_modal.config.validate().err();
            if let Some(ref err) = validation_err {
                ui.add_space(6.0);
                ui.label(RichText::new(err).size(11.5).color(STATUS_ORANGE));
            }

            // 4. Note Banner (Host/Solo + Unlock reminder)
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(STATUS_YELLOW_BG)
                .stroke(Stroke::new(1.0, STATUS_YELLOW_BORDER))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(
                            "Works in Solo & Co-Op (Host only). Use Unlock before changing other in-game keybinds.",
                        )
                        .size(11.5)
                        .color(STATUS_YELLOW),
                    );
                });

            if self.bo3_running {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "BlackOps3.exe is running — restart the game after applying so BO3 reloads the updated config.",
                    )
                    .size(11.0)
                    .color(STATUS_ORANGE),
                );
            }

            // Optional inline result banner
            if let Some((level, ref msg)) = self.keybinds_modal.feedback {
                ui.add_space(8.0);
                let (fg, bg, border) = match level {
                    LogLevel::Success => (STATUS_GREEN, STATUS_GREEN_BG, STATUS_GREEN_BORDER),
                    LogLevel::Warning => (STATUS_YELLOW, STATUS_YELLOW_BG, STATUS_YELLOW_BORDER),
                    LogLevel::Error => (
                        Color32::from_rgb(248, 113, 113),
                        Color32::from_rgb(54, 18, 22),
                        DANGER_RED,
                    ),
                    LogLevel::Info => (TEXT_PRIMARY, BG_SURFACE, BORDER_SUBTLE),
                };
                egui::Frame::new()
                    .fill(bg)
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.label(RichText::new(msg).size(11.5).color(fg));
                    });
            }

            // 5. Action Footer: Remove / Unlock (left) | Close + Apply & Lock (right)
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let any_cfg = self.keybinds_modal.inspection.any_cfg_exists();
                let unlock_btn = egui::Button::new(
                    RichText::new("Remove / Unlock")
                        .size(12.0)
                        .strong()
                        .color(if any_cfg { TEXT_PRIMARY } else { TEXT_MUTED }),
                )
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(6))
                .min_size(Vec2::new(124.0, 30.0));

                if ui
                    .add_enabled(any_cfg, unlock_btn)
                    .on_hover_text(
                        "Remove custom fast_restart/map_restart binds and clear Read-Only on bindings_0.cfg & bindings_1.cfg",
                    )
                    .clicked()
                {
                    unlock_requested = true;
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let can_apply = any_cfg && validation_err.is_none();
                    let apply_btn = egui::Button::new(
                        RichText::new("Apply & Lock")
                            .size(12.5)
                            .strong()
                            .color(if can_apply {
                                Color32::WHITE
                            } else {
                                TEXT_MUTED
                            }),
                    )
                    .fill(if can_apply {
                        ACCENT_ORANGE
                    } else {
                        BG_SURFACE
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if can_apply {
                            ACCENT_ORANGE_BRIGHT
                        } else {
                            BORDER_SUBTLE
                        },
                    ))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(118.0, 30.0));

                    if ui
                        .add_enabled(can_apply, apply_btn)
                        .on_hover_text(
                            "Create one-time .bak backup, write binds to bindings_0.cfg & bindings_1.cfg, and lock Read-Only",
                        )
                        .clicked()
                    {
                        apply_requested = true;
                    }

                    let close_btn = egui::Button::new(
                        RichText::new("Close").size(12.0).color(TEXT_PRIMARY),
                    )
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(72.0, 30.0));

                    if ui.add(close_btn).clicked() {
                        close_requested = true;
                    }
                });
            });
        });

        if refresh_needed {
            self.refresh_keybinds_inspection(true);
        }
        if browse_players {
            self.open_players_browse_dialog();
        }
        if open_players_explorer {
            let dir = PathBuf::from(self.keybinds_modal.players_path_input.trim());
            self.open_path_in_explorer(&dir);
        }
        if apply_requested {
            let dir = PathBuf::from(self.keybinds_modal.players_path_input.trim());
            let cfg = self.keybinds_modal.config.clone();
            match keybinds::apply_and_lock(&dir, &cfg) {
                Ok(report) => {
                    self.push_log(LogLevel::Success, format!("[Keybinds] {}", report.summary));
                    self.keybinds_modal.feedback = Some((LogLevel::Success, report.summary));
                    self.refresh_keybinds_inspection(false);
                }
                Err(err) => {
                    self.push_log(LogLevel::Error, format!("[Keybinds] {err}"));
                    self.keybinds_modal.feedback = Some((LogLevel::Error, err));
                    self.refresh_keybinds_inspection(false);
                }
            }
        }
        if unlock_requested {
            let dir = PathBuf::from(self.keybinds_modal.players_path_input.trim());
            match keybinds::remove_and_unlock(&dir) {
                Ok(report) => {
                    self.push_log(LogLevel::Success, format!("[Keybinds] {}", report.summary));
                    self.keybinds_modal.feedback = Some((LogLevel::Success, report.summary));
                    self.refresh_keybinds_inspection(false);
                }
                Err(err) => {
                    self.push_log(LogLevel::Error, format!("[Keybinds] {err}"));
                    self.keybinds_modal.feedback = Some((LogLevel::Error, err));
                    self.refresh_keybinds_inspection(false);
                }
            }
        }
        if close_requested {
            self.keybinds_modal.open = false;
        }
    }
}

impl eframe::App for Bo3FixerApp {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker_events();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_worker_events();
        self.handle_keyboard_shortcuts(ui.ctx());
        self.ensure_view_cache();

        self.render_top_toolbar(ui);
        self.render_bottom_footer_and_logs(ui);
        self.render_map_table(ui);
        self.render_reclaim_modal(ui.ctx());
        self.render_keybinds_modal(ui.ctx());
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.worker.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Row & Drawer Rendering Helpers
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_single_map_row(
    ui: &mut egui::Ui,
    map: &MapEntry,
    vis_idx: usize,
    is_expanded: bool,
    busy: bool,
    use_hardlinks: bool,
    prefix: TargetPrefix,
    pending_action: &mut Option<RowAction>,
) {
    let row_w = ui.available_width();
    let (row_rect, row_resp) =
        ui.allocate_exact_size(Vec2::new(row_w, MAP_ROW_HEIGHT), Sense::click());

    let pointer_in_row = ui.rect_contains_pointer(row_rect);
    let bg_fill = if is_expanded {
        Color32::from_rgb(24, 30, 42)
    } else if pointer_in_row {
        BG_ROW_HOVER
    } else if vis_idx.is_multiple_of(2) {
        BG_APP
    } else {
        BG_ROW_ALT
    };

    // Paint row background, bottom divider, and 3 px left severity accent bar
    let painter = ui.painter();
    painter.rect_filled(row_rect, CornerRadius::ZERO, bg_fill);
    painter.line_segment(
        [
            Pos2::new(row_rect.min.x, row_rect.max.y - 0.5),
            Pos2::new(row_rect.max.x, row_rect.max.y - 0.5),
        ],
        Stroke::new(1.0, Color32::from_rgb(26, 31, 42)),
    );

    let accent_color = match map.status {
        MapStatus::NeedsFix => STATUS_YELLOW,
        MapStatus::IncompleteStub => STATUS_ORANGE,
        MapStatus::Ready => Color32::from_rgba_unmultiplied(34, 197, 94, 140),
        MapStatus::NoLocalization => Color32::from_rgb(42, 49, 64),
    };
    let accent_rect = Rect::from_min_max(
        row_rect.min,
        Pos2::new(row_rect.min.x + 3.0, row_rect.max.y),
    );
    painter.rect_filled(accent_rect, CornerRadius::ZERO, accent_color);

    // Right-click context menu on row
    row_resp.context_menu(|ui| {
        ui.set_min_width(185.0);
        ui.label(
            RichText::new(&map.title)
                .size(11.5)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.separator();

        if map.status.needs_action()
            && ui
                .add_enabled(!busy, egui::Button::new("Fix Map Now"))
                .clicked()
        {
            *pending_action = Some(RowAction::Fix(map.clone()));
            ui.close();
        }
        if map.target_present_count > 0
            && ui
                .add_enabled(
                    !busy,
                    egui::Button::new(format!("Reclaim {} Files...", prefix.as_str())),
                )
                .clicked()
        {
            *pending_action = Some(RowAction::ReclaimSingle(map.clone()));
            ui.close();
        }
        if ui.button("Open Folder in Explorer").clicked() {
            *pending_action = Some(RowAction::OpenExplorer(map.path.clone()));
            ui.close();
        }
        if ui.button("Open in Steam Workshop").clicked() {
            *pending_action = Some(RowAction::OpenSteamWorkshop(map.id.clone()));
            ui.close();
        }
        ui.separator();
        if ui.button("Copy Workshop ID").clicked() {
            *pending_action = Some(RowAction::CopyText(map.id.clone(), "Workshop ID"));
            ui.close();
        }
        if ui.button("Copy Folder Path").clicked() {
            *pending_action = Some(RowAction::CopyText(
                map.path.to_string_lossy().into_owned(),
                "Folder Path",
            ));
            ui.close();
        }
    });

    // Lay out columns inside `row_rect`
    let inner_rect = row_rect.shrink2(Vec2::new(12.0, 6.0));
    let mut child_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );

    let total_w = inner_rect.width();
    let col_status = 152.0;
    let col_actions = 170.0;
    let col_files = 240.0_f32.min((total_w * 0.29).max(175.0));
    let col_title = (total_w - col_status - col_actions - col_files - 24.0).max(150.0);

    // 1. Vector Expand Chevron + Status Badge
    child_ui.allocate_ui_with_layout(
        Vec2::new(col_status, inner_rect.height()),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (chevron_rect, _) = ui.allocate_exact_size(Vec2::new(12.0, 18.0), Sense::hover());
            if !map.files.is_empty() {
                let (dir, color) = if is_expanded {
                    (ChevronDir::Down, ACCENT_ORANGE_BRIGHT)
                } else {
                    (ChevronDir::Right, TEXT_MUTED)
                };
                paint_chevron(ui.painter(), chevron_rect.center(), 3.3, dir, color);
            }
            draw_status_badge(ui, map.status);
        },
    );

    // 2. Map Title + Workshop ID + Tags
    child_ui.allocate_ui_with_layout(
        Vec2::new(col_title, inner_rect.height()),
        Layout::top_down(Align::Min),
        |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(
                egui::Label::new(
                    RichText::new(&map.title)
                        .size(13.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                )
                .truncate(),
            );

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(
                    RichText::new(&map.id)
                        .size(11.0)
                        .monospace()
                        .color(TEXT_SECONDARY),
                );
                if !map.title_from_json {
                    ui.label(RichText::new("• no json").size(10.5).color(TEXT_MUTED));
                }
                if map.has_snd_files {
                    draw_micro_tag(ui, "snd", TEXT_SECONDARY, BG_SURFACE);
                }
                if map.has_audio_bank_files {
                    draw_micro_tag(
                        ui,
                        "audio",
                        ACCENT_ORANGE_BRIGHT,
                        Color32::from_rgb(44, 24, 14),
                    );
                }
                if map.hardlinked_count > 0
                    && map.hardlinked_count == map.ready_count
                    && map.ready_count > 0
                {
                    draw_micro_tag(ui, "0B LINK", STATUS_CYAN, STATUS_CYAN_BG);
                }
            });
        },
    );

    // 3. File Summary
    child_ui.allocate_ui_with_layout(
        Vec2::new(col_files, inner_rect.height()),
        Layout::top_down(Align::Min),
        |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let (line1, line2, color1) = summarize_map_files(map, use_hardlinks);
            ui.add(egui::Label::new(RichText::new(line1).size(11.5).color(color1)).truncate());
            ui.add(egui::Label::new(RichText::new(line2).size(10.5).color(TEXT_MUTED)).truncate());
        },
    );

    // 4. Action Buttons (Right-aligned)
    let mut button_clicked = false;
    child_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;

        let open_btn = egui::Button::new(RichText::new("Folder").size(11.5).color(TEXT_PRIMARY))
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(5))
            .min_size(Vec2::new(64.0, 27.0));

        if ui
            .add(open_btn)
            .on_hover_text(format!(
                "Open in Explorer: {}\n(Right-click row for Steam & Copy actions)",
                map.path.display()
            ))
            .clicked()
        {
            button_clicked = true;
            *pending_action = Some(RowAction::OpenExplorer(map.path.clone()));
        }

        if map.status.needs_action() {
            let (fill, border, fg) = match map.status {
                MapStatus::IncompleteStub => (STATUS_ORANGE_BG, STATUS_ORANGE, STATUS_ORANGE),
                _ => (STATUS_YELLOW_BG, STATUS_YELLOW, STATUS_YELLOW),
            };
            let fix_btn =
                egui::Button::new(RichText::new("Fix").size(11.5).strong().color(if busy {
                    TEXT_MUTED
                } else {
                    fg
                }))
                .fill(if busy { BG_SURFACE } else { fill })
                .stroke(Stroke::new(1.0, if busy { BORDER_SUBTLE } else { border }))
                .corner_radius(CornerRadius::same(5))
                .min_size(Vec2::new(64.0, 27.0));

            if ui
                .add_enabled(!busy, fix_btn)
                .on_hover_text(format!(
                    "{} {} file(s) ({}) -> {} prefix",
                    if use_hardlinks { "Hardlink" } else { "Copy" },
                    map.files_to_copy,
                    format_bytes(map.bytes_to_copy),
                    prefix.as_str()
                ))
                .clicked()
            {
                button_clicked = true;
                *pending_action = Some(RowAction::Fix(map.clone()));
            }
        } else {
            let label = if map.status == MapStatus::Ready {
                "Ready"
            } else {
                "Skip"
            };
            ui.add_enabled(
                false,
                egui::Button::new(RichText::new(label).size(11.0).color(TEXT_MUTED))
                    .fill(BG_PANEL)
                    .stroke(Stroke::new(1.0, Color32::from_rgb(32, 38, 50)))
                    .corner_radius(CornerRadius::same(5))
                    .min_size(Vec2::new(64.0, 27.0)),
            );
        }
    });

    // Clicking anywhere on the row (outside buttons) toggles the inline file breakdown drawer!
    if !button_clicked && !map.files.is_empty() {
        if pointer_in_row {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if row_resp.clicked() {
            *pending_action = Some(RowAction::ToggleExpand(map.id.clone()));
        }
    }
}

fn render_inline_file_drawer(ui: &mut egui::Ui, map: &MapEntry) {
    egui::Frame::new()
        .fill(BG_DRAWER)
        .inner_margin(Margin {
            left: 34,
            right: 16,
            top: 6,
            bottom: 8,
        })
        .stroke(Stroke::new(1.0, Color32::from_rgb(28, 34, 46)))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            for f in &map.files {
                ui.horizontal(|ui| {
                    ui.set_min_height(20.0);
                    let (badge_txt, fg, bg, border) = match f.status {
                        FileStatus::Ready if f.is_hardlinked => (
                            "LINKED • 0 B",
                            STATUS_CYAN,
                            STATUS_CYAN_BG,
                            STATUS_CYAN_BORDER,
                        ),
                        FileStatus::Ready => (
                            "COPIED • OK",
                            STATUS_GREEN,
                            STATUS_GREEN_BG,
                            STATUS_GREEN_BORDER,
                        ),
                        FileStatus::Missing => (
                            "MISSING",
                            STATUS_YELLOW,
                            STATUS_YELLOW_BG,
                            STATUS_YELLOW_BORDER,
                        ),
                        FileStatus::IncompleteStub => (
                            "STUB",
                            STATUS_ORANGE,
                            STATUS_ORANGE_BG,
                            STATUS_ORANGE_BORDER,
                        ),
                        FileStatus::SizeMismatch => (
                            "SIZE MISMATCH",
                            STATUS_ORANGE,
                            STATUS_ORANGE_BG,
                            STATUS_ORANGE_BORDER,
                        ),
                        FileStatus::Outdated => (
                            "OUTDATED",
                            STATUS_ORANGE,
                            STATUS_ORANGE_BG,
                            STATUS_ORANGE_BORDER,
                        ),
                    };

                    draw_pill(ui, badge_txt, fg, bg, border);
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "{}  ->  {}",
                            f.display_source_rel(),
                            f.display_target_rel()
                        ))
                        .size(11.5)
                        .monospace()
                        .color(TEXT_PRIMARY),
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let size_detail = match f.status {
                            FileStatus::IncompleteStub | FileStatus::SizeMismatch => format!(
                                "{} / {}",
                                format_bytes(f.target_size.unwrap_or(0)),
                                format_bytes(f.source_size)
                            ),
                            FileStatus::Outdated => {
                                format!("{} (en_ updated)", format_bytes(f.source_size))
                            }
                            _ => format_bytes(f.source_size),
                        };
                        ui.label(
                            RichText::new(size_detail)
                                .size(11.0)
                                .monospace()
                                .color(TEXT_SECONDARY),
                        );
                    });
                });
            }
        });
}

// ---------------------------------------------------------------------------
// Fonts, Theme & Vector Micro-Widgets
// ---------------------------------------------------------------------------

/// Load native Windows `segoeui.ttf` + `tahoma.ttf` directly via `std::fs::read` (~15 lines, 0 crates),
/// replacing the heavy `system_fonts` (`fontique`/`vello_cpu`) tree while giving crisp Segoe UI + Arabic support.
fn install_windows_fonts(ctx: &egui::Context) {
    #[cfg(windows)]
    {
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts_dir = windir.join("Fonts");

        let mut defs = FontDefinitions::default();
        let mut changed = false;

        if let Ok(bytes) = std::fs::read(fonts_dir.join("segoeui.ttf")) {
            defs.font_data
                .insert("segoe_ui".to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(prop) = defs.families.get_mut(&FontFamily::Proportional) {
                prop.insert(0, "segoe_ui".to_owned());
            }
            if let Some(mono) = defs.families.get_mut(&FontFamily::Monospace) {
                mono.push("segoe_ui".to_owned());
            }
            changed = true;
        }

        if let Ok(bytes) = std::fs::read(fonts_dir.join("tahoma.ttf")) {
            defs.font_data
                .insert("tahoma".to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(prop) = defs.families.get_mut(&FontFamily::Proportional) {
                prop.push("tahoma".to_owned());
            }
            if let Some(mono) = defs.families.get_mut(&FontFamily::Monospace) {
                mono.push("tahoma".to_owned());
            }
            changed = true;
        }

        if changed {
            ctx.set_fonts(defs);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = ctx;
    }
}

fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_PANEL;
    visuals.panel_fill = BG_APP;
    visuals.extreme_bg_color = Color32::from_rgb(10, 12, 16);
    visuals.faint_bg_color = BG_ROW_ALT;
    visuals.selection.bg_fill = Color32::from_rgb(154, 52, 18);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT_ORANGE_BRIGHT);

    visuals.widgets.noninteractive.bg_fill = BG_PANEL;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);

    visuals.widgets.inactive.bg_fill = BG_SURFACE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(36, 44, 58);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, BORDER_ACTIVE);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);

    visuals.widgets.active.bg_fill = Color32::from_rgb(46, 56, 74);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT_ORANGE_BRIGHT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);

    ctx.set_visuals(visuals);
}

/// Paint a crisp 3-bar BO3 orange tally emblem with `egui::Painter`.
fn draw_bo3_tally_mark(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(18.0, 18.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(4), Color32::from_rgb(36, 20, 12));
    p.rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0, Color32::from_rgb(138, 58, 16)),
        egui::StrokeKind::Inside,
    );
    for i in 0..3 {
        let x = rect.min.x + 4.0 + (i as f32 * 4.2);
        let bar = Rect::from_min_max(
            Pos2::new(x, rect.min.y + 3.5),
            Pos2::new(x + 2.2, rect.max.y - 3.5),
        );
        p.rect_filled(bar, CornerRadius::same(1), ACCENT_ORANGE_BRIGHT);
    }
}

/// Crisp vector `×` button for clearing search input.
fn draw_icon_clear_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::click());
    let bg = if resp.hovered() {
        Color32::from_rgb(42, 50, 66)
    } else {
        BG_SURFACE
    };
    let fg = if resp.hovered() {
        Color32::WHITE
    } else {
        TEXT_SECONDARY
    };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(5), bg);
    let c = rect.center();
    let d = 4.0;
    p.line_segment(
        [Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)],
        Stroke::new(1.5, fg),
    );
    p.line_segment(
        [Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)],
        Stroke::new(1.5, fg),
    );
    resp.on_hover_text("Clear search (Esc)")
}

fn toggle_chip(
    ui: &mut egui::Ui,
    label: &str,
    enabled: bool,
    active_color: Color32,
    tooltip: &str,
) -> egui::Response {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        if enabled { "● " } else { "○ " },
        0.0,
        egui::TextFormat {
            font_id: egui::FontId::proportional(10.0),
            color: if enabled { active_color } else { TEXT_MUTED },
            ..Default::default()
        },
    );
    job.append(
        label,
        0.0,
        egui::TextFormat {
            font_id: egui::FontId::proportional(11.5),
            color: if enabled {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            },
            ..Default::default()
        },
    );

    let btn = egui::Button::new(egui::WidgetText::from(job))
        .fill(if enabled {
            Color32::from_rgb(24, 34, 48)
        } else {
            BG_PANEL
        })
        .stroke(Stroke::new(
            1.0,
            if enabled { active_color } else { BORDER_SUBTLE },
        ))
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(0.0, 27.0));

    ui.add(btn).on_hover_text(tooltip)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChevronDir {
    Up,
    Down,
    Right,
}

/// Draw a crisp anti-aliased vector chevron with `egui::Painter` so UI arrows never rely on
/// missing Unicode triangle glyphs (`□`).
fn paint_chevron(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    dir: ChevronDir,
    color: Color32,
) {
    let points = match dir {
        ChevronDir::Right => vec![
            Pos2::new(center.x - radius * 0.45, center.y - radius),
            Pos2::new(center.x + radius * 0.55, center.y),
            Pos2::new(center.x - radius * 0.45, center.y + radius),
        ],
        ChevronDir::Down => vec![
            Pos2::new(center.x - radius, center.y - radius * 0.45),
            Pos2::new(center.x, center.y + radius * 0.55),
            Pos2::new(center.x + radius, center.y - radius * 0.45),
        ],
        ChevronDir::Up => vec![
            Pos2::new(center.x - radius, center.y + radius * 0.45),
            Pos2::new(center.x, center.y - radius * 0.55),
            Pos2::new(center.x + radius, center.y + radius * 0.45),
        ],
    };
    painter.add(egui::Shape::line(points, Stroke::new(1.6, color)));
}

/// Compact footer toggle button for the Activity Log drawer with a painted vector chevron.
fn draw_logs_toggle_button(
    ui: &mut egui::Ui,
    open: bool,
    log_count: usize,
    unread_errors: usize,
) -> egui::Response {
    let label = if unread_errors > 0 && !open {
        format!("Logs ({log_count}) • {unread_errors}!")
    } else {
        format!("Logs ({log_count})")
    };

    let fg = if open {
        TEXT_PRIMARY
    } else if unread_errors > 0 {
        STATUS_YELLOW
    } else {
        TEXT_SECONDARY
    };

    let galley = ui
        .painter()
        .layout_no_wrap(label, egui::FontId::proportional(11.5), fg);
    let width = (galley.size().x + 30.0).max(96.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let bg = if open {
        Color32::from_rgb(35, 42, 56)
    } else if resp.hovered() {
        Color32::from_rgb(36, 44, 58)
    } else {
        BG_SURFACE
    };
    let border = if open {
        ACCENT_ORANGE_BRIGHT
    } else if resp.hovered() {
        BORDER_ACTIVE
    } else {
        BORDER_SUBTLE
    };

    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(5), bg);
    p.rect_stroke(
        rect,
        CornerRadius::same(5),
        Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );

    let text_pos = Pos2::new(rect.min.x + 9.0, rect.center().y - galley.size().y * 0.5);
    p.galley(text_pos, galley, fg);

    let chevron_center = Pos2::new(rect.max.x - 11.0, rect.center().y);
    paint_chevron(
        p,
        chevron_center,
        3.2,
        if open {
            ChevronDir::Down
        } else {
            ChevronDir::Up
        },
        fg,
    );

    resp
}

/// Compact top-toolbar button to launch Black Ops III via Steam or indicate it is already running.
fn draw_launch_bo3_button(ui: &mut egui::Ui, running: bool, launching: bool) -> egui::Response {
    let interactive = !running && !launching;
    let sense = if interactive {
        Sense::click()
    } else {
        Sense::hover()
    };

    let (label, fg, bg, border, width, tooltip) = if running {
        (
            "Running",
            STATUS_GREEN,
            STATUS_GREEN_BG,
            STATUS_GREEN_BORDER,
            84.0,
            "BlackOps3.exe is currently running",
        )
    } else if launching {
        (
            "Starting...",
            STATUS_YELLOW,
            STATUS_YELLOW_BG,
            STATUS_YELLOW_BORDER,
            86.0,
            "Waiting for Steam to launch Black Ops III...",
        )
    } else {
        (
            "Launch BO3",
            TEXT_PRIMARY,
            BG_SURFACE,
            STATUS_GREEN_BORDER,
            92.0,
            "Launch Call of Duty: Black Ops III via Steam (steam://rungameid/311210)",
        )
    };

    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 28.0), sense);
    if interactive && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let fill = if interactive && resp.hovered() {
        STATUS_GREEN_BG
    } else {
        bg
    };
    let stroke_color = if interactive && resp.hovered() {
        STATUS_GREEN
    } else {
        border
    };

    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), fill);
    p.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0, stroke_color),
        egui::StrokeKind::Inside,
    );

    if running {
        p.circle_filled(
            Pos2::new(rect.min.x + 12.0, rect.center().y),
            3.3,
            STATUS_GREEN,
        );
        let galley = p.layout_no_wrap(label.to_string(), egui::FontId::proportional(11.5), fg);
        let pos = Pos2::new(rect.min.x + 21.0, rect.center().y - galley.size().y * 0.5);
        p.galley(pos, galley, fg);
    } else if launching {
        let galley = p.layout_no_wrap(label.to_string(), egui::FontId::proportional(11.5), fg);
        let pos = Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        p.galley(pos, galley, fg);
    } else {
        // Crisp vector play triangle on the left
        let cx = rect.min.x + 12.0;
        let cy = rect.center().y;
        p.add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(cx - 2.5, cy - 4.0),
                Pos2::new(cx + 4.0, cy),
                Pos2::new(cx - 2.5, cy + 4.0),
            ],
            STATUS_GREEN,
            Stroke::NONE,
        ));
        let galley = p.layout_no_wrap(label.to_string(), egui::FontId::proportional(11.5), fg);
        let pos = Pos2::new(rect.min.x + 21.0, rect.center().y - galley.size().y * 0.5);
        p.galley(pos, galley, fg);
    }

    resp.on_hover_text(tooltip)
}

/// Subtle, clickable footer update pill (`Update vX.Y.Z` + vector external-link arrow).
fn draw_update_pill(ui: &mut egui::Ui, tag_name: &str) -> egui::Response {
    let label = format!("Update {tag_name}");
    let fg = STATUS_CYAN;
    let galley = ui
        .painter()
        .layout_no_wrap(label, egui::FontId::proportional(11.0), fg);
    let width = galley.size().x + 28.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 21.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let bg = if resp.hovered() {
        Color32::from_rgb(20, 56, 80)
    } else {
        STATUS_CYAN_BG
    };
    let border = if resp.hovered() {
        STATUS_CYAN
    } else {
        STATUS_CYAN_BORDER
    };

    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(10), bg);
    p.rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );

    let text_pos = Pos2::new(rect.min.x + 9.0, rect.center().y - galley.size().y * 0.5);
    p.galley(text_pos, galley, fg);

    // Crisp vector north-east arrow (`↗`)
    let ax = rect.max.x - 10.0;
    let ay = rect.center().y;
    let stroke = Stroke::new(1.4, fg);
    p.line_segment(
        [Pos2::new(ax - 3.0, ay + 3.0), Pos2::new(ax + 3.0, ay - 3.0)],
        stroke,
    );
    p.add(egui::Shape::line(
        vec![
            Pos2::new(ax - 1.5, ay - 3.0),
            Pos2::new(ax + 3.0, ay - 3.0),
            Pos2::new(ax + 3.0, ay + 1.5),
        ],
        stroke,
    ));

    resp
}

fn config_from_inspection(insp: &KeybindsInspection) -> RestartKeybindConfig {
    if !insp.has_any_active_bind() {
        return RestartKeybindConfig::default();
    }
    let fast = insp.active_fast_restart_key();
    let map = insp.active_map_restart_key();
    RestartKeybindConfig {
        fast_restart_enabled: fast.is_some(),
        fast_restart_key: fast.unwrap_or("L").to_string(),
        map_restart_enabled: map.is_some(),
        map_restart_key: map.unwrap_or("P").to_string(),
    }
}

fn render_keybind_picker_row(
    ui: &mut egui::Ui,
    combo_salt: &str,
    label: &str,
    subtitle: &str,
    enabled: &mut bool,
    key_value: &mut String,
) {
    ui.horizontal(|ui| {
        ui.checkbox(enabled, "");
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new(label).size(12.5).strong().color(if *enabled {
                TEXT_PRIMARY
            } else {
                TEXT_MUTED
            }));
            ui.label(
                RichText::new(subtitle)
                    .size(10.5)
                    .monospace()
                    .color(TEXT_MUTED),
            );
        });

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_enabled_ui(*enabled, |ui| {
                egui::ComboBox::from_id_salt(combo_salt)
                    .width(86.0)
                    .selected_text("Presets")
                    .show_ui(ui, |ui| {
                        for &preset in PRESET_KEYS {
                            let selected = key_value.eq_ignore_ascii_case(preset);
                            if ui.selectable_label(selected, preset).clicked() {
                                *key_value = preset.to_string();
                            }
                        }
                    });

                ui.add_sized(
                    [78.0, 26.0],
                    egui::TextEdit::singleline(key_value)
                        .font(egui::TextStyle::Monospace)
                        .align(egui::Align2::CENTER_CENTER)
                        .hint_text("KEY"),
                );
            });
        });
    });
}

fn sortable_header(
    ui: &mut egui::Ui,
    width: f32,
    title: &str,
    is_active: bool,
    ascending: bool,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 18.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if is_active {
        ACCENT_ORANGE_BRIGHT
    } else if resp.hovered() {
        TEXT_PRIMARY
    } else {
        TEXT_MUTED
    };

    let galley =
        ui.painter()
            .layout_no_wrap(title.to_string(), egui::FontId::proportional(11.0), color);
    let text_w = galley.size().x;
    let text_pos = Pos2::new(rect.min.x, rect.center().y - galley.size().y * 0.5);
    ui.painter().galley(text_pos, galley, color);

    if is_active {
        let chevron_center = Pos2::new(rect.min.x + text_w + 9.0, rect.center().y);
        paint_chevron(
            ui.painter(),
            chevron_center,
            3.0,
            if ascending {
                ChevronDir::Up
            } else {
                ChevronDir::Down
            },
            color,
        );
    }
    resp.clicked()
}

fn draw_pill(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32, border: Color32) {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).strong().color(fg));
        });
}

fn draw_micro_tag(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(9.5).strong().color(fg));
        });
}

fn draw_status_badge(ui: &mut egui::Ui, status: MapStatus) {
    let (fg, bg, border) = match status {
        MapStatus::Ready => (STATUS_GREEN, STATUS_GREEN_BG, STATUS_GREEN_BORDER),
        MapStatus::NeedsFix => (STATUS_YELLOW, STATUS_YELLOW_BG, STATUS_YELLOW_BORDER),
        MapStatus::IncompleteStub => (STATUS_ORANGE, STATUS_ORANGE_BG, STATUS_ORANGE_BORDER),
        MapStatus::NoLocalization => (STATUS_GRAY, STATUS_GRAY_BG, STATUS_GRAY_BORDER),
    };

    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(RichText::new("●").size(9.0).color(fg));
                ui.label(RichText::new(status.label()).size(11.0).strong().color(fg));
            });
        });
}

fn summarize_map_files(map: &MapEntry, use_hardlinks: bool) -> (String, String, Color32) {
    match map.status {
        MapStatus::NoLocalization => (
            "No en_ localization files".to_string(),
            "Skipped (base map only)".to_string(),
            TEXT_MUTED,
        ),
        MapStatus::Ready => {
            let sub = if map.hardlinked_count == map.files.len() {
                "NTFS hardlinked (0 B extra disk) • click for files".to_string()
            } else if map.hardlinked_count > 0 {
                format!(
                    "{} linked, {} copied ({}) • click for files",
                    map.hardlinked_count,
                    map.files.len() - map.hardlinked_count,
                    format_bytes(map.reclaimable_physical_bytes)
                )
            } else {
                format!(
                    "Copied ({} disk used) • click for files",
                    format_bytes(map.reclaimable_physical_bytes)
                )
            };
            (
                format!(
                    "{} file{} ready ({})",
                    map.files.len(),
                    if map.files.len() == 1 { "" } else { "s" },
                    format_bytes(map.total_en_bytes)
                ),
                sub,
                STATUS_GREEN,
            )
        }
        MapStatus::NeedsFix => (
            format!(
                "{} missing ({})",
                map.missing_count,
                format_bytes(map.bytes_to_copy)
            ),
            if use_hardlinks {
                "0 B disk via Hardlink • click to inspect".to_string()
            } else {
                format!(
                    "{} / {} ready • click to inspect",
                    map.ready_count,
                    map.files.len()
                )
            },
            STATUS_YELLOW,
        ),
        MapStatus::IncompleteStub => {
            let mut parts = Vec::new();
            if map.stub_count > 0 {
                parts.push(format!(
                    "{} stub{}",
                    map.stub_count,
                    if map.stub_count == 1 { "" } else { "s" }
                ));
            }
            if map.outdated_count > 0 {
                parts.push(format!("{} outdated", map.outdated_count));
            }
            if map.missing_count > 0 {
                parts.push(format!("{} missing", map.missing_count));
            }
            (
                format!("{} ({})", parts.join(", "), format_bytes(map.bytes_to_copy)),
                "Will replace atomically • click to inspect".to_string(),
                STATUS_ORANGE,
            )
        }
    }
}

fn render_empty_card(ui: &mut egui::Ui, heading: &str, body: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(56.0);
        egui::Frame::new()
            .fill(BG_PANEL)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(28, 22))
            .show(ui, |ui| {
                ui.set_max_width(520.0);
                ui.label(
                    RichText::new(heading)
                        .size(16.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(8.0);
                ui.label(RichText::new(body).size(12.5).color(TEXT_SECONDARY));
            });
    });
}
