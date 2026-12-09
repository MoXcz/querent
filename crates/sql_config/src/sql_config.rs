//! Querent's config folder: settings, saved connections and their secrets.
//! No UI, so the app and the command line read the same files.

pub mod connections;
pub mod files;
pub mod handoff;
pub mod iceberg;
pub mod secrets;
pub mod settings;

pub use connections::{Access, AgentAccess, Environment, SavedConnection};
pub use settings::{InterfaceSize, LanguageServerSetting, Settings};
