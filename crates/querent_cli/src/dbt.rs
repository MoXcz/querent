//! `dbt`: a dbt project as dbt left it in `target/`: its nodes, their lineage
//! and their SQL with every `ref()` resolved. Reads files only; no server, no dbt.

use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use sql_dbt::{Direction, Node, Project, ResourceType, SqlOrigin};

use crate::error::{CliError, ErrorKind};

/// How deep below the working folder a project is looked for, as the app does.
const SEARCH_DEPTH: usize = 4;

#[derive(Debug)]
pub enum DbtWork {
    List {
        filter: Option<String>,
        kind: Option<ResourceType>,
    },
    Show {
        node: String,
    },
    Lineage {
        node: String,
        directions: Vec<Direction>,
        every_step: bool,
    },
}

pub fn run(project: Option<&Path>, work: &DbtWork) -> Result<String, CliError> {
    let root = match project {
        Some(root) => root.to_path_buf(),
        None => find_project(&std::env::current_dir()?)?,
    };
    let project = sql_dbt::load(&root).map_err(|error| match error {
        sql_dbt::LoadError::NoManifest => CliError::new(ErrorKind::NoManifest, error).with_hint(
            "Ask the user to run `dbt parse` (or `dbt compile` for compiled SQL) in the project",
        ),
        sql_dbt::LoadError::Read { .. } | sql_dbt::LoadError::Parse { .. } => {
            CliError::new(ErrorKind::Io, error)
        }
    })?;
    let answer = match work {
        DbtWork::List { filter, kind } => list(&project, filter.as_deref(), *kind),
        DbtWork::Show { node } => show(&project, find_node(&project, node)?),
        DbtWork::Lineage {
            node,
            directions,
            every_step,
        } => lineage(
            &project,
            find_node(&project, node)?,
            directions,
            *every_step,
        ),
    };
    Ok(answer.to_string())
}

fn find_project(start: &Path) -> Result<PathBuf, CliError> {
    let mut found = sql_dbt::find_projects(&[start.to_path_buf()], SEARCH_DEPTH);
    match found.len() {
        0 => Err(
            CliError::argument("no dbt project here or in the folders below")
                .with_hint("Pass --project with the folder holding dbt_project.yml"),
        ),
        1 => Ok(found.remove(0)),
        _ => {
            let listed: Vec<String> = found
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            Err(
                CliError::argument("more than one dbt project here; pick one with --project")
                    .with_hint(format!("Projects: {}", listed.join(", "))),
            )
        }
    }
}

/// The project's node named by its unique id, `source.table`, or name.
fn find_node<'a>(project: &'a Project, wanted: &str) -> Result<&'a Node, CliError> {
    if let Some(node) = project.manifest.nodes.get(wanted) {
        return Ok(node);
    }
    let matching: Vec<&Node> = project
        .manifest
        .nodes
        .values()
        .filter(|node| node.package_name == project.name)
        // A source answers to `source.table` only, so a model keeps its bare name.
        .filter(|node| node.display_name() == wanted)
        .filter(|node| node.resource_type != ResourceType::Test)
        .collect();
    match matching.as_slice() {
        [node] => Ok(node),
        [] => Err(CliError::new(
            ErrorKind::UnknownNode,
            format!("no dbt node is named {wanted:?}"),
        )
        .with_hint("Run querent-cli dbt list --filter PART_OF_NAME to find it")),
        several => {
            let ids: Vec<&str> = several.iter().map(|node| node.unique_id.as_str()).collect();
            Err(
                CliError::argument(format!("{wanted:?} names more than one node"))
                    .with_hint(format!("Pass one of: {}", ids.join(", "))),
            )
        }
    }
}

/// A node as a list entry: enough to pick it and to query what it built.
fn summary(project: &Project, node: &Node) -> Json {
    json!({
        "unique_id": node.unique_id,
        "kind": node.resource_type.singular_label(),
        "name": node.display_name(),
        "folder": sql_dbt::folder_of(node),
        "materialized": node.materialized,
        "tags": node.tags,
        "relation_name": node.relation_name,
        "stale": project.stale.contains(&node.unique_id),
    })
}

fn project_json(project: &Project) -> Json {
    json!({
        "name": project.name,
        "root": project.root,
        "adapter": project.manifest.adapter_type,
        "has_catalog": project.has_catalog,
    })
}

fn list(project: &Project, filter: Option<&str>, kind: Option<ResourceType>) -> Json {
    let filter = filter.unwrap_or_default().to_lowercase();
    let kinds: Vec<ResourceType> = match kind {
        Some(kind) => vec![kind],
        None => ResourceType::SHOWN
            .into_iter()
            .filter(|kind| kind.is_relation())
            .collect(),
    };
    let nodes: Vec<Json> = kinds
        .into_iter()
        .flat_map(|kind| project.nodes_of(kind))
        .filter(|node| sql_dbt::matches_filter(node, &filter))
        .map(|node| summary(project, node))
        .collect();
    json!({ "project": project_json(project), "nodes": nodes })
}

fn show(project: &Project, node: &Node) -> Json {
    let mut shown = summary(project, node);
    shown["description"] = json!(node.description);
    shown["file"] = json!(project.file_of(node));
    shown["columns"] = node
        .columns
        .iter()
        .map(|column| {
            json!({
                "name": column.name,
                "type": column.data_type,
                "description": column.description,
            })
        })
        .collect();
    let direct = |direction| -> Vec<Json> {
        project
            .lineage(&node.unique_id, direction)
            .into_iter()
            .map(|related| reference(related, 1))
            .collect()
    };
    shown["upstream"] = json!(direct(Direction::Upstream));
    shown["downstream"] = json!(direct(Direction::Downstream));
    if Project::has_sql_file(node) {
        match project.preview_sql(node) {
            Ok(preview) => {
                shown["sql"] = json!({
                    "text": preview.sql,
                    "origin": match preview.origin {
                        SqlOrigin::Compiled => "compiled",
                        SqlOrigin::Rendered => "rendered",
                    },
                    "stale": preview.stale,
                });
            }
            Err(error) => shown["sql_error"] = json!(error.to_string()),
        }
    }
    json!({ "project": project_json(project), "node": shown })
}

fn reference(node: &Node, steps: usize) -> Json {
    json!({
        "unique_id": node.unique_id,
        "kind": node.resource_type.singular_label(),
        "name": node.display_name(),
        "steps": steps,
    })
}

fn lineage(project: &Project, node: &Node, directions: &[Direction], every_step: bool) -> Json {
    let mut answer = json!({
        "project": project_json(project),
        "node": reference(node, 0),
    });
    for direction in directions {
        let related: Vec<Json> = if every_step {
            project
                .lineage_all(&node.unique_id, *direction)
                .into_iter()
                .map(|(related, steps)| reference(related, steps))
                .collect()
        } else {
            project
                .lineage(&node.unique_id, *direction)
                .into_iter()
                .map(|related| reference(related, 1))
                .collect()
        };
        let key = match direction {
            Direction::Upstream => "upstream",
            Direction::Downstream => "downstream",
        };
        answer[key] = json!(related);
    }
    answer
}

/// `model`, `source` and so on, as `--kind` takes them.
pub fn parse_kind(text: &str) -> Result<ResourceType, CliError> {
    ResourceType::SHOWN
        .into_iter()
        .find(|kind| kind.singular_label() == text)
        .ok_or_else(|| {
            CliError::argument(format!("unknown kind {text:?}"))
                .with_hint("Use model, source, seed, snapshot, test, analysis, macro or exposure")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three models and a source: `raw.orders` -> `stg_orders` -> `orders` -> `revenue`.
    fn project() -> (PathBuf, Project) {
        let root = std::env::temp_dir().join(format!("querent-cli-dbt-{}", std::process::id()));
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("dbt_project.yml"), "name: shop\n").unwrap();
        let node = |id: &str, kind: &str, name: &str, path: &str, code: &str| {
            json!({
                "unique_id": id, "resource_type": kind, "name": name, "package_name": "shop",
                "original_file_path": path, "raw_code": code, "config": { "materialized": "view" },
                "relation_name": format!("\"db\".\"main\".\"{name}\""), "tags": ["finance"],
            })
        };
        let manifest = json!({
            "metadata": { "project_name": "shop", "adapter_type": "postgres" },
            "nodes": {
                "model.shop.stg_orders": node("model.shop.stg_orders", "model", "stg_orders", "models/staging/stg_orders.sql", "select * from {{ source('raw', 'orders') }}"),
                "model.shop.orders": node("model.shop.orders", "model", "orders", "models/orders.sql", "select * from {{ ref('stg_orders') }}"),
                "model.shop.revenue": node("model.shop.revenue", "model", "revenue", "models/revenue.sql", "select sum(amount) from {{ ref('orders') }}"),
            },
            "sources": {
                "source.shop.raw.orders": {
                    "unique_id": "source.shop.raw.orders", "resource_type": "source", "name": "orders",
                    "source_name": "raw", "package_name": "shop", "original_file_path": "models/sources.yml",
                    "relation_name": "\"db\".\"raw\".\"orders\"",
                },
            },
            "parent_map": {
                "model.shop.stg_orders": ["source.shop.raw.orders"],
                "model.shop.orders": ["model.shop.stg_orders"],
                "model.shop.revenue": ["model.shop.orders"],
            },
            "child_map": {
                "source.shop.raw.orders": ["model.shop.stg_orders"],
                "model.shop.stg_orders": ["model.shop.orders"],
                "model.shop.orders": ["model.shop.revenue"],
            },
        });
        std::fs::write(root.join("target/manifest.json"), manifest.to_string()).unwrap();
        let project = sql_dbt::load(&root).unwrap();
        (root, project)
    }

    #[test]
    fn lists_shows_and_follows_lineage() {
        let (root, project) = project();
        let listed = list(&project, Some("ORDERS"), None);
        let names: Vec<&str> = listed["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(names.contains(&"raw.orders"));
        assert_eq!(
            list(&project, None, Some(ResourceType::Source))["nodes"][0]["kind"],
            "source"
        );

        let orders = find_node(&project, "orders").unwrap();
        let shown = show(&project, orders);
        assert_eq!(shown["node"]["upstream"][0]["name"], "stg_orders");
        assert_eq!(shown["node"]["downstream"][0]["name"], "revenue");
        assert_eq!(shown["node"]["sql"]["origin"], "rendered");
        assert!(
            shown["node"]["sql"]["text"]
                .as_str()
                .unwrap()
                .contains("stg_orders")
        );
        assert!(
            !shown["node"]["sql"]["text"]
                .as_str()
                .unwrap()
                .contains("ref(")
        );

        let revenue = find_node(&project, "model.shop.revenue").unwrap();
        let all = lineage(&project, revenue, &[Direction::Upstream], true);
        let steps: Vec<(String, u64)> = all["upstream"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| {
                (
                    node["name"].as_str().unwrap().to_owned(),
                    node["steps"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            steps,
            [
                ("orders".to_owned(), 1),
                ("stg_orders".to_owned(), 2),
                ("raw.orders".to_owned(), 3)
            ]
        );
        assert!(all.get("downstream").is_none());

        assert_eq!(
            find_node(&project, "nope").unwrap_err().kind,
            ErrorKind::UnknownNode
        );
        assert_eq!(
            find_node(&project, "raw.orders").unwrap().resource_type,
            ResourceType::Source
        );
        // `orders` is both the model and the source table, but only the model is named so bare.
        assert_eq!(
            find_node(&project, "orders").unwrap().resource_type,
            ResourceType::Model
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_project_without_a_manifest_says_to_parse_it() {
        let root =
            std::env::temp_dir().join(format!("querent-cli-dbt-empty-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("dbt_project.yml"), "name: empty\n").unwrap();
        let error = run(
            Some(&root),
            &DbtWork::List {
                filter: None,
                kind: None,
            },
        )
        .unwrap_err();
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(error.kind, ErrorKind::NoManifest);
        assert!(error.hint.unwrap().contains("dbt parse"));
    }
}
