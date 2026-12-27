//! Input for JSON hosts. Keep serde_json's token decoder and recursion limit,
//! but never silently replace an earlier field, even in a nested parameter.
use crate::{Params, Value};
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use std::fmt;

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        de.deserialize_any(Input)
    }
}

struct Input;

impl<'de> Visitor<'de> for Input {
    type Value = Unique;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON with unique object fields")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
        let mut fields = Params::new();
        while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? {
            if fields.insert(key, value).is_some() {
                return Err(A::Error::custom("duplicate JSON field"));
            }
        }
        Ok(Unique(Value::Object(fields)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(v)) = seq.next_element()? {
            values.push(v);
        }
        Ok(Unique(Value::Array(values)))
    }

    fn visit_unit<E>(self) -> Result<Unique, E> {
        Ok(Unique(Value::Null))
    }

    fn visit_bool<E>(self, value: bool) -> Result<Unique, E> {
        Ok(Unique(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Unique, E> {
        Ok(Unique(value.into()))
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Unique, E> {
        serde_json::Number::from_f64(value)
            .map(|n| Unique(Value::Number(n)))
            .ok_or_else(|| E::custom("expected a finite number"))
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<Unique, E> {
        self.visit_string(value.to_owned())
    }

    fn visit_string<E>(self, value: String) -> Result<Unique, E> {
        Ok(Unique(Value::String(value)))
    }
}

/// Decode a single value. Hosts must also check raw integer spellings.
pub fn unique_json(raw: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Unique>(raw).map(|v| v.0)
}

/// Embedded object in a typed request. Retain the enclosing parser's limits.
pub fn unique_object<'de, D: Deserializer<'de>>(de: D) -> Result<Params, D::Error> {
    match de.deserialize_map(Input)?.0 {
        Value::Object(map) => Ok(map),
        _ => Err(D::Error::custom("expected JSON object")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_value_decoding_and_preserves_number_kinds() {
        let text = r#"{"😀":[true,false,null,"a\":b\\",{"\ud83d\ude00":42},-0,-0.0,-9223372036854775808,18446744073709551615,0.1,1e-20]}"#;
        let parsed = unique_json(text.as_bytes()).unwrap();
        assert_eq!(
            parsed.to_string(),
            text.parse::<Value>().unwrap().to_string()
        );
        let too_deep = format!("{}null{}", "[".repeat(129), "]".repeat(129));
        assert!(unique_json(too_deep.as_bytes()).is_err());
    }

    #[test]
    fn rejects_duplicate_decoded_fields_at_any_depth() {
        for text in [
            r#"{"op":"query","op":"set"}"#,
            r#"{"\u0061":{},"a":null}"#,
            r#"[{"x":[{},{"😀":true,"\ud83d\ude00":false}]}]"#,
            r#"{"x":1} {"x":2}"#,
            r#"{"x":1e9999}"#,
        ] {
            assert!(unique_json(text.as_bytes()).is_err(), "{text}");
        }
    }
}
