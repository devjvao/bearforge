use std::{ffi::OsStr, io::ErrorKind, path::Path, sync::atomic::AtomicBool};

use super::{
    Git, GitRead, OpenDirectory, UNREADABLE_METADATA, git_path, read_config_file,
    resolve_git_pointer, standalone_config,
};

const INCLUDE_KEYS: &str = r"^(include\.path|includeif\..*\.path)$";
const ADVISORY_ROOT_KEYS: &str = r"^(include\.path|includeif\..*\.path|core\.worktree)$";
const CHECKOUT_KEYS: &str =
    r"^(include\.path|includeif\..*\.path|filter\..*\.(smudge|process|clean))$";
const UNVERIFIED_INCLUDES: &str =
    "This repository uses Git config includes. Review those settings before using this operation.";

pub(super) struct RepositoryConfig {
    pub(super) common: Vec<u8>,
    worktree: Option<Vec<u8>>,
    pub(super) bare: Option<bool>,
    pub(super) worktree_enabled: bool,
}

impl RepositoryConfig {
    pub(super) fn snapshots(&self) -> impl Iterator<Item = &[u8]> {
        std::iter::once(self.common.as_slice()).chain(self.worktree.as_deref())
    }
}

impl Git {
    /// Classify metadata at a known advisory location, either a verified
    /// checkout or a candidate in the saved bare storage folder.
    pub(crate) fn advisory_repository_at(
        &self,
        git_dir: &OpenDirectory,
        checkout: Option<&OpenDirectory>,
        read: GitRead<'_>,
    ) -> Result<bool, String> {
        let Some(config) = self.repository_config_at(git_dir, read)? else {
            return Ok(false);
        };
        self.advisory_repository_mode(git_dir, checkout, &config, read)
    }

    pub(super) fn advisory_repository_mode(
        &self,
        git_dir: &OpenDirectory,
        checkout: Option<&OpenDirectory>,
        config: &RepositoryConfig,
        read: GitRead<'_>,
    ) -> Result<bool, String> {
        let worktree = self.advisory_configured_worktree(config.snapshots(), read)?;
        let expected_bare = checkout.is_none();
        if config.bare.is_some_and(|bare| bare != expected_bare) {
            return Ok(false);
        }
        if let Some(worktree) = worktree {
            let Some(checkout) = checkout else {
                return Err("The candidate has a Git worktree setting. Its bare repository mode could not be verified.".into());
            };
            // Match the verified path lexically without opening the
            // target named by the config.
            let configured = resolve_git_pointer(&git_dir.path, &worktree)?;
            if Path::new(&git_path(&configured)?) != Path::new(&git_path(&checkout.path)?) {
                return Ok(false);
            }
        }
        read.check("config")?;
        if !git_dir.is_current() || checkout.is_some_and(|checkout| !checkout.is_current()) {
            return Err("The Git directory or checkout changed during inspection.".into());
        }
        Ok(true)
    }

    pub(super) fn advisory_configured_worktree<'a>(
        &self,
        snapshots: impl IntoIterator<Item = &'a [u8]>,
        read: GitRead<'_>,
    ) -> Result<Option<String>, String> {
        let mut worktree = None;
        for snapshot in snapshots {
            let Some(entries) = self.advisory_config(
                snapshot,
                &["--null", "--get-regexp", ADVISORY_ROOT_KEYS],
                read,
            )?
            else {
                continue;
            };
            for entry in config_entries(&entries) {
                if entry.starts_with(b"include.") || entry.starts_with(b"includeif.") {
                    return Err(UNVERIFIED_INCLUDES.into());
                }
                worktree = Some(
                    entry
                        .strip_prefix(b"core.worktree\n")
                        .and_then(|value| std::str::from_utf8(value).ok())
                        .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
                        .ok_or(UNREADABLE_METADATA)?
                        .to_owned(),
                );
            }
        }
        Ok(worktree)
    }

    pub(super) fn repository_config_at(
        &self,
        git_dir: &OpenDirectory,
        read: GitRead<'_>,
    ) -> Result<Option<RepositoryConfig>, String> {
        read.check("config")?;
        let Some(common) = standalone_config(git_dir)? else {
            return Ok(None);
        };
        self.validate_repository_format(&common, read)?;
        let mut bare = None;
        let mut worktree_enabled = false;
        if let Some(values) = self.advisory_config(
            &common,
            &[
                "--null",
                "--type=bool",
                "--get-regexp",
                r"^(core\.bare|extensions\.worktreeconfig)$",
            ],
            read,
        )? {
            for entry in config_entries(&values) {
                match entry {
                    b"core.bare\ntrue" => bare = Some(true),
                    b"core.bare\nfalse" => bare = Some(false),
                    b"extensions.worktreeconfig\ntrue" => worktree_enabled = true,
                    b"extensions.worktreeconfig\nfalse" => worktree_enabled = false,
                    _ => return Err(UNREADABLE_METADATA.into()),
                }
            }
        }

        // Git reads this file for the main worktree only when the common
        // config enables worktreeConfig. Its settings override common ones.
        let worktree = if worktree_enabled {
            match git_dir.open_regular_file(OsStr::new("config.worktree")) {
                Ok(file) => Some(read_config_file(file)?),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(_) => return Err(UNREADABLE_METADATA.into()),
            }
        } else {
            None
        };
        if let Some(worktree) = &worktree
            && let Some(value) =
                self.advisory_config(worktree, &["--type=bool", "--get", "core.bare"], read)?
        {
            bare = match value.trim_ascii_end() {
                b"true" => Some(true),
                b"false" => Some(false),
                _ => return Err(UNREADABLE_METADATA.into()),
            };
        }
        if !git_dir.is_current() {
            return Err("The Git directory path changed during inspection.".into());
        }
        Ok(Some(RepositoryConfig {
            common,
            worktree,
            bare,
            worktree_enabled,
        }))
    }

    fn validate_repository_format(&self, common: &[u8], read: GitRead<'_>) -> Result<(), String> {
        let version = self.advisory_config(
            common,
            &["--type=int", "--get", "core.repositoryformatversion"],
            read,
        )?;
        let version = match version.as_deref().map(<[u8]>::trim_ascii_end) {
            None | Some(b"0") => 0,
            Some(b"1") => 1,
            _ => return Err("The Git repository format version could not be verified.".into()),
        };
        let Some(extensions) =
            self.advisory_config(common, &["--null", "--get-regexp", r"^extensions\."], read)?
        else {
            return Ok(());
        };
        for entry in config_entries(&extensions) {
            let mut fields = entry.splitn(2, |byte| *byte == b'\n');
            let key = fields.next().unwrap_or_default();
            let value = fields.next().unwrap_or_default();
            let supported = match key {
                b"extensions.objectformat" => {
                    value == b"sha1" || (version == 1 && value == b"sha256")
                }
                b"extensions.refstorage" => {
                    value == b"files" || (version == 1 && value == b"reftable")
                }
                b"extensions.noop"
                | b"extensions.preciousobjects"
                | b"extensions.partialclone"
                | b"extensions.worktreeconfig"
                | b"extensions.relativeworktrees" => true,
                _ => false,
            };
            if !supported {
                return Err("The Git repository declares an unsupported storage extension.".into());
            }
        }
        Ok(())
    }

    pub(super) fn verified_format_extension_at(
        &self,
        git_dir: &OpenDirectory,
        key: &str,
        read: GitRead<'_>,
    ) -> Result<Option<String>, String> {
        let config = self
            .repository_config_at(git_dir, read)?
            .ok_or(UNREADABLE_METADATA)?;
        for snapshot in config.snapshots() {
            if self
                .advisory_config(
                    snapshot,
                    &["--name-only", "--get-regexp", INCLUDE_KEYS],
                    read,
                )?
                .is_some()
            {
                return Err(UNVERIFIED_INCLUDES.into());
            }
        }
        let value = self.snapshot_config_value(&config.common, key, read)?;
        let selects_nondefault_storage = !matches!(
            (key, value.as_deref()),
            (_, None)
                | ("extensions.refstorage", Some("files"))
                | ("extensions.objectformat", Some("sha1"))
        );
        // Older Git can ignore a version-one extension in a version-zero
        // repository. In that case its value cannot select the verified store.
        if selects_nondefault_storage
            && !self
                .advisory_config(
                    &config.common,
                    &["--type=int", "--get", "core.repositoryformatversion"],
                    read,
                )?
                .is_some_and(|version| version.trim_ascii_end() == b"1")
        {
            return Err(
                "The Git repository format version does not support its storage extension.".into(),
            );
        }
        Ok(value)
    }

    pub(crate) fn verified_recovery_ref_storage_at(
        &self,
        git_dir: &OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        self.verified_format_extension_at(
            git_dir,
            "extensions.refstorage",
            GitRead::advisory(cancel, None),
        )
    }

    pub(crate) fn validate_checkout_config_at(
        &self,
        git_dir: &OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let read = GitRead::advisory(cancel, None);
        let config = self
            .repository_config_at(git_dir, read)?
            .ok_or(UNREADABLE_METADATA)?;
        for snapshot in config.snapshots() {
            let Some(keys) = self.advisory_config(
                snapshot,
                &["--null", "--name-only", "--get-regexp", CHECKOUT_KEYS],
                read,
            )?
            else {
                continue;
            };
            for key in config_entries(&keys) {
                if key.starts_with(b"include") {
                    // A condition can be false in this bare repository and
                    // true in the linked worktree being created by Git.
                    return Err(UNVERIFIED_INCLUDES.into());
                }
                if !matches!(
                    key,
                    b"filter.lfs.smudge" | b"filter.lfs.process" | b"filter.lfs.clean"
                ) {
                    return Err("This repository configures an external content filter. Add worktree cannot run that filter.".into());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate_recovery_write_config_at(
        &self,
        git_dir: &OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        self.validate_checkout_config_at(git_dir, cancel)?;
        let read = GitRead::advisory(cancel, None);
        let config = self
            .repository_config_at(git_dir, read)?
            .ok_or(UNREADABLE_METADATA)?;
        if self
            .advisory_config(
                &config.common,
                &["--type=bool", "--get", "extensions.worktreeConfig"],
                read,
            )?
            .is_some_and(|value| value.trim_ascii_end() == b"true")
        {
            // A newly created worktree's optional config can appear after the
            // preflight. There is no existing file to protect against a write.
            return Err("Automatic recovery cannot protect an active per-worktree Git config. Review the original checkout or a backup separately.".into());
        }
        Ok(())
    }

    pub(super) fn snapshot_config_value(
        &self,
        snapshot: &[u8],
        key: &str,
        read: GitRead<'_>,
    ) -> Result<Option<String>, String> {
        self.advisory_config(snapshot, &["--null", "--get", key], read)?
            .map(|value| {
                value
                    .strip_suffix(&[0])
                    .and_then(|value| std::str::from_utf8(value).ok())
                    .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
                    .map(str::to_owned)
                    .ok_or_else(|| UNREADABLE_METADATA.into())
            })
            .transpose()
    }
}

pub(super) fn config_entries(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;
    use std::fs;

    #[test]
    fn batch_b_reads_only_active_main_worktree_configuration() {
        let root = tempfile::tempdir().unwrap();
        let bare = root.path().canonicalize().unwrap();
        fs::create_dir(bare.join("objects")).unwrap();
        fs::create_dir(bare.join("refs")).unwrap();
        fs::write(bare.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(bare.join("config"), b"[core]\n\tbare = true\n").unwrap();
        fs::write(
            bare.join("config.worktree"),
            b"[include]\n\tpath = unused.gitconfig\n",
        )
        .unwrap();
        let directory = storage::open_directory(&bare).unwrap();
        let git = Git::find().unwrap();
        let cancel = AtomicBool::new(false);
        git.validate_checkout_config_at(&directory, &cancel)
            .unwrap();
        assert_eq!(
            git.verified_recovery_ref_storage_at(&directory, &cancel)
                .unwrap(),
            None
        );

        fs::write(
            bare.join("config"),
            b"[core]\n\tbare = true\n[extensions]\n\tworktreeConfig = true\n",
        )
        .unwrap();
        assert_eq!(
            git.validate_checkout_config_at(&directory, &cancel)
                .unwrap_err(),
            UNVERIFIED_INCLUDES,
        );
        assert_eq!(
            git.verified_recovery_ref_storage_at(&directory, &cancel)
                .unwrap_err(),
            UNVERIFIED_INCLUDES,
        );
    }

    #[test]
    fn batch_b_rejects_an_inactive_ref_storage_extension() {
        let root = tempfile::tempdir().unwrap();
        let bare = root.path().canonicalize().unwrap();
        for name in ["objects", "refs", "reftable"] {
            fs::create_dir(bare.join(name)).unwrap();
        }
        fs::write(bare.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            bare.join("config"),
            b"[core]\n\tbare = true\n\trepositoryformatversion = 0\n[extensions]\n\trefStorage = reftable\n",
        )
        .unwrap();
        let directory = storage::open_directory(&bare).unwrap();
        let git = Git::find().unwrap();
        let cancel = AtomicBool::new(false);
        assert!(
            git.verified_recovery_ref_storage_at(&directory, &cancel)
                .is_err()
        );
    }
}
