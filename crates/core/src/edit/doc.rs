use std::path::{Path, PathBuf};

use serde::Serialize;

use super::playerprefs::{self, Kind};
use super::{backup, encode, marshal, nrbf, pickle, sqlite, text, unreal, xml, Field, FieldEnc, Node, NodeKind};
use crate::analyze::{self, Format, Layer};

/// Woher ein Dokument stammt.
enum Source {
    File,
    /// Unity PlayerPrefs; `values` ist der Stand beim Öffnen (mit Registry-Typen).
    Registry { key: String, values: Vec<(String, Kind, serde_json::Value)> },
}

/// Ein geöffneter Spielstand.
pub struct Document {
    pub path: PathBuf,
    original: Vec<u8>,
    layers: Vec<Layer>,
    stages: Vec<Vec<u8>>,
    source: Source,
    pub format: Format,
    pub fields: Vec<Field>,
    /// Anzahl der vom Parser erkannten Felder; dahinter folgen frei gewählte Positionen.
    parsed: usize,
    pub tree: Node,
    /// `Err(Grund)`, wenn diese Datei nicht zurückgeschrieben werden kann.
    pub writable: Result<(), String>,
    /// Ob Werte an frei gewählten Positionen bearbeitet werden können.
    pub raw_editable: Result<(), String>,
    layers_ok: Result<(), String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SaveOutcome {
    pub backup: PathBuf,
    pub size: usize,
    pub warnings: Vec<String>,
}

const RAW_FORMATS: &[Format] = &[
    Format::UnknownBinary,
    Format::Gvas,
    Format::UnrealProperties,
    Format::DotNetBinaryFormatter,
    Format::JavaSerialization,
    Format::Bson,
    Format::RubyMarshal,
    Format::PythonPickle,
];

type Parsed = Result<(Node, Vec<Field>, Vec<String>), String>;

fn parse_body(body: &[u8], format: Format) -> Parsed {
    let no_warnings = |r: Option<(Node, Vec<Field>)>, what: &str| r.map(|(n, f)| (n, f, Vec::new())).ok_or_else(|| format!("{what} konnte nicht gelesen werden"));
    match format {
        Format::Json => no_warnings(text::parse_json(body), "JSON"),
        Format::Ini | Format::KeyValueText => no_warnings(text::parse_kv(body), "Text"),
        Format::Xml => no_warnings(xml::parse(body), "XML"),
        Format::Gvas | Format::UnrealProperties => Ok(unreal::scan(body)),
        Format::Sqlite => sqlite::parse(body),
        Format::DotNetBinaryFormatter => nrbf::parse(body),
        Format::RubyMarshal => marshal::parse(body),
        Format::PythonPickle => pickle::parse(body),
        Format::Encrypted => Err("Die Datei ist vermutlich verschlüsselt und kann nicht bearbeitet werden".into()),
        other => Err(format!("Das Format „{}“ kann (noch) nicht als Baum angezeigt werden", other.label())),
    }
}

impl Document {
    /// Öffnet eine Datei oder – mit `registry:HKCU\Software\Firma\Produkt` – Unity PlayerPrefs.
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let s = path.to_string_lossy();
        if let Some(key) = playerprefs::key_of(&s) {
            return Self::open_registry(&s, key);
        }
        // Absolut speichern, damit Backups auch später an die richtige Stelle zurückfinden.
        let path = std::path::absolute(path)?;
        let data = std::fs::read(&path)?;
        Ok(Self::from_bytes(path, data))
    }

    fn open_registry(path: &str, key: &str) -> std::io::Result<Self> {
        let (values, skipped) = playerprefs::read(key).map_err(std::io::Error::other)?;
        let json = playerprefs::to_json(&values);
        let mut doc = Self::from_bytes(PathBuf::from(path), json.into_bytes());
        if !skipped.is_empty() {
            doc.warnings.push(format!("{} Werte mit unbekanntem Typ werden nicht angezeigt", skipped.len()));
        }
        doc.raw_editable = Err("Bei PlayerPrefs gibt es keine freien Positionen".into());
        doc.source = Source::Registry { key: key.to_string(), values };
        Ok(doc)
    }

    pub fn from_bytes(path: PathBuf, original: Vec<u8>) -> Self {
        let (layers, stages) = analyze::decode_stages(&original);
        let body: &[u8] = stages.last().map(Vec::as_slice).unwrap_or(&original);
        let format = analyze::classify_body(body);

        let (tree, fields, warnings, parse_error) = match parse_body(body, format) {
            Ok((tree, fields, warnings)) => (tree, fields, warnings, None),
            Err(e) => (Node::container("(Wurzel)", "", NodeKind::Object), Vec::new(), Vec::new(), Some(e)),
        };
        let layers_ok = layers.iter().map(encode::can_encode).find(Result::is_err).unwrap_or(Ok(()));
        let writable = match (&parse_error, &layers_ok) {
            (Some(e), _) => Err(e.clone()),
            (None, Err(e)) => Err(e.clone()),
            (None, Ok(())) if fields.is_empty() => Err("Keine bearbeitbaren Werte gefunden".into()),
            (None, Ok(())) => Ok(()),
        };
        let raw_editable = match (&layers_ok, format) {
            (Err(e), _) => Err(e.clone()),
            (Ok(()), Format::Encrypted) => Err("Verschlüsselte Dateien können nicht bearbeitet werden".into()),
            (Ok(()), f) if RAW_FORMATS.contains(&f) => Ok(()),
            _ => Err("Freie Positionen gibt es nur bei Binärformaten (nicht bei Text, SQLite oder Registry)".into()),
        };

        let parsed = fields.len();
        Document { path, original, layers, stages, source: Source::File, format, fields, parsed, tree, writable, raw_editable, layers_ok, warnings }
    }

    pub fn body(&self) -> &[u8] {
        self.stages.last().map(Vec::as_slice).unwrap_or(&self.original)
    }

    pub fn chain(&self) -> String {
        if matches!(self.source, Source::Registry { .. }) {
            return "Unity PlayerPrefs (Registry)".into();
        }
        let mut parts: Vec<String> = self.layers.iter().map(Layer::label).collect();
        parts.push(self.format.label().to_string());
        parts.join(" → ")
    }

    pub fn field_by_path(&self, path: &str) -> Option<usize> {
        self.fields.iter().position(|f| f.path == path)
    }

    /// Wert an frei gewählter Position (z. B. aus der Wertsuche) bearbeitbar machen.
    pub fn add_raw_field(&mut self, offset: usize, enc: FieldEnc) -> Result<usize, String> {
        self.raw_editable.clone()?;
        if FieldEnc::from_type_name(enc.label()).is_none() && enc != FieldEnc::Bool8 {
            return Err("Nur Zahlen fester Größe und Ja/Nein-Bytes sind an freien Positionen möglich".into());
        }
        let size = enc.fixed_size().ok_or("Typ ohne feste Größe")?;
        let span = offset..offset.checked_add(size).ok_or("Position zu groß")?;
        if span.end > self.body().len() {
            return Err(format!("Position 0x{offset:X} liegt hinter dem Dateiende ({} Bytes)", self.body().len()));
        }
        if let Some(i) = self.fields.iter().position(|f| f.span == span && f.enc == enc) {
            return Ok(i);
        }
        let value = enc.display(&self.body()[span.clone()]);
        let path = format!("@0x{offset:X}:{}", enc.label());
        let id = self.fields.len();
        self.fields.push(Field::bytes(span, enc, path.clone(), value.clone()));
        let group = match self.tree.children.iter().position(|c| c.key == "(Freie Positionen)") {
            Some(i) => i,
            None => {
                self.tree.children.insert(0, Node::container("(Freie Positionen)", "(Freie Positionen)", NodeKind::Array));
                0
            }
        };
        self.tree.children[group].children.push(Node {
            key: format!("@0x{offset:X} ({})", enc.label()),
            path,
            kind: enc.kind(),
            value: Some(value),
            field: Some(id),
            children: Vec::new(),
        });
        if self.writable.is_err() && self.layers_ok.is_ok() {
            self.writable = Ok(());
        }
        Ok(id)
    }

    /// Setzt die Änderungen in den entpackten Inhalt ein.
    pub fn apply(&self, edits: &[(usize, String)]) -> Result<Vec<u8>, String> {
        let mut patches = Vec::with_capacity(edits.len());
        let mut sql = Vec::new();
        for (id, value) in edits {
            let f = self.fields.get(*id).ok_or_else(|| format!("Unbekanntes Feld {id}"))?;
            let bytes = f.enc.encode(value, &self.body()[f.span.clone()]).map_err(|e| format!("{}: {e}", f.path))?;
            if let Some(cell) = &f.sql {
                sql.push((cell.clone(), f.enc, value.clone()));
                continue;
            }
            if f.enc.fixed_size().is_some_and(|n| n != bytes.len()) {
                return Err(format!("{}: falsche Länge", f.path));
            }
            patches.push((f.span.clone(), bytes));
        }
        patches.sort_by(|a, b| b.0.start.cmp(&a.0.start));
        if patches.windows(2).any(|w| w[1].0.end > w[0].0.start) {
            return Err("Änderungen überschneiden sich".into());
        }
        let mut body = self.body().to_vec();
        for (span, bytes) in patches {
            body.splice(span, bytes);
        }
        if !sql.is_empty() {
            body = sqlite::apply(&body, &sql)?;
        }
        Ok(body)
    }

    /// Erzeugt die neue Datei und prüft sie, ohne etwas zu speichern.
    pub fn render(&self, edits: &[(usize, String)]) -> Result<(Vec<u8>, Vec<String>), String> {
        if edits.is_empty() {
            return Err("Keine Änderungen".into());
        }
        self.writable.clone()?;
        let new_body = self.apply(edits)?;
        let (new_file, warnings) = encode::rebuild(&self.original, &self.layers, &self.stages, new_body.clone())?;

        // Prüfung: Die neue Datei muss beim erneuten Lesen exakt die geänderten Daten ergeben.
        let check = Document::from_bytes(self.path.clone(), new_file.clone());
        let same_chain = check.layers.iter().map(Layer::label).eq(self.layers.iter().map(Layer::label)) && check.format == self.format;
        if !same_chain || check.body() != new_body.as_slice() {
            return Err("Prüfung fehlgeschlagen: Die neue Datei ergibt beim erneuten Lesen nicht die geänderten Daten. Es wurde nichts gespeichert.".into());
        }
        self.verify(edits, &check)?;
        Ok((new_file, warnings))
    }

    fn verify(&self, edits: &[(usize, String)], check: &Document) -> Result<(), String> {
        if check.fields.len() != self.parsed {
            return Err("Prüfung fehlgeschlagen: Die Struktur hat sich verändert. Es wurde nichts gespeichert.".into());
        }
        for (i, before) in self.fields.iter().enumerate() {
            let expected = match edits.iter().rev().find(|(id, _)| *id == i) {
                Some((_, v)) => before.enc.normalized(v, &self.body()[before.span.clone()])?,
                None => before.value.clone(),
            };
            let actual = if i < self.parsed {
                check.fields[i].value.clone()
            } else {
                check.body().get(before.span.clone()).map(|b| before.enc.display(b)).unwrap_or_default()
            };
            if actual != expected {
                return Err(format!("Prüfung fehlgeschlagen bei {}: erwartet „{expected}“, gelesen „{actual}“. Es wurde nichts gespeichert.", before.path));
            }
        }
        Ok(())
    }

    /// Prüfen, Backup anlegen, schreiben.
    pub fn save(&self, edits: &[(usize, String)]) -> Result<SaveOutcome, String> {
        if let Source::Registry { key, values } = &self.source {
            return self.save_registry(edits, key, values);
        }
        let (new_file, warnings) = self.render(edits)?;
        let current = std::fs::read(&self.path).map_err(|e| format!("Datei nicht lesbar: {e}"))?;
        if current != self.original {
            return Err("Die Datei wurde seit dem Öffnen verändert (läuft das Spiel noch?). Bitte neu öffnen.".into());
        }
        let backup = backup::create(&self.path, &self.original).map_err(|e| format!("Backup fehlgeschlagen, nichts gespeichert: {e}"))?;
        backup::write_atomic(&self.path, &new_file).map_err(|e| format!("Schreiben fehlgeschlagen: {e} (Backup: {})", backup.display()))?;
        Ok(SaveOutcome { backup, size: new_file.len(), warnings })
    }

    fn save_registry(&self, edits: &[(usize, String)], key: &str, old: &[(String, Kind, serde_json::Value)]) -> Result<SaveOutcome, String> {
        let (new_json, _) = self.render(edits)?;
        let (current, _) = playerprefs::read(key)?;
        if playerprefs::to_json(&current).as_bytes() != self.original.as_slice() {
            return Err("Die PlayerPrefs wurden seit dem Öffnen verändert (läuft das Spiel noch?). Bitte neu öffnen.".into());
        }
        let wanted = playerprefs::from_json(&new_json, old)?;
        let changed: Vec<_> = wanted.into_iter().filter(|w| !old.iter().any(|o| o.0 == w.0 && same_value(o, w))).collect();
        let backup = backup::create(&self.path, &self.original).map_err(|e| format!("Backup fehlgeschlagen, nichts gespeichert: {e}"))?;
        playerprefs::write(key, &changed).map_err(|e| format!("{e} (Backup: {})", backup.display()))?;

        let (after, _) = playerprefs::read(key)?;
        for w in &changed {
            if !after.iter().any(|a| a.0 == w.0 && same_value(a, w)) {
                return Err(format!("Prüfung nach dem Schreiben fehlgeschlagen bei {} (Backup: {})", w.0, backup.display()));
            }
        }
        Ok(SaveOutcome { backup, size: changed.len(), warnings: vec![format!("{} Registry-Werte geschrieben", changed.len())] })
    }
}

fn same_value(a: &(String, Kind, serde_json::Value), b: &(String, Kind, serde_json::Value)) -> bool {
    match a.1 {
        Kind::Int => a.2.as_i64() == b.2.as_i64(),
        Kind::Float => a.2.as_f64() == b.2.as_f64(),
        Kind::Text => a.2.as_str() == b.2.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::unreal::tests::sample_properties;
    use base64::Engine as _;
    use std::io::Write;

    fn doc(bytes: Vec<u8>) -> Document {
        Document::from_bytes(PathBuf::from("test.sav"), bytes)
    }

    fn set(d: &Document, path: &str, value: &str) -> Result<(Vec<u8>, Vec<String>), String> {
        let id = d.field_by_path(path).unwrap_or_else(|| panic!("{path} fehlt: {:?}", d.fields.iter().map(|f| &f.path).collect::<Vec<_>>()));
        d.render(&[(id, value.to_string())])
    }

    fn value(d: &Document, path: &str) -> String {
        d.fields[d.field_by_path(path).unwrap_or_else(|| panic!("{path} fehlt"))].value.clone()
    }

    #[test]
    fn edit_base64_gzip_json() {
        let json = br#"{"player": {"name": "Test", "gold": 100}, "level": 3}"#;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(json).unwrap();
        let file = base64::engine::general_purpose::STANDARD.encode(gz.finish().unwrap()) + "\n";
        let d = doc(file.into_bytes());
        assert_eq!(d.chain(), "Base64 → gzip → JSON");
        let (new_file, _) = set(&d, "player.gold", "99999").unwrap();
        let d2 = doc(new_file);
        assert_eq!(d2.chain(), "Base64 → gzip → JSON");
        assert_eq!(value(&d2, "player.gold"), "99999");
        assert_eq!(value(&d2, "player.name"), "Test");
    }

    #[test]
    fn edit_keeps_everything_else_byte_identical() {
        let src = b"[save]\n; Kommentar bleibt\nmoney=1500\nname=\"Lab\"\n".to_vec();
        let d = doc(src);
        let (new_file, _) = set(&d, "save.money", "2000000").unwrap();
        assert_eq!(new_file, b"[save]\n; Kommentar bleibt\nmoney=2000000\nname=\"Lab\"\n");
    }

    #[test]
    fn rejects_invalid_values() {
        let d = doc(br#"{"gold": 100, "alive": true}"#.to_vec());
        assert!(set(&d, "gold", "viel").is_err());
        assert!(set(&d, "alive", "vielleicht").is_err());
    }

    #[test]
    fn edit_unreal_in_zlib_chunks() {
        let mut body = Vec::new();
        for _ in 0..40 {
            body.extend_from_slice(&sample_properties());
        }
        // Kopf + zwei Blöcke mit Größenfeldern (komprimiert, unkomprimiert) wie bei UE-Paketen.
        let mut file = b"HEADER\x01\x02\x03\x00".to_vec();
        for chunk in body.chunks(body.len() / 2 + 1) {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(chunk).unwrap();
            let comp = e.finish().unwrap();
            file.extend_from_slice(&[0xC1, 0x83, 0x2A, 0x9E, 0, 0, 0, 0]);
            file.extend_from_slice(&(comp.len() as u64).to_le_bytes());
            file.extend_from_slice(&(chunk.len() as u64).to_le_bytes());
            file.extend_from_slice(&comp);
        }
        let d = doc(file);
        assert_eq!(d.format, Format::UnrealProperties, "{}", d.chain());
        let (new_file, warnings) = set(&d, "mNumItems#40", "123456").unwrap();
        let d2 = doc(new_file.clone());
        assert_eq!(value(&d2, "mNumItems#40"), "123456");
        assert_eq!(value(&d2, "mNumItems#1"), "250");
        assert!(warnings.iter().all(|w| !w.contains("keine Größenangabe")), "{warnings:?}");

        // Die Größenangabe des geänderten Blocks muss zur neuen komprimierten Länge passen.
        let streams = analyze::scan_zlib(&new_file);
        let last = streams.last().unwrap();
        let size_field = u64::from_le_bytes(new_file[last.offset - 16..last.offset - 8].try_into().unwrap());
        assert_eq!(size_field as usize, last.consumed);

        assert!(set(&d, "mHealth#3", "12.25").is_ok());
    }

    #[test]
    fn unchanged_file_is_reproduced_exactly() {
        let d = doc(br#"{"a": 1}"#.to_vec());
        let id = d.field_by_path("a").unwrap();
        let (same, _) = d.render(&[(id, "1".into())]).unwrap();
        assert_eq!(same, br#"{"a": 1}"#);
    }

    #[test]
    fn save_creates_backup_and_detects_external_changes() {
        let dir = std::env::temp_dir().join(format!("savedecoder-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("save.json");
        std::fs::write(&path, br#"{"gold": 100}"#).unwrap();

        let d = Document::open(&path).unwrap();
        let id = d.field_by_path("gold").unwrap();
        let out = d.save(&[(id, "500".into())]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), br#"{"gold": 500}"#);
        assert_eq!(std::fs::read(&out.backup).unwrap(), br#"{"gold": 100}"#);

        // Das alte Dokument darf nicht mehr speichern, weil sich die Datei geändert hat.
        assert!(d.save(&[(id, "700".into())]).is_err());
        let _ = std::fs::remove_dir_all(out.backup.parent().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn raw_position_in_unknown_binary() {
        let mut data = vec![0xA5u8; 300];
        data[100..104].copy_from_slice(&500i32.to_le_bytes());
        let mut d = doc(data);
        assert_eq!(d.format, Format::UnknownBinary);
        assert!(d.writable.is_err());
        let id = d.add_raw_field(100, FieldEnc::I32).unwrap();
        assert_eq!(d.fields[id].value, "500");
        let (new_file, _) = d.render(&[(id, "650".into())]).unwrap();
        assert_eq!(&new_file[100..104], &650i32.to_le_bytes());
        assert_eq!(new_file.len(), 300);
        assert!(d.add_raw_field(298, FieldEnc::I32).is_err());
    }

    #[test]
    fn raw_positions_refused_for_text_and_encrypted() {
        let mut t = doc(br#"{"a": 1}"#.to_vec());
        assert!(t.add_raw_field(0, FieldEnc::I8).is_err());
        let mut x: u64 = 7;
        let random: Vec<u8> = (0..4096).map(|_| { x = x.wrapping_mul(6364136223846793005).wrapping_add(1); (x >> 56) as u8 }).collect();
        let mut e = doc(random);
        assert_eq!(e.format, Format::Encrypted);
        assert!(e.add_raw_field(0, FieldEnc::I32).is_err());
        assert!(e.writable.is_err());
    }

    #[test]
    fn edit_xml() {
        let d = doc(b"<Save><Gold>100</Gold><Name>A &amp; B</Name></Save>".to_vec());
        let (new_file, _) = set(&d, "Save.Name", "X < Y").unwrap();
        assert_eq!(new_file, b"<Save><Gold>100</Gold><Name>X &lt; Y</Name></Save>");
    }

    #[test]
    fn edit_binary_formatter_string_and_number() {
        let d = doc(crate::edit::nrbf::tests::sample());
        assert_eq!(d.format, Format::DotNetBinaryFormatter);
        let gold = d.field_by_path("SaveData #1.Gold").unwrap();
        let name = d.field_by_path("SaveData #1.name").unwrap();
        let (new_file, _) = d.render(&[(gold, "99999".into()), (name, "Ein viel längerer Name".into())]).unwrap();
        let d2 = doc(new_file);
        assert_eq!(value(&d2, "SaveData #1.Gold"), "99999");
        assert_eq!(value(&d2, "SaveData #1.name"), "Ein viel längerer Name");
        assert_eq!(value(&d2, "SaveData #1.speed"), "2.5");
    }

    #[test]
    fn edit_ruby_marshal_changes_fixnum_length() {
        let mut b = vec![4, 8, b'{', 6, b'"', 9];
        b.extend_from_slice(b"gold");
        b.extend_from_slice(&[b'i', 0x69]); // 100
        let d = doc(b);
        let (new_file, _) = set(&d, "[0].gold", "1000000").unwrap();
        assert_eq!(value(&doc(new_file), "[0].gold"), "1000000");
    }

    #[test]
    fn edit_sqlite_cell() {
        let d = doc(crate::edit::sqlite::tests::sample_db());
        assert_eq!(d.format, Format::Sqlite);
        let (new_file, _) = set(&d, "player[1].speed", "7.25").unwrap();
        assert_eq!(value(&doc(new_file), "player[1].speed"), "7.25");
    }

    #[test]
    fn edit_json_inside_zip() {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        w.start_file("meta.txt", opts).unwrap();
        w.write_all(b"v1").unwrap();
        w.start_file("save.json", opts).unwrap();
        w.write_all(br#"{"gold": 100, "padding": "xxxxxxxxxxxxxxxxxxxxxxxx"}"#).unwrap();
        let file = w.finish().unwrap().into_inner();
        let d = doc(file);
        assert!(d.chain().starts_with("zip[save.json"), "{}", d.chain());
        let (new_file, _) = set(&d, "gold", "777").unwrap();
        let d2 = doc(new_file.clone());
        assert_eq!(value(&d2, "gold"), "777");
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(new_file)).unwrap();
        let mut meta = String::new();
        std::io::Read::read_to_string(&mut z.by_name("meta.txt").unwrap(), &mut meta).unwrap();
        assert_eq!(meta, "v1");
    }
}
