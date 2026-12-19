//! Calendar, clock and zone selection for map-based constructors.
use super::*;
use std::collections::BTreeMap;

struct Fields<'a>(BTreeMap<String, &'a Value>);

// Keep a numeric +00:00 distinct from an explicit IANA identifier UTC.
pub(super) enum Zone {
    Fixed(Offset),
    Region(TimeZone),
}

impl<'a> Fields<'a> {
    fn new(kind: TemporalKind, value: &'a Value) -> Result<Self> {
        let has_date = !matches!(kind, TemporalKind::Time | TemporalKind::LocalTime);
        let has_time = kind != TemporalKind::Date;
        let mut fields = BTreeMap::new();
        for (key, v) in value.as_object().ok_or_else(invalid)? {
            if key.len() > 16 {
                return Err(invalid());
            }
            let key = key.to_ascii_lowercase();
            let allowed = match key.as_str() {
                "date" | "year" | "month" | "day" | "week" | "dayofweek" | "ordinalday"
                | "quarter" | "dayofquarter" => has_date,
                "time" | "hour" | "minute" | "second" | "millisecond" | "microsecond"
                | "nanosecond" => has_time,
                "datetime" => has_date && has_time,
                "timezone" => matches!(kind, TemporalKind::Time | TemporalKind::DateTime),
                _ => false,
            };
            if !allowed || fields.insert(key, v).is_some() {
                return Err(invalid());
            }
        }
        Ok(Self(fields))
    }

    fn has(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    fn number<T: TryFrom<i64>>(&self, key: &str, default: T) -> Result<T> {
        match self.0.get(key) {
            None => Ok(default),
            Some(v) => v
                .as_i64()
                .and_then(|i| T::try_from(i).ok())
                .ok_or_else(invalid),
        }
    }

    fn source(&self, key: &str) -> Result<Option<Moment>> {
        self.0.get(key).map(|v| Moment::decode(v)).transpose()
    }

    fn calendar(&self, base: Option<Date>) -> Result<Date> {
        let month = self.has("month") || self.has("day");
        let week = self.has("week") || self.has("dayofweek");
        let ordinal = self.has("ordinalday");
        let quarter = self.has("quarter") || self.has("dayofquarter");
        if [month, week, ordinal, quarter]
            .into_iter()
            .filter(|x| *x)
            .count()
            > 1
        {
            return Err(invalid());
        }
        if base.is_none()
            && (!self.has("year")
                || (month && !self.has("month"))
                || (week && !self.has("week"))
                || (quarter && !self.has("quarter")))
        {
            return Err(invalid());
        }
        let day = base.unwrap_or_else(|| date(1, 1, 1));
        if week {
            let iso = day.iso_week_date();
            let weekday = checked(Weekday::from_monday_one_offset(
                self.number("dayofweek", day.weekday().to_monday_one_offset())?,
            ))?;
            return Ok(checked(ISOWeekDate::new(
                self.number("year", iso.year())?,
                self.number("week", iso.week())?,
                weekday,
            ))?
            .date());
        }
        let year = self.number("year", day.year())?;
        if ordinal {
            let first = checked(Date::new(year, 1, 1))?;
            return checked(
                first
                    .with()
                    .day_of_year(self.number("ordinalday", 1)?)
                    .build(),
            );
        }
        if quarter {
            let q = self.number("quarter", (day.month() - 1) / 3 + 1)?;
            if !(1..=4).contains(&q) {
                return Err(invalid());
            }
            let start = (q - 1) * 3 + 1;
            if self.has("dayofquarter") {
                let index: i16 = self.number("dayofquarter", 1)?;
                if !(1..=92).contains(&index) {
                    return Err(invalid());
                }
                let first = checked(Date::new(year, start, 1))?;
                let result = checked(
                    first
                        .with()
                        .day_of_year(first.day_of_year() + index - 1)
                        .build(),
                )?;
                if result.month() > start + 2 {
                    return Err(invalid());
                }
                return Ok(result);
            }
            return checked(Date::new(year, start + (day.month() - 1) % 3, day.day()));
        }
        checked(Date::new(
            year,
            self.number("month", day.month())?,
            self.number("day", day.day())?,
        ))
    }

    fn fraction(&self, base: i32, precision: i32) -> Result<i32> {
        let mut available = precision;
        let mut value = 0;
        for (key, unit) in [
            ("millisecond", 1_000_000),
            ("microsecond", 1_000),
            ("nanosecond", 1),
        ] {
            if self.has(key) {
                let part: i32 = self.number(key, 0)?;
                if !(0..available / unit).contains(&part) {
                    return Err(invalid());
                }
                value += part * unit;
                available = unit;
            }
        }
        Ok(if available == precision {
            base
        } else {
            base / precision * precision + value
        })
    }

    fn clock(&self, base: Option<Time>, require_hour: bool, precision: i32) -> Result<Time> {
        let subsecond =
            self.has("millisecond") || self.has("microsecond") || self.has("nanosecond");
        if base.is_none()
            && (((require_hour || self.has("minute")) && !self.has("hour"))
                || (self.has("second") && !self.has("minute"))
                || (subsecond && !self.has("second")))
        {
            return Err(invalid());
        }
        let clock = base.unwrap_or_else(|| time(0, 0, 0, 0));
        checked(Time::new(
            self.number("hour", clock.hour())?,
            self.number("minute", clock.minute())?,
            self.number("second", clock.second())?,
            self.fraction(clock.subsec_nanosecond(), precision)?,
        ))
    }

    fn timezone(&self, kind: TemporalKind) -> Result<Option<Zone>> {
        let Some(zone) = self.0.get("timezone") else {
            return Ok(None);
        };
        let zone = Zone::parse(zone.as_str().ok_or_else(invalid)?)?;
        // A region's offset requires a date.
        if matches!(zone, Zone::Region(_)) && kind != TemporalKind::DateTime {
            return Err(invalid());
        }
        Ok(Some(zone))
    }
}

impl Zone {
    pub(super) fn parse(raw: &str) -> Result<Self> {
        if raw.is_empty() || !raw.is_ascii() || raw.len() > 128 {
            return Err(invalid());
        }
        if raw.starts_with(['+', '-']) || raw == "Z" {
            Ok(Zone::Fixed(iso::parse_offset(raw)?))
        } else {
            Ok(Zone::Region(checked(ZONES.get(raw))?))
        }
    }
}

pub(super) fn construct(kind: TemporalKind, input: &Value) -> Result<Moment> {
    let f = Fields::new(kind, input)?;
    let mut whole = f.source("datetime")?;
    let day = f.source("date")?;
    let clock = f.source("time")?;
    if whole
        .as_ref()
        .is_some_and(|v| !v.has_date() || !v.has_time() || day.is_some() || clock.is_some())
        || day.as_ref().is_some_and(|v| !v.has_date())
        || clock.as_ref().is_some_and(|v| !v.has_time())
    {
        return Err(invalid());
    }
    let target = f.timezone(kind)?;
    // A full datetime represents an instant. Convert it before component
    // overrides, including a possible change of the local calendar date.
    if let (Some(v), Some(zone)) = (&mut whole, &target) {
        v.shift(zone)?;
    }
    let just_time = matches!(kind, TemporalKind::LocalTime | TemporalKind::Time);
    let calendar = if just_time {
        date(1970, 1, 1)
    } else {
        f.calendar(whole.as_ref().or(day.as_ref()).map(|v| v.local.date()))?
    };
    let mut source = whole.or(clock);
    if !f.has("datetime")
        && let (Some(v), Some(zone)) = (&mut source, &target)
    {
        // The selected time has no calendar of its own. Anchor it on the date
        // chosen above when looking up the target's offset.
        if !just_time && calendar != v.local.date() {
            v.local = calendar.to_datetime(v.local.time());
            if v.zone.is_some() {
                *v = Moment::resolve(v.kind, v.local, None, v.zone.clone())?;
            }
        }
        v.shift(zone)?;
    }
    let local = calendar.to_datetime(f.clock(
        source.as_ref().map(|v| v.local.time()),
        just_time,
        1_000_000_000,
    )?);
    if !matches!(kind, TemporalKind::Time | TemporalKind::DateTime) {
        return Moment::resolve(kind, local, None, None);
    }
    let inherited = source.as_ref().filter(|v| v.zoned());
    let zone = target.or_else(|| inherited.and_then(|v| v.zone.clone()).map(Zone::Region));
    let (offset, region) = match zone {
        Some(Zone::Region(z)) if !just_time => {
            let known = inherited.filter(|v| v.local == local).map(|v| v.offset);
            (known, Some(z))
        }
        Some(Zone::Fixed(offset)) => (Some(offset), None),
        None | Some(Zone::Region(_)) => (inherited.map(|v| v.offset), None),
    };
    Moment::resolve(kind, local, offset, region)
}

pub(super) fn override_truncated(
    base: Moment,
    precision: i32,
    input: Option<&Value>,
) -> Result<Moment> {
    let mut local = base.local;
    let mut target = None;
    if let Some(input) = input {
        let fields = Fields::new(base.kind, input)?;
        if fields.has("datetime") || fields.has("time") || fields.has("date") {
            return Err(invalid());
        }
        let day = fields.calendar(Some(local.date()))?;
        let clock = fields.clock(Some(local.time()), false, precision)?;
        local = day.to_datetime(clock);
        target = fields.timezone(base.kind)?;
    }
    // Truncation replaces the zone on the local components. It never shifts
    // to another clock or inherits a summer offset on a winter date.
    let (offset, zone) = match target {
        Some(Zone::Fixed(offset)) => (Some(offset), None),
        Some(Zone::Region(zone)) => (None, Some(zone)),
        None if !base.zoned() => (None, None),
        None => match base.zone {
            None => (Some(base.offset), None),
            Some(zone) => {
                let instant = checked(base.offset.to_timestamp(local))?;
                let valid = (zone.to_offset(instant) == base.offset).then_some(base.offset);
                (valid, Some(zone))
            }
        },
    };
    Moment::resolve(base.kind, local, offset, zone)
}

impl Moment {
    fn shift(&mut self, zone: &Zone) -> Result<()> {
        if self.zoned() {
            let instant = self.timestamp()?;
            self.offset = match zone {
                Zone::Region(z) => z.to_offset(instant),
                Zone::Fixed(offset) => *offset,
            };
            self.local = self.offset.to_datetime(instant);
        }
        Ok(())
    }
}
