mod missing;
pub(crate) use missing::MissingRegistration;

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::AtomicBool,
};

use serde::{Deserialize, Serialize};

use super::{
    Git, GitRead, equal_path, git_path, parse_oid,
    pointers::display_path,
    recovery_checkout::{sync_directory, tracked_path},
};
use crate::{
    git::{
        OUTPUT_LIMIT,
        advisory::linked_admin_directories,
        local_clone::{CLONE_TIMEOUT, run_git_write_with_pause_before_spawn},
    },
    storage::{self, DirectoryIdentity, OpenDirectory},
};

const CHANGED: &str = "The checkout or its Git registration changed. Review the workspace again.";
const INCOMPLETE: &str = "Could not completely inspect the checkout and its Git metadata.";
const PRIVATE: &str = "Could not verify private Git history. Preserve this checkout and inspect its private refs and reflogs.";
const MAX_FINDINGS: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemovalEvidence {
    pub(crate) head: String,
    pub(crate) bare_identity: DirectoryIdentity,
    pub(crate) checkout_identity: DirectoryIdentity,
    pub(crate) admin_identity: DirectoryIdentity,
    admin_name: String,
    pub(crate) blockers: Vec<String>,
}

impl RemovalEvidence {
    pub(crate) fn is_valid(&self) -> bool {
        self.blockers.is_empty()
            && parse_oid(self.head.as_bytes()).is_ok()
            && Path::new(&self.admin_name).file_name() == Some(OsStr::new(&self.admin_name))
    }
}

impl Git {
    pub(crate) fn inspect_removal(
        &self,
        bare: &OpenDirectory,
        checkout: &OpenDirectory,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<RemovalEvidence, String> {
        self.removal_evidence(bare, checkout, branch, cancel, || Ok(()))
    }

    fn removal_evidence(
        &self,
        bare: &OpenDirectory,
        checkout: &OpenDirectory,
        branch: &str,
        cancel: &AtomicBool,
        before_start: impl FnOnce() -> Result<(), String>,
    ) -> Result<RemovalEvidence, String> {
        Self::check_read_cancel(cancel)?;
        verify_local_objects(bare)?;
        self.validate_checkout_config_at(bare, cancel)?;
        let head = self
            .recovery_local_branch_tip(&bare.path, branch, cancel)?
            .ok_or("The registered branch has no local commit.")?;
        self.verify_backup_reachable_objects(bare, &head, cancel)?;

        // The caller's registry and folder checks can take time, as can fsck.
        // Inspect Git links, private history and working files after both.
        before_start()?;
        Self::check_read_cancel(cancel)?;
        verify_local_objects(bare)?;
        let (worktrees, admin) = linked_admin_directories(checkout, bare, &bare.path)?;
        if self
            .verified_recovery_branch_at(checkout, bare, cancel)?
            .as_deref()
            != Some(branch)
        {
            return Err(format!(
                "The checkout is detached or no longer on its registered branch {branch}."
            ));
        }
        // Git removes the whole private admin directory, including reflogs that
        // are invisible to for-each-ref. Only the files backend can be audited here.
        if self
            .verified_recovery_ref_storage_at(bare, cancel)?
            .as_deref()
            == Some("reftable")
        {
            return Err("Cannot verify private reftable history. Keep this checkout and review it separately.".into());
        }
        self.validate_checkout_config_at(bare, cancel)?;
        self.verify_worktree_paths_cancellable(&checkout.path, &bare.path, cancel)?;
        let mut found = false;
        let mut other_branches = Vec::new();
        for record in self.recovery_registrations(&bare.path, cancel)? {
            if !equal_path(&record.path, &checkout.path)? {
                if let Some(name) = record.branch {
                    other_branches.push(name);
                }
                continue;
            }
            if record.locked {
                return Err(
                    "The worktree registration is locked. Review the lock before deleting.".into(),
                );
            }
            if found
                || record.incomplete
                || record.stale
                || record.branch.as_deref() != Some(branch)
                || record.head.as_ref() != Some(&head)
                || !storage::open_directory(&record.path)
                    .is_ok_and(|dir| dir.identity == checkout.identity)
            {
                return Err("The Git worktree registration is ambiguous or incomplete.".into());
            }
            found = true;
        }
        if !found {
            return Err("The managed checkout has no matching Git worktree registration.".into());
        }
        if !self
            .recovery_branch_reservations(
                bare,
                branch,
                other_branches.iter().map(String::as_str),
                cancel,
            )?
            .is_empty()
            || self.recovery_branch_reserved_by_operation(bare, branch, cancel)?
        {
            return Err(format!(
                "Another Git worktree or unfinished operation reserves branch {branch}."
            ));
        }
        let blockers = self.removal_changes(bare, checkout, &admin, &head, cancel)?;
        if ![bare, checkout, &worktrees, &admin]
            .iter()
            .all(|dir| dir.is_current())
        {
            return Err(CHANGED.into());
        }
        Ok(RemovalEvidence {
            head,
            bare_identity: bare.identity.clone(),
            checkout_identity: checkout.identity.clone(),
            admin_identity: admin.identity.clone(),
            admin_name: admin
                .path
                .file_name()
                .and_then(OsStr::to_str)
                .ok_or(INCOMPLETE)?
                .to_owned(),
            blockers,
        })
    }

    fn verify_private_history(
        &self,
        bare: &OpenDirectory,
        admin: &OpenDirectory,
        head: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let mut tips = BTreeSet::new();
        let mut tip = |bytes: &[u8]| -> Result<(), String> {
            if bytes.len() != head.len() {
                return Err(PRIVATE.into());
            }
            if !bytes.iter().all(|b| *b == b'0') && bytes != head.as_bytes() {
                tips.insert(parse_oid(bytes).map_err(|_| PRIVATE)?);
            }
            Ok(())
        };
        for name in admin.entry_names().map_err(|_| PRIVATE)? {
            Self::check_read_cancel(cancel)?;
            let name = name.map_err(|_| PRIVATE)?;
            match name.to_str() {
                Some("commondir" | "gitdir" | "index" | "HEAD") => {
                    admin.open_regular_file(&name).map_err(|_| PRIVATE)?;
                }
                Some("COMMIT_EDITMSG") => {
                    // Git accepts arbitrary one-level refs, even under an
                    // ordinary commit message filename.
                    let message = metadata_bytes(admin, &name)?;
                    if message.starts_with(b"ref:")
                        || message
                            .get(..head.len())
                            .is_some_and(|prefix| prefix.iter().all(u8::is_ascii_hexdigit))
                    {
                        return Err("COMMIT_EDITMSG may contain a private Git ref. Preserve it before removal.".into());
                    }
                }
                Some("ORIG_HEAD") => {
                    let bytes = metadata_bytes(admin, &name)?;
                    let oid = bytes.trim_ascii_end();
                    parse_oid(oid).map_err(|_| PRIVATE)?;
                    tip(oid)?;
                }
                Some("FETCH_HEAD") => {
                    let fetch = metadata_bytes(admin, &name)?;
                    for line in fetch.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
                        Self::check_read_cancel(cancel)?;
                        let tab = line.iter().position(|b| *b == b'\t').ok_or(PRIVATE)?;
                        parse_oid(&line[..tab]).map_err(|_| PRIVATE)?;
                        tip(&line[..tab])?;
                    }
                }
                Some("refs") => {
                    let refs = admin.open_child(&name).map_err(|_| PRIVATE)?;
                    if refs.entry_names().map_err(|_| PRIVATE)?.next().is_some() {
                        return Err(
                            "The checkout has private Git refs. Preserve them before removing it."
                                .into(),
                        );
                    }
                }
                Some("logs") => {
                    let logs = admin.open_child(&name).map_err(|_| PRIVATE)?;
                    for entry in logs.entry_names().map_err(|_| PRIVATE)? {
                        let entry = entry.map_err(|_| PRIVATE)?;
                        if entry != "HEAD" && entry != "ORIG_HEAD" {
                            return Err(PRIVATE.into());
                        }
                        let log = metadata_bytes(&logs, &entry)?;
                        for line in log.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
                            Self::check_read_cancel(cancel)?;
                            let mut fields = line.splitn(3, |b| *b == b' ');
                            tip(fields.next().ok_or(PRIVATE)?)?;
                            tip(fields.next().ok_or(PRIVATE)?)?;
                            fields.next().ok_or(PRIVATE)?;
                        }
                    }
                }
                _ => {
                    return Err(format!(
                        "Private Git metadata or an unfinished operation needs attention: {}.",
                        display_path(name.as_encoded_bytes())
                    ));
                }
            }
        }
        if tips.is_empty() {
            return Ok(());
        }
        // Prove both sides of each reflog entry are retained by the shared
        // branch. Include trees, blobs and tags as well as commits.
        // Never treat an incomplete or failed history walk as proof of ancestry.
        let mut command = self.recovery_read_command(&bare.path)?;
        command.env("GIT_GRAFT_FILE", null_device()).args([
            "-c",
            "core.commitGraph=false",
            "rev-list",
            "--objects",
            "--no-object-names",
            "--max-count=1",
            &format!("^{head}"),
            "--stdin",
        ]);
        let input = tips.into_iter().map(|oid| oid + "\n").collect::<String>();
        let output = Self::read_captured_command(
            command,
            "rev-list",
            Some(input.as_bytes()),
            Some(GitRead::preflight(cancel)),
        )?;
        if !output.status.success() || !output.stdout.is_empty() {
            return Err("Private Git refs or reflog history may be lost. Preserve the objects before removing this checkout.".into());
        }
        Ok(())
    }

    fn removal_changes(
        &self,
        bare: &OpenDirectory,
        checkout: &OpenDirectory,
        admin: &OpenDirectory,
        head: &str,
        cancel: &AtomicBool,
    ) -> Result<Vec<String>, String> {
        // Parse a copy in isolation first. In particular, Git must never update
        // a live shared index's mtime while inspecting a split index.
        let index = admin
            .open_regular_file(OsStr::new("index"))
            .map_err(|_| "Cannot read the checkout index.")?;
        let (scratch, entries) =
            self.read_backup_index(bare, index, GitRead::preflight(cancel), true)?;
        if entries.len() as u64 > OUTPUT_LIMIT {
            return Err("The checkout index exceeds the inspection limit.".into());
        }
        let mut tracked = BTreeSet::new();
        for row in entries.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            Self::check_read_cancel(cancel)?;
            let tab = row.iter().position(|b| *b == b'\t').ok_or(INCOMPLETE)?;
            if row.starts_with(b"160000 ") || row.starts_with(b"040000 ") {
                return Err(format!(
                    "Submodule or sparse index entry needs manual inspection: {}.",
                    display_path(&row[tab + 1..])
                ));
            }
            tracked.insert(tracked_path(&row[tab + 1..]).map_err(|_| INCOMPLETE)?);
        }

        let unlisted = inspect_files(checkout, checkout, &tracked, cancel)?;
        self.verify_private_history(bare, admin, head, cancel)?;
        let probe = |index: &Path, args: &[&str]| -> Result<Vec<u8>, String> {
            let mut cmd = self.checkout_verification_command(&checkout.path, index);
            safe_settings(&mut cmd);
            cmd.args(args).stderr(Stdio::piped());
            let output = Self::read_command_output_cancellable(cmd, args[0], cancel)?;
            if !output.status.success() || !output.stderr.is_empty() {
                return Err(format!(
                    "Git {} could not fully inspect the checkout and index.",
                    args[0]
                ));
            }
            Ok(output.stdout)
        };
        let status = [
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignored",
            "--ignore-submodules=all",
        ];
        let snapshot = scratch.path().join("index");
        let mut blockers = status_blockers(&probe(&snapshot, &status)?)?;
        if !probe(&snapshot, &["ls-files", "--resolve-undo", "-z"])?.is_empty() {
            blockers.push("Preserve the conflict stages retained in this checkout's index.".into());
        }
        if blockers.is_empty() {
            // The real index can hide edits behind stat cache hits, assume-unchanged,
            // skip-worktree or fsmonitor bits. Compare against a fresh HEAD index too.
            let fresh = scratch.path().join("fresh");
            probe(&fresh, &["read-tree", "--reset", head])?;
            if probe(
                &fresh,
                &["ls-files", "--cached", "--sparse", "-z", "--stage"],
            )? != entries
            {
                blockers
                    .push("The checkout index has staged changes or unsupported entries.".into());
            }
            blockers.extend(status_blockers(&probe(&fresh, &status)?)?);
        }
        if blockers.is_empty()
            && let Some(path) = unlisted
        {
            blockers.push(format!("Untracked or ignored path: {path}"));
        }
        Ok(blockers)
    }

    pub(crate) fn remove_worktree(
        &self,
        bare: &OpenDirectory,
        checkout: &Path,
        branch: &str,
        expected: &RemovalEvidence,
        cancel: &AtomicBool,
        before_start: impl Fn(bool) -> Result<(), String>,
    ) -> Result<(), String> {
        let directory = storage::open_directory(checkout).map_err(|_| CHANGED)?;
        if !expected.is_valid()
            || directory.identity != expected.checkout_identity
            || bare.identity != expected.bare_identity
        {
            return Err(CHANGED.into());
        }
        let current =
            self.removal_evidence(bare, &directory, branch, cancel, || before_start(false))?;
        if &current != expected {
            return Err(current
                .blockers
                .first()
                .cloned()
                .unwrap_or_else(|| CHANGED.into()));
        }
        let mut command = self.isolated_command();
        safe_settings(&mut command);
        command
            .arg("-C")
            .arg(&bare.path)
            .arg("--git-dir")
            .arg(git_path(&bare.path)?)
            .args(["worktree", "remove", "--", &git_path(&directory.path)?])
            .stdout(Stdio::null());
        // Recheck application authority immediately before committing to Git.
        before_start(true)?;
        let (_, admin) = linked_admin_directories(&directory, bare, &bare.path)?;
        if admin.identity != expected.admin_identity
            || !bare.is_current()
            || !directory.is_current()
        {
            return Err(CHANGED.into());
        }
        // Windows directory pins must be released for Git's own non-forced
        // removal. The caller keeps the workspace and bare storage pinned.
        drop(admin);
        drop(directory);
        run_git_write_with_pause_before_spawn(
            command,
            cancel,
            CLONE_TIMEOUT,
            "Git could not remove the reviewed worktree",
        )
        .map_err(|failure| failure.message)
    }

    pub(crate) fn verify_removed(
        &self,
        bare: &OpenDirectory,
        checkout: &Path,
        branch: &str,
        expected: &RemovalEvidence,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        Self::check_read_cancel(cancel)?;
        if !expected.is_valid()
            || bare.identity != expected.bare_identity
            || !bare.is_current()
            || !matches!(fs::symlink_metadata(checkout), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            return Err(CHANGED.into());
        }
        match bare.open_child(OsStr::new("worktrees")) {
            Ok(worktrees) => {
                if !matches!(worktrees.open_child(OsStr::new(&expected.admin_name)), Err(e) if e.kind() == io::ErrorKind::NotFound)
                {
                    return Err(
                        "The Git worktree metadata is still present or could not be verified."
                            .into(),
                    );
                }
                sync_directory(&worktrees).map_err(|_| "Could not sync Git registrations.")?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(INCOMPLETE.into()),
        }
        for record in self.recovery_registrations(&bare.path, cancel)? {
            if equal_path(&record.path, checkout)? {
                return Err("The Git worktree is still registered.".into());
            }
        }
        if self
            .recovery_local_branch_tip(&bare.path, branch, cancel)?
            .as_ref()
            != Some(&expected.head)
        {
            return Err("Could not verify the preserved branch and commit after removal.".into());
        }
        sync_directory(bare).map_err(|_| "Could not sync the verified bare repository.".into())
    }
}

fn verify_local_objects(bare: &OpenDirectory) -> Result<(), String> {
    let objects = bare
        .open_child(OsStr::new("objects"))
        .map_err(|_| INCOMPLETE)?;
    match objects.open_child(OsStr::new("info")) {
        Ok(info) => {
            for file in ["alternates", "http-alternates"] {
                if info.has_entry(OsStr::new(file)).map_err(|_| INCOMPLETE)? {
                    return Err("The repository depends on alternate object storage. Verify its history separately.".into());
                }
            }
            if !info.is_current() {
                return Err(CHANGED.into());
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => (),
        Err(_) => return Err(INCOMPLETE.into()),
    }
    if !objects.is_current() || !bare.is_current() {
        return Err(CHANGED.into());
    }
    Ok(())
}

fn metadata_bytes(dir: &OpenDirectory, name: &OsStr) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    dir.open_regular_file(name)
        .map_err(|_| PRIVATE)?
        .take(OUTPUT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PRIVATE)?;
    if bytes.len() as u64 > OUTPUT_LIMIT {
        return Err(PRIVATE.into());
    }
    Ok(bytes)
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

fn safe_settings(command: &mut std::process::Command) {
    command.env("GIT_ATTR_NOSYSTEM", "1").args([
        "-c",
        "core.untrackedCache=false",
        "-c",
        "core.ignoreCase=false",
        "-c",
        &format!("core.excludesFile={}", null_device()),
        "-c",
        &format!("core.attributesFile={}", null_device()),
        "-c",
        "filter.lfs.smudge=",
        "-c",
        "filter.lfs.clean=",
        "-c",
        "filter.lfs.process=",
        "-c",
        "filter.lfs.required=false",
    ]);
}

fn status_blockers(output: &[u8]) -> Result<Vec<String>, String> {
    let mut blockers = Vec::new();
    for row in output.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        if blockers.len() >= MAX_FINDINGS {
            blockers.push("Further changes were found. Review the entire checkout.".into());
            break;
        }
        let [x, y, b' ', path @ ..] = row else {
            return Err(INCOMPLETE.into());
        };
        let path = display_path(path);
        match (x, y) {
            (b'?', b'?') => blockers.push(format!("Untracked file: {path}")),
            (b'!', b'!') => blockers.push(format!("Ignored file: {path}")),
            (b' ', b' ') => return Err(INCOMPLETE.into()),
            _ => {
                if *x != b' ' {
                    blockers.push(format!("Staged change: {path}"));
                }
                if *y != b' ' {
                    blockers.push(format!("Unstaged change: {path}"));
                }
            }
        }
    }
    Ok(blockers)
}

// Git intentionally skips some entries (nested repositories, ignored directories,
// case aliases). Independently account for every directory and file without
// following links. Return a sample if status failed to report an extra entry.
fn inspect_files(
    root: &OpenDirectory,
    directory: &OpenDirectory,
    tracked: &BTreeSet<PathBuf>,
    cancel: &AtomicBool,
) -> Result<Option<String>, String> {
    Git::check_read_cancel(cancel)?;
    let relative = directory
        .path
        .strip_prefix(&root.path)
        .map_err(|_| CHANGED)?;
    if directory.identity.volume != root.identity.volume || relative.components().count() > 128 {
        return Err(format!(
            "The checkout entry {} is too deep or on another volume. Inspect it separately.",
            display_path(relative.as_os_str().as_encoded_bytes())
        ));
    }
    #[cfg(unix)]
    if !directory.owner_controls_names().map_err(|_| INCOMPLETE)? {
        return Err(
            "The checkout does not protect its entries against replacement by other users.".into(),
        );
    }
    let mut extra = None;
    let mut count = 0;
    let mut git_metadata = 0;
    for name in directory.entry_names().map_err(|_| INCOMPLETE)? {
        Git::check_read_cancel(cancel)?;
        let name = name.map_err(|_| INCOMPLETE)?;
        count += 1;
        let path = relative.join(&name);
        let display = || display_path(path.as_os_str().as_encoded_bytes());
        if path == Path::new(".git") {
            continue;
        }
        if name.eq_ignore_ascii_case(".git") {
            return Err(format!(
                "A nested repository or worktree needs attention: {}.",
                display()
            ));
        }
        if matches!(name.to_str(), Some("HEAD" | "objects" | "refs")) {
            git_metadata += 1;
            if git_metadata == 3 {
                return Err(format!(
                    "A nested bare repository needs attention: {}.",
                    display_path(relative.as_os_str().as_encoded_bytes())
                ));
            }
        }
        if directory.open_regular_file(&name).is_ok() {
            if !tracked.contains(&path) && extra.is_none() {
                extra = Some(display());
            }
        } else {
            let child = directory.open_child(&name).map_err(|_| {
                format!(
                    "A link, special file or inaccessible entry needs manual inspection: {}.",
                    display()
                )
            })?;
            extra = extra.or(inspect_files(root, &child, tracked, cancel)?);
        }
    }
    if count == 0 {
        extra = Some(display_path(relative.as_os_str().as_encoded_bytes()));
    }
    if !directory.is_current() || !root.is_current() {
        return Err(CHANGED.into());
    }
    Ok(extra)
}
