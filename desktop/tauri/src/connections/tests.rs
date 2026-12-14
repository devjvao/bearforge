use super::*;
use http::{Response, Transport};
use std::sync::Mutex;
use url::Url;
#[cfg(windows)]
mod private_worktree;
mod reassignment;

struct Fixture {
    seen: Mutex<Vec<String>>,
    responses: Mutex<std::collections::VecDeque<(Vec<u8>, Option<String>)>>,
}
impl Fixture {
    fn new(bodies: &[(&str, Option<&str>)]) -> Self {
        Self {
            seen: Mutex::default(),
            responses: Mutex::new(
                bodies
                    .iter()
                    .map(|(b, l)| (b.as_bytes().to_vec(), l.map(str::to_owned)))
                    .collect(),
            ),
        }
    }
}
impl Transport for Fixture {
    fn get(
        &self,
        u: &Url,
        _: &GitCredential,
        _: http::RequestPurpose,
    ) -> Result<Response, http::RequestError> {
        self.seen.lock().unwrap().push(u.to_string());
        let (body, link) = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        Ok(Response {
            body,
            link,
            account_headers: Vec::new(),
        })
    }
}
fn input(provider: Provider, installation: &str) -> NewConnection {
    NewConnection {
        name: "Test connection".into(),
        provider,
        installation: installation.into(),
        workspace: String::new(),
        username: String::new(),
        token: "fixture-native-credential".into(),
    }
}
fn github() -> Connection {
    Connection {
        id: Uuid::new_v4().to_string(),
        name: "Test".into(),
        provider: Provider::Github,
        installation: "https://forge.example/enterprise".into(),
        username: String::new(),
        workspace: String::new(),
        account: "fixture".into(),
        git_repositories: vec![],
    }
}
#[test]
fn scoped_endpoints_and_denied_repository_paths() {
    let c = github();
    let io = Fixture::new(&[(r#"{"id":12,"login":"alice"}"#, None)]);
    assert_eq!(
        http::verify_identity(&c, "fake", &io).unwrap().account,
        "alice"
    );
    assert_eq!(
        *io.seen.lock().unwrap(),
        ["https://forge.example/enterprise/api/v3/user"]
    );
    for url in [
        "https://forge.example/org/r",
        "https://forge.example:8999/enterprise/org/r",
        "https://forge.example/enterprise/org/r?x",
        "https://forge.example/enterprise/%2e/org/r",
        "https://forge.example/enterprise/../org/r",
        "https://user@forge.example/enterprise/org/r",
        "https://elsewhere/enterprise/org/r",
    ] {
        assert!(c.repository(url).is_err(), "{url}")
    }
    assert_eq!(
        c.repository("https://forge.example/enterprise/org/r.git")
            .unwrap(),
        ("org".into(), "r".into())
    );
}
#[test]
fn failed_verification_has_no_local_effect() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(tmp.path());
    assert!(store.list().unwrap().is_empty());
    let io = Fixture::new(&[("{}", None)]);
    assert!(
        store
            .save_with_storage(input(Provider::Github, ""), &io, None)
            .is_err()
    );
    assert_eq!(io.seen.lock().unwrap().len(), 1);
    assert!(!store.dir.exists());
}

#[test]
fn unsupported_credential_storage_refuses_save_before_provider_or_registry_access() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(tmp.path());
    let io = Fixture::new(&[("{}", None)]);
    let limitation = "Native credential storage is unavailable.";
    let result = store.save_with_storage(input(Provider::Github, ""), &io, Some(limitation));
    assert!(io.seen.lock().unwrap().is_empty(), "contacted the provider");
    assert!(
        !store.dir.exists(),
        "created connection or cleanup metadata"
    );
    assert_eq!(result.err().as_deref(), Some(limitation));
}

#[cfg(not(windows))]
#[test]
fn direct_save_reports_unavailable_native_credential_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(tmp.path());
    let limitation = ConnectionStore::credential_storage_limitation().unwrap();
    assert!(limitation.contains("Windows Credential Manager"));
    let result = store.save(input(Provider::Github, "https://forge.invalid"));
    assert_eq!(result.err().as_deref(), Some(limitation));
    assert!(!store.dir.exists());
}

#[cfg(windows)]
struct TestCredential(String);

#[cfg(windows)]
impl Drop for TestCredential {
    fn drop(&mut self) {
        let _ = secret::delete(&self.0);
    }
}

#[cfg(windows)]
#[test]
fn disposable_native_credential_roundtrip_and_scope_binding() {
    assert!(ConnectionStore::credential_storage_limitation().is_none());
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(tmp.path());
    let io = Fixture::new(&[(r#"{"id":12,"login":"fixture"}"#, None)]);
    let c = store.save_with(input(Provider::Github, ""), &io).unwrap();
    let _cleanup = TestCredential(c.id.clone());
    let data = std::fs::read_to_string(store.dir.join("connections.json")).unwrap();
    assert!(!data.contains("fixture-native-credential"));
    let exact = "https://github.com/team/repo.git";
    assert!(store.binding_for(&c.id, exact).is_err());
    store.authorize_git_with(&c.id, exact, |_| Ok(())).unwrap();
    let bind = store.binding_for(&c.id, exact).unwrap();
    assert!(
        store
            .git_credentials(&bind, exact)
            .unwrap()
            .authorization()
            .starts_with("Basic ")
    );
    assert!(
        store
            .git_credentials(&bind, "https://github.com/team/other.git")
            .is_err()
    );
    store.revoke_git(&c.id, exact).unwrap();
    store.authorize_git_with(&c.id, exact, |_| Ok(())).unwrap();
    assert!(store.git_credentials(&bind, exact).is_err());
    let mut altered = c.clone();
    altered.installation = "https://elsewhere.example".into();
    assert!(ConnectionStore::credential(&altered).is_err());
    // An interrupted publication can leave an unreferenced native secret with a
    // cleanup marker. A later mutation must clean only that credential.
    let orphan = Uuid::new_v4().to_string();
    let _orphan_cleanup = TestCredential(orphan.clone());
    let (lock, mut db) = store.lock().unwrap();
    db.cleanup.insert(orphan.clone());
    store.publish(&db).unwrap();
    secret::write(&orphan, b"disposable-orphan").unwrap();
    db.cleanup.insert(c.id.clone());
    assert!(store.publish(&db).is_err());
    drop(lock);
    store.revoke_git(&c.id, exact).unwrap();
    assert!(secret::read(&orphan).is_err());
    assert!(ConnectionStore::credential(&c).is_ok());
    store.remove(&c.id).unwrap();
    assert!(store.list().unwrap().is_empty());
    assert!(secret::read(&c.id).is_err());
}

mod provider_pages;

mod https;

#[cfg(windows)]
mod token_rotation;

#[cfg(windows)]
#[test]
fn github_verification_survives_login_rename_and_rejects_reassigned_login() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(tmp.path());
    let identity = |id: u64, login: &str| {
        Fixture::new(&[(
            &serde_json::json!({"id":id, "login":login}).to_string(),
            None,
        )])
    };
    let c = store
        .save_with(input(Provider::Github, ""), &identity(12, "before"))
        .unwrap();
    let _cleanup = TestCredential(c.id.clone());
    let url = "https://github.com/team/demo.git";
    store.authorize_git_with(&c.id, url, |_| Ok(())).unwrap();
    let binding = store.binding_for(&c.id, url).unwrap();

    let renamed = store.verify_with(&c.id, &identity(12, "after")).unwrap();
    assert_eq!(renamed.account, "after");
    let reopened = ConnectionStore::new(tmp.path());
    assert_eq!(reopened.get(&c.id).unwrap().account, "after");
    assert!(reopened.git_credentials(&binding, url).is_ok());
    assert!(reopened.verify_with(&c.id, &identity(19, "after")).is_err());
    assert_eq!(reopened.get(&c.id).unwrap().account, "after");
}

#[cfg(windows)]
#[test]
fn legacy_github_credential_pins_id_on_matching_login_before_accepting_renames() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(tmp.path());
    let old_login = || Fixture::new(&[(r#"{"id":12,"login":"Before"}"#, None)]);
    let renamed = || Fixture::new(&[(r#"{"id":12,"login":"After"}"#, None)]);
    let c = store
        .save_with(input(Provider::Github, ""), &old_login())
        .unwrap();
    let _cleanup = TestCredential(c.id.clone());
    // Emulate an existing v1 credential as written before stable-ID support.
    let bytes = secret::read(&c.id).unwrap();
    let mut legacy: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        legacy
            .as_object_mut()
            .unwrap()
            .remove("github_user_id")
            .is_some()
    );
    secret::write(&c.id, &serde_json::to_vec(&legacy).unwrap()).unwrap();

    assert!(
        store
            .verify_with(&c.id, &renamed())
            .unwrap_err()
            .contains("Reconnect")
    );
    assert_eq!(store.get(&c.id).unwrap().account, "Before");
    store.verify_with(&c.id, &old_login()).unwrap();
    let original_metadata = std::fs::read(store.dir.join("connections.json")).unwrap();
    assert_eq!(
        store.verify_with(&c.id, &renamed()).unwrap().account,
        "After"
    );
    // An older metadata snapshot remains usable with the upgraded native envelope.
    std::fs::write(store.dir.join("connections.json"), original_metadata).unwrap();
    let reopened = ConnectionStore::new(tmp.path());
    assert_eq!(
        reopened.verify_with(&c.id, &renamed()).unwrap().account,
        "After"
    );
    assert!(
        reopened
            .verify_with(
                &c.id,
                &Fixture::new(&[(r#"{"id":13,"login":"After"}"#, None)])
            )
            .is_err()
    );
}

#[cfg(windows)]
#[test]
fn import_authorization_retries_only_with_the_reviewed_revocation_generation() {
    use std::cell::Cell;
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(tmp.path());
    let http = Fixture::new(&[(r#"{"id":12,"login":"fixture"}"#, None)]);
    let connection = store.save_with(input(Provider::Github, ""), &http).unwrap();
    let _cleanup = TestCredential(connection.id.clone());
    let url = "https://github.com/team/api.git";
    let proposed = Uuid::new_v4().to_string();
    let verify_calls = Cell::new(0);
    let verify = |_: &Connection| {
        verify_calls.set(verify_calls.get() + 1);
        Ok(())
    };
    // Crash before grant publication: the same approved grant request is
    // probed again. Crash after publication: reuse the already verified grant.
    let approved = store
        .authorize_import_grant_with(&connection.id, url, &proposed, 0, verify)
        .unwrap();
    let restarted = ConnectionStore::new(tmp.path());
    assert_eq!(
        restarted
            .authorize_import_grant_with(&connection.id, url, &proposed, 0, verify)
            .unwrap(),
        approved
    );
    assert_eq!(verify_calls.get(), 1);
    restarted.revoke_git(&connection.id, url).unwrap();
    assert!(
        restarted
            .authorize_import_grant_with(&connection.id, url, &proposed, 0, verify)
            .is_err()
    );
    assert_eq!(
        verify_calls.get(),
        1,
        "revocation must be checked before using a credential"
    );
    assert!(restarted.binding_for(&connection.id, url).is_err());

    let unrelated = "https://github.com/team/web.git";
    let grant = Uuid::new_v4().to_string();
    assert!(
        restarted
            .authorize_import_grant_with(&connection.id, unrelated, &grant, 0, |_| {
                restarted.revoke_git(&connection.id, unrelated)?;
                Ok(())
            })
            .is_err(),
        "revocation during the Git probe must stop publication"
    );
    assert!(restarted.binding_for(&connection.id, unrelated).is_err());
    restarted.remove(&connection.id).unwrap();
}

#[cfg(windows)]
#[test]
fn concurrent_native_credential_changes_are_visible_to_their_callers() {
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let id = Uuid::new_v4().to_string();
                let _cleanup = TestCredential(id.clone());
                start.wait();
                for _ in 0..4 {
                    for bytes in [b"original".as_slice(), b"pinned"] {
                        secret::write(&id, bytes).unwrap();
                        assert_eq!(&**secret::read(&id).unwrap(), bytes);
                    }
                    secret::delete(&id).unwrap();
                    assert!(secret::read(&id).is_err());
                }
            });
        }
    });
}

#[test]
fn manual_authorization_cannot_restore_a_grant_revoked_during_its_probe() {
    let temp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(temp.path());
    let other = ConnectionStore::new(temp.path());
    let c = github();
    let id = c.id.clone();
    let url = "https://forge.example/enterprise/team/api.git";
    let (lock, mut db) = store.lock().unwrap();
    db.saved.insert(
        id.clone(),
        Saved {
            connection: c,
            grants: Default::default(),
            revocations: Default::default(),
        },
    );
    store.publish(&db).unwrap();
    drop(lock);

    let late = store.authorize_git_with(&id, url, |_| {
        other.authorize_git_with(&id, url, |_| Ok(()))?;
        other.revoke_git(&id, url)?;
        Ok(())
    });
    assert!(
        late.is_err(),
        "a later revocation must win over a slow probe"
    );
    assert!(store.binding_for(&id, url).is_err());
    store.authorize_git_with(&id, url, |_| Ok(())).unwrap();
    assert!(
        other.binding_for(&id, url).is_ok(),
        "a newly requested grant can be approved"
    );
}
