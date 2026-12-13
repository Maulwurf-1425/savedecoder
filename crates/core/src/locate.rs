//! Spielstände finden – ohne Datenbank, nur über generische Regeln:
//! Steam Cloud, typische Benutzerordner (Name passt zum Spiel/Projekt/Unity-Produkt)
//! und `*save*`-Ordner im Installationsverzeichnis.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;
use walkdir::WalkDir;

use crate::engine::EngineInfo;
use crate::steam::{self, Game};

#[derive(Debug, Clone, Serialize)]
pub struct DataDir {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FoundFile {
    pub path: PathBuf,
    pub size: u64,
    #[serde(skip)]
    pub modified: Option<SystemTime>,
    pub save_like: bool,
    pub source: &'static str,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Located {
    pub data_dirs: Vec<DataDir>,
    pub files: Vec<FoundFile>,
    pub playerprefs_values: Option<usize>,
}

const MAX_FILES_PER_GAME: usize = 3000;
const MAX_FILE_SIZE: u64 = 1 << 30;

/// Große Ordner, die nie Spielstände enthalten – spart Zeit beim Indizieren.
const SKIP_INDEX: &[&str] = &[
    "microsoft", "packages", "temp", "google", "mozilla", "nvidia", "nvidiacorporation", "amd", "intel",
    "programs", "connecteddevicesplatform", "d3dscache", "crashdumps", "steam", "discord", "spotify",
    "jetbrains", "npmcache", "pip", "code", "comms", "publishers", "virtualstore", "squirreltemp",
];

/// Zu allgemeine Namen, die sonst falsche Treffer erzeugen.
const GENERIC_NAMES: &[&str] = &[
    "game", "games", "unity", "unrealengine", "engine", "saved", "data", "steam", "common", "win64",
    "binaries", "content", "app", "client", "launcher", "defaultcompany", "windows", "bin",
];

const EDITION_SUFFIXES: &[&str] = &["demo", "playtest", "beta", "prologue"];

/// Verglichen wird mit dem normalisierten Ordnernamen (`shader_cache` → `shadercache`).
const SKIP_DIRS: &[&str] = &[
    "logs", "log", "crashes", "crashreports", "crashdumps", "shadercache", "shadercaches", "cache", "caches",
    "gpucache", "codecache", "webcache", "htmlcache", "temp", "tmp", "config", "screenshots", "mods", "mod",
    "workshop", "music", "videos", "shaders", "pipelinecaches", "dxcache", "glcache",
    // Engine-Telemetrie (z. B. Unity Analytics) – keine Spielstände.
    "analytics", "insights", "shadervariantanalytics",
];

/// Von Steam/Engines selbst angelegte Verwaltungsdateien.
const SKIP_FILES: &[&str] = &["steam_autocloud.vdf", "desktop.ini", "thumbs.db"];

const SKIP_EXT: &[&str] = &[
    "log", "dmp", "mdmp", "tmp", "lock", "png", "jpg", "jpeg", "bmp", "gif", "tga", "dds", "webp", "mp4",
    "avi", "webm", "wav", "ogg", "mp3", "dll", "exe", "pdb", "ushaderprecache", "upipelinecache", "pak",
    "ttf", "otf", "cache",
];

/// Wortteile in Pfaden, die auf Spielstände hindeuten.
const SAVE_WORDS: &[&str] = &["save", "profile", "progress", "slot"];

/// Generische bzw. engine-typische Spielstand-Endungen.
const SAVE_EXT: &[&str] = &[
    "sav", "save", "savegame", "savedata", "es3", "rvdata2", "rvdata", "rxdata", "rpgsave", "rmmzsave",
];

struct IndexEntry {
    norm: String,
    parent_norm: Option<String>,
    path: PathBuf,
    root: &'static str,
}

/// Einmal aufgebauter Index der Ordner (Tiefe 1 und 2) in den typischen Benutzerverzeichnissen.
pub struct DirIndex {
    entries: Vec<IndexEntry>,
}

impl DirIndex {
    pub fn build() -> Self {
        let mut roots: Vec<(PathBuf, &'static str)> = Vec::new();
        if let Some(d) = dirs::document_dir() {
            roots.push((d.join("My Games"), "Dokumente/My Games"));
            roots.push((d, "Dokumente"));
        }
        if let Some(h) = dirs::home_dir() {
            roots.push((h.join("Saved Games"), "Gespeicherte Spiele"));
            roots.push((h.join("AppData").join("LocalLow"), "AppData/LocalLow"));
        }
        if let Some(d) = dirs::data_dir() {
            roots.push((d.join("Godot").join("app_userdata"), "Godot app_userdata"));
            roots.push((d, "AppData/Roaming"));
        }
        if let Some(d) = dirs::data_local_dir() {
            roots.push((d, "AppData/Local"));
        }

        let mut entries = Vec::new();
        for (root, label) in roots {
            for d1 in subdirs(&root) {
                let n1 = norm(&file_name(&d1));
                if SKIP_INDEX.contains(&n1.as_str()) {
                    continue;
                }
                for d2 in subdirs(&d1) {
                    entries.push(IndexEntry { norm: norm(&file_name(&d2)), parent_norm: Some(n1.clone()), path: d2, root: label });
                }
                entries.push(IndexEntry { norm: n1, parent_norm: None, path: d1, root: label });
            }
        }
        DirIndex { entries }
    }
}

pub fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn subdirs(p: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(p)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default()
}

fn candidates(game: &Game, engine: &EngineInfo) -> Vec<String> {
    let mut c = vec![norm(&game.name), norm(&game.installdir)];
    c.extend(engine.unreal_project.as_deref().map(norm));
    c.extend(engine.unity_product.as_deref().map(norm));
    // „Zotenhold Demo“ speichert unter „ZotenholdGodot“ – Varianten ohne Zusatz ergänzen.
    let stripped: Vec<String> = c
        .iter()
        .filter_map(|n| EDITION_SUFFIXES.iter().find_map(|s| n.strip_suffix(s)).map(String::from))
        .collect();
    c.extend(stripped);
    c.retain(|s| s.chars().count() >= 4 && !GENERIC_NAMES.contains(&s.as_str()));
    c.sort();
    c.dedup();
    c
}

fn name_matches(dir: &str, cand: &str) -> bool {
    let (dl, cl) = (dir.chars().count(), cand.chars().count());
    dir == cand || (cl >= 6 && dir.contains(cand)) || (dl >= 8 && cand.contains(dir) && dl * 10 >= cl * 6)
}

pub fn locate(game: &Game, engine: &EngineInfo, steam_root: &Path, index: &DirIndex) -> Located {
    let mut dirs: Vec<(DataDir, &'static str, bool)> = Vec::new();

    for p in steam::cloud_dirs(steam_root, game.appid) {
        dirs.push((DataDir { path: p, reason: "Steam Cloud (userdata/…/remote)".into() }, "Steam Cloud", true));
    }

    let cands = candidates(game, engine);
    let unity_pair = match (&engine.unity_company, &engine.unity_product) {
        (Some(c), Some(p)) => Some((norm(c), norm(p))),
        _ => None,
    };
    for entry in &index.entries {
        let unity_hit = matches!((&unity_pair, &entry.parent_norm), (Some((c, p)), Some(pn)) if pn == c && &entry.norm == p);
        let reason = if unity_hit {
            Some(format!("{}: Unity-Firma/Produkt", entry.root))
        } else {
            cands
                .iter()
                .find(|c| name_matches(&entry.norm, c))
                .map(|c| format!("{}: Ordnername passt zu „{}“", entry.root, c))
        };
        if let Some(reason) = reason {
            dirs.push((DataDir { path: entry.path.clone(), reason }, "Benutzerordner", false));
        }
    }

    for e in WalkDir::new(&game.install_path)
        .max_depth(4)
        .into_iter()
        .filter_entry(|e| !is_skipped_dir(e))
        .filter_map(|e| e.ok())
    {
        if e.depth() > 0 && e.file_type().is_dir() && e.file_name().to_string_lossy().to_lowercase().contains("save") {
            dirs.push((
                DataDir { path: e.path().to_path_buf(), reason: "Spielordner: Unterordner mit „save“ im Namen".into() },
                "Spielordner",
                true,
            ));
        }
    }

    // Doppelte und verschachtelte Ordner entfernen (Eltern stehen nach dem Sortieren vor Kindern).
    dirs.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    let mut kept: Vec<(DataDir, &'static str, bool)> = Vec::new();
    for d in dirs {
        if !kept.iter().any(|k| d.0.path.starts_with(&k.0.path)) {
            kept.push(d);
        }
    }

    let mut files = Vec::new();
    for (dir, source, force) in &kept {
        collect_files(&dir.path, *force, source, &mut files);
    }

    let playerprefs_values = match (&engine.unity_company, &engine.unity_product) {
        (Some(c), Some(p)) => unity_playerprefs(c, p),
        _ => None,
    };

    Located { data_dirs: kept.into_iter().map(|d| d.0).collect(), files, playerprefs_values }
}

fn is_skipped_dir(e: &walkdir::DirEntry) -> bool {
    e.depth() > 0
        && e.file_type().is_dir()
        && SKIP_DIRS.contains(&norm(&e.file_name().to_string_lossy()).as_str())
}

fn collect_files(dir: &Path, force_save_like: bool, source: &'static str, out: &mut Vec<FoundFile>) {
    for e in WalkDir::new(dir).max_depth(8).into_iter().filter_entry(|e| !is_skipped_dir(e)).filter_map(|e| e.ok()) {
        if out.len() >= MAX_FILES_PER_GAME {
            break;
        }
        if !e.file_type().is_file() {
            continue;
        }
        let ext = e.path().extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
        let name = e.file_name().to_string_lossy().to_lowercase();
        if SKIP_EXT.contains(&ext.as_str()) || SKIP_FILES.contains(&name.as_str()) {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        let size = meta.len();
        if size == 0 || size > MAX_FILE_SIZE {
            continue;
        }
        let rel = e.path().strip_prefix(dir).unwrap_or(e.path());
        let save_like = force_save_like
            || SAVE_EXT.contains(&ext.as_str())
            || rel.components().any(|c| {
                let s = c.as_os_str().to_string_lossy().to_lowercase();
                s != "saved" && SAVE_WORDS.iter().any(|w| s.contains(w))
            });
        out.push(FoundFile { path: e.path().to_path_buf(), size, modified: meta.modified().ok(), save_like, source });
    }
}

/// Unity PlayerPrefs liegen unter Windows in `HKCU\Software\<Firma>\<Produkt>`.
#[cfg(windows)]
fn unity_playerprefs(company: &str, product: &str) -> Option<usize> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(format!(r"Software\{company}\{product}"))
        .ok()?;
    Some(key.enum_values().filter_map(|v| v.ok()).count())
}

#[cfg(not(windows))]
fn unity_playerprefs(_company: &str, _product: &str) -> Option<usize> {
    None
}
