use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
};

use crate::storage;

use super::{Git, RemoteUrl, local_clone::git_path, read_output, strip_line_end};

const METADATA_LIMIT: u64 = 16 * 1024;
const UNREADABLE_METADATA: &str = "Could not verify the local Git metadata.";

impl Git {
    pub(crate) fn same_advisory_path(first: &Path, second: &Path) -> Result<bool, String> {
        Ok(storage::paths_equal(
            Path::new(&git_path(first)?),
            Path::new(&git_path(second)?),
        ))
    }

    pub(crate) fn is_standalone_repository(
        &self,
        git_dir: &Path,
        bare: bool,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        match fs::symlink_metadata(git_dir.join("commondir")) {
            Ok(_) => return Err("The Git directory redirects its common metadata.".into()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(UNREADABLE_METADATA.into()),
        }
        for name in ["HEAD", "config"] {
            match fs::symlink_metadata(git_dir.join(name)) {
                Ok(metadata) => {
                    storage::require_regular_file(&metadata).map_err(|_| UNREADABLE_METADATA)?
                }
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
                Err(_) => return Err(UNREADABLE_METADATA.into()),
            }
        }
        let _objects = match storage::open_directory(&git_dir.join("objects")) {
            Ok(directory) => directory,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(UNREADABLE_METADATA.into()),
        };
        let value =
            self.advisory_config(git_dir, &["--type=bool", "--get", "core.bare"], cancel)?;
        let expected: &[u8] = if bare { b"true" } else { b"false" };
        Ok(value.is_some_and(|value| value.trim_ascii_end() == expected))
    }

    pub(crate) fn managed_origin_matches(
        &self,
        bare: &Path,
        expected: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        if !self.is_standalone_repository(bare, true, cancel)? {
            return Err("The saved path is not a verified bare repository.".into());
        }
        let Some(value) =
            self.advisory_config(bare, &["--null", "--get-all", "remote.origin.url"], cancel)?
        else {
            return Ok(false);
        };
        let Some(observed) = value
            .strip_suffix(&[0])
            .and_then(|s| std::str::from_utf8(s).ok())
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        else {
            return Ok(false);
        };
        if Path::new(expected).is_absolute() {
            local_origin_matches(observed, Path::new(expected))
        } else {
            Ok(RemoteUrl::parse(expected)?.as_str() == observed)
        }
    }

    fn advisory_config(
        &self,
        git_dir: &Path,
        args: &[&str],
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<u8>>, String> {
        Self::check_read_cancel(cancel)?;
        let path = git_path(git_dir)?;
        let mut command = self.isolated_command();
        command
            .arg("-C")
            .arg(git_dir)
            .arg("--git-dir")
            .arg(&path)
            .env("GIT_COMMON_DIR", &path)
            .args(["config", "--local", "--no-includes"])
            .args(args);
        let (status, stdout, _) = Self::read_command_with_cancellation(
            command,
            "config",
            None,
            Some(cancel),
            |reader| read_output(reader, METADATA_LIMIT + 1),
        )?;
        Self::check_read_cancel(cancel)?;
        match status.code() {
            Some(0) if stdout.len() as u64 <= METADATA_LIMIT => Ok(Some(stdout)),
            Some(1) => Ok(None),
            _ => Err(UNREADABLE_METADATA.into()),
        }
    }

    pub(crate) fn worktree_bare_hint(checkout: &Path) -> Result<Option<PathBuf>, String> {
        let admin = linked_admin(checkout)?;
        let Some(worktrees) = admin.parent() else {
            return Ok(None);
        };
        Ok(worktrees
            .file_name()
            .is_some_and(|name| storage::paths_equal(Path::new(name), Path::new("worktrees")))
            .then(|| worktrees.parent().map(Path::to_path_buf))
            .flatten())
    }

    pub(crate) fn verified_linked_branch(
        &self,
        checkout: &Path,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        self.read_linked_branch(checkout, bare, cancel, false)
    }

    pub(crate) fn verified_recovery_branch(
        &self,
        checkout: &Path,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        let directory = storage::open_directory(checkout)
            .map_err(|_| "The checkout is not a verified local directory.")?;
        if !Self::same_advisory_path(&directory.path, checkout)? {
            return Err("The checkout path changed while it was inspected.".into());
        }
        self.read_linked_branch(&directory.path, bare, cancel, true)
    }

    /// Verify the checkout's saved linkage against metadata already opened in a
    /// candidate bare directory. Resolve its pointers as they would be read at
    /// the saved location without accessing that location or moving any data.
    pub(crate) fn verified_backup_branch(
        &self,
        checkout: &Path,
        bare: &Path,
        saved_bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        let directory = storage::open_directory(checkout)
            .map_err(|_| "The checkout is not a verified local directory.")?;
        if !Self::same_advisory_path(&directory.path, checkout)? {
            return Err("The checkout path changed while it was inspected.".into());
        }
        self.read_linked_branch_at(&directory.path, bare, saved_bare, cancel, true)
    }

    fn read_linked_branch(
        &self,
        checkout: &Path,
        bare: &Path,
        cancel: &AtomicBool,
        require_index: bool,
    ) -> Result<Option<String>, String> {
        self.read_linked_branch_at(checkout, bare, bare, cancel, require_index)
    }

    fn read_linked_branch_at(
        &self,
        checkout: &Path,
        bare: &Path,
        linked_bare: &Path,
        cancel: &AtomicBool,
        require_index: bool,
    ) -> Result<Option<String>, String> {
        let linked_admin = linked_admin(checkout)?;
        let parent = linked_admin.parent().ok_or(UNREADABLE_METADATA)?;
        if !Self::same_advisory_path(parent, &linked_bare.join("worktrees"))? {
            return Err("The checkout points outside the verified bare repository.".into());
        }
        let name = linked_admin.file_name().ok_or(UNREADABLE_METADATA)?;
        let admin = storage::open_directory(&bare.join("worktrees").join(name))
            .map_err(|_| UNREADABLE_METADATA)?;
        let common = resolve_git_pointer(
            &linked_admin,
            &read_metadata(&admin.path.join("commondir"))?,
        )?;
        let backlink =
            resolve_git_pointer(&linked_admin, &read_metadata(&admin.path.join("gitdir"))?)?;
        if !Self::same_advisory_path(&common, linked_bare)?
            || !Self::same_advisory_path(&backlink, &checkout.join(".git"))?
            || !self.is_standalone_repository(bare, true, cancel)?
        {
            return Err(
                "The Git registration does not match the checkout and verified bare repository."
                    .into(),
            );
        }
        if require_index {
            let index = fs::symlink_metadata(admin.path.join("index"))
                .map_err(|_| "Could not inspect the checkout's Git index.")?;
            storage::require_regular_file(&index)
                .map_err(|_| "The checkout's Git index is not a regular file.")?;
        }
        let head = read_metadata(&admin.path.join("HEAD"))?;
        if let Some(branch) = head
            .strip_prefix("ref: refs/heads/")
            .filter(|s| !s.is_empty())
        {
            return Ok(Some(branch.to_owned()));
        }
        if matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        Err(UNREADABLE_METADATA.into())
    }
}

pub(super) fn local_origin_matches(observed: &str, expected: &Path) -> Result<bool, String> {
    let expected = git_path(expected)?;
    let Ok(observed) = git_path(Path::new(observed)) else {
        return Ok(false);
    };
    if storage::paths_equal(Path::new(&observed), Path::new(&expected)) {
        return Ok(true);
    }
    let (observed, traversed) = normalize_path(Path::new(&observed))?;
    let (expected, expected_traversed) = normalize_path(Path::new(&expected))?;
    // Before dropping an intermediate component, verify that it really is a
    // directory. A link followed by `..` can reach a different origin.
    Ok(Git::same_advisory_path(&observed, &expected)?
        && traversed
            .iter()
            .chain(&expected_traversed)
            .all(|path| storage::check_directory_chain(path).is_ok()))
}

fn linked_admin(checkout: &Path) -> Result<PathBuf, String> {
    let link = read_metadata(&checkout.join(".git"))?;
    let target = link.strip_prefix("gitdir: ").ok_or(UNREADABLE_METADATA)?;
    resolve_git_pointer(checkout, target)
}

fn resolve_git_pointer(base: &Path, target: &str) -> Result<PathBuf, String> {
    let target = Path::new(target);
    let mut seen_name = target.is_absolute();
    for component in target.components() {
        match component {
            Component::Normal(_) => seen_name = true,
            Component::ParentDir if seen_name => return Err(UNREADABLE_METADATA.into()),
            Component::Prefix(_) | Component::RootDir if !target.is_absolute() => {
                return Err(UNREADABLE_METADATA.into());
            }
            _ => {}
        }
    }
    let resolved = Path::new(&git_path(base)?).join(target);
    let (resolved, _) = normalize_path(&resolved)?;
    git_path(&resolved)?;
    Ok(resolved)
}

fn normalize_path(path: &Path) -> Result<(PathBuf, Vec<PathBuf>), String> {
    let mut normalized = PathBuf::new();
    let mut traversed = Vec::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                traversed.push(normalized.clone());
                if !normalized.pop() {
                    return Err(UNREADABLE_METADATA.into());
                }
            }
            Component::CurDir => {}
            _ => normalized.push(component.as_os_str()),
        }
    }
    Ok((normalized, traversed))
}

fn read_metadata(path: &Path) -> Result<String, String> {
    let metadata = fs::symlink_metadata(path).map_err(|_| UNREADABLE_METADATA)?;
    storage::require_regular_file(&metadata).map_err(|_| UNREADABLE_METADATA)?;
    let mut options = OpenOptions::new();
    options.read(true);
    storage::protect_against_reparse(&mut options);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| UNREADABLE_METADATA)?;
    storage::require_regular_file(&file.metadata().map_err(|_| UNREADABLE_METADATA)?)
        .map_err(|_| UNREADABLE_METADATA)?;
    let mut content = String::new();
    file.take(METADATA_LIMIT + 1)
        .read_to_string(&mut content)
        .map_err(|_| UNREADABLE_METADATA)?;
    let value = strip_line_end(&content);
    if value.is_empty()
        || content.len() as u64 > METADATA_LIMIT
        || value.chars().any(char::is_control)
    {
        return Err(UNREADABLE_METADATA.into());
    }
    Ok(value.to_owned())
}
