//! Dates and times of the chat screens: the module's RFC 3339 stamps, the device's UTC offset, and the French labels.
//!
//! The chat module serialises every timestamp as RFC 3339 (`2026-10-19T09:30:00.123456Z`). The screens show them in
//! the phone's local time, like the web and the retired Kotlin app did. This crate carries no zone database, so the
//! UTC offset comes from the OS one instant at a time ([`device_offset`], `localtime_r`, which also knows daylight
//! saving); every label function takes the offset provider as a parameter, so the labels are pure and unit-tested with
//! a fixed offset.
//!
//! The calendar maths is the proleptic Gregorian days-from-civil algorithm: no date crate is needed.

/// Gives the device's offset from UTC, in seconds east, at an instant (seconds since the Unix epoch).
pub type OffsetFn = fn(i64) -> i32;

const SECS_PER_DAY: i64 = 86_400;

/// French month names, for the day separators.
const MONTHS: [&str; 12] =
    ["janvier", "février", "mars", "avril", "mai", "juin", "juillet", "août", "septembre", "octobre", "novembre", "décembre"];

/// French weekday abbreviations, Monday first.
const WEEKDAYS: [&str; 7] = ["lun.", "mar.", "mer.", "jeu.", "ven.", "sam.", "dim."];

/// The device's UTC offset at `epoch_secs`, in seconds east of UTC (`7200` in Paris in summer). Zero when the OS cannot
/// say, and on a host without `localtime_r` (the tests then use a fixed offset instead).
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // `tm_gmtoff` and `time_t` are as wide as the target's `long`: the casts only narrow on 64-bit targets
pub fn device_offset(epoch_secs: i64) -> i32 {
    use std::mem::MaybeUninit;
    // `time_t` is 64-bit on every target but the 32-bit Android ABIs, where today's dates fit all the same.
    let t = epoch_secs as libc::time_t;
    let mut tm = MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: `localtime_r` only writes into the buffer it is given, and returns non-null exactly when it filled it
    // in completely; the buffer is read only after that check.
    unsafe {
        if libc::localtime_r(&t, tm.as_mut_ptr()).is_null() {
            return 0;
        }
        // `tm_gmtoff` is a `long`: 32-bit on the 32-bit ABIs, and a zone offset (at most a day of seconds) fits either way.
        tm.assume_init().tm_gmtoff as i32
    }
}

/// The device's UTC offset: unknown here, so UTC.
#[cfg(not(unix))]
pub fn device_offset(_epoch_secs: i64) -> i32 {
    0
}

// ── Parsing ───────────────────────────────────────────────────────────────────────────────────────────────────────

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date `(year, month, day)` of a day count since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// An RFC 3339 timestamp as milliseconds since the Unix epoch (UTC), or `None` when it is not one. Accepts a `Z` or a
/// `±HH:MM` zone (a missing zone reads as UTC) and any number of fraction digits (the module sends microseconds).
pub fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let digits = b.get(from..from + len)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(digits).ok()?.parse().ok()
    };
    let (year, month, day) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if !matches!(b.get(10), Some(b'T' | b't' | b' ')) || b.get(13) != Some(&b':') || b.get(16) != Some(&b':') {
        return None;
    }
    let (hour, minute, second) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut i = 19;
    let mut millis = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return None;
        }
        // Milliseconds are the first three digits, right-padded: ".5" is 500 ms, ".123456" is 123 ms.
        for (k, d) in b[start..i].iter().take(3).enumerate() {
            millis += i64::from(d - b'0') * [100, 10, 1][k];
        }
    }
    let zone_secs = match b.get(i) {
        None | Some(b'Z' | b'z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let (h, m) = (num(i + 1, 2)?, num(i + 4, 2)?);
            if b.get(i + 3) != Some(&b':') || h > 23 || m > 59 {
                return None;
            }
            let secs = h * 3600 + m * 60;
            if *sign == b'-' {
                -secs
            } else {
                secs
            }
        }
        Some(_) => return None,
    };
    let secs = days_from_civil(year, month, day) * SECS_PER_DAY + hour * 3600 + minute * 60 + second.min(59) - zone_secs;
    Some(secs * 1000 + millis)
}

// ── Local time ────────────────────────────────────────────────────────────────────────────────────────────────────

/// The local day number (days since 1970-01-01, in local time) of an instant.
pub fn local_day(ms: i64, off: OffsetFn) -> i64 {
    let secs = ms.div_euclid(1000);
    (secs + i64::from(off(secs))).div_euclid(SECS_PER_DAY)
}

/// `"09:42"`: the local time of day of an instant.
pub fn clock(ms: i64, off: OffsetFn) -> String {
    let secs = ms.div_euclid(1000);
    let of_day = (secs + i64::from(off(secs))).rem_euclid(SECS_PER_DAY);
    format!("{:02}:{:02}", of_day / 3600, (of_day % 3600) / 60)
}

/// The weekday abbreviation (`"lun."`) of a local day number.
fn weekday(day: i64) -> &'static str {
    // 1970-01-01 was a Thursday, index 3 of the Monday-first table.
    WEEKDAYS[usize::try_from((day + 3).rem_euclid(7)).unwrap_or(0)]
}

/// What a conversation row shows on the right: the time today, `"Hier"`, the weekday within the week, else the date.
/// Empty for an unknown instant (`ms <= 0`).
pub fn row_stamp(ms: i64, now_ms: i64, off: OffsetFn) -> String {
    if ms <= 0 {
        return String::new();
    }
    let (day, today) = (local_day(ms, off), local_day(now_ms, off));
    match today - day {
        // Today, or an instant a skewed clock puts in the future.
        i64::MIN..=0 => clock(ms, off),
        1 => "Hier".to_string(),
        2..=6 => weekday(day).to_string(),
        _ => {
            let (y, m, d) = civil_from_days(day);
            format!("{d:02}/{m:02}/{y:04}")
        }
    }
}

/// The separator between two days of messages: `"Aujourd'hui"`, `"Hier"`, else `"19 octobre 2026"`.
pub fn date_pill(ms: i64, now_ms: i64, off: OffsetFn) -> String {
    let (day, today) = (local_day(ms, off), local_day(now_ms, off));
    match today - day {
        0 => "Aujourd'hui".to_string(),
        1 => "Hier".to_string(),
        _ => {
            let (y, m, d) = civil_from_days(day);
            let month = MONTHS[usize::try_from(m - 1).unwrap_or(0).min(11)];
            if d == 1 {
                format!("1er {month} {y}")
            } else {
                format!("{d} {month} {y}")
            }
        }
    }
}

/// The current time in milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(_: i64) -> i32 {
        0
    }
    /// Paris in winter.
    fn cet(_: i64) -> i32 {
        3600
    }

    #[test]
    fn the_civil_calendar_round_trips() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(2026, 10, 19), 20_745);
        for z in [-800_000, -1, 0, 59, 60, 11_016, 20_745, 2_932_896] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z, "round trip of day {z}");
        }
        assert_eq!(civil_from_days(20_745), (2026, 10, 19));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29), "a leap day");
    }

    #[test]
    fn rfc3339_stamps_parse_to_epoch_milliseconds() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_ms("2026-10-19T09:30:00Z"), Some(1_792_402_200_000));
        // The module's microsecond fraction keeps its milliseconds.
        assert_eq!(parse_rfc3339_ms("2026-10-19T09:30:00.123456Z"), Some(1_792_402_200_123));
        assert_eq!(parse_rfc3339_ms("2026-10-19T09:30:00.5Z"), Some(1_792_402_200_500));
        // A zone offset is applied: 11:30+02:00 is 09:30 UTC.
        assert_eq!(parse_rfc3339_ms("2026-10-19T11:30:00+02:00"), Some(1_792_402_200_000));
        assert_eq!(parse_rfc3339_ms("2026-10-19T04:00:00-05:30"), Some(1_792_402_200_000));
        // chrono's other spelling of UTC, and a missing zone.
        assert_eq!(parse_rfc3339_ms("2026-10-19T09:30:00+00:00"), Some(1_792_402_200_000));
        assert_eq!(parse_rfc3339_ms("2026-10-19 09:30:00"), Some(1_792_402_200_000));
        // Before the epoch.
        assert_eq!(parse_rfc3339_ms("1969-12-31T23:59:59Z"), Some(-1000));
    }

    #[test]
    fn malformed_stamps_are_refused() {
        for bad in ["", "yesterday", "2026-10-19", "2026-13-01T00:00:00Z", "2026-10-19T25:00:00Z", "2026-10-19T09:30Z", "2026-10-19T09:30:00.Z", "2026-10-19T09:30:00+0200", "2026-10-19T09:30:00X"] {
            assert_eq!(parse_rfc3339_ms(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_clock_shows_the_local_time_of_day() {
        let ms = parse_rfc3339_ms("2026-10-19T09:30:00Z").expect("stamp");
        assert_eq!(clock(ms, utc), "09:30");
        assert_eq!(clock(ms, cet), "10:30");
        // The offset can carry the instant into the next local day.
        let late = parse_rfc3339_ms("2026-10-19T23:45:00Z").expect("stamp");
        assert_eq!(clock(late, cet), "00:45");
        assert_eq!(local_day(late, cet), local_day(late, utc) + 1);
        assert_eq!(clock(0, utc), "00:00");
    }

    #[test]
    fn a_row_stamp_is_the_time_today_then_yesterday_then_the_weekday_then_the_date() {
        // Monday 2026-10-19, noon UTC.
        let now = parse_rfc3339_ms("2026-10-19T12:00:00Z").expect("now");
        let at = |s: &str| parse_rfc3339_ms(s).expect("stamp");
        assert_eq!(row_stamp(at("2026-10-19T09:42:00Z"), now, utc), "09:42");
        assert_eq!(row_stamp(at("2026-10-18T23:00:00Z"), now, utc), "Hier");
        assert_eq!(row_stamp(at("2026-10-17T10:00:00Z"), now, utc), "sam.");
        assert_eq!(row_stamp(at("2026-10-13T10:00:00Z"), now, utc), "mar.", "six days back is still the weekday");
        assert_eq!(row_stamp(at("2026-10-12T10:00:00Z"), now, utc), "12/10/2026", "a week back is a date");
        assert_eq!(row_stamp(at("2025-01-05T10:00:00Z"), now, utc), "05/01/2025");
        assert_eq!(row_stamp(0, now, utc), "", "an unknown instant has no label");
        // A message stamped slightly in the future (clock skew) still reads as today.
        assert_eq!(row_stamp(at("2026-10-19T12:05:00Z"), now, utc), "12:05");
        // The local day decides, not the UTC one: 23:30 UTC on the 18th is 00:30 on the 19th in Paris.
        assert_eq!(row_stamp(at("2026-10-18T23:30:00Z"), now, cet), "00:30");
    }

    #[test]
    fn the_date_pill_names_today_yesterday_then_the_full_date() {
        let now = parse_rfc3339_ms("2026-10-19T12:00:00Z").expect("now");
        let at = |s: &str| parse_rfc3339_ms(s).expect("stamp");
        assert_eq!(date_pill(at("2026-10-19T01:00:00Z"), now, utc), "Aujourd'hui");
        assert_eq!(date_pill(at("2026-10-18T20:00:00Z"), now, utc), "Hier");
        assert_eq!(date_pill(at("2026-02-14T20:00:00Z"), now, utc), "14 février 2026");
        assert_eq!(date_pill(at("2026-03-01T20:00:00Z"), now, utc), "1er mars 2026");
        assert_eq!(date_pill(at("2025-12-31T20:00:00Z"), now, utc), "31 décembre 2025");
    }

    #[test]
    fn the_weekday_table_starts_on_monday() {
        // 2026-10-19 is a Monday.
        assert_eq!(weekday(days_from_civil(2026, 10, 19)), "lun.");
        assert_eq!(weekday(days_from_civil(2026, 10, 25)), "dim.");
        assert_eq!(weekday(0), "jeu.", "1970-01-01 was a Thursday");
        assert_eq!(weekday(-1), "mer.");
    }

    #[cfg(unix)]
    #[test]
    fn the_device_offset_is_a_plausible_zone_offset() {
        let off = device_offset(1_792_402_200);
        assert!((-14 * 3600..=14 * 3600).contains(&off), "offset {off}");
        assert_eq!(off % 900, 0, "zone offsets are whole quarter hours");
    }
}
