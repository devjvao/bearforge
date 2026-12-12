use super::{Git, parse_oid};
use crate::workspace_add::PointerCheckout;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, Write},
    path::Path,
    process::Stdio,
    sync::atomic::AtomicBool,
};

const MAX_POINTER_SIZE: usize = 1024;
const SAMPLE_PATHS: usize = 10;

struct Candidate {
    path: Vec<u8>,
    oid: String,
    size: usize,
}

struct Pointers {
    count: usize,
    paths: Vec<String>,
    entries: File,
}

impl Git {
    pub(crate) fn commit_available(&self, bare: &Path, oid: &str) -> Result<bool, String> {
        parse_oid(oid.as_bytes())?;
        let mut cmd = self.isolated_command();
        cmd.arg("-C").arg(bare).args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{oid}^{{commit}}"),
        ]);
        let result = Self::read_command_output(cmd, "rev-parse")?;
        match result.status.code() {
            Some(0) if result.stdout.trim_ascii_end() == oid.as_bytes() => Ok(true),
            Some(1) => Ok(false),
            _ => Err("Could not verify the reviewed local commit.".into()),
        }
    }

    pub(crate) fn pointer_checkout(
        &self,
        bare: &Path,
        oid: &str,
    ) -> Result<PointerCheckout, String> {
        self.pointer_checkout_cancellable(bare, oid, &AtomicBool::new(false))
    }

    pub(crate) fn pointer_checkout_cancellable(
        &self,
        bare: &Path,
        oid: &str,
        cancel: &AtomicBool,
    ) -> Result<PointerCheckout, String> {
        Self::check_read_cancel(cancel)?;
        // Git 2.40 supports --cached with a private index. None of these Git
        // commands checks out files, invokes a filter, or uses the real index.
        let scratch = tempfile::tempdir().map_err(io_error)?;
        let mut listing = self.pointer_tree_listing(bare, oid, cancel)?;
        let index = scratch.path().join("index");
        let mut pointers = Pointers {
            count: 0,
            paths: Vec::new(),
            entries: tempfile::tempfile().map_err(io_error)?,
        };
        loop {
            let candidates = read_candidates(&mut listing, cancel)?;
            if candidates.is_empty() {
                break;
            }
            if !index.exists() {
                let mut read = self.isolated_command();
                read.arg("-C")
                    .arg(bare)
                    .env("GIT_INDEX_FILE", &index)
                    .args([
                        "-c",
                        "core.splitIndex=false",
                        "-c",
                        "core.sparseCheckout=false",
                        "read-tree",
                        oid,
                    ]);
                Self::read_command_cancellable(read, "read-tree", cancel)?;
            }
            let selected = self.lfs_attributed_files(bare, &index, candidates, cancel)?;
            if !selected.is_empty() {
                self.inspect_pointer_blobs(bare, selected, &mut pointers, cancel)?;
            }
        }
        Self::check_read_cancel(cancel)?;
        if pointers.count == 0 {
            return Ok(PointerCheckout::None);
        }
        // Consent covers every raw path and blob. Display truncation, escaped
        // path names and a changed info/attributes must not hide a different set.
        pointers.entries.rewind().map_err(io_error)?;
        let mut hash = self.isolated_command();
        hash.arg("-C")
            .arg(bare)
            .args(["hash-object", "--stdin"])
            .stdin(Stdio::from(pointers.entries));
        let fingerprint = parse_oid(
            Self::read_command_cancellable(hash, "hash-object", cancel)?.trim_ascii_end(),
        )?;
        Ok(PointerCheckout::Pointers {
            count: pointers.count,
            paths: pointers.paths,
            fingerprint,
        })
    }

    fn pointer_tree_listing(
        &self,
        bare: &Path,
        oid: &str,
        cancel: &AtomicBool,
    ) -> Result<BufReader<File>, String> {
        let mut tree = self.isolated_command();
        tree.arg("-C")
            .arg(bare)
            .args(["ls-tree", "-rlz", "--full-tree", oid]);
        let mut listing = tempfile::tempfile().map_err(io_error)?;
        let (status, listing, _) =
            Self::read_command_with_mutation_cancel(tree, "ls-tree", cancel, move |mut reader| {
                // Bound the spill file while allowing listings much larger than
                // the normal in-memory Git result. It is removed on every exit.
                let limit = 16 * crate::git::OUTPUT_LIMIT;
                if io::copy(&mut reader.by_ref().take(limit + 1), &mut listing)? > limit {
                    return Err(io::Error::other(
                        "The Git tree exceeds the pointer inspection limit.",
                    ));
                }
                listing.rewind()?;
                Ok(listing)
            })?;
        if !status.success() {
            return Err("Could not inspect the reviewed tree for Git LFS files.".into());
        }
        Ok(BufReader::new(listing))
    }

    fn lfs_attributed_files(
        &self,
        bare: &Path,
        index: &Path,
        candidates: Vec<Candidate>,
        cancel: &AtomicBool,
    ) -> Result<Vec<Candidate>, String> {
        let mut input = tempfile::tempfile().map_err(io_error)?;
        for file in &candidates {
            input
                .write_all(&file.path)
                .and_then(|()| input.write_all(&[0]))
                .map_err(io_error)?;
        }
        input.rewind().map_err(io_error)?;
        let mut attrs = self.isolated_command();
        attrs
            .arg("-C")
            .arg(bare)
            .env("GIT_INDEX_FILE", index)
            .args(["check-attr", "--cached", "-z", "--stdin", "filter"])
            .stdin(Stdio::from(input));
        let result = Self::read_command_cancellable(attrs, "check-attr", cancel)?;
        let mut fields = result.split(|b| *b == 0);
        let mut selected = Vec::new();
        for file in candidates {
            if fields.next() != Some(file.path.as_slice()) || fields.next() != Some(b"filter") {
                return Err("Git returned inconsistent tracked attributes.".into());
            }
            if fields.next().ok_or("Missing tracked attribute.")? == b"lfs" {
                selected.push(file);
            }
        }
        Ok(selected)
    }

    fn inspect_pointer_blobs(
        &self,
        bare: &Path,
        selected: Vec<Candidate>,
        pointers: &mut Pointers,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        // ls-tree bounds these objects to at most 1 KiB each. cat-file
        // reads their exact stored contents, regardless of the LFS cache.
        let mut oids = tempfile::tempfile().map_err(io_error)?;
        for file in &selected {
            writeln!(oids, "{}", file.oid).map_err(io_error)?;
        }
        oids.rewind().map_err(io_error)?;
        let mut blobs = self.isolated_command();
        blobs
            .arg("-C")
            .arg(bare)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::from(oids));
        let bytes = Self::read_command_cancellable(blobs, "cat-file", cancel)?;
        let mut bytes = bytes.as_slice();
        for file in selected {
            let header = format!("{} blob {}\n", file.oid, file.size);
            let (content, rest) = bytes
                .strip_prefix(header.as_bytes())
                .and_then(|b| b.split_at_checked(file.size))
                .ok_or("Inconsistent Git blob contents.")?;
            bytes = rest
                .strip_prefix(b"\n")
                .ok_or("Incomplete Git blob contents.")?;
            if is_pointer(content) {
                pointers
                    .entries
                    .write_all(&file.path)
                    .and_then(|()| pointers.entries.write_all(&[0]))
                    .and_then(|()| pointers.entries.write_all(file.oid.as_bytes()))
                    .and_then(|()| pointers.entries.write_all(&[0]))
                    .map_err(io_error)?;
                pointers.count += 1;
                if pointers.paths.len() < SAMPLE_PATHS {
                    pointers.paths.push(display_path(&file.path));
                }
            }
        }
        Ok(())
    }
}

fn read_candidates(
    listing: &mut BufReader<File>,
    cancel: &AtomicBool,
) -> Result<Vec<Candidate>, String> {
    let mut files = Vec::new();
    let mut row = Vec::new();
    let mut retained = 0;
    while files.len() < 256 && retained < 1024 * 1024 {
        Git::check_read_cancel(cancel)?;
        row.clear();
        let count = listing
            .by_ref()
            .take(crate::git::OUTPUT_LIMIT + 1)
            .read_until(0, &mut row)
            .map_err(io_error)?;
        if count == 0 {
            break;
        }
        let row = row
            .strip_suffix(&[0])
            .ok_or("Incomplete or oversized tracked path.")?;
        let tab = row
            .iter()
            .position(|&b| b == b'\t')
            .ok_or("Invalid tracked path.")?;
        let meta: Vec<_> = row[..tab]
            .split(|b| b.is_ascii_whitespace())
            .filter(|f| !f.is_empty())
            .collect();
        if meta.len() != 4 {
            return Err("Invalid Git tree entry.".into());
        }
        if !matches!(meta[0], b"100644" | b"100755") || meta[1] != b"blob" {
            continue;
        }
        let size = std::str::from_utf8(meta[3])
            .ok()
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or("Invalid Git blob size.")?;
        // A v1 pointer needs at least its version, a SHA-256 OID and a size.
        if (100..MAX_POINTER_SIZE).contains(&size) {
            retained += row.len();
            files.push(Candidate {
                path: row[tab + 1..].to_vec(),
                oid: parse_oid(meta[2])?,
                size,
            });
        }
    }
    Ok(files)
}

fn display_path(path: &[u8]) -> String {
    let mut sample = String::new();
    for chunk in path.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if sample.len() >= 512 {
                sample.push('…');
                return sample;
            }
            if ch == '\\'
                || ch.is_control()
                || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                sample.extend(ch.escape_default());
            } else {
                sample.push(ch);
            }
        }
        for byte in chunk.invalid() {
            if sample.len() >= 512 {
                sample.push('…');
                return sample;
            }
            sample.push_str(&format!("\\x{byte:02x}"));
        }
    }
    sample
}

fn is_pointer(content: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(content) else {
        return false;
    };
    let mut expected = ["version", "oid", "size"].into_iter();
    let mut next = expected.next();
    let mut extensions = std::collections::BTreeMap::new();
    for line in text.trim().lines().filter(|s| !s.is_empty()) {
        let Some((key, value)) = line.split_once(' ') else {
            return false;
        };
        if next.is_none() {
            return false;
        }
        if let Some(extension) = key.strip_prefix("ext-") {
            let Some((priority, name)) = extension.split_once('-') else {
                return false;
            };
            if priority.len() != 1
                || !priority.as_bytes()[0].is_ascii_digit()
                || !name
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                return false;
            }
            extensions.insert(key, (priority, value));
            continue;
        }
        if Some(key) != next {
            return false;
        }
        let valid = match key {
            "version" => matches!(
                value,
                "https://git-lfs.github.com/spec/v1"
                    | "https://hawser.github.com/spec/v1"
                    | "http://git-media.io/v/2"
            ),
            "oid" => valid_lfs_oid(value),
            "size" => value.parse::<i64>().is_ok_and(|size| size >= 0),
            _ => false,
        };
        if !valid {
            return false;
        }
        next = expected.next();
    }
    let mut priorities = std::collections::BTreeSet::new();
    next.is_none()
        && extensions
            .into_values()
            .all(|(priority, value)| priorities.insert(priority) && valid_lfs_oid(value))
}

fn valid_lfs_oid(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn io_error(error: io::Error) -> String {
    format!("Could not inspect Git LFS pointers: {error}")
}
