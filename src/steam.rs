use std::fs;
use std::path::{Path, PathBuf};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};

pub const BO3_APP_ID: &str = "311210";
pub const BO3_DEFAULT_INSTALL_DIR_NAME: &str = "Call of Duty Black Ops III";
pub const DEFAULT_WORKSHOP_FALLBACK: &str =
    r"C:\Program Files (x86)\Steam\steamapps\workshop\content\311210";
pub const DEFAULT_PLAYERS_FALLBACK: &str =
    r"C:\Program Files (x86)\Steam\steamapps\common\Call of Duty Black Ops III\players";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectionSource {
    /// Located Steam via Registry and matched app 311210 in `libraryfolders.vdf`.
    RegistryLibraryVdf,
    /// Located Steam via Registry and found an existing `workshop\content\311210` directory.
    SteamLibraryExists,
    /// Fell back to the standard default Steam installation path.
    DefaultFallback,
}

impl DetectionSource {
    pub const fn short_badge(&self) -> &'static str {
        match self {
            Self::RegistryLibraryVdf => "Steam VDF",
            Self::SteamLibraryExists => "Steam Lib",
            Self::DefaultFallback => "Fallback",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DetectionResult {
    pub path: PathBuf,
    pub source: DetectionSource,
    pub steam_root: Option<PathBuf>,
    pub library_root: Option<PathBuf>,
}

/// Auto-detect the Black Ops III Steam Workshop folder (`steamapps\workshop\content\311210`).
pub fn detect_bo3_workshop_dir() -> DetectionResult {
    let steam_root = find_steam_install_dir();

    if let Some(ref root) = steam_root
        && let Some(result) = resolve_from_steam_root(root)
    {
        return result;
    }

    DetectionResult {
        path: PathBuf::from(DEFAULT_WORKSHOP_FALLBACK),
        source: DetectionSource::DefaultFallback,
        steam_root,
        library_root: None,
    }
}

/// Read Steam's install directory from the Windows Registry.
/// Prioritizes `HKCU\Software\Valve\Steam\SteamPath`, with standard fallbacks.
fn find_steam_install_dir() -> Option<PathBuf> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(steam_key) = hkcu.open_subkey_with_flags(r"Software\Valve\Steam", KEY_READ) {
        if let Ok(path) = steam_key.get_value::<String, _>("SteamPath") {
            let normalized = normalize_windows_path(&path);
            if !normalized.as_os_str().is_empty() {
                return Some(normalized);
            }
        }
        if let Ok(exe) = steam_key.get_value::<String, _>("SteamExe") {
            let exe_path = normalize_windows_path(&exe);
            if let Some(parent) = exe_path.parent()
                && !parent.as_os_str().is_empty()
            {
                return Some(parent.to_path_buf());
            }
        }
    }

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    for subkey in [r"SOFTWARE\WOW6432Node\Valve\Steam", r"SOFTWARE\Valve\Steam"] {
        if let Ok(steam_key) = hklm.open_subkey_with_flags(subkey, KEY_READ)
            && let Ok(path) = steam_key.get_value::<String, _>("InstallPath")
        {
            let normalized = normalize_windows_path(&path);
            if !normalized.as_os_str().is_empty() {
                return Some(normalized);
            }
        }
    }

    None
}

/// Given a Steam installation directory, parse `libraryfolders.vdf` to locate app `311210`
/// and resolve `steamapps\workshop\content\311210`.
pub fn resolve_from_steam_root(steam_root: &Path) -> Option<DetectionResult> {
    let vdf_candidates = [
        steam_root.join("steamapps").join("libraryfolders.vdf"),
        steam_root.join("config").join("libraryfolders.vdf"),
    ];

    let mut all_libraries: Vec<PathBuf> = Vec::new();

    for vdf_path in &vdf_candidates {
        if let Ok(content) = fs::read_to_string(vdf_path) {
            let entries = parse_library_folders_vdf(&content);
            // 1. Exact match: library explicitly lists app 311210 in its "apps" block.
            for entry in &entries {
                if entry.apps.iter().any(|id| id == BO3_APP_ID) {
                    let workshop_dir = workshop_content_path(&entry.path);
                    return Some(DetectionResult {
                        path: workshop_dir,
                        source: DetectionSource::RegistryLibraryVdf,
                        steam_root: Some(steam_root.to_path_buf()),
                        library_root: Some(entry.path.clone()),
                    });
                }
            }

            for entry in entries {
                if !all_libraries.iter().any(|p| p == &entry.path) {
                    all_libraries.push(entry.path);
                }
            }
            break;
        }
    }

    if !all_libraries.iter().any(|p| p == steam_root) {
        all_libraries.push(steam_root.to_path_buf());
    }

    // 2. Fallback: look for an existing workshop\content\311210 directory or BO3 appmanifest.
    for lib in &all_libraries {
        let workshop_dir = workshop_content_path(lib);
        if workshop_dir.is_dir() {
            return Some(DetectionResult {
                path: workshop_dir,
                source: DetectionSource::SteamLibraryExists,
                steam_root: Some(steam_root.to_path_buf()),
                library_root: Some(lib.clone()),
            });
        }
    }

    for lib in &all_libraries {
        let manifest = lib
            .join("steamapps")
            .join(format!("appmanifest_{BO3_APP_ID}.acf"));
        if manifest.is_file() {
            return Some(DetectionResult {
                path: workshop_content_path(lib),
                source: DetectionSource::SteamLibraryExists,
                steam_root: Some(steam_root.to_path_buf()),
                library_root: Some(lib.clone()),
            });
        }
    }

    // 3. Default to the Steam root's workshop path if Steam root exists on disk.
    if steam_root.is_dir() {
        return Some(DetectionResult {
            path: workshop_content_path(steam_root),
            source: DetectionSource::DefaultFallback,
            steam_root: Some(steam_root.to_path_buf()),
            library_root: Some(steam_root.to_path_buf()),
        });
    }

    None
}

pub fn workshop_content_path(library_root: &Path) -> PathBuf {
    library_root
        .join("steamapps")
        .join("workshop")
        .join("content")
        .join(BO3_APP_ID)
}

pub fn bo3_players_path(library_root: &Path) -> PathBuf {
    let steamapps = library_root.join("steamapps");
    bo3_players_from_steamapps(&steamapps)
}

fn bo3_players_from_steamapps(steamapps: &Path) -> PathBuf {
    let install_dir = read_appmanifest_installdir(steamapps)
        .unwrap_or_else(|| BO3_DEFAULT_INSTALL_DIR_NAME.to_string());
    steamapps.join("common").join(install_dir).join("players")
}

/// Resolve the Black Ops III `players\` folder (`steamapps\common\Call of Duty Black Ops III\players`)
/// using the active workshop path, detected Steam library root, and `libraryfolders.vdf`.
pub fn resolve_bo3_players_dir(
    workshop_dir: &Path,
    library_root: Option<&Path>,
    steam_root: Option<&Path>,
) -> (PathBuf, DetectionSource) {
    // 1. Check sibling `steamapps` derived directly from the active `...\steamapps\workshop\content\311210` path.
    let mut derived_candidate: Option<PathBuf> = None;
    if let Some(steamapps) = derive_steamapps_from_workshop(workshop_dir) {
        let candidate = bo3_players_from_steamapps(&steamapps);
        if candidate.is_dir() {
            return (candidate, DetectionSource::SteamLibraryExists);
        }
        derived_candidate = Some(candidate);
    }

    // 2. Check the VDF-detected Steam library root.
    let mut vdf_candidate: Option<PathBuf> = None;
    if let Some(lib) = library_root {
        let candidate = bo3_players_path(lib);
        if candidate.is_dir() {
            return (candidate, DetectionSource::RegistryLibraryVdf);
        }
        vdf_candidate = Some(candidate);
    }

    // 3. Scan every Steam library listed in `libraryfolders.vdf` (in case workshop and base game differ).
    if let Some(root) = steam_root {
        let vdf_candidates = [
            root.join("steamapps").join("libraryfolders.vdf"),
            root.join("config").join("libraryfolders.vdf"),
        ];
        for vdf_path in &vdf_candidates {
            if let Ok(content) = fs::read_to_string(vdf_path) {
                for entry in parse_library_folders_vdf(&content) {
                    let candidate = bo3_players_path(&entry.path);
                    if candidate.is_dir() {
                        return (candidate, DetectionSource::RegistryLibraryVdf);
                    }
                }
                break;
            }
        }
        let root_players = bo3_players_path(root);
        if root_players.is_dir() {
            return (root_players, DetectionSource::SteamLibraryExists);
        }
    }

    // 4. Return best predicted path (even if not yet present on disk) or standard default fallback.
    if let Some(c) = vdf_candidate.or(derived_candidate) {
        return (c, DetectionSource::DefaultFallback);
    }
    (
        PathBuf::from(DEFAULT_PLAYERS_FALLBACK),
        DetectionSource::DefaultFallback,
    )
}

/// If the user picks the BO3 game root folder (`Call of Duty Black Ops III`) or a Steam root folder
/// via Browse, automatically resolve its nested `players\` directory when present.
pub fn resolve_picked_players_dir(selected: &Path) -> PathBuf {
    if selected.join("bindings_0.cfg").is_file() || selected.join("bindings_1.cfg").is_file() {
        return selected.to_path_buf();
    }

    let candidates = [
        selected.join("players"),
        selected
            .join("common")
            .join(BO3_DEFAULT_INSTALL_DIR_NAME)
            .join("players"),
        selected
            .join("steamapps")
            .join("common")
            .join(BO3_DEFAULT_INSTALL_DIR_NAME)
            .join("players"),
    ];

    candidates
        .into_iter()
        .find(|p| p.is_dir())
        .unwrap_or_else(|| selected.to_path_buf())
}

fn derive_steamapps_from_workshop(workshop_dir: &Path) -> Option<PathBuf> {
    let content = workshop_dir.parent()?;
    let workshop = content.parent()?;
    let steamapps = workshop.parent()?;
    if steamapps
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
    {
        Some(steamapps.to_path_buf())
    } else {
        None
    }
}

fn read_appmanifest_installdir(steamapps: &Path) -> Option<String> {
    let manifest_path = steamapps.join(format!("appmanifest_{BO3_APP_ID}.acf"));
    let content = fs::read_to_string(manifest_path).ok()?;
    let tokens = tokenize_vdf(&content);
    let mut idx = 0;
    let root_entries = parse_vdf_pairs(&tokens, &mut idx);

    for (key, value) in root_entries {
        if key.eq_ignore_ascii_case("AppState")
            && let VdfValue::Block(fields) = value
        {
            for (fk, fv) in fields {
                if fk.eq_ignore_ascii_case("installdir")
                    && let VdfValue::Str(dir) = fv
                {
                    let trimmed = dir.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }
    None
}

/// If the user accidentally selected a parent folder (e.g., Steam root, `steamapps`, or `workshop`),
/// suggest the nested `311210` directory if it exists inside.
pub fn suggest_nested_workshop_dir(selected: &Path) -> Option<PathBuf> {
    let candidates = [
        selected
            .join("steamapps")
            .join("workshop")
            .join("content")
            .join(BO3_APP_ID),
        selected.join("workshop").join("content").join(BO3_APP_ID),
        selected.join("content").join(BO3_APP_ID),
        selected.join(BO3_APP_ID),
    ];

    candidates.into_iter().find(|p| p.is_dir())
}

fn normalize_windows_path(raw: &str) -> PathBuf {
    let cleaned = raw.trim().replace('/', r"\");
    PathBuf::from(cleaned)
}

// ---------------------------------------------------------------------------
// Valve KeyValues (VDF) parser for `libraryfolders.vdf`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFolder {
    pub path: PathBuf,
    pub apps: Vec<String>,
}

#[derive(Debug)]
enum VdfValue {
    Str(String),
    Block(Vec<(String, VdfValue)>),
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    LBrace,
    RBrace,
}

/// Parse Valve's `libraryfolders.vdf` (supports both modern block format with `"path"`/`"apps"`
/// and legacy flat format `"1" "D:\\SteamLibrary"`).
pub fn parse_library_folders_vdf(input: &str) -> Vec<LibraryFolder> {
    let tokens = tokenize_vdf(input);
    let mut idx = 0;
    let root_entries = parse_vdf_pairs(&tokens, &mut idx);

    let library_block = root_entries.into_iter().find_map(|(k, v)| {
        if k.eq_ignore_ascii_case("libraryfolders") {
            match v {
                VdfValue::Block(entries) => Some(entries),
                VdfValue::Str(_) => None,
            }
        } else {
            None
        }
    });

    let Some(entries) = library_block else {
        return Vec::new();
    };

    let mut folders = Vec::new();
    for (key, value) in entries {
        match value {
            VdfValue::Block(fields) => {
                let mut path_str: Option<String> = None;
                let mut apps: Vec<String> = Vec::new();

                for (field_key, field_val) in fields {
                    if field_key.eq_ignore_ascii_case("path") {
                        if let VdfValue::Str(s) = field_val {
                            path_str = Some(s);
                        }
                    } else if field_key.eq_ignore_ascii_case("apps")
                        && let VdfValue::Block(app_entries) = field_val
                    {
                        for (app_id, _) in app_entries {
                            apps.push(app_id);
                        }
                    }
                }

                if let Some(p) = path_str {
                    let normalized = normalize_windows_path(&p);
                    if !normalized.as_os_str().is_empty() {
                        folders.push(LibraryFolder {
                            path: normalized,
                            apps,
                        });
                    }
                }
            }
            // Legacy Steam format: `"1"  "D:\\SteamLibrary"`
            VdfValue::Str(p) => {
                if !key.is_empty() && key.chars().all(|c| c.is_ascii_digit()) {
                    let normalized = normalize_windows_path(&p);
                    if !normalized.as_os_str().is_empty() {
                        folders.push(LibraryFolder {
                            path: normalized,
                            apps: Vec::new(),
                        });
                    }
                }
            }
        }
    }

    folders
}

fn tokenize_vdf(input: &str) -> Vec<Token> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];

        if ch.is_whitespace() {
            i += 1;
            continue;
        }

        // Line comment `// ...`
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        if ch == '{' {
            tokens.push(Token::LBrace);
            i += 1;
            continue;
        }

        if ch == '}' {
            tokens.push(Token::RBrace);
            i += 1;
            continue;
        }

        if ch == '"' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    match chars[i] {
                        '\\' => s.push('\\'),
                        '"' => s.push('"'),
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        other => {
                            s.push('\\');
                            s.push(other);
                        }
                    }
                } else {
                    s.push(chars[i]);
                }
                i += 1;
            }
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            tokens.push(Token::Atom(s));
            continue;
        }

        // Unquoted token
        let mut s = String::new();
        while i < chars.len()
            && !chars[i].is_whitespace()
            && chars[i] != '{'
            && chars[i] != '}'
            && chars[i] != '"'
        {
            s.push(chars[i]);
            i += 1;
        }
        if !s.is_empty() {
            tokens.push(Token::Atom(s));
        }
    }

    tokens
}

fn parse_vdf_pairs(tokens: &[Token], idx: &mut usize) -> Vec<(String, VdfValue)> {
    let mut pairs = Vec::new();

    while *idx < tokens.len() {
        match &tokens[*idx] {
            Token::RBrace => {
                *idx += 1;
                break;
            }
            Token::Atom(key) => {
                let key = key.clone();
                *idx += 1;
                if *idx >= tokens.len() {
                    break;
                }
                match &tokens[*idx] {
                    Token::LBrace => {
                        *idx += 1;
                        let nested = parse_vdf_pairs(tokens, idx);
                        pairs.push((key, VdfValue::Block(nested)));
                    }
                    Token::Atom(val) => {
                        let val = val.clone();
                        *idx += 1;
                        pairs.push((key, VdfValue::Str(val)));
                    }
                    Token::RBrace => {
                        *idx += 1;
                        break;
                    }
                }
            }
            Token::LBrace => {
                // Unexpected opening brace; consume nested block safely to avoid infinite loop.
                *idx += 1;
                let _ = parse_vdf_pairs(tokens, idx);
            }
        }
    }

    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modern_libraryfolders_vdf() {
        let sample = r#"
// Steam library folders
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"apps"
		{
			"228980"		"123456"
		}
	}
	"1"
	{
		"path"		"D:\\Games\\SteamLibrary"
		"label"		"SSD"
		"apps"
		{
			"730"		"40000000000"
			"311210"		"150000000000"
		}
	}
}
"#;
        let libs = parse_library_folders_vdf(sample);
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[0].path, PathBuf::from(r"C:\Program Files (x86)\Steam"));
        assert_eq!(libs[0].apps, vec!["228980"]);
        assert_eq!(libs[1].path, PathBuf::from(r"D:\Games\SteamLibrary"));
        assert!(libs[1].apps.contains(&"311210".to_string()));
    }

    #[test]
    fn parses_legacy_libraryfolders_vdf() {
        let sample = r#"
"LibraryFolders"
{
	"TimeNextStatsReport"		"1600000000"
	"ContentStatsID"		"-12345"
	"1"		"E:\\SteamLibrary"
}
"#;
        let libs = parse_library_folders_vdf(sample);
        assert_eq!(libs.len(), 1);
        assert_eq!(libs[0].path, PathBuf::from(r"E:\SteamLibrary"));
        assert!(libs[0].apps.is_empty());
    }

    #[test]
    fn handles_malformed_vdf_without_panicking() {
        let malformed = r#""libraryfolders" { "0" { "path" "C:\\Steam" "apps" { "311210""#;
        let libs = parse_library_folders_vdf(malformed);
        assert_eq!(libs.len(), 1);
        assert_eq!(libs[0].path, PathBuf::from(r"C:\Steam"));
    }

    #[test]
    fn resolves_bo3_from_temp_steam_root() {
        let base = std::env::temp_dir().join(format!("bo3_vdf_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let steam_root = base.join("Steam");
        let steamapps = steam_root.join("steamapps");
        let second_lib = base.join("GamesDrive").join("SteamLibrary");
        fs::create_dir_all(&steamapps).unwrap();
        fs::create_dir_all(&second_lib).unwrap();

        let escaped = second_lib.to_string_lossy().replace('\\', r"\\");
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{escaped}\"\n\t\t\"apps\"\n\t\t{{\n\t\t\t\"311210\"\t\t\"999\"\n\t\t}}\n\t}}\n}}\n"
        );
        fs::write(steamapps.join("libraryfolders.vdf"), vdf).unwrap();

        let res = resolve_from_steam_root(&steam_root).unwrap();
        assert_eq!(res.source, DetectionSource::RegistryLibraryVdf);
        assert_eq!(
            res.path,
            second_lib
                .join("steamapps")
                .join("workshop")
                .join("content")
                .join("311210")
        );
        assert_eq!(res.library_root.as_deref(), Some(second_lib.as_path()));

        // Create BO3 players folder in the second library and verify players resolution!
        let expected_players = second_lib
            .join("steamapps")
            .join("common")
            .join(BO3_DEFAULT_INSTALL_DIR_NAME)
            .join("players");
        fs::create_dir_all(&expected_players).unwrap();

        let (players_dir, src) =
            resolve_bo3_players_dir(&res.path, res.library_root.as_deref(), Some(&steam_root));
        assert_eq!(players_dir, expected_players);
        assert_eq!(src, DetectionSource::SteamLibraryExists);

        // Selecting the BO3 root folder auto-resolves nested `players`
        let game_root = expected_players.parent().unwrap();
        assert_eq!(resolve_picked_players_dir(game_root), expected_players);

        let _ = fs::remove_dir_all(&base);
    }
}
