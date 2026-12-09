// Copyright 2026 JetSquirrel
// Adapted from DuckLocal/src/cli.rs (Apache-2.0)

//! Errors as one JSON object on stderr, with a stable kind and exit code and,
//! when known, a hint: the next thing to do, in this CLI's terms.

use std::fmt;

use sql_db::QueryError;

/// What went wrong, in a word an agent can branch on. The names and the exit
/// codes are a contract: change neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Bad arguments: a missing, unknown or repeated flag, or a bad value.
    Argument,
    UnknownConnection,
    UnknownTable,
    /// `connections.toml` or a saved connection could not be read.
    Config,
    /// The user has not let agents use this connection.
    AgentAccessOff,
    /// The SQL is not one statement that only reads.
    NotReadOnly,
    Auth,
    Connect,
    /// The server refused or failed the statement.
    Sql,
    ConnectionLost,
    Timeout,
    Interrupted,
    Io,
    /// A dashboard file has errors; `diagnostics` lists them.
    InvalidDashboard,
    /// `open` found no Querent window to talk to.
    NotRunning,
    /// No dbt node has that name.
    UnknownNode,
    /// The dbt project has no `target/manifest.json` yet.
    NoManifest,
    /// No saved Iceberg catalog has that name.
    UnknownCatalog,
}

impl ErrorKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Argument => "argument",
            Self::UnknownConnection => "unknown_connection",
            Self::UnknownTable => "unknown_table",
            Self::Config => "config",
            Self::AgentAccessOff => "agent_access_off",
            Self::NotReadOnly => "not_read_only",
            Self::Auth => "auth",
            Self::Connect => "connect",
            Self::Sql => "sql",
            Self::ConnectionLost => "connection_lost",
            Self::Timeout => "timeout",
            Self::Interrupted => "interrupted",
            Self::Io => "io",
            Self::InvalidDashboard => "invalid_dashboard",
            Self::NotRunning => "not_running",
            Self::UnknownNode => "unknown_node",
            Self::NoManifest => "no_manifest",
            Self::UnknownCatalog => "unknown_catalog",
        }
    }

    const ALL: [Self; 18] = [
        Self::Argument,
        Self::UnknownConnection,
        Self::UnknownTable,
        Self::Config,
        Self::AgentAccessOff,
        Self::NotReadOnly,
        Self::Auth,
        Self::Connect,
        Self::Sql,
        Self::ConnectionLost,
        Self::Timeout,
        Self::Interrupted,
        Self::Io,
        Self::InvalidDashboard,
        Self::NotRunning,
        Self::UnknownNode,
        Self::NoManifest,
        Self::UnknownCatalog,
    ];

    /// The kind named `name`, as the Querent window reports it.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// 2 for a mistake in the call, 3 for a refusal, 4 for a timeout, 130
    /// for Ctrl+C as shells report it, and 1 for any other failure.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Argument
            | Self::UnknownConnection
            | Self::UnknownTable
            | Self::UnknownNode
            | Self::UnknownCatalog => 2,
            Self::AgentAccessOff | Self::NotReadOnly => 3,
            Self::Timeout => 4,
            Self::Interrupted => 130,
            Self::Config
            | Self::Auth
            | Self::Connect
            | Self::Sql
            | Self::ConnectionLost
            | Self::Io
            | Self::InvalidDashboard
            | Self::NotRunning
            | Self::NoManifest => 1,
        }
    }
}

#[derive(Debug)]
pub struct CliError {
    pub kind: ErrorKind,
    pub message: String,
    pub hint: Option<String>,
    /// More to read than a message, such as a dashboard's problems.
    pub details: Option<Box<(&'static str, serde_json::Value)>>,
}

impl CliError {
    pub fn new(kind: ErrorKind, message: impl fmt::Display) -> Self {
        Self {
            kind,
            message: message.to_string(),
            hint: None,
            details: None,
        }
    }

    pub fn argument(message: impl fmt::Display) -> Self {
        Self::new(ErrorKind::Argument, message)
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    #[must_use]
    pub fn with_details(mut self, key: &'static str, value: serde_json::Value) -> Self {
        self.details = Some(Box::new((key, value)));
        self
    }

    /// A driver's error. A timeout or Ctrl+C is reported by the caller that cancelled.
    pub fn from_query(error: &QueryError) -> Self {
        let kind = match error {
            QueryError::Auth(_) => ErrorKind::Auth,
            QueryError::Connect(_) => ErrorKind::Connect,
            QueryError::Server(_) | QueryError::ServerAt { .. } => ErrorKind::Sql,
            QueryError::ConnectionLost(_) => ErrorKind::ConnectionLost,
            QueryError::Cancelled => ErrorKind::Interrupted,
        };
        let error = Self::new(kind, error);
        match kind {
            ErrorKind::Auth => error.with_hint(
                "Sign in once from the Querent app; querent-cli uses the credentials it saved",
            ),
            ErrorKind::Sql => error.with_hint(
                "Check names and types with `querent-cli schema -c NAME --table TABLE` before changing the SQL",
            ),
            ErrorKind::Argument
            | ErrorKind::UnknownConnection
            | ErrorKind::UnknownTable
            | ErrorKind::Config
            | ErrorKind::AgentAccessOff
            | ErrorKind::NotReadOnly
            | ErrorKind::Connect
            | ErrorKind::ConnectionLost
            | ErrorKind::Timeout
            | ErrorKind::Interrupted
            | ErrorKind::Io
            | ErrorKind::InvalidDashboard
            | ErrorKind::NotRunning
            | ErrorKind::UnknownNode
            | ErrorKind::NoManifest
            | ErrorKind::UnknownCatalog => error,
        }
    }

    /// `{"error": {"kind", "message", "hint"?, ...details}}`.
    pub fn to_json(&self) -> serde_json::Value {
        let mut body = serde_json::json!({
            "kind": self.kind.name(),
            "message": self.message,
        });
        if let Some(hint) = &self.hint {
            body["hint"] = serde_json::Value::from(hint.as_str());
        }
        if let Some(details) = &self.details {
            let (key, value) = details.as_ref();
            body[*key] = value.clone();
        }
        serde_json::json!({ "error": body })
    }
}

impl From<std::io::Error> for CliError {
    fn from(error: std::io::Error) -> Self {
        Self::new(ErrorKind::Io, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_and_kinds_stay_as_documented() {
        let codes: Vec<(&str, u8)> = [
            ErrorKind::Argument,
            ErrorKind::UnknownConnection,
            ErrorKind::AgentAccessOff,
            ErrorKind::NotReadOnly,
            ErrorKind::Sql,
            ErrorKind::Timeout,
            ErrorKind::Interrupted,
        ]
        .into_iter()
        .map(|kind| (kind.name(), kind.exit_code()))
        .collect();
        assert_eq!(
            codes,
            [
                ("argument", 2),
                ("unknown_connection", 2),
                ("agent_access_off", 3),
                ("not_read_only", 3),
                ("sql", 1),
                ("timeout", 4),
                ("interrupted", 130),
            ]
        );
    }

    #[test]
    fn a_server_error_reads_as_sql_with_a_hint() {
        let json = CliError::from_query(&QueryError::Server("bad".to_owned())).to_json();
        assert_eq!(json["error"]["kind"], "sql");
        assert!(json["error"]["hint"].as_str().unwrap().contains("schema"));
    }
}
