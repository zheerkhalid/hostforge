//! Dates without a date library: Unix seconds to and from calendar dates.

/// Days since 1970-01-01 for a calendar date (Howard Hinnant's algorithm).
pub fn days(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// (year, month, day, hour, minute, second) in UTC.
pub fn civil(ts: i64) -> (i64, u32, u32, u32, u32, u32) {
    let z = ts.div_euclid(86_400) + 719_468;
    let s = ts.rem_euclid(86_400) as u32;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d, s / 3600, s / 60 % 60, s % 60)
}

/// `None` when a field is out of range.
pub fn stamp(y: i64, m: u32, d: u32, h: u32, min: u32, s: u32) -> Option<i64> {
    if !(1..=12).contains(&m) || d == 0 || h > 23 || min > 59 || s > 60 || !(1..=9999).contains(&y) {
        return None;
    }
    let last = match m {
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    };
    (d <= last).then(|| days(y, m, d) * 86_400 + (h * 3600 + min * 60 + s) as i64)
}

/// `YYYYMMDDHHMMSS[.sss]` in UTC (MLSD, MDTM).
pub fn parse_compact(s: &str) -> Option<i64> {
    let s = s.split('.').next()?;
    if s.len() < 14 || !s.is_ascii() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Some old servers write the year 2000 as 19100.
    let (y, rest) = if s.len() == 15 && s.starts_with("191") { (1900 + s[2..5].parse::<i64>().ok()?, &s[5..]) } else { (s[..4].parse().ok()?, &s[4..14]) };
    let n = |a: usize| rest[a..a + 2].parse::<u32>().ok();
    stamp(y, n(0)?, n(2)?, n(4)?, n(6)?, n(8)?)
}

pub fn compact(ts: i64) -> String {
    let (y, m, d, h, mi, s) = civil(ts);
    format!("{y:04}{m:02}{d:02}{h:02}{mi:02}{s:02}")
}

pub fn system(ts: i64) -> std::time::SystemTime {
    let base = std::time::UNIX_EPOCH;
    let d = std::time::Duration::from_secs(ts.unsigned_abs());
    if ts >= 0 { base.checked_add(d) } else { base.checked_sub(d) }.unwrap_or(base)
}

pub fn unix(t: std::time::SystemTime) -> i64 {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// Seconds to add to UTC for this PC's time zone at that moment (with daylight saving).
#[cfg(windows)]
pub fn local_offset(ts: i64) -> i64 {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
    let (y, m, d, h, mi, s) = civil(ts);
    if !(1601..=9999).contains(&y) {
        return 0;
    }
    let utc = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDay: d as u16, wHour: h as u16, wMinute: mi as u16, wSecond: s as u16, ..Default::default() };
    let mut l = SYSTEMTIME::default();
    if unsafe { SystemTimeToTzSpecificLocalTime(None, &utc, &mut l) }.is_err() {
        return 0;
    }
    stamp(l.wYear as i64, l.wMonth as u32, l.wDay as u32, l.wHour as u32, l.wMinute as u32, l.wSecond as u32).map_or(0, |x| x - ts)
}

#[cfg(not(windows))]
pub fn local_offset(_: i64) -> i64 {
    0
}

/// `2026-12-23 18:20` in this PC's time zone.
pub fn show(ts: i64) -> String {
    let (y, m, d, h, mi, _) = civil(ts + local_offset(ts));
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        for ts in [0, 951_782_399, 951_782_400, 1_766_050_000, 4_102_444_800, -1] {
            let (y, m, d, h, mi, s) = civil(ts);
            assert_eq!(stamp(y, m, d, h, mi, s), Some(ts));
            if ts >= 0 {
                assert_eq!(parse_compact(&compact(ts)), Some(ts));
            }
            assert_eq!(unix(system(ts)), ts);
        }
        assert_eq!(parse_compact("20240229123456.789"), stamp(2024, 2, 29, 12, 34, 56));
        assert_eq!(parse_compact("20230229123456"), None);
        assert_eq!(parse_compact("2023"), None);
        assert_eq!(parse_compact("２０２３０２０１１２３４５６"), None);
        assert_eq!(parse_compact("191240101000000"), stamp(2024, 1, 1, 0, 0, 0));
    }
}
