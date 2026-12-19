//! Deterministic ISO parsing and canonical nanosecond representation.
use super::*;

fn digits<T: std::str::FromStr>(s: &str, n: usize) -> Result<T> {
    if s.len() != n || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    s.parse().map_err(|_| invalid())
}

fn parse_date(s: &str) -> Result<Date> {
    let year = digits(s.get(..4).ok_or_else(invalid)?, 4)?;
    let rest = &s[4..];
    let extended = rest.starts_with('-');
    let rest = rest.strip_prefix('-').unwrap_or(rest);
    if let Some(week) = rest.strip_prefix('W') {
        let weekday = match (extended, week.len()) {
            (_, 2) => Weekday::Monday,
            (true, 4) if week.as_bytes()[2] == b'-' => {
                checked(Weekday::from_monday_one_offset(digits(&week[3..], 1)?))?
            }
            (false, 3) => checked(Weekday::from_monday_one_offset(digits(&week[2..], 1)?))?,
            _ => return Err(invalid()),
        };
        return Ok(checked(ISOWeekDate::new(year, digits(&week[..2], 2)?, weekday))?.date());
    }
    let (month, day) = match rest.len() {
        0 if !extended => (1, 1),
        2 => (digits(rest, 2)?, 1),
        3 => {
            let base = checked(Date::new(year, 1, 1))?;
            return checked(base.with().day_of_year(digits(rest, 3)?).build());
        }
        4 if !extended => (digits(&rest[..2], 2)?, digits(&rest[2..], 2)?),
        5 if extended && rest.as_bytes()[2] == b'-' => {
            (digits(&rest[..2], 2)?, digits(&rest[3..], 2)?)
        }
        _ => return Err(invalid()),
    };
    checked(Date::new(year, month, day))
}

fn hms(s: &str) -> Result<(i8, i8, i8)> {
    let hour = digits(s.get(..2).ok_or_else(invalid)?, 2)?;
    Ok(match s.len() {
        2 => (hour, 0, 0),
        4 => (hour, digits(&s[2..], 2)?, 0),
        5 if s.as_bytes()[2] == b':' => (hour, digits(&s[3..], 2)?, 0),
        6 => (hour, digits(&s[2..4], 2)?, digits(&s[4..], 2)?),
        8 if s.as_bytes()[2] == b':' && s.as_bytes()[5] == b':' => {
            (hour, digits(&s[3..5], 2)?, digits(&s[6..], 2)?)
        }
        _ => return Err(invalid()),
    })
}

fn parse_time(s: &str) -> Result<Time> {
    let (clock, nano) = match s.split_once('.') {
        None => (s, 0),
        Some((clock, frac)) if matches!(clock.len(), 6 | 8) && (1..=9).contains(&frac.len()) => (
            clock,
            digits::<i32>(frac, frac.len())? * 10i32.pow(9 - frac.len() as u32),
        ),
        _ => return Err(invalid()),
    };
    let (h, m, s) = hms(clock)?;
    checked(Time::new(h, m, s, nano))
}

pub(super) fn parse_offset(s: &str) -> Result<Offset> {
    if s == "Z" {
        return Ok(Offset::UTC);
    }
    let sign = match s.as_bytes().first() {
        Some(b'+') => 1,
        Some(b'-') => -1,
        _ => return Err(invalid()),
    };
    if !s.is_ascii() {
        return Err(invalid());
    }
    let (h, m, s) = hms(&s[1..])?;
    let seconds = i32::from(h) * 3600 + i32::from(m) * 60 + i32::from(s);
    if m > 59 || s > 59 || seconds > 18 * 3600 {
        return Err(invalid());
    }
    checked(Offset::from_seconds(sign * seconds))
}

pub(super) fn parse(kind: TemporalKind, text: &str) -> Result<Moment> {
    if !text.is_ascii() || text.is_empty() || text.len() > 160 {
        return Err(invalid());
    }
    let (value, zone) = if let Some((body, raw)) = text.split_once('[') {
        let name = raw.strip_suffix(']').ok_or_else(invalid)?;
        (body, Some(checked(ZONES.get(name))?))
    } else {
        (text, None)
    };
    let (day, clock) = match kind {
        TemporalKind::Duration => return Err(invalid()),
        TemporalKind::Date => (parse_date(value)?, "00:00"),
        TemporalKind::LocalTime | TemporalKind::Time => (date(1970, 1, 1), value),
        TemporalKind::LocalDateTime | TemporalKind::DateTime => match value.split_once('T') {
            Some((day, clock)) => (parse_date(day)?, clock),
            None => (parse_date(value)?, "00:00"),
        },
    };
    let (clock, offset) = match clock.find(['+', '-', 'Z']) {
        Some(i) => (&clock[..i], Some(parse_offset(&clock[i..])?)),
        None => (clock, None),
    };
    Moment::resolve(kind, day.to_datetime(parse_time(clock)?), offset, zone)
}

pub(super) fn offset_text(offset: Offset) -> String {
    let s = offset.seconds().unsigned_abs();
    if s == 0 {
        return "Z".to_owned();
    }
    let sign = if offset.seconds() < 0 { '-' } else { '+' };
    let mut out = format!("{sign}{:02}:{:02}", s / 3600, (s / 60) % 60);
    if !s.is_multiple_of(60) {
        out.push_str(&format!(":{:02}", s % 60));
    }
    out
}

impl Moment {
    pub(super) fn render(&self) -> String {
        let dt = self.local;
        let mut text = String::new();
        if self.has_date() {
            text.push_str(&dt.date().to_string());
        }
        if self.has_time() {
            if self.has_date() {
                text.push('T');
            }
            text.push_str(&format!("{:02}:{:02}", dt.hour(), dt.minute()));
            let nano = dt.subsec_nanosecond();
            if dt.second() != 0 || nano != 0 {
                text.push_str(&format!(":{:02}", dt.second()));
            }
            if nano != 0 {
                text.push_str(format!(".{nano:09}").trim_end_matches('0'));
            }
        }
        if self.zoned() {
            text.push_str(&offset_text(self.offset));
            if let Some(zone) = self.zone_name() {
                text.push_str(&format!("[{zone}]"));
            }
        }
        text
    }
}
