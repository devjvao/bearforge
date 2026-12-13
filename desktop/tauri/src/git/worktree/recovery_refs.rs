use std::{collections::BTreeSet, ffi::OsStr, fs::File, io, path::Path, sync::atomic::AtomicBool};

use crate::storage::{self, OpenDirectory};

use super::Git;

const UNVERIFIED: &str =
    "Could not verify the files backing the saved branch and its registrations.";

impl Git {
    pub(crate) fn same_recovery_path(
        registered: &Path,
        parent: &OpenDirectory,
        leaf: &OsStr,
    ) -> Result<bool, String> {
        const UNVERIFIED_PATH: &str = "Could not verify the existing Git registration path.";
        let registered = super::super::advisory::normalized_worktree_path(registered)?;
        let (Some(registered_parent), Some(registered_leaf)) =
            (registered.parent(), registered.file_name())
        else {
            return Ok(false);
        };
        let other = match storage::open_directory(registered_parent) {
            Ok(other) => other,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(UNVERIFIED_PATH.into()),
        };
        if !parent.is_current() || !other.is_current() {
            return Err(UNVERIFIED_PATH.into());
        }
        if other.identity != parent.identity {
            return Ok(false);
        }
        if registered_leaf == leaf {
            return Ok(true);
        }
        if super::ref_case::case_sensitive(&parent.path) == Some(true) {
            return Ok(false);
        }
        Ok(leaf_case_equal(registered_leaf, leaf))
    }

    pub(crate) fn recovery_branch_reservations<'a>(
        &self,
        bare: &OpenDirectory,
        branch: &str,
        registrations: impl Iterator<Item = &'a str>,
        cancel: &AtomicBool,
    ) -> Result<BTreeSet<&'a str>, String> {
        let mut candidates: BTreeSet<_> = registrations.collect();
        let mut reserved = BTreeSet::new();
        if let Some(exact) = candidates.take(branch) {
            reserved.insert(exact);
        }
        if candidates.is_empty() {
            return Ok(reserved);
        }
        match self
            .verified_recovery_ref_storage_at(bare, cancel)?
            .as_deref()
        {
            Some("reftable") => return Ok(reserved),
            None | Some("files") => {}
            Some(_) => {
                return Err("The saved repository uses an unrecognized ref storage format.".into());
            }
        }

        let Some(heads) = open_optional(|| {
            bare.open_child(OsStr::new("refs"))
                .and_then(|refs| refs.open_child(OsStr::new("heads")))
        })?
        else {
            return Ok(reserved);
        };
        let Some(expected) = open_optional(|| open_loose_ref(&heads, branch))? else {
            // Packed refs are matched by their exact names. There is no loose
            // file at the saved branch's path that another name can resolve to.
            return Ok(reserved);
        };
        let expected_id = storage::opened_file_identity(&expected).map_err(|_| UNVERIFIED)?;
        for other in candidates {
            Self::check_read_cancel(cancel)?;
            let Some(candidate) = open_optional(|| open_loose_ref(&heads, other))? else {
                continue;
            };
            if storage::opened_file_identity(&candidate).map_err(|_| UNVERIFIED)? == expected_id
                && !(has_exact_spelling(&heads, branch).map_err(|_| UNVERIFIED)?
                    && has_exact_spelling(&heads, other).map_err(|_| UNVERIFIED)?)
            {
                reserved.insert(other);
            }
        }
        if !bare.is_current() || !heads.is_current() {
            return Err(UNVERIFIED.into());
        }
        Ok(reserved)
    }
}

#[cfg(windows)]
fn leaf_case_equal(first: &OsStr, second: &OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

    let first: Vec<_> = first.encode_wide().collect();
    let second: Vec<_> = second.encode_wide().collect();
    // Both buffers are live UTF-16 arrays of the provided lengths.
    let result = unsafe {
        CompareStringOrdinal(
            first.as_ptr(),
            first.len() as i32,
            second.as_ptr(),
            second.len() as i32,
            1,
        )
    };
    result == CSTR_EQUAL
}

#[cfg(not(windows))]
fn leaf_case_equal(first: &OsStr, second: &OsStr) -> bool {
    first.to_string_lossy().to_lowercase() == second.to_string_lossy().to_lowercase()
}

fn open_optional<T>(open: impl FnOnce() -> io::Result<T>) -> Result<Option<T>, String> {
    match open() {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(UNVERIFIED.into()),
    }
}

fn open_loose_ref(heads: &OpenDirectory, branch: &str) -> io::Result<File> {
    let mut directory = None;
    let mut components = branch.rsplit('/');
    let leaf = OsStr::new(components.next().unwrap_or_default());
    for component in components.rev() {
        let current = directory.as_ref().unwrap_or(heads);
        directory = Some(current.open_child(OsStr::new(component))?);
    }
    directory.as_ref().unwrap_or(heads).open_regular_file(leaf)
}

fn has_exact_spelling(heads: &OpenDirectory, branch: &str) -> io::Result<bool> {
    // Names that can be enumerated independently occupy distinct ref entries,
    // even if someone hard-linked their current file contents.
    let mut directory = None;
    let mut names = branch.split('/').peekable();
    while let Some(component) = names.next() {
        let current = directory.as_ref().unwrap_or(heads);
        let name = OsStr::new(component);
        if !contains_exact_name(current, name)? {
            return Ok(false);
        }
        if names.peek().is_some() {
            directory = Some(current.open_child(name)?);
        }
    }
    Ok(true)
}

fn contains_exact_name(directory: &OpenDirectory, name: &OsStr) -> io::Result<bool> {
    #[cfg(unix)]
    for entry in rustix::fs::Dir::read_from(directory.handle())? {
        if entry?.file_name().to_bytes() == name.as_encoded_bytes() {
            return Ok(true);
        }
    }
    #[cfg(windows)]
    for entry in std::fs::read_dir(&directory.path)? {
        if entry?.file_name() == name {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_missing_checkout_matches_an_alias_of_its_verified_parent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let selected = root.join("Ä-workspace");
        std::fs::create_dir(&selected).unwrap();
        let parent = storage::open_directory(&selected).unwrap();
        let alias = root.join("ä-workspace");
        let branches_share_parent = storage::open_directory(&alias).is_ok();
        assert_eq!(
            Git::same_recovery_path(&alias.join("API"), &parent, OsStr::new("api")).unwrap(),
            branches_share_parent,
        );
        assert!(!selected.join("api").exists());
    }
}
