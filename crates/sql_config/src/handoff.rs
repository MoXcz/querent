//! How `querent-cli open` reaches the running window: the window listens on a
//! loopback port and writes the port, with a random token, to an owner-only
//! file in the config folder. The command sends the token on one line, the
//! request as JSON on the next, and reads one JSON line back. The token keeps
//! out other users and web pages aiming at localhost.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const ENDPOINT_FILE: &str = "endpoint.json";

/// Where the running window listens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub port: u16,
    pub token: String,
}

/// What the command asks the window for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Request {
    Open(OpenRequest),
    /// What the window shows; `active` keeps only the tab in front.
    State {
        active: bool,
    },
}

/// SQL for a new tab and files to open. Paths are absolute: the window's
/// working folder is not the command's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRequest {
    pub sql: Option<String>,
    pub connection: Option<String>,
    pub database: Option<String>,
    pub run: bool,
    pub paths: Vec<PathBuf>,
}

#[must_use]
pub fn endpoint_path(config_dir: &Path) -> PathBuf {
    config_dir.join(ENDPOINT_FILE)
}

/// Publishes where this window listens, owner-only.
pub fn write_endpoint(config_dir: &Path, endpoint: &Endpoint) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(endpoint).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(config_dir)?;
    crate::files::replace_owner_only(&endpoint_path(config_dir), &bytes)
}

pub fn read_endpoint(config_dir: &Path) -> std::io::Result<Endpoint> {
    let bytes = std::fs::read(endpoint_path(config_dir))?;
    serde_json::from_slice(&bytes).map_err(std::io::Error::other)
}

/// Removes the file if it is still this window's; a later window may have replaced it.
pub fn remove_endpoint(config_dir: &Path, token: &str) {
    let ours = read_endpoint(config_dir).is_ok_and(|endpoint| tokens_match(&endpoint.token, token));
    if ours && let Err(error) = std::fs::remove_file(endpoint_path(config_dir)) {
        tracing::debug!(%error, "could not remove the endpoint file");
    }
}

/// Compares every byte, so the time taken does not tell how much matched.
#[must_use]
pub fn tokens_match(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .fold(0, |difference, (a, b)| difference | (a ^ b))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_endpoint_round_trips_and_only_its_owner_removes_it() {
        let folder = std::env::temp_dir().join(format!("querent_endpoint_{}", std::process::id()));
        let endpoint = Endpoint {
            port: 4100,
            token: "abc".into(),
        };
        write_endpoint(&folder, &endpoint).unwrap();
        assert_eq!(read_endpoint(&folder).unwrap(), endpoint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(endpoint_path(&folder))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        remove_endpoint(&folder, "abd");
        assert!(read_endpoint(&folder).is_ok());
        remove_endpoint(&folder, "abc");
        assert!(read_endpoint(&folder).is_err());
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn requests_read_as_tagged_json() {
        let request: Request = serde_json::from_str(r#"{"kind":"state","active":true}"#).unwrap();
        assert_eq!(request, Request::State { active: true });
        assert!(tokens_match("same", "same"));
        assert!(!tokens_match("same", "sane"));
        assert!(!tokens_match("same", "samey"));
    }
}
