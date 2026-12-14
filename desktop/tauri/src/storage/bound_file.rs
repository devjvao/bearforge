use std::ffi::OsString;
use std::{ffi::OsStr, fs::File, io};

#[cfg(windows)]
use std::fs;

use super::{OpenDirectory, require_leaf, require_regular_file};

#[cfg(unix)]
use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};

impl OpenDirectory {
    pub(crate) fn verify_location(&self) -> io::Result<()> {
        if !self.is_current() {
            return Err(io::Error::other("the verified directory location changed"));
        }
        Ok(())
    }

    pub(crate) fn sync_entries(&self) -> io::Result<()> {
        #[cfg(unix)]
        return self.handle().sync_all();
        #[cfg(windows)]
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn open_flush_handle(&self) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        self.verify_location()?;
        let handle = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.path)?;
        let metadata = handle.metadata()?;
        if !metadata.is_dir()
            || super::is_link(&metadata)
            || super::opened_file_identity(&handle)? != self.identity
        {
            return Err(io::Error::other("the verified directory changed"));
        }
        Ok(handle)
    }

    pub(crate) fn ensure_child(&self, name: &OsStr) -> io::Result<OpenDirectory> {
        #[cfg(unix)]
        let created = self
            .create_child_exclusive(name, Mode::from_bits_truncate(0o777))
            .and_then(|()| self.open_child(name));
        #[cfg(windows)]
        let created = self
            .create_child_handle(name)
            .and_then(Self::from_created_handle);
        match created {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => self.open_child(name),
            result => result,
        }
    }

    #[cfg(unix)]
    pub(crate) fn create_child_exclusive(&self, name: &OsStr, mode: Mode) -> io::Result<()> {
        require_leaf(name)?;
        fs::mkdirat(self.handle(), name, mode).map_err(io::Error::from)
    }

    #[cfg(windows)]
    pub(crate) fn create_child_handle(&self, name: &OsStr) -> io::Result<File> {
        require_leaf(name)?;
        super::windows::create_directory(self, name)
    }

    #[cfg(windows)]
    pub(crate) fn from_created_handle(handle: File) -> io::Result<Self> {
        super::windows::opened_directory(handle, false)
    }

    #[cfg(unix)]
    pub(crate) fn owner_controls_names(&self) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;

        let metadata = self.handle().metadata()?;
        // geteuid takes no arguments and has no memory requirements.
        let owner = unsafe { libc::geteuid() };
        // A sticky directory owned by root also prevents other unprivileged
        // users from renaming an entry owned by this process's user.
        Ok((metadata.uid() == owner || metadata.uid() == 0)
            && (metadata.mode() & 0o022 == 0 || metadata.mode() & 0o1000 != 0)
            && no_extended_acl(self.handle())?)
    }

    #[cfg(unix)]
    pub(crate) fn has_owner_only_access(&self) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;

        let metadata = self.handle().metadata()?;
        // geteuid takes no arguments and has no memory requirements.
        let owner = unsafe { libc::geteuid() };
        Ok(metadata.uid() == owner
            && metadata.mode() & 0o077 == 0
            && no_extended_acl(self.handle())?)
    }

    #[cfg(unix)]
    pub(crate) fn remove_owned_empty_child(&self, name: &OsStr, child: &Self) -> io::Result<()> {
        require_leaf(name)?;
        self.verify_location()?;
        if !self.owner_controls_names()? || self.open_child(name)?.identity != child.identity {
            return Err(io::Error::other(
                "The directory can no longer be removed safely.",
            ));
        }
        fs::unlinkat(self.handle(), name, AtFlags::REMOVEDIR).map_err(io::Error::from)
    }

    pub(crate) fn has_entry(&self, name: &OsStr) -> io::Result<bool> {
        require_leaf(name)?;
        #[cfg(unix)]
        let entry = fs::statat(self.handle(), name, AtFlags::SYMLINK_NOFOLLOW)
            .map(drop)
            .map_err(io::Error::from);
        #[cfg(windows)]
        let entry = fs::symlink_metadata(self.path.join(name)).map(drop);
        match entry {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn lock_file(&self, name: &OsStr) -> io::Result<File> {
        require_leaf(name)?;
        #[cfg(unix)]
        let file = File::from(fs::openat(
            self.handle(),
            name,
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )?);
        #[cfg(windows)]
        let file = {
            let path = self.path.join(name);
            match fs::symlink_metadata(&path) {
                Ok(metadata) => require_regular_file(&metadata)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            super::lock_options().open(path)?
        };
        require_regular_file(&file.metadata()?)?;
        Ok(file)
    }

    pub(crate) fn has_other_entry(&self, name: &OsStr) -> io::Result<bool> {
        require_leaf(name)?;
        #[cfg(unix)]
        for entry in Dir::read_from(self.handle())? {
            let entry = entry?;
            let filename = entry.file_name().to_bytes();
            if filename != b"." && filename != b".." && filename != name.as_encoded_bytes() {
                return Ok(true);
            }
        }
        #[cfg(windows)]
        for entry in fs::read_dir(&self.path)? {
            if entry?.file_name() != name {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn unlink_entry(&self, name: &OsStr) -> io::Result<()> {
        require_leaf(name)?;
        #[cfg(unix)]
        return Ok(fs::unlinkat(self.handle(), name, AtFlags::empty())?);
        #[cfg(windows)]
        return fs::remove_file(self.path.join(name));
    }
}

#[cfg(target_os = "macos")]
fn no_extended_acl(directory: &File) -> io::Result<bool> {
    use std::{ffi::c_void, os::fd::AsRawFd};

    unsafe extern "C" {
        fn acl_get_fd(fd: libc::c_int) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> libc::c_int;
    }

    // macOS ACLs can allow access beyond the mode bits. A held descriptor
    // identifies the directory whose extended ACL is being checked.
    let acl = unsafe { acl_get_fd(directory.as_raw_fd()) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOENT) => Ok(true),
            Some(libc::ENOTSUP) => Ok(false),
            _ => Err(error),
        };
    }
    // A non-null ACL is allocated by acl_get_fd and must be released with acl_free.
    unsafe { acl_free(acl) };
    Ok(false)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn no_extended_acl(_: &File) -> io::Result<bool> {
    // Linux POSIX ACLs cannot grant a named account access beyond the mode's
    // group mask. The ownership and mode check already rejects those grants.
    Ok(true)
}

pub(crate) struct StagedFile<'a> {
    directory: &'a OpenDirectory,
    name: OsString,
    file: File,
}

impl<'a> StagedFile<'a> {
    pub(crate) fn new(directory: &'a OpenDirectory) -> io::Result<Self> {
        let name = OsString::from(format!(".write-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        let file = File::from(fs::openat(
            directory.handle(),
            &name,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )?);
        #[cfg(windows)]
        let file = fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(directory.path.join(&name))?;
        Ok(Self {
            directory,
            name,
            file,
        })
    }

    pub(crate) fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    #[cfg(windows)]
    pub(crate) fn verify_delete_access(&self) -> io::Result<()> {
        let identity = super::opened_file_identity(&self.file)?;
        super::windows::open_owned_regular_file_for_delete(self.directory, &self.name, &identity)
            .map(drop)
    }

    pub(crate) fn publish(
        self,
        destination: &OpenDirectory,
        name: &OsStr,
        exclusive: bool,
    ) -> io::Result<()> {
        self.publish_when(destination, name, exclusive, || Ok(()), |error| error)
    }

    pub(crate) fn publish_when<E>(
        self,
        destination: &OpenDirectory,
        name: &OsStr,
        exclusive: bool,
        verify: impl FnOnce() -> Result<(), E>,
        io_error: impl Fn(io::Error) -> E,
    ) -> Result<(), E> {
        require_leaf(name).map_err(&io_error)?;
        let verify_locations = || {
            if !self.still_owns_name() {
                return Err(io_error(io::Error::other("the staged file name changed")));
            }
            self.directory.verify_location().map_err(&io_error)?;
            destination.verify_location().map_err(&io_error)
        };
        verify_locations()?;
        verify()?;
        verify_locations()?;
        self.publish_verified(destination, name, exclusive)
            .map_err(io_error)
    }

    fn publish_verified(
        &self,
        destination: &OpenDirectory,
        name: &OsStr,
        exclusive: bool,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            if exclusive {
                self.publish_exclusive(destination, name)?;
            } else {
                fs::renameat(
                    self.directory.handle(),
                    &self.name,
                    destination.handle(),
                    name,
                )?;
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
            };

            let wide = |path: &OsStr| path.encode_wide().chain([0]).collect::<Vec<_>>();
            let source = wide(self.directory.path.join(&self.name).as_os_str());
            let path = wide(destination.path.join(name).as_os_str());
            let flags = MOVEFILE_WRITE_THROUGH
                | if exclusive {
                    0
                } else {
                    MOVEFILE_REPLACE_EXISTING
                };
            // The two NUL-terminated UTF-16 buffers stay alive throughout the call.
            // A same-volume write-through move publishes the already-synced file.
            if unsafe { MoveFileExW(source.as_ptr(), path.as_ptr(), flags) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    #[cfg(unix)]
    fn publish_exclusive(&self, destination: &OpenDirectory, name: &OsStr) -> io::Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::{fs::RenameFlags, io::Errno};
            match fs::renameat_with(
                self.directory.handle(),
                &self.name,
                destination.handle(),
                name,
                RenameFlags::NOREPLACE,
            ) {
                Ok(()) => return Ok(()),
                Err(Errno::NOSYS | Errno::NOTSUP | Errno::INVAL) => (),
                Err(error) => return Err(error.into()),
            }
        }
        // A hard link also preserves an occupied destination. Drop unlinks
        // the original temporary name in its verified directory.
        fs::linkat(
            self.directory.handle(),
            &self.name,
            destination.handle(),
            name,
            AtFlags::empty(),
        )?;
        Ok(())
    }

    fn still_owns_name(&self) -> bool {
        let Ok(identity) = super::opened_file_identity(&self.file) else {
            return false;
        };
        self.directory
            .open_regular_file(&self.name)
            .and_then(|observed| super::opened_file_identity(&observed))
            .is_ok_and(|observed| observed == identity)
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if self.still_owns_name() {
            let _ = self.directory.unlink_entry(&self.name);
        }
    }
}

#[cfg(test)]
mod staged_publication_tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_publish_hook_cannot_substitute_the_staged_file() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        let directory = crate::storage::open_directory(&path).unwrap();
        let staged = StagedFile::new(&directory).unwrap();
        let stage_name = path.join(&staged.name);
        let retained = path.join("retained");
        let target = OsStr::new("registry");
        fs::write(path.join(target), b"current registry").unwrap();

        let error = staged
            .publish_when(
                &directory,
                target,
                false,
                || {
                    fs::rename(&stage_name, &retained)?;
                    fs::write(&stage_name, b"unrelated file")
                },
                |error| error,
            )
            .unwrap_err();

        assert!(error.to_string().contains("staged file name changed"));
        assert_eq!(fs::read(path.join(target)).unwrap(), b"current registry");
        assert_eq!(fs::read(stage_name).unwrap(), b"unrelated file");
        assert!(retained.is_file());
    }
}
