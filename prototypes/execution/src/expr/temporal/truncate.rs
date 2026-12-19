//! Calendar and clock truncation. Overrides use local (wall) time.
use super::*;

fn truncate_day(d: Date, unit: &str) -> Result<Date> {
    match unit {
        "millennium" => checked(Date::new(d.year() / 1000 * 1000, 1, 1)),
        "century" => checked(Date::new(d.year() / 100 * 100, 1, 1)),
        "decade" => checked(Date::new(d.year() / 10 * 10, 1, 1)),
        "year" => checked(Date::new(d.year(), 1, 1)),
        "quarter" => checked(Date::new(d.year(), (d.month() - 1) / 3 * 3 + 1, 1)),
        "month" => checked(Date::new(d.year(), d.month(), 1)),
        "weekyear" | "week" => {
            let iso = d.iso_week_date();
            let week = if unit == "weekyear" { 1 } else { iso.week() };
            Ok(checked(ISOWeekDate::new(iso.year(), week, Weekday::Monday))?.date())
        }
        _ => Err(invalid()),
    }
}

fn truncate_clock(t: Time, unit: &str) -> Result<(Time, i32)> {
    let minutes = if unit == "hour" { 0 } else { t.minute() };
    let seconds = if matches!(unit, "hour" | "minute") {
        0
    } else {
        t.second()
    };
    let precision = match unit {
        "hour" | "minute" | "second" => 1_000_000_000,
        "millisecond" => 1_000_000,
        "microsecond" => 1000,
        _ => return Err(invalid()),
    };
    let nanos = t.subsec_nanosecond() / precision * precision;
    Ok((
        checked(Time::new(t.hour(), minutes, seconds, nanos))?,
        precision,
    ))
}

pub(in crate::expr) fn apply(kind: TemporalKind, args: &[Value], budget: &Budget) -> Result<Value> {
    let [unit, value, overrides @ ..] = args else {
        return Err(invalid());
    };
    let unit = unit
        .as_str()
        .filter(|s| s.len() <= 16)
        .ok_or_else(invalid)?
        .to_ascii_lowercase();
    let mut selected = Moment::decode(value)?.select(kind)?;
    let mut d = selected.local.date();
    let mut t = time(0, 0, 0, 0);
    let mut precision = 1_000_000_000;
    match unit.as_str() {
        "day" => {}
        "hour" | "minute" | "second" | "millisecond" | "microsecond" if selected.has_time() => {
            (t, precision) = truncate_clock(selected.local.time(), &unit)?;
        }
        _ if selected.has_date() => d = truncate_day(d, &unit)?,
        _ => return Err(invalid()),
    }
    selected.local = d.to_datetime(t);
    fields::override_truncated(selected, precision, overrides.first())?.encode(budget)
}
