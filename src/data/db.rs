use rusqlite::{Connection, Result};
use std::fs;

use crate::path::data_directory;

pub struct Db {
    pub connection: Connection,
}

#[derive(Clone, Copy)]
pub enum DbLocation {
    Persisted,
    #[cfg(test)]
    InMemory,
}

impl Db {
    pub fn open(location: DbLocation) -> Result<Self, anyhow::Error> {
        let connection = match location {
            DbLocation::Persisted => {
                let data_dir = data_directory()?;
                fs::create_dir_all(&data_dir)?;

                let db_path = data_dir.join("invporis.db");

                // If a database does not exist at the path, one is created.
                Connection::open(&db_path)?
            }
            #[cfg(test)]
            DbLocation::InMemory => Connection::open_in_memory()?,
        };

        Ok(Self { connection })
    }
}
