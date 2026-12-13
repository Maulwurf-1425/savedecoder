//! Steam-Installation, Bibliotheksordner und installierte Spiele finden.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::vdf;

#[derive(Debug, Clone, Serialize)]
pub struct Game {
    pub appid: u32,
    pub name: String,
    pub installdir: String,
    pub install_path: PathBuf,
}

/// Steamworks-Redistributables, Proton & Co. sind keine Spiele.
const NON_GAMES: &[&str] = &[
    "steamworks common redistributables",
    "proton",
    "steam linux runtime",
    "steamvr",
    "steam audio",
];

pub fn find_steam_root() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        use winreg::RegKey;

        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Valve\Steam") {
            if let Ok(p) = key.get_value::<String, _>("SteamPath") {
                let p = PathBuf::from(p.replace('/', "\\"));
                if p.exists() {
                    return Some(p);
                }
            }
        }
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        for sub in [r"SOFTWARE\WOW6432Node\Valve\Steam", r"SOFTWARE\Valve\Steam"] {
            if let Ok(key) = hklm.open_subkey(sub) {
                if let Ok(p) = key.get_value::<String, _>("InstallPath") {
                    let p = PathBuf::from(p);
                    if p.exists() {
                        return Some(p);
                    }
                }
            }
        }
    }

    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files (x86)\Steam"),
        PathBuf::from(r"C:\Program Files\Steam"),
    ];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".steam/steam"));
        candidates.push(home.join(".local/share/Steam"));
    }
    candidates.into_iter().find(|p| p.exists())
}

pub fn library_folders(root: &Path) -> Vec<PathBuf> {
    let mut libs = vec![root.to_path_buf()];
    let vdf_path = root.join("steamapps").join("libraryfolders.vdf");
    if let Some(v) = std::fs::read_to_string(vdf_path).ok().and_then(|t| vdf::parse(&t)) {
        if let Some(folders) = v.get("libraryfolders") {
            for (_, entry) in folders.entries() {
                if let Some(p) = entry.get("path").and_then(|x| x.as_str()) {
                    libs.push(PathBuf::from(p));
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    libs.retain(|p| seen.insert(p.to_string_lossy().to_lowercase()) && p.join("steamapps").is_dir());
    libs
}

pub fn installed_games(libraries: &[PathBuf]) -> Vec<Game> {
    let mut games: Vec<Game> = Vec::new();
    for lib in libraries {
        let apps = lib.join("steamapps");
        let Ok(rd) = std::fs::read_dir(&apps) else { continue };
        for entry in rd.filter_map(|e| e.ok()) {
            let file_name = entry.file_name().to_string_lossy().to_lowercase();
            if !(file_name.starts_with("appmanifest_") && file_name.ends_with(".acf")) {
                continue;
            }
            let Some(v) = std::fs::read_to_string(entry.path()).ok().and_then(|t| vdf::parse(&t)) else {
                continue;
            };
            let Some(state) = v.get("AppState") else { continue };
            let field = |k: &str| state.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let Ok(appid) = field("appid").parse::<u32>() else { continue };
            let name = field("name");
            let installdir = field("installdir");
            if appid == 228980 || installdir.is_empty() {
                continue;
            }
            let lower = name.to_lowercase();
            if NON_GAMES.iter().any(|n| lower.starts_with(n)) {
                continue;
            }
            let install_path = apps.join("common").join(&installdir);
            if !install_path.is_dir() || games.iter().any(|g| g.appid == appid) {
                continue;
            }
            games.push(Game { appid, name, installdir, install_path });
        }
    }
    games.sort_by_key(|g| g.name.to_lowercase());
    games
}

/// Steam-Cloud-Spielstände: `<steam>/userdata/<konto>/<appid>/remote`.
pub fn cloud_dirs(root: &Path, appid: u32) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root.join("userdata")) else { return Vec::new() };
    rd.filter_map(|e| e.ok())
        .map(|e| e.path().join(appid.to_string()).join("remote"))
        .filter(|p| p.is_dir())
        .collect()
}
