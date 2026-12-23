//! The parts of ECMAScript `Date` that Dispatch's contracts depend on.
//! Instants are milliseconds since the Unix epoch, as in JavaScript.

const DAY: i64 = 86_400_000;

/// Days since 1970-01-01 in the proleptic Gregorian calendar.
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// Year, month (1-12), day, hour, minute, second, millisecond, weekday (0 = Sunday), in UTC.
pub fn fields(ms: i64) -> [i64; 8] {
    let days = ms.div_euclid(DAY);
    let rest = ms.rem_euclid(DAY);
    let (year, month, day) = civil_from_days(days);
    [year, month, day, rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000, (days + 4).rem_euclid(7)]
}

/// `Date.prototype.toISOString`.
pub fn to_iso(ms: i64) -> String {
    let [y, mo, d, h, mi, s, milli, _] = fields(ms);
    let year = match y {
        0..=9999 => format!("{y:04}"),
        _ if y < 0 => format!("-{:06}", -y),
        _ => format!("+{y:06}"),
    };
    format!("{year}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{milli:03}Z")
}

pub fn now() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_millis() as i64,
        Err(before) => -(before.duration().as_millis() as i64),
    }
}

pub fn from_parts(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64, milli: i64) -> i64 {
    days_from_civil(year, month, day) * DAY + hour * 3_600_000 + minute * 60_000 + second * 1000 + milli
}

/// Parses the RFC 3339 forms that the contracts' date patterns admit, plus a bare date (UTC midnight).
pub fn parse_iso(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let number = |from: usize, to: usize| -> Option<i64> {
        let part = bytes.get(from..to)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    let date = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if bytes.len() == 10 {
        return Some(from_parts(date.0, date.1, date.2, 0, 0, 0, 0));
    }
    if bytes[10] != b'T' || *bytes.get(13)? != b':' || *bytes.get(16)? != b':' {
        return None;
    }
    let time = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    let mut at = 19;
    let mut milli = 0;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        // Digits past the third are dropped, never rounded.
        for i in 0..3 {
            milli = milli * 10 + if start + i < at { i64::from(bytes[start + i] - b'0') } else { 0 };
        }
    }
    let offset = match bytes.get(at)? {
        b'Z' if at + 1 == bytes.len() => 0,
        sign @ (b'+' | b'-') if at + 6 == bytes.len() && bytes[at + 3] == b':' => {
            let minutes = number(at + 1, at + 3)? * 60 + number(at + 4, at + 6)?;
            if *sign == b'+' {
                minutes
            } else {
                -minutes
            }
        }
        _ => return None,
    };
    Some(from_parts(date.0, date.1, date.2, time.0, time.1, time.2, milli) - offset * 60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_javascript_date_strings() {
        assert_eq!(to_iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(to_iso(parse_iso("2024-02-29").unwrap()), "2024-02-29T00:00:00.000Z");
        assert_eq!(to_iso(parse_iso("2026-10-04T12:30:00-07:00").unwrap()), "2026-10-04T19:30:00.000Z");
        assert_eq!(to_iso(parse_iso("2026-10-04T12:30:00.98765Z").unwrap()), "2026-10-04T12:30:00.987Z");
        assert_eq!(to_iso(parse_iso("0000-01-01T00:00:00+01:00").unwrap()), "-000001-12-31T23:00:00.000Z");
        assert_eq!(fields(parse_iso("2026-10-01").unwrap())[7], 4);
    }
}
