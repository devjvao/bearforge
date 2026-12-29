use super::{
    Git,
    local_clone::{CLONE_TIMEOUT, git_path, run_clone_with_hint},
};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use std::{
    net::Ipv6Addr,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Transport {
    Https,
    Ssh,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct RemoteUrl {
    value: String,
    transport: Transport,
}

const INVALID_URL: &str = "Enter an HTTPS or SSH Git repository URL with a host and repository path. Omit passwords, tokens, query strings, and fragments.";

impl RemoteUrl {
    pub(crate) fn is_https(&self) -> bool {
        self.transport == Transport::Https
    }

    pub(crate) fn parse(input: &str) -> Result<Self, String> {
        if input.len() > 8192
            || input.chars().any(|c| c.is_whitespace() || c.is_control())
            || input.contains(['\\', '?', '#'])
        {
            return Err(INVALID_URL.into());
        }
        let (transport, authority, path, allows_port) =
            if let Some(location) = input.strip_prefix("https://") {
                let (authority, path) = location.split_once('/').ok_or(INVALID_URL)?;
                (Transport::Https, authority, path, true)
            } else if let Some(location) = input.strip_prefix("ssh://") {
                let (authority, path) = location.split_once('/').ok_or(INVALID_URL)?;
                (Transport::Ssh, authority, path, true)
            } else {
                // A bracketed IPv6 literal can contain colons before the SCP path separator.
                let colon = input
                    .find("]:")
                    .map(|i| i + 1)
                    .or_else(|| input.find(':'))
                    .ok_or(INVALID_URL)?;
                let (authority, suffix) = input.split_at(colon);
                let path = &suffix[1..];
                // Keep a Windows drive or a mistyped URI out of the SSH alias form.
                if authority.len() == 1
                    || (path.starts_with('/')
                        && matches!(authority, "http" | "https" | "ssh" | "file" | "git"))
                {
                    return Err(INVALID_URL.into());
                }
                if percent_decode_str(path).next() == Some(b'-') {
                    return Err(INVALID_URL.into());
                }
                (
                    Transport::Ssh,
                    authority,
                    path.strip_prefix('/').unwrap_or(path),
                    false,
                )
            };

        if !valid_authority(authority, transport, allows_port) || !valid_path(path) {
            return Err(INVALID_URL.into());
        }
        Ok(Self {
            value: input.to_owned(),
            transport,
        })
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.value
    }
}

impl TryFrom<String> for RemoteUrl {
    type Error = String;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<RemoteUrl> for String {
    fn from(url: RemoteUrl) -> Self {
        url.value
    }
}

fn valid_authority(authority: &str, transport: Transport, allows_port: bool) -> bool {
    let host_and_port = match authority.split_once('@') {
        Some((user, host)) if transport == Transport::Ssh && valid_name(user) => host,
        Some(_) => return false,
        None => authority,
    };
    let port = if let Some(address) = host_and_port.strip_prefix('[') {
        let Some((ip, rest)) = address.split_once(']') else {
            return false;
        };
        if ip.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        rest
    } else {
        let host = host_and_port.split(':').next().unwrap_or_default();
        let dns = host.strip_suffix('.').unwrap_or(host);
        if dns.len() > 253
            || !dns
                .split('.')
                .all(|s| s.len() <= 63 && valid_name(s) && !s.ends_with('-'))
        {
            return false;
        }
        &host_and_port[host.len()..]
    };
    port.is_empty()
        || (allows_port
            && port.strip_prefix(':').is_some_and(|p| {
                !p.is_empty()
                    && p.bytes().all(|b| b.is_ascii_digit())
                    && p.parse::<u16>().is_ok_and(|n| n != 0)
            }))
}

fn valid_name(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn valid_path(path: &str) -> bool {
    path.strip_suffix('/')
        .unwrap_or(path)
        .split('/')
        .all(|part| {
            let Ok(decoded) = percent_decode_str(part).decode_utf8() else {
                return false;
            };
            !decoded.is_empty()
                && decoded != "."
                && decoded != ".."
                && decoded.chars().all(|c| {
                    c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '~' | '@' | ' ')
                })
        })
}

// Constant arguments only. Git appends the reviewed host and remote command separately.
const OPENSSH: &str = "ssh -oBatchMode=yes -oStrictHostKeyChecking=yes -oUpdateHostKeys=no -oPreferredAuthentications=publickey -oClearAllForwardings=yes -oForwardAgent=no -oPermitLocalCommand=no";

impl Git {
    fn remote_command(
        &self,
        url: &RemoteUrl,
        scratch: &Path,
        cancel: &AtomicBool,
    ) -> Result<Command, String> {
        let parent = scratch
            .parent()
            .ok_or("Could not isolate the Git transfer.")?;
        let mut command = self.transport_command(url, scratch, cancel)?;
        command
            .current_dir(scratch)
            .env("GIT_CEILING_DIRECTORIES", git_path(parent)?);
        Ok(command)
    }

    pub(super) fn transport_command(
        &self,
        url: &RemoteUrl,
        isolated_home: &Path,
        cancel: &AtomicBool,
    ) -> Result<Command, String> {
        Self::check_read_cancel(cancel)?;
        let mut command = self.isolated_command();
        command
            .env_remove("SSH_ASKPASS")
            .env("SSH_ASKPASS_REQUIRE", "never")
            .env_remove("DISPLAY")
            .args(["-c", "credential.interactive=false"]);
        match url.transport {
            Transport::Https => {
                #[cfg(all(test, windows))]
                super::test_https_transport::trust_fixture(&mut command, url.as_str());
                // Git/libcurl can read .netrc without consulting a credential helper.
                // Isolate ambient credentials even when a connection is selected.
                command
                    .env("GIT_ALLOW_PROTOCOL", "https")
                    .env("HOME", isolated_home)
                    .env("USERPROFILE", isolated_home)
                    .env("CURL_HOME", isolated_home)
                    .env("XDG_CONFIG_HOME", isolated_home)
                    .env_remove("NETRC")
                    .env_remove("HOMEDRIVE")
                    .env_remove("HOMEPATH")
                    .env_remove("SSLKEYLOGFILE")
                    .args([
                        "-c",
                        "http.followRedirects=false",
                        "-c",
                        "http.sslVerify=true",
                        "-c",
                        "http.emptyAuth=false",
                    ]);
            }
            Transport::Ssh => {
                if self.1.is_some() {
                    return Err("A saved Git connection requires an HTTPS repository URL.".into());
                }
                command
                    .env("GIT_ALLOW_PROTOCOL", "ssh")
                    .env("GIT_SSH_COMMAND", OPENSSH)
                    .env("GIT_SSH_VARIANT", "ssh");
            }
        }
        if let Some((data, grant)) = &self.1 {
            let credential = crate::connections::ConnectionStore::new(data)
                .git_credentials_cancellable(grant, url.as_str(), cancel)?;
            set_authorization(&mut command, url, credential.authorization())?;
        }
        Ok(command)
    }

    pub(crate) fn clone_remote_bare(
        &self,
        url: &RemoteUrl,
        dest: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let scratch =
            tempfile::tempdir().map_err(|e| format!("Could not prepare the Git transfer: {e}"))?;
        let mut cmd = self.remote_command(url, scratch.path(), cancel)?;
        cmd.args([
            "clone",
            "--bare",
            "--no-recurse-submodules",
            "--origin=origin",
            "--template=",
            "--",
            url.as_str(),
            &git_path(dest)?,
        ])
        .stdout(Stdio::null());
        let failure = match url.transport {
            Transport::Https => {
                "Git could not complete the HTTPS clone. Check the repository URL, network connection, and account read access"
            }
            Transport::Ssh => {
                "Git could not clone over SSH. Check the URL, trusted host key, and access through your SSH key or agent"
            }
        };
        run_clone_with_hint(cmd, cancel, CLONE_TIMEOUT, failure)
    }

    pub(crate) fn verify_remote_bare(&self, bare: &Path, url: &RemoteUrl) -> Result<(), String> {
        self.verify_remote_bare_cancellable(bare, url, &AtomicBool::new(false))
    }

    pub(super) fn verify_remote_bare_cancellable(
        &self,
        bare: &Path,
        url: &RemoteUrl,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        if !self.is_bare_cancellable(bare, cancel)? {
            return Err("The staged repository is not a bare clone.".into());
        }
        self.require_repo_root_cancellable(bare, true, cancel)?;
        if self.clone_origin_cancellable(bare, cancel)? != url.as_str() {
            return Err("The clone origin differs from the reviewed remote URL.".into());
        }
        Ok(())
    }
}

// Git reads this setting from the environment of this transfer only. In
// particular, 'clone -c' would persist the header in the new repository.
fn set_authorization(cmd: &mut Command, url: &RemoteUrl, header: &str) -> Result<(), String> {
    let basic = header
        .strip_prefix("Basic ")
        .ok_or("Invalid Git credential.")?;
    if !url.is_https()
        || basic.is_empty()
        || !basic
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return Err("Invalid HTTPS Git credential.".into());
    }
    cmd.env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("http.{}.extraHeader", url.as_str()),
        )
        .env("GIT_CONFIG_VALUE_0", format!("Authorization: {header}"));
    Ok(())
}

pub(crate) fn verify_https_access(url: &str, authorization: &str) -> Result<(), String> {
    let url = RemoteUrl::parse(url)?;
    let git = Git::find().ok_or("Git is unavailable on PATH.")?;
    let mut cmd = git.transport_command(&url, &git.0, &AtomicBool::new(false))?;
    set_authorization(&mut cmd, &url, authorization)?;
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    cmd.arg(format!("--git-dir={null}"))
        .args(["ls-remote", "--", url.as_str(), "HEAD"]);
    if !Git::read_command_output(cmd, "ls-remote")?.status.success() {
        return Err("Git could not verify read access. Check the HTTPS URL and the token's repository read permission.".into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
