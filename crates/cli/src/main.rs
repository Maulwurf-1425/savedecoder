//! Kommandozeile für den Spielstand-Decoder (Phase 1: nur lesend).

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use savedecoder_core::analyze;
use savedecoder_core::edit::diff::{self, diff_files};
use savedecoder_core::edit::{backup, playerprefs, Document, FieldEnc};
use savedecoder_core::report::{self, human_size, short_path};
use savedecoder_core::scan::{GameStatus, Library, LibraryReport};

#[derive(Parser)]
#[command(name = "savedecoder", version, about = "Universeller Spielstand-Decoder: analysieren, bearbeiten, vergleichen")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Installierte Steam-Spiele mit Engine und gefundenen Datenordnern auflisten
    Games {
        /// Nur Spiele, deren Name diesen Text enthält (oder AppID)
        #[arg(long)]
        filter: Option<String>,
    },
    /// Ganze Bibliothek analysieren und Bericht schreiben
    Scan {
        /// Zielordner für bericht.md und report.json
        #[arg(long, default_value = "reports")]
        out: PathBuf,
        /// Höchstzahl analysierter Dateien pro Spiel
        #[arg(long, default_value_t = 12)]
        max_files: usize,
        /// Nur Spiele, deren Name diesen Text enthält (oder AppID)
        #[arg(long)]
        filter: Option<String>,
    },
    /// Eine einzelne Datei im Detail analysieren
    Analyze { path: PathBuf },
    /// Bearbeitbare Werte eines Spielstands anzeigen
    Show {
        path: PathBuf,
        /// Nur Werte, deren Pfad diesen Text enthält
        #[arg(long)]
        filter: Option<String>,
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
    /// Werte ändern: `set <datei> pfad=wert …` oder `@0x1A2B:int32=wert` (ohne --yes nur Probelauf)
    Set {
        path: PathBuf,
        #[arg(required = true)]
        assignments: Vec<String>,
        /// Wirklich speichern (vorher wird automatisch ein Backup angelegt)
        #[arg(long)]
        yes: bool,
    },
    /// Zwei Spielstände vergleichen
    Diff { a: PathBuf, b: PathBuf },
    /// Wert über seine Änderung finden: in A stand <alt>, in B steht <neu>
    FindValue { a: PathBuf, b: PathBuf, old: String, new: String },
    /// Angelegte Backups auflisten
    Backups,
    /// Backup wiederherstellen (aktueller Stand wird vorher ebenfalls gesichert)
    Restore { id: String },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Games { filter } => games(filter.as_deref()),
        Command::Scan { out, max_files, filter } => scan(&out, max_files, filter.as_deref()),
        Command::Analyze { path } => analyze_file(&path),
        Command::Show { path, filter, limit } => show(&path, filter.as_deref(), limit),
        Command::Set { path, assignments, yes } => set(&path, &assignments, yes),
        Command::Diff { a, b } => diff(&a, &b),
        Command::FindValue { a, b, old, new } => find_value(&a, &b, &old, &new),
        Command::Backups => backups(),
        Command::Restore { id } => {
            let info = backup::restore(&id).map_err(anyhow::Error::msg)?;
            println!("Wiederhergestellt: {}\nDer vorherige Stand wurde ebenfalls gesichert.", info.original_path.display());
            Ok(())
        }
    }
}

fn open_doc(path: &Path) -> Result<Document> {
    Document::open(path).with_context(|| format!("{} lesen", path.display()))
}

fn show(path: &Path, filter: Option<&str>, limit: usize) -> Result<()> {
    let doc = open_doc(path)?;
    println!("Kette:      {}", doc.chain());
    match (&doc.writable, &doc.raw_editable) {
        (Ok(()), _) => println!("Bearbeiten: möglich ({} Werte)", doc.fields.len()),
        (Err(e), Ok(())) => println!("Bearbeiten: {e}, aber über freie Positionen möglich (`set <datei> @0x…:int32=wert`, Stellen findet `find-value`)"),
        (Err(e), Err(_)) => println!("Bearbeiten: nicht möglich – {e}"),
    }
    for w in &doc.warnings {
        println!("Hinweis:    {w}");
    }
    println!();
    let f = filter.map(str::to_lowercase);
    let matching: Vec<_> = doc.fields.iter().filter(|x| f.as_ref().map_or(true, |f| x.path.to_lowercase().contains(f))).collect();
    for x in matching.iter().take(limit) {
        println!("{} = {}    [{}]", x.path, truncate(&x.value, 80), x.enc.label());
    }
    if matching.len() > limit {
        println!("… {} weitere (mit --filter oder --limit eingrenzen)", matching.len() - limit);
    }
    Ok(())
}

fn set(path: &Path, assignments: &[String], yes: bool) -> Result<()> {
    if let Ok(lib) = Library::open(None) {
        if let Some(owner) = lib.anti_cheat_owner(path) {
            bail!("Diese Datei gehört zu {owner}. Spiele mit Anti-Cheat werden nicht bearbeitet.");
        }
    }
    let mut doc = open_doc(path)?;
    let mut edits = Vec::new();
    for a in assignments {
        let (field_path, value) = a.split_once('=').with_context(|| format!("„{a}“: Format ist pfad=wert"))?;
        let id = match field_path.strip_prefix('@') {
            // Freie Position: @0x2A864:int32
            Some(spec) => {
                let (pos, ty) = spec.split_once(':').context("Freie Position: @<position>:<typ>, z. B. @0x1A2B:int32")?;
                let offset = match pos.strip_prefix("0x").or_else(|| pos.strip_prefix("0X")) {
                    Some(hex) => usize::from_str_radix(hex, 16),
                    None => pos.parse(),
                }
                .with_context(|| format!("„{pos}“ ist keine Position"))?;
                let enc = FieldEnc::from_type_name(ty).with_context(|| format!("Unbekannter Typ „{ty}“ (int8/16/32/64, uint8/16/32/64, float, double, bool)"))?;
                doc.add_raw_field(offset, enc).map_err(anyhow::Error::msg)?
            }
            None => doc.field_by_path(field_path).with_context(|| format!("Feld „{field_path}“ nicht gefunden (siehe `show`)"))?,
        };
        println!("{field_path}: {} → {value}", doc.fields[id].value);
        edits.push((id, value.to_string()));
    }
    if !yes {
        let (_, warnings) = doc.render(&edits).map_err(anyhow::Error::msg)?;
        for w in warnings {
            println!("Hinweis: {w}");
        }
        println!("\nProbelauf erfolgreich (neue Datei geprüft). Nichts gespeichert – zum Speichern --yes anhängen.");
        return Ok(());
    }
    let out = doc.save(&edits).map_err(anyhow::Error::msg)?;
    for w in &out.warnings {
        println!("Hinweis: {w}");
    }
    if path.to_string_lossy().starts_with(playerprefs::PREFIX) {
        println!("\nGespeichert. Backup: {}", out.backup.display());
    } else {
        println!("\nGespeichert ({}). Backup: {}", human_size(out.size as u64), out.backup.display());
    }
    Ok(())
}

fn diff(a: &Path, b: &Path) -> Result<()> {
    let r = diff_files(a, b).map_err(anyhow::Error::msg)?;
    println!("A: {}\nB: {}", r.a_chain, r.b_chain);
    for n in &r.notes {
        println!("Hinweis: {n}");
    }
    println!();
    if r.structured {
        for c in &r.changes {
            println!("{}: {} → {}", c.path, c.old.as_deref().unwrap_or("(neu)"), c.new.as_deref().unwrap_or("(entfernt)"));
        }
        println!("\n{} geänderte Werte", r.changes.len());
    } else {
        for g in &r.regions {
            let int = g.as_i32.map(|(x, y)| format!("  int32 {x} → {y}")).unwrap_or_default();
            let flt = g.as_f32.map(|(x, y)| format!("  float {x} → {y}")).unwrap_or_default();
            println!("0x{:08X} ({} B): {} → {}{int}{flt}", g.offset, g.len, g.old_hex, g.new_hex);
        }
        println!("\n{} geänderte Bereiche", r.regions.len());
    }
    if r.truncated {
        println!("(Ausgabe gekürzt)");
    }
    Ok(())
}

fn find_value(a: &Path, b: &Path, old: &str, new: &str) -> Result<()> {
    let hits = diff::find_value(a, b, old, new).map_err(anyhow::Error::msg)?;
    if hits.is_empty() {
        println!("Keine Stelle gefunden, an der {old} zu {new} wurde.");
    }
    for h in &hits {
        let field = h.field.as_deref().map(|f| format!("  [{f}]")).unwrap_or_default();
        println!("0x{:08X}  {:<7} {} → {}{field}", h.offset, h.kind, h.old, h.new);
    }
    Ok(())
}

fn backups() -> Result<()> {
    let list = backup::list();
    if list.is_empty() {
        println!("Noch keine Backups ({}).", backup::root().display());
    }
    for b in list {
        println!("{}  {}  {}", b.id, human_size(b.size), b.original_path.display());
    }
    Ok(())
}

fn games(filter: Option<&str>) -> Result<()> {
    let lib = Library::open(filter)?;
    println!("Steam: {}  ({} Bibliotheken, {} Spiele)\n", lib.steam_root.display(), lib.libraries.len(), lib.games.len());
    for game in &lib.games {
        let (engine, located) = lib.discover(game);
        let ac = if engine.anti_cheat.is_empty() { String::new() } else { format!("  [Anti-Cheat: {}]", engine.anti_cheat.join(", ")) };
        println!("{} ({}) – {}{}", game.name, game.appid, engine.label(), ac);
        for d in &located.data_dirs {
            println!("    {}  ({})", short_path(&d.path), d.reason);
        }
        if let (Some(_), Some(c), Some(p)) = (located.playerprefs_values, &engine.unity_company, &engine.unity_product) {
            println!("    {}  (Unity PlayerPrefs)", playerprefs::path_for(c, p));
        }
        let saves = located.files.iter().filter(|f| f.save_like).count();
        let prefs = located.playerprefs_values.map(|n| format!(", {n} PlayerPrefs-Werte")).unwrap_or_default();
        println!("    {} Dateien, davon {} spielstandartig{}\n", located.files.len(), saves, prefs);
    }
    Ok(())
}

fn scan(out: &PathBuf, max_files: usize, filter: Option<&str>) -> Result<()> {
    let lib = Library::open(filter)?;
    let total = lib.games.len();
    let mut reports = Vec::with_capacity(total);
    for (i, game) in lib.games.iter().enumerate() {
        eprintln!("[{}/{}] {}", i + 1, total, game.name);
        reports.push(lib.analyze_game(game, max_files));
    }
    let report = LibraryReport { steam_root: lib.steam_root.clone(), libraries: lib.libraries.clone(), games: reports };

    std::fs::create_dir_all(out).with_context(|| format!("Ordner {} anlegen", out.display()))?;
    let md = out.join("bericht.md");
    let json = out.join("report.json");
    std::fs::write(&md, report::render_markdown(&report))?;
    std::fs::write(&json, serde_json::to_string_pretty(&report)?)?;

    println!("\n{:<28} Spiele", "Status");
    for s in GameStatus::ALL {
        println!("{:<28} {}", s.label(), report.games.iter().filter(|g| g.status == s).count());
    }
    println!();
    for g in &report.games {
        println!("{:<26} {:<40} {}", g.status.label(), truncate(&g.name, 40), g.main_chain.as_deref().unwrap_or(""));
    }
    println!("\nBericht: {}\nDaten:   {}", md.display(), json.display());
    Ok(())
}

fn analyze_file(path: &PathBuf) -> Result<()> {
    let a = analyze::analyze_file(path).with_context(|| format!("{} lesen", path.display()))?;
    println!("Datei:     {}", path.display());
    println!("Größe:     {}", human_size(a.size as u64));
    println!("Kette:     {}", a.chain());
    println!("Ergebnis:  {} ({})", a.verdict.label(), a.format.label());
    println!("Entpackt:  {}", human_size(a.decoded_size as u64));
    println!("Entropie:  {:.2} Bit/Byte", a.entropy);
    for l in &a.layers {
        println!("Schicht:   {}", serde_json::to_string(l)?);
    }
    for h in &a.hints {
        println!("Hinweis:   {h}");
    }
    Ok(())
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    }
}
