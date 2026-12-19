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
    fn malformed_inputs_and_ambiguous_or_nonexistent_times_are_rejected() {
        for expression in [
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
