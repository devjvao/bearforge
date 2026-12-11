pub(crate) mod publication;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{entry_identity, publish_directory, remove_empty_directory};

use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectoryIdentity {
    pub volume: u64,
    pub file: u64,
    pub created: u64,
}

pub(crate) struct OpenDirectory {
    pub path: PathBuf,
    pub identity: DirectoryIdentity,
    _handle: File,
}

pub(crate) fn open_directory(path: &Path) -> io::Result<OpenDirectory> {
    open_checked(path, false)
}

pub(crate) fn open_writable_local_directory(path: &Path) -> io::Result<OpenDirectory> {
    open_checked(path, true)
}

fn open_checked(path: &Path, for_bare_storage: bool) -> io::Result<OpenDirectory> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose an absolute directory",
        ));
    }
    check_directory_chain(path)?;
    #[cfg(windows)]
    return windows::open_directory(path, for_bare_storage);
    #[cfg(unix)]
    {
        let handle = File::open(path)?;
        let metadata = handle.metadata()?;
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a real directory",
            ));
        }
        if for_bare_storage {
            check_unix_storage(&handle)?;
        }
        Ok(OpenDirectory {
            path: fs::canonicalize(path)?,
            identity: unix_identity(&metadata),
            _handle: handle,
        })
    }
}

#[cfg(unix)]
fn unix_identity(metadata: &Metadata) -> DirectoryIdentity {
    use std::os::unix::fs::MetadataExt;
    let created = metadata.created().ok().and_then(|time| {
        let duration = time.duration_since(std::time::UNIX_EPOCH).ok()?;
        u64::try_from(duration.as_nanos()).ok()
    });
    DirectoryIdentity {
        volume: metadata.dev(),
        file: metadata.ino(),
        created: created.unwrap_or(0),
    }
}

// The caller has verified the parent. Observe the entry itself, including a
// foreign file or dangling link, without opening its contents or following it.
#[cfg(unix)]
pub(crate) fn entry_identity(path: &Path) -> io::Result<DirectoryIdentity> {
    fs::symlink_metadata(path).map(|meta| unix_identity(&meta))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn check_unix_storage(handle: &File) -> io::Result<()> {
    use std::{mem::MaybeUninit, os::fd::AsRawFd};

    let fd = handle.as_raw_fd();
    let mut fs = MaybeUninit::<libc::statfs>::uninit();
    // The open directory owns fd. fstatfs initializes the output on success.
    if unsafe { libc::fstatfs(fd, fs.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let fs = unsafe { fs.assume_init() };
    #[cfg(target_os = "macos")]
    let local = fs.f_flags & libc::MNT_LOCAL as u32 != 0;
    #[cfg(target_os = "linux")]
    let local = {
        // Linux has no local-mount flag. Accept recognized disk and local test
        // filesystems. A network or unrecognized filesystem cannot qualify.
        const XFS: u32 = 0x58465342;
        const ZFS: u32 = 0x2fc12fc1;
        const EXFAT: u32 = 0x2011bab0;
        const NTFS: u32 = 0x5346544e;
        let magic = fs.f_type as u32;
        [
            libc::EXT4_SUPER_MAGIC as u32,
            libc::BTRFS_SUPER_MAGIC as u32,
            libc::F2FS_SUPER_MAGIC as u32,
            libc::BCACHEFS_SUPER_MAGIC as u32,
            libc::MSDOS_SUPER_MAGIC as u32,
            libc::OVERLAYFS_SUPER_MAGIC as u32,
            libc::TMPFS_MAGIC as u32,
            XFS,
            ZFS,
            EXFAT,
            NTFS,
        ]
        .contains(&magic)
    };
    if !local {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "choose a folder on a supported local filesystem",
        ));
    }
    // Check effective process credentials against this directory without a test write.
    if unsafe { libc::faccessat(fd, c".".as_ptr(), libc::W_OK | libc::X_OK, libc::AT_EACCESS) } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn check_unix_storage(_handle: &File) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "bare storage verification is unavailable on this platform",
    ))
}

pub(crate) fn check_directory_chain(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    windows::require_local_drive(path, false)?;
    let ancestors: Vec<_> = path.ancestors().collect();
    for ancestor in ancestors.into_iter().rev() {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("expected a real directory at {}", ancestor.display()),
            ));
        }
    }
    Ok(())
}

pub(crate) fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

pub(crate) fn ensure_state_directory(path: &Path) -> io::Result<()> {
    match check_directory_chain(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(e)?;
            ensure_state_directory(parent)?;
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            check_directory_chain(path)?;
        }
        Err(e) => return Err(e),
    }
    // A retry can see a directory whose creation previously failed to sync.
    if let Some(parent) = path.parent() {
        sync_directory(parent)?;
    }
    Ok(())
}

/// Persist changes to the names in this directory on POSIX filesystems.
pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

pub(crate) fn paths_equal(first: &Path, second: &Path) -> bool {
    #[cfg(windows)]
    return first.as_os_str().eq_ignore_ascii_case(second.as_os_str());
    #[cfg(not(windows))]
    return first == second;
}

pub(crate) fn lock_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    protect_against_reparse(&mut options);
    options
}

pub(crate) fn protect_against_reparse(options: &mut OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(windows))]
    let _ = options;
}

pub(crate) fn require_regular_file(metadata: &Metadata) -> io::Result<()> {
    if metadata.is_file() && !is_link(metadata) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ))
    }
}
