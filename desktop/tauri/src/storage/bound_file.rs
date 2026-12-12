use std::{ffi::OsStr, fs::File, io};

#[cfg(windows)]
use std::fs;

use super::{OpenDirectory, require_leaf, require_regular_file};

#[cfg(unix)]
use rustix::fs::{self, AtFlags, Dir, Mode, OFlags};
#[cfg(unix)]
use std::{ffi::OsString, os::unix::fs::MetadataExt};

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

    pub(crate) fn ensure_child(&self, name: &OsStr) -> io::Result<OpenDirectory> {
        require_leaf(name)?;
        #[cfg(unix)]
        let result = fs::mkdirat(self.handle(), name, Mode::from_bits_truncate(0o777))
            .map_err(io::Error::from);
        #[cfg(windows)]
        let result = fs::create_dir(self.path.join(name));
        match result {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
        self.open_child(name)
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
    #[cfg(unix)]
    name: OsString,
    #[cfg(unix)]
    file: File,
    #[cfg(windows)]
    file: tempfile::NamedTempFile,
}

impl<'a> StagedFile<'a> {
    pub(crate) fn new(directory: &'a OpenDirectory) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let name = OsString::from(format!(".write-{}", uuid::Uuid::new_v4()));
            let file = File::from(fs::openat(
                directory.handle(),
                &name,
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_bits_truncate(0o600),
            )?);
            Ok(Self {
                directory,
                name,
                file,
            })
        }
        #[cfg(windows)]
        {
            let file = tempfile::NamedTempFile::new_in(&directory.path)?;
            Ok(Self { directory, file })
        }
    }

    pub(crate) fn file_mut(&mut self) -> &mut File {
        #[cfg(unix)]
        return &mut self.file;
        #[cfg(windows)]
        return self.file.as_file_mut();
    }

    pub(crate) fn publish(
        self,
        destination: &OpenDirectory,
        name: &OsStr,
        exclusive: bool,
    ) -> io::Result<()> {
        require_leaf(name)?;
        self.directory.verify_location()?;
        destination.verify_location()?;
        #[cfg(unix)]
        {
            if !self.still_owns_name() {
                return Err(io::Error::other("the staged file name changed"));
            }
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
            let path = destination.path.join(name);
            let result = if exclusive {
                self.file.persist_noclobber(path)
            } else {
                self.file.persist(path)
            };
            result.map(drop).map_err(|error| error.error)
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

    #[cfg(unix)]
    fn still_owns_name(&self) -> bool {
        let Ok(metadata) = self.file.metadata() else {
            return false;
        };
        self.directory
            .open_regular_file(&self.name)
            .and_then(|observed| observed.metadata())
            .is_ok_and(|observed| {
                observed.dev() == metadata.dev() && observed.ino() == metadata.ino()
            })
    }
}

#[cfg(unix)]
impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if self.still_owns_name() {
            let _ = self.directory.unlink_entry(&self.name);
        }
    }
}
