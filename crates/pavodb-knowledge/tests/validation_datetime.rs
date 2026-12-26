//! Scalar range checks retain lexical precision and the original RDF value.
use pavodb_knowledge::{Budget, Fact, Result, Shapes, ValidationReport};

const DATE_TIME: &str = "<http://www.w3.org/2001/XMLSchema#dateTime>";
const HTML: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#HTML>";

fn time(text: &str) -> String {
    format!("\"{text}\"^^{DATE_TIME}")
}

fn program(field: &str, bound: &str) -> Result<Shapes> {
    let fact = |key: &str, object: &str| Fact {
        subject: "<urn:shape>".into(),
        predicate: format!("<http://www.w3.org/ns/shacl#{key}>"),
        object: object.into(),
        graph: None,
    };
    Shapes::compile(
        &[
            fact("targetNode", "<urn:record>"),
            fact("path", "<urn:when>"),
            fact(field, bound),
        ],
        &Budget::default(),
    )
}

fn run(shape: &Shapes, value: &str) -> Result<ValidationReport> {
    shape.validate(
        &[Fact {
            subject: "<urn:record>".into(),
            predicate: "<urn:when>".into(),
            object: value.into(),
            graph: None,
        }],
        &Budget::default(),
    )
}

#[test]
fn date_time_checks_calendar_clock_fraction_and_offset_before_comparison() -> Result<()> {
    let schema = program("datatype", DATE_TIME)?;
    for valid in [
        "0001-01-01T00:00:00",
        "2000-02-29T00:00:00-14:00",
        "2024-04-30T24:00:00.000+14:00",
        "9999-12-31T23:59:59.123456789012345Z",
    ] {
        let raw = time(valid);
        assert!(run(&schema, &raw)?.conforms, "{valid}");
        assert!(run(&program("maxInclusive", &raw)?, &raw)?.conforms);
    }
    let minimum = program("minInclusive", &time("2000-01-01T12:00:00"))?;
    for invalid in [
        "0000-01-01T00:00:00",
        "10000-01-01T00:00:00",
        "1900-02-29T00:00:00",
        "2024-04-31T00:00:00",
        "2024-00-01T00:00:00",
        "2024-13-01T00:00:00",
        "2024-01-00T00:00:00",
        "2024-01-01t00:00:00",
        "2024-01-01T24:00:01",
        "2024-01-01T24:00:00.0001",
        "2024-01-01T23:60:00",
        "2024-01-01T23:59:60",
        "2024-01-01T12:01:02.",
        "2024-01-01T12:01:02.3.4Z",
        "2024-01-01T12:01:02z",
        "2024-01-01T12:01:02-14:01",
        "2024-01-01T12:01:02+15:00",
        "2024-01-01T12:01:02+00:60",
        "2024-01-01T12:01:02+0100",
        "2024-01-01T12:01:02Z ",
        "2024-01-01T12:01:02+00:00Z",
        "2024-01-01T12:01:02.零",
        "2024-01-01T12:01:+2",
    ] {
        let raw = time(invalid);
        let report = run(&schema, &raw)?;
        assert_eq!(report.results.len(), 1, "{invalid}");
        assert_eq!(report.results[0].value.as_ref(), Some(&raw));
        assert!(!run(&minimum, &raw)?.conforms, "{invalid}");
        assert!(program("maxExclusive", &raw).is_err(), "{invalid}");
    }
    Ok(())
}

#[test]
fn equal_instants_across_leap_days_midnight_and_offsets_retain_subsecond_order() -> Result<()> {
    for (a, b) in [
        ("2000-02-29T24:00:00.00", "2000-03-01T00:00:00"),
        (
            "2023-12-31T23:31:02.7500-01:00",
            "2024-01-01T06:16:02.75+05:45",
        ),
        ("2024-03-01T10:00:00+14:00", "2024-02-29T06:00:00-14:00"),
        ("2004-04-05T09:00:00-00:00", "2004-04-05T09:00:00Z"),
    ] {
        for field in [
            "minInclusive",
            "maxInclusive",
            "minExclusive",
            "maxExclusive",
        ] {
            assert_eq!(
                run(&program(field, &time(a))?, &time(b))?.conforms,
                field.ends_with("Inclusive"),
                "{a} {field} {b}"
            );
        }
    }
    let prefix = "2024-06-12T23:26:52.000000000000000000000000000000000000001";
    let after = program("minExclusive", &time(&format!("{prefix}00Z")))?;
    assert!(run(&after, &time(&format!("{prefix}01Z")))?.conforms);
    assert!(!run(&after, &time(&format!("{prefix}Z")))?.conforms);
    assert!(!run(&after, "\"2024-06-13T00:00:00Z\"")?.conforms);
    assert!(!run(&after, "\"9\"^^<http://www.w3.org/2001/XMLSchema#integer>")?.conforms);
    Ok(())
}

#[test]
fn mixed_zones_require_separation_strictly_beyond_fourteen_hours() -> Result<()> {
    let wall = time("2026-06-20T14:00:00.5");
    for stamp in [
        "2026-06-20T00:00:00.50Z",
        "2026-06-20T14:00:00.5Z",
        "2026-06-21T06:00:00.50+02:00",
    ] {
        let known = time(stamp);
        for field in ["minInclusive", "maxInclusive"] {
            assert!(!run(&program(field, &wall)?, &known)?.conforms);
            assert!(!run(&program(field, &known)?, &wall)?.conforms);
        }
    }
    let before = time("2026-06-20T00:00:00.49999999999999Z");
    let after = time("2026-06-21T04:00:00.50000000000001Z");
    assert!(run(&program("minExclusive", &before)?, &wall)?.conforms);
    assert!(run(&program("maxExclusive", &after)?, &wall)?.conforms);
    assert!(run(&program("minExclusive", &wall)?, &after)?.conforms);
    assert!(run(&program("maxExclusive", &wall)?, &before)?.conforms);
    Ok(())
}

#[test]
fn html_checks_the_iri_and_accepts_unicode_without_interpreting_markup() -> Result<()> {
    let html = program("datatype", HTML)?;
    for value in ["", "<p>文本🦚</p>", "<not-closed"] {
        assert!(run(&html, &format!("\"{value}\"^^{HTML}"))?.conforms);
        assert!(!run(&html, &format!("\"{value}\""))?.conforms);
    }
    assert!(!run(&html, "\"a\"@en")?.conforms);
    assert!(!run(&html, "<urn:iri>")?.conforms);
    Ok(())
}
