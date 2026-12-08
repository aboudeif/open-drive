//! Shared civil-calendar conversion (Howard Hinnant's
//! days-from-civil / civil-from-days algorithms, public domain).
//!
//! One home for the algorithm's constants and the two conversions, so
//! the activity timeline, EXIF parsing and tus HTTP dates do not each
//! carry their own copy (NFR-C1/C5). All constants below are named
//! mathematical parts of the algorithm, not tunable business values.

/// Days from 0000-03-01 (the algorithm's epoch) to 1970-01-01.
pub const EPOCH_SHIFT_DAYS: i64 = 719_468;
/// Days in one 400-year era.
pub const DAYS_PER_ERA: i64 = 146_097;
/// Years in one 400-year era.
pub const YEARS_PER_ERA: i64 = 400;
/// Days in a 4-year cycle (leap-year rule).
pub const DAYS_PER_QUADRENNIUM: i64 = 1460;
/// Days in a 100-year cycle (century rule).
pub const DAYS_PER_CENTURY: i64 = 36_524;
/// Days in a 400-year era minus the leap day (era rule).
pub const DAYS_PER_ERA_LEAP_ADJUST: i64 = 146_096;
/// Days in a (non-leap) year.
pub const DAYS_PER_YEAR: i64 = 365;
/// Months-per-year scaling in the month-prime formula.
pub const MONTH_SCALE: i64 = 5;
/// Days-per-month scaling in the month-prime formula.
pub const DAYS_PER_MONTH_SCALE: i64 = 153;
/// Month-prime threshold separating Jan/Feb from Mar–Dec.
pub const MARCH_MONTH_PRIME: i64 = 10;
/// Month offset for Mar–Dec (month_prime + 3).
pub const MONTH_OFFSET_AFTER_FEB: i64 = 3;
/// Month offset for Jan/Feb (month_prime - 9).
pub const MONTH_OFFSET_BEFORE_MAR: i64 = 9;
/// Last month counted in the previous year (February).
pub const FEBRUARY: i64 = 2;
/// Years in a leap-year cycle (divisible-by-4 rule).
pub const YEARS_PER_LEAP_CYCLE: i64 = 4;
/// Years in a century (divisible-by-100 rule).
pub const YEARS_PER_CENTURY: i64 = 100;
/// Rounding offset in the month-prime formula.
pub const MONTH_ROUNDING: i64 = 2;

/// Convert days since the Unix epoch to `(year, month, day)`.
/// Howard Hinnant's civil-from-days algorithm.
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + EPOCH_SHIFT_DAYS;
    let era = shifted.div_euclid(DAYS_PER_ERA);
    let day_of_era = shifted.rem_euclid(DAYS_PER_ERA);
    let year_of_era = (day_of_era - day_of_era / DAYS_PER_QUADRENNIUM
        + day_of_era / DAYS_PER_CENTURY
        - day_of_era / DAYS_PER_ERA_LEAP_ADJUST)
        / DAYS_PER_YEAR;
    let year = year_of_era + era * YEARS_PER_ERA;
    let day_of_year = day_of_era
        - (DAYS_PER_YEAR * year_of_era + year_of_era / YEARS_PER_LEAP_CYCLE
            - year_of_era / YEARS_PER_CENTURY);
    let month_prime = (MONTH_SCALE * day_of_year + MONTH_ROUNDING) / DAYS_PER_MONTH_SCALE;
    let day = day_of_year - (DAYS_PER_MONTH_SCALE * month_prime + MONTH_ROUNDING) / MONTH_SCALE + 1;
    let month = if month_prime < MARCH_MONTH_PRIME {
        month_prime + MONTH_OFFSET_AFTER_FEB
    } else {
        month_prime - MONTH_OFFSET_BEFORE_MAR
    };
    let year = if month <= FEBRUARY { year + 1 } else { year };
    (year, month, day)
}

/// Convert a civil date to days since the Unix epoch.
/// Howard Hinnant's days-from-civil algorithm.
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year_adj = if month <= FEBRUARY { year - 1 } else { year };
    let era = if year_adj >= 0 {
        year_adj
    } else {
        year_adj - (YEARS_PER_ERA - 1)
    } / YEARS_PER_ERA;
    let year_of_era = year_adj - era * YEARS_PER_ERA;
    let month_prime = (month + MONTH_OFFSET_BEFORE_MAR) % 12;
    let day_of_year = (DAYS_PER_MONTH_SCALE * month_prime + MONTH_ROUNDING) / MONTH_SCALE + day - 1;
    let day_of_era = year_of_era * DAYS_PER_YEAR + year_of_era / YEARS_PER_LEAP_CYCLE
        - year_of_era / YEARS_PER_CENTURY
        + day_of_year;
    era * DAYS_PER_ERA + day_of_era - EPOCH_SHIFT_DAYS
}
