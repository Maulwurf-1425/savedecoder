//! Erkannte Schichten rückwärts anwenden. Unveränderte Teile werden immer Byte für Byte
//! aus dem Original übernommen – neu kodiert wird nur, was sich wirklich geändert hat.

use std::io::Write;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use flate2::Compression;

use crate::analyze::{self, Layer};
use crate::lzstring;

pub(crate) fn can_encode(layer: &Layer) -> Result<(), String> {
    match layer {
        Layer::Xor { .. } => Err("Verschleierte Dateien werden nicht zurückgeschrieben".into()),
        _ => Ok(()),
    }
}

/// Baut die Datei aus dem geänderten Inhalt neu auf.
pub(crate) fn rebuild(
    original: &[u8],
    layers: &[Layer],
    stages: &[Vec<u8>],
    new_body: Vec<u8>,
) -> Result<(Vec<u8>, Vec<String>), String> {
    let mut warnings = Vec::new();
    let mut cur = new_body;
    for i in (0..layers.len()).rev() {
        let input_old: &[u8] = if i == 0 { original } else { &stages[i - 1] };
        if cur == stages[i] {
            // Ab hier abwärts ist alles unverändert.
            return Ok((original.to_vec(), warnings));
        }
        cur = encode_layer(&layers[i], input_old, &stages[i], &cur, &mut warnings)?;
    }
    Ok((cur, warnings))
}

fn encode_layer(layer: &Layer, input_old: &[u8], output_old: &[u8], new: &[u8], warnings: &mut Vec<String>) -> Result<Vec<u8>, String> {
    let io = |e: std::io::Error| e.to_string();
    match layer {
        Layer::Gzip => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
            e.write_all(new).map_err(io)?;
            e.finish().map_err(io)
        }
        Layer::Zlib => zlib(new, input_old.get(1).copied().unwrap_or(0x9C)),
        Layer::Zstd => zstd::encode_all(new, 3).map_err(io),
        Layer::Lz4 => {
            let mut e = lz4_flex::frame::FrameEncoder::new(Vec::new());
            e.write_all(new).map_err(io)?;
            e.finish().map_err(|e| e.to_string())
        }
        Layer::Utf16 => {
            let text = std::str::from_utf8(new).map_err(|_| "Kein gültiger Text".to_string())?;
            let (bom, big_endian): (&[u8], bool) = if input_old.starts_with(&[0xFE, 0xFF]) {
                (&[0xFE, 0xFF], true)
            } else if input_old.starts_with(&[0xFF, 0xFE]) {
                (&[0xFF, 0xFE], false)
            } else {
                (&[], false)
            };
            let mut out = bom.to_vec();
            for u in text.encode_utf16() {
                out.extend_from_slice(&if big_endian { u.to_be_bytes() } else { u.to_le_bytes() });
            }
            Ok(out)
        }
        Layer::Hex => {
            let upper = input_old.iter().any(|b| (b'A'..=b'F').contains(b));
            let hex: String = new.iter().map(|b| if upper { format!("{b:02X}") } else { format!("{b:02x}") }).collect();
            Ok(like_original(input_old, &hex))
        }
        Layer::Base64 => {
            let old = String::from_utf8_lossy(input_old);
            let url = old.contains(['-', '_']);
            let padded = old.trim_end().ends_with('=');
            let engine = match (url, padded) {
                (true, true) => &URL_SAFE,
                (true, false) => &URL_SAFE_NO_PAD,
                (false, false) if old.trim().len() % 4 != 0 => &STANDARD_NO_PAD,
                _ => &STANDARD,
            };
            Ok(like_original(input_old, &engine.encode(new)))
        }
        Layer::LzString => {
            let text = std::str::from_utf8(new).map_err(|_| "Kein gültiger Text".to_string())?;
            Ok(like_original(input_old, &lzstring::compress_to_base64(text)))
        }
        Layer::EmbeddedZlib { .. } => embedded(input_old, output_old, new, warnings),
        Layer::Zip { entry, .. } => rezip(input_old, entry, new),
        Layer::Xor { .. } => Err(can_encode(layer).unwrap_err()),
    }
}

fn zlib(data: &[u8], flg: u8) -> Result<Vec<u8>, String> {
    // Kompressionsstufe aus dem Original-Header übernehmen (FLEVEL-Bits).
    let level = match flg >> 6 {
        0 => 1,
        1 => 5,
        2 => 6,
        _ => 9,
    };
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), Compression::new(level));
    e.write_all(data).map_err(|e| e.to_string())?;
    e.finish().map_err(|e| e.to_string())
}

/// Leerraum am Anfang/Ende und Zeilenumbruch-Länge des Originals übernehmen.
fn like_original(old: &[u8], compact: &str) -> Vec<u8> {
    let old = String::from_utf8_lossy(old);
    let lead = &old[..old.len() - old.trim_start().len()];
    let trail = &old[old.trim_end().len()..];
    let body = old.trim();
    let newline = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::from(lead);
    match body.find('\n').map(|i| body[..i].trim_end_matches('\r').len()) {
        Some(width) if width > 0 => {
            let chunks: Vec<&str> = compact.as_bytes().chunks(width).map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
            out.push_str(&chunks.join(newline));
        }
        _ => out.push_str(compact),
    }
    out.push_str(trail);
    out.into_bytes()
}

/// Blockweise komprimierte Datei: nur geänderte Blöcke neu komprimieren und deren
/// Größenangaben im Blockkopf anpassen.
fn embedded(input_old: &[u8], output_old: &[u8], new: &[u8], warnings: &mut Vec<String>) -> Result<Vec<u8>, String> {
    if new.len() != output_old.len() {
        return Err("Bei blockweise komprimierten Dateien sind nur Änderungen ohne Längenänderung möglich \
                    (z. B. Zahlen, aber keine Texte anderer Länge)"
            .into());
    }
    let streams = analyze::scan_zlib(input_old);
    if streams.iter().map(|s| s.data.len()).sum::<usize>() != output_old.len() {
        return Err("Blockstruktur ließ sich nicht reproduzieren – nichts geändert".into());
    }
    let mut out = Vec::with_capacity(input_old.len() + 1024);
    let (mut prev, mut body_pos, mut changed, mut shift) = (0usize, 0usize, 0usize, 0i64);
    for (n, s) in streams.iter().enumerate() {
        let gap = &input_old[prev..s.offset];
        let old_comp = &input_old[s.offset..s.offset + s.consumed];
        let plain = &new[body_pos..body_pos + s.data.len()];
        if plain == s.data.as_slice() {
            out.extend_from_slice(gap);
            out.extend_from_slice(old_comp);
        } else {
            let comp = zlib(plain, old_comp[1])?;
            let (gap, hits) = patch_size_fields(gap, s.consumed as u64, comp.len() as u64);
            if hits == 0 {
                warnings.push(format!("Block {}: keine Größenangabe im Blockkopf gefunden – das Spiel könnte die Datei ablehnen", n + 1));
            }
            shift += comp.len() as i64 - s.consumed as i64;
            changed += 1;
            out.extend_from_slice(&gap);
            out.extend_from_slice(&comp);
        }
        prev = s.offset + s.consumed;
        body_pos += s.data.len();
    }
    out.extend_from_slice(&input_old[prev..]);
    warnings.push(format!("{changed} von {} komprimierten Blöcken neu geschrieben", streams.len()));
    if shift != 0 {
        warnings.push(format!(
            "Nachfolgende Blöcke verschieben sich um {shift:+} Bytes. Größenangaben in den Blockköpfen wurden angepasst; \
             falls das Spiel zusätzlich absolute Positionen speichert, wurden diese nicht verändert."
        ));
    }
    Ok(out)
}

/// Ersetzt im Blockkopf alle Little-Endian-Felder (u64, sonst u32) mit der alten komprimierten Größe.
fn patch_size_fields(gap: &[u8], old: u64, new: u64) -> (Vec<u8>, usize) {
    let mut g = gap.to_vec();
    let mut covered = vec![false; g.len()];
    let mut hits = 0;
    let mut i = 0;
    while i + 8 <= g.len() {
        if g[i..i + 8] == old.to_le_bytes() {
            g[i..i + 8].copy_from_slice(&new.to_le_bytes());
            covered[i..i + 8].fill(true);
            hits += 1;
            i += 8;
        } else {
            i += 1;
        }
    }
    if let (Ok(old32), Ok(new32)) = (u32::try_from(old), u32::try_from(new)) {
        let mut i = 0;
        while i + 4 <= g.len() {
            if !covered[i] && g[i..i + 4] == old32.to_le_bytes() {
                g[i..i + 4].copy_from_slice(&new32.to_le_bytes());
                hits += 1;
                i += 4;
            } else {
                i += 1;
            }
        }
    }
    (g, hits)
}

/// Zip neu schreiben: der geänderte Eintrag wird neu komprimiert, alle anderen roh kopiert.
fn rezip(input_old: &[u8], entry: &str, new: &[u8]) -> Result<Vec<u8>, String> {
    let err = |e: zip::result::ZipError| e.to_string();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(input_old)).map_err(err)?;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let mut found = false;
    for i in 0..archive.len() {
        let file = archive.by_index_raw(i).map_err(err)?;
        if file.name() == entry {
            found = true;
            let method = file.compression();
            let name = file.name().to_string();
            drop(file);
            let opts = zip::write::SimpleFileOptions::default().compression_method(method);
            w.start_file(name, opts).map_err(|e| format!("Zip-Eintrag kann nicht neu geschrieben werden: {e}"))?;
            w.write_all(new).map_err(|e| e.to_string())?;
        } else {
            w.raw_copy_file(file).map_err(err)?;
        }
    }
    if !found {
        return Err(format!("Zip-Eintrag „{entry}“ nicht gefunden"));
    }
    Ok(w.finish().map_err(err)?.into_inner())
}
