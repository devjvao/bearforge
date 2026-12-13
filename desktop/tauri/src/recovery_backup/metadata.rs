use std::{
    ffi::OsStr,
    io::{self, BufRead, BufReader, Read},
    sync::atomic::{AtomicBool, Ordering},
};

use crate::storage::OpenDirectory;

const OBJECT_STORE: &str = "The selected Git object store contains linked or unreadable paths. Verify a self-contained backup before restoring it.";
const REF_STORE: &str = "The selected Git ref store contains linked or unreadable paths. Verify a self-contained backup before restoring it.";
const REFLOG_STORE: &str = "The selected Git reflog store contains linked or unreadable paths. Verify a self-contained backup before restoring it.";

pub(super) fn verify_stores(
    bare: &OpenDirectory,
    ref_storage: Option<&str>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    verify_object_store(bare, cancel)?;
    match ref_storage {
        None | Some("files") => {
            if let Err(error) = bare.open_regular_file(OsStr::new("packed-refs"))
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(REF_STORE.into());
            }
            verify_child_tree(bare, "refs", cancel).map_err(|_| REF_STORE)?;
            verify_reflogs(bare, cancel).map_err(|_| REFLOG_STORE)?;
        }
        Some("reftable") => verify_reftable(bare, cancel).map_err(|_| REF_STORE)?,
        Some(_) => return Err("The selected repository uses an unverified Git ref store.".into()),
    }
    bare.verify_location()
        .map_err(|_| "The selected bare repository changed during review.".into())
}

fn verify_reflogs(bare: &OpenDirectory, cancel: &AtomicBool) -> io::Result<()> {
    let optional_logs = |directory: &OpenDirectory| match directory.open_child(OsStr::new("logs")) {
        Ok(logs) => verify_tree(logs, cancel),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    };
    optional_logs(bare)?;
    let worktrees = match bare.open_child(OsStr::new("worktrees")) {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for name in worktrees.entry_names()? {
        check_cancel(cancel)?;
        let admin = worktrees.open_child(&name?)?;
        optional_logs(&admin)?;
        admin.verify_location()?;
    }
    worktrees.verify_location()
}

fn verify_object_store(bare: &OpenDirectory, cancel: &AtomicBool) -> Result<(), String> {
    check_cancel(cancel).map_err(|_| super::CANCELED)?;
    let objects = bare
        .open_child(OsStr::new("objects"))
        .map_err(|_| OBJECT_STORE)?;
    match objects.open_child(OsStr::new("info")) {
        Ok(info) => {
            for name in ["alternates", "http-alternates"] {
                match info.open_regular_file(OsStr::new(name)) {
                    Ok(_) => return Err("The selected repository references an alternate object store. Verify a self-contained backup before restoring it.".into()),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(_) => return Err(OBJECT_STORE.into()),
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(_) => return Err(OBJECT_STORE.into()),
    }
    verify_tree(objects, cancel).map_err(|_| OBJECT_STORE.into())
}

fn verify_child_tree(parent: &OpenDirectory, name: &str, cancel: &AtomicBool) -> io::Result<()> {
    verify_tree(parent.open_child(OsStr::new(name))?, cancel)
}

fn verify_reftable(bare: &OpenDirectory, cancel: &AtomicBool) -> io::Result<()> {
    let reftable = bare.open_child(OsStr::new("reftable"))?;
    let tables = match reftable.open_regular_file(OsStr::new("tables.list")) {
        Ok(tables) => Some(tables),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Some(tables) = tables {
        const MAX_TABLE_NAME: usize = 1024;
        let mut tables = BufReader::new(tables);
        let mut line = Vec::new();
        loop {
            check_cancel(cancel)?;
            line.clear();
            let length = tables
                .by_ref()
                .take(MAX_TABLE_NAME as u64 + 2)
                .read_until(b'\n', &mut line)?;
            if length == 0 {
                break;
            }
            let name = line.strip_suffix(b"\n").unwrap_or(&line);
            if name.len() > MAX_TABLE_NAME {
                return Err(unverified_entry());
            }
            let name = std::str::from_utf8(name).map_err(|_| unverified_entry())?;
            // Verified child opens reject paths with separators or parent
            // components. Git reads tables.list before opening any table.
            reftable.open_regular_file(OsStr::new(name))?;
        }
    }
    verify_tree(reftable, cancel)
}

fn verify_tree(root: OpenDirectory, cancel: &AtomicBool) -> io::Result<()> {
    // A depth-first walk holds one directory open per level. On Unix every
    // lookup stays relative to that descriptor. Windows keeps each directory
    // open without delete sharing while checking its entries.
    let mut stack = vec![TreeDirectory::open(root)?];
    while let Some(parent) = stack.last_mut() {
        check_cancel(cancel)?;
        if let Some(child) = parent.next_directory(cancel)? {
            stack.push(TreeDirectory::open(child)?);
        } else {
            parent.directory.verify_location()?;
            stack.pop();
        }
    }
    Ok(())
}

struct TreeDirectory {
    directory: OpenDirectory,
    #[cfg(unix)]
    entries: rustix::fs::Dir,
    #[cfg(windows)]
    entries: std::fs::ReadDir,
}

impl TreeDirectory {
    fn open(directory: OpenDirectory) -> io::Result<Self> {
        #[cfg(unix)]
        let entries = rustix::fs::Dir::read_from(directory.handle())?;
        #[cfg(windows)]
        let entries = std::fs::read_dir(&directory.path)?;
        Ok(Self { directory, entries })
    }

    #[cfg(unix)]
    fn next_directory(&mut self, cancel: &AtomicBool) -> io::Result<Option<OpenDirectory>> {
        use rustix::fs::{AtFlags, FileType, statat};
        use std::os::unix::ffi::OsStrExt;

        for entry in self.entries.by_ref() {
            check_cancel(cancel)?;
            let entry = entry?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if name == "." || name == ".." {
                continue;
            }
            let metadata = statat(self.directory.handle(), name, AtFlags::SYMLINK_NOFOLLOW)?;
            match FileType::from_raw_mode(metadata.st_mode) {
                FileType::Directory => return self.directory.open_child(name).map(Some),
                FileType::RegularFile => (),
                _ => return Err(unverified_entry()),
            }
        }
        Ok(None)
    }

    #[cfg(windows)]
    fn next_directory(&mut self, cancel: &AtomicBool) -> io::Result<Option<OpenDirectory>> {
        for entry in self.entries.by_ref() {
            check_cancel(cancel)?;
            let entry = entry?;
            let metadata = entry.metadata()?;
            if crate::storage::is_link(&metadata) {
                return Err(unverified_entry());
            }
            if metadata.is_dir() {
                return self.directory.open_child(&entry.file_name()).map(Some);
            }
            if !metadata.is_file() {
                return Err(unverified_entry());
            }
        }
        Ok(None)
    }
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn unverified_entry() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected a real directory or regular file",
    )
}
