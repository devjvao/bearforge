use super::*;

#[test]
fn replacement_keeps_the_connection_and_live_grants_and_preserves_revocations() {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(directory.path());
    let installation = "https://forge.example/enterprise";
    let account = Fixture::new(&[(r#"{"id":12,"login":"original"}"#, None)]);
    let connection = store
        .save_with(input(Provider::Github, installation), &account)
        .unwrap();
    let _cleanup = TestCredential(connection.id.clone());
    let active = "https://forge.example/enterprise/team/private.git";
    let revoked = "https://forge.example/enterprise/team/former.git";
    for url in [active, revoked] {
        store
            .authorize_git_with(&connection.id, url, |_| Ok(()))
            .unwrap();
    }
    let binding = store.binding_for(&connection.id, active).unwrap();
    let retired = store.binding_for(&connection.id, revoked).unwrap();
    store.revoke_git(&connection.id, revoked).unwrap();
    let metadata = std::fs::read(store.dir.join("connections.json")).unwrap();
    let verified = Fixture::new(&[(r#"{"id":12,"login":"renamed"}"#, None)]);

    let after = store
        .replace_token_with(
            &connection.id,
            Zeroizing::new("rotated-credential".into()),
            &verified,
        )
        .unwrap();

    assert_eq!(after.id, connection.id);
    assert_eq!(after.git_repositories, [active]);
    assert_eq!(
        *verified.seen.lock().unwrap(),
        ["https://forge.example/enterprise/api/v3/user"]
    );
    let reopened = ConnectionStore::new(directory.path());
    assert_eq!(
        reopened.binding_for(&connection.id, active).unwrap(),
        binding
    );
    let credentials = reopened.git_credentials(&binding, active).unwrap();
    assert_eq!(
        credentials.authorization(),
        connection
            .git_credential("rotated-credential")
            .authorization()
    );
    assert!(reopened.git_credentials(&retired, revoked).is_err());
    assert_eq!(
        std::fs::read(store.dir.join("connections.json")).unwrap(),
        metadata
    );
}

#[test]
fn rejected_identity_and_failed_write_leave_the_previous_credential_usable() {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(directory.path());
    // Make a valid 2048-byte token exceed the Windows envelope size while the
    // original token and connection fit.
    let installation = format!(
        "https://forge.example/{}/{}/{}",
        "a".repeat(180),
        "b".repeat(180),
        "c".repeat(180)
    );
    let identity = || Fixture::new(&[(r#"{"id":12,"login":"original"}"#, None)]);
    let connection = store
        .save_with(input(Provider::Github, &installation), &identity())
        .unwrap();
    let _cleanup = TestCredential(connection.id.clone());
    let original = secret::read(&connection.id).unwrap();
    let imposter = Fixture::new(&[(r#"{"id":33,"login":"original"}"#, None)]);

    assert!(
        store
            .replace_token_with(
                &connection.id,
                Zeroizing::new("different-account".into()),
                &imposter
            )
            .unwrap_err()
            .contains("identity changed")
    );
    assert_eq!(*secret::read(&connection.id).unwrap(), *original);

    assert!(
        store
            .replace_token_with(
                &connection.id,
                Zeroizing::new("x".repeat(2048)),
                &identity()
            )
            .unwrap_err()
            .contains("size limit")
    );
    assert_eq!(*secret::read(&connection.id).unwrap(), *original);
    assert!(store.verify_with(&connection.id, &identity()).is_ok());
}

#[test]
fn a_private_remote_branch_can_be_checked_out_after_replacement() {
    super::private_worktree::after_account_change(|_, accounts, old, _| {
        let identity = Fixture::new(&[(r#"{"id":12,"login":"fixture"}"#, None)]);
        accounts
            .replace_token_with(
                &old.id,
                Zeroizing::new("fixture-private-active".into()),
                &identity,
            )
            .unwrap()
    });
}
