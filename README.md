# BO3 Workshop Fixer

A lightweight, standalone Windows desktop utility written in pure **Rust** (`eframe` + `egui`) that automatically fixes **Call of Duty: Black Ops III** Steam Workshop custom Zombies maps and mods for Middle East (**`ea_`** / **`aa_`**) Steam versions.

---

## Why Does This Exist?

Middle East Steam releases of *Black Ops III* load localized fastfiles, texture packages, and sound banks prefixed with **`ea_`** (English-Arabic) or **`aa_`** (Arabic). Most Steam Workshop custom maps only ship **`en_*`** files (or empty 0-byte `ea_` stubs), causing custom maps to crash on launch with `Could not find zone 'ea_zm_...'` or play with muted dialogue and missing audio.

**BO3 Workshop Fixer** scans your entire Workshop library and links or copies every `en_*` localization file to `ea_*` or `aa_*` in one click—without ever modifying, renaming, or deleting the original map files.

---

## Download

Grab the latest standalone `bo3-workshop-fixer.exe` (~4.1 MB, single `.exe`, zero external runtime DLLs required) from the **[GitHub Releases](https://github.com/itsALONE/bo3-workshop-fixer/releases/latest)** page.

> **Windows SmartScreen Note:** Because `bo3-workshop-fixer.exe` is an unsigned open-source binary, Windows Defender SmartScreen may display a *"Windows protected your PC"* prompt on first launch. Click **More info** → **Run anyway** to start the app (or verify the SHA256 checksum on the release page / build from source below).

---

## Key Features

- **Instant 0-Byte NTFS Hardlink Mode (Default):** Fixes 100+ GB Workshop libraries in milliseconds using **0 bytes of extra SSD space** via native NTFS hardlinks (`std::fs::hard_link`), with automatic fallback to atomic streaming copies on non-NTFS drives (e.g., exFAT or network shares).
- **Full Fastfile & Audio Bank Coverage:** Detects and fixes `en_*` **`.ff`**, **`.xpak`**, and localized voiceover/sound bank files (**`.sabl`**, **`.sabs`**, toggleable) across both the map root and `snd\` subfolders.
- **Automatic Steam Workshop Detection:** Reads `HKCU\Software\Valve\Steam\SteamPath` and parses `steamapps\libraryfolders.vdf` across all drives to automatically resolve `steamapps\workshop\content\311210` (with a manual **Browse** picker if needed).
- **Smart 4-State & Update-Aware Scanner:**
  - **Ready (Green):** Target `ea_` / `aa_` files exist, match exact byte size, and are up-to-date (displays a `0B LINK` badge for NTFS hardlinks).
  - **Needs Fix (Yellow):** `en_` files exist, but `ea_` / `aa_` files are missing.
  - **Stub / Outdated (Orange):** Existing `ea_` / `aa_` files are 0-byte/partial stubs *or* older than an updated Steam Workshop `en_` file.
  - **No Loc Files (Gray):** Map uses base `zm_*` files only and requires no localization files.
- **One-Click Reclaim Disk Space:** Safely removes generated `ea_*` / `aa_*` files **only** after verifying their original `en_*` twin exists in the same folder—making it effortless to free tens of gigabytes of old full copies or switch to 0-byte Hardlink Mode.
- **Fast Restart Keybinds (`fast_restart` / `map_restart`):** Auto-detects BO3's `players\` folder and safely updates `bindings_0.cfg` & `bindings_1.cfg` with a one-time `.bak` backup, Read-Only locking, and one-click **Remove / Unlock**—zero memory injection.
- **Live BO3 Status, One-Click Steam Launch & Silent Update Check:** Automatically watches `BlackOps3.exe` every 3 seconds so running-game warnings update live without rescanning, includes a **Launch BO3** button (`steam://rungameid/311210`), and checks GitHub Releases once in the background via native WinHTTP (zero extra TLS/HTTP crates).
- **100% Non-Destructive & Atomic Safety:**
  - Never deletes, renames, or modifies original `en_*` files or base map files (`zm_*.ff`, `zm_*.xpak`).
  - Stages full copies into temporary `.bo3fix.part` files with atomic rename on completion and automatic cleanup on cancel/error.
  - Pre-checks free drive space (`GetDiskFreeSpaceExW`), warns if `BlackOps3.exe` is currently running, and reports locked files cleanly without crashing.
- **Zero External Runtime Dependencies:** Statically linked MSVC CRT, native Win32 font loading (`segoeui.ttf` / `tahoma.ttf`), sortable & click-to-expand map rows, right-click Steam Workshop / Explorer menu, and keyboard shortcuts (`Ctrl+F` search, `F5` rescan, `Esc` clear).

---

## Usage

1. Launch **`bo3-workshop-fixer.exe`**. Your BO3 Steam Workshop folder (`311210`) is detected and scanned automatically.
2. Select your target prefix in the top-right corner: **`ea_ EN/AR`** (default) or **`aa_ Arabic`**.
3. Keep **`Hardlink`** (0 B extra disk space) and **`Audio`** (`.sabl` / `.sabs`) enabled, or toggle them as needed.
4. Click **`Fix All`** to patch every map needing attention, or click **`Fix`** on individual maps.

---

## Build from Source

Requires the [Rust stable toolchain](https://rustup.rs/) on Windows (`x86_64-pc-windows-msvc`).

```powershell
# Run lints and unit/integration tests
cargo clippy --all-targets -- -D warnings
cargo test

# Build optimized standalone release executable
cargo build --release
```

The compiled binary will be located at `target\release\bo3-workshop-fixer.exe`.

---

## License

Released under the [MIT License](LICENSE).
