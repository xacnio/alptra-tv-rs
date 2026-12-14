//! Asynchronous daemon notifications. They arrive on stdout; the pipe only answers STATUS.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonEvent {
    /// STAGE|percent|text
    Stage { percent: i32, text: String },
    /// SIGNAL|1| or SIGNAL|0|
    Signal { has_stream: bool },
    /// DEVICE|0|text
    DeviceLost { text: String },
    /// TTX|sid|pid
    Teletext { service_id: u16, pid: u16 },
    /// EPG|sid|event|start_utc|duration|title|text
    EpgEntry { service_id: u16, event_id: u16, start_unix: i64, duration_secs: i64, title: String, description: String },
    /// CA|sid|scrambled|ca_system_id|ca_pid
    Ca { service_id: u16, scrambled: bool, ca_system_id: u16, ca_pid: u16 },
    /// MISSING|sid|gaps: the carrier's PAT does not name the service.
    ServiceMissing { service_id: u16, continuity_gaps: i64 },
    /// LOSS|cc|send|overflow
    Loss { continuity_gaps: i64, send_failures: i64, overflow_packets: i64 },
    /// CAMD|state|message
    Camd { state: i32, message: String },
    Log(String),
}

pub fn parse(line: &str) -> DaemonEvent {
    let Some(bar) = line.find('|') else {
        return DaemonEvent::Log(line.to_owned());
    };
    let parsed = match &line[..bar] {
        "STAGE" => stage(line),
        "SIGNAL" => signal(line),
        "DEVICE" => Some(DaemonEvent::DeviceLost { text: line.splitn(3, '|').nth(2).unwrap_or("").to_owned() }),
        "TTX" => teletext(line),
        "EPG" => epg(line),
        "CA" => ca(line),
        "MISSING" => missing(line),
        "LOSS" => loss(line),
        "CAMD" => camd(line),
        _ => None,
    };
    parsed.unwrap_or_else(|| DaemonEvent::Log(line.to_owned()))
}

pub(crate) fn int(text: &str) -> Option<i32> {
    text.trim().parse().ok()
}

pub(crate) fn long(text: &str) -> Option<i64> {
    text.trim().parse().ok()
}

/// Printed as unsigned ints; out of range only when malformed.
pub(crate) fn ushort(text: &str) -> Option<u16> {
    text.trim().parse::<u32>().ok().and_then(|v| u16::try_from(v).ok())
}

fn stage(line: &str) -> Option<DaemonEvent> {
    let p: Vec<&str> = line.splitn(3, '|').collect();
    (p.len() >= 3).then_some(())?;
    Some(DaemonEvent::Stage { percent: int(p[1])?, text: p[2].to_owned() })
}

fn signal(line: &str) -> Option<DaemonEvent> {
    let p: Vec<&str> = line.split('|').collect();
    Some(DaemonEvent::Signal { has_stream: int(p.get(1)?)? != 0 })
}

fn teletext(line: &str) -> Option<DaemonEvent> {
    let p: Vec<&str> = line.split('|').collect();
    Some(DaemonEvent::Teletext { service_id: ushort(p.get(1)?)?, pid: ushort(p.get(2)?)? })
}

fn ca(line: &str) -> Option<DaemonEvent> {
    let p: Vec<&str> = line.split('|').collect();
    Some(DaemonEvent::Ca {
        service_id: ushort(p.get(1)?)?,
        scrambled: int(p.get(2)?)? != 0,
        ca_system_id: ushort(p.get(3)?)?,
        ca_pid: ushort(p.get(4)?)?,
    })
}

fn missing(line: &str) -> Option<DaemonEvent> {
    let p: Vec<&str> = line.split('|').collect();
    Some(DaemonEvent::ServiceMissing { service_id: ushort(p.get(1)?)?, continuity_gaps: long(p.get(2)?)? })
}

fn loss(line: &str) -> Option<DaemonEvent> {
    let p: Vec<&str> = line.split('|').collect();
    Some(DaemonEvent::Loss {
        continuity_gaps: long(p.get(1)?)?,
        send_failures: long(p.get(2)?)?,
        overflow_packets: long(p.get(3)?)?,
    })
}

fn camd(line: &str) -> Option<DaemonEvent> {
    let p: Vec<&str> = line.splitn(3, '|').collect();
    (p.len() >= 3).then_some(())?;
    Some(DaemonEvent::Camd { state: int(p[1])?, message: p[2].to_owned() })
}

/// Title and text come off the broadcast: the split is capped so a stray bar stays in the text.
fn epg(line: &str) -> Option<DaemonEvent> {
    let p: Vec<&str> = line.splitn(7, '|').collect();
    (p.len() >= 6).then_some(())?;
    Some(DaemonEvent::EpgEntry {
        service_id: ushort(p[1])?,
        event_id: ushort(p[2])?,
        start_unix: long(p[3])?,
        duration_secs: long(p[4])?,
        title: p[5].to_owned(),
        description: p.get(6).copied().unwrap_or("").to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_lines() {
        assert_eq!(parse("STAGE|40|Loading firmware"), DaemonEvent::Stage { percent: 40, text: "Loading firmware".into() });
        assert_eq!(parse("SIGNAL|1|"), DaemonEvent::Signal { has_stream: true });
        assert_eq!(parse("TTX|70000|5"), DaemonEvent::Log("TTX|70000|5".into()));
        assert_eq!(
            parse("EPG|1|2|1700000000|3600|News|a|b"),
            DaemonEvent::EpgEntry {
                service_id: 1,
                event_id: 2,
                start_unix: 1_700_000_000,
                duration_secs: 3600,
                title: "News".into(),
                description: "a|b".into()
            }
        );
        assert_eq!(parse("plain"), DaemonEvent::Log("plain".into()));
        assert_eq!(parse("DEVICE|0|gone"), DaemonEvent::DeviceLost { text: "gone".into() });
    }
}
