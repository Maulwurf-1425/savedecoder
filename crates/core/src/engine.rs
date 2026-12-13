//! Engine-Erkennung anhand typischer Dateien im Installationsordner.
//!
//! Das Ergebnis ist nur ein Hinweis (z. B. für die Spielstand-Suche) –
//! die Analyse der Spielstände selbst hängt nicht davon ab.

use std::path::Path;

use serde::Serialize;
use walkdir::WalkDir;

#[derive(Debug, Clone, Default, Serialize)]
pub struct EngineInfo {
    pub engine: String,
    pub details: Vec<String>,
    pub unity_company: Option<String>,
    pub unity_product: Option<String>,
    pub unreal_project: Option<String>,
    pub anti_cheat: Vec<String>,
}

impl EngineInfo {
    pub fn label(&self) -> String {
        let mut extra = self.details.clone();
        if let Some(p) = &self.unreal_project {
            extra.insert(0, p.clone());
        }
        if extra.is_empty() {
            self.engine.clone()
        } else {
            format!("{} ({})", self.engine, extra.join(", "))
        }
    }
}

struct Entry {
    /// Dateiname in Kleinbuchstaben.
    name: String,
    /// Relativer Pfad mit `/`, Kleinbuchstaben.
    lower: String,
    /// Relativer Pfad mit `/`, Originalschreibweise.
    path: String,
}

pub fn detect(install: &Path) -> EngineInfo {
    let entries: Vec<Entry> = WalkDir::new(install)
        .max_depth(4)
        .into_iter()
        .filter_map(|e| e.ok())
        .take(200_000)
        .filter_map(|e| {
            let rel = e.path().strip_prefix(install).ok()?;
            let path = rel.to_string_lossy().replace('\\', "/");
            if path.is_empty() {
                return None;
            }
            Some(Entry {
                name: e.file_name().to_string_lossy().to_lowercase(),
                lower: path.to_lowercase(),
                path,
            })
        })
        .collect();

    let has = |n: &str| entries.iter().any(|e| e.name == n);
    let has_ext = |ext: &str| entries.iter().any(|e| e.name.ends_with(ext));

    let mut info = EngineInfo::default();
    if entries.iter().any(|e| e.lower.contains("easyanticheat")) {
        info.anti_cheat.push("EasyAntiCheat".into());
    }
    if entries.iter().any(|e| e.lower.contains("battleye")) {
        info.anti_cheat.push("BattlEye".into());
    }

    if has("unityplayer.dll") || has("globalgamemanagers") {
        info.engine = "Unity".into();
        if has("gameassembly.dll") {
            info.details.push("IL2CPP".into());
        } else if has("assembly-csharp.dll") {
            info.details.push("Mono".into());
        }
        // <Spiel>_Data/app.info enthält "Firma\nProdukt" – genau der Pfad unter LocalLow.
        if let Some(e) = entries.iter().find(|e| {
            e.name == "app.info" && e.lower.matches('/').count() == 1 && e.lower.split('/').next().unwrap_or("").ends_with("_data")
        }) {
            if let Ok(text) = std::fs::read_to_string(install.join(&e.path)) {
                let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
                info.unity_company = lines.next().map(String::from);
                info.unity_product = lines.next().map(String::from);
            }
        }
    } else if let Some(project) = unreal_project(&entries) {
        info.engine = "Unreal Engine".into();
        info.unreal_project = Some(project);
        if has_ext(".utoc") {
            info.details.push("IoStore, UE 4.26+/5".into());
        }
    } else if has("rmmz_core.js") {
        info.engine = "RPG Maker MZ".into();
    } else if has("rpg_core.js") {
        info.engine = "RPG Maker MV".into();
    } else if has_ext(".rgss3a") || entries.iter().any(|e| e.name.starts_with("rgss3")) {
        info.engine = "RPG Maker VX Ace".into();
    } else if has_ext(".rgss2a") || entries.iter().any(|e| e.name.starts_with("rgss2")) {
        info.engine = "RPG Maker VX".into();
    } else if has_ext(".rgssad") || entries.iter().any(|e| e.name.starts_with("rgss1")) {
        info.engine = "RPG Maker XP".into();
    } else if has("data.win") {
        info.engine = "GameMaker".into();
    } else if entries.iter().any(|e| e.lower.starts_with("renpy/")) {
        info.engine = "Ren'Py".into();
    } else if has("gameinfo.gi") {
        info.engine = "Source 2".into();
    } else if has("gameinfo.txt") && has_ext(".vpk") {
        info.engine = "Source".into();
    } else if entries.iter().any(|e| e.name.ends_with(".pck") && e.lower.matches('/').count() <= 1)
        || entries.iter().any(|e| e.name.ends_with(".dll") && e.name.contains("godot"))
        || entries.iter().any(|e| !e.lower.contains('/') && e.name.ends_with(".exe") && has_embedded_pck(&install.join(&e.path)))
    {
        info.engine = "Godot".into();
    } else if has("monogame.framework.dll") {
        info.engine = "MonoGame".into();
    } else if has("fna.dll") {
        info.engine = "FNA".into();
    } else if entries.iter().any(|e| e.name.starts_with("microsoft.xna.framework")) {
        info.engine = "XNA".into();
    } else if has("app.asar") {
        info.engine = "Electron".into();
    } else if has("nw.dll") {
        info.engine = "NW.js".into();
    } else if has("crysystem.dll") {
        info.engine = "CryEngine".into();
    } else if has_ext(".jar") {
        info.engine = "Java".into();
    } else {
        info.engine = "Unbekannt".into();
    }
    info
}

/// Godot hängt sein Datenpaket an die Exe an; die Datei endet dann mit der Signatur `GDPC`.
fn has_embedded_pck(exe: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let mut tail = [0u8; 4];
    std::fs::File::open(exe)
        .and_then(|mut f| {
            f.seek(SeekFrom::End(-4))?;
            f.read_exact(&mut tail)
        })
        .is_ok()
        && &tail == b"GDPC"
}

/// `<Projekt>/Content/Paks/*.pak` oder `<Projekt>/Binaries/Win64/*-Shipping.exe`.
fn unreal_project(entries: &[Entry]) -> Option<String> {
    for e in entries {
        let parts: Vec<&str> = e.path.split('/').collect();
        let lower: Vec<&str> = e.lower.split('/').collect();
        let n = parts.len();
        if n < 4 || lower[n - 4] == "engine" {
            continue;
        }
        if e.name.ends_with(".pak") && lower[n - 2] == "paks" && lower[n - 3] == "content" {
            return Some(parts[n - 4].to_string());
        }
        if e.name.ends_with("-shipping.exe") && lower[n - 2] == "win64" && lower[n - 3] == "binaries" {
            return Some(parts[n - 4].to_string());
        }
    }
    None
}
