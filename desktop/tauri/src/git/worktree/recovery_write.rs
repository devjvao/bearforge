use std::{path::Path, sync::atomic::AtomicBool};

use super::Git;
use crate::{git::local_clone::GitWriteFailure, storage::OpenDirectory};

pub(crate) struct RecoveryWrite<'a> {
    pub(crate) bare: &'a OpenDirectory,
    pub(crate) checkout: &'a OpenDirectory,
    pub(crate) stage: &'a Path,
    pub(crate) branch: &'a str,
    pub(crate) expected: &'a str,
}

impl Git {
    pub(crate) fn check_recovery_attachment_support(
        &self,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        if !cfg!(windows) {
            return Ok(());
        }
        let mut command = self.isolated_command();
        command.arg("version");
        let version = Self::read_command_cancellable(command, "version", cancel)?;
        let mut parts = version
            .strip_prefix(b"git version ")
            .unwrap_or_default()
            .split(|b| *b == b'.');
        let mut number = || {
            parts
                .next()
                .and_then(|part| std::str::from_utf8(part).ok())
                .and_then(|part| part.parse::<u32>().ok())
        };
        if matches!((number(), number()), (Some(major), Some(minor)) if (major, minor) >= (2, 46)) {
            return Ok(());
        }
        Err("Automatic checkout recovery requires Git 2.46 or later to attach the reviewed branch safely.".into())
    }

    #[cfg(windows)]
    pub(crate) fn add_recovered_worktree(
        &self,
        plan: RecoveryWrite<'_>,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
        verify_before_write: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), GitWriteFailure> {
        windows::apply(self, plan, cancel, progress, verify_before_write)
    }

    #[cfg(not(windows))]
    pub(crate) fn add_recovered_worktree(
        &self,
        plan: RecoveryWrite<'_>,
        _: &AtomicBool,
        _: &impl Fn(&str),
        _: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), GitWriteFailure> {
        let _ = (
            plan.bare,
            plan.checkout,
            plan.stage,
            plan.branch,
            plan.expected,
        );
        Err(GitWriteFailure::not_started(
            "Automatic checkout recovery is unavailable on this platform.",
        ))
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        ffi::OsStr,
        fs::{self, File, OpenOptions},
        io::{self, Read, Seek, Write},
        os::windows::fs::OpenOptionsExt,
        process::{Command, Stdio},
    };

    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

    use crate::{
        git::{
            advisory::linked_admin_directories,
            local_clone::{
                CLONE_TIMEOUT, git_path, run_git_write, run_git_write_with_pause_before_spawn,
            },
        },
        storage::{self, bound_file::StagedFile},
    };

    use super::*;

    const WRITE_ERROR: &str = "Git could not recreate the verified checkout";

    pub(super) fn apply(
        git: &Git,
        plan: RecoveryWrite<'_>,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
        verify_before_write: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), GitWriteFailure> {
        let RecoveryWrite {
            bare,
            checkout,
            stage,
            branch,
            expected,
        } = plan;
        let prepare = || -> Result<_, String> {
            Git::check_read_cancel(cancel)?;
            // Deny both write and delete sharing while Git opens this exact
            // config. Worktree config and includes were explicitly refused.
            let config = locked_file(bare, "config", false).map_err(io_error)?;
            git.validate_recovery_write_config_at(bare, cancel)?;
            let worktrees = open_or_create_worktrees(bare).map_err(io_error)?;
            super::super::recovery_checkout::sync_directory(&worktrees).map_err(io_error)?;
            super::super::recovery_checkout::sync_directory(checkout).map_err(io_error)?;
            progress("Protecting checkout configuration");
            verify_before_write()?;
            let mut command = git.recovery_read_command(&bare.path)?;
            command
                .args([
                    "-c",
                    "worktree.useRelativePaths=false",
                    "worktree",
                    "add",
                    "--detach",
                    "--no-checkout",
                    "--no-guess-remote",
                    "--",
                    &git_path(stage)?,
                    expected,
                ])
                .stdout(Stdio::null());
            fs::create_dir(stage).map_err(io_error)?;
            let stage = storage::open_directory(stage).map_err(io_error)?;
            Ok((config, worktrees, stage, command))
        };
        let (_config, worktrees, stage, command) =
            prepare().map_err(GitWriteFailure::not_started)?;
        let stage_identity = stage.identity.clone();
        if let Err(failure) =
            run_git_write_with_pause_before_spawn(command, cancel, CLONE_TIMEOUT, WRITE_ERROR)
        {
            if failure.stopped {
                let path = stage.path.clone();
                drop(stage);
                let _ = storage::remove_empty_directory(&path, &stage_identity);
            }
            return Err(failure);
        }

        // The writer has started. Complete the supervised checkout before
        // honoring a Pause, then leave verification to the journal.
        let finish = || -> Result<(), String> {
            let (actual, admin) = linked_admin_directories(&stage, bare, &bare.path)?;
            if actual.identity != worktrees.identity {
                return Err("The verified Git registrations changed during checkout.".into());
            }
            super::super::recovery_checkout::sync_directory(&admin).map_err(io_error)?;
            install_checkout_link(&stage, checkout, &admin).map_err(io_error)?;
            // Keep parent directories and the exclusive gitfile in place
            // throughout Git's use of the recorded admin directory.
            let gitfile = format!("gitdir: {}", git_path(&admin.path)?);
            let backlink = git_path(&checkout.path.join(".git"))?;
            let _gitfile = locked_pointer(checkout, ".git", &gitfile).map_err(io_error)?;
            let _backlink = locked_pointer(&admin, "gitdir", &backlink).map_err(io_error)?;
            let _commondir = locked_pointer(&admin, "commondir", "../..").map_err(io_error)?;
            let attach = || checkout_command(git, checkout, bare, &admin);
            let keep_writing = AtomicBool::new(false);
            let mut index = attach()?;
            index.args(["read-tree", "--reset", expected]);
            run_git_write(index, &keep_writing, CLONE_TIMEOUT, WRITE_ERROR)
                .map_err(|failure| failure.message)?;

            progress("Materializing the reviewed commit");
            let mut files = attach()?;
            // Without --force, checkout-index leaves existing entries in
            // place and fails on collisions, including a directory in the way.
            files.args([
                "checkout-index",
                "--all",
                "--ignore-skip-worktree-bits",
                "--index",
            ]);
            run_git_write(files, &keep_writing, CLONE_TIMEOUT, WRITE_ERROR)
                .map_err(|failure| failure.message)?;

            let mut refs = attach()?;
            check_registration(git, bare, checkout, branch, expected, &keep_writing)?;
            refs.args(["update-ref", "--stdin"]).stdout(Stdio::piped());
            let reference = format!("refs/heads/{branch}");
            let transaction = format!(
                "start\nverify {reference} {expected}\nsymref-update HEAD {reference} oid {expected}\nprepare\ncommit\n"
            );
            let output = Git::read_command_input(refs, "update-ref", Some(transaction.as_bytes()))?;
            if !output.status.success() {
                return Err("The saved branch or checkout HEAD changed before attachment. Preserve the recreated files and review Git separately.".into());
            }
            Ok(())
        };
        let result = finish();
        let path = stage.path.clone();
        drop(stage);
        let _ = storage::remove_empty_directory(&path, &stage_identity);
        // After registration succeeds, failures can leave partial effects in
        // Git. Never authorize the pre-checkout retry on this path.
        result.map_err(|message| GitWriteFailure {
            message,
            started: true,
            stopped: false,
        })
    }

    fn check_registration(
        git: &Git,
        bare: &OpenDirectory,
        checkout: &OpenDirectory,
        branch: &str,
        expected: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let reason = "The checkout registration or branch changed before attachment.";
        let registrations = git.recovery_registration_details(&bare.path, cancel)?;
        let mut owns_registration = false;
        let mut other_branches = Vec::new();
        let parent = checkout.path.parent().ok_or(reason)?;
        let parent = storage::open_directory(parent).map_err(io_error)?;
        let leaf = checkout.path.file_name().ok_or(reason)?;
        for (registration, detached) in &registrations {
            if Git::same_recovery_path(&registration.path, &parent, leaf)? {
                if owns_registration
                    || !detached
                    || registration.locked
                    || registration.incomplete
                    || registration.head.as_deref() != Some(expected)
                {
                    return Err(reason.into());
                }
                owns_registration = true;
            } else if let Some(branch) = registration.branch.as_deref() {
                other_branches.push(branch);
            }
        }
        if !owns_registration
            || !git
                .recovery_branch_reservations(bare, branch, other_branches.into_iter(), cancel)?
                .is_empty()
            || git.recovery_branch_reserved_by_operation(bare, branch, cancel)?
        {
            return Err(reason.into());
        }
        Ok(())
    }

    fn checkout_command(
        git: &Git,
        checkout: &OpenDirectory,
        bare: &OpenDirectory,
        admin: &OpenDirectory,
    ) -> Result<Command, String> {
        let mut command = git.isolated_command();
        command
            .arg("-C")
            .arg(&checkout.path)
            .arg("--git-dir")
            .arg(git_path(&admin.path)?)
            .arg("--work-tree")
            .arg(git_path(&checkout.path)?)
            .env("GIT_COMMON_DIR", git_path(&bare.path)?)
            .args([
                "-c",
                "core.sparseCheckout=false",
                "-c",
                "index.sparse=false",
                "-c",
                "core.splitIndex=false",
                "-c",
                "core.longpaths=true",
                "-c",
                "submodule.recurse=false",
                "-c",
                "filter.lfs.smudge=",
                "-c",
                "filter.lfs.clean=",
                "-c",
                "filter.lfs.process=",
                "-c",
                "filter.lfs.required=false",
            ])
            .stdout(Stdio::null());
        Ok(command)
    }

    fn open_or_create_worktrees(bare: &OpenDirectory) -> io::Result<OpenDirectory> {
        let child = OsStr::new("worktrees");
        match bare.open_child(child) {
            Ok(directory) => Ok(directory),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Do not adopt a competing directory created after our miss.
                bare.verify_location()?;
                fs::create_dir(bare.path.join(child))?;
                bare.open_child(child)
            }
            Err(error) => Err(error),
        }
    }

    fn install_checkout_link(
        stage: &OpenDirectory,
        checkout: &OpenDirectory,
        admin: &OpenDirectory,
    ) -> io::Result<()> {
        let git_path = |path: &Path| git_path(path).map_err(io::Error::other);
        let pointer = format!("gitdir: {}\n", git_path(&admin.path)?);
        let mut backlink = locked_file(admin, "gitdir", true)?;
        let mut previous = Vec::new();
        (&mut backlink).take(32 * 1024).read_to_end(&mut previous)?;
        let expected = git_path(&stage.path.join(".git"))?;
        if previous.trim_ascii_end() != expected.as_bytes() {
            return Err(io::Error::other("the prepared Git backlink changed"));
        }
        let mut gitfile = StagedFile::new(checkout)?;
        gitfile.file_mut().write_all(pointer.as_bytes())?;
        gitfile.file_mut().sync_all()?;
        gitfile.publish(checkout, OsStr::new(".git"), true)?;
        let destination = git_path(&checkout.path.join(".git"))?;
        backlink.rewind()?;
        writeln!(backlink, "{destination}")?;
        let length = backlink.stream_position()?;
        backlink.set_len(length)?;
        backlink.sync_all()?;

        // The temporary checkout has no tracked files. Preserve any entry
        // added to it and only remove the pointer created by our writer.
        let old_pointer = stage.open_regular_file(OsStr::new(".git"))?;
        let old_identity = storage::opened_file_identity(&old_pointer)?;
        let mut bytes = Vec::new();
        old_pointer.take(32 * 1024).read_to_end(&mut bytes)?;
        stage.verify_location()?;
        if bytes.trim_ascii_end() == pointer.as_bytes().trim_ascii_end()
            && storage::entry_identity(&stage.path.join(".git"))? == old_identity
        {
            stage.unlink_entry(OsStr::new(".git"))?;
        }
        Ok(())
    }

    fn locked_file(directory: &OpenDirectory, name: &str, write: bool) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(write)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(directory.path.join(name))?;
        storage::require_regular_file(&file.metadata()?)?;
        directory.verify_location()?;
        Ok(file)
    }

    fn locked_pointer(directory: &OpenDirectory, name: &str, expected: &str) -> io::Result<File> {
        let mut file = locked_file(directory, name, false)?;
        let mut bytes = Vec::new();
        (&mut file).take(32 * 1024).read_to_end(&mut bytes)?;
        if bytes.trim_ascii_end() != expected.as_bytes() {
            return Err(io::Error::other("a prepared Git pointer changed"));
        }
        Ok(file)
    }

    fn io_error(error: io::Error) -> String {
        format!("Could not protect the checkout and Git metadata before recreation ({error}).")
    }
}
