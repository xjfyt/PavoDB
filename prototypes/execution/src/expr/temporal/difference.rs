//! Zoned differences use the start zone for calendar units and instants for
//! elapsed seconds. Civil values need no conversion to a time zone.
//! For mixed inputs, missing dates and zones come from the other endpoint.
use super::*;

fn with_date(value: &Moment, other: &Moment) -> DateTime {
    if value.has_date() {
        value.local
    } else {
        other.local.date().to_datetime(value.local.time())
    }
}

fn align(value: &Moment, other: &Moment) -> Result<Moment> {
    if value.kind == TemporalKind::DateTime {
        return Ok(value.clone());
    }
    let donor = if value.zoned() { value } else { other };
    let offset = donor.zone.is_none().then_some(donor.offset);
    Moment::resolve(
        TemporalKind::DateTime,
        with_date(value, other),
        offset,
        donor.zone.clone(),
    )
}

fn whole_days_end(start: DateTime, end: DateTime) -> Result<Date> {
    let date = end.date();
    if date > start.date() && end.time() < start.time() {
        checked(date.yesterday())
    } else if date < start.date() && end.time() > start.time() {
        checked(date.tomorrow())
    } else {
        Ok(date)
    }
}

fn whole_months(start: Date, end: Date) -> i32 {
    let months = 12 * i32::from(end.year() - start.year()) + i32::from(end.month() - start.month());
    if months > 0 && end.day() < start.day() {
        months - 1
    } else if months < 0 && end.day() > start.day() {
        months + 1
    } else {
        months
    }
}

fn days_between(start: Date, end: Date) -> i128 {
    i128::from(start.duration_until(end).as_secs() / 86_400)
}

fn advance_date(start: &Moment, day: Date) -> Result<Timestamp> {
    let local = day.to_datetime(start.local.time());
    let candidate = checked(start.offset.to_timestamp(local))?;
    if let Some(zone) = &start.zone
        && zone.to_offset(candidate) != start.offset
    {
        // A calendar step can cross a gap. Move forward by the skipped time.
        // During a fold, preserve the prior offset whenever it is valid.
        return checked(zone.to_ambiguous_timestamp(local).compatible());
    }
    Ok(candidate)
}

fn difference(name: &str, a: Moment, b: Moment) -> Result<Duration> {
    let both_dates = a.has_date() && b.has_date();
    if !both_dates && matches!(name, "duration.inmonths" | "duration.indays") {
        return if a.has_date() || b.has_date() {
            Duration::new(0, 0, 0)
        } else {
            Err(invalid())
        };
    }
    let elapsed = name == "duration.inseconds" || !both_dates;
    if !a.zoned() && !b.zoned() {
        // The last civil day of year 9999 extends beyond Timestamp::MAX.
        let start = with_date(&a, &b);
        let end = with_date(&b, &a);
        if elapsed {
            return Duration::new(0, 0, start.duration_until(end).as_nanos());
        }
        return calendar(name, start, end, |day| {
            Ok(day.to_datetime(start.time()).duration_until(end).as_nanos())
        });
    }
    let start = align(&a, &b)?;
    let end = align(&b, &a)?.timestamp()?;
    if elapsed {
        return Duration::new(
            0,
            0,
            end.as_nanosecond() - start.timestamp()?.as_nanosecond(),
        );
    }
    let end_offset = start
        .zone
        .as_ref()
        .map_or(start.offset, |z| z.to_offset(end));
    calendar(name, start.local, end_offset.to_datetime(end), |day| {
        Ok(end.as_nanosecond() - advance_date(&start, day)?.as_nanosecond())
    })
}

fn calendar(
    name: &str,
    start: DateTime,
    end: DateTime,
    remainder: impl FnOnce(Date) -> Result<i128>,
) -> Result<Duration> {
    let day = whole_days_end(start, end)?;
    let first = start.date();
    if name == "duration.indays" {
        return Duration::new(0, days_between(first, day), 0);
    }
    let months = whole_months(first, day);
    if name == "duration.inmonths" {
        return Duration::new(i128::from(months), 0, 0);
    }
    let shift = checked(jiff::Span::new().try_months(months))?;
    let after_months = checked(first.checked_add(shift))?;
    let days = days_between(after_months, day);
    Duration::new(i128::from(months), days, remainder(day)?)
}

pub(in crate::expr) fn apply(name: &str, args: &[Value], budget: &Budget) -> Result<Value> {
    let [a, b] = args else { return Err(invalid()) };
    difference(name, Moment::decode(a)?, Moment::decode(b)?)?.encode(budget)
}
