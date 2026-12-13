//! Unity PlayerPrefs unter Windows: `HKCU\Software\<Firma>\<Produkt>`.
//! Unity speichert Ganzzahlen als REG_DWORD, Kommazahlen als REG_QWORD (double) und
//! Texte als REG_BINARY (UTF-8 mit abschließendem Nullbyte). Werte werden für den Editor
//! als JSON-Objekt dargestellt; beim Speichern wird jeder geänderte Wert mit seinem
//! ursprünglichen Registry-Typ zurückgeschrieben.

pub const PREFIX: &str = "registry:";

/// Pfadangabe, unter der die App/CLI PlayerPrefs öffnet.
pub fn path_for(company: &str, product: &str) -> String {
    format!(r"{PREFIX}HKCU\Software\{company}\{product}")
}

pub(crate) fn key_of(path: &str) -> Option<&str> {
    path.strip_prefix(PREFIX).map(|k| k.strip_prefix(r"HKCU\").unwrap_or(k))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Int,
    Float,
    Text,
}

#[cfg(windows)]
mod imp {
    use super::Kind;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_DWORD, REG_QWORD};
    use winreg::{RegKey, RegValue};

    pub(crate) fn read(key: &str) -> Result<(Vec<(String, Kind, serde_json::Value)>, Vec<String>), String> {
        let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(key, KEY_READ).map_err(|e| format!("Registry-Schlüssel nicht lesbar: {e}"))?;
        let mut out = Vec::new();
        let mut skipped = Vec::new();
        for item in k.enum_values() {
            let (name, v) = item.map_err(|e| e.to_string())?;
            let entry = match v.vtype {
                REG_DWORD if v.bytes.len() >= 4 => {
                    let n = i32::from_le_bytes(v.bytes[..4].try_into().expect("4 Bytes"));
                    Some((Kind::Int, serde_json::Value::from(n)))
                }
                REG_QWORD if v.bytes.len() >= 8 => {
                    let f = f64::from_le_bytes(v.bytes[..8].try_into().expect("8 Bytes"));
                    serde_json::Number::from_f64(f).map(|n| (Kind::Float, serde_json::Value::Number(n)))
                }
                REG_BINARY => {
                    let b = v.bytes.strip_suffix(&[0]).unwrap_or(&v.bytes);
                    std::str::from_utf8(b).ok().map(|s| (Kind::Text, serde_json::Value::from(s)))
                }
                _ => None,
            };
            match entry {
                Some((kind, value)) => out.push((name, kind, value)),
                None => skipped.push(name),
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok((out, skipped))
    }

    pub(crate) fn write(key: &str, values: &[(String, Kind, serde_json::Value)]) -> Result<(), String> {
        let k = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(key, KEY_READ | KEY_SET_VALUE)
            .map_err(|e| format!("Registry-Schlüssel nicht schreibbar: {e}"))?;
        for (name, kind, value) in values {
            let rv = match kind {
                Kind::Int => {
                    let n = value.as_i64().and_then(|n| i32::try_from(n).ok()).ok_or_else(|| format!("{name}: Ganzzahl erwartet"))?;
                    RegValue { vtype: REG_DWORD, bytes: n.to_le_bytes().to_vec() }
                }
                Kind::Float => {
                    let f = value.as_f64().ok_or_else(|| format!("{name}: Zahl erwartet"))?;
                    RegValue { vtype: REG_QWORD, bytes: f.to_le_bytes().to_vec() }
                }
                Kind::Text => {
                    let s = value.as_str().ok_or_else(|| format!("{name}: Text erwartet"))?;
                    let mut bytes = s.as_bytes().to_vec();
                    bytes.push(0);
                    RegValue { vtype: REG_BINARY, bytes }
                }
            };
            k.set_raw_value(name, &rv).map_err(|e| format!("{name}: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Kind;
    pub(crate) fn read(_key: &str) -> Result<(Vec<(String, Kind, serde_json::Value)>, Vec<String>), String> {
        Err("PlayerPrefs in der Registry gibt es nur unter Windows".into())
    }
    pub(crate) fn write(_key: &str, _values: &[(String, Kind, serde_json::Value)]) -> Result<(), String> {
        Err("PlayerPrefs in der Registry gibt es nur unter Windows".into())
    }
}

pub(crate) use imp::{read, write};

/// Werte als JSON-Text (eine Zeile pro Wert, Reihenfolge nach Name).
pub(crate) fn to_json(values: &[(String, Kind, serde_json::Value)]) -> String {
    let mut out = String::from("{\n");
    for (i, (name, kind, value)) in values.iter().enumerate() {
        let v = match (kind, value) {
            // Kommazahlen immer mit Nachkommastelle, damit sie als solche erkennbar bleiben.
            (Kind::Float, serde_json::Value::Number(n)) if n.is_f64() && !n.to_string().contains(['.', 'e', 'E']) => format!("{n}.0"),
            _ => value.to_string(),
        };
        out.push_str(&format!("  {}: {}{}\n", serde_json::Value::from(name.as_str()), v, if i + 1 < values.len() { "," } else { "" }));
    }
    out.push('}');
    out
}

/// Liest JSON zurück und ordnet die ursprünglichen Typen zu.
pub(crate) fn from_json(json: &[u8], kinds: &[(String, Kind, serde_json::Value)]) -> Result<Vec<(String, Kind, serde_json::Value)>, String> {
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (name, value) in map {
        let kind = kinds.iter().find(|k| k.0 == name).map(|k| k.1).unwrap_or(match &value {
            serde_json::Value::String(_) => Kind::Text,
            serde_json::Value::Number(n) if n.is_f64() => Kind::Float,
            _ => Kind::Int,
        });
        out.push((name, kind, value));
    }
    Ok(out)
}
