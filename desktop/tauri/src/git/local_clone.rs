use super::{Git, same_directory, strip_line_end};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

pub(super) const CLONE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

impl Git {
    pub(super) fn isolated_command(&self) -> Command {
        let mut command = self.command();
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        command
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", null)
            .args([
                "-c",
                "credential.helper=",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
            ]);
        command
    }

    pub(super) fn inspect_clone(&self, directory: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
        let mut command = self.isolated_command();
        command.arg("-C").arg(directory).args(args);
        Self::read_command(command, args[0])
    }

    pub(super) fn is_bare(&self, dir: &Path) -> Result<bool, String> {
        let bytes = self.inspect_clone(dir, &["rev-parse", "--is-bare-repository"])?;
        Ok(bytes.trim_ascii_end() == b"true")
    }

    pub(super) fn require_repo_root(&self, dir: &Path, bare: bool) -> Result<(), String> {
        let flag = if bare {
            "--absolute-git-dir"
        } else {
            "--show-toplevel"
        };
        let bytes = self.inspect_clone(dir, &["rev-parse", flag])?;
        check_reported_root(&bytes, dir)
    }

    pub(super) fn protected_directories(&self) -> Result<Vec<u8>, String> {
        let mut command = self.command();
        // Read this key alone, outside repository discovery. A local config or
        // inherited GIT_CONFIG_* override cannot establish repository trust.
        command
            .arg(if cfg!(windows) {
                "--git-dir=NUL"
            } else {
                "--git-dir=/dev/null"
            })
            .args([
                "config",
                "--show-scope",
                "--path",
                "--includes",
                "--null",
                "--get-all",
                "safe.directory",
            ]);
        let output = Self::read_command_output(command, "config")?;
        if output.status.success() || output.status.code() == Some(1) {
            Ok(output.stdout)
        } else {
            Err("Could not read the Git repository trust settings.".into())
        }
    }

    pub(crate) fn validate_clone_source(&self, dir: &Path) -> Result<PathBuf, String> {
        let entries = self.protected_directories()?;
        self.validate_clone_source_with_trust(dir, &entries)
    }

    fn validate_clone_source_with_trust(
        &self,
        dir: &Path,
        entries: &[u8],
    ) -> Result<PathBuf, String> {
        let git_dir = git_path(dir)?;
        let trusted = trusted_directory(entries, dir);
        let source = |args: &[&str]| {
            let mut command = self.isolated_command();
            if trusted {
                command.arg("-c").arg(format!("safe.directory={git_dir}"));
            }
            command.arg("-C").arg(dir).args(args).stderr(Stdio::piped());
            let output = Self::read_command_output(command, args[0])?;
            if !output.status.success() {
                let diagnostic = String::from_utf8_lossy(&output.stderr);
                return Err(
                    if diagnostic
                        .lines()
                        .any(|line| line.starts_with("fatal: detected dubious ownership"))
                    {
                        "Git declined this repository because its ownership is not trusted. Check its owner and your Git safe.directory settings.".to_owned()
                    } else if diagnostic
                        .lines()
                        .any(|line| line.starts_with("fatal: not a git repository (or any"))
                    {
                        "Choose the root folder of a local Git repository.".to_owned()
                    } else {
                        "Git could not inspect this repository. Check that its metadata or configuration is readable.".to_owned()
                    },
                );
            }
            Ok(output.stdout)
        };
        let bare = source(&["rev-parse", "--is-bare-repository"])?;
        let flag = if bare.trim_ascii_end() == b"true" {
            "--absolute-git-dir"
        } else {
            "--show-toplevel"
        };
        let root = source(&["rev-parse", flag])?;
        check_reported_root(&root, dir)?;
        let data = source(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let reported =
            std::str::from_utf8(&data).map_err(|_| "The Git metadata path is not valid UTF-8.")?;
        let common = Path::new(strip_line_end(reported));
        // Validate links and drive type before following a gitfile to its metadata.
        let common = crate::storage::open_directory(common).map_err(|error| {
            format!("Could not inspect the local Git metadata directory: {error}")
        })?;
        Ok(common.path)
    }

    pub(crate) fn clone_local_bare(
        &self,
        source: &Path,
        destination: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        if cancel.load(Ordering::Acquire) {
            return Err("Git operation canceled.".into());
        }
        let entries = self.protected_directories()?;
        let trust = self.upload_trust_file(source, &entries)?;
        let source = git_path(source)?;
        let destination = git_path(destination)?;
        let mut command = self.isolated_command();
        if let Some(file) = trust.as_ref() {
            // Local upload-pack clears command-line config when spawning. A
            // protected file containing only these source paths survives the hop.
            command.env("GIT_CONFIG_GLOBAL", file.as_os_str());
        }
        // The normal pack transport makes an independent object store even if the
        // source uses alternates. The explicit protocol allowlist excludes network.
        command
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args([
                "clone",
                "--bare",
                "--no-local",
                "--no-recurse-submodules",
                "--origin=origin",
                "--template=",
                "--",
                &source,
                &destination,
            ])
            .stdout(Stdio::null());
        run_clone(command, cancel, CLONE_TIMEOUT)
    }

    pub(super) fn upload_trust_file(
        &self,
        source: &Path,
        entries: &[u8],
    ) -> Result<Option<tempfile::TempPath>, String> {
        let trusted = self.trusted_upload_paths(source, entries)?;
        if trusted.is_empty() {
            return Ok(None);
        }
        let mut file = tempfile::NamedTempFile::new()
            .map_err(|_| "Could not create the local clone trust file.")?;
        for path in trusted {
            // git_path rejects control characters. Git config additionally
            // requires double quotes and backslashes to be escaped.
            let value = path.replace('\\', "\\\\").replace('"', "\\\"");
            writeln!(file, "[safe]\n\tdirectory = \"{value}\"")
                .map_err(|_| "Could not write the local clone trust file.")?;
        }
        file.flush()
            .map_err(|_| "Could not write the local clone trust file.")?;
        Ok(Some(file.into_temp_path()))
    }

    pub(super) fn trusted_upload_paths(
        &self,
        source: &Path,
        entries: &[u8],
    ) -> Result<Vec<String>, String> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let common = self.validate_clone_source_with_trust(source, entries)?;
        let exact = trusted_directory(entries, source);
        let mut trusted = Vec::new();
        if exact {
            trusted.push(git_path(source)?);
        }
        // A normal checkout's .git is part of the trusted physical tree. A
        // linked checkout's external common directory needs its own trust.
        let dot_git = source.join(".git");
        let in_tree = exact
            && crate::storage::open_directory(&dot_git)
                .is_ok_and(|metadata| crate::storage::paths_equal(&metadata.path, &common));
        if common != source && (in_tree || trusted_directory(entries, &common)) {
            trusted.push(git_path(&common)?);
        }
        // For a linked checkout, upload-pack checks the gitfile it follows.
        // Include it only when Git's protected settings also cover that path.
        if trusted_directory(entries, &dot_git)
            && std::fs::symlink_metadata(&dot_git)
                .is_ok_and(|metadata| crate::storage::require_regular_file(&metadata).is_ok())
        {
            trusted.push(git_path(&dot_git)?);
        }
        Ok(trusted)
    }

    pub(crate) fn verify_bare_clone(&self, bare: &Path, source: &Path) -> Result<(), String> {
        if !self.is_bare(bare)? {
            return Err("The staged repository is not a bare clone.".into());
        }
        self.require_repo_root(bare, true)?;
        let url = self.clone_origin(bare)?;
        let expected = git_path(source)?;
        if !crate::storage::paths_equal(Path::new(&url), Path::new(&expected)) {
            return Err("The clone origin does not match the reviewed repository.".into());
        }
        Ok(())
    }

    pub(super) fn clone_origin(&self, bare: &Path) -> Result<String, String> {
        let urls = self.inspect_clone(
            bare,
            &[
                "config",
                "--no-includes",
                "--local",
                "--null",
                "--get-all",
                "remote.origin.url",
            ],
        )?;
        urls.strip_suffix(&[0])
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|s| !s.contains('\0'))
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "The clone must have exactly one origin.".to_owned())
    }
}

fn check_reported_root(bytes: &[u8], dir: &Path) -> Result<(), String> {
    let reported =
        std::str::from_utf8(bytes).map_err(|_| "The Git repository path is not valid UTF-8.")?;
    if !same_directory(Path::new(strip_line_end(reported)), dir)? {
        return Err("Choose the root folder of a working tree or a bare Git repository.".into());
    }
    Ok(())
}

pub(super) fn trusted_directory(entries: &[u8], directory: &Path) -> bool {
    let Ok(path) = git_path(directory) else {
        return false;
    };
    let selected = Path::new(&path).components().collect::<PathBuf>();
    let mut trusted = false;
    let mut fields = entries.split(|byte| *byte == 0);
    while let (Some(scope), Some(raw)) = (fields.next(), fields.next()) {
        if !matches!(scope, b"global" | b"system") {
            continue;
        }
        let Ok(value) = std::str::from_utf8(raw) else {
            continue;
        };
        if value.is_empty() {
            trusted = false;
            continue;
        }
        if value == "*" {
            trusted = true;
            continue;
        }
        let (value, subtree) = value
            .strip_suffix('*')
            .filter(|parent| parent.ends_with('/'))
            .map_or((value, false), |parent| (parent, true));
        let Ok(value) = git_path(Path::new(value)) else {
            continue;
        };
        let configured = Path::new(&value).components().collect::<PathBuf>();
        trusted |= if subtree {
            selected
                .ancestors()
                .skip(1)
                .any(|p| crate::storage::paths_equal(p, &configured))
        } else {
            crate::storage::paths_equal(&selected, &configured)
        };
    }
    trusted
}

// Git for Windows uses a slash-delimited drive path for local transport URLs.
// The caller retains the native canonical path and identity for filesystem checks.
pub(super) fn git_path(path: &Path) -> Result<String, String> {
    if !path.is_absolute() {
        return Err("Choose an absolute local repository path.".into());
    }
    let value = path
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or("Choose a repository path with displayable UTF-8 characters.")?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return Err("Choose a repository on a local drive.".into());
        }
        Ok(value
            .strip_prefix(r"\\?\")
            .unwrap_or(value)
            .replace('\\', "/"))
    }
    #[cfg(not(windows))]
    Ok(value.to_owned())
}

pub(super) fn run_clone(
    command: Command,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<(), String> {
    run_clone_with_hint(
        command,
        cancel,
        timeout,
        "Git could not clone the local repository",
    )
}

pub(super) fn run_clone_with_hint(
    mut command: Command,
    cancel: &AtomicBool,
    timeout: Duration,
    failure: &str,
) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Git operation canceled.".into());
    }
    let (mut child, group) = spawn_group(&mut command)
        .map_err(|error| format!("Could not start supervised Git: {error}"))?;
    let started = Instant::now();
    let outcome = loop {
        if cancel.load(Ordering::Acquire) {
            break Err("Git operation canceled.".into());
        }
        if started.elapsed() >= timeout {
            break Err("Git operation timed out.".into());
        }
        match child.wait_timeout(Duration::from_millis(80)) {
            Ok(None) => continue,
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(format!("{failure} ({status})."));
            }
            Err(error) => break Err(format!("Could not wait for Git clone: {error}")),
        }
    };
    drop(group);
    reap(&mut child);
    outcome
}

// Capture and mutation commands share process-tree lifetime. Git for
// Windows starts a launcher before the real Git executable and transport.
#[cfg(windows)]
pub(super) type GitGroup = std::os::windows::io::OwnedHandle;

#[cfg(unix)]
pub(super) struct GitGroup(u32);

#[cfg(unix)]
impl Drop for GitGroup {
    fn drop(&mut self) {
        // process_group(0) creates an independent group rooted at the child.
        unsafe { libc::kill(-(self.0 as i32), libc::SIGKILL) };
    }
}

pub(super) fn spawn_group(command: &mut Command) -> std::io::Result<(Child, GitGroup)> {
    #[cfg(windows)]
    {
        windows_job::spawn(command)
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let child = command.process_group(0).spawn()?;
        let group = GitGroup(child.id());
        Ok((child, group))
    }
}

fn reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
mod windows_job {
    use super::reap;
    use std::{
        io,
        os::windows::{
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::{ChildExt, CommandExt},
        },
        process::{Child, Command},
    };
    use windows_sys::Win32::System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread},
    };

    pub(super) fn spawn(command: &mut Command) -> io::Result<(Child, OwnedHandle)> {
        // Start suspended: the Windows Git launcher must join the job before it
        // spawns upload-pack or another process that could outlive the mutation lock.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut child = command
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()?;
        if unsafe { AssignProcessToJobObject(handle, child.as_raw_handle()) } == 0
            || unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } == u32::MAX
        {
            let error = io::Error::last_os_error();
            reap(&mut child);
            return Err(error);
        }
        Ok((child, job))
    }
}

#[cfg(test)]
mod process_tests {
    use super::*;
    use std::{env, fs, thread};

    #[test]
    fn cancellation_stops_active_git_descendants() {
        const NAME: &str =
            "git::local_clone::process_tests::cancellation_stops_active_git_descendants";
        const ROLE: &str = "BEARFORGE_TEST_CLONE_PROCESS_ROLE";
        const FOLDER: &str = "BEARFORGE_TEST_CLONE_PROCESS_FOLDER";
        let child = |role: &str, folder: &Path| {
            let mut cmd = Command::new(env::current_exe().unwrap());
            cmd.args(["--exact", NAME])
                .env(ROLE, role)
                .env(FOLDER, folder)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd
        };
        if let Some(folder) = env::var_os(FOLDER) {
            let path = Path::new(&folder);
            match env::var(ROLE).as_deref() {
                Ok("git") => {
                    child("upload-pack", path).status().unwrap();
                }
                Ok("upload-pack") => {
                    fs::write(path.join("running"), "").unwrap();
                    thread::sleep(Duration::from_secs(1));
                    fs::write(path.join("survived"), "").unwrap();
                }
                _ => panic!("unknown fixture process"),
            }
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let cancel = AtomicBool::new(false);
        thread::scope(|scope| {
            let job = scope.spawn(|| run_clone(child("git", dir), &cancel, Duration::from_secs(5)));
            let deadline = Instant::now() + Duration::from_secs(4);
            while !dir.join("running").exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(15));
            }
            cancel.store(true, Ordering::Release);
            assert!(job.join().unwrap().unwrap_err().contains("cancel"));
            assert!(
                dir.join("running").exists(),
                "Git descendant must start before cancellation"
            );
        });
        thread::sleep(Duration::from_millis(1100));
        assert!(!dir.join("survived").exists());
    }
}
