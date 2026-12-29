use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, BufReader, Read, Seek},
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
};

use super::{Git, GitRead};
use crate::storage::{self, OpenDirectory};

impl Git {
    pub(crate) fn preflight_recovery_flush(
        workspace: &OpenDirectory,
        bare: &OpenDirectory,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            for directory in [workspace, bare] {
                directory.open_flush_handle().map_err(sync_error)?;
            }
            match bare.open_child(OsStr::new("worktrees")) {
                Ok(worktrees) => {
                    worktrees.open_flush_handle().map_err(sync_error)?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(sync_error(error)),
            }
        }
        #[cfg(not(windows))]
        let _ = (workspace, bare);
        Ok(())
    }

    pub(crate) fn verify_and_sync_recovery_checkout(
        &self,
        checkout: &OpenDirectory,
        bare: &OpenDirectory,
        expected: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        Self::check_read_cancel(cancel)?;
        self.verify_worktree_paths_cancellable(&checkout.path, &bare.path, cancel)?;
        let (worktrees, admin) =
            super::super::advisory::linked_admin_directories(checkout, bare, &bare.path)?;
        admin
            .open_regular_file(OsStr::new("index"))
            .map_err(sync_error)?;

        let mut cached = self.isolated_command();
        cached.arg("-C").arg(&checkout.path).args([
            "diff-index",
            "--cached",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            expected,
            "--",
        ]);
        Self::check_read_cancel(cancel)?;
        let diff = Self::read_command_output_cancellable(cached, "diff-index", cancel)?;
        match diff.status.code() {
            Some(0) => (),
            Some(1) => return Err("The checkout index does not match the reviewed commit.".into()),
            _ => {
                return Err(format!(
                    "Git could not compare the checkout index ({}).",
                    diff.status
                ));
            }
        }

        // A new index has no stat cache or skip-worktree/assume-unchanged
        // bits. Git can compare the working files with its usual built-in
        // conversions without rewriting the real index or running filters.
        let scratch = tempfile::tempdir().map_err(sync_error)?;
        let index = scratch.path().join("index");
        let mut tree = self.checkout_verification_command(&checkout.path, &index);
        tree.args(["read-tree", "--reset", expected]);
        Self::check_read_cancel(cancel)?;
        Self::read_command_cancellable(tree, "read-tree", cancel)?;
        let observed = self.status_using_index(&checkout.path, Some(&index), cancel)?;
        if observed.head != expected || observed.detached || observed.changes != 0 {
            return Err("The checkout files do not match the reviewed commit.".into());
        }

        let listing = tempfile::tempfile().map_err(sync_error)?;
        let mut command = self.isolated_command();
        command.arg("-C").arg(&bare.path).args([
            "ls-tree",
            "-r",
            "-z",
            "--full-tree",
            expected,
            "--",
        ]);
        let (status, mut listing, _) = Self::read_command_with_control(
            command,
            "ls-tree",
            None,
            Some(GitRead::advisory(cancel, None)),
            move |mut stream| {
                let mut listing = listing;
                io::copy(&mut stream, &mut listing)?;
                Ok(listing)
            },
        )?;
        if !status.success() {
            return Err("Could not verify the reviewed commit's tracked paths.".into());
        }
        // Disk flushes must not use up Git's subprocess timeout. Leave the
        // verified handles with this caller while consuming the finished list.
        listing.rewind().map_err(sync_error)?;
        sync_tracked_paths(BufReader::new(listing), checkout, cancel).map_err(sync_error)?;

        Self::check_read_cancel(cancel)?;
        sync_regular_file(checkout, OsStr::new(".git")).map_err(sync_error)?;
        sync_git_admin(admin, cancel).map_err(sync_error)?;
        // Persist the names bottom-up. Include both parents in case Git
        // created the worktrees directory and the checkout was just reserved.
        for directory in [checkout, &worktrees, bare] {
            Self::check_read_cancel(cancel)?;
            sync_directory(directory).map_err(sync_error)?;
        }
        let workspace = checkout
            .path
            .parent()
            .ok_or("The checkout has no parent directory.")?;
        let workspace = storage::open_directory(workspace).map_err(sync_error)?;
        sync_directory(&workspace).map_err(sync_error)
    }
}

fn sync_tracked_paths(
    mut reader: impl BufRead,
    root: &OpenDirectory,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let mut directories: Vec<(PathBuf, OpenDirectory)> = Vec::new();
    let mut entry = Vec::new();
    loop {
        check_sync_cancel(cancel)?;
        entry.clear();
        let length = reader
            .by_ref()
            .take(crate::git::OUTPUT_LIMIT + 1)
            .read_until(0, &mut entry)?;
        if length == 0 {
            break;
        }
        if length as u64 > crate::git::OUTPUT_LIMIT || entry.pop() != Some(0) {
            return Err(invalid_tree());
        }
        let tab = entry
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(invalid_tree)?;
        let mut fields = entry[..tab].split(|byte| *byte == b' ');
        let mode = fields.next().ok_or_else(invalid_tree)?;
        let path = tracked_path(&entry[tab + 1..])?;
        let parent = path.parent().ok_or_else(invalid_tree)?;
        while directories
            .last()
            .is_some_and(|(dir, _)| !parent.starts_with(dir))
        {
            let (_, directory) = directories.pop().ok_or_else(invalid_tree)?;
            sync_directory(&directory)?;
        }
        // Git does not materialize explicit empty trees. Open only the
        // ancestors of tracked leaves so a missing nonempty tree still fails.
        let mut opened_path = directories
            .last()
            .map_or_else(PathBuf::new, |(path, _)| path.clone());
        for component in parent.components().skip(directories.len()) {
            let Component::Normal(component) = component else {
                return Err(invalid_tree());
            };
            let directory = directories.last().map_or(root, |(_, directory)| directory);
            let child = directory.open_child(component)?;
            opened_path.push(component);
            directories.push((opened_path.clone(), child));
        }
        let directory = directories.last().map_or(root, |(_, directory)| directory);
        let name = path.file_name().ok_or_else(invalid_tree)?;
        match mode {
            b"100644" | b"100755" => sync_regular_file(directory, name)?,
            b"120000" => sync_tracked_link(directory, name)?,
            // A gitlink is provisioned separately. Verify its directory entry
            // without reading or flushing files in a nested repository.
            b"160000" => {
                directory.open_child(name)?;
            }
            _ => return Err(invalid_tree()),
        }
    }
    while let Some((_, directory)) = directories.pop() {
        check_sync_cancel(cancel)?;
        sync_directory(&directory)?;
    }
    root.verify_location()
}

pub(super) fn tracked_path(bytes: &[u8]) -> io::Result<PathBuf> {
    let mut path = PathBuf::new();
    for name in bytes.split(|byte| *byte == b'/') {
        #[cfg(unix)]
        let leaf = {
            use std::os::unix::ffi::OsStrExt;
            OsStr::from_bytes(name)
        };
        #[cfg(windows)]
        let leaf = {
            if name.contains(&b':') || name.contains(&b'\\') {
                return Err(invalid_tree());
            }
            OsStr::new(std::str::from_utf8(name).map_err(|_| invalid_tree())?)
        };
        if !matches!(Path::new(leaf).components().next(), Some(Component::Normal(part)) if part == leaf)
            || Path::new(leaf).components().count() != 1
        {
            return Err(invalid_tree());
        }
        path.push(leaf);
    }
    Ok(path)
}

fn sync_git_admin(admin: OpenDirectory, cancel: &AtomicBool) -> io::Result<()> {
    for name in ["HEAD", "index", "commondir", "gitdir"] {
        admin.open_regular_file(OsStr::new(name))?;
    }
    let entries = entry_names(&admin)?;
    let mut pending = vec![(admin, entries)];
    while let Some((directory, entries)) = pending.last_mut() {
        check_sync_cancel(cancel)?;
        if let Some(entry) = entries.next() {
            let name = entry?;
            match directory.open_child(&name) {
                Ok(child) => {
                    let entries = entry_names(&child)?;
                    pending.push((child, entries));
                }
                Err(_) => sync_regular_file(directory, &name)?,
            }
        } else {
            let (directory, _) = pending.pop().ok_or_else(invalid_tree)?;
            sync_directory(&directory)?;
        }
    }
    Ok(())
}

fn entry_names(
    directory: &OpenDirectory,
) -> io::Result<impl Iterator<Item = io::Result<OsString>> + use<>> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(
            rustix::fs::Dir::read_from(directory.handle())?.filter_map(|entry| match entry {
                Ok(entry) if matches!(entry.file_name().to_bytes(), b"." | b"..") => None,
                Ok(entry) => Some(Ok(OsString::from_vec(
                    entry.file_name().to_bytes().to_vec(),
                ))),
                Err(error) => Some(Err(error.into())),
            }),
        )
    }
    #[cfg(windows)]
    Ok(std::fs::read_dir(&directory.path)?.map(|entry| entry.map(|entry| entry.file_name())))
}

fn sync_regular_file(parent: &OpenDirectory, name: &OsStr) -> io::Result<()> {
    let verified = parent.open_regular_file(name)?;
    #[cfg(unix)]
    return verified.sync_all();
    #[cfg(windows)]
    {
        let file = windows_flush_handle(&parent.path.join(name))?;
        storage::require_regular_file(&file.metadata()?)?;
        if storage::opened_file_identity(&verified)? != storage::opened_file_identity(&file)? {
            return Err(io::Error::other("the verified file changed"));
        }
        file.sync_all()
    }
}

fn sync_tracked_link(parent: &OpenDirectory, name: &OsStr) -> io::Result<()> {
    #[cfg(unix)]
    {
        // There is no portable file flush for an unfollowed Unix symlink.
        // Check its type and persist its directory entry without following it.
        match rustix::fs::readlinkat(parent.handle(), name, Vec::new()) {
            Ok(_) => Ok(()),
            Err(rustix::io::Errno::INVAL) => sync_regular_file(parent, name),
            Err(error) => Err(error.into()),
        }
    }
    #[cfg(windows)]
    {
        let path = parent.path.join(name);
        let file = windows_flush_handle(&path)?;
        let metadata = file.metadata()?;
        if !metadata.file_type().is_symlink() {
            storage::require_regular_file(&metadata)?;
        }
        if storage::opened_file_identity(&file)? != storage::entry_identity(&path)? {
            return Err(io::Error::other("the verified file changed"));
        }
        file.sync_all()
    }
}

pub(super) fn sync_directory(directory: &OpenDirectory) -> io::Result<()> {
    directory.verify_location()?;
    #[cfg(unix)]
    return directory.sync_entries();
    #[cfg(windows)]
    directory.open_flush_handle()?.sync_all()
}

#[cfg(windows)]
fn windows_flush_handle(path: &Path) -> io::Result<std::fs::File> {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn invalid_tree() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Git returned an invalid reviewed tree path",
    )
}

fn check_sync_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "checkout recovery was paused",
        ));
    }
    Ok(())
}

fn sync_error(error: io::Error) -> String {
    format!("Could not sync the verified checkout and Git registration ({error}).")
}
