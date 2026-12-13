//! Backups vor jedem Schreibvorgang. Sie liegen bewusst NICHT im Spielstand-Ordner
//! (dort würde Steam Cloud sie mit synchronisieren), sondern unter
//! `%LOCALAPPDATA%\savedecoder\backups\<Zeit>_<Datei>\`.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::playerprefs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupInfo {
    pub id: String,
    pub original_path: PathBuf,
    pub created_unix: u64,
    pub size: u64,
}

pub fn root() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("savedecoder").join("backups")
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "datei".into())
}

/// Sichert `data` als Stand von `path`. Liefert den Pfad der Sicherungsdatei.
pub fn create(path: &Path, data: &[u8]) -> std::io::Result<PathBuf> {
    let is_registry = path.to_string_lossy().starts_with(playerprefs::PREFIX);
    let path = &if is_registry { path.to_path_buf() } else { std::path::absolute(path)? };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let name = file_name(path);
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    let id = format!("{}_{}", now.as_millis(), safe);
    let dir = root().join(&id);
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(&name);
    std::fs::write(&file, data)?;
    let info = BackupInfo { id, original_path: path.to_path_buf(), created_unix: now.as_secs(), size: data.len() as u64 };
    std::fs::write(dir.join("info.json"), serde_json::to_vec_pretty(&info).map_err(std::io::Error::other)?)?;
    Ok(file)
}

/// Alle Backups, neueste zuerst.
pub fn list() -> Vec<BackupInfo> {
    let Ok(rd) = std::fs::read_dir(root()) else { return Vec::new() };
    let mut out: Vec<BackupInfo> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| std::fs::read(e.path().join("info.json")).ok())
        .filter_map(|b| serde_json::from_slice(&b).ok())
        .collect();
    out.sort_by(|a, b| b.id.cmp(&a.id));
    out
}

/// Stellt ein Backup wieder her. Der aktuelle Stand wird vorher selbst gesichert,
/// damit auch das Wiederherstellen rückgängig gemacht werden kann.
pub fn restore(id: &str) -> Result<BackupInfo, String> {
    if id.contains(['/', '\\']) || id.contains("..") {
        return Err("Ungültige Backup-ID".into());
    }
    let info = list().into_iter().find(|b| b.id == id).ok_or_else(|| format!("Backup {id} nicht gefunden"))?;
    let original = info.original_path.to_string_lossy().into_owned();
    if let Some(key) = playerprefs::key_of(&original) {
        // PlayerPrefs: gesicherte Werte zurückschreiben, aktuellen Stand vorher sichern.
        let data = std::fs::read(root().join(id).join(file_name(&info.original_path))).map_err(|e| e.to_string())?;
        let (current, _) = playerprefs::read(key)?;
        let current_json = playerprefs::to_json(&current);
        if current_json.as_bytes() == data.as_slice() {
            return Err("Die PlayerPrefs entsprechen bereits diesem Backup".into());
        }
        create(&info.original_path, current_json.as_bytes()).map_err(|e| format!("Aktueller Stand konnte nicht gesichert werden: {e}"))?;
        let values = playerprefs::from_json(&data, &current)?;
        playerprefs::write(key, &values)?;
        return Ok(info);
    }
    if !info.original_path.is_absolute() {
        return Err(format!("Backup {id} enthält keinen vollständigen Pfad und kann nicht automatisch wiederhergestellt werden"));
    }
    let data = std::fs::read(root().join(id).join(file_name(&info.original_path))).map_err(|e| e.to_string())?;
    if let Ok(current) = std::fs::read(&info.original_path) {
        if current == data {
            return Err("Die Datei entspricht bereits diesem Backup".into());
        }
        create(&info.original_path, &current).map_err(|e| format!("Aktueller Stand konnte nicht gesichert werden: {e}"))?;
    }
    write_atomic(&info.original_path, &data).map_err(|e| e.to_string())?;
    Ok(info)
}

/// Erst in eine Nachbardatei schreiben, dann umbenennen – nie halb geschriebene Spielstände.
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_file_name(format!(".{}.savedecoder-tmp", file_name(path)));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}
