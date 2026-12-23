use std::sync::atomic::AtomicBool;
use zeroize::Zeroizing;

const UNAVAILABLE: &str = "Saved connections require Windows Credential Manager. This platform does not support saving connections.";

pub(super) fn storage_limitation() -> Option<&'static str> {
    (!cfg!(windows)).then_some(UNAVAILABLE)
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::{
        sync::atomic::Ordering,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_NOT_FOUND, GetLastError, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
            CredReadW, CredWriteW,
        },
        System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
    };

    // App instances in the same login session share the native credential vault.
    // Serialize individual WinCred calls across them, including cleanup and reads.
    const VAULT_WAIT_MS: u32 = 5000;
    const CANCEL_CHECK_MS: u32 = 50;
    const VAULT_BUSY: &str = "The desktop credential vault is busy. Try again.";
    struct VaultAccess(OwnedHandle);
    impl VaultAccess {
        fn acquire(wait_ms: u32) -> Result<Self, String> {
            Self::acquire_waiting(wait_ms, None)
        }

        fn acquire_waiting(wait_ms: u32, cancel: Option<&AtomicBool>) -> Result<Self, String> {
            let name = windows_sys::w!("Local\\BearforgeDesktop.ProviderCredentials.v1");
            let raw = unsafe { CreateMutexW(std::ptr::null(), 0, name) };
            if raw.is_null() {
                return Err("Could not open the desktop credential lock.".into());
            }
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            let start = Instant::now();
            let timeout = Duration::from_millis(u64::from(wait_ms));
            loop {
                if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return Err("Reading the saved credential was canceled.".into());
                }
                let wait = if cancel.is_some() {
                    timeout
                        .saturating_sub(start.elapsed())
                        .as_millis()
                        .min(u128::from(CANCEL_CHECK_MS)) as u32
                } else {
                    wait_ms
                };
                match unsafe { WaitForSingleObject(handle.as_raw_handle(), wait) } {
                    WAIT_OBJECT_0 | WAIT_ABANDONED => return Ok(Self(handle)),
                    WAIT_TIMEOUT if cancel.is_some() && start.elapsed() < timeout => continue,
                    WAIT_TIMEOUT => return Err(VAULT_BUSY.into()),
                    _ => {
                        return Err(
                            "Could not acquire the desktop credential lock. Try again.".into()
                        );
                    }
                }
            }
        }
    }
    impl Drop for VaultAccess {
        fn drop(&mut self) {
            unsafe { ReleaseMutex(self.0.as_raw_handle()) };
        }
    }

    fn key(id: &str) -> Result<Vec<u16>, String> {
        if uuid::Uuid::parse_str(id)
            .ok()
            .filter(|v| v.to_string() == id)
            .is_none()
        {
            return Err("Invalid credential identifier.".into());
        }
        Ok(format!("Bearforge Desktop/provider/{id}\0")
            .encode_utf16()
            .collect())
    }
    pub(crate) fn write(id: &str, data: &[u8]) -> Result<(), String> {
        if data.len() > 2560 {
            return Err("Credential exceeds Windows Credential Manager's size limit.".into());
        }
        let mut key = key(id)?;
        let _access = VaultAccess::acquire(VAULT_WAIT_MS)?;
        let rec = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: key.as_mut_ptr(),
            CredentialBlobSize: data.len() as u32,
            CredentialBlob: data.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // Windows copies the credential blob synchronously; all pointers live through this call.
        if unsafe { CredWriteW(&rec, 0) } == 0 {
            return Err("Windows Credential Manager could not save the connection.".into());
        }
        Ok(())
    }
    pub(crate) fn read_cancellable(
        id: &str,
        cancel: &AtomicBool,
    ) -> Result<Zeroizing<Vec<u8>>, String> {
        let key = key(id)?;
        let _access = VaultAccess::acquire_waiting(VAULT_WAIT_MS, Some(cancel))?;
        if cancel.load(Ordering::Acquire) {
            return Err("Reading the saved credential was canceled.".into());
        }
        let mut ptr = std::ptr::null_mut();
        if unsafe { CredReadW(key.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) } == 0 {
            return Err(
                "The saved credential is unavailable in Windows Credential Manager.".into(),
            );
        }
        // CredReadW's single allocation owns the blob until CredFree.
        unsafe {
            let r = &*ptr;
            let result = if r.CredentialBlob.is_null()
                || r.CredentialBlobSize == 0
                || r.CredentialBlobSize > 2560
            {
                Err("Invalid stored credential.".into())
            } else {
                Ok(Zeroizing::new(
                    std::slice::from_raw_parts(r.CredentialBlob, r.CredentialBlobSize as usize)
                        .to_vec(),
                ))
            };
            CredFree(ptr.cast());
            result
        }
    }
    pub(crate) fn delete(id: &str) -> Result<(), String> {
        let key = key(id)?;
        let _access = VaultAccess::acquire(VAULT_WAIT_MS)?;
        if unsafe { CredDeleteW(key.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0
            && unsafe { GetLastError() } != ERROR_NOT_FOUND
        {
            return Err("Windows Credential Manager could not remove the credential.".into());
        }
        Ok(())
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{env, process::Command};

        #[test]
        fn vault_access_cancels_while_another_thread_holds_the_lock() {
            let _locked = VaultAccess::acquire(VAULT_WAIT_MS).unwrap();
            let cancel = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let (started, waiting) = std::sync::mpsc::channel();
                let flag = &cancel;
                let reader = scope.spawn(move || {
                    started.send(()).unwrap();
                    VaultAccess::acquire_waiting(VAULT_WAIT_MS, Some(flag))
                        .err()
                        .expect("the second caller cannot acquire the lock")
                });
                waiting.recv().unwrap();
                std::thread::sleep(Duration::from_millis(CANCEL_CHECK_MS.into()));
                let start = Instant::now();
                cancel.store(true, Ordering::Release);
                assert!(reader.join().unwrap().contains("was canceled"));
                assert!(start.elapsed() < Duration::from_secs(2));
            });
        }

        #[test]
        fn credential_gate_is_shared_across_app_instances() {
            const MODE: &str = "BEARFORGE_TEST_CREDENTIAL_GATE_CHILD";
            if let Some(mode) = env::var_os(MODE) {
                if mode == "busy" {
                    assert_eq!(VaultAccess::acquire(25).err().as_deref(), Some(VAULT_BUSY));
                } else {
                    let _access = VaultAccess::acquire(VAULT_WAIT_MS).unwrap();
                }
                return;
            }
            let child = |mode| {
                let result = Command::new(env::current_exe().unwrap())
                    .args(["--exact", "connections::secret::native::tests::credential_gate_is_shared_across_app_instances"])
                    .env(MODE, mode)
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stdout)
                );
                assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
            };
            let access = VaultAccess::acquire(VAULT_WAIT_MS).unwrap();
            child("busy");
            drop(access);
            child("available");
        }
    }
}
#[cfg(not(windows))]
mod native {
    use super::*;
    pub(crate) fn write(_: &str, _: &[u8]) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
    pub(crate) fn read_cancellable(_: &str, _: &AtomicBool) -> Result<Zeroizing<Vec<u8>>, String> {
        Err(UNAVAILABLE.into())
    }
    pub(crate) fn delete(_: &str) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
}
pub(crate) use native::{delete, read_cancellable, write};

#[cfg(all(test, windows))]
pub(crate) fn read(id: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    read_cancellable(id, &AtomicBool::new(false))
}
