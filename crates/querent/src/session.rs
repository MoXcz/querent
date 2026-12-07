//! Open tabs and their text in `<config dir>/session.json`, restored at start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use gpui_kit::App;
use serde::{Deserialize, Serialize};

use crate::settings;
use sql_config::files::replace_owner_only;

const SESSION_FILE: &str = "session.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
    /// Folders open in the sidebar, in the order they were opened.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<SavedFolder>,
    #[serde(default)]
    pub sidebar: SidebarView,
    #[serde(default)]
    pub sidebar_visibility: SidebarVisibility,
    /// The Querent version that wrote the session; a newer one shows its release notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_version: Option<String>,
    /// Per dbt project, the database previews read instead of the manifest's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dbt_databases: BTreeMap<PathBuf, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub iceberg_catalogs: Vec<SavedCatalog>,
    /// Connection groups shown closed in the database sidebar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collapsed_groups: Vec<String>,
}

/// An Iceberg REST catalog in the sidebar; its credential is in the keychain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCatalog {
    pub name: String,
    pub uri: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub warehouse: String,
}

/// What the sidebar shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarView {
    Files,
    Dbt,
    Iceberg,
    #[default]
    Database,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarVisibility {
    #[default]
    Shown,
    Hidden,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFolder {
    pub path: PathBuf,
    /// The connection last used for a file in this folder; new tabs from it start there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub database: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTab {
    pub connection: Option<String>,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub sql: String,
    /// The `.sql` file the tab was opened from or saved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    /// `sql` differs from what `file` held when the tab last read or wrote it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub modified: bool,
}

fn path(cx: &App) -> Option<PathBuf> {
    settings::config_dir(cx).map(|directory| directory.join(SESSION_FILE))
}

/// The last session, or `None` for a first start or an unreadable file.
pub fn load(cx: &App) -> Option<Session> {
    let path = path(cx)?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot read session file");
            return None;
        }
    };
    match serde_json::from_str::<Session>(&text) {
        Ok(session) if !session.tabs.is_empty() => Some(session),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "ignoring invalid session file");
            None
        }
    }
}

/// Hands out the order saves were asked for, so an older one never lands last.
static NEXT_SAVE: AtomicU64 = AtomicU64::new(1);
/// The latest save written; held while writing, so writes never overlap.
static WRITTEN_SAVE: Mutex<u64> = Mutex::new(0);

/// Writes in the background; owner-only, since queries can hold sensitive values.
pub fn save(session: &Session, cx: &App) {
    let Some(path) = path(cx) else {
        return;
    };
    let Ok(text) = serde_json::to_string_pretty(session) else {
        return;
    };
    let sequence = NEXT_SAVE.fetch_add(1, Ordering::Relaxed);
    cx.background_executor()
        .spawn(async move { write_in_order(sequence, &path, &text) })
        .detach();
}

/// Writes now, for app quit, when a background write might not finish.
pub fn save_now(session: &Session, cx: &App) {
    let (Some(path), Ok(text)) = (path(cx), serde_json::to_string_pretty(session)) else {
        return;
    };
    let sequence = NEXT_SAVE.fetch_add(1, Ordering::Relaxed);
    write_in_order(sequence, &path, &text);
}

/// Writes unless a later save got there first; background writes run on
/// several threads and can finish in any order.
fn write_in_order(sequence: u64, path: &Path, text: &str) {
    let mut written = WRITTEN_SAVE.lock().unwrap_or_else(PoisonError::into_inner);
    if *written > sequence {
        return;
    }
    match write(path, text) {
        Ok(()) => *written = sequence,
        Err(error) => tracing::warn!(%error, "could not save the session"),
    }
}

fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    replace_owner_only(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_save_never_overwrites_a_newer_one() {
        let directory =
            std::env::temp_dir().join(format!("querent-session-{}", std::process::id()));
        let path = directory.join("session.json");
        let older = NEXT_SAVE.fetch_add(1, Ordering::Relaxed);
        let newer = NEXT_SAVE.fetch_add(1, Ordering::Relaxed);
        write_in_order(newer, &path, "newer");
        write_in_order(older, &path, "older");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "newer");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn round_trips_through_json() {
        let session = Session {
            tabs: vec![SavedTab {
                connection: Some("Fabric".to_owned()),
                database: "analytics".to_owned(),
                sql: "select 1;\n".to_owned(),
                file: Some(PathBuf::from("/tmp/report.sql")),
                modified: true,
            }],
            active: 0,
            folders: vec![SavedFolder {
                path: PathBuf::from("/tmp/reports"),
                connection: Some("Fabric".to_owned()),
                database: "analytics".to_owned(),
            }],
            sidebar: SidebarView::Iceberg,
            sidebar_visibility: SidebarVisibility::Hidden,
            last_version: Some("0.3.0".to_owned()),
            dbt_databases: BTreeMap::from([(
                PathBuf::from("/tmp/reports/dbt"),
                "analytics_dev".to_owned(),
            )]),
            iceberg_catalogs: vec![SavedCatalog {
                name: "lake".to_owned(),
                uri: "http://localhost:8181".to_owned(),
                warehouse: String::new(),
            }],
            collapsed_groups: vec!["Prod".to_owned()],
        };
        let text = serde_json::to_string(&session).unwrap();
        assert_eq!(serde_json::from_str::<Session>(&text).unwrap(), session);
        let older = r#"{"tabs":[{"connection":null}],"active":0}"#;
        assert_eq!(
            serde_json::from_str::<Session>(older).unwrap().tabs[0].sql,
            ""
        );
        assert_eq!(
            serde_json::from_str::<Session>(older).unwrap().sidebar,
            SidebarView::Database
        );
        assert_eq!(
            serde_json::from_str::<Session>(older)
                .unwrap()
                .sidebar_visibility,
            SidebarVisibility::Shown
        );
    }
}
