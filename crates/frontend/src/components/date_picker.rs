//! Custom date picker (review-fix round item 12).
//!
//! The native `<input type="date">` renders garbled in an Arabic
//! locale (the browser's own control, e.g. "متنس/رهشن/موي"), so all
//! three date inputs (Activity From/To, Share expiry) use this
//! component instead. It renders its own month grid from the locale
//! month names (`format.month_*`, already in all 9 locales) and
//! weekday names (`format.weekday_*`), works in RTL, and emits the
//! same `YYYY-MM-DD` string contract the call sites already use —
//! `date_to_epoch_ms` and the server contract do not change.
//! Manual entry is validated (impossible dates are rejected with a
//! hint, never silently coerced).

use leptos::prelude::*;

use crate::click_outside::use_click_outside;
use crate::components::icons::Icon;
use crate::constants::DATE_PICKER_WEEK_COLUMNS;
use crate::format::date_to_epoch_ms;
use crate::i18n::tr;

/// Locale keys for the short weekday names, Sunday first.
const WEEKDAY_KEYS: [&str; DATE_PICKER_WEEK_COLUMNS] = [
    "format.weekday_sun",
    "format.weekday_mon",
    "format.weekday_tue",
    "format.weekday_wed",
    "format.weekday_thu",
    "format.weekday_fri",
    "format.weekday_sat",
];

/// Locale keys for the month names, January first.
const MONTH_KEYS: [&str; 12] = [
    "format.month_jan",
    "format.month_feb",
    "format.month_mar",
    "format.month_apr",
    "format.month_may",
    "format.month_jun",
    "format.month_jul",
    "format.month_aug",
    "format.month_sep",
    "format.month_oct",
    "format.month_nov",
    "format.month_dec",
];

/// Whether `year` is a leap year (Gregorian rule).
pub fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Days in `month` (1-based) of `year`.
pub fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Days from the civil 1970-01-01 epoch (Howard Hinnant's
/// days-from-civil, mirroring `format.rs`).
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Weekday of a civil date, Sunday = 0 (1970-01-01 was a Thursday).
pub fn weekday(year: i64, month: i64, day: i64) -> i64 {
    (days_from_civil(year, month, day) + 4).rem_euclid(7)
}

/// Parse a `YYYY-MM-DD` string (pure): `None` for anything
/// `date_to_epoch_ms` would reject, so the picker and the server
/// contract can never disagree about validity.
pub fn parse_ymd(value: &str) -> Option<(i64, i64, i64)> {
    date_to_epoch_ms(value)?;
    let year: i64 = value.get(..4)?.parse().ok()?;
    let month: i64 = value.get(5..7)?.parse().ok()?;
    let day: i64 = value.get(8..10)?.parse().ok()?;
    Some((year, month, day))
}

/// Format a civil date as `YYYY-MM-DD` (pure).
pub fn format_ymd(year: i64, month: i64, day: i64) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

/// Today's civil date: the browser clock on wasm, a fixed fallback
/// off wasm (host tests exercise only the pure helpers above).
fn today_ymd() -> (i64, i64, i64) {
    #[cfg(target_arch = "wasm32")]
    {
        let now = js_sys::Date::new_0();
        (
            now.get_full_year() as i64,
            now.get_month() as i64 + 1,
            now.get_date() as i64,
        )
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        (2026, 12, 11)
    }
}

/// Custom date picker bound to a `YYYY-MM-DD` signal. Empty value
/// means "no date".
#[component]
pub fn DatePicker(
    value: RwSignal<String>,
    #[prop(optional)] testid: Option<&'static str>,
) -> impl IntoView {
    let testid = testid.unwrap_or("date-picker");
    let open: RwSignal<bool> = RwSignal::new(false);
    let text: RwSignal<String> = RwSignal::new(value.get_untracked());
    let invalid: RwSignal<bool> = RwSignal::new(false);
    let initial = parse_ymd(&value.get_untracked()).unwrap_or_else(today_ymd);
    let view_year: RwSignal<i64> = RwSignal::new(initial.0);
    let view_month: RwSignal<i64> = RwSignal::new(initial.1);
    use_click_outside(
        open.into(),
        &[".date-picker-wrap"],
        Callback::new(move |_| open.set(false)),
    );

    // Keep the text field in sync when the value changes elsewhere
    // (e.g. the Clear button in the owning form).
    Effect::new(move |_| {
        let current = value.get();
        if text.get_untracked() != current {
            text.set(current);
            invalid.set(false);
        }
    });

    let shift_month = move |delta: i64| {
        let mut year = view_year.get();
        let mut month = view_month.get() + delta;
        while month < 1 {
            month += 12;
            year -= 1;
        }
        while month > 12 {
            month -= 12;
            year += 1;
        }
        view_year.set(year);
        view_month.set(month);
    };

    let pick_day = move |day: i64| {
        let picked = format_ymd(view_year.get(), view_month.get(), day);
        value.set(picked.clone());
        text.set(picked);
        invalid.set(false);
        open.set(false);
    };

    view! {
        <div class="date-picker-wrap">
            <div class="date-picker-input-row">
                <input
                    type="text"
                    inputmode="numeric"
                    dir="ltr"
                    data-testid=testid
                    placeholder="YYYY-MM-DD"
                    aria-label=move || tr("date_picker.choose_date")
                    prop:value=move || text.get()
                    on:input=move |ev| {
                        let entered = event_target_value(&ev);
                        text.set(entered.clone());
                        if entered.trim().is_empty() {
                            value.set(String::new());
                            invalid.set(false);
                        } else if parse_ymd(entered.trim()).is_some() {
                            value.set(entered.trim().to_string());
                            invalid.set(false);
                            if let Some((year, month, _)) = parse_ymd(entered.trim()) {
                                view_year.set(year);
                                view_month.set(month);
                            }
                        } else {
                            invalid.set(true);
                        }
                    }
                    on:focus=move |_| open.set(true)
                />
                <button
                    type="button"
                    class="btn btn-icon date-picker-toggle"
                    data-testid=format!("{testid}-toggle")
                    aria-label=move || tr("date_picker.choose_date")
                    aria-expanded=move || open.get().to_string()
                    on:click=move |_| open.update(|o| *o = !*o)
                >
                    <Icon kind="calendar" />
                </button>
            </div>
            <Show when=move || invalid.get() fallback=|| view! { <></> }>
                <p class="error" role="alert">{move || tr("date_picker.invalid_date")}</p>
            </Show>
            <Show when=move || open.get() fallback=|| view! { <></> }>
                <div class="date-picker-popover" role="dialog" aria-label=move || tr("date_picker.choose_date")>
                    <div class="date-picker-header">
                        <button
                            type="button"
                            class="btn btn-icon"
                            aria-label=move || tr("date_picker.previous_month")
                            on:click=move |_| shift_month(-1)
                        >
                            <Icon kind="chevron-left" />
                        </button>
                        <strong>
                            {move || tr(MONTH_KEYS[(view_month.get() - 1).clamp(0, 11) as usize])}
                            " "
                            {move || view_year.get().to_string()}
                        </strong>
                        <button
                            type="button"
                            class="btn btn-icon"
                            aria-label=move || tr("date_picker.next_month")
                            on:click=move |_| shift_month(1)
                        >
                            <Icon kind="chevron-right" />
                        </button>
                    </div>
                    <div class="date-picker-grid" role="grid">
                        <For each=move || WEEKDAY_KEYS key=|key| *key let:day_key>
                            <span class="date-picker-weekday" aria-hidden="true">
                                {move || tr(day_key)}
                            </span>
                        </For>
                        {move || {
                            let year = view_year.get();
                            let month = view_month.get();
                            let first_weekday = weekday(year, month, 1);
                            let days = days_in_month(year, month);
                            let selected = parse_ymd(&value.get());
                            let today = today_ymd();
                            let mut cells: Vec<AnyView> = Vec::new();
                            for _ in 0..first_weekday {
                                cells.push(view! { <span class="date-picker-empty" aria-hidden="true"></span> }.into_any());
                            }
                            for day in 1..=days {
                                let is_selected = selected == Some((year, month, day));
                                let is_today = today == (year, month, day);
                                cells.push(
                                    view! {
                                        <button
                                            type="button"
                                            class="date-picker-day"
                                            class:selected=is_selected
                                            class:today=is_today
                                            aria-label=format_ymd(year, month, day)
                                            on:click=move |_| pick_day(day)
                                        >
                                            {day}
                                        </button>
                                    }
                                    .into_any(),
                                );
                            }
                            cells
                        }}
                    </div>
                    <div class="date-picker-footer">
                        <button
                            type="button"
                            class="btn btn-link"
                            on:click=move |_| {
                                value.set(String::new());
                                text.set(String::new());
                                invalid.set(false);
                                open.set(false);
                            }
                        >
                            {move || tr("date_picker.clear")}
                        </button>
                    </div>
                </div>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::constants::DATE_PICKER_WEEK_COLUMNS;

    #[test]
    fn date_math_matches_known_dates() {
        // 1970-01-01 was a Thursday (weekday 4, Sunday = 0).
        assert_eq!(weekday(1970, 1, 1), 4);
        // 2026-12-11 is a Friday.
        assert_eq!(weekday(2026, 12, 11), 5);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert!(!is_leap_year(2026));
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(1900));
        assert!(is_leap_year(2000));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(2026, 12), 31);
        assert_eq!(days_in_month(2026, 4), 30);
    }

    #[test]
    fn parse_and_format_round_trip() {
        assert_eq!(parse_ymd("2026-12-11"), Some((2026, 12, 11)));
        assert_eq!(parse_ymd("2026-02-30"), None);
        assert_eq!(parse_ymd("2026-13-01"), None);
        assert_eq!(parse_ymd("11/12/2026"), None);
        assert_eq!(parse_ymd(""), None);
        assert_eq!(format_ymd(2026, 12, 11), "2026-12-11");
        assert_eq!(DATE_PICKER_WEEK_COLUMNS, 7);
    }
}
