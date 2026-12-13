//! XML mit Byte-Positionen: Elementtexte und Attributwerte sind bearbeitbar.
//! (z. B. .NET/Unity `XmlSerializer`-Spielstände)

use std::collections::HashMap;

use super::{child_path, leaf, Field, FieldEnc, Node, NodeKind};

pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// `None` bei unbekannten Entities – dann wird der Wert nur angezeigt.
pub(crate) fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let end = rest[i..].find(';')? + i;
        let ent = &rest[i + 1..end];
        let c = match ent {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ if ent.starts_with("#x") || ent.starts_with("#X") => char::from_u32(u32::from_str_radix(&ent[2..], 16).ok()?)?,
            _ if ent.starts_with('#') => char::from_u32(ent[1..].parse().ok()?)?,
            _ => return None,
        };
        out.push(c);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

struct Frame {
    node: Node,
    counts: HashMap<String, usize>,
    content_start: usize,
    text: Option<(usize, usize)>,
    mixed: bool,
    has_elements: bool,
}

fn unique_key(counts: &mut HashMap<String, usize>, name: &str) -> String {
    let n = counts.entry(name.to_string()).or_default();
    *n += 1;
    if *n == 1 { name.to_string() } else { format!("{name}[{}]", *n - 1) }
}

fn text_node(fields: &mut Vec<Field>, s: &str, key: String, start: usize, end: usize) -> Node {
    let raw = &s[start..end];
    match unescape(raw) {
        Some(v) => leaf(fields, key, start..end, FieldEnc::XmlText, v),
        None => Node::readonly(key, NodeKind::String, raw),
    }
}

/// Element abschließen: Blatt ohne Attribute wird selbst zum Wert, sonst „#text“-Kind.
fn finish(fields: &mut Vec<Field>, s: &str, mut f: Frame, close_pos: usize) -> Node {
    if f.has_elements || f.mixed {
        return f.node;
    }
    let (start, end) = f.text.unwrap_or((f.content_start, close_pos));
    if f.node.children.is_empty() {
        let mut n = text_node(fields, s, f.node.key.clone(), start, end);
        if f.text.is_none() {
            // Nur Leerraum: als leerer Wert bearbeitbar.
            n.value = Some(String::new());
            if let Some(id) = n.field {
                fields[id].value = String::new();
            }
        }
        return n;
    }
    if f.text.is_some() {
        let t = text_node(fields, s, "#text".into(), start, end);
        f.node.children.push(t);
    }
    f.node
}

pub(crate) fn parse(body: &[u8]) -> Option<(Node, Vec<Field>)> {
    let s = std::str::from_utf8(body).ok()?;
    let b = body;
    let mut fields = Vec::new();
    let mut stack = vec![Frame {
        node: Node::container("(Wurzel)", "", NodeKind::Object),
        counts: HashMap::new(),
        content_start: 0,
        text: None,
        mixed: true,
        has_elements: true,
    }];
    let mut i = if s.starts_with('\u{FEFF}') { 3 } else { 0 };

    while i < s.len() {
        let lt = s[i..].find('<').map_or(s.len(), |p| p + i);
        // Text zwischen Tags.
        let seg = &s[i..lt];
        if !seg.trim().is_empty() {
            let top = stack.last_mut()?;
            let lead = seg.len() - seg.trim_start().len();
            let (start, end) = (i + lead, i + seg.trim_end().len());
            if top.text.is_some() || top.has_elements {
                top.mixed = true;
            } else {
                top.text = Some((start, end));
            }
        }
        if lt >= s.len() {
            break;
        }
        let rest = &s[lt..];
        if rest.starts_with("<?") {
            i = lt + rest.find("?>")? + 2;
        } else if rest.starts_with("<!--") {
            i = lt + rest.find("-->")? + 3;
        } else if rest.starts_with("<![CDATA[") {
            let end = lt + rest.find("]]>")?;
            let top = stack.last_mut()?;
            top.mixed = true; // CDATA nur anzeigen
            top.node.children.push(Node::readonly("#cdata", NodeKind::String, &s[lt + 9..end]));
            i = end + 3;
        } else if rest.starts_with("<!") {
            i = lt + rest.find('>')? + 1;
        } else if rest.starts_with("</") {
            let gt = lt + rest.find('>')?;
            if stack.len() < 2 {
                return None;
            }
            let f = stack.pop()?;
            let node = finish(&mut fields, s, f, lt);
            stack.last_mut()?.node.children.push(node);
            i = gt + 1;
        } else {
            // Start-Tag mit Attributen.
            let mut j = lt + 1;
            while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' && b[j] != b'/' {
                j += 1;
            }
            let name = &s[lt + 1..j];
            if name.is_empty() {
                return None;
            }
            let parent = stack.last_mut()?;
            parent.has_elements = true;
            if parent.text.is_some() {
                parent.mixed = true;
            }
            let key = unique_key(&mut parent.counts, name);
            let path = child_path(&parent.node.path, &key);
            let mut node = Node::container(key, path, NodeKind::Object);
            let self_closing;
            loop {
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                match b.get(j)? {
                    b'/' => {
                        self_closing = true;
                        j = lt + s[lt..].find('>')? + 1;
                        break;
                    }
                    b'>' => {
                        self_closing = false;
                        j += 1;
                        break;
                    }
                    _ => {}
                }
                let eq = j + s[j..].find('=')?;
                let attr = s[j..eq].trim().to_string();
                let mut q = eq + 1;
                while q < b.len() && b[q].is_ascii_whitespace() {
                    q += 1;
                }
                let quote = *b.get(q)?;
                if quote != b'"' && quote != b'\'' {
                    return None;
                }
                let vstart = q + 1;
                let vend = vstart + s[vstart..].find(quote as char)?;
                let child = text_node(&mut fields, s, format!("@{attr}"), vstart, vend);
                node.children.push(child);
                j = vend + 1;
            }
            if self_closing {
                if node.children.is_empty() {
                    node = Node::readonly(node.key, NodeKind::Null, "");
                }
                stack.last_mut()?.node.children.push(node);
            } else {
                stack.push(Frame { node, counts: HashMap::new(), content_start: j, text: None, mixed: false, has_elements: false });
            }
            i = j;
        }
    }
    while stack.len() > 1 {
        let f = stack.pop()?;
        let node = finish(&mut fields, s, f, s.len());
        stack.last_mut()?.node.children.push(node);
    }
    let mut root = stack.pop()?.node;
    super::finalize(&mut root, &mut fields);
    Some((root, fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_fields() {
        let src = r#"<?xml version="1.0" encoding="utf-8"?>
<SaveData xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <!-- Kommentar -->
  <Player name="Tom &amp; Jerry">
    <Gold>1500</Gold>
    <Level>7</Level>
    <Note></Note>
  </Player>
  <Item id="1"/><Item id="2"/>
</SaveData>"#;
        let (_, fields) = parse(src.as_bytes()).unwrap();
        let get = |p: &str| fields.iter().find(|f| f.path == p).unwrap_or_else(|| panic!("{p}: {fields:?}"));
        assert_eq!(&src[get("SaveData.Player.Gold").span.clone()], "1500");
        assert_eq!(get("SaveData.Player.@name").value, "Tom & Jerry");
        assert_eq!(get("SaveData.Item[1].@id").value, "2");
        assert_eq!(get("SaveData.Player.Note").value, "");
    }
}
