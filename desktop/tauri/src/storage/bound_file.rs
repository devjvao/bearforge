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
        match self.create_child_exclusive(name) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
        self.open_child(name)
    }

    pub(crate) fn create_child_exclusive(&self, name: &OsStr) -> io::Result<()> {
        require_leaf(name)?;
        #[cfg(unix)]
        return fs::mkdirat(self.handle(), name, Mode::from_bits_truncate(0o777))
            .map_err(io::Error::from);
        #[cfg(windows)]
        return fs::create_dir(self.path.join(name));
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
        self.directory.verify_location().map_err(&io_error)?;
        destination.verify_location().map_err(&io_error)?;
        if !self.still_owns_name() {
            return Err(io_error(io::Error::other("the staged file name changed")));
        }
        verify()?;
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
