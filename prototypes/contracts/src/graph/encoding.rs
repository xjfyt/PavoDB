//! v2 entity values are flat JSON maps. Reject collections as soon as their
//! opening token is seen, before materializing an untrusted nested Value.
use super::{Graph, Schema};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, Visitor};
use serde_json::{Map, Number, Value, map::Entry};
use std::fmt;

struct Entity {
    max_fields: usize,
}

struct Scalar;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PlainEdge<'a> {
    #[serde(rename = "_id")]
    id: u64,
    #[serde(rename = "_label")]
    label: &'a str,
    #[serde(rename = "_src")]
    src: u64,
    #[serde(rename = "_dst")]
    dst: u64,
}

impl Graph {
    /// Try the four reserved fields of a property-free v2 edge against a
    /// validated catalogue. On None use the regular decoder, including for
    /// valid encodings such as escaped labels that cannot be borrowed.
    /// The caller still checks disk key collisions, endpoints and indexes.
    #[doc(hidden)]
    pub fn plain_v2_edge(&self, id: u64, bytes: &[u8]) -> Option<(&Schema, u64, u64)> {
        // A derived struct can also deserialize from a positional array.
        if bytes.first() != Some(&b'{')
            || id == 0
            || id > self.next_id
            || self.nodes.get(&id).is_some()
        {
            return None;
        }
        let edge: PlainEdge<'_> = serde_json::from_slice(bytes).ok()?;
        let possible_node = |n| n != 0 && n <= self.next_id && n != id;
        if edge.id != id || !possible_node(edge.src) || !possible_node(edge.dst) {
            return None;
        }
        let schema = self.tables.get(edge.label)?;
        if schema.is_node() || !schema.fields.is_empty() {
            return None;
        }
        Some((schema, edge.src, edge.dst))
    }

    /// Decode just the storage envelope. The caller still validates the row,
    /// exact schema, identity, references and indexes. The field bound comes
    /// from the widest node or relationship schema in this same snapshot.
    #[doc(hidden)]
    pub fn decode_v2_entity(bytes: &[u8], max_fields: usize) -> serde_json::Result<Value> {
        let mut input = serde_json::Deserializer::from_slice(bytes);
        let row = input.deserialize_map(Entity { max_fields })?;
        input.end()?;
        Ok(row)
    }
}

impl<'de> Visitor<'de> for Entity {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a v2 entity object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = input.next_key::<String>()? {
            if fields.len() >= self.max_fields {
                return Err(de::Error::custom("too many v2 entity fields"));
            }
            let Entry::Vacant(slot) = fields.entry(key) else {
                return Err(de::Error::custom("duplicate v2 entity field"));
            };
            slot.insert(input.next_value_seed(Scalar)?);
        }
        Ok(Value::Object(fields))
    }
}

impl<'de> DeserializeSeed<'de> for Scalar {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<Value, D::Error> {
        input.deserialize_any(self)
    }
}

impl Visitor<'_> for Scalar {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a scalar v2 field or null")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::from(value))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("invalid v2 floating point field"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.into()))
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn catalogue() -> Graph {
        let mut graph: Graph = serde_json::from_value(json!({
            "epoch":4, "next_id":3,
            "tables":{
                "N":{"name":"N","primary_key":"key","fields":[{"name":"key","ty":"INT64"}],"endpoints":[]},
                "E":{"name":"E","fields":[],"endpoints":[["N","N"]]},
                "关系":{"name":"关系","fields":[],"endpoints":[["N","N"]]},
                "P":{"name":"P","fields":[{"name":"rank","ty":"INT64"}],"endpoints":[["N","N"]]}
            },
            "nodes":{"1":{"_label":"N","_id":1,"key":7},"2":{"_label":"N","_id":2,"key":8}},
            "edges":{}
        })).unwrap();
        graph.rebuild().unwrap();
        graph
    }

    fn checked_edge<'a>(g: &'a Graph, id: u64, raw: &[u8]) -> Option<(&'a Schema, u64, u64)> {
        let row = Graph::decode_v2_entity(raw, 5).ok()?;
        Some((
            g.check_record(false, id, &row).ok()?,
            row["_src"].as_u64()?,
            row["_dst"].as_u64()?,
        ))
    }

    #[test]
    fn plain_edges_match_checked_maps_for_reordered_keys_loops_and_wide_ids() {
        let mut g = catalogue();
        g.next_id = u64::MAX;
        for (id, row) in [
            (3, r#"{"_id":3,"_label":"E","_src":1,"_dst":2}"#),
            (3, r#"{"_dst":1, "_src":2, "_label":"关系", "_id":3}"#),
            (3, r#"{"_dst":2,"_label":"E","_id":3,"_src":2}"#),
            (
                u64::MAX,
                r#"{"_id":18446744073709551615,"_label":"E","_src":1,"_dst":2}"#,
            ),
            (
                3,
                r#"{"_id":3,"_label":"E","_src":9007199254740993,"_dst":18446744073709551615}"#,
            ),
        ] {
            let bytes = row.as_bytes();
            let expected = checked_edge(&g, id, bytes).unwrap();
            assert_eq!(g.plain_v2_edge(id, bytes), Some(expected), "{row}");
        }
    }

    #[test]
    fn plain_edges_defer_other_valid_encodings_and_impossible_endpoints() {
        let g = catalogue();
        for row in [
            r#" {"_id":3,"_label":"E","_src":1,"_dst":2}"#,
            r#"{"_id":3,"_label":"\u0045","_src":1,"_dst":2}"#,
            r#"{"_id":3,"_label":"P","_src":1,"_dst":2,"rank":null}"#,
            // The map decoder leaves endpoint existence to the caller.
            r#"{"_id":3,"_label":"E","_src":0,"_dst":2}"#,
            r#"{"_id":3,"_label":"E","_src":1,"_dst":4}"#,
            r#"{"_id":3,"_label":"E","_src":3,"_dst":1}"#,
        ] {
            assert!(checked_edge(&g, 3, row.as_bytes()).is_some(), "{row}");
            assert!(g.plain_v2_edge(3, row.as_bytes()).is_none(), "{row}");
        }
    }

    #[test]
    fn plain_edges_never_accept_invalid_identity_schema_or_json() {
        let g = catalogue();
        for (id, row) in [
            (0, r#"{"_id":0,"_label":"E","_src":1,"_dst":2}"#),
            (1, r#"{"_id":1,"_label":"E","_src":2,"_dst":2}"#),
            (4, r#"{"_id":4,"_label":"E","_src":1,"_dst":2}"#),
            (3, r#"{"_id":2,"_label":"E","_src":1,"_dst":2}"#),
            (3, r#"{"_id":3,"_label":"N","_src":1,"_dst":2}"#),
            (3, r#"{"_id":3,"_label":"Missing","_src":1,"_dst":2}"#),
            (3, r#"{"_id":3,"_label":"P","_src":1,"_dst":2}"#),
            (3, r#"{"_id":3,"_label":"E","_src":1,"_dst":2,"extra":0}"#),
            (3, r#"{"_id":3,"_label":"E","_src":1,"_src":1,"_dst":2}"#),
            (
                3,
                r#"{"_id":3,"_label":"E","_src":1,"_dst":2,"\u005fid":3}"#,
            ),
            (3, r#"{"_id":3,"_label":"E","_src":1}"#),
            (3, r#"{"_id":3,"_label":"E","_src":1,"other":2}"#),
            (3, r#"{"_id":3.0,"_label":"E","_src":1,"_dst":2}"#),
            (3, r#"{"_id":3,"_label":false,"_src":1,"_dst":2}"#),
            (3, r#"{"_id":3,"_label":"E","_src":-1,"_dst":2}"#),
            (
                3,
                r#"{"_id":3,"_label":"E","_src":1,"_dst":18446744073709551616}"#,
            ),
            (3, r#"{"_id":3,"_label":"E","_src":1e0,"_dst":2}"#),
            (3, r#"{"_id":3,"_label":"E","_src":"1","_dst":2}"#),
            (3, r#"{"_id":3,"_label":"E","_src":1,"_dst":[]}"#),
            (3, r#"{"_id":3,"_label":"E","_src":1,"_dst":2}{}"#),
            (3, r#"[3,"E",1,2]"#),
            (3, ""),
        ] {
            assert!(checked_edge(&g, id, row.as_bytes()).is_none(), "{row}");
            assert!(g.plain_v2_edge(id, row.as_bytes()).is_none(), "{row}");
        }
    }

    #[test]
    fn stored_scalars_have_the_same_numeric_types_and_sign_bits() {
        let row = json!({
            "_id":u64::MAX, "_label":"关系", "_src":1, "_dst":2,
            "low":i64::MIN, "high":i64::MAX, "real":1.0,
            "precise":9007199254740993_i64, "negativeZero":-0.0, "tiny":f64::MIN_POSITIVE,
            "huge":f64::MAX, "escaped":"\n\"[]\\{} \u{0}", "flag":false, "missing":null
        });
        let raw = serde_json::to_vec(&row).unwrap();
        let decoded = Graph::decode_v2_entity(&raw, row.as_object().unwrap().len()).unwrap();
        assert!(Graph::same_entity(&decoded, &row));
        for bytes in [
            br#"{"x":-0}"#.as_slice(),
            br#"{"x":2e-8}"#,
            br#"{"x":"\u03b1"}"#,
        ] {
            let expected = serde_json::from_slice(bytes).unwrap();
            let decoded = Graph::decode_v2_entity(bytes, 1).unwrap();
            assert!(Graph::same_entity(&decoded, &expected));
        }
    }

    #[test]
    fn nested_values_duplicates_extra_fields_and_trailing_tokens_are_rejected() {
        for raw in [
            r#"{"x":[]}"#,
            r#"{"x":{}}"#,
            r#"{"x":0,"x":1}"#,
            r#"{"x":0,"\u0078":1}"#,
            r#"{"x":0,"y":1,"z":2}"#,
            r#"{"x":1}{}"#,
            r#"{"x":1e9999}"#,
            r#"[]"#,
            "null",
        ] {
            assert!(Graph::decode_v2_entity(raw.as_bytes(), 2).is_err(), "{raw}");
        }
        // The generic JSON API continues to accept arbitrary nested payloads.
        let nested: Value = serde_json::from_str(r#"{"x":[1,2,{"y":3}]}"#).unwrap();
        assert_eq!(nested["x"][2]["y"], 3);
    }

    #[test]
    fn invalid_wide_array_is_rejected_at_its_first_token() {
        let mut raw = Vec::with_capacity(8 << 20);
        raw.extend_from_slice(br#"{"x":["#);
        while raw.len() < (8 << 20) - 5 {
            raw.extend_from_slice(b"0,");
        }
        raw.extend_from_slice(b"0]}");
        let error = Graph::decode_v2_entity(&raw, 2).unwrap_err();
        assert!(error.column() <= 7, "{error}");
        assert!(error.to_string().contains("scalar v2 field"));
    }
}
