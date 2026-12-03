//! The settings while the app runs, saved in the background; the file lives in [`sql_config::settings`].

use std::path::{Path, PathBuf};

use gpui_kit::{App, Global};
pub use sql_config::{InterfaceSize, Settings};

pub struct SettingsStore {
    settings: Settings,
    config_dir: Option<PathBuf>,
    /// Saves go to one thread in order, so an older save never lands last.
    writer: Option<std::sync::mpsc::Sender<Settings>>,
}

impl Global for SettingsStore {}

pub fn init(cx: &mut App) {
    let config_dir = sql_config::settings::config_dir_moving_legacy();
    let (settings, may_save) = config_dir
        .as_deref()
        .map_or_else(|| (Settings::default(), false), Settings::load);
    let writer = config_dir
        .clone()
        .filter(|_| may_save)
        .and_then(spawn_writer);
    cx.set_global(SettingsStore {
        settings,
        config_dir,
        writer,
    });
}

/// False when `settings.toml` could not be read, so it is never written over.
pub fn are_saved(cx: &App) -> bool {
    cx.global::<SettingsStore>().writer.is_some()
}

fn spawn_writer(config_dir: PathBuf) -> Option<std::sync::mpsc::Sender<Settings>> {
    let (sender, jobs) = std::sync::mpsc::channel::<Settings>();
    let spawned = std::thread::Builder::new()
        .name("settings".to_owned())
        .spawn(move || {
            for settings in jobs {
                if let Err(error) = settings.save(&config_dir) {
                    tracing::warn!(%error, "could not save settings");
                }
            }
        });
    match spawned {
        Ok(_) => Some(sender),
        Err(error) => {
            tracing::warn!(%error, "settings will not be saved");
            None
        }
    }
}

pub fn get(cx: &App) -> &Settings {
    &cx.global::<SettingsStore>().settings
}

/// `~/.config/querent` on Linux; `None` when the OS reports no home directory.
pub fn config_dir(cx: &App) -> Option<&Path> {
    cx.global::<SettingsStore>().config_dir.as_deref()
}

/// Changes the settings in memory and saves them in the background.
pub fn update(cx: &mut App, change: impl FnOnce(&mut Settings)) {
    let store = cx.global_mut::<SettingsStore>();
    change(&mut store.settings);
    if let Some(writer) = &store.writer
        && writer.send(store.settings.clone()).is_err()
    {
        tracing::warn!("settings writer stopped");
    }
}
