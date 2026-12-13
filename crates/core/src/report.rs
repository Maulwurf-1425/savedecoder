//! Markdown-Bericht über die ganze Bibliothek.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use crate::scan::{GameReport, GameStatus, LibraryReport};

pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", UNITS[i])
}

/// Pfade im Benutzerordner mit `~` abkürzen.
pub fn short_path(p: &Path) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Ok(rel) = p.strip_prefix(&home) {
            return format!("~\\{}", rel.display());
        }
    }
    p.display().to_string()
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}

fn status_index(s: GameStatus) -> usize {
    GameStatus::ALL.iter().position(|x| *x == s).unwrap_or(0)
}

pub fn render_markdown(report: &LibraryReport) -> String {
    let mut out = String::new();
    let games = &report.games;
    let _ = writeln!(out, "# Spielstand-Analyse\n");
    let _ = writeln!(out, "- Steam: `{}`", report.steam_root.display());
    let _ = writeln!(out, "- Bibliotheken: {}", report.libraries.len());
    let _ = writeln!(out, "- Analysierte Spiele: {}\n", games.len());
    let _ = writeln!(out, "Nur lesend erstellt – es wurde keine Datei verändert.\n");

    let _ = writeln!(out, "## Zusammenfassung\n");
    let _ = writeln!(out, "| Status | Spiele | Bedeutung |\n|---|---:|---|");
    for s in GameStatus::ALL {
        let n = games.iter().filter(|g| g.status == s).count();
        let _ = writeln!(out, "| {} | {} | {} |", s.label(), n, s.meaning());
    }
    let anti_cheat = games.iter().filter(|g| !g.engine.anti_cheat.is_empty()).count();
    if anti_cheat > 0 {
        let _ = writeln!(out, "\n{anti_cheat} Spiel(e) mit Anti-Cheat erkannt – diese werden später nicht bearbeitet.");
    }

    let _ = writeln!(out, "\n## Nach Engine\n");
    let _ = writeln!(out, "| Engine | Spiele | Lesbar | Verschlüsselt | Binär | Nichts gefunden |\n|---|---:|---:|---:|---:|---:|");
    let mut by_engine: BTreeMap<&str, [usize; 4]> = BTreeMap::new();
    for g in games {
        by_engine.entry(g.engine.engine.as_str()).or_default()[status_index(g.status)] += 1;
    }
    let mut rows: Vec<_> = by_engine.into_iter().collect();
    rows.sort_by_key(|(_, c)| std::cmp::Reverse(c.iter().sum::<usize>()));
    for (engine, c) in rows {
        let total: usize = c.iter().sum();
        let _ = writeln!(out, "| {} | {} | {} | {} | {} | {} |", engine, total, c[0], c[1], c[2], c[3]);
    }

    let _ = writeln!(out, "\n## Alle Spiele\n");
    let _ = writeln!(out, "| Spiel | Engine | Status | Typische Kette | Dateien | Hinweis |\n|---|---|---|---|---:|---|");
    for g in games {
        let hint = if g.engine.anti_cheat.is_empty() { String::new() } else { format!("Anti-Cheat: {}", g.engine.anti_cheat.join(", ")) };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} |",
            cell(&g.name),
            cell(&g.engine.label()),
            g.status.label(),
            cell(g.main_chain.as_deref().unwrap_or("–")),
            g.files_save_like,
            hint
        );
    }

    let _ = writeln!(out, "\n## Details\n");
    for g in games {
        render_game(&mut out, g);
    }
    out
}

fn render_game(out: &mut String, g: &GameReport) {
    let _ = writeln!(out, "### {} ({})\n", g.name, g.appid);
    let _ = writeln!(out, "- Status: **{}**", g.status.label());
    let _ = writeln!(out, "- Engine: {}", g.engine.label());
    if let (Some(c), Some(p)) = (&g.engine.unity_company, &g.engine.unity_product) {
        let _ = writeln!(out, "- Unity Firma/Produkt: {c} / {p}");
    }
    if !g.engine.anti_cheat.is_empty() {
        let _ = writeln!(out, "- Anti-Cheat: {}", g.engine.anti_cheat.join(", "));
    }
    let _ = writeln!(out, "- Installiert: `{}`", g.install_path.display());
    if let Some(n) = g.playerprefs_values {
        let _ = writeln!(out, "- Unity PlayerPrefs in der Registry: {n} Werte");
    }
    if g.data_dirs.is_empty() {
        let _ = writeln!(out, "- Datenordner: keine gefunden");
    } else {
        let _ = writeln!(out, "- Datenordner:");
        for d in &g.data_dirs {
            let _ = writeln!(out, "  - `{}` – {}", short_path(&d.path), d.reason);
        }
    }
    let _ = writeln!(out, "- Dateien: {} gesamt, {} spielstandartig, {} analysiert\n", g.files_total, g.files_save_like, g.analyzed.len());

    if g.analyzed.is_empty() {
        return;
    }
    let _ = writeln!(out, "| Datei | Größe | Kette | Entropie | Hinweise |\n|---|---:|---|---:|---|");
    for f in &g.analyzed {
        let name = short_path(&f.path);
        match (&f.analysis, &f.error) {
            (Some(a), _) => {
                let _ = writeln!(
                    out,
                    "| `{}` | {} | {} | {:.2} | {} |",
                    cell(&name),
                    human_size(f.size),
                    cell(&a.chain()),
                    a.entropy,
                    cell(&a.hints.join("; "))
                );
            }
            (None, Some(e)) => {
                let _ = writeln!(out, "| `{}` | {} | Fehler | – | {} |", cell(&name), human_size(f.size), cell(e));
            }
            (None, None) => {}
        }
    }
    let _ = writeln!(out);
}
