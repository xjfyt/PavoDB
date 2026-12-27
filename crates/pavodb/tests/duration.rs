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
fn negative_duration_components_roundtrip_without_looking_like_a_calendar() -> Result<()> {
    assert_eq!(
        run(
            "WITH duration.between(localdatetime('2024-01-02T01:01'),date('2024-01-01')) AS d
             RETURN toString(d), d.days, d.seconds, duration(toString(d)) = d,
                    duration('PT-1H-1M-1S').seconds,
                    toString(duration('-P0001-02-03T04:05:06.007'))"
        )?,
        json!([[
            "P-1DT-1H-1M",
            -1,
            -3660,
            true,
            -3661,
            "P-1Y-2M-3DT-4H-5M-6.007S"
        ]])
    );
    assert_eq!(
        run(
            "WITH duration.between(localdatetime('9999-12-31T00:00:00.000000001'),
                                   localdatetime('9998-12-30T22:00:00.999999999')) AS d
             RETURN d.months, d.days, d.seconds, d.nanosecondsOfSecond, duration(toString(d))=d"
        )?,
        json!([[-12, 0, -7200, 999999998, true]])
    );
    Ok(())
}

#[test]
fn civil_differences_span_the_full_supported_calendar() -> Result<()> {
    assert_eq!(
        run("WITH date('0000-01-01') AS a, date('9999-12-31') AS b
             RETURN duration.inMonths(a,b).months, duration.inMonths(b,a).months,
                    duration.inDays(a,b).days, duration.inSeconds(b,a).seconds,
                    toString(duration.between(a,b)), toString(duration.between(b,b))")?,
        json!([[
            119999,
            -119999,
            3652424,
            -315569433600_i64,
            "P9999Y11M30D",
            "PT0S"
        ]])
    );
    assert_eq!(
        run("WITH localdatetime('9999-12-30T22:00:00.999999999') AS a,
                  localdatetime('9999-12-30T22:00:01') AS b
             RETURN duration.inSeconds(a,b).nanoseconds, duration.inSeconds(b,a).nanoseconds,
                    toString(duration.between(a,b))")?,
        json!([[1, -1, "PT0.000000001S"]])
    );
    Ok(())
}

#[test]
fn civil_differences_share_missing_dates_and_count_only_whole_days() -> Result<()> {
    assert_eq!(
        run("WITH localdatetime('9999-12-31T23:59:59.999999999') AS a,
                  localtime('23:59:59.999999998') AS b, date('9999-12-31') AS c
             RETURN duration.inSeconds(b,a).nanoseconds, duration.inSeconds(a,b).nanoseconds,
                    duration.between(c,b).nanoseconds, duration.inDays(a,c).days,
                    duration.inDays(date('9999-12-30'),a).days,
                    duration.inDays(a,date('9999-12-30')).days")?,
        json!([[1, -1, 86_399_999_999_998_i64, 0, 1, -1]])
    );
    Ok(())
}

#[test]
fn mixed_zone_differences_keep_timestamp_and_component_limits() -> Result<()> {
    assert_eq!(
        run("WITH time('00:00Z') AS t, date('9999-12-31') AS d
             RETURN duration.inDays(t,d).days, duration.inMonths(d,t).months")?,
        json!([[0, 0]])
    );
    for expr in [
        "duration.inSeconds(time('00:00Z'),date('9999-12-31'))",
        "duration.inSeconds(date('0000-01-01'),date('9999-12-31')).nanoseconds",
        "date('10000-01-01')",
    ] {
        assert_eq!(
            run(&format!("RETURN {expr}")).unwrap_err().stage,
            "execute",
            "{expr}"
        );
    }
    Ok(())
}

#[test]
fn calendar_steps_are_whole_units_and_clock_steps_use_instants() -> Result<()> {
    assert_eq!(
        run("WITH date('2024-02-29') AS a, date('2025-02-28') AS b
            RETURN toString(duration.between(a,b)),duration.inMonths(a,b).months,
                   duration.inDays(a,b).days,duration.inSeconds(a,b).hours,
                   toString(duration.between(date('2024-01-31'),a))")?,
        json!([["P11M30D", 11, 365, 8760, "P29D"]])
    );
    assert_eq!(
        run(
            "WITH localdatetime('2024-01-31T23:59') AS a, localdatetime('2024-03-01T01:00') AS b
             RETURN toString(duration.between(a,b)),toString(duration.between(b,a)),
              toString(duration.inSeconds(time('23:00-02:00'),time('01:00+02:00'))),
              toString(duration.between(localtime('06:00'),date('2025'))),
              duration.inMonths(time('14:00'),date('2024')).months,
              duration.between(null,null)"
        )?,
        // Going backward reaches February 1 after exactly one calendar month.
        json!([["P29DT1H1M", "P-1MT-1H-1M", "PT-26H", "PT-6H", 0, null]])
    );
    Ok(())
}

#[test]
fn calendar_and_elapsed_differences_diverge_at_dst() -> Result<()> {
    assert_eq!(
        run("WITH datetime('2024-03-09T12:00[America/New_York]') AS a,
               datetime('2024-03-10T12:00[America/New_York]') AS b
             RETURN toString(duration.between(a,b)),duration.inSeconds(a,b).hours,
                 duration.inSeconds(b,a).hours,
                 toString(duration.between(datetime('2024-02-10T02:30[America/New_York]'),
                      datetime('2024-03-10T03:30[America/New_York]'))),
                 duration.inSeconds(datetime('2024-10-27T00:00[Europe/Paris]'),
                      date('2024-10-28')).hours")?,
        json!([["P1D", 23, -23, "P1M", 25]])
    );
    assert_eq!(
        run("RETURN duration.inSeconds(localtime('00:00:00.000000001'),
                    localtime('00:00')).nanoseconds,
                    toString(duration.between(datetime('2024-03-01T02:00+01:00'),
                                          datetime('2024-04-01T01:00-02:00')))")?,
        json!([[-1, "P1MT2H"]])
    );
    for expr in [
        "duration.between(date('2024'))",
        "duration.inSeconds('2024',date('2024'))",
        "duration.inDays(duration('P1D'),date('2024'))",
    ] {
        assert_eq!(
            run(&format!("RETURN {expr}")).unwrap_err().stage,
            "bind",
            "{expr}"
        );
    }
    assert_eq!(
        run("RETURN duration.inMonths(time('11:00'),time('12:00'))")
            .unwrap_err()
            .stage,
        "execute"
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
        "duration('P0001-2-03T04:05:06')",
        "duration('PT-1H--1M-1S')",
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
