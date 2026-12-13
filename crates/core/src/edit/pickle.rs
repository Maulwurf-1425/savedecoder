//! Python Pickle (Protokoll 2–5) – u. a. Ren'Py-Spielstände (Eintrag `log` im Zip).
//! Der Datenstrom wird wie von Python abgearbeitet, aber nur als Baum nachgebildet –
//! es wird kein Code ausgeführt. Klassen erscheinen als benannte Objekte.
//!
//! Bearbeitbar: Ganzzahlen (BININT*), Kommazahlen (BINFLOAT), True/False und – sofern der
//! Strom keine FRAME-Längen enthält – Texte.

use std::collections::HashMap;

use super::{leaf, Field, FieldEnc, Node, NodeKind};

const MAX_ITEMS: usize = 5_000_000;

pub(crate) fn encode_str(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() + 5);
    if b.len() < 256 {
        out.push(0x8C);
        out.push(b.len() as u8);
    } else {
        out.push(b'X');
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    }
    out.extend_from_slice(b);
    out
}

pub(crate) fn decode_str(b: &[u8]) -> Option<String> {
    let (n, start) = match *b.first()? {
        0x8C => (usize::from(*b.get(1)?), 2),
        b'X' => (u32::from_le_bytes(b.get(1..5)?.try_into().ok()?) as usize, 5),
        _ => return None,
    };
    String::from_utf8(b.get(start..start + n)?.to_vec()).ok()
}

enum Item {
    Node(Node),
    Mark,
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
    fields: &'a mut Vec<Field>,
    stack: Vec<Item>,
    memo: HashMap<u64, Node>,
    framed: bool,
    items: usize,
}

fn shallow(n: &Node) -> Node {
    let mut c = n.clone();
    if !c.children.is_empty() {
        c.children.clear();
        c.value = Some(format!("{} (Verweis)", n.value.clone().unwrap_or_else(|| "Objekt".into())));
        c.kind = NodeKind::Other;
        c.field = None;
    }
    c
}

impl<'a> P<'a> {
    fn take(&mut self, n: usize) -> Option<std::ops::Range<usize>> {
        let r = self.i..self.i.checked_add(n)?;
        self.b.get(r.clone())?;
        self.i = r.end;
        Some(r)
    }

    fn u8(&mut self) -> Option<u8> {
        let r = self.take(1)?;
        Some(self.b[r.start])
    }

    fn uint(&mut self, n: usize) -> Option<u64> {
        let r = self.take(n)?;
        let mut v = 0u64;
        for (k, &byte) in self.b[r].iter().enumerate() {
            v |= u64::from(byte) << (8 * k);
        }
        Some(v)
    }

    fn line(&mut self) -> Option<&'a str> {
        let start = self.i;
        let end = start + self.b[start..].iter().position(|&c| c == b'\n')?;
        self.i = end + 1;
        let b: &'a [u8] = self.b;
        std::str::from_utf8(&b[start..end]).ok()
    }

    fn push(&mut self, n: Node) -> Option<()> {
        self.items += 1;
        (self.items <= MAX_ITEMS).then_some(())?;
        self.stack.push(Item::Node(n));
        Some(())
    }

    fn pop(&mut self) -> Option<Node> {
        match self.stack.pop()? {
            Item::Node(n) => Some(n),
            Item::Mark => None,
        }
    }

    fn top(&mut self) -> Option<&mut Node> {
        match self.stack.last_mut()? {
            Item::Node(n) => Some(n),
            Item::Mark => None,
        }
    }

    fn pop_mark(&mut self) -> Option<Vec<Node>> {
        let pos = self.stack.iter().rposition(|x| matches!(x, Item::Mark))?;
        let items = self.stack.split_off(pos + 1);
        self.stack.pop();
        items.into_iter().map(|x| match x {
            Item::Node(n) => Some(n),
            Item::Mark => None,
        }).collect()
    }

    fn str_value(&mut self, start: usize, len: usize, editable: bool) -> Option<()> {
        let r = self.take(len)?;
        let n = match std::str::from_utf8(&self.b[r]) {
            Ok(s) if editable && !self.framed => {
                let s = s.to_string();
                leaf(self.fields, "", start..self.i, FieldEnc::PickleStr, s)
            }
            Ok(s) => Node::readonly("", NodeKind::String, s),
            Err(_) => Node::readonly("", NodeKind::String, format!("({len} Bytes)")),
        };
        self.push(n)
    }

    fn fixed(&mut self, n: usize, enc: FieldEnc) -> Option<()> {
        let span = self.take(n)?;
        let value = enc.display(&self.b[span.clone()]);
        let node = leaf(self.fields, "", span, enc, value);
        self.push(node)
    }

    fn object(&mut self, class: Node, args: Node) -> Option<()> {
        let mut node = Node::container("", "", NodeKind::Object);
        node.value = class.value.or(Some("Objekt".into()));
        node.children = args.children;
        self.push(node)
    }

    fn set_items(target: &mut Node, items: Vec<Node>) {
        let mut it = items.into_iter();
        while let (Some(k), Some(mut v)) = (it.next(), it.next()) {
            v.key = k.value.unwrap_or_else(|| "(Schlüssel)".into());
            target.children.push(v);
        }
    }

    fn append(target: &mut Node, items: Vec<Node>) {
        for mut v in items {
            v.key = format!("[{}]", target.children.len());
            target.children.push(v);
        }
    }

    fn step(&mut self) -> Option<bool> {
        let start = self.i;
        let op = self.u8()?;
        match op {
            0x80 => {
                self.u8()?;
            }
            0x95 => {
                self.framed = true;
                self.take(8)?;
            }
            b'.' => return Some(true),
            b'(' => self.stack.push(Item::Mark),
            b'0' => {
                self.stack.pop()?;
            }
            b'1' => {
                self.pop_mark()?;
            }
            b'2' => {
                let n = shallow(self.top()?);
                self.push(n)?;
            }
            b'N' => self.push(Node::readonly("", NodeKind::Null, "None"))?,
            0x88 | 0x89 => {
                let node = leaf(self.fields, "", start..start + 1, FieldEnc::PickleBool, (op == 0x88).to_string());
                self.push(node)?;
            }
            b'J' => self.fixed(4, FieldEnc::I32)?,
            b'K' => self.fixed(1, FieldEnc::U8)?,
            b'M' => self.fixed(2, FieldEnc::U16)?,
            b'G' => self.fixed(8, FieldEnc::F64Be)?,
            0x8A | 0x8B => {
                let n = if op == 0x8A { self.uint(1)? } else { self.uint(4)? } as usize;
                let r = self.take(n)?;
                let bytes = &self.b[r];
                let text = if n <= 16 {
                    let mut v: i128 = 0;
                    for (k, &byte) in bytes.iter().enumerate() {
                        v |= i128::from(byte) << (8 * k);
                    }
                    if n > 0 && bytes[n - 1] & 0x80 != 0 {
                        v -= 1i128 << (8 * n);
                    }
                    v.to_string()
                } else {
                    format!("(große Zahl, {n} Bytes)")
                };
                self.push(Node::readonly("", NodeKind::Number, text))?;
            }
            b'I' | b'L' | b'F' => {
                let l = self.line()?.trim_end_matches('L').to_string();
                let v = match l.as_str() {
                    "01" => "True".to_string(),
                    "00" => "False".to_string(),
                    _ => l,
                };
                self.push(Node::readonly("", NodeKind::Number, v))?;
            }
            b'X' => {
                let n = self.uint(4)? as usize;
                self.str_value(start, n, true)?;
            }
            0x8C => {
                let n = self.uint(1)? as usize;
                self.str_value(start, n, true)?;
            }
            0x8D => {
                let n = usize::try_from(self.uint(8)?).ok()?;
                self.str_value(start, n, false)?;
            }
            b'T' | b'B' => {
                let n = self.uint(4)? as usize;
                self.str_value(start, n, false)?;
            }
            b'U' | b'C' => {
                let n = self.uint(1)? as usize;
                self.str_value(start, n, false)?;
            }
            0x8E | 0x96 => {
                let n = usize::try_from(self.uint(8)?).ok()?;
                self.str_value(start, n, false)?;
            }
            b'V' | b'S' => {
                let l = self.line()?.to_string();
                self.push(Node::readonly("", NodeKind::String, l.trim_matches(['\'', '"']).to_string()))?;
            }
            b']' => self.push(Node::container("", "", NodeKind::Array))?,
            b')' => self.push(Node::container("", "", NodeKind::Array))?,
            b'}' => self.push(Node::container("", "", NodeKind::Object))?,
            0x8F => self.push(Node::container("", "", NodeKind::Array))?,
            b'l' | b't' | 0x91 => {
                let items = self.pop_mark()?;
                let mut n = Node::container("", "", NodeKind::Array);
                Self::append(&mut n, items);
                self.push(n)?;
            }
            b'd' => {
                let items = self.pop_mark()?;
                let mut n = Node::container("", "", NodeKind::Object);
                Self::set_items(&mut n, items);
                self.push(n)?;
            }
            0x85 | 0x86 | 0x87 => {
                let k = usize::from(op - 0x84);
                let mut items = (0..k).map(|_| self.pop()).collect::<Option<Vec<_>>>()?;
                items.reverse();
                let mut n = Node::container("", "", NodeKind::Array);
                Self::append(&mut n, items);
                self.push(n)?;
            }
            b'a' => {
                let v = self.pop()?;
                Self::append(self.top()?, vec![v]);
            }
            b'e' | 0x90 => {
                let items = self.pop_mark()?;
                Self::append(self.top()?, items);
            }
            b's' => {
                let v = self.pop()?;
                let k = self.pop()?;
                Self::set_items(self.top()?, vec![k, v]);
            }
            b'u' => {
                let items = self.pop_mark()?;
                Self::set_items(self.top()?, items);
            }
            b'c' => {
                let module = self.line()?;
                let name = self.line()?;
                self.push(Node::readonly("", NodeKind::Other, format!("{module}.{name}")))?;
            }
            0x93 => {
                let name = self.pop()?.value.unwrap_or_default();
                let module = self.pop()?.value.unwrap_or_default();
                self.push(Node::readonly("", NodeKind::Other, format!("{module}.{name}")))?;
            }
            b'R' | 0x81 => {
                let args = self.pop()?;
                let class = self.pop()?;
                self.object(class, args)?;
            }
            0x92 => {
                let kwargs = self.pop()?;
                let mut args = self.pop()?;
                let class = self.pop()?;
                args.children.extend(kwargs.children);
                self.object(class, args)?;
            }
            b'i' => {
                let module = self.line()?.to_string();
                let name = self.line()?.to_string();
                let items = self.pop_mark()?;
                let mut args = Node::container("", "", NodeKind::Array);
                Self::append(&mut args, items);
                self.object(Node::readonly("", NodeKind::Other, format!("{module}.{name}")), args)?;
            }
            b'o' => {
                let mut items = self.pop_mark()?;
                if items.is_empty() {
                    return None;
                }
                let class = items.remove(0);
                let mut args = Node::container("", "", NodeKind::Array);
                Self::append(&mut args, items);
                self.object(class, args)?;
            }
            b'b' => {
                let state = self.pop()?;
                let target = self.top()?;
                // Zustand (meist ein Dict der Attribute, ggf. (dict, slots)) übernehmen.
                let parts: Vec<Node> = if state.kind == NodeKind::Array && state.children.len() == 2 && state.children.iter().all(|c| c.kind == NodeKind::Object || c.kind == NodeKind::Null) {
                    state.children
                } else {
                    vec![state]
                };
                for p in parts {
                    if p.kind == NodeKind::Object && p.value.is_none() {
                        target.children.extend(p.children);
                    } else if p.kind != NodeKind::Null {
                        let mut p = p;
                        p.key = "(Zustand)".into();
                        target.children.push(p);
                    }
                }
            }
            b'p' => {
                let idx: u64 = self.line()?.parse().ok()?;
                let n = shallow(self.top()?);
                self.memo.insert(idx, n);
            }
            b'q' | b'r' | 0x94 => {
                let idx = match op {
                    b'q' => self.uint(1)?,
                    b'r' => self.uint(4)?,
                    _ => self.memo.len() as u64,
                };
                let n = shallow(self.top()?);
                self.memo.insert(idx, n);
            }
            b'g' | b'h' | b'j' => {
                let idx = match op {
                    b'g' => self.line()?.parse().ok()?,
                    b'h' => self.uint(1)?,
                    _ => self.uint(4)?,
                };
                let mut n = self.memo.get(&idx)?.clone();
                if n.field.is_some() {
                    // Kopie eines Werts: nur anzeigen, bearbeitet wird das Original.
                    n.field = None;
                }
                self.push(n)?;
            }
            _ => return None,
        }
        Some(false)
    }
}

pub(crate) fn parse(body: &[u8]) -> Result<(Node, Vec<Field>, Vec<String>), String> {
    let mut fields = Vec::new();
    let mut warnings = Vec::new();
    let result = {
        let mut p = P { b: body, i: 0, fields: &mut fields, stack: Vec::new(), memo: HashMap::new(), framed: false, items: 0 };
        let mut ok = false;
        while p.i < body.len() {
            match p.step() {
                Some(true) => {
                    ok = true;
                    break;
                }
                Some(false) => {}
                None => {
                    warnings.push(format!("Unbekannter Opcode bei Position {} – Rest wird nicht angezeigt", p.i.saturating_sub(1)));
                    break;
                }
            }
        }
        if p.framed {
            warnings.push("Pickle mit FRAME-Längen: Texte sind nur lesbar, Zahlen und Ja/Nein bleiben bearbeitbar".into());
        }
        let top = p.stack.into_iter().rev().find_map(|x| match x {
            Item::Node(n) => Some(n),
            Item::Mark => None,
        });
        (ok, top)
    };
    let (ok, top) = result;
    let mut root = top.ok_or("Pickle-Daten konnten nicht gelesen werden")?;
    if !ok {
        warnings.push("Pickle-Datenstrom unvollständig gelesen".into());
    }
    root.key = "(Pickle)".into();
    super::finalize(&mut root, &mut fields);
    Ok((root, fields, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dict_protocol2() {
        // pickle.dumps({"gold": 500, "name": "Held", "alive": True, "speed": 2.5, "items": [1, 2]}, protocol=2)
        let mut b = vec![0x80, 2, b'}', b'q', 0, b'('];
        for (k, v) in [("gold", vec![b'M', 0xF4, 0x01]), ("alive", vec![0x88])] {
            b.push(b'X');
            b.extend_from_slice(&(k.len() as u32).to_le_bytes());
            b.extend_from_slice(k.as_bytes());
            b.extend_from_slice(&v);
        }
        b.extend_from_slice(&encode_str("name"));
        b.extend_from_slice(&encode_str("Held"));
        b.extend_from_slice(&encode_str("speed"));
        b.push(b'G');
        b.extend_from_slice(&2.5f64.to_be_bytes());
        b.extend_from_slice(&encode_str("items"));
        b.extend_from_slice(&[b']', b'q', 1, b'(', b'K', 1, b'K', 2, b'e']);
        b.extend_from_slice(&[b'u', b'.']);
        let (_, fields, warnings) = parse(&b).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let get = |p: &str| fields.iter().find(|f| f.path == p).unwrap_or_else(|| panic!("{p}: {fields:?}")).value.clone();
        assert_eq!(get("gold"), "500");
        assert_eq!(get("alive"), "true");
        assert_eq!(get("name"), "Held");
        assert_eq!(get("speed"), "2.5");
        assert_eq!(get("items[1]"), "2");
    }
}
