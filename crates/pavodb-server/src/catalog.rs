//! The knowledge ledger contains historical evidence and its own ACL. Plain
//! Cypher endpoints must never expose it, including a partial bootstrap.
use pavodb::{Error, Params, Result, Session, Value};

pub fn ordinary(session: &mut Session) -> Result<()> {
    let tables = session.execute("CALL show_tables()", Params::new())?;
    let refused = || Error::new("forbidden", "dedicated or unrecognized catalog");
    let index = tables
        .columns
        .iter()
        .position(|c| c == "name")
        .ok_or_else(refused)?;
    for row in tables.rows {
        let name = row.get(index).and_then(Value::as_str).ok_or_else(refused)?;
        if name.eq_ignore_ascii_case("PavoKnowledgeMeta")
            || name.eq_ignore_ascii_case("PavoKnowledgeCommit")
        {
            return Err(refused());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pavodb::Database;

    #[test]
    fn any_ledger_table_blocks_ordinary_access_even_before_commit() {
        for name in [
            "PavoKnowledgeMeta",
            "PavoKnowledgeCommit",
            "pAvOkNoWlEdGeMeTa",
        ] {
            let db = Database::memory();
            let mut s = db.session();
            ordinary(&mut s).unwrap();
            s.begin(false).unwrap();
            s.execute(
                &format!("CREATE NODE TABLE {name}(id INT64 PRIMARY KEY)"),
                Params::new(),
            )
            .unwrap();
            assert_eq!(ordinary(&mut s).unwrap_err().stage, "forbidden");
            ordinary(&mut db.session()).unwrap();
            s.commit().unwrap();
            assert_eq!(ordinary(&mut db.session()).unwrap_err().stage, "forbidden");
        }
    }
}
