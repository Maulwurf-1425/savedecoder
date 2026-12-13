//! Zwei Spielstände vergleichen – strukturiert (Feld für Feld) oder auf Byte-Ebene –
//! und Werte über ihre Änderung finden („vorher 500 Gold, jetzt 650“).

use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;

use super::{Document, FieldEnc};

const MAX_CHANGES: usize = 5000;
const MAX_REGIONS: usize = 2000;
const MAX_HITS: usize = 500;

#[derive(Debug, Clone, Serialize)]
pub struct FieldChange {
    pub path: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ByteRegion {
    pub offset: usize,
    pub len: usize,
    pub old_hex: String,
    pub new_hex: String,
    /// Lesart der 4 Bytes ab dem auf 4 ausgerichteten Anfang: (alt, neu).
    pub as_i32: Option<(i32, i32)>,
    pub as_f32: Option<(f32, f32)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffResult {
    pub a_chain: String,
    pub b_chain: String,
    pub structured: bool,
    pub changes: Vec<FieldChange>,
    pub regions: Vec<ByteRegion>,
    pub truncated: bool,
    pub notes: Vec<String>,
}

pub fn diff_files(a: &Path, b: &Path) -> Result<DiffResult, String> {
    let da = Document::open(a).map_err(|e| format!("{}: {e}", a.display()))?;
    let db = Document::open(b).map_err(|e| format!("{}: {e}", b.display()))?;
    Ok(diff_documents(&da, &db))
}

pub fn diff_documents(da: &Document, db: &Document) -> DiffResult {
    let mut res = DiffResult {
        a_chain: da.chain(),
        b_chain: db.chain(),
        structured: false,
        changes: Vec::new(),
        regions: Vec::new(),
        truncated: false,
        notes: Vec::new(),
    };
    if res.a_chain != res.b_chain {
        res.notes.push("Die Dateien sind unterschiedlich aufgebaut – der Vergleich ist nur bedingt aussagekräftig".into());
    }

    if !da.fields.is_empty() && !db.fields.is_empty() {
        res.structured = true;
        let old: HashMap<&str, &str> = da.fields.iter().map(|f| (f.path.as_str(), f.value.as_str())).collect();
        let new: HashMap<&str, &str> = db.fields.iter().map(|f| (f.path.as_str(), f.value.as_str())).collect();
        for f in &db.fields {
            match old.get(f.path.as_str()) {
                Some(v) if *v == f.value => {}
                v => res.changes.push(FieldChange { path: f.path.clone(), old: v.map(|s| s.to_string()), new: Some(f.value.clone()) }),
            }
        }
        for f in &da.fields {
            if !new.contains_key(f.path.as_str()) {
                res.changes.push(FieldChange { path: f.path.clone(), old: Some(f.value.clone()), new: None });
            }
        }
        if res.changes.len() > MAX_CHANGES {
            res.changes.truncate(MAX_CHANGES);
            res.truncated = true;
        }
        if da.fields.first().is_some_and(|f| f.path.contains('#')) {
            res.notes.push("Unreal-Werte werden über Name und Reihenfolge zugeordnet; kommen Objekte hinzu oder fallen weg, verschiebt sich die Nummerierung".into());
        }
        return res;
    }

    let (x, y) = (da.body(), db.body());
    if x.len() != y.len() {
        res.notes.push(format!(
            "Unterschiedliche Länge ({} vs. {} Bytes) – ab der ersten Verschiebung ist der Bytevergleich wenig aussagekräftig; die Wertsuche ist hier hilfreicher",
            x.len(),
            y.len()
        ));
    }
    let n = x.len().min(y.len());
    let mut i = 0;
    while i < n {
        if x[i] == y[i] {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i + 1;
        // Bereiche mit kleinen Lücken (< 4 gleiche Bytes) zusammenfassen.
        while end < n && (x[end] != y[end] || (end + 4 <= n && (end..end + 4).any(|k| x[k] != y[k]))) {
            end += 1;
        }
        if res.regions.len() >= MAX_REGIONS {
            res.truncated = true;
            break;
        }
        let aligned = start - start % 4;
        let word = |b: &[u8]| -> Option<[u8; 4]> { b.get(aligned..aligned + 4).and_then(|s| s.try_into().ok()) };
        let (wa, wb) = (word(x), word(y));
        let shown = (end - start).min(16);
        res.regions.push(ByteRegion {
            offset: start,
            len: end - start,
            old_hex: hex(&x[start..start + shown]),
            new_hex: hex(&y[start..start + shown]),
            as_i32: wa.zip(wb).map(|(a, b)| (i32::from_le_bytes(a), i32::from_le_bytes(b))),
            as_f32: wa.zip(wb).map(|(a, b)| (f32::from_le_bytes(a), f32::from_le_bytes(b))),
        });
        i = end;
    }
    res
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, Serialize)]
pub struct ValueHit {
    pub offset: usize,
    pub kind: &'static str,
    pub old: String,
    pub new: String,
    /// Bekanntes Feld an dieser Stelle (falls die Datei strukturiert gelesen wurde).
    pub field: Option<String>,
}

/// Sucht Stellen, an denen in A der Wert `old` und an derselben Stelle in B der Wert `new` steht.
pub fn find_value(a: &Path, b: &Path, old: &str, new: &str) -> Result<Vec<ValueHit>, String> {
    let da = Document::open(a).map_err(|e| format!("{}: {e}", a.display()))?;
    let db = Document::open(b).map_err(|e| format!("{}: {e}", b.display()))?;
    let parse = |s: &str| s.trim().replace(',', ".").parse::<f64>().map_err(|_| format!("„{s}“ ist keine Zahl"));
    let (old_v, new_v) = (parse(old)?, parse(new)?);
    Ok(find_value_in(&da, &db, old_v, new_v))
}

pub fn find_value_in(da: &Document, db: &Document, old: f64, new: f64) -> Vec<ValueHit> {
    let (x, y) = (da.body(), db.body());
    let n = x.len().min(y.len());
    let mut hits = Vec::new();
    let field_at = |off: usize| da.fields.iter().find(|f| f.span.contains(&off)).map(|f| f.path.clone());

    // Ganzzahlen: exakte Byte-Muster.
    if old.fract() == 0.0 && new.fract() == 0.0 {
        let ints: [(&'static str, FieldEnc, Option<Vec<u8>>, Option<Vec<u8>>); 4] = [
            ("int32", FieldEnc::I32, int_bytes::<i32>(old), int_bytes::<i32>(new)),
            ("int64", FieldEnc::I64, int_bytes::<i64>(old), int_bytes::<i64>(new)),
            ("int16", FieldEnc::I16, int_bytes::<i16>(old), int_bytes::<i16>(new)),
            ("uint32", FieldEnc::U32, int_bytes::<u32>(old), int_bytes::<u32>(new)),
        ];
        for (kind, enc, ob, nb) in ints {
            let (Some(ob), Some(nb)) = (ob, nb) else { continue };
            for off in memchr::memmem::find_iter(&x[..n], &ob) {
                if y.get(off..off + nb.len()) == Some(nb.as_slice()) && !hits.iter().any(|h: &ValueHit| h.offset == off) {
                    hits.push(ValueHit { offset: off, kind, old: enc.display(&ob), new: enc.display(&nb), field: field_at(off) });
                }
                if hits.len() >= MAX_HITS {
                    return hits;
                }
            }
        }
    }

    // Kommazahlen: mit Toleranz, weil Spiele selten exakt runde Werte speichern.
    let close = |v: f64, target: f64| (v - target).abs() <= (target.abs() * 1e-4).max(1e-3);
    for off in 0..n.saturating_sub(3) {
        let a = f32::from_le_bytes(x[off..off + 4].try_into().expect("4 Bytes"));
        let b = f32::from_le_bytes(y[off..off + 4].try_into().expect("4 Bytes"));
        if close(f64::from(a), old) && close(f64::from(b), new) && !hits.iter().any(|h| h.offset == off) {
            hits.push(ValueHit { offset: off, kind: "float", old: a.to_string(), new: b.to_string(), field: field_at(off) });
            if hits.len() >= MAX_HITS {
                return hits;
            }
        }
    }
    for off in 0..n.saturating_sub(7) {
        let a = f64::from_le_bytes(x[off..off + 8].try_into().expect("8 Bytes"));
        let b = f64::from_le_bytes(y[off..off + 8].try_into().expect("8 Bytes"));
        if close(a, old) && close(b, new) && !hits.iter().any(|h| h.offset == off) {
            hits.push(ValueHit { offset: off, kind: "double", old: a.to_string(), new: b.to_string(), field: field_at(off) });
            if hits.len() >= MAX_HITS {
                return hits;
            }
        }
    }

    // Textformate: Zahl als Text an derselben Feldposition.
    if hits.is_empty() && !da.fields.is_empty() {
        let fmt = |v: f64| if v.fract() == 0.0 { format!("{v:.0}") } else { v.to_string() };
        let new_by_path: HashMap<&str, &str> = db.fields.iter().map(|f| (f.path.as_str(), f.value.as_str())).collect();
        for f in &da.fields {
            if f.value == fmt(old) && new_by_path.get(f.path.as_str()) == Some(&fmt(new).as_str()) {
                hits.push(ValueHit { offset: f.span.start, kind: "Text", old: f.value.clone(), new: fmt(new), field: Some(f.path.clone()) });
            }
        }
    }
    hits.sort_by_key(|h| h.offset);
    hits
}

trait LeBytes: Sized {
    fn from_f64(v: f64) -> Option<Self>;
    fn le(self) -> Vec<u8>;
}

macro_rules! le_bytes {
    ($($t:ty),*) => {$(
        impl LeBytes for $t {
            fn from_f64(v: f64) -> Option<Self> {
                (v >= <$t>::MIN as f64 && v <= <$t>::MAX as f64).then(|| v as $t)
            }
            fn le(self) -> Vec<u8> {
                self.to_le_bytes().to_vec()
            }
        }
    )*};
}
le_bytes!(i16, i32, i64, u32);

fn int_bytes<T: LeBytes>(v: f64) -> Option<Vec<u8>> {
    T::from_f64(v).map(LeBytes::le)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn doc(b: &[u8]) -> Document {
        Document::from_bytes(PathBuf::from("x"), b.to_vec())
    }

    #[test]
    fn structured_diff() {
        let r = diff_documents(&doc(br#"{"gold": 500, "name": "A"}"#), &doc(br#"{"gold": 650, "name": "A", "xp": 1}"#));
        assert!(r.structured);
        let paths: Vec<&str> = r.changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["gold", "xp"]);
    }

    #[test]
    fn finds_binary_value_change() {
        let mut a = vec![0xEEu8; 64];
        let mut b = a.clone();
        a[20..24].copy_from_slice(&500i32.to_le_bytes());
        b[20..24].copy_from_slice(&650i32.to_le_bytes());
        a[40..44].copy_from_slice(&1.5f32.to_le_bytes());
        b[40..44].copy_from_slice(&99.25f32.to_le_bytes());
        let (da, db) = (doc(&a), doc(&b));
        let ints = find_value_in(&da, &db, 500.0, 650.0);
        assert_eq!((ints[0].offset, ints[0].kind), (20, "int32"));
        let floats = find_value_in(&da, &db, 1.5, 99.25);
        assert_eq!((floats[0].offset, floats[0].kind), (40, "float"));
        assert_eq!(diff_documents(&da, &db).regions.len(), 2);
    }
}
