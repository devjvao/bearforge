use super::Git;
use std::path::Path;

impl Git {
    pub(super) fn branch_name_conflicts(
        &self,
        bare: &Path,
        requested: &str,
        other: &str,
        reftable: &mut Option<bool>,
    ) -> Result<bool, String> {
        let mut directory = bare.to_owned();
        let mut requested = requested.split('/');
        let mut other = other.split('/');
        loop {
            let (Some(a), Some(b)) = (requested.next(), other.next()) else {
                // Git forbids an exact directory/file ref conflict on all backends.
                return Ok(true);
            };
            if a == b {
                directory.push(a);
                continue;
            }
            if a.to_lowercase() != b.to_lowercase() {
                return Ok(false);
            }
            if reftable.is_none() {
                // Older files-only Git returns the unknown option unchanged.
                *reftable = Some(
                    self.inspect_clone(bare, &["rev-parse", "--show-ref-format"])?
                        .trim_ascii_end()
                        == b"reftable",
                );
            }
            if *reftable == Some(true) {
                return Ok(false);
            }
            // A files ref must keep the reviewed spelling at every path
            // component, including directories shared with sibling branches.
            return Ok(case_sensitive(&directory) != Some(true));
        }
    }
}

#[cfg(windows)]
pub(super) fn case_sensitive(path: &Path) -> Option<bool> {
    use std::{
        fs::OpenOptions,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FileCaseSensitiveInfo, GetFileInformationByHandleEx,
    };
    if crate::storage::check_directory_chain(path).is_err() {
        return None;
    }
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return None;
    };
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    // The open directory handle is valid until the query completes. Flag 1
    // is FILE_CS_FLAG_CASE_SENSITIVE_DIR from the Windows SDK.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileCaseSensitiveInfo,
            (&raw mut info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    };
    (ok != 0).then_some(info.Flags & 1 != 0)
}

#[cfg(target_os = "macos")]
pub(super) fn case_sensitive(path: &Path) -> Option<bool> {
    use std::{fs::File, os::fd::AsRawFd};
    let dir = File::open(path).ok()?;
    match unsafe { libc::fpathconf(dir.as_raw_fd(), libc::_PC_CASE_SENSITIVE) } {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
pub(super) fn case_sensitive(path: &Path) -> Option<bool> {
    use std::{fs::File, mem::MaybeUninit, os::fd::AsRawFd};
    let Ok(file) = File::open(path) else {
        return None;
    };
    let fd = file.as_raw_fd();
    let mut fs = MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::fstatfs(fd, fs.as_mut_ptr()) } != 0 {
        return None;
    }
    match unsafe { fs.assume_init() }.f_type as u32 {
        x if x == libc::TMPFS_MAGIC as u32 => Some(true),
        x if x == libc::EXT4_SUPER_MAGIC as u32 || x == libc::F2FS_SUPER_MAGIC as u32 => {
            let mut flags: libc::c_long = 0;
            const FS_CASEFOLD_FL: libc::c_long = 0x40000000;
            (unsafe { libc::ioctl(fd, libc::FS_IOC_GETFLAGS, &raw mut flags) } == 0)
                .then_some(flags & FS_CASEFOLD_FL == 0)
        }
        // An existing real entry can prove distinct spellings without
        // creating a probe. Packed refs alone give no such evidence here.
        _ => std::fs::read_dir(path).ok()?.flatten().find_map(|entry| {
            let name = entry.file_name();
            let mut bytes = name.to_str()?.as_bytes().to_vec();
            *bytes.iter_mut().find(|b| b.is_ascii_alphabetic())? ^= 0x20;
            std::fs::symlink_metadata(path.join(String::from_utf8(bytes).ok()?))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                .then_some(true)
        }),
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(super) fn case_sensitive(_path: &Path) -> Option<bool> {
    None
}
