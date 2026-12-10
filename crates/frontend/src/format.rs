//! Display formatting for data values (sizes, durations).
//!
//! These format *data* (bytes, seconds), not user-facing copy: the unit
//! symbols (`KB`, `MB`, `GB`) are standard SI/binary symbols, and the
//! numbers come from the server. No locale strings live here.

use crate::constants::{
    BYTES_PER_GIB, BYTES_PER_KIB, BYTES_PER_MIB, MILLIS_PER_DAY, MILLIS_PER_HOUR,
    MILLIS_PER_MINUTE, MILLIS_PER_SECOND, SECONDS_PER_MINUTE,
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

/// An epoch-millisecond timestamp as a 24-hour `hh:mm` UTC time, e.g.
/// `17:15`. Activity rows show the day in the group header and only
/// the time on the row (Abdullah's 2026-12-09 feedback, point 10).
pub fn format_time_hhmm_ms(ms: i64) -> String {
    let day_ms = ms.rem_euclid(MILLIS_PER_DAY);
    let hour = day_ms / MILLIS_PER_HOUR;
    let minute = (day_ms % MILLIS_PER_HOUR) / MILLIS_PER_MINUTE;
    format!("{hour:02}:{minute:02}")
}

/// An epoch-millisecond timestamp as an ISO-8601 UTC string
/// (`YYYY-MM-DDTHH:MM:SSZ`), e.g. `2026-12-08T17:15:00Z`.
///
/// The server sends every timestamp as epoch milliseconds (doc 03 §5),
/// so the UI formats them for display instead of rendering the raw
/// number. Pure Rust date math (the civil-from-days algorithm); the
/// frontend has no chrono dependency.
/// Civil-calendar constants (Howard Hinnant's days-from-civil /
/// civil-from-days algorithms), mirroring the core's shared calendar
/// module (`crates/core/src/calendar.rs`) with the same names and
/// values. All constants below are named mathematical parts of the
/// algorithm, not tunable business values; the arithmetic in
/// [`format_timestamp_ms`] / [`date_to_epoch_ms`] is unchanged.
const EPOCH_SHIFT_DAYS: i64 = 719_468;
/// Days in one 400-year era.
const DAYS_PER_ERA: i64 = 146_097;
/// Years in one 400-year era.
const YEARS_PER_ERA: i64 = 400;
/// Days in a 4-year cycle (leap-year rule).
const DAYS_PER_QUADRENNIUM: i64 = 1460;
/// Days in a 100-year cycle (century rule).
const DAYS_PER_CENTURY: i64 = 36_524;
/// Days in a 400-year era minus the leap day (era rule).
const DAYS_PER_ERA_LEAP_ADJUST: i64 = 146_096;
/// Days in a (non-leap) year.
const DAYS_PER_YEAR: i64 = 365;
/// Months-per-year scaling in the month-prime formula.
const MONTH_SCALE: i64 = 5;
/// Days-per-month scaling in the month-prime formula.
const DAYS_PER_MONTH_SCALE: i64 = 153;
/// Month-prime threshold separating Jan/Feb from Mar–Dec.
const MARCH_MONTH_PRIME: i64 = 10;
/// Month offset for Mar–Dec (month_prime + 3).
const MONTH_OFFSET_AFTER_FEB: i64 = 3;
/// Month offset for Jan/Feb (month_prime - 9).
const MONTH_OFFSET_BEFORE_MAR: i64 = 9;
/// Last month counted in the previous year (February).
const FEBRUARY: i64 = 2;
/// Years in a leap-year cycle (divisible-by-4 rule).
const YEARS_PER_LEAP_CYCLE: i64 = 4;
/// Years in a century (divisible-by-100 rule).
const YEARS_PER_CENTURY: i64 = 100;
/// Rounding offset in the month-prime formula.
const MONTH_ROUNDING: i64 = 2;

pub fn format_timestamp_ms(ms: i64) -> String {
    let days = ms.div_euclid(MILLIS_PER_DAY);
    let day_ms = ms.rem_euclid(MILLIS_PER_DAY);
    let hour = day_ms / MILLIS_PER_HOUR;
    let minute = (day_ms % MILLIS_PER_HOUR) / MILLIS_PER_MINUTE;
    let second = (day_ms % MILLIS_PER_MINUTE) / MILLIS_PER_SECOND;

    // Days since the civil 1970-01-01 epoch, shifted to the civil
    // 0000-03-01 era start so leap-day arithmetic stays exact.
    let z = days + EPOCH_SHIFT_DAYS;
    let era = z.div_euclid(DAYS_PER_ERA);
    let doe = z.rem_euclid(DAYS_PER_ERA);
    let yoe = (doe - doe / DAYS_PER_QUADRENNIUM + doe / DAYS_PER_CENTURY
        - doe / DAYS_PER_ERA_LEAP_ADJUST)
        / DAYS_PER_YEAR;
    let y = yoe + era * YEARS_PER_ERA;
    let doy = doe - (DAYS_PER_YEAR * yoe + yoe / YEARS_PER_LEAP_CYCLE - yoe / YEARS_PER_CENTURY);
    let mp = (MONTH_SCALE * doy + MONTH_ROUNDING) / DAYS_PER_MONTH_SCALE;
    let day = doy - (DAYS_PER_MONTH_SCALE * mp + MONTH_ROUNDING) / MONTH_SCALE + 1;
    let month = if mp < MARCH_MONTH_PRIME {
        mp + MONTH_OFFSET_AFTER_FEB
    } else {
        mp - MONTH_OFFSET_BEFORE_MAR
    };
    let year = if month <= FEBRUARY { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Short month names (UTC) for compact metadata labels like `Dec 09, 2026`.
const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn civil_components_ms(ms: i64) -> (i64, i64, i64, i64, i64) {
    let days = ms.div_euclid(MILLIS_PER_DAY);
    let day_ms = ms.rem_euclid(MILLIS_PER_DAY);
    let hour = day_ms / MILLIS_PER_HOUR;
    let minute = (day_ms % MILLIS_PER_HOUR) / MILLIS_PER_MINUTE;

    let z = days + EPOCH_SHIFT_DAYS;
    let era = z.div_euclid(DAYS_PER_ERA);
    let doe = z.rem_euclid(DAYS_PER_ERA);
    let yoe = (doe - doe / DAYS_PER_QUADRENNIUM + doe / DAYS_PER_CENTURY
        - doe / DAYS_PER_ERA_LEAP_ADJUST)
        / DAYS_PER_YEAR;
    let y = yoe + era * YEARS_PER_ERA;
    let doy = doe - (DAYS_PER_YEAR * yoe + yoe / YEARS_PER_LEAP_CYCLE - yoe / YEARS_PER_CENTURY);
    let mp = (MONTH_SCALE * doy + MONTH_ROUNDING) / DAYS_PER_MONTH_SCALE;
    let day = doy - (DAYS_PER_MONTH_SCALE * mp + MONTH_ROUNDING) / MONTH_SCALE + 1;
    let month = if mp < MARCH_MONTH_PRIME {
        mp + MONTH_OFFSET_AFTER_FEB
    } else {
        mp - MONTH_OFFSET_BEFORE_MAR
    };
    let year = if month <= FEBRUARY { y + 1 } else { y };
    (year, month, day, hour, minute)
}

/// Compact human-readable UTC date, e.g. `Dec 09, 2026`.
pub fn format_short_date_ms(ms: i64) -> String {
    let (year, month, day, _, _) = civil_components_ms(ms);
    let m = SHORT_MONTHS
        .get((month - 1).clamp(0, 11) as usize)
        .copied()
        .unwrap_or("Jan");
    format!("{m} {day:02}, {year:04}")
}

/// Human-readable UTC date & time, e.g. `Dec 09, 2026, 11:35`.
pub fn format_datetime_ms(ms: i64) -> String {
    let (year, month, day, hour, minute) = civil_components_ms(ms);
    let m = SHORT_MONTHS
        .get((month - 1).clamp(0, 11) as usize)
        .copied()
        .unwrap_or("Jan");
    format!("{m} {day:02}, {year:04}, {hour:02}:{minute:02}")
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
    let y = if month <= FEBRUARY { year - 1 } else { year };
    let era = y.div_euclid(YEARS_PER_ERA);
    let yoe = y.rem_euclid(YEARS_PER_ERA);
    let mp = if month > FEBRUARY {
        month - MONTH_OFFSET_AFTER_FEB
    } else {
        month + MONTH_OFFSET_BEFORE_MAR
    };
    let doy = (DAYS_PER_MONTH_SCALE * mp + MONTH_ROUNDING) / MONTH_SCALE + day - 1;
    let doe = yoe * DAYS_PER_YEAR + yoe / YEARS_PER_LEAP_CYCLE - yoe / YEARS_PER_CENTURY + doy;
    let days = era * DAYS_PER_ERA + doe - EPOCH_SHIFT_DAYS;
    Some(days * MILLIS_PER_DAY)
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
    fn times_format_as_hhmm_utc() {
        // Verified with `date -u -d @<epoch-seconds> "+%H:%M"`.
        assert_eq!(format_time_hhmm_ms(0), "00:00");
        assert_eq!(format_time_hhmm_ms(1_796_750_100_000), "17:15");
        assert_eq!(format_time_hhmm_ms(1_709_208_000_000), "12:00");
        // A negative timestamp still wraps to a valid time of day.
        assert_eq!(format_time_hhmm_ms(-3_600_000), "23:00");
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
        assert_eq!(format_timestamp_ms(951_782_401_000), "2000-02-29T00:00:01Z");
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
