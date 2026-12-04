//! User settings in `<config dir>/settings.toml`, and where that folder is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use sql_db::DriverKind;
use sql_text::StatementEnd;
use sql_text::format::FormatStyle;

use crate::files::{replace_owner_only, set_aside};

const SETTINGS_FILE: &str = "settings.toml";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is an independent switch in settings.toml"
)]
pub struct Settings {
    /// Name of the theme to apply; `None` means the built-in default.
    pub theme: Option<String>,
    pub interface_size: InterfaceSize,
    pub vim_mode: bool,
    /// Object explorer shows schema folders, or `schema.name` in one list.
    pub explorer_group_by_schema: bool,
    /// The file tree shows hidden and git-ignored entries too.
    pub files_show_all: bool,
    /// Optional language server per database kind, e.g.
    /// `[language_servers.postgres]` with `command = "sqls"`.
    pub language_servers: BTreeMap<DriverKind, LanguageServerSetting>,
    /// Built-in formatter style (`[formatter]`).
    pub formatter: FormatStyle,
    /// Format with the connection's language server instead of the built-in formatter.
    pub format_with_language_server: bool,
    /// Rows kept per result set; 0 keeps every row.
    pub row_limit: usize,
    /// What ends the statement Ctrl+Enter runs, besides `;` and `GO`.
    pub run_statement_ends_at: StatementEnd,
    /// Ask GitHub for a newer release at startup.
    pub check_for_updates: bool,
    /// Linux: the window manager draws the title bar and frame instead of Querent.
    pub system_title_bar: bool,
    /// Where "Install querent-cli" put it; an update replaces it there.
    pub querent_cli_path: Option<PathBuf>,
}

/// Scales text, icons and controls together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterfaceSize {
    Small,
    #[default]
    Default,
    Large,
    ExtraLarge,
}

impl InterfaceSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Default, Self::Large, Self::ExtraLarge];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Default => "Default",
            Self::Large => "Large",
            Self::ExtraLarge => "Extra large",
        }
    }

    /// Relative to the theme's own font size.
    #[must_use]
    pub fn scale(self) -> f32 {
        match self {
            Self::Small => 0.875,
            Self::Default => 1.,
            Self::Large => 1.125,
            Self::ExtraLarge => 1.25,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: None,
            interface_size: InterfaceSize::default(),
            vim_mode: true,
            explorer_group_by_schema: true,
            files_show_all: false,
            language_servers: BTreeMap::new(),
            formatter: FormatStyle::default(),
            format_with_language_server: false,
            row_limit: 50_000,
            run_statement_ends_at: StatementEnd::Semicolon,
            check_for_updates: true,
            system_title_bar: false,
            querent_cli_path: None,
        }
    }
}

impl Settings {
    /// The settings, and whether they may be saved. A missing file gives
    /// defaults. A file that does not parse is set aside as `settings.toml.bad`;
    /// one that cannot be read or set aside is never written over.
    #[must_use]
    pub fn load(config_dir: &Path) -> (Self, bool) {
        let path = config_dir.join(SETTINGS_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str(&text) {
                Ok(settings) => (settings, true),
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "invalid settings file");
                    (Self::default(), set_aside(&path))
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Self::default(), true),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "cannot read settings file; settings will not be saved");
                (Self::default(), false)
            }
        }
    }

    pub fn save(&self, config_dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(config_dir)
            .with_context(|| format!("creating {}", config_dir.display()))?;
        let path = config_dir.join(SETTINGS_FILE);
        replace_owner_only(&path, toml::to_string_pretty(self)?.as_bytes())
            .with_context(|| format!("writing {}", path.display()))
    }
}

/// A server for one kind of database, from `[language_servers.<kind>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageServerSetting {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Send the connection (including its password) to the server, for
    /// servers such as `sqls` that read the live schema.
    #[serde(default)]
    pub pass_connection: bool,
}

/// `~/.config/querent` on Linux, after moving the folder used under the
/// app's old name; `None` when the OS reports no home directory.
#[must_use]
pub fn config_dir_moving_legacy() -> Option<PathBuf> {
    config_dir().map(|directory| move_legacy_config(&directory))
}

/// `~/.config/querent` on Linux, without touching anything on disk.
#[must_use]
pub fn config_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", APP_DIRECTORY)
        .map(|directories| directories.config_dir().to_path_buf())
}

const APP_DIRECTORY: &str = "querent";
/// The app's name before it became Querent.
const LEGACY_DIRECTORY: &str = "sql-editor";

/// Moves the config written under the old name, once, so connections,
/// settings, session and history carry over.
fn move_legacy_config(directory: &Path) -> PathBuf {
    match directories::ProjectDirs::from("", "", LEGACY_DIRECTORY) {
        Some(legacy) => move_config(legacy.config_dir(), directory),
        None => directory.to_path_buf(),
    }
}

/// Moves `legacy` to `directory`. When both exist, moves each entry the new
/// folder lacks and never overwrites one. Returns the folder to use: the old
/// one if the move failed, so nothing is lost.
fn move_config(legacy: &Path, directory: &Path) -> PathBuf {
    if !legacy.exists() {
        return directory.to_path_buf();
    }
    if !directory.exists() {
        return match std::fs::rename(legacy, directory) {
            Ok(()) => {
                tracing::info!(from = %legacy.display(), to = %directory.display(), "moved the config folder");
                directory.to_path_buf()
            }
            Err(error) => {
                tracing::warn!(%error, "could not move the old config folder; still using it");
                legacy.to_path_buf()
            }
        };
    }
    let entries = match std::fs::read_dir(legacy) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(%error, "cannot read the old config folder");
            return directory.to_path_buf();
        }
    };
    for entry in entries.flatten() {
        let target = directory.join(entry.file_name());
        if target.exists() {
            tracing::warn!(path = %entry.path().display(), "kept an old config file; the new folder has its own");
            continue;
        }
        if let Err(error) = std::fs::rename(entry.path(), &target) {
            tracing::warn!(%error, path = %entry.path().display(), "could not move an old config file");
        }
    }
    // Only succeeds once nothing is left in it.
    if std::fs::remove_dir(legacy).is_ok() {
        tracing::info!(from = %legacy.display(), "moved the old config files");
    }
    directory.to_path_buf()
}

#[cfg(test)]
mod tests {
    use sql_text::format::KeywordCase;

    use super::*;

    #[test]
    fn round_trips_through_toml() {
        let settings = Settings {
            theme: Some("Solitude".to_owned()),
            interface_size: InterfaceSize::Large,
            vim_mode: false,
            explorer_group_by_schema: false,
            files_show_all: true,
            language_servers: BTreeMap::from([(
                DriverKind::Postgres,
                LanguageServerSetting {
                    command: "sqls".to_owned(),
                    args: Vec::new(),
                    pass_connection: true,
                },
            )]),
            formatter: FormatStyle {
                indent: 2,
                keyword_case: KeywordCase::Lower,
                lines_between_statements: 2,
            },
            format_with_language_server: true,
            row_limit: 1_000,
            run_statement_ends_at: StatementEnd::BlankLine,
            check_for_updates: false,
            system_title_bar: true,
            querent_cli_path: Some(PathBuf::from("/home/me/.local/bin/querent-cli")),
        };
        let text = toml::to_string_pretty(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
    }

    #[test]
    fn a_file_that_does_not_parse_is_set_aside() {
        let directory =
            std::env::temp_dir().join(format!("querent-settings-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(SETTINGS_FILE), "row_limit = 7\n[").unwrap();
        let (settings, may_save) = Settings::load(&directory);
        assert_eq!(settings, Settings::default());
        assert!(may_save);
        settings.save(&directory).unwrap();
        let kept = std::fs::read_to_string(directory.join("settings.toml.bad")).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(kept.contains("row_limit = 7"));
    }

    #[test]
    fn missing_keys_use_defaults() {
        let settings = toml::from_str::<Settings>(r#"theme = "Solitude""#).unwrap();
        assert!(settings.vim_mode);
        assert_eq!(toml::from_str::<Settings>("").unwrap(), Settings::default());
    }

    #[test]
    fn moves_the_old_config_folder() {
        let root = std::env::temp_dir().join(format!("querent-move-{}", std::process::id()));
        let (legacy, directory) = (root.join("old"), root.join("new"));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("connections.toml"), "a").unwrap();
        assert_eq!(move_config(&legacy, &directory), directory);
        assert!(!legacy.exists());
        assert_eq!(
            std::fs::read_to_string(directory.join("connections.toml")).unwrap(),
            "a"
        );

        // Both exist: missing files move, existing ones are kept.
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("connections.toml"), "old").unwrap();
        std::fs::write(legacy.join("history.jsonl"), "h").unwrap();
        assert_eq!(move_config(&legacy, &directory), directory);
        assert_eq!(
            std::fs::read_to_string(directory.join("connections.toml")).unwrap(),
            "a"
        );
        assert_eq!(
            std::fs::read_to_string(directory.join("history.jsonl")).unwrap(),
            "h"
        );
        assert_eq!(
            std::fs::read_to_string(legacy.join("connections.toml")).unwrap(),
            "old"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
