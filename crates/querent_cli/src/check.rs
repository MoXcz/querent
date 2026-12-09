//! `check`: a dashboard file's problems, and with `--run` its queries' columns.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value as Json, json};
use sql_config::{AgentAccess, secrets};
use sql_dash::{Checked, Dashboard, Diagnostic, Severity, runner};
use sql_db::CancelHandle;

use crate::error::{CliError, ErrorKind};
use crate::run::{config_dir, saved_connections, set_sign_in_hooks, until_stopped};

const CHECK_ROWS: usize = 100;

pub fn check(path: &Path, run_queries: bool, timeout: Duration) -> Result<String, CliError> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| CliError::new(ErrorKind::Io, format!("{}: {error}", path.display())))?;
    let Checked {
        dashboard,
        mut diagnostics,
    } = sql_dash::load(&text);
    let mut queries = Vec::new();
    if let (Some(dashboard), true) = (&dashboard, run_queries) {
        let (ran, problems) = run_all(dashboard, timeout)?;
        queries = ran;
        diagnostics.extend(problems);
        diagnostics.sort_by_key(|diagnostic| diagnostic.line);
    }
    let errors = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .count();
    let listed: Vec<Json> = diagnostics.iter().map(diagnostic_json).collect();
    if errors > 0 {
        let noun = if errors == 1 { "error" } else { "errors" };
        return Err(CliError::new(
            ErrorKind::InvalidDashboard,
            format!("{} has {errors} {noun}", path.display()),
        )
        .with_hint("Fix each diagnostic at its line, then check again")
        .with_details("diagnostics", Json::from(listed)));
    }
    let mut body = json!({
        "file": path.display().to_string(),
        "valid": true,
        "diagnostics": listed,
    });
    if run_queries {
        body["queries"] = Json::from(queries);
    }
    Ok(body.to_string())
}

fn diagnostic_json(diagnostic: &Diagnostic) -> Json {
    json!({
        "severity": match diagnostic.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        },
        "line": diagnostic.line,
        "message": diagnostic.message,
    })
}

/// Runs each query read-only on its connection, if agents may use it, and
/// checks the plots' columns against what came back.
fn run_all(
    dashboard: &Dashboard,
    timeout: Duration,
) -> Result<(Vec<Json>, Vec<Diagnostic>), CliError> {
    // Columns are what a check needs; the rows only have to reach them.
    let mut dashboard = dashboard.clone();
    dashboard.row_limit = dashboard.row_limit.min(CHECK_ROWS);
    let dashboard = &dashboard;
    let (prepared, mut problems) = prepare_all(dashboard)?;
    let mut ran = Vec::new();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let cancel = CancelHandle::new();
    let work = async {
        let mut results = Vec::new();
        for (query, connection) in prepared {
            let name = query.name.clone();
            let result = runner::run(query, &cancel).await;
            results.push((name, connection, result));
        }
        Ok::<_, CliError>(results)
    };
    let results = runtime.block_on(async {
        let mut outcome = None;
        let finished = until_stopped(
            Box::pin(async {
                outcome = Some(work.await?);
                Ok(String::new())
            }),
            Some(&cancel),
            timeout,
        )
        .await;
        finished.map(|_| outcome.unwrap_or_default())
    });
    runtime.shutdown_timeout(Duration::from_secs(1));
    for (name, connection, result) in results? {
        let line = dashboard.query(&name).map_or(0, |query| query.line);
        match result {
            Ok(result) => {
                let columns: Vec<String> = result
                    .columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect();
                for panel in dashboard
                    .panels
                    .iter()
                    .filter(|panel| panel.query.as_deref() == Some(name.as_str()))
                {
                    problems.extend(sql_dash::check_columns(panel, &columns));
                }
                ran.push(json!({
                    "name": name,
                    "connection": connection,
                    "columns": columns,
                    "rows": result.rows.len(),
                    "truncated": result.truncated,
                }));
            }
            Err(error) => {
                problems.push(Diagnostic {
                    severity: Severity::Error,
                    line,
                    message: format!("Query {name:?} failed: {error}"),
                });
                ran.push(
                    json!({ "name": name, "connection": connection, "error": error.to_string() }),
                );
            }
        }
    }
    Ok((ran, problems))
}

type PreparedQueries = (Vec<(runner::Prepared, String)>, Vec<Diagnostic>);

/// Each query bound to its connection, or why it cannot run.
fn prepare_all(dashboard: &Dashboard) -> Result<PreparedQueries, CliError> {
    let saved = saved_connections()?;
    secrets::init(Some(&config_dir()?));
    set_sign_in_hooks();
    let mut prepared = Vec::new();
    let mut problems = Vec::new();
    for query in &dashboard.queries {
        let (connection, _) = dashboard.target(query);
        let connection = connection.unwrap_or_default();
        let refusal = |message: String| Diagnostic {
            severity: Severity::Error,
            line: query.line,
            message,
        };
        let Some(mut saved) = saved.iter().find(|saved| saved.name == connection).cloned() else {
            problems.push(refusal(format!(
                "No saved connection is named {connection:?}"
            )));
            continue;
        };
        if saved.agent_access == AgentAccess::Off {
            problems.push(refusal(format!(
                "Agents may not use the connection {connection:?}; the user ticks Agents in its settings"
            )));
            continue;
        }
        saved.load_secret();
        let config = match saved.config() {
            Ok(config) => config,
            Err(error) => {
                problems.push(refusal(format!("Connection {connection:?}: {error}")));
                continue;
            }
        };
        match runner::prepare(dashboard, query, config, &[]) {
            Ok(query) => prepared.push((query, connection)),
            Err(refused) => problems.push(refusal(format!("Query {:?}: {refused}", query.name))),
        }
    }
    Ok((prepared, problems))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_valid_file_reports_its_warnings_and_a_broken_one_its_errors() {
        let folder = std::env::temp_dir().join(format!("querent_check_{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let valid = folder.join("valid.dash");
        std::fs::write(
            &valid,
            "dashboard { connection = \"pg\" }\nquery \"unused\" { sql = \"select 1\" }\n",
        )
        .unwrap();
        let report: Json =
            serde_json::from_str(&check(&valid, false, Duration::from_secs(1)).unwrap()).unwrap();
        assert_eq!(report["valid"], true);
        assert_eq!(report["diagnostics"][0]["severity"], "warning");
        let broken = folder.join("broken.dash");
        std::fs::write(&broken, "plot \"p\" { type = \"bar\" }\n").unwrap();
        let error = check(&broken, false, Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidDashboard);
        let json = error.to_json();
        assert_eq!(json["error"]["diagnostics"][0]["line"], 1);
        assert_eq!(
            check(&folder.join("missing.dash"), false, Duration::from_secs(1))
                .unwrap_err()
                .kind,
            ErrorKind::Io
        );
        std::fs::remove_dir_all(&folder).ok();
    }
}
