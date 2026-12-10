use super::*;
use serde_json::json;

const URL: &str = "https://git.example/enterprise/org/api.git";
const FIRST: &str = "aaaa0000-0000-4000-8000-000000000001";
const SECOND: &str = "aaaa0000-0000-4000-8000-000000000002";
const OTHER: &str = "aaaa0000-0000-4000-8000-000000000003";

struct Fixture {
    _tmp: tempfile::TempDir,
    store: WorkspaceStore,
    bare: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let bare = root.join("bare");
        fs::create_dir(&bare).unwrap();
        let store = WorkspaceStore::new(root.join("state"));
        store
            .confirm_bare_storage(store.review_bare_storage(&bare).unwrap())
            .unwrap();
        Self {
            _tmp: tmp,
            store,
            bare,
        }
    }
    fn accounts(&self, ids: &[&str]) {
        let mut rows = serde_json::Map::new();
        for &id in ids {
            let (name, installation) = match id {
                FIRST => ("Work", "https://git.example/enterprise"),
                SECOND => ("Personal", "https://git.example/enterprise"),
                _ => ("Different context", "https://git.example/elsewhere"),
            };
            rows.insert(
                id.into(),
                json!({"connection":{"id":id,"name":name,"installation":installation,
                "provider":"github","username":"","workspace":"","account":"fixture"},"grants":{}}),
            );
        }
        let dir = self.store.data_dir().join("provider-connections");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("connections.json"),
            serde_json::to_vec(&json!({"version":1,"saved":rows,"cleanup":[]})).unwrap(),
        )
        .unwrap();
    }
    fn review(&self) -> CloneReview {
        self.store.review_remote_clone(URL, "api").unwrap()
    }
}

#[test]
fn hidden_repository_offers_only_scoped_accounts_with_no_clone_or_grant_effects() {
    let f = Fixture::new();
    let mut review = f.review();
    let stop = AtomicBool::new(false);
    for (saved, expected) in [
        (vec![OTHER], vec![]),
        (vec![FIRST, SECOND, OTHER], vec![SECOND, FIRST]),
    ] {
        f.accounts(&saved);
        let path = f
            .store
            .data_dir()
            .join("provider-connections/connections.json");
        let before = fs::read(&path).unwrap();
        let outcome = f
            .store
            .clone_https_with(&mut review, None, &stop, |_| {}, |_, _, _| Ok(false))
            .unwrap();
        let HttpsCloneOutcome::AccountRequired { accounts, .. } = outcome else {
            panic!("choose account")
        };
        assert_eq!(
            accounts.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            expected
        );
        assert!(fs::read_dir(&f.bare).unwrap().next().is_none());
        assert!(f.store.list_clone_operations().unwrap().is_empty());
        assert_eq!(fs::read(&path).unwrap(), before);
    }
}

#[test]
fn network_and_stale_destination_stop_before_credentials_or_git_effects() {
    let f = Fixture::new();
    let mut review = f.review();
    let path = f.store.data_dir().join("provider-connections");
    fs::write(&path, b"unavailable connection registry").unwrap();
    let stop = AtomicBool::new(false);
    let err = f
        .store
        .clone_https_with(
            &mut review,
            None,
            &stop,
            |_| {},
            |_, _, _| Err("TLS failed".into()),
        )
        .unwrap_err();
    assert!(err.to_string().contains("TLS failed"));
    fs::create_dir(f.bare.join("api.git")).unwrap();
    let err = f
        .store
        .clone_https_with(
            &mut review,
            None,
            &stop,
            |_| {},
            |_, _, _| panic!("stale review contacted the repository"),
        )
        .unwrap_err();
    assert!(err.to_string().contains("occupied"));
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[test]
fn public_path_starts_an_unbound_clone_even_with_an_unreadable_connection_registry() {
    let f = Fixture::new();
    let mut review = f.review();
    fs::write(
        f.store.data_dir().join("provider-connections"),
        b"must not be read",
    )
    .unwrap();
    let stop = AtomicBool::new(false);
    let err = f
        .store
        .clone_https_with(
            &mut review,
            None,
            &stop,
            |step| {
                if step == "Cloning into staging" {
                    stop.store(true, Ordering::Release)
                }
            },
            |_, _, _| Ok(true),
        )
        .unwrap_err();
    assert_eq!(err.code(), "clone_cancelled");
    let ops = f.store.list_clone_operations().unwrap();
    assert_eq!(ops.len(), 1);
    let record = Record::for_resume(f.store.data_dir(), &ops[0].id).unwrap();
    assert!(record.source.grant().is_none());
}

#[test]
fn stale_revocation_while_the_account_picker_is_open_requires_a_fresh_choice() {
    let f = Fixture::new();
    f.accounts(&[FIRST, SECOND]);
    let mut review = f.review();
    let stop = AtomicBool::new(false);
    assert!(matches!(
        f.store
            .clone_https_with(&mut review, None, &stop, |_| {}, |_, _, _| Ok(false))
            .unwrap(),
        HttpsCloneOutcome::AccountRequired { .. }
    ));
    let conns = crate::connections::ConnectionStore::new(f.store.data_dir());
    conns.revoke_git(FIRST, URL).unwrap();
    let err = f
        .store
        .clone_https_with(&mut review, Some(FIRST), &stop, |_| {}, |_, _, _| Ok(false))
        .unwrap_err();
    assert!(err.to_string().contains("changed"), "{err}");
    assert!(conns.binding_for(FIRST, URL).is_err());
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[test]
fn private_clone_binds_only_the_matching_account_and_records_it_for_resume() {
    let f = Fixture::new();
    f.accounts(&[FIRST, OTHER]);
    let mut review = f.review();
    let stop = AtomicBool::new(false);
    let mut attempts = Vec::new();
    let err = f
        .store
        .clone_https_with(
            &mut review,
            None,
            &stop,
            |step| {
                if step == "Cloning into staging" {
                    stop.store(true, Ordering::Release)
                }
            },
            |url, account, _| {
                assert_eq!(url, URL);
                attempts.push(account.map(|a| a.id.clone()));
                Ok(account.is_some())
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), "clone_cancelled", "{err}");
    assert_eq!(attempts, [None, Some(FIRST.into())]);
    let store = ConnectionStore::new(f.store.data_dir());
    let grant = store.binding_for(FIRST, URL).unwrap();
    let pending = f.store.list_clone_operations().unwrap();
    let record = Record::for_resume(f.store.data_dir(), &pending[0].id).unwrap();
    assert_eq!(record.source.grant(), Some(&grant));
}

#[test]
fn a_new_connection_can_finish_the_original_review_and_a_denied_read_creates_no_grant() {
    let f = Fixture::new();
    let mut review = f.review();
    let stop = AtomicBool::new(false);
    assert!(
        matches!(f.store.clone_https_with(&mut review,None,&stop,|_|{},|_,_,_|Ok(false)).unwrap(),
        HttpsCloneOutcome::AccountRequired{accounts,..} if accounts.is_empty())
    );
    f.accounts(&[FIRST]);
    let err = f
        .store
        .clone_https_with(&mut review, Some(FIRST), &stop, |_| {}, |_, _, _| Ok(false))
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("Check the repository URL and read access"),
        "{err}"
    );
    assert!(
        ConnectionStore::new(f.store.data_dir())
            .binding_for(FIRST, URL)
            .is_err()
    );
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[test]
fn revoking_during_authenticated_read_prevents_a_delayed_grant_and_clone() {
    let f = Fixture::new();
    f.accounts(&[FIRST]);
    let mut review = f.review();
    let stop = AtomicBool::new(false);
    let store = ConnectionStore::new(f.store.data_dir());
    let err = f
        .store
        .clone_https_with(
            &mut review,
            None,
            &stop,
            |_| {},
            |_, account, _| {
                if account.is_none() {
                    return Ok(false);
                }
                store.revoke_git(FIRST, URL).unwrap();
                Ok(true)
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("changed"), "{err}");
    assert!(store.binding_for(FIRST, URL).is_err());
    assert!(f.store.list_clone_operations().unwrap().is_empty());
    let again = f
        .store
        .clone_https_with(
            &mut review,
            None,
            &stop,
            |_| {},
            |_, account, _| {
                assert!(account.is_none(), "revoked grant was silently reauthorized");
                Ok(false)
            },
        )
        .unwrap();
    assert!(matches!(again,HttpsCloneOutcome::AccountRequired{accounts,..} if accounts.len()==1));
}

#[test]
fn cancellation_and_newly_occupied_destination_during_auth_keep_credentials_unbound() {
    for pause in [true, false] {
        let f = Fixture::new();
        f.accounts(&[FIRST]);
        let mut review = f.review();
        let stop = AtomicBool::new(false);
        let err = f
            .store
            .clone_https_with(
                &mut review,
                None,
                &stop,
                |_| {},
                |_, account, flag| {
                    if account.is_none() {
                        return Ok(false);
                    }
                    if pause {
                        flag.store(true, Ordering::Release)
                    } else {
                        fs::create_dir(f.bare.join("api.git")).unwrap()
                    }
                    Ok(true)
                },
            )
            .unwrap_err();
        assert!(
            if pause {
                err.code() == "clone_cancelled"
            } else {
                err.to_string().contains("occupied")
            },
            "{err}"
        );
        assert!(
            ConnectionStore::new(f.store.data_dir())
                .binding_for(FIRST, URL)
                .is_err()
        );
        assert!(f.store.list_clone_operations().unwrap().is_empty());
    }
}
