//! Reads an XMLTV guide as it goes. A country's guide runs to hundreds of megabytes, so nothing is
//! loaded whole: each channel and programme is handed over the moment it is read.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
use std::sync::atomic::AtomicBool;

use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone, Utc};
use encoding_rs::{Decoder, Encoding, UTF_8};
use flate2::read::MultiGzDecoder;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

use super::models::IptvError;
use super::refresher::check;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmltvChannel {
    pub id: String,
    pub names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmltvProgramme {
    pub channel_id: String,
    pub start_utc: DateTime<Utc>,
    pub end_utc: DateTime<Utc>,
    pub title: String,
    pub description: String,
}

/// The guide inside a file, gzipped or not. Guides are usually served as .xml.gz with a plain content
/// type, so the HTTP layer does not unpack them; the first two bytes say.
pub fn open(mut file: File) -> io::Result<Box<dyn Read + Send>> {
    let mut magic = [0u8; 2];
    let mut read = 0;
    while read < 2 {
        let n = file.read(&mut magic[read..])?;
        if n == 0 {
            break;
        }
        read += n;
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(if read == 2 && magic == [0x1F, 0x8B] {
        Box::new(MultiGzDecoder::new(BufReader::new(file)))
    } else {
        Box::new(file)
    })
}

fn not_a_guide() -> anyhow::Error {
    IptvError::new("This is not an XMLTV guide.").into()
}

fn invalid(error: impl std::fmt::Display) -> anyhow::Error {
    IptvError::with_detail("The guide is not valid XML", error.to_string()).into()
}

/// Reads a guide, calling `on_channel` and `on_programme` as each is read. A callback's error ends the
/// read with that error.
pub fn read(
    stream: impl Read,
    on_channel: &mut dyn FnMut(XmltvChannel) -> anyhow::Result<()>,
    on_programme: &mut dyn FnMut(XmltvProgramme) -> anyhow::Result<()>,
    cancel: &AtomicBool,
) -> anyhow::Result<()> {
    let mut reader = Reader::from_reader(BufReader::with_capacity(1 << 16, utf8(stream)?));
    reader.config_mut().trim_text(false);

    let mut buffer = Vec::new();
    let mut saw_root = false;
    let mut depth = 0usize;
    loop {
        check(cancel)?;
        buffer.clear();
        let event = reader.read_event_into(&mut buffer).map_err(invalid)?;
        let is_start = matches!(event, Event::Start(_));
        match event {
            Event::Start(element) | Event::Empty(element) if !saw_root => {
                if element.local_name().as_ref() != b"tv" {
                    return Err(not_a_guide());
                }
                saw_root = true;
                if is_start {
                    depth = 1;
                }
            }
            Event::Start(element) | Event::Empty(element) if depth == 1 => {
                let element = element.into_owned();
                let item = read_element(&mut reader, &element, !is_start)?;
                match element.local_name().as_ref() {
                    b"channel" => channel(item, on_channel)?,
                    b"programme" => programme(item, on_programme)?,
                    _ => {}
                }
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Eof => break,
            _ => {}
        }
    }

    if !saw_root {
        return Err(not_a_guide());
    }
    Ok(())
}

/// A whole element read: its attributes, and each direct child's name and text.
struct Element {
    attributes: Vec<(Vec<u8>, String)>,
    children: Vec<(Vec<u8>, String)>,
}

impl Element {
    fn attribute(&self, name: &[u8]) -> Option<&str> {
        self.attributes.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    fn child(&self, name: &[u8]) -> Option<&str> {
        self.children.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }
}

fn read_element<R: BufRead>(reader: &mut Reader<R>, start: &BytesStart, empty: bool) -> anyhow::Result<Element> {
    let mut attributes = Vec::new();
    for attribute in start.attributes() {
        let attribute = attribute.map_err(invalid)?;
        let value = attribute.unescape_value().map_err(invalid)?.into_owned();
        attributes.push((attribute.key.local_name().as_ref().to_vec(), value));
    }
    let mut element = Element { attributes, children: Vec::new() };
    if empty {
        return Ok(element);
    }

    // Depth inside the element; text below a direct child is that child's value.
    let mut depth = 0usize;
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_event_into(&mut buffer).map_err(invalid)? {
            Event::Start(child) => {
                if depth == 0 {
                    element.children.push((child.local_name().as_ref().to_vec(), String::new()));
                }
                depth += 1;
            }
            Event::Empty(child) => {
                if depth == 0 {
                    element.children.push((child.local_name().as_ref().to_vec(), String::new()));
                }
            }
            Event::End(_) => {
                if depth == 0 {
                    return Ok(element);
                }
                depth -= 1;
            }
            Event::Text(text) if depth > 0 => {
                let text = text.unescape().map_err(invalid)?;
                if let Some((_, value)) = element.children.last_mut() {
                    value.push_str(&text);
                }
            }
            Event::CData(data) if depth > 0 => {
                let text = data.decode().map_err(invalid)?;
                if let Some((_, value)) = element.children.last_mut() {
                    value.push_str(&text);
                }
            }
            Event::Eof => return Err(invalid("Unexpected end of file.")),
            _ => {}
        }
    }
}

fn channel(item: Element, on_channel: &mut dyn FnMut(XmltvChannel) -> anyhow::Result<()>) -> anyhow::Result<()> {
    let Some(id) = item.attribute(b"id").filter(|id| !id.is_empty()) else { return Ok(()) };
    let names = item
        .children
        .iter()
        .filter(|(name, _)| name == b"display-name")
        .map(|(_, value)| value.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    on_channel(XmltvChannel { id: id.to_owned(), names })
}

fn programme(item: Element, on_programme: &mut dyn FnMut(XmltvProgramme) -> anyhow::Result<()>) -> anyhow::Result<()> {
    let Some(channel) = item.attribute(b"channel").filter(|channel| !channel.is_empty()) else { return Ok(()) };
    let (Some(start), Some(stop)) =
        (item.attribute(b"start").and_then(try_parse_time), item.attribute(b"stop").and_then(try_parse_time))
    else {
        return Ok(());
    };
    if stop <= start {
        return Ok(());
    }
    let title = item.child(b"title").unwrap_or("").trim();
    if title.is_empty() {
        return Ok(());
    }
    on_programme(XmltvProgramme {
        channel_id: channel.to_owned(),
        start_utc: start,
        end_utc: stop,
        title: title.to_owned(),
        description: item.child(b"desc").unwrap_or("").trim().to_owned(),
    })
}

/// XMLTV's own time form, "20260913183000 +0300". The offset may be missing, which the format defines
/// as UTC, and the seconds may be missing too.
pub fn try_parse_time(text: &str) -> Option<DateTime<Utc>> {
    let text = text.trim();
    let digits = text.bytes().take(14).take_while(u8::is_ascii_digit).count();
    let stamp = match digits {
        14 => text[..14].to_owned(),
        12 => format!("{}00", &text[..12]),
        _ => return None,
    };
    let clock = NaiveDateTime::parse_from_str(&stamp, "%Y%m%d%H%M%S").ok()?;

    let rest: String = text[digits..].trim().chars().filter(|c| *c != ':').collect();
    let mut offset = 0;
    let bytes = rest.as_bytes();
    if bytes.len() >= 5 && matches!(bytes[0], b'+' | b'-') && bytes[1..5].iter().all(u8::is_ascii_digit) {
        let hours = ((bytes[1] - b'0') * 10 + (bytes[2] - b'0')) as i32;
        let minutes = ((bytes[3] - b'0') * 10 + (bytes[4] - b'0')) as i32;
        offset = hours * 3600 + minutes * 60;
        if bytes[0] == b'-' {
            offset = -offset;
        }
    }
    let zone = FixedOffset::east_opt(offset)?;
    zone.from_local_datetime(&clock).single().map(|moment| moment.with_timezone(&Utc))
}

/// The guide as UTF-8, whatever its byte order mark or declaration says it is in.
fn utf8<'a>(mut stream: impl Read + 'a) -> anyhow::Result<Box<dyn Read + 'a>> {
    let mut head = vec![0u8; 1024];
    let mut filled = 0;
    while filled < head.len() {
        let n = stream.read(&mut head[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    head.truncate(filled);

    let (encoding, skip) = match Encoding::for_bom(&head) {
        Some((encoding, bom)) => (encoding, bom),
        None => (declared_encoding(&head).unwrap_or(UTF_8), 0),
    };
    let start = Cursor::new(head).chain(stream);
    let mut start: Box<dyn Read + 'a> = Box::new(start);
    if skip > 0 {
        io::copy(&mut start.by_ref().take(skip as u64), &mut io::sink())?;
    }
    Ok(if encoding == UTF_8 { start } else { Box::new(Transcoder::new(start, encoding)) })
}

/// The encoding an XML declaration names, `<?xml version="1.0" encoding="ISO-8859-9"?>`.
fn declared_encoding(head: &[u8]) -> Option<&'static Encoding> {
    let text = String::from_utf8_lossy(head);
    let declaration = text.strip_prefix("<?xml")?;
    let declaration = &declaration[..declaration.find("?>")?];
    let at = declaration.find("encoding")?;
    let rest = declaration[at + "encoding".len()..].trim_start().strip_prefix('=')?.trim_start();
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let name = &rest[1..rest[1..].find(quote)? + 1];
    Encoding::for_label(name.trim().as_bytes())
}

/// Turns text in another encoding into UTF-8 as it is read.
struct Transcoder<R> {
    inner: R,
    decoder: Decoder,
    input: Vec<u8>,
    output: Vec<u8>,
    at: usize,
    finished: bool,
}

impl<R: Read> Transcoder<R> {
    fn new(inner: R, encoding: &'static Encoding) -> Self {
        Self {
            inner,
            decoder: encoding.new_decoder_without_bom_handling(),
            input: vec![0u8; 1 << 15],
            output: Vec::with_capacity(1 << 17),
            at: 0,
            finished: false,
        }
    }
}

impl<R: Read> Read for Transcoder<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.at >= self.output.len() {
            if self.finished {
                return Ok(0);
            }
            let read = self.inner.read(&mut self.input)?;
            let last = read == 0;
            self.output.clear();
            self.at = 0;
            let needed = self.decoder.max_utf8_buffer_length(read).unwrap_or(read * 3 + 16);
            self.output.resize(needed, 0);
            let (_, _, written, _) = self.decoder.decode_to_utf8(&self.input[..read], &mut self.output, last);
            self.output.truncate(written);
            self.finished = last;
        }
        let n = buffer.len().min(self.output.len() - self.at);
        buffer[..n].copy_from_slice(&self.output[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(bytes: &[u8]) -> anyhow::Result<(Vec<XmltvChannel>, Vec<XmltvProgramme>)> {
        let mut channels = Vec::new();
        let mut programmes = Vec::new();
        read(
            bytes,
            &mut |c| {
                channels.push(c);
                Ok(())
            },
            &mut |p| {
                programmes.push(p);
                Ok(())
            },
            &AtomicBool::new(false),
        )?;
        Ok((channels, programmes))
    }

    #[test]
    fn times() {
        let at = try_parse_time("20260913183000 +0300").unwrap();
        assert_eq!(at, Utc.with_ymd_and_hms(2026, 9, 13, 15, 30, 0).unwrap());
        assert_eq!(try_parse_time("202609131830 -01:30"), Some(Utc.with_ymd_and_hms(2026, 9, 13, 20, 0, 0).unwrap()));
        assert_eq!(try_parse_time("20260913183000"), Some(Utc.with_ymd_and_hms(2026, 9, 13, 18, 30, 0).unwrap()));
        assert_eq!(try_parse_time("2026091318"), None);
        assert_eq!(try_parse_time("20261313183000"), None);
    }

    #[test]
    fn reads_a_guide() {
        let guide = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE tv SYSTEM "xmltv.dtd">
<tv generator-info-name="x">
  <!-- a comment -->
  <channel id="trt1.tr"><display-name lang="tr"> TRT 1 </display-name><display-name>TRT1 HD</display-name>
    <display-name/><icon src="x.png"/></channel>
  <channel id=""><display-name>No id</display-name></channel>
  <programme start="20260913180000 +0300" stop="20260913190000 +0300" channel="trt1.tr">
    <title lang="tr">Haber &amp; Spor</title><desc><![CDATA[Bir <b>gece</b>]]></desc>
  </programme>
  <programme start="20260913190000 +0300" stop="20260913180000 +0300" channel="trt1.tr"><title>Backwards</title></programme>
  <programme start="20260913190000" stop="20260913200000" channel="trt1.tr"><title> </title></programme>
  <other><programme start="20260913190000" stop="20260913200000" channel="x"><title>Nested</title></programme></other>
</tv>"#;
        let (channels, programmes) = read_all(guide).unwrap();
        assert_eq!(
            channels,
            vec![XmltvChannel { id: "trt1.tr".into(), names: vec!["TRT 1".into(), "TRT1 HD".into()] }]
        );
        assert_eq!(programmes.len(), 1);
        assert_eq!(programmes[0].title, "Haber & Spor");
        assert_eq!(programmes[0].description, "Bir <b>gece</b>");
        assert_eq!(programmes[0].start_utc, Utc.with_ymd_and_hms(2026, 9, 13, 15, 0, 0).unwrap());
    }

    #[test]
    fn other_encodings() {
        let (text, _, _) = encoding_rs::WINDOWS_1254.encode(
            "<?xml version=\"1.0\" encoding=\"ISO-8859-9\"?><tv><channel id=\"a\"><display-name>Çocuk Kanalı</display-name></channel></tv>",
        );
        let (channels, _) = read_all(&text).unwrap();
        assert_eq!(channels[0].names, vec!["Çocuk Kanalı".to_owned()]);

        let mut utf16 = vec![0xFF, 0xFE];
        for unit in "<tv><channel id=\"b\"><display-name>Ünlü</display-name></channel></tv>".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(read_all(&utf16).unwrap().0[0].names, vec!["Ünlü".to_owned()]);
    }

    #[test]
    fn not_a_guide() {
        let error = read_all(b"<html><body/></html>").unwrap_err();
        assert_eq!(error.to_string(), "This is not an XMLTV guide.");
        assert_eq!(read_all(b"").unwrap_err().to_string(), "This is not an XMLTV guide.");
        assert!(read_all(b"<tv><channel id=\"a\"></tv>")
            .unwrap_err()
            .to_string()
            .starts_with("The guide is not valid XML"));
    }

    #[test]
    fn gzip_detected() {
        use flate2::write::GzEncoder;
        use std::io::Write;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("guide.xml.gz");
        let mut encoder = GzEncoder::new(File::create(&path).unwrap(), flate2::Compression::default());
        encoder.write_all(b"<tv><channel id=\"z\"/></tv>").unwrap();
        encoder.finish().unwrap();
        let mut text = String::new();
        open(File::open(&path).unwrap()).unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "<tv><channel id=\"z\"/></tv>");
    }
}
