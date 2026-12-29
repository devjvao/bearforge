use std::{
    ffi::OsString,
    fs, io,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
};

pub(super) struct Mounts(Vec<Mount>);

struct Mount {
    device: Vec<u8>,
    root: PathBuf,
    point: PathBuf,
}

impl Mounts {
    pub(super) fn read() -> io::Result<Self> {
        Self::parse(&fs::read("/proc/self/mountinfo")?)
    }

    fn parse(bytes: &[u8]) -> io::Result<Self> {
        let mounts = bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| {
                let mut fields = line.split(|byte| *byte == b' ').skip(2);
                let device = fields.next().ok_or_else(invalid_mount)?.to_vec();
                let root = decode_path(fields.next().ok_or_else(invalid_mount)?)?;
                let point = decode_path(fields.next().ok_or_else(invalid_mount)?)?;
                Ok(Mount {
                    device,
                    root,
                    point,
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        if !mounts.iter().any(|mount| mount.point == Path::new("/")) {
            return Err(invalid_mount());
        }
        Ok(Self(mounts))
    }

    pub(super) fn contains(&self, parent: &Path, child: &Path) -> bool {
        let parent_paths = self.project(parent).collect::<Vec<_>>();
        self.project(child).any(|(device, path)| {
            parent_paths.iter().any(|(other_device, other_path)| {
                device == *other_device && path.starts_with(other_path)
            }) || self.0.iter().any(|mount| {
                // A filesystem mounted within the claimed tree also belongs
                // to it, including when that subtree is bound elsewhere.
                mount.device == device
                    && mount.point.starts_with(parent)
                    && path.starts_with(&mount.root)
            })
        })
    }

    pub(super) fn has_nested_mounts(&self, parent: &Path) -> bool {
        self.0
            .iter()
            .any(|mount| mount.point != parent && mount.point.starts_with(parent))
    }

    pub(super) fn includes_mount(&self, directory: &Path) -> bool {
        self.0
            .iter()
            .any(|mount| mount.point.starts_with(directory))
    }

    fn project<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = (&'a [u8], PathBuf)> + 'a {
        let depth = self
            .0
            .iter()
            .filter(|mount| path.starts_with(&mount.point))
            .map(|mount| mount.point.as_os_str().len())
            .max();
        self.0.iter().filter_map(move |mount| {
            if Some(mount.point.as_os_str().len()) != depth {
                return None;
            }
            let suffix = path.strip_prefix(&mount.point).ok()?;
            Some((mount.device.as_slice(), mount.root.join(suffix)))
        })
    }
}

fn decode_path(value: &[u8]) -> io::Result<PathBuf> {
    let mut characters = value.iter().copied();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = characters.next() {
        if byte != b'\\' {
            decoded.push(byte);
            continue;
        }
        let mut escape = [0; 3];
        for digit in &mut escape {
            *digit = characters.next().ok_or_else(invalid_mount)?;
        }
        decoded.push(match &escape {
            b"040" => b' ',
            b"011" => b'\t',
            b"012" => b'\n',
            b"134" => b'\\',
            _ => return Err(invalid_mount()),
        });
    }
    let path = PathBuf::from(OsString::from_vec(decoded));
    if !path.is_absolute() {
        return Err(invalid_mount());
    }
    Ok(path)
}

fn invalid_mount() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "could not verify Linux mount ancestry",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_aliases_keep_their_source_ancestry() {
        let mounts = Mounts::parse(
            br#"1 0 0:1 /@ /
2 1 0:1 /@/Workspace\040Root/Project /alias
3 1 0:2 / /Workspace\040Root/Nested
4 1 0:2 /project /nested-alias
5 1 0:3 / /independent
"#,
        )
        .unwrap();
        let root = Path::new("/Workspace Root");
        assert!(mounts.contains(root, Path::new("/alias")));
        assert!(mounts.contains(root, Path::new("/alias/future")));
        assert!(mounts.contains(root, Path::new("/nested-alias/future")));
        assert!(!mounts.contains(root, Path::new("/independent/future")));
    }
}
