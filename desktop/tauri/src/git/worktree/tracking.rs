use super::{Git, parse_oid};
use crate::git::clone_layout::FETCH_HEADS;
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::atomic::AtomicBool};

const DRIFT: &str =
    "The branch's upstream or origin fetch mapping changed. Review Add worktree again.";
const CONFLICT: &str = "The branch has multiple or conflicting upstream settings. Review the Git configuration or explicitly choose local branches only.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BranchTracking {
    pub previous: Option<String>,
    pub cached: Option<String>,
    fetch: bool,
    remote: bool,
    merge: bool,
}

impl BranchTracking {
    pub(crate) fn configured(&self) -> bool {
        self.remote && self.merge
    }
    pub(crate) fn complete(&self) -> bool {
        self.configured() && self.fetch
    }
    pub(crate) fn valid(&self) -> bool {
        self.previous
            .iter()
            .chain(&self.cached)
            .all(|v| parse_oid(v.as_bytes()).is_ok())
            && self.remote == self.merge
    }
}

impl Git {
    /// Read every value. Git's single-key lookup conceals additional merge
    /// targets and can report a different upstream from the effective one.
    fn tracking_config(
        &self,
        bare: &Path,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<(bool, bool, bool), String> {
        let mut cmd = self.isolated_command();
        cmd.arg("-C").arg(bare).args([
            "config",
            "--null",
            "--no-includes",
            "--get-regexp",
            r"^(include\.path|includeif\..*\.path|remote\.origin\.fetch|branch\..*\.(remote|merge))$",
        ]);
        let result = Self::read_command_output_cancellable(cmd, "config", cancel)?;
        if !matches!(result.status.code(), Some(0 | 1)) {
            return Err("Could not read the branch's upstream configuration.".into());
        }
        let remote_key = format!("branch.{branch}.remote");
        let merge_key = format!("branch.{branch}.merge");
        let target = format!("refs/heads/{branch}");
        let (mut fetch, mut remote, mut merge) = (false, false, false);
        for entry in result.stdout.split(|b| *b == 0).filter(|v| !v.is_empty()) {
            let mut parts = entry.splitn(2, |b| *b == b'\n');
            let name = parts.next().unwrap_or_default();
            // A new include can be inactive on the bare HEAD and supply a
            // different upstream as soon as the reviewed branch is attached.
            if name.starts_with(b"include") {
                return Err("Git config includes prevent verifying the branch's upstream. Review those settings before adding a worktree.".into());
            }
            let (seen, expected) = if name == b"remote.origin.fetch" {
                (&mut fetch, FETCH_HEADS)
            } else if name == remote_key.as_bytes() {
                (&mut remote, "origin")
            } else if name == merge_key.as_bytes() {
                (&mut merge, target.as_str())
            } else {
                continue;
            };
            if *seen || parts.next() != Some(expected.as_bytes()) {
                return Err(CONFLICT.into());
            }
            *seen = true;
        }
        Ok((fetch, remote, merge))
    }

    pub(crate) fn branch_tracking(
        &self,
        bare: &Path,
        branch: &str,
        previous: Option<String>,
        cancel: &AtomicBool,
    ) -> Result<BranchTracking, String> {
        let (fetch, remote, merge) = self.tracking_config(bare, branch, cancel)?;
        if remote != merge {
            return Err(CONFLICT.into());
        }
        let cached = self.exact_branch_tip(bare, "refs/remotes/origin/", branch, cancel)?;
        Ok(BranchTracking {
            previous,
            cached,
            fetch,
            remote,
            merge,
        })
    }

    pub(super) fn check_tracking_before(
        &self,
        bare: &Path,
        branch: &str,
        before: &BranchTracking,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let current = self.branch_tracking(
            bare,
            branch,
            self.local_branch_tip_cancellable(bare, branch, cancel)?,
            cancel,
        )?;
        if &current != before {
            return Err(DRIFT.into());
        }
        Ok(())
    }

    /// Branch and tracking refs plus the operation proof are one transaction.
    /// Only that proof permits resuming a partially completed config write.
    pub(super) fn finish_tracking(
        &self,
        bare: &Path,
        branch: &str,
        oid: &str,
        before: Option<&BranchTracking>,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let Some(before) = before else { return Ok(()) }; // Older Add journals.
        if self
            .exact_branch_tip(bare, "refs/remotes/origin/", branch, cancel)?
            .as_deref()
            != Some(oid)
        {
            return Err(DRIFT.into());
        }
        let (fetch, remote, merge) = self.tracking_config(bare, branch, cancel)?;
        if (before.fetch && !fetch) || (before.remote && !remote) || (before.merge && !merge) {
            return Err(DRIFT.into());
        }
        let merge_key = format!("branch.{branch}.merge");
        let remote_key = format!("branch.{branch}.remote");
        let target = format!("refs/heads/{branch}");
        for (present, key, value) in [
            (fetch, "remote.origin.fetch", FETCH_HEADS),
            (remote, &remote_key, "origin"),
            (merge, &merge_key, &target),
        ] {
            if !present {
                let mut cmd = self.isolated_command();
                // Append missing settings only. Never replace a concurrent edit.
                cmd.arg("--git-dir")
                    .arg(super::git_path(bare)?)
                    .args(["config", "--local", "--add", key, value]);
                Self::read_command_cancellable(cmd, "config", cancel)?;
            }
        }
        self.verify_tracking(bare, branch, oid, cancel)
    }

    pub(crate) fn verify_tracking(
        &self,
        bare: &Path,
        branch: &str,
        oid: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let actual = self.branch_tracking(bare, branch, None, cancel)?;
        if !actual.complete() || actual.cached.as_deref() != Some(oid) {
            return Err(DRIFT.into());
        }
        Ok(())
    }
}
