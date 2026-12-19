use super::*;
use pavodb::json;

#[test]
fn exact_and_ranged_versions_obey_the_client_offer() {
    let mut hello = [0; 20];
    assert_eq!(negotiate(&hello), None);
    hello[..4].copy_from_slice(&[0x60, 0x60, 0xb0, 0x17]);
    hello[4..8].copy_from_slice(&[0, 0, 1, 0xff]); // manifest offer
    assert_eq!(negotiate(&hello), Some([0; 4]));
    for (proposal, ok) in [
        ([0, 0, 4, 5], true),
        ([0, 4, 8, 5], true),
        ([0, 8, 8, 5], true),
        ([0, 3, 8, 5], false),
        ([0, 0, 4, 4], false),
        ([1, 0, 4, 5], false),
        ([0, 7, 6, 5], false),
        ([0, 1, 3, 5], false),
    ] {
        hello[16..].copy_from_slice(&proposal);
        assert_eq!(
            negotiate(&hello),
            Some(if ok { [0, 0, 4, 5] } else { [0; 4] })
        );
    }
}

fn roundtrip(v: Value) {
    let out = frame(0x71, Some(&v), MAX_RESPONSE).unwrap();
    assert_eq!(frame(0x71, Some(&v), out.len() - 1), Err(Limit));
    let mut cursor = out.as_slice();
    let mut raw = Vec::new();
    while cursor != [0, 0] {
        let n = u16::from_be_bytes([cursor[0], cursor[1]]) as usize;
        assert!(n > 0);
        raw.extend_from_slice(&cursor[2..n + 2]);
        cursor = &cursor[n + 2..];
    }
    assert_eq!(parse(&raw), Ok((0x71, vec![v])));
}

#[test]
fn widths_and_chunks_preserve_types() {
    assert_eq!(frame(0x7e, None, 6).unwrap(), [0, 2, 0xb0, 0x7e, 0, 0]);
    assert_eq!(parse(&[0xb0, 0x0f]), Ok((0x0f, vec![])));
    assert_eq!(
        frame(0x71, Some(&json!(u64::MAX)), MAX_RESPONSE),
        Err(Unsupported)
    );
    roundtrip(json!({"字":[null,true,false,1.0,-0.5,{"nested":["🦚"]}]}));
    for i in [
        i64::MIN,
        i32::MIN as i64,
        -32769,
        -32768,
        -129,
        -128,
        -17,
        -16,
        -1,
        0,
        1,
        127,
        128,
        32767,
        32768,
        i32::MAX as i64,
        i64::MAX,
    ] {
        roundtrip(json!(i));
    }
    for n in [0, 15, 16, 255, 256, 65535, 65536, 200000] {
        roundtrip(json!("x".repeat(n)));
        if n < 1000 {
            roundtrip(Value::Array(vec![json!(1); n]));
            roundtrip(Value::Object(
                (0..n).map(|i| (i.to_string(), json!(1))).collect(),
            ));
        }
    }
}

#[test]
fn reject_missing_duplicate_typed_and_excessive_inputs() {
    for raw in [
        &[][..],
        &[0xb0],
        &[0x80, 1],
        &[0xb0, 0, 0],
        &[0xb1, 1, 0x81, 0xff],
        &[0xb1, 1, 0xa2, 0x81, b'x', 1, 0x81, b'x', 2],
        &[0xb1, 1, 0xa1, 1, 2],
        &[0xb1, 1, 0xcb, 1, 2],
        &[0xb1, 1, 0xd2, 0, 0, 0, 2, 1],
        &[0xb1, 1, 0xd3],
    ] {
        assert!(parse(raw).is_err(), "{raw:?}");
    }
    for raw in [
        &[0xb1, 1, 0xcc, 1, 1][..],
        &[0xb1, 1, 0xb1, 1, 1],
        &[0xb1, 1, 0xc1, 0x7f, 0xf0, 0, 0, 0, 0, 0, 0],
    ] {
        assert_eq!(parse(raw), Err(Unsupported));
    }
    assert_eq!(parse(&[0xb1, 1, 0xd6, 0xff, 0xff, 0xff, 0xff]), Err(Limit));
    let mut deep = vec![0xb1, 1];
    deep.extend([0x91; MAX_DEPTH]);
    deep.push(0);
    assert_eq!(parse(&deep), Err(Limit));
    assert_eq!(parse(&vec![0; MAX_REQUEST + 1]), Err(Limit));
}
