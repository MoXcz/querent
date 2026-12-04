//! A `.sql` file cut into cells by `-- %%` lines, read as a dashboard.
//!
//! ```text
//! -- %% bar x=channel y=revenue title="Revenue by channel"
//! select channel, sum(amount) as revenue from orders group by channel
//! ```
//!
//! The words after `-- %%` pick the plot like a `.dash` file's attributes;
//! with none, the cell shows its rows as a table.

use std::fmt::Write as _;

use crate::model::{self, Checked, Diagnostic, Severity};

/// Whether `text` has a `-- %%` cell marker.
#[must_use]
pub fn is_notebook(text: &str) -> bool {
    text.lines()
        .any(|line| line.trim_start().starts_with("-- %%"))
}

/// Each cell as a query and a plot on `connection` and `database`.
#[must_use]
pub fn load(text: &str, title: &str, connection: &str, database: Option<&str>) -> Checked {
    let mut file = String::new();
    write!(
        file,
        "dashboard {{\n  title = {}\n  connection = {}\n",
        quoted(title),
        quoted(connection)
    )
    .ok();
    if let Some(database) = database.filter(|database| !database.is_empty()) {
        writeln!(file, "  database = {}", quoted(database)).ok();
    }
    file.push_str("}\n");
    let mut problems = Vec::new();
    let mut number = 0;
    for cell in cells(text) {
        let has_code = cell.sql.lines().any(|line| {
            let line = line.trim();
            !line.is_empty() && !line.starts_with("--")
        });
        if !has_code {
            continue;
        }
        number += 1;
        let name = format!("cell_{number}");
        let (kind, attributes) = match header(&cell.header) {
            Ok(parsed) => parsed,
            Err(message) => {
                problems.push(Diagnostic {
                    severity: Severity::Error,
                    line: cell.line,
                    message,
                });
                continue;
            }
        };
        write!(
            file,
            "query {} {{\n  sql = <<CELL_SQL\n{}\nCELL_SQL\n}}\n",
            quoted(&name),
            cell.sql.trim_end()
        )
        .ok();
        write!(
            file,
            "plot {} {{\n  type = {}\n  query = query.{}\n  width = 12\n",
            quoted(&name),
            quoted(&kind),
            name
        )
        .ok();
        if !attributes.iter().any(|(key, _)| key == "title") {
            writeln!(file, "  title = {}", quoted(&format!("Cell {number}"))).ok();
        }
        for (key, value) in attributes {
            writeln!(file, "  {key} = {}", quoted(&value)).ok();
        }
        file.push_str("}\n");
    }
    let mut checked = model::load(&file);
    // Lines of the generated file mean nothing to the reader of the notebook.
    for diagnostic in &mut checked.diagnostics {
        diagnostic.line = 0;
    }
    if !problems.is_empty() {
        checked.diagnostics.extend(problems);
        checked.dashboard = None;
    }
    checked
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

struct Cell {
    header: String,
    sql: String,
    line: usize,
}

fn cells(text: &str) -> Vec<Cell> {
    let mut cells = vec![Cell {
        header: String::new(),
        sql: String::new(),
        line: 1,
    }];
    for (index, line) in text.lines().enumerate() {
        if let Some(header) = line.trim_start().strip_prefix("-- %%") {
            cells.push(Cell {
                header: header.trim().to_owned(),
                sql: String::new(),
                line: index + 1,
            });
        } else if let Some(cell) = cells.last_mut() {
            cell.sql.push_str(line);
            cell.sql.push('\n');
        }
    }
    cells
}

/// `bar x=channel title="Revenue"`: the type, then attributes.
fn header(text: &str) -> Result<(String, Vec<(String, String)>), String> {
    let mut words = split_words(text)?.into_iter();
    let mut kind = "table".to_owned();
    let mut attributes = Vec::new();
    for (position, word) in words.by_ref().enumerate() {
        match word.split_once('=') {
            Some((key, value)) => attributes.push((key.to_owned(), value.to_owned())),
            None if position == 0 => kind = word,
            None => {
                return Err(format!(
                    "`{word}` in a cell header needs a value: {word}=..."
                ));
            }
        }
    }
    Ok((kind, attributes))
}

/// Words split at spaces, with `"..."` keeping its spaces.
fn split_words(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for character in text.chars() {
        match character {
            '"' => quoted = !quoted,
            ' ' | '\t' if !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            other => word.push(other),
        }
    }
    if quoted {
        return Err("A quote in a cell header is never closed".to_owned());
    }
    if !word.is_empty() {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PanelKind;

    #[test]
    fn cuts_cells_into_queries_and_plots() {
        let text = "-- setup comment only\n-- %%\nselect 1 as n\n-- %% bar x=channel y=revenue title=\"By channel\"\nselect channel, sum(amount) as revenue\nfrom orders group by channel\n";
        assert!(is_notebook(text));
        let checked = load(text, "orders.sql", "pg", Some("shop"));
        let dashboard = checked
            .dashboard
            .unwrap_or_else(|| panic!("{:?}", checked.diagnostics));
        assert_eq!(dashboard.connection.as_deref(), Some("pg"));
        assert_eq!(dashboard.database.as_deref(), Some("shop"));
        assert_eq!(dashboard.panels.len(), 2);
        assert_eq!(dashboard.panels[0].kind, PanelKind::Table);
        assert_eq!(dashboard.panels[0].title.as_deref(), Some("Cell 1"));
        let chart = &dashboard.panels[1];
        assert_eq!(chart.kind, PanelKind::Bar);
        assert_eq!(chart.x.as_deref(), Some("channel"));
        assert_eq!(chart.title.as_deref(), Some("By channel"));
        assert!(
            dashboard
                .query(chart.query.as_deref().unwrap())
                .unwrap()
                .sql
                .contains("group by channel")
        );
    }

    #[test]
    fn a_bad_header_names_its_line() {
        let checked = load("-- %% bar x\nselect 1\n", "n", "pg", None);
        assert!(!checked.is_valid());
        assert!(
            checked
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.line == 1)
        );
        assert!(!is_notebook("select 1"));
    }
}
