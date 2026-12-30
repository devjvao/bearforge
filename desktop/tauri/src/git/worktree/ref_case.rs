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
            if a.is_ascii() && b.is_ascii() && !a.eq_ignore_ascii_case(b)
                || !crate::storage::names::equivalent_child_name(a.as_ref(), b.as_ref(), false)
            {
                return Ok(false);
            }
            if reftable.is_none() {
                let root = crate::storage::open_directory(bare)
                    .map_err(|_| "Could not verify the ref storage directory.")?;
                *reftable = Some(
                    match self
                        .verified_recovery_ref_storage_at(&root, cancel)?
                        .as_deref()
                    {
                        Some("reftable") => true,
                        None | Some("files") => false,
                        Some(_) => return Err("Could not verify the ref storage format.".into()),
                    },
                );
            }
            if *reftable == Some(true) {
                return Ok(false);
            }
            // A files ref must keep the reviewed spelling at every path
            // component, including directories shared with sibling branches.
            return Ok(crate::storage::names::equivalent_child_name(
                a.as_ref(),
                b.as_ref(),
                case_sensitive(&directory) == Some(true),
            ));
        }
    }
}
