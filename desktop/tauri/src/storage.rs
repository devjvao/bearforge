pub(crate) mod bound_file;
pub(crate) mod names;
pub(crate) mod publication;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{
    entry_identity, publish_directory, remove_empty_directory, remove_owned_regular_file,
};

use std::{
    ffi::{OsStr, OsString},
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

impl OpenDirectory {
    #[cfg(unix)]
    pub(crate) fn handle(&self) -> &File {
        &self._handle
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn check_search_access(&self) -> io::Result<()> {
        check_unix_directory_access(&self._handle, libc::X_OK)
    }

    pub(crate) fn is_current(&self) -> bool {
        open_directory(&self.path).is_ok_and(|current| {
            current.identity == self.identity && paths_equal(&current.path, &self.path)
        })
    }

    pub(crate) fn entry_names(
        &self,
    ) -> io::Result<impl Iterator<Item = io::Result<OsString>> + use<>> {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;

            Ok(
                rustix::fs::Dir::read_from(self.handle())?.filter_map(|entry| match entry {
                    Ok(entry) => {
                        let name = OsStr::from_bytes(entry.file_name().to_bytes());
                        (name != "." && name != "..").then(|| Ok(name.to_owned()))
                    }
                    Err(error) => Some(Err(error.into())),
                }),
            )
        }
        #[cfg(windows)]
        {
            Ok(fs::read_dir(&self.path)?.map(|entry| entry.map(|entry| entry.file_name())))
        }
    }

    pub(crate) fn open_child(&self, name: &OsStr) -> io::Result<Self> {
        require_leaf(name)?;
        let path = self.path.join(name);
        #[cfg(unix)]
        {
            let handle = rustix::fs::openat(
                self.handle(),
                name,
                unix_directory_flags(),
                rustix::fs::Mode::empty(),
            )?;
            Self::from_unix_handle(path, handle.into())
        }
        #[cfg(windows)]
        {
            let child = windows::open_directory(&path, false)?;
            if !child
                .path
                .parent()
                .is_some_and(|parent| paths_equal(parent, &self.path))
                || !self.is_current()
            {
                return Err(io::Error::other(
                    "The directory path changed during inspection.",
                ));
            }
            Ok(child)
        }
    }

    pub(crate) fn open_regular_file(&self, name: &OsStr) -> io::Result<File> {
        require_leaf(name)?;
        #[cfg(unix)]
        let file: File = {
            use rustix::fs::{Mode, OFlags, openat};
            // A FIFO substituted for a regular file must not block before the
            // file type can be checked. Final-component links are never followed.
            openat(
                self.handle(),
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )?
            .into()
        };
        #[cfg(windows)]
        let file = windows::open_child_file(self, name)?;
        require_regular_file(&file.metadata()?)?;
        Ok(file)
    }

    #[cfg(unix)]
    fn from_unix_handle(path: PathBuf, handle: File) -> io::Result<Self> {
        Ok(Self {
            path,
            identity: unix_identity(&handle.metadata()?),
            _handle: handle,
        })
    }
}

fn require_leaf(name: &OsStr) -> io::Result<()> {
    if Path::new(name).components().next() == Some(Component::Normal(name)) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a directory entry name",
        ))
    }
}

pub(crate) fn open_directory(path: &Path) -> io::Result<OpenDirectory> {
    open_checked(path, false)
}

pub(crate) fn open_writable_local_directory(path: &Path) -> io::Result<OpenDirectory> {
    open_checked(path, true)
}

fn open_checked(path: &Path, for_bare_storage: bool) -> io::Result<OpenDirectory> {
    require_absolute(path)?;
    #[cfg(windows)]
    {
        check_directory_chain(path)?;
        windows::open_directory(path, for_bare_storage)
    }
    #[cfg(unix)]
    {
        let clean_path: PathBuf = path.components().collect();
        let handle = open_unix_path(&clean_path, unix_directory_flags())?;
        let directory = OpenDirectory::from_unix_handle(clean_path, handle)?;
        if for_bare_storage {
            check_unix_storage(directory.handle())?;
        }
        Ok(directory)
    }
}

pub(crate) fn inspect_directory_identity(path: &Path) -> io::Result<DirectoryIdentity> {
    #[cfg(unix)]
    {
        require_absolute(path)?;
        let directory = open_unix_path(path, unix_ancestor_flags())?;
        Ok(unix_identity(&directory.metadata()?))
    }
    #[cfg(windows)]
    open_directory(path).map(|directory| directory.identity)
}

fn require_absolute(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose an absolute directory",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn open_unix_path(path: &Path, leaf_flags: rustix::fs::OFlags) -> io::Result<File> {
    use rustix::fs::{Mode, open, openat};

    let mut names = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .peekable();
    let flags = |more| {
        if more {
            unix_ancestor_flags()
        } else {
            leaf_flags
        }
    };
    let mut handle = open("/", flags(names.peek().is_some()), Mode::empty())?;
    while let Some(name) = names.next() {
        handle = openat(&handle, name, flags(names.peek().is_some()), Mode::empty())?;
    }
    Ok(handle.into())
}

#[cfg(unix)]
fn unix_directory_flags() -> rustix::fs::OFlags {
    use rustix::fs::OFlags;

    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

#[cfg(unix)]
fn unix_ancestor_flags() -> rustix::fs::OFlags {
    use rustix::fs::OFlags;

    #[cfg(target_os = "linux")]
    let access = OFlags::PATH;
    #[cfg(target_os = "macos")]
    let access = OFlags::from_bits_retain(libc::O_SEARCH as _);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let access = OFlags::RDONLY;
    unix_directory_flags() | access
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

pub(crate) fn opened_file_identity(file: &File) -> io::Result<DirectoryIdentity> {
    #[cfg(unix)]
    return file.metadata().map(|metadata| unix_identity(&metadata));
    #[cfg(windows)]
    windows::opened_file_identity(file)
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
    check_unix_directory_access(handle, libc::W_OK | libc::X_OK)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_unix_directory_access(handle: &File, mode: libc::c_int) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    // Check the held directory using effective credentials and without a probe file.
    if unsafe { libc::faccessat(handle.as_raw_fd(), c".".as_ptr(), mode, libc::AT_EACCESS) } != 0 {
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
    ensure_directory(path, |path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(path)
        }
        #[cfg(not(unix))]
        fs::create_dir(path)
    })
}

fn ensure_directory(path: &Path, create: fn(&Path) -> io::Result<()>) -> io::Result<()> {
    match check_directory_chain(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(e)?;
            ensure_directory(parent, |path| fs::create_dir(path))?;
            match create(path) {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{ffi::CString, io::Read, os::unix::ffi::OsStrExt};

    #[test]
    fn verified_parent_reads_original_metadata_after_replacement() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let saved = root.join("bare");
        let admin = saved.join("worktrees/api");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("HEAD"), "original").unwrap();
        let bare = open_directory(&saved).unwrap();
        fs::rename(&saved, root.join("moved")).unwrap();
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("HEAD"), "replacement").unwrap();

        let worktrees = bare.open_child(OsStr::new("worktrees")).unwrap();
        let opened_admin = worktrees.open_child(OsStr::new("api")).unwrap();
        let mut head = String::new();
        opened_admin
            .open_regular_file(OsStr::new("HEAD"))
            .unwrap()
            .read_to_string(&mut head)
            .unwrap();
        assert_eq!(head, "original");
        assert!(!bare.is_current());
        assert!(!worktrees.is_current());
        assert!(!opened_admin.is_current());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn directory_open_accepts_a_traversal_only_ancestor() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let ancestor = root.join("ancestor");
        let leaf = ancestor.join("leaf");
        fs::create_dir_all(&leaf).unwrap();
        fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o100)).unwrap();
        let cannot_list = fs::read_dir(&ancestor).is_err();
        let directory = open_directory(&leaf);
        fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o700)).unwrap();
        if cannot_list {
            assert_eq!(directory.unwrap().path, leaf);
        }
    }

    #[test]
    fn directory_and_metadata_opens_reject_fifos_and_symlinks() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let fifo = root.join("fifo");
        let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // The test owns this name inside its temporary directory.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let directory = open_directory(&root).unwrap();
        assert!(open_directory(&fifo).is_err());
        assert!(directory.open_child(OsStr::new("fifo")).is_err());
        assert!(directory.open_regular_file(OsStr::new("fifo")).is_err());

        fs::write(root.join("target"), "outside the verified entry").unwrap();
        std::os::unix::fs::symlink(root.join("target"), root.join("link")).unwrap();
        assert!(directory.open_regular_file(OsStr::new("link")).is_err());
        assert!(
            directory
                .open_regular_file(OsStr::new("../target"))
                .is_err()
        );
    }
}
