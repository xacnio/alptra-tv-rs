//! Recording file names: a pattern where {channel}, {number} and {title} are replaced, and anything else in
//! braces is a .NET custom date/time format for the start (invariant culture), e.g. {yyyy-MM-dd} or {HH.mm}.

use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, NaiveDateTime, Offset, TimeZone, Timelike};

/// The native application's key: both read it.
pub const DIRECTORY_KEY: &str = "recording_directory";
pub const FORMAT_KEY: &str = "recording_name_format";
pub const FOLDERS_KEY: &str = "recording_subfolders";

/// The native application's own name, `yyyyMMdd-HHmm-NNN-title`.
pub const DEFAULT_FORMAT: &str = "{yyyyMMdd}-{HHmm}-{number}-{title}";

/// The folders under the recordings folder a recording's file goes in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecordingFolders {
    #[default]
    None = 0,
    Channel = 1,
    Date = 2,
    ChannelThenDate = 3,
}

impl RecordingFolders {
    pub fn from_i32(value: i32) -> Self {
        match value {
            1 => Self::Channel,
            2 => Self::Date,
            3 => Self::ChannelThenDate,
            _ => Self::None,
        }
    }
}

/// `local_start` is the start in local wall time.
pub fn build(
    directory: &Path,
    folders: RecordingFolders,
    format: &str,
    channel: &str,
    number: i32,
    title: &str,
    local_start: NaiveDateTime,
) -> PathBuf {
    let mut folder = directory.to_path_buf();
    if matches!(folders, RecordingFolders::Channel | RecordingFolders::ChannelThenDate) {
        folder.push(safe(channel));
    }
    if matches!(folders, RecordingFolders::Date | RecordingFolders::ChannelThenDate) {
        folder.push(local_start.format("%Y-%m-%d").to_string());
    }
    folder.join(name(format, channel, number, title, local_start) + ".ts")
}

/// The name alone, without folder or extension: what the settings show as an example.
pub fn name(format: &str, channel: &str, number: i32, title: &str, local_start: NaiveDateTime) -> String {
    let format = if format.trim().is_empty() { DEFAULT_FORMAT } else { format };
    let mut name = String::new();
    let mut rest = format;
    while let Some(c) = rest.chars().next() {
        let close = if c == '{' { rest[1..].find('}').map(|i| i + 1) } else { None };
        let Some(close) = close else {
            name.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        };
        let token = &rest[1..close];
        match token.to_lowercase().as_str() {
            "channel" => name.push_str(channel),
            "number" => name.push_str(&three_digits(number)),
            // A recording by hand may have no title: the channel stands in.
            "title" => name.push_str(if title.is_empty() { channel } else { title }),
            _ => name.push_str(&date_token(token, local_start)),
        }
        rest = &rest[close + 1..];
    }
    safe(&name)
}

/// The path, or the first of "name (2)", "name (3)" and on that is free: a
/// pattern without seconds names two recordings started in one minute the same.
pub fn unique(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let folder = path.parent().unwrap_or(Path::new("."));
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let extension = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|copy| folder.join(format!("{stem} ({copy}){extension}")))
        .find(|next| !next.exists())
        .expect("an unused name")
}

/// The native rule: control and reserved characters become '_', trailing dots and spaces go.
pub fn safe(source: &str) -> String {
    let mut name = String::new();
    // 160 UTF-16 units, as the native buffer counts them.
    let mut units = 0;
    for c in source.chars() {
        if units >= 160 {
            break;
        }
        units += c.len_utf16();
        name.push(if (c as u32) < 32 || "<>:\"/\\|?*".contains(c) { '_' } else { c });
    }
    let result = name.trim().trim_end_matches('.');
    if result.is_empty() {
        "kayit".to_owned()
    } else {
        result.to_owned()
    }
}

fn three_digits(number: i32) -> String {
    if number < 0 {
        format!("-{:03}", number.unsigned_abs())
    } else {
        format!("{number:03}")
    }
}

fn date_token(token: &str, local_start: NaiveDateTime) -> String {
    if token.is_empty() {
        return String::new();
    }
    format_date(token, local_start).unwrap_or_else(|| format!("{{{token}}}"))
}

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A .NET date format with the invariant culture; None where .NET throws FormatException.
fn format_date(format: &str, local: NaiveDateTime) -> Option<String> {
    let mut chars = format.chars();
    if let (Some(single), None) = (chars.next(), chars.next()) {
        return standard(single, local);
    }
    custom(format, local)
}

fn standard(specifier: char, local: NaiveDateTime) -> Option<String> {
    let pattern = match specifier {
        'd' => "MM/dd/yyyy",
        'D' => "dddd, dd MMMM yyyy",
        'f' => "dddd, dd MMMM yyyy HH:mm",
        'F' => "dddd, dd MMMM yyyy HH:mm:ss",
        'g' => "MM/dd/yyyy HH:mm",
        'G' => "MM/dd/yyyy HH:mm:ss",
        'm' | 'M' => "MMMM dd",
        'o' | 'O' => "yyyy'-'MM'-'dd'T'HH':'mm':'ss'.'fffffffK",
        's' => "yyyy'-'MM'-'dd'T'HH':'mm':'ss",
        't' => "HH:mm",
        'T' => "HH:mm:ss",
        'y' | 'Y' => "yyyy MMMM",
        // These three are written in UTC.
        'r' | 'R' => return custom("ddd, dd MMM yyyy HH':'mm':'ss 'GMT'", to_utc(local)),
        'u' => return custom("yyyy'-'MM'-'dd HH':'mm':'ss'Z'", to_utc(local)),
        'U' => return custom("dddd, dd MMMM yyyy HH:mm:ss", to_utc(local)),
        _ => return None,
    };
    custom(pattern, local)
}

fn local_offset_seconds(local: NaiveDateTime) -> i32 {
    Local
        .from_local_datetime(&local)
        .earliest()
        .map(|t| t.offset().fix().local_minus_utc())
        .unwrap_or_else(|| Local::now().offset().fix().local_minus_utc())
}

fn to_utc(local: NaiveDateTime) -> NaiveDateTime {
    local - chrono::Duration::seconds(local_offset_seconds(local) as i64)
}

fn offset_text(seconds: i32, long: usize) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let minutes = seconds.unsigned_abs() / 60;
    match long {
        1 => format!("{sign}{}", minutes / 60),
        2 => format!("{sign}{:02}", minutes / 60),
        _ => format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60),
    }
}

fn custom(format: &str, t: NaiveDateTime) -> Option<String> {
    let chars: Vec<char> = format.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    let run = |at: usize| chars[at..].iter().take_while(|&&c| c == chars[at]).count();
    let pad = |value: i64, width: usize| format!("{value:0width$}");
    // Ticks below the second, in 100 ns.
    let ticks = (t.nanosecond().min(999_999_999) / 100) as i64;
    while at < chars.len() {
        let c = chars[at];
        let mut len = 1;
        match c {
            'g' => {
                len = run(at);
                out.push_str("A.D.");
            }
            'h' => {
                len = run(at);
                let hour = match t.hour() % 12 {
                    0 => 12,
                    h => h,
                };
                out.push_str(&pad(hour as i64, len.min(2)));
            }
            'H' | 'm' | 's' => {
                len = run(at);
                let value = match c {
                    'H' => t.hour(),
                    'm' => t.minute(),
                    _ => t.second(),
                };
                out.push_str(&pad(value as i64, len.min(2)));
            }
            'f' | 'F' => {
                len = run(at);
                if len > 7 {
                    return None;
                }
                let fraction = ticks / 10i64.pow(7 - len as u32);
                let digits = pad(fraction, len);
                if c == 'f' {
                    out.push_str(&digits);
                } else {
                    let trimmed = digits.trim_end_matches('0');
                    if trimmed.is_empty() {
                        if out.ends_with('.') {
                            out.pop();
                        }
                    } else {
                        out.push_str(trimmed);
                    }
                }
            }
            't' => {
                len = run(at);
                let designator = if t.hour() < 12 { "AM" } else { "PM" };
                out.push_str(if len == 1 { &designator[..1] } else { designator });
            }
            'd' => {
                len = run(at);
                match len {
                    1 | 2 => out.push_str(&pad(t.day() as i64, len)),
                    3 => out.push_str(&DAYS[t.weekday().num_days_from_sunday() as usize][..3]),
                    _ => out.push_str(DAYS[t.weekday().num_days_from_sunday() as usize]),
                }
            }
            'M' => {
                len = run(at);
                let month = t.month0() as usize;
                match len {
                    1 | 2 => out.push_str(&pad(month as i64 + 1, len)),
                    3 => out.push_str(&MONTHS[month][..3]),
                    _ => out.push_str(MONTHS[month]),
                }
            }
            'y' => {
                len = run(at);
                let year = t.year() as i64;
                out.push_str(&if len <= 2 { pad(year % 100, len) } else { pad(year, len) });
            }
            'z' => {
                len = run(at);
                out.push_str(&offset_text(local_offset_seconds(t), len));
            }
            // The start is local time.
            'K' => out.push_str(&offset_text(local_offset_seconds(t), 3)),
            ':' => out.push(':'),
            '/' => out.push('/'),
            '\'' | '"' => {
                let mut end = at + 1;
                loop {
                    let next = *chars.get(end)?;
                    end += 1;
                    if next == c {
                        break;
                    }
                    if next == '\\' {
                        out.push(*chars.get(end)?);
                        end += 1;
                    } else {
                        out.push(next);
                    }
                }
                len = end - at;
            }
            '%' => {
                let next = *chars.get(at + 1)?;
                if next == '%' {
                    return None;
                }
                out.push_str(&custom(&next.to_string(), t)?);
                len = 2;
            }
            '\\' => {
                out.push(*chars.get(at + 1)?);
                len = 2;
            }
            _ => out.push(c),
        }
        at += len;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn start() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 3, 7).unwrap().and_hms_opt(9, 5, 4).unwrap()
    }

    #[test]
    fn default_name() {
        assert_eq!(name("", "TRT 1", 7, "Haberler", start()), "20260307-0905-007-Haberler");
        assert_eq!(name("{number}-{title}", "TRT 1", 7, "", start()), "007-TRT 1");
    }

    #[test]
    fn date_tokens() {
        assert_eq!(name("{yyyy-MM-dd} {HH.mm.ss}", "a", 1, "", start()), "2026-03-07 09.05.04");
        assert_eq!(name("{dddd} {MMM} {%h}{tt}", "a", 1, "", start()), "Saturday Mar 9AM");
        assert_eq!(name("{'at' HH}{}", "a", 1, "", start()), "at 09");
        // A single letter is a standard format; an unknown one stays as written.
        assert_eq!(name("{t}", "a", 1, "", start()), "09_05");
        assert_eq!(name("{x}-{'open}", "a", 1, "", start()), "{x}-{'open}");
        assert_eq!(name("{CHANNEL}{unclosed", "TRT", 1, "", start()), "TRT{unclosed");
    }

    #[test]
    fn safe_names() {
        assert_eq!(safe("a/b:c?. . "), "a_b_c_. ");
        assert_eq!(safe(" ..  "), "kayit");
        assert_eq!(safe(&"x".repeat(200)).len(), 160);
    }

    #[test]
    fn build_paths() {
        let path = build(Path::new("rec"), RecordingFolders::ChannelThenDate, "{title}", "A/B", 1, "T", start());
        assert_eq!(path, Path::new("rec").join("A_B").join("2026-03-07").join("T.ts"));
    }

    #[test]
    fn unique_counts_up() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a.ts");
        assert_eq!(unique(&first), first);
        std::fs::write(&first, b"").unwrap();
        std::fs::write(dir.path().join("a (2).ts"), b"").unwrap();
        assert_eq!(unique(&first), dir.path().join("a (3).ts"));
    }
}
