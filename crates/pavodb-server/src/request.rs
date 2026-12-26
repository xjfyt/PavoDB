//! Require explicit JSON objects at the protocol boundary. By default serde
//! also decodes Rust structs from positional arrays, which would let a writer
//! request a read/write transaction without spelling out "readOnly": false.
use pavodb::Params;
use serde::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};
use std::{fmt, marker::PhantomData};

const MAX_STATEMENTS: usize = 128;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub query: String,
    #[serde(default, deserialize_with = "parameters")]
    pub params: Params,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Batch {
    #[serde(default = "yes")]
    pub read_only: bool,
    #[serde(deserialize_with = "statements")]
    pub statements: Vec<Query>,
}

fn yes() -> bool {
    true
}

struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for OnlyMap<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        d.deserialize_map(OnlyMap(PhantomData))
    }
}

fn parameters<'de, D: Deserializer<'de>>(d: D) -> Result<Params, D::Error> {
    struct Parameters;
    impl<'de> Visitor<'de> for Parameters {
        type Value = Params;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a JSON object with unique parameter names")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Params, A::Error> {
            let mut params = Params::new();
            while let Some((key, value)) = map.next_entry()? {
                if params.insert(key, value).is_some() {
                    return Err(A::Error::custom("duplicate parameter"));
                }
            }
            Ok(params)
        }
    }
    d.deserialize_map(Parameters)
}

fn statements<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Query>, D::Error> {
    struct Statements;
    impl<'de> Visitor<'de> for Statements {
        type Value = Vec<Query>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("1 to 128 query objects")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<Query>, A::Error> {
            let mut queries = Vec::new();
            while let Some(Object(query)) = seq.next_element()? {
                if queries.len() == MAX_STATEMENTS {
                    return Err(A::Error::custom("too many statements"));
                }
                queries.push(query);
            }
            if queries.is_empty() {
                return Err(A::Error::custom("empty transaction"));
            }
            Ok(queries)
        }
    }
    d.deserialize_seq(Statements)
}

pub fn decode(body: &[u8], transaction: bool) -> serde_json::Result<Batch> {
    pavodb::check_json_integers(body).map_err(serde_json::Error::custom)?;
    if transaction {
        let Object(batch) = serde_json::from_slice(body)?;
        Ok(batch)
    } else {
        let Object(query) = serde_json::from_slice(body)?;
        Ok(Batch {
            read_only: true,
            statements: vec![query],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_integer_tokens_are_checked_in_single_and_batched_queries() {
        let single = br#"{"query":"RETURN $x","params":{"x":[18446744073709551616]}}"#;
        let batch = br#"{"statements":[{"query":"RETURN 1"},{"query":"RETURN $x","params":{"x":-9223372036854775809}}]}"#;
        assert!(decode(single, false).is_err());
        assert!(decode(batch, true).is_err());
        let valid = br#"{"query":"RETURN $x","params":{"x":[-9223372036854775808,18446744073709551616.0]}}"#;
        assert!(decode(valid, false).is_ok());
    }

    #[test]
    fn requires_explicit_fields_and_parameter_object() {
        for body in [
            r#"[false,[{"query":"CREATE (:V {id:2})"}]]"#,
            r#"{"readOnly":false,"statements":[["CREATE (:V {id:2})",{}]]}"#,
            r#"{"readOnly":true,"readOnly":false,"statements":[{"query":"RETURN 1"}]}"#,
        ] {
            assert!(decode(body.as_bytes(), true).is_err());
        }
        for body in [
            r#"["RETURN 1",{}]"#,
            r#"{"query":"RETURN 1","params":null}"#,
            r#"{"query":"RETURN $x","params":{"x":3,"\u0078":4}}"#,
            r#"{"query":"RETURN 1","query":"RETURN 2"}"#,
        ] {
            assert!(decode(body.as_bytes(), false).is_err());
        }
        let valid = br#"{"statements":[{"query":"RETURN $x","params":{"x":null}}]}"#;
        let batch = decode(valid, true).unwrap();
        assert!(batch.read_only);
        assert!(batch.statements[0].params["x"].is_null());
    }
}
