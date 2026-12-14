//! Text for the recordings page, status indicator and time shift, kept separate from the window.

use std::time::Duration;

use alptra_engine::catalog::recording_plans::{PlanState, RecordingPlan};
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike, Utc};

/// Elapsed or remaining time: "1:02:03" from an hour on, "02:03" below; nothing below zero.
pub fn span(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h >= 1 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// The status indicator's clock, always with hours: "00:01:05".
pub fn lamp_clock(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// One or two decimals with the language's decimal separator.
fn decimal(text: String, comma: bool) -> String {
    if comma {
        text.replace('.', ",")
    } else {
        text
    }
}

/// A file size: MB to one decimal, GB to two from 1024 MB on.
pub fn size(bytes: u64, comma: bool) -> String {
    let megabytes = bytes as f64 / (1024.0 * 1024.0);
    if megabytes >= 1024.0 {
        format!("{} GB", decimal(format!("{:.2}", megabytes / 1024.0), comma))
    } else {
        format!("{} MB", decimal(format!("{megabytes:.1}"), comma))
    }
}

/// MB to one decimal, as the status indicator counts.
pub fn megabytes(bytes: u64, comma: bool) -> String {
    decimal(format!("{:.1}", bytes as f64 / (1024.0 * 1024.0)), comma)
}

/// A plan's state and, for one that ran, its file size or that the file is gone.
pub fn state_line(
    plan: &RecordingPlan,
    bytes: Option<u64>,
    words: &dyn Fn(&'static str) -> String,
    comma: bool,
) -> String {
    let state = match plan.state {
        PlanState::Waiting => words("Waiting"),
        PlanState::Running => format!("● {}", words("Recording now")),
        PlanState::Done => words("Done"),
        PlanState::Failed => words("Failed"),
    };
    if matches!(plan.state, PlanState::Waiting | PlanState::Running) || plan.file_path.is_empty() {
        return state;
    }
    match bytes {
        Some(bytes) => format!("{state}  ·  {}", size(bytes, comma)),
        None => format!("{state}  ·  {}", words("File not found")),
    }
}

/// A new recording's default window in guide time: from the next half hour, for an hour.
pub fn suggested_window(now_local: NaiveDateTime) -> (NaiveDateTime, NaiveDateTime) {
    let minute = now_local.minute() as i64;
    let start = now_local + TimeDelta::minutes(30 - minute % 30) - TimeDelta::seconds(now_local.second() as i64);
    let start = start.with_nanosecond(0).unwrap_or(start);
    (start, start + TimeDelta::hours(1))
}

/// A manual window in guide time, as UTC; an end not after the start falls on the next day.
pub fn window_utc(day: NaiveDate, start: NaiveTime, end: NaiveTime, offset: FixedOffset) -> (DateTime<Utc>, DateTime<Utc>) {
    let local = |time: NaiveTime| day.and_time(time) - TimeDelta::seconds(offset.local_minus_utc() as i64);
    let from = local(start).and_utc();
    let mut to = local(end).and_utc();
    if to <= from {
        to += TimeDelta::days(1);
    }
    (from, to)
}

/// Moves a time by whole minutes, wrapping around midnight.
pub fn step_time(time: NaiveTime, minutes: i64) -> NaiveTime {
    time.overflowing_add_signed(TimeDelta::minutes(minutes)).0
}

/// Title of the programme on air now (the latest-starting one that covers it), or empty.
pub fn on_air_title<'a>(programmes: impl Iterator<Item = (DateTime<Utc>, DateTime<Utc>, &'a str)>, now: DateTime<Utc>) -> String {
    let mut found: Option<(DateTime<Utc>, &str)> = None;
    for (start, end, title) in programmes {
        if now >= start && now < end && found.is_none_or(|(at, _)| start >= at) {
            found = Some((start, title));
        }
    }
    found.map(|(_, title)| title.to_owned()).unwrap_or_default()
}

/// Position on the time shift bar: 1 at the live edge, 0 at the oldest buffered point.
pub fn timeshift_share(behind: Duration, held: Duration) -> f64 {
    if held.is_zero() {
        return 1.0;
    }
    (1.0 - behind.as_secs_f64() / held.as_secs_f64()).clamp(0.0, 1.0)
}

/// How far behind the live edge a bar position is.
pub fn timeshift_behind_at(share: f64, held: Duration) -> Duration {
    let distance = (1.0 - share).clamp(0.0, 1.0);
    Duration::from_secs_f64((distance * held.as_secs_f64()).clamp(0.0, held.as_secs_f64()))
}

/// "1:02:03" from an hour on, "2:03" below.
pub fn timeshift_clock(time: Duration) -> String {
    let seconds = time.as_secs();
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

/// The time shift's next distance from the live edge after a step back (positive) or forward (negative).
pub fn timeshift_target(current: Duration, by_seconds: i64) -> Duration {
    let target = current.as_secs_f64() + by_seconds as f64;
    Duration::from_secs_f64(target.max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone};

    fn plan(state: PlanState, file: &str) -> RecordingPlan {
        RecordingPlan {
            id: 1,
            service_id: 1,
            satellite_id: 1,
            transponder: 1,
            channel_number: 1,
            event_start_utc: Utc.timestamp_opt(0, 0).unwrap(),
            start_utc: Utc.timestamp_opt(0, 0).unwrap(),
            end_utc: Utc.timestamp_opt(60, 0).unwrap(),
            channel_name: "A".into(),
            title: String::new(),
            state,
            file_path: file.into(),
        }
    }

    #[test]
    fn spans_and_clocks() {
        assert_eq!(span(-5), "00:00");
        assert_eq!(span(65), "01:05");
        assert_eq!(span(3723), "1:02:03");
        assert_eq!(lamp_clock(Duration::from_secs(65)), "00:01:05");
        assert_eq!(timeshift_clock(Duration::from_secs(125)), "2:05");
        assert_eq!(timeshift_clock(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn sizes() {
        assert_eq!(size(0, false), "0.0 MB");
        assert_eq!(size(1536 * 1024, true), "1,5 MB");
        assert_eq!(size(3 * 1024 * 1024 * 1024 / 2, false), "1.50 GB");
        assert_eq!(megabytes(10 * 1024 * 1024, false), "10.0");
    }

    #[test]
    fn state_lines() {
        let words = |text: &'static str| text.to_owned();
        assert_eq!(state_line(&plan(PlanState::Waiting, ""), None, &words, false), "Waiting");
        assert_eq!(state_line(&plan(PlanState::Running, "x"), None, &words, false), "● Recording now");
        assert_eq!(state_line(&plan(PlanState::Done, ""), None, &words, false), "Done");
        assert_eq!(state_line(&plan(PlanState::Done, "x"), None, &words, false), "Done  ·  File not found");
        assert_eq!(state_line(&plan(PlanState::Failed, "x"), Some(2 * 1024 * 1024), &words, false), "Failed  ·  2.0 MB");
    }

    #[test]
    fn suggested_windows_start_on_the_half_hour() {
        let now = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap().and_hms_opt(20, 12, 40).unwrap();
        let (start, end) = suggested_window(now);
        assert_eq!(start, NaiveDate::from_ymd_opt(2026, 3, 1).unwrap().and_hms_opt(20, 30, 0).unwrap());
        assert_eq!(end - start, TimeDelta::hours(1));
        let late = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap().and_hms_opt(23, 45, 0).unwrap();
        assert_eq!(suggested_window(late).0, NaiveDate::from_ymd_opt(2026, 3, 2).unwrap().and_hms_opt(0, 0, 0).unwrap());
        let on = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap().and_hms_opt(20, 30, 0).unwrap();
        assert_eq!(suggested_window(on).0, NaiveDate::from_ymd_opt(2026, 3, 1).unwrap().and_hms_opt(21, 0, 0).unwrap());
    }

    #[test]
    fn windows_in_the_guides_clock() {
        let offset = FixedOffset::east_opt(3 * 3600).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap();
        let (from, to) = window_utc(day, NaiveTime::from_hms_opt(20, 0, 0).unwrap(), NaiveTime::from_hms_opt(21, 0, 0).unwrap(), offset);
        assert_eq!(from, Utc.with_ymd_and_hms(2026, 3, 1, 17, 0, 0).unwrap());
        assert_eq!(to, Utc.with_ymd_and_hms(2026, 3, 1, 18, 0, 0).unwrap());
        let (from, to) = window_utc(day, NaiveTime::from_hms_opt(23, 30, 0).unwrap(), NaiveTime::from_hms_opt(0, 30, 0).unwrap(), offset);
        assert_eq!(to - from, TimeDelta::hours(1));
        let (from, to) = window_utc(day, NaiveTime::from_hms_opt(10, 0, 0).unwrap(), NaiveTime::from_hms_opt(10, 0, 0).unwrap(), offset);
        assert_eq!(to - from, TimeDelta::days(1));
    }

    #[test]
    fn times_step_round_the_clock() {
        let time = NaiveTime::from_hms_opt(23, 55, 0).unwrap();
        assert_eq!(step_time(time, 5), NaiveTime::from_hms_opt(0, 0, 0).unwrap());
        assert_eq!(step_time(NaiveTime::from_hms_opt(0, 0, 0).unwrap(), -5), time);
    }

    #[test]
    fn the_programme_on_air() {
        let at = |h| Utc.with_ymd_and_hms(2026, 3, 1, h, 0, 0).unwrap();
        let list = [(at(18), at(20), "Old"), (at(19), at(21), "Moved"), (at(21), at(22), "Next")];
        assert_eq!(on_air_title(list.iter().map(|(a, b, c)| (*a, *b, *c)), at(19) + TimeDelta::minutes(30)), "Moved");
        assert_eq!(on_air_title(list.iter().map(|(a, b, c)| (*a, *b, *c)), at(23)), "");
    }

    #[test]
    fn the_time_shift_line_is_linear() {
        let held = Duration::from_secs(600);
        assert_eq!(timeshift_share(Duration::ZERO, held), 1.0);
        assert_eq!(timeshift_share(Duration::from_secs(300), held), 0.5);
        assert_eq!(timeshift_share(Duration::from_secs(900), held), 0.0);
        assert_eq!(timeshift_share(Duration::from_secs(5), Duration::ZERO), 1.0);
        assert_eq!(timeshift_behind_at(0.5, held), Duration::from_secs(300));
        assert_eq!(timeshift_behind_at(1.2, held), Duration::ZERO);
        assert_eq!(timeshift_behind_at(-1.0, held), held);
        assert_eq!(timeshift_target(Duration::from_secs(5), -10), Duration::ZERO);
        assert_eq!(timeshift_target(Duration::from_secs(5), 10), Duration::from_secs(15));
    }
}
