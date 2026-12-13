mod advisory;
mod https_probe;
mod local_clone;
mod pipe;
mod remote_clone;
#[cfg(all(test, windows))]
pub(crate) mod test_https_transport;
mod worktree;
use crate::connections::GitGrantBinding;
pub(crate) use https_probe::{probe_anonymous_https, probe_authenticated_https};
pub(crate) use remote_clone::{RemoteUrl, verify_https_access};
pub use worktree::RecoveryRegistration;
pub(crate) use worktree::RecoveryWrite;
pub(crate) use worktree::ReviewedOriginBranch;

use std::{
    ffi::OsStr,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use pipe::GitPipe;
use wait_timeout::ChildExt;

const OUTPUT_LIMIT: u64 = 16 * 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(40);
const ADVISORY_COMMAND_TIMEOUT: Duration = Duration::from_secs(8);
const DETACHED_STATUS_MARKER: &str = "(detached)";

#[derive(Clone, Copy)]
pub(crate) struct GitRead<'a> {
    cancel: &'a AtomicBool,
    timeout: Duration,
    deadline: Option<Instant>,
}

impl<'a> GitRead<'a> {
    fn preflight(cancel: &'a AtomicBool) -> Self {
        Self {
            cancel,
            timeout: GIT_TIMEOUT,
            deadline: None,
        }
    }

    pub(crate) fn advisory(cancel: &'a AtomicBool, deadline: Option<Instant>) -> Self {
        Self {
            cancel,
            timeout: ADVISORY_COMMAND_TIMEOUT,
            deadline,
        }
    }

    fn check(self, operation: &str) -> Result<(), String> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(format!("Git {operation} was canceled."));
        }
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(format!("Git {operation} timed out."));
        }
        Ok(())
    }
}

pub struct Git(PathBuf, Option<(PathBuf, GitGrantBinding)>);

#[derive(Default)]
pub struct Observation {
    pub branch: String,
    pub head: String,
    pub detached: bool,
    pub changes: usize,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
}

impl Git {
    #[cfg(all(test, unix))]
    pub(crate) fn for_test_program(program: PathBuf) -> Self {
        Self(program, None)
    }

    pub fn find() -> Option<Self> {
        let name = if cfg!(windows) { "git.exe" } else { "git" };
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .filter(|directory| directory.is_absolute())
            .map(|directory| directory.join(name))
            .find(|candidate| candidate.is_file())
            .map(|program| Self(program, None))
    }

    pub(crate) fn with_grant(&self, data: &Path, grant: Option<&GitGrantBinding>) -> Self {
        Self(self.0.clone(), grant.map(|g| (data.to_owned(), g.clone())))
    }

    pub(crate) fn verify_worktree_paths(&self, checkout: &Path, bare: &Path) -> Result<(), String> {
        self.verify_worktree_paths_cancellable(checkout, bare, &AtomicBool::new(false))
    }

    pub(crate) fn verify_worktree_paths_cancellable(
        &self,
        checkout: &Path,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let mut command = self.isolated_command();
        command.arg("-C").arg(checkout).args([
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-toplevel",
        ]);
        let data = Self::read_command_cancellable(command, "rev-parse", cancel)?;
        let paths = std::str::from_utf8(&data)
            .map_err(|_| "Git returned non-UTF-8 checkout paths.".to_owned())?;
        let (common, top) = strip_line_end(paths)
            .split_once('\n')
            .filter(|(_, top)| !top.contains('\n'))
            .ok_or_else(|| "Git did not return both managed checkout paths.".to_owned())?;
        if !same_directory(Path::new(common.trim_end_matches('\r')), bare)? {
            return Err("The checkout points to another bare repository.".to_owned());
        }
        if !same_directory(Path::new(top), checkout)? {
            return Err("The mapped folder is not the root of this Git worktree.".to_owned());
        }
        Ok(())
    }

    pub(crate) fn checked_out_branch_name(&self, checkout: &Path) -> Result<String, String> {
        let output = self.inspect_clone(checkout, &["symbolic-ref", "--quiet", "HEAD"])
            .map_err(|_| "The checkout has no attached branch. Check out a branch to inspect pull requests.")?;
        let reference =
            std::str::from_utf8(&output).map_err(|_| "Git returned an unreadable branch name.")?;
        strip_line_end(reference)
            .strip_prefix("refs/heads/")
            .filter(|branch| !branch.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "HEAD does not point to a local branch.".into())
    }

    #[cfg(test)]
    pub fn status(&self, checkout: &Path, cancel: &AtomicBool) -> Result<Observation, String> {
        self.status_using_index(checkout, None, cancel)
    }

    fn status_using_index(
        &self,
        checkout: &Path,
        alternate_index: Option<&Path>,
        cancel: &AtomicBool,
    ) -> Result<Observation, String> {
        self.inspect_status(checkout, alternate_index, cancel, || {})
    }

    pub(crate) fn status_with_observation(
        &self,
        checkout: &Path,
        cancel: &AtomicBool,
    ) -> Result<(Observation, u64), String> {
        let mut started = 0;
        let observation = self.inspect_status(checkout, None, cancel, || {
            started = crate::state::next_observation_sequence();
        })?;
        Ok((observation, started))
    }

    fn inspect_status(
        &self,
        checkout: &Path,
        alternate_index: Option<&Path>,
        cancel: &AtomicBool,
        start_observation: impl FnOnce(),
    ) -> Result<Observation, String> {
        let command_at_checkout = || match alternate_index {
            Some(index) => self.checkout_verification_command(checkout, index),
            None => {
                let mut command = self.command();
                command.arg("-C").arg(checkout);
                command
            }
        };
        // Status may call clean/process drivers to compare modified files. Keep
        // Git's attribute matching, but fail closed if conversion is needed.
        let mut config = command_at_checkout();
        config.args([
            "config",
            "--null",
            "--includes",
            "--get-regexp",
            r"^filter\..*\.(clean|process)$",
        ]);
        Self::check_read_cancel(cancel)?;
        let configured = Self::read_command_output_cancellable(config, "config", cancel)?;
        if !configured.status.success() && configured.status.code() != Some(1) {
            return Err("Could not verify Git filters for read-only status.".into());
        }
        // Git reads configs in precedence order. A later empty command disables
        // that driver even when an inherited configuration defined an executable.
        let mut drivers = std::collections::BTreeMap::<&str, (bool, bool)>::new();
        for entry in configured
            .stdout
            .split(|&byte| byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            let mut fields = entry.splitn(2, |&byte| byte == b'\n');
            let (driver, setting) = fields
                .next()
                .and_then(|key| std::str::from_utf8(key).ok())
                .and_then(|key| key.rsplit_once('.'))
                .filter(|(driver, _)| driver.starts_with("filter.") && !driver.contains('='))
                .ok_or("Could not safely disable a configured Git filter.")?;
            let enabled = fields.next().is_some_and(|command| !command.is_empty());
            let (clean, process) = drivers.entry(driver).or_default();
            match setting {
                "clean" => *clean = enabled,
                "process" => *process = enabled,
                _ => return Err("Could not safely disable a configured Git filter.".into()),
            }
        }

        let mut command = command_at_checkout();
        for (driver, (clean, process)) in drivers {
            if !clean && !process {
                continue;
            }
            for setting in ["clean=", "process=", "required=true"] {
                command.arg("-c").arg(format!("{driver}.{setting}"));
            }
        }
        command
            .args([
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--no-renames",
                if alternate_index.is_some() {
                    "--untracked-files=no"
                } else {
                    "--untracked-files=normal"
                },
                if alternate_index.is_some() {
                    // Recovery has already compared gitlinks in the real index.
                    "--ignore-submodules=all"
                } else {
                    // Report parent index changes without scanning nested files.
                    "--ignore-submodules=dirty"
                },
            ])
            .stderr(Stdio::piped());
        Self::check_read_cancel(cancel)?;
        start_observation();
        let output = Self::read_command_output_cancellable(command, "status", cancel)?;
        if !output.status.success() {
            if output
                .stderr
                .windows(b"clean filter '".len())
                .any(|s| s == b"clean filter '")
            {
                return Err(
                    "Read-only status requires an external Git content filter for this checkout."
                        .into(),
                );
            }
            return Err(format!("Git status failed ({}).", output.status));
        }
        let mut observation = parse_status(&output.stdout)?;
        if observation.detached {
            // Porcelain uses the same text for a detached HEAD and a branch with this name.
            Self::check_read_cancel(cancel)?;
            let mut symbolic_ref = self.isolated_command();
            symbolic_ref
                .arg("-C")
                .arg(checkout)
                .args(["symbolic-ref", "--quiet", "HEAD"]);
            let head = Self::read_command_output_cancellable(symbolic_ref, "symbolic-ref", cancel)?;
            match head.status.code() {
                Some(0) if head.stdout.trim_ascii_end() == b"refs/heads/(detached)" => {
                    observation.detached = false;
                    observation.branch = DETACHED_STATUS_MARKER.to_owned();
                }
                Some(1) => {}
                Some(0) => {
                    return Err(
                        "The checkout branch changed during status inspection. Check again.".into(),
                    );
                }
                _ => return Err("Could not verify whether checkout HEAD is detached.".into()),
            }
        }
        Ok(observation)
    }

    fn checkout_verification_command(&self, checkout: &Path, index: &Path) -> Command {
        let mut command = self.isolated_command();
        command
            .arg("-C")
            .arg(checkout)
            .env("GIT_INDEX_FILE", index)
            .args([
                "-c",
                "core.sparseCheckout=false",
                "-c",
                "index.sparse=false",
                "-c",
                "core.splitIndex=false",
                "-c",
                "core.ignoreStat=false",
                "-c",
                "filter.lfs.smudge=",
                "-c",
                "filter.lfs.clean=",
                "-c",
                "filter.lfs.process=",
                "-c",
                "filter.lfs.required=false",
            ]);
        command
    }

    fn check_read_cancel(cancel: &AtomicBool) -> Result<(), String> {
        if cancel.load(Ordering::Acquire) {
            return Err("Workspace status inspection was canceled.".into());
        }
        Ok(())
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.0);
        command.args([
            "--no-pager",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
        ]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
            command.args(["-c", "core.longpaths=true"]);
        }
        for (key, _) in std::env::vars_os() {
            if is_git_environment(&key) {
                command.env_remove(key);
            }
        }
        command
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // Git errors can contain configuration and remote details.
            .stderr(Stdio::null());

        command
    }

    fn read_command(command: Command, operation: &str) -> Result<Vec<u8>, String> {
        let output = Self::read_command_output(command, operation)?;
        if !output.status.success() {
            return Err(format!("Git {operation} failed ({}).", output.status));
        }
        Ok(output.stdout)
    }

    fn read_command_cancellable(
        command: Command,
        operation: &str,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, String> {
        let output = Self::read_command_output_cancellable(command, operation, cancel)?;
        if !output.status.success() {
            return Err(format!("Git {operation} failed ({}).", output.status));
        }
        Ok(output.stdout)
    }

    fn read_command_output(command: Command, operation: &str) -> Result<GitOutput, String> {
        Self::read_command_input(command, operation, None)
    }

    fn read_command_output_cancellable(
        command: Command,
        operation: &str,
        cancel: &AtomicBool,
    ) -> Result<GitOutput, String> {
        Self::read_captured_command(command, operation, None, Some(GitRead::preflight(cancel)))
    }

    fn read_command_input(
        command: Command,
        operation: &str,
        input: Option<&[u8]>,
    ) -> Result<GitOutput, String> {
        Self::read_captured_command(command, operation, input, None)
    }

    fn read_captured_command(
        command: Command,
        operation: &str,
        input: Option<&[u8]>,
        read: Option<GitRead<'_>>,
    ) -> Result<GitOutput, String> {
        let (status, stdout, stderr) =
            Self::read_command_with_control(command, operation, input, read, |reader| {
                read_output(reader, OUTPUT_LIMIT + 1)
            })?;
        if stdout.len() as u64 > OUTPUT_LIMIT {
            return Err(format!(
                "Git {operation} output exceeds the inspection limit."
            ));
        }
        Ok(GitOutput {
            status,
            stdout,
            stderr,
        })
    }

    fn read_command_with_mutation_cancel<T: Send + 'static>(
        command: Command,
        operation: &str,
        cancel: &AtomicBool,
        read_stdout: impl FnOnce(GitPipe<std::process::ChildStdout>) -> io::Result<T> + Send + 'static,
    ) -> Result<(std::process::ExitStatus, T, Vec<u8>), String> {
        Self::read_command_with_control(
            command,
            operation,
            None,
            Some(GitRead::preflight(cancel)),
            read_stdout,
        )
    }

    fn read_command_with_control<T: Send + 'static>(
        mut command: Command,
        operation: &str,
        input: Option<&[u8]>,
        read: Option<GitRead<'_>>,
        read_stdout: impl FnOnce(GitPipe<std::process::ChildStdout>) -> io::Result<T> + Send + 'static,
    ) -> Result<(std::process::ExitStatus, T, Vec<u8>), String> {
        if let Some(read) = read {
            read.check(operation)?;
        }
        let deadline = read.map_or_else(
            || Instant::now() + GIT_TIMEOUT,
            |read| {
                let per_command = Instant::now() + read.timeout;
                read.deadline
                    .map_or(per_command, |deadline| deadline.min(per_command))
            },
        );
        if let Some(bytes) = input {
            // A prepared file prevents Git's input reader from keeping a
            // pipe writer blocked after the operation reaches its deadline.
            let stage = || -> io::Result<_> {
                let mut file = tempfile::tempfile()?;
                file.write_all(bytes)?;
                file.rewind()?;
                Ok(file)
            };
            command
                .stdin(stage().map_err(|error| {
                    format!("Could not prepare Git {operation} input: {error}")
                })?);
            if deadline <= Instant::now()
                || read.is_some_and(|read| read.cancel.load(Ordering::Acquire))
            {
                return Err(read_stopped(read, operation));
            }
        }
        let (mut child, group) = local_clone::spawn_group(&mut command)
            .map_err(|error| format!("Could not start Git: {error}"))?;
        let stop_pipes = Arc::new(AtomicBool::new(false));
        let stdout = child.stdout.take().expect("stdout pipe was requested");
        let output = {
            let stop = Arc::clone(&stop_pipes);
            std::thread::spawn(move || read_stdout(GitPipe::new(stdout, stop)?))
        };
        let diagnostic = child.stderr.take().map(|reader| {
            let stop = Arc::clone(&stop_pipes);
            std::thread::spawn(move || read_output(GitPipe::new(reader, stop)?, 1024))
        });
        let status = wait_for_read(&mut child, read, deadline)
            .map_err(|error| format!("Could not wait for Git {operation}: {error}"));
        // A helper can inherit stdout/stderr from an exited Git launcher.
        // Close the group before joining the pipe readers.
        drop(group);
        if !matches!(status, Ok(Some(_))) {
            let _ = child.kill();
        }
        let ready = || {
            output.is_finished()
                && diagnostic
                    .as_ref()
                    .is_none_or(|reader| reader.is_finished())
        };
        let completion = status.and_then(|status| {
            let Some(status) = status else {
                return Err(read_stopped(read, operation));
            };
            while !ready() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero()
                    || read.is_some_and(|read| read.cancel.load(Ordering::Acquire))
                {
                    return Err(read_stopped(read, operation));
                }
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            Ok(status)
        });
        stop_pipes.store(true, Ordering::Release);
        if completion.is_err() {
            let _ = child.wait_timeout(Duration::from_millis(200));
        }
        let bytes = output
            .join()
            .map_err(|_| "Git output reader stopped.".to_owned());
        let stderr = match diagnostic {
            Some(reader) => reader
                .join()
                .map_err(|_| "Git error reader stopped.".to_owned()),
            None => Ok(Ok(Vec::new())),
        };
        let status = completion?;
        let bytes =
            bytes?.map_err(|error| format!("Could not read Git {operation} output: {error}"))?;
        let stderr = stderr?.map_err(|_| "Could not read Git diagnostics.".to_owned())?;
        if let Some(read) = read {
            read.check(operation)?;
        }
        Ok((status, bytes, stderr))
    }
}

fn is_git_environment(key: &OsStr) -> bool {
    let key = key.to_string_lossy();
    key.get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("GIT_"))
}

struct GitOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    // Read only for classifying known Git errors. Never send raw diagnostics to the UI.
    stderr: Vec<u8>,
}

fn wait_for_read(
    child: &mut Child,
    read: Option<GitRead<'_>>,
    deadline: Instant,
) -> io::Result<Option<ExitStatus>> {
    loop {
        if read.is_some_and(|read| read.cancel.load(Ordering::Acquire)) {
            return Ok(None);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        if let Some(status) = child.wait_timeout(remaining.min(Duration::from_millis(80)))? {
            return Ok(Some(status));
        }
    }
}

fn read_stopped(read: Option<GitRead<'_>>, operation: &str) -> String {
    if read.is_some_and(|read| read.cancel.load(Ordering::Acquire)) {
        return format!("Git {operation} was canceled.");
    }
    format!("Git {operation} timed out.")
}

fn read_output(mut reader: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.by_ref().take(limit).read_to_end(&mut bytes)?;
    io::copy(&mut reader, &mut io::sink())?;
    Ok(bytes)
}

fn same_directory(actual: &Path, expected: &Path) -> Result<bool, String> {
    if !actual.is_absolute() {
        return Ok(false);
    }
    let real = |path: &Path| {
        path.canonicalize()
            .map_err(|error| format!("Could not resolve {}: {error}", path.display()))
    };
    Ok(real(actual)? == real(expected)?)
}

fn strip_line_end(value: &str) -> &str {
    value
        .strip_suffix("\r\n")
        .or_else(|| value.strip_suffix('\n'))
        .unwrap_or(value)
}

fn parse_status(output: &[u8]) -> Result<Observation, String> {
    let mut observation = Observation::default();
    let mut branch_seen = false;
    let mut head_seen = false;
    let mut records = output.split(|&byte| byte == 0);
    while let Some(record) = records.next() {
        if let Some(value) = record.strip_prefix(b"# branch.head ") {
            branch_seen = true;
            observation.detached = value == DETACHED_STATUS_MARKER.as_bytes();
            if !observation.detached {
                observation.branch = String::from_utf8_lossy(value).into_owned();
            }
        } else if let Some(value) = record.strip_prefix(b"# branch.oid ") {
            head_seen = true;
            if value != b"(initial)" {
                observation.head = String::from_utf8_lossy(value).into_owned();
            }
        } else if let Some(value) = record.strip_prefix(b"# branch.ab ") {
            let counts = String::from_utf8_lossy(value);
            if let Some((ahead, behind)) = counts.split_once(' ') {
                observation.ahead = ahead.strip_prefix('+').and_then(|count| count.parse().ok());
                observation.behind = behind
                    .strip_prefix('-')
                    .and_then(|count| count.parse().ok());
            }
        } else if record.starts_with(b"2 ") {
            observation.changes += 1;
            // Rename records store the original path in a second NUL field.
            records.next();
        } else if [b"1 ", b"u ", b"? "]
            .iter()
            .any(|prefix| record.starts_with(*prefix))
        {
            observation.changes += 1;
        }
    }
    if !branch_seen || !head_seen {
        return Err("Git status did not return a checkout branch and object ID.".to_owned());
    }
    Ok(observation)
}

#[cfg(test)]
mod clone_tests;
