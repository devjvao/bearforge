use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
};

use windows_sys::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FileRenameInfo, GetDriveTypeW,
        GetFileInformationByHandle, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
        SetFileInformationByHandle,
    },
};

use super::{DirectoryIdentity, OpenDirectory};

pub(super) fn require_local_drive(path: &Path, for_bare_storage: bool) -> io::Result<()> {
    if let Some(drive) = drive_letter(path) {
        let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
        if supports_drive(unsafe { GetDriveTypeW(root.as_ptr()) }, for_bare_storage) {
            return Ok(());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "choose a folder on a local drive",
    ))
}

fn supports_drive(kind: u32, for_bare_storage: bool) -> bool {
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;
    matches!(kind, DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_RAMDISK)
        || (!for_bare_storage && kind == DRIVE_CDROM)
}

fn drive_letter(path: &Path) -> Option<u8> {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn open_directory(path: &Path, for_bare_storage: bool) -> io::Result<OpenDirectory> {
    // Hold the selected folder against rename and deletion while its contents
    // are checked and the workspace registration is published.
    let mut options = OpenOptions::new();
    let mut access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
    if for_bare_storage {
        // Request the directory permissions used by cloning without writing a probe.
        access |= FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY;
    }
    let handle = options
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    opened_directory(handle, for_bare_storage)
}

pub(super) fn opened_directory(handle: File, for_bare_storage: bool) -> io::Result<OpenDirectory> {
    let native = handle.as_raw_handle();
    let identity = directory_identity(native)?;
    let path = final_path(native)?;
    require_local_drive(&path, for_bare_storage)?;
    if for_bare_storage {
        require_writable_volume(native)?;
    }
    Ok(OpenDirectory {
        path,
        identity,
        _handle: handle,
    })
}

pub(super) fn create_directory(parent: &OpenDirectory, name: &OsStr) -> io::Result<File> {
    use std::{mem::size_of, ptr};
    use windows_sys::{
        Wdk::{
            Foundation::OBJECT_ATTRIBUTES,
            Storage::FileSystem::{
                FILE_CREATE, FILE_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
            },
        },
        Win32::{
            Foundation::{
                OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError, UNICODE_STRING,
            },
            Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, SYNCHRONIZE},
            System::IO::IO_STATUS_BLOCK,
        },
    };

    let mut name = name.encode_wide().collect::<Vec<_>>();
    let length = u16::try_from(std::mem::size_of_val(name.as_slice()))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "directory name is too long"))?;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent._handle.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut status = IO_STATUS_BLOCK::default();
    let mut handle = ptr::null_mut();
    // The relative name, attributes and out parameters outlive the synchronous call.
    // FILE_CREATE opens only a new directory and returns that directory's handle.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attributes,
            &mut status,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_CREATE,
            FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(result) } as i32,
        ));
    }
    // Success returned a new owned handle with no delete sharing.
    Ok(unsafe { File::from_raw_handle(handle) })
}

pub(super) fn open_child_file(parent: &OpenDirectory, name: &OsStr) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(parent.path.join(name))?;
    let path = final_path(file.as_raw_handle())?;
    if !path
        .parent()
        .is_some_and(|actual| super::paths_equal(actual, &parent.path))
        || !parent.is_current()
    {
        return Err(io::Error::other(
            "The directory path changed during inspection.",
        ));
    }
    Ok(file)
}

fn handle_information(native: HANDLE) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // The open File owns the handle. The API writes to a valid information buffer.
    if unsafe { GetFileInformationByHandle(native, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn directory_identity(native: HANDLE) -> io::Result<DirectoryIdentity> {
    let info = handle_information(native)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a real directory",
        ));
    }
    Ok(file_identity(&info))
}

fn file_identity(info: &BY_HANDLE_FILE_INFORMATION) -> DirectoryIdentity {
    DirectoryIdentity {
        volume: u64::from(info.dwVolumeSerialNumber),
        file: combine(info.nFileIndexHigh, info.nFileIndexLow),
        created: combine(
            info.ftCreationTime.dwHighDateTime,
            info.ftCreationTime.dwLowDateTime,
        ),
    }
}

pub(super) fn opened_file_identity(file: &File) -> io::Result<DirectoryIdentity> {
    Ok(file_identity(&handle_information(file.as_raw_handle())?))
}

pub(crate) fn entry_identity(path: &Path) -> io::Result<DirectoryIdentity> {
    // Inspect a leaf of the verified storage folder. Opening a reparse point
    // itself also works when its target no longer exists.
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    Ok(file_identity(&handle_information(file.as_raw_handle())?))
}

fn checked_delete_handle(path: &Path, expected: &DirectoryIdentity) -> io::Result<File> {
    super::check_directory_chain(path)?;
    let directory = OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let handle = directory.as_raw_handle();
    if &directory_identity(handle)? != expected {
        return Err(io::Error::other("The managed directory was replaced."));
    }

    Ok(directory)
}

pub(crate) fn remove_empty_directory(path: &Path, expected: &DirectoryIdentity) -> io::Result<()> {
    let directory = checked_delete_handle(path, expected)?;
    // The kernel checks emptiness on the identity-verified, no-delete-sharing
    // directory handle. Closing it removes only that directory.
    delete_checked_handle(&directory)
}

pub(crate) fn remove_owned_regular_file(
    parent: &OpenDirectory,
    name: &OsStr,
    expected: &DirectoryIdentity,
) -> io::Result<()> {
    delete_checked_handle(&open_owned_regular_file_for_delete(parent, name, expected)?)
}

pub(super) fn open_owned_regular_file_for_delete(
    parent: &OpenDirectory,
    name: &OsStr,
    expected: &DirectoryIdentity,
) -> io::Result<File> {
    super::require_leaf(name)?;
    parent.verify_location()?;
    let file = OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(parent.path.join(name))?;
    super::require_regular_file(&file.metadata()?)?;
    if &opened_file_identity(&file)? != expected {
        return Err(io::Error::other("the verified file was replaced"));
    }
    parent.verify_location()?;
    Ok(file)
}

fn delete_checked_handle(file: &File) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_DISPOSITION_INFO, FileDispositionInfo};
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn publish_directory(
    source: &Path,
    destination: &Path,
    expected: &DirectoryIdentity,
) -> io::Result<()> {
    let directory = checked_delete_handle(source, expected)?;
    let handle = directory.as_raw_handle();

    // FILE_RENAME_INFO has an in-line variable-length UTF-16 name. A buffer
    // of zeroed header structs supplies its native alignment and leaves both
    // ReplaceIfExists and RootDirectory zero for an exclusive absolute rename.
    let name: Vec<u16> = destination.as_os_str().encode_wide().collect();
    let name_bytes = u32::try_from(std::mem::size_of_val(name.as_slice())).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "clone destination path is too long",
        )
    })?;
    let bytes = std::mem::offset_of!(FILE_RENAME_INFO, FileName) + name_bytes as usize + 2;
    let mut buffer =
        vec![FILE_RENAME_INFO::default(); bytes.div_ceil(std::mem::size_of::<FILE_RENAME_INFO>())];
    let info = buffer.as_mut_ptr();
    // The buffer includes the full header, name and spare zero terminator.
    unsafe {
        (*info).FileNameLength = name_bytes;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*info).FileName).cast(),
            name.len(),
        );
        if SetFileInformationByHandle(handle, FileRenameInfo, info.cast(), bytes as u32) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn require_writable_volume(handle: HANDLE) -> io::Result<()> {
    const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
    let mut flags = 0u32;
    // Only the filesystem flags are requested for the volume containing this directory.
    if unsafe {
        GetVolumeInformationByHandleW(
            handle,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            std::ptr::null_mut(),
            0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if flags & FILE_READ_ONLY_VOLUME != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "choose a writable local drive",
        ));
    }
    Ok(())
}

fn final_path(handle: HANDLE) -> io::Result<PathBuf> {
    // A zero-size query returns the required UTF-16 size including the terminator.
    let required = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, 0) };
    if required == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0u16; required as usize];
    let size = unsafe { GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), required, 0) };
    if size == 0 {
        return Err(io::Error::last_os_error());
    }
    if size >= required {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory path changed during inspection",
        ));
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..size as usize])))
}

fn combine(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_directory_creation_keeps_the_created_handle() {
        let temp = tempfile::tempdir().unwrap();
        let root_path = temp.path().canonicalize().unwrap();
        let root = open_directory(&root_path, true).unwrap();
        let name = OsStr::new("Created");
        let handle = create_directory(&root, name).unwrap();
        let directory = opened_directory(handle, false).unwrap();
        let path = root_path.join(name);
        let moved = root_path.join("Moved");

        assert_eq!(
            open_directory(&path, false).unwrap().identity,
            directory.identity
        );
        assert!(create_directory(&root, name).is_err());
        assert!(std::fs::rename(&path, &moved).is_err());
        drop(directory);
        std::fs::rename(&path, &moved).unwrap();
    }

    #[test]
    fn bare_storage_requires_an_identified_writable_drive_type() {
        for kind in [0, 1, 4, 5, 99] {
            assert!(!supports_drive(kind, true));
        }
        for kind in [2, 3, 6] {
            assert!(supports_drive(kind, true));
        }
        assert!(supports_drive(5, false));
    }

    #[test]
    fn drive_letter_excludes_unc_and_device_namespaces() {
        assert_eq!(drive_letter(Path::new(r"D:\Work")), Some(b'D'));
        assert_eq!(drive_letter(Path::new(r"\\?\D:\Work")), Some(b'D'));
        assert_eq!(drive_letter(Path::new(r"\\server\share\Work")), None);
        assert_eq!(drive_letter(Path::new(r"\\?\UNC\server\share\Work")), None);
        assert_eq!(drive_letter(Path::new(r"\\.\pipe\Work")), None);
    }
}
