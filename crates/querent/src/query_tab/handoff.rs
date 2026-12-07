//! A tab as `querent-cli open --state` reads it, and SQL an agent sends to one.

use serde_json::{Value as Json, json};
use sql_db::ResultSet;

use super::{QueryState, QueryTab, RunAll};
use gpui_kit::{App, Context, Window};

/// Enough rows to see what the person is looking at, not a copy of the result.
const PREVIEW_ROWS: usize = 20;
/// A JSON document or a page of text in one cell must not come along whole.
const PREVIEW_CELL_CHARS: usize = 1_000;

impl QueryTab {
    pub(crate) fn number(&self) -> usize {
        self.number
    }

    /// The tab's id, title, file and connection; its SQL only when
    /// `may_read` allows its connection, and its result only when it also
    /// allows the one the result ran on.
    pub(crate) fn agent_state(&self, may_read: &dyn Fn(Option<&str>) -> bool, cx: &App) -> Json {
        let fields = self.connection_fields(cx);
        let readable = may_read(fields.connection.as_deref());
        let mut tab = json!({
            "id": self.number,
            "title": self.title(cx),
            "path": self.file_path(),
            "connection": fields.connection,
            "database": fields.database,
            "modified": self.is_modified(),
        });
        if !readable {
            tab["withheld"] = json!(true);
            return tab;
        }
        tab["sql"] = json!(self.editor.read(cx).value().to_string());
        // A result outlives a switch of connection.
        let ran_on = match &self.state {
            QueryState::Running { run, .. } => Some(run),
            QueryState::Idle
            | QueryState::Cancelled { .. }
            | QueryState::Done { .. }
            | QueryState::Failed { .. } => self.last_run.as_ref(),
        };
        // Rows shown without a run, such as an Iceberg preview, came from elsewhere.
        let idle = matches!(self.state, QueryState::Idle);
        tab["result"] = if idle || ran_on.is_some_and(|run| may_read(Some(&run.connection))) {
            self.result_state()
        } else {
            json!({ "withheld": true })
        };
        tab
    }

    fn result_state(&self) -> Json {
        match &self.state {
            QueryState::Idle => json!({ "status": "idle" }),
            QueryState::Running { started, .. } => {
                json!({ "status": "running", "elapsed_ms": millis(started.elapsed()) })
            }
            QueryState::Cancelled { elapsed } => {
                json!({ "status": "cancelled", "elapsed_ms": millis(*elapsed) })
            }
            QueryState::Failed { message, line } => {
                json!({ "status": "failed", "error": message, "line": line })
            }
            QueryState::Done {
                output,
                elapsed,
                failed,
                error_line,
            } => {
                let mut result = json!({
                    "status": if *failed { "failed" } else { "done" },
                    "elapsed_ms": millis(*elapsed),
                    "result_sets": output.result_sets.len(),
                    "shown_result_set": self.shown_index,
                    "rows_affected": output.rows_affected,
                });
                if let Some(shown) = &self.shown_result {
                    preview(shown, &mut result);
                }
                if *failed {
                    result["error"] = json!(output.messages.last());
                    result["line"] = json!(error_line);
                }
                result
            }
        }
    }

    /// Shows `sql` and, when asked, runs all of it as Run All would.
    pub(crate) fn take_agent_sql(
        &mut self,
        sql: &str,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_sql(sql, window, cx);
        if run {
            self.run_all(&RunAll, window, cx);
        }
    }
}

fn preview(result: &ResultSet, into: &mut Json) {
    let columns: Vec<Json> = result
        .columns
        .iter()
        .map(|column| json!({ "name": column.name, "type": column.type_name }))
        .collect();
    let rows: Vec<Json> = result
        .rows
        .iter()
        .take(PREVIEW_ROWS)
        .map(|row| Json::Array(row.iter().map(bounded_cell).collect()))
        .collect();
    into["columns"] = json!(columns);
    into["rows"] = json!(rows);
    into["row_count"] = json!(result.rows.len());
    into["truncated"] = json!(result.truncated);
}

fn bounded_cell(value: &sql_db::Value) -> Json {
    let json = sql_db::json_value(value);
    if let Json::String(text) = &json
        && let Some((end, _)) = text.char_indices().nth(PREVIEW_CELL_CHARS)
    {
        return json!(format!("{}…", &text[..end]));
    }
    json
}

fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_keeps_twenty_rows_and_cuts_long_cells() {
        let column = sql_db::Column {
            name: "note".into(),
            type_name: "text".into(),
        };
        let rows = (0..30)
            .map(|_| vec![sql_db::Value::Text("x".repeat(1_500))])
            .collect();
        let result = ResultSet::new(vec![column], rows);
        let mut json = json!({});
        preview(&result, &mut json);
        assert_eq!(json["row_count"], 30);
        assert_eq!(json["rows"].as_array().unwrap().len(), 20);
        assert_eq!(
            json["rows"][0][0].as_str().unwrap().chars().count(),
            PREVIEW_CELL_CHARS + 1
        );
    }
}
