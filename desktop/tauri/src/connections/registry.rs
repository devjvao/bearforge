use super::*;
use crate::{
    state::{Registry, RegistryLock},
    storage,
};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Write},
};
use tempfile::NamedTempFile;

const LIMIT: u64 = 2 * 1024 * 1024;
const BAD: &str = "Invalid saved connection metadata.";
const IO: &str = "Could not access the connection registry.";
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Saved {
    pub connection: Connection,
    pub(super) grants: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) revocations: BTreeMap<String, u64>,
}
impl Saved {
    pub(crate) fn revocation(&self, url: &str) -> u64 {
        self.revocations.get(url).copied().unwrap_or(0)
    }
    pub(crate) fn binding(&self, url: &str) -> Option<GitGrantBinding> {
        self.grants.get(url).map(|id| GitGrantBinding {
            connection_id: self.connection.id.clone(),
            grant_id: id.clone(),
        })
    }
    pub fn view(&self) -> Connection {
        let mut c = self.connection.clone();
        c.git_repositories = self.grants.keys().cloned().collect();
        c
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Database {
    version: u8,
    pub saved: BTreeMap<String, Saved>,
    pub cleanup: BTreeSet<String>,
}
fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| v.to_string() == id)
}
impl Database {
    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(BAD.into());
        }
        for (key, s) in &self.saved {
            let c = &s.connection;
            c.validate()?;
            if !valid_id(key)
                || c.id != *key
                || !label(&c.account, 255)
                || s.revocations
                    .iter()
                    .any(|(u, epoch)| *epoch == 0 || c.repository(u).is_err())
                || s.grants
                    .iter()
                    .any(|(u, id)| !valid_id(id) || c.repository(u).is_err())
            {
                return Err(BAD.into());
            }
        }
        if self
            .cleanup
            .iter()
            .any(|id| !valid_id(id) || self.saved.contains_key(id))
        {
            return Err(BAD.into());
        }
        Ok(())
    }
}
impl ConnectionStore {
    pub(super) fn read(&self) -> Result<Database, String> {
        match storage::check_directory_chain(&self.dir) {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Database {
                    version: 1,
                    saved: BTreeMap::new(),
                    cleanup: BTreeSet::new(),
                });
            }
            Err(_) => return Err(IO.into()),
        }
        let path = self.dir.join("connections.json");
        match fs::symlink_metadata(&path) {
            Ok(m) => storage::require_regular_file(&m).map_err(|_| IO)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Database {
                    version: 1,
                    saved: BTreeMap::new(),
                    cleanup: BTreeSet::new(),
                });
            }
            Err(_) => return Err(IO.into()),
        }
        let mut opts = OpenOptions::new();
        opts.read(true);
        storage::protect_against_reparse(&mut opts);
        let f = opts.open(path).map_err(|_| IO)?;
        storage::require_regular_file(&f.metadata().map_err(|_| IO)?).map_err(|_| IO)?;
        let mut bytes = Vec::new();
        f.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|_| IO)?;
        if bytes.len() as u64 > LIMIT {
            return Err(BAD.into());
        }
        let db: Database = serde_json::from_slice(&bytes).map_err(|_| BAD)?;
        db.validate()?;
        Ok(db)
    }
    pub(super) fn lock(&self) -> Result<(RegistryLock, Database), String> {
        if let Err(e) = storage::check_directory_chain(&self.dir)
            && e.kind() != ErrorKind::NotFound
        {
            return Err(IO.into());
        }
        let lock = Registry::lock(&self.dir).map_err(|e| e.to_string())?;
        let mut db = self.read()?;
        db.cleanup.retain(|id| secret::delete(id).is_err());
        Ok((lock, db))
    }
    pub(super) fn publish(&self, db: &Database) -> Result<(), String> {
        db.validate()?;
        let data = serde_json::to_vec(db).map_err(|_| BAD)?;
        if data.len() as u64 > LIMIT {
            return Err("Connection registry is full.".into());
        }
        storage::check_directory_chain(&self.dir).map_err(|_| IO)?;
        let mut tmp = NamedTempFile::new_in(&self.dir).map_err(|_| IO)?;
        tmp.write_all(&data)
            .and_then(|_| tmp.as_file().sync_all())
            .map_err(|_| IO)?;
        tmp.persist(self.dir.join("connections.json"))
            .map_err(|_| IO)?;
        #[cfg(unix)]
        fs::File::open(&self.dir)
            .and_then(|f| f.sync_all())
            .map_err(|_| IO)?;
        Ok(())
    }
}
