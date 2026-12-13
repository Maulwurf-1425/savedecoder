//! Generischer Scanner für Unreal-Property-Tags in beiden Engine-Varianten:
//!
//! ```text
//! bis UE 5.3: FString Name, FString Typ, int32 Größe, int32 ArrayIndex,
//!             [BoolProperty: uint8 Wert], uint8 HatGuid, [16 Byte Guid], Wert
//! ab UE 5.4:  FString Name, FString Typ, int32 Anzahl Typparameter (0), int32 Größe,
//!             uint8 Flags, [Flags&1: int32 ArrayIndex], [Flags&2: 16 Byte Guid], Wert
//!             (BoolProperty: Größe 0, Wert ist Flag-Bit 0x10)
//! ```
//!
//! Erfasst werden nur Skalare fester Größe (Zahlen, Ja/Nein). Diese lassen sich ändern,
//! ohne dass sich Längenangaben irgendwo in der Datei ändern.

use std::collections::BTreeMap;

use super::{Field, FieldEnc, Node, NodeKind};

const MAX_FIELDS: usize = 100_000;

const SCALARS: &[(&str, usize, FieldEnc)] = &[
    ("IntProperty", 4, FieldEnc::I32),
    ("Int64Property", 8, FieldEnc::I64),
    ("UInt32Property", 4, FieldEnc::U32),
    ("UInt64Property", 8, FieldEnc::U64),
    ("Int16Property", 2, FieldEnc::I16),
    ("UInt16Property", 2, FieldEnc::U16),
    ("Int8Property", 1, FieldEnc::I8),
    ("FloatProperty", 4, FieldEnc::F32),
    ("DoubleProperty", 8, FieldEnc::F64),
    ("BoolProperty", 0, FieldEnc::Bool8),
];

struct Hit {
    name: String,
    index: i32,
    offset: usize,
    enc: FieldEnc,
}

fn i32_at(b: &[u8], p: usize) -> Option<i32> {
    Some(i32::from_le_bytes(b.get(p..p + 4)?.try_into().ok()?))
}

/// Liest den FString-Namen, der direkt vor `pos` endet.
fn name_before(b: &[u8], pos: usize) -> Option<String> {
    if pos == 0 || b[pos - 1] != 0 {
        return None;
    }
    for len in 2..=128usize {
        let start = pos.checked_sub(len + 4)?;
        if i32_at(b, start) == Some(len as i32) {
            let name = &b[start + 4..pos - 1];
            if name.iter().all(|c| (0x20..0x7F).contains(c)) {
                return Some(String::from_utf8_lossy(name).into_owned());
            }
        }
    }
    None
}

/// Tag bis UE 5.3. Liefert (ArrayIndex, Position des Werts, Kodierung).
fn legacy_tag(b: &[u8], p: usize, size: usize, enc: FieldEnc) -> Option<(i32, usize, FieldEnc)> {
    let (tag_size, index) = (i32_at(b, p)?, i32_at(b, p + 4)?);
    if tag_size != size as i32 || !(0..=100_000).contains(&index) {
        return None;
    }
    let p = p + 8;
    if enc == FieldEnc::Bool8 {
        let (value, guid) = (*b.get(p)?, *b.get(p + 1)?);
        return (value <= 1 && guid <= 1).then_some((index, p, enc));
    }
    let guid = *b.get(p)?;
    (guid <= 1).then(|| (index, p + 1 + usize::from(guid) * 16, enc))
}

const FLAG_ARRAY_INDEX: u8 = 0x01;
const FLAG_GUID: u8 = 0x02;
const FLAG_BOOL_TRUE: u8 = 0x10;

/// Tag ab UE 5.4. Tags mit Erweiterungen (Flag 0x04) oder übersprungenem Wert (0x08) werden ausgelassen.
fn ue54_tag(b: &[u8], p: usize, size: usize, enc: FieldEnc) -> Option<(i32, usize, FieldEnc)> {
    let (params, tag_size, flags) = (i32_at(b, p)?, i32_at(b, p + 4)?, *b.get(p + 8)?);
    if params != 0 || tag_size != size as i32 || flags & !(FLAG_ARRAY_INDEX | FLAG_GUID | FLAG_BOOL_TRUE) != 0 {
        return None;
    }
    if enc == FieldEnc::Bool8 {
        // Der Wert ist ein Bit im Flag-Byte.
        return Some((0, p + 8, FieldEnc::BoolFlag));
    }
    if flags & FLAG_BOOL_TRUE != 0 {
        return None;
    }
    let mut q = p + 9;
    let mut index = 0;
    if flags & FLAG_ARRAY_INDEX != 0 {
        index = i32_at(b, q)?;
        if !(0..=100_000).contains(&index) {
            return None;
        }
        q += 4;
    }
    if flags & FLAG_GUID != 0 {
        q += 16;
    }
    Some((index, q, enc))
}

pub(crate) fn scan(body: &[u8]) -> (Node, Vec<Field>, Vec<String>) {
    let mut hits = Vec::new();
    for &(type_name, size, enc) in SCALARS {
        let mut pattern = ((type_name.len() + 1) as i32).to_le_bytes().to_vec();
        pattern.extend_from_slice(type_name.as_bytes());
        pattern.push(0);
        for pos in memchr::memmem::find_iter(body, &pattern) {
            let Some(name) = name_before(body, pos) else { continue };
            let p = pos + pattern.len();
            let Some((index, offset, enc)) = legacy_tag(body, p, size, enc).or_else(|| ue54_tag(body, p, size, enc)) else {
                continue;
            };
            if offset + enc.fixed_size().unwrap_or(1) > body.len() {
                continue;
            }
            hits.push(Hit { name, index, offset, enc });
        }
    }
    hits.sort_by_key(|h| h.offset);

    let mut warnings = Vec::new();
    if hits.len() > MAX_FIELDS {
        warnings.push(format!("{} Werte gefunden, angezeigt werden die ersten {MAX_FIELDS}", hits.len()));
        hits.truncate(MAX_FIELDS);
    }

    // Nach Property-Namen gruppieren; Reihenfolge der Felder bleibt die Dateireihenfolge.
    let mut fields = Vec::with_capacity(hits.len());
    let mut groups: BTreeMap<String, Vec<Node>> = BTreeMap::new();
    for h in hits {
        let group = groups.entry(h.name.clone()).or_default();
        let width = h.enc.fixed_size().unwrap_or(1);
        let value = h.enc.display(&body[h.offset..h.offset + width]);
        let suffix = if h.index > 0 { format!("[{}]", h.index) } else { String::new() };
        let key = format!("@0x{:X}{suffix}", h.offset);
        let path = format!("{}#{}", h.name, group.len() + 1);
        let id = fields.len();
        fields.push(Field::bytes(h.offset..h.offset + width, h.enc, path.clone(), value.clone()));
        group.push(Node { key, path, kind: h.enc.kind(), value: Some(value), field: Some(id), children: Vec::new() });
    }
    let mut root = Node::container("(Unreal-Properties)", "", NodeKind::Object);
    for (name, children) in groups {
        let mut node = Node::container(format!("{name} ({})", children.len()), name, NodeKind::Array);
        node.children = children;
        root.children.push(node);
    }
    (root, fields, warnings)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn fstring(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&((s.len() + 1) as i32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }

    /// Kleiner künstlicher Property-Block (auch für andere Tests).
    pub(crate) fn sample_properties() -> Vec<u8> {
        let mut b = Vec::new();
        fstring(&mut b, "mNumItems");
        fstring(&mut b, "IntProperty");
        b.extend_from_slice(&4i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.push(0);
        b.extend_from_slice(&250i32.to_le_bytes());
        fstring(&mut b, "mHealth");
        fstring(&mut b, "FloatProperty");
        b.extend_from_slice(&4i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.push(0);
        b.extend_from_slice(&87.5f32.to_le_bytes());
        fstring(&mut b, "mIsUnlocked");
        fstring(&mut b, "BoolProperty");
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.push(1);
        b.push(0);
        fstring(&mut b, "None");
        b
    }

    #[test]
    fn finds_ue54_tags() {
        let mut b = Vec::new();
        fstring(&mut b, "mDismantleRefundsIndex");
        fstring(&mut b, "IntProperty");
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&4i32.to_le_bytes());
        b.push(0);
        b.extend_from_slice(&1i32.to_le_bytes());
        fstring(&mut b, "WasKilled");
        fstring(&mut b, "BoolProperty");
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.push(FLAG_BOOL_TRUE);
        fstring(&mut b, "None");
        let (_, fields, _) = scan(&b);
        let get = |p: &str| fields.iter().find(|f| f.path == p).unwrap();
        assert_eq!(get("mDismantleRefundsIndex#1").value, "1");
        let killed = get("WasKilled#1");
        assert_eq!((killed.enc, killed.value.as_str()), (FieldEnc::BoolFlag, "true"));
    }

    #[test]
    fn finds_scalars() {
        let (_, fields, _) = scan(&sample_properties());
        let get = |p: &str| fields.iter().find(|f| f.path == p).unwrap().value.clone();
        assert_eq!(get("mNumItems#1"), "250");
        assert_eq!(get("mHealth#1"), "87.5");
        assert_eq!(get("mIsUnlocked#1"), "true");
    }
}
