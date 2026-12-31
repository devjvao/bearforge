use super::{
    Git,
    local_clone::{CLONE_TIMEOUT, git_path, run_clone_with_hint},
    worktree::{
        checkout_paths::{probe_case_sensitive, ref_names_collide},
        parse_oid,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
};

pub(super) const FETCH_HEADS: &str = "+refs/heads/*:refs/remotes/origin/*";
const MOVED: &str =
    "The advertised branches, tags or default changed during cloning. Review the origin and retry.";
const INVALID: &str = "Git returned an incomplete or ambiguous ref advertisement.";

#[derive(Default)]
struct Layout {
    default: Option<String>,
    refs: BTreeMap<String, String>,
}

impl Layout {
    fn advertised(output: &[u8]) -> Result<Self, String> {
        let mut layout = Self::default();
        let mut head = None;
        for line in std::str::from_utf8(output).map_err(|_| INVALID)?.lines() {
            let (value, name) = line.split_once('\t').ok_or(INVALID)?;
            if name == "HEAD" {
                if let Some(branch) = value.strip_prefix("ref: refs/heads/") {
                    if layout.default.replace(branch.into()).is_some() {
                        return Err(INVALID.into());
                    }
                } else if head.replace(parse_oid(value.as_bytes())?).is_some() {
                    return Err(INVALID.into());
                }
                continue;
            }
            // ls-remote also advertises peeled annotated tags.
            let dest = if let Some(branch) = name.strip_prefix("refs/heads/") {
                format!("refs/remotes/origin/{branch}")
            } else if name.starts_with("refs/tags/") && !name.ends_with("^{}") {
                name.to_owned()
            } else {
                continue;
            };
            if layout
                .refs
                .insert(dest, parse_oid(value.as_bytes())?)
                .is_some()
            {
                return Err(INVALID.into());
            }
        }
        if let Some(default) = &layout.default {
            let tip = layout
                .refs
                .get(&format!("refs/remotes/origin/{default}"))
                .ok_or(INVALID)?
                .clone();
            if head.as_ref() != Some(&tip) {
                return Err(INVALID.into());
            }
            layout.refs.insert(format!("refs/heads/{default}"), tip);
        } else if head.is_some()
            || layout
                .refs
                .keys()
                .any(|name| name.starts_with("refs/remotes/"))
        {
            return Err("The origin does not advertise a default branch. Set the origin's HEAD to an existing branch and retry.".into());
        }
        Ok(layout)
    }

    fn needs_reftable(&self, destination: &Path) -> Result<bool, String> {
        let sensitive = crate::storage::names::case_sensitive(destination);
        let mut seen = BTreeSet::new();
        let mut names = Vec::new();
        for name in self.refs.keys() {
            // A file and its child cannot coexist even with reftable.
            for end in name.match_indices('/').map(|(i, _)| i).chain([name.len()]) {
                let part = &name[..end];
                if end < name.len() && self.refs.contains_key(part) {
                    return Err("The origin contains incompatible ref names. Reconcile the branch or tag namespace before cloning.".into());
                }
                if sensitive != Some(true) && seen.insert(part) {
                    if names.len() + part.len() + 1 > super::OUTPUT_LIMIT as usize {
                        return Err("The ref names exceed the collision inspection limit.".into());
                    }
                    names.extend_from_slice(part.as_bytes());
                    names.push(0);
                }
            }
        }
        let collision = ref_names_collide(&names)
            .map_err(|_| "Could not verify the spelling of the remote refs.")?;
        if collision && sensitive.is_none() {
            // An empty directory on some Linux filesystems has no existing
            // entry to inspect. Only probe inside this journal-owned stage.
            return probe_case_sensitive(destination)
                .map(|sensitive| !sensitive)
                .map_err(|_| "Could not verify ref names on this filesystem.".into());
        }
        Ok(collision)
    }

    fn alias_available(&self) -> bool {
        !self.refs.keys().any(|r| {
            r.strip_prefix("refs/remotes/origin/").is_some_and(|name| {
                name.split('/')
                    .next()
                    .is_some_and(|first| first.eq_ignore_ascii_case("HEAD"))
            })
        })
    }
}

impl Git {
    /// Bind a ready checkpoint to the branch and upstream layout actually
    /// verified in staging. Resume reads only local metadata.
    pub(crate) fn clone_layout_fingerprint(
        &self,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        let read = |args: &[&str]| self.inspect_clone_cancellable(bare, args, cancel);
        for bytes in [
            read(&["symbolic-ref", "--no-recurse", "HEAD"])?,
            read(&[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(symref)%00%(upstream)",
                "refs/heads/",
                "refs/remotes/",
                "refs/tags/",
            ])?,
            read(&[
                "config",
                "--local",
                "--no-includes",
                "--null",
                "--get-regexp",
                r"^(remote\.origin\.fetch|branch\..*\.(remote|merge))$",
            ])?,
        ] {
            digest.update((bytes.len() as u64).to_le_bytes());
            digest.update(bytes);
        }
        Ok(crate::recovery_operation::digest_hex(&digest.finalize()))
    }

    /// Only called for a fresh, journal-owned stage. Never rewrite existing
    /// clones, including older records already marked ready for publication.
    pub(super) fn clone_default_branch(
        &self,
        source: &str,
        destination: &Path,
        cancel: &AtomicBool,
        failure: &str,
        transport: impl Fn() -> Result<Command, String>,
    ) -> Result<(), String> {
        const CHANGED: &str =
            "The clone staging directory moved or changed. Review the interrupted clone.";
        let stage = crate::storage::open_directory(destination).map_err(|_| CHANGED)?;
        let check_stage = || stage.verify_location().map_err(|_| CHANGED);
        let mut list = transport()?;
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        list.arg(format!("--git-dir={null}")).args([
            "ls-remote",
            "--symref",
            "--",
            source,
            "HEAD",
            "refs/heads/*",
            "refs/tags/*",
        ]);
        let output = Self::read_command_output_cancellable(list, "ls-remote", cancel)?;
        if !output.status.success() {
            return Err(failure.into());
        }
        let layout = Layout::advertised(&output.stdout)?;
        check_stage()?;
        let reftable = layout.needs_reftable(destination)?;
        let dir = git_path(destination)?;
        let mut clone = transport()?;
        // Keep the default selected by Git, including the unborn HEAD of an
        // empty remote. Fetch all tags together after the initial bootstrap.
        clone.args([
            "clone",
            "--bare",
            "--no-local",
            "--single-branch",
            "--no-tags",
            "--no-recurse-submodules",
            "--origin=origin",
            "--template=",
            "-c",
            "core.logAllRefUpdates=true",
            "-c",
            "push.default=simple",
            "-c",
            &format!("remote.origin.fetch={FETCH_HEADS}"),
        ]);
        if reftable {
            clone.arg("--ref-format=reftable");
        }
        clone.args(["--", source, &dir]).stdout(Stdio::null());
        let hint = if reftable {
            "The origin contains case collisions. Cloning requires Git with reftable support and access to this repository"
        } else {
            failure
        };
        check_stage()?;
        run_clone_with_hint(clone, cancel, CLONE_TIMEOUT, hint)?;
        check_stage()?;
        self.require_repo_root_cancellable(destination, true, cancel)?;
        if reftable
            && self
                .inspect_clone_cancellable(
                    destination,
                    &["rev-parse", "--show-ref-format"],
                    cancel,
                )?
                .trim_ascii_end()
                != b"reftable"
        {
            return Err(hint.into());
        }
        let bound = format!("--git-dir={dir}");
        let write = |args: &[&str]| {
            check_stage()?;
            let mut cmd = self.isolated_command();
            cmd.arg(&bound).args(args).stdout(Stdio::null());
            run_clone_with_hint(
                cmd,
                cancel,
                CLONE_TIMEOUT,
                "Git could not configure the staged bare repository",
            )
        };
        write(&[
            "config",
            "--local",
            "--unset-all",
            "remote.origin.tagOpt",
            "^--no-tags$",
        ])?;
        let mut fetch = transport()?;
        fetch
            .arg(&bound)
            .args([
                "fetch",
                "--atomic",
                "--no-auto-maintenance",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--tags",
                "--refmap=",
                "--",
                source,
                FETCH_HEADS,
            ])
            .stdout(Stdio::null());
        check_stage()?;
        if !self.managed_origin_matches_at(&stage, source, cancel)? {
            return Err(CHANGED.into());
        }
        run_clone_with_hint(fetch, cancel, CLONE_TIMEOUT, failure)?;
        check_stage()?;
        // A successful fetch alone does not prove that the files backend
        // materialized both names of a case-only pair.
        let read = |args: &[&str]| self.inspect_clone_cancellable(destination, args, cancel);
        let refs = read(&[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(symref)",
            "refs/heads/",
            "refs/remotes/",
            "refs/tags/",
        ])?;
        let mut actual = BTreeMap::new();
        for line in std::str::from_utf8(&refs).map_err(|_| INVALID)?.lines() {
            let mut fields = line.split('\0');
            let name = fields.next().ok_or(INVALID)?;
            let oid = fields.next().ok_or(INVALID)?;
            if fields.next() != Some("") || actual.insert(name.to_owned(), oid.to_owned()).is_some()
            {
                return Err(MOVED.into());
            }
        }
        if actual != layout.refs {
            return Err(MOVED.into());
        }
        if let Some(branch) = &layout.default {
            let target = format!("refs/heads/{branch}");
            if read(&["symbolic-ref", "HEAD"])?.trim_ascii_end() != target.as_bytes() {
                return Err(MOVED.into());
            }
            write(&[
                "config",
                "--local",
                &format!("branch.{branch}.remote"),
                "origin",
            ])?;
            write(&[
                "config",
                "--local",
                &format!("branch.{branch}.merge"),
                &target,
            ])?;
            let tracking = format!("refs/remotes/origin/{branch}");
            if layout.alias_available() {
                write(&["symbolic-ref", "refs/remotes/origin/HEAD", &tracking])?;
            }
            if read(&["for-each-ref", "--format=%(upstream)", "refs/heads/"])?.trim_ascii_end()
                != tracking.as_bytes()
            {
                return Err(MOVED.into());
            }
        }
        Ok(())
    }
}
