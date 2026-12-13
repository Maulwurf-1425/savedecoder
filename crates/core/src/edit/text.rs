//! Toleranter Parser für JSON und JSON-ähnliche Texte (z. B. Godot-Variant-Text mit
//! `Vector2(1, 2)` oder `Array[int]([…])`) sowie INI-/Schlüssel-Wert-Dateien.
//! Jeder Skalar merkt sich seine Byte-Position, damit Änderungen punktgenau eingesetzt werden.

use super::{child_path, Field, FieldEnc, Node, NodeKind};

pub(crate) type Parsed = (Node, Vec<Field>);

const MAX_DEPTH: usize = 512;

struct P<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    depth: usize,
    fields: &'a mut Vec<Field>,
}

impl P<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    /// Leerraum überspringen; `same_line` hält an Zeilenumbrüchen an.
    fn ws(&mut self, same_line: bool) {
        while let Some(c) = self.peek() {
            if c == b'\n' && same_line {
                break;
            }
            if !c.is_ascii_whitespace() {
                break;
            }
            self.i += 1;
        }
    }

    fn field(&mut self, key: String, path: String, span: std::ops::Range<usize>, enc: FieldEnc, value: String) -> Node {
        let id = self.fields.len();
        self.fields.push(Field::bytes(span, enc, path.clone(), value.clone()));
        Node { key, path, kind: enc.kind(), value: Some(value), field: Some(id), children: Vec::new() }
    }

    fn value(&mut self, key: String, path: String) -> Option<Node> {
        self.ws(false);
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let node = match self.peek()? {
            b'{' => self.object(key, path),
            b'[' => self.array(key, path),
            b'"' => self.string(key, path),
            b'&' | b'^' if self.b.get(self.i + 1) == Some(&b'"') => {
                self.i += 1;
                self.string(key, path)
            }
            b'-' | b'+' | b'.' | b'0'..=b'9' => self.number(key, path),
            c if c.is_ascii_alphabetic() || c == b'_' => self.ident(key, path),
            _ => None,
        };
        self.depth -= 1;
        node
    }

    fn object(&mut self, key: String, path: String) -> Option<Node> {
        self.i += 1;
        let mut node = Node::container(key, path.clone(), NodeKind::Object);
        loop {
            self.ws(false);
            match self.peek()? {
                b'}' => {
                    self.i += 1;
                    return Some(node);
                }
                b',' => {
                    self.i += 1;
                    continue;
                }
                _ => {}
            }
            let k = self.key()?;
            self.ws(false);
            if !matches!(self.peek()?, b':' | b'=') {
                return None;
            }
            self.i += 1;
            let child = self.value(k.clone(), child_path(&path, &k))?;
            node.children.push(child);
        }
    }

    fn key(&mut self) -> Option<String> {
        match self.peek()? {
            b'"' => {
                let (start, end) = self.string_span()?;
                Some(unescape(&self.s[start - 1..=end]).unwrap_or_else(|| self.s[start..end].to_string()))
            }
            _ => {
                let start = self.i;
                while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')) {
                    self.i += 1;
                }
                (self.i > start).then(|| self.s[start..self.i].to_string())
            }
        }
    }

    fn array(&mut self, key: String, path: String) -> Option<Node> {
        self.i += 1;
        let mut node = Node::container(key, path.clone(), NodeKind::Array);
        loop {
            self.ws(false);
            match self.peek()? {
                b']' => {
                    self.i += 1;
                    return Some(node);
                }
                b',' => {
                    self.i += 1;
                    continue;
                }
                _ => {}
            }
            let k = format!("[{}]", node.children.len());
            let child = self.value(k.clone(), child_path(&path, &k))?;
            node.children.push(child);
        }
    }

    /// Liefert Start (nach `"`) und Ende (Position des schließenden `"`).
    fn string_span(&mut self) -> Option<(usize, usize)> {
        let start = self.i + 1;
        let mut j = start;
        while j < self.b.len() {
            match self.b[j] {
                b'\\' => j += 2,
                b'"' => {
                    self.i = j + 1;
                    return Some((start, j));
                }
                _ => j += 1,
            }
        }
        None
    }

    fn string(&mut self, key: String, path: String) -> Option<Node> {
        let (start, end) = self.string_span()?;
        let raw = &self.s[start..end];
        match unescape(&self.s[start - 1..=end]) {
            Some(v) => Some(self.field(key, path, start..end, FieldEnc::JsonString, v)),
            // Unbekannte Escape-Sequenzen: anzeigen, aber nicht bearbeiten.
            None => Some(Node { key, path, kind: NodeKind::String, value: Some(raw.to_string()), field: None, children: Vec::new() }),
        }
    }

    fn number(&mut self, key: String, path: String) -> Option<Node> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.' | b'e' | b'E')) {
            self.i += 1;
        }
        let tok = &self.s[start..self.i];
        if serde_json::from_str::<serde_json::Number>(tok).is_ok() {
            Some(self.field(key, path, start..self.i, FieldEnc::Number, tok.to_string()))
        } else if tok.parse::<f64>().is_ok() {
            Some(Node { key, path, kind: NodeKind::Number, value: Some(tok.to_string()), field: None, children: Vec::new() })
        } else {
            None
        }
    }

    fn ident(&mut self, key: String, path: String) -> Option<Node> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
            self.i += 1;
        }
        // Typparameter wie in `Array[Vector2]`.
        if self.peek() == Some(b'[') {
            let close = self.s[self.i..].find(']')? + self.i;
            self.i = close + 1;
        }
        let name = &self.s[start..self.i];
        match name {
            "true" | "false" => return Some(self.field(key, path, start..self.i, FieldEnc::Bool, name.to_string())),
            "null" | "nil" | "None" => {
                return Some(Node { key, path, kind: NodeKind::Null, value: Some(name.to_string()), field: None, children: Vec::new() })
            }
            _ => {}
        }
        let save = self.i;
        self.ws(true);
        if self.peek() != Some(b'(') {
            self.i = save;
            // Konstante wie `inf` oder `nan` – nur anzeigen.
            return Some(Node { key, path, kind: NodeKind::Other, value: Some(name.to_string()), field: None, children: Vec::new() });
        }
        // Konstruktor: Name(arg, arg, "key": value, …)
        self.i += 1;
        let mut node = Node::container(key, path.clone(), NodeKind::Other);
        node.value = Some(name.to_string());
        loop {
            self.ws(false);
            match self.peek()? {
                b')' => {
                    self.i += 1;
                    return Some(node);
                }
                b',' => {
                    self.i += 1;
                    continue;
                }
                _ => {}
            }
            let k = format!("[{}]", node.children.len());
            let fields_before = self.fields.len();
            let first = self.value(k.clone(), child_path(&path, &k))?;
            self.ws(false);
            if self.peek() == Some(b':') {
                // Das gerade Gelesene war ein Schlüssel – nicht als Feld behalten.
                self.fields.truncate(fields_before);
                self.i += 1;
                let name = first.value.unwrap_or(k);
                let child = self.value(name.clone(), child_path(&path, &name))?;
                node.children.push(child);
            } else {
                node.children.push(first);
            }
        }
    }
}

fn unescape(quoted: &str) -> Option<String> {
    serde_json::from_str::<String>(quoted).ok()
}

/// Ein ganzes JSON-Dokument (Rest nach dem ersten Wert wird ignoriert).
pub(crate) fn parse_json(body: &[u8]) -> Option<Parsed> {
    let s = std::str::from_utf8(body).ok()?;
    let mut fields = Vec::new();
    let start = if s.starts_with('\u{FEFF}') { 3 } else { 0 };
    let mut p = P { s, b: body, i: start, depth: 0, fields: &mut fields };
    let mut root = p.value("(Wurzel)".into(), String::new())?;
    root.key = "(Wurzel)".into();
    Some((root, fields))
}

/// INI-, Godot-ConfigFile- und allgemeine `Schlüssel = Wert` / `Schlüssel: Wert`-Texte.
pub(crate) fn parse_kv(body: &[u8]) -> Option<Parsed> {
    let s = std::str::from_utf8(body).ok()?;
    let b = body;
    let mut fields = Vec::new();
    // Stapel offener Gruppen (Abschnitte und `{ … }`-Blöcke); Index 0 ist die Wurzel.
    let mut stack: Vec<Node> = vec![Node::container("(Wurzel)", "", NodeKind::Object)];
    let mut pos = if s.starts_with('\u{FEFF}') { 3 } else { 0 };

    fn close_to(stack: &mut Vec<Node>, depth: usize) {
        while stack.len() > depth {
            let done = stack.pop().expect("Stapel nicht leer");
            stack.last_mut().expect("Wurzel bleibt").children.push(done);
        }
    }

    while pos < s.len() {
        let line_end = s[pos..].find('\n').map_or(s.len(), |i| pos + i);
        let line = s[pos..line_end].trim_end_matches('\r');
        let t = line.trim();
        let next = (line_end + 1).min(s.len());
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') || t.starts_with("//") {
            pos = next;
            continue;
        }
        let parent_path = stack.last().map(|n| n.path.clone()).unwrap_or_default();

        if t.starts_with('[') && t.ends_with(']') && !t.contains('=') {
            close_to(&mut stack, 1);
            let name = t[1..t.len() - 1].to_string();
            stack.push(Node::container(name.clone(), name, NodeKind::Object));
            pos = next;
            continue;
        }
        if t == "}" || t == "};" {
            let depth = stack.len();
            if depth > 1 {
                close_to(&mut stack, depth - 1);
            }
            pos = next;
            continue;
        }

        let sep = line.find(['=', ':']).filter(|&i| !line[..i].trim().is_empty());
        let Some(sep) = sep else {
            if let Some(name) = t.strip_suffix('{') {
                let name = name.trim().to_string();
                stack.push(Node::container(name.clone(), child_path(&parent_path, &name), NodeKind::Object));
            }
            pos = next;
            continue;
        };
        let key = line[..sep].trim().to_string();
        let path = child_path(&parent_path, &key);
        let after = &line[sep + 1..];

        // `einheit : name {` → Block öffnen (z. B. hierarchische Textformate).
        if b[pos + sep] == b':' && after.trim_end().ends_with('{') && after.trim() != "{" {
            let name = t.trim_end_matches('{').trim().to_string();
            stack.push(Node::container(name.clone(), child_path(&parent_path, &name), NodeKind::Object));
            pos = next;
            continue;
        }

        let value_start = pos + sep + 1 + (after.len() - after.trim_start().len());
        // Erst als strukturierten Wert versuchen (darf über mehrere Zeilen gehen, z. B. `{ … }`).
        let fields_before = fields.len();
        let mut p = P { s, b, i: value_start, depth: 0, fields: &mut fields };
        let structured = p.value(key.clone(), path.clone()).and_then(|node| {
            let end = p.i;
            p.ws(true);
            let rest_ok = matches!(p.peek(), None | Some(b'\n' | b'\r' | b';' | b'#'));
            rest_ok.then_some((node, end))
        });
        match structured {
            Some((node, end)) => {
                stack.last_mut().expect("Wurzel bleibt").children.push(node);
                pos = s[end..].find('\n').map_or(s.len(), |i| end + i + 1);
            }
            None => {
                fields.truncate(fields_before);
                let raw_end = pos + line.trim_end().len();
                if value_start < raw_end {
                    let value = s[value_start..raw_end].to_string();
                    let id = fields.len();
                    fields.push(Field::bytes(value_start..raw_end, FieldEnc::RawLine, path.clone(), value.clone()));
                    stack.last_mut().expect("Wurzel bleibt").children.push(Node {
                        key,
                        path,
                        kind: NodeKind::String,
                        value: Some(value),
                        field: Some(id),
                        children: Vec::new(),
                    });
                }
                pos = next;
            }
        }
    }
    close_to(&mut stack, 1);
    stack.pop().map(|root| (root, fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value_at<'a>(fields: &'a [Field], path: &str) -> &'a Field {
        fields.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} fehlt: {fields:?}"))
    }

    #[test]
    fn json_spans() {
        let src = br#"{"player": {"name": "Ann\"a", "gold": 100, "alive": true}, "items": [1, 2.5]}"#;
        let (_, fields) = parse_json(src).unwrap();
        let gold = value_at(&fields, "player.gold");
        assert_eq!(&src[gold.span.clone()], b"100");
        assert_eq!(value_at(&fields, "player.name").value, "Ann\"a");
        assert_eq!(&src[value_at(&fields, "items[1]").span.clone()], b"2.5");
        assert_eq!(value_at(&fields, "player.alive").enc, FieldEnc::Bool);
    }

    #[test]
    fn godot_config_file() {
        let src = "[save]\n\nmoney=1500\nname=\"Lab\"\nlast_pos=Vector2(12.5, -3)\ndesktop_data={\n\"connectors\": {\n\"a1\": {\n\"custom_points\": Array[Vector2]([])\n}\n},\n\"level\": 7\n}\nraw=Hello World\n";
        let (_, fields) = parse_kv(src.as_bytes()).unwrap();
        assert_eq!(value_at(&fields, "save.money").value, "1500");
        assert_eq!(value_at(&fields, "save.name").value, "Lab");
        assert_eq!(value_at(&fields, "save.last_pos[1]").value, "-3");
        assert_eq!(value_at(&fields, "save.desktop_data.level").value, "7");
        let raw = value_at(&fields, "save.raw");
        assert_eq!((raw.enc, raw.value.as_str()), (FieldEnc::RawLine, "Hello World"));
    }
}
