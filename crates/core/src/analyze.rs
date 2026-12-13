//! Generische Analyse einer Datei: Schicht für Schicht auspacken, dann das Format erkennen.
//! Es gibt keinen spielspezifischen Code – nur Container, Kodierungen und
//! selbstbeschreibende Serialisierungsformate.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::{Cursor, Read};
use std::path::Path;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use flate2::{Decompress, FlushDecompress, Status};
use serde::Serialize;

use crate::lzstring;

/// Obergrenze für entpackte Daten pro Datei.
const MAX_OUTPUT: usize = 1536 << 20;
const MAX_LAYERS: usize = 8;
const TEXT_SAMPLE: usize = 64 << 10;
const IMAGE_EXT: &[&str] = &[".png", ".jpg", ".jpeg", ".bmp", ".webp", ".gif"];

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "typ", rename_all = "snake_case")]
pub enum Layer {
    Gzip,
    Zlib,
    Zstd,
    Lz4,
    Zip { entry: String, entries: usize },
    Utf16,
    Hex,
    Base64,
    LzString,
    Xor { key: u8 },
    /// Mehrere zlib-Streams mitten in der Datei (z. B. blockweise komprimierte Spielstände).
    EmbeddedZlib { streams: usize, header_bytes: usize, coverage: f64 },
}

impl Layer {
    pub fn label(&self) -> String {
        match self {
            Layer::Gzip => "gzip".into(),
            Layer::Zlib => "zlib".into(),
            Layer::Zstd => "zstd".into(),
            Layer::Lz4 => "lz4".into(),
            Layer::Zip { entry, entries } => format!("zip[{entry} von {entries}]"),
            Layer::Utf16 => "UTF-16".into(),
            Layer::Hex => "Hex".into(),
            Layer::Base64 => "Base64".into(),
            Layer::LzString => "LZ-String".into(),
            Layer::Xor { key } => format!("XOR 0x{key:02X}"),
            Layer::EmbeddedZlib { streams, .. } => format!("{streams} zlib-Blöcke"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Json,
    Xml,
    Ini,
    KeyValueText,
    PlainText,
    Sqlite,
    Gvas,
    UnrealProperties,
    DotNetBinaryFormatter,
    JavaSerialization,
    RubyMarshal,
    PythonPickle,
    Bson,
    Encrypted,
    UnknownBinary,
    Empty,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::Json => "JSON",
            Format::Xml => "XML",
            Format::Ini => "INI",
            Format::KeyValueText => "Schlüssel-Wert-Text",
            Format::PlainText => "Text",
            Format::Sqlite => "SQLite",
            Format::Gvas => "Unreal GVAS",
            Format::UnrealProperties => "Unreal-Properties",
            Format::DotNetBinaryFormatter => ".NET BinaryFormatter",
            Format::JavaSerialization => "Java-Serialisierung",
            Format::RubyMarshal => "Ruby Marshal",
            Format::PythonPickle => "Python Pickle",
            Format::Bson => "BSON",
            Format::Encrypted => "verschlüsselt?",
            Format::UnknownBinary => "unbekanntes Binärformat",
            Format::Empty => "leer",
        }
    }

    pub fn verdict(self) -> Verdict {
        match self {
            Format::Encrypted => Verdict::Encrypted,
            Format::UnknownBinary => Verdict::UnknownBinary,
            Format::Empty => Verdict::Empty,
            _ => Verdict::Readable,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Readable,
    Encrypted,
    UnknownBinary,
    Empty,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Readable => "Lesbar",
            Verdict::Encrypted => "Verschlüsselt",
            Verdict::UnknownBinary => "Unbekanntes Binärformat",
            Verdict::Empty => "Leer",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Analysis {
    pub size: usize,
    pub layers: Vec<Layer>,
    pub format: Format,
    pub verdict: Verdict,
    pub decoded_size: usize,
    pub entropy: f64,
    pub hints: Vec<String>,
}

impl Analysis {
    /// Das „Rezept“ als lesbare Kette, z. B. `gzip → Base64 → JSON`.
    pub fn chain(&self) -> String {
        let mut parts: Vec<String> = self.layers.iter().map(Layer::label).collect();
        parts.push(self.format.label().to_string());
        parts.join(" → ")
    }
}

pub fn analyze_file(path: &Path) -> std::io::Result<Analysis> {
    Ok(analyze_bytes(&std::fs::read(path)?))
}

pub fn analyze_bytes(data: &[u8]) -> Analysis {
    let mut layers = Vec::new();
    let mut hints = Vec::new();
    let mut cur: Cow<[u8]> = Cow::Borrowed(data);
    let mut embedded_tried = false;
    for _ in 0..MAX_LAYERS {
        match unwrap_once(&cur, &mut embedded_tried, &mut hints) {
            Some((layer, next)) => {
                layers.push(layer);
                cur = Cow::Owned(next);
            }
            None => break,
        }
    }
    let format = classify(&cur, &mut hints);
    Analysis {
        size: data.len(),
        layers,
        format,
        verdict: format.verdict(),
        decoded_size: cur.len(),
        entropy: (entropy(&cur) * 100.0).round() / 100.0,
        hints,
    }
}

/// Wie [`analyze_bytes`], behält aber jede Zwischenstufe: `stages[i]` ist die Ausgabe von `layers[i]`.
/// Der Editor braucht die Stufen, um Änderungen Schicht für Schicht zurückzuschreiben.
pub(crate) fn decode_stages(data: &[u8]) -> (Vec<Layer>, Vec<Vec<u8>>) {
    let mut layers = Vec::new();
    let mut stages: Vec<Vec<u8>> = Vec::new();
    let mut hints = Vec::new();
    let mut embedded_tried = false;
    for _ in 0..MAX_LAYERS {
        let cur: &[u8] = stages.last().map(Vec::as_slice).unwrap_or(data);
        match unwrap_once(cur, &mut embedded_tried, &mut hints) {
            Some((layer, next)) => {
                layers.push(layer);
                stages.push(next);
            }
            None => break,
        }
    }
    (layers, stages)
}

pub(crate) fn classify_body(data: &[u8]) -> Format {
    classify(data, &mut Vec::new())
}

// ---------------------------------------------------------------------------
// Auspacken
// ---------------------------------------------------------------------------

fn unwrap_once(data: &[u8], embedded_tried: &mut bool, hints: &mut Vec<String>) -> Option<(Layer, Vec<u8>)> {
    if data.is_empty() || magic_format(data).is_some() {
        return None;
    }
    if data.starts_with(&[0x1F, 0x8B]) {
        if let Some(out) = read_limited(flate2::read::MultiGzDecoder::new(data)) {
            return Some((Layer::Gzip, out));
        }
    }
    if data.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        if let Some(out) = zstd::stream::read::Decoder::new(Cursor::new(data)).ok().and_then(read_limited) {
            return Some((Layer::Zstd, out));
        }
    }
    if data.starts_with(&[0x04, 0x22, 0x4D, 0x18]) {
        if let Some(out) = read_limited(lz4_flex::frame::FrameDecoder::new(Cursor::new(data))) {
            return Some((Layer::Lz4, out));
        }
    }
    if data.starts_with(b"PK\x03\x04") {
        if let Some(r) = unzip(data, hints) {
            return Some(r);
        }
    }
    if data.len() > 2 && is_zlib_header(data[0], data[1]) {
        if let Some((out, _)) = inflate_zlib(data, MAX_OUTPUT) {
            if !out.is_empty() {
                return Some((Layer::Zlib, out));
            }
        }
    }
    if let Some(out) = decode_utf16(data) {
        return Some((Layer::Utf16, out));
    }
    if let Some(s) = compact_ascii(data) {
        if let Some(r) = decode_text_encoding(&s) {
            return Some(r);
        }
    }
    if !looks_like_text(data) {
        if let Some((key, out)) = detect_xor(data) {
            return Some((Layer::Xor { key }, out));
        }
        if !*embedded_tried && data.len() >= 64 {
            *embedded_tried = true;
            if let Some(r) = embedded_zlib(data, hints) {
                return Some(r);
            }
        }
    }
    None
}

fn read_limited<R: Read>(r: R) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    r.take(MAX_OUTPUT as u64).read_to_end(&mut out).ok()?;
    (!out.is_empty()).then_some(out)
}

fn unzip(data: &[u8], hints: &mut Vec<String>) -> Option<(Layer, Vec<u8>)> {
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).ok()?;
    let mut names = Vec::new();
    let mut best: Option<(usize, u64, String)> = None;
    for i in 0..archive.len() {
        let file = archive.by_index(i).ok()?;
        let name = file.name().to_string();
        names.push(name.clone());
        let lower = name.to_lowercase();
        if file.is_dir() || IMAGE_EXT.iter().any(|e| lower.ends_with(e)) {
            continue;
        }
        if best.as_ref().map_or(true, |b| file.size() > b.1) {
            best = Some((i, file.size(), name));
        }
    }
    let (idx, _, name) = best?;
    let mut out = Vec::new();
    archive.by_index(idx).ok()?.take(MAX_OUTPUT as u64).read_to_end(&mut out).ok()?;
    let shown: Vec<String> = names.iter().take(10).cloned().collect();
    hints.push(format!("Zip-Inhalt: {}", shown.join(", ")));
    Some((Layer::Zip { entry: name, entries: archive.len() }, out))
}

fn is_zlib_header(cmf: u8, flg: u8) -> bool {
    cmf == 0x78 && ((u16::from(cmf) << 8) | u16::from(flg)) % 31 == 0 && flg & 0x20 == 0
}

/// Dekomprimiert genau einen zlib-Stream. Liefert Ausgabe und Anzahl gelesener Bytes.
fn inflate_zlib(input: &[u8], cap: usize) -> Option<(Vec<u8>, usize)> {
    let mut d = Decompress::new(true);
    let mut out: Vec<u8> = Vec::with_capacity(64 << 10);
    loop {
        if out.len() == out.capacity() {
            if out.len() >= cap {
                return None;
            }
            out.reserve(out.len().clamp(64 << 10, cap - out.len()));
        }
        let (in_before, out_before) = (d.total_in(), out.len());
        let status = d.decompress_vec(&input[in_before as usize..], &mut out, FlushDecompress::None).ok()?;
        if status == Status::StreamEnd {
            return Some((out, d.total_in() as usize));
        }
        if d.total_in() == in_before && out.len() == out_before {
            return None;
        }
    }
}

pub(crate) struct Stream {
    pub(crate) offset: usize,
    pub(crate) consumed: usize,
    pub(crate) data: Vec<u8>,
}

pub(crate) fn scan_zlib(data: &[u8]) -> Vec<Stream> {
    let mut streams = Vec::new();
    let mut total = 0usize;
    let mut i = 0usize;
    while i + 2 <= data.len() && total < MAX_OUTPUT {
        let Some(rel) = memchr::memchr(0x78, &data[i..]) else { break };
        let p = i + rel;
        if p + 2 <= data.len() && is_zlib_header(data[p], data[p + 1]) {
            if let Some((out, used)) = inflate_zlib(&data[p..], MAX_OUTPUT - total) {
                if out.len() >= 64 {
                    total += out.len();
                    streams.push(Stream { offset: p, consumed: used, data: out });
                    i = p + used;
                    continue;
                }
            }
        }
        i = p + 1;
    }
    streams
}

fn embedded_zlib(data: &[u8], hints: &mut Vec<String>) -> Option<(Layer, Vec<u8>)> {
    let streams = scan_zlib(data);
    if streams.is_empty() {
        return None;
    }
    let covered: usize = streams.iter().map(|s| s.consumed).sum();
    let coverage = covered as f64 / data.len() as f64;
    if coverage < 0.5 {
        hints.push(format!(
            "{} eingebettete zlib-Blöcke gefunden, decken aber nur {:.0} % der Datei ab",
            streams.len(),
            coverage * 100.0
        ));
        return None;
    }
    let header_bytes = streams[0].offset;
    let count = streams.len();
    let mut out = Vec::with_capacity(streams.iter().map(|s| s.data.len()).sum());
    for s in streams {
        out.extend_from_slice(&s.data);
    }
    if header_bytes > 0 {
        hints.push(format!("{header_bytes} Bytes unkomprimierter Kopfbereich vor dem ersten Block"));
    }
    Some((Layer::EmbeddedZlib { streams: count, header_bytes, coverage: (coverage * 1000.0).round() / 1000.0 }, out))
}

fn decode_utf16(data: &[u8]) -> Option<Vec<u8>> {
    let (body, big_endian) = if data.starts_with(&[0xFF, 0xFE]) {
        (&data[2..], false)
    } else if data.starts_with(&[0xFE, 0xFF]) {
        (&data[2..], true)
    } else {
        if data.len() < 8 || data.len() % 2 != 0 {
            return None;
        }
        let n = data.len().min(512) / 2;
        let high_zero = (0..n).filter(|&i| data[2 * i + 1] == 0).count();
        let low_set = (0..n).filter(|&i| data[2 * i] != 0).count();
        if high_zero * 100 < n * 95 || low_set * 100 < n * 95 {
            return None;
        }
        (data, false)
    };
    let units: Vec<u16> = body
        .chunks_exact(2)
        .map(|c| if big_endian { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
        .collect();
    let bytes = String::from_utf16(&units).ok()?.into_bytes();
    looks_like_text(&bytes).then_some(bytes)
}

/// Text ohne Leerzeichen (Zeilenumbrüche erlaubt) – Kandidat für Hex/Base64/LZ-String.
fn compact_ascii(data: &[u8]) -> Option<String> {
    if data.len() < 24 || !data.is_ascii() {
        return None;
    }
    let s: String = std::str::from_utf8(data).ok()?.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
    let s = s.trim();
    (s.len() >= 24 && !s.contains(char::is_whitespace)).then(|| s.to_string())
}

fn decode_text_encoding(s: &str) -> Option<(Layer, Vec<u8>)> {
    if s.len() >= 32 && s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        let out: Option<Vec<u8>> = (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
            .collect();
        return out.map(|o| (Layer::Hex, o));
    }
    if !s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=-_".contains(&b)) {
        return None;
    }
    if !s.contains(['-', '_']) {
        if let Some(text) = lzstring::decompress_from_base64(s) {
            let bytes = text.into_bytes();
            if bytes.len() >= 8 && looks_like_text(&bytes) {
                return Some((Layer::LzString, bytes));
            }
        }
    }
    for engine in [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD] {
        if let Ok(out) = engine.decode(s) {
            if out.len() >= 16 {
                return Some((Layer::Base64, out));
            }
        }
    }
    None
}

/// Ein-Byte-XOR: der häufigste „Schutz“, der Text nur unlesbar macht.
fn detect_xor(data: &[u8]) -> Option<(u8, Vec<u8>)> {
    let sample = &data[..data.len().min(4096)];
    if sample.len() < 32 {
        return None;
    }
    // Mehrere Schlüssel können „lesbaren“ Text ergeben (z. B. 0x5A und 0x59 vertauschen nur
    // Buchstaben untereinander) – deshalb den Kandidaten mit der natürlichsten Zeichenverteilung nehmen.
    let mut best: Option<(u8, u32)> = None;
    for key in 1u8..=255 {
        let (mut printable, mut letters, mut score) = (0usize, 0usize, 0u32);
        for &b in sample {
            let c = b ^ key;
            if (0x20..0x7F).contains(&c) || matches!(c, b'\t' | b'\n' | b'\r') {
                printable += 1;
            }
            if c.is_ascii_alphabetic() {
                letters += 1;
            }
            score += match c {
                b' ' | b'\n' => 3,
                b'e' | b't' | b'a' | b'o' | b'i' | b'n' | b's' | b'r' | b'l' => 2,
                b'=' | b':' | b'"' | b',' | b'{' | b'}' | b'[' | b']' | b'0'..=b'9' => 1,
                _ => 0,
            };
        }
        if printable * 100 >= sample.len() * 98 && letters * 100 >= sample.len() * 30 && best.map_or(true, |b| score > b.1) {
            best = Some((key, score));
        }
    }
    let (key, _) = best?;
    let out: Vec<u8> = data.iter().map(|b| b ^ key).collect();
    looks_like_text(&out).then_some((key, out))
}

// ---------------------------------------------------------------------------
// Format erkennen
// ---------------------------------------------------------------------------

fn magic_format(data: &[u8]) -> Option<Format> {
    const BINARY_FORMATTER: [u8; 13] = [0, 1, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0];
    const MARSHAL_TYPES: &[u8] = b"0TFi:\"I[{oulfcmSe@;Cd/U";
    if data.starts_with(b"SQLite format 3\0") {
        return Some(Format::Sqlite);
    }
    if data.starts_with(b"GVAS") {
        return Some(Format::Gvas);
    }
    if data.starts_with(&[0xAC, 0xED, 0x00, 0x05]) {
        return Some(Format::JavaSerialization);
    }
    if data.starts_with(&BINARY_FORMATTER) {
        return Some(Format::DotNetBinaryFormatter);
    }
    if data.len() >= 3 && data[0] == 4 && data[1] == 8 && MARSHAL_TYPES.contains(&data[2]) {
        return Some(Format::RubyMarshal);
    }
    if data.len() >= 3 && data[0] == 0x80 && (2..=5).contains(&data[1]) && data.last() == Some(&b'.') {
        return Some(Format::PythonPickle);
    }
    if data.len() >= 5 {
        let len = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
        if len == data.len() && data[len - 1] == 0 && matches!(data[4], 0x01..=0x13 | 0x7F | 0xFF) {
            return Some(Format::Bson);
        }
    }
    None
}

fn classify(data: &[u8], hints: &mut Vec<String>) -> Format {
    if data.is_empty() {
        return Format::Empty;
    }
    if let Some(f) = magic_format(data) {
        return f;
    }
    if looks_like_text(data) {
        return classify_text(data);
    }
    if let Some(types) = unreal_property_types(data) {
        hints.push(format!("Unreal-Property-Typen: {}", types.join(", ")));
        return Format::UnrealProperties;
    }
    if data.len() >= 8 && data[..4].iter().all(u8::is_ascii_alphanumeric) {
        hints.push(format!("Signatur am Dateianfang: „{}“", String::from_utf8_lossy(&data[..4])));
    }
    if looks_random(data) {
        hints.push("Hohe Entropie ohne bekannte Signatur: verschlüsselt oder mit unbekanntem Verfahren komprimiert".into());
        if data.len() % 16 == 0 {
            hints.push("Länge ist ein Vielfaches von 16 (passt zu AES)".into());
        }
        return Format::Encrypted;
    }
    if data.len() >= 2048 {
        let tail = &data[data.len() / 2..];
        if looks_random(tail) {
            hints.push("Hintere Dateihälfte hat hohe Entropie: Kopfdaten + verschlüsselter/komprimierter Block".into());
            return Format::Encrypted;
        }
    }
    if data.len() < 256 {
        hints.push("Zu klein für eine sichere Einordnung".into());
    }
    let (count, sample) = printable_strings(data, 8);
    if count > 0 {
        hints.push(format!("{count} lesbare Zeichenketten, z. B.: {}", sample.join(", ")));
    }
    Format::UnknownBinary
}

fn classify_text(data: &[u8]) -> Format {
    let data = data.strip_prefix(&[0xEFu8, 0xBB, 0xBF][..]).unwrap_or(data);
    let first = data.iter().find(|b| !b.is_ascii_whitespace()).copied();
    if matches!(first, Some(b'{' | b'[')) {
        let mut values = serde_json::Deserializer::from_slice(data).into_iter::<serde::de::IgnoredAny>();
        if matches!(values.next(), Some(Ok(_))) {
            return Format::Json;
        }
    }
    if first == Some(b'<') && data.contains(&b'>') {
        return Format::Xml;
    }

    let text = String::from_utf8_lossy(&data[..data.len().min(1 << 20)]);
    let (mut lines, mut sections, mut assignments, mut key_values) = (0usize, 0usize, 0usize, 0usize);
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';') && !l.starts_with("//"))
    {
        lines += 1;
        if line.starts_with('[') && line.ends_with(']') {
            sections += 1;
        } else if matches!(line, "{" | "}") {
            key_values += 1;
        } else if let Some(i) = line.find(['=', ':']) {
            if i > 0 {
                key_values += 1;
                if line.as_bytes()[i] == b'=' {
                    assignments += 1;
                }
            }
        }
    }
    if lines == 0 {
        Format::PlainText
    } else if sections > 0 && (sections + assignments) * 10 >= lines * 7 {
        Format::Ini
    } else if key_values * 10 >= lines * 6 {
        Format::KeyValueText
    } else {
        Format::PlainText
    }
}

/// Unreal serialisiert Properties mit Namen und Typ („IntProperty\0“ …) – selbstbeschreibend.
fn unreal_property_types(data: &[u8]) -> Option<Vec<String>> {
    let mut hits = 0;
    let mut types = BTreeSet::new();
    for pos in memchr::memmem::find_iter(data, b"Property\0") {
        let start = data[..pos].iter().rev().take(24).take_while(|b| b.is_ascii_alphanumeric()).count();
        let name = &data[pos - start..pos];
        if name.first().is_some_and(u8::is_ascii_uppercase) {
            hits += 1;
            types.insert(format!("{}Property", String::from_utf8_lossy(name)));
        }
        if hits >= 2000 {
            break;
        }
    }
    (hits >= 5).then(|| types.into_iter().take(10).collect())
}

pub fn looks_like_text(data: &[u8]) -> bool {
    if data.is_empty() {
        return false;
    }
    let sample = &data[..data.len().min(TEXT_SAMPLE)];
    if sample.contains(&0) {
        return false;
    }
    if let Err(e) = std::str::from_utf8(sample) {
        if e.error_len().is_some() {
            return false;
        }
    }
    let ok = sample
        .iter()
        .filter(|&&b| (b >= 0x20 && b != 0x7F) || matches!(b, b'\t' | b'\n' | b'\r'))
        .count();
    ok * 100 >= sample.len() * 97
}

pub fn entropy(data: &[u8]) -> f64 {
    if data.is_empty() {
        return 0.0;
    }
    let mut counts = [0u64; 256];
    for &b in data {
        counts[b as usize] += 1;
    }
    let n = data.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

/// Ist die Entropie so hoch wie bei Zufallsdaten dieser Länge? (Miller-Madow-Korrektur
/// für kleine Stichproben.)
fn looks_random(data: &[u8]) -> bool {
    if data.len() < 256 {
        return false;
    }
    let expected = 8.0 - 255.0 / (2.0 * data.len() as f64 * std::f64::consts::LN_2);
    entropy(data) >= expected - 0.1
}

fn printable_strings(data: &[u8], max: usize) -> (usize, Vec<String>) {
    let data = &data[..data.len().min(4 << 20)];
    let mut count = 0;
    let mut sample: Vec<String> = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..=data.len() {
        if i < data.len() && (0x20..0x7F).contains(&data[i]) {
            start.get_or_insert(i);
            continue;
        }
        let Some(s) = start.take() else { continue };
        let run = &data[s..i];
        if run.len() >= 6 && run.iter().filter(|b| b.is_ascii_alphabetic()).count() * 2 >= run.len() {
            count += 1;
            let t = String::from_utf8_lossy(&run[..run.len().min(40)]).trim().to_string();
            if sample.len() < max && !sample.contains(&t) {
                sample.push(t);
            }
        }
    }
    (count, sample)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn json_plain() {
        let a = analyze_bytes(br#"{"gold": 100, "level": 3}"#);
        assert_eq!(a.format, Format::Json);
        assert!(a.layers.is_empty());
    }

    #[test]
    fn base64_of_gzip_json() {
        let json = br#"{"player":{"name":"Test","gold":12345,"inventory":[1,2,3]}}"#;
        let encoded = STANDARD.encode(gzip(json));
        let a = analyze_bytes(encoded.as_bytes());
        assert_eq!(a.chain(), "Base64 → gzip → JSON");
    }

    #[test]
    fn xor_text() {
        let text = b"[Player]\nname=Test\ngold=12345\nlevel=7\n[World]\nseed=42\nday=13\n";
        let xored: Vec<u8> = text.iter().map(|b| b ^ 0x5A).collect();
        let a = analyze_bytes(&xored);
        assert_eq!(a.chain(), "XOR 0x5A → INI");
    }

    #[test]
    fn embedded_zlib_chunks_with_header() {
        let mut body = Vec::new();
        for i in 0..50 {
            body.extend_from_slice(format!("{}", i).as_bytes());
            body.extend_from_slice(b"IntProperty\0\x04\0\0\0");
            body.extend_from_slice(&(i as u32).to_le_bytes());
            body.extend_from_slice(b"StructProperty\0None\0");
        }
        let mut file = b"HEADER-with-some-binary-\x01\x02\x03\x00\x00".to_vec();
        for chunk in body.chunks(300) {
            file.extend_from_slice(&[0xC1, 0x83, 0x2A, 0x9E, 0, 0, 0, 0]);
            file.extend_from_slice(&zlib(chunk));
        }
        let a = analyze_bytes(&file);
        assert!(matches!(a.layers.as_slice(), [Layer::EmbeddedZlib { .. }]), "{:?}", a.layers);
        assert_eq!(a.format, Format::UnrealProperties);
    }

    #[test]
    fn random_data_is_encrypted() {
        // Einfacher LCG als deterministische Pseudo-Zufallsquelle.
        let mut x: u64 = 0x1234_5678;
        let data: Vec<u8> = (0..8192)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (x >> 56) as u8
            })
            .collect();
        assert_eq!(analyze_bytes(&data).format, Format::Encrypted);
    }

    #[test]
    fn utf16_ini() {
        let text = "[Settings]\r\nVolume=80\r\nName=Spieler\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        for u in text.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(analyze_bytes(&bytes).chain(), "UTF-16 → INI");
    }
}
