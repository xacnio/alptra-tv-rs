//! Text from the daemon, the channel database and DVB service information.

use encoding_rs::{Encoding, ISO_8859_15, ISO_8859_5, ISO_8859_7, UTF_16BE, WINDOWS_1252, WINDOWS_1254};

/// Strict UTF-8, falling back to CP1254 when the bytes are not valid UTF-8.
/// Daemon events are UTF-8, STATUS replies and database text are Latin-5.
pub fn decode_dtv(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => WINDOWS_1254.decode_without_bom_handling(bytes).0.into_owned(),
    }
}

/// Daemon commands are plain ASCII.
pub fn encode_command(line: &str) -> Vec<u8> {
    line.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect()
}

const HIGH_FIRST: u32 = 0xA0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Table {
    Iso6937,
    Latin1,
    Latin5,
    Latin9,
    Cyrillic,
    Greek,
    Utf8,
    Utf16Be,
}

/// DVB service information text (EN 300 468 Annex A). Control codes become
/// spaces, trailing space is dropped.
pub fn decode_dvb(source: &[u8]) -> String {
    if source.is_empty() {
        return String::new();
    }
    let (table, at) = pick_table(source);
    let body = if at >= source.len() { &[][..] } else { &source[at..] };
    let text = match table {
        Table::Utf8 => controls(&String::from_utf8_lossy(body)),
        Table::Utf16Be => controls(&UTF_16BE.decode_without_bom_handling(body).0),
        Table::Iso6937 => iso6937(body),
        // C1 bytes are blanked first, so the WHATWG tables match ISO 8859 here.
        Table::Latin5 => single_byte(body, WINDOWS_1254),
        Table::Latin9 => single_byte(body, ISO_8859_15),
        Table::Cyrillic => single_byte(body, ISO_8859_5),
        Table::Greek => single_byte(body, ISO_8859_7),
        Table::Latin1 => single_byte(body, WINDOWS_1252),
    };
    text.trim_end().to_owned()
}

fn pick_table(source: &[u8]) -> (Table, usize) {
    if source.is_empty() || source[0] >= 0x20 {
        return (Table::Iso6937, 0);
    }
    match source[0] {
        0x01 => (Table::Cyrillic, 1),
        0x03 => (Table::Greek, 1),
        0x05 => (Table::Latin5, 1),
        0x0B => (Table::Latin9, 1),
        0x10 => {
            if source.len() < 3 {
                return (Table::Latin1, 1);
            }
            let table = match source[2] {
                0x05 => Table::Cyrillic,
                0x07 => Table::Greek,
                0x09 => Table::Latin5,
                0x0F => Table::Latin9,
                _ => Table::Latin1,
            };
            (table, 3)
        }
        0x11 => (Table::Utf16Be, 1),
        0x15 => (Table::Utf8, 1),
        0x1F => (Table::Latin1, if source.len() >= 2 { 2 } else { 1 }),
        _ => (Table::Latin1, 1),
    }
}

fn is_control(c: u32) -> bool {
    c < 0x20 || (0x7F..HIGH_FIRST).contains(&c)
}

fn single_byte(body: &[u8], encoding: &'static Encoding) -> String {
    if body.is_empty() {
        return String::new();
    }
    let clean: Vec<u8> = body.iter().map(|&b| if is_control(b as u32) { b' ' } else { b }).collect();
    encoding.decode_without_bom_handling(&clean).0.into_owned()
}

fn controls(text: &str) -> String {
    text.chars().map(|c| if is_control(c as u32) { ' ' } else { c }).collect()
}

/// 0xA0..=0xBF; zero is unassigned and dropped.
const LOW_HALF: [u16; 32] = [
    0x00A0, 0x00A1, 0x00A2, 0x00A3, 0x20AC, 0x00A5, 0x0000, 0x00A7, 0x00A4, 0x2018, 0x201C, 0x00AB, 0x2190, 0x2191,
    0x2192, 0x2193, 0x00B0, 0x00B1, 0x00B2, 0x00B3, 0x00D7, 0x00B5, 0x00B6, 0x00B7, 0x00F7, 0x2019, 0x201D, 0x00BB,
    0x00BC, 0x00BD, 0x00BE, 0x00BF,
];

/// 0xD0..=0xFF.
const HIGH_HALF: [u16; 48] = [
    0x2015, 0x00B9, 0x00AE, 0x00A9, 0x2122, 0x266A, 0x00AC, 0x00A6, 0x0000, 0x0000, 0x0000, 0x0000, 0x215B, 0x215C,
    0x215D, 0x215E, 0x2126, 0x00C6, 0x0110, 0x00AA, 0x0126, 0x0000, 0x0132, 0x013F, 0x0141, 0x00D8, 0x0152, 0x00BA,
    0x00DE, 0x0166, 0x014A, 0x0149, 0x0138, 0x00E6, 0x0111, 0x00F0, 0x0127, 0x0131, 0x0133, 0x0140, 0x0142, 0x00F8,
    0x0153, 0x00DF, 0x00FE, 0x0167, 0x014B, 0x00AD,
];

/// 0xC1..=0xCF: combining marks for the following letter.
const MARKS: [u16; 15] = [
    0x0300, 0x0301, 0x0302, 0x0303, 0x0304, 0x0306, 0x0307, 0x0308, 0x0000, 0x030A, 0x0327, 0x0000, 0x030B, 0x0328,
    0x030C,
];

const COMPOSED: &[(u16, &str, &str)] = &[
    (0x0300, "AEIOUaeiou", "ÀÈÌÒÙàèìòù"),
    (0x0301, "ACEINOSUYZaceinosuyz", "ÁĆÉÍŃÓŚÚÝŹáćéíńóśúýź"),
    (0x0302, "AEIOUaeiou", "ÂÊÎÔÛâêîôû"),
    (0x0303, "ANOano", "ÃÑÕãñõ"),
    (0x0306, "AGag", "ĂĞăğ"),
    (0x0307, "IZz", "İŻż"),
    (0x0308, "AEIOUYaeiouy", "ÄËÏÖÜŸäëïöüÿ"),
    (0x030A, "AUau", "ÅŮåů"),
    (0x030B, "OUou", "ŐŰőű"),
    (0x030C, "CDENRSTZcdenrstz", "ČĎĚŇŘŠŤŽčďěňřšťž"),
    (0x0327, "CGSTcgst", "ÇĢŞŢçģşţ"),
    (0x0328, "AEae", "ĄĘąę"),
];

fn compose(mark: u16, letter: char) -> Option<char> {
    let (_, bases, composed) = COMPOSED.iter().find(|(m, _, _)| *m == mark)?;
    let index = bases.chars().position(|c| c == letter)?;
    composed.chars().nth(index)
}

fn iso6937(body: &[u8]) -> String {
    let mut text = String::with_capacity(body.len());
    let mut at = 0;
    while at < body.len() {
        let value = body[at];
        at += 1;
        if is_control(value as u32) {
            text.push(' ');
            continue;
        }
        if (value as u32) < HIGH_FIRST {
            text.push(value as char);
            continue;
        }
        if (0xC1..=0xCF).contains(&value) {
            let mark = MARKS[(value - 0xC1) as usize];
            let letter = if at < body.len() {
                at += 1;
                body[at - 1]
            } else {
                0
            };
            if mark == 0 || letter == 0 {
                continue;
            }
            // Bytes 0xA0.. as a base map to Latin-1 code points, as the original does.
            let letter = letter as char;
            match compose(mark, letter) {
                Some(together) => text.push(together),
                None => {
                    text.push(letter);
                    if let Some(m) = char::from_u32(mark as u32) {
                        text.push(m);
                    }
                }
            }
            continue;
        }
        let code = if value < 0xC0 {
            LOW_HALF[(value as u32 - HIGH_FIRST) as usize]
        } else if value < 0xD0 {
            0
        } else {
            HIGH_HALF[(value - 0xD0) as usize]
        };
        if code != 0 {
            if let Some(c) = char::from_u32(code as u32) {
                text.push(c);
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dtv_falls_back_to_latin5() {
        assert_eq!(decode_dtv("Şişli".as_bytes()), "Şişli");
        assert_eq!(decode_dtv(&[0xDD, b'Z', 0xFE]), "İZş");
    }

    #[test]
    fn dvb_tables() {
        assert_eq!(decode_dvb(&[0x05, 0xDD, b'Z']), "İZ");
        assert_eq!(decode_dvb(&[0x10, 0x00, 0x09, 0xFD]), "ı");
        assert_eq!(decode_dvb(&[0x15, 0xC4, 0xB0, b' ', b' ']), "İ");
        assert_eq!(decode_dvb(b"TRT 1\x8A"), "TRT 1");
        assert_eq!(decode_dvb(&[0xC7, b'I', 0xCB, b's']), "İş");
        assert_eq!(decode_dvb(&[0xF5]), "ı");
        assert_eq!(decode_dvb(&[0xC8, b'q']), "q\u{0308}");
    }
}
