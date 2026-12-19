pub mod expr;
use pavodb_contracts::*;

// Approximate owned JSON and map allocation cost, without serializing a row per expansion.
fn row_cost(row: &Row) -> usize {
    64 + row
        .iter()
        .map(|(k, v)| 64 + k.len() + value_cost(v))
        .sum::<usize>()
}

fn value_cost(value: &Value) -> usize {
    size_of::<Value>()
        + match value {
            Value::String(s) => s.len(),
            Value::Array(a) => a.iter().map(value_cost).sum(),
            Value::Object(m) => row_cost(m),
            _ => 0,
        }
}
