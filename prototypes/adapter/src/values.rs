//! 共享 JSONL 能表达的类型子集。拒绝会丢失精度或身份信息的值。
use super::{Failure, Json, Result, json};
use relate::{Node, PropertyMap, Relationship, Value};

fn properties(props: &PropertyMap, mut out: Json) -> Result<Json> {
    for (name, value) in props.iter() {
        if out.get(name).is_some() {
            return Err(Failure("unsupported", "reserved entity field".into()));
        }
        out[name] = encode(value)?;
    }
    Ok(out)
}

fn node(n: &Node) -> Result<Json> {
    let [label] = n.labels.as_slice() else {
        return Err(Failure(
            "unsupported",
            "expected exactly one node label".into(),
        ));
    };
    properties(&n.properties, json!({"_id":n.id,"_label":label}))
}

fn edge(r: &Relationship) -> Result<Json> {
    properties(
        &r.properties,
        json!({"_id":r.id,"_label":r.rel_type,"_src":r.start,"_dst":r.end}),
    )
}

pub fn row(values: &[Value]) -> Result<Json> {
    values
        .iter()
        .map(encode)
        .collect::<Result<Vec<_>>>()
        .map(Json::Array)
}

fn encode(value: &Value) -> Result<Json> {
    Ok(match value {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(n) => json!(n),
        Value::Float(f) if f.is_finite() => json!(f),
        Value::String(s) => Json::String(s.to_string()),
        Value::List(items) => row(items)?,
        Value::Map(map) => {
            let mut obj = json!({});
            for (name, cell) in map.iter() {
                obj[name] = encode(cell)?;
            }
            obj
        }
        Value::Node(n) => node(n)?,
        Value::Relationship(r) => edge(r)?,
        Value::Path(path) => {
            let nodes = path.nodes.iter().map(node).collect::<Result<Vec<_>>>()?;
            let rels = path.rels.iter().map(edge).collect::<Result<Vec<_>>>()?;
            json!({"nodes":nodes,"relationships":rels})
        }
        _ => {
            return Err(Failure(
                "unsupported",
                "value outside lossless JSONL subset".into(),
            ));
        }
    })
}
