//! Running a dashboard's queries: read-only, capped, and cancellable on the server.

use std::sync::Arc;

use sql_db::{CancelHandle, Connection, ConnectionConfig, QueryError, ResultSet};
use sql_text::read_only::{Calls, is_read_only_query_with};

use crate::model::{Dashboard, Pick, Query, bind_filters};

/// A query bound to its filters and its connection, ready to run.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub name: String,
    pub sql: String,
    pub config: ConnectionConfig,
}

/// Why a query is not run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("a dashboard query must be one statement that only reads")]
    NotReadOnly,
}

/// Binds `query`'s filters and opens its connection read-only where the
/// server can enforce it, keeping at most the dashboard's row limit.
pub fn prepare(
    dashboard: &Dashboard,
    query: &Query,
    mut config: ConnectionConfig,
    picks: &[(String, Pick)],
) -> Result<Prepared, Refusal> {
    let dialect = config.dialect();
    let sql = bind_filters(&query.sql, dashboard, picks, dialect);
    // Where the server refuses writes, any function may be called.
    let calls = match &mut config {
        ConnectionConfig::Postgres(postgres) => {
            postgres.read_only = true;
            Calls::Any
        }
        ConnectionConfig::Sqlite(sqlite) => {
            sqlite.read_only = true;
            Calls::Any
        }
        ConnectionConfig::Tds(_) | ConnectionConfig::Snowflake(_) => Calls::KnownOnly,
    };
    if !is_read_only_query_with(&sql, calls) {
        return Err(Refusal::NotReadOnly);
    }
    if let Some(database) = dashboard.target(query).1 {
        config.set_database(database);
    }
    config.set_max_rows(dashboard.row_limit);
    Ok(Prepared {
        name: query.name.clone(),
        sql,
        config,
    })
}

/// Connects, runs and closes; `cancel` stops the connect or the query on the server.
pub async fn run(prepared: Prepared, cancel: &CancelHandle) -> Result<Arc<ResultSet>, QueryError> {
    let mut connection = tokio::select! {
        connected = Connection::connect(prepared.config) => connected?,
        () = cancel.cancelled() => return Err(QueryError::Cancelled),
    };
    let output = connection.execute(&prepared.sql, cancel).await;
    if let Err(error) = connection.close().await {
        tracing::debug!(%error, "closing a dashboard connection failed");
    }
    let output = output?;
    Ok(output
        .result_sets
        .into_iter()
        .find(|set| !set.columns.is_empty())
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sql_db::SqliteConfig;

    fn dashboard(sql: &str) -> Dashboard {
        crate::load(&format!(
            "dashboard {{\n  connection = \"lite\"\n  row_limit = 2\n}}\nquery \"q\" {{\n  sql = <<SQL\n{sql}\nSQL\n}}\nplot \"t\" {{\n  type = \"table\"\n  query = query.q\n}}\n"
        ))
        .dashboard
        .unwrap()
    }

    #[test]
    fn refuses_writes_and_opens_read_only() {
        let config = ConnectionConfig::Sqlite(SqliteConfig::new("/tmp/x.db"));
        let writes = dashboard("delete from t");
        let query = writes.query("q").unwrap();
        assert_eq!(
            prepare(&writes, query, config.clone(), &[]).unwrap_err(),
            Refusal::NotReadOnly
        );
        let reads = dashboard("select my_function(1)");
        let prepared = prepare(&reads, reads.query("q").unwrap(), config, &[]).unwrap();
        let ConnectionConfig::Sqlite(sqlite) = prepared.config else {
            panic!("a SQLite config");
        };
        assert!(sqlite.read_only);
        assert_eq!(sqlite.max_rows, 2);
    }

    #[tokio::test]
    async fn runs_a_query_up_to_the_row_limit() {
        let path = std::env::temp_dir().join(format!("querent_dash_{}.db", std::process::id()));
        std::fs::remove_file(&path).ok();
        {
            let setup = rusqlite::Connection::open(&path).unwrap();
            setup
                .execute_batch("create table t (n int); insert into t values (1), (2), (3);")
                .unwrap();
        }
        let dashboard = dashboard("select n from t order by n");
        let config = ConnectionConfig::Sqlite(SqliteConfig::new(&path));
        let prepared = prepare(&dashboard, dashboard.query("q").unwrap(), config, &[]).unwrap();
        let result = run(prepared, &CancelHandle::new()).await.unwrap();
        assert_eq!(result.rows.len(), 2);
        assert!(result.truncated);
        std::fs::remove_file(&path).ok();
    }
}
