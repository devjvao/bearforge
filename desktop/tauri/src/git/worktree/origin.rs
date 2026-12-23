use super::*;
use crate::git::local_clone::CLONE_TIMEOUT;

impl Git {
    pub(crate) fn origin_branch_tip(
        &self,
        origin: &str,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, String> {
        self.validate_add_branch_cancellable(branch, cancel)?;
        let wanted = format!("refs/heads/{branch}");
        let local = Path::new(origin);
        let unreachable = "Could not reach the configured origin. Check its location and access.";
        if local.is_absolute() {
            // Direct upload-pack advertises the same visible refs as a local
            // clone and accepts protected trust settings without a temp file.
            let entries = self.protected_directories(cancel)?;
            let common = self.validate_clone_source_with_trust(local, &entries, cancel);
            GitRead::preflight(cancel).check("rev-parse")?;
            let common = common.map_err(|_| unreachable)?;
            let mut cmd = self.isolated_command();
            for dir in Self::trusted_upload_paths(local, &entries, &common)? {
                cmd.arg("-c").arg(format!("safe.directory={dir}"));
            }
            cmd.args(["upload-pack", "--advertise-refs", "--", &git_path(local)?]);
            let bytes = Self::read_command_cancellable(cmd, "upload-pack", cancel);
            GitRead::preflight(cancel).check("upload-pack")?;
            return advertised_local_ref(&bytes.map_err(|_| unreachable)?, wanted.as_bytes());
        }
        let url = RemoteUrl::parse(origin)?;
        // A regular executable cannot contain .netrc or Git config files.
        // Review creates no temporary home or repository and does no fetch.
        let mut cmd = self.transport_command(&url, &self.0, cancel)?;
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        cmd.arg(format!("--git-dir={null}")).args([
            "ls-remote",
            "--exit-code",
            "--refs",
            "--",
            url.as_str(),
            &wanted,
        ]);
        let out = Self::read_command_output_cancellable(cmd, "ls-remote", cancel)?;
        if out.status.code() == Some(2) {
            return Ok(None);
        }
        if !out.status.success() {
            return Err(unreachable.into());
        }
        let mut tip = None;
        for line in out
            .stdout
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
        {
            let line = line.trim_ascii_end();
            let tab = line
                .iter()
                .position(|b| *b == b'\t')
                .ok_or("Invalid origin ref advertisement.")?;
            let (oid, name) = line.split_at(tab);
            if &name[1..] == wanted.as_bytes() {
                if tip.is_some() {
                    return Err("Origin advertised the branch more than once.".into());
                }
                tip = Some(parse_oid(oid)?);
            }
        }
        Ok(tip)
    }

    pub(super) fn fetch_add_commit(
        &self,
        bare: &Path,
        origin: &str,
        branch: &str,
        oid: &str,
        fetched: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        // Fetch outside the managed repository so its remotes, refspecs, URL
        // rewrites and credential/config overrides cannot redirect the transfer.
        // Use its object store, then pin only the verified OID under the lock.
        GitRead::preflight(cancel).check("fetch")?;
        let scratch = tempfile::tempdir().map_err(|_| "Could not prepare a private Git fetch.")?;
        let temp = scratch.path();
        let object_format =
            self.inspect_clone_cancellable(bare, &["rev-parse", "--show-object-format"], cancel)?;
        let format = match object_format.trim_ascii_end() {
            b"sha1" => "--object-format=sha1",
            b"sha256" => "--object-format=sha256",
            _ => return Err("Unsupported Git object format.".into()),
        };
        let mut init = self.isolated_command();
        init.args(["init", "--bare", "--quiet", "--template=", format, "--"])
            .arg(temp);
        Self::read_command_cancellable(init, "init", cancel)?;
        let local = Path::new(origin);
        let trust;
        let (mut cmd, source) = if local.is_absolute() {
            let entries = self.protected_directories(cancel)?;
            self.validate_clone_source_with_trust(local, &entries, cancel)?;
            trust = self.upload_trust_file(local, &entries, cancel)?;
            let mut cmd = self.isolated_command();
            cmd.env("GIT_ALLOW_PROTOCOL", "file");
            if let Some(file) = trust.as_ref() {
                cmd.env("GIT_CONFIG_GLOBAL", file.as_os_str());
            }
            (cmd, git_path(local)?)
        } else {
            let url = RemoteUrl::parse(origin)?;
            (
                self.transport_command(&url, temp, cancel)?,
                url.as_str().to_owned(),
            )
        };
        let objects = bare.join("objects");
        let store = crate::storage::open_directory(&objects)
            .map_err(|_| "The managed Git object store is unavailable.")?;
        cmd.arg("-C")
            .arg(temp)
            .env("GIT_OBJECT_DIRECTORY", git_path(&store.path)?)
            .args([
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-auto-maintenance",
                "--no-write-fetch-head",
                "--refmap=",
                "--",
                &source,
                &format!("refs/heads/{branch}:{fetched}"),
            ])
            .stdout(Stdio::null());
        run_clone_with_hint(
            cmd,
            cancel,
            CLONE_TIMEOUT,
            "Git could not fetch the reviewed branch from origin",
        )?;
        let mut check = self.isolated_command();
        check
            .arg("-C")
            .arg(temp)
            .env("GIT_OBJECT_DIRECTORY", git_path(&store.path)?)
            .args(["rev-parse", "--verify", &format!("{fetched}^{{commit}}")]);
        if Self::read_command_cancellable(check, "rev-parse", cancel)?.trim_ascii_end()
            != oid.as_bytes()
        {
            return Err("The origin branch moved during fetch. Review it again.".into());
        }
        Ok(())
    }
}

// upload-pack --advertise-refs emits protocol-v0 pkt-lines with capabilities
// after NUL in the first line. Parse lengths so ref bytes are never ambiguous.
fn advertised_local_ref(mut data: &[u8], wanted: &[u8]) -> Result<Option<String>, String> {
    let mut tip = None;
    let invalid = "Git returned an incomplete local origin advertisement.";
    loop {
        let (header, rest) = data.split_at_checked(4).ok_or(invalid)?;
        let length = usize::from_str_radix(std::str::from_utf8(header).map_err(|_| invalid)?, 16)
            .map_err(|_| invalid)?;
        if length == 0 {
            return if rest.is_empty() {
                Ok(tip)
            } else {
                Err(invalid.into())
            };
        }
        let (line, remaining) = rest
            .split_at_checked(length.checked_sub(4).ok_or(invalid)?)
            .ok_or(invalid)?;
        let reference = line
            .split(|b| *b == 0)
            .next()
            .unwrap_or_default()
            .trim_ascii_end();
        if let Some(i) = reference.iter().position(|b| *b == b' ')
            && &reference[i + 1..] == wanted
        {
            if tip.is_some() {
                return Err("Origin advertised the branch more than once.".into());
            }
            tip = Some(parse_oid(&reference[..i])?);
        }
        data = remaining;
    }
}
