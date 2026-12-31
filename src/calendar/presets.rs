//! Built-in Indonesian and International calendar events: curated offline
//! schedules merged with public, keyless calendar APIs and feeds when online.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::NaiveDate;
use serde::Deserialize;

use crate::time::date::Day;
use super::ics::Event;
use super::words::DAY_MIN;
use crate::config::Rgba;
use crate::i18n::tr;

/// Google Calendar's public Indonesian holiday ICS feed (tertiary fallback).
pub const INDONESIA_URL: &str = "https://calendar.google.com/calendar/ical/id.indonesian%23holiday%40group.v.calendar.google.com/public/basic.ics";
/// Public UN International Days RFC 5545 ICS feed (keyless).
pub const INTERNATIONAL_ICS_URL: &str = "https://raw.githubusercontent.com/civilianEU/un-international-days/master/un-international-days.ics";

pub fn gliana_indonesia_url(year: i32) -> String {
    format!("https://api.glianalabs.com/v1/tools/hari-libur?year={year}")
}

pub fn nager_holidays_url(year: i32, country: &str) -> String {
    format!("https://date.nager.at/api/v3/PublicHolidays/{year}/{country}")
}

pub const INDONESIA_COLOUR: Rgba = Rgba(0xE8, 0x45, 0x45, 0xFF);
pub const INTERNATIONAL_COLOUR: Rgba = Rgba(0x38, 0xAE, 0xF0, 0xFF);

/// Fixed Indonesian national holidays (`Libur Nasional`).
const INDONESIA_FIXED_HOLIDAYS: &[(u8, u8, &str)] = &[
    (1, 1, "Tahun Baru Masehi"),
    (5, 1, "Hari Buruh Internasional"),
    (6, 1, "Hari Lahir Pancasila"),
    (8, 17, "Hari Kemerdekaan RI"),
    (12, 25, "Hari Raya Natal"),
];

/// Indonesian national commemorative days (`Hari Peringatan Nasional`).
const INDONESIA_COMMEMORATIVE: &[(u8, u8, &str)] = &[
    (4, 21, "Hari Kartini"),
    (5, 2, "Hari Pendidikan Nasional"),
    (5, 20, "Hari Kebangkitan Nasional"),
    (7, 23, "Hari Anak Nasional"),
    (8, 14, "Hari Pramuka"),
    (10, 1, "Hari Kesaktian Pancasila"),
    (10, 2, "Hari Batik Nasional"),
    (10, 5, "Hari Tentara Nasional Indonesia"),
    (10, 22, "Hari Santri Nasional"),
    (10, 28, "Hari Sumpah Pemuda"),
    (11, 10, "Hari Pahlawan"),
    (11, 12, "Hari Kesehatan Nasional"),
    (11, 25, "Hari Guru Nasional"),
    (12, 22, "Hari Ibu"),
];

/// Official SKB 3 Menteri movable holidays and joint leave (`Cuti Bersama`)
/// used offline or when the online feed does not cover a day.
/// Christian movable holidays (Good Friday, Easter, Ascension) are computed for any year.
const INDONESIA_SKB_MOVABLE: &[(i32, u8, u8, &str)] = &[
    // 2025
    (2025, 1, 27, "Isra Mikraj Nabi Muhammad SAW"),
    (2025, 1, 28, "Cuti Bersama Tahun Baru Imlek"),
    (2025, 1, 29, "Tahun Baru Imlek 2576 Kongzili"),
    (2025, 3, 28, "Cuti Bersama Hari Suci Nyepi"),
    (2025, 3, 29, "Hari Suci Nyepi (Tahun Baru Saka 1947)"),
    (2025, 3, 31, "Hari Raya Idulfitri 1446 Hijriah"),
    (2025, 4, 1, "Hari Raya Idulfitri 1446 Hijriah"),
    (2025, 4, 2, "Cuti Bersama Idulfitri 1446 Hijriah"),
    (2025, 4, 3, "Cuti Bersama Idulfitri 1446 Hijriah"),
    (2025, 4, 4, "Cuti Bersama Idulfitri 1446 Hijriah"),
    (2025, 4, 7, "Cuti Bersama Idulfitri 1446 Hijriah"),
    (2025, 5, 12, "Hari Raya Waisak 2569 BE"),
    (2025, 5, 13, "Cuti Bersama Hari Raya Waisak"),
    (2025, 5, 30, "Cuti Bersama Kenaikan Yesus Kristus"),
    (2025, 6, 6, "Hari Raya Iduladha 1446 Hijriah"),
    (2025, 6, 9, "Cuti Bersama Iduladha 1446 Hijriah"),
    (2025, 6, 27, "Tahun Baru Islam 1447 Hijriah"),
    (2025, 8, 18, "Cuti Bersama HUT ke-80 RI"),
    (2025, 9, 5, "Maulid Nabi Muhammad SAW"),
    (2025, 12, 26, "Cuti Bersama Hari Raya Natal"),
    // 2026
    (2026, 1, 16, "Isra Mikraj Nabi Muhammad SAW"),
    (2026, 2, 16, "Cuti Bersama Tahun Baru Imlek"),
    (2026, 2, 17, "Tahun Baru Imlek 2577 Kongzili"),
    (2026, 3, 18, "Cuti Bersama Hari Suci Nyepi"),
    (2026, 3, 19, "Hari Suci Nyepi (Tahun Baru Saka 1948)"),
    (2026, 3, 20, "Cuti Bersama Idulfitri 1447 Hijriah"),
    (2026, 3, 21, "Hari Raya Idulfitri 1447 Hijriah"),
    (2026, 3, 22, "Hari Raya Idulfitri 1447 Hijriah"),
    (2026, 3, 23, "Cuti Bersama Idulfitri 1447 Hijriah"),
    (2026, 3, 24, "Cuti Bersama Idulfitri 1447 Hijriah"),
    (2026, 5, 15, "Cuti Bersama Kenaikan Yesus Kristus"),
    (2026, 5, 27, "Hari Raya Iduladha 1447 Hijriah"),
    (2026, 5, 28, "Cuti Bersama Iduladha 1447 Hijriah"),
    (2026, 5, 31, "Hari Raya Waisak 2570 BE"),
    (2026, 6, 17, "Tahun Baru Islam 1448 Hijriah"),
    (2026, 8, 25, "Maulid Nabi Muhammad SAW"),
    (2026, 12, 24, "Cuti Bersama Hari Raya Natal"),
    // 2027
    (2027, 1, 5, "Isra Mikraj Nabi Muhammad SAW"),
    (2027, 2, 5, "Cuti Bersama Tahun Baru Imlek"),
    (2027, 2, 6, "Tahun Baru Imlek 2578 Kongzili"),
    (2027, 3, 8, "Hari Suci Nyepi (Tahun Baru Saka 1949)"),
    (2027, 3, 9, "Cuti Bersama Idulfitri 1448 Hijriah"),
    (2027, 3, 10, "Hari Raya Idulfitri 1448 Hijriah"),
    (2027, 3, 11, "Hari Raya Idulfitri 1448 Hijriah"),
    (2027, 3, 12, "Cuti Bersama Idulfitri 1448 Hijriah"),
    (2027, 3, 15, "Cuti Bersama Idulfitri 1448 Hijriah"),
    (2027, 3, 25, "Cuti Bersama Wafat Yesus Kristus"),
    (2027, 5, 17, "Hari Raya Iduladha 1448 Hijriah"),
    (2027, 5, 18, "Cuti Bersama Iduladha 1448 Hijriah"),
    (2027, 5, 19, "Cuti Bersama Hari Raya Waisak"),
    (2027, 5, 20, "Hari Raya Waisak 2571 BE"),
    (2027, 6, 6, "Tahun Baru Islam 1449 Hijriah"),
    (2027, 8, 15, "Maulid Nabi Muhammad SAW"),
    (2027, 12, 24, "Cuti Bersama Hari Raya Natal"),
    (2027, 12, 26, "Isra Mikraj Nabi Muhammad SAW"),
];

/// Curated UN international days and major global observances.
const INTERNATIONAL_FIXED: &[(u8, u8, &str)] = &[
    (1, 1, k!("New Year's Day")),
    (1, 4, k!("World Braille Day")),
    (1, 24, k!("International Day of Education")),
    (1, 26, k!("International Day of Clean Energy")),
    (2, 4, k!("World Cancer Day")),
    (2, 11, k!("International Day of Women and Girls in Science")),
    (2, 20, k!("World Day of Social Justice")),
    (2, 21, k!("International Mother Language Day")),
    (3, 8, k!("International Women's Day")),
    (3, 20, k!("International Day of Happiness")),
    (3, 21, k!("International Day of Forests")),
    (3, 22, k!("World Water Day")),
    (4, 7, k!("World Health Day")),
    (4, 22, k!("Earth Day")),
    (4, 23, k!("World Book and Copyright Day")),
    (5, 1, k!("International Workers' Day")),
    (5, 3, k!("World Press Freedom Day")),
    (5, 15, k!("International Day of Families")),
    (5, 21, k!("World Day for Cultural Diversity")),
    (6, 5, k!("World Environment Day")),
    (6, 8, k!("World Oceans Day")),
    (6, 20, k!("World Refugee Day")),
    (7, 30, k!("International Day of Friendship")),
    (8, 12, k!("International Youth Day")),
    (8, 19, k!("World Humanitarian Day")),
    (9, 8, k!("International Literacy Day")),
    (9, 21, k!("International Day of Peace")),
    (9, 27, k!("World Tourism Day")),
    (10, 5, k!("World Teachers' Day")),
    (10, 10, k!("World Mental Health Day")),
    (10, 16, k!("World Food Day")),
    (10, 24, k!("United Nations Day")),
    (11, 10, k!("World Science Day")),
    (11, 16, k!("International Day for Tolerance")),
    (11, 20, k!("World Children's Day")),
    (12, 1, k!("World AIDS Day")),
    (12, 3, k!("International Day of Persons with Disabilities")),
    (12, 10, k!("Human Rights Day")),
    (12, 18, k!("International Migrants Day")),
    (12, 25, k!("Christmas Day")),
    (12, 31, k!("New Year's Eve")),
];

fn all_day(d: Day, title: &str) -> Event {
    let start = d.number() * DAY_MIN;
    Event { title: Arc::from(title), start, end: start + DAY_MIN, all_day: true }
}

fn touches_day(e: &Event, d: Day) -> bool {
    let day = d.number() * DAY_MIN;
    e.start < day + DAY_MIN && e.end.max(e.start + 1) > day
}

fn parse_day_ymd(raw: &str) -> Option<Day> {
    let mut parts = raw.trim().split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u8 = parts.next()?.parse().ok()?;
    let day: u8 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1900..=2200).contains(&year) {
        return None;
    }
    NaiveDate::from_ymd_opt(year, u32::from(month), u32::from(day))?;
    Some(Day { year, month, day })
}

pub fn dedup_day_events(events: &mut Vec<Event>) {
    let mut seen: HashSet<(i64, bool, String)> = HashSet::with_capacity(events.len());
    events.retain(|e| seen.insert((e.start, e.all_day, e.title.to_lowercase())));
}

#[derive(Deserialize)]
struct GlianaItem {
    tanggal: String,
    keterangan: String,
}

#[derive(Deserialize)]
struct GlianaResponse {
    #[serde(default)]
    libur_nasional: Vec<GlianaItem>,
    #[serde(default)]
    cuti_bersama: Vec<GlianaItem>,
    #[serde(default)]
    tahun_tersedia: Vec<i32>,
}

/// Parses `api.glianalabs.com/v1/tools/hari-libur?year={year}` JSON into
/// all-day events plus its advertised `tahun_tersedia` list.
pub fn parse_gliana_indonesia(bytes: &[u8]) -> Option<(Vec<Event>, Vec<i32>)> {
    let resp: GlianaResponse = serde_json::from_slice(bytes).ok()?;
    let mut out = Vec::with_capacity(resp.libur_nasional.len() + resp.cuti_bersama.len());
    for item in resp.libur_nasional {
        let title = item.keterangan.trim();
        if let Some(d) = parse_day_ymd(&item.tanggal)
            && !title.is_empty()
        {
            out.push(all_day(d, title));
        }
    }
    for item in resp.cuti_bersama {
        let raw = item.keterangan.trim();
        let Some(d) = parse_day_ymd(&item.tanggal) else { continue };
        if raw.is_empty() {
            continue;
        }
        let title = if raw.to_ascii_lowercase().contains("cuti") {
            raw.to_string()
        } else {
            format!("Cuti Bersama {raw}")
        };
        out.push(all_day(d, &title));
    }
    dedup_day_events(&mut out);
    (!out.is_empty()).then_some((out, resp.tahun_tersedia))
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NagerHoliday {
    date: String,
    #[serde(default)]
    local_name: String,
    #[serde(default)]
    name: String,
    #[serde(default = "default_true")]
    global: bool,
}

/// Parses Nager.Date `v3/PublicHolidays/{year}/{country}` JSON into all-day events.
pub fn parse_nager_holidays(bytes: &[u8]) -> Option<Vec<Event>> {
    let items: Vec<NagerHoliday> = serde_json::from_slice(bytes).ok()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if !item.global {
            continue;
        }
        let Some(d) = parse_day_ymd(&item.date) else { continue };
        let title = if !item.local_name.trim().is_empty() {
            item.local_name.trim()
        } else {
            item.name.trim()
        };
        if !title.is_empty() {
            out.push(all_day(d, title));
        }
    }
    dedup_day_events(&mut out);
    (!out.is_empty()).then_some(out)
}

/// Target calendar years for Indonesian online fetching, ordered with
/// the current year first so Gliana's `tahun_tersedia` informs the rest.
pub fn indonesia_target_years(today: Day, horizon_days: i64) -> Vec<i32> {
    let curr = today.year;
    let end_year = Day::from_number(today.number() + horizon_days).year.min(curr + 2);
    let mut years = vec![curr];
    for y in [curr + 1, curr - 1] {
        if !years.contains(&y) {
            years.push(y);
        }
    }
    for y in (curr + 2)..=end_year {
        if !years.contains(&y) {
            years.push(y);
        }
    }
    years
}

/// Keeps events from primary public APIs for `covered_years` and appends
/// Google ICS fallback events only for uncovered years.
pub fn merge_indonesia_sources(mut primary: Vec<Event>, covered_years: &HashSet<i32>, ics_fallback: Vec<Event>) -> Vec<Event> {
    for ev in ics_fallback {
        let day = Day::from_number(ev.start.div_euclid(DAY_MIN));
        if !covered_years.contains(&day.year) {
            primary.push(ev);
        }
    }
    dedup_day_events(&mut primary);
    primary
}

/// Gregorian Easter Sunday via the anonymous Meeus/Jones/Butcher algorithm.
pub fn easter_sunday(year: i32) -> Option<Day> {
    if !(1583..=4099).contains(&year) {
        return None;
    }
    let a = year.rem_euclid(19);
    let b = year.div_euclid(100);
    let c = year.rem_euclid(100);
    let d = b.div_euclid(4);
    let e = b.rem_euclid(4);
    let f = (b + 8).div_euclid(25);
    let g = (b - f + 1).div_euclid(3);
    let h = (19 * a + b - d - g + 15).rem_euclid(30);
    let i = c.div_euclid(4);
    let k = c.rem_euclid(4);
    let l = (32 + 2 * e + 2 * i - h - k).rem_euclid(7);
    let m = (a + 11 * h + 22 * l).div_euclid(451);
    let month = (h + l - 7 * m + 114).div_euclid(31) as u8;
    let day = ((h + l - 7 * m + 114).rem_euclid(31) + 1) as u8;
    Some(Day { year, month, day })
}

fn indonesia_christian_holiday(d: Day) -> Option<&'static str> {
    let easter = easter_sunday(d.year)?.number();
    match d.number() - easter {
        -2 => Some("Wafat Yesus Kristus"),
        0 => Some("Kebangkitan Yesus Kristus (Paskah)"),
        39 => Some("Kenaikan Yesus Kristus"),
        _ => None,
    }
}

fn has_indonesia_holiday_on(d: Day) -> bool {
    INDONESIA_FIXED_HOLIDAYS.iter().any(|&(m, day, _)| (m, day) == (d.month, d.day))
        || indonesia_christian_holiday(d).is_some()
        || INDONESIA_SKB_MOVABLE.iter().any(|&(y, m, day, _)| (y, m, day) == (d.year, d.month, d.day))
}

fn push_indonesia_holidays(d: Day, out: &mut Vec<Event>) {
    for &(m, day, title) in INDONESIA_FIXED_HOLIDAYS {
        if (m, day) == (d.month, d.day) {
            out.push(all_day(d, title));
        }
    }
    if let Some(title) = indonesia_christian_holiday(d) {
        out.push(all_day(d, title));
    }
    for &(y, m, day, title) in INDONESIA_SKB_MOVABLE {
        if (y, m, day) == (d.year, d.month, d.day) {
            out.push(all_day(d, title));
        }
    }
}

pub fn has_indonesia_on(d: Day, online: Option<&[Event]>) -> bool {
    online.is_some_and(|list| list.iter().any(|e| touches_day(e, d)))
        || has_indonesia_holiday_on(d)
        || INDONESIA_COMMEMORATIVE.iter().any(|&(m, day, _)| (m, day) == (d.month, d.day))
}

pub fn indonesia_on(d: Day, online: Option<&[Event]>) -> Vec<Event> {
    let mut out = Vec::new();
    let mut online_covered = false;
    if let Some(list) = online {
        for e in list {
            if touches_day(e, d) {
                out.push(e.clone());
                online_covered = true;
            }
        }
    }
    // Use Google's online ICS as primary when it covers the day; fall back
    // to built-in holidays when offline or when a date is missing from the feed.
    if !online_covered {
        push_indonesia_holidays(d, &mut out);
    }
    let existing: HashSet<String> = out.iter().map(|e| e.title.to_lowercase()).collect();
    for &(m, day, title) in INDONESIA_COMMEMORATIVE {
        if (m, day) == (d.month, d.day) && !existing.contains(&title.to_lowercase()) {
            out.push(all_day(d, title));
        }
    }
    out
}

pub fn has_international_on(d: Day, online: Option<&[Event]>) -> bool {
    online.is_some_and(|list| list.iter().any(|e| touches_day(e, d)))
        || INTERNATIONAL_FIXED.iter().any(|&(m, day, _)| (m, day) == (d.month, d.day))
        || easter_sunday(d.year) == Some(d)
}

pub fn international_on(d: Day, online: Option<&[Event]>) -> Vec<Event> {
    let mut out = Vec::new();
    let mut online_covered = false;
    if let Some(list) = online {
        for e in list {
            if touches_day(e, d) {
                out.push(e.clone());
                online_covered = true;
            }
        }
    }
    let universal_holiday = matches!((d.month, d.day), (1, 1) | (5, 1) | (12, 25) | (12, 31));
    if !online_covered || universal_holiday {
        for &(m, day, key) in INTERNATIONAL_FIXED {
            if (m, day) == (d.month, d.day) {
                out.push(all_day(d, tr(key)));
            }
        }
    }
    if easter_sunday(d.year) == Some(d) && !out.iter().any(|e| e.title.to_ascii_lowercase().contains("easter")) {
        out.push(all_day(d, tr(k!("Easter Sunday"))));
    }
    dedup_day_events(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u8, day: u8) -> Day {
        Day { year, month, day }
    }

    fn titles(events: Vec<Event>) -> Vec<String> {
        events.into_iter().map(|e| e.title.to_string()).collect()
    }

    #[test]
    fn easter_computus_matches_known_gregorian_years() {
        assert_eq!(easter_sunday(2024), Some(d(2024, 3, 31)));
        assert_eq!(easter_sunday(2025), Some(d(2025, 4, 20)));
        assert_eq!(easter_sunday(2026), Some(d(2026, 4, 5)));
        assert_eq!(easter_sunday(2027), Some(d(2027, 3, 28)));
        assert_eq!(easter_sunday(2028), Some(d(2028, 4, 16)));
    }

    #[test]
    fn indonesia_offline_includes_national_holidays_joint_leave_and_commemorative_days() {
        assert_eq!(titles(indonesia_on(d(2026, 8, 17), None)), ["Hari Kemerdekaan RI"]);
        assert_eq!(titles(indonesia_on(d(2026, 3, 20), None)), ["Cuti Bersama Idulfitri 1447 Hijriah"]);
        assert_eq!(titles(indonesia_on(d(2026, 3, 21), None)), ["Hari Raya Idulfitri 1447 Hijriah"]);
        assert_eq!(titles(indonesia_on(d(2026, 4, 3), None)), ["Wafat Yesus Kristus"]);
        assert_eq!(titles(indonesia_on(d(2026, 5, 14), None)), ["Kenaikan Yesus Kristus"]);
        assert_eq!(titles(indonesia_on(d(2026, 4, 21), None)), ["Hari Kartini"]);
        assert_eq!(titles(indonesia_on(d(2026, 10, 28), None)), ["Hari Sumpah Pemuda"]);
        // Two distinct events falling on 20 May 2027 both appear without collapsing.
        assert_eq!(titles(indonesia_on(d(2027, 5, 20), None)), ["Hari Raya Waisak 2571 BE", "Hari Kebangkitan Nasional"]);
        assert_eq!(titles(indonesia_on(d(2027, 12, 26), None)), ["Isra Mikraj Nabi Muhammad SAW"]);
        // Future years beyond the SKB lookup still compute fixed & Christian holidays.
        assert_eq!(titles(indonesia_on(d(2030, 8, 17), None)), ["Hari Kemerdekaan RI"]);
        assert_eq!(titles(indonesia_on(d(2028, 4, 14), None)), ["Wafat Yesus Kristus"]);
        assert!(indonesia_on(d(2026, 2, 10), None).is_empty());
    }

    #[test]
    fn online_indonesian_feed_avoids_duplicates_and_fills_gaps_and_commemoratives() {
        let online = vec![
            all_day(d(2027, 1, 1), "Hari Tahun Baru"),
            all_day(d(2027, 8, 17), "Hari Proklamasi Kemerdekaan R.I."),
        ];
        // Online holiday replaces built-in fixed holiday for the covered day (no duplicate).
        assert_eq!(titles(indonesia_on(d(2027, 1, 1), Some(&online))), ["Hari Tahun Baru"]);
        assert_eq!(titles(indonesia_on(d(2027, 8, 17), Some(&online))), ["Hari Proklamasi Kemerdekaan R.I."]);
        // Days omitted from online feed fall back to built-in SKB/Computus/fixed dates.
        assert_eq!(titles(indonesia_on(d(2027, 12, 26), Some(&online))), ["Isra Mikraj Nabi Muhammad SAW"]);
        // Commemorative days always show alongside online holidays.
        assert_eq!(titles(indonesia_on(d(2027, 11, 10), Some(&online))), ["Hari Pahlawan"]);
        assert!(has_indonesia_on(d(2027, 1, 1), Some(&online)));
        assert!(has_indonesia_on(d(2027, 11, 10), Some(&online)));
        assert!(!has_indonesia_on(d(2027, 2, 10), Some(&online)));
    }

    #[test]
    fn international_events_cover_un_days_global_observances_and_easter() {
        assert_eq!(titles(international_on(d(2026, 3, 8), None)), ["International Women's Day"]);
        assert_eq!(titles(international_on(d(2026, 4, 22), None)), ["Earth Day"]);
        assert_eq!(titles(international_on(d(2026, 5, 1), None)), ["International Workers' Day"]);
        assert_eq!(titles(international_on(d(2026, 12, 10), None)), ["Human Rights Day"]);
        assert_eq!(titles(international_on(d(2026, 4, 5), None)), ["Easter Sunday"]);
        assert!(has_international_on(d(2026, 10, 24), None));
        assert!(!has_international_on(d(2026, 4, 21), None));
        assert!(international_on(d(2026, 3, 8), None).into_iter().all(|e| e.all_day && e.end - e.start == DAY_MIN));
    }

    #[test]
    fn online_international_feed_avoids_duplicates_and_keeps_global_holidays() {
        let online = vec![
            all_day(d(2025, 4, 20), "Chinese Language Day"),
            all_day(d(2026, 4, 22), "International Mother Earth Day"),
            all_day(d(2026, 3, 21), "World Poetry Day"),
        ];
        // UN ICS name supersedes fixed synonym on the same day (no double Earth Day).
        assert_eq!(titles(international_on(d(2026, 4, 22), Some(&online))), ["International Mother Earth Day"]);
        // Uncovered dates still surface global holidays and newer UN days.
        assert_eq!(titles(international_on(d(2026, 1, 1), Some(&online))), ["New Year's Day"]);
        assert_eq!(titles(international_on(d(2026, 1, 24), Some(&online))), ["International Day of Education"]);
        // Easter Sunday still shows even when another UN day falls on the same date (2025-04-20).
        assert_eq!(titles(international_on(d(2025, 4, 20), Some(&online))), ["Chinese Language Day", "Easter Sunday"]);
        assert!(has_international_on(d(2026, 3, 21), Some(&online)));
    }

    #[test]
    fn gliana_and_nager_public_api_parsers_handle_real_schemas_and_fallback() {
        let gliana = br#"{
            "tahun": 2026,
            "libur_nasional": [
                {"tanggal": "2026-01-01", "hari": "Kamis", "keterangan": "Tahun Baru 2026 Masehi"},
                {"tanggal": "2026-08-17", "hari": "Senin", "keterangan": "Proklamasi Kemerdekaan"}
            ],
            "cuti_bersama": [
                {"tanggal": "2026-03-20", "hari": "Jumat", "keterangan": "Idul Fitri 1447 Hijriah"},
                {"tanggal": "2026-12-24", "hari": "Kamis", "keterangan": "Cuti Bersama Natal"}
            ],
            "tahun_tersedia": [2026, 2027]
        }"#;
        let (evs, avail) = parse_gliana_indonesia(gliana).expect("valid Gliana payload");
        assert_eq!(avail, [2026, 2027]);
        assert_eq!(evs[0].title.as_ref(), "Tahun Baru 2026 Masehi");
        assert_eq!(evs[2].title.as_ref(), "Cuti Bersama Idul Fitri 1447 Hijriah");
        assert_eq!(evs[3].title.as_ref(), "Cuti Bersama Natal");
        assert_eq!(parse_gliana_indonesia(br#"{"error":"not found"}"#), None);

        let nager = br#"[
            {"date":"2028-1-1","localName":"Tahun Baru Masehi","name":"New Year's Day","global":true},
            {"date":"2028-04-14","localName":"","name":"Good Friday","global":true},
            {"date":"2028-09-09","localName":"Regional","name":"Regional","global":false}
        ]"#;
        let nager_evs = parse_nager_holidays(nager).expect("valid Nager payload");
        assert_eq!(nager_evs.len(), 2);
        assert_eq!(nager_evs[0].title.as_ref(), "Tahun Baru Masehi");
        assert_eq!(nager_evs[1].title.as_ref(), "Good Friday");

        let mut covered = HashSet::new();
        covered.insert(2026);
        let merged = merge_indonesia_sources(
            vec![all_day(d(2026, 8, 17), "Proklamasi Kemerdekaan")],
            &covered,
            vec![all_day(d(2026, 8, 17), "Should Skip Covered Year"), all_day(d(2025, 8, 17), "HUT RI ke-80")],
        );
        assert_eq!(titles(merged), ["Proklamasi Kemerdekaan", "HUT RI ke-80"]);
        assert_eq!(indonesia_target_years(d(2026, 12, 29), 400), [2026, 2027, 2025, 2028]);
    }

    #[test]
    fn preset_events_are_all_day_non_empty_and_unique_per_day_across_years() {
        let start = d(2025, 1, 1).number();
        let end = d(2030, 12, 31).number();
        for n in start..=end {
            let day = Day::from_number(n);
            for list in [indonesia_on(day, None), international_on(day, None)] {
                let mut seen = HashSet::new();
                for ev in list {
                    assert!(ev.all_day && ev.start == n * DAY_MIN && ev.end == (n + 1) * DAY_MIN, "{day:?}: {ev:?}");
                    assert!(!ev.title.trim().is_empty(), "{day:?}");
                    assert!(seen.insert(ev.title.to_lowercase()), "duplicate on {day:?}: {}", ev.title);
                }
            }
        }
    }
}
