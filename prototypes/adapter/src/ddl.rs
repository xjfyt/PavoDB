//! 把受限的强类型建表声明翻译为单条 Relate 图类型变更。
//! 所有名称必须通过标识符验证。绝不拼接用户原始属性表达式。
use super::{Failure, Result};

fn ident(word: &str) -> Result<&str> {
    let raw = word
        .strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .unwrap_or(word);
    if raw.is_empty() || !raw.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return Err(Failure(
            "unsupported",
            "expected simple DDL identifier".into(),
        ));
    }
    Ok(raw)
}

fn malformed() -> Failure {
    Failure(
        "unsupported",
        "expected typed node with one primary key or one endpoint pair".into(),
    )
}

pub fn translate(input: &str) -> Result<String> {
    let query = input
        .trim()
        .strip_suffix(';')
        .unwrap_or(input.trim())
        .trim();
    let Some((head, tail)) = query.split_once('(') else {
        return Ok(query.to_owned());
    };
    let parts = head.split_whitespace().collect::<Vec<_>>();
    let [create, kind, table, name] = parts.as_slice() else {
        return Ok(query.to_owned());
    };
    let node = kind.eq_ignore_ascii_case("NODE");
    if !create.eq_ignore_ascii_case("CREATE")
        || !table.eq_ignore_ascii_case("TABLE")
        || (!node && !kind.eq_ignore_ascii_case("REL"))
    {
        return Ok(query.to_owned());
    }
    let name = ident(name)?;
    let mut fields = Vec::new();
    let mut key = None;
    let mut pair = None;
    for spec in tail.strip_suffix(')').ok_or_else(malformed)?.split(',') {
        let spec = spec.trim();
        if let Some((prefix, rest)) = spec.split_once('(') {
            if !node
                || key.is_some()
                || !prefix
                    .split_whitespace()
                    .map(str::to_ascii_uppercase)
                    .eq(["PRIMARY", "KEY"])
            {
                return Err(malformed());
            }
            key = Some(ident(rest.strip_suffix(')').ok_or_else(malformed)?.trim())?);
            continue;
        }
        let tokens = spec.split_whitespace().collect::<Vec<_>>();
        let (column, data_type) = match tokens.as_slice() {
            [from, src, to, dst]
                if !node
                    && from.eq_ignore_ascii_case("FROM")
                    && to.eq_ignore_ascii_case("TO")
                    && pair.is_none() =>
            {
                pair = Some((ident(src)?, ident(dst)?));
                continue;
            }
            [col, ty, primary, k]
                if node
                    && primary.eq_ignore_ascii_case("PRIMARY")
                    && k.eq_ignore_ascii_case("KEY")
                    && key.is_none() =>
            {
                key = Some(ident(col)?);
                (ident(col)?, ty)
            }
            [col, ty] => (ident(col)?, ty),
            _ => return Err(malformed()),
        };
        let ty = match data_type.to_ascii_uppercase().as_str() {
            "INT64" => "INTEGER",
            "DOUBLE" => "FLOAT",
            "STRING" => "STRING",
            "BOOL" | "BOOLEAN" => "BOOLEAN",
            _ => return Err(Failure("unsupported", format!("column type {data_type}"))),
        };
        if fields.iter().any(|(n, _)| *n == column) {
            return Err(Failure("bind", "duplicate column".into()));
        }
        fields.push((column, ty));
    }
    if node && !fields.iter().any(|(n, _)| Some(*n) == key) {
        return Err(malformed());
    }
    let fields = fields
        .into_iter()
        .map(|(col, ty)| {
            let suffix = if Some(col) == key { " IS KEY" } else { "" };
            format!("`{col}` :: {ty}{suffix}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let props = if fields.is_empty() {
        String::new()
    } else {
        format!(" {{{fields}}}")
    };
    let element = if node {
        format!("(:`{name}` =>{props})")
    } else {
        let (src, dst) = pair.ok_or_else(malformed)?;
        format!("(:`{src}`)-[:`{name}` =>{props}]->(:`{dst}`)")
    };
    Ok(format!("ALTER CURRENT GRAPH TYPE ADD {{ {element} }}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_ambiguous_or_untranslatable_declarations() {
        for statement in [
            "CREATE NODE TABLE V(id INT64)",
            "CREATE NODE TABLE V(id INT64, PRIMARY KEY(no))",
            "CREATE NODE TABLE V(id INT64, id INT64, PRIMARY KEY(id))",
            "CREATE NODE TABLE V(id UINT64 PRIMARY KEY)",
            "CREATE REL TABLE R(FROM V TO V, FROM V TO W)",
            "CREATE REL TABLE R(FROM V TO V); MATCH (n)",
        ] {
            assert!(translate(statement).is_err(), "{statement}");
        }
    }
}
