//! Spielstände anzeigen, bearbeiten und sicher zurückschreiben.
//!
//! Prinzip: Jeder bearbeitbare Wert ist ein [`Field`] mit seiner Byte-Position im entpackten
//! Inhalt. Eine Änderung ersetzt nur genau diese Bytes; alles andere bleibt Byte für Byte
//! erhalten. Danach werden die erkannten Schichten (gzip, Base64 …) rückwärts angewendet,
//! das Ergebnis erneut gelesen und geprüft – erst dann wird mit Backup gespeichert.
//! Ausnahmen: SQLite-Zellen (über SQL geändert) und Unity PlayerPrefs (Registry).

pub mod backup;
pub mod diff;
mod doc;
mod encode;
mod marshal;
mod nrbf;
mod pickle;
pub mod playerprefs;
mod sqlite;
mod text;
mod unreal;
mod xml;

pub use doc::{Document, SaveOutcome};

use std::ops::Range;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Object,
    Array,
    String,
    Number,
    Bool,
    Null,
    Other,
}

/// Knoten im angezeigten Baum. Bearbeitbare Werte verweisen über `field` auf ein [`Field`].
#[derive(Debug, Clone, Serialize)]
pub struct Node {
    pub key: String,
    pub path: String,
    pub kind: NodeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Node>,
}

impl Node {
    pub(crate) fn container(key: impl Into<String>, path: impl Into<String>, kind: NodeKind) -> Self {
        Node { key: key.into(), path: path.into(), kind, value: None, field: None, children: Vec::new() }
    }

    /// Nur anzeigen, nicht bearbeitbar.
    pub(crate) fn readonly(key: impl Into<String>, kind: NodeKind, value: impl Into<String>) -> Self {
        Node { key: key.into(), path: String::new(), kind, value: Some(value.into()), field: None, children: Vec::new() }
    }
}

pub(crate) fn child_path(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_string()
    } else if key.starts_with('[') {
        format!("{parent}{key}")
    } else {
        format!("{parent}.{key}")
    }
}

/// Abschluss für Formate, deren Baum von unten nach oben entsteht: Felder ohne Knoten
/// (z. B. Strings, die zu Schlüsseln wurden) entfernen und Pfade vergeben.
pub(crate) fn finalize(root: &mut Node, fields: &mut Vec<Field>) {
    fn collect(n: &Node, used: &mut Vec<bool>) {
        if let Some(id) = n.field {
            used[id] = true;
        }
        n.children.iter().for_each(|c| collect(c, used));
    }
    fn remap(n: &mut Node, map: &[usize]) {
        if let Some(id) = n.field {
            n.field = Some(map[id]);
        }
        n.children.iter_mut().for_each(|c| remap(c, map));
    }
    let mut used = vec![false; fields.len()];
    collect(root, &mut used);
    let mut map = vec![usize::MAX; fields.len()];
    let mut kept = Vec::with_capacity(fields.len());
    for (i, f) in std::mem::take(fields).into_iter().enumerate() {
        if used[i] {
            map[i] = kept.len();
            kept.push(f);
        }
    }
    *fields = kept;
    remap(root, &map);
    finalize_paths(root, "", fields);
}

/// Pfade vergeben und doppelte Geschwister-Schlüssel eindeutig machen.
pub(crate) fn finalize_paths(node: &mut Node, path: &str, fields: &mut [Field]) {
    node.path = path.to_string();
    if let Some(id) = node.field {
        fields[id].path = path.to_string();
    }
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for c in &mut node.children {
        let n = seen.entry(c.key.clone()).or_default();
        *n += 1;
        let key = if *n > 1 { format!("{}#{}", c.key, n) } else { c.key.clone() };
        finalize_paths(c, &child_path(path, &key), fields);
    }
}

/// Wie ein Wert in den Bytes kodiert ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldEnc {
    /// Inhalt eines Strings in Anführungszeichen (JSON-Escaping).
    JsonString,
    /// Zahl als Text.
    Number,
    /// `true` / `false` als Text.
    Bool,
    /// Rest einer Zeile (z. B. INI-Wert ohne Anführungszeichen).
    RawLine,
    /// XML-Text oder -Attributwert (mit Entity-Escaping).
    XmlText,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    /// Double in Big-Endian (Python Pickle).
    F64Be,
    /// Ein Byte 0/1.
    Bool8,
    /// Bit 0x10 in einem Flag-Byte (Unreal 5.4+ BoolProperty); übrige Bits bleiben erhalten.
    BoolFlag,
    /// .NET: 7-Bit-Längenpräfix + UTF-8.
    LpString,
    /// Ruby Marshal: Fixnum mit variabler Länge.
    RubyFixnum,
    /// Ruby Marshal: Länge (Fixnum) + Bytes, für Strings.
    RubyString,
    /// Ruby Marshal: Länge (Fixnum) + Zahl als Text.
    RubyFloat,
    /// Ruby Marshal: `T` / `F`.
    RubyBool,
    /// Python Pickle: Opcode NEWTRUE / NEWFALSE.
    PickleBool,
    /// Python Pickle: Unicode-String samt Opcode und Längenangabe.
    PickleStr,
    /// SQLite-Zelle (Ganzzahl / Kommazahl / Text) – wird per SQL geändert.
    SqlInt,
    SqlReal,
    SqlText,
}

/// Ort einer SQLite-Zelle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlCell {
    pub table: String,
    pub rowid: i64,
    pub column: String,
}

impl FieldEnc {
    pub fn fixed_size(self) -> Option<usize> {
        use FieldEnc::*;
        match self {
            I8 | U8 | Bool8 | BoolFlag | RubyBool | PickleBool => Some(1),
            I16 | U16 => Some(2),
            I32 | U32 | F32 => Some(4),
            I64 | U64 | F64 | F64Be => Some(8),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        use FieldEnc::*;
        match self {
            JsonString | XmlText | LpString | RubyString | PickleStr | SqlText => "Text",
            Number | SqlInt | SqlReal | RubyFixnum | RubyFloat => "Zahl",
            Bool | Bool8 | BoolFlag | RubyBool | PickleBool => "Ja/Nein",
            RawLine => "Rohtext",
            I8 => "int8",
            U8 => "uint8",
            I16 => "int16",
            U16 => "uint16",
            I32 => "int32",
            U32 => "uint32",
            I64 => "int64",
            U64 => "uint64",
            F32 => "float",
            F64 | F64Be => "double",
        }
    }

    /// Typname für frei gewählte Positionen (`@0x10:int32`).
    pub fn from_type_name(name: &str) -> Option<Self> {
        use FieldEnc::*;
        Some(match name.to_ascii_lowercase().as_str() {
            "int8" | "i8" | "sbyte" => I8,
            "uint8" | "u8" | "byte" => U8,
            "int16" | "i16" | "short" => I16,
            "uint16" | "u16" | "ushort" => U16,
            "int32" | "i32" | "int" => I32,
            "uint32" | "u32" | "uint" => U32,
            "int64" | "i64" | "long" => I64,
            "uint64" | "u64" | "ulong" => U64,
            "float" | "f32" | "single" => F32,
            "double" | "f64" => F64,
            "bool" | "bool8" => Bool8,
            _ => return None,
        })
    }

    pub(crate) fn kind(self) -> NodeKind {
        use FieldEnc::*;
        match self {
            JsonString | RawLine | XmlText | LpString | RubyString | PickleStr | SqlText => NodeKind::String,
            Bool | Bool8 | BoolFlag | RubyBool | PickleBool => NodeKind::Bool,
            _ => NodeKind::Number,
        }
    }

    /// Eingabe des Nutzers in Bytes umwandeln; `old` sind die bisherigen Bytes des Felds.
    pub(crate) fn encode(self, input: &str, old: &[u8]) -> Result<Vec<u8>, String> {
        use FieldEnc::*;
        let t = input.trim();
        let bad = |what: &str| format!("„{t}“ ist kein gültiger Wert ({what})");
        let bool_of = |s: &str| match s.to_ascii_lowercase().as_str() {
            "true" | "1" | "ja" => Some(true),
            "false" | "0" | "nein" => Some(false),
            _ => None,
        };
        let float = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite());
        Ok(match self {
            JsonString => {
                let quoted = serde_json::to_string(input).map_err(|e| e.to_string())?;
                quoted[1..quoted.len() - 1].as_bytes().to_vec()
            }
            Number => {
                serde_json::from_str::<serde_json::Number>(t).map_err(|_| bad("Zahl"))?;
                t.as_bytes().to_vec()
            }
            Bool => {
                let b = bool_of(t).ok_or_else(|| bad("true/false"))?;
                (if b { "true" } else { "false" }).as_bytes().to_vec()
            }
            RawLine => {
                if t.contains(['\n', '\r']) {
                    return Err("Zeilenumbrüche sind hier nicht erlaubt".into());
                }
                t.as_bytes().to_vec()
            }
            XmlText => xml::escape(input).into_bytes(),
            I8 => t.parse::<i8>().map_err(|_| bad("int8"))?.to_le_bytes().to_vec(),
            U8 => t.parse::<u8>().map_err(|_| bad("0–255"))?.to_le_bytes().to_vec(),
            I16 => t.parse::<i16>().map_err(|_| bad("int16"))?.to_le_bytes().to_vec(),
            U16 => t.parse::<u16>().map_err(|_| bad("uint16"))?.to_le_bytes().to_vec(),
            I32 => t.parse::<i32>().map_err(|_| bad("int32"))?.to_le_bytes().to_vec(),
            U32 => t.parse::<u32>().map_err(|_| bad("uint32"))?.to_le_bytes().to_vec(),
            I64 => t.parse::<i64>().map_err(|_| bad("int64"))?.to_le_bytes().to_vec(),
            U64 => t.parse::<u64>().map_err(|_| bad("uint64"))?.to_le_bytes().to_vec(),
            F32 => (float(t).ok_or_else(|| bad("Kommazahl"))? as f32).to_le_bytes().to_vec(),
            F64 => float(t).ok_or_else(|| bad("Kommazahl"))?.to_le_bytes().to_vec(),
            F64Be => float(t).ok_or_else(|| bad("Kommazahl"))?.to_be_bytes().to_vec(),
            Bool8 => vec![u8::from(bool_of(t).ok_or_else(|| bad("true/false"))?)],
            BoolFlag => {
                let set = bool_of(t).ok_or_else(|| bad("true/false"))?;
                let rest = old.first().copied().unwrap_or(0) & !0x10;
                vec![if set { rest | 0x10 } else { rest }]
            }
            LpString => nrbf::encode_lp_string(input),
            RubyFixnum => {
                let v = t.parse::<i64>().map_err(|_| bad("Ganzzahl"))?;
                if !(-(1 << 30)..(1 << 30)).contains(&v) {
                    return Err(bad("Ganzzahl zwischen −1073741824 und 1073741823"));
                }
                marshal::encode_fixnum(v)
            }
            RubyString => marshal::encode_bytes(input.as_bytes()),
            RubyFloat => {
                let v = float(t).ok_or_else(|| bad("Kommazahl"))?;
                marshal::encode_bytes(marshal::float_text(v).as_bytes())
            }
            RubyBool => vec![if bool_of(t).ok_or_else(|| bad("true/false"))? { b'T' } else { b'F' }],
            PickleBool => vec![if bool_of(t).ok_or_else(|| bad("true/false"))? { 0x88 } else { 0x89 }],
            PickleStr => pickle::encode_str(input),
            SqlInt => t.parse::<i64>().map_err(|_| bad("Ganzzahl"))?.to_string().into_bytes(),
            SqlReal => float(t).ok_or_else(|| bad("Kommazahl"))?.to_string().into_bytes(),
            SqlText => input.as_bytes().to_vec(),
        })
    }

    /// Anzeige eines kodierten Werts.
    pub(crate) fn display(self, b: &[u8]) -> String {
        use FieldEnc::*;
        fn arr<const N: usize>(b: &[u8]) -> [u8; N] {
            let mut a = [0u8; N];
            a.copy_from_slice(&b[..N]);
            a
        }
        match self {
            I8 => (b[0] as i8).to_string(),
            U8 => b[0].to_string(),
            I16 => i16::from_le_bytes(arr(b)).to_string(),
            U16 => u16::from_le_bytes(arr(b)).to_string(),
            I32 => i32::from_le_bytes(arr(b)).to_string(),
            U32 => u32::from_le_bytes(arr(b)).to_string(),
            I64 => i64::from_le_bytes(arr(b)).to_string(),
            U64 => u64::from_le_bytes(arr(b)).to_string(),
            F32 => f32::from_le_bytes(arr(b)).to_string(),
            F64 => f64::from_le_bytes(arr(b)).to_string(),
            F64Be => f64::from_be_bytes(arr(b)).to_string(),
            Bool8 => (b[0] != 0).to_string(),
            BoolFlag => (b[0] & 0x10 != 0).to_string(),
            RubyBool => (b[0] == b'T').to_string(),
            PickleBool => (b[0] == 0x88).to_string(),
            LpString => nrbf::decode_lp_string(b).unwrap_or_default(),
            RubyFixnum => marshal::decode_fixnum(b).map(|v| v.to_string()).unwrap_or_default(),
            RubyString | RubyFloat => marshal::decode_bytes(b).map(|v| String::from_utf8_lossy(v).into_owned()).unwrap_or_default(),
            PickleStr => pickle::decode_str(b).unwrap_or_default(),
            XmlText => xml::unescape(&String::from_utf8_lossy(b)).unwrap_or_default(),
            _ => String::from_utf8_lossy(b).into_owned(),
        }
    }

    /// Wie der Wert nach dem Speichern beim erneuten Lesen aussehen muss.
    pub(crate) fn normalized(self, input: &str, old: &[u8]) -> Result<String, String> {
        use FieldEnc::*;
        let bytes = self.encode(input, old)?;
        Ok(match self {
            JsonString | XmlText | LpString | RubyString | PickleStr | SqlText => input.to_string(),
            Number | Bool | RawLine | SqlInt | SqlReal => String::from_utf8_lossy(&bytes).into_owned(),
            _ => self.display(&bytes),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Field {
    #[serde(skip)]
    pub span: Range<usize>,
    pub enc: FieldEnc,
    pub path: String,
    pub value: String,
    /// Nur bei SQLite: welche Zelle (dann ist `span` leer).
    #[serde(skip)]
    pub sql: Option<SqlCell>,
}

impl Field {
    pub(crate) fn bytes(span: Range<usize>, enc: FieldEnc, path: impl Into<String>, value: impl Into<String>) -> Self {
        Field { span, enc, path: path.into(), value: value.into(), sql: None }
    }
}

/// Legt ein Feld an und liefert den passenden Baumknoten.
pub(crate) fn leaf(fields: &mut Vec<Field>, key: impl Into<String>, span: Range<usize>, enc: FieldEnc, value: String) -> Node {
    let id = fields.len();
    fields.push(Field::bytes(span, enc, String::new(), value.clone()));
    Node { key: key.into(), path: String::new(), kind: enc.kind(), value: Some(value), field: Some(id), children: Vec::new() }
}
