use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use serde::Serialize;

use crate::{
    WorkspaceError, WorkspaceStore,
    bare_storage::check_pending_operations,
    git::{Git, RecoveryRegistration},
    state::{Registry, WorkspaceRecord, valid_repository_id},
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace::{overlaps, physical_location},
};

mod metadata;
pub(crate) use metadata::verify_stores;

const CANCELED: &str = "The backup review was canceled.";

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum BackupScope {
    Repository,
    Storage,
    Registry,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryBackupReview {
    scope: BackupScope,
    saved_path: PathBuf,
    observed_path: PathBuf,
    identity_match: Option<bool>,
    repositories: Vec<RepositoryEvidence>,
    members: Vec<MemberEvidence>,
    blockers: Vec<String>,
    guidance: Vec<String>,
    preserves: Vec<&'static str>,
    cannot_recover: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RepositoryEvidence {
    repository_id: String,
    saved_path: PathBuf,
    observed_path: Option<PathBuf>,
    identity_match: Option<bool>,
    blockers: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MemberEvidence {
    workspace_id: String,
    workspace_path: PathBuf,
    repository_id: String,
    path: PathBuf,
    expected_branch: String,
    expected_head: Option<String>,
    observed_branch: Option<String>,
    observed_head: Option<String>,
    registrations: Vec<RecoveryRegistration>,
    blockers: Vec<String>,
}

impl WorkspaceStore {
    pub fn review_repository_backup(
        &self,
        repository_id: &str,
        candidate: &Path,
    ) -> Result<RecoveryBackupReview, WorkspaceError> {
        self.review_repository_backup_with_cancel(repository_id, candidate, &AtomicBool::new(false))
    }

    pub fn review_repository_backup_with_cancel(
        &self,
        repository_id: &str,
        candidate: &Path,
        cancel: &AtomicBool,
    ) -> Result<RecoveryBackupReview, WorkspaceError> {
        check_cancel(cancel)?;
        let (registry, revision) = Registry::read_with_revision(self.data_dir())?;
        if registry.repository_record(repository_id).is_none() {
            return Err(unavailable("Choose a registered bare repository."));
        }
        let saved = registry
            .bare_storage
            .as_ref()
            .ok_or_else(|| unavailable("The workspace registry has no saved storage folder."))?;
        let directory = open_candidate(candidate)?;
        let saved_path = saved.folder.join(format!("{repository_id}.git"));
        let identity = registry.repository_identity(repository_id);
        let mut review = RecoveryBackupReview::new(
            BackupScope::Repository,
            saved_path,
            directory.path.clone(),
            identity.map(|id| *id == directory.identity),
        );
        check_folder_claims(self.data_dir(), &registry, &directory, &mut review, cancel)?;
        for id in registry
            .repository_ids()
            .filter(|id| id.as_str() != repository_id)
        {
            check_cancel(cancel)?;
            let claimed_path = saved.folder.join(format!("{id}.git"));
            if overlaps(&claimed_path, &directory.path)
                || registry.repository_identity(id) == Some(&directory.identity)
            {
                review.blockers.push(format!(
                    "The selected folder overlaps the saved bare repository for {id}."
                ));
            }
        }
        let saved_storage = saved.observe().ok();
        if saved_storage.is_none() {
            review.blockers.push(format!(
                "Verify the original bare storage at {} before restoring an individual repository.",
                saved.folder.display()
            ));
        }
        review.inspect_repository(
            &registry,
            &directory.path,
            repository_id,
            Some(&directory),
            Git::find().as_ref(),
            cancel,
        )?;
        review.finish_folder_review(self, &directory, saved_storage.as_ref(), &revision, cancel)?;
        Ok(review)
    }

    pub fn review_storage_backup(
        &self,
        candidate: &Path,
    ) -> Result<RecoveryBackupReview, WorkspaceError> {
        self.review_storage_backup_with_cancel(candidate, &AtomicBool::new(false))
    }

    pub fn review_storage_backup_with_cancel(
        &self,
        candidate: &Path,
        cancel: &AtomicBool,
    ) -> Result<RecoveryBackupReview, WorkspaceError> {
        check_cancel(cancel)?;
        let (registry, revision) = Registry::read_with_revision(self.data_dir())?;
        let saved = registry
            .bare_storage
            .as_ref()
            .ok_or_else(|| unavailable("The workspace registry has no saved storage folder."))?;
        let directory = open_candidate(candidate)?;
        let mut review = RecoveryBackupReview::new(
            BackupScope::Storage,
            saved.folder.clone(),
            directory.path.clone(),
            Some(saved.identity == directory.identity),
        );
        check_folder_claims(self.data_dir(), &registry, &directory, &mut review, cancel)?;
        review.inspect_storage(&registry, Some(&directory), cancel)?;
        match storage::open_writable_local_directory(&directory.path) {
            Ok(writable)
                if writable.identity == directory.identity
                    && storage::paths_equal(&writable.path, &directory.path) => {}
            Ok(_) => return Err(stale()),
            Err(_) => review.blockers.push(
                "The selected storage folder could not be verified as a writable local directory. Check its access before returning it to the saved path."
                    .into(),
            ),
        }
        review.finish_folder_review(self, &directory, None, &revision, cancel)?;
        Ok(review)
    }

    pub fn review_registry_backup(
        &self,
        candidate: &Path,
    ) -> Result<RecoveryBackupReview, WorkspaceError> {
        self.review_registry_backup_with_cancel(candidate, &AtomicBool::new(false))
    }

    pub fn review_registry_backup_with_cancel(
        &self,
        candidate: &Path,
        cancel: &AtomicBool,
    ) -> Result<RecoveryBackupReview, WorkspaceError> {
        check_cancel(cancel)?;
        let parent = candidate
            .parent()
            .ok_or_else(|| unavailable("Choose a registry backup file."))?;
        let filename = candidate
            .file_name()
            .ok_or_else(|| unavailable("Choose a registry backup file."))?;
        let parent = open_candidate(parent)?;
        let path = parent.path.join(filename);
        let (registry, revision) = Registry::read_recovery_backup(&parent, filename)?;
        let data = physical_location(self.data_dir()).map_err(folder_error)?;
        let mut review = RecoveryBackupReview::new(
            BackupScope::Registry,
            data.join("state.json"),
            path.clone(),
            None,
        );
        let storage = registry
            .bare_storage
            .as_ref()
            .and_then(|saved| match saved.observe() {
                Ok(directory) => Some(directory),
                Err(_) => {
                    review.blockers.push(format!(
                        "Verify the original bare storage specified by the backup at {}.",
                        saved.folder.display()
                    ));
                    None
                }
            });
        if registry.bare_storage.is_none() && registry.repository_ids().next().is_some() {
            review.blockers.push(
                "The backup has managed repositories with no saved bare storage folder.".into(),
            );
        }
        for (workspace_id, workspace) in &registry.workspaces {
            check_cancel(cancel)?;
            if let Err(reason) = verified_workspace(workspace) {
                review.blockers.push(format!(
                    "Workspace {workspace_id} at {} requires separate verification. {reason}",
                    workspace.folder.display()
                ));
            }
            if overlaps(&data, &workspace.folder) {
                review.blockers.push(format!(
                    "The workspace at {} overlaps Bearforge's application storage.",
                    workspace.folder.display()
                ));
            }
        }
        if let Some(directory) = storage.as_ref() {
            check_folder_claims(&data, &registry, directory, &mut review, cancel)?;
        }
        review.inspect_storage(&registry, storage.as_ref(), cancel)?;
        let active = Registry::read_with_revision(&data);
        if active.as_ref().is_ok_and(|(_, bytes)| !bytes.is_empty()) {
            review.blockers.push("The active registry is readable. Preserve it and review any differences before replacing it.".into());
        }
        if active
            .as_ref()
            .is_err_and(|error| error.code() == "registry_io")
        {
            review.blockers.push("The active registry could not be checked. Verify its location and access before restoring a backup.".into());
        }
        review.check_pending(&data);
        if !directory_still_matches(&parent)
            || Registry::read_recovery_backup(&parent, filename)
                .map(|(_, bytes)| bytes)
                .ok()
                .as_ref()
                != Some(&revision)
            || storage
                .as_ref()
                .is_some_and(|directory| !directory_still_matches(directory))
        {
            return Err(stale());
        }
        if review.has_blockers() {
            review.guidance.push("Keep the active registry file and operation records together. Resolve the reported blockers before using this backup.".into());
        } else {
            review.guidance.push("Close all Bearforge instances and recheck the active registry and operations/pending folder. Stop if the active registry is now readable or any pending operation record has appeared.".into());
            review.guidance.push(format!(
                "After those checks, preserve any existing registry under a separate name, then copy the reviewed backup to {}. Reopen Bearforge and check saved workspaces and storage.",
                review.saved_path.display()
            ));
        }
        check_cancel(cancel)?;
        Ok(review)
    }
}

impl RecoveryBackupReview {
    fn new(
        scope: BackupScope,
        saved_path: PathBuf,
        observed_path: PathBuf,
        identity_match: Option<bool>,
    ) -> Self {
        let (preserves, cannot_recover) = if matches!(scope, BackupScope::Registry) {
            (
                vec![
                    "A verified registry backup records saved folders, repository claims, and expected branches.",
                ],
                vec![
                    "Lost checkout files and private Git history require their own surviving Git data or backups.",
                    "This review checks the history reachable from saved workspace branches. Review other refs, tags, reflog-only history, and repositories without saved branches separately before restoring.",
                ],
            )
        } else {
            (
                vec![
                    "Surviving commits, refs, reflogs, and worktree registration metadata present in the selected folder.",
                ],
                vec![
                    "History absent from the selected folder and uncommitted checkout files require a separate verified source.",
                    "This review checks the history reachable from saved workspace branches. Review other refs, tags, reflog-only history, and repositories without saved branches separately before moving or restoring the folder.",
                ],
            )
        };
        Self {
            scope,
            saved_path,
            observed_path,
            identity_match,
            preserves,
            cannot_recover,
            repositories: Vec::new(),
            members: Vec::new(),
            blockers: Vec::new(),
            guidance: Vec::new(),
        }
    }

    fn inspect_storage(
        &mut self,
        registry: &Registry,
        selected: Option<&OpenDirectory>,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        let git = Git::find();
        let mut accounted = BTreeSet::new();
        for id in registry.repository_ids() {
            check_cancel(cancel)?;
            let filename = format!("{id}.git");
            let observed_path = selected.map(|root| root.path.join(&filename)).or_else(|| {
                registry
                    .bare_storage
                    .as_ref()
                    .map(|saved| saved.folder.join(&filename))
            });
            let observed = observed_path.as_deref().unwrap_or_else(|| Path::new(""));
            let bare = selected.and_then(|root| root.open_child(OsStr::new(&filename)).ok());
            if let Some(bare) = &bare {
                accounted.insert(bare.identity.clone());
            }
            self.inspect_repository(registry, observed, id, bare.as_ref(), git.as_ref(), cancel)?;
        }
        if let Some(selected) = selected
            && (matches!(self.scope, BackupScope::Registry)
                || !storage::paths_equal(&selected.path, &self.saved_path))
        {
            self.inspect_unregistered_storage(registry, selected, &accounted, cancel)?;
        }
        check_cancel(cancel)
    }

    fn inspect_unregistered_storage(
        &mut self,
        registry: &Registry,
        selected: &OpenDirectory,
        accounted: &BTreeSet<DirectoryIdentity>,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        let unresolved =
            "Could not check the selected storage folder for other worktree registrations.";
        let Ok(entries) = selected.entry_names() else {
            self.blockers.push(unresolved.into());
            return Ok(());
        };
        let registry_restore = matches!(self.scope, BackupScope::Registry);
        for entry in entries {
            check_cancel(cancel)?;
            let Ok(name) = entry else {
                self.blockers.push(unresolved.into());
                break;
            };
            let leaf = Path::new(&name);
            let conventional = leaf
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("git"));
            if registry_restore && !conventional {
                continue;
            }
            let repository_id = leaf.file_stem().and_then(OsStr::to_str).map(|id| {
                if cfg!(windows) {
                    id.to_ascii_lowercase()
                } else {
                    id.to_owned()
                }
            });
            if registry_restore && !repository_id.as_deref().is_some_and(valid_repository_id) {
                continue;
            }
            let metadata = fs::symlink_metadata(selected.path.join(&name));
            if metadata
                .as_ref()
                .is_ok_and(|metadata| metadata.is_file() && !storage::is_link(metadata))
            {
                continue;
            }
            if !conventional {
                self.blockers.push(format!(
                    "The directory or filesystem entry at {} was not checked for Git dependencies. Review it separately before moving storage.",
                    selected.path.join(&name).display()
                ));
                continue;
            }
            let Ok(bare) = selected.open_child(&name) else {
                self.blockers.push(format!(
                    "Could not verify worktree registration dependencies at {}.",
                    selected.path.join(&name).display()
                ));
                continue;
            };
            if accounted.contains(&bare.identity) {
                continue;
            }
            let paths = Git::backup_unregistered_checkout_paths(&bare, cancel);
            check_cancel(cancel)?;
            let Ok(paths) = paths else {
                self.blockers.push(format!(
                    "Could not verify worktree registrations in the unregistered repository at {}. Review its checkout dependencies before restoring this backup.",
                    bare.path.display()
                ));
                continue;
            };
            let Some(first) = paths.first() else {
                continue;
            };
            if registry_restore {
                let Some(repository_id) = repository_id.as_deref() else {
                    continue;
                };
                let mut missing_member = false;
                for (workspace_id, workspace) in &registry.workspaces {
                    check_cancel(cancel)?;
                    if !workspace.members.contains_key(repository_id)
                        && let Some(blocker) = omitted_membership(
                            workspace_id,
                            workspace,
                            repository_id,
                            &bare,
                            paths.iter().map(PathBuf::as_path),
                            cancel,
                        )?
                    {
                        self.blockers.push(blocker);
                        missing_member = true;
                    }
                }
                if !missing_member {
                    self.blockers.push(format!(
                        "The unregistered repository at {} has a Git registration at {} with no saved workspace membership in this backup. Review the registration before restoring the registry.",
                        bare.path.display(),
                        first.display()
                    ));
                }
            } else {
                self.blockers.push(format!(
                    "The unregistered repository at {} has a worktree registration at {}. Review its checkout dependencies before returning storage to the saved path.",
                    bare.path.display(),
                    first.display()
                ));
            }
        }
        check_cancel(cancel)
    }

    fn inspect_repository(
        &mut self,
        registry: &Registry,
        observed_path: &Path,
        repository_id: &str,
        bare: Option<&OpenDirectory>,
        git: Option<&Git>,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        let saved_path = registry
            .bare_storage
            .as_ref()
            .map_or_else(PathBuf::new, |saved| {
                saved.folder.join(format!("{repository_id}.git"))
            });
        let identity_match = bare
            .zip(registry.repository_identity(repository_id))
            .map(|(directory, identity)| directory.identity == *identity);
        let mut repository = RepositoryEvidence {
            repository_id: repository_id.to_owned(),
            saved_path,
            observed_path: bare.map(|directory| directory.path.clone()),
            identity_match,
            blockers: Vec::new(),
        };
        match identity_match {
            Some(true) => (),
            Some(false) => repository.blockers.push("The selected bare repository has a different directory identity. Review this copy separately.".into()),
            None => repository.blockers.push("The original bare repository identity could not be verified.".into()),
        }
        let inspection = (|| {
            let bare = bare.ok_or("The selected bare repository directory is unavailable.")?;
            let git = git.ok_or("Git is unavailable.")?;
            if !storage::paths_equal(&bare.path, observed_path) {
                return Err(
                    "The selected bare repository resolved to an unexpected path.".to_owned(),
                );
            }
            if !git.is_standalone_repository_at(bare, true, cancel)? {
                return Err("The selected directory could not be verified as a standalone bare Git repository.".into());
            }
            let ref_storage = git.verified_recovery_ref_storage_at(bare, cancel)?;
            metadata::verify_stores(bare, ref_storage.as_deref(), cancel)?;
            let origin = registry
                .repository_origin(repository_id)
                .map(|origin| git.managed_origin_matches_at(bare, origin, cancel));
            match origin {
                Some(Ok(true)) => (),
                Some(Ok(false)) => repository.blockers.push(
                    "The selected bare repository's origin does not match the saved origin."
                        .into(),
                ),
                _ => repository.blockers.push(
                    "The selected bare repository's origin could not be verified against the saved origin."
                        .into(),
                ),
            }
            check_cancel(cancel).map_err(|_| CANCELED.to_owned())?;
            let records = git.backup_registrations(bare, &repository.saved_path, cancel)?;
            Ok((git, bare, records))
        })();
        check_cancel(cancel)?;
        if let Err(reason) = &inspection {
            repository.blockers.push(reason.clone());
        }
        let first_member = self.members.len();
        let mut connectivity = BTreeMap::new();
        for (workspace_id, workspace) in &registry.workspaces {
            check_cancel(cancel)?;
            let Some(member) = workspace.members.get(repository_id) else {
                if matches!(self.scope, BackupScope::Registry)
                    && let Ok((_, bare, records)) = &inspection
                    && let Some(blocker) = omitted_membership(
                        workspace_id,
                        workspace,
                        repository_id,
                        bare,
                        records.iter().map(|record| record.path.as_path()),
                        cancel,
                    )?
                {
                    repository.blockers.push(blocker);
                }
                continue;
            };
            let mut evidence = MemberEvidence {
                workspace_id: workspace_id.clone(),
                workspace_path: workspace.folder.clone(),
                repository_id: repository_id.to_owned(),
                path: workspace.folder.join(repository_id),
                expected_branch: member.branch.clone(),
                expected_head: None,
                observed_branch: None,
                observed_head: None,
                registrations: Vec::new(),
                blockers: Vec::new(),
            };
            match &inspection {
                Ok((git, bare, records)) => {
                    let inspected =
                        inspect_member_objects(git, bare, &mut evidence, &mut connectivity, cancel)
                            .and_then(|()| {
                                inspect_member(
                                    git,
                                    bare,
                                    &repository.saved_path,
                                    workspace,
                                    records,
                                    &mut evidence,
                                    cancel,
                                )
                            });
                    if let Err(reason) = inspected {
                        evidence.blockers.push(reason);
                    }
                }
                Err(reason) => evidence.blockers.push(reason.clone()),
            }
            self.members.push(evidence);
        }
        let registry_restore = matches!(self.scope, BackupScope::Registry);
        if let Ok((_, bare, records)) = &inspection
            && (registry_restore || !storage::paths_equal(&bare.path, &repository.saved_path))
        {
            let members = &self.members[first_member..];
            for record in records {
                check_cancel(cancel)?;
                if !members.iter().any(|member| {
                    member.blockers.is_empty()
                        && Git::same_advisory_path(&record.path, &member.path).unwrap_or(false)
                }) {
                    let message = if registry_restore {
                        format!(
                            "The Git registration at {} has no saved workspace membership that could be verified in this backup. Review the registration before restoring the registry.",
                            record.path.display()
                        )
                    } else {
                        format!(
                            "The worktree registration at {} could depend on the selected bare repository. Review this registration separately before moving the repository.",
                            record.path.display()
                        )
                    };
                    repository.blockers.push(message);
                }
            }
        }
        check_cancel(cancel)?;
        if bare.is_some_and(|directory| !directory_still_matches(directory)) {
            repository
                .blockers
                .push("The selected bare repository changed during review. Check it again.".into());
        }
        self.repositories.push(repository);
        check_cancel(cancel)
    }

    fn check_pending(&mut self, data: &Path) {
        if check_pending_operations(data).is_err() {
            self.blockers.push("Review pending operations together with the active registry before restoring a backup. Keep the saved journal records for that review.".into());
        }
    }

    fn has_blockers(&self) -> bool {
        !self.blockers.is_empty()
            || self
                .repositories
                .iter()
                .any(|repo| !repo.blockers.is_empty())
            || self
                .members
                .iter()
                .any(|member| !member.blockers.is_empty())
    }

    fn finish_folder_review(
        &mut self,
        store: &WorkspaceStore,
        directory: &OpenDirectory,
        saved_storage: Option<&OpenDirectory>,
        revision: &[u8],
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        if !directory_still_matches(directory)
            || saved_storage.is_some_and(|root| !directory_still_matches(root))
            || Registry::read_with_revision(store.data_dir())?.1 != revision
        {
            return Err(stale());
        }
        self.check_pending(store.data_dir());
        if self.identity_match != Some(true) {
            self.blockers.push("The selected folder has no verified match to the saved directory identity. Keep it separate for a reviewed backup restore.".into());
        }
        let already_saved = storage::paths_equal(&self.saved_path, &self.observed_path);
        if !already_saved {
            self.check_vacant_destination(directory.identity.volume, saved_storage);
            if saved_storage.is_some_and(|root| !directory_still_matches(root)) {
                return Err(stale());
            }
        }
        if !self.has_blockers() {
            if already_saved {
                self.guidance.push("The original folder is already at the saved path. Refresh workspace status to check it again.".into());
            } else {
                self.guidance.push(
                    "Pause other Git tools, recheck this backup and the saved destination, and confirm that Bearforge has no pending operations. Stop if the evidence changed or the destination is occupied.".into(),
                );
                self.guidance.push(format!(
                    "Close Bearforge and other tools using the folder, return the verified original to the vacant saved path {}, then reopen Bearforge and check status.",
                    self.saved_path.display()
                ));
            }
        } else {
            self.guidance.push("Preserve the selected folder and existing checkouts while reviewing the reported blockers. Prefer a verified backup with surviving history before considering a new clone.".into());
        }
        check_cancel(cancel)
    }

    fn check_vacant_destination(
        &mut self,
        original_volume: u64,
        saved_storage: Option<&OpenDirectory>,
    ) {
        let Some((parent, name)) = self.saved_path.parent().zip(self.saved_path.file_name()) else {
            self.blockers
                .push("The saved destination path is unusable.".into());
            return;
        };
        let opened;
        let parent = if let Some(verified) = saved_storage {
            verified
        } else if let Ok(directory) = storage::open_directory(parent) {
            opened = directory;
            &opened
        } else {
            self.blockers.push("Verify the saved destination's parent as a local directory before moving the original folder.".into());
            return;
        };
        if parent.identity.volume != original_volume {
            self.blockers.push("The saved destination is on a different volume. Resolve the volume change before moving the original folder.".into());
            return;
        }
        let destination = parent.path.join(name);
        if !storage::paths_equal(&destination, &self.saved_path)
            || overlaps(&destination, &self.observed_path)
        {
            self.blockers.push("The selected folder and saved destination require separate path verification before a restore.".into());
            return;
        }
        #[cfg(unix)]
        let occupied = {
            use rustix::fs::{AtFlags, statat};

            statat(parent.handle(), name, AtFlags::SYMLINK_NOFOLLOW)
                .map(|_| ())
                .map_err(io::Error::from)
        };
        #[cfg(windows)]
        let occupied = fs::symlink_metadata(&destination).map(|_| ());
        if !parent.is_current() {
            self.blockers.push(
                "The saved destination's parent changed during inspection. Recheck the backup."
                    .into(),
            );
            return;
        }
        match occupied {
            Ok(()) => self.blockers.push(format!(
                "The saved path {} is occupied. Preserve the existing entry.",
                self.saved_path.display()
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(_) => self
                .blockers
                .push("Could not confirm that the saved destination is vacant.".into()),
        }
    }
}

fn omitted_membership<'a>(
    workspace_id: &str,
    workspace: &WorkspaceRecord,
    repository_id: &str,
    bare: &OpenDirectory,
    paths: impl Iterator<Item = &'a Path>,
    cancel: &AtomicBool,
) -> Result<Option<String>, WorkspaceError> {
    let checkout = workspace.folder.join(repository_id);
    let message = || {
        format!(
            "The backup may have a missing workspace membership for {repository_id} in workspace {workspace_id}. Check the Git registration at {} before restoring the registry.",
            checkout.display()
        )
    };
    let mut registered = false;
    for path in paths {
        check_cancel(cancel)?;
        if Git::same_advisory_path(path, &checkout).unwrap_or(false) {
            return Ok(Some(message()));
        }
        registered = true;
    }
    if !registered {
        return Ok(None);
    }
    // Check the known checkout's pointer for a folder spelling alias without
    // opening the path supplied by an unclaimed registration.
    let linked_bare = verified_workspace(workspace)
        .ok()
        .and_then(|workspace| workspace.open_child(OsStr::new(repository_id)).ok())
        .and_then(|checkout| Git::worktree_bare_hint(&checkout).ok().flatten());
    check_cancel(cancel)?;
    Ok(linked_bare
        .is_some_and(|linked| Git::same_advisory_path(&linked, &bare.path).unwrap_or(false))
        .then(message))
}

fn inspect_member_objects(
    git: &Git,
    bare: &OpenDirectory,
    evidence: &mut MemberEvidence,
    connectivity: &mut BTreeMap<String, Result<(), String>>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    evidence.expected_head =
        git.recovery_local_branch_tip(&bare.path, &evidence.expected_branch, cancel)?;
    if let Some(head) = &evidence.expected_head {
        let result = connectivity
            .entry(head.clone())
            .or_insert_with(|| git.verify_backup_reachable_objects(bare, head, cancel));
        if let Err(reason) = result {
            evidence.blockers.push(reason.clone());
        }
    } else {
        evidence.blockers.push(
            "The selected bare repository has no verified commit for the saved branch.".into(),
        );
    }
    Ok(())
}

fn inspect_member(
    git: &Git,
    bare: &OpenDirectory,
    saved_bare: &Path,
    workspace: &WorkspaceRecord,
    records: &[RecoveryRegistration],
    evidence: &mut MemberEvidence,
    cancel: &AtomicBool,
) -> Result<(), String> {
    for record in records {
        check_cancel(cancel).map_err(|_| CANCELED)?;
        if Git::same_advisory_path(&record.path, &evidence.path)?
            || record.branch.as_ref() == Some(&evidence.expected_branch)
        {
            evidence.registrations.push(record.clone());
        }
    }
    check_cancel(cancel).map_err(|_| CANCELED)?;
    let matches: Vec<_> = evidence
        .registrations
        .iter()
        .filter(|record| Git::same_advisory_path(&record.path, &evidence.path).unwrap_or(false))
        .collect();
    let [registered] = matches.as_slice() else {
        return Err("A single registration could not be verified at the saved checkout path. Preserve the existing checkout and review its Git metadata separately.".into());
    };
    if registered.locked {
        evidence
            .blockers
            .push("The saved checkout registration is locked and requires separate review.".into());
    }
    if evidence
        .registrations
        .iter()
        .filter(|record| record.branch.as_ref() == Some(&evidence.expected_branch))
        .count()
        > 1
    {
        evidence
            .blockers
            .push("More than one registration claims the saved branch.".into());
    }
    let workspace = verified_workspace(workspace)?;
    let checkout = workspace
        .open_child(OsStr::new(&evidence.repository_id))
        .map_err(|_| "The saved checkout could not be verified.")?;
    let observed_branch = git.verified_backup_branch(&checkout, bare, saved_bare, cancel)?;
    evidence.observed_branch.clone_from(&observed_branch);
    if observed_branch == registered.branch {
        evidence.observed_head.clone_from(&registered.head);
    }
    if observed_branch.as_ref() != Some(&evidence.expected_branch)
        || observed_branch != registered.branch
        || evidence.expected_head != registered.head
    {
        evidence.blockers.push("The checkout branch or commit differs from the saved branch in the candidate. Keep the existing checkout for separate review.".into());
    }
    if !directory_still_matches(&workspace) {
        return Err("The saved workspace changed during review. Check the backup again.".into());
    }
    Ok(())
}

fn check_folder_claims(
    data: &Path,
    registry: &Registry,
    candidate: &OpenDirectory,
    review: &mut RecoveryBackupReview,
    cancel: &AtomicBool,
) -> Result<(), WorkspaceError> {
    check_cancel(cancel)?;
    let data = physical_location(data).map_err(folder_error)?;
    if overlaps(&data, &candidate.path) {
        review
            .blockers
            .push("The selected folder overlaps Bearforge's application storage.".into());
    }
    for workspace in registry.workspaces.values() {
        check_cancel(cancel)?;
        let overlap = |folder: &Path, identity: &DirectoryIdentity| {
            *identity == candidate.identity || overlaps(folder, &candidate.path)
        };
        if overlap(&workspace.folder, &workspace.identity)
            || storage::open_directory(&workspace.folder)
                .is_ok_and(|observed| overlap(&observed.path, &observed.identity))
        {
            review.blockers.push(format!(
                "The selected folder overlaps the workspace at {}.",
                workspace.folder.display()
            ));
        }
    }
    check_cancel(cancel)
}

fn verified_workspace(workspace: &WorkspaceRecord) -> Result<OpenDirectory, String> {
    storage::open_directory(&workspace.folder)
        .ok()
        .filter(|directory| {
            directory.identity == workspace.identity
                && storage::paths_equal(&directory.path, &workspace.folder)
        })
        .ok_or_else(|| "The saved workspace identity could not be verified.".into())
}

fn directory_still_matches(directory: &OpenDirectory) -> bool {
    storage::open_directory(&directory.path).is_ok_and(|current| {
        current.identity == directory.identity
            && storage::paths_equal(&current.path, &directory.path)
    })
}

fn open_candidate(path: &Path) -> Result<OpenDirectory, WorkspaceError> {
    storage::open_directory(path).map_err(folder_error)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancel.load(Ordering::Acquire) {
        return Err(WorkspaceError::new("backup_review_canceled", CANCELED));
    }
    Ok(())
}

fn stale() -> WorkspaceError {
    WorkspaceError::new(
        "backup_review_stale",
        "The selected backup or saved state changed. Review the current backup again.",
    )
}

fn unavailable(message: &str) -> WorkspaceError {
    WorkspaceError::new("backup_review_unavailable", message)
}

fn folder_error(error: io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "backup_review_unavailable",
        format!("Could not verify the selected folder ({error})."),
    )
}
