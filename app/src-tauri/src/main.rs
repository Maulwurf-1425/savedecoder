//! Tauri-Oberfläche für den Spielstand-Decoder. Die gesamte Logik liegt in `savedecoder-core`;
//! hier werden nur Befehle für die Oberfläche bereitgestellt.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use savedecoder_core::edit::backup::{self, BackupInfo};
use savedecoder_core::edit::diff::{self, DiffResult, ValueHit};
use savedecoder_core::edit::{playerprefs, Document, FieldEnc, Node};
use savedecoder_core::report::short_path;
use savedecoder_core::scan::{path_within, Library};
use serde::Serialize;
use tauri::State;

const VERSION: &str = match option_env!("SAVEDECODER_VERSION") {
    Some(v) => v,
    None => "dev",
};
const REPO: &str = "Maulwurf-1425/savedecoder";

#[derive(Default)]
struct AppState {
    docs: Mutex<HashMap<u64, Document>>,
    next_id: AtomicU64,
    /// Ordner von Spielen mit Anti-Cheat: (Pfad, Spielname).
    blocked: Mutex<Vec<(PathBuf, String)>>,
}

#[derive(Serialize)]
struct FileView {
    path: String,
    short: String,
    size: u64,
    save_like: bool,
    modified: Option<u64>,
}

#[derive(Serialize)]
struct GameView {
    appid: u32,
    name: String,
    engine: String,
    anti_cheat: Vec<String>,
    files: Vec<FileView>,
}

#[derive(Serialize)]
struct DocView {
    id: u64,
    path: String,
    chain: String,
    format: String,
    writable: bool,
    reason: Option<String>,
    raw_editable: bool,
    blocked: Option<String>,
    field_count: usize,
    warnings: Vec<String>,
    tree: Node,
}

#[derive(Serialize)]
struct SaveView {
    backup: String,
    warnings: Vec<String>,
    doc: DocView,
}

type CmdResult<T> = Result<T, String>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[tauri::command]
async fn list_games(state: State<'_, AppState>) -> CmdResult<Vec<GameView>> {
    let lib = Library::open(None).map_err(|e| e.to_string())?;
    let mut blocked = Vec::new();
    let mut games = Vec::new();
    for g in &lib.games {
        let (engine, located) = lib.discover(g);
        let prefs = match (located.playerprefs_values, &engine.unity_company, &engine.unity_product) {
            (Some(n), Some(c), Some(p)) => Some((playerprefs::path_for(c, p), n)),
            _ => None,
        };
        if !engine.anti_cheat.is_empty() {
            let label = format!("{} ({})", g.name, engine.anti_cheat.join(", "));
            blocked.push((g.install_path.clone(), label.clone()));
            blocked.extend(located.data_dirs.iter().map(|d| (d.path.clone(), label.clone())));
            blocked.extend(prefs.iter().map(|(p, _)| (PathBuf::from(p), label.clone())));
        }
        let mut files: Vec<_> = located.files.iter().collect();
        files.sort_by(|a, b| b.save_like.cmp(&a.save_like).then(b.modified.cmp(&a.modified)));
        let files = files
            .into_iter()
            .take(400)
            .map(|f| FileView {
                path: f.path.display().to_string(),
                short: short_path(&f.path),
                size: f.size,
                save_like: f.save_like,
                modified: f.modified.and_then(|m| m.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()),
            })
            .collect::<Vec<_>>();
        let files = prefs
            .map(|(path, n)| FileView { short: format!("Unity PlayerPrefs (Registry, {n} Werte)"), path, size: 0, save_like: true, modified: None })
            .into_iter()
            .chain(files)
            .collect();
        games.push(GameView { appid: g.appid, name: g.name.clone(), engine: engine.label(), anti_cheat: engine.anti_cheat.clone(), files });
    }
    *lock(&state.blocked) = blocked;
    Ok(games)
}

fn blocked_by(state: &AppState, path: &Path) -> Option<String> {
    lock(&state.blocked).iter().find(|(dir, _)| path_within(path, dir)).map(|(_, name)| name.clone())
}

fn view(id: u64, doc: &Document, blocked: Option<String>) -> DocView {
    DocView {
        id,
        path: doc.path.display().to_string(),
        chain: doc.chain(),
        format: doc.format.label().to_string(),
        writable: doc.writable.is_ok() && blocked.is_none(),
        reason: doc.writable.clone().err(),
        raw_editable: doc.raw_editable.is_ok() && blocked.is_none(),
        blocked,
        field_count: doc.fields.len(),
        warnings: doc.warnings.clone(),
        tree: doc.tree.clone(),
    }
}

fn store(state: &AppState, doc: Document) -> DocView {
    let id = state.next_id.fetch_add(1, Ordering::Relaxed) + 1;
    let v = view(id, &doc, blocked_by(state, &doc.path));
    lock(&state.docs).insert(id, doc);
    v
}

#[tauri::command]
async fn open_file(state: State<'_, AppState>, path: String) -> CmdResult<DocView> {
    let path = PathBuf::from(path.trim().trim_matches('"'));
    let doc = Document::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(store(&state, doc))
}

#[tauri::command]
async fn close_file(state: State<'_, AppState>, doc_id: u64) -> CmdResult<()> {
    lock(&state.docs).remove(&doc_id);
    Ok(())
}

#[tauri::command]
async fn save_file(state: State<'_, AppState>, doc_id: u64, edits: Vec<(usize, String)>) -> CmdResult<SaveView> {
    let (path, outcome) = {
        let docs = lock(&state.docs);
        let doc = docs.get(&doc_id).ok_or("Datei ist nicht mehr geöffnet")?;
        if let Some(owner) = blocked_by(&state, &doc.path) {
            return Err(format!("Diese Datei gehört zu {owner}. Spiele mit Anti-Cheat werden nicht bearbeitet."));
        }
        let outcome = doc.save(&edits)?;
        (doc.path.clone(), outcome)
    };
    lock(&state.docs).remove(&doc_id);
    let reopened = Document::open(&path).map_err(|e| format!("Gespeichert, aber erneutes Öffnen fehlgeschlagen: {e}"))?;
    Ok(SaveView { backup: outcome.backup.display().to_string(), warnings: outcome.warnings, doc: store(&state, reopened) })
}

#[derive(Serialize)]
struct AppInfo {
    version: &'static str,
    repo: &'static str,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo { version: VERSION, repo: REPO }
}

/// Öffnet einen Download-Link im Browser – nur Adressen dieses Repositorys.
#[tauri::command]
async fn open_download(url: String) -> CmdResult<()> {
    let allowed = [format!("https://github.com/{REPO}/releases/"), format!("https://github.com/{REPO}")];
    if !allowed.iter().any(|a| url == *a || url.starts_with(a.as_str())) || url.contains(['"', ' ', '\n']) {
        return Err("Unzulässige Adresse".into());
    }
    std::process::Command::new("explorer").arg(&url).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

/// Wert an frei gewählter Position (z. B. aus der Wertsuche) bearbeitbar machen.
#[tauri::command]
async fn add_raw_field(state: State<'_, AppState>, doc_id: u64, offset: usize, kind: String) -> CmdResult<DocView> {
    let enc = FieldEnc::from_type_name(&kind).ok_or_else(|| format!("Unbekannter Typ „{kind}“"))?;
    let path = lock(&state.docs).get(&doc_id).map(|d| d.path.clone()).ok_or("Datei ist nicht mehr geöffnet")?;
    let blocked = blocked_by(&state, &path);
    let mut docs = lock(&state.docs);
    let doc = docs.get_mut(&doc_id).ok_or("Datei ist nicht mehr geöffnet")?;
    doc.add_raw_field(offset, enc)?;
    Ok(view(doc_id, doc, blocked))
}

#[tauri::command]
async fn diff_files(a: String, b: String) -> CmdResult<DiffResult> {
    diff::diff_files(Path::new(a.trim()), Path::new(b.trim()))
}

#[tauri::command]
async fn find_value(a: String, b: String, old: String, new: String) -> CmdResult<Vec<ValueHit>> {
    diff::find_value(Path::new(a.trim()), Path::new(b.trim()), &old, &new)
}

#[tauri::command]
async fn list_backups() -> CmdResult<Vec<BackupInfo>> {
    Ok(backup::list())
}

#[tauri::command]
async fn restore_backup(state: State<'_, AppState>, id: String) -> CmdResult<String> {
    let info = backup::list().into_iter().find(|b| b.id == id).ok_or("Backup nicht gefunden")?;
    if let Some(owner) = blocked_by(&state, &info.original_path) {
        return Err(format!("Diese Datei gehört zu {owner}. Spiele mit Anti-Cheat werden nicht bearbeitet."));
    }
    let info = backup::restore(&id)?;
    Ok(info.original_path.display().to_string())
}

fn main() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            app_info,
            open_download,
            list_games,
            open_file,
            close_file,
            save_file,
            add_raw_field,
            diff_files,
            find_value,
            list_backups,
            restore_backup
        ])
        .run(tauri::generate_context!())
        .expect("Savedecoder konnte nicht gestartet werden");
}
