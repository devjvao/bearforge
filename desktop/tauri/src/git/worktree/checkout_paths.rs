use super::{Git, ref_case};
use std::{
    io::{self, BufRead, BufReader, Read},
    path::Path,
    sync::atomic::AtomicBool,
};

struct Collision(Vec<u8>, Vec<u8>);

impl Git {
    pub(crate) fn checkout_path_conflict(
        &self,
        bare: &Path,
        workspace: &Path,
        commit: &str,
        allow_probe: bool,
    ) -> Result<Option<String>, String> {
        self.checkout_path_conflict_cancellable(
            bare,
            workspace,
            commit,
            allow_probe,
            &AtomicBool::new(false),
        )
    }

    pub(crate) fn checkout_path_conflict_cancellable(
        &self,
        bare: &Path,
        workspace: &Path,
        commit: &str,
        allow_probe: bool,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        Self::check_read_cancel(cancel)?;
        let sensitive = ref_case::case_sensitive(workspace);
        if sensitive == Some(true) {
            return Ok(None);
        }
        // -t includes intermediate directories, so Lib/file vs lib/other
        // and file/directory conflicts are visible as well as leaf aliases.
        let mut command = self.isolated_command();
        command.arg("-C").arg(bare).args([
            "ls-tree",
            "-r",
            "-t",
            "-z",
            "--full-tree",
            "--name-only",
            commit,
            "--",
        ]);
        let (status, collision, _) =
            Self::read_command_with_mutation_cancel(command, "ls-tree", cancel, |reader| {
                scan_paths(BufReader::new(reader), crate::git::OUTPUT_LIMIT as usize)
            })?;
        if !status.success() {
            return Err(format!("Git ls-tree failed ({status})."));
        }
        let Some(Collision(a, b)) = collision else {
            return Ok(None);
        };
        Self::check_read_cancel(cancel)?;
        if sensitive.is_none() {
            // Some filesystems cannot be classified read-only for an empty
            // workspace. Only journaled execution may create a temporary probe.
            if !allow_probe || probe_case_sensitive(workspace).map_err(|e| e.to_string())? {
                return Ok(None);
            }
        }
        Ok(Some(format!(
            "Tracked paths {:?} and {:?} collide on this workspace filesystem. Choose a case-sensitive workspace or a branch with distinct filenames.",
            String::from_utf8_lossy(&a),
            String::from_utf8_lossy(&b)
        )))
    }
}

// ls-tree emits a depth-first traversal. Only the immediate names of open
// directories need to be retained. A monorepo can exceed the usual Git stdout
// limit even though each individual directory fits comfortably in memory.
fn scan_paths(mut reader: impl BufRead, limit: usize) -> io::Result<Option<Collision>> {
    let mut open: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut retained = 0;
    let mut path = Vec::new();
    loop {
        path.clear();
        let count = reader
            .by_ref()
            .take(limit as u64 + 1)
            .read_until(0, &mut path)?;
        let eof = count == 0;
        if !eof && (count > limit || path.pop() != Some(0)) {
            return Err(io::Error::other(
                "A tracked path exceeds the inspection limit or is incomplete.",
            ));
        }
        let cut = path.iter().rposition(|b| *b == b'/').map_or(0, |at| at + 1);
        let (parent, name) = path.split_at(cut);
        while open
            .last()
            .is_some_and(|(dir, _)| eof || !parent.starts_with(dir))
        {
            let (dir, names) = open.pop().unwrap();
            retained -= dir.len() + names.len();
            if let Some(collision) = case_collision(&dir, &names)? {
                io::copy(&mut reader, &mut io::sink())?;
                return Ok(Some(collision));
            }
        }
        if eof {
            return Ok(None);
        }
        if open.last().is_none_or(|(dir, _)| dir != parent) {
            open.push((parent.to_vec(), Vec::new()));
            retained += parent.len();
        }
        retained += name.len() + 1;
        if retained > limit {
            return Err(io::Error::other(
                "The active directory listing exceeds the inspection limit.",
            ));
        }
        let names = &mut open.last_mut().unwrap().1;
        names.extend_from_slice(name);
        names.push(0);
    }
}

fn probe_case_sensitive(workspace: &Path) -> io::Result<bool> {
    let probe = tempfile::Builder::new()
        .prefix(".bearforge-case-")
        .tempfile_in(workspace)?;
    let alias = probe
        .path()
        .with_file_name(probe.path().file_name().unwrap().to_ascii_uppercase());
    match std::fs::symlink_metadata(alias) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

#[cfg(windows)]
fn case_collision(dir: &[u8], tree: &[u8]) -> io::Result<Option<Collision>> {
    use std::cmp::Ordering;
    use windows_sys::Win32::Globalization::{
        CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal,
    };
    let compare = |a: &[u16], b: &[u16]| {
        // The bounded Git output fits in i32. Win32 compares the two complete
        // UTF-16 paths using its ordinal, case-insensitive mapping.
        match unsafe {
            CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
        } {
            CSTR_LESS_THAN => Ordering::Less,
            CSTR_GREATER_THAN => Ordering::Greater,
            _ => Ordering::Equal,
        }
    };
    let mut names = Vec::new();
    for path in tree.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let text = std::str::from_utf8(path)
            .map_err(|_| io::Error::other("A tracked path cannot be represented on Windows."))?;
        names.push((text.encode_utf16().collect::<Vec<_>>(), path));
    }
    names.sort_unstable_by(|a, b| compare(&a.0, &b.0));
    Ok(names
        .windows(2)
        .find(|pair| compare(&pair[0].0, &pair[1].0).is_eq())
        .map(|pair| Collision([dir, pair[0].1].concat(), [dir, pair[1].1].concat())))
}

#[cfg(not(windows))]
fn case_collision(dir: &[u8], tree: &[u8]) -> io::Result<Option<Collision>> {
    let mut seen = std::collections::HashMap::new();
    for path in tree.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let key = match std::str::from_utf8(path) {
            Ok(s) => s.to_uppercase().into_bytes(),
            Err(_) => path.to_ascii_uppercase(),
        };
        if let Some(other) = seen.insert(key, path) {
            return Ok(Some(Collision([dir, other].concat(), [dir, path].concat())));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_a_tree_larger_than_the_active_directory_limit() {
        let paths = b"a\0a/first\0a/next\0b\0b/first\0b/next\0c\0c/first\0c/next\0";
        assert!(paths.len() > 22);
        assert!(scan_paths(paths.as_slice(), 22).unwrap().is_none());
    }

    #[test]
    fn detects_case_aliases_of_directories_and_files_at_depth() {
        let paths = b"x\0x/Src\0x/Src/file\0x/src\0x/src/other\0";
        let Collision(a, b) = scan_paths(paths.as_slice(), 100).unwrap().unwrap();
        assert_eq!(
            [a, b]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            [b"x/Src".to_vec(), b"x/src".to_vec()].into_iter().collect()
        );
        let paths = b"readme\0README\0README/note\0";
        assert!(scan_paths(paths.as_slice(), 100).unwrap().is_some());
    }
}
