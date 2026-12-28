//! Zero-dependency UTC ISO-8601 date parsing and formatting matching JS `Date.parse` / `toISOString`.

/// Converts UTC milliseconds since Unix epoch to ISO-8601 (`YYYY-MM-DDTHH:MM:SS.sssZ`).
pub fn epoch_ms_to_iso8601(ms: i64) -> Option<String> {
    // JS Date range is ±8.64e15 ms from epoch.
    if !(-8_640_000_000_000_000..=8_640_000_000_000_000).contains(&ms) {
        return None;
    }
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sec_of_day = secs.rem_euclid(86_400);

    let hour = sec_of_day / 3600;
    let minute = (sec_of_day % 3600) / 60;
    let second = sec_of_day % 60;

    let (year, month, day) = civil_from_days(days);
    if !(0..=9999).contains(&year) {
        let sign = if year < 0 { '-' } else { '+' };
        return Some(format!(
            "{sign}{:06}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z",
            year.unsigned_abs()
        ));
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
    ))
}

/// Howard Hinnant civil-from-days algorithm (Gregorian calendar).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// Howard Hinnant days-from-civil algorithm.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_adj = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * m_adj + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Parses ISO-8601 timestamps (e.g. `2026-12-04T12:00:00Z`, `2026-12-04T12:00:00.123+02:00`, `2026-12-04`) to epoch ms.
pub fn parse_iso8601_ms(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.len() < 10 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if s.len() == 10 {
        return Some(days * 86_400_000);
    }
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let rest = &s[11..];
    if rest.len() < 5 || rest.as_bytes()[2] != b':' {
        return None;
    }
    let hour: i64 = rest[0..2].parse().ok()?;
    let minute: i64 = rest[3..5].parse().ok()?;
    let mut pos = 5usize;
    let second: i64 = if rest.as_bytes().get(pos) == Some(&b':') {
        if rest.len() < pos + 3 {
            return None;
        }
        let sec = rest[pos + 1..pos + 3].parse().ok()?;
        pos += 3;
        sec
    } else {
        0
    };
    let millis: i64 = if rest.as_bytes().get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while pos < rest.len() && rest.as_bytes()[pos].is_ascii_digit() {
            pos += 1;
        }
        let frac = &rest[frac_start..pos];
        if frac.is_empty() {
            return None;
        }
        let mut padded = frac.chars().take(3).collect::<String>();
        while padded.len() < 3 {
            padded.push('0');
        }
        padded.parse().ok()?
    } else {
        0
    };
    let tz = &rest[pos..];
    let offset_ms: i64 = if tz.is_empty() || tz == "Z" || tz == "z" {
        0
    } else if (tz.starts_with('+') || tz.starts_with('-')) && tz.len() >= 5 {
        let sign = if tz.starts_with('+') { 1i64 } else { -1i64 };
        let body = &tz[1..];
        let (oh, om) = if body.len() == 5 && body.as_bytes()[2] == b':' {
            (body[0..2].parse::<i64>().ok()?, body[3..5].parse::<i64>().ok()?)
        } else if body.len() == 4 {
            (body[0..2].parse::<i64>().ok()?, body[2..4].parse::<i64>().ok()?)
        } else {
            return None;
        };
        sign * (oh * 3600 + om * 60) * 1000
    } else {
        return None;
    };

    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=59).contains(&second) {
        return None;
    }
    let base_ms = days * 86_400_000 + (hour * 3600 + minute * 60 + second) * 1000 + millis;
    Some(base_ms - offset_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_iso8601_timestamps() {
        let ms = parse_iso8601_ms("2026-12-04T12:34:56.789Z").unwrap();
        assert_eq!(epoch_ms_to_iso8601(ms).unwrap(), "2026-12-04T12:34:56.789Z");
        assert_eq!(parse_iso8601_ms("2027-01-01T00:00:00Z").unwrap(), 1_798_761_600_000);
        assert_eq!(epoch_ms_to_iso8601(0).unwrap(), "1970-01-01T00:00:00.000Z");
    }
}
