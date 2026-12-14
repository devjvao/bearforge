use std::{ffi::OsStr, path::Path};

use super::OpenDirectory;

pub(crate) fn equivalent_child_name(first: &OsStr, second: &OsStr, case_sensitive: bool) -> bool {
    if first == second {
        return true;
    }
    #[cfg(windows)]
    return !case_sensitive && windows_case_equal(first, second);
    #[cfg(unix)]
    {
        // Case sensitivity does not imply byte equality. APFS and ZFS can
        // treat canonically equivalent names alike on case-sensitive volumes.
        let (Some(first), Some(second)) = (first.to_str(), second.to_str()) else {
            return false;
        };
        let normalize = icu_normalizer::DecomposingNormalizer::new_nfd();
        if case_sensitive {
            normalize.normalize(first) == normalize.normalize(second)
        } else {
            use icu_properties::{CodePointSetData, props::DefaultIgnorableCodePoint};

            let mapper = icu_casemap::CaseMapper::new();
            let ignorables = CodePointSetData::new::<DefaultIgnorableCodePoint>();
            let folded_name = |name: &str| {
                let decomposed = normalize.normalize(name);
                let folded = mapper.fold_string(&decomposed);
                let significant: String = folded
                    .chars()
                    .filter(|c| !ignorables.contains(*c))
                    .collect();
                normalize.normalize(&significant).into_owned()
            };
            folded_name(first) == folded_name(second)
        }
    }
}

#[cfg(windows)]
fn windows_case_equal(first: &OsStr, second: &OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

    let first = first.encode_wide().collect::<Vec<_>>();
    let second = second.encode_wide().collect::<Vec<_>>();
    // Both inputs are UTF-16 arrays of the provided lengths.
    (unsafe {
        CompareStringOrdinal(
            first.as_ptr(),
            first.len() as i32,
            second.as_ptr(),
            second.len() as i32,
            1,
        )
    }) == CSTR_EQUAL
}

#[cfg(windows)]
pub(crate) fn case_sensitive(path: &Path) -> Option<bool> {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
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
    windows_case_sensitive(&file)
}

#[cfg(windows)]
pub(crate) fn case_sensitive_in(directory: &OpenDirectory) -> Option<bool> {
    windows_case_sensitive(&directory._handle)
}

#[cfg(windows)]
fn windows_case_sensitive(file: &std::fs::File) -> Option<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_CASE_SENSITIVE_INFO, FileCaseSensitiveInfo, GetFileInformationByHandleEx,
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
pub(crate) fn case_sensitive(path: &Path) -> Option<bool> {
    macos_case_sensitive(&std::fs::File::open(path).ok()?)
}

#[cfg(target_os = "macos")]
pub(crate) fn case_sensitive_in(directory: &OpenDirectory) -> Option<bool> {
    macos_case_sensitive(directory.handle())
}

#[cfg(target_os = "macos")]
fn macos_case_sensitive(file: &std::fs::File) -> Option<bool> {
    use std::os::fd::AsRawFd;

    // The open directory owns the descriptor throughout the query.
    match unsafe { libc::fpathconf(file.as_raw_fd(), libc::_PC_CASE_SENSITIVE) } {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn case_sensitive(path: &Path) -> Option<bool> {
    let file = std::fs::File::open(path).ok()?;
    linux_case_sensitive(&file, || {
        std::fs::read_dir(path).ok()?.flatten().find_map(|entry| {
            let toggled = toggle_ascii_case(&entry.file_name())?;
            std::fs::symlink_metadata(path.join(toggled))
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                .then_some(true)
        })
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn case_sensitive_in(directory: &OpenDirectory) -> Option<bool> {
    linux_case_sensitive(directory.handle(), || {
        directory.entry_names().ok()?.flatten().find_map(|name| {
            let toggled = toggle_ascii_case(&name)?;
            (!directory.has_entry(OsStr::new(&toggled)).ok()?).then_some(true)
        })
    })
}

#[cfg(target_os = "linux")]
fn linux_case_sensitive(
    file: &std::fs::File,
    case_sensitive_entry: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    use std::{mem::MaybeUninit, os::fd::AsRawFd};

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
        // An existing real entry can prove distinct spellings without a write.
        _ => case_sensitive_entry(),
    }
}

#[cfg(target_os = "linux")]
fn toggle_ascii_case(name: &OsStr) -> Option<String> {
    let mut bytes = name.to_str()?.as_bytes().to_vec();
    *bytes.iter_mut().find(|byte| byte.is_ascii_alphabetic())? ^= 0x20;
    String::from_utf8(bytes).ok()
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(crate) fn case_sensitive(_path: &Path) -> Option<bool> {
    None
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(crate) fn case_sensitive_in(_directory: &OpenDirectory) -> Option<bool> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn caseless_child_names_use_full_unicode_folding() {
        assert!(equivalent_child_name(
            OsStr::new("STRAẞE"),
            OsStr::new("strasse"),
            false
        ));
        assert!(equivalent_child_name(
            OsStr::new("Caf\u{200b}é"),
            OsStr::new("cafe\u{301}"),
            false
        ));
        assert!(!equivalent_child_name(
            OsStr::new("Tea"),
            OsStr::new("Teal"),
            false
        ));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn case_sensitivity_query_stays_bound_after_the_directory_moves() {
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let original = base.join("original");
        fs::create_dir(&original).unwrap();
        fs::write(original.join("CaseProbe"), b"existing entry").unwrap();
        let directory = crate::storage::open_directory(&original).unwrap();
        let Some(expected) = case_sensitive_in(&directory) else {
            return;
        };

        fs::rename(&original, base.join("moved")).unwrap();
        assert_eq!(case_sensitive(&original), None);
        assert_eq!(case_sensitive_in(&directory), Some(expected));
    }
}
