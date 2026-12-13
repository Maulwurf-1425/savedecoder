//! Bibliothek durchgehen: pro Spiel Engine erkennen, Spielstände finden, analysieren, bewerten.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{anyhow, Result};
use serde::Serialize;

use crate::analyze::{self, Analysis, Verdict};
use crate::engine::{self, EngineInfo};
use crate::locate::{self, DataDir, DirIndex, FoundFile, Located};
use crate::steam::{self, Game};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GameStatus {
    Readable,
    Encrypted,
    UnknownBinary,
    NoSaves,
}

impl GameStatus {
    pub const ALL: [GameStatus; 4] = [GameStatus::Readable, GameStatus::Encrypted, GameStatus::UnknownBinary, GameStatus::NoSaves];

    pub fn label(self) -> &'static str {
        match self {
            GameStatus::Readable => "Lesbar",
            GameStatus::Encrypted => "Verschlüsselt",
            GameStatus::UnknownBinary => "Unbekanntes Binärformat",
            GameStatus::NoSaves => "Keine Spielstände gefunden",
        }
    }

    pub fn meaning(self) -> &'static str {
        match self {
            GameStatus::Readable => "Struktur mit Feldnamen erkennbar – anzeigen und später bearbeiten möglich",
            GameStatus::Encrypted => "Schlüsselsuche in den Spieldateien nötig (Phase 2)",
            GameStatus::UnknownBinary => "Werte ohne Namen – Heuristik und Diff-Modus (Phase 3)",
            GameStatus::NoSaves => "Speicherort nicht erkannt, nur Cloud/Server oder noch nie gespielt",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FileReport {
    pub path: PathBuf,
    pub size: u64,
    pub save_like: bool,
    pub source: &'static str,
    pub modified_unix: Option<u64>,
    pub analysis: Option<Analysis>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GameReport {
    pub appid: u32,
    pub name: String,
    pub install_path: PathBuf,
    pub engine: EngineInfo,
    pub data_dirs: Vec<DataDir>,
    pub playerprefs_values: Option<usize>,
    pub files_total: usize,
    pub files_save_like: usize,
    pub analyzed: Vec<FileReport>,
    pub status: GameStatus,
    pub main_chain: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LibraryReport {
    pub steam_root: PathBuf,
    pub libraries: Vec<PathBuf>,
    pub games: Vec<GameReport>,
}

pub struct Library {
    pub steam_root: PathBuf,
    pub libraries: Vec<PathBuf>,
    pub games: Vec<Game>,
    index: DirIndex,
}

impl Library {
    /// `filter` schränkt auf Spiele ein, deren Name den Text enthält oder deren AppID passt.
    pub fn open(filter: Option<&str>) -> Result<Self> {
        let steam_root = steam::find_steam_root().ok_or_else(|| anyhow!("Steam-Installation nicht gefunden"))?;
        let libraries = steam::library_folders(&steam_root);
        let mut games = steam::installed_games(&libraries);
        if let Some(f) = filter {
            let f = f.to_lowercase();
            games.retain(|g| g.name.to_lowercase().contains(&f) || g.appid.to_string() == f);
        }
        Ok(Library { steam_root, libraries, games, index: DirIndex::build() })
    }

    pub fn discover(&self, game: &Game) -> (EngineInfo, Located) {
        let engine = engine::detect(&game.install_path);
        let located = locate::locate(game, &engine, &self.steam_root, &self.index);
        (engine, located)
    }

    /// Gehört `path` zu einem Spiel mit Anti-Cheat? Dann liefert die Funktion dessen Namen –
    /// solche Spielstände werden grundsätzlich nicht bearbeitet.
    pub fn anti_cheat_owner(&self, path: &Path) -> Option<String> {
        self.games.iter().find_map(|g| {
            let (engine, located) = self.discover(g);
            let prefs = match (&engine.unity_company, &engine.unity_product) {
                (Some(c), Some(p)) => Some(crate::edit::playerprefs::path_for(c, p)),
                _ => None,
            };
            let hit = !engine.anti_cheat.is_empty()
                && (path_within(path, &g.install_path)
                    || located.data_dirs.iter().any(|d| path_within(path, &d.path))
                    || prefs.is_some_and(|p| p.eq_ignore_ascii_case(&path.to_string_lossy())));
            hit.then(|| format!("{} ({})", g.name, engine.anti_cheat.join(", ")))
        })
    }

    pub fn analyze_game(&self, game: &Game, max_files: usize) -> GameReport {
        let (engine, located) = self.discover(game);
        let analyzed: Vec<FileReport> = select_files(&located.files, max_files).into_iter().map(analyze_one).collect();
        let (status, main_chain) = rate(&analyzed, located.playerprefs_values);
        GameReport {
            appid: game.appid,
            name: game.name.clone(),
            install_path: game.install_path.clone(),
            engine,
            files_total: located.files.len(),
            files_save_like: located.files.iter().filter(|f| f.save_like).count(),
            data_dirs: located.data_dirs,
            playerprefs_values: located.playerprefs_values,
            analyzed,
            status,
            main_chain,
        }
    }
}

/// Bevorzugt spielstandartige Dateien, neueste zuerst, und streut über Ordner/Endungen,
/// damit nicht nur zehn fast identische Autosaves analysiert werden.
fn select_files(files: &[FoundFile], max: usize) -> Vec<&FoundFile> {
    let mut pool: Vec<&FoundFile> = files.iter().filter(|f| f.save_like).collect();
    let limit = if pool.is_empty() {
        pool = files.iter().collect();
        (max / 2).max(1)
    } else {
        max
    };
    pool.sort_by(|a, b| b.modified.cmp(&a.modified));

    let mut chosen: Vec<&FoundFile> = Vec::new();
    let mut groups = HashSet::new();
    for f in &pool {
        let ext = f.path.extension().map(|e| e.to_string_lossy().to_lowercase());
        if groups.insert((f.path.parent().map(PathBuf::from), ext)) {
            chosen.push(f);
        }
    }
    chosen.truncate(limit);
    for f in &pool {
        if chosen.len() >= limit {
            break;
        }
        if !chosen.iter().any(|c| std::ptr::eq(*c, *f)) {
            chosen.push(f);
        }
    }
    chosen
}

fn analyze_one(f: &FoundFile) -> FileReport {
    let (analysis, error) = match analyze::analyze_file(&f.path) {
        Ok(a) => (Some(a), None),
        Err(e) => (None, Some(e.to_string())),
    };
    FileReport {
        path: f.path.clone(),
        size: f.size,
        save_like: f.save_like,
        source: f.source,
        modified_unix: f.modified.and_then(|m| m.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()),
        analysis,
        error,
    }
}

/// Mehrheitsentscheid über die spielstandartigen Dateien; bei Gleichstand gewinnt „Lesbar“.
fn rate(files: &[FileReport], playerprefs: Option<usize>) -> (GameStatus, Option<String>) {
    let analyzed: Vec<(&FileReport, &Analysis)> =
        files.iter().filter_map(|f| f.analysis.as_ref().map(|a| (f, a))).collect();
    let saves: Vec<&Analysis> = analyzed.iter().filter(|(f, _)| f.save_like).map(|(_, a)| *a).collect();
    let pool: Vec<&Analysis> = if saves.is_empty() { analyzed.iter().map(|(_, a)| *a).collect() } else { saves };

    let mut counts: HashMap<GameStatus, usize> = HashMap::new();
    for status in pool.iter().filter_map(|a| status_of(a.verdict)) {
        *counts.entry(status).or_default() += 1;
    }
    if counts.is_empty() {
        return if playerprefs.unwrap_or(0) > 0 {
            (GameStatus::Readable, Some("Unity PlayerPrefs (Registry)".into()))
        } else {
            (GameStatus::NoSaves, None)
        };
    }

    let status = [GameStatus::Readable, GameStatus::Encrypted, GameStatus::UnknownBinary]
        .into_iter()
        .rev()
        .max_by_key(|s| counts.get(s).copied().unwrap_or(0))
        .unwrap_or(GameStatus::NoSaves);

    let mut chains: HashMap<String, usize> = HashMap::new();
    for a in pool.iter().filter(|a| status_of(a.verdict) == Some(status)) {
        *chains.entry(a.chain()).or_default() += 1;
    }
    let main_chain = chains.into_iter().max_by_key(|(_, n)| *n).map(|(c, _)| c);
    (status, main_chain)
}

/// Pfadvergleich ohne Rücksicht auf Groß-/Kleinschreibung und Trennzeichen (Windows).
pub fn path_within(path: &Path, base: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let (p, b) = (norm(path), norm(base));
    p == b || p.starts_with(&format!("{b}\\"))
}

fn status_of(verdict: Verdict) -> Option<GameStatus> {
    match verdict {
        Verdict::Readable => Some(GameStatus::Readable),
        Verdict::Encrypted => Some(GameStatus::Encrypted),
        Verdict::UnknownBinary => Some(GameStatus::UnknownBinary),
        Verdict::Empty => None,
    }
}
