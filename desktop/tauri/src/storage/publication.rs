use crate::storage::{self, DirectoryIdentity};
use std::{io, path::Path};

/// Retain a verified Git administrative directory without replacing any
/// existing entry. Keep both parents bound through the move.
pub(crate) fn retain_child(
    from: &storage::OpenDirectory,
    name: &std::ffi::OsStr,
    expected: &DirectoryIdentity,
    to: &storage::OpenDirectory,
    retained: &std::ffi::OsStr,
) -> io::Result<()> {
    storage::require_leaf(name)?;
    storage::require_leaf(retained)?;
    from.verify_location()?;
    to.verify_location()?;
    if &from.open_child(name)?.identity != expected {
        return Err(io::Error::other(
            "The Git registration changed before retention.",
        ));
    }
    #[cfg(windows)]
    publish(&from.path.join(name), &to.path.join(retained), expected)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{RenameFlags, renameat_with};
        if !from.owner_controls_names()? || !to.owner_controls_names()? {
            return Err(io::Error::other(
                "The Git metadata folders allow changes by other users.",
            ));
        }
        renameat_with(
            from.handle(),
            name,
            to.handle(),
            retained,
            RenameFlags::NOREPLACE,
        )?;
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    return Err(io::Error::other(
        "Exclusive directory retention is unavailable.",
    ));
    from.verify_location()?;
    to.verify_location()?;
    if &to.open_child(retained)?.identity != expected {
        return Err(io::Error::other("The retained Git registration changed."));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn publish_private_child(
    source_parent: &storage::OpenDirectory,
    source: &std::ffi::OsStr,
    stage: &storage::OpenDirectory,
    destination_parent: &storage::OpenDirectory,
    destination: &std::ffi::OsStr,
) -> io::Result<()> {
    storage::require_leaf(source)?;
    storage::require_leaf(destination)?;
    source_parent.verify_location()?;
    if !source_parent.has_owner_only_access()?
        || source_parent.open_child(source)?.identity != stage.identity
    {
        return Err(io::Error::other(
            "The private staging directory changed before publication.",
        ));
    }
    if stage.entry_names()?.next().transpose()?.is_some() {
        return Err(io::Error::other("The staged directory is no longer empty."));
    }
    stage.verify_location()?;
    destination_parent.verify_location()?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{RenameFlags, renameat_with};
        // The held source parent is private to this account. POSIX name-based
        // rename cannot exclude a privileged process or another process of this UID.
        Ok(renameat_with(
            source_parent.handle(),
            source,
            destination_parent.handle(),
            destination,
            RenameFlags::NOREPLACE,
        )?)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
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
