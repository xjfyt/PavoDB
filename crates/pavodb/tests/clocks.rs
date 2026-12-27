use pavodb::{Database, Params};

#[cfg(not(feature = "temporal"))]
#[test]
fn default_profile_rejects_all_wall_clock_sources() {
    for call in [
        "datetime()",
        "localtime.statement()",
        "date.transaction('UTC')",
        "datetime.realtime()",
        "timestamp()",
    ] {
        let query = format!("UNWIND [] AS x RETURN {call}");
        let e = Database::memory()
            .session()
            .execute(&query, Params::new())
            .unwrap_err();
        assert_eq!(e.stage, "bind", "{query}");
    }
}

#[cfg(feature = "temporal")]
mod support;

#[cfg(feature = "temporal")]
mod enabled {
    use super::*;
    use pavodb::{Budget, DiskQuery, Result, json};
    use std::time::UNIX_EPOCH;

    #[test]
    fn statement_clock_is_shared_across_rows_and_union_branches() -> Result<()> {
        let mut s = Database::memory().session();
        let out = s.execute(
            "UNWIND range(1,24) AS x RETURN count(DISTINCT datetime.statement()) AS n,
                count(DISTINCT timestamp()) AS t,
                all(ok IN collect(datetime()=datetime.statement()) WHERE ok) AS same",
            Params::new(),
        )?;
        assert_eq!(json!(out.rows), json!([[1, 1, true]]));
        let out = s.execute(
            "RETURN datetime() AS d UNION ALL RETURN datetime.statement() AS d",
            Params::new(),
        )?;
        assert_eq!(out.rows.len(), 2);
        assert_eq!(out.rows[0], out.rows[1]);
        let out = s.execute(
            "RETURN datetime.statement().timezone, datetime().epochMillis=timestamp(),
              date()=date.statement(), localtime()=localtime.statement(),
              localdatetime()=localdatetime.statement(), time()=time.statement(),
              datetime.realtime().offsetSeconds, date.transaction(null), time.realtime(null),
              datetime.statement(null)",
            Params::new(),
        )?;
        assert_eq!(
            json!(out.rows),
            json!([["Z", true, true, true, true, true, 0, null, null, null]])
        );
        Ok(())
    }

    #[test]
    fn transactions_pin_both_read_and_write_clocks_without_importing_caller_samples() -> Result<()>
    {
        let mut s = Database::memory().session();
        let q = s.prepare("RETURN datetime.transaction() AS tx,
            datetime.statement() AS stmt, datetime() AS implicit, timestamp()=datetime().epochMillis AS same")?;
        // A wall clock can repeat across calls, particularly on Windows.
        // Check ownership and equality, without requiring a minimum tick.
        let stale = Budget::default().for_statement(Some(UNIX_EPOCH));
        for read_only in [true, false] {
            s.begin(read_only)?;
            let first = s.run_with_budget(&q, Params::new(), &stale)?.rows.remove(0);
            let second = s.run(&q, Params::new())?.rows.remove(0);
            assert_eq!(first[0], second[0]);
            for row in [first, second] {
                assert_ne!(row[0]["iso"], "1970-01-01T00:00Z");
                assert_eq!(row[1], row[2]);
                assert_eq!(row[3], true);
            }
            if read_only {
                s.commit()?;
            } else {
                s.rollback()?;
            }
            let row = s.run_with_budget(&q, Params::new(), &stale)?.rows.remove(0);
            assert_eq!(row[0], row[1]);
        }
        s.begin(false)?;
        let cancelled = Budget::default();
        cancelled.cancel();
        assert_eq!(
            s.run_with_budget(&q, Params::new(), &cancelled)
                .unwrap_err()
                .stage,
            "cancelled"
        );
        assert!(s.in_transaction());
        s.rollback()?;
        let row = s.run(&q, Params::new())?.rows.remove(0);
        assert_eq!(row[0], row[1]);
        assert_eq!(
            s.run_with_budget(&q, Params::new(), &Budget::new(100, 1))
                .unwrap_err()
                .stage,
            "budget"
        );
        Ok(())
    }

    #[test]
    fn explicit_offsets_and_regions_select_the_same_statement_instant() -> Result<()> {
        let out = Database::memory().session().execute(
            "WITH datetime.statement('America/New_York') AS ny, datetime.statement('+05:45') AS here
             RETURN ny.epochMillis=here.epochMillis, here.offsetSeconds, ny.timezone,
                 datetime(toString(ny))=ny, date.statement('America/New_York')=date(ny),
                 time.statement('+05:45')=time(here), localtime.statement('+05:45')=localtime(here),
                 localdatetime.statement('+05:45')=localdatetime(here),
                 datetime({timezone:'America/New_York'})=ny, datetime.statement('UTC').timezone",
            Params::new())?;
        assert_eq!(
            json!(out.rows),
            json!([[
                true,
                20700,
                "America/New_York",
                true,
                true,
                true,
                true,
                true,
                true,
                "UTC"
            ]])
        );
        Ok(())
    }

    #[test]
    fn disk_queries_refresh_the_statement_without_resetting_cancellation() -> Result<()> {
        let temp = support::Temp::new();
        let path = temp.0.join("clock.pavo");
        {
            let mut s = Database::create_new(&path)?.session();
            s.execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
            s.execute("CREATE (:V {id:0})", Params::new())?;
        }
        let disk = DiskQuery::open(&path)?;
        let q = "MATCH (v:V {id:datetime.transaction().epochMillis-timestamp()}) RETURN v.id";
        let stale = Budget::default().for_statement(Some(UNIX_EPOCH));
        let empty = "MATCH (v:V) RETURN v.id LIMIT datetime.transaction().epochMillis-timestamp()";
        assert_eq!(
            disk.explain(empty, Params::new(), &stale)?.rows[0][0],
            "Empty"
        );
        assert_eq!(
            json!(disk.execute(q, Params::new(), &stale)?.rows),
            json!([[0]])
        );
        let mut rows = Vec::new();
        disk.execute_batches(q, Params::new(), &stale, 1, |page| {
            rows.extend(page.rows);
            Ok(())
        })?;
        assert_eq!(json!(rows), json!([[0]]));
        let cache = pavodb::DiskStatementCache::default();
        let view = disk.with_cache(&cache);
        let timed = "MATCH (v:V {id:timestamp()-timestamp()}) RETURN v.id";
        for _ in 0..2 {
            assert_eq!(
                view.execute(timed, Params::new(), &stale)?.rows,
                [[json!(0)]]
            );
        }
        assert_eq!(cache.stats().hits, 1);
        let exhausted = Budget::new(1, 4096).for_statement(Some(UNIX_EPOCH));
        disk.explain("MATCH (v:V) RETURN v.id", Params::new(), &exhausted)?;
        assert_eq!(
            disk.execute(q, Params::new(), &exhausted)
                .unwrap_err()
                .stage,
            "budget"
        );
        stale.cancel();
        assert_eq!(
            view.execute(timed, Params::new(), &stale)
                .unwrap_err()
                .stage,
            "cancelled"
        );
        assert_eq!(cache.stats().hits, 1);
        assert_eq!(
            disk.execute(q, Params::new(), &stale).unwrap_err().stage,
            "cancelled"
        );
        assert_eq!(
            disk.explain(q, Params::new(), &stale).unwrap_err().stage,
            "cancelled"
        );
        assert_eq!(
            disk.execute_batches(q, Params::new(), &stale, 1, |_| unreachable!())
                .unwrap_err()
                .stage,
            "cancelled"
        );
        Ok(())
    }

    #[test]
    fn invalid_sources_arity_and_zone_inputs_are_not_normalized() {
        let mut s = Database::memory().session();
        for expr in [
            "date.statement(1)",
            "datetime.realtime('UTC','Z')",
            "localtime.today()",
            "timestamp(1)",
            "duration.statement()",
            "duration()",
            "time.transaction({timezone:'UTC'})",
        ] {
            let q = format!("UNWIND [] AS x RETURN {expr}");
            assert_eq!(
                s.execute(&q, Params::new()).unwrap_err().stage,
                "bind",
                "{expr}"
            );
        }
        for expr in [
            "date.statement('')",
            "datetime.statement('Unknown/Zone')",
            "time.realtime('+18:30')",
            "localtime.transaction('甲')",
            "datetime({timezone:123})",
        ] {
            let q = format!("RETURN {expr}");
            assert_eq!(
                s.execute(&q, Params::new()).unwrap_err().stage,
                "execute",
                "{expr}"
            );
        }
    }
}
