//! Parse decimal components into fixed-point billionths before normalization.
//! Reject sub-nanosecond residue rather than silently rounding the input.
use super::*;

fn decimal(raw: &str, exponent: bool) -> Result<i128> {
    let (raw, power) = match raw.split_once(['e', 'E']) {
        Some((s, p)) if exponent => (s, p.parse::<i16>().map_err(|_| invalid())?),
        Some(_) => return Err(invalid()),
        None => (raw, 0),
    };
    let negative = raw.starts_with('-');
    let body = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let (whole, frac) = match body.split_once('.') {
        Some((_, "")) => return Err(invalid()),
        Some(parts) => parts,
        None => (body, ""),
    };
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let places = 9 + i32::from(power) - frac.len() as i32;
    if !(0..=38).contains(&places) {
        return Err(invalid());
    }
    let value = format!("{whole}{frac}")
        .parse::<i128>()
        .map_err(|_| invalid())?
        .checked_mul(10i128.pow(places as u32))
        .ok_or_else(invalid)?;
    let signed = if negative { -value } else { value };
    integer(signed / NS)?;
    Ok(signed)
}

#[derive(Default)]
struct Components([Option<i128>; 10]);

impl Components {
    fn set(&mut self, index: usize, amount: i128) -> Result<()> {
        if self.0[index].replace(amount).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn finish(self) -> Result<Duration> {
        if self.0.iter().all(Option::is_none) {
            return Err(invalid());
        }
        let [
            years,
            months,
            weeks,
            days,
            hours,
            minutes,
            seconds,
            ms,
            us,
            ns,
        ] = self.0.map(Option::unwrap_or_default);
        if ms % 1000 != 0 || us % 1_000_000 != 0 || ns % NS != 0 {
            return Err(invalid());
        }
        // Each component has at most a signed 64-bit integer part, so even
        // the largest intermediate (weeks in nanoseconds) fits in i128.
        let months = years * 12 + months;
        let days = (weeks * 7 + days) * 86_400 + months % NS * AVG_MONTH_SECONDS;
        let clock = hours * 3600 + minutes * 60 + seconds + ms / 1000 + us / 1_000_000 + ns / NS;
        Duration::new(months / NS, days / DAY, days % DAY + clock)
    }
}

pub(super) fn fields(arg: &Value) -> Result<Duration> {
    const NAMES: [&str; 10] = [
        "years",
        "months",
        "weeks",
        "days",
        "hours",
        "minutes",
        "seconds",
        "milliseconds",
        "microseconds",
        "nanoseconds",
    ];
    let mut parts = Components::default();
    for (key, v) in arg.as_object().ok_or_else(invalid)? {
        let index = NAMES
            .iter()
            .position(|name| key.eq_ignore_ascii_case(name))
            .ok_or_else(invalid)?;
        let value = v.as_number().ok_or_else(invalid)?;
        parts.set(index, decimal(&value.to_string(), true)?)?;
    }
    parts.finish()
}

// The extended ISO form PYYYY-MM-DDThh:mm:ss.sss describes quantities,
// not a date on the calendar. It does not use leap-day rules.
fn extended(s: &str) -> Result<String> {
    let (ymd, hms) = s.split_once('T').ok_or_else(invalid)?;
    let mut datetime = ymd.split('-').chain(hms.split(':'));
    let mut result = String::new();
    for (i, suffix) in ["Y", "M", "DT", "H", "M", "S"].iter().enumerate() {
        let part = datetime.next().ok_or_else(invalid)?;
        let whole = part.split('.').next().ok_or_else(invalid)?;
        if whole.len() != if i == 0 { 4 } else { 2 }
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || (i != 5 && whole != part)
        {
            return Err(invalid());
        }
        decimal(part, false)?;
        result.push_str(part);
        result.push_str(suffix);
    }
    if datetime.next().is_some() || ymd.len() != 10 {
        return Err(invalid());
    }
    Ok(result)
}

pub(super) fn iso(input: &str) -> Result<Duration> {
    if !input.is_ascii() || input.len() > 160 {
        return Err(invalid());
    }
    let sign = if input.starts_with('-') { -1 } else { 1 };
    let body = input
        .strip_prefix(['-', '+'])
        .unwrap_or(input)
        .strip_prefix('P')
        .ok_or_else(invalid)?;
    // Component signs in e.g. PT-1H-1M-1S can occupy the very same positions
    // as the two separators in P0001-02-03T04:05:06. Require a four-digit year.
    let alternate = body
        .split_once('-')
        .filter(|(year, _)| year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()))
        .map(|_| extended(body))
        .transpose()?;
    let mut rest = alternate.as_deref().unwrap_or(body);
    let mut parts = Components::default();
    let mut clock = false;
    let mut next = 0;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('T') {
            if clock || after.is_empty() {
                return Err(invalid());
            }
            clock = true;
            rest = after;
        }
        let index = rest
            .find(|c: char| c.is_ascii_alphabetic())
            .ok_or_else(invalid)?;
        let position = match (clock, rest.as_bytes()[index]) {
            (false, b'Y') => 0,
            (false, b'M') => 1,
            (false, b'W') => 2,
            (false, b'D') => 3,
            (true, b'H') => 4,
            (true, b'M') => 5,
            (true, b'S') => 6,
            _ => return Err(invalid()),
        };
        let raw = &rest[..index];
        rest = &rest[index + 1..];
        if position < next || (raw.contains('.') && !rest.is_empty()) {
            return Err(invalid());
        }
        parts.set(position, sign * decimal(raw, false)?)?;
        next = position + 1;
    }
    parts.finish()
}
