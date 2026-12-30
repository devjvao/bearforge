use super::*;
use crate::{WorkspaceStore, state::Registry, storage};
use std::fs;

const URL: &str = "https://forge.example/enterprise/team/api.git";

#[cfg(windows)]
#[test]
fn reassigned_private_repository_can_fetch_and_attach_a_remote_only_branch() {
    super::private_worktree::after_account_change(|workspace, accounts, old, origin| {
        accounts.remove(&old.id).unwrap();
        let mut replacement = input(Provider::Github, &old.installation);
        replacement.token = "fixture-private-active".into();
        let new = accounts
            .save_with(
                replacement,
                &Fixture::new(&[(r#"{"id":42,"login":"replacement"}"#, None)]),
            )
            .unwrap();
        workspace
            .authorize_reassignment("api", &old.id, origin, &new.id)
            .unwrap();
        workspace
            .reassign_repository("api", &old.id, origin, &new.id)
            .unwrap();
        new
    });
}

struct Catalog {
    _tmp: tempfile::TempDir,
    store: WorkspaceStore,
    bare: std::path::PathBuf,
    accounts: ConnectionStore,
    old: Connection,
    new: Connection,
}

impl Catalog {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let data = root.join("data");
        let store = WorkspaceStore::new(data.clone());
        let storage = root.join("bare");
        fs::create_dir(&storage).unwrap();
        store
            .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
            .unwrap();
        let bare = storage.join("api.git");
        git(
            &storage,
            &["init", "-q", "--bare", "--template=", "api.git"],
        );
        git(&bare, &["remote", "add", "origin", URL]);
        let accounts = ConnectionStore::new(&data);
        let old = github();
        let mut new = github();
        new.name = "Replacement".into();
        let (lock, mut db) = accounts.lock().unwrap();
        db.saved.insert(
            new.id.clone(),
            Saved {
                connection: new.clone(),
                grants: BTreeMap::new(),
                revocations: BTreeMap::new(),
            },
        );
        accounts.publish(&db).unwrap();
        drop(lock);
        let mut catalog = Registry::read(&data).unwrap();
        catalog.register_repository(
            "api".into(),
            URL.into(),
            storage::open_directory(&bare).unwrap().identity,
            Some(old.id.clone()),
        );
        catalog.publish(&data, || Ok(())).unwrap();
        Self {
            _tmp: tmp,
            bare,
            store,
            accounts,
            old,
            new,
        }
    }
}

#[test]
fn catalog_identifies_the_connection_attached_to_a_managed_repository() {
    let f = Catalog::new();
    let rows = serde_json::to_value(f.store.list_repositories().unwrap()).unwrap();
    assert_eq!(rows[0]["connectionId"], f.old.id);
}

#[test]
fn reassignment_rechecks_existing_access_preserves_failures_and_requires_explicit_reauthorization()
{
    let f = Catalog::new();
    let request = || f.store.repository_reassignment_options("api").unwrap();
    assert_eq!(request().origin, URL);
    assert_eq!(request().previous_connection_id, f.old.id);
    assert_eq!(request().accounts.len(), 1);
    assert!(!request().accounts[0].authorized);
    let grant = || {
        f.accounts
            .authorize_git_with(&f.new.id, URL, |_| Ok(()))
            .unwrap()
    };
    grant();
    assert!(request().accounts[0].authorized);
    let catalog = f.store.data_dir().join("state.json");
    let grants = f.accounts.dir.join("connections.json");
    let before = fs::read(&catalog).unwrap();
    let before_grants = fs::read(&grants).unwrap();
    let error = f
        .store
        .reassign_repository_with("api", &f.old.id, URL, &f.new.id, |c, url| {
            assert_eq!(c.id, f.new.id);
            assert_eq!(url, URL);
            Err("Access denied".into())
        })
        .unwrap_err();
    assert!(error.contains("Access denied"));
    assert_eq!(fs::read(&catalog).unwrap(), before);
    assert_eq!(fs::read(&grants).unwrap(), before_grants);
    f.accounts.revoke_git(&f.new.id, URL).unwrap();
    let revocation = fs::read(&grants).unwrap();
    assert!(
        f.store
            .reassign_repository_with("api", &f.old.id, URL, &f.new.id, |_, _| panic!(
                "revoked grant used"
            ))
            .is_err()
    );
    assert_eq!(fs::read(&grants).unwrap(), revocation);
    assert_eq!(fs::read(&catalog).unwrap(), before);
    grant();
    for (old, url) in [
        (&f.old.id, "https://forge.example/enterprise/team/else.git"),
        (&f.new.id, URL),
    ] {
        assert!(
            f.store
                .reassign_repository_with("api", old, url, &f.new.id, |_, _| panic!(
                    "stale review contacted Git"
                ))
                .is_err()
        );
    }
    let binding = f.accounts.binding_for(&f.new.id, URL).unwrap();
    f.store
        .reassign_repository_with("api", &f.old.id, URL, &f.new.id, |_, _| Ok(()))
        .unwrap();
    let registry = Registry::read(f.store.data_dir()).unwrap();
    assert_eq!(registry.repository_origin("api"), Some(URL));
    assert_eq!(
        registry.repository_connection_id("api"),
        Some(f.new.id.as_str())
    );
    assert_eq!(f.accounts.binding_for(&f.new.id, URL).unwrap(), binding);
    assert!(f.store.repository_reassignment_options("api").is_err());
    assert!(
        f.store
            .reassign_repository_with("api", &f.new.id, URL, &f.new.id, |_, _| panic!(
                "a live association cannot be reassigned"
            ))
            .is_err()
    );
}

#[cfg(windows)]
#[test]
fn failed_catalog_publication_preserves_the_prior_association_and_grant() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Catalog::new();
    f.accounts
        .authorize_git_with(&f.new.id, URL, |_| Ok(()))
        .unwrap();
    let path = f.store.data_dir().join("state.json");
    let before = fs::read(&path).unwrap();
    let binding = f.accounts.binding_for(&f.new.id, URL).unwrap();
    let _deny_replacement = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    assert!(
        f.store
            .reassign_repository_with("api", &f.old.id, URL, &f.new.id, |_, _| Ok(()))
            .is_err()
    );
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(f.accounts.binding_for(&f.new.id, URL).unwrap(), binding);
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    use std::process::Command;
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(key);
        }
    }
    let output = cmd
        .arg("-C")
        .arg(dir)
        .args(args)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn cli_parity_reassignment_checks_the_actual_first_origin_before_access() {
    let f = Catalog::new();
    f.accounts
        .authorize_git_with(&f.new.id, URL, |_| Ok(()))
        .unwrap();
    let review = f.store.repository_reassignment_options("api").unwrap();
    let other = "https://forge.example/enterprise/team/other.git";
    git(&f.bare, &["remote", "set-url", "origin", other]);
    git(&f.bare, &["config", "--add", "remote.origin.url", URL]);
    assert_eq!(git(&f.bare, &["remote", "get-url", "origin"]), other);
    let mut checked = false;
    let result = f.store.reassign_repository_with(
        "api",
        &review.previous_connection_id,
        &review.origin,
        &f.new.id,
        |_, _| {
            checked = true;
            Ok(())
        },
    );
    let saved = Registry::read(f.store.data_dir()).unwrap();
    assert!(
        !checked && result.is_err(),
        "checked access={checked}, reassignment={result:?}"
    );
    assert_eq!(
        saved.repository_connection_id("api"),
        Some(f.old.id.as_str())
    );
    assert!(f.store.repository_reassignment_options("api").is_err());
}

#[test]
fn changed_origin_during_verification_stops_catalog_publication() {
    let f = Catalog::new();
    f.accounts
        .authorize_git_with(&f.new.id, URL, |_| Ok(()))
        .unwrap();
    let before = fs::read(f.store.data_dir().join("state.json")).unwrap();
    let result = f
        .store
        .reassign_repository_with("api", &f.old.id, URL, &f.new.id, |_, _| {
            git(
                &f.bare,
                &[
                    "remote",
                    "set-url",
                    "origin",
                    "https://forge.example/enterprise/team/other.git",
                ],
            );
            Ok(())
        });
    assert!(result.is_err());
    assert_eq!(
        fs::read(f.store.data_dir().join("state.json")).unwrap(),
        before
    );
}
