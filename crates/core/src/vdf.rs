//! Minimaler Parser für Valves KeyValues-Textformat (`.vdf`, `.acf`).

#[derive(Debug, Clone)]
pub enum Vdf {
    Str(String),
    Obj(Vec<(String, Vdf)>),
}

impl Vdf {
    pub fn get(&self, key: &str) -> Option<&Vdf> {
        self.entries()
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Vdf::Str(s) => Some(s),
            Vdf::Obj(_) => None,
        }
    }

    pub fn entries(&self) -> &[(String, Vdf)] {
        match self {
            Vdf::Obj(v) => v,
            Vdf::Str(_) => &[],
        }
    }
}

enum Tok {
    Str(String),
    Open,
    Close,
}

pub fn parse(text: &str) -> Option<Vdf> {
    let toks = tokenize(text);
    let mut pos = 0;
    parse_obj(&toks, &mut pos).map(Vdf::Obj)
}

fn tokenize(text: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(other) => s.push(other),
                            None => break,
                        },
                        '"' => break,
                        other => s.push(other),
                    }
                }
                out.push(Tok::Str(s));
            }
            '{' => out.push(Tok::Open),
            '}' => out.push(Tok::Close),
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn parse_obj(toks: &[Tok], pos: &mut usize) -> Option<Vec<(String, Vdf)>> {
    let mut entries = Vec::new();
    while *pos < toks.len() {
        match &toks[*pos] {
            Tok::Close => {
                *pos += 1;
                return Some(entries);
            }
            Tok::Open => return None,
            Tok::Str(key) => {
                let key = key.clone();
                *pos += 1;
                match toks.get(*pos)? {
                    Tok::Str(value) => {
                        entries.push((key, Vdf::Str(value.clone())));
                        *pos += 1;
                    }
                    Tok::Open => {
                        *pos += 1;
                        let obj = parse_obj(toks, pos)?;
                        entries.push((key, Vdf::Obj(obj)));
                    }
                    Tok::Close => return None,
                }
            }
        }
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_library_folders() {
        let text = r#""libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"apps" { "228980" "123" }
	}
}"#;
        let v = parse(text).unwrap();
        let lf = v.get("libraryfolders").unwrap();
        let path = lf.entries()[0].1.get("path").unwrap().as_str().unwrap();
        assert_eq!(path, r"C:\Program Files (x86)\Steam");
    }
}
