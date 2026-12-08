//! Display formatting for data values (sizes, durations, percents).
//!
//! These format *data* (bytes, seconds), not user-facing copy: the unit
//! symbols (`KB`, `MB`, `GB`) are standard SI/binary symbols, and the
//! numbers come from the server. No locale strings live here.

use crate::constants::{
    BYTES_PER_GIB, BYTES_PER_KIB, BYTES_PER_MIB, SECONDS_PER_MINUTE,
};

/// Human-readable byte size, e.g. `512 B`, `1.5 KB`, `3.8 MB`, `2.0 GB`.
/// One decimal place for KB and above; whole bytes below one kibibyte.
pub fn format_size(bytes: u64) -> String {
    if bytes < BYTES_PER_KIB {
        format!("{bytes} B")
    } else if bytes < BYTES_PER_MIB {
        format!("{:.1} KB", bytes as f64 / BYTES_PER_KIB as f64)
    } else if bytes < BYTES_PER_GIB {
        format!("{:.1} MB", bytes as f64 / BYTES_PER_MIB as f64)
    } else {
        format!("{:.1} GB", bytes as f64 / BYTES_PER_GIB as f64)
    }
}

/// Track duration in `m:ss` form, e.g. `3:07`. Fractional seconds are
/// truncated, never rounded up past the track end.
pub fn format_duration(secs: f64) -> String {
    let total = secs.max(0.0) as u64;
    let minutes = total / SECONDS_PER_MINUTE;
    let seconds = total % SECONDS_PER_MINUTE;
    format!("{minutes}:{seconds:02}")
}

/// A saving as a whole-percent string, e.g. `98%`. The caller supplies
/// the already-computed percent.
pub fn format_percent(percent: f64) -> String {
    format!("{percent:.0}%")
}

/// The date part (`YYYY-MM-DD`) of an ISO-8601 timestamp, for day
/// grouping in the activity timeline. Returns the whole string when it
/// is shorter than a date (defensive; server timestamps are ISO).
pub fn date_part(timestamp: &str) -> &str {
    timestamp.get(..10).unwrap_or(timestamp)
}

/// An epoch-millisecond timestamp as an ISO-8601 UTC string
/// (`YYYY-MM-DDTHH:MM:SSZ`), e.g. `2026-12-08T17:15:00Z`.
///
/// The server sends every timestamp as epoch milliseconds (doc 03 §5),
/// so the UI formats them for display instead of rendering the raw
/// number. Pure Rust date math (the civil-from-days algorithm); the
/// frontend has no chrono dependency.
pub fn format_timestamp_ms(ms: i64) -> String {
    const MILLIS_PER_DAY: i64 = 86_400_000;
    const MILLIS_PER_HOUR: i64 = 3_600_000;
    const MILLIS_PER_MINUTE: i64 = 60_000;
    const MILLIS_PER_SECOND: i64 = 1_000;

    let days = ms.div_euclid(MILLIS_PER_DAY);
    let day_ms = ms.rem_euclid(MILLIS_PER_DAY);
    let hour = day_ms / MILLIS_PER_HOUR;
    let minute = (day_ms % MILLIS_PER_HOUR) / MILLIS_PER_MINUTE;
    let second = (day_ms % MILLIS_PER_MINUTE) / MILLIS_PER_SECOND;

    // Days since the civil 1970-01-01 epoch, shifted to the civil
    // 0000-03-01 era start so leap-day arithmetic stays exact.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// A `YYYY-MM-DD` date as epoch milliseconds at 00:00 UTC, or `None`
/// when the text is not a valid calendar date. Pure Rust date math
/// (the inverse of [`format_timestamp_ms`]); used to send date-picker
/// values to endpoints that expect epoch milliseconds.
pub fn date_to_epoch_ms(date: &str) -> Option<i64> {
    if date.len() != 10 || date.as_bytes()[4] != b'-' || date.as_bytes()[7] != b'-' {
        return None;
    }
    let year: i64 = date.get(..4)?.parse().ok()?;
    let month: i64 = date.get(5..7)?.parse().ok()?;
    let day: i64 = date.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ][(month - 1) as usize];
    if day < 1 || day > days_in_month {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_format_with_units() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(3_939_222), "3.8 MB");
        assert_eq!(format_size(2_147_483_648), "2.0 GB");
    }

    #[test]
    fn durations_format_as_minutes_and_seconds() {
        assert_eq!(format_duration(187.0), "3:07");
        assert_eq!(format_duration(5.0), "0:05");
        assert_eq!(format_duration(0.0), "0:00");
    }

    #[test]
    fn date_part_takes_the_first_ten_chars() {
        assert_eq!(date_part("2026-12-08T17:15:00Z"), "2026-12-08");
        assert_eq!(date_part("short"), "short");
    }

    #[test]
    fn timestamps_format_as_iso_utc() {
        // Verified with `date -u -d @<epoch-seconds> "+%Y-%m-%dT%H:%M:%SZ"`.
        assert_eq!(format_timestamp_ms(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_timestamp_ms(1_796_750_100_000),
            "2026-12-08T17:15:00Z"
        );
        // Leap day.
        assert_eq!(
            format_timestamp_ms(1_709_208_000_000),
            "2024-02-29T12:00:00Z"
        );
        // Leap century (2000 is divisible by 400, so it has Feb 29).
        assert_eq!(
            format_timestamp_ms(951_782_401_000),
            "2000-02-29T00:00:01Z"
        );
    }

    #[test]
    fn dates_convert_to_epoch_millis() {
        // Verified with `date -u -d "<date> UTC" +%s` (× 1000).
        assert_eq!(date_to_epoch_ms("1970-01-01"), Some(0));
        assert_eq!(date_to_epoch_ms("2026-12-08"), Some(1_796_688_000_000));
        assert_eq!(date_to_epoch_ms("2024-02-29"), Some(1_709_164_800_000));
        assert_eq!(date_to_epoch_ms("2000-02-29"), Some(951_782_400_000));
        assert_eq!(date_to_epoch_ms("2026-13-01"), None);
        assert_eq!(date_to_epoch_ms("2026-02-30"), None);
        assert_eq!(date_to_epoch_ms("2023-02-29"), None);
        assert_eq!(date_to_epoch_ms("not-a-date"), None);
        assert_eq!(date_to_epoch_ms(""), None);
    }
}
