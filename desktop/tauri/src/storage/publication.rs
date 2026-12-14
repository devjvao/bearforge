use crate::storage::{self, DirectoryIdentity, OpenDirectory, require_leaf};
use std::{ffi::OsStr, io, path::Path};

pub(crate) fn publish_child(
    parent: &OpenDirectory,
    source: &OsStr,
    destination: &OsStr,
    expected: &DirectoryIdentity,
) -> io::Result<()> {
    require_leaf(source)?;
    require_leaf(destination)?;
    let stage = parent.open_child(source);
    parent.verify_location()?;
    let stage = stage?;
    if &stage.identity != expected {
        return Err(io::Error::other(
            "The staged directory was replaced before publication.",
        ));
    }
    if stage.entry_names()?.next().transpose()?.is_some() {
        return Err(io::Error::other("The staged directory is no longer empty."));
    }
    stage.verify_location()?;
    parent.verify_location()?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{RenameFlags, renameat_with};
        stage.verify_location()?;
        Ok(renameat_with(
            parent.handle(),
            source,
            parent.handle(),
            destination,
            RenameFlags::NOREPLACE,
        )?)
    }
    #[cfg(windows)]
    {
        // The native rename acquires its own DELETE handle and verifies the identity.
        drop(stage);
        publish(
            &parent.path.join(source),
            &parent.path.join(destination),
            expected,
        )
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Atomic directory publication is unavailable on this platform.",
    ))
}

// A vacancy check alone cannot reserve a destination. All supported platforms
// supply a same-volume rename that fails if another entry won the name.
#[cfg(windows)]
pub(crate) fn publish(
    source: &Path,
    destination: &Path,
    expected: &DirectoryIdentity,
) -> io::Result<()> {
    storage::publish_directory(source, destination, expected)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn publish(
    source: &Path,
    destination: &Path,
    expected: &DirectoryIdentity,
) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(destination.as_os_str().as_bytes())?;
    let stage = storage::open_directory(source)?;
    if &stage.identity != expected {
        return Err(io::Error::other(
            "The staged directory was replaced before publication.",
        ));
    }
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(crate) fn publish(_: &Path, _: &Path, _: &DirectoryIdentity) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Atomic clone publication is unavailable on this platform.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::open_directory;
    use std::fs;

    #[test]
    fn publication_moves_only_the_reviewed_directory_and_preserves_an_occupied_name() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let staged = root.join("clone stage");
        let destination = root.join("cloned.git");
        let original = root.join("original");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("original"), b"reviewed").unwrap();
        let identity = open_directory(&staged).unwrap().identity;
        fs::rename(&staged, &original).unwrap();
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("unrelated"), b"keep me").unwrap();
        assert!(publish(&staged, &destination, &identity).is_err());
        assert!(!destination.exists());
        assert_eq!(fs::read(staged.join("unrelated")).unwrap(), b"keep me");
        fs::create_dir(&destination).unwrap();
        assert!(publish(&original, &destination, &identity).is_err());
        assert_eq!(fs::read(original.join("original")).unwrap(), b"reviewed");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
        fs::remove_dir(&destination).unwrap();
        publish(&original, &destination, &identity).unwrap();
        assert_eq!(open_directory(&destination).unwrap().identity, identity);
    }
}
