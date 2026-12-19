//! Optional temporal values. Keep civil time, offset and the zone identifier
//! separate. Clock functions use the statement's samples and bundled zones.
mod difference;
mod duration;
mod fields;
mod iso;
mod truncate;

pub(super) use difference::apply as difference;
pub(super) use truncate::apply as truncate;

use duration::Duration;
use jiff::Timestamp;
use jiff::civil::{Date, DateTime, ISOWeekDate, Time, Weekday, date, time};
use jiff::tz::{Offset, TimeZone, TimeZoneDatabase};
use pavodb_contracts::{
    Budget, Error, Result, TEMPORAL_TAG, TemporalClock, TemporalKind, Value, json,
};
use std::cmp::Ordering;
use std::sync::LazyLock;

static ZONES: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

fn invalid() -> Error {
    Error::new("execute", "invalid or out-of-range temporal value")
}

fn checked<T>(result: std::result::Result<T, jiff::Error>) -> Result<T> {
    result.map_err(|_| invalid())
}

#[derive(Debug, Clone)]
struct Moment {
    kind: TemporalKind,
    local: DateTime,
    offset: Offset,
    zone: Option<TimeZone>,
}

impl Moment {
    fn timestamp(&self) -> Result<Timestamp> {
        checked(self.offset.to_timestamp(self.local))
    }

    fn has_date(&self) -> bool {
        !matches!(self.kind, TemporalKind::Time | TemporalKind::LocalTime)
    }

    fn has_time(&self) -> bool {
        self.kind != TemporalKind::Date
    }

    fn zoned(&self) -> bool {
        matches!(self.kind, TemporalKind::Time | TemporalKind::DateTime)
    }

    fn zone_name(&self) -> Option<&str> {
        self.zone.as_ref().and_then(TimeZone::iana_name)
    }

    fn resolve(
        kind: TemporalKind,
        local: DateTime,
        offset: Option<Offset>,
        zone: Option<TimeZone>,
    ) -> Result<Self> {
        let mut result = Self {
            kind,
            local,
            offset: offset.unwrap_or(Offset::UTC),
            zone,
        };
        if kind == TemporalKind::Duration
            || local.year() < 0
            || (!result.zoned() && (offset.is_some() || result.zone.is_some()))
        {
            return Err(invalid());
        }
        if let Some(zone) = &result.zone {
            if kind != TemporalKind::DateTime || zone.iana_name().is_none() {
                return Err(invalid());
            }
            if let Some(explicit) = offset {
                if zone.to_offset(result.timestamp()?) != explicit {
                    return Err(Error::new("execute", "offset conflicts with time zone"));
                }
            } else {
                let instant = zone
                    .to_ambiguous_timestamp(local)
                    .unambiguous()
                    .map_err(|_| {
                        Error::new("execute", "ambiguous or nonexistent local datetime")
                    })?;
                result.offset = zone.to_offset(instant);
            }
        }
        if result.zoned() {
            result.timestamp()?;
        }
        Ok(result)
    }

    fn select(&self, kind: TemporalKind) -> Result<Self> {
        use TemporalKind::*;
        let day = if matches!(kind, Time | LocalTime) {
            date(1970, 1, 1)
        } else if self.has_date() {
            self.local.date()
        } else {
            return Err(invalid());
        };
        let clock = if kind == Date {
            time(0, 0, 0, 0)
        } else if self.has_time() || matches!(kind, DateTime | LocalDateTime) {
            self.local.time()
        } else {
            return Err(invalid());
        };
        let offset = matches!(kind, Time | DateTime).then_some(self.offset);
        let zone = if kind == DateTime {
            self.zone.clone()
        } else {
            None
        };
        Self::resolve(kind, day.to_datetime(clock), offset, zone)
    }

    fn encode(&self, budget: &Budget) -> Result<Value> {
        let iso = self.render();
        budget.charge(192 + iso.len())?;
        Ok(json!({(TEMPORAL_TAG):self.kind.name(),"iso":iso}))
    }

    fn decode(value: &Value) -> Result<Self> {
        let kind = tag(value).ok_or_else(invalid)?;
        let iso = value["iso"].as_str().ok_or_else(invalid)?;
        iso::parse(kind, iso)
    }

    fn compare(&self, other: &Self) -> Result<Ordering> {
        if self.kind != other.kind {
            return Ok(self.kind.cmp(&other.kind));
        }
        if !self.zoned() {
            return Ok(self.local.cmp(&other.local));
        }
        Ok(self
            .timestamp()?
            .cmp(&other.timestamp()?)
            .then_with(|| self.offset.seconds().cmp(&other.offset.seconds()))
            .then_with(|| self.zone_name().cmp(&other.zone_name())))
    }
}

pub(super) fn tag(value: &Value) -> Option<TemporalKind> {
    value
        .get(TEMPORAL_TAG)?
        .as_str()
        .and_then(TemporalKind::from_name)
}

pub(super) fn compare(a: &Value, b: &Value) -> Result<Ordering> {
    if tag(a) != tag(b) {
        return Ok(tag(a).cmp(&tag(b)));
    }
    if tag(a) == Some(TemporalKind::Duration) {
        return Ok(Duration::decode(a)?.key().cmp(&Duration::decode(b)?.key()));
    }
    Moment::decode(a)?.compare(&Moment::decode(b)?)
}

pub(super) fn component(value: &Value, key: &str) -> Result<Value> {
    if tag(value) == Some(TemporalKind::Duration) {
        return Duration::decode(value)?.component(key);
    }
    let v = Moment::decode(value)?;
    let dt = v.local;
    let ns = dt.subsec_nanosecond();
    let quarter_start = (dt.month() - 1) / 3 * 3 + 1;
    Ok(match key.to_ascii_lowercase().as_str() {
        "year" if v.has_date() => json!(dt.year()),
        "month" if v.has_date() => json!(dt.month()),
        "day" if v.has_date() => json!(dt.day()),
        "ordinalday" if v.has_date() => json!(dt.day_of_year()),
        "quarter" if v.has_date() => json!((dt.month() - 1) / 3 + 1),
        "dayofquarter" if v.has_date() => {
            let first = checked(Date::new(dt.year(), quarter_start, 1))?;
            json!(dt.day_of_year() - first.day_of_year() + 1)
        }
        "weekday" | "dayofweek" if v.has_date() => json!(dt.weekday().to_monday_one_offset()),
        "week" if v.has_date() => json!(dt.iso_week_date().week()),
        "weekyear" if v.has_date() => json!(dt.iso_week_date().year()),
        "hour" if v.has_time() => json!(dt.hour()),
        "minute" if v.has_time() => json!(dt.minute()),
        "second" if v.has_time() => json!(dt.second()),
        "millisecond" if v.has_time() => json!(ns / 1_000_000),
        "microsecond" if v.has_time() => json!(ns / 1_000),
        "nanosecond" if v.has_time() => json!(ns),
        "offsetseconds" if v.zoned() => json!(v.offset.seconds()),
        "offsetminutes" if v.zoned() => json!(v.offset.seconds() / 60),
        "offset" if v.zoned() => json!(iso::offset_text(v.offset)),
        "timezone" if v.zoned() => json!(
            v.zone_name()
                .map(str::to_owned)
                .unwrap_or_else(|| iso::offset_text(v.offset))
        ),
        // Negative fractional timestamps use the preceding whole second/millisecond.
        "epochseconds" if v.kind == TemporalKind::DateTime => {
            json!(v.timestamp()?.as_nanosecond().div_euclid(1_000_000_000))
        }
        "epochmillis" if v.kind == TemporalKind::DateTime => {
            json!(v.timestamp()?.as_nanosecond().div_euclid(1_000_000))
        }
        _ => {
            return Err(Error::new(
                "execute",
                "unknown or unavailable temporal component",
            ));
        }
    })
}

pub(super) fn construct(kind: TemporalKind, arg: &Value, budget: &Budget) -> Result<Value> {
    if kind == TemporalKind::Duration {
        return Duration::construct(arg)?.encode(budget);
    }
    let value = match arg {
        Value::String(s) => iso::parse(kind, s)?,
        _ if tag(arg).is_some() => Moment::decode(arg)?.select(kind)?,
        Value::Object(map)
            if map.len() == 1
                && let Some((name, zone)) = map.iter().next()
                && name.eq_ignore_ascii_case("timezone") =>
        {
            return clock(kind, TemporalClock::Statement, Some(zone), budget);
        }
        Value::Object(_) => fields::construct(kind, arg)?,
        _ => return Err(invalid()),
    };
    value.encode(budget)
}

pub(super) fn clock(
    kind: TemporalKind,
    source: TemporalClock,
    zone: Option<&Value>,
    budget: &Budget,
) -> Result<Value> {
    use fields::Zone;
    let instant = checked(Timestamp::try_from(budget.time(source)))?;
    let (offset, zone) = match zone {
        None => (Offset::UTC, None),
        Some(zone) => match Zone::parse(zone.as_str().ok_or_else(invalid)?)? {
            Zone::Fixed(offset) => (offset, None),
            Zone::Region(zone) => (zone.to_offset(instant), Some(zone)),
        },
    };
    Moment::resolve(
        TemporalKind::DateTime,
        offset.to_datetime(instant),
        Some(offset),
        zone,
    )?
    .select(kind)?
    .encode(budget)
}

pub(super) fn timestamp(budget: &Budget) -> Result<Value> {
    let instant = checked(Timestamp::try_from(budget.time(TemporalClock::Statement)))?;
    Ok(json!(instant.as_nanosecond().div_euclid(1_000_000)))
}

#[test]
fn a_fixed_transaction_sample_disambiguates_both_sides_of_a_fold() -> Result<()> {
    // Multiples of 100 ns remain representable even with Windows SystemTime.
    for (seconds, offset) in [(1_730_611_800, "-04:00"), (1_730_615_400, "-05:00")] {
        let instant = std::time::UNIX_EPOCH + std::time::Duration::new(seconds, 123_456_700);
        let budget = Budget::default().for_statement(Some(instant));
        let value = clock(
            TemporalKind::DateTime,
            TemporalClock::Transaction,
            Some(&json!("America/New_York")),
            &budget,
        )?;
        assert_eq!(
            value["iso"],
            format!("2024-11-03T01:30:00.1234567{offset}[America/New_York]")
        );
        assert_eq!(
            Moment::decode(&value)?.timestamp()?.as_second(),
            seconds as i64
        );
    }
    Ok(())
}

pub(super) fn epoch(args: &[Value], budget: &Budget) -> Result<Value> {
    let number = |v: &Value| v.as_i64().ok_or_else(invalid);
    let instant = match args {
        [ms] => checked(Timestamp::from_millisecond(number(ms)?))?,
        [seconds, nanos] => {
            let ns = number(nanos)?;
            if !(0..1_000_000_000).contains(&ns) {
                return Err(invalid());
            }
            checked(Timestamp::new(number(seconds)?, ns as i32))?
        }
        _ => return Err(invalid()),
    };
    Moment::resolve(
        TemporalKind::DateTime,
        Offset::UTC.to_datetime(instant),
        Some(Offset::UTC),
        None,
    )?
    .encode(budget)
}
