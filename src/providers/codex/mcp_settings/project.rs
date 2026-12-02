use super::{McpConnection, McpServer, McpWriteOutcome, config_conflict};
use crate::providers::{
    probe::open_codex_probe,
    rpc::{Rpc, protocol},
};
use crate::{AgentOutput, Error, Provider, ProviderInstance, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, TableLike};

pub struct EffectiveMcpSettings {
    pub servers: Vec<EffectiveMcpServer>,
    pub project: McpProjectTarget,
    /// Opaque snapshot for this provider instance and working directory.
    pub revision: String,
}

pub struct EffectiveMcpServer {
    pub server: McpServer,
    /// None when Codex supplies the default or does not report a source.
    pub enabled_origin: Option<McpConfigOrigin>,
    /// Source of the executable or URL.
    pub connection_origin: Option<McpConfigOrigin>,
    /// Source of the stdio argument list when Codex reports it.
    pub args_origin: Option<McpConfigOrigin>,
    /// Explicit setting in the selected checkout's active root project layer.
    pub project_enabled: Option<bool>,
}

pub struct McpConfigOrigin {
    /// Codex layer kind, such as user, project, sessionFlags, or system.
    pub layer: String,
    pub file: Option<PathBuf>,
    pub profile: Option<String>,
}

pub struct McpProjectTarget {
    pub file: PathBuf,
    pub availability: McpProjectAvailability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpProjectAvailability {
    Active,
    /// Codex reports a project layer only once its directory exists. A write
    /// can create the directory and ask Codex to verify trust before saving.
    MissingDirectory,
    /// The root layer is unavailable, disabled by Codex, or symlinked.
    Inactive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectMcpEdit {
    Inherit,
    Enable,
    Disable,
}

impl ProjectMcpEdit {
    fn enabled(self) -> Option<bool> {
        match self {
            Self::Inherit => None,
            Self::Enable => Some(true),
            Self::Disable => Some(false),
        }
    }
}

impl McpConfigOrigin {
    fn from_layer(name: &Value) -> Option<Self> {
        Some(Self {
            layer: name["type"].as_str()?.into(),
            file: name["file"].as_str().map(PathBuf::from).or_else(|| {
                name["dotCodexFolder"]
                    .as_str()
                    .map(|path| Path::new(path).join("config.toml"))
            }),
            profile: name["profile"].as_str().map(str::to_owned),
        })
    }
}

fn project_dir(cwd: &Path) -> PathBuf {
    let root = crate::worktree::git(cwd, &["rev-parse", "--show-toplevel"])
        .ok()
        .and_then(|root| Path::new(&root).canonicalize().ok());
    root.as_deref().unwrap_or(cwd).join(".codex")
}

struct ProjectFile {
    availability: McpProjectAvailability,
    bytes: Option<Vec<u8>>,
}

fn project_file(dir: &Path) -> Result<ProjectFile> {
    let inactive = ProjectFile {
        availability: McpProjectAvailability::Inactive,
        bytes: None,
    };
    match fs::symlink_metadata(dir) {
        Ok(meta) if !meta.is_dir() => return Ok(inactive),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ProjectFile {
                availability: McpProjectAvailability::MissingDirectory,
                bytes: None,
            });
        }
        Err(error) => return Err(error.into()),
    }
    let file = dir.join("config.toml");
    let bytes = match fs::symlink_metadata(&file) {
        Ok(meta) if meta.is_file() => Some(fs::read(file)?),
        Ok(_) => return Ok(inactive),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    Ok(ProjectFile {
        availability: McpProjectAvailability::Active,
        bytes,
    })
}

async fn snapshot(
    rpc: &mut Rpc,
    id: u64,
    instance: &ProviderInstance,
    cwd: &Path,
    dir: &Path,
) -> Result<Option<(EffectiveMcpSettings, ProjectFile)>> {
    let local = project_file(dir)?;
    let response = rpc
        .request_frame(
            id,
            "config/read",
            json!({"cwd": cwd, "includeLayers": true}),
        )
        .await?;
    if response["error"]["code"] == -32601 {
        return Ok(None);
    }
    let after = project_file(dir)?;
    if local.availability != after.availability || local.bytes != after.bytes {
        return Err(config_conflict());
    }
    let result = &response["result"];
    let (Some(config), Some(origins), Some(layers)) = (
        result["config"].as_object(),
        result["origins"].as_object(),
        result["layers"].as_array(),
    ) else {
        return Err(protocol("Couldn’t read the effective Codex configuration."));
    };
    let project_layer = layers.iter().find(|layer| {
        layer["name"]["type"] == "project"
            && layer["name"]["dotCodexFolder"].as_str().map(Path::new) == Some(dir)
    });
    let active = project_layer.filter(|layer| layer["disabledReason"].is_null());
    let availability = match (local.availability, active) {
        (McpProjectAvailability::Active, None) => McpProjectAvailability::Inactive,
        (availability, _) => availability,
    };

    // Bind the revision to context, native layer versions and exact local bytes.
    // Creating an empty .codex directory can introduce an empty active layer.
    // Omit that layer so the pre-creation revision can verify the same snapshot.
    let versions: Vec<_> = layers
        .iter()
        .filter(|layer| {
            !(local.bytes.is_none()
                && active.is_some_and(|active| std::ptr::eq(*layer, active))
                && layer["config"]
                    .as_object()
                    .is_some_and(|config| config.is_empty()))
        })
        .map(|layer| json!([layer["name"], layer["version"], layer["disabledReason"]]))
        .collect();
    let mut digest = Sha256::new();
    digest.update(serde_json::to_vec(&json!([
        instance.id,
        cwd,
        dir,
        versions,
        config.get("mcp_servers"),
        origins
    ]))?);
    if let Some(bytes) = &local.bytes {
        digest.update([0]);
        digest.update(bytes);
    }
    let revision = format!("{:x}", digest.finalize());

    let servers = config
        .get("mcp_servers")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, value)| value.is_object())
        .map(|(name, value)| {
            // Codex origin keys are flattened and use the literal server name.
            let origin = |field| {
                origins
                    .get(&format!("mcp_servers.{name}.{field}"))
                    .and_then(|entry| McpConfigOrigin::from_layer(&entry["name"]))
            };
            let server = McpServer::from_config(name, value);
            let connection_origin = match &server.connection {
                Some(McpConnection::Stdio { .. }) => origin("command"),
                Some(McpConnection::Http { .. }) => origin("url"),
                None => None,
            };
            EffectiveMcpServer {
                server,
                enabled_origin: origin("enabled"),
                connection_origin,
                args_origin: origin("args").or_else(|| origin("args.0")),
                project_enabled: active
                    .filter(|_| availability == McpProjectAvailability::Active)
                    .and_then(|layer| layer["config"]["mcp_servers"][name]["enabled"].as_bool()),
            }
        })
        .collect();

    Ok(Some((
        EffectiveMcpSettings {
            servers,
            project: McpProjectTarget {
                file: dir.join("config.toml"),
                availability,
            },
            revision,
        },
        local,
    )))
}

pub(crate) async fn read_effective(
    instance: &ProviderInstance,
    output: &AgentOutput,
    cwd: &Path,
) -> Result<Option<EffectiveMcpSettings>> {
    if instance.driver != Provider::Codex {
        return Ok(None);
    }
    let dir = project_dir(cwd);
    let (mut rpc, _) = open_codex_probe(instance, output, cwd).await?;
    let result = snapshot(&mut rpc, 2, instance, cwd, &dir).await?;
    rpc.finish(Ok(())).await?;
    Ok(result.map(|(settings, _)| settings))
}

pub(crate) async fn write_project(
    instance: &ProviderInstance,
    output: &AgentOutput,
    cwd: &Path,
    revision: &str,
    name: &str,
    edit: ProjectMcpEdit,
) -> Result<McpWriteOutcome> {
    if instance.driver != Provider::Codex || revision.is_empty() || name == output.name {
        return Err(Error::Invalid(
            "Invalid Codex project MCP settings edit.".into(),
        ));
    }
    let dir = project_dir(cwd);
    let (mut rpc, _) = open_codex_probe(instance, output, cwd).await?;
    let (initial, _) = snapshot(&mut rpc, 2, instance, cwd, &dir)
        .await?
        .ok_or_else(|| protocol("This Codex version does not expose effective MCP settings."))?;
    if initial.revision != revision {
        return Err(config_conflict());
    }
    let inactive =
        || protocol("Codex has not activated this checkout’s root project configuration.");
    if !initial
        .servers
        .iter()
        .any(|entry| entry.server.name == name)
    {
        return Err(Error::NotFound("Codex MCP server".into()));
    }
    let created = match initial.project.availability {
        McpProjectAvailability::Inactive => return Err(inactive()),
        McpProjectAvailability::MissingDirectory if edit == ProjectMcpEdit::Inherit => {
            rpc.finish(Ok(())).await?;
            return Ok(McpWriteOutcome::Saved);
        }
        McpProjectAvailability::MissingDirectory => {
            fs::create_dir(&dir).map_err(create_conflict)?;
            true
        }
        McpProjectAvailability::Active => false,
    };
    if project_file(&dir)?.availability != McpProjectAvailability::Active {
        return Err(config_conflict());
    }
    let lock = lock_project(&dir)?;
    let cleanup = created.then(|| RemoveOnDrop::Directory(dir.clone()));
    // On Unix, clean up a newly created empty directory before releasing
    // its lock. The other platform's lock file must be removed first.
    #[cfg(unix)]
    let (_lock, _cleanup) = (lock, cleanup);
    #[cfg(not(unix))]
    let (_cleanup, _lock) = (cleanup, lock);
    let (settings, local) = snapshot(&mut rpc, 3, instance, cwd, &dir)
        .await?
        .ok_or_else(inactive)?;
    if settings.project.availability != McpProjectAvailability::Active {
        return Err(inactive());
    }
    if settings.revision != revision {
        return Err(config_conflict());
    }
    let server = settings
        .servers
        .iter()
        .find(|entry| entry.server.name == name)
        .ok_or_else(|| Error::NotFound("Codex MCP server".into()))?;
    // A server defined only in a descendant's config has no transport at
    // the checkout root. A root-level enabled entry would break that config.
    if edit.enabled().is_some() && dir.parent() != Some(cwd) {
        let root = dir.parent().ok_or_else(inactive)?;
        let (root_settings, _) = snapshot(&mut rpc, 4, instance, root, &dir)
            .await?
            .ok_or_else(inactive)?;
        if root_settings.project.availability != McpProjectAvailability::Active {
            return Err(inactive());
        }
        if !root_settings
            .servers
            .iter()
            .any(|entry| entry.server.name == name)
        {
            return Err(Error::NotFound(
                "Codex MCP server at the checkout root".into(),
            ));
        }
    }
    if server.project_enabled != edit.enabled() {
        write_enabled(
            &dir,
            &settings.project.file,
            local.bytes.as_deref(),
            name,
            edit.enabled(),
        )?;
    }

    // A native re-read reports the winner even when a closer directory or
    // higher layer overrides the value we just saved.
    let outcome = if let Some(enabled) = edit.enabled() {
        let (updated, _) = snapshot(&mut rpc, 5, instance, cwd, &dir)
            .await?
            .ok_or_else(|| protocol("Couldn’t verify the saved Codex project configuration."))?;
        if updated.servers.iter().any(|entry| {
            entry.server.name == name
                && entry.server.enabled == enabled
                && entry
                    .enabled_origin
                    .as_ref()
                    .and_then(|origin| origin.file.as_ref())
                    == Some(&settings.project.file)
        }) {
            McpWriteOutcome::Saved
        } else {
            McpWriteOutcome::Overridden
        }
    } else {
        McpWriteOutcome::Saved
    };
    rpc.finish(Ok(())).await?;
    Ok(outcome)
}

// Lock the directory itself on Unix so atomic file replacement keeps the
// lock valid, and process exit releases it without leaving a lock file.
#[cfg(unix)]
fn lock_project(dir: &Path) -> Result<fs::File> {
    let directory = fs::File::open(dir)?;
    directory.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => config_conflict(),
        fs::TryLockError::Error(error) => error.into(),
    })?;
    Ok(directory)
}

#[cfg(not(unix))]
fn lock_project(dir: &Path) -> Result<RemoveOnDrop> {
    let path = dir.join(".huggler-mcp-settings.lock");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(create_conflict)?;
    Ok(RemoveOnDrop::File(path))
}

fn create_conflict(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::AlreadyExists {
        config_conflict()
    } else {
        error.into()
    }
}

enum RemoveOnDrop {
    Directory(PathBuf),
    #[cfg(not(unix))]
    File(PathBuf),
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        match self {
            Self::Directory(path) => {
                let _ = fs::remove_dir(path);
            }
            #[cfg(not(unix))]
            Self::File(path) => {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn write_enabled(
    dir: &Path,
    file: &Path,
    original: Option<&[u8]>,
    name: &str,
    enabled: Option<bool>,
) -> Result<()> {
    let invalid = || protocol("Couldn’t edit the Codex project MCP configuration.");
    let text = std::str::from_utf8(original.unwrap_or_default()).map_err(|_| invalid())?;
    let mut doc: DocumentMut = text.parse().map_err(|_| invalid())?;
    fn table<'a>(parent: &'a mut dyn TableLike, key: &str) -> Option<&'a mut dyn TableLike> {
        if !parent.contains_key(key) {
            parent.insert(key, Item::Table(toml_edit::Table::new()));
        }
        parent.get_mut(key)?.as_table_like_mut()
    }

    let servers = table(doc.as_table_mut(), "mcp_servers").ok_or_else(invalid)?;
    let server = table(servers, name).ok_or_else(invalid)?;
    if let Some(enabled) = enabled {
        if let Some(value) = server.get_mut("enabled").and_then(Item::as_value_mut) {
            let decor = value.decor().clone();
            *value = enabled.into();
            *value.decor_mut() = decor;
        } else {
            server.insert("enabled", toml_edit::value(enabled));
        }
    } else {
        server.remove("enabled");
        if server.is_empty() {
            servers.remove(name);
        }
    }

    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    if original.is_some() {
        staged
            .as_file()
            .set_permissions(fs::metadata(file)?.permissions())?;
    }
    staged.write_all(doc.to_string().as_bytes())?;
    staged.as_file().sync_all()?;
    let current = project_file(dir)?;
    if current.availability != McpProjectAvailability::Active
        || current.bytes.as_deref() != original
    {
        return Err(config_conflict());
    }
    if original.is_some() {
        staged.persist(file).map_err(|error| error.error)?;
    } else {
        staged
            .persist_noclobber(file)
            .map_err(|error| create_conflict(error.error))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn project_lock_is_released_when_the_descriptor_closes() {
        let dir = tempfile::tempdir().unwrap();
        let lock = lock_project(dir.path()).unwrap();
        assert!(matches!(lock_project(dir.path()), Err(Error::Provider(_))));
        drop(lock);
        assert!(lock_project(dir.path()).is_ok());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn project_edit_preserves_inline_connections_and_other_tables() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let original = concat!(
            "# MCP connections\n",
            "mcp_servers = { 'a.b' = { url = 'https://example.org', enabled = true }, other = { command = 'echo' } }\n",
            "\n[features]\n",
            "apps = false # keep\n",
        );
        fs::write(&file, original).unwrap();
        write_enabled(
            dir.path(),
            &file,
            Some(original.as_bytes()),
            "a.b",
            Some(false),
        )
        .unwrap();
        let disabled = fs::read_to_string(&file).unwrap();
        assert_eq!(
            disabled,
            original.replace("enabled = true", "enabled = false")
        );
        write_enabled(dir.path(), &file, Some(disabled.as_bytes()), "a.b", None).unwrap();
        let inherited = fs::read_to_string(&file).unwrap();
        assert_eq!(inherited, original.replace(", enabled = true ", ""));
    }
}
