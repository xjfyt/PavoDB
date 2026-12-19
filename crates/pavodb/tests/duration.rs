#![cfg(feature = "temporal")]
use pavodb::{Database, Params, Result, Value, json};

fn run(q: &str) -> Result<Value> {
    let rows = Database::memory().session().execute(q, Params::new())?.rows;
    Ok(json!(rows))
}

#[test]
fn iso_map_and_text_roundtrip_preserve_three_axes() -> Result<()> {
    assert_eq!(
        run("RETURN duration('P2Y3M4DT5H6M7.000000008S'),
                duration({years:2,months:3,days:4,hours:5,minutes:6,seconds:7,nanoseconds:8}),
                duration('P0002-03-04T05:06:07.000000008'), duration(null)")?,
        json!([[
          {"_pavoTemporal":"duration","iso":"P2Y3M4DT5H6M7.000000008S"},
          {"_pavoTemporal":"duration","iso":"P2Y3M4DT5H6M7.000000008S"},
          {"_pavoTemporal":"duration","iso":"P2Y3M4DT5H6M7.000000008S"},null
        ]])
    );
    assert_eq!(
        run("WITH duration('P-1Y3M-2DT-1H2M-0.001S') AS d
            RETURN toString(d),duration(toString(d))=d,
                duration('P1D') = duration('PT24H'),
                duration('P1D') < duration('P2D'),
                duration('P1D') <= duration('P1D'),
                duration('PT0S')=date('2001')")?,
        json!([["P-9M-2DT-58M-0.001S", true, false, null, true, false]])
    );
    assert_eq!(
        run(
            "UNWIND [duration('P2D'),duration('PT15H'),duration('P1D')] AS d
             RETURN toString(d) AS k ORDER BY d"
        )?,
        json!([["PT15H"], ["P1D"], ["P2D"]])
    );
    Ok(())
}

#[test]
fn decimal_fields_and_negative_fractions_do_not_use_binary_float_arithmetic() -> Result<()> {
    assert_eq!(
        run(
            "RETURN toString(duration({months:1.1})), toString(duration({weeks:-1.5})),
               toString(duration({years:1.5})), toString(duration({milliseconds:0.5})),
               toString(duration('PT0.125M')),toString(duration('-PT1.5H')),
               toString(duration({seconds:1e-9})),toString(duration({minutes:1,seconds:-60}))"
        )?,
        json!([[
            "P1M3DT1H2M54.6S",
            "P-10DT-12H",
            "P1Y6M",
            "PT0.0005S",
            "PT7.5S",
            "PT-1H-30M",
            "PT0.000000001S",
            "PT0S"
        ]])
    );
    assert_eq!(
        run("WITH duration('P17M9DT-59.9S') AS d
            RETURN d.years,d.quarters,d.months,d.quartersOfYear,d.monthsOfQuarter,
               d.monthsOfYear,d.weeks,d.days,d.daysOfWeek,d.minutes,d.seconds,
               d.secondsOfMinute,d.milliseconds,d.nanoseconds,d.nanosecondsOfSecond")?,
        json!([[
            1,
            5,
            17,
            1,
            2,
            5,
            1,
            9,
            2,
            -1,
            -60,
            0,
            -59900,
            -59900000000i64,
            100000000
        ]])
    );
    Ok(())
}

#[test]
fn reject_unknown_or_repeated_components_unsupported_precision_and_overflow() {
    for expr in [
        "duration({})",
        "duration({day:1})",
        "duration({days:1,Days:2})",
        "duration({nanoseconds:0.5})",
        "duration({seconds:1e-10})",
        "duration('P1.5Y1D')",
        "duration('PT1.1234567891S')",
        "duration('P')",
        "duration('PT')",
        "duration('PT.5S')",
        "duration('P1DT')",
        "duration('PT1M2H')",
        "duration('P1D2D')",
        "duration('P1日')",
        "duration('P9223372036854775807Y')",
        "duration('PT9223372036854775807H')",
        "duration('PT9223372036854775807S').nanoseconds",
        "duration('PT1H').day",
        "date(duration('P1D'))",
        "duration(date('2024'))",
    ] {
        assert_eq!(
            run(&format!("RETURN {expr}")).unwrap_err().stage,
            "execute",
            "{expr}"
        );
    }
    for q in [
        "RETURN duration.truncate('day',duration('PT1S'))",
        "RETURN duration('P1D') UNION RETURN date('2024')",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "bind", "{q}");
    }
}
