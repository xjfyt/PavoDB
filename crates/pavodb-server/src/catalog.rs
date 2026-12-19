//! The knowledge ledger contains historical evidence and its own ACL. Plain
//! Cypher endpoints must never expose it, including a partial bootstrap.
use pavodb::{Result, Session};

pub fn ordinary(session: &mut Session) -> Result<()> {
    session.require_ordinary_catalog()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pavodb::{Database, Params};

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
