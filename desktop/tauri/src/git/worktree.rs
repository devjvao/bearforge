pub(super) mod checkout_paths;
mod origin;
mod pointers;
mod recovery_checkout;
mod recovery_refs;
mod recovery_write;
pub(crate) use recovery_write::RecoveryWrite;
mod ref_case;
mod tracking;
pub(crate) use tracking::BranchTracking;
mod removal;
use super::{
    Git, GitRead, RemoteUrl,
    local_clone::{CLONE_TIMEOUT, git_path, run_clone_with_hint, run_git_write},
    strip_line_end,
};
pub(crate) use removal::{MissingRegistration, RemovalEvidence};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

const WORKTREE_ADD_FAILURE: &str = "Git could not attach the requested branch to the checkout";

#[derive(Clone, Copy)]
pub(crate) struct ReviewedOriginBranch<'a> {
    pub origin: &'a str,
    pub name: &'a str,
    pub commit: &'a str,
}

impl Git {
    pub(crate) fn validate_add_branch(&self, branch: &str) -> Result<(), String> {
        self.validate_add_branch_cancellable(branch, &AtomicBool::new(false))
    }

    pub(crate) fn validate_add_branch_cancellable(
        &self,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        Self::check_read_cancel(cancel)?;
        let invalid = "Enter an exact Git branch name, such as main or feature/api.";
        if branch.is_empty()
            || branch.starts_with(['-', '/'])
            || branch.starts_with("refs/")
            || matches!(branch, "HEAD" | "@")
            || branch.contains("@{")
            || branch.chars().any(char::is_control)
        {
            return Err(invalid.into());
        }
        // Validate the full ref to avoid Git interpreting checkout shorthand.
        let mut cmd = self.isolated_command();
        cmd.args(["check-ref-format", &format!("refs/heads/{branch}")]);
        let output = Self::read_command_output_cancellable(cmd, "check-ref-format", cancel)?;
        match output.status.code() {
            Some(0) => Ok(()),
            Some(1) => Err(invalid.into()),
            _ => Err(format!("Git check-ref-format failed ({}).", output.status)),
        }
    }

    pub(crate) fn verify_managed_origin(&self, bare: &Path, origin: &str) -> Result<(), String> {
        self.verify_managed_origin_cancellable(bare, origin, &AtomicBool::new(false))
    }

    pub(crate) fn verify_managed_origin_cancellable(
        &self,
        bare: &Path,
        origin: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        if Path::new(origin).is_absolute() {
            self.verify_bare_clone_cancellable(bare, Path::new(origin), cancel)
        } else {
            self.verify_remote_bare_cancellable(bare, &RemoteUrl::parse(origin)?, cancel)
        }
    }

    pub(crate) fn local_branch_tip(
        &self,
        bare: &Path,
        branch: &str,
    ) -> Result<Option<String>, String> {
        self.local_branch_tip_cancellable(bare, branch, &AtomicBool::new(false))
    }

    pub(crate) fn local_branch_tip_cancellable(
        &self,
        bare: &Path,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        self.validate_add_branch_cancellable(branch, cancel)?;
        self.exact_branch_tip(bare, "refs/heads/", branch, cancel)
    }

    fn exact_branch_tip(
        &self,
        bare: &Path,
        prefix: &str,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        let data = self.inspect_clone_cancellable(
            bare,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)",
                prefix,
            ],
            cancel,
        )?;
        let name = format!("{prefix}{branch}");
        let mut tip = None;
        let mut ref_format = None;
        for line in data.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
            GitRead::preflight(cancel).check("for-each-ref")?;
            let fields: Vec<_> = line.trim_ascii_end().split(|b| *b == 0).collect();
            if fields.len() != 4 {
                return Err("Git returned an incomplete branch record.".into());
            }
            if fields[0] == name.as_bytes() {
                if fields[2] != b"commit" || !fields[3].is_empty() {
                    return Err("The branch is indirect or does not point to a commit.".into());
                }
                // A later packed name can alias this branch when Git next
                // writes a loose ref. Even equal tips can diverge on commit.
                tip = Some(parse_oid(fields[1])?);
                continue;
            }
            let other = std::str::from_utf8(fields[0])
                .map_err(|_| "A local branch name is not valid UTF-8.")?;
            if self.branch_name_conflicts(bare, &name, other, &mut ref_format, cancel)? {
                return Err("The requested branch conflicts with the spelling or namespace of an existing branch. Review the ref names and storage format.".into());
            }
        }
        if let Some(oid) = &tip {
            let resolved = self.inspect_clone_cancellable(
                bare,
                &["rev-parse", "--verify", "--end-of-options", &name],
                cancel,
            )?;
            if parse_oid(resolved.trim_ascii_end())? != *oid {
                return Err("Git resolves the branch to a different commit than its exact ref name. Review conflicting branch spellings.".into());
            }
        } else {
            self.reject_indirect_ref(bare, &name, cancel)?;
        }
        Ok(tip)
    }

    // for-each-ref omits dangling symbolic refs. Git's no-deref create can
    // replace one, so distinguish one from an available new branch name.
    fn reject_indirect_ref(
        &self,
        bare: &Path,
        name: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let mut cmd = self.isolated_command();
        cmd.arg("-C")
            .arg(bare)
            .args(["symbolic-ref", "--no-recurse", "--quiet", name]);
        let out = Self::read_command_output_cancellable(cmd, "symbolic-ref", cancel)?;
        match out.status.code() {
            Some(0) => Err("An indirect ref already occupies the requested name.".into()),
            Some(1) => Ok(()),
            _ => Err("Git could not verify the requested ref.".into()),
        }
    }

    fn registrations(&self, bare: &Path) -> Result<Vec<Registration>, String> {
        self.registrations_cancellable(bare, &AtomicBool::new(false))
    }

    fn registrations_cancellable(
        &self,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Vec<Registration>, String> {
        let data = self.inspect_clone_cancellable(
            bare,
            &["worktree", "list", "--porcelain", "-z"],
            cancel,
        )?;
        Self::parse_registrations(&data)
    }

    fn parse_registrations(data: &[u8]) -> Result<Vec<Registration>, String> {
        let mut records = Vec::new();
        let mut current: Option<Registration> = None;
        for token in data.split(|b| *b == 0) {
            if token.is_empty() {
                if let Some(record) = current.take() {
                    records.push(record);
                }
            } else if let Some(path) = token.strip_prefix(b"worktree ") {
                if current.is_some() {
                    return Err("Invalid Git worktree registration.".into());
                }
                current = Some(Registration {
                    path: PathBuf::from(
                        std::str::from_utf8(path)
                            .map_err(|_| "Git returned a non-text worktree path.")?,
                    ),
                    ..Default::default()
                });
            } else {
                let record = current.as_mut().ok_or("Missing Git worktree path.")?;
                if let Some(name) = token.strip_prefix(b"branch ") {
                    record.branch = name.to_vec();
                }
                if let Some(oid) = token.strip_prefix(b"HEAD ") {
                    // An unborn worktree still reserves its symbolic branch.
                    if !matches!(oid.len(), 40 | 64) || !oid.iter().all(|b| *b == b'0') {
                        record.head = parse_oid(oid)?;
                    }
                }
                if token == b"bare" {
                    record.bare = true;
                }
                record.detached |= token == b"detached";
                record.stale |= token == b"prunable" || token.starts_with(b"prunable ");
                record.locked |= token == b"locked" || token.starts_with(b"locked ");
                record.incomplete |= record.stale || token == b"locked initializing";
            }
        }
        Ok(records)
    }

    pub(crate) fn worktree_registered_at(&self, bare: &Path, path: &Path) -> Result<bool, String> {
        for record in self.registrations(bare)? {
            if equal_path(&record.path, path)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn missing_worktree_is_registered(
        &self,
        bare: &Path,
        checkout: &Path,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        for record in self.guarded_registrations(bare, cancel)? {
            if !record.bare && equal_path(&record.path, checkout)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn recovery_registrations(
        &self,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Vec<RecoveryRegistration>, String> {
        Ok(self
            .recovery_registration_details(bare, cancel)?
            .into_iter()
            .map(|(record, _)| record)
            .collect())
    }

    pub(crate) fn recovery_registration_details(
        &self,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Vec<(RecoveryRegistration, bool)>, String> {
        let mut records: Vec<_> = self
            .guarded_registrations(bare, cancel)?
            .into_iter()
            .filter(|record| !record.bare)
            .map(|record| {
                let detached = record.detached && record.branch.is_empty();
                RecoveryRegistration::try_from(record).map(|record| (record, detached))
            })
            .collect::<Result<_, _>>()?;
        records.sort();
        Ok(records)
    }

    pub(crate) fn backup_registrations(
        &self,
        bare: &crate::storage::OpenDirectory,
        saved_bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Vec<RecoveryRegistration>, String> {
        const AMBIGUOUS: &str =
            "Git could not verify the backup's relative worktree registration paths.";
        let mut projected = BTreeMap::new();
        let records = self.read_guarded_registrations(bare, cancel, |admin| {
            if let Some((current, saved)) =
                super::advisory::relative_backup_paths(admin, saved_bare)?
                && projected.insert(current, saved).is_some()
            {
                return Err(AMBIGUOUS.into());
            }
            Ok(())
        })?;
        let mut projected_records = Vec::new();
        let mut observed = BTreeSet::new();
        for mut record in records.into_iter().filter(|record| !record.bare) {
            Self::check_read_cancel(cancel)?;
            let current = super::advisory::normalized_worktree_path(&record.path)?;
            if !observed.insert(current.clone()) {
                return Err(AMBIGUOUS.into());
            }
            if let Some(saved) = projected.remove(&current) {
                if !record.stale && !Self::same_advisory_path(&current, &saved)? {
                    return Err("A relative worktree registration may still depend on the candidate location. Verify that checkout before moving the backup.".into());
                }
                record.path = saved;
            }
            projected_records.push(RecoveryRegistration::try_from(record)?);
        }
        if !projected.is_empty() {
            return Err(AMBIGUOUS.into());
        }
        projected_records.sort();
        Ok(projected_records)
    }

    pub(crate) fn backup_unregistered_checkout_paths(
        bare: &crate::storage::OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<Vec<PathBuf>, String> {
        use std::ffi::OsStr;

        const MAX_REGISTRATIONS: usize = 256;
        Self::check_read_cancel(cancel)?;
        if bare
            .open_child(OsStr::new("worktrees"))
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(Vec::new());
        }
        let mut paths = Vec::new();
        open_bare_registration_directory(bare, cancel, |admin| {
            if paths.len() == MAX_REGISTRATIONS {
                return Err("The worktree registration review limit was reached.".into());
            }
            paths.push(super::advisory::backup_checkout_registration_path(admin)?);
            Ok(())
        })?;
        Ok(paths)
    }

    pub(crate) fn recovery_branch_reserved_by_operation(
        &self,
        bare: &crate::storage::OpenDirectory,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let branches = operation_reserved_branches(bare, cancel)?;
        self.recovery_branch_reservations(bare, branch, branches.iter().map(String::as_str), cancel)
            .map(|matches| !matches.is_empty())
    }

    pub(crate) fn recovery_local_branch_tip(
        &self,
        bare: &Path,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        self.validate_add_branch_cancellable(branch, cancel)?;
        let reference = format!("refs/heads/{branch}");
        let mut command = self.recovery_read_command(bare)?;
        command.args([
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)",
            "--",
            &reference,
        ]);
        let data = Self::read_command_cancellable(command, "for-each-ref", cancel)?;
        for line in data
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let fields: Vec<_> = line.trim_ascii_end().split(|byte| *byte == 0).collect();
            let [name, oid, object_type, symbolic] = fields.as_slice() else {
                return Err("Git returned an incomplete branch record.".into());
            };
            if *name == reference.as_bytes() {
                if *object_type != b"commit" || !symbolic.is_empty() {
                    return Err(
                        "The saved branch is indirect or has no locally available commit.".into(),
                    );
                }
                let enumerated = parse_oid(oid)?;
                let mut direct = self.recovery_read_command(bare)?;
                direct.args(["rev-parse", "--verify", "--end-of-options", &reference]);
                let resolved = Self::read_command_cancellable(direct, "rev-parse", cancel)?;
                if parse_oid(resolved.trim_ascii_end())? != enumerated {
                    return Err("Git resolves the saved branch to a different commit than its exact ref name. Review conflicting branch spellings separately.".into());
                }
                // Packed aliases can still resolve to the same commit today.
                // A subsequent loose write must not change another checkout.
                let mut all = self.recovery_read_command(bare)?;
                all.args(["for-each-ref", "--format=%(refname)", "--", "refs/heads/"]);
                let names = Self::read_command_cancellable(all, "for-each-ref", cancel)?;
                let mut format = None;
                for other in names.split(|b| *b == b'\n').filter(|name| !name.is_empty()) {
                    Self::check_read_cancel(cancel)?;
                    let other = std::str::from_utf8(other.trim_ascii_end())
                        .map_err(|_| "A local branch name is not valid UTF-8.")?;
                    if other != reference
                        && self.branch_name_conflicts(
                            bare,
                            &reference,
                            other,
                            &mut format,
                            cancel,
                        )?
                    {
                        return Err("The saved branch conflicts with another local ref spelling. Review the ref names and storage format.".into());
                    }
                }
                return Ok(Some(enumerated));
            }
        }
        // for-each-ref omits dangling symbolic refs. Keep them distinct from absent branches.
        let mut command = self.recovery_read_command(bare)?;
        command.args(["symbolic-ref", "--quiet", "--no-recurse", &reference]);
        match Self::read_command_output_cancellable(command, "symbolic-ref", cancel)?
            .status
            .code()
        {
            Some(0) => Err("The saved branch is indirect.".into()),
            Some(1) => Ok(None),
            _ => Err("Git could not verify the saved branch ref.".into()),
        }
    }

    pub(crate) fn verify_backup_reachable_objects(
        &self,
        bare: &crate::storage::OpenDirectory,
        head: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        const UNVERIFIED_OBJECTS: &str = "Could not verify all reachable Git objects for the saved branch. Preserve the candidate and review its history separately.";
        use std::ffi::OsStr;

        // A shallow boundary can make a partial walk succeed without visiting
        // missing parents. A complete walk must also ignore external grafts.
        match bare.open_regular_file(OsStr::new("shallow")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(UNVERIFIED_OBJECTS.into()),
        }
        let mut command = self.recovery_read_command(&bare.path)?;
        command
            .env(
                "GIT_GRAFT_FILE",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            // --missing=print also reports missing promisor objects. The
            // controlled command environment forbids lazy fetch and transport.
            .args([
                "rev-list",
                "--objects",
                "--no-object-names",
                "--missing=print",
                "--end-of-options",
                head,
                "--",
            ]);
        let (status, missing, _) =
            Self::read_command_with_mutation_cancel(command, "rev-list", cancel, |output| {
                let mut output = BufReader::new(output);
                let mut line = Vec::new();
                let mut missing = false;
                while output.read_until(b'\n', &mut line)? != 0 {
                    missing |= line.starts_with(b"?");
                    line.clear();
                }
                Ok(missing)
            })
            .map_err(|_| UNVERIFIED_OBJECTS)?;
        if !status.success() || missing || !bare.is_current() {
            return Err(UNVERIFIED_OBJECTS.into());
        }
        // rev-list checks presence. fsck also inflates and validates objects;
        // its output is streamed away because it can include arbitrary names.
        let mut integrity = self.recovery_read_command(&bare.path)?;
        integrity
            .env(
                "GIT_GRAFT_FILE",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args([
                "fsck",
                "--full",
                "--no-reflogs",
                "--no-dangling",
                "--no-progress",
                head,
            ]);
        let (status, _, _) =
            Self::read_command_with_mutation_cancel(integrity, "fsck", cancel, |mut output| {
                io::copy(&mut output, &mut io::sink())
            })
            .map_err(|_| UNVERIFIED_OBJECTS)?;
        if !status.success() || !bare.is_current() {
            return Err(UNVERIFIED_OBJECTS.into());
        }
        Ok(())
    }

    fn recovery_read_command(&self, bare: &Path) -> Result<std::process::Command, String> {
        let git_dir = git_path(bare)?;
        let mut command = self.isolated_command();
        command
            .arg("-C")
            .arg(bare)
            .arg("--git-dir")
            .arg(&git_dir)
            .env("GIT_COMMON_DIR", &git_dir);
        Ok(command)
    }

    fn guarded_registrations(
        &self,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Vec<Registration>, String> {
        // With no checkout to establish the Git link, name the verified bare
        // directly so Git cannot discover a containing or foreign repository.
        Self::check_read_cancel(cancel)?;
        let bare_directory = crate::storage::open_directory(bare)
            .map_err(|_| "The managed bare repository could not be verified.")?;
        self.read_guarded_registrations(&bare_directory, cancel, |_| Ok(()))
    }

    fn read_guarded_registrations(
        &self,
        bare: &crate::storage::OpenDirectory,
        cancel: &AtomicBool,
        inspect_admin: impl FnMut(&crate::storage::OpenDirectory) -> Result<(), String>,
    ) -> Result<Vec<Registration>, String> {
        let Some(worktrees) = open_bare_registration_directory(bare, cancel, inspect_admin)? else {
            return Ok(Vec::new());
        };
        let inspect = |args: &[&str]| {
            Self::check_read_cancel(cancel)?;
            let mut command = self.recovery_read_command(&bare.path)?;
            command.args(args);
            Self::read_command_cancellable(command, args[0], cancel)
        };
        // An explicit common directory changes rev-parse's bare inference.
        // Check the effective main-worktree setting from verified config files.
        if !self.is_standalone_repository_at(bare, true, cancel)? {
            return Err("The managed path is not a bare Git repository.".into());
        }
        let data = inspect(&["worktree", "list", "--porcelain", "-z"])?;
        if !bare.is_current() || !worktrees.is_current() {
            return Err("The managed Git registration directory changed during inspection.".into());
        }
        Self::parse_registrations(&data)
    }

    pub(crate) fn require_branch_available(
        &self,
        bare: &Path,
        branch: &str,
        destination: &Path,
    ) -> Result<(), String> {
        self.require_branch_available_cancellable(
            bare,
            branch,
            destination,
            &AtomicBool::new(false),
        )
    }

    pub(crate) fn require_branch_available_cancellable(
        &self,
        bare: &Path,
        branch: &str,
        destination: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let name = format!("refs/heads/{branch}");
        let mut detached = false;
        let mut ref_format = None;
        for record in self.registrations_cancellable(bare, cancel)? {
            GitRead::preflight(cancel).check("worktree list")?;
            if record.bare {
                continue;
            }
            detached |= record.branch.is_empty();
            if equal_path(&record.path, destination)? {
                return Err(format!(
                    "A worktree is already registered at {}. Review that registration or choose another workspace.",
                    record.path.display()
                ));
            }
            if !record.branch.is_empty()
                && self.branch_name_conflicts(
                    bare,
                    &name,
                    std::str::from_utf8(&record.branch)
                        .map_err(|_| "A registered branch name is not valid UTF-8.")?,
                    &mut ref_format,
                    cancel,
                )?
            {
                let conflict = if record.stale {
                    "Git has a stale registration for this branch"
                } else if record.locked {
                    "Git has a locked registration for this branch"
                } else {
                    "This branch is already checked out in another worktree"
                };
                return Err(format!(
                    "{conflict} at {}. Review that checkout or choose another branch.",
                    record.path.display()
                ));
            }
        }
        if detached {
            let directory = crate::storage::open_directory(bare)
                .map_err(|_| "The managed bare repository could not be verified.")?;
            if self.recovery_branch_reserved_by_operation(&directory, branch, cancel)? {
                return Err(
                    "This branch is in use by a rebase or bisect in another worktree.".into(),
                );
            }
        }
        Ok(())
    }

    pub(crate) fn new_branch_base(
        &self,
        bare: &Path,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        // Git can retain per-branch settings independently of the ref. A new
        // branch must not silently pick up an old upstream or erase its config.
        let mut cmd = self.isolated_command();
        cmd.arg("-C").arg(bare).args([
            "config",
            "--includes",
            "--get-all",
            &format!("branch.{branch}.merge"),
        ]);
        let settings = Self::read_command_output_cancellable(cmd, "config", cancel)?;
        match settings.status.code() {
            Some(1) => self.local_head_commit(bare, cancel),
            Some(0) => Err("Git already has upstream settings for this branch name. Choose another name or review the repository's branch configuration.".into()),
            _ => Err("Could not inspect the repository's branch configuration.".into()),
        }
    }

    fn local_head_commit(&self, bare: &Path, cancel: &AtomicBool) -> Result<String, String> {
        let commit = self
            .inspect_clone_cancellable(
                bare,
                &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
                cancel,
            )
            .map_err(
                |_| "The managed repository needs a local HEAD commit to start a new branch.",
            )?;
        parse_oid(commit.trim_ascii_end())
    }

    pub(crate) fn prepare_local_branch(
        &self,
        bare: &Path,
        workspace: &Path,
        branch: &str,
        oid: &str,
        operation_id: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        parse_oid(oid.as_bytes())?;
        let (proof, _) = operation_refs(operation_id)?;
        if self.add_branch_prepared(bare, branch, oid, &proof, None, cancel)? {
            return Ok(());
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Add worktree canceled.".into());
        }
        if self.new_branch_base(bare, branch, cancel)? != oid {
            return Err("The local HEAD commit changed. Review the new branch again.".into());
        }
        if let Some(conflict) =
            self.checkout_path_conflict_cancellable(bare, workspace, oid, true, cancel)?
        {
            return Err(conflict);
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Add worktree canceled.".into());
        }
        // Verify HEAD with dereferencing enabled to lock the base branch as
        // well as HEAD. Create the new branch and its proof as direct refs.
        self.ref_transaction(
            bare,
            &[],
            &format!("verify HEAD {oid}\noption no-deref\ncreate refs/heads/{branch} {oid}\noption no-deref\ncreate {proof} {oid}\n"),
        )
    }

    /// A matching branch and private ref prove this operation already created
    /// the branch. An existing branch alone is never proof of ownership.
    fn add_branch_prepared(
        &self,
        bare: &Path,
        branch: &str,
        oid: &str,
        proof: &str,
        previous: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let existing = self.local_branch_tip_cancellable(bare, branch, cancel)?;
        let owned = self.private_ref_cancellable(bare, proof, cancel)?;
        match (existing.as_deref(), owned.as_deref()) {
            (tip, None) if tip == previous => Ok(false),
            (Some(tip), Some(marker)) if tip == oid && marker == oid => Ok(true),
            _ => Err(
                "The branch or operation reference changed outside this Add worktree operation."
                    .into(),
            ),
        }
    }

    pub(crate) fn pin_origin_branch(
        &self,
        bare: &Path,
        target: ReviewedOriginBranch<'_>,
        tracking: Option<&BranchTracking>,
        operation_id: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let ReviewedOriginBranch {
            origin,
            name: branch,
            commit: oid,
        } = target;
        self.validate_add_branch_cancellable(branch, cancel)?;
        parse_oid(oid.as_bytes())?;
        let (proof, fetched) = operation_refs(operation_id)?;
        self.verify_managed_origin_cancellable(bare, origin, cancel)?;
        if self.add_branch_prepared(
            bare,
            branch,
            oid,
            &proof,
            tracking.and_then(|t| t.previous.as_deref()),
            cancel,
        )? {
            return Ok(());
        }
        if let Some(before) = tracking {
            self.check_tracking_before(bare, branch, before, cancel)?;
        }
        let fetch_tip = self.private_ref_cancellable(bare, &fetched, cancel)?;
        if fetch_tip.as_deref().is_some_and(|tip| tip != oid) {
            return Err("The private fetch reference changed.".into());
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Add worktree canceled.".into());
        }
        if self.origin_branch_tip(origin, branch, cancel)?.as_deref() != Some(oid) {
            return Err("The origin branch moved or disappeared. Review the branch again.".into());
        }
        if !self.commit_available_cancellable(bare, oid, cancel)? {
            if fetch_tip.is_some() {
                return Err("The fetched commit is no longer available.".into());
            }
            self.fetch_add_commit(bare, origin, branch, oid, &fetched, cancel)?;
            self.ref_transaction(bare, &["--no-deref"], &format!("create {fetched} {oid}\n"))?;
        }
        Ok(())
    }

    pub(crate) fn create_pinned_origin_branch(
        &self,
        bare: &Path,
        destination: &Path,
        target: ReviewedOriginBranch<'_>,
        tracking: Option<&BranchTracking>,
        operation_id: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let (proof, fetched) = operation_refs(operation_id)?;
        let ReviewedOriginBranch {
            name: branch,
            commit: oid,
            ..
        } = target;
        let previous = tracking.and_then(|t| t.previous.as_deref());
        if self.add_branch_prepared(bare, branch, oid, &proof, previous, cancel)? {
            return self.finish_tracking(bare, branch, oid, tracking, cancel);
        }
        let fetch_tip = self.private_ref_cancellable(bare, &fetched, cancel)?;
        if cancel.load(Ordering::Acquire) {
            return Err("Add worktree canceled.".into());
        }
        let workspace = destination.parent().ok_or("Missing checkout parent.")?;
        // A remote-only commit first becomes inspectable here. Refuse an
        // unrepresentable tree before creating the local branch or checkout.
        if let Some(conflict) =
            self.checkout_path_conflict_cancellable(bare, workspace, oid, true, cancel)?
        {
            return Err(conflict);
        }
        GitRead::preflight(cancel).check("update-ref")?;
        let mut transaction = match previous {
            Some(old) => {
                if old != oid && !self.is_commit_ancestor_cancellable(bare, old, oid, cancel)? {
                    return Err("The local branch has diverged from origin. Keep the local branch or reconcile its history before retrying.".into());
                }
                format!("update refs/heads/{branch} {oid} {old}\n")
            }
            None => format!("create refs/heads/{branch} {oid}\n"),
        };
        transaction.push_str(&format!("create {proof} {oid}\n"));
        if let Some(before) = tracking {
            self.check_tracking_before(bare, branch, before, cancel)?;
            let remote = format!("refs/remotes/origin/{branch}");
            match &before.cached {
                Some(old) => transaction.push_str(&format!("update {remote} {oid} {old}\n")),
                None => transaction.push_str(&format!("create {remote} {oid}\n")),
            }
        }
        if fetch_tip.is_some() {
            transaction.push_str(&format!("verify {fetched} {oid}\n"));
        }
        // Another checkout could have claimed the branch during the transfer.
        self.require_branch_available_cancellable(bare, branch, destination, cancel)?;
        Self::check_read_cancel(cancel)?;
        self.ref_transaction(bare, &["--no-deref"], &transaction)?;
        self.finish_tracking(bare, branch, oid, tracking, cancel)
    }

    pub(crate) fn release_unapplied_add(
        &self,
        bare: &Path,
        operation_id: &str,
        oid: &str,
    ) -> Result<bool, String> {
        parse_oid(oid.as_bytes())?;
        let (proof, fetched) = operation_refs(operation_id)?;
        if self.private_ref(bare, &proof)?.is_some() {
            return Ok(false);
        }
        match self.private_ref(bare, &fetched)? {
            None => Ok(true),
            Some(value) if value == oid => {
                self.ref_transaction(
                    bare,
                    &["--no-deref"],
                    &format!("verify {proof}\ndelete {fetched} {oid}\n"),
                )?;
                Ok(true)
            }
            Some(_) => Ok(false),
        }
    }

    pub(crate) fn release_unapplied_local_add(
        &self,
        bare: &Path,
        operation_id: &str,
        oid: &str,
    ) -> Result<bool, String> {
        parse_oid(oid.as_bytes())?;
        let (proof, _) = operation_refs(operation_id)?;
        Ok(self.private_ref(bare, &proof)?.is_none())
    }

    pub(crate) fn finish_local_add_ref(
        &self,
        bare: &Path,
        operation_id: &str,
        oid: &str,
        pinned_branch: Option<&str>,
    ) -> Result<(), String> {
        let (proof, _) = operation_refs(operation_id)?;
        self.finish_add_refs(bare, [proof], oid, pinned_branch)
    }

    pub(crate) fn finish_add_ref(
        &self,
        bare: &Path,
        operation_id: &str,
        oid: &str,
        pinned_branch: Option<&str>,
    ) -> Result<(), String> {
        let (proof, fetched) = operation_refs(operation_id)?;
        self.finish_add_refs(bare, [proof, fetched], oid, pinned_branch)
    }

    fn finish_add_refs(
        &self,
        bare: &Path,
        refs: impl IntoIterator<Item = String>,
        oid: &str,
        pinned_branch: Option<&str>,
    ) -> Result<(), String> {
        parse_oid(oid.as_bytes())?;
        let mut transaction = String::new();
        if let Some(branch) = pinned_branch {
            self.validate_add_branch(branch)?;
            // A failed checkout has no verified membership keeping its branch.
            // Hold the reviewed tip stable while removing its recovery refs.
            transaction.push_str(&format!("verify refs/heads/{branch} {oid}\n"));
        }
        for name in refs {
            if let Some(value) = self.private_ref(bare, &name)? {
                if value != oid {
                    return Err(
                        "An operation reference changed. Its contents were preserved.".into(),
                    );
                }
                transaction.push_str(&format!("delete {name} {oid}\n"));
            }
        }
        if !transaction.is_empty() {
            self.ref_transaction(bare, &["--no-deref"], &transaction)?;
        }
        Ok(())
    }

    fn private_ref(&self, bare: &Path, name: &str) -> Result<Option<String>, String> {
        self.private_ref_cancellable(bare, name, &AtomicBool::new(false))
    }

    fn private_ref_cancellable(
        &self,
        bare: &Path,
        name: &str,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        let data = self.inspect_clone_cancellable(
            bare,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(symref)",
                name,
            ],
            cancel,
        )?;
        if data.is_empty() {
            self.reject_indirect_ref(bare, name, cancel)?;
            return Ok(None);
        }
        let fields: Vec<_> = data.trim_ascii_end().split(|b| *b == 0).collect();
        if fields.len() != 3 || fields[0] != name.as_bytes() || !fields[2].is_empty() {
            return Err("An operation reference conflicts with another ref.".into());
        }
        Ok(Some(parse_oid(fields[1])?))
    }

    fn ref_transaction(&self, bare: &Path, options: &[&str], updates: &str) -> Result<(), String> {
        let mut cmd = self.isolated_command();
        cmd.arg("-C")
            .arg(bare)
            .args(["update-ref", "--stdin"])
            .args(options);
        let output = Self::read_command_input(cmd, "update-ref", Some(updates.as_bytes()))?;
        if !output.status.success() {
            return Err("Git could not safely update the reviewed refs. Check for a conflicting branch or operation.".into());
        }
        Ok(())
    }

    pub(crate) fn validate_checkout_config(&self, bare: &Path) -> Result<(), String> {
        // The checkout isolates user/system config and explicitly disables LFS.
        // Review direct repository settings without following includes.
        self.validate_recovery_checkout_config(bare, &AtomicBool::new(false))
    }

    pub(crate) fn validate_recovery_checkout_config(
        &self,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        Self::check_read_cancel(cancel)?;
        let directory = crate::storage::open_directory(bare)
            .map_err(|_| "The managed bare repository could not be verified.")?;
        self.validate_checkout_config_at(&directory, cancel)
    }

    pub(crate) fn add_linked_worktree(
        &self,
        bare: &Path,
        destination: &Path,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        self.validate_add_branch(branch)?;
        self.validate_checkout_config(bare)?;
        self.require_branch_available(bare, branch, destination)?;
        let mut cmd = self.isolated_command();
        cmd.arg("-C").arg(bare);
        let cmd = Self::linked_worktree_add_command(cmd, destination, branch)?;
        run_git_write(cmd, cancel, CLONE_TIMEOUT, WORKTREE_ADD_FAILURE)
            .map_err(|error| error.message)
    }

    fn linked_worktree_add_command(
        mut cmd: std::process::Command,
        destination: &Path,
        branch: &str,
    ) -> Result<std::process::Command, String> {
        let destination = git_path(destination)?;
        cmd.args([
            "-c",
            "submodule.recurse=false",
            "-c",
            "filter.lfs.smudge=",
            "-c",
            "filter.lfs.clean=",
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.required=false",
            "worktree",
            "add",
            "--no-guess-remote",
            "--",
            &destination,
            branch,
        ])
        .stdout(Stdio::null());
        Ok(cmd)
    }

    pub fn verify_worktree(
        &self,
        checkout: &Path,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        self.checkout_registration(bare, checkout, cancel)
            .map(|_| ())
    }

    /// Check the effective root and index after the caller verifies the linkage.
    pub(crate) fn verify_relocated_worktree(
        &self,
        checkout: &crate::storage::OpenDirectory,
        bare: &crate::storage::OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        Self::check_read_cancel(cancel)?;
        let (_, admin) = super::advisory::linked_admin_directories(checkout, bare, &bare.path)?;
        let read = GitRead::advisory(cancel, None);
        self.verify_linked_configs_for_probe(bare, &admin, checkout, read)?;
        let index = admin
            .open_regular_file(std::ffi::OsStr::new("index"))
            .map_err(|_| "Could not inspect the checkout's Git index.")?;
        // Parse a private snapshot. Reading the live split index can update
        // the mtime of its shared index even with optional locks disabled.
        self.verify_backup_index(bare, index, read)
    }

    fn checkout_registration(
        &self,
        bare: &Path,
        destination: &Path,
        cancel: &AtomicBool,
    ) -> Result<Registration, String> {
        Self::check_read_cancel(cancel)?;
        self.verify_worktree_paths(destination, bare)?;
        let mut found = None;
        Self::check_read_cancel(cancel)?;
        for record in self.registrations(bare)? {
            if !equal_path(&record.path, destination)? {
                continue;
            }
            if found.is_some() || record.bare || record.incomplete {
                return Err("The checkout registration is incomplete or ambiguous.".into());
            }
            found = Some(record);
        }
        let registration = found.ok_or("Git has no completed registration for this checkout.")?;
        let gitfile = destination.join(".git");
        crate::storage::require_regular_file(
            &fs::symlink_metadata(&gitfile).map_err(|_| "The checkout gitfile is missing.")?,
        )
        .map_err(|_| "The checkout gitfile was replaced.")?;
        Self::check_read_cancel(cancel)?;
        let admin = self.inspect_clone(destination, &["rev-parse", "--absolute-git-dir"])?;
        let admin = Path::new(
            std::str::from_utf8(admin.trim_ascii_end())
                .map_err(|_| "Invalid Git metadata path.")?,
        );
        let admin = crate::storage::open_directory(admin)
            .map_err(|_| "The linked checkout metadata is unavailable.")?;
        if !admin
            .path
            .parent()
            .is_some_and(|p| equal_path(p, &bare.join("worktrees")).unwrap_or(false))
        {
            return Err("The checkout metadata is outside the managed bare repository.".into());
        }
        let backlink_path = admin.path.join("gitdir");
        crate::storage::require_regular_file(
            &fs::symlink_metadata(&backlink_path)
                .map_err(|_| "The checkout registration backlink is missing.")?,
        )
        .map_err(|_| "The checkout registration backlink is not a regular file.")?;
        let backlink = fs::read_to_string(&backlink_path)
            .map_err(|_| "The checkout is missing its Git registration backlink.")?;
        let backlink = admin.path.join(strip_line_end(&backlink));
        if !super::same_directory(&backlink, &gitfile)? {
            return Err("The Git registration points to another checkout.".into());
        }
        let index = fs::symlink_metadata(admin.path.join("index"))
            .map_err(|_| "The checkout index is missing; checkout initialization is incomplete.")?;
        crate::storage::require_regular_file(&index)
            .map_err(|_| "The checkout index is not a regular file.")?;
        Ok(registration)
    }

    pub(crate) fn verify_added_worktree(
        &self,
        bare: &Path,
        destination: &Path,
        branch: &str,
    ) -> Result<String, String> {
        let expected = format!("refs/heads/{branch}");
        let registration =
            self.checkout_registration(bare, destination, &AtomicBool::new(false))?;
        if registration.branch != expected.as_bytes() {
            return Err("The checkout registration uses a different branch.".into());
        }
        let head = registration.head;
        for (args, value) in [
            (
                &["symbolic-ref", "--no-recurse", "HEAD"][..],
                expected.as_str(),
            ),
            (
                &["rev-parse", "--verify", "HEAD^{commit}"][..],
                head.as_str(),
            ),
        ] {
            if self.inspect_clone(destination, args)?.trim_ascii_end() != value.as_bytes() {
                return Err("The checkout branch or commit changed during verification.".into());
            }
        }
        Ok(head)
    }

    pub(crate) fn is_commit_ancestor(
        &self,
        bare: &Path,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, String> {
        self.is_commit_ancestor_cancellable(bare, ancestor, descendant, &AtomicBool::new(false))
    }

    pub(crate) fn is_commit_ancestor_cancellable(
        &self,
        bare: &Path,
        ancestor: &str,
        descendant: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        parse_oid(ancestor.as_bytes())?;
        parse_oid(descendant.as_bytes())?;
        let directory = crate::storage::open_directory(bare)
            .map_err(|_| "Could not open the managed repository for ancestry verification.")?;
        self.require_complete_history(&directory, cancel)?;
        let mut command = self.isolated_command();
        command
            // Prove ancestry from local commit objects without grafted parents.
            .env(
                "GIT_GRAFT_FILE",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .arg("-C")
            .arg(bare)
            .args([
                "-c",
                "core.commitGraph=false",
                "merge-base",
                "--is-ancestor",
                "--",
                ancestor,
                descendant,
            ]);
        let output = Self::read_command_output_cancellable(command, "merge-base", cancel)?;
        if !directory.is_current() {
            return Err("The repository moved during ancestry verification.".into());
        }
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => {
                Err("Git could not verify the reviewed commit in the local branch history.".into())
            }
        }
    }

    fn require_complete_history(
        &self,
        bare: &crate::storage::OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        const INCOMPLETE: &str = "Cannot verify ancestry in a shallow or partial repository. Restore complete history before advancing the branch.";
        if bare.has_entry("shallow".as_ref()).map_err(|_| INCOMPLETE)? {
            return Err(INCOMPLETE.into());
        }
        let mut command = self.isolated_command();
        command.arg("-C").arg(&bare.path).args([
            "config",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.(promisor|partialclonefilter))$",
        ]);
        let config = Self::read_command_output_cancellable(command, "config", cancel)?;
        if config.status.code() != Some(1) {
            return Err(INCOMPLETE.into());
        }
        // Removing the config alone does not make a promisor pack complete.
        let objects = bare
            .open_child("objects".as_ref())
            .map_err(|_| INCOMPLETE)?;
        match objects.open_child("pack".as_ref()) {
            Ok(pack) => {
                for entry in pack.entry_names().map_err(|_| INCOMPLETE)? {
                    Self::check_read_cancel(cancel)?;
                    if entry
                        .map_err(|_| INCOMPLETE)?
                        .as_encoded_bytes()
                        .ends_with(b".promisor")
                    {
                        return Err(INCOMPLETE.into());
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(INCOMPLETE.into()),
        }
        Ok(())
    }
}

fn open_bare_registration_directory(
    bare: &crate::storage::OpenDirectory,
    cancel: &AtomicBool,
    mut inspect: impl FnMut(&crate::storage::OpenDirectory) -> Result<(), String>,
) -> Result<Option<crate::storage::OpenDirectory>, String> {
    use std::{ffi::OsStr, io::ErrorKind::NotFound};

    let invalid = "The managed bare repository has an unavailable or linked Git metadata path.";
    match bare.open_regular_file(OsStr::new("commondir")) {
        Err(error) if error.kind() == NotFound => {}
        _ => return Err("The managed bare repository redirects its common Git directory.".into()),
    }
    let worktrees = match bare.open_child(OsStr::new("worktrees")) {
        Ok(directory) => directory,
        Err(error) if error.kind() == NotFound => return Ok(None),
        Err(_) => return Err(invalid.into()),
    };
    let mut inspect_admin = |name: &OsStr| -> Result<(), String> {
        let admin = worktrees.open_child(name).map_err(|_| invalid)?;
        for name in ["HEAD", "gitdir", "commondir", "locked"] {
            match admin.open_regular_file(OsStr::new(name)) {
                Ok(_) => {}
                Err(error) if error.kind() == NotFound && name == "locked" => {}
                Err(error) if error.kind() == NotFound => {
                    return Err("Git has incomplete worktree registration metadata. Preserve the registration and resolve it separately.".into());
                }
                Err(_) => return Err(invalid.into()),
            }
        }
        inspect(&admin)
    };
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, Dir, FileType, statat};
        use std::os::unix::ffi::OsStrExt;

        for entry in Dir::read_from(worktrees.handle()).map_err(|_| invalid)? {
            Git::check_read_cancel(cancel)?;
            let entry = entry.map_err(|_| invalid)?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let stat =
                statat(worktrees.handle(), name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| invalid)?;
            match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory => inspect_admin(OsStr::from_bytes(name.to_bytes()))?,
                FileType::Symlink => return Err(invalid.into()),
                _ => {}
            }
        }
    }
    #[cfg(windows)]
    for entry in fs::read_dir(&worktrees.path).map_err(|_| invalid)? {
        Git::check_read_cancel(cancel)?;
        let entry = entry.map_err(|_| invalid)?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(|_| invalid)?;
        if crate::storage::is_link(&metadata) {
            return Err(invalid.into());
        }
        if metadata.is_dir() {
            inspect_admin(&entry.file_name())?;
        }
    }
    if !bare.is_current() || !worktrees.is_current() {
        return Err(invalid.into());
    }
    Ok(Some(worktrees))
}

// Detached HEAD during rebase or bisect still reserves the original
// branch. Git's worktree list omits it, although worktree add enforces it.
fn operation_reserved_branches(
    bare: &crate::storage::OpenDirectory,
    cancel: &AtomicBool,
) -> Result<BTreeSet<String>, String> {
    use std::{
        ffi::OsStr,
        io::{ErrorKind, Read},
    };
    let unreadable = "Could not verify branch reservations in another worktree.";
    let mut reserved = BTreeSet::new();
    open_bare_registration_directory(bare, cancel, |admin| {
        for file in [
            "rebase-merge/head-name",
            "rebase-apply/head-name",
            "rebase-merge/update-refs",
            "BISECT_START",
        ] {
            let read = || -> std::io::Result<Vec<u8>> {
                let input = if let Some((parent, name)) = file.split_once('/') {
                    let state = admin.open_child(OsStr::new(parent))?;
                    let input = state.open_regular_file(OsStr::new(name))?;
                    state.verify_location()?;
                    input
                } else {
                    admin.open_regular_file(OsStr::new(file))?
                };
                let mut bytes = Vec::new();
                input
                    .take(super::OUTPUT_LIMIT + 1)
                    .read_to_end(&mut bytes)?;
                Ok(bytes)
            };
            let bytes = match read() {
                Ok(bytes) if bytes.len() as u64 <= super::OUTPUT_LIMIT => bytes,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                _ => return Err(unreadable.into()),
            };
            for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                if let Some(branch) = line.strip_prefix(b"refs/heads/").or_else(|| {
                    (file == "BISECT_START" && valid_operation_branch(line)).then_some(line)
                }) {
                    let branch = std::str::from_utf8(branch).map_err(|_| unreadable)?;
                    if !valid_operation_branch(branch.as_bytes()) {
                        return Err(unreadable.into());
                    }
                    reserved.insert(branch.to_owned());
                }
            }
        }
        admin.verify_location().map_err(|_| unreadable.to_owned())
    })?;
    Ok(reserved)
}

fn valid_operation_branch(value: &[u8]) -> bool {
    !value.is_empty()
        && !value.iter().any(|c| {
            c.is_ascii_control()
                || matches!(c, b' ' | b'\\' | b':' | b'~' | b'^' | b'?' | b'*' | b'[')
        })
        && value.split(|b| *b == b'/').all(|component| {
            !component.is_empty()
                && !component.starts_with(b".")
                && !component.ends_with(b".lock")
                && !component.windows(2).any(|pair| pair == b"..")
        })
}

#[derive(Default)]
struct Registration {
    path: PathBuf,
    branch: Vec<u8>,
    head: String,
    bare: bool,
    detached: bool,
    incomplete: bool,
    stale: bool,
    locked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecoveryRegistration {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub locked: bool,
    pub stale: bool,
    pub incomplete: bool,
}

impl TryFrom<Registration> for RecoveryRegistration {
    type Error = String;

    fn try_from(record: Registration) -> Result<Self, Self::Error> {
        git_path(&record.path)?;
        let branch = if record.branch.is_empty() {
            None
        } else {
            let reference = std::str::from_utf8(&record.branch)
                .map_err(|_| "Git returned an unreadable worktree branch.")?;
            Some(
                reference
                    .strip_prefix("refs/heads/")
                    .filter(|branch| !branch.is_empty() && !branch.chars().any(char::is_control))
                    .ok_or("Git returned an invalid worktree branch.")?
                    .to_owned(),
            )
        };
        Ok(Self {
            path: record.path,
            branch,
            head: (!record.head.is_empty()).then_some(record.head),
            locked: record.locked,
            stale: record.stale,
            incomplete: record.incomplete,
        })
    }
}

fn equal_path(a: &Path, b: &Path) -> Result<bool, String> {
    Ok(crate::storage::paths_equal(
        Path::new(&git_path(a)?),
        Path::new(&git_path(b)?),
    ))
}

pub(super) fn parse_oid(data: &[u8]) -> Result<String, String> {
    if !matches!(data.len(), 40 | 64)
        || !data
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        || data.iter().all(|b| *b == b'0')
    {
        return Err("Git returned an invalid commit ID.".into());
    }
    Ok(String::from_utf8(data.to_vec()).expect("hexadecimal is UTF-8"))
}

fn operation_refs(id: &str) -> Result<(String, String), String> {
    if !Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
        return Err("Invalid Add worktree operation ID.".into());
    }
    Ok((
        format!("refs/bearforge/add/{id}/branch"),
        format!("refs/bearforge/add/{id}/fetch"),
    ))
}

#[cfg(test)]
#[path = "worktree_tests.rs"]
mod tests;
