//! Iceberg REST catalogs the user added, as the app saves them in `session.json`.
//! Their credentials live in the secret store under [`secret_key`].

use std::path::Path;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::AgentAccess;

const SESSION_FILE: &str = "session.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCatalog {
    pub name: String,
    pub uri: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub warehouse: String,
    /// Whether `querent-cli` may read the catalog for an agent; off unless the user ticks it.
    #[serde(default, skip_serializing_if = "AgentAccess::is_off")]
    pub agent_access: AgentAccess,
}

/// The key a catalog's credential is stored under.
#[must_use]
pub fn secret_key(catalog: &str) -> String {
    format!("iceberg-catalog:{catalog}")
}

#[derive(Deserialize)]
struct CatalogsOnly {
    #[serde(default)]
    iceberg_catalogs: Vec<SavedCatalog>,
}

/// The saved catalogs, read from the session file without changing it.
pub fn read(config_dir: &Path) -> anyhow::Result<Vec<SavedCatalog>> {
    let path = config_dir.join(SESSION_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let session: CatalogsOnly =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(session.iceberg_catalogs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_catalogs_from_a_session_and_keeps_agent_access_off_by_default() {
        let folder = std::env::temp_dir().join(format!("querent-iceberg-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(read(&folder).unwrap(), Vec::new());
        std::fs::write(
            folder.join(SESSION_FILE),
            r#"{"tabs":[],"active":0,"iceberg_catalogs":[
                {"name":"lake","uri":"http://localhost:8181"},
                {"name":"agents","uri":"http://x","warehouse":"w","agent_access":"read_only"}]}"#,
        )
        .unwrap();
        let catalogs = read(&folder).unwrap();
        std::fs::remove_dir_all(&folder).ok();
        assert_eq!(catalogs[0].agent_access, AgentAccess::Off);
        assert_eq!(catalogs[1].agent_access, AgentAccess::ReadOnly);
        assert_eq!(catalogs[1].warehouse, "w");
        let written = serde_json::to_string(&catalogs[0]).unwrap();
        assert!(!written.contains("agent_access"));
    }
}
