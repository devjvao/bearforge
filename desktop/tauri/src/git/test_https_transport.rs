use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    process::Command,
};

thread_local! {
    static FIXTURE_CA: RefCell<Option<(String, PathBuf)>> = const { RefCell::new(None) };
}

pub(crate) fn with_fixture(url: &str, ca: &Path, run: impl FnOnce()) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FIXTURE_CA.take();
        }
    }
    assert!(FIXTURE_CA.replace(Some((url.into(), ca.into()))).is_none());
    let _reset = Reset;
    run();
}

pub(super) fn trust_fixture(command: &mut Command, url: &str) {
    FIXTURE_CA.with_borrow(|fixture| {
        if let Some((exact, ca)) = fixture
            && exact == url
        {
            command.env("GIT_SSL_CAINFO", ca).args([
                "-c",
                "http.schannelUseSSLCAInfo=true",
                "-c",
                "http.proxy=",
            ]);
        }
    });
}
