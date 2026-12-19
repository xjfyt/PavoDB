//! Durations have three independent axes. A civil day cannot implicitly
//! become 24 elapsed hours, particularly around daylight saving changes.
use super::*;

mod parse;

const NS: i128 = 1_000_000_000;
const DAY: i128 = 86_400 * NS;
// 365.2425 days per Gregorian year, divided by twelve months.
const AVG_MONTH_SECONDS: i128 = 2_629_746;

#[derive(Clone, Copy)]
pub(super) struct Duration {
    months: i64,
    days: i64,
    nanos: i128,
}

fn integer(value: i128) -> Result<i64> {
    value.try_into().map_err(|_| invalid())
}

impl Duration {
    pub(super) fn new(months: i128, days: i128, nanos: i128) -> Result<Self> {
        integer(nanos.div_euclid(NS))?;
        Ok(Self {
            months: integer(months)?,
            days: integer(days)?,
            nanos,
        })
    }

    pub(super) fn key(self) -> (i128, i64, i64, i128) {
        let nominal =
            (i128::from(self.months) * AVG_MONTH_SECONDS + i128::from(self.days) * 86_400) * NS
                + self.nanos;
        (nominal, self.months, self.days, self.nanos)
    }

    pub(super) fn construct(arg: &Value) -> Result<Self> {
        match arg {
            Value::String(s) => parse::iso(s),
            _ if tag(arg).is_some() => Self::decode(arg),
            Value::Object(_) => parse::fields(arg),
            _ => Err(invalid()),
        }
    }

    pub(super) fn decode(arg: &Value) -> Result<Self> {
        if tag(arg) != Some(TemporalKind::Duration) {
            return Err(invalid());
        }
        parse::iso(arg["iso"].as_str().ok_or_else(invalid)?)
    }

    pub(super) fn encode(self, budget: &Budget) -> Result<Value> {
        let iso = self.render();
        budget.charge(192 + iso.len())?;
        Ok(json!({(TEMPORAL_TAG):TemporalKind::Duration.name(),"iso":iso}))
    }

    fn render(self) -> String {
        let mut text = String::from("P");
        let mut emit = |n: i64, unit: char| {
            if n != 0 {
                text.push_str(&n.to_string());
                text.push(unit);
            }
        };
        emit(self.months / 12, 'Y');
        emit(self.months % 12, 'M');
        emit(self.days, 'D');
        if self.nanos != 0 {
            text.push('T');
            let hours = self.nanos / (3600 * NS);
            let minutes = (self.nanos / (60 * NS)) % 60;
            if hours != 0 {
                text.push_str(&format!("{hours}H"));
            }
            if minutes != 0 {
                text.push_str(&format!("{minutes}M"));
            }
            let remainder = (self.nanos % (60 * NS)).abs();
            if remainder != 0 {
                if self.nanos < 0 {
                    text.push('-');
                }
                text.push_str(&(remainder / NS).to_string());
                if remainder % NS != 0 {
                    text.push_str(format!(".{:09}", remainder % NS).trim_end_matches('0'));
                }
                text.push('S');
            }
        }
        if text == "P" {
            text.push_str("T0S");
        }
        text
    }

    pub(super) fn component(self, key: &str) -> Result<Value> {
        let sec = self.nanos.div_euclid(NS);
        let fraction = self.nanos.rem_euclid(NS);
        let value = match key.to_ascii_lowercase().as_str() {
            "years" => self.months / 12,
            "quarters" => self.months / 3,
            "months" => self.months,
            "quartersofyear" => self.months / 3 % 4,
            "monthsofquarter" => self.months % 3,
            "monthsofyear" => self.months % 12,
            "weeks" => self.days / 7,
            "days" => self.days,
            "daysofweek" => self.days % 7,
            "hours" => integer(sec / 3600)?,
            "minutes" => integer(sec / 60)?,
            "seconds" => integer(sec)?,
            "minutesofhour" => integer(sec / 60 % 60)?,
            "secondsofminute" => integer(sec % 60)?,
            "milliseconds" => integer(self.nanos.div_euclid(1_000_000))?,
            "microseconds" => integer(self.nanos.div_euclid(1_000))?,
            "nanoseconds" => integer(self.nanos)?,
            "millisecondsofsecond" => integer(fraction / 1_000_000)?,
            "microsecondsofsecond" => integer(fraction / 1000)?,
            "nanosecondsofsecond" => integer(fraction)?,
            _ => return Err(invalid()),
        };
        Ok(json!(value))
    }
}
