//! Opening a saved connection for an agent, read-only, and stopping its work
//! on the server at a timeout or Ctrl+C.

use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};
use sql_config::{AgentAccess, SavedConnection, connections, secrets};
use sql_db::entra::SignInPrompt;
use sql_db::{
    CancelHandle, CatalogObject, Column, Connection, ConnectionConfig, DriverKind, ObjectKind,
    PlanMode, PlanNode, ProfileSource, SchemaColumn,
};
use sql_text::read_only::Calls;

use crate::error::{CliError, ErrorKind};
use crate::output::{Answer, Format};

/// How long a cancelled query has to stop on the server before the process gives up waiting.
const CANCEL_GRACE: Duration = Duration::from_secs(10);
/// How long the process waits at exit for blocking driver calls to end.
const RUNTIME_SHUTDOWN: Duration = Duration::from_secs(1);
/// Past this many tables and views, or columns, `schema` lists names only.
const FULL_SCHEMA_OBJECTS: usize = 40;
const FULL_SCHEMA_COLUMNS: usize = 400;
/// Objects a summary lists before it only counts the rest.
const MAX_LISTED_OBJECTS: usize = 1_000;

/// What querent-cli is asked to do once a connection is open.
#[derive(Debug)]
pub enum Work {
    Query {
        sql: String,
        limit: usize,
        format: Format,
    },
    Schema {
        table: Option<String>,
    },
    /// Count, nulls, distinct, range and quartiles of each column, on the server.
    Profile {
        table: String,
    },
    /// The estimated plan of one reading statement, or its actual plan, which runs it.
    Explain {
        sql: String,
        mode: PlanMode,
    },
}

#[derive(Debug)]
pub struct Request {
    pub connection: String,
    pub database: Option<String>,
    pub timeout: Duration,
    pub work: Work,
}

pub fn config_dir() -> Result<PathBuf, CliError> {
    sql_config::settings::config_dir()
        .ok_or_else(|| CliError::new(ErrorKind::Config, "the system reports no home directory"))
}

/// Every saved connection, without secrets.
pub fn saved_connections() -> Result<Vec<SavedConnection>, CliError> {
    let path = connections::file_path(&config_dir()?);
    connections::read(&path).map_err(|error| {
        CliError::new(ErrorKind::Config, format!("{error:#}"))
            .with_hint("Open Querent once; it sets aside a connections file it cannot read")
    })
}

/// Whether the server itself refuses writes on an agent's connection.
pub fn enforces_read_only(driver: DriverKind) -> bool {
    match driver {
        DriverKind::Postgres | DriverKind::Sqlite => true,
        DriverKind::SqlServer | DriverKind::Fabric | DriverKind::Snowflake => false,
    }
}

/// `connections`: each saved connection and whether an agent may use it.
pub fn list_connections() -> Result<String, CliError> {
    Ok(connections_json(&saved_connections()?).to_string())
}

fn connections_json(saved: &[SavedConnection]) -> Json {
    let listed: Vec<Json> = saved
        .iter()
        .map(|saved| {
            let mut entry = json!({
                "name": saved.name,
                "group": saved.group,
                "driver": saved.settings.driver,
                "environment": saved.environment,
                "agent_access": saved.agent_access,
                "read_only_enforced": enforces_read_only(saved.settings.driver),
            });
            if !enforces_read_only(saved.settings.driver) {
                entry["note"] = Json::from(
                    "Only one reading statement is sent, but the server does not refuse writes; the user should save this connection with a login that has no write rights",
                );
            }
            entry
        })
        .collect();
    json!({ "connections": listed })
}

pub fn run(request: Request) -> Result<String, CliError> {
    let sql = match &request.work {
        Work::Query { sql, .. } | Work::Explain { sql, .. } => Some(sql.as_str()),
        Work::Schema { .. } | Work::Profile { .. } => None,
    };
    // A write is refused before any connection is looked up.
    if let Some(sql) = sql
        && !sql_text::read_only::is_read_only_query_with(sql, Calls::Any)
    {
        return Err(not_read_only());
    }
    let mut saved = find_connection(&request.connection)?;
    let actual = matches!(
        request.work,
        Work::Explain {
            mode: PlanMode::Actual,
            ..
        }
    );
    if actual
        && !matches!(
            saved.settings.driver,
            DriverKind::SqlServer | DriverKind::Fabric | DriverKind::Postgres
        )
    {
        return Err(CliError::argument("this database gives no actual plan")
            .with_hint("Use the estimated plan: leave out --plan actual"));
    }
    // Where the server refuses writes, any function may be called, but an
    // actual plan runs the statement outside that check's reach of the CLI.
    if let Some(sql) = sql
        && (!enforces_read_only(saved.settings.driver) || actual)
        && !sql_text::read_only::is_read_only_query(sql)
    {
        return Err(not_read_only());
    }
    if saved.agent_access == AgentAccess::Off {
        return Err(CliError::new(
            ErrorKind::AgentAccessOff,
            format!("agents may not use the connection {:?}", saved.name),
        )
        .with_hint("Ask the user to edit the connection in Querent and tick \"Agents: let querent-cli run read-only queries here\""));
    }
    secrets::init(Some(&config_dir()?));
    set_sign_in_hooks();
    saved.load_secret();
    let config = agent_config(&saved, &request)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let answer = runtime.block_on(run_on_server(&saved, config, request));
    // A blocking driver call that ignored the cancel would hold a plain drop forever.
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
    answer
}

fn not_read_only() -> CliError {
    CliError::new(
        ErrorKind::NotReadOnly,
        "querent-cli runs one statement that only reads",
    )
    .with_hint("Send a single SELECT, WITH … SELECT, VALUES or TABLE statement; on SQL Server, Fabric and Snowflake, calls to functions it does not know count as writes")
}

/// Entra sign-in reuses the refresh token the app saved; a prompt goes to
/// stderr, since stdout carries only the answer.
pub(crate) fn set_sign_in_hooks() {
    sql_db::entra::set_sign_in_hooks(sql_db::entra::SignInHooks {
        prompt: Box::new(|prompt| {
            let line = match prompt {
                SignInPrompt::OpenBrowser { url } => json!({ "sign_in": { "open": url } }),
                SignInPrompt::DeviceCode {
                    verification_uri,
                    user_code,
                } => json!({ "sign_in": { "open": verification_uri, "code": user_code } }),
                SignInPrompt::Finished => return,
            };
            eprintln!("{line}");
        }),
        load_refresh_token: Box::new(secrets::get),
        save_refresh_token: Box::new(|key, token| {
            if let Err(error) = secrets::set(key, token) {
                tracing::warn!(%error, "could not store the Entra refresh token");
            }
        }),
    });
}

fn find_connection(name: &str) -> Result<SavedConnection, CliError> {
    let saved = saved_connections()?;
    let names: Vec<&str> = saved.iter().map(|saved| saved.name.as_str()).collect();
    let hint = if names.is_empty() {
        "No connections are saved; the user adds them in Querent".to_owned()
    } else {
        format!("Saved connections: {}", names.join(", "))
    };
    saved
        .iter()
        .find(|saved| saved.name == name)
        .cloned()
        .ok_or_else(|| {
            CliError::new(
                ErrorKind::UnknownConnection,
                format!("no saved connection is named {name:?}"),
            )
            .with_hint(hint)
        })
}

/// The connection's settings with the server set to refuse writes where it can.
fn agent_config(saved: &SavedConnection, request: &Request) -> Result<ConnectionConfig, CliError> {
    let mut config = saved.config().map_err(|error| {
        CliError::new(ErrorKind::Config, error)
            .with_hint("Open the connection in Querent and fix its settings")
    })?;
    if let Some(database) = &request.database {
        config.set_database(database.clone());
    }
    if let Work::Query { limit, .. } = request.work {
        config.set_max_rows(limit);
    }
    match &mut config {
        ConnectionConfig::Postgres(postgres) => postgres.read_only = true,
        ConnectionConfig::Sqlite(sqlite) => sqlite.read_only = true,
        ConnectionConfig::Tds(_) | ConnectionConfig::Snowflake(_) => {}
    }
    Ok(config)
}

async fn run_on_server(
    saved: &SavedConnection,
    config: ConnectionConfig,
    request: Request,
) -> Result<String, CliError> {
    let cancel = CancelHandle::new();
    let database = config.database().to_owned();
    let driver = saved.settings.driver;
    let work = async {
        let connect = Connection::connect(config);
        let mut connection = tokio::select! {
            connected = connect => connected.map_err(|error| CliError::from_query(&error))?,
            () = cancel.cancelled() => return Err(CliError::from_query(&sql_db::QueryError::Cancelled)),
        };
        let answer = match request.work {
            Work::Query { sql, format, .. } => {
                let started = Instant::now();
                let output = connection.execute(&sql, &cancel).await;
                let elapsed = started.elapsed();
                output
                    .map_err(|error| CliError::from_query(&error))
                    .and_then(|output| {
                        Answer {
                            connection: &saved.name,
                            database: &database,
                            read_only_enforced: enforces_read_only(driver),
                            output: &output,
                            elapsed,
                        }
                        .render(format)
                    })
            }
            Work::Schema { table } => {
                schema(
                    &mut connection,
                    &saved.name,
                    driver,
                    &database,
                    table.as_deref(),
                )
                .await
            }
            Work::Profile { table } => {
                profile(
                    &mut connection,
                    &saved.name,
                    driver,
                    &database,
                    &table,
                    &cancel,
                )
                .await
            }
            Work::Explain { sql, mode } => {
                let started = Instant::now();
                connection
                    .plan(driver.dialect(), &sql, mode, &cancel)
                    .await
                    .map_err(|error| CliError::from_query(&error))
                    .map(|plan| {
                        json!({
                            "connection": saved.name,
                            "database": database,
                            "plan": match plan.mode {
                                PlanMode::Estimated => "estimated",
                                PlanMode::Actual => "actual",
                            },
                            "statements": plan.roots.iter().map(plan_json).collect::<Vec<_>>(),
                            "total_cost": plan.total_cost(),
                            "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        })
                        .to_string()
                    })
            }
        };
        if let Err(error) = connection.close().await {
            tracing::debug!(%error, "closing the connection failed");
        }
        answer
    };
    until_stopped(work, Some(&cancel), request.timeout).await
}

/// Runs `work` until it ends, the timeout passes or Ctrl+C is pressed. A stop
/// cancels on the server through `cancel` and waits a moment for that to land;
/// with no `cancel` the work only reads, so it is dropped.
pub(crate) async fn until_stopped(
    work: impl Future<Output = Result<String, CliError>>,
    cancel: Option<&CancelHandle>,
    timeout: Duration,
) -> Result<String, CliError> {
    tokio::pin!(work);
    let stopped = tokio::select! {
        result = &mut work => return result,
        () = tokio::time::sleep(timeout) => ErrorKind::Timeout,
        signal = tokio::signal::ctrl_c() => {
            if let Err(error) = signal {
                tracing::warn!(%error, "could not listen for Ctrl+C");
            }
            ErrorKind::Interrupted
        }
    };
    let timed_out = stopped == ErrorKind::Timeout;
    let Some(cancel) = cancel else {
        let error = CliError::new(
            stopped,
            if timed_out {
                format!("stopped after {} s", timeout.as_secs())
            } else {
                "stopped by Ctrl+C".to_owned()
            },
        );
        return Err(if timed_out {
            error.with_hint("Narrow the request, or pass a larger --timeout if the user agrees")
        } else {
            error
        });
    };
    cancel.cancel();
    let landed = tokio::time::timeout(CANCEL_GRACE, &mut work).await.is_ok();
    let message = if timed_out {
        format!("stopped after {} s", timeout.as_secs())
    } else {
        "stopped by Ctrl+C".to_owned()
    };
    let error = CliError::new(stopped, message);
    Err(if landed && timed_out {
        error.with_hint("The query was cancelled on the server. Narrow it, or pass a larger --timeout if the user agrees")
    } else if landed {
        error.with_hint("The query was cancelled on the server")
    } else {
        error.with_hint("The cancel was sent but the server had not answered; the query may still be running there")
    })
}

/// `schema`: the database's tables and views with their columns, names only
/// when there are many, or one table whole.
async fn schema(
    connection: &mut Connection,
    name: &str,
    driver: DriverKind,
    database: &str,
    table: Option<&str>,
) -> Result<String, CliError> {
    let query_error = |error: sql_db::QueryError| CliError::from_query(&error);
    let Some(database) = catalog_database(driver, database) else {
        let databases = connection.list_databases().await.map_err(query_error)?;
        return Ok(json!({
            "connection": name,
            "databases": databases,
            "hint": "Pass --database NAME to list one database's tables",
        })
        .to_string());
    };
    let objects = connection
        .list_objects(&database)
        .await
        .map_err(query_error)?;
    if let Some(table) = table {
        let object = find_object(&objects, table)?;
        let columns = connection
            .list_columns(&database, object)
            .await
            .map_err(query_error)?;
        let columns: Vec<Json> = columns
            .iter()
            .map(|column| json!({ "name": column.name, "type": column.type_name, "nullable": column.nullable }))
            .collect();
        return Ok(json!({
            "connection": name,
            "database": database,
            "table": {
                "schema": object.schema,
                "name": object.name,
                "kind": kind_name(object.kind),
                "columns": columns,
            },
        })
        .to_string());
    }
    let columns = connection
        .list_all_columns(&database)
        .await
        .map_err(query_error)?;
    Ok(catalog(name, &database, &objects, &columns).to_string())
}

/// The database a catalog command reads: SQLite's `main`, or the one asked for.
fn catalog_database(driver: DriverKind, database: &str) -> Option<String> {
    match (driver, database) {
        (DriverKind::Sqlite, "") => Some("main".to_owned()),
        (DriverKind::SqlServer | DriverKind::Fabric | DriverKind::Snowflake, "") => None,
        (_, database) => Some(database.to_owned()),
    }
}

/// `profile`: the table is looked up in the catalog first, so the generated
/// SQL only ever names a table that exists.
async fn profile(
    connection: &mut Connection,
    name: &str,
    driver: DriverKind,
    database: &str,
    table: &str,
    cancel: &CancelHandle,
) -> Result<String, CliError> {
    let query_error = |error: sql_db::QueryError| CliError::from_query(&error);
    let Some(database) = catalog_database(driver, database) else {
        return Err(CliError::argument("this connection has no database")
            .with_hint("Pass --database DB; `querent-cli schema -c NAME` lists them"));
    };
    let objects = connection
        .list_objects(&database)
        .await
        .map_err(query_error)?;
    let object = find_object(&objects, table)?;
    let columns: Vec<Column> = connection
        .list_columns(&database, object)
        .await
        .map_err(query_error)?
        .into_iter()
        .map(|column| Column {
            name: column.name,
            type_name: column.type_name,
        })
        .collect();
    let started = Instant::now();
    let profile = connection
        .profile(
            driver.dialect(),
            ProfileSource::Table(object),
            &columns,
            cancel,
        )
        .await
        .map_err(query_error)?;
    let columns: Vec<Json> = profile
        .columns
        .iter()
        .map(|column| {
            let mut entry = json!({
                "name": column.name,
                "type": column.type_name,
                "count": column.count,
                "nulls": column.nulls,
            });
            if let Some(distinct) = column.distinct {
                entry["distinct"] = Json::from(distinct);
            }
            if let Some(min) = &column.min {
                entry["min"] = sql_db::json_value(min);
            }
            if let Some(max) = &column.max {
                entry["max"] = sql_db::json_value(max);
            }
            if let Some([p25, p50, p75]) = column.quartiles {
                entry["quartiles"] = json!({ "p25": p25, "p50": p50, "p75": p75 });
            }
            entry
        })
        .collect();
    Ok(json!({
        "connection": name,
        "database": database,
        "table": { "schema": object.schema, "name": object.name, "kind": kind_name(object.kind) },
        "rows": profile.rows,
        "columns": columns,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
    .to_string())
}

fn plan_json(node: &PlanNode) -> Json {
    let mut entry = json!({ "operator": node.operator });
    if let Some(object) = &node.object {
        entry["object"] = Json::from(object.as_str());
    }
    if let Some(detail) = &node.detail {
        entry["detail"] = Json::from(detail.as_str());
    }
    if let Some(cost) = node.cost {
        entry["cost"] = Json::from(cost);
    }
    if let Some(rows) = node.rows {
        entry["rows"] = Json::from(rows);
    }
    if let Some(rows) = node.actual_rows {
        entry["actual_rows"] = Json::from(rows);
    }
    if let Some(milliseconds) = node.actual_ms {
        entry["actual_ms"] = Json::from(milliseconds);
    }
    if !node.children.is_empty() {
        entry["children"] = node.children.iter().map(plan_json).collect();
    }
    entry
}

fn find_object<'a>(
    objects: &'a [CatalogObject],
    table: &str,
) -> Result<&'a CatalogObject, CliError> {
    let (schema, name) = match table.split_once('.') {
        Some((schema, name)) => (Some(schema), name),
        None => (None, table),
    };
    let found = |exact: bool| {
        objects.iter().find(|object| {
            let same = |left: &str, right: &str| {
                if exact {
                    left == right
                } else {
                    left.eq_ignore_ascii_case(right)
                }
            };
            matches!(object.kind, ObjectKind::Table | ObjectKind::View)
                && same(&object.name, name)
                && schema.is_none_or(|schema| same(&object.schema, schema))
        })
    };
    found(true).or_else(|| found(false)).ok_or_else(|| {
        CliError::new(
            ErrorKind::UnknownTable,
            format!("no table or view is named {table:?}"),
        )
        .with_hint("Run `querent-cli schema -c NAME` to list the tables and views; write SCHEMA.TABLE when a name is in several schemas")
    })
}

fn kind_name(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Table => "table",
        ObjectKind::View => "view",
        ObjectKind::Procedure => "procedure",
        ObjectKind::Function => "function",
    }
}

fn columns_of<'a>(
    columns: &'a [SchemaColumn],
    object: &'a CatalogObject,
) -> impl Iterator<Item = &'a SchemaColumn> {
    columns
        .iter()
        .filter(move |column| column.schema == object.schema && column.table == object.name)
}

/// Every table and view with its columns, or only their names and column
/// counts past [`FULL_SCHEMA_OBJECTS`] or [`FULL_SCHEMA_COLUMNS`].
fn catalog(
    name: &str,
    database: &str,
    objects: &[CatalogObject],
    columns: &[SchemaColumn],
) -> Json {
    let relations: Vec<&CatalogObject> = objects
        .iter()
        .filter(|object| matches!(object.kind, ObjectKind::Table | ObjectKind::View))
        .collect();
    let routines = objects.len() - relations.len();
    let full = relations.len() <= FULL_SCHEMA_OBJECTS && columns.len() <= FULL_SCHEMA_COLUMNS;
    let listed: Vec<Json> = relations
        .iter()
        .take(MAX_LISTED_OBJECTS)
        .map(|object| {
            let mut entry = json!({
                "schema": object.schema,
                "name": object.name,
                "kind": kind_name(object.kind),
                "column_count": columns_of(columns, object).count(),
            });
            if full {
                entry["columns"] = columns_of(columns, object)
                    .map(|column| json!({ "name": column.column.name, "type": column.column.type_name, "nullable": column.column.nullable }))
                    .collect();
            }
            entry
        })
        .collect();
    let mut body = json!({
        "connection": name,
        "database": database,
        "detail": if full { "full" } else { "summary" },
        "relations": listed,
        "routines": routines,
    });
    if relations.len() > MAX_LISTED_OBJECTS {
        body["omitted"] = Json::from(relations.len() - MAX_LISTED_OBJECTS);
    }
    if !full {
        body["hint"] =
            Json::from("Too many to list with columns; pass --table NAME for one table's columns");
    }
    body
}

#[cfg(test)]
mod tests {
    use sql_db::ColumnInfo;

    use super::*;

    fn object(schema: &str, name: &str, kind: ObjectKind) -> CatalogObject {
        CatalogObject {
            schema: schema.to_owned(),
            name: name.to_owned(),
            kind,
        }
    }

    fn column(table: &str, name: &str) -> SchemaColumn {
        SchemaColumn {
            schema: "dbo".to_owned(),
            table: table.to_owned(),
            column: ColumnInfo {
                name: name.to_owned(),
                type_name: "int".to_owned(),
                nullable: false,
            },
        }
    }

    #[test]
    fn a_small_catalog_lists_columns_and_a_large_one_only_names() {
        let objects = vec![
            object("dbo", "orders", ObjectKind::Table),
            object("dbo", "totals", ObjectKind::View),
            object("dbo", "refresh", ObjectKind::Procedure),
        ];
        let columns = vec![column("orders", "id"), column("orders", "amount")];
        let small = catalog("w", "sales", &objects, &columns);
        assert_eq!(small["detail"], "full");
        assert_eq!(small["routines"], 1);
        assert_eq!(small["relations"][0]["columns"][1]["name"], "amount");
        assert_eq!(small["relations"][1]["column_count"], 0);

        let many: Vec<CatalogObject> = (0..=FULL_SCHEMA_OBJECTS)
            .map(|index| object("dbo", &format!("t{index}"), ObjectKind::Table))
            .collect();
        let large = catalog("w", "sales", &many, &columns);
        assert_eq!(large["detail"], "summary");
        assert!(large["relations"][0].get("columns").is_none());
        assert!(large["hint"].as_str().unwrap().contains("--table"));
    }

    #[test]
    fn finds_a_table_by_name_or_schema_and_name() {
        let objects = vec![
            object("sales", "Orders", ObjectKind::Table),
            object("archive", "orders", ObjectKind::Table),
            object("dbo", "load", ObjectKind::Procedure),
        ];
        assert_eq!(find_object(&objects, "orders").unwrap().schema, "archive");
        assert_eq!(
            find_object(&objects, "sales.orders").unwrap().schema,
            "sales"
        );
        assert_eq!(
            find_object(&objects, "load").unwrap_err().kind,
            ErrorKind::UnknownTable
        );
    }

    #[test]
    fn only_postgres_and_sqlite_refuse_writes_on_the_server() {
        let enforced: Vec<bool> = DriverKind::ALL
            .into_iter()
            .map(enforces_read_only)
            .collect();
        assert_eq!(
            DriverKind::ALL
                .into_iter()
                .zip(enforced)
                .filter(|(_, enforced)| *enforced)
                .map(|(driver, _)| driver)
                .collect::<Vec<_>>(),
            [DriverKind::Postgres, DriverKind::Sqlite]
        );
    }

    #[test]
    fn connections_list_their_group_and_agent_access() {
        let connection = |name: &str, group: Option<&str>, driver, agent_access| SavedConnection {
            name: name.to_owned(),
            group: group.map(str::to_owned),
            environment: sql_config::Environment::Normal,
            access: sql_config::Access::ReadWrite,
            agent_access,
            settings: sql_db::ConnectionSettings::new(driver),
        };
        let json = connections_json(&[
            connection(
                "pg",
                Some("Agents"),
                DriverKind::Postgres,
                AgentAccess::ReadOnly,
            ),
            connection("dw", None, DriverKind::SqlServer, AgentAccess::Off),
        ]);
        let listed = json["connections"].as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0]["group"], "Agents");
        assert_eq!(listed[0]["agent_access"], "read_only");
        assert_eq!(listed[0]["read_only_enforced"], true);
        assert!(listed[0].get("note").is_none());
        assert_eq!(listed[1]["group"], Json::Null);
        assert_eq!(listed[1]["agent_access"], "off");
        assert_eq!(listed[1]["read_only_enforced"], false);
        assert!(listed[1]["note"].is_string());
    }
}
