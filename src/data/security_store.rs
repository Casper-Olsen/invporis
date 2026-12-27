use rusqlite::{Transaction, params};
use std::collections::HashSet;

use crate::{data::db::Db, domain::security::Security};

pub fn insert_securities(
    transaction: &Transaction,
    securities: &HashSet<Security>,
) -> Result<(), anyhow::Error> {
    let mut statement = transaction.prepare(
        "insert into securities (isin, currency, name)
             values (?1, ?2, ?3)",
    )?;

    for security in securities {
        statement.execute(params![security.isin, security.currency, security.name])?;
    }

    Ok(())
}

pub fn list_securities(db: &Db) -> Result<HashSet<Security>, anyhow::Error> {
    let mut statement = db
        .connection
        .prepare("SELECT isin, currency FROM securities")?;

    let security_iter = statement.query_map([], |row| {
        Ok(Security {
            isin: row.get(0)?,
            name: None,
            currency: row.get(1)?,
        })
    })?;

    security_iter
        .map(|security| security.map_err(anyhow::Error::from))
        .collect()
}
