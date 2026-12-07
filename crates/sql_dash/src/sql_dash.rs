//! Dashboards from `.dash` files and `-- %%` notebooks: parsed and checked
//! without a database or a window.
//!
//! ```text
//! dashboard { title = "Orders"  connection = "warehouse" }
//! query "totals" { sql = <<SQL ... SQL }
//! plot "revenue" { type = "card"  query = query.totals  value = revenue }
//! filter "channel" { plot = plot.by_channel }
//! ```

use std::fmt::Write as _;

pub mod format;
pub mod model;
pub mod notebook;
pub mod runner;
mod syntax;

pub use model::{
    Aggregate, Checked, Dashboard, Diagnostic, Filter, Format, Note, Panel, PanelKind, Pick, Query,
    Severity, Tone, bind_filters, check_columns, load,
};
pub use syntax::SyntaxError;

/// A query and a plot block for `sql` drawn as `panel`, to paste into a `.dash` file.
#[must_use]
pub fn plot_snippet(name: &str, sql: &str, panel: &Panel) -> String {
    let mut delimiter = "SQL".to_owned();
    while sql.lines().any(|line| line.trim() == delimiter) {
        delimiter.push('_');
    }
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let indented: Vec<String> = sql.lines().map(|line| format!("    {line}")).collect();
    let mut text = format!(
        "query \"{name}\" {{\n  sql = <<{delimiter}\n{}\n    {delimiter}\n}}\n\nplot \"{name}\" {{\n  type = \"{}\"\n  query = query.{name}\n",
        indented.join("\n"),
        panel.kind.word()
    );
    let column = |text: &mut String, key: &str, value: &Option<String>| {
        if let Some(value) = value {
            let is_bare = value
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
                && value
                    .chars()
                    .next()
                    .is_some_and(|character| !character.is_ascii_digit());
            if is_bare {
                writeln!(text, "  {key} = {value}").ok();
            } else {
                writeln!(text, "  {key} = \"{}\"", value.replace('"', "\\\"")).ok();
            }
        }
    };
    column(&mut text, "x", &panel.x);
    column(&mut text, "y", &panel.y);
    column(&mut text, "series", &panel.series);
    if panel.y.is_some() && panel.aggregate != Aggregate::Sum {
        writeln!(text, "  aggregate = \"{}\"", panel.aggregate.word()).ok();
    }
    if let Some(title) = &panel.title {
        writeln!(text, "  title = \"{}\"", title.replace('"', "\\\"")).ok();
    }
    text.push_str("}\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skill_reference_example_checks_clean() {
        let reference = include_str!("../../../skills/querent/references/dashboards.md");
        // Windows checkouts turn line breaks into CRLF.
        let reference = reference.replace("\r\n", "\n");
        let example = reference
            .split("```text\n")
            .nth(1)
            .and_then(|rest| rest.split("```").next())
            .unwrap();
        assert!(example.starts_with("dashboard {"));
        let checked = load(example);
        assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
        assert!(checked.dashboard.is_some());
    }

    #[test]
    fn a_snippet_reads_back_as_the_same_plot() {
        let panel = Panel {
            name: "chart".into(),
            kind: PanelKind::StackedBar,
            title: Some("Revenue \"by\" day".into()),
            query: None,
            x: Some("day".into()),
            y: Some("revenue".into()),
            series: Some("Sales Channel".into()),
            aggregate: Aggregate::Average,
            value: None,
            note: None,
            text: None,
            format: Format::Plain,
            tone: Tone::Neutral,
            width: 6,
            line: 0,
        };
        let snippet = plot_snippet("result", "select *\nfrom t;", &panel);
        let file = format!("dashboard {{ connection = \"pg\" }}\n{snippet}");
        let checked = load(&file);
        let dashboard = checked
            .dashboard
            .unwrap_or_else(|| panic!("{:?}\n{file}", checked.diagnostics));
        let read = &dashboard.panels[0];
        assert_eq!(read.kind, PanelKind::StackedBar);
        assert_eq!(read.series.as_deref(), Some("Sales Channel"));
        assert_eq!(read.aggregate, Aggregate::Average);
        assert_eq!(read.title.as_deref(), Some("Revenue \"by\" day"));
        assert_eq!(dashboard.query("result").unwrap().sql, "select *\nfrom t");
    }
}
