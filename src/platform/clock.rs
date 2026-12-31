//! Locale-aware Windows clock and date formatting plus minute-boundary timing,
//! shared by the island, dock, calendar, and reminders.

use crate::time::date::Day;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    DATE_LONGDATE, DATE_SHORTDATE, ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetLocaleInfoEx, LOCALE_IFIRSTDAYOFWEEK, GetTimeFormatEx, GetUserDefaultLocaleName, TIME_FORMAT_FLAGS, TIME_NOSECONDS, TIME_NOTIMEMARKER,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::core::{HSTRING, PCWSTR, w};

const MINUTE_MS: u32 = 60_000;

fn local_parts(t: SYSTEMTIME) -> (Day, u16) {
    let day = Day { year: t.wYear.into(), month: t.wMonth as u8, day: t.wDay as u8 };
    (day, t.wHour * 60 + t.wMinute)
}

/// Capture both fields together so a reminder cannot straddle midnight.
pub fn local_day_and_minute() -> (Day, u16) {
    local_parts(unsafe { GetLocalTime() })
}

pub fn today() -> Day {
    local_day_and_minute().0
}

/// The local date of a file timestamp in 100 ns units since 1601 UTC.
pub fn file_day(t: u64) -> Option<Day> {
    let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(local_parts(local).0)
}

/// Format a Gregorian day in the user's region using a Windows date picture.
pub fn format_day(day: Day, picture: &str) -> String {
    let t = SYSTEMTIME { wYear: day.year as u16, wMonth: day.month.into(), wDay: day.day.into(), ..Default::default() };
    let picture = HSTRING::from(picture);
    date_with_picture(PCWSTR::null(), Some(&t), PCWSTR(picture.as_ptr()))
}

/// The user's first day of the week: 0 = Monday .. 6 = Sunday.
pub fn week_start() -> u8 {
    let mut buf = [0u16; 4];
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IFIRSTDAYOFWEEK, Some(&mut buf)) };
    let digit = if n > 1 { char::from_u32(buf[0].into()).and_then(|c| c.to_digit(10)) } else { None };
    digit.filter(|d| *d < 7).unwrap_or(0) as u8
}

/// Milliseconds from `sec:ms` past the minute to the next minute (1..=60000).
pub fn ms_to_next_minute(sec: u16, ms: u16) -> u32 {
    let into = u32::from(sec.min(59)) * 1_000 + u32::from(ms.min(999));
    MINUTE_MS - into
}

/// Milliseconds until the clock next changes.
pub fn delay_now() -> u32 {
    let t = unsafe { GetLocalTime() };
    ms_to_next_minute(t.wSecond, t.wMilliseconds)
}

/// `(time, date)` in the user's own Windows locale formats, e.g. `("8:45 PM", "12/6/2026")`.
pub fn clock_text() -> (String, String) {
    (time_text(TIME_NOSECONDS), date_text())
}

/// Time with seconds in the user's own format, e.g. `"8:45:12 PM"`.
pub fn clock_text_seconds() -> String {
    time_text(TIME_FORMAT_FLAGS(0))
}

/// Compact vertical-dock clock: `("8:45", "12/6")`.
pub fn clock_text_short() -> (String, String) {
    let year = unsafe { GetLocalTime() }.wYear;
    (time_text(TIME_NOSECONDS | TIME_NOTIMEMARKER), strip_year(&date_text(), year))
}

/// A time of day (minutes from midnight) in the user's format.
pub fn time_of(minute: u16) -> String {
    let t = SYSTEMTIME { wHour: minute / 60 % 24, wMinute: minute % 60, ..Default::default() };
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&t), PCWSTR::null(), Some(&mut buf)) };
    wide_to_string(&buf, n)
}

// A null locale name is LOCALE_NAME_USER_DEFAULT.
fn time_text(flags: TIME_FORMAT_FLAGS) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), flags, None, PCWSTR::null(), Some(&mut buf)) };
    wide_to_string(&buf, n)
}

fn date_text() -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, None, PCWSTR::null(), Some(&mut buf), PCWSTR::null()) };
    wide_to_string(&buf, n)
}

/// Today in short, with its weekday (`"Mon 7 Dec"`).
pub fn day_text() -> String {
    let mut locale = [0u16; 85];
    let size = unsafe { GetUserDefaultLocaleName(&mut locale) };
    let locale = wide_to_string(&locale, size);
    date_with_picture(PCWSTR::null(), None, day_order(&locale))
}

// The short weekday and date use Windows' own locale, not the app's language.
fn day_order(locale: &str) -> PCWSTR {
    match locale.split('-').next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "zh" | "ja" => w!("M'月'd'日' ddd"),
        "ko" => w!("M'월' d'일' ddd"),
        _ => w!("ddd d MMM"),
    }
}

fn date_with_picture(locale: PCWSTR, day: Option<&SYSTEMTIME>, picture: PCWSTR) -> String {
    let mut buf = [0u16; 96];
    let n = unsafe { GetDateFormatEx(locale, ENUM_DATE_FORMATS_FLAGS(0), day.map(std::ptr::from_ref), picture, Some(&mut buf), PCWSTR::null()) };
    wide_to_string(&buf, n)
}

/// Today in the user's long format (`"Monday, December 7, 2026"`).
pub fn long_date() -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, None, PCWSTR::null(), Some(&mut buf), PCWSTR::null()) };
    wide_to_string(&buf, n)
}

/// A short date without its year (four digits or two), wherever the user's
/// format puts it, and without the adjacent separator.
pub fn strip_year(date: &str, year: u16) -> String {
    let not_part = |c: char| !c.is_alphanumeric();
    for y in [year.to_string(), format!("{:02}", year % 100)] {
        if let Some(rest) = date.strip_suffix(y.as_str()) {
            return rest.trim_end_matches(not_part).to_string();
        }
        if let Some(rest) = date.strip_prefix(y.as_str()) {
            return rest.trim_start_matches(not_part).to_string();
        }
    }
    date.to_string()
}

/// The text `GetTimeFormatEx`/`GetDateFormatEx` wrote (`n` includes the trailing NUL).
fn wide_to_string(buf: &[u16], n: i32) -> String {
    let len = usize::try_from(n).unwrap_or(0).saturating_sub(1).min(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_and_minute_use_one_clock_read_even_at_midnight() {
        let t = SYSTEMTIME { wYear: 2028, wMonth: 2, wDay: 29, wHour: 23, wMinute: 59, ..Default::default() };
        let (leap_day, minute) = local_parts(t);
        assert_eq!(leap_day, Day { year: 2028, month: 2, day: 29 });
        assert_eq!(minute, 1439);
        let next = SYSTEMTIME { wYear: 2028, wMonth: 3, wDay: 1, ..Default::default() };
        let (march, minute) = local_parts(next);
        assert_eq!((march.number(), minute), (leap_day.number() + 1, 0));
    }

    #[test]
    fn file_dates_and_week_settings_are_checked_at_the_windows_boundary() {
        assert!(file_day(u64::MAX).is_none());
        assert!(week_start() <= 6);
        assert!(!format_day(Day { year: 2028, month: 2, day: 29 }, "dddd, d MMMM yyyy").is_empty());
    }

    #[test]
    fn next_minute_delay_counts_to_the_top_of_the_minute() {
        assert_eq!(ms_to_next_minute(15, 250), 44_750);
        assert_eq!(ms_to_next_minute(59, 999), 1);
        assert_eq!(ms_to_next_minute(0, 0), 60_000);
    }

    #[test]
    fn short_date_drops_the_year_in_any_order() {
        assert_eq!(strip_year("12/6/2026", 2026), "12/6");
        assert_eq!(strip_year("06-12-2026", 2026), "06-12");
        assert_eq!(strip_year("2026-12-06", 2026), "12-06");
        assert_eq!(strip_year("6.12.26", 2026), "6.12");
    }

    #[test]
    fn clock_formats_return_non_empty_strings() {
        let (t, d) = clock_text();
        assert!(!t.is_empty() && !d.is_empty());
        assert!(!clock_text_seconds().is_empty());
        assert!(!long_date().is_empty());
    }

    #[test]
    fn weekday_date_uses_the_locale_month_day_order() {
        let day = SYSTEMTIME { wYear: 2026, wMonth: 12, wDay: 19, ..Default::default() };
        let shown = |locale: &str| {
            let name = windows::core::HSTRING::from(locale);
            date_with_picture(PCWSTR(name.as_ptr()), Some(&day), day_order(locale))
        };
        assert!(shown("zh-CN").starts_with("12月19日 "));
        assert!(shown("ja-JP").starts_with("12月19日 "));
        assert!(shown("ko-KR").starts_with("12월 19일 "));
        assert!(shown("en-US").contains("19 Dec"));
    }
}
