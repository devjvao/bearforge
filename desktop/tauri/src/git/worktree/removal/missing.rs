//! Verify an unlinked worktree without opening its working files or refreshing
//! its real index. Only a registration with no unprotected history may leave
//! Git's worktrees directory.
use super::*;
use crate::{
    git::{
        advisory::backup_checkout_registration_path, worktree::open_bare_registration_directory,
    },
    recovery_operation::fingerprint,
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissingRegistration {
    pub(crate) admin_name: String,
    pub(crate) admin: DirectoryIdentity,
    pub(crate) worktrees: DirectoryIdentity,
    index: String,
}

impl Git {
    pub(crate) fn missing_registration(
        &self,
        bare: &OpenDirectory,
        workspace: &OpenDirectory,
        repository: &str,
        branch: &str,
        head: &str,
        cancel: &AtomicBool,
    ) -> Result<MissingRegistration, String> {
        self.validate_checkout_config_at(bare, cancel)?;
        verify_local_objects(bare)?;
        if self
            .verified_recovery_ref_storage_at(bare, cancel)?
            .as_deref()
            == Some("reftable")
        {
            return Err("Cannot verify private reftable history. Restore the original checkout before releasing it.".into());
        }
        if self
            .recovery_local_branch_tip(&bare.path, branch, cancel)?
            .as_deref()
            != Some(head)
        {
            return Err(CHANGED.into());
        }
        self.verify_backup_reachable_objects(bare, head, cancel)?;
        let mut target = None;
        let mut branches = Vec::new();
        for row in self.recovery_registrations(&bare.path, cancel)? {
            if !Self::same_recovery_path(&row.path, workspace, repository.as_ref())? {
                branches.extend(row.branch);
                continue;
            }
            if target.is_some()
                || (row.incomplete && !row.stale)
                || row.locked
                || row.branch.as_deref() != Some(branch)
                || row.head.as_deref() != Some(head)
            {
                return Err(CHANGED.into());
            }
            target = Some(row);
        }
        if target.is_none()
            || !self
                .recovery_branch_reservations(
                    bare,
                    branch,
                    branches.iter().map(String::as_str),
                    cancel,
                )?
                .is_empty()
            || self.recovery_branch_reserved_by_operation(bare, branch, cancel)?
        {
            return Err(CHANGED.into());
        }
        let mut found = None;
        let worktrees = open_bare_registration_directory(bare, cancel, |admin| {
            let path = backup_checkout_registration_path(admin)?;
            if !Self::same_recovery_path(&path, workspace, repository.as_ref())? {
                return Ok(());
            }
            if found.is_some()
                || admin.has_entry(OsStr::new("locked")).map_err(|_| PRIVATE)?
                || !exact_line(admin, "commondir", "../..")?
                || !exact_line(admin, "HEAD", &format!("ref: refs/heads/{branch}"))?
            {
                return Err(CHANGED.into());
            }
            let index = self.verify_missing_index(bare, admin, head, cancel)?;
            self.verify_private_history(bare, admin, head, cancel)?;
            admin.verify_location().map_err(|_| CHANGED)?;
            let name = admin
                .path
                .file_name()
                .and_then(OsStr::to_str)
                .ok_or(INCOMPLETE)?;
            found = Some((name.to_owned(), admin.identity.clone(), index));
            Ok(())
        })?
        .ok_or(CHANGED)?;
        let (admin_name, admin, index) = found.ok_or(CHANGED)?;
        Ok(MissingRegistration {
            admin_name,
            admin,
            worktrees: worktrees.identity,
            index,
        })
    }

    fn verify_missing_index(
        &self,
        bare: &OpenDirectory,
        admin: &OpenDirectory,
        head: &str,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        let real = admin
            .open_regular_file(OsStr::new("index"))
            .map_err(|_| INCOMPLETE)?;
        let (scratch, entries) =
            self.read_backup_index(bare, real, GitRead::preflight(cancel), true)?;
        if entries.len() as u64 > OUTPUT_LIMIT
            || entries
                .split(|c| *c == 0)
                .any(|line| line.starts_with(b"160000 ") || line.starts_with(b"040000 "))
        {
            return Err("The missing checkout has a large, sparse or submodule index. Restore it for inspection.".into());
        }
        let probe = |index: &str, args: &[&str]| -> Result<Vec<u8>, String> {
            let mut command = self.recovery_read_command(&bare.path)?;
            safe_settings(&mut command);
            command
                .env("GIT_INDEX_FILE", scratch.path().join(index))
                .args(args)
                .stderr(Stdio::piped());
            let result = Self::read_command_output_cancellable(command, args[0], cancel)?;
            if !result.status.success() || !result.stderr.is_empty() {
                return Err(
                    "Could not compare the missing checkout's index with its saved branch.".into(),
                );
            }
            Ok(result.stdout)
        };
        probe("fresh", &["read-tree", head])?;
        if probe(
            "fresh",
            &["ls-files", "--cached", "--sparse", "-z", "--stage"],
        )? != entries
            || !probe("index", &["ls-files", "--resolve-undo", "-z"])?.is_empty()
        {
            return Err("The missing checkout retains staged changes or conflict stages. Restore it to recover the index first.".into());
        }
        Ok(fingerprint(
            &fs::read(scratch.path().join("index")).map_err(|_| INCOMPLETE)?,
        ))
    }

    pub(crate) fn verify_released_registration(
        &self,
        bare: &OpenDirectory,
        workspace: &OpenDirectory,
        repository: &str,
        branch: &str,
        head: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        if self
            .recovery_local_branch_tip(&bare.path, branch, cancel)?
            .as_deref()
            != Some(head)
        {
            return Err(CHANGED.into());
        }
        let rows = self.recovery_registrations(&bare.path, cancel)?;
        for row in &rows {
            if Self::same_recovery_path(&row.path, workspace, repository.as_ref())? {
                return Err(CHANGED.into());
            }
        }
        if !self
            .recovery_branch_reservations(
                bare,
                branch,
                rows.iter().filter_map(|row| row.branch.as_deref()),
                cancel,
            )?
            .is_empty()
            || self.recovery_branch_reserved_by_operation(bare, branch, cancel)?
        {
            return Err(CHANGED.into());
        }
        Ok(())
    }
}

fn exact_line(admin: &OpenDirectory, name: &str, expected: &str) -> Result<bool, String> {
    let bytes = metadata_bytes(admin, OsStr::new(name))?;
    let line = std::str::from_utf8(&bytes).map_err(|_| INCOMPLETE)?;
    Ok(crate::git::strip_line_end(line) == expected)
}
