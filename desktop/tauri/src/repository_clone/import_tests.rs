use super::*;
use crate::connections::GitGrantBinding;
use crate::repository_clone::journal::Stage;
use serde_json::json;
use std::{path::PathBuf, process::Command};

struct Fixture {
    _temp: tempfile::TempDir,
    store: WorkspaceStore,
    bare: PathBuf,
    connection: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let bare = root.join("bare");
        fs::create_dir(&bare).unwrap();
        let store = WorkspaceStore::new(root.join("data"));
        store
            .confirm_bare_storage(store.review_bare_storage(&bare).unwrap())
            .unwrap();
        let fixture = Self {
            _temp: temp,
            store,
            bare,
            connection: Uuid::new_v4().to_string(),
        };
        fixture.set_grants(&[]);
        fixture
    }
    fn set_grants(&self, selected: &[&ImportRow]) {
        let grants: serde_json::Map<_, _> = selected
            .iter()
            .map(|r| {
                (
                    r.clone_url.clone(),
                    json!(r.grant.as_ref().unwrap().grant_id),
                )
            })
            .collect();
        let dir = self.store.data_dir().join("provider-connections");
        fs::create_dir_all(&dir).unwrap();
        let c = json!({"id":self.connection,"provider":"github","name":"Fixture","installation":"https://github.com",
            "username":"","workspace":"","account":"fixture","gitRepositories":[]});
        let db = json!({"version":1,"saved":{&self.connection:{"connection":c,"grants":grants}},"cleanup":[]});
        fs::write(
            dir.join("connections.json"),
            serde_json::to_vec(&db).unwrap(),
        )
        .unwrap();
    }
    fn row(&self, id: &str) -> ImportRow {
        ImportRow {
            id: id.into(),
            full_name: format!("fixture/{id}"),
            repository_id: id.into(),
            clone_url: format!("https://github.com/fixture/{id}.git"),
            destination: self.bare.join(format!("{id}.git")),
            reviewed_revocation: Some(0),
            grant: Some(GitGrantBinding {
                connection_id: self.connection.clone(),
                grant_id: Uuid::new_v4().to_string(),
            }),
        }
    }
    fn review(&self, rows: Vec<ImportRow>) -> ImportReview {
        let (registry, revision) = Registry::read_with_revision(self.store.data_dir()).unwrap();
        ImportReview {
            rows,
            revision,
            connection_id: self.connection.clone(),
            storage: registry.bare_storage.unwrap(),
        }
    }
    fn stage(&self, batch: &mut Batch, index: usize) {
        let row = &mut batch.rows[index];
        let s = &row.selection;
        let source = CloneSource::Remote {
            url: RemoteUrl::parse(&s.clone_url).unwrap(),
            grant: s.grant.clone(),
        };
        let mut child = Record::new(s.repository_id.clone(), source, batch.storage.clone());
        let name = format!(".bearforge-clone-{}-test", child.id);
        let path = self.bare.join(&name);
        fs::create_dir(&path).unwrap();
        init_bare(&path, &s.clone_url);
        child.phase = Phase::Ready {
            stage: Stage {
                name,
                identity: storage::open_directory(&path).unwrap().identity,
            },
        };
        row.child = Some(child);
    }
}

fn init_bare(path: &Path, origin: &str) {
    for args in [
        ["init", "--quiet", "--bare", "--template="].as_slice(),
        ["config", "remote.origin.url", origin].as_slice(),
    ] {
        assert!(
            Command::new("git")
                .current_dir(path)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
}

#[test]
fn missing_git_does_not_leave_a_pending_import() {
    const TEST: &str =
        "repository_clone::import::tests::missing_git_does_not_leave_a_pending_import";
    const DATA: &str = "BEARFORGE_TEST_MISSING_GIT_DATA";
    const ROW: &str = "BEARFORGE_TEST_MISSING_GIT_ROW";

    if let Some(data) = std::env::var_os(DATA) {
        let store = WorkspaceStore::new(PathBuf::from(data));
        let row: ImportRow = serde_json::from_str(&std::env::var(ROW).unwrap()).unwrap();
        let (registry, revision) = Registry::read_with_revision(store.data_dir()).unwrap();
        let review = ImportReview {
            connection_id: row.grant.as_ref().unwrap().connection_id.clone(),
            rows: vec![row],
            revision,
            storage: registry.bare_storage.unwrap(),
        };
        let error = store
            .confirm_import(review, &AtomicBool::new(false), |_| {
                panic!("started transfer without Git")
            })
            .err()
            .expect("import requires Git");
        assert_eq!(error.code(), "git_unavailable");
        assert!(store.list_import_operations().unwrap().is_empty());
        let message = error.to_string();
        assert!(message.contains("Install Git") && message.contains("PATH"));

        let workspace = store.data_dir().with_file_name("unrelated-workspace");
        fs::create_dir(&workspace).unwrap();
        let crate::FolderInspection::Empty(reviewed) = store.inspect_folder(&workspace).unwrap()
        else {
            panic!("expected an empty workspace folder");
        };
        store.create_workspace(reviewed).unwrap();
        return;
    }

    let f = Fixture::new();
    let mut row = f.row("first");
    row.repository_id = "renamed-first".into();
    row.destination = f.bare.join("renamed-first.git");
    f.set_grants(&[&row]);
    let empty_path = f.store.data_dir().with_file_name("empty-path");
    fs::create_dir(&empty_path).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST])
        .env("PATH", empty_path)
        .env(DATA, f.store.data_dir())
        .env(ROW, serde_json::to_string(&row).unwrap())
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert_eq!(f.store.list_workspaces().unwrap().len(), 1);

    // This process still has its normal PATH. Confirm a fresh review and pause
    // at the transfer so the fixture can supply its result without a provider.
    let pause = AtomicBool::new(false);
    let confirmed = f
        .store
        .confirm_import(f.review(vec![row.clone()]), &pause, |phase| {
            if phase.ends_with("Cloning into staging") {
                pause.store(true, Ordering::Release);
            }
        })
        .unwrap();
    assert!(pause.load(Ordering::Acquire));
    assert!(confirmed.can_resume && confirmed.rows[0].status == ImportStatus::Pending);

    let data = f.store.data_dir();
    let path =
        operation_file::only_pending(data, &format!("import-{}.json", confirmed.id)).unwrap();
    let mut batch = Batch::read(&path, &confirmed.id).unwrap();
    let record = batch.rows[0].child.as_mut().unwrap();
    let Phase::Cloning {
        stage,
        child_running: false,
    } = &record.phase
    else {
        panic!("expected a paused transfer in the new import");
    };
    init_bare(&f.bare.join(&stage.name), &row.clone_url);
    record.phase = Phase::Ready {
        stage: stage.clone(),
    };
    batch.save(data, false).unwrap();

    let result = f
        .store
        .resume_import(&confirmed.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(!result.can_resume && result.rows[0].status == ImportStatus::Completed);
    assert_eq!(f.store.list_repositories().unwrap()[0].id, "renamed-first");
    assert_eq!(
        Registry::read(data)
            .unwrap()
            .repository_origin("renamed-first"),
        Some(row.clone_url.as_str())
    );
    assert!(row.destination.is_dir());
    assert!(!f.bare.join("first.git").exists());
    assert!(f.store.list_import_operations().unwrap().is_empty());
}

#[test]
fn batch_reconciles_publication_offline_before_reporting_a_revoked_row() {
    let f = Fixture::new();
    let mut batch = Batch::new(&f.review(vec![f.row("first"), f.row("second")]));
    f.stage(&mut batch, 0);
    batch.save(f.store.data_dir(), true).unwrap();
    let paused = AtomicBool::new(false);
    let summary = f
        .store
        .resume_import(&batch.id, &paused, |phase| {
            if phase.ends_with("Finishing operation") {
                paused.store(true, Ordering::Release);
            }
        })
        .unwrap();
    assert!(summary.can_resume);
    assert_eq!(f.store.list_repositories().unwrap().len(), 1);
    assert!(f.store.list_clone_operations().unwrap().is_empty());
    assert!(
        f.store
            .review_remote_clone("https://github.com/fixture/third.git", "third")
            .is_err()
    );
    let marker = f.bare.join("first.git").join("recovery-sentinel");
    fs::write(&marker, b"retained").unwrap();
    let restarted = WorkspaceStore::new(f.store.data_dir().to_owned());
    let pending = f.store.data_dir().join("operations/pending");
    let foreign = pending.join("foreign.json");
    fs::write(&foreign, b"{}").unwrap();
    assert!(
        restarted
            .resume_import(&batch.id, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert_eq!(fs::read(&foreign).unwrap(), b"{}");
    fs::remove_file(&foreign).unwrap();

    let summary = restarted
        .resume_import(&batch.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(!summary.can_resume);
    assert!(summary.rows[0].status == ImportStatus::Completed);
    assert!(summary.rows[1].status == ImportStatus::Failed);
    assert!(!f.bare.join("second.git").exists());
    assert_eq!(fs::read(marker).unwrap(), b"retained");
    assert_eq!(restarted.list_repositories().unwrap().len(), 1);
    assert!(restarted.list_import_operations().unwrap().is_empty());
    let registry = Registry::read(restarted.data_dir()).unwrap();
    assert_eq!(
        registry.repository_connection_id("first"),
        Some(f.connection.as_str())
    );
}

#[test]
fn connected_clone_and_entire_import_refuse_a_replaced_grant_before_journaling() {
    let f = Fixture::new();
    let first = f.row("first");
    let original = f.row("second");
    f.set_grants(&[&first, &original]);
    let clone = f
        .store
        .review_connected_clone(&original.clone_url, "second", &f.connection)
        .unwrap();
    let replacement = f.row("second");
    let review = f.review(vec![first.clone(), original]);
    f.set_grants(&[&first, &replacement]);
    let stop = AtomicBool::new(false);
    assert!(
        f.store
            .confirm_clone(clone, &stop, |_| panic!("unexpected Git operation"))
            .is_err()
    );
    assert!(
        f.store
            .confirm_import(review, &stop, |_| panic!("unexpected Git operation"))
            .is_err()
    );
    assert!(!f.store.data_dir().join("operations").exists());
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
}

#[test]
fn interrupted_grant_setup_never_adopts_a_reissued_grant() {
    let f = Fixture::new();
    let grant = f.row("first");
    let mut selection = grant.clone();
    selection.grant = None;
    f.set_grants(&[&grant]);
    let mut batch = Batch::new(&f.review(vec![selection]));
    batch.rows[0].requested_grant = Some(Uuid::new_v4().to_string());
    batch.save(f.store.data_dir(), true).unwrap();
    let summary = f
        .store
        .resume_import(&batch.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(!summary.can_resume);
    assert!(summary.rows[0].status == ImportStatus::Failed);
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
    assert_eq!(
        ConnectionStore::new(f.store.data_dir())
            .binding_for(&f.connection, &grant.clone_url)
            .unwrap(),
        grant.grant.unwrap()
    );
}

#[test]
fn paused_empty_transfer_rechecks_revocation_after_git_rolled_back_its_stage() {
    let f = Fixture::new();
    let row = f.row("private");
    let source = CloneSource::Remote {
        url: RemoteUrl::parse(&row.clone_url).unwrap(),
        grant: row.grant.clone(),
    };
    let mut batch = Batch::new(&f.review(vec![row]));
    let mut child = Record::new("private".into(), source, batch.storage.clone());
    let name = format!(".bearforge-clone-{}-interrupted", child.id);
    let stage_path = f.bare.join(&name);
    fs::create_dir(&stage_path).unwrap();
    let stage = Stage {
        name,
        identity: storage::open_directory(&stage_path).unwrap().identity,
    };
    child.phase = Phase::Cloning {
        stage,
        child_running: false,
    };
    batch.rows[0].child = Some(child);
    batch.save(f.store.data_dir(), true).unwrap();

    let pause = AtomicBool::new(false);
    let paused = f
        .store
        .resume_import(&batch.id, &pause, |phase| {
            if phase.ends_with("Cloning into staging") {
                pause.store(true, Ordering::Release);
            }
        })
        .unwrap();
    assert!(paused.can_resume && paused.rows[0].status == ImportStatus::Pending);
    // An interrupted Git process is allowed to clean its empty destination.
    fs::remove_dir(stage_path).unwrap();
    let result = f
        .store
        .resume_import(&batch.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(result.rows[0].status == ImportStatus::Failed && !result.can_resume);
    assert!(result.rows[0].error.as_ref().unwrap().contains("authoriz"));
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
    assert!(f.store.list_import_operations().unwrap().is_empty());
}

#[test]
fn invalid_operation_ids_and_changed_nested_destinations_cannot_resume() {
    let f = Fixture::new();
    let mut batch = Batch::new(&f.review(vec![f.row("first")]));
    f.stage(&mut batch, 0);
    batch.rows[0].child.as_mut().unwrap().repository_id = "unrelated".into();
    batch.save(f.store.data_dir(), true).unwrap();
    for id in [
        "../outside",
        "not-an-id",
        &Uuid::new_v4().to_string(),
        &batch.id,
    ] {
        assert!(
            f.store
                .resume_import(id, &AtomicBool::new(false), |_| panic!(
                    "invalid import started"
                ))
                .is_err()
        );
    }
    assert!(!f.store.list_import_operations().unwrap()[0].can_resume);
    assert!(!f.bare.join("first.git").exists());
    assert!(!f.bare.join("unrelated.git").exists());
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 1);
}

#[test]
fn archive_blocked_import_keeps_the_completed_row_and_full_checkpoint() {
    let f = Fixture::new();
    let mut batch = Batch::new(&f.review(vec![f.row("first"), f.row("second")]));
    f.stage(&mut batch, 0);
    let data = f.store.data_dir();
    batch.save(data, true).unwrap();
    let paused = AtomicBool::new(false);
    f.store
        .resume_import(&batch.id, &paused, |phase| {
            if phase == "Importing second" {
                paused.store(true, Ordering::Release);
            }
        })
        .unwrap();
    let saved = f.bare.join("saved-first.git");
    fs::rename(f.bare.join("first.git"), &saved).unwrap();
    assert!(
        f.store
            .resume_import(&batch.id, &AtomicBool::new(false), |_| panic!("resumed"))
            .is_err()
    );
    let registry = fs::read(data.join("state.json")).unwrap();
    let pending = data.join("operations/pending").join(batch.filename());
    let bytes = fs::read(&pending).unwrap();
    let review = f
        .store
        .review_operation_archive(crate::ArchiveKind::Import, &batch.id)
        .unwrap();
    let summary = review.summary();
    assert_eq!(summary.entries.len(), 2);
    assert!(summary.entries[0].registered && !summary.entries[0].present);
    assert!(!summary.entries[1].registered);
    assert!(!summary.archive.exists());
    assert!(check_pending_operations(data).is_err());
    let archived = f.store.confirm_operation_archive(review).unwrap();
    assert_eq!(fs::read(archived).unwrap(), bytes);
    assert_eq!(registry, fs::read(data.join("state.json")).unwrap());
    assert!(saved.join("HEAD").exists());
    assert!(!f.bare.join("second.git").exists());
    assert!(f.store.list_import_operations().unwrap().is_empty());
    check_pending_operations(data).unwrap();
}

#[test]
fn completed_row_must_still_be_its_published_directory_on_restart() {
    let f = Fixture::new();
    let mut batch = Batch::new(&f.review(vec![f.row("first"), f.row("second")]));
    f.stage(&mut batch, 0);
    batch.save(f.store.data_dir(), true).unwrap();
    let paused = AtomicBool::new(false);
    let summary = f
        .store
        .resume_import(&batch.id, &paused, |phase| {
            if phase == "Importing second" {
                paused.store(true, Ordering::Release);
            }
        })
        .unwrap();
    assert!(summary.rows[0].status == ImportStatus::Completed);
    let first = f.bare.join("first.git");
    let saved = f.bare.join("saved-first.git");
    fs::rename(&first, &saved).unwrap();
    fs::create_dir(&first).unwrap();
    let stop = AtomicBool::new(false);
    assert!(
        f.store
            .resume_import(&batch.id, &stop, |_| panic!("another row started"))
            .is_err()
    );
    assert!(first.is_dir() && saved.is_dir() && !f.bare.join("second.git").exists());
    fs::remove_dir(&first).unwrap();
    fs::rename(saved, &first).unwrap();
    let resumed = f.store.resume_import(&batch.id, &stop, |_| {}).unwrap();
    assert!(resumed.rows[0].status == ImportStatus::Completed);
    assert!(resumed.rows[1].status == ImportStatus::Failed);
}

#[test]
fn prepublication_import_grant_is_retried_after_restart() {
    let f = Fixture::new();
    let mut selection = f.row("private");
    selection.grant = None;
    let mut batch = Batch::new(&f.review(vec![selection]));
    batch.rows[0].requested_grant = Some(Uuid::new_v4().to_string());
    batch.save(f.store.data_dir(), true).unwrap();
    let restarted = WorkspaceStore::new(f.store.data_dir().to_owned());
    let result = restarted
        .resume_import(&batch.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    // No test secret is installed. Reaching the credential lookup proves recovery
    // retried authorization without attempting a clone or granting unverified access.
    let error = result.rows[0].error.as_deref().unwrap();
    assert!(
        error.to_lowercase().contains("credential"),
        "expected re-verification, got {error}"
    );
    assert!(
        ConnectionStore::new(f.store.data_dir())
            .get(&f.connection)
            .unwrap()
            .git_repositories
            .is_empty()
    );
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
}

#[test]
fn revoking_uncheckpointed_publication_blocks_resumed_import_authorization() {
    let f = Fixture::new();
    let granted = f.row("private");
    let mut selection = granted.clone();
    selection.grant = None;
    let mut batch = Batch::new(&f.review(vec![selection]));
    batch.rows[0].requested_grant = Some(granted.grant.as_ref().unwrap().grant_id.clone());
    batch.save(f.store.data_dir(), true).unwrap();
    f.set_grants(&[&granted]);
    let store = ConnectionStore::new(f.store.data_dir());
    store.revoke_git(&f.connection, &granted.clone_url).unwrap();
    let restarted = WorkspaceStore::new(f.store.data_dir().to_owned());
    let result = restarted
        .resume_import(&batch.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    let error = result.rows[0].error.as_deref().unwrap();
    assert!(error.contains("grant changed"), "{error}");
    assert!(
        store
            .get(&f.connection)
            .unwrap()
            .git_repositories
            .is_empty()
    );
}

#[test]
fn legacy_grant_setup_without_revocation_history_requires_a_fresh_review() {
    let f = Fixture::new();
    let mut selection = f.row("legacy");
    selection.grant = None;
    selection.reviewed_revocation = None;
    let mut batch = Batch::new(&f.review(vec![selection]));
    batch.rows[0].requested_grant = Some(Uuid::new_v4().to_string());
    batch.save(f.store.data_dir(), true).unwrap();
    let result = f
        .store
        .resume_import(&batch.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(
        result.rows[0]
            .error
            .as_deref()
            .unwrap()
            .contains("Review this repository again")
    );
    assert!(!result.can_resume);
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
}

#[path = "../../tests/support/catalog.rs"]
mod catalog_capacity;

#[test]
fn catalog_capacity_refuses_an_entire_import_before_authorizing_the_first_row() {
    let f = Fixture::new();
    let first = f.row("first");
    let second = f.row("second");
    // A single connected record fits this budget; the reviewed pair does not.
    catalog_capacity::fill_catalog(f.store.data_dir(), 360);
    f.set_grants(&[&first, &second]);
    let review = f.review(vec![first, second]);
    let error = f
        .store
        .confirm_import(review, &AtomicBool::new(false), |_| {
            panic!("started transfer before capacity review")
        })
        .err()
        .unwrap();
    assert_eq!(error.code(), "registry_capacity");
    assert!(f.store.list_import_operations().unwrap().is_empty());
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
}

#[test]
fn catalog_capacity_retires_a_published_legacy_import_row_without_discarding_its_repository() {
    let f = Fixture::new();
    let mut batch = Batch::new(&f.review(vec![f.row("first"), f.row("second")]));
    f.stage(&mut batch, 0);
    let child = batch.rows[0].child.as_ref().unwrap();
    let Phase::Ready { stage } = &child.phase else {
        panic!()
    };
    let directory = child.destination();
    fs::rename(f.bare.join(&stage.name), &directory).unwrap();
    fs::write(directory.join("kept"), b"local data").unwrap();
    catalog_capacity::fill_catalog(f.store.data_dir(), 5);
    batch.save(f.store.data_dir(), true).unwrap();
    let result = f
        .store
        .resume_import(&batch.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(!result.can_resume);
    assert!(
        result
            .rows
            .iter()
            .all(|row| row.status == ImportStatus::Failed)
    );
    assert!(
        result.rows[0]
            .error
            .as_deref()
            .unwrap()
            .contains("first.git")
    );
    assert!(result.rows[1].error.as_deref().unwrap().contains("2 MiB"));
    assert_eq!(fs::read(directory.join("kept")).unwrap(), b"local data");
    assert!(f.store.list_import_operations().unwrap().is_empty());
    assert!(!f.bare.join("second.git").exists());
}
