use pavodb_knowledge::*;
use serde_json::json;
#[test]
fn key_types_and_utc_boundaries_are_unambiguous() {
    let values = [json!(1), json!("1"), json!(true)];
    let keys: std::collections::BTreeSet<Key> = values
        .into_iter()
        .map(|v| serde_json::from_value(v).unwrap())
        .collect();
    assert_eq!(keys.len(), 3);
    assert!(serde_json::from_value::<Key>(json!(1.5)).is_err());
    let time = Interval {
        start: Some(1),
        end: Some(4),
    };
    assert!(!time.contains(0));
    assert!(time.contains(1));
    assert!(!time.contains(4));
}
#[test]
fn invalid_subjects_and_implicit_withdrawals_are_rejected() {
    let mut fact = Fact {
        subject: "<urn:a>".into(),
        predicate: "<urn:knows>".into(),
        object: "\"张三\"@zh".into(),
        graph: None,
    };
    fact.check().unwrap();
    fact.subject = "\"Alice\"".into();
    assert!(fact.check().is_err());
    assert!(
        serde_json::from_value::<Revision>(
            json!({"origin":{"dataset":"a","system":"b","document":"c"},"revision":2})
        )
        .is_err()
    );
}
