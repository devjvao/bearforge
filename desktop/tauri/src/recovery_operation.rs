use std::{
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{WorkspaceError, state::valid_uuid, storage};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryOperationKind {
    Relocate,
    Recreate,
    Release,
    Remove,
}

impl RecoveryOperationKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Relocate => "relocate-",
            Self::Recreate => "recreate-",
            Self::Release => "release-",
            Self::Remove => "remove-",
        }
    }

    fn id(self, filename: &str) -> Option<&str> {
        filename
            .strip_prefix(self.prefix())?
            .strip_suffix(".json")
            .filter(|id| valid_uuid(id))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryOperation {
    pub id: String,
    pub kind: RecoveryOperationKind,
    pub workspace_id: Option<String>,
    pub repository_id: Option<String>,
    pub destination: Option<PathBuf>,
    pub detail: String,
    pub can_resume: bool,
}

pub(crate) fn operation_filename(filename: &str) -> bool {
    [
        RecoveryOperationKind::Relocate,
        RecoveryOperationKind::Recreate,
        RecoveryOperationKind::Release,
        RecoveryOperationKind::Remove,
    ]
    .into_iter()
    .any(|kind| kind.id(filename).is_some())
}

pub(crate) fn fingerprint(bytes: &[u8]) -> String {
    digest_hex(&Sha256::digest(bytes))
}

pub(crate) fn digest_hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(64);
    for byte in bytes {
        write!(&mut output, "{byte:02x}").expect("writing to a string cannot fail");
    }
    output
}

pub(crate) fn pending_ids(
    data: &Path,
    kind: RecoveryOperationKind,
) -> Result<Vec<String>, WorkspaceError> {
    let pending = data.join("operations/pending");
    let error = |error: io::Error| {
        WorkspaceError::new(
            "operation_io",
            format!("Could not inspect recovery records ({error})."),
        )
    };
    match storage::check_directory_chain(&pending) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(cause) => return Err(error(cause)),
    }
    let mut ids = Vec::new();
    for entry in fs::read_dir(pending).map_err(error)? {
        let name = entry.map_err(error)?.file_name();
        if let Some(id) = name.to_str().and_then(|filename| kind.id(filename)) {
            ids.push(id.to_owned());
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_record_names_are_distinct_from_unknown_pending_files() {
        let id = "108a86e4-d6a4-45f0-9d1a-d526f2cb7e09";
        assert!(operation_filename(&format!("relocate-{id}.json")));
        assert!(operation_filename(&format!("recreate-{id}.json")));
        assert!(operation_filename(&format!("remove-{id}.json")));
        assert!(!operation_filename("recreate-foreign.json"));
        assert!(!operation_filename(&format!("add-{id}.json")));
        assert_eq!(
            fingerprint(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
