//! Ruby Marshal 4.8 – Spielstände von RPG Maker XP / VX / VX Ace (`.rxdata`, `.rvdata`, `.rvdata2`).
//! Eine Datei kann mehrere Marshal-Datenströme hintereinander enthalten (z. B. Kopf + Inhalt).

use super::{leaf, Field, FieldEnc, Node, NodeKind};

const MAX_DEPTH: usize = 400;

pub(crate) fn encode_fixnum(v: i64) -> Vec<u8> {
    if v == 0 {
        return vec![0];
    }
    if (1..123).contains(&v) {
        return vec![(v + 5) as u8];
    }
    if (-123..0).contains(&v) {
        return vec![(v - 5) as i8 as u8];
    }
    for n in 1..=4u32 {
        let limit = 1i64 << (8 * n);
        if v > 0 && v < limit {
            let mut out = vec![n as u8];
            out.extend_from_slice(&v.to_le_bytes()[..n as usize]);
            return out;
        }
        if v < 0 && v >= -limit {
            let mut out = vec![(-(n as i8)) as u8];
            out.extend_from_slice(&(v + limit).to_le_bytes()[..n as usize]);
            return out;
        }
    }
    unreachable!("Wertebereich wird vorher geprüft")
}

/// Liefert Wert und Anzahl gelesener Bytes.
fn read_fixnum(b: &[u8]) -> Option<(i64, usize)> {
    let c = *b.first()? as i8;
    Some(match c {
        0 => (0, 1),
        5..=127 => (i64::from(c) - 5, 1),
        -128..=-5 => (i64::from(c) + 5, 1),
        1..=4 => {
            let n = c as usize;
            let mut v = 0i64;
            for (k, &byte) in b.get(1..=n)?.iter().enumerate() {
                v |= i64::from(byte) << (8 * k);
            }
            (v, n + 1)
        }
        _ => {
            let n = (-c) as usize;
            let mut v = 0i64;
            for (k, &byte) in b.get(1..=n)?.iter().enumerate() {
                v |= i64::from(byte) << (8 * k);
            }
            (v - (1i64 << (8 * n)), n + 1)
        }
    })
}

pub(crate) fn decode_fixnum(b: &[u8]) -> Option<i64> {
    read_fixnum(b).map(|x| x.0)
}

pub(crate) fn encode_bytes(data: &[u8]) -> Vec<u8> {
    let mut out = encode_fixnum(data.len() as i64);
    out.extend_from_slice(data);
    out
}

pub(crate) fn decode_bytes(b: &[u8]) -> Option<&[u8]> {
    let (n, used) = read_fixnum(b)?;
    b.get(used..used + usize::try_from(n).ok()?)
}

/// Ruby schreibt Floats als kürzeste Darstellung, ganze Zahlen ohne „.0“.
pub(crate) fn float_text(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e16 {
        format!("{v:.0}")
    } else {
        v.to_string()
    }
}

struct M<'a> {
    b: &'a [u8],
    i: usize,
    fields: &'a mut Vec<Field>,
    symbols: Vec<String>,
    objects: usize,
    depth: usize,
}

impl<'a> M<'a> {
    fn byte(&mut self) -> Option<u8> {
        let v = *self.b.get(self.i)?;
        self.i += 1;
        Some(v)
    }

    fn fixnum(&mut self) -> Option<(i64, std::ops::Range<usize>)> {
        let start = self.i;
        let (v, used) = read_fixnum(self.b.get(self.i..)?)?;
        self.i += used;
        Some((v, start..self.i))
    }

    fn len(&mut self) -> Option<usize> {
        usize::try_from(self.fixnum()?.0).ok().filter(|&n| n <= self.b.len())
    }

    /// Bytes mit Längenpräfix; liefert Inhalt und Bereich inkl. Präfix.
    fn bytes(&mut self) -> Option<(&'a [u8], std::ops::Range<usize>)> {
        let start = self.i;
        let n = self.len()?;
        let r = self.i..self.i + n;
        self.b.get(r.clone())?;
        self.i = r.end;
        let b: &'a [u8] = self.b;
        Some((&b[r], start..self.i))
    }

    fn symbol(&mut self) -> Option<String> {
        match self.byte()? {
            b':' => {
                let (s, _) = self.bytes()?;
                let s = String::from_utf8_lossy(s).into_owned();
                self.symbols.push(s.clone());
                Some(s)
            }
            b';' => {
                let idx = self.len()?;
                self.symbols.get(idx).cloned()
            }
            _ => None,
        }
    }

    fn pairs(&mut self, node: &mut Node, count: usize, attr: bool) -> Option<()> {
        for _ in 0..count {
            let k = self.value(String::new())?;
            let mut key = k.value.clone().unwrap_or_else(|| "(Schlüssel)".into());
            if attr {
                key = key.trim_start_matches(['@', ':']).to_string();
            }
            let v = self.value(key)?;
            node.children.push(v);
        }
        Some(())
    }

    fn value(&mut self, key: String) -> Option<Node> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let node = self.value_inner(key);
        self.depth -= 1;
        node
    }

    fn value_inner(&mut self, key: String) -> Option<Node> {
        let start = self.i;
        let tag = self.byte()?;
        Some(match tag {
            b'0' => Node::readonly(key, NodeKind::Null, "nil"),
            b'T' | b'F' => leaf(self.fields, key, start..start + 1, FieldEnc::RubyBool, (tag == b'T').to_string()),
            b'i' => {
                let (v, span) = self.fixnum()?;
                leaf(self.fields, key, span, FieldEnc::RubyFixnum, v.to_string())
            }
            b'l' => {
                self.objects += 1;
                let sign = self.byte()?;
                let shorts = self.len()?;
                let r = self.i..self.i + shorts * 2;
                self.b.get(r.clone())?;
                self.i = r.end;
                let mut v: u128 = 0;
                for (k, &byte) in self.b[r].iter().enumerate().take(16) {
                    v |= u128::from(byte) << (8 * k);
                }
                Node::readonly(key, NodeKind::Number, format!("{}{v}", if sign == b'-' { "-" } else { "" }))
            }
            b'f' => {
                self.objects += 1;
                let (s, span) = self.bytes()?;
                let text = String::from_utf8_lossy(s).into_owned();
                if text.parse::<f64>().is_ok_and(f64::is_finite) {
                    leaf(self.fields, key, span, FieldEnc::RubyFloat, text)
                } else {
                    Node::readonly(key, NodeKind::Number, text)
                }
            }
            b'"' => {
                self.objects += 1;
                let (s, span) = self.bytes()?;
                match std::str::from_utf8(s) {
                    Ok(text) => {
                        let text = text.to_string();
                        leaf(self.fields, key, span, FieldEnc::RubyString, text)
                    }
                    Err(_) => Node::readonly(key, NodeKind::String, format!("({} Bytes)", s.len())),
                }
            }
            b':' | b';' => {
                self.i = start;
                let s = self.symbol()?;
                Node::readonly(key, NodeKind::String, format!(":{s}"))
            }
            b'@' => {
                let idx = self.len()?;
                Node::readonly(key, NodeKind::Other, format!("↪ Objekt #{idx}"))
            }
            b'I' => {
                let mut inner = self.value(key)?;
                let n = self.len()?;
                for _ in 0..n {
                    let name = self.symbol()?;
                    let v = self.value(name.trim_start_matches('@').to_string())?;
                    // :E / :encoding beschreiben nur die Zeichenkodierung des Strings.
                    if name != "E" && name != "encoding" && !inner.children.is_empty() {
                        inner.children.push(v);
                    }
                }
                inner
            }
            b'[' => {
                self.objects += 1;
                let n = self.len()?;
                let mut node = Node::container(key, "", NodeKind::Array);
                for k in 0..n {
                    let c = self.value(format!("[{k}]"))?;
                    node.children.push(c);
                }
                node
            }
            b'{' | b'}' => {
                self.objects += 1;
                let n = self.len()?;
                let mut node = Node::container(key, "", NodeKind::Object);
                self.pairs(&mut node, n, false)?;
                if tag == b'}' {
                    let d = self.value("(Standardwert)".into())?;
                    node.children.push(d);
                }
                node
            }
            b'o' => {
                self.objects += 1;
                let class = self.symbol()?;
                let n = self.len()?;
                let mut node = Node::container(key, "", NodeKind::Object);
                node.value = Some(class);
                self.pairs(&mut node, n, true)?;
                node
            }
            b'S' => {
                self.objects += 1;
                let class = self.symbol()?;
                let n = self.len()?;
                let mut node = Node::container(key, "", NodeKind::Object);
                node.value = Some(class);
                self.pairs(&mut node, n, true)?;
                node
            }
            b'u' => {
                self.objects += 1;
                let class = self.symbol()?;
                let (data, _) = self.bytes()?;
                Node::readonly(key, NodeKind::Other, format!("{class} ({} Bytes)", data.len()))
            }
            b'U' | b'C' | b'e' | b'd' => {
                if tag == b'U' || tag == b'd' {
                    self.objects += 1;
                }
                let class = self.symbol()?;
                let mut inner = self.value(key)?;
                if inner.field.is_none() {
                    inner.value = Some(class);
                }
                inner
            }
            b'c' | b'm' => {
                self.objects += 1;
                let (s, _) = self.bytes()?;
                Node::readonly(key, NodeKind::Other, format!("Klasse {}", String::from_utf8_lossy(s)))
            }
            b'/' => {
                self.objects += 1;
                let (s, _) = self.bytes()?;
                let text = String::from_utf8_lossy(s).into_owned();
                self.byte()?;
                Node::readonly(key, NodeKind::String, format!("/{text}/"))
            }
            _ => return None,
        })
    }
}

pub(crate) fn parse(body: &[u8]) -> Result<(Node, Vec<Field>, Vec<String>), String> {
    let mut fields = Vec::new();
    let mut root = Node::container("(Ruby Marshal)", "", NodeKind::Array);
    let mut warnings = Vec::new();
    {
        let mut m = M { b: body, i: 0, fields: &mut fields, symbols: Vec::new(), objects: 0, depth: 0 };
        let mut n = 0;
        while m.i + 2 <= body.len() && body[m.i] == 4 && body[m.i + 1] == 8 {
            m.i += 2;
            // Symbole und Objektverweise gelten pro Datenstrom.
            m.symbols.clear();
            m.objects = 0;
            match m.value(format!("[{n}]")) {
                Some(node) => root.children.push(node),
                None => {
                    warnings.push(format!("Datenstrom {} konnte nicht vollständig gelesen werden", n + 1));
                    break;
                }
            }
            n += 1;
        }
    }
    if root.children.is_empty() {
        return Err("Ruby-Marshal-Daten konnten nicht gelesen werden".into());
    }
    super::finalize(&mut root, &mut fields);
    Ok((root, fields, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixnum_round_trip() {
        for v in [0, 1, 121, 122, 123, 255, 256, 65535, 1 << 20, -1, -123, -124, -256, -257, -(1 << 20)] {
            assert_eq!(decode_fixnum(&encode_fixnum(v)), Some(v), "{v}");
        }
    }

    #[test]
    fn reads_two_streams() {
        // Marshal.dump({"gold"=>500}) + Marshal.dump([true, 2.5, "Held"]) (Strings ohne Kodierung)
        let mut b = vec![4, 8, b'{', 6, b'"', 9];
        b.extend_from_slice(b"gold");
        b.extend_from_slice(&[b'i', 2, 0xF4, 0x01]);
        b.extend_from_slice(&[4, 8, b'[', 8, b'T', b'f', 8]);
        b.extend_from_slice(b"2.5");
        b.extend_from_slice(&[b'"', 9]);
        b.extend_from_slice(b"Held");
        let (_, fields, warnings) = parse(&b).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let get = |p: &str| fields.iter().find(|f| f.path == p).unwrap_or_else(|| panic!("{p}: {fields:?}")).value.clone();
        assert_eq!(get("[0].gold"), "500");
        assert_eq!(get("[1][0]"), "true");
        assert_eq!(get("[1][1]"), "2.5");
        assert_eq!(get("[1][2]"), "Held");
    }
}
