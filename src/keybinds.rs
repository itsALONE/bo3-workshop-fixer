use crate::fixer::describe_io_error;
use std::fs;
use std::path::{Path, PathBuf};

pub const BINDINGS_FILES: [&str; 2] = ["bindings_0.cfg", "bindings_1.cfg"];
pub const CMD_FAST_RESTART: &str = "fast_restart";
pub const CMD_MAP_RESTART: &str = "map_restart";

/// Curated list of safe, popular uppercase BO3 key names for quick selection.
pub const PRESET_KEYS: &[&str] = &[
    "L", "P", "K", "O", "I", "J", "H", "N", "M", "U", "Y", "F5", "F6", "F7", "F8", "F9", "F10",
    "F11", "F12", "HOME", "END", "PGUP", "PGDN", "INS", "DEL", "KP_PLUS", "KP_MINUS", "KP_STAR",
    "KP_SLASH", "KP_HOME", "KP_END", "KP_DEL",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartKeybindConfig {
    pub fast_restart_enabled: bool,
    pub fast_restart_key: String,
    pub map_restart_enabled: bool,
    pub map_restart_key: String,
}

impl Default for RestartKeybindConfig {
    fn default() -> Self {
        Self {
            fast_restart_enabled: true,
            fast_restart_key: "L".to_string(),
            map_restart_enabled: true,
            map_restart_key: "P".to_string(),
        }
    }
}

impl RestartKeybindConfig {
    /// Normalize keys to uppercase valid BO3 token characters (`A-Z`, `0-9`, `_`).
    pub fn sanitize(&mut self) {
        self.fast_restart_key = sanitize_key_input(&self.fast_restart_key);
        self.map_restart_key = sanitize_key_input(&self.map_restart_key);
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.fast_restart_enabled && !self.map_restart_enabled {
            return Err(
                "Enable at least one keybind (or click Remove / Unlock to clear binds)."
                    .to_string(),
            );
        }
        if self.fast_restart_enabled && !is_valid_bo3_key(&self.fast_restart_key) {
            return Err(
                "Fast Restart key must be an uppercase key name (e.g., L, F5, HOME).".to_string(),
            );
        }
        if self.map_restart_enabled && !is_valid_bo3_key(&self.map_restart_key) {
            return Err(
                "Map Restart key must be an uppercase key name (e.g., P, F6, END).".to_string(),
            );
        }
        if self.fast_restart_enabled
            && self.map_restart_enabled
            && self.fast_restart_key == self.map_restart_key
        {
            return Err(format!(
                "Fast Restart and Map Restart cannot both use '{}'. Pick two distinct keys.",
                self.fast_restart_key
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CfgFileStatus {
    pub file_name: String,
    pub path: PathBuf,
    pub exists: bool,
    pub read_only: bool,
    pub has_backup: bool,
    pub fast_restart_key: Option<String>,
    pub map_restart_key: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct KeybindsInspection {
    pub players_dir_exists: bool,
    pub files: [CfgFileStatus; 2],
}

impl KeybindsInspection {
    pub fn any_cfg_exists(&self) -> bool {
        self.files.iter().any(|f| f.exists)
    }

    pub fn active_fast_restart_key(&self) -> Option<&str> {
        self.files
            .iter()
            .find_map(|f| f.fast_restart_key.as_deref())
    }

    pub fn active_map_restart_key(&self) -> Option<&str> {
        self.files.iter().find_map(|f| f.map_restart_key.as_deref())
    }

    pub fn has_any_active_bind(&self) -> bool {
        self.active_fast_restart_key().is_some() || self.active_map_restart_key().is_some()
    }

    pub fn all_existing_read_only(&self) -> bool {
        let mut saw_existing = false;
        for f in &self.files {
            if f.exists {
                saw_existing = true;
                if !f.read_only {
                    return false;
                }
            }
        }
        saw_existing
    }

    pub fn any_read_only(&self) -> bool {
        self.files.iter().any(|f| f.exists && f.read_only)
    }

    pub fn any_backup_exists(&self) -> bool {
        self.files.iter().any(|f| f.has_backup)
    }
}

#[derive(Debug, Clone)]
pub struct KeybindsActionReport {
    #[cfg_attr(not(test), allow(dead_code))]
    pub updated_files: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    pub created_backups: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    pub removed_bind_lines: usize,
    pub summary: String,
}

/// Sanitize interactive text input to uppercase BO3 key tokens (`A-Z`, `0-9`, `_`, max 16 chars).
pub fn sanitize_key_input(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(16)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn is_valid_bo3_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 16
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Inspect `bindings_0.cfg` and `bindings_1.cfg` inside `players_dir` without modifying anything.
pub fn inspect_players_dir(players_dir: &Path) -> KeybindsInspection {
    let players_dir_exists = players_dir.is_dir();

    let inspect_one = |name: &str| -> CfgFileStatus {
        let path = players_dir.join(name);
        let backup_path = backup_path_for(&path);
        let has_backup = backup_path.is_file();

        let Ok(meta) = fs::metadata(&path) else {
            return CfgFileStatus {
                file_name: name.to_string(),
                path,
                exists: false,
                read_only: false,
                has_backup,
                fast_restart_key: None,
                map_restart_key: None,
            };
        };

        if !meta.is_file() {
            return CfgFileStatus {
                file_name: name.to_string(),
                path,
                exists: false,
                read_only: false,
                has_backup,
                fast_restart_key: None,
                map_restart_key: None,
            };
        }

        let read_only = meta.permissions().readonly();
        let (fast_key, map_key) = fs::read_to_string(&path)
            .map(|content| extract_restart_binds(&content))
            .unwrap_or((None, None));

        CfgFileStatus {
            file_name: name.to_string(),
            path,
            exists: true,
            read_only,
            has_backup,
            fast_restart_key: fast_key,
            map_restart_key: map_key,
        }
    };

    KeybindsInspection {
        players_dir_exists,
        files: [
            inspect_one(BINDINGS_FILES[0]),
            inspect_one(BINDINGS_FILES[1]),
        ],
    }
}

/// Apply custom restart binds to both `bindings_0.cfg` and `bindings_1.cfg` and set both Read-Only.
///
/// Safety steps per file:
/// 1. Temporarily clears Read-Only if currently set.
/// 2. Creates a one-time `.bak` backup if no backup exists yet.
/// 3. Removes existing `fast_restart`/`map_restart` lines (avoiding duplicates) and appends enabled binds.
/// 4. Writes atomically via a `.bo3fix.part` temp file + rename.
/// 5. Sets Read-Only so Black Ops III does not overwrite the custom binds on exit.
pub fn apply_and_lock(
    players_dir: &Path,
    config: &RestartKeybindConfig,
) -> Result<KeybindsActionReport, String> {
    config.validate()?;

    if !players_dir.is_dir() {
        return Err(format!(
            "BO3 players folder does not exist: {}",
            players_dir.display()
        ));
    }

    let path_0 = players_dir.join(BINDINGS_FILES[0]);
    let path_1 = players_dir.join(BINDINGS_FILES[1]);

    if !path_0.is_file() && !path_1.is_file() {
        return Err(format!(
            "Neither {} nor {} was found in {}. Launch Black Ops III once to generate config files, or browse to your players\\ folder.",
            BINDINGS_FILES[0],
            BINDINGS_FILES[1],
            players_dir.display()
        ));
    }

    // If one of the two config files is missing (e.g., bindings_1.cfg never created yet),
    // seed it from the existing sibling config so both slots stay consistent and valid.
    let template_content = if path_0.is_file() {
        fs::read_to_string(&path_0).map_err(|e| {
            format!(
                "Failed to read {}: {}",
                BINDINGS_FILES[0],
                describe_io_error(&e)
            )
        })?
    } else {
        fs::read_to_string(&path_1).map_err(|e| {
            format!(
                "Failed to read {}: {}",
                BINDINGS_FILES[1],
                describe_io_error(&e)
            )
        })?
    };

    let mut updated_files = 0usize;
    let mut created_backups = 0usize;
    let mut removed_bind_lines = 0usize;

    for (name, path) in [(BINDINGS_FILES[0], &path_0), (BINDINGS_FILES[1], &path_1)] {
        let existed = path.is_file();
        let was_read_only = if existed { is_read_only(path)? } else { false };

        if was_read_only {
            set_read_only(path, false).map_err(|e| {
                format!(
                    "Could not temporarily unlock {name}: {}",
                    describe_io_error(&e)
                )
            })?;
        }

        // One-time `.bak` backup if the file existed and no backup exists yet.
        if existed {
            let bak = backup_path_for(path);
            if !bak.exists() {
                fs::copy(path, &bak).map_err(|e| {
                    if was_read_only {
                        let _ = set_read_only(path, true);
                    }
                    format!(
                        "Failed to create backup '{}': {}",
                        bak.display(),
                        describe_io_error(&e)
                    )
                })?;
                created_backups += 1;
            }
        }

        let original_text = if existed {
            fs::read_to_string(path).map_err(|e| {
                if was_read_only {
                    let _ = set_read_only(path, true);
                }
                format!("Failed to read {name}: {}", describe_io_error(&e))
            })?
        } else {
            template_content.clone()
        };

        let (rewritten, removed) = rewrite_cfg_content(&original_text, Some(config));
        removed_bind_lines += removed;

        if let Err(err_msg) = write_file_atomic(path, &rewritten) {
            if existed && was_read_only {
                let _ = set_read_only(path, true);
            }
            return Err(format!("Failed to write {name}: {err_msg}"));
        }

        set_read_only(path, true).map_err(|e| {
            format!(
                "Updated {name}, but failed to set Read-Only attribute: {}",
                describe_io_error(&e)
            )
        })?;
        updated_files += 1;
    }

    let mut applied_parts = Vec::new();
    if config.fast_restart_enabled {
        applied_parts.push(format!("{}=fast_restart", config.fast_restart_key));
    }
    if config.map_restart_enabled {
        applied_parts.push(format!("{}=map_restart", config.map_restart_key));
    }
    let backup_note = if created_backups > 0 {
        format!(" ({created_backups} .bak backup created)")
    } else {
        String::new()
    };

    Ok(KeybindsActionReport {
        updated_files,
        created_backups,
        removed_bind_lines,
        summary: format!(
            "Applied [{}] to {} config file(s) and locked Read-Only{}.",
            applied_parts.join(", "),
            updated_files,
            backup_note
        ),
    })
}

/// Remove custom `fast_restart` / `map_restart` binds and clear Read-Only on `bindings_0.cfg` & `bindings_1.cfg`.
pub fn remove_and_unlock(players_dir: &Path) -> Result<KeybindsActionReport, String> {
    if !players_dir.is_dir() {
        return Err(format!(
            "BO3 players folder does not exist: {}",
            players_dir.display()
        ));
    }

    let path_0 = players_dir.join(BINDINGS_FILES[0]);
    let path_1 = players_dir.join(BINDINGS_FILES[1]);

    if !path_0.is_file() && !path_1.is_file() {
        return Err(format!(
            "Neither {} nor {} was found in {}.",
            BINDINGS_FILES[0],
            BINDINGS_FILES[1],
            players_dir.display()
        ));
    }

    let mut updated_files = 0usize;
    let mut removed_bind_lines = 0usize;

    for (name, path) in [(BINDINGS_FILES[0], &path_0), (BINDINGS_FILES[1], &path_1)] {
        if !path.is_file() {
            continue;
        }

        let was_read_only = is_read_only(path)?;
        if was_read_only {
            set_read_only(path, false)
                .map_err(|e| format!("Failed to unlock {name}: {}", describe_io_error(&e)))?;
        }

        let original_text = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read {name}: {}", describe_io_error(&e)))?;

        let (rewritten, removed) = rewrite_cfg_content(&original_text, None);
        removed_bind_lines += removed;

        if removed > 0 {
            write_file_atomic(path, &rewritten)
                .map_err(|err_msg| format!("Failed to write {name}: {err_msg}"))?;
        }
        // Guarantee Read-Only remains cleared after atomic rename.
        set_read_only(path, false).map_err(|e| {
            format!(
                "Failed to clear Read-Only on {name}: {}",
                describe_io_error(&e)
            )
        })?;
        updated_files += 1;
    }

    Ok(KeybindsActionReport {
        updated_files,
        created_backups: 0,
        removed_bind_lines,
        summary: format!(
            "Removed {removed_bind_lines} custom restart bind(s) and unlocked {updated_files} config file(s) (now Writable)."
        ),
    })
}

/// Extract active `(fast_restart_key, map_restart_key)` from a BO3 `bindings_*.cfg` text.
/// If multiple lines exist for the same command, the last line wins (matching BO3 execution order).
pub fn extract_restart_binds(content: &str) -> (Option<String>, Option<String>) {
    let mut fast_key = None;
    let mut map_key = None;

    for line in content.lines() {
        if let Some((key, cmd)) = parse_bind_line(line) {
            if cmd == CMD_FAST_RESTART {
                fast_key = Some(key);
            } else if cmd == CMD_MAP_RESTART {
                map_key = Some(key);
            }
        }
    }

    (fast_key, map_key)
}

/// Parse a `bind <KEY> "<CMD>"` (or unquoted `bind <KEY> <CMD>`) line.
/// Returns `(UPPERCASE_KEY, lowercase_command)`.
pub fn parse_bind_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") {
        return None;
    }

    let mut chars = trimmed.chars().peekable();
    let keyword = read_cfg_token(&mut chars)?;
    if !keyword.eq_ignore_ascii_case("bind") {
        return None;
    }

    let key = read_cfg_token(&mut chars)?;
    let cmd = read_cfg_token(&mut chars)?;
    if key.is_empty() || cmd.is_empty() {
        return None;
    }

    Some((key.to_ascii_uppercase(), cmd.trim().to_ascii_lowercase()))
}

fn read_cfg_token(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    while chars.peek().is_some_and(|c| c.is_whitespace()) {
        chars.next();
    }
    let first = *chars.peek()?;
    if first == '"' {
        chars.next();
        let mut out = String::new();
        for ch in chars.by_ref() {
            if ch == '"' {
                break;
            }
            out.push(ch);
        }
        Some(out)
    } else {
        let mut out = String::new();
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                break;
            }
            out.push(ch);
            chars.next();
        }
        Some(out)
    }
}

/// Rewrite a BO3 config file's contents:
/// - Strips all existing `fast_restart` and `map_restart` bind lines (no duplicates).
/// - Preserves every other line and the file's original newline convention (`\r\n` vs `\n`).
/// - Appends any enabled restart binds from `apply_config`.
pub fn rewrite_cfg_content(
    original: &str,
    apply_config: Option<&RestartKeybindConfig>,
) -> (String, usize) {
    let newline = if original.contains("\r\n") || original.is_empty() {
        "\r\n"
    } else {
        "\n"
    };

    let mut kept_lines: Vec<&str> = Vec::new();
    let mut removed = 0usize;

    for raw_line in original.lines() {
        let is_managed_restart_bind = parse_bind_line(raw_line)
            .is_some_and(|(_, cmd)| cmd == CMD_FAST_RESTART || cmd == CMD_MAP_RESTART);
        if is_managed_restart_bind {
            removed += 1;
        } else {
            kept_lines.push(raw_line);
        }
    }

    // Trim trailing blank lines cleanly before appending new bind lines.
    while kept_lines.last().is_some_and(|l| l.trim().is_empty()) {
        kept_lines.pop();
    }

    let mut out = kept_lines.join(newline);
    if !out.is_empty() {
        out.push_str(newline);
    }

    if let Some(cfg) = apply_config {
        if cfg.fast_restart_enabled {
            out.push_str(&format!(
                "bind {} \"{}\"{newline}",
                cfg.fast_restart_key, CMD_FAST_RESTART
            ));
        }
        if cfg.map_restart_enabled {
            out.push_str(&format!(
                "bind {} \"{}\"{newline}",
                cfg.map_restart_key, CMD_MAP_RESTART
            ));
        }
    }

    (out, removed)
}

fn backup_path_for(cfg_path: &Path) -> PathBuf {
    let mut os = cfg_path.as_os_str().to_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

fn is_read_only(path: &Path) -> Result<bool, String> {
    let meta = fs::metadata(path).map_err(|e| {
        format!(
            "Could not inspect '{}': {}",
            path.display(),
            describe_io_error(&e)
        )
    })?;
    Ok(meta.permissions().readonly())
}

fn set_read_only(path: &Path, readonly: bool) -> std::io::Result<()> {
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(path, perms)
}

fn write_file_atomic(target_path: &Path, content: &str) -> Result<(), String> {
    let mut part_os = target_path.as_os_str().to_os_string();
    part_os.push(".bo3fix.part");
    let part_path = PathBuf::from(part_os);

    fs::write(&part_path, content.as_bytes()).map_err(|e| describe_io_error(&e))?;

    if let Err(e) = fs::rename(&part_path, target_path) {
        let _ = fs::remove_file(&part_path);
        return Err(describe_io_error(&e));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_various_bind_line_formats() {
        assert_eq!(
            parse_bind_line(r#"bind L "fast_restart""#),
            Some(("L".into(), "fast_restart".into()))
        );
        assert_eq!(
            parse_bind_line(r#"  BIND   f6   "MAP_RESTART"  "#),
            Some(("F6".into(), "map_restart".into()))
        );
        assert_eq!(
            parse_bind_line(r#"bind "P" map_restart"#),
            Some(("P".into(), "map_restart".into()))
        );
        assert_eq!(parse_bind_line("// bind L \"fast_restart\""), None);
        assert_eq!(parse_bind_line("unbindall"), None);
    }

    #[test]
    fn rewrites_without_duplicates_and_preserves_other_binds() {
        let sample = "// generated by Call of Duty\r\nunbindall\r\nbind W \"+forward\"\r\nbind L \"fast_restart\"\r\nbind K \"fast_restart\"\r\nbind P \"map_restart\"\r\n";
        let cfg = RestartKeybindConfig {
            fast_restart_enabled: true,
            fast_restart_key: "F7".into(),
            map_restart_enabled: false,
            map_restart_key: "P".into(),
        };

        let (rewritten, removed) = rewrite_cfg_content(sample, Some(&cfg));
        assert_eq!(removed, 3);
        assert!(rewritten.contains("bind W \"+forward\"\r\n"));
        assert!(rewritten.contains("bind F7 \"fast_restart\"\r\n"));
        assert!(!rewritten.contains("map_restart"));
        assert_eq!(rewritten.matches("fast_restart").count(), 1);
    }

    #[test]
    fn apply_lock_backup_once_and_remove_unlock_end_to_end() {
        let dir = std::env::temp_dir().join(format!("bo3_keybinds_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let original_0 = "// bo3 cfg 0\r\nunbindall\r\nbind W \"+forward\"\r\n";
        let original_1 = "// bo3 cfg 1\r\nunbindall\r\nbind SPACE \"+gostand\"\r\n";
        let p0 = dir.join("bindings_0.cfg");
        let p1 = dir.join("bindings_1.cfg");
        fs::write(&p0, original_0).unwrap();
        fs::write(&p1, original_1).unwrap();

        // Pre-lock bindings_0.cfg to test handling of pre-existing Read-Only files!
        set_read_only(&p0, true).unwrap();

        let cfg = RestartKeybindConfig::default(); // L = fast_restart, P = map_restart
        let report = apply_and_lock(&dir, &cfg).unwrap();
        assert_eq!(report.updated_files, 2);
        assert_eq!(report.created_backups, 2);

        // Verify backups exist and match original content verbatim
        assert_eq!(
            fs::read_to_string(dir.join("bindings_0.cfg.bak")).unwrap(),
            original_0
        );
        assert_eq!(
            fs::read_to_string(dir.join("bindings_1.cfg.bak")).unwrap(),
            original_1
        );

        // Verify inspection reports active binds + Read-Only on both files
        let insp = inspect_players_dir(&dir);
        assert!(insp.players_dir_exists);
        assert!(insp.all_existing_read_only());
        assert!(insp.any_backup_exists());
        assert_eq!(insp.active_fast_restart_key(), Some("L"));
        assert_eq!(insp.active_map_restart_key(), Some("P"));

        // Re-applying with new keys must NOT overwrite `.bak` backups and must NOT create duplicates
        let cfg2 = RestartKeybindConfig {
            fast_restart_enabled: true,
            fast_restart_key: "F8".into(),
            map_restart_enabled: true,
            map_restart_key: "F9".into(),
        };
        let report2 = apply_and_lock(&dir, &cfg2).unwrap();
        assert_eq!(report2.created_backups, 0);
        assert_eq!(report2.removed_bind_lines, 4); // 2 old binds in each of the 2 files

        assert_eq!(
            fs::read_to_string(dir.join("bindings_0.cfg.bak")).unwrap(),
            original_0
        );
        let text0 = fs::read_to_string(&p0).unwrap();
        assert_eq!(text0.matches("fast_restart").count(), 1);
        assert_eq!(text0.matches("map_restart").count(), 1);
        assert!(text0.contains("bind F8 \"fast_restart\""));
        assert!(text0.contains("bind F9 \"map_restart\""));

        // Remove / Unlock must strip restart binds, preserve original binds, and clear Read-Only!
        let unlock_rep = remove_and_unlock(&dir).unwrap();
        assert_eq!(unlock_rep.updated_files, 2);
        assert_eq!(unlock_rep.removed_bind_lines, 4);

        let after = inspect_players_dir(&dir);
        assert!(!after.has_any_active_bind());
        assert!(!after.any_read_only());
        assert!(
            fs::read_to_string(&p0)
                .unwrap()
                .contains("bind W \"+forward\"")
        );
        assert!(
            fs::read_to_string(&p1)
                .unwrap()
                .contains("bind SPACE \"+gostand\"")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_duplicate_and_empty_keys() {
        let mut dup = RestartKeybindConfig {
            fast_restart_enabled: true,
            fast_restart_key: "l".into(),
            map_restart_enabled: true,
            map_restart_key: "L".into(),
        };
        dup.sanitize();
        assert_eq!(dup.fast_restart_key, "L");
        assert!(dup.validate().is_err());

        let none_enabled = RestartKeybindConfig {
            fast_restart_enabled: false,
            fast_restart_key: "L".into(),
            map_restart_enabled: false,
            map_restart_key: "P".into(),
        };
        assert!(none_enabled.validate().is_err());
    }
}
