//! Saved connections in `<config dir>/connections.toml`; secrets go to [`crate::secrets`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use sql_db::{ConnectionConfig, ConnectionSettings, ConnectionStringError, Dialect};

use crate::files::{replace_owner_only, set_aside};
use crate::secrets;

const CONNECTIONS_FILE: &str = "connections.toml";

/// How careful to be on a connection; tabs on a production one say so.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    #[default]
    Normal,
    Production,
}

impl Environment {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes a reference"
    )]
    fn is_normal(&self) -> bool {
        *self == Self::Normal
    }
}

/// Whether tabs on a connection may send statements that change data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    #[default]
    ReadWrite,
    ReadOnly,
}

impl Access {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes a reference"
    )]
    fn is_read_write(&self) -> bool {
        *self == Self::ReadWrite
    }
}

/// Whether `querent-cli` may run queries on a connection for an agent. Off
/// unless the user turns it on; an agent only ever reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentAccess {
    #[default]
    Off,
    ReadOnly,
}

impl AgentAccess {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes a reference"
    )]
    pub(crate) fn is_off(&self) -> bool {
        *self == Self::Off
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedConnection {
    pub name: String,
    /// The sidebar section it sits in; a group is only the connections naming it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Environment::is_normal")]
    pub environment: Environment,
    #[serde(default, skip_serializing_if = "Access::is_read_write")]
    pub access: Access,
    #[serde(default, skip_serializing_if = "AgentAccess::is_off")]
    pub agent_access: AgentAccess,
    pub settings: ConnectionSettings,
}

impl SavedConnection {
    pub fn config(&self) -> Result<ConnectionConfig, ConnectionStringError> {
        self.settings.config()
    }

    #[must_use]
    pub fn dialect(&self) -> Dialect {
        self.settings.driver.dialect()
    }

    /// Fills an empty secret from the secret store; returns the stored secret it used.
    /// Blocks on the keychain.
    pub fn load_secret(&mut self) -> Option<String> {
        let secret = self.settings.authentication.secret_mut()?;
        if !secret.is_empty() {
            return None;
        }
        let stored = secrets::get(&secret_key(&self.name))?;
        secret.clone_from(&stored);
        Some(stored)
    }

    /// Whether the file holds this connection's secret in plain text, as versions before the keychain did.
    #[must_use]
    pub fn has_inline_secret(&self) -> bool {
        self.settings
            .authentication
            .secret()
            .is_some_and(|secret| !secret.is_empty())
    }
}

#[derive(Default, Serialize, Deserialize)]
struct ConnectionsFile {
    #[serde(default, rename = "connection")]
    connections: Vec<StoredConnection>,
}

/// A saved entry as the file holds it. Versions before 0.0.11 saved a
/// connection string instead of `settings`; one this version cannot read is
/// kept as is so a save does not delete it.
/// No `Debug`: `connection_string` may hold a password in plain text.
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredConnection {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(default, skip_serializing_if = "Environment::is_normal")]
    environment: Environment,
    #[serde(default, skip_serializing_if = "Access::is_read_write")]
    access: Access,
    #[serde(default, skip_serializing_if = "AgentAccess::is_off")]
    agent_access: AgentAccess,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection_string: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<ConnectionSettings>,
}

impl StoredConnection {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// An entry that cannot be converted comes back unchanged, to be written back as is.
    #[expect(
        clippy::result_large_err,
        reason = "called once per saved connection at startup"
    )]
    fn into_saved(self) -> Result<SavedConnection, Self> {
        let settings = match (&self.settings, &self.connection_string) {
            (Some(settings), _) => settings.clone(),
            (None, Some(text)) => match ConnectionSettings::from_connection_string(text) {
                Ok(settings) => settings,
                Err(error) => {
                    tracing::warn!(name = %self.name, %error, "keeping a saved connection whose string no longer parses");
                    return Err(self);
                }
            },
            (None, None) => return Err(self),
        };
        Ok(SavedConnection {
            name: self.name,
            group: group_name(self.group.as_deref()),
            environment: self.environment,
            access: self.access,
            agent_access: self.agent_access,
            settings,
        })
    }
}

impl From<SavedConnection> for StoredConnection {
    fn from(saved: SavedConnection) -> Self {
        Self {
            name: saved.name,
            group: group_name(saved.group.as_deref()),
            environment: saved.environment,
            access: saved.access,
            agent_access: saved.agent_access,
            connection_string: None,
            settings: Some(saved.settings),
        }
    }
}

/// `name` trimmed, or `None` when nothing is left: an empty group is no group.
#[must_use]
pub fn group_name(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// The groups the connections name, each once, sorted without regard to case.
#[must_use]
pub fn group_names(connections: &[SavedConnection]) -> Vec<String> {
    let mut names: Vec<String> = connections
        .iter()
        .filter_map(|connection| connection.group.clone())
        .collect();
    names.sort_by(|left, right| by_name(left, right));
    names.dedup();
    names
}

/// Case-insensitive, then exact, so `dev` and `Dev` stay apart but sit together.
#[must_use]
pub fn by_name(left: &str, right: &str) -> std::cmp::Ordering {
    left.to_lowercase()
        .cmp(&right.to_lowercase())
        .then(left.cmp(right))
}

/// The key a connection's secret is stored under.
#[must_use]
pub fn secret_key(name: &str) -> String {
    format!("connection:{name}")
}

#[must_use]
pub fn file_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CONNECTIONS_FILE)
}

/// One save of every connection, for [`spawn_writer`].
pub struct Persist {
    /// Secrets to store (`Some`) or delete (`None`), by connection name.
    pub secret_changes: Vec<(String, Option<String>)>,
    pub connections: Vec<SavedConnection>,
    /// Entries this version cannot read, written back unchanged.
    pub unreadable: Vec<StoredConnection>,
}

/// A thread that saves in the order it is sent saves, so an older one never lands last.
pub fn spawn_writer(path: PathBuf) -> Option<std::sync::mpsc::Sender<Persist>> {
    let (sender, jobs) = std::sync::mpsc::channel::<Persist>();
    let spawned = std::thread::Builder::new()
        .name("connections".to_owned())
        .spawn(move || {
            // Names whose secret could not be stored elsewhere stay in the file.
            let mut kept_inline = HashSet::new();
            for job in jobs {
                for (name, secret) in &job.secret_changes {
                    match secrets::set(&secret_key(name), secret.as_deref()) {
                        Ok(()) => {
                            kept_inline.remove(name);
                        }
                        Err(error) => {
                            tracing::warn!(%error, connection = %name, "keeping a secret in connections.toml");
                            kept_inline.insert(name.clone());
                        }
                    }
                }
                let mut file = ConnectionsFile {
                    connections: job
                        .connections
                        .into_iter()
                        .map(StoredConnection::from)
                        .chain(job.unreadable)
                        .collect(),
                };
                for entry in &mut file.connections {
                    if kept_inline.contains(&entry.name) {
                        continue;
                    }
                    if let Some(secret) = entry
                        .settings
                        .as_mut()
                        .and_then(|settings| settings.authentication.secret_mut())
                    {
                        secret.clear();
                    }
                }
                if let Err(error) = write(&path, &file) {
                    tracing::warn!(%error, "could not save connections");
                }
            }
        });
    match spawned {
        Ok(_) => Some(sender),
        Err(error) => {
            tracing::warn!(%error, "connections will not be saved");
            None
        }
    }
}

/// `None` when the file exists but cannot be read, so nothing may be saved over it.
/// A file that does not parse is set aside as `connections.toml.bad` first.
#[must_use]
pub fn load(path: &Path) -> Option<(Vec<SavedConnection>, Vec<StoredConnection>)> {
    match std::fs::read_to_string(path) {
        Ok(text) => match toml::from_str::<ConnectionsFile>(&text) {
            Ok(file) => Some(split(file.connections)),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "invalid connections file");
                set_aside(path).then(Default::default)
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Default::default()),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot read connections file; connections will not be saved");
            None
        }
    }
}

/// The connections the file holds, without their secrets and without
/// changing anything on disk, for a reader that is not the app.
pub fn read(path: &Path) -> anyhow::Result<Vec<SavedConnection>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let file: ConnectionsFile =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(split(file.connections).0)
}

fn split(stored: Vec<StoredConnection>) -> (Vec<SavedConnection>, Vec<StoredConnection>) {
    let mut saved = Vec::new();
    let mut unreadable = Vec::new();
    for entry in stored {
        match entry.into_saved() {
            Ok(connection) => saved.push(connection),
            Err(entry) => unreadable.push(entry),
        }
    }
    (saved, unreadable)
}

fn write(path: &Path, file: &ConnectionsFile) -> anyhow::Result<()> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)
            .with_context(|| format!("creating {}", directory.display()))?;
    }
    let text = toml::to_string_pretty(file)?;
    replace_owner_only(path, text.as_bytes()).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use sql_db::{Authentication, DriverKind};

    use super::*;

    #[test]
    fn file_round_trips() {
        let saved = SavedConnection {
            name: "BI warehouse".to_owned(),
            group: None,
            environment: Environment::Production,
            access: Access::ReadOnly,
            agent_access: AgentAccess::ReadOnly,
            settings: ConnectionSettings {
                server: "h".to_owned(),
                database: "a;b".to_owned(),
                authentication: Authentication::Password {
                    user: "sa".to_owned(),
                    password: "pw".to_owned(),
                },
                ..ConnectionSettings::new(DriverKind::SqlServer)
            },
        };
        let file = ConnectionsFile {
            connections: vec![StoredConnection::from(saved.clone())],
        };
        let text = toml::to_string_pretty(&file).unwrap();
        assert!(text.contains("[[connection]]"));
        assert!(text.contains("environment = \"production\""));
        assert!(text.contains("\naccess = \"read_only\""));
        assert!(text.contains("agent_access = \"read_only\""));
        assert!(!text.contains("group"));
        let parsed: ConnectionsFile = toml::from_str(&text).unwrap();
        let (loaded, unreadable) = split(parsed.connections);
        assert_eq!(loaded, vec![saved]);
        assert!(unreadable.is_empty());
    }

    #[test]
    fn a_group_survives_a_save_and_a_file_without_one_still_loads() {
        let text = r#"
[[connection]]
name = "Orders"
group = "  Prod "

[connection.settings]
driver = "sqlite"
server = "/tmp/orders.db"

[connection.settings.authentication]
method = "none"

[[connection]]
name = "Scratch"
group = ""

[connection.settings]
driver = "sqlite"
server = "/tmp/scratch.db"

[connection.settings.authentication]
method = "none"

[[connection]]
name = "Old"
group = "Prod"
connection_string = "Server=h;Authentication=ActiveDirectoryPassword"
"#;
        let parsed: ConnectionsFile = toml::from_str(text).unwrap();
        let (saved, unreadable) = split(parsed.connections);
        assert_eq!(saved[0].group.as_deref(), Some("Prod"));
        assert_eq!(saved[1].group, None);
        assert_eq!(group_names(&saved), ["Prod"]);
        let written = toml::to_string_pretty(&ConnectionsFile {
            connections: saved
                .iter()
                .cloned()
                .map(StoredConnection::from)
                .chain(unreadable)
                .collect(),
        })
        .unwrap();
        assert_eq!(written.matches("group = \"Prod\"").count(), 2);
        let (again, kept) = split(
            toml::from_str::<ConnectionsFile>(&written)
                .unwrap()
                .connections,
        );
        assert_eq!(again, saved);
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn reads_connection_strings_from_older_versions() {
        let text = r#"
[[connection]]
name = "Fabric"
connection_string = "Server=x.datawarehouse.fabric.microsoft.com;Database=analytics"
"#;
        let parsed: ConnectionsFile = toml::from_str(text).unwrap();
        let (saved, _) = split(parsed.connections);
        assert_eq!(saved[0].settings.driver, DriverKind::Fabric);
        assert_eq!(saved[0].environment, Environment::Normal);
        assert_eq!(saved[0].access, Access::ReadWrite);
        assert_eq!(saved[0].agent_access, AgentAccess::Off);
        assert_eq!(saved[0].settings.database, "analytics");
    }

    #[test]
    fn a_file_that_does_not_parse_is_set_aside_not_overwritten() {
        let directory =
            std::env::temp_dir().join(format!("querent-connections-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join(CONNECTIONS_FILE);
        std::fs::write(&path, "[[connection]]\nname = \"Fabric\"\n[").unwrap();
        let (saved, unreadable) = load(&path).unwrap();
        assert!(saved.is_empty() && unreadable.is_empty());
        write(&path, &ConnectionsFile::default()).unwrap();
        // A second bad file must not replace the first copy.
        std::fs::write(&path, "second [").unwrap();
        assert!(load(&path).is_some());
        let kept = std::fs::read_to_string(directory.join("connections.toml.bad")).unwrap();
        let second = std::fs::read_to_string(directory.join("connections.toml.bad.1")).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(kept.contains("Fabric"));
        assert!(second.contains("second"));
    }

    #[test]
    fn reading_for_the_command_line_changes_nothing_on_disk() {
        let directory = std::env::temp_dir().join(format!("querent-read-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = file_path(&directory);
        assert_eq!(read(&path).unwrap(), Vec::new());
        std::fs::write(&path, "[[connection]]\nname = \"Fabric\"\n[").unwrap();
        assert!(read(&path).is_err());
        let left = std::fs::read_to_string(&path).unwrap();
        let set_aside = directory.join("connections.toml.bad").exists();
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(left.contains("Fabric"));
        assert!(!set_aside);
    }

    #[test]
    fn keeps_strings_it_cannot_read() {
        let text = r#"
[[connection]]
name = "Old"
connection_string = "Server=h;Authentication=ActiveDirectoryPassword"
"#;
        let parsed: ConnectionsFile = toml::from_str(text).unwrap();
        let (saved, unreadable) = split(parsed.connections);
        assert_eq!(saved, Vec::new());
        let rewritten = toml::to_string(&ConnectionsFile {
            connections: unreadable,
        })
        .unwrap();
        assert!(rewritten.contains("Authentication=ActiveDirectoryPassword"));
    }
}
