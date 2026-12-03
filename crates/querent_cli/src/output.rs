//! A query's answer as JSON, CSV or a Markdown table.

use std::time::Duration;

use serde_json::{Value as Json, json};
use sql_db::{QueryOutput, ResultSet, Value};

use crate::error::CliError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    Csv,
    Markdown,
}

impl TryFrom<&str> for Format {
    type Error = CliError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "json" => Ok(Self::Json),
            "csv" => Ok(Self::Csv),
            "md" => Ok(Self::Markdown),
            other => Err(CliError::argument(format!("unknown format {other:?}"))
                .with_hint("Use --format json, csv or md")),
        }
    }
}

/// Where the answer came from and how long it took, beside the rows.
#[derive(Debug)]
pub struct Answer<'a> {
    pub connection: &'a str,
    pub database: &'a str,
    /// The server refuses writes, rather than only the statement check.
    pub read_only_enforced: bool,
    pub output: &'a QueryOutput,
    pub elapsed: Duration,
}

impl Answer<'_> {
    /// The first result set with columns; a read-only statement sends one.
    fn result_set(&self) -> Option<&ResultSet> {
        self.output
            .result_sets
            .iter()
            .find(|set| !set.columns.is_empty())
            .map(AsRef::as_ref)
    }

    pub fn render(&self, format: Format) -> Result<String, CliError> {
        let empty = ResultSet::default();
        let result = self.result_set().unwrap_or(&empty);
        match format {
            Format::Json => Ok(self.json(result).to_string()),
            Format::Csv => {
                let mut bytes = Vec::new();
                sql_db::write_csv(result, None, &mut bytes)
                    .map_err(|error| CliError::new(crate::error::ErrorKind::Io, error))?;
                Ok(String::from_utf8_lossy(&bytes).trim_end().to_owned())
            }
            Format::Markdown => Ok(markdown(result)),
        }
    }

    fn json(&self, result: &ResultSet) -> Json {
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
        let mut body = json!({
            "connection": self.connection,
            "database": self.database,
            "read_only_enforced": self.read_only_enforced,
            "columns": columns,
            "rows": rows,
            "row_count": result.rows.len(),
            "truncated": result.truncated,
            "elapsed_ms": u64::try_from(self.elapsed.as_millis()).unwrap_or(u64::MAX),
        });
        if let Some(affected) = self.output.rows_affected {
            body["rows_affected"] = Json::from(affected);
        }
        if !self.output.messages.is_empty() {
            body["messages"] = Json::from(self.output.messages.clone());
        }
        body
    }
}

/// A table to read or paste: NULL as `NULL`, `|` escaped, line breaks as `<br>`.
fn markdown(result: &ResultSet) -> String {
    let cell = |text: &str| {
        text.replace('\\', "\\\\")
            .replace('|', "\\|")
            .replace("\r\n", "<br>")
            .replace(['\n', '\r'], "<br>")
    };
    let line = |cells: Vec<String>| format!("| {} |", cells.join(" | "));
    let mut lines = vec![
        line(
            result
                .columns
                .iter()
                .map(|column| cell(&column.name))
                .collect(),
        ),
        line(result.columns.iter().map(|_| "---".to_owned()).collect()),
    ];
    lines.extend(result.rows.iter().map(|row| {
        line(
            row.iter()
                .map(|value| {
                    if *value == Value::Null {
                        "NULL".to_owned()
                    } else {
                        cell(&value.to_string())
                    }
                })
                .collect(),
        )
    }));
    if result.columns.is_empty() {
        lines.clear();
    }
    if result.rows.is_empty() {
        lines.push(String::new());
        lines.push("_0 rows._".to_owned());
    } else if result.truncated {
        lines.push(String::new());
        lines.push(format!(
            "_Truncated at {} rows; raise --limit for more._",
            result.rows.len()
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn output() -> QueryOutput {
        let mut result = ResultSet::new(
            vec![
                sql_db::Column {
                    name: "id".to_owned(),
                    type_name: "int".to_owned(),
                },
                sql_db::Column {
                    name: "note".to_owned(),
                    type_name: "text".to_owned(),
                },
            ],
            vec![
                vec![Value::Int(1), Value::Text("a|b\nc".to_owned())],
                vec![Value::Int(2), Value::Null],
            ],
        );
        result.truncated = true;
        QueryOutput {
            result_sets: vec![Arc::new(result)],
            ..QueryOutput::default()
        }
    }

    fn answer(output: &QueryOutput) -> Answer<'_> {
        Answer {
            connection: "warehouse",
            database: "sales",
            read_only_enforced: true,
            output,
            elapsed: Duration::from_millis(12),
        }
    }

    #[test]
    fn json_carries_types_counts_and_truncation() {
        let output = output();
        let text = answer(&output).render(Format::Json).unwrap();
        let json: Json = serde_json::from_str(&text).unwrap();
        assert_eq!(json["columns"][0], json!({"name": "id", "type": "int"}));
        assert_eq!(json["rows"][1], json!([2, null]));
        assert_eq!(json["row_count"], 2);
        assert_eq!(json["truncated"], true);
        assert_eq!(json["elapsed_ms"], 12);
        assert!(json.get("rows_affected").is_none());
    }

    #[test]
    fn markdown_keeps_each_value_in_its_cell() {
        let output = output();
        assert_eq!(
            answer(&output).render(Format::Markdown).unwrap(),
            "| id | note |\n| --- | --- |\n| 1 | a\\|b<br>c |\n| 2 | NULL |\n\n_Truncated at 2 rows; raise --limit for more._"
        );
        assert_eq!(
            answer(&output).render(Format::Csv).unwrap(),
            "id,note\n1,\"a|b\nc\"\n2,"
        );
    }
}
