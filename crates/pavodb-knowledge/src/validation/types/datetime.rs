//! Four-digit CE dates and the XSD dateTime partial order. No local clock.
use std::cmp::Ordering;

const LIMIT: i64 = 14 * 3600;

fn digits(text: &str) -> Option<i64> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Days since 0001-01-01 in the proleptic Gregorian calendar.
pub(super) fn day(text: &str) -> Option<i64> {
    if text.len() != 10
        || !text.is_ascii()
        || text.as_bytes()[4] != b'-'
        || text.as_bytes()[7] != b'-'
    {
        return None;
    }
    let y = digits(&text[..4])?;
    let m = digits(&text[5..7])? as usize;
    let d = digits(&text[8..])?;
    if y == 0 || !(1..=12).contains(&m) {
        return None;
    }
    let leap = i64::from(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0));
    let ends = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365];
    let through = |month: usize| ends[month] + if month >= 2 { leap } else { 0 };
    let before = through(m - 1);
    if d == 0 || d > through(m) - before {
        return None;
    }
    let years = y - 1;
    Some(365 * years + years / 4 - years / 100 + years / 400 + before + d - 1)
}

fn offset(zone: &str) -> Option<i64> {
    if matches!(zone, "" | "Z") {
        return Some(0);
    }
    if zone.len() != 6 || zone.as_bytes()[3] != b':' {
        return None;
    }
    let sign = match zone.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let minutes = digits(&zone[4..])?;
    let seconds = digits(&zone[1..3])? * 3600 + minutes * 60;
    (minutes < 60 && seconds <= LIMIT).then_some(seconds * sign)
}

pub(super) struct DateTime<'a> {
    seconds: i64,
    fraction: &'a str,
    zoned: bool,
}

impl<'a> DateTime<'a> {
    pub(super) fn parse(text: &'a str) -> Option<Self> {
        if text.len() < 19 || !text.is_ascii() {
            return None;
        }
        let bytes = text.as_bytes();
        if bytes[10] != b'T' || bytes[13] != b':' || bytes[16] != b':' {
            return None;
        }
        let days = day(&text[..10])?;
        let h = digits(&text[11..13])?;
        let m = digits(&text[14..16])?;
        let s = digits(&text[17..19])?;
        let tail = &text[19..];
        let (decimal, zone) = tail.split_at(tail.find(['Z', '+', '-']).unwrap_or(tail.len()));
        let fraction = if decimal.is_empty() {
            ""
        } else {
            let raw = decimal.strip_prefix('.')?;
            if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // Trim only trailing zeros. Lexicographic order now agrees
            // with decimal order even beyond nanosecond precision.
            raw.trim_end_matches('0')
        };
        if h > 24 || m > 59 || s > 59 || (h == 24 && (m != 0 || s != 0 || !fraction.is_empty())) {
            return None;
        }
        Some(Self {
            seconds: days * 86400 + h * 3600 + m * 60 + s - offset(zone)?,
            fraction,
            zoned: !zone.is_empty(),
        })
    }

    pub(super) fn compare(&self, rhs: Self) -> Option<Ordering> {
        let left = (self.seconds, self.fraction);
        if self.zoned != rhs.zoned {
            // The unspecified offset can be anywhere in [-14:00,+14:00].
            // Equality at either endpoint also gives no definite ordering.
            let possible =
                (rhs.seconds - LIMIT, rhs.fraction)..=(rhs.seconds + LIMIT, rhs.fraction);
            if possible.contains(&left) {
                return None;
            }
        }
        Some(left.cmp(&(rhs.seconds, rhs.fraction)))
    }
}
