//! The registry is a disposable sidecar. TEMP projections keep prices and
//! endpoint checks indexed on the existing DB thread without a schema migration.
use super::{Contract, Rates, Registry};
use crate::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const LIMIT: u64 = 256 * 1024;

fn path(conn: &Connection) -> Option<PathBuf> {
    let path = conn.path().filter(|s| !s.is_empty())?;
    Some(PathBuf::from(format!("{path}.catalog.json")))
}

fn load(path: &Path) -> Option<Registry> {
    let file = crate::backup::private_file(path).ok()?;
    if file.metadata().ok()?.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    serde_json::from_slice::<Registry>(&bytes)
        .ok()
        .filter(|r| r.valid(chrono::Utc::now().timestamp()))
}

fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let temp = path.with_extension(format!("{}.tmp", rand::random::<u64>()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub(crate) fn initialize(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS exr_registry (document TEXT NOT NULL);
         CREATE TEMP TABLE IF NOT EXISTS exr_model_rates (
            model TEXT PRIMARY KEY, embedding INTEGER, short_input INTEGER, short_output INTEGER,
            short_cached INTEGER, long_input INTEGER, long_output INTEGER, long_cached INTEGER
         ) WITHOUT ROWID;",
    )?;
    let registry = path(conn)
        .as_deref()
        .and_then(load)
        .unwrap_or_else(Registry::bundled);
    registry.install(conn, false)
}

/// A dashboard attached to another standalone runtime has a separate SQLite
/// connection. Observe its owner's atomic publishes without starting a second
/// public refresh loop or running startup recovery on that database.
pub(crate) fn follow(conn: &Connection) -> Result<()> {
    if let Some(registry) = path(conn).as_deref().and_then(load) {
        if registry != Registry::read(conn)? {
            registry.install(conn, false)?;
        }
    }
    Ok(())
}

impl Registry {
    pub(crate) fn install(&self, conn: &Connection, persist: bool) -> Result<()> {
        let json = serde_json::to_string(self)?;
        if json.len() as u64 > LIMIT || !self.valid(chrono::Utc::now().timestamp()) {
            return Err("invalid model registry".into());
        }
        let tx = Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Deferred)?;
        tx.execute("DELETE FROM temp.exr_registry", [])?;
        tx.execute("INSERT INTO temp.exr_registry VALUES (?1)", [&json])?;
        tx.execute("DELETE FROM temp.exr_model_rates", [])?;
        {
            // A price alone never authorizes either endpoint. Unknown prices remain NULL.
            let mut statement =
                tx.prepare("INSERT INTO temp.exr_model_rates VALUES (?1,?2,?3,?4,?5,?6,?7,?8)")?;
            for id in self.models.keys().chain(
                self.prices
                    .keys()
                    .filter(|id| !self.models.contains_key(*id)),
            ) {
                let embedding = self
                    .models
                    .get(id)
                    .map(|spec| matches!(spec, Contract::Embeddings));
                // A zero output rate is specific to the embeddings table.
                // Independently refreshed sources may briefly disagree.
                let [a, b, c, d, e, f] = self
                    .prices
                    .get(id)
                    .filter(|r| embedding.is_none_or(|is_vector| is_vector == (r[1] == 0)))
                    .map(|r| r.map(Some))
                    .unwrap_or_default();
                statement.execute(params![id, embedding, a, b, c, d, e, f])?;
            }
        }
        tx.commit()?;
        if persist {
            if let Some(path) = path(conn) {
                if save(&path, json.as_bytes()).is_err() {
                    tracing::warn!(event = "model_registry_cache_write_failed");
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn rates(conn: &Connection, model: &str) -> Result<Option<Rates>> {
    Ok(conn
        .query_row(
            "SELECT short_input,short_output,short_cached,long_input,long_output,long_cached
         FROM temp.exr_model_rates WHERE model=?1 AND short_input IS NOT NULL",
            [model],
            |r| {
                Ok([
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ])
            },
        )
        .optional()?)
}

pub(crate) fn embedding(conn: &Connection, model: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM temp.exr_model_rates WHERE model=?1 AND embedding=1)",
        [model],
        |row| row.get(0),
    )?)
}
pub(crate) fn embeddings(conn: &Connection) -> Result<std::collections::BTreeSet<String>> {
    let mut stmt = conn.prepare("SELECT model FROM temp.exr_model_rates WHERE embedding=1")?;
    let ids = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

    #[test]
    fn registry_is_private_per_database_and_invalid_cache_uses_the_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("router.sqlite");
        let open = || {
            let conn = Connection::open(&db_path).unwrap();
            crate::init(&conn).unwrap();
            conn
        };
        let conn = open();
        let cache = path(&conn).unwrap();
        assert!(!cache.exists());
        let mut registry = Registry::read(&conn).unwrap();
        registry
            .models
            .insert("new-embedding".into(), Contract::Embeddings);
        registry
            .prices
            .insert("cost-only".into(), [1, 2, 1, 3, 4, 2]);
        registry
            .prices
            .insert("new-embedding".into(), [1, 2, 1, 1, 2, 1]);
        registry.install(&conn, true).unwrap();
        assert!(embedding(&conn, "new-embedding").unwrap());
        assert_eq!(rates(&conn, "new-embedding").unwrap(), None);
        assert_eq!(rates(&conn, "cost-only").unwrap(), Some([1, 2, 1, 3, 4, 2]));
        assert!(!registry.models.contains_key("cost-only"));
        assert_eq!(fs::metadata(&cache).unwrap().mode() & 0o777, 0o600);
        drop(conn);
        assert_eq!(Registry::read(&open()).unwrap(), registry);
        let other = Connection::open_in_memory().unwrap();
        crate::init(&other).unwrap();
        assert!(!embedding(&other, "new-embedding").unwrap());

        fs::set_permissions(&cache, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!embedding(&open(), "new-embedding").unwrap());
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o600)).unwrap();
        let other_file = dir.path().join("unrelated");
        fs::rename(&cache, &other_file).unwrap();
        symlink(&other_file, &cache).unwrap();
        assert!(!embedding(&open(), "new-embedding").unwrap());
        fs::remove_file(&cache).unwrap();
        registry
            .models
            .insert("../invalid".into(), Contract::Embeddings);
        fs::write(&cache, serde_json::to_vec(&registry).unwrap()).unwrap();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(Registry::read(&open()).unwrap(), Registry::bundled());
        fs::write(&cache, b"{").unwrap();
        assert_eq!(Registry::read(&open()).unwrap(), Registry::bundled());
    }
}
