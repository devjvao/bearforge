use super::Git;
pub(super) use crate::storage::names::case_sensitive;
use std::{path::Path, sync::atomic::AtomicBool};

impl Git {
    pub(super) fn branch_name_conflicts(
        &self,
        bare: &Path,
        requested: &str,
        other: &str,
        reftable: &mut Option<bool>,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let mut directory = bare.to_owned();
        let mut requested = requested.split('/');
        let mut other = other.split('/');
        loop {
            let (Some(a), Some(b)) = (requested.next(), other.next()) else {
                // Git forbids an exact directory/file ref conflict on all backends.
                return Ok(true);
            };
            if a == b {
                directory.push(a);
                continue;
            }
            if a.to_lowercase() != b.to_lowercase() {
                return Ok(false);
            }
            if reftable.is_none() {
                // Older files-only Git returns the unknown option unchanged.
                *reftable = Some(
                    self.inspect_clone_cancellable(
                        bare,
                        &["rev-parse", "--show-ref-format"],
                        cancel,
                    )?
                    .trim_ascii_end()
                        == b"reftable",
                );
            }
            if *reftable == Some(true) {
                return Ok(false);
            }
            // A files ref must keep the reviewed spelling at every path
            // component, including directories shared with sibling branches.
            return Ok(case_sensitive(&directory) != Some(true));
        }
    }
}
