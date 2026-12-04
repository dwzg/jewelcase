//! User settings (per machine) and the folders the app works in.

use crate::naming::Naming;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Optical drive, e.g. "E:".
    pub drive: String,
    /// Root folder of the music library, e.g. `\\nas\share\music`.
    pub library: String,
    /// "burst", "secure" or "paranoid".
    pub rip_mode: String,
    pub eject: bool,
    /// Start ripping as soon as a disc is inserted.
    pub auto_rip: bool,
    pub fetch_lyrics: bool,
    /// Size of the embedded cover: "500", "1200" or "original".
    pub cover_size: String,
    /// Folder containing the CUETools executables; empty = auto-detect.
    pub cuetools_dir: String,
    /// How files are named and where they go below the library folder.
    pub naming: Naming,
    /// FLAC compression level: 0-8 are standard, 9-11 need a non-standard stream.
    pub flac_level: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            drive: crate::ripper::first_optical_drive().unwrap_or_else(|| "D:".into()),
            library: String::new(),
            rip_mode: "secure".into(),
            eject: true,
            auto_rip: false,
            fetch_lyrics: true,
            cover_size: "1200".into(),
            cuetools_dir: String::new(),
            naming: Naming::default(),
            flac_level: 8,
        }
    }
}

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Setting the JEWELCASE_HOME environment variable keeps settings and working files in
/// that folder instead (a separate profile, e.g. for testing or a portable setup).
fn home_override() -> Option<PathBuf> {
    std::env::var_os("JEWELCASE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn settings_file() -> PathBuf {
    home_override()
        .unwrap_or_else(|| env_dir("APPDATA").join("jewelcase"))
        .join("settings.json")
}

/// Rips in progress, staged discs and rip logs live here.
pub fn work_dir() -> PathBuf {
    home_override().unwrap_or_else(|| env_dir("LOCALAPPDATA").join("jewelcase"))
}

impl Settings {
    pub fn load() -> Settings {
        fs::read_to_string(settings_file())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let file = settings_file();
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(file, text).map_err(|e| e.to_string())
    }

    pub fn drive_letter(&self) -> String {
        self.drive.trim().trim_end_matches('\\').to_uppercase()
    }
}
