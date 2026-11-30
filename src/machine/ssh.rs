//! OpenSSH transport for the Huggler machine protocol.
use super::{Client, ClientError, Reply, Request};
use crate::{EnvironmentId, Error, Result};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tokio::process::{Child, Command};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub host: String,
    pub port: Option<u16>,
}

impl Target {
    pub fn validate(&self) -> Result<()> {
        let (user, host) = match self.host.split_once('@') {
            Some((user, host)) => (Some(user), host),
            None => (None, self.host.as_str()),
        };
        let name = |value: &str| {
            value
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        };
        if !user.is_none_or(name) || !(name(host) || host.parse::<std::net::Ipv6Addr>().is_ok()) {
            return Err(Error::Invalid(
                "Enter an SSH alias or a destination such as user@buildbox.".into(),
            ));
        }
        if self.port == Some(0) {
            return Err(Error::Invalid("Enter a port between 1 and 65535.".into()));
        }
        Ok(())
    }

    fn command(&self, config: Option<&Path>) -> Command {
        let mut ssh = Command::new("/usr/bin/ssh");
        if let Some(config) = config {
            ssh.arg("-F").arg(config);
        }
        ssh.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "PermitLocalCommand=no",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ForkAfterAuthentication=no",
            "-o",
            "ConnectTimeout=5",
            "-o",
            "ServerAliveInterval=3",
            "-o",
            "ServerAliveCountMax=2",
        ]);
        if let Some(port) = self.port {
            ssh.args(["-p", &port.to_string()]);
        }
        ssh.kill_on_drop(true)
            .stdin(Stdio::null())
            .env_remove("SSH_ASKPASS");
        ssh
    }
}

pub struct Connection {
    pub client: Client,
    pub environment: EnvironmentId,
    _ssh: Child,
    _directory: tempfile::TempDir,
}

impl Connection {
    /// Connect using the user's OpenSSH configuration and known hosts.
    pub async fn open(target: &Target, expected: Option<&EnvironmentId>) -> Result<Self> {
        Self::open_with_config(target, expected, None).await
    }

    /// Connect with an optional explicit OpenSSH configuration file.
    pub async fn open_with_config(
        target: &Target,
        expected: Option<&EnvironmentId>,
        config: Option<&Path>,
    ) -> Result<Self> {
        target.validate()?;
        let output = tokio::time::timeout(
            Duration::from_secs(12),
            target
                .command(config)
                .args([
                    "-o",
                    "ClearAllForwardings=yes",
                    "--",
                    &target.host,
                    "hugglerd socket-path",
                ])
                .output(),
        )
        .await
        .map_err(|_| {
            Error::Integration("SSH did not return the machine socket path in time.".into())
        })??;
        if !output.status.success() {
            return Err(Error::Integration(diagnostic(
                &output.stderr,
                "SSH could not find hugglerd on the remote PATH.",
            )));
        }
        // Read the machine-readable last line so a login banner cannot be mistaken for a path.
        let output = std::str::from_utf8(&output.stdout)
            .map_err(|_| Error::Integration("SSH returned non-UTF-8 output.".into()))?;
        let remote: String = serde_json::from_str(output.lines().last().unwrap_or(""))
            .map_err(|_| Error::Integration("hugglerd did not return a socket path.".into()))?;
        if !Path::new(&remote).is_absolute() || remote.contains([':', '\n', '\r', '\0']) {
            return Err(Error::Integration(
                "The machine socket path cannot be forwarded over SSH.".into(),
            ));
        }
        let directory = tempfile::Builder::new().prefix("hg-").tempdir_in("/tmp")?;
        let socket = directory.path().join("control.sock");
        let forward = format!("{}:{remote}", socket.display());
        let log_path = directory.path().join("ssh.log");
        let log = fs::File::create(&log_path)?;
        let mut ssh = target
            .command(config)
            .args([
                "-N",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "StreamLocalBindMask=0177",
                "-L",
                &forward,
                "--",
                &target.host,
            ])
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()?;
        let ready = async {
            let client = Client::new(&socket).map_err(client_error)?;
            loop {
                if ssh.try_wait()?.is_some() {
                    return Err(Error::Integration(diagnostic(
                        &fs::read(&log_path)?,
                        "SSH closed the connection.",
                    )));
                }
                if socket.exists() {
                    match client.request(Request::Identify).await {
                        Ok(Reply::Machine(machine)) => return Ok((client, machine.id)),
                        Ok(_) => {
                            return Err(Error::Integration(
                                "The machine returned an incompatible response.".into(),
                            ));
                        }
                        Err(ClientError::Connection(_)) => (),
                        Err(error) => return Err(client_error(error)),
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        let (client, environment) = tokio::time::timeout(Duration::from_secs(10), ready)
            .await
            .map_err(|_| {
                Error::Integration(diagnostic(
                    &fs::read(&log_path).unwrap_or_default(),
                    "Huggler did not respond. Check that hugglerd serve is running on the machine.",
                ))
            })??;
        if expected.is_some_and(|expected| expected != &environment) {
            return Err(Error::Integration(
                "This SSH target reaches a different Huggler environment.".into(),
            ));
        }
        Ok(Self {
            client: client.for_environment(environment.clone()),
            environment,
            _ssh: ssh,
            _directory: directory,
        })
    }
}

fn diagnostic(stderr: &[u8], fallback: &str) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        fallback.into()
    } else {
        detail.chars().take(500).collect()
    }
}

fn client_error(error: ClientError) -> Error {
    Error::Integration(error.to_string())
}
