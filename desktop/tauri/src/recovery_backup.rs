use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use serde::Serialize;

use crate::{
    WorkspaceError, WorkspaceStore,
    bare_storage::check_pending_operations,
    git::{Git, RecoveryRegistration},
    state::{Registry, WorkspaceRecord},
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace::{overlaps, physical_location},
};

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
        check_folder_claims(self.data_dir(), &registry, &directory, &mut review)?;
        for id in registry
            .repository_ids()
            .filter(|id| id.as_str() != repository_id)
        {
            let claimed_path = saved.folder.join(format!("{id}.git"));
            if overlaps(&claimed_path, &directory.path)
                || registry.repository_identity(id) == Some(&directory.identity)
            {
                review.blockers.push(format!(
                    "The selected folder overlaps the saved bare repository for {id}."
                ));
            }
        }
        if saved.observe().is_err() {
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
        );
        review.finish_folder_review(self, &directory, &revision)?;
        Ok(review)
    }

    pub fn review_storage_backup(
        &self,
        candidate: &Path,
    ) -> Result<RecoveryBackupReview, WorkspaceError> {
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
        check_folder_claims(self.data_dir(), &registry, &directory, &mut review)?;
        review.inspect_storage(&registry, Some(&directory));
        review.finish_folder_review(self, &directory, &revision)?;
        Ok(review)
    }

    pub fn review_registry_backup(
        &self,
        candidate: &Path,
    ) -> Result<RecoveryBackupReview, WorkspaceError> {
        let parent = candidate
            .parent()
            .ok_or_else(|| unavailable("Choose a registry backup file."))?;
        let filename = candidate
            .file_name()
            .ok_or_else(|| unavailable("Choose a registry backup file."))?;
        let parent = open_candidate(parent)?;
        let path = parent.path.join(filename);
        let (registry, revision) = Registry::read_recovery_backup(&path)?;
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
            check_folder_claims(&data, &registry, directory, &mut review)?;
        }
        review.inspect_storage(&registry, storage.as_ref());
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
            || Registry::read_recovery_backup(&path)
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
            review.guidance.push(format!(
                "Close Bearforge, preserve any existing registry under a separate name, then copy the reviewed backup to {}. Reopen Bearforge and check saved workspaces and storage.",
                review.saved_path.display()
            ));
        }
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
                ],
            )
        } else {
            (
                vec![
                    "Surviving commits, refs, reflogs, and worktree registration metadata present in the selected folder.",
                ],
                vec![
                    "History absent from the selected folder and uncommitted checkout files require a separate verified source.",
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

    fn inspect_storage(&mut self, registry: &Registry, selected: Option<&OpenDirectory>) {
        let git = Git::find();
        for id in registry.repository_ids() {
            let filename = format!("{id}.git");
            let observed_path = selected.map(|root| root.path.join(&filename)).or_else(|| {
                registry
                    .bare_storage
                    .as_ref()
                    .map(|saved| saved.folder.join(&filename))
            });
            let observed = observed_path.as_deref().unwrap_or_else(|| Path::new(""));
            let bare = selected.and_then(|_| storage::open_directory(observed).ok());
            self.inspect_repository(registry, observed, id, bare.as_ref(), git.as_ref());
        }
    }

    fn inspect_repository(
        &mut self,
        registry: &Registry,
        observed_path: &Path,
        repository_id: &str,
        bare: Option<&OpenDirectory>,
        git: Option<&Git>,
    ) {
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
        let cancel = AtomicBool::new(false);
        let inspection = (|| {
            let bare = bare.ok_or("The selected bare repository directory is unavailable.")?;
            let git = git.ok_or("Git is unavailable.")?;
            if !storage::paths_equal(&bare.path, observed_path) {
                return Err(
                    "The selected bare repository resolved to an unexpected path.".to_owned(),
                );
            }
            if !git.is_standalone_repository(&bare.path, true, &cancel)? {
                return Err("The selected directory could not be verified as a standalone bare Git repository.".into());
            }
            check_object_store(&bare.path)?;
            let records = git.recovery_registrations(&bare.path, &cancel)?;
            Ok((git, bare, records))
        })();
        if let Err(reason) = &inspection {
            repository.blockers.push(reason.clone());
        }
        for (workspace_id, workspace) in &registry.workspaces {
            let Some(member) = workspace.members.get(repository_id) else {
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
                    if let Err(reason) = inspect_member(
                        git,
                        bare,
                        &repository.saved_path,
                        workspace,
                        records,
                        &mut evidence,
                        &cancel,
                    ) {
                        evidence.blockers.push(reason);
                    }
                }
                Err(reason) => evidence.blockers.push(reason.clone()),
            }
            self.members.push(evidence);
        }
        if bare.is_some_and(|directory| !directory_still_matches(directory)) {
            repository
                .blockers
                .push("The selected bare repository changed during review. Check it again.".into());
        }
        self.repositories.push(repository);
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
        revision: &[u8],
    ) -> Result<(), WorkspaceError> {
        if !directory_still_matches(directory)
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
            self.check_vacant_destination(directory.identity.volume);
        }
        if !self.has_blockers() {
            if already_saved {
                self.guidance.push("The original folder is already at the saved path. Refresh workspace status to check it again.".into());
            } else {
                self.guidance.push(format!(
                    "Close Bearforge and other tools using the folder, return the verified original to the vacant saved path {}, then reopen Bearforge and check status.",
                    self.saved_path.display()
                ));
            }
        } else {
            self.guidance.push("Preserve the selected folder and existing checkouts while reviewing the reported blockers. Prefer a verified backup with surviving history before considering a new clone.".into());
        }
        Ok(())
    }

    fn check_vacant_destination(&mut self, original_volume: u64) {
        let Some((parent, name)) = self.saved_path.parent().zip(self.saved_path.file_name()) else {
            self.blockers
                .push("The saved destination path is unusable.".into());
            return;
        };
        let Ok(parent) = storage::open_directory(parent) else {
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
        match fs::symlink_metadata(&destination) {
            Ok(_) => self.blockers.push(format!(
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

fn check_object_store(bare: &Path) -> Result<(), String> {
    let info = bare.join("objects/info");
    match storage::check_directory_chain(&info) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("The selected Git object directory could not be verified.".into()),
    }
    for file in ["alternates", "http-alternates"] {
        match fs::symlink_metadata(info.join(file)) {
            Ok(_) => return Err("The selected repository references an alternate object store. Verify a self-contained backup before restoring it.".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err("The selected Git object directory could not be verified.".into()),
        }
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
    evidence.expected_head =
        git.recovery_local_branch_tip(&bare.path, &evidence.expected_branch, cancel)?;
    if evidence.expected_head.is_none() {
        evidence.blockers.push(
            "The selected bare repository has no verified commit for the saved branch.".into(),
        );
    }
    for record in records {
        if Git::same_advisory_path(&record.path, &evidence.path)?
            || record.branch.as_ref() == Some(&evidence.expected_branch)
        {
            evidence.registrations.push(record.clone());
        }
    }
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
    let observed_branch =
        git.verified_backup_branch(&evidence.path, &bare.path, saved_bare, cancel)?;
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
) -> Result<(), WorkspaceError> {
    let data = physical_location(data).map_err(folder_error)?;
    if overlaps(&data, &candidate.path) {
        review
            .blockers
            .push("The selected folder overlaps Bearforge's application storage.".into());
    }
    for workspace in registry.workspaces.values() {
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
    Ok(())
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
