use crate::platform::are_hardlinked_together;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Tolerance for filesystem timestamp comparisons (2 seconds covers FAT/NTFS rounding).
const MTIME_TOLERANCE: Duration = Duration::from_secs(2);

/// Supported Middle East Black Ops III localization prefixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TargetPrefix {
    /// English-Arabic Steam Middle East release (default).
    #[default]
    Ea,
    /// Arabic Steam Middle East release.
    Aa,
}

impl TargetPrefix {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ea => "ea_",
            Self::Aa => "aa_",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Ea => "ea_  EN/AR",
            Self::Aa => "aa_  Arabic",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Ea => "ea_ (English-Arabic)",
            Self::Aa => "aa_ (Arabic)",
        }
    }
}

/// Configuration for scanning Workshop map folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanOptions {
    pub prefix: TargetPrefix,
    /// Also inspect localized sound bank files (`en_*.sabl`, `en_*.sabs`).
    pub include_sound_banks: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            prefix: TargetPrefix::Ea,
            include_sound_banks: true,
        }
    }
}

/// Per-file comparison state between an `en_*` source file and its target prefix counterpart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileStatus {
    /// Target file exists, matches exact byte size of `en_`, and is up-to-date.
    Ready,
    /// Target file does not exist.
    Missing,
    /// Target file exists, but is smaller than the `en_` file (stub / empty / partial).
    IncompleteStub,
    /// Target file exists, but its byte size is larger than the `en_` file.
    SizeMismatch,
    /// Target file matches byte size, but `en_` was modified more recently (Steam Workshop update).
    Outdated,
}

impl FileStatus {
    pub const fn needs_copy(self) -> bool {
        !matches!(self, Self::Ready)
    }
}

/// Overall classification of a Black Ops III Steam Workshop map folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MapStatus {
    /// Yellow: `en_` files exist, target prefix files are missing.
    NeedsFix,
    /// Orange: Target prefix files exist, but at least one is a stub, mismatched, or outdated.
    IncompleteStub,
    /// Green: Matching target prefix files exist, match exact byte size, and are up-to-date.
    Ready,
    /// Gray: No `en_` localization files found in this folder.
    NoLocalization,
}

impl MapStatus {
    pub const fn needs_action(self) -> bool {
        matches!(self, Self::NeedsFix | Self::IncompleteStub)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::NeedsFix => "Needs Fix",
            Self::IncompleteStub => "Stub / Outdated",
            Self::NoLocalization => "No Loc Files",
        }
    }
}

/// A single `en_*` localization file and its corresponding target prefix file status.
#[derive(Debug, Clone)]
pub struct LocalizationFile {
    /// `None` if in map root, `Some("snd")` if inside the `snd` subfolder.
    pub subdir: Option<String>,
    pub source_path: PathBuf,
    pub target_path: PathBuf,
    pub source_name: String,
    pub target_name: String,
    pub source_size: u64,
    pub target_size: Option<u64>,
    pub status: FileStatus,
    /// `true` when `source_path` and `target_path` share the same NTFS file record (0 extra disk space).
    pub is_hardlinked: bool,
    /// Physical bytes freed on disk if `target_path` is removed (`0` for hardlinks, `target_size` for copies).
    pub reclaimable_physical_bytes: u64,
    pub is_sound_bank: bool,
}

impl LocalizationFile {
    pub fn display_source_rel(&self) -> String {
        match &self.subdir {
            Some(sub) => format!("{sub}\\{}", self.source_name),
            None => self.source_name.clone(),
        }
    }

    pub fn display_target_rel(&self) -> String {
        match &self.subdir {
            Some(sub) => format!("{sub}\\{}", self.target_name),
            None => self.target_name.clone(),
        }
    }
}

/// Scanned state of one Workshop map folder under `311210\<numeric_id>`.
#[derive(Debug, Clone)]
pub struct MapEntry {
    pub id: String,
    pub title: String,
    /// Pre-lowercased title + ID for zero-allocation search filtering on the UI thread.
    pub search_key: String,
    pub title_from_json: bool,
    pub path: PathBuf,
    pub status: MapStatus,
    pub files: Vec<LocalizationFile>,
    pub total_en_bytes: u64,
    pub bytes_to_copy: u64,
    pub files_to_copy: usize,
    pub missing_count: usize,
    pub stub_count: usize,
    pub outdated_count: usize,
    pub ready_count: usize,
    pub hardlinked_count: usize,
    /// Count of existing `ea_*`/`aa_*` target files that have a verified `en_*` source twin.
    pub target_present_count: usize,
    /// Actual disk bytes freed if all existing target files in this map are removed.
    pub reclaimable_physical_bytes: u64,
    pub has_snd_files: bool,
    pub has_audio_bank_files: bool,
}

#[derive(Debug, Clone)]
pub struct ScanOutput {
    pub maps: Vec<MapEntry>,
    pub warnings: Vec<String>,
}

/// Scan every numeric subfolder inside the `311210` workshop root.
pub fn scan_workshop_dir(root: &Path, options: ScanOptions) -> Result<ScanOutput, String> {
    if !root.exists() {
        return Err(format!(
            "Workshop folder does not exist: {}",
            root.display()
        ));
    }
    if !root.is_dir() {
        return Err(format!(
            "Selected path is not a directory: {}",
            root.display()
        ));
    }

    let read_dir = fs::read_dir(root)
        .map_err(|e| format!("Could not read workshop folder {}: {e}", root.display()))?;

    let mut maps = Vec::new();
    let mut warnings = Vec::new();

    for entry_res in read_dir {
        let entry = match entry_res {
            Ok(e) => e,
            Err(e) => {
                warnings.push(format!(
                    "Skipped unreadable entry in {}: {e}",
                    root.display()
                ));
                continue;
            }
        };

        let path = entry.path();
        let is_dir = entry
            .file_type()
            .map(|ft| ft.is_dir())
            .unwrap_or_else(|_| path.is_dir());
        if !is_dir {
            continue;
        }

        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };

        // Only inspect numeric Steam Workshop item subfolders (e.g., "2112576356").
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }

        let (map_entry, mut map_warnings) = scan_single_map(&path, name, options);
        maps.push(map_entry);
        warnings.append(&mut map_warnings);
    }

    sort_maps_default(&mut maps);

    Ok(ScanOutput { maps, warnings })
}

/// Scan a single Workshop map folder (`<311210>\<id>`) for `workshop.json` and `en_*` localization
/// files in both the map root and `snd` subfolder (if present).
pub fn scan_single_map(
    map_dir: &Path,
    id: String,
    options: ScanOptions,
) -> (MapEntry, Vec<String>) {
    let mut warnings = Vec::new();

    let (title, title_from_json) = match read_workshop_title(map_dir) {
        Some(t) => (t, true),
        None => (id.clone(), false),
    };
    let search_key = format!("{}\n{}", title.to_lowercase(), id);

    let mut files = Vec::new();
    let mut snd_dir: Option<PathBuf> = None;

    // 1. Inspect map root directory for `en_*` localization files and locate `snd` subfolder.
    match fs::read_dir(map_dir) {
        Ok(entries) => {
            for entry_res in entries {
                let entry = match entry_res {
                    Ok(e) => e,
                    Err(e) => {
                        warnings.push(format!("Map {id}: failed reading entry: {e}"));
                        continue;
                    }
                };
                let entry_path = entry.path();
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };

                if file_type.is_dir() && name.eq_ignore_ascii_case("snd") {
                    snd_dir = Some(entry_path);
                } else if file_type.is_file()
                    && is_en_localization_file(&name, options.include_sound_banks)
                    && let Some(loc_file) =
                        inspect_localization_file(map_dir, &entry_path, name, None, options.prefix)
                {
                    files.push(loc_file);
                }
            }
        }
        Err(e) => {
            warnings.push(format!(
                "Map {id} ({}): could not read directory: {e}",
                map_dir.display()
            ));
        }
    }

    // 2. Inspect `snd` subfolder if present.
    let mut has_snd_files = false;
    if let Some(snd_path) = snd_dir {
        match fs::read_dir(&snd_path) {
            Ok(entries) => {
                for entry_res in entries {
                    let entry = match entry_res {
                        Ok(e) => e,
                        Err(e) => {
                            warnings.push(format!("Map {id}\\snd: failed reading entry: {e}"));
                            continue;
                        }
                    };
                    let entry_path = entry.path();
                    let Ok(file_type) = entry.file_type() else {
                        continue;
                    };
                    if !file_type.is_file() {
                        continue;
                    }
                    let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    if is_en_localization_file(&name, options.include_sound_banks)
                        && let Some(loc_file) = inspect_localization_file(
                            &snd_path,
                            &entry_path,
                            name,
                            Some("snd".to_string()),
                            options.prefix,
                        )
                    {
                        has_snd_files = true;
                        files.push(loc_file);
                    }
                }
            }
            Err(e) => {
                warnings.push(format!(
                    "Map {id}\\snd ({}): could not read directory: {e}",
                    snd_path.display()
                ));
            }
        }
    }

    files.sort_by(|a, b| {
        a.subdir.cmp(&b.subdir).then_with(|| {
            a.source_name
                .to_ascii_lowercase()
                .cmp(&b.source_name.to_ascii_lowercase())
        })
    });

    let mut total_en_bytes = 0u64;
    let mut bytes_to_copy = 0u64;
    let mut files_to_copy = 0usize;
    let mut missing_count = 0usize;
    let mut stub_count = 0usize;
    let mut outdated_count = 0usize;
    let mut ready_count = 0usize;
    let mut hardlinked_count = 0usize;
    let mut target_present_count = 0usize;
    let mut reclaimable_physical_bytes = 0u64;
    let mut has_audio_bank_files = false;

    for f in &files {
        total_en_bytes = total_en_bytes.saturating_add(f.source_size);
        if f.is_sound_bank {
            has_audio_bank_files = true;
        }
        if f.is_hardlinked {
            hardlinked_count += 1;
        }
        if f.target_size.is_some() {
            target_present_count += 1;
            reclaimable_physical_bytes =
                reclaimable_physical_bytes.saturating_add(f.reclaimable_physical_bytes);
        }

        match f.status {
            FileStatus::Ready => ready_count += 1,
            FileStatus::Missing => {
                missing_count += 1;
                files_to_copy += 1;
                bytes_to_copy = bytes_to_copy.saturating_add(f.source_size);
            }
            FileStatus::IncompleteStub | FileStatus::SizeMismatch => {
                stub_count += 1;
                files_to_copy += 1;
                bytes_to_copy = bytes_to_copy.saturating_add(f.source_size);
            }
            FileStatus::Outdated => {
                outdated_count += 1;
                files_to_copy += 1;
                bytes_to_copy = bytes_to_copy.saturating_add(f.source_size);
            }
        }
    }

    let status = classify_map_status(&files);

    (
        MapEntry {
            id,
            title,
            search_key,
            title_from_json,
            path: map_dir.to_path_buf(),
            status,
            files,
            total_en_bytes,
            bytes_to_copy,
            files_to_copy,
            missing_count,
            stub_count,
            outdated_count,
            ready_count,
            hardlinked_count,
            target_present_count,
            reclaimable_physical_bytes,
            has_snd_files,
            has_audio_bank_files,
        },
        warnings,
    )
}

pub fn sort_maps_default(maps: &mut [MapEntry]) {
    maps.sort_by(|a, b| {
        a.status
            .cmp(&b.status)
            .then_with(|| a.search_key.cmp(&b.search_key))
    });
}

pub fn is_sound_bank_extension(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("sabl") || ext.eq_ignore_ascii_case("sabs")
}

pub fn is_core_fastfile_extension(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("ff") || ext.eq_ignore_ascii_case("xpak")
}

/// Returns `true` iff `file_name` starts with `en_` (case-insensitive) and has an allowed
/// localization extension (`.ff`/`.xpak`, plus `.sabl`/`.sabs` when `include_sound_banks` is true).
pub fn is_en_localization_file(file_name: &str, include_sound_banks: bool) -> bool {
    let bytes = file_name.as_bytes();
    if bytes.len() <= 3 || !bytes[..3].eq_ignore_ascii_case(b"en_") {
        return false;
    }

    Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            is_core_fastfile_extension(ext) || (include_sound_banks && is_sound_bank_extension(ext))
        })
}

/// Accepts any `en_*` file whose extension is one of `.ff`, `.xpak`, `.sabl`, or `.sabs`.
pub fn is_any_supported_en_file(file_name: &str) -> bool {
    is_en_localization_file(file_name, true)
}

/// Compute target filename by replacing the leading 3-byte `en_` prefix with `ea_` or `aa_`.
pub fn build_target_filename(source_name: &str, prefix: TargetPrefix) -> Option<String> {
    if !is_any_supported_en_file(source_name) {
        return None;
    }
    Some(format!("{}{}", prefix.as_str(), &source_name[3..]))
}

fn is_source_newer_than_target(
    source_mtime: Option<SystemTime>,
    target_mtime: Option<SystemTime>,
) -> bool {
    let (Some(src), Some(dst)) = (source_mtime, target_mtime) else {
        return false;
    };
    match src.duration_since(dst) {
        Ok(diff) => diff > MTIME_TOLERANCE,
        Err(_) => false,
    }
}

fn inspect_localization_file(
    dir: &Path,
    source_path: &Path,
    source_name: String,
    subdir: Option<String>,
    prefix: TargetPrefix,
) -> Option<LocalizationFile> {
    let source_meta = fs::metadata(source_path).ok()?;
    let source_size = source_meta.len();
    let source_mtime = source_meta.modified().ok();

    let target_name = build_target_filename(&source_name, prefix)?;
    let target_path = dir.join(&target_name);

    let is_sound_bank = Path::new(&source_name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(is_sound_bank_extension);

    let target_meta = fs::metadata(&target_path).ok().filter(|m| m.is_file());
    let target_size = target_meta.as_ref().map(|m| m.len());
    let target_mtime = target_meta.as_ref().and_then(|m| m.modified().ok());

    let is_hardlinked = target_size.is_some() && are_hardlinked_together(source_path, &target_path);

    let reclaimable_physical_bytes = match target_size {
        Some(sz) if !is_hardlinked => sz,
        _ => 0,
    };

    let status = match target_size {
        None => FileStatus::Missing,
        Some(sz) if sz < source_size => FileStatus::IncompleteStub,
        Some(sz) if sz > source_size => FileStatus::SizeMismatch,
        Some(_) => {
            if !is_hardlinked && is_source_newer_than_target(source_mtime, target_mtime) {
                FileStatus::Outdated
            } else {
                FileStatus::Ready
            }
        }
    };

    Some(LocalizationFile {
        subdir,
        source_path: source_path.to_path_buf(),
        target_path,
        source_name,
        target_name,
        source_size,
        target_size,
        status,
        is_hardlinked,
        reclaimable_physical_bytes,
        is_sound_bank,
    })
}

fn classify_map_status(files: &[LocalizationFile]) -> MapStatus {
    if files.is_empty() {
        return MapStatus::NoLocalization;
    }
    if files.iter().all(|f| f.status == FileStatus::Ready) {
        return MapStatus::Ready;
    }
    if files.iter().any(|f| {
        matches!(
            f.status,
            FileStatus::IncompleteStub | FileStatus::SizeMismatch | FileStatus::Outdated
        )
    }) {
        return MapStatus::IncompleteStub;
    }
    MapStatus::NeedsFix
}

// ---------------------------------------------------------------------------
// `workshop.json` parser (`serde` + `serde_json`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct WorkshopMetadata {
    #[serde(alias = "Title", alias = "title")]
    title: Option<String>,
}

/// Extract the trimmed map title from `<map_dir>\workshop.json`.
/// Returns `None` if missing, unreadable, or blank (caller falls back to folder ID).
pub fn read_workshop_title(map_dir: &Path) -> Option<String> {
    let json_path = map_dir.join("workshop.json");
    let raw = fs::read_to_string(&json_path).ok()?;
    parse_workshop_title_str(&raw)
}

pub fn parse_workshop_title_str(raw: &str) -> Option<String> {
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw);

    let parsed = serde_json::from_str::<WorkshopMetadata>(trimmed).or_else(|_| {
        let sanitized = sanitize_json_control_chars(trimmed);
        serde_json::from_str::<WorkshopMetadata>(&sanitized)
    });

    parsed
        .ok()
        .and_then(|meta| meta.title)
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// Some BO3 `workshop.json` files contain unescaped raw newlines/tabs inside `"Description"`.
/// Escaping control characters inside JSON string literals lets `serde_json` parse them cleanly.
fn sanitize_json_control_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;

    for ch in input.chars() {
        if in_string {
            if escaped {
                out.push(ch);
                escaped = false;
                continue;
            }
            match ch {
                '\\' => {
                    out.push(ch);
                    escaped = true;
                }
                '"' => {
                    out.push(ch);
                    in_string = false;
                }
                '\n' => out.push_str(r"\n"),
                '\r' => out.push_str(r"\r"),
                '\t' => out.push_str(r"\t"),
                c if (c as u32) < 0x20 => {}
                _ => out.push(ch),
            }
        } else {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_en_fastfiles_and_toggles_sound_banks() {
        assert!(is_en_localization_file("en_zm_leviathan.ff", false));
        assert!(is_en_localization_file("en_zm_leviathan.xpak", false));
        assert!(is_en_localization_file("EN_CORE_MOD.FF", true));
        assert!(is_en_localization_file("En_Sound_Patch.XPAK", true));

        // .sabl and .sabs respected only when include_sound_banks == true
        assert!(!is_en_localization_file("en_zm_vox.sabl", false));
        assert!(!is_en_localization_file("en_zm_vox.sabs", false));
        assert!(is_en_localization_file("en_zm_vox.sabl", true));
        assert!(is_en_localization_file("EN_ZM_VOX.SABS", true));

        // Must NOT match base map files, target files, temp part files, or other extensions
        assert!(!is_en_localization_file("zm_leviathan.ff", true));
        assert!(!is_en_localization_file("zm_leviathan.sabl", true));
        assert!(!is_en_localization_file("ea_zm_leviathan.ff", true));
        assert!(!is_en_localization_file("aa_zm_leviathan.xpak", true));
        assert!(!is_en_localization_file(
            "ea_zm_leviathan.ff.bo3fix.part",
            true
        ));
        assert!(!is_en_localization_file("en_notes.txt", true));
        assert!(!is_en_localization_file("en_", true));
        assert!(!is_en_localization_file("workshop.json", true));
    }

    #[test]
    fn builds_target_filenames_preserving_rest_of_name() {
        assert_eq!(
            build_target_filename("en_zm_leviathan.ff", TargetPrefix::Ea).as_deref(),
            Some("ea_zm_leviathan.ff")
        );
        assert_eq!(
            build_target_filename("EN_ZM_Map.SABL", TargetPrefix::Aa).as_deref(),
            Some("aa_ZM_Map.SABL")
        );
        assert_eq!(build_target_filename("zm_base.ff", TargetPrefix::Ea), None);
    }

    #[test]
    fn parses_workshop_json_with_bom_and_raw_newlines() {
        let valid = "\u{feff}{\"Title\": \"Leviathan\", \"FolderName\": \"zm_leviathan\"}";
        assert_eq!(
            parse_workshop_title_str(valid).as_deref(),
            Some("Leviathan")
        );

        let quirky =
            "{\n\"Title\": \"Kino Reimagined\",\n\"Description\": \"Line 1\nLine 2\tTabbed\"\n}";
        assert_eq!(
            parse_workshop_title_str(quirky).as_deref(),
            Some("Kino Reimagined")
        );

        let blank = "{\"Title\": \"   \"}";
        assert_eq!(parse_workshop_title_str(blank), None);
    }

    #[test]
    fn classifies_statuses_sound_banks_outdated_and_hardlinks() {
        let root = std::env::temp_dir().join(format!("bo3_scan_v2_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        // 1. Ready map via hardlink (root .ff + snd .sabl)
        let m_ready = root.join("1001");
        fs::create_dir_all(m_ready.join("snd")).unwrap();
        fs::write(m_ready.join("workshop.json"), r#"{"Title": "Ready Map"}"#).unwrap();
        fs::write(m_ready.join("zm_ready.ff"), b"base_map").unwrap();
        fs::write(m_ready.join("en_zm_ready.ff"), b"1234567890").unwrap();
        fs::hard_link(
            m_ready.join("en_zm_ready.ff"),
            m_ready.join("ea_zm_ready.ff"),
        )
        .unwrap();
        fs::write(m_ready.join("snd").join("en_snd.sabl"), b"abcdef").unwrap();
        fs::write(m_ready.join("snd").join("ea_snd.sabl"), b"abcdef").unwrap();

        // 2. Needs Fix map (Yellow: en_ exists, ea_ missing)
        let m_needs = root.join("1002");
        fs::create_dir_all(&m_needs).unwrap();
        fs::write(
            m_needs.join("workshop.json"),
            r#"{"Title": "Missing EA Map"}"#,
        )
        .unwrap();
        fs::write(m_needs.join("en_zm_missing.ff"), b"full_content_here").unwrap();

        // 3. Outdated map (Orange: same byte size, but en_ modified 30s after ea_)
        let m_outdated = root.join("1003");
        fs::create_dir_all(&m_outdated).unwrap();
        let src_out = m_outdated.join("en_zm_upd.xpak");
        let dst_out = m_outdated.join("ea_zm_upd.xpak");
        fs::write(&src_out, b"0123456789abcdef").unwrap();
        fs::write(&dst_out, b"0123456789abcdef").unwrap();
        let older_time = SystemTime::now() - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&dst_out)
            .unwrap()
            .set_modified(older_time)
            .unwrap();

        // 4. No Localization Files (Gray: only base zm_ file)
        let m_noloc = root.join("1004");
        fs::create_dir_all(&m_noloc).unwrap();
        fs::write(m_noloc.join("zm_mod.ff"), b"base").unwrap();

        let opts = ScanOptions {
            prefix: TargetPrefix::Ea,
            include_sound_banks: true,
        };
        let out = scan_workshop_dir(&root, opts).unwrap();
        assert_eq!(out.maps.len(), 4);

        let find = |id: &str| out.maps.iter().find(|m| m.id == id).unwrap();
        let r1001 = find("1001");
        assert_eq!(r1001.status, MapStatus::Ready);
        assert!(r1001.has_snd_files);
        assert!(r1001.has_audio_bank_files);
        assert_eq!(r1001.files.len(), 2);
        assert_eq!(r1001.hardlinked_count, 1);
        // Only the copied .sabl (6 bytes) uses physical extra space; the hardlinked .ff uses 0!
        assert_eq!(r1001.reclaimable_physical_bytes, 6);
        assert_eq!(r1001.target_present_count, 2);

        assert_eq!(find("1002").status, MapStatus::NeedsFix);
        assert_eq!(find("1002").missing_count, 1);

        let r1003 = find("1003");
        assert_eq!(r1003.status, MapStatus::IncompleteStub);
        assert_eq!(r1003.outdated_count, 1);
        assert_eq!(r1003.files[0].status, FileStatus::Outdated);

        assert_eq!(find("1004").status, MapStatus::NoLocalization);

        // Disabling include_sound_banks skips the .sabl file in 1001
        let out_no_audio = scan_workshop_dir(
            &root,
            ScanOptions {
                prefix: TargetPrefix::Ea,
                include_sound_banks: false,
            },
        )
        .unwrap();
        let r1001_no_audio = out_no_audio.maps.iter().find(|m| m.id == "1001").unwrap();
        assert_eq!(r1001_no_audio.files.len(), 1);
        assert!(!r1001_no_audio.has_audio_bank_files);

        let _ = fs::remove_dir_all(&root);
    }
}
