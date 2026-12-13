//! LZ-String (`compressToBase64` / `decompressFromBase64`), eine in JavaScript-/HTML5-Spielen
//! verbreitete Bibliothek (z. B. RPG Maker MV/MZ).

use std::collections::{HashMap, HashSet};

const KEY: &[u8; 65] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=";
const MAX_RESULT_UNITS: usize = 256 << 20;

pub fn decompress_from_base64(input: &str) -> Option<String> {
    let mut rev = [u8::MAX; 256];
    for (i, &c) in KEY.iter().enumerate() {
        rev[c as usize] = i as u8;
    }
    let vals: Vec<u32> = input
        .bytes()
        .map(|b| match rev[b as usize] {
            u8::MAX => None,
            v => Some(u32::from(v)),
        })
        .collect::<Option<_>>()?;
    let units = decompress(&vals, 32)?;
    String::from_utf16(&units).ok()
}

struct BitReader<'a> {
    vals: &'a [u32],
    val: u32,
    position: u32,
    index: usize,
    reset: u32,
}

impl BitReader<'_> {
    fn bits(&mut self, n: u32) -> u32 {
        let mut bits = 0;
        let mut power = 1u32;
        let max = 1u32 << n;
        while power != max {
            let resb = self.val & self.position;
            self.position >>= 1;
            if self.position == 0 {
                self.position = self.reset;
                self.val = self.vals.get(self.index).copied().unwrap_or(0);
                self.index += 1;
            }
            if resb > 0 {
                bits |= power;
            }
            power <<= 1;
        }
        bits
    }
}

fn decompress(vals: &[u32], reset: u32) -> Option<Vec<u16>> {
    let mut r = BitReader { vals, val: *vals.first()?, position: reset, index: 1, reset };
    // Einträge 0–2 sind Steuercodes und werden nie als Wörterbucheintrag gelesen.
    let mut dict: Vec<Vec<u16>> = vec![Vec::new(), Vec::new(), Vec::new()];
    let mut enlarge_in: i64 = 4;
    let mut num_bits: u32 = 3;

    let first = match r.bits(2) {
        0 => r.bits(8) as u16,
        1 => r.bits(16) as u16,
        2 => return Some(Vec::new()),
        _ => return None,
    };
    dict.push(vec![first]);
    let mut w = vec![first];
    let mut result = vec![first];

    loop {
        if r.index > vals.len() {
            return None;
        }
        let mut c = r.bits(num_bits) as usize;
        match c {
            0 | 1 => {
                let ch = r.bits(if c == 0 { 8 } else { 16 }) as u16;
                dict.push(vec![ch]);
                c = dict.len() - 1;
                enlarge_in -= 1;
            }
            2 => return Some(result),
            _ => {}
        }
        if enlarge_in == 0 {
            enlarge_in = 1 << num_bits;
            num_bits += 1;
        }
        let entry = if c < dict.len() {
            dict[c].clone()
        } else if c == dict.len() {
            let mut e = w.clone();
            e.push(w[0]);
            e
        } else {
            return None;
        };
        if entry.is_empty() {
            return None;
        }
        result.extend_from_slice(&entry);
        let mut next = w;
        next.push(entry[0]);
        dict.push(next);
        enlarge_in -= 1;
        w = entry;
        if enlarge_in == 0 {
            enlarge_in = 1 << num_bits;
            num_bits += 1;
        }
        if num_bits > 24 || result.len() > MAX_RESULT_UNITS {
            return None;
        }
    }
}

struct BitWriter {
    data: String,
    val: u32,
    pos: u32,
}

impl BitWriter {
    fn bit(&mut self, b: u32) {
        self.val = (self.val << 1) | b;
        if self.pos == 5 {
            self.pos = 0;
            self.data.push(KEY[self.val as usize] as char);
            self.val = 0;
        } else {
            self.pos += 1;
        }
    }

    fn value(&mut self, mut v: u32, n: u32) {
        for _ in 0..n {
            self.bit(v & 1);
            v >>= 1;
        }
    }
}

struct Compressor {
    out: BitWriter,
    dict: HashMap<Vec<u16>, u32>,
    to_create: HashSet<Vec<u16>>,
    enlarge_in: u32,
    dict_size: u32,
    num_bits: u32,
}

impl Compressor {
    fn grow(&mut self) {
        self.enlarge_in -= 1;
        if self.enlarge_in == 0 {
            self.enlarge_in = 1 << self.num_bits;
            self.num_bits += 1;
        }
    }

    fn emit(&mut self, w: &[u16]) {
        if self.to_create.remove(w) {
            if w[0] < 256 {
                self.out.value(0, self.num_bits);
                self.out.value(u32::from(w[0]), 8);
            } else {
                self.out.value(1, self.num_bits);
                self.out.value(u32::from(w[0]), 16);
            }
            self.grow();
        } else {
            self.out.value(self.dict[w], self.num_bits);
        }
        self.grow();
    }
}

/// Gegenstück zu [`decompress_from_base64`], entspricht `LZString.compressToBase64`.
pub fn compress_to_base64(input: &str) -> String {
    let mut c = Compressor {
        out: BitWriter { data: String::new(), val: 0, pos: 0 },
        dict: HashMap::new(),
        to_create: HashSet::new(),
        enlarge_in: 2,
        dict_size: 3,
        num_bits: 2,
    };
    let mut w: Vec<u16> = Vec::new();
    for unit in input.encode_utf16() {
        let ch = vec![unit];
        if !c.dict.contains_key(&ch) {
            c.dict.insert(ch.clone(), c.dict_size);
            c.dict_size += 1;
            c.to_create.insert(ch.clone());
        }
        let mut wc = w.clone();
        wc.push(unit);
        if c.dict.contains_key(&wc) {
            w = wc;
        } else {
            c.emit(&w);
            c.dict.insert(wc, c.dict_size);
            c.dict_size += 1;
            w = ch;
        }
    }
    if !w.is_empty() {
        c.emit(&w);
    }
    let num_bits = c.num_bits;
    c.out.value(2, num_bits);
    loop {
        c.out.val <<= 1;
        if c.out.pos == 5 {
            c.out.data.push(KEY[c.out.val as usize] as char);
            break;
        }
        c.out.pos += 1;
    }
    let pad = (4 - c.out.data.len() % 4) % 4;
    c.out.data + &"=".repeat(pad)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let long = r#"{"party":{"actors":[1,2,3],"gold":5000},"map":{"mapId":7}}"#.repeat(200);
        for s in [r#"{"gold":100}"#, "a", "abababababababab", "Größe: 12 € – 日本語", long.as_str()] {
            let packed = compress_to_base64(s);
            assert_eq!(decompress_from_base64(&packed).as_deref(), Some(s), "Eingabe: {s:.40}");
        }
    }
}
