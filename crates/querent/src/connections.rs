//! The saved connections while the app runs; the file and secrets live in [`sql_config`].

use std::collections::HashMap;

use gpui_kit::{App, BorrowAppContext as _, Global, SharedString};
use sql_config::connections::{self as saved_connections, Persist, StoredConnection};
pub use sql_config::{Access, AgentAccess, Environment, SavedConnection};

use crate::settings;

pub struct ConnectionStore {
    connections: Vec<SavedConnection>,
    /// Entries this version cannot read, kept so saving does not delete them.
    unreadable: Vec<StoredConnection>,
    /// Each connection's secret as last sent to the secret store, so a save
    /// only writes the ones that changed.
    stored_secrets: HashMap<String, String>,
    /// Saves go to one thread in order, so an older save never lands last.
    writer: Option<std::sync::mpsc::Sender<Persist>>,
}

impl Global for ConnectionStore {}

pub fn init(cx: &mut App) {
    let path = settings::config_dir(cx).map(saved_connections::file_path);
    let loaded = path.as_deref().map(saved_connections::load);
    // A file that could not be read is left alone: saving over it would delete its connections.
    let path = path.filter(|_| loaded.as_ref().is_some_and(Option::is_some));
    let (mut connections, unreadable) = loaded.flatten().unwrap_or_default();
    // Secrets written inline by older versions move out on the first save.
    let mut migrate = false;
    let mut stored_secrets = HashMap::new();
    for connection in &mut connections {
        if connection.has_inline_secret() {
            migrate = true;
        } else if let Some(stored) = connection.load_secret() {
            stored_secrets.insert(connection.name.clone(), stored);
        }
    }
    let writer = path.and_then(saved_connections::spawn_writer);
    cx.set_global(ConnectionStore {
        connections,
        unreadable,
        stored_secrets,
        writer,
    });
    if migrate {
        persist(cx);
    }
}

/// False when `connections.toml` could not be read, so it is never written over.
pub fn are_saved(cx: &App) -> bool {
    cx.global::<ConnectionStore>().writer.is_some()
}

pub fn all(cx: &App) -> &[SavedConnection] {
    &cx.global::<ConnectionStore>().connections
}

pub fn names(cx: &App) -> Vec<SharedString> {
    all(cx)
        .iter()
        .map(|connection| SharedString::from(connection.name.clone()))
        .collect()
}

/// Names of saved entries this version cannot read; a new connection must not reuse one.
pub fn is_unreadable_name(cx: &App, name: &str) -> bool {
    cx.global::<ConnectionStore>()
        .unreadable
        .iter()
        .any(|entry| entry.name() == name)
}

pub fn find<'a>(cx: &'a App, name: &str) -> Option<&'a SavedConnection> {
    all(cx).iter().find(|connection| connection.name == name)
}

/// Adds the connection, or replaces the one named `replacing` (or with the same name).
pub fn save(cx: &mut App, connection: SavedConnection, replacing: Option<&str>) {
    cx.update_global::<ConnectionStore, _>(|store, _| {
        let existing = store.connections.iter().position(|saved| {
            Some(saved.name.as_str()) == replacing || saved.name == connection.name
        });
        match existing {
            Some(index) => {
                if let Some(slot) = store.connections.get_mut(index) {
                    *slot = connection;
                }
                // Renaming onto another connection's name leaves one of each name.
                let mut seen = std::collections::HashSet::new();
                store
                    .connections
                    .retain(|saved| seen.insert(saved.name.clone()));
            }
            None => store.connections.push(connection),
        }
    });
    persist(cx);
}

/// Puts every connection `moves` picks in `group` (`None` for no group), with one save.
pub fn set_group(cx: &mut App, moves: impl Fn(&SavedConnection) -> bool, group: Option<&str>) {
    let group = saved_connections::group_name(group);
    let changed = cx.update_global::<ConnectionStore, _>(|store, _| {
        let mut changed = false;
        for connection in store.connections.iter_mut().filter(|saved| moves(saved)) {
            if connection.group != group {
                connection.group.clone_from(&group);
                changed = true;
            }
        }
        changed
    });
    if changed {
        persist(cx);
    }
}

/// The groups the saved connections name, sorted.
pub fn group_names(cx: &App) -> Vec<String> {
    saved_connections::group_names(all(cx))
}

pub fn remove(cx: &mut App, name: &str) {
    cx.update_global::<ConnectionStore, _>(|store, _| {
        store.connections.retain(|saved| saved.name != name);
    });
    persist(cx);
}

fn persist(cx: &mut App) {
    cx.update_global::<ConnectionStore, _>(|store, _| {
        let mut current = HashMap::new();
        for connection in &store.connections {
            if let Some(secret) = connection
                .settings
                .authentication
                .secret()
                .filter(|secret| !secret.is_empty())
            {
                current.insert(connection.name.clone(), secret.to_owned());
            }
        }
        let mut secret_changes: Vec<(String, Option<String>)> = current
            .iter()
            .filter(|(name, secret)| store.stored_secrets.get(*name) != Some(*secret))
            .map(|(name, secret)| (name.clone(), Some(secret.clone())))
            .collect();
        secret_changes.extend(
            store
                .stored_secrets
                .keys()
                .filter(|name| !current.contains_key(*name))
                .map(|name| (name.clone(), None)),
        );
        store.stored_secrets = current;
        if let Some(writer) = &store.writer
            && writer
                .send(Persist {
                    secret_changes,
                    connections: store.connections.clone(),
                    unreadable: store.unreadable.clone(),
                })
                .is_err()
        {
            tracing::warn!("connections writer stopped");
        }
    });
}
