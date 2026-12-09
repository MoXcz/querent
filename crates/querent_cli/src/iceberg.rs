//! `iceberg`: the REST catalogs saved in Querent: namespaces, tables, their
//! metadata and files, and a table's first rows. Only catalogs with agent access.

use std::time::Duration;

use serde_json::{Value as Json, json};
use sql_config::AgentAccess;
use sql_config::iceberg::SavedCatalog;
use sql_iceberg::{Catalog, CatalogConfig, PreviewScope, TableInfo};

use crate::error::{CliError, ErrorKind};

/// Files listed before the answer says `truncated`.
const MAX_FILES: usize = 1_000;
/// Namespaces walked below the top before stopping.
const MAX_NAMESPACE_DEPTH: usize = 4;
/// Rows a preview reads at most, so a large `--limit` cannot fill memory.
pub const MAX_PREVIEW_ROWS: usize = 10_000;

#[derive(Debug)]
pub enum IcebergWork {
    Tables {
        namespace: Option<Vec<String>>,
    },
    Table {
        table: String,
    },
    Files {
        table: String,
        snapshot: Option<i64>,
    },
    Preview {
        table: String,
        snapshot: Option<i64>,
        limit: usize,
    },
}

#[derive(Debug)]
pub struct IcebergRequest {
    pub catalog: String,
    pub timeout: Duration,
    pub work: IcebergWork,
}

fn saved_catalogs() -> Result<Vec<SavedCatalog>, CliError> {
    sql_config::iceberg::read(&crate::run::config_dir()?).map_err(|error| {
        CliError::new(ErrorKind::Config, format!("{error:#}"))
            .with_hint("Open Querent once so it rewrites its session file")
    })
}

/// `iceberg catalogs`: every saved catalog, without its credential.
pub fn list_catalogs() -> Result<String, CliError> {
    Ok(catalogs_json(&saved_catalogs()?).to_string())
}

fn catalogs_json(catalogs: &[SavedCatalog]) -> Json {
    let listed: Vec<Json> = catalogs
        .iter()
        .map(|catalog| {
            json!({
                "name": catalog.name,
                "uri": without_secrets(&catalog.uri),
                "warehouse": (!catalog.warehouse.is_empty()).then_some(&catalog.warehouse),
                "agent_access": catalog.agent_access,
            })
        })
        .collect();
    json!({ "catalogs": listed })
}

/// `uri` without a user, password or query, which can carry a token.
fn without_secrets(uri: &str) -> String {
    let uri = uri.split(['?', '#']).next().unwrap_or_default();
    match uri.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            format!("{scheme}://{host}{path}")
        }
        None => uri.to_owned(),
    }
}

/// The saved catalog named `name`, if agents may read it.
fn usable(catalogs: Vec<SavedCatalog>, name: &str) -> Result<SavedCatalog, CliError> {
    let names: Vec<String> = catalogs
        .iter()
        .map(|catalog| catalog.name.clone())
        .collect();
    let catalog = catalogs
        .into_iter()
        .find(|catalog| catalog.name == name)
        .ok_or_else(|| {
            CliError::new(
                ErrorKind::UnknownCatalog,
                format!("no Iceberg catalog is named {name:?}"),
            )
            .with_hint(if names.is_empty() {
                "No catalogs are saved; the user adds them in Querent's Iceberg sidebar".to_owned()
            } else {
                format!("Saved catalogs: {}", names.join(", "))
            })
        })?;
    if catalog.agent_access == AgentAccess::Off {
        return Err(CliError::new(
            ErrorKind::AgentAccessOff,
            format!("agents may not use the catalog {name:?}"),
        )
        .with_hint("Ask the user to edit the catalog in Querent and tick \"Agents\""));
    }
    Ok(catalog)
}

pub fn run(request: &IcebergRequest) -> Result<String, CliError> {
    let saved = usable(saved_catalogs()?, &request.catalog)?;
    let config_dir = crate::run::config_dir()?;
    sql_config::secrets::init(Some(&config_dir));
    let config = CatalogConfig {
        uri: saved.uri.clone(),
        warehouse: (!saved.warehouse.is_empty()).then(|| saved.warehouse.clone()),
        credential: sql_config::secrets::get(&sql_config::iceberg::secret_key(&saved.name)),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let work = async {
        let catalog = Catalog::connect(&config).await.map_err(catalog_error)?;
        let mut answer = match &request.work {
            IcebergWork::Tables { namespace } => tables(&catalog, namespace.as_deref()).await?,
            IcebergWork::Table { table } => table_json(&load(&catalog, table).await?),
            IcebergWork::Files { table, snapshot } => {
                files(&load(&catalog, table).await?, *snapshot).await?
            }
            IcebergWork::Preview {
                table,
                snapshot,
                limit,
            } => preview(&load(&catalog, table).await?, *snapshot, *limit).await?,
        };
        answer["catalog"] = json!(saved.name);
        Ok(answer.to_string())
    };
    let answer = runtime.block_on(crate::run::until_stopped(work, None, request.timeout));
    runtime.shutdown_timeout(Duration::from_secs(1));
    answer
}

fn catalog_error(error: sql_iceberg::IcebergError) -> CliError {
    if error.is_not_found() {
        return CliError::new(ErrorKind::UnknownTable, error)
            .with_hint("Run querent-cli iceberg tables CATALOG to list them");
    }
    CliError::new(ErrorKind::Connect, error)
        .with_hint("Check the catalog in Querent's Iceberg sidebar; it reads the same settings")
}

/// `ns.sub.table` as its namespace and its name.
fn split_table(text: &str) -> Result<(Vec<String>, String), CliError> {
    let mut parts: Vec<String> = text.split('.').map(str::to_owned).collect();
    let name = parts.pop().unwrap_or_default();
    if parts.is_empty() || name.is_empty() || parts.iter().any(String::is_empty) {
        return Err(
            CliError::argument(format!("{text:?} is not NAMESPACE.TABLE"))
                .with_hint("Run querent-cli iceberg tables CATALOG to list them"),
        );
    }
    Ok((parts, name))
}

async fn load(catalog: &Catalog, table: &str) -> Result<TableInfo, CliError> {
    let (namespace, name) = split_table(table)?;
    catalog
        .table(&namespace, &name)
        .await
        .map_err(catalog_error)
}

async fn tables(catalog: &Catalog, start: Option<&[String]>) -> Result<Json, CliError> {
    let mut pending: Vec<(Vec<String>, usize)> = match start {
        Some(namespace) => vec![(namespace.to_vec(), 0)],
        None => catalog
            .namespaces(&[])
            .await
            .map_err(catalog_error)?
            .into_iter()
            .map(|namespace| (namespace, 0))
            .collect(),
    };
    let mut listed = Vec::new();
    let mut truncated = false;
    while let Some((namespace, depth)) = pending.pop() {
        let tables = catalog.tables(&namespace).await.map_err(catalog_error)?;
        let children = catalog
            .namespaces(&namespace)
            .await
            .map_err(catalog_error)?;
        if depth < MAX_NAMESPACE_DEPTH {
            pending.extend(children.into_iter().map(|child| (child, depth + 1)));
        } else if !children.is_empty() {
            truncated = true;
        }
        listed.push(json!({ "namespace": namespace.join("."), "tables": tables }));
    }
    listed.sort_by(|left, right| left["namespace"].as_str().cmp(&right["namespace"].as_str()));
    Ok(json!({ "namespaces": listed, "truncated": truncated }))
}

fn table_json(table: &TableInfo) -> Json {
    json!({
        "location": table.location,
        "format_version": table.format_version,
        "current_snapshot": table.current_snapshot,
        "fields": table.fields.iter().map(|field| json!({
            "id": field.id,
            "name": field.name,
            "type": field.type_name,
            "required": field.required,
        })).collect::<Vec<_>>(),
        "partition": table.partition.iter().map(|field| json!({
            "name": field.name,
            "transform": field.transform,
        })).collect::<Vec<_>>(),
        "properties": withheld(&table.properties),
        "snapshots": table.snapshots.iter().map(|snapshot| json!({
            "id": snapshot.id,
            "parent": snapshot.parent,
            "sequence_number": snapshot.sequence_number,
            "time": sql_iceberg::timestamp_text(snapshot.timestamp_ms),
            "operation": snapshot.operation,
            "summary": withheld(&snapshot.summary),
        })).collect::<Vec<_>>(),
    })
}

/// A property that may hold a credential, such as `s3.secret-access-key` or
/// `adls.account-key`. A key's id, such as `s3.access-key-id`, names no secret.
fn looks_secret(key: &str) -> bool {
    let key = key.to_lowercase();
    let words = [
        "secret",
        "password",
        "token",
        "credential",
        "sas",
        "authorization",
        "signature",
    ];
    words.iter().any(|word| key.contains(word))
        || (key.contains("key") && !key.ends_with("key-id") && !key.ends_with("key_id"))
}

/// Pairs as a JSON object, with values that look like credentials withheld.
fn withheld(pairs: &[(String, String)]) -> serde_json::Map<String, Json> {
    pairs
        .iter()
        .map(|(key, value)| {
            let value = if looks_secret(key) {
                "<withheld>"
            } else {
                value.as_str()
            };
            (key.clone(), Json::from(value))
        })
        .collect()
}

/// The snapshot asked for, which must be the table's, or the current one.
fn snapshot_of(table: &TableInfo, snapshot: Option<i64>) -> Result<i64, CliError> {
    let Some(snapshot) = snapshot else {
        return table
            .current_snapshot
            .ok_or_else(|| CliError::argument("the table has no snapshot yet, so no files"));
    };
    if table.snapshots.iter().any(|known| known.id == snapshot) {
        Ok(snapshot)
    } else {
        Err(
            CliError::argument(format!("the table has no snapshot {snapshot}"))
                .with_hint("Pick a snapshot id from querent-cli iceberg table"),
        )
    }
}

async fn files(table: &TableInfo, snapshot: Option<i64>) -> Result<Json, CliError> {
    let snapshot = snapshot_of(table, snapshot)?;
    let files = table
        .snapshot_files(snapshot)
        .await
        .map_err(catalog_error)?;
    let listed: Vec<Json> = files
        .iter()
        .take(MAX_FILES)
        .map(|file| {
            json!({
                "status": file.status,
                "content": file.content,
                "path": file.path,
                "format": file.format,
                "partition": file.partition,
                "records": file.record_count,
                "bytes": file.size_bytes,
            })
        })
        .collect();
    Ok(json!({
        "snapshot": snapshot,
        "files": listed,
        "file_count": files.len(),
        "truncated": files.len() > MAX_FILES,
    }))
}

async fn preview(table: &TableInfo, snapshot: Option<i64>, limit: usize) -> Result<Json, CliError> {
    let scope = match snapshot {
        Some(snapshot) => PreviewScope::Snapshot(snapshot_of(table, Some(snapshot))?),
        None => PreviewScope::Current,
    };
    let result = table.preview(&scope, limit).await.map_err(catalog_error)?;
    let columns: Vec<Json> = result
        .columns
        .iter()
        .map(|column| json!({ "name": column.name, "type": column.type_name }))
        .collect();
    let rows: Vec<Json> = result
        .rows
        .iter()
        .map(|row| Json::Array(row.iter().map(sql_db::json_value).collect()))
        .collect();
    Ok(json!({
        "snapshot": snapshot.or(table.current_snapshot),
        "columns": columns,
        "rows": rows,
        "row_count": result.rows.len(),
        "truncated": result.truncated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(name: &str, agent_access: AgentAccess) -> SavedCatalog {
        SavedCatalog {
            name: name.to_owned(),
            uri: "http://localhost:8181".to_owned(),
            warehouse: String::new(),
            agent_access,
        }
    }

    #[test]
    fn only_catalogs_with_agent_access_are_usable() {
        let saved = || {
            vec![
                catalog("lake", AgentAccess::ReadOnly),
                catalog("private", AgentAccess::Off),
            ]
        };
        assert_eq!(usable(saved(), "lake").unwrap().name, "lake");
        assert_eq!(
            usable(saved(), "private").unwrap_err().kind,
            ErrorKind::AgentAccessOff
        );
        let unknown = usable(saved(), "nope").unwrap_err();
        assert_eq!(unknown.kind, ErrorKind::UnknownCatalog);
        assert!(unknown.hint.unwrap().contains("lake, private"));
        let listed = catalogs_json(&saved());
        assert_eq!(listed["catalogs"][0]["agent_access"], "read_only");
        assert_eq!(listed["catalogs"][1]["agent_access"], "off");
        assert_eq!(listed["catalogs"][0]["warehouse"], Json::Null);
    }

    #[test]
    fn a_table_name_needs_a_namespace() {
        assert_eq!(
            split_table("transit.rail.services").unwrap(),
            (
                vec!["transit".to_owned(), "rail".to_owned()],
                "services".to_owned()
            )
        );
        assert!(split_table("services").is_err());
        assert!(split_table("transit..services").is_err());
        assert!(looks_secret("s3.secret-access-key"));
        assert!(looks_secret("adls.account-key"));
        assert!(looks_secret("s3.session-token"));
        assert!(!looks_secret("s3.access-key-id"));
        assert!(!looks_secret("write.format.default"));
        assert_eq!(
            without_secrets("https://user:pass@lake.example/catalog?token=abc"),
            "https://lake.example/catalog"
        );
        assert_eq!(
            without_secrets("http://localhost:8181"),
            "http://localhost:8181"
        );
    }
}
