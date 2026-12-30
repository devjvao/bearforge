//! Explicitly release one missing checkout. Preserve the whole registration
//! outside Git's worktrees namespace. No checkout files are moved or removed.
use super::*;
use crate::{
    git::MissingRegistration,
    operation_file::BoundPending,
    recovery_operation::{RecoveryOperation, RecoveryOperationKind, fingerprint, pending_ids},
    state::{storage_error, valid_uuid},
};
use serde::Deserialize;
use uuid::Uuid;

const RETAINED: &str = ".bearforge-released";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutReleaseReview {
    pub workspace_id: String,
    pub repository_id: String,
    pub saved_path: PathBuf,
    pub retained_path: PathBuf,
    pub bare_path: PathBuf,
    pub expected_branch: String,
    pub expected_head: String,
    pub residual_files: bool,
    #[serde(skip)]
    record: Record,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    id: String,
    data: DirectoryIdentity,
    workspace_id: String,
    workspace: DirectoryIdentity,
    folder: PathBuf,
    repository_id: String,
    bare: DirectoryIdentity,
    branch: String,
    head: String,
    residual: Option<DirectoryIdentity>,
    registration: MissingRegistration,
    before: String,
    after: String,
}

struct Locations {
    workspace: OpenDirectory,
    bare: OpenDirectory,
    worktrees: OpenDirectory,
    _storage: OpenDirectory,
}

impl WorkspaceStore {
    pub fn review_checkout_release(
        &self,
        workspace_id: &str,
        repository_id: &str,
        cancel: &AtomicBool,
    ) -> Result<CheckoutReleaseReview, WorkspaceError> {
        self.inspect_release(
            workspace_id,
            repository_id,
            Uuid::new_v4().to_string(),
            cancel,
        )
    }

    fn inspect_release(
        &self,
        workspace_id: &str,
        repository_id: &str,
        id: String,
        cancel: &AtomicBool,
    ) -> Result<CheckoutReleaseReview, WorkspaceError> {
        let review =
            self.review_checkout_recovery_cancellable(workspace_id, repository_id, cancel)?;
        let s = review.summary;
        if !s.can_review_release {
            return Err(git_error(
                "Only a missing or unlinked checkout with one matching, unlocked registration can be released. Restore a moved checkout at its saved path instead.",
            ));
        }
        let head = s.expected_head.ok_or_else(stale_review)?;
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        let (mut registry, revision) = Registry::read_with_revision_open(&data)?;
        if data.identity != review.snapshot.data || revision != review.snapshot.revision {
            return Err(stale_review());
        }
        let workspace = storage::open_directory(&s.workspace_path).map_err(storage_error)?;
        let bare = storage::open_directory(&s.bare_path).map_err(storage_error)?;
        if workspace.identity != review.snapshot.workspace || bare.identity != review.snapshot.bare
        {
            return Err(stale_review());
        }
        let residual = missing_link(&workspace, repository_id)?;
        let git = find_git()?;
        verify_origin(&git, &registry, &bare, repository_id, cancel)?;
        let registration = git_probe(
            git.missing_registration(
                &bare,
                &workspace,
                repository_id,
                &s.expected_branch,
                &head,
                cancel,
            ),
            cancel,
        )?;
        let retained_path = bare.path.join(RETAINED).join(&id);
        if let Some(dir) = optional_child(&bare, RETAINED)?
            && dir.has_entry(id.as_ref()).map_err(storage_error)?
        {
            return Err(stale_review());
        }
        git_probe(Git::preflight_recovery_flush(&workspace, &bare), cancel)?;
        registry
            .workspaces
            .get_mut(workspace_id)
            .and_then(|w| w.members.remove(repository_id))
            .ok_or_else(stale_review)?;
        let record = Record {
            version: 1,
            id,
            data: data.identity.clone(),
            workspace_id: workspace_id.to_owned(),
            folder: s.workspace_path,
            workspace: workspace.identity,
            repository_id: repository_id.to_owned(),
            bare: bare.identity,
            branch: s.expected_branch.clone(),
            head: head.clone(),
            residual,
            registration,
            before: fingerprint(&revision),
            after: fingerprint(&registry.encoded()?),
        };
        if Registry::read_revision_open(&data)? != revision {
            return Err(stale_review());
        }
        check_cancel(cancel)?;
        Ok(CheckoutReleaseReview {
            workspace_id: s.workspace_id,
            repository_id: s.repository_id,
            saved_path: s.saved_path,
            retained_path,
            bare_path: s.bare_path,
            expected_branch: s.expected_branch,
            expected_head: head,
            residual_files: record.residual.is_some(),
            record,
        })
    }

    pub fn confirm_checkout_release(
        &self,
        review: CheckoutReleaseReview,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        let _lock = Registry::lock_open(&data)?;
        progress("Rechecking checkout registration, index and private history");
        let record = review.record;
        let current = self.inspect_release(
            &record.workspace_id,
            &record.repository_id,
            record.id.clone(),
            cancel,
        )?;
        if record != current.record || data.identity != record.data {
            return Err(stale_review());
        }
        check_pending_operations(&data.path)?;
        check_cancel(cancel)?;
        let pending = BoundPending::create(&data)?;
        pending.save(&filename(&record.id), &record, true)?;
        record.apply(&pending, cancel, progress)
    }

    pub fn resume_checkout_release(
        &self,
        id: &str,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        if !valid_uuid(id) {
            return Err(stale_review());
        }
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        let _lock = Registry::lock_open(&data)?;
        let pending = BoundPending::open(&data)?;
        pending.sync_for_replay(&filename(id))?;
        Record::read(&pending, id)?.apply(&pending, cancel, progress)
    }

    pub fn list_checkout_releases(&self) -> Result<Vec<RecoveryOperation>, WorkspaceError> {
        let kind = RecoveryOperationKind::Release;
        let ids = pending_ids(self.data_dir(), kind)?;
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        let pending = BoundPending::open(&data)?;
        Ok(ids.into_iter().map(|id| {
            let mut op = RecoveryOperation { id, kind, can_resume: false, workspace_id: None,
                repository_id: None, destination: None, detail: String::new() };
            match Record::read(&pending, &op.id) {
                Ok(record) => {
                    op.can_resume = true;
                    op.workspace_id = Some(record.workspace_id);
                    op.destination = Some(record.folder.join(&record.repository_id));
                    op.repository_id = Some(record.repository_id);
                    op.detail = "Resume to verify the retained Git registration and finish releasing this workspace member.".into();
                }
                Err(e) => op.detail = e.to_string(),
            }
            op
        }).collect())
    }
}

impl Record {
    fn read(pending: &BoundPending<'_>, id: &str) -> Result<Self, WorkspaceError> {
        let record: Self = pending.read_record(&filename(id))?;
        if record.version != 1
            || record.id != id
            || !valid_uuid(id)
            || record.data != pending.data().identity
            || !valid_repository_id(&record.repository_id)
            || !record.folder.is_absolute()
            || record.workspace_id.is_empty()
            || !matches!(record.head.len(), 40 | 64)
            || !record.head.bytes().all(|b| b.is_ascii_hexdigit())
            || record.before == record.after
            || Path::new(&record.registration.admin_name).file_name()
                != Some(OsStr::new(&record.registration.admin_name))
        {
            return Err(stale_review());
        }
        Ok(record)
    }

    fn locations(&self, registry: &Registry) -> Result<Locations, WorkspaceError> {
        let saved = registry
            .workspaces
            .get(&self.workspace_id)
            .ok_or_else(stale_review)?;
        if saved.identity != self.workspace
            || saved.folder != self.folder
            || registry.repository_identity(&self.repository_id) != Some(&self.bare)
        {
            return Err(stale_review());
        }
        let workspace = storage::open_directory(&saved.folder).map_err(storage_error)?;
        let storage = registry
            .bare_storage
            .as_ref()
            .ok_or_else(stale_review)?
            .open()?;
        let bare = observe_repository(registry, &storage, &self.repository_id)
            .map_err(|e| git_error(e.message))?;
        let worktrees = bare
            .open_child(OsStr::new("worktrees"))
            .map_err(storage_error)?;
        if workspace.identity != self.workspace
            || bare.identity != self.bare
            || worktrees.identity != self.registration.worktrees
        {
            return Err(stale_review());
        }
        Ok(Locations {
            workspace,
            bare,
            worktrees,
            _storage: storage,
        })
    }

    fn verify(
        &self,
        pending: &BoundPending<'_>,
        revision: &str,
        locations: &Locations,
    ) -> Result<(), WorkspaceError> {
        if !pending.has_exact_checkpoint(&filename(&self.id))?
            || fingerprint(&Registry::read_revision_open(pending.data())?) != revision
        {
            return Err(stale_review());
        }
        for dir in [
            &locations.workspace,
            &locations.bare,
            &locations.worktrees,
            &locations._storage,
        ] {
            dir.verify_location().map_err(storage_error)?;
        }
        if missing_link(&locations.workspace, &self.repository_id)? != self.residual {
            return Err(stale_review());
        }
        Ok(())
    }

    fn apply(
        &self,
        pending: &BoundPending<'_>,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        let result = self.apply_and_verify(pending, cancel, progress);
        if result.is_err()
            && check_cancel(cancel).is_ok()
            && self.unstarted(pending).unwrap_or(false)
        {
            // A restored checkout or a new lock can invalidate review after
            // journaling. Retire only a proven zero-effect checkpoint.
            pending.remove(&filename(&self.id))?;
        }
        result
    }

    fn unstarted(&self, pending: &BoundPending<'_>) -> Result<bool, WorkspaceError> {
        let (registry, revision) = Registry::read_with_revision_open(pending.data())?;
        if fingerprint(&revision) != self.before {
            return Ok(false);
        }
        let locations = self.locations(&registry)?;
        if let Some(dir) = optional_child(&locations.bare, RETAINED)?
            && dir.has_entry(self.id.as_ref()).map_err(storage_error)?
        {
            return Ok(false);
        }
        let original = locations
            .worktrees
            .open_child(self.registration.admin_name.as_ref())
            .map_err(storage_error)?;
        original.verify_location().map_err(storage_error)?;
        Ok(original.identity == self.registration.admin
            && fingerprint(&Registry::read_revision_open(pending.data())?) == self.before
            && pending.has_exact_checkpoint(&filename(&self.id))?)
    }

    fn apply_and_verify(
        &self,
        pending: &BoundPending<'_>,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        let (mut registry, revision) = Registry::read_with_revision_open(pending.data())?;
        let revision = fingerprint(&revision);
        let before = revision == self.before;
        if !before && revision != self.after {
            return Err(stale_review());
        }
        let locations = self.locations(&registry)?;
        let workspace = registry
            .workspaces
            .get_mut(&self.workspace_id)
            .ok_or_else(stale_review)?;
        let member = workspace.members.remove(&self.repository_id);
        if member.as_ref().map(|m| &m.branch) != before.then_some(&self.branch)
            || fingerprint(&registry.encoded()?) != self.after
        {
            return Err(stale_review());
        }
        let git = find_git()?;
        let bare = &locations.bare;
        let worktrees = &locations.worktrees;
        let admin = &self.registration.admin_name;
        self.verify(pending, &revision, &locations)?;
        let existing = optional_child(bare, RETAINED)?;
        let retained = existing
            .as_ref()
            .map(|dir| optional_child(dir, &self.id))
            .transpose()?
            .flatten();
        let archive = if let Some(retained) = retained {
            if retained.identity != self.registration.admin {
                return Err(stale_review());
            }
            existing.ok_or_else(stale_review)?
        } else {
            if !before {
                return Err(stale_review());
            }
            progress("Retaining the private Git registration");
            let current = git_probe(
                git.missing_registration(
                    bare,
                    &locations.workspace,
                    &self.repository_id,
                    &self.branch,
                    &self.head,
                    cancel,
                ),
                cancel,
            )?;
            if current != self.registration {
                return Err(stale_review());
            }
            verify_origin(&git, &registry, bare, &self.repository_id, cancel)?;
            self.verify(pending, &revision, &locations)?;
            check_cancel(cancel)?;
            let archive = bare
                .ensure_child(OsStr::new(RETAINED))
                .map_err(storage_error)?;
            sync(bare)?;
            self.verify(pending, &revision, &locations)?;
            check_cancel(cancel)?;
            storage::publication::retain_child(
                worktrees,
                admin.as_ref(),
                &self.registration.admin,
                &archive,
                self.id.as_ref(),
            )
            .map_err(storage_error)?;
            archive
        };
        sync(&archive)?;
        sync(worktrees)?;
        let verify_retained = || {
            archive.verify_location().map_err(storage_error)?;
            if worktrees.has_entry(admin.as_ref()).map_err(storage_error)?
                || archive
                    .open_child(self.id.as_ref())
                    .map_err(storage_error)?
                    .identity
                    != self.registration.admin
            {
                return Err(stale_review());
            }
            Ok(())
        };
        let verify_git = || {
            verify_origin(&git, &registry, bare, &self.repository_id, cancel)?;
            git_probe(
                git.verify_released_registration(
                    bare,
                    &locations.workspace,
                    &self.repository_id,
                    &self.branch,
                    &self.head,
                    cancel,
                ),
                cancel,
            )
        };
        if before {
            progress("Saving workspace membership");
            check_cancel(cancel)?;
            registry.publish_open_rechecked(pending.data(), verify_retained, || {
                verify_git()?;
                self.verify(pending, &self.before, &locations)?;
                verify_retained()?;
                check_cancel(cancel)
            })?;
        }
        progress("Verifying checkout release");
        check_cancel(cancel)?;
        verify_git()?;
        self.verify(pending, &self.after, &locations)?;
        verify_retained()?;
        check_cancel(cancel)?;
        pending.remove(&filename(&self.id))
    }
}

fn verify_origin(
    git: &Git,
    registry: &Registry,
    bare: &OpenDirectory,
    repository: &str,
    cancel: &AtomicBool,
) -> Result<(), WorkspaceError> {
    let origin = registry
        .repository_origin(repository)
        .ok_or_else(stale_review)?;
    if !git_probe(git.managed_origin_matches_at(bare, origin, cancel), cancel)? {
        return Err(git_error(
            "The repository origin changed. Restore the saved origin before releasing the checkout.",
        ));
    }
    Ok(())
}

fn optional_child(
    parent: &OpenDirectory,
    name: &str,
) -> Result<Option<OpenDirectory>, WorkspaceError> {
    let result = parent.open_child(name.as_ref());
    parent.verify_location().map_err(storage_error)?;
    match result {
        Ok(child) => Ok(Some(child)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(storage_error(e)),
    }
}

fn missing_link(
    workspace: &OpenDirectory,
    repository: &str,
) -> Result<Option<DirectoryIdentity>, WorkspaceError> {
    let Some(dir) = optional_child(workspace, repository)? else {
        return Ok(None);
    };
    if dir.has_entry(OsStr::new(".git")).map_err(storage_error)? {
        return Err(stale_review());
    }
    dir.verify_location().map_err(storage_error)?;
    Ok(Some(dir.identity))
}

fn filename(id: &str) -> String {
    format!("release-{id}.json")
}

fn find_git() -> Result<Git, WorkspaceError> {
    Git::find().ok_or_else(|| git_error("Git is unavailable."))
}

fn sync(directory: &OpenDirectory) -> Result<(), WorkspaceError> {
    directory.verify_location().map_err(storage_error)?;
    #[cfg(windows)]
    directory
        .open_flush_handle()
        .and_then(|f| f.sync_all())
        .map_err(storage_error)?;
    #[cfg(unix)]
    directory.sync_entries().map_err(storage_error)?;
    Ok(())
}
