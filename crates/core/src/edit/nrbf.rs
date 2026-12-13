//! .NET BinaryFormatter (MS-NRBF) – verbreitet bei Unity-Spielen mit Mono.
//! Zahlen und Ja/Nein werden direkt an ihrer Position geändert, Texte samt Längenpräfix
//! neu geschrieben (das Format kennt keine absoluten Positionen, daher ist das unkritisch).

use std::collections::HashMap;

use super::{leaf, Field, FieldEnc, Node, NodeKind};

const MAX_ELEMENTS: usize = 2_000_000;

pub(crate) fn encode_lp_string(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() + 5);
    let mut n = s.len();
    loop {
        let byte = (n & 0x7F) as u8;
        n >>= 7;
        if n == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
    out.extend_from_slice(s.as_bytes());
    out
}

fn read_varlen(b: &[u8]) -> Option<(usize, usize)> {
    let mut n = 0usize;
    for (i, &byte) in b.iter().take(5).enumerate() {
        n |= usize::from(byte & 0x7F) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((n, i + 1));
        }
    }
    None
}

pub(crate) fn decode_lp_string(b: &[u8]) -> Option<String> {
    let (n, used) = read_varlen(b)?;
    String::from_utf8(b.get(used..used + n)?.to_vec()).ok()
}

#[derive(Clone)]
enum Add {
    None,
    Prim(u8),
}

#[derive(Clone)]
struct ClassMeta {
    name: String,
    members: Vec<String>,
    /// `None` bei Klassen ohne Typangaben – dann folgt für jedes Mitglied ein Record.
    types: Option<Vec<(u8, Add)>>,
}

enum Rec {
    Node(Node),
    Nulls(usize),
    Skip,
    End,
}

struct R<'a> {
    b: &'a [u8],
    i: usize,
    fields: &'a mut Vec<Field>,
    classes: HashMap<i32, ClassMeta>,
    elements: usize,
}

impl R<'_> {
    fn u8(&mut self) -> Option<u8> {
        let v = *self.b.get(self.i)?;
        self.i += 1;
        Some(v)
    }

    fn i32(&mut self) -> Option<i32> {
        let v = i32::from_le_bytes(self.b.get(self.i..self.i + 4)?.try_into().ok()?);
        self.i += 4;
        Some(v)
    }

    fn take(&mut self, n: usize) -> Option<std::ops::Range<usize>> {
        let r = self.i..self.i.checked_add(n)?;
        self.b.get(r.clone())?;
        self.i = r.end;
        Some(r)
    }

    /// Längenpräfixierter String; liefert Text und Bereich inkl. Präfix.
    fn lps(&mut self) -> Option<(String, std::ops::Range<usize>)> {
        let start = self.i;
        let (n, used) = read_varlen(self.b.get(self.i..)?)?;
        self.i += used;
        let r = self.take(n)?;
        Some((String::from_utf8_lossy(&self.b[r]).into_owned(), start..self.i))
    }

    fn count(&mut self, n: usize) -> Option<()> {
        self.elements += n;
        (self.elements <= MAX_ELEMENTS).then_some(())
    }

    fn class_info(&mut self) -> Option<(i32, String, Vec<String>)> {
        let id = self.i32()?;
        let (name, _) = self.lps()?;
        let n = usize::try_from(self.i32()?).ok()?;
        self.count(n)?;
        let members = (0..n).map(|_| self.lps().map(|x| x.0)).collect::<Option<Vec<_>>>()?;
        Some((id, name, members))
    }

    fn member_types(&mut self, n: usize) -> Option<Vec<(u8, Add)>> {
        let kinds = (0..n).map(|_| self.u8()).collect::<Option<Vec<_>>>()?;
        kinds
            .into_iter()
            .map(|k| {
                let add = match k {
                    0 | 7 => Add::Prim(self.u8()?),
                    3 => {
                        self.lps()?;
                        Add::None
                    }
                    4 => {
                        self.lps()?;
                        self.i32()?;
                        Add::None
                    }
                    1 | 2 | 5 | 6 => Add::None,
                    _ => return None,
                };
                Some((k, add))
            })
            .collect()
    }

    fn primitive(&mut self, p: u8, key: String) -> Option<Node> {
        let fixed = |r: &mut Self, n: usize, enc: FieldEnc, key: String| -> Option<Node> {
            let span = r.take(n)?;
            let value = enc.display(&r.b[span.clone()]);
            Some(leaf(r.fields, key, span, enc, value))
        };
        match p {
            1 => fixed(self, 1, FieldEnc::Bool8, key),
            2 => fixed(self, 1, FieldEnc::U8, key),
            3 => {
                let lead = *self.b.get(self.i)?;
                let n = match lead {
                    0x00..=0x7F => 1,
                    0xC0..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    _ => 4,
                };
                let r = self.take(n)?;
                Some(Node::readonly(key, NodeKind::String, String::from_utf8_lossy(&self.b[r])))
            }
            5 => {
                let (v, _) = self.lps()?;
                Some(Node::readonly(key, NodeKind::Number, v))
            }
            6 => fixed(self, 8, FieldEnc::F64, key),
            7 => fixed(self, 2, FieldEnc::I16, key),
            8 => fixed(self, 4, FieldEnc::I32, key),
            9 => fixed(self, 8, FieldEnc::I64, key),
            10 => fixed(self, 1, FieldEnc::I8, key),
            11 => fixed(self, 4, FieldEnc::F32, key),
            12 => fixed(self, 8, FieldEnc::I64, key),
            13 => {
                // DateTime: Ticks + Art in den oberen Bits – nur anzeigen.
                let r = self.take(8)?;
                let ticks = u64::from_le_bytes(self.b[r].try_into().ok()?) & 0x3FFF_FFFF_FFFF_FFFF;
                Some(Node::readonly(key, NodeKind::Other, format!("DateTime (Ticks {ticks})")))
            }
            14 => fixed(self, 2, FieldEnc::U16, key),
            15 => fixed(self, 4, FieldEnc::U32, key),
            16 => fixed(self, 8, FieldEnc::U64, key),
            17 => Some(Node::readonly(key, NodeKind::Null, "null")),
            18 => self.string_value(key),
            _ => None,
        }
    }

    fn string_value(&mut self, key: String) -> Option<Node> {
        let (v, span) = self.lps()?;
        Some(leaf(self.fields, key, span, FieldEnc::LpString, v))
    }

    fn class_values(&mut self, meta: &ClassMeta, id: i32, key: String) -> Option<Node> {
        let mut node = Node::container(key, "", NodeKind::Object);
        node.value = Some(format!("{} #{id}", short_class(&meta.name)));
        for (j, member) in meta.members.iter().enumerate() {
            let name = clean_member(member);
            let child = match &meta.types {
                Some(types) => match types.get(j)? {
                    (0, Add::Prim(p)) => self.primitive(*p, name)?,
                    _ => self.member_record(name)?,
                },
                None => self.member_record(name)?,
            };
            node.children.push(child);
        }
        Some(node)
    }

    fn member_record(&mut self, key: String) -> Option<Node> {
        match self.record(key.clone())? {
            Rec::Node(n) => Some(n),
            Rec::Nulls(_) => Some(Node::readonly(key, NodeKind::Null, "null")),
            Rec::Skip | Rec::End => None,
        }
    }

    fn elements(&mut self, node: &mut Node, len: usize, prim: Option<u8>) -> Option<()> {
        self.count(len)?;
        let mut n = 0;
        while n < len {
            let key = format!("[{n}]");
            match prim {
                Some(p) => {
                    let child = self.primitive(p, key)?;
                    node.children.push(child);
                    n += 1;
                }
                None => match self.record(key.clone())? {
                    Rec::Node(c) => {
                        node.children.push(c);
                        n += 1;
                    }
                    Rec::Nulls(k) => {
                        node.children.push(Node::readonly(key, NodeKind::Null, if k > 1 { format!("{k}× null") } else { "null".into() }));
                        n += k.max(1);
                    }
                    Rec::Skip => {}
                    Rec::End => return None,
                },
            }
        }
        Some(())
    }

    fn record(&mut self, key: String) -> Option<Rec> {
        let tag = self.u8()?;
        Some(match tag {
            0 => {
                self.take(16)?;
                Rec::Skip
            }
            12 => {
                self.i32()?;
                self.lps()?;
                Rec::Skip
            }
            5 | 4 => {
                let (id, name, members) = self.class_info()?;
                let types = self.member_types(members.len())?;
                if tag == 5 {
                    self.i32()?;
                }
                let meta = ClassMeta { name, members, types: Some(types) };
                self.classes.insert(id, meta.clone());
                Rec::Node(self.class_values(&meta, id, key)?)
            }
            3 | 2 => {
                let (id, name, members) = self.class_info()?;
                if tag == 3 {
                    self.i32()?;
                }
                let meta = ClassMeta { name, members, types: None };
                self.classes.insert(id, meta.clone());
                Rec::Node(self.class_values(&meta, id, key)?)
            }
            1 => {
                let id = self.i32()?;
                let meta_id = self.i32()?;
                let meta = self.classes.get(&meta_id)?.clone();
                self.classes.insert(id, meta.clone());
                Rec::Node(self.class_values(&meta, id, key)?)
            }
            6 => {
                self.i32()?;
                Rec::Node(self.string_value(key)?)
            }
            7 => {
                let id = self.i32()?;
                let array_type = self.u8()?;
                let rank = usize::try_from(self.i32()?).ok().filter(|&r| r <= 32)?;
                let lengths = (0..rank).map(|_| self.i32().and_then(|l| usize::try_from(l).ok())).collect::<Option<Vec<_>>>()?;
                if (3..=5).contains(&array_type) {
                    self.take(4 * rank)?;
                }
                let types = self.member_types(1)?;
                let total = lengths.iter().try_fold(1usize, |a, &l| a.checked_mul(l))?;
                let mut node = Node::container(key, "", NodeKind::Array);
                node.value = Some(format!("Array #{id}"));
                let prim = match types.first()? {
                    (0, Add::Prim(p)) => Some(*p),
                    _ => None,
                };
                self.elements(&mut node, total, prim)?;
                Rec::Node(node)
            }
            8 => {
                let p = self.u8()?;
                Rec::Node(self.primitive(p, key)?)
            }
            9 => {
                let id = self.i32()?;
                Rec::Node(Node::readonly(key, NodeKind::Other, format!("↪ Objekt #{id}")))
            }
            10 => Rec::Nulls(1),
            11 => Rec::End,
            13 => Rec::Nulls(usize::from(self.u8()?)),
            14 => Rec::Nulls(usize::try_from(self.i32()?).ok()?),
            15 | 16 | 17 => {
                let id = self.i32()?;
                let len = usize::try_from(self.i32()?).ok()?;
                let prim = if tag == 15 { Some(self.u8()?) } else { None };
                let mut node = Node::container(key, "", NodeKind::Array);
                node.value = Some(format!("Array #{id}"));
                self.elements(&mut node, len, prim)?;
                Rec::Node(node)
            }
            _ => return None,
        })
    }
}

/// `<Gold>k__BackingField` → `Gold`
fn clean_member(name: &str) -> String {
    name.strip_prefix('<').and_then(|s| s.split_once(">k__BackingField")).map_or_else(|| name.to_string(), |(n, _)| n.to_string())
}

/// `System.Collections.Generic.List`1[[…]]` → `List`1`
fn short_class(name: &str) -> String {
    let base = name.split("[[").next().unwrap_or(name);
    base.rsplit('.').next().unwrap_or(base).to_string()
}

pub(crate) fn parse(body: &[u8]) -> Result<(Node, Vec<Field>, Vec<String>), String> {
    let mut fields = Vec::new();
    let mut root = Node::container("(BinaryFormatter)", "", NodeKind::Object);
    let mut warnings = Vec::new();
    {
        let mut r = R { b: body, i: 0, fields: &mut fields, classes: HashMap::new(), elements: 0 };
        let mut n = 0;
        loop {
            let at = r.i;
            if at >= body.len() {
                break;
            }
            match r.record(format!("[{n}]")) {
                Some(Rec::Node(node)) => {
                    let mut node = node;
                    if let Some(v) = &node.value {
                        node.key = v.clone();
                    }
                    root.children.push(node);
                    n += 1;
                }
                Some(Rec::Skip | Rec::Nulls(_)) => {}
                Some(Rec::End) => break,
                None => {
                    warnings.push(format!("Unbekannter Datensatz bei Position {at} – Rest wird nicht angezeigt"));
                    break;
                }
            }
        }
    }
    if root.children.is_empty() {
        return Err("BinaryFormatter-Daten konnten nicht gelesen werden".into());
    }
    super::finalize(&mut root, &mut fields);
    Ok((root, fields, warnings))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn lps(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&encode_lp_string(s));
    }

    /// Kleiner Datenstrom: Klasse `SaveData` mit int Gold, float Speed, bool Alive, string Name.
    pub(crate) fn sample() -> Vec<u8> {
        let mut b = vec![0, 1, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0, 0, 0, 0, 0];
        b.push(12);
        b.extend_from_slice(&2i32.to_le_bytes());
        lps(&mut b, "Assembly-CSharp, Version=0.0.0.0");
        b.push(5);
        b.extend_from_slice(&1i32.to_le_bytes());
        lps(&mut b, "SaveData");
        b.extend_from_slice(&4i32.to_le_bytes());
        for m in ["<Gold>k__BackingField", "speed", "alive", "name"] {
            lps(&mut b, m);
        }
        b.extend_from_slice(&[0, 0, 0, 1]); // Primitive, Primitive, Primitive, String
        b.extend_from_slice(&[8, 11, 1]); // Int32, Single, Boolean
        b.extend_from_slice(&2i32.to_le_bytes());
        b.extend_from_slice(&1500i32.to_le_bytes());
        b.extend_from_slice(&2.5f32.to_le_bytes());
        b.push(1);
        b.push(6);
        b.extend_from_slice(&3i32.to_le_bytes());
        lps(&mut b, "Held");
        b.push(11);
        b
    }

    #[test]
    fn reads_class() {
        let (_, fields, warnings) = parse(&sample()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let get = |p: &str| fields.iter().find(|f| f.path == p).unwrap_or_else(|| panic!("{p}: {fields:?}")).value.clone();
        assert_eq!(get("SaveData #1.Gold"), "1500");
        assert_eq!(get("SaveData #1.speed"), "2.5");
        assert_eq!(get("SaveData #1.alive"), "true");
        assert_eq!(get("SaveData #1.name"), "Held");
    }
}
