use super::{Git, same_directory, strip_line_end};
use std::{
    io::{self, Write},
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
        self.inspect_clone_cancellable(directory, args, &AtomicBool::new(false))
    }

    pub(super) fn inspect_clone_cancellable(
        &self,
        directory: &Path,
        args: &[&str],
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, String> {
        let mut command = self.isolated_command();
        command.arg("-C").arg(directory).args(args);
        Self::read_command_cancellable(command, args[0], cancel)
    }

    pub(super) fn is_bare_cancellable(
        &self,
        dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let bytes =
            self.inspect_clone_cancellable(dir, &["rev-parse", "--is-bare-repository"], cancel)?;
        Ok(bytes.trim_ascii_end() == b"true")
    }

    pub(super) fn require_repo_root_cancellable(
        &self,
        dir: &Path,
        bare: bool,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let flag = if bare {
            "--absolute-git-dir"
        } else {
            "--show-toplevel"
        };
        let bytes = self.inspect_clone_cancellable(dir, &["rev-parse", flag], cancel)?;
        check_reported_root(&bytes, dir)
    }

    pub(super) fn protected_directories(&self, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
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
        let output = Self::read_command_output_cancellable(command, "config", cancel)?;
        if output.status.success() || output.status.code() == Some(1) {
            Ok(output.stdout)
        } else {
            Err("Could not read the Git repository trust settings.".into())
        }
    }

    pub(crate) fn validate_clone_source(&self, dir: &Path) -> Result<PathBuf, String> {
        let cancel = &AtomicBool::new(false);
        let entries = self.protected_directories(cancel)?;
        self.validate_clone_source_with_trust(dir, &entries, cancel)
    }

    pub(super) fn validate_clone_source_with_trust(
        &self,
        dir: &Path,
        entries: &[u8],
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String> {
        let git_dir = git_path(dir)?;
        let trusted = trusted_directory(entries, dir);
        let source = |args: &[&str]| {
            let mut command = self.isolated_command();
            if trusted {
                command.arg("-c").arg(format!("safe.directory={git_dir}"));
            }
            command.arg("-C").arg(dir).args(args).stderr(Stdio::piped());
            let output = Self::read_command_output_cancellable(command, args[0], cancel)?;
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
        let entries = self.protected_directories(cancel)?;
        let trust = self.upload_trust_file(source, &entries, cancel)?;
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
        cancel: &AtomicBool,
    ) -> Result<Option<tempfile::TempPath>, String> {
        if entries.is_empty() {
            return Ok(None);
        }
        let common = self.validate_clone_source_with_trust(source, entries, cancel)?;
        let trusted = Self::trusted_upload_paths(source, entries, &common)?;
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
        source: &Path,
        entries: &[u8],
        common: &Path,
    ) -> Result<Vec<String>, String> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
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
                .is_ok_and(|metadata| crate::storage::paths_equal(&metadata.path, common));
        if common != source && (in_tree || trusted_directory(entries, common)) {
            trusted.push(git_path(common)?);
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
        self.verify_bare_clone_cancellable(bare, source, &AtomicBool::new(false))
    }

    pub(super) fn verify_bare_clone_cancellable(
        &self,
        bare: &Path,
        source: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        if !self.is_bare_cancellable(bare, cancel)? {
            return Err("The staged repository is not a bare clone.".into());
        }
        self.require_repo_root_cancellable(bare, true, cancel)?;
        let url = self.clone_origin_cancellable(bare, cancel)?;
        if !super::advisory::local_origin_matches(&url, source)? {
            return Err("The clone origin does not match the reviewed repository.".into());
        }
        Ok(())
    }

    pub(super) fn clone_origin_cancellable(
        &self,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        let urls = self.inspect_clone_cancellable(
            bare,
            &[
                "config",
                "--no-includes",
                "--local",
                "--null",
                "--get-all",
                "remote.origin.url",
            ],
            cancel,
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
    command: Command,
    cancel: &AtomicBool,
    timeout: Duration,
    failure: &str,
) -> Result<(), String> {
    run_git_write(command, cancel, timeout, failure).map_err(|error| error.message)
}

#[derive(Debug)]
pub(crate) struct GitWriteFailure {
    pub(crate) message: String,
    // A recovery caller may inspect for no effects only when Git never ran
    // or every supervised process has exited.
    pub(crate) stopped: bool,
    // A supervised process was launched far enough to execute Git.
    pub(crate) started: bool,
}

impl GitWriteFailure {
    pub(super) fn not_started(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            stopped: true,
            started: false,
        }
    }
}

pub(super) fn run_git_write(
    command: Command,
    cancel: &AtomicBool,
    timeout: Duration,
    failure: &str,
) -> Result<(), GitWriteFailure> {
    run_git_write_inner(command, cancel, Some(cancel), timeout, failure)
}

#[cfg(any(windows, test))]
pub(super) fn run_git_write_with_pause_before_spawn(
    command: Command,
    cancel: &AtomicBool,
    timeout: Duration,
    failure: &str,
) -> Result<(), GitWriteFailure> {
    run_git_write_inner(command, cancel, None, timeout, failure)
}

fn run_git_write_inner(
    mut command: Command,
    before_spawn: &AtomicBool,
    while_running: Option<&AtomicBool>,
    timeout: Duration,
    failure: &str,
) -> Result<(), GitWriteFailure> {
    if before_spawn.load(Ordering::Acquire) {
        return Err(GitWriteFailure::not_started("Git operation canceled."));
    }
    let deadline = Instant::now() + timeout;
    let pause_before_launch = while_running.is_none().then_some(before_spawn);
    let (mut child, group) = spawn_group_with_startup_pause(&mut command, pause_before_launch)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::Interrupted
                && pause_before_launch.is_some_and(|cancel| cancel.load(Ordering::Acquire))
            {
                GitWriteFailure::not_started("Git operation canceled.")
            } else {
                GitWriteFailure::not_started(format!("Could not start supervised Git: {error}"))
            }
        })?;
    let message = loop {
        if while_running.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
            break "Git operation canceled.".into();
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break "Git operation timed out.".into();
        }
        match child.wait_timeout(remaining.min(Duration::from_millis(80))) {
            Ok(None) => continue,
            Ok(Some(status)) if status.success() => {
                match wait_for_group(&group, deadline, while_running) {
                    Ok(()) => {
                        release_empty_group(group);
                        return Ok(());
                    }
                    Err(message) => break message,
                }
            }
            Ok(Some(status)) => break format!("{failure} ({status})."),
            Err(error) => break format!("Could not wait for Git: {error}"),
        }
    };
    // Keep the supervisor alive until we can confirm termination. Checkout
    // recovery may retry an unchanged reservation only after that confirmation.
    let stopped = stop_group(&group, &mut child);
    if stopped {
        release_empty_group(group);
    }
    Err(GitWriteFailure {
        message,
        stopped,
        started: true,
    })
}

fn wait_for_group(
    group: &GitGroup,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    loop {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
            return Err("Git operation canceled.".into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Git operation timed out before its process tree stopped.".into());
        }
        if group_empty(group)
            .map_err(|error| format!("Could not check the Git process tree: {error}"))?
        {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

fn stop_group(group: &GitGroup, child: &mut Child) -> bool {
    #[cfg(windows)]
    windows_job::terminate(group);
    #[cfg(unix)]
    group.terminate();
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_millis(500);
    let _ = child.wait_timeout(deadline.saturating_duration_since(Instant::now()));
    wait_for_group(group, deadline, None).is_ok()
}

fn release_empty_group(group: GitGroup) {
    #[cfg(windows)]
    drop(group);
    // No handle is owned on Unix. Avoid signaling the numeric group ID
    // after the group is known to be empty and the ID can be reused.
    #[cfg(unix)]
    std::mem::forget(group);
}

#[cfg(windows)]
fn group_empty(group: &GitGroup) -> io::Result<bool> {
    windows_job::is_empty(group)
}

#[cfg(unix)]
fn group_empty(group: &GitGroup) -> io::Result<bool> {
    // Signal zero tests for a process group without delivering a signal.
    if unsafe { libc::kill(-(group.0 as i32), 0) } == 0 {
        return Ok(false);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(true);
    }
    Err(error)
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
        self.terminate();
    }
}

#[cfg(unix)]
impl GitGroup {
    fn terminate(&self) {
        // process_group(0) creates an independent group rooted at the child.
        unsafe { libc::kill(-(self.0 as i32), libc::SIGKILL) };
    }
}

pub(super) fn spawn_group(command: &mut Command) -> io::Result<(Child, GitGroup)> {
    spawn_group_with_startup_pause(command, None)
}

fn spawn_group_with_startup_pause(
    command: &mut Command,
    cancel: Option<&AtomicBool>,
) -> io::Result<(Child, GitGroup)> {
    #[cfg(windows)]
    {
        windows_job::spawn(command, cancel)
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        commit_start(cancel)?;
        let child = command.spawn()?;
        let group = GitGroup(child.id());
        Ok((child, group))
    }
}

fn commit_start(cancel: Option<&AtomicBool>) -> io::Result<()> {
    // The RMW orders the last start decision with Pause's store. A pause
    // before this point prevents launch. A pause afterward lets the write finish.
    if cancel.is_some_and(|flag| {
        flag.compare_exchange(false, false, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    }) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Git operation canceled.",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn check_startup_pause(cancel: Option<&AtomicBool>) -> io::Result<()> {
    if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Git operation canceled.",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
mod windows_job {
    use super::{AtomicBool, check_startup_pause, commit_start, reap};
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
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread},
    };

    pub(super) fn is_empty(job: &OwnedHandle) -> io::Result<bool> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // job owns the native handle. accounting is writable, aligned, and
        // sized for the basic accounting information class used here.
        let result = unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut accounting).cast(),
                std::mem::size_of_val(&accounting) as u32,
                std::ptr::null_mut(),
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(accounting.ActiveProcesses == 0)
    }

    pub(super) fn terminate(job: &OwnedHandle) {
        // The owned job remains open so its active processes can be queried.
        unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
    }

    pub(super) fn spawn(
        command: &mut Command,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<(Child, OwnedHandle)> {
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
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        check_startup_pause(cancel)?;
        let mut child = command.spawn()?;
        if unsafe { AssignProcessToJobObject(handle, child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            reap(&mut child);
            return Err(error);
        }
        // The launcher still cannot execute, so a Pause can discard it here.
        if let Err(error) = commit_start(cancel) {
            reap(&mut child);
            return Err(error);
        }
        if unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } == u32::MAX {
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
    fn checkout_write_is_not_spawned_after_pause() {
        let temp = tempfile::tempdir().unwrap();
        let command = Command::new(temp.path().join("missing-git-fixture"));
        let cancel = AtomicBool::new(true);
        let error = run_git_write_with_pause_before_spawn(
            command,
            &cancel,
            Duration::from_secs(5),
            "Git write failed",
        )
        .unwrap_err();

        assert!(!error.started);
        assert!(error.stopped);
        assert!(error.message.contains("canceled"), "{}", error.message);
    }

    #[test]
    fn pause_can_win_after_preflight_but_before_launch_commit() {
        let cancel = AtomicBool::new(false);
        assert!(!cancel.load(Ordering::Acquire));
        cancel.store(true, Ordering::Release);
        assert_eq!(
            commit_start(Some(&cancel)).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );

        let later_pause = AtomicBool::new(false);
        assert!(commit_start(Some(&later_pause)).is_ok());
        later_pause.store(true, Ordering::Release);
        assert!(later_pause.load(Ordering::Acquire));
    }

    #[test]
    fn a_successful_git_leader_does_not_finish_before_its_writer() {
        const NAME: &str = "git::local_clone::process_tests::a_successful_git_leader_does_not_finish_before_its_writer";
        const ROLE: &str = "BEARFORGE_TEST_GIT_LEADER_ROLE";
        const FOLDER: &str = "BEARFORGE_TEST_GIT_LEADER_FOLDER";
        if let Ok(role) = env::var(ROLE) {
            let folder = PathBuf::from(env::var_os(FOLDER).unwrap());
            if role == "leader" {
                let _writer = Command::new(env::current_exe().unwrap())
                    .args(["--exact", NAME])
                    .env(ROLE, "writer")
                    .spawn()
                    .unwrap();
                while !folder.join("running").exists() {
                    thread::sleep(Duration::from_millis(10));
                }
                fs::write(folder.join("leader-exiting"), "").unwrap();
                std::process::exit(0);
            }
            fs::write(folder.join("running"), "").unwrap();
            let limit = Instant::now() + Duration::from_secs(5);
            while !folder.join("release").exists() && Instant::now() < limit {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(folder.join("release").exists());
            fs::write(folder.join("finished"), "").unwrap();
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", NAME])
            .env(ROLE, "leader")
            .env(FOLDER, temp.path())
            .stdout(Stdio::null());
        let timeout = Duration::from_secs(8);
        let (done, result) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                let cancel = AtomicBool::new(false);
                done.send(run_git_write(command, &cancel, timeout, "Git write failed"))
                    .unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(3);
            while !temp.path().join("leader-exiting").exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(temp.path().join("leader-exiting").exists());
            let before_release = result.recv_timeout(Duration::from_millis(200));
            fs::write(temp.path().join("release"), "").unwrap();
            assert!(matches!(
                before_release,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
            let outcome = result
                .recv_timeout(timeout + Duration::from_secs(2))
                .unwrap();
            // Unix may still see a zombie member if its reaper has not run.
            // In that case the runner must report an uncertain timeout.
            if let Err(error) = outcome {
                assert!(
                    cfg!(unix) && !error.stopped && error.message.contains("timed out"),
                    "{error:?}"
                );
            }
            assert!(temp.path().join("finished").exists());
        });
    }

    #[cfg(windows)]
    #[test]
    fn timed_out_git_write_confirms_the_job_stopped() {
        const NAME: &str =
            "git::local_clone::process_tests::timed_out_git_write_confirms_the_job_stopped";
        const ROLE: &str = "BEARFORGE_TEST_GIT_TIMEOUT_ROLE";
        if env::var_os(ROLE).is_some() {
            thread::sleep(Duration::from_secs(5));
            return;
        }
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", NAME])
            .env(ROLE, "writer")
            .stdout(Stdio::null());
        let error = run_git_write(
            command,
            &AtomicBool::new(false),
            Duration::from_millis(100),
            "Git write failed",
        )
        .unwrap_err();
        assert!(error.started && error.stopped, "{error:?}");
        assert!(error.message.contains("timed out"));
    }

    #[test]
    fn pause_allows_a_started_checkout_write_to_finish() {
        const NAME: &str =
            "git::local_clone::process_tests::pause_allows_a_started_checkout_write_to_finish";
        const FOLDER: &str = "BEARFORGE_TEST_ACTIVE_CHECKOUT_FOLDER";
        let timeout = Duration::from_secs(10);
        if let Some(folder) = env::var_os(FOLDER) {
            let path = Path::new(&folder);
            fs::write(path.join("running"), "").unwrap();
            let deadline = Instant::now() + timeout;
            while !path.join("finish").exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(path.join("finish").exists());
            fs::write(path.join("finished"), "").unwrap();
            return;
        }

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", NAME])
            .env(FOLDER, dir)
            .stdout(Stdio::null());
        let cancel = AtomicBool::new(false);
        let (send, result) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                let outcome = run_git_write_with_pause_before_spawn(
                    command,
                    &cancel,
                    timeout,
                    "Git write failed",
                );
                send.send(outcome).unwrap();
            });
            let deadline = Instant::now() + timeout;
            while !dir.join("running").exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(dir.join("running").exists(), "checkout write never started");
            cancel.store(true, Ordering::Release);
            let during_pause = result.recv_timeout(Duration::from_millis(250));
            fs::write(dir.join("finish"), "").unwrap();
            assert!(
                matches!(
                    during_pause,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ),
                "the checkout write ended before the fixture released it: {during_pause:?}"
            );
            result.recv_timeout(timeout).unwrap().unwrap();
        });
        assert!(dir.join("finished").exists());
    }

    #[test]
    fn failed_git_write_distinguishes_a_stopped_child_from_an_unknown_outcome() {
        const NAME: &str = "git::local_clone::process_tests::failed_git_write_distinguishes_a_stopped_child_from_an_unknown_outcome";
        const ROLE: &str = "BEARFORGE_TEST_FAILED_GIT_WRITE";
        if env::var_os(ROLE).is_some() {
            std::process::exit(7);
        }
        let temp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let missing = Command::new(temp.path().join("missing-git-fixture"));
        let error = run_git_write(missing, &cancel, Duration::from_secs(5), "Git write failed")
            .unwrap_err();
        assert!(error.stopped);
        assert!(error.message.contains("start"));

        let mut child = Command::new(env::current_exe().unwrap());
        child
            .args(["--exact", NAME])
            .env(ROLE, "yes")
            .stdout(Stdio::null());
        let error =
            run_git_write(child, &cancel, Duration::from_secs(5), "Git write failed").unwrap_err();
        assert!(error.message.contains("7"), "{}", error.message);
        assert!(error.stopped);
    }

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
