mod config;

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::File,
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
};

use crate::storage::{self, DirectoryIdentity, OpenDirectory};

use super::{Git, GitRead, RemoteUrl, local_clone::git_path, read_output, strip_line_end};

const METADATA_LIMIT: u64 = 16 * 1024;
const CONFIG_LIMIT: u64 = 2 * 1024 * 1024;
const INDEX_LIMIT: u64 = 256 * 1024 * 1024;
const INDEX_ENTRIES_LIMIT: u64 = 16 * 1024 * 1024;
const UNVERIFIED_INDEX: &str = "Git could not verify the candidate checkout index. Preserve its metadata and review it separately.";
const UNREADABLE_METADATA: &str = "Could not verify the local Git metadata.";

#[derive(Clone, Copy)]
enum LinkedIndex {
    Ignore,
    Require,
    VerifySnapshot,
}

impl Git {
    pub(crate) fn same_advisory_path(first: &Path, second: &Path) -> Result<bool, String> {
        Ok(storage::paths_equal(
            Path::new(&git_path(first)?),
            Path::new(&git_path(second)?),
        ))
    }

    pub(crate) fn has_standalone_metadata_at(git_dir: &OpenDirectory) -> Result<bool, String> {
        Ok(standalone_config(git_dir)?.is_some())
    }

    pub(crate) fn is_standalone_repository_at(
        &self,
        git_dir: &OpenDirectory,
        bare: bool,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let read = GitRead::advisory(cancel, None);
        let Some(config) = self.repository_config_at(git_dir, read)? else {
            return Ok(false);
        };
        Ok(config.bare == Some(bare)
            && self
                .advisory_configured_worktree(config.snapshots(), read)?
                .is_none())
    }

    pub(crate) fn managed_origin_matches_at(
        &self,
        bare: &OpenDirectory,
        expected: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        self.managed_origin_matches_with_read(bare, expected, GitRead::advisory(cancel, None))
    }

    pub(crate) fn managed_origin_matches_with_read(
        &self,
        bare: &OpenDirectory,
        expected: &str,
        read: GitRead<'_>,
    ) -> Result<bool, String> {
        let Some(config) = self.repository_config_at(bare, read)? else {
            return Err("The saved path is not a verified bare repository.".into());
        };
        if !self.advisory_repository_mode(bare, None, &config, read)? {
            return Err("The saved path is not a verified bare repository.".into());
        }
        let mut has_origin = false;
        for snapshot in config.snapshots() {
            let Some(values) = self.advisory_config(
                snapshot,
                &["--null", "--get-all", "remote.origin.url"],
                read,
            )?
            else {
                continue;
            };
            for observed in values
                .strip_suffix(&[0])
                .ok_or(UNREADABLE_METADATA)?
                .split(|byte| *byte == 0)
            {
                if has_origin {
                    return Ok(false);
                }
                let Some(observed) = std::str::from_utf8(observed)
                    .ok()
                    .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
                else {
                    return Ok(false);
                };
                let matches = if Path::new(expected).is_absolute() {
                    local_origin_matches(observed, Path::new(expected))?
                } else {
                    RemoteUrl::parse(expected)?.as_str() == observed
                };
                if !matches {
                    return Ok(false);
                }
                has_origin = true;
            }
        }
        Ok(has_origin)
    }

    fn advisory_config(
        &self,
        config: &[u8],
        args: &[&str],
        read: GitRead<'_>,
    ) -> Result<Option<Vec<u8>>, String> {
        read.check("config")?;
        let mut command = self.isolated_command();
        // Explicitly suppress discovery in the launcher's working directory.
        let no_git_dir = if cfg!(windows) { "NUL" } else { "/dev/null" };
        command
            .arg("--git-dir")
            .arg(no_git_dir)
            .args(["config", "--file", "-", "--no-includes"])
            .args(args);
        // Git receives the bounded snapshot. It never receives the path of the
        // checked config, so replacing that name cannot redirect this probe.
        let (status, stdout, _) = Self::read_command_with_control(
            command,
            "config",
            Some(config),
            Some(read),
            |reader| read_output(reader, METADATA_LIMIT + 1),
        )?;
        read.check("config")?;
        match status.code() {
            Some(0) if stdout.len() as u64 <= METADATA_LIMIT => Ok(Some(stdout)),
            Some(1) => Ok(None),
            _ => Err(UNREADABLE_METADATA.into()),
        }
    }

    pub(crate) fn worktree_bare_hint(checkout: &OpenDirectory) -> Result<Option<PathBuf>, String> {
        let admin = linked_admin(checkout)?;
        Ok(Self::worktree_bare_hint_for_target(&admin).map(Path::to_path_buf))
    }

    pub(crate) fn worktree_bare_hint_for_target(target: &Path) -> Option<&Path> {
        let worktrees = target.parent()?;
        if worktrees
            .file_name()
            .is_some_and(|name| storage::paths_equal(Path::new(name), Path::new("worktrees")))
        {
            worktrees.parent()
        } else {
            None
        }
    }

    pub(crate) fn advisory_gitfile_target(checkout: &OpenDirectory) -> Result<PathBuf, String> {
        linked_admin(checkout)
    }

    pub(crate) fn advisory_workspace_gitdir(
        workspace: &OpenDirectory,
        target: &Path,
        claimed_workspace: impl Fn(&DirectoryIdentity) -> bool,
        read: GitRead<'_>,
    ) -> Result<Option<OpenDirectory>, String> {
        let workspace_path = git_path(&workspace.path)?;
        let target = git_path(target)?;
        let Ok(relative) = Path::new(&target).strip_prefix(Path::new(&workspace_path)) else {
            return Ok(None);
        };
        if relative
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
        {
            return Err("The Git file may point to another checkout's metadata directory.".into());
        }
        let mut directory = None;
        for component in relative.components() {
            read.check("gitfile")?;
            let Component::Normal(name) = component else {
                return Err(UNREADABLE_METADATA.into());
            };
            let parent = directory.as_ref().unwrap_or(workspace);
            if name.eq_ignore_ascii_case("modules")
                && (parent
                    .path
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
                    || Self::has_standalone_metadata_at(parent)?)
            {
                return Ok(None);
            }
            let child = parent.open_child(name).map_err(|_| UNREADABLE_METADATA)?;
            if claimed_workspace(&child.identity) {
                return Err("The Git file points into another registered workspace.".into());
            }
            directory = Some(child);
        }
        if !workspace.is_current() {
            return Err("The workspace changed during Git file inspection.".into());
        }
        Ok(directory)
    }

    pub(crate) fn verified_linked_branch(
        &self,
        checkout: &OpenDirectory,
        bare: &OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        self.verified_linked_branch_with_read(checkout, bare, GitRead::advisory(cancel, None))
    }

    pub(crate) fn verified_linked_branch_with_read(
        &self,
        checkout: &OpenDirectory,
        bare: &OpenDirectory,
        read: GitRead<'_>,
    ) -> Result<Option<String>, String> {
        self.read_linked_branch_at(checkout, bare, &bare.path, read, LinkedIndex::Ignore)
    }

    pub(crate) fn verified_recovery_branch_at(
        &self,
        checkout: &OpenDirectory,
        bare: &OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        self.read_linked_branch_at(
            checkout,
            bare,
            &bare.path,
            GitRead::advisory(cancel, None),
            LinkedIndex::Require,
        )
    }

    /// Verify the checkout's saved linkage against metadata already opened in a
    /// candidate bare directory. Resolve its pointers as they would be read at
    /// the saved location without accessing that location or moving any data.
    pub(crate) fn verified_backup_branch(
        &self,
        checkout: &OpenDirectory,
        bare: &OpenDirectory,
        saved_bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        self.read_linked_branch_at(
            checkout,
            bare,
            saved_bare,
            GitRead::advisory(cancel, None),
            LinkedIndex::VerifySnapshot,
        )
    }

    fn read_linked_branch_at(
        &self,
        checkout: &OpenDirectory,
        bare: &OpenDirectory,
        linked_bare: &Path,
        read: GitRead<'_>,
        index: LinkedIndex,
    ) -> Result<Option<String>, String> {
        let (worktrees, admin) = linked_admin_directories(checkout, bare, linked_bare)?;
        if !self.advisory_repository_at(bare, None, read)? {
            return Err(
                "The Git registration does not match the checkout and verified bare repository."
                    .into(),
            );
        }
        self.verify_linked_configs_at(bare, &admin, checkout, linked_bare, read)?;
        if !matches!(index, LinkedIndex::Ignore) {
            let file = admin
                .open_regular_file(OsStr::new("index"))
                .map_err(|_| "Could not inspect the checkout's Git index.")?;
            if matches!(index, LinkedIndex::VerifySnapshot) {
                self.verify_backup_index_objects(bare, file, read)?;
            }
        }
        let backend = self.verified_format_extension_at(bare, "extensions.refstorage", read)?;
        let head = match backend.as_deref() {
            None | Some("files") => read_metadata(&admin, "HEAD")?,
            Some("reftable") => self.linked_reftable_head(bare, &admin, read)?,
            _ => return Err(UNREADABLE_METADATA.into()),
        };
        if ![checkout, bare, &worktrees, &admin]
            .into_iter()
            .all(OpenDirectory::is_current)
        {
            return Err("A Git registration directory changed during inspection.".into());
        }
        if let Some(reference) = head.strip_prefix("ref:").map(str::trim_ascii_start) {
            let branch = reference
                .strip_prefix("refs/heads/")
                .ok_or(UNREADABLE_METADATA)?;
            let mut command = self.isolated_command();
            command.args(["check-ref-format", reference]);
            let (status, _, _) = Self::read_command_with_control(
                command,
                "check-ref-format",
                None,
                Some(read),
                |out| read_output(out, 0),
            )?;
            if status.success() {
                return Ok(Some(branch.to_owned()));
            }
            return Err(UNREADABLE_METADATA.into());
        }
        let oid_length = match self
            .verified_format_extension_at(bare, "extensions.objectformat", read)?
            .as_deref()
        {
            None | Some("sha1") => 40,
            Some("sha256") => 64,
            Some(_) => return Err(UNREADABLE_METADATA.into()),
        };
        if head.len() == oid_length
            && head.bytes().all(|b| b.is_ascii_hexdigit())
            && head.bytes().any(|b| b != b'0')
        {
            return Ok(None);
        }
        Err(UNREADABLE_METADATA.into())
    }

    pub(in crate::git) fn verify_linked_configs_for_probe(
        &self,
        bare: &OpenDirectory,
        admin: &OpenDirectory,
        checkout: &OpenDirectory,
        read: GitRead<'_>,
    ) -> Result<(), String> {
        self.verify_linked_configs_at(bare, admin, checkout, &bare.path, read)
    }

    fn verify_linked_configs_at(
        &self,
        bare: &OpenDirectory,
        admin: &OpenDirectory,
        checkout: &OpenDirectory,
        linked_bare: &Path,
        read: GitRead<'_>,
    ) -> Result<(), String> {
        let config = self
            .repository_config_at(bare, read)?
            .ok_or(UNREADABLE_METADATA)?;
        let linked = if config.worktree_enabled {
            match admin.open_regular_file(OsStr::new("config.worktree")) {
                Ok(file) => Some(read_config_file(file)?),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(_) => return Err(UNREADABLE_METADATA.into()),
            }
        } else {
            None
        };
        let common_worktree =
            self.advisory_configured_worktree([config.common.as_slice()], read)?;
        let mut configured = config.worktree_enabled.then_some(common_worktree).flatten();
        if let Some(linked) = &linked {
            if let Some(worktree) = self.advisory_configured_worktree([linked.as_slice()], read)? {
                configured = Some(worktree);
            }
            if self
                .advisory_config(linked, &["--type=bool", "--get", "core.bare"], read)?
                .is_some_and(|bare| bare.trim_ascii_end() != b"false")
            {
                return Err(
                    "The linked checkout's Git configuration declares a bare repository.".into(),
                );
            }
        }
        if let Some(worktree) = configured {
            let admin_name = admin.path.file_name().ok_or(UNREADABLE_METADATA)?;
            let anchor = linked_bare.join("worktrees").join(admin_name);
            let configured = resolve_git_pointer(&anchor, &worktree)?;
            if Path::new(&git_path(&configured)?) != Path::new(&git_path(&checkout.path)?) {
                return Err(
                    "The linked checkout's Git configuration points to another working tree."
                        .into(),
                );
            }
        }
        Ok(())
    }

    fn linked_reftable_head(
        &self,
        bare: &OpenDirectory,
        admin: &OpenDirectory,
        read: GitRead<'_>,
    ) -> Result<String, String> {
        let common_tables = reftable_directory(bare)?;
        let linked_tables = reftable_directory(admin)?;
        let admin_path = git_path(&admin.path)?;
        let bare_path = git_path(&bare.path)?;
        let git = || {
            let mut command = self.isolated_command();
            command
                .arg("--git-dir")
                .arg(&admin_path)
                .env("GIT_COMMON_DIR", &bare_path);
            command
        };
        let mut symbolic = git();
        symbolic.args(["symbolic-ref", "--quiet", "--no-recurse", "HEAD"]);
        let (status, out, _) =
            Self::read_command_with_control(symbolic, "symbolic-ref", None, Some(read), |out| {
                read_output(out, METADATA_LIMIT + 1)
            })?;
        let head = match status.code() {
            Some(0) if out.len() as u64 <= METADATA_LIMIT => {
                let reference =
                    std::str::from_utf8(out.trim_ascii_end()).map_err(|_| UNREADABLE_METADATA)?;
                format!("ref: {reference}")
            }
            Some(1) => {
                let mut detached = git();
                detached.args(["rev-parse", "--verify", "HEAD"]);
                let (status, out, _) = Self::read_command_with_control(
                    detached,
                    "rev-parse",
                    None,
                    Some(read),
                    |out| read_output(out, 65),
                )?;
                if !status.success() {
                    return Err(UNREADABLE_METADATA.into());
                }
                std::str::from_utf8(out.trim_ascii_end())
                    .map_err(|_| UNREADABLE_METADATA)?
                    .to_owned()
            }
            _ => return Err(UNREADABLE_METADATA.into()),
        };
        if !common_tables.is_current() || !linked_tables.is_current() {
            return Err(
                "The linked checkout's reftable metadata changed during inspection.".into(),
            );
        }
        Ok(head)
    }

    pub(in crate::git) fn verify_backup_index(
        &self,
        bare: &OpenDirectory,
        index: File,
        read: GitRead<'_>,
    ) -> Result<(), String> {
        self.read_backup_index(bare, index, read, false).map(|_| ())
    }

    pub(in crate::git) fn read_backup_index(
        &self,
        bare: &OpenDirectory,
        index: File,
        read: GitRead<'_>,
        report_objects: bool,
    ) -> Result<(tempfile::TempDir, Vec<u8>), String> {
        // Git can refresh a shared index's mtime when it reads a split index.
        // Read a private snapshot without the candidate's config or index dependencies.
        let config = match self
            .verified_format_extension_at(bare, "extensions.objectformat", read)?
            .as_deref()
        {
            None | Some("sha1") => "[core]\n\tbare = true\n",
            Some("sha256") => {
                "[core]\n\tbare = true\n\trepositoryFormatVersion = 1\n[extensions]\n\tobjectFormat = sha256\n"
            }
            Some(_) => return Err(UNVERIFIED_INDEX.into()),
        };
        let scratch = tempfile::tempdir().map_err(|_| UNVERIFIED_INDEX)?;
        let path = scratch.path();
        std::fs::write(path.join("config"), config).map_err(|_| UNVERIFIED_INDEX)?;
        std::fs::write(path.join("HEAD"), b"ref: refs/heads/snapshot\n")
            .map_err(|_| UNVERIFIED_INDEX)?;
        for directory in ["objects", "refs"] {
            std::fs::create_dir(path.join(directory)).map_err(|_| UNVERIFIED_INDEX)?;
        }
        let mut snapshot = File::create(path.join("index")).map_err(|_| UNVERIFIED_INDEX)?;
        let mut index = index.take(INDEX_LIMIT + 1);
        let mut buffer = [0; 64 * 1024];
        loop {
            read.check("checkout index")?;
            let size = index.read(&mut buffer).map_err(|_| UNVERIFIED_INDEX)?;
            if size == 0 {
                break;
            }
            snapshot
                .write_all(&buffer[..size])
                .map_err(|_| UNVERIFIED_INDEX)?;
        }
        if index.limit() == 0 {
            return Err("The candidate checkout index exceeds the verification limit.".into());
        }
        drop(snapshot);
        let mut command = self.isolated_command();
        command
            .arg("--git-dir")
            .arg(path)
            .args(["ls-files", "--cached", "--sparse", "-z"]);
        let limit = if report_objects {
            command.arg("--stage");
            INDEX_ENTRIES_LIMIT + 1
        } else {
            0
        };
        let (status, output, _) =
            Self::read_command_with_control(command, "ls-files", None, Some(read), move |out| {
                read_output(out, limit)
            })
            .map_err(|_| UNVERIFIED_INDEX)?;
        if !status.success() {
            return Err(UNVERIFIED_INDEX.into());
        }
        Ok((scratch, output))
    }

    fn verify_backup_index_objects(
        &self,
        bare: &OpenDirectory,
        index: File,
        read: GitRead<'_>,
    ) -> Result<(), String> {
        const INDEX_OBJECTS: &str =
            "Could not verify the objects referenced by the index in the selected repository.";
        let (_, entries) = self.read_backup_index(bare, index, read, true)?;
        if entries.len() as u64 > INDEX_ENTRIES_LIMIT {
            return Err(INDEX_OBJECTS.into());
        }
        let mut objects = BTreeMap::new();
        for entry in entries
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            read.check("checkout index objects")?;
            let header = entry
                .split(|byte| *byte == b'\t')
                .next()
                .ok_or(INDEX_OBJECTS)?;
            let mut fields = header.split(|byte| *byte == b' ');
            let mode = fields.next().ok_or(INDEX_OBJECTS)?;
            let oid = fields.next().ok_or(INDEX_OBJECTS)?;
            // Gitlinks name commits in a different repository.
            let object_type = match mode {
                b"160000" => continue,
                b"040000" => b"tree".as_slice(),
                b"100644" | b"100755" | b"120000" => b"blob".as_slice(),
                _ => return Err(INDEX_OBJECTS.into()),
            };
            if !matches!(oid.len(), 40 | 64)
                || !oid.iter().all(u8::is_ascii_hexdigit)
                || objects
                    .insert(oid, object_type)
                    .is_some_and(|existing| existing != object_type)
            {
                return Err(INDEX_OBJECTS.into());
            }
        }
        if objects.is_empty() {
            return Ok(());
        }
        let mut command = self.isolated_command();
        command
            .arg("--git-dir")
            .arg(git_path(&bare.path)?)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"]);
        let output_limit = (objects.len() as u64) * 80 + 1;
        let mut input = Vec::with_capacity(objects.len() * 65);
        for oid in objects.keys() {
            read.check("checkout index objects")?;
            input.extend_from_slice(oid);
            input.push(b'\n');
        }
        let (status, output, _) = Self::read_command_with_control(
            command,
            "cat-file",
            Some(&input),
            Some(read),
            move |out| read_output(out, output_limit),
        )?;
        let expected = objects.iter().flat_map(|(oid, kind)| {
            oid.iter()
                .copied()
                .chain(*b" ")
                .chain(kind.iter().copied())
                .chain(*b"\n")
        });
        if !status.success() || !output.into_iter().eq(expected) {
            return Err(INDEX_OBJECTS.into());
        }
        Ok(())
    }
}

fn reftable_directory(directory: &OpenDirectory) -> Result<OpenDirectory, String> {
    let tables = directory
        .open_child(OsStr::new("reftable"))
        .map_err(|_| UNREADABLE_METADATA)?;
    let list = tables
        .open_regular_file(OsStr::new("tables.list"))
        .map_err(|_| UNREADABLE_METADATA)?;
    let mut names = String::new();
    list.take(METADATA_LIMIT + 1)
        .read_to_string(&mut names)
        .map_err(|_| UNREADABLE_METADATA)?;
    if names.len() as u64 > METADATA_LIMIT {
        return Err(UNREADABLE_METADATA.into());
    }
    for name in names.lines() {
        if name.len() > 1024
            || !name.ends_with(".ref")
            || name.chars().any(char::is_control)
            || Path::new(name).file_name() != Some(OsStr::new(name))
        {
            return Err(UNREADABLE_METADATA.into());
        }
        tables
            .open_regular_file(OsStr::new(name))
            .map_err(|_| UNREADABLE_METADATA)?;
    }
    tables.verify_location().map_err(|_| UNREADABLE_METADATA)?;
    Ok(tables)
}

pub(super) fn linked_admin_directories(
    checkout: &OpenDirectory,
    bare: &OpenDirectory,
    linked_bare: &Path,
) -> Result<(OpenDirectory, OpenDirectory), String> {
    let linked_admin = linked_admin(checkout)?;
    let parent = linked_admin.parent().ok_or(UNREADABLE_METADATA)?;
    let written_bare = parent.parent().ok_or(UNREADABLE_METADATA)?;
    let parent_name = parent.file_name().ok_or(UNREADABLE_METADATA)?;
    let live = Git::same_advisory_path(&bare.path, linked_bare)?;
    if !parent_name.eq_ignore_ascii_case("worktrees")
        || !(if live {
            Git::same_advisory_path(written_bare, linked_bare)?
                && storage::open_directory(written_bare)
                    .is_ok_and(|written| written.identity == bare.identity)
        } else {
            git_path(written_bare)? == git_path(linked_bare)?
        })
    {
        return Err("The checkout points outside the verified bare repository.".into());
    }
    let name = linked_admin.file_name().ok_or(UNREADABLE_METADATA)?;
    let worktrees = bare
        .open_child(OsStr::new("worktrees"))
        .map_err(|_| UNREADABLE_METADATA)?;
    let written_parent = bare
        .open_child(parent_name)
        .map_err(|_| UNREADABLE_METADATA)?;
    if written_parent.identity != worktrees.identity {
        return Err("The checkout points to a different Git worktree directory.".into());
    }
    let admin = worktrees
        .open_child(name)
        .map_err(|_| UNREADABLE_METADATA)?;
    let common = resolve_git_pointer(&linked_admin, &read_metadata(&admin, "commondir")?)?;
    let backlink = resolve_git_pointer(&linked_admin, &read_metadata(&admin, "gitdir")?)?;
    let common_matches = if live {
        Git::same_advisory_path(&common, linked_bare)?
            && storage::open_directory(&common)
                .is_ok_and(|written| written.identity == bare.identity)
    } else {
        git_path(&common)? == git_path(linked_bare)?
    };
    if !common_matches || !matches_checkout_backlink(&backlink, checkout)? {
        return Err(
            "The Git registration does not match the checkout and verified bare repository.".into(),
        );
    }
    Ok((worktrees, admin))
}

fn matches_checkout_backlink(backlink: &Path, checkout: &OpenDirectory) -> Result<bool, String> {
    if !Git::same_advisory_path(backlink, &checkout.path.join(".git"))? {
        return Ok(false);
    }
    let Some((parent, name)) = backlink.parent().zip(backlink.file_name()) else {
        return Ok(false);
    };
    if parent == Path::new(&git_path(&checkout.path)?) && name == ".git" {
        // The checkout gitfile was already opened from this verified directory.
        return Ok(true);
    }

    // Distinguish an alias for this checkout from a separate checkout with
    // case-distinct names. Compare the directory too because its gitfile may
    // be hard-linked to the one we inspected.
    let resolved = storage::open_directory(parent).map_err(|_| UNREADABLE_METADATA)?;
    if resolved.identity != checkout.identity {
        return Ok(false);
    }
    let expected = checkout
        .open_regular_file(OsStr::new(".git"))
        .map_err(|_| UNREADABLE_METADATA)?;
    let observed = resolved
        .open_regular_file(name)
        .map_err(|_| UNREADABLE_METADATA)?;
    let identity = |file| storage::opened_file_identity(file).map_err(|_| UNREADABLE_METADATA);
    Ok(identity(&expected)? == identity(&observed)?)
}

fn standalone_config(git_dir: &OpenDirectory) -> Result<Option<Vec<u8>>, String> {
    match git_dir.open_regular_file(OsStr::new("commondir")) {
        Ok(_) => return Err("The Git directory redirects its common metadata.".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(UNREADABLE_METADATA.into()),
    }
    let exists = |name: &str| -> Result<Option<File>, String> {
        match git_dir.open_regular_file(OsStr::new(name)) {
            Ok(file) => Ok(Some(file)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(_) => Err(UNREADABLE_METADATA.into()),
        }
    };
    let Some(head) = exists("HEAD")? else {
        return Ok(None);
    };
    let Some(config) = exists("config")? else {
        return Ok(None);
    };
    let objects = match git_dir.open_child(OsStr::new("objects")) {
        Ok(directory) => directory,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNREADABLE_METADATA.into()),
    };
    // File-only config parsing does not discover a repository. Keep the
    // minimum directory and HEAD checks previously performed by discovery.
    let refs = git_dir
        .open_child(OsStr::new("refs"))
        .map_err(|_| UNREADABLE_METADATA)?;
    let mut head_bytes = Vec::new();
    head.take(METADATA_LIMIT + 1)
        .read_to_end(&mut head_bytes)
        .map_err(|_| UNREADABLE_METADATA)?;
    let head = head_bytes.trim_ascii_end();
    if head_bytes.len() as u64 > METADATA_LIMIT
        || !(head
            .strip_prefix(b"ref:")
            .is_some_and(|reference| reference.trim_ascii_start().starts_with(b"refs/"))
            || (matches!(head.len(), 40 | 64) && head.iter().all(u8::is_ascii_hexdigit)))
    {
        return Err(UNREADABLE_METADATA.into());
    }
    let snapshot = read_config_file(config)?;
    if ![git_dir, &objects, &refs]
        .into_iter()
        .all(OpenDirectory::is_current)
    {
        return Err("The Git directory path changed during inspection.".into());
    }
    Ok(Some(snapshot))
}

fn read_config_file(file: File) -> Result<Vec<u8>, String> {
    let mut snapshot = Vec::new();
    file.take(CONFIG_LIMIT + 1)
        .read_to_end(&mut snapshot)
        .map_err(|_| UNREADABLE_METADATA)?;
    if snapshot.len() as u64 > CONFIG_LIMIT {
        return Err("The Git config exceeds the inspection limit.".into());
    }
    Ok(snapshot)
}

pub(super) fn local_origin_matches(observed: &str, expected: &Path) -> Result<bool, String> {
    const MAX_ORIGIN_BYTES: usize = 128 * 1024;
    if observed.len() > MAX_ORIGIN_BYTES {
        return Err("The local Git origin exceeds the path inspection limit.".into());
    }
    let expected = git_path(expected)?;
    let Ok(observed) = git_path(Path::new(observed)) else {
        return Ok(false);
    };
    // Only the Git spelling saved by an exact clone remains evidence when
    // the original repository is no longer at that location.
    if observed == expected {
        return Ok(true);
    }
    let original = Path::new(&observed);
    #[cfg(windows)]
    // Win32 can remove parent components before resolving them on disk.
    // Verify discarded directory components before opening the final path.
    if normalize_path(original, |prefix| {
        let metadata = std::fs::symlink_metadata(prefix).map_err(|_| UNREADABLE_METADATA)?;
        if !metadata.is_dir() || storage::is_link(&metadata) {
            return Err(UNREADABLE_METADATA);
        }
        Ok(())
    })
    .is_err()
    {
        return Ok(false);
    }
    let identity = |path: &Path| {
        // realpath can simplify a parent traversal that a directory open
        // would refuse. Ask the filesystem about the path as supplied first.
        if !path.join(".").is_dir() {
            return None;
        }
        let resolved = path.canonicalize().ok()?;
        storage::open_directory(&resolved)
            .ok()
            .map(|directory| directory.identity)
    };
    Ok(identity(original)
        .zip(identity(Path::new(&expected)))
        .is_some_and(|(observed, expected)| observed == expected))
}

fn linked_admin(checkout: &OpenDirectory) -> Result<PathBuf, String> {
    let link = read_metadata(checkout, ".git")?;
    let target = link.strip_prefix("gitdir: ").ok_or(UNREADABLE_METADATA)?;
    resolve_git_pointer(&checkout.path, target)
}

pub(super) fn relative_backup_paths(
    admin: &OpenDirectory,
    saved_bare: &Path,
) -> Result<Option<(PathBuf, PathBuf)>, String> {
    let backlink = read_metadata(admin, "gitdir")?;
    if Path::new(&backlink).is_absolute() {
        return Ok(None);
    }
    let name = admin.path.file_name().ok_or(UNREADABLE_METADATA)?;
    let saved_admin = saved_bare.join("worktrees").join(name);
    Ok(Some((
        checkout_registration_path(&admin.path, &backlink)?,
        checkout_registration_path(&saved_admin, &backlink)?,
    )))
}

pub(super) fn backup_checkout_registration_path(admin: &OpenDirectory) -> Result<PathBuf, String> {
    checkout_registration_path(&admin.path, &read_metadata(admin, "gitdir")?)
}

fn checkout_registration_path(base: &Path, backlink: &str) -> Result<PathBuf, String> {
    let pointer = resolve_git_pointer(base, backlink)?;
    if pointer.file_name().is_none_or(|name| name != ".git") {
        return Err(UNREADABLE_METADATA.into());
    }
    pointer
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| UNREADABLE_METADATA.into())
}

pub(super) fn normalized_worktree_path(path: &Path) -> Result<PathBuf, String> {
    let path = git_path(path)?;
    normalize_path(Path::new(&path), |_| Ok(()))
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
    let resolved = normalize_path(&resolved, |_| Ok(()))?;
    git_path(&resolved)?;
    Ok(resolved)
}

fn normalize_path(
    path: &Path,
    mut before_parent: impl FnMut(&Path) -> Result<(), &'static str>,
) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                before_parent(&normalized)?;
                if !normalized.pop() {
                    return Err(UNREADABLE_METADATA.into());
                }
            }
            Component::CurDir => {}
            _ => normalized.push(component.as_os_str()),
        }
    }
    Ok(normalized)
}

fn read_metadata(directory: &OpenDirectory, name: &str) -> Result<String, String> {
    let file = directory
        .open_regular_file(OsStr::new(name))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_linked_reftable_head_when_git_supports_it() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let git = Git::find().unwrap();
        let run = |folder: &Path, args: &[&str]| {
            git.isolated_command()
                .env("GIT_ALLOW_PROTOCOL", "file")
                .stderr(std::process::Stdio::piped())
                .arg("-C")
                .arg(git_path(folder).unwrap())
                .args(args)
                .output()
                .unwrap()
        };
        let result = run(
            &root,
            &["init", "--bare", "--ref-format=reftable", "-q", "api.git"],
        );
        let diagnostic = String::from_utf8_lossy(&result.stderr);
        if !result.status.success() && diagnostic.contains("unknown option") {
            eprintln!("Git does not support creating a reftable repository.");
            return;
        }
        assert!(result.status.success(), "{diagnostic}");
        let checked = |folder: &Path, args: &[&str]| {
            let output = run(folder, args);
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        checked(&root, &["init", "-q", "--initial-branch=main", "seed"]);
        checked(
            &root.join("seed"),
            &[
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "user.name=Test",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture",
            ],
        );
        let bare_path = root.join("api.git");
        checked(
            &bare_path,
            &[
                "-c",
                "protocol.file.allow=always",
                "fetch",
                "../seed",
                "refs/heads/main:refs/heads/main",
            ],
        );
        checked(&bare_path, &["worktree", "add", "../checkout", "main"]);

        let bare = storage::open_directory(&bare_path).unwrap();
        let checkout = storage::open_directory(&root.join("checkout")).unwrap();
        let branch = git
            .verified_linked_branch(&checkout, &bare, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(branch.as_deref(), Some("main"));
    }
    use std::fs;

    #[test]
    fn backup_backlink_projects_from_the_saved_admin_depth() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let saved_bare = root.join("original-parent/storage/api.git");
        let admin = root.join("moved-storage/api.git/worktrees/api");
        fs::create_dir_all(&admin).unwrap();
        let backlink = b"../../../../../workspace/api/.git\n";
        fs::write(admin.join("gitdir"), backlink).unwrap();
        let admin = storage::open_directory(&admin).unwrap();
        let (observed, saved) = relative_backup_paths(&admin, &saved_bare).unwrap().unwrap();

        assert!(Git::same_advisory_path(&saved, &root.join("workspace/api")).unwrap());
        assert!(
            Git::same_advisory_path(&observed, &root.parent().unwrap().join("workspace/api"),)
                .unwrap()
        );
        assert_eq!(fs::read(admin.path.join("gitdir")).unwrap(), backlink);
    }

    #[test]
    fn checkout_backlink_rejects_a_foreign_parent_without_opening_it() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let checkout_path = root.join("checkout");
        fs::create_dir(&checkout_path).unwrap();
        let checkout = storage::open_directory(&checkout_path).unwrap();

        let backlink = root.join("missing-foreign-parent/.git");
        assert!(!matches_checkout_backlink(&backlink, &checkout).unwrap());
    }

    #[test]
    fn advisory_rejects_an_oversized_repository_config() {
        let root = tempfile::tempdir().unwrap();
        let bare = root.path().canonicalize().unwrap();
        fs::create_dir(bare.join("objects")).unwrap();
        fs::create_dir(bare.join("refs")).unwrap();
        fs::write(bare.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let mut config = b"[core]\n\tbare = true\n".to_vec();
        config.extend(b"# ignored repository configuration\n".repeat(100_000));
        let path = bare.join("config");
        fs::write(&path, &config).unwrap();

        let git = Git::find().unwrap();
        let bare = storage::open_directory(&bare).unwrap();
        assert!(
            git.is_standalone_repository_at(&bare, true, &AtomicBool::new(false))
                .is_err()
        );
        assert_eq!(fs::read(path).unwrap(), config);
    }

    #[test]
    fn git_reads_the_config_snapshot_even_if_the_config_name_changes() {
        let root = tempfile::tempdir().unwrap();
        let bare = root.path().canonicalize().unwrap();
        fs::create_dir(bare.join("objects")).unwrap();
        fs::create_dir(bare.join("refs")).unwrap();
        fs::write(bare.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let config = bare.join("config");
        fs::write(&config, b"[core]\n\tbare = true\n").unwrap();
        let directory = storage::open_directory(&bare).unwrap();
        let snapshot = standalone_config(&directory).unwrap().unwrap();
        fs::rename(&config, bare.join("old-config")).unwrap();
        fs::write(config, b"[core]\n\tbare = false\n").unwrap();

        let git = Git::find().unwrap();
        let cancel = AtomicBool::new(false);
        let original = git.advisory_config(
            &snapshot,
            &["--type=bool", "--get", "core.bare"],
            GitRead::advisory(&cancel, None),
        );
        assert_eq!(original.unwrap().unwrap().trim_ascii_end(), b"true");
        assert!(
            !git.is_standalone_repository_at(&directory, true, &cancel)
                .unwrap()
        );
    }
}
