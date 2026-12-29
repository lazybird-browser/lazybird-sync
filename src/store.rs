//! The SQLite database. The server cannot read the records: Lazybird encrypts each one before it sends it.

use std::path::Path;

use anyhow::Result;
use rusqlite::{
    Connection, OptionalExtension as _, ToSql, params,
    types::{Assign, FromSql, FromSqlError, FromSqlResult, ValueRef},
};
use serde::{Deserialize, Serialize};

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS accounts (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        token_hash BLOB NOT NULL UNIQUE,
        seq INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE TABLE IF NOT EXISTS records (
        account INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        collection TEXT NOT NULL,
        id TEXT NOT NULL,
        data TEXT NOT NULL,
        seq INTEGER NOT NULL,
        written_at INTEGER NOT NULL,
        PRIMARY KEY (account, collection, id)
    ) STRICT;
    CREATE UNIQUE INDEX IF NOT EXISTS records_by_seq ON records (account, seq);
    CREATE INDEX IF NOT EXISTS records_by_age ON records (collection, written_at);
";

/// The server can see this label, because history expires and bookmarks do not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Collection {
    History,
    Bookmarks,
}

impl ToSql for Collection {
    fn to_sql(&self, parameter: Assign<'_>) -> rusqlite::Result<()> {
        match self {
            Self::History => "history",
            Self::Bookmarks => "bookmarks",
        }
        .to_sql(parameter)
    }
}

impl FromSql for Collection {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "history" => Ok(Self::History),
            "bookmarks" => Ok(Self::Bookmarks),
            other => Err(FromSqlError::Other(
                format!("unknown collection '{other}'").into(),
            )),
        }
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub collection: Collection,
    pub id: String,
    /// `None` deletes the record.
    pub data: Option<String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Changes {
    pub records: Vec<Record>,
    /// Where the next pull starts.
    pub cursor: i64,
    /// The cursor of an account that has no more changes. It is less than the cursor of the client after a restore of
    /// an old backup.
    pub latest: i64,
}

#[derive(Debug, PartialEq)]
pub enum Push {
    Accepted {
        cursor: i64,
    },
    /// Another machine pushed first, so the client must pull its changes before it pushes.
    Conflict,
}

pub struct Store {
    connection: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "foreign_keys", true)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.execute_batch(SCHEMA)?;
        Ok(Self { connection })
    }

    pub fn account(&self, token_hash: &[u8]) -> Result<Option<i64>> {
        Ok(self
            .connection
            .prepare_cached("SELECT id FROM accounts WHERE token_hash = ?")?
            .query_row([token_hash], |row| row.get(0))
            .optional()?)
    }

    pub fn create_account(&self, token_hash: &[u8]) -> Result<()> {
        self.connection.execute(
            "INSERT INTO accounts (token_hash) VALUES (?) ON CONFLICT DO NOTHING",
            [token_hash],
        )?;
        Ok(())
    }

    pub fn delete_account(&self, account: i64) -> Result<()> {
        self.connection
            .execute("DELETE FROM accounts WHERE id = ?", [account])?;
        Ok(())
    }

    pub fn changes(&self, account: i64, since: i64, limit: usize) -> Result<Changes> {
        let latest = self.connection.query_row(
            "SELECT seq FROM accounts WHERE id = ?",
            [account],
            |row| row.get(0),
        )?;
        let mut statement = self.connection.prepare_cached(
            "SELECT collection, id, data, seq FROM records WHERE account = ? AND seq > ? ORDER BY seq LIMIT ?",
        )?;
        let mut rows = statement.query(params![account, since, limit as i64])?;
        let mut records = Vec::new();
        let mut cursor = latest;
        while let Some(row) = rows.next()? {
            records.push(Record {
                collection: row.get(0)?,
                id: row.get(1)?,
                data: Some(row.get(2)?),
            });
            if records.len() == limit {
                cursor = row.get(3)?;
            }
        }
        Ok(Changes {
            records,
            cursor,
            latest,
        })
    }

    /// Writes all the records or none. The client must know every earlier change, so it can never write over a change
    /// that it did not see.
    pub fn push(
        &mut self,
        account: i64,
        cursor: i64,
        records: &[Record],
        now: i64,
    ) -> Result<Push> {
        // An immediate transaction takes the write lock before it reads the cursor.
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut seq: i64 =
            transaction.query_row("SELECT seq FROM accounts WHERE id = ?", [account], |row| {
                row.get(0)
            })?;
        if seq != cursor {
            return Ok(Push::Conflict);
        }
        for record in records {
            seq += 1;
            match &record.data {
                Some(data) => transaction
                    .prepare_cached(
                        "INSERT INTO records (account, collection, id, data, seq, written_at)
                         VALUES (?, ?, ?, ?, ?, ?)
                         ON CONFLICT DO UPDATE
                         SET data = excluded.data, seq = excluded.seq, written_at = excluded.written_at",
                    )?
                    .execute(params![
                        account,
                        record.collection,
                        record.id,
                        data,
                        seq,
                        now
                    ])?,
                None => transaction
                    .prepare_cached(
                        "DELETE FROM records WHERE account = ? AND collection = ? AND id = ?",
                    )?
                    .execute(params![account, record.collection, record.id])?,
            };
        }
        transaction.execute(
            "UPDATE accounts SET seq = ? WHERE id = ?",
            params![seq, account],
        )?;
        transaction.commit()?;
        Ok(Push::Accepted { cursor: seq })
    }

    /// Returns how many records it deleted. Bookmarks never expire.
    pub fn expire_history(&self, written_before: i64) -> Result<usize> {
        Ok(self.connection.execute(
            "DELETE FROM records WHERE collection = ? AND written_at < ?",
            params![Collection::History, written_before],
        )?)
    }

    /// Writes a complete copy of the database, also while the server runs. It fails if the file exists.
    pub fn backup(&self, to: &Path) -> Result<()> {
        let to = to
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("the path of the backup is not UTF-8"))?;
        self.connection.execute("VACUUM INTO ?", [to])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collections_survive_the_database_and_unknown_ones_fail() {
        let connection = Connection::open_in_memory().unwrap();
        for collection in [Collection::History, Collection::Bookmarks] {
            let read: Collection = connection
                .query_row("SELECT ?", [collection], |row| row.get(0))
                .unwrap();
            assert_eq!(read, collection);
        }
        let unknown = connection.query_row("SELECT 'tabs'", [], |row| row.get::<_, Collection>(0));
        assert!(unknown.is_err());
    }
}
