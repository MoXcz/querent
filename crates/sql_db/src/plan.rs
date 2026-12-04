//! Estimated query plans, read from each database's own format into one tree.

use crate::catalog::Dialect;
use crate::{CancelHandle, Connection, QueryError, ResultSet, Value};

/// One step of a plan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanNode {
    /// What the step does: `Seq Scan`, `Clustered Index Seek`, `SCAN orders`, `TableScan`.
    pub operator: String,
    /// The table or index it reads.
    pub object: Option<String>,
    /// A condition, join type or scan size worth showing beside it.
    pub detail: Option<String>,
    /// Estimated cost of this step and everything under it, in the server's units.
    pub cost: Option<f64>,
    /// Estimated rows it returns.
    pub rows: Option<f64>,
    /// Rows it returned, in an actual plan.
    pub actual_rows: Option<f64>,
    /// Milliseconds it took, in an actual plan: with everything under it,
    /// unless `time_is_own`.
    pub actual_ms: Option<f64>,
    /// SQL Server's batch mode times each step alone.
    pub time_is_own: bool,
    pub children: Vec<PlanNode>,
}

/// An estimated plan runs nothing; an actual plan runs the statement and times it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlanMode {
    #[default]
    Estimated,
    Actual,
}

impl PlanNode {
    /// This step's cost without its children's, never below zero.
    #[must_use]
    pub fn own_cost(&self) -> Option<f64> {
        let below: f64 = self.children.iter().filter_map(|child| child.cost).sum();
        self.cost.map(|cost| (cost - below).max(0.0))
    }

    /// This step's time without its children's, in an actual plan.
    #[must_use]
    pub fn own_ms(&self) -> Option<f64> {
        if self.time_is_own {
            return self.actual_ms;
        }
        let below: f64 = self
            .children
            .iter()
            .filter_map(|child| child.actual_ms)
            .sum();
        self.actual_ms.map(|time| (time - below).max(0.0))
    }

    /// Each step with its depth, parents first.
    #[must_use]
    pub fn flatten(&self) -> Vec<(usize, &PlanNode)> {
        let mut steps = Vec::new();
        let mut pending = vec![(0, self)];
        while let Some((depth, node)) = pending.pop() {
            steps.push((depth, node));
            pending.extend(node.children.iter().rev().map(|child| (depth + 1, child)));
        }
        steps
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// One tree per statement; SQL Server plans a whole batch.
    pub roots: Vec<PlanNode>,
    /// The plan as the server sent it: XML, JSON or SQLite's rows as text.
    pub raw: String,
    pub mode: PlanMode,
}

impl Plan {
    /// The slowest root's time, in an actual plan.
    #[must_use]
    pub fn total_ms(&self) -> Option<f64> {
        self.roots
            .iter()
            .filter_map(|root| root.actual_ms)
            .reduce(f64::max)
    }

    /// The most expensive root's cost, which the cost bars are relative to.
    #[must_use]
    pub fn total_cost(&self) -> Option<f64> {
        self.roots
            .iter()
            .filter_map(|root| root.cost)
            .reduce(f64::max)
    }
}

/// Why a plan could not be read.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("the plan is not valid XML: {0}")]
    Xml(#[from] roxmltree::Error),
    #[error("the plan is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the plan has an unexpected shape: {0}")]
    Shape(&'static str),
}

impl From<PlanError> for QueryError {
    fn from(error: PlanError) -> Self {
        QueryError::Server(error.to_string())
    }
}

/// SQL Server's `SHOWPLAN_XML`: a `RelOp` tree under each statement.
pub fn parse_showplan_xml(xml: &str) -> Result<Plan, PlanError> {
    let document = roxmltree::Document::parse(xml)?;
    let roots = document
        .descendants()
        .filter(|node| node.has_tag_name_local("StmtSimple"))
        .map(|statement| {
            let top = statement
                .descendants()
                .find(|node| node.has_tag_name_local("RelOp"));
            match top {
                Some(top) => showplan_node(top),
                None => PlanNode {
                    operator: statement
                        .attribute("StatementType")
                        .unwrap_or("Statement")
                        .to_owned(),
                    cost: number_attribute(statement, "StatementSubTreeCost"),
                    rows: number_attribute(statement, "StatementEstRows"),
                    ..PlanNode::default()
                },
            }
        })
        .collect();
    Ok(Plan {
        roots,
        raw: xml.to_owned(),
        mode: PlanMode::Estimated,
    })
}

trait LocalName {
    fn has_tag_name_local(&self, name: &str) -> bool;
}

impl LocalName for roxmltree::Node<'_, '_> {
    fn has_tag_name_local(&self, name: &str) -> bool {
        self.is_element() && self.tag_name().name() == name
    }
}

fn number_attribute(node: roxmltree::Node<'_, '_>, name: &str) -> Option<f64> {
    node.attribute(name)?.parse().ok()
}

fn showplan_node(relop: roxmltree::Node<'_, '_>) -> PlanNode {
    let physical = relop.attribute("PhysicalOp").unwrap_or("?");
    let logical = relop.attribute("LogicalOp").unwrap_or(physical);
    let operator = if logical == physical {
        physical.to_owned()
    } else {
        format!("{physical} ({logical})")
    };
    // Elements of this step only: a nested RelOp starts the next step.
    let own: Vec<roxmltree::Node<'_, '_>> = own_descendants(relop);
    let object = own
        .iter()
        .find(|node| node.has_tag_name_local("Object"))
        .and_then(|object| {
            let table = object.attribute("Table")?.trim_matches(['[', ']']);
            Some(match object.attribute("Index") {
                Some(index) => format!("{table}.{}", index.trim_matches(['[', ']'])),
                None => table.to_owned(),
            })
        });
    let detail = own
        .iter()
        .find(|node| node.has_tag_name_local("Predicate") || node.has_tag_name_local("SeekKeys"))
        .and_then(|predicate| {
            predicate
                .descendants()
                .find(|node| node.has_tag_name_local("ScalarOperator"))
        })
        .and_then(|scalar| scalar.attribute("ScalarString"))
        .map(str::to_owned);
    let children = child_relops(relop).map(showplan_node).collect();
    // One counter per thread: rows add up, and the slowest thread is the step's time.
    let counters: Vec<roxmltree::Node<'_, '_>> = relop
        .children()
        .filter(|node| node.has_tag_name_local("RunTimeInformation"))
        .flat_map(|information| information.children())
        .filter(|node| node.has_tag_name_local("RunTimeCountersPerThread"))
        .collect();
    let actual_rows = counters
        .iter()
        .filter_map(|counter| number_attribute(*counter, "ActualRows"))
        .reduce(|total, rows| total + rows);
    let actual_ms = counters
        .iter()
        .filter_map(|counter| number_attribute(*counter, "ActualElapsedms"))
        .reduce(f64::max);
    PlanNode {
        operator,
        object,
        detail,
        cost: number_attribute(relop, "EstimatedTotalSubtreeCost"),
        rows: number_attribute(relop, "EstimateRows"),
        actual_rows,
        actual_ms,
        time_is_own: counters
            .iter()
            .any(|counter| counter.attribute("ActualExecutionMode") == Some("Batch")),
        children,
    }
}

/// Descendants of `relop` that are not inside a nested `RelOp`.
fn own_descendants<'a, 'input>(
    relop: roxmltree::Node<'a, 'input>,
) -> Vec<roxmltree::Node<'a, 'input>> {
    let mut found = Vec::new();
    let mut pending: Vec<roxmltree::Node<'a, 'input>> = relop.children().collect();
    while let Some(node) = pending.pop() {
        if node.has_tag_name_local("RelOp") {
            continue;
        }
        found.push(node);
        pending.extend(node.children());
    }
    found
}

/// The nearest `RelOp`s under `relop`, in document order.
fn child_relops<'a, 'input>(
    relop: roxmltree::Node<'a, 'input>,
) -> impl Iterator<Item = roxmltree::Node<'a, 'input>> {
    relop.descendants().skip(1).filter(move |node| {
        node.has_tag_name_local("RelOp")
            && node
                .ancestors()
                .skip(1)
                .find(|ancestor| ancestor.has_tag_name_local("RelOp"))
                == Some(relop)
    })
}

/// PostgreSQL's `EXPLAIN (FORMAT JSON)`: `[{"Plan": {…, "Plans": […]}}]`.
pub fn parse_postgres_json(json: &str) -> Result<Plan, PlanError> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    let statements = value
        .as_array()
        .ok_or(PlanError::Shape("expected a list of plans"))?;
    let roots = statements
        .iter()
        .map(|statement| {
            statement
                .get("Plan")
                .map(postgres_node)
                .ok_or(PlanError::Shape("a statement has no Plan"))
        })
        .collect::<Result<_, _>>()?;
    Ok(Plan {
        roots,
        raw: json.to_owned(),
        mode: PlanMode::Estimated,
    })
}

fn postgres_node(node: &serde_json::Value) -> PlanNode {
    let text = |key: &str| node.get(key).and_then(serde_json::Value::as_str);
    let operator = text("Node Type").unwrap_or("?");
    let operator = match text("Join Type") {
        Some(join) => format!("{operator} ({join})"),
        None => operator.to_owned(),
    };
    let relation = text("Relation Name").map(|relation| match text("Schema") {
        Some(schema) => format!("{schema}.{relation}"),
        None => relation.to_owned(),
    });
    let object = match (relation, text("Index Name")) {
        (Some(relation), Some(index)) => Some(format!("{relation} using {index}")),
        (relation, index) => relation.or_else(|| index.map(str::to_owned)),
    };
    let detail = [
        "Index Cond",
        "Hash Cond",
        "Merge Cond",
        "Join Filter",
        "Filter",
        "Sort Key",
        "Group Key",
    ]
    .into_iter()
    .find_map(|key| {
        let value = node.get(key)?;
        let shown = match value {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Array(items) => items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            serde_json::Value::Null
            | serde_json::Value::Bool(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::Object(_) => return None,
        };
        Some(format!("{key}: {shown}"))
    });
    let children = node
        .get("Plans")
        .and_then(serde_json::Value::as_array)
        .map_or_default(|plans| plans.iter().map(postgres_node).collect());
    // Actual figures are per loop.
    let number = |key: &str| node.get(key).and_then(serde_json::Value::as_f64);
    let loops = number("Actual Loops").unwrap_or(1.);
    PlanNode {
        operator,
        object,
        detail,
        cost: number("Total Cost"),
        rows: number("Plan Rows"),
        actual_rows: number("Actual Rows").map(|rows| rows * loops),
        actual_ms: number("Actual Total Time").map(|time| time * loops),
        time_is_own: false,
        children,
    }
}

/// SQLite's `EXPLAIN QUERY PLAN` rows: `id`, `parent`, `notused`, `detail`.
/// SQLite estimates no costs or rows.
pub fn parse_sqlite_rows(result: &ResultSet) -> Result<Plan, PlanError> {
    let mut steps: Vec<(i64, i64, String)> = Vec::with_capacity(result.rows.len());
    for row in &result.rows {
        let (Some(Value::Int(id)), Some(Value::Int(parent)), Some(detail)) =
            (row.first(), row.get(1), row.get(3))
        else {
            return Err(PlanError::Shape("expected id, parent, notused, detail"));
        };
        steps.push((*id, *parent, detail.to_string()));
    }
    let raw = steps
        .iter()
        .map(|(id, parent, detail)| format!("{id}\t{parent}\t{detail}"))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Plan {
        roots: sqlite_children(&steps, 0),
        raw,
        mode: PlanMode::Estimated,
    })
}

fn sqlite_children(steps: &[(i64, i64, String)], parent: i64) -> Vec<PlanNode> {
    steps
        .iter()
        .filter(|(id, step_parent, _)| *step_parent == parent && *id != parent)
        .map(|(id, _, detail)| PlanNode {
            operator: detail.clone(),
            children: sqlite_children(steps, *id),
            ..PlanNode::default()
        })
        .collect()
}

/// Snowflake's `EXPLAIN USING JSON`: operations that name their parents by id.
/// Snowflake estimates partitions and bytes, not costs or rows.
pub fn parse_snowflake_json(json: &str) -> Result<Plan, PlanError> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    let groups = value
        .get("Operations")
        .and_then(serde_json::Value::as_array)
        .ok_or(PlanError::Shape("expected Operations"))?;
    let mut roots = Vec::new();
    for group in groups {
        let operations = group
            .as_array()
            .ok_or(PlanError::Shape("expected a list of operations"))?;
        roots.extend(snowflake_children(operations, None));
    }
    Ok(Plan {
        roots,
        raw: json.to_owned(),
        mode: PlanMode::Estimated,
    })
}

fn snowflake_children(operations: &[serde_json::Value], parent: Option<i64>) -> Vec<PlanNode> {
    operations
        .iter()
        .filter(|operation| {
            let parents = operation
                .get("parentOperators")
                .and_then(serde_json::Value::as_array);
            match (parent, parents) {
                (None, None) => true,
                (None, Some(parents)) => parents.is_empty(),
                (Some(_), None) => false,
                (Some(parent), Some(parents)) => {
                    parents.iter().any(|id| id.as_i64() == Some(parent))
                }
            }
        })
        .map(|operation| {
            let strings = |key: &str| {
                operation
                    .get(key)
                    .and_then(serde_json::Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .filter(|text| !text.is_empty())
            };
            let number = |key: &str| operation.get(key).and_then(serde_json::Value::as_u64);
            let scanned = match (number("partitionsAssigned"), number("partitionsTotal")) {
                (Some(assigned), Some(total)) => Some(format!(
                    "{assigned} of {total} partitions, {} bytes",
                    number("bytesAssigned").unwrap_or(0)
                )),
                _ => None,
            };
            let detail = match (strings("expressions"), scanned) {
                (Some(expressions), Some(scanned)) => Some(format!("{expressions}; {scanned}")),
                (expressions, scanned) => expressions.or(scanned),
            };
            let id = operation.get("id").and_then(serde_json::Value::as_i64);
            PlanNode {
                operator: operation
                    .get("operation")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("?")
                    .to_owned(),
                object: strings("objects"),
                detail,
                children: id.map_or_else(Vec::new, |id| snowflake_children(operations, Some(id))),
                ..PlanNode::default()
            }
        })
        .collect()
}

/// The column SQL Server names its plan result set by.
const SHOWPLAN_COLUMN: &str = "Microsoft SQL Server 2005 XML Showplan";

/// The first value of the first result set with rows, as text.
fn first_text(output: &crate::QueryOutput) -> Option<String> {
    output
        .result_sets
        .iter()
        .find_map(|set| set.rows.first()?.first().map(ToString::to_string))
}

/// `sql` without the `;` and blank space it ends with.
fn trimmed(sql: &str) -> &str {
    sql.trim().trim_end_matches(';').trim_end()
}

impl Connection {
    /// The estimated plan of `sql`; nothing runs. PostgreSQL, SQLite and
    /// Snowflake take one statement, since a prefix only covers the first.
    pub async fn explain(
        &mut self,
        dialect: Dialect,
        sql: &str,
        cancel: &CancelHandle,
    ) -> Result<Plan, QueryError> {
        self.plan(dialect, sql, PlanMode::Estimated, cancel).await
    }

    /// The plan of `sql`. [`PlanMode::Actual`] runs it, so it takes only one
    /// statement that reads and calls only known functions, and only on SQL
    /// Server, Fabric and PostgreSQL.
    pub async fn plan(
        &mut self,
        dialect: Dialect,
        sql: &str,
        mode: PlanMode,
        cancel: &CancelHandle,
    ) -> Result<Plan, QueryError> {
        if mode == PlanMode::Actual {
            return self.actual_plan(dialect, sql, cancel).await;
        }
        let one_statement = || {
            if sql_text::split(sql, sql_text::Delimiters::Semicolon).len() == 1 {
                Ok(())
            } else {
                Err(QueryError::Server(
                    "an estimated plan covers one statement at a time; select one".into(),
                ))
            }
        };
        match dialect {
            Dialect::TSql => self.showplan(sql, cancel).await,
            Dialect::Postgres => {
                one_statement()?;
                let output = self
                    .execute(&format!("explain (format json) {}", trimmed(sql)), cancel)
                    .await?;
                let json = first_text(&output)
                    .ok_or_else(|| QueryError::Server("EXPLAIN returned no plan".into()))?;
                Ok(parse_postgres_json(&json)?)
            }
            Dialect::Sqlite => {
                one_statement()?;
                let output = self
                    .execute(&format!("explain query plan {}", trimmed(sql)), cancel)
                    .await?;
                let empty = ResultSet::default();
                let rows = output.result_sets.first().map_or(&empty, AsRef::as_ref);
                Ok(parse_sqlite_rows(rows)?)
            }
            Dialect::Snowflake => {
                one_statement()?;
                let output = self
                    .execute(&format!("explain using json {}", trimmed(sql)), cancel)
                    .await?;
                let json = first_text(&output)
                    .ok_or_else(|| QueryError::Server("EXPLAIN returned no plan".into()))?;
                Ok(parse_snowflake_json(&json)?)
            }
        }
    }

    async fn actual_plan(
        &mut self,
        dialect: Dialect,
        sql: &str,
        cancel: &CancelHandle,
    ) -> Result<Plan, QueryError> {
        if !sql_text::read_only::is_read_only_query(sql) {
            return Err(QueryError::Server(
                "an actual plan runs the statement, so it takes one statement that only reads"
                    .into(),
            ));
        }
        let mut plan = match dialect {
            Dialect::TSql => self.statistics_xml(sql, cancel).await?,
            Dialect::Postgres => {
                let output = self
                    .execute(
                        &format!("explain (analyze, format json) {}", trimmed(sql)),
                        cancel,
                    )
                    .await?;
                let json = first_text(&output)
                    .ok_or_else(|| QueryError::Server("EXPLAIN returned no plan".into()))?;
                parse_postgres_json(&json)?
            }
            Dialect::Sqlite | Dialect::Snowflake => {
                return Err(QueryError::Server(
                    "this database gives no actual plan; use the estimated one".into(),
                ));
            }
        };
        plan.mode = PlanMode::Actual;
        Ok(plan)
    }

    /// With `STATISTICS XML` on, SQL Server runs the statement and sends its
    /// actual plan as one more result set.
    async fn statistics_xml(
        &mut self,
        sql: &str,
        cancel: &CancelHandle,
    ) -> Result<Plan, QueryError> {
        let Self::Tds(connection) = self else {
            return Err(QueryError::Server("not a SQL Server connection".into()));
        };
        let ran = match connection
            .execute_draining("set statistics xml on", cancel)
            .await
        {
            // One row per result set is enough: the plan is a result set of one row.
            Ok(_) => connection.execute_draining(sql, cancel).await,
            Err(error) => Err(error),
        };
        let off = connection
            .execute_draining("set statistics xml off", &CancelHandle::new())
            .await;
        if let Err(error) = off {
            return Err(QueryError::ConnectionLost(format!(
                "could not turn STATISTICS XML off: {error}"
            )));
        }
        let output = ran?;
        let mut plan = Plan::default();
        let mut raw = Vec::new();
        let plans = output.result_sets.iter().filter(|set| {
            set.columns
                .first()
                .is_some_and(|column| column.name == SHOWPLAN_COLUMN)
        });
        for set in plans {
            for row in &set.rows {
                let Some(Value::Text(xml)) = row.first() else {
                    continue;
                };
                let part = parse_showplan_xml(xml)?;
                plan.roots.extend(part.roots);
                raw.push(part.raw);
            }
        }
        if raw.is_empty() {
            return Err(QueryError::Server("STATISTICS XML returned no plan".into()));
        }
        plan.raw = raw.join("\n");
        Ok(plan)
    }

    /// With `SHOWPLAN_XML` on, SQL Server plans each batch instead of running it.
    async fn showplan(&mut self, sql: &str, cancel: &CancelHandle) -> Result<Plan, QueryError> {
        // A batch that turns the setting off would let the next one run.
        if sql.to_ascii_lowercase().contains("showplan") {
            return Err(QueryError::Server(
                "an estimated plan cannot include a SHOWPLAN setting".into(),
            ));
        }
        let planned = match self.execute("set showplan_xml on", cancel).await {
            Ok(_) => self.execute(sql, cancel).await,
            Err(error) => Err(error),
        };
        // Turned off even after a cancel, or the session's next run only plans too.
        let off = self
            .execute("set showplan_xml off", &CancelHandle::new())
            .await;
        // A session stuck in plan-only mode must not be reused.
        if let Err(error) = off {
            return Err(QueryError::ConnectionLost(format!(
                "could not turn SHOWPLAN_XML off: {error}"
            )));
        }
        let output = planned?;
        let mut plan = Plan::default();
        let mut raw = Vec::new();
        for set in &output.result_sets {
            for row in &set.rows {
                let Some(Value::Text(xml)) = row.first() else {
                    continue;
                };
                let part = parse_showplan_xml(xml)?;
                plan.roots.extend(part.roots);
                raw.push(part.raw);
            }
        }
        if raw.is_empty() {
            return Err(QueryError::Server("SHOWPLAN_XML returned no plan".into()));
        }
        plan.raw = raw.join("\n");
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Column;

    fn outline(plan: &Plan) -> Vec<String> {
        plan.roots
            .iter()
            .flat_map(PlanNode::flatten)
            .map(|(depth, node)| {
                let object = node
                    .object
                    .as_deref()
                    .map_or_else(String::new, |object| format!(" [{object}]"));
                format!("{}{}{object}", "  ".repeat(depth), node.operator)
            })
            .collect()
    }

    #[test]
    fn reads_a_sql_server_showplan() {
        let plan = parse_showplan_xml(include_str!("../fixtures/plans/sqlserver.xml")).unwrap();
        assert_eq!(
            outline(&plan),
            [
                "Hash Match (Inner Join)",
                "  Clustered Index Scan [customers.PK_customers]",
                "  Clustered Index Scan [orders.PK_orders]",
            ],
        );
        let root = &plan.roots[0];
        assert!(root.cost.unwrap() > 0.0);
        assert_eq!(root.rows, Some(1000.0));
        assert!(root.own_cost().unwrap() <= root.cost.unwrap());
        assert_eq!(plan.total_cost(), root.cost);
    }

    #[test]
    fn reads_a_postgres_json_plan() {
        let plan = parse_postgres_json(include_str!("../fixtures/plans/postgres.json")).unwrap();
        assert_eq!(
            outline(&plan),
            [
                "Hash Join (Inner)",
                "  Seq Scan [orders]",
                "  Hash",
                "    Seq Scan [customers]",
            ],
        );
        let root = &plan.roots[0];
        assert!(root.detail.as_deref().unwrap().starts_with("Hash Cond: "));
        assert!(root.cost.unwrap() > root.children[0].cost.unwrap());
        assert!(root.rows.unwrap() > 0.0);
    }

    #[test]
    fn reads_sqlite_plan_rows_into_a_tree() {
        let int = Value::Int;
        let text = |text: &str| Value::Text(text.to_owned());
        let columns = ["id", "parent", "notused", "detail"].map(|name| Column {
            name: name.to_owned(),
            type_name: String::new(),
        });
        let rows = vec![
            vec![int(2), int(0), int(0), text("SCAN o")],
            vec![
                int(5),
                int(0),
                int(0),
                text("SEARCH c USING INTEGER PRIMARY KEY (rowid=?)"),
            ],
            vec![int(9), int(0), int(0), text("USE TEMP B-TREE FOR ORDER BY")],
            vec![
                int(11),
                int(5),
                int(0),
                text("CORRELATED SCALAR SUBQUERY 1"),
            ],
        ];
        let plan = parse_sqlite_rows(&ResultSet::new(columns.to_vec(), rows)).unwrap();
        assert_eq!(
            outline(&plan),
            [
                "SCAN o",
                "SEARCH c USING INTEGER PRIMARY KEY (rowid=?)",
                "  CORRELATED SCALAR SUBQUERY 1",
                "USE TEMP B-TREE FOR ORDER BY",
            ],
        );
        assert_eq!(plan.total_cost(), None);
        assert!(parse_sqlite_rows(&ResultSet::new(Vec::new(), vec![vec![text("x")]])).is_err());
    }

    #[test]
    fn reads_a_snowflake_json_plan() {
        let plan = parse_snowflake_json(include_str!("../fixtures/plans/snowflake.json")).unwrap();
        assert_eq!(
            outline(&plan),
            [
                "Result",
                "  InnerJoin",
                "    TableScan [TESTDB.TEMPORARY_DOC_TEST.Z2]",
                "    JoinFilter",
                "      TableScan [TESTDB.TEMPORARY_DOC_TEST.Z1]",
            ],
        );
        let scan = &plan.roots[0].children[0].children[0];
        assert_eq!(
            scan.detail.as_deref(),
            Some("ID; 1 of 1 partitions, 512 bytes")
        );
    }

    #[test]
    fn reads_actual_rows_and_times() {
        let server =
            parse_showplan_xml(include_str!("../fixtures/plans/sqlserver-actual.xml")).unwrap();
        let root = &server.roots[0];
        assert_eq!(root.actual_rows, Some(1000.0));
        assert!(root.actual_ms.is_some());
        assert_eq!(root.children[0].actual_rows, Some(100.0));
        let postgres =
            parse_postgres_json(include_str!("../fixtures/plans/postgres-actual.json")).unwrap();
        assert_eq!(postgres.roots[0].actual_rows, Some(1000.0));
        assert!(postgres.roots[0].actual_ms.unwrap() > 0.0);
        let estimated =
            parse_postgres_json(include_str!("../fixtures/plans/postgres.json")).unwrap();
        assert_eq!(estimated.roots[0].actual_rows, None);
    }

    #[test]
    fn a_broken_plan_is_an_error() {
        assert!(matches!(
            parse_showplan_xml("<ShowPlanXML"),
            Err(PlanError::Xml(_))
        ));
        assert!(matches!(
            parse_postgres_json("{}"),
            Err(PlanError::Shape(_))
        ));
        assert!(matches!(
            parse_snowflake_json("[]"),
            Err(PlanError::Shape(_))
        ));
    }

    #[tokio::test]
    async fn explains_a_sqlite_statement_without_running_it() {
        let path = std::env::temp_dir().join(format!("querent_plan_{}.db", std::process::id()));
        std::fs::remove_file(&path).ok();
        {
            let setup = rusqlite::Connection::open(&path).unwrap();
            setup
                .execute_batch("create table t (id integer primary key, name text); insert into t values (1, 'a');")
                .unwrap();
        }
        let config = crate::SqliteConfig::new(&path);
        let mut connection = Connection::connect(crate::ConnectionConfig::Sqlite(config))
            .await
            .unwrap();
        let cancel = CancelHandle::new();
        let plan = connection
            .explain(Dialect::Sqlite, "select name from t where id = 1;", &cancel)
            .await
            .unwrap();
        assert_eq!(
            outline(&plan),
            ["SEARCH t USING INTEGER PRIMARY KEY (rowid=?)"]
        );
        connection
            .explain(Dialect::Sqlite, "delete from t", &cancel)
            .await
            .unwrap();
        let two = connection
            .explain(Dialect::Sqlite, "select 1; delete from t", &cancel)
            .await;
        assert!(two.is_err());
        let left = connection
            .execute("select count(*) from t", &cancel)
            .await
            .unwrap();
        assert_eq!(left.result_sets[0].rows[0][0], Value::Int(1));
        std::fs::remove_file(&path).ok();
    }
}
