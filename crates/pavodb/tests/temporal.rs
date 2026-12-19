use pavodb::{Database, Params};

#[cfg(not(feature = "temporal"))]
#[test]
fn default_profile_rejects_temporal_constructors_even_on_empty_input() {
    let err = Database::memory()
        .session()
        .execute("UNWIND [] AS x RETURN date(x)", Params::new())
        .unwrap_err();
    assert_eq!(err.stage, "bind");
}

#[cfg(feature = "temporal")]
mod enabled {
    use super::*;
    use pavodb::{Result, Value, json};

    fn run(query: &str) -> Result<Value> {
        let out = Database::memory().session().execute(query, Params::new())?;
        Ok(json!(out.rows))
    }

    #[test]
    fn iso_calendar_week_ordinal_and_nanoseconds_have_explicit_types() -> Result<()> {
        assert_eq!(
            run(
                "RETURN date('2015-W30-2'), date('2015202'), localtime('214032.000000001'),
                 time('21:40-0130'), localdatetime('2015W302T214032.142'),
                 datetime('20150721T21:40'), date(null)"
            )?,
            json!([[
                {"_pavoTemporal":"date","iso":"2015-07-21"},
                {"_pavoTemporal":"date","iso":"2015-07-21"},
                {"_pavoTemporal":"localtime","iso":"21:40:32.000000001"},
                {"_pavoTemporal":"time","iso":"21:40-01:30"},
                {"_pavoTemporal":"localdatetime","iso":"2015-07-21T21:40:32.142"},
                {"_pavoTemporal":"datetime","iso":"2015-07-21T21:40Z"},null
            ]])
        );
        assert_eq!(
            run(
                "WITH datetime('2024-02-29T21:40:32.123456789+02:05:59') AS d
                 RETURN d.year,d.ordinalDay,d.dayOfQuarter,d.millisecond,d.microsecond,
                   d['nanosecond'],d.offsetSeconds,datetime(toString(d))=d,
                   toString(localtime(d)),date(d)='2024-02-29',date(d) = date('20240229')"
            )?,
            json!([[
                2024,
                60,
                60,
                123,
                123456,
                123456789,
                7559,
                true,
                "21:40:32.123456789",
                false,
                true
            ]])
        );
        Ok(())
    }

    #[test]
    fn time_zones_are_not_local_machine_dependent() -> Result<()> {
        let rows = run("WITH datetime('2024-07-01T12:00[Europe/Stockholm]') AS d
                  RETURN d.timezone,d.offset,toString(d),datetime(toString(d))=d,
                    datetime('2024-01-01T12:00[Europe/Stockholm]').offset")?;
        assert_eq!(
            rows,
            json!([[
                "Europe/Stockholm",
                "+02:00",
                "2024-07-01T12:00+02:00[Europe/Stockholm]",
                true,
                "+01:00"
            ]])
        );
        let rows = run(
            "WITH datetime('2024-11-03T01:30-04:00[America/New_York]') AS a,
                            datetime('2024-11-03T01:30-05:00[America/New_York]') AS b
                      RETURN a < b, b.epochSeconds - a.epochSeconds, a = b",
        )?;
        assert_eq!(rows, json!([[true, 3600, false]]));
        let rows = run(
            "UNWIND [datetime('2024-01-02T01:00Z'),datetime('2024-01-02T02:00+03:00')] AS d
                      RETURN toString(d) AS iso ORDER BY d",
        )?;
        assert_eq!(
            rows,
            json!([["2024-01-02T02:00+03:00"], ["2024-01-02T01:00Z"]])
        );
        Ok(())
    }

    #[test]
    fn fields_preserve_calendar_clock_and_fraction() -> Result<()> {
        assert_eq!(
            run(
                "WITH date({year:2024,week:9,dayOfWeek:4}) AS d,
                  localtime({hour:23,minute:59,second:58,millisecond:7,microsecond:8,nanosecond:9}) AS t
                 RETURN d=date({year:2024,ordinalDay:60}), d=date({year:2024,quarter:1,dayOfQuarter:60}),
                   toString(date({date:d,quarter:2})), toString(datetime({date:d,time:t,timezone:'+00:00'})),
                   toString(time({time:t,second:2,timezone:'+07:00'}))"
            )?,
            json!([[true,true,"2024-05-29","2024-02-29T23:59:58.007008009Z","23:59:02.007008009+07:00"]])
        );
        assert_eq!(
            run(
                "WITH datetime({year:2024,month:1,day:1,hour:1,timezone:'Asia/Tokyo'}) AS d
                 RETURN toString(datetime({datetime:d,timezone:'-08:00'})),
                  toString(datetime({datetime:d,timezone:'America/Los_Angeles',minute:45})),
                  toString(time({time:d,timezone:'-08:00'}))"
            )?,
            json!([[
                "2023-12-31T08:00-08:00",
                "2023-12-31T08:45-08:00[America/Los_Angeles]",
                "08:00-08:00"
            ]])
        );
        Ok(())
    }

    #[test]
    fn selected_region_time_resolves_the_offset_on_the_selected_day() -> Result<()> {
        assert_eq!(
            run("WITH datetime('2024-01-12T12:00[Europe/Paris]') AS d
                 RETURN toString(datetime({date:date('2024-07-01'),time:d,timezone:'Z'})),
                        toString(time({time:d,timezone:'Z'}))")?,
            json!([["2024-07-01T10:00Z", "11:00Z"]])
        );
        Ok(())
    }

    #[test]
    fn truncation_resets_smaller_fields_and_uses_local_zone_rules() -> Result<()> {
        assert_eq!(
            run(
                "WITH datetime('2024-07-01T15:45:49.123456789[Europe/Paris]') AS d
             RETURN toString(datetime.truncate('year',d)),
                toString(time.truncate('hour',d,{timezone:'-01:00'})),
                toString(localtime.truncate('millisecond',d,{nanosecond:2})),
                toString(localdatetime.truncate('microsecond',d,{nanosecond:7})),
                toString(date.truncate('weekYear',date('2021-01-01'))),
                toString(date.truncate('week',date('2021-01-01'))),
                toString(date.truncate('quarter',date('2021-11-21'),{day:3})),
                date.truncate('year',null)"
            )?,
            json!([[
                "2024-01-01T00:00+01:00[Europe/Paris]",
                "15:00-01:00",
                "15:45:49.123000002",
                "2024-07-01T15:45:49.123456007",
                "2019-12-30",
                "2020-12-28",
                "2021-10-03",
                null
            ]])
        );
        for expr in [
            "date.truncate('hour',date('2020'))",
            "time.truncate('quarter',time('11:00'))",
            "localtime.truncate('microsecond',time('11:00'),{nanosecond:1000})",
            "date.truncate('day',time('11:00'))",
            "date.truncate('week',date('2020'),{time:time('11:00')})",
        ] {
            assert_eq!(run(&format!("RETURN {expr}")).unwrap_err().stage, "execute");
        }
        for expr in [
            "date.truncate('day')",
            "time.truncate(1,time('11:00'))",
            "time.truncate('hour','11:00')",
            "time.truncate('hour',time('11:00'),3)",
            "time.truncate('hour',time('11:00'),{},{})",
        ] {
            assert_eq!(run(&format!("RETURN {expr}")).unwrap_err().stage, "bind");
        }
        Ok(())
    }

    #[test]
    fn unix_epoch_uses_floor_for_negative_fractional_instants() -> Result<()> {
        assert_eq!(
            run(
                "WITH datetime.fromEpoch(-1,999999999) AS d, datetime.fromEpochMillis(-1) AS ms
                 RETURN d.epochSeconds, d.epochMillis, ms.epochSeconds, ms.epochMillis,
                  ms.nanosecond, toString(d), datetime.fromepoch(0,null)"
            )?,
            json!([[
                -1,
                -1,
                -1,
                -1,
                999000000,
                "1969-12-31T23:59:59.999999999Z",
                null
            ]])
        );
        for q in [
            "datetime.fromepoch(0)",
            "datetime.fromepochmillis('0')",
            "foo.bar(1)",
        ] {
            assert_eq!(run(&format!("RETURN {q}")).unwrap_err().stage, "bind");
        }
        Ok(())
    }

    #[test]
    fn malformed_inputs_and_ambiguous_or_nonexistent_times_are_rejected() {
        for expression in [
            "date({})",
            "date({year:2023,YeAr:2024})",
            "date({year:2024,start:1})",
            "date({year:2024,month:2,day:30})",
            "date({year:2024,day:1})",
            "date({year:2024,week:1,ordinalDay:2})",
            "date({year:2024,quarter:1,dayOfQuarter:92})",
            "date({year:2024,quarter:9223372036854775807})",
            "time({hour:12,timezone:'Asia/Tokyo'})",
            "time({hour:0,minute:0,second:0,millisecond:1,microsecond:1000})",
            "time({hour:0,minute:0,second:0,nanosecond:1000000000})",
            "datetime({year:2024,month:11,day:3,hour:1,timezone:'America/New_York'})",
            "datetime({date:date('2020'),datetime:datetime('2030')})",
            "datetime.fromepoch(-1,-1)",
            "datetime.fromepoch(0,1000000000)",
            "datetime.fromepochmillis(9223372036854775807)",
            "date('2023-02-29')",
            "date('2023-366')",
            "date('2014-W53-1')",
            "date('2015-07-21T00:00')",
            "date('甲')",
            "localtime('21:35:60')",
            "time('25:00')",
            "time('12:34+18:01')",
            "time('12:34+01:61')",
            "time('09:00[Europe/Paris]')",
            "localtime('12:34:00Z')",
            "datetime('2024-01-02T12:34:00.1234567891Z')",
            "datetime('2024-03-10T02:30[America/New_York]')",
            "datetime('2024-11-03T01:30[America/New_York]')",
            "datetime('2024-07-01T12:00+01:00[Europe/Stockholm]')",
            "datetime('2024-07-01T12:00[Unknown/Zone]')",
            "date('2024-01-01').hour",
        ] {
            assert_eq!(
                run(&format!("RETURN {expression}")).unwrap_err().stage,
                "execute",
                "{expression}"
            );
        }
    }

    #[test]
    fn ordinary_json_cannot_impersonate_temporal_values() -> Result<()> {
        let mut s = Database::memory().session();
        let params = Params::from_iter([(
            "input".into(),
            json!([{"_pavoTemporal":"date","iso":"2000-01-01"}]),
        )]);
        assert_eq!(
            s.execute("RETURN head($input)", params).unwrap_err().stage,
            "bind"
        );
        for q in [
            "RETURN {_pavoTemporal:'date',iso:'2000-01-01'}",
            "RETURN date('2010') UNION RETURN '2010-01-01'",
            "RETURN date('2010') UNION RETURN datetime('2010')",
        ] {
            assert_eq!(run(q).unwrap_err().stage, "bind", "{q}");
        }
        s.execute(
            "CREATE NODE TABLE T(id INT64 PRIMARY KEY, iso STRING)",
            Params::new(),
        )?;
        assert!(
            s.execute("CREATE (:T {id:1,iso:date('2010')})", Params::new())
                .is_err()
        );
        assert_eq!(
            s.execute("MATCH (n:T) RETURN count(*)", Params::new())?
                .rows[0][0],
            0
        );
        Ok(())
    }
}
