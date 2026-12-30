use super::*;
use crate::operation_file;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    version: u32,
    pub(super) id: String,
    pub(super) plan: Plan,
    pub(super) phase: Phase,
    #[serde(default)]
    pub(super) pointers_accepted: bool,
    #[serde(default)]
    pub(super) pointer_decision: Option<String>,
    #[serde(skip)]
    pub(super) checkout_released: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Phase {
    Planned,
    PreparingBranch,
    BranchReady,
    Reserved { reservation: Reservation },
    Attaching { identity: DirectoryIdentity },
    Verified { identity: DirectoryIdentity },
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reservation {
    name: String,
    identity: DirectoryIdentity,
}

impl Reservation {
    pub(crate) fn create(
        workspace: &Path,
        prefix: &str,
    ) -> Result<(tempfile::TempDir, Self), WorkspaceError> {
        let directory = Self::stage(workspace, prefix)?;
        let reservation = Self::capture(directory.path())?;
        Ok((directory, reservation))
    }

    pub(crate) fn create_persistent(workspace: &Path, name: &str) -> Result<Self, WorkspaceError> {
        let path = workspace.join(name);
        fs::create_dir(&path).map_err(io_error)?;
        // A crash here leaves the journal with the name but no identity.
        // Recovery never adopts or deletes that unverified directory.
        Self::capture(&path)
    }

    fn stage(workspace: &Path, prefix: &str) -> Result<tempfile::TempDir, WorkspaceError> {
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(workspace)
            .map_err(io_error)
    }

    fn capture(path: &Path) -> Result<Self, WorkspaceError> {
        let opened = storage::open_directory(path).map_err(io_error)?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| conflict("Invalid reservation name."))?
            .to_owned();
        Ok(Self {
            name,
            identity: opened.identity,
        })
    }

    pub(crate) fn has_prefix(&self, prefix: &str) -> bool {
        self.name
            .strip_prefix(prefix)
            .is_some_and(|tail| !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_alphanumeric()))
    }

    pub(crate) fn open_before_publication(
        &self,
        parent: &Path,
        destination: &Path,
    ) -> Result<OpenDirectory, WorkspaceError> {
        let stage = parent.join(&self.name);
        let path = if exists(&stage)? { &stage } else { destination };
        matching(path, &self.identity, "reserved checkout")
    }

    pub(crate) fn publish(
        &self,
        parent: &Path,
        dest: &Path,
    ) -> Result<OpenDirectory, WorkspaceError> {
        let stage = parent.join(&self.name);
        if exists(&stage)? {
            let opened = matching(&stage, &self.identity, "reserved checkout")?;
            if !is_empty(&opened.path)? {
                return Err(conflict(
                    "The reserved checkout directory has unexpected files.",
                ));
            }
            drop(opened);
            // Publish exclusively, including if another program created an empty
            // destination since review. A crash after this rename is recoverable
            // because the journal already knows the physical directory identity.
            storage::publication::publish(&stage, dest, &self.identity).map_err(io_error)?;
        }
        matching(dest, &self.identity, "reserved checkout")
    }
}

impl Record {
    pub(super) fn new(plan: Plan) -> Self {
        Self {
            version: 1,
            id: Uuid::new_v4().to_string(),
            plan,
            phase: Phase::Planned,
            pointers_accepted: false,
            pointer_decision: None,
            checkout_released: false,
        }
    }

    fn filename(&self) -> String {
        format!("add-{}.json", self.id)
    }

    pub(super) fn save(&self, pending: &BoundPending<'_>) -> Result<(), WorkspaceError> {
        pending.save(&self.filename(), self, false)
    }

    pub(super) fn save_initial(&self, pending: &BoundPending<'_>) -> Result<(), WorkspaceError> {
        pending.save(&self.filename(), self, true)
    }

    pub(super) fn advance(
        &mut self,
        pending: &BoundPending<'_>,
        phase: Phase,
    ) -> Result<(), WorkspaceError> {
        self.phase = phase;
        self.save(pending)
    }

    pub(super) fn reserve(
        &mut self,
        pending: &BoundPending<'_>,
        workspace: &Path,
    ) -> Result<(), WorkspaceError> {
        self.verify_checkpoint(pending)?;
        let (dir, reservation) =
            Reservation::create(workspace, &format!(".bearforge-add-{}-", self.id))?;
        operation_file::retain_for_checkpoint(dir, || {
            self.advance(pending, Phase::Reserved { reservation })
        })
    }

    fn validate(self, id: &str) -> Result<Self, WorkspaceError> {
        let record = self;
        let p = &record.plan;
        let s = &p.summary;
        let stage_ok = match &record.phase {
            Phase::Reserved { reservation } => {
                reservation.has_prefix(&format!(".bearforge-add-{id}-"))
            }
            _ => true,
        };
        let safe_absolute = |path: &Path| {
            path.is_absolute()
                && !path
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
        };
        if record.version != 1
            || record.id != id
            || !valid_uuid(id)
            || !stage_ok
            || (record.pointers_accepted || record.pointer_decision.is_some())
                && !matches!(&s.pointer_checkout, PointerCheckout::Pointers {count, paths, fingerprint}
                    if matches!(fingerprint.len(), 40 | 64) && fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
                    && !paths.is_empty() && paths.len() <= *count && paths.len() <= 10
                    && paths.iter().all(|path| !path.is_empty() && !path.chars().any(char::is_control)))
            || record
                .pointer_decision
                .as_ref()
                .is_some_and(|token| !valid_uuid(token) || record.pointers_accepted)
            || !valid_repository_id(&s.repository_id)
            || s.workspace_id.is_empty()
            || !safe_absolute(&p.storage.folder)
            || !safe_absolute(&s.workspace_folder)
            || !safe_absolute(&s.destination)
            || !storage::paths_equal(&s.destination, &s.workspace_folder.join(&s.repository_id))
            || crate::workspace::overlaps(&s.workspace_folder, &p.storage.folder)
            || !matches!(s.commit.len(), 40 | 64)
            || !s.commit.bytes().all(|b| b.is_ascii_hexdigit())
            || s.branch.is_empty()
            || s.branch.chars().any(char::is_control)
            || p.origin.is_empty()
            || p.tracking.as_ref().is_some_and(|t| {
                !t.valid()
                    || s.offline
                    || (s.branch_source == super::BranchSource::Origin
                        && t.previous != s.previous_commit)
            })
            || (s.previous_commit.is_some()
                && (s.branch_source != super::BranchSource::Origin || p.tracking.is_none()))
            || (s.offline && s.branch_source != super::BranchSource::Local)
            || p.grant.as_ref().is_some_and(|g| {
                s.branch_source != super::BranchSource::Origin
                    || !valid_uuid(&g.connection_id)
                    || !valid_uuid(&g.grant_id)
                    || !crate::git::RemoteUrl::parse(&p.origin).is_ok_and(|u| u.is_https())
            })
        {
            return Err(conflict(
                "The saved Add worktree record contains unsupported or invalid fields.",
            ));
        }
        Ok(record)
    }

    pub(super) fn for_resume(pending: &BoundPending<'_>, id: &str) -> Result<Self, WorkspaceError> {
        if !valid_uuid(id) {
            return Err(conflict("Unrecognized Add worktree identifier."));
        }
        let filename = format!("add-{id}.json");
        pending.sync_for_replay(&filename)?;
        let record: Self = pending.read_record(&filename)?;
        record.validate(id)
    }

    pub(super) fn is_pending(&self, pending: &BoundPending<'_>) -> Result<bool, WorkspaceError> {
        pending.has_exact_checkpoint(&self.filename())
    }

    pub(super) fn verify_checkpoint(
        &self,
        pending: &BoundPending<'_>,
    ) -> Result<(), WorkspaceError> {
        if !self.is_pending(pending)? {
            return Err(conflict("The Add worktree checkpoint is missing."));
        }
        Ok(())
    }

    pub(super) fn remove(&self, pending: &BoundPending<'_>) -> Result<(), WorkspaceError> {
        pending.remove(&self.filename())
    }

    pub(super) fn no_checkout(&self) -> bool {
        self.checkout_released
            || matches!(
                self.phase,
                Phase::Planned | Phase::PreparingBranch | Phase::BranchReady
            )
    }

    pub(super) fn registration(&self, registry: &Registry) -> Option<bool> {
        let plan = &self.plan;
        let summary = &plan.summary;
        let workspace = registry.workspaces.get(&summary.workspace_id)?;
        if workspace.identity != plan.workspace_identity
            || !storage::paths_equal(&workspace.folder, &summary.workspace_folder)
            || registry.bare_storage.as_ref() != Some(&plan.storage)
            || registry.repository_origin(&summary.repository_id) != Some(plan.origin.as_str())
        {
            return None;
        }
        Some(
            workspace
                .members
                .get(&summary.repository_id)
                .is_some_and(|member| member.branch == summary.branch),
        )
    }

    fn summary(&self, registry: Option<&Registry>) -> WorktreeAddOperation {
        let s = &self.plan.summary;
        let detail = if self.pointer_decision.is_some() {
            "Resume to review Git LFS pointer files before checkout."
        } else {
            match self.phase {
                Phase::Planned | Phase::PreparingBranch => "Resume to verify the reviewed branch.",
                Phase::BranchReady => "The branch is ready. Resume to create the linked worktree.",
                Phase::Reserved { .. } | Phase::Attaching { .. } => {
                    "Resume to verify the checkout and its Git registration."
                }
                Phase::Verified { .. } => {
                    "Checkout verified. Resume to finish registering the workspace member."
                }
            }
        };
        WorktreeAddOperation {
            id: self.id.clone(),
            repository_id: s.repository_id.clone(),
            workspace_id: s.workspace_id.clone(),
            branch: s.branch.clone(),
            destination: s.destination.clone(),
            detail: detail.to_owned(),
            can_resume: true,
            can_archive: true,
            registered: registry.and_then(|registry| self.registration(registry)),
        }
    }
}

pub(crate) fn archive_entries(
    pending: &BoundPending<'_>,
    filename: &str,
    id: &str,
    registry: &Registry,
) -> Result<Vec<crate::operation_archive::ArchiveEntry>, WorkspaceError> {
    let record = pending.read_record::<Record>(filename)?.validate(id)?;
    let registered = record.registration(registry).ok_or_else(stale)?;
    let s = record.plan.summary;
    let root = storage::open_directory(&s.workspace_folder).map_err(storage_error)?;
    if root.identity != record.plan.workspace_identity {
        return Err(stale());
    }
    let staging = match record.phase {
        Phase::Reserved { reservation } => Some(reservation.name),
        _ => None,
    };
    Ok(vec![crate::operation_archive::ArchiveEntry::observe(
        &root,
        s.repository_id,
        Some(s.branch),
        s.destination,
        staging,
        registered,
    )?])
}

pub(crate) fn pending_advisory_checkout(
    pending: &operation_file::BoundPending<'_>,
    name: &str,
    workspace_id: &str,
    root: &OpenDirectory,
) -> Result<Option<(PathBuf, DirectoryIdentity)>, WorkspaceError> {
    let Some(id) = name
        .strip_prefix("add-")
        .and_then(|name| name.strip_suffix(".json"))
        .filter(|id| valid_uuid(id))
    else {
        return Ok(None);
    };
    let record: Record = pending.read_record(name)?;
    let record = record.validate(id)?;
    let plan = record.plan;
    if plan.summary.workspace_id != workspace_id
        || plan.workspace_identity != root.identity
        || !storage::paths_equal(&plan.summary.workspace_folder, &root.path)
    {
        return Ok(None);
    }
    let identity = match record.phase {
        Phase::Reserved { reservation } => reservation.identity,
        Phase::Attaching { identity } | Phase::Verified { identity } => identity,
        _ => return Ok(None),
    };
    Ok(Some((plan.summary.destination, identity)))
}

pub(super) fn list(data: &Path) -> Result<Vec<WorktreeAddOperation>, WorkspaceError> {
    let data = match storage::open_directory(data) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_error(e)),
    };
    let Some(pending) = BoundPending::open_if_exists(&data)? else {
        return Ok(Vec::new());
    };
    let registry = Registry::read_with_revision_open(&data)
        .ok()
        .map(|(registry, _)| registry);
    let mut rows = Vec::new();
    for name in pending.entry_names()? {
        let name = name.map_err(io_error)?;
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name
            .strip_prefix("add-")
            .and_then(|suffix| suffix.strip_suffix(".json"))
            .filter(|id| valid_uuid(id))
        else {
            continue;
        };
        rows.push(
            match pending
                .read_record::<Record>(name)
                .and_then(|record| record.validate(id))
            {
                Ok(record) => record.summary(registry.as_ref()),
                Err(error) => WorktreeAddOperation {
                    id: id.to_owned(),
                    workspace_id: String::new(),
                    repository_id: String::new(),
                    branch: String::new(),
                    destination: PathBuf::new(),
                    detail: error.to_string(),
                    can_resume: false,
                    can_archive: false,
                    registered: None,
                },
            },
        );
    }
    pending.verify_location()?;
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_pending_new_local_branch_is_resumable_without_a_transport_grant() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().canonicalize().unwrap();
        let workspace = data.join("workspace");
        let id = Uuid::new_v4().to_string();
        let identity = json!({"volume": 1, "file": 2, "created": 3});
        let mut record = json!({
            "version": 1,
            "id": id,
            "phase": {"kind": "preparing_branch"},
            "plan": {
                "summary": {
                    "workspaceId": "example",
                    "repositoryId": "api",
                    "branch": "feature/local",
                    "branchSource": "newLocal",
                    "commit": "a".repeat(40),
                    "destination": workspace.join("api"),
                    "workspaceFolder": workspace
                },
                "storage": {"folder": data.join("bare"), "identity": identity},
                "workspace_identity": identity,
                "bare_identity": identity,
                "origin": "https://github.com/example/api.git"
            }
        });
        let filename = format!("add-{id}.json");
        operation_file::save(&data, &filename, &record, true).unwrap();
        let directory = storage::open_directory(&data).unwrap();
        assert!(Record::for_resume(&BoundPending::open(&directory).unwrap(), &id).is_ok());
        record["plan"]["grant"] = json!({
            "connectionId": Uuid::new_v4().to_string(),
            "grantId": Uuid::new_v4().to_string()
        });
        operation_file::save(&data, &filename, &record, false).unwrap();
        assert!(Record::for_resume(&BoundPending::open(&directory).unwrap(), &id).is_err());
    }
}
