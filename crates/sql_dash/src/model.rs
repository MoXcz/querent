//! What a `.dash` tree means, checked without a database.

use std::collections::HashSet;

use sql_db::Dialect;

use crate::syntax::{self, Block, File, Value};

/// Rows a query keeps when the file does not say.
pub const DEFAULT_ROW_LIMIT: usize = 10_000;
/// Panels sit on a grid this many columns wide.
pub const GRID_COLUMNS: u8 = 12;

#[derive(Debug, Clone, PartialEq)]
pub struct Dashboard {
    pub title: String,
    /// The saved connection a query uses unless it names its own.
    pub connection: Option<String>,
    pub database: Option<String>,
    pub row_limit: usize,
    pub queries: Vec<Query>,
    pub panels: Vec<Panel>,
    pub filters: Vec<Filter>,
}

impl Dashboard {
    #[must_use]
    pub fn query(&self, name: &str) -> Option<&Query> {
        self.queries.iter().find(|query| query.name == name)
    }

    #[must_use]
    pub fn filter(&self, name: &str) -> Option<&Filter> {
        self.filters.iter().find(|filter| filter.name == name)
    }

    /// The filter a click on `panel` sets, if one listens to it.
    #[must_use]
    pub fn filter_of_panel(&self, panel: &str) -> Option<&Filter> {
        self.filters.iter().find(|filter| filter.panel == panel)
    }

    /// The saved connection and database `query` runs on.
    #[must_use]
    pub fn target(&self, query: &Query) -> (Option<String>, Option<String>) {
        let connection = query.connection.clone().or_else(|| self.connection.clone());
        let database = query.database.clone().or_else(|| self.database.clone());
        (connection, database)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub name: String,
    pub sql: String,
    pub connection: Option<String>,
    pub database: Option<String>,
    pub line: usize,
    /// The `$name` filters its SQL uses.
    pub filters: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelKind {
    Text,
    Card,
    Table,
    Bar,
    StackedBar,
    Line,
    Area,
    Scatter,
    Pie,
    Histogram,
    Heatmap,
}

impl PanelKind {
    pub const ALL: [Self; 11] = [
        Self::Text,
        Self::Card,
        Self::Table,
        Self::Bar,
        Self::StackedBar,
        Self::Line,
        Self::Area,
        Self::Scatter,
        Self::Pie,
        Self::Histogram,
        Self::Heatmap,
    ];

    /// The word a `.dash` file writes for it.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Card => "card",
            Self::Table => "table",
            Self::Bar => "bar",
            Self::StackedBar => "stacked_bar",
            Self::Line => "line",
            Self::Area => "area",
            Self::Scatter => "scatter",
            Self::Pie => "pie",
            Self::Histogram => "histogram",
            Self::Heatmap => "heatmap",
        }
    }

    #[must_use]
    pub fn is_chart(self) -> bool {
        match self {
            Self::Text | Self::Card | Self::Table => false,
            Self::Bar
            | Self::StackedBar
            | Self::Line
            | Self::Area
            | Self::Scatter
            | Self::Pie
            | Self::Histogram
            | Self::Heatmap => true,
        }
    }

    /// Whether a click on one of its X values can set a filter.
    fn can_filter(self) -> bool {
        matches!(
            self,
            Self::Bar | Self::StackedBar | Self::Line | Self::Area | Self::Heatmap
        )
    }

    fn default_width(self) -> u8 {
        match self {
            Self::Card => 3,
            Self::Text | Self::Table => GRID_COLUMNS,
            Self::Bar
            | Self::StackedBar
            | Self::Line
            | Self::Area
            | Self::Scatter
            | Self::Pie
            | Self::Histogram
            | Self::Heatmap => 6,
        }
    }
}

impl TryFrom<&str> for PanelKind {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.word() == value)
            .ok_or_else(|| {
                let words: Vec<&str> = Self::ALL.iter().map(|kind| kind.word()).collect();
                format!("Unknown type {value:?}; use one of {}", words.join(", "))
            })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Aggregate {
    #[default]
    Sum,
    Average,
    Count,
    Min,
    Max,
}

impl Aggregate {
    pub const ALL: [Self; 5] = [Self::Sum, Self::Average, Self::Count, Self::Min, Self::Max];

    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Sum => "sum",
            Self::Average => "average",
            Self::Count => "count",
            Self::Min => "min",
            Self::Max => "max",
        }
    }
}

/// How a card shows its number.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Format {
    /// As the database sent it.
    #[default]
    Plain,
    /// Grouped digits, at most two decimals.
    Number,
    Integer,
    /// 0.25 as 25%.
    Percent,
    /// The symbol, then a number with two decimals.
    Currency(String),
    Bytes,
    /// Seconds as `1h 2m 3s`.
    Duration,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// The value of this column in the card's row.
    Column(String),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Panel {
    pub name: String,
    pub kind: PanelKind,
    pub title: Option<String>,
    pub query: Option<String>,
    pub x: Option<String>,
    pub y: Option<String>,
    pub series: Option<String>,
    pub aggregate: Aggregate,
    /// A card's number.
    pub value: Option<String>,
    pub note: Option<Note>,
    pub text: Option<String>,
    pub format: Format,
    pub tone: Tone,
    /// Of [`GRID_COLUMNS`].
    pub width: u8,
    pub line: usize,
}

impl Panel {
    /// The columns of its query it reads.
    #[must_use]
    pub fn columns(&self) -> Vec<&str> {
        let note = match &self.note {
            Some(Note::Column(column)) => Some(column.as_str()),
            Some(Note::Text(_)) | None => None,
        };
        [
            self.x.as_deref(),
            self.y.as_deref(),
            self.series.as_deref(),
            self.value.as_deref(),
            note,
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// A click on a value of `panel`'s X narrows the queries that write `$name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub name: String,
    pub panel: String,
    /// The column the queries compare; the panel's X unless the file names one.
    pub column: String,
    pub line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub line: usize,
    pub message: String,
}

impl Diagnostic {
    fn error(line: usize, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            line,
            message: message.into(),
        }
    }

    fn warning(line: usize, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            line,
            message: message.into(),
        }
    }
}

/// A file's meaning, when it has no errors, and everything wrong or doubtful in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub dashboard: Option<Dashboard>,
    pub diagnostics: Vec<Diagnostic>,
}

impl Checked {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.dashboard.is_some()
    }
}

/// Parses and validates a `.dash` file.
#[must_use]
pub fn load(source: &str) -> Checked {
    match syntax::parse(source) {
        Ok(file) => validate(&file),
        Err(error) => Checked {
            dashboard: None,
            diagnostics: vec![Diagnostic::error(error.line, error.message)],
        },
    }
}

/// What reading one block's attributes finds, with the complaints along the way.
struct Reader<'a> {
    block: &'a Block,
    diagnostics: &'a mut Vec<Diagnostic>,
    allowed: &'static [&'static str],
}

impl Reader<'_> {
    fn check_names(&mut self) {
        for attr in &self.block.attrs {
            if !self.allowed.contains(&attr.name.as_str()) {
                self.diagnostics.push(Diagnostic::error(
                    attr.line,
                    format!(
                        "`{}` takes no attribute `{}`; it takes {}",
                        self.block.kind,
                        attr.name,
                        self.allowed.join(", ")
                    ),
                ));
            }
        }
        let mut seen = HashSet::new();
        for attr in &self.block.attrs {
            if !seen.insert(attr.name.as_str()) {
                self.diagnostics.push(Diagnostic::error(
                    attr.line,
                    format!("`{}` is set twice", attr.name),
                ));
            }
        }
    }

    fn text(&mut self, name: &str) -> Option<String> {
        let attr = self.block.attr(name)?;
        match &attr.value {
            Value::Str(text) | Value::Heredoc(text) => Some(text.clone()),
            Value::Number(_) | Value::Bool(_) | Value::Ref(_) => {
                self.diagnostics.push(Diagnostic::error(
                    attr.line,
                    format!("`{name}` takes text in quotes"),
                ));
                None
            }
        }
    }

    /// A column: written bare (`revenue`) or quoted (`"Order Date"`).
    fn column(&mut self, name: &str) -> Option<String> {
        let attr = self.block.attr(name)?;
        match &attr.value {
            Value::Ref(segments) if segments.len() == 1 => segments.first().cloned(),
            Value::Str(text) => Some(text.clone()),
            Value::Ref(_) | Value::Heredoc(_) | Value::Number(_) | Value::Bool(_) => {
                self.diagnostics.push(Diagnostic::error(
                    attr.line,
                    format!("`{name}` names a column: write it bare, or in quotes"),
                ));
                None
            }
        }
    }

    fn reference(&mut self, name: &str, kind: &str) -> Option<String> {
        let attr = self.block.attr(name)?;
        match &attr.value {
            Value::Ref(segments)
                if segments.len() == 2 && segments.first().map(String::as_str) == Some(kind) =>
            {
                segments.get(1).cloned()
            }
            Value::Ref(_)
            | Value::Str(_)
            | Value::Heredoc(_)
            | Value::Number(_)
            | Value::Bool(_) => {
                self.diagnostics.push(Diagnostic::error(
                    attr.line,
                    format!("`{name}` refers to a {kind}: {kind}.name"),
                ));
                None
            }
        }
    }

    fn number(&mut self, name: &str) -> Option<f64> {
        let attr = self.block.attr(name)?;
        match &attr.value {
            Value::Number(text) => text.parse().ok(),
            Value::Str(_) | Value::Heredoc(_) | Value::Bool(_) | Value::Ref(_) => {
                self.diagnostics.push(Diagnostic::error(
                    attr.line,
                    format!("`{name}` takes a number"),
                ));
                None
            }
        }
    }

    fn aggregate(&mut self) -> Aggregate {
        let Some(word) = self.text("aggregate") else {
            return Aggregate::Sum;
        };
        if let Some(aggregate) = Aggregate::ALL
            .into_iter()
            .find(|aggregate| aggregate.word() == word)
        {
            return aggregate;
        }
        let line = self.line_of("aggregate");
        self.diagnostics.push(Diagnostic::error(
            line,
            "`aggregate` is sum, average, count, min or max",
        ));
        Aggregate::Sum
    }

    fn format(&mut self) -> Format {
        let currency = self.text("currency");
        match self.text("format").as_deref() {
            None | Some("plain") => Format::Plain,
            Some("number") => Format::Number,
            Some("integer") => Format::Integer,
            Some("percent") => Format::Percent,
            Some("currency") => Format::Currency(currency.unwrap_or_else(|| "$".to_owned())),
            Some("bytes") => Format::Bytes,
            Some("duration") => Format::Duration,
            Some(_) => {
                let line = self.line_of("format");
                self.diagnostics.push(Diagnostic::error(
                    line,
                    "`format` is plain, number, integer, percent, currency, bytes or duration",
                ));
                Format::Plain
            }
        }
    }

    fn tone(&mut self) -> Tone {
        match self.text("tone").as_deref() {
            None | Some("neutral") => Tone::Neutral,
            Some("accent") => Tone::Accent,
            Some("success") => Tone::Success,
            Some("warning") => Tone::Warning,
            Some("danger") => Tone::Danger,
            Some(_) => {
                let line = self.line_of("tone");
                self.diagnostics.push(Diagnostic::error(
                    line,
                    "`tone` is neutral, accent, success, warning or danger",
                ));
                Tone::Neutral
            }
        }
    }

    fn width(&mut self, kind: PanelKind) -> u8 {
        match self.number("width") {
            None => kind.default_width(),
            Some(width)
                if (1.0..=f64::from(GRID_COLUMNS)).contains(&width) && width.fract() == 0. =>
            {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "1 to 12"
                )]
                let width = width as u8;
                width
            }
            Some(_) => {
                let line = self.line_of("width");
                self.diagnostics.push(Diagnostic::error(
                    line,
                    format!("`width` is a whole number from 1 to {GRID_COLUMNS}"),
                ));
                kind.default_width()
            }
        }
    }

    fn line_of(&self, name: &str) -> usize {
        self.block
            .attr(name)
            .map_or(self.block.line, |attr| attr.line)
    }
}

const DASHBOARD_ATTRS: &[&str] = &["title", "connection", "database", "row_limit"];
const QUERY_ATTRS: &[&str] = &["sql", "connection", "database"];
const PLOT_ATTRS: &[&str] = &[
    "type",
    "title",
    "query",
    "x",
    "y",
    "series",
    "aggregate",
    "value",
    "note",
    "text",
    "format",
    "currency",
    "tone",
    "width",
];
const FILTER_ATTRS: &[&str] = &["plot", "column"];

fn validate(file: &File) -> Checked {
    let mut diagnostics = Vec::new();
    let mut dashboard = Dashboard {
        title: "Dashboard".to_owned(),
        connection: None,
        database: None,
        row_limit: DEFAULT_ROW_LIMIT,
        queries: Vec::new(),
        panels: Vec::new(),
        filters: Vec::new(),
    };
    let mut names: HashSet<(String, String)> = HashSet::new();
    let mut seen_dashboard = false;
    for block in &file.blocks {
        match (block.kind.as_str(), &block.name) {
            ("dashboard", None) => {
                if seen_dashboard {
                    diagnostics.push(Diagnostic::error(
                        block.line,
                        "A file has one `dashboard` block",
                    ));
                }
                seen_dashboard = true;
                read_dashboard(block, &mut dashboard, &mut diagnostics);
            }
            ("dashboard", Some(_)) => {
                diagnostics.push(Diagnostic::error(
                    block.line,
                    "`dashboard` takes no name: dashboard { ... }",
                ));
            }
            (kind @ ("query" | "plot" | "filter"), Some(name)) => {
                if !names.insert((kind.to_owned(), name.clone())) {
                    diagnostics.push(Diagnostic::error(
                        block.line,
                        format!("Another {kind} is already named {name:?}"),
                    ));
                    continue;
                }
                match kind {
                    "query" => dashboard
                        .queries
                        .extend(read_query(block, name, &mut diagnostics)),
                    "plot" => dashboard
                        .panels
                        .extend(read_plot(block, name, &mut diagnostics)),
                    _ => dashboard
                        .filters
                        .extend(read_filter(block, name, &mut diagnostics)),
                }
            }
            (kind @ ("query" | "plot" | "filter"), None) => {
                diagnostics.push(Diagnostic::error(
                    block.line,
                    format!("`{kind}` needs a name in quotes: {kind} \"name\" {{ ... }}"),
                ));
            }
            (other, _) => {
                diagnostics.push(Diagnostic::error(
                    block.line,
                    format!("Unknown block `{other}`; use dashboard, query, plot or filter"),
                ));
            }
        }
    }
    check_references(&mut dashboard, &mut diagnostics);
    let valid = diagnostics
        .iter()
        .all(|diagnostic| diagnostic.severity != Severity::Error);
    diagnostics.sort_by_key(|diagnostic| diagnostic.line);
    Checked {
        dashboard: valid.then_some(dashboard),
        diagnostics,
    }
}

fn read_dashboard(block: &Block, dashboard: &mut Dashboard, diagnostics: &mut Vec<Diagnostic>) {
    let mut reader = Reader {
        block,
        diagnostics,
        allowed: DASHBOARD_ATTRS,
    };
    reader.check_names();
    if let Some(title) = reader.text("title") {
        dashboard.title = title;
    }
    dashboard.connection = reader.text("connection");
    dashboard.database = reader.text("database");
    if let Some(limit) = reader.number("row_limit") {
        if limit >= 1. && limit.fract() == 0. {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a whole number above zero"
            )]
            let rows = limit as usize;
            dashboard.row_limit = rows;
        } else {
            let line = reader.line_of("row_limit");
            reader.diagnostics.push(Diagnostic::error(
                line,
                "`row_limit` takes a whole number above 0",
            ));
        }
    }
}

fn read_query(block: &Block, name: &str, diagnostics: &mut Vec<Diagnostic>) -> Option<Query> {
    let mut reader = Reader {
        block,
        diagnostics,
        allowed: QUERY_ATTRS,
    };
    reader.check_names();
    let sql = reader.text("sql");
    let connection = reader.text("connection");
    let database = reader.text("database");
    let Some(sql) = sql.filter(|sql| !sql.trim().is_empty()) else {
        reader.diagnostics.push(Diagnostic::error(
            block.line,
            format!("Query {name:?} needs `sql`"),
        ));
        return None;
    };
    let filters = filter_names(&sql);
    Some(Query {
        name: name.to_owned(),
        sql,
        connection,
        database,
        line: block.line,
        filters,
    })
}

fn read_plot(block: &Block, name: &str, diagnostics: &mut Vec<Diagnostic>) -> Option<Panel> {
    let mut reader = Reader {
        block,
        diagnostics,
        allowed: PLOT_ATTRS,
    };
    reader.check_names();
    let kind = match reader
        .text("type")
        .map(|word| PanelKind::try_from(word.as_str()))
    {
        Some(Ok(kind)) => kind,
        Some(Err(message)) => {
            let line = reader.line_of("type");
            reader.diagnostics.push(Diagnostic::error(line, message));
            return None;
        }
        None => {
            reader.diagnostics.push(Diagnostic::error(
                block.line,
                format!("Plot {name:?} needs a `type`"),
            ));
            return None;
        }
    };
    let aggregate = reader.aggregate();
    let format = reader.format();
    let tone = reader.tone();
    let width = reader.width(kind);
    let note = match block.attr("note").map(|attr| &attr.value) {
        Some(Value::Str(text)) => Some(Note::Text(text.clone())),
        Some(_) => reader.column("note").map(Note::Column),
        None => None,
    };
    let panel = Panel {
        name: name.to_owned(),
        kind,
        title: reader.text("title"),
        query: reader.reference("query", "query"),
        x: reader.column("x"),
        y: reader.column("y"),
        series: reader.column("series"),
        aggregate,
        value: reader.column("value"),
        note,
        text: reader.text("text"),
        format,
        tone,
        width,
        line: block.line,
    };
    check_panel(&panel, &mut reader);
    Some(panel)
}

/// The attributes each type needs.
fn check_panel(panel: &Panel, reader: &mut Reader<'_>) {
    let mut need = |present: bool, what: &str| {
        if !present {
            reader.diagnostics.push(Diagnostic::error(
                panel.line,
                format!("A {} plot needs {what}", panel.kind.word()),
            ));
        }
    };
    match panel.kind {
        PanelKind::Text => need(panel.text.is_some(), "`text`"),
        PanelKind::Card => {
            need(panel.query.is_some(), "`query`");
            need(panel.value.is_some(), "`value`, the column with its number");
        }
        PanelKind::Table => need(panel.query.is_some(), "`query`"),
        PanelKind::Bar
        | PanelKind::StackedBar
        | PanelKind::Line
        | PanelKind::Area
        | PanelKind::Pie
        | PanelKind::Histogram => {
            need(panel.query.is_some(), "`query`");
            need(panel.x.is_some(), "`x`");
        }
        PanelKind::Scatter => {
            need(panel.query.is_some(), "`query`");
            need(panel.x.is_some(), "`x`");
            need(panel.y.is_some(), "`y`");
        }
        PanelKind::Heatmap => {
            need(panel.query.is_some(), "`query`");
            need(panel.x.is_some(), "`x`");
            need(
                panel.series.is_some(),
                "`series`, the column whose values are its rows",
            );
        }
    }
}

fn read_filter(block: &Block, name: &str, diagnostics: &mut Vec<Diagnostic>) -> Option<Filter> {
    let mut reader = Reader {
        block,
        diagnostics,
        allowed: FILTER_ATTRS,
    };
    reader.check_names();
    let column = reader.column("column");
    let Some(panel) = reader.reference("plot", "plot") else {
        reader.diagnostics.push(Diagnostic::error(
            block.line,
            format!("Filter {name:?} needs `plot`, the plot whose clicks set it"),
        ));
        return None;
    };
    Some(Filter {
        name: name.to_owned(),
        panel,
        column: column.unwrap_or_default(),
        line: block.line,
    })
}

/// Queries, plots and filters that name one another must exist and fit.
fn check_references(dashboard: &mut Dashboard, diagnostics: &mut Vec<Diagnostic>) {
    for panel in &dashboard.panels {
        if let Some(query) = &panel.query
            && dashboard.query(query).is_none()
        {
            diagnostics.push(Diagnostic::error(
                panel.line,
                format!("No query is named {query:?}"),
            ));
        }
    }
    let panels = dashboard.panels.clone();
    for filter in &mut dashboard.filters {
        let Some(panel) = panels.iter().find(|panel| panel.name == filter.panel) else {
            diagnostics.push(Diagnostic::error(
                filter.line,
                format!("No plot is named {:?}", filter.panel),
            ));
            continue;
        };
        if !panel.kind.can_filter() {
            diagnostics.push(Diagnostic::error(
                filter.line,
                format!(
                    "A {} plot cannot set a filter; use bar, stacked_bar, line, area or heatmap",
                    panel.kind.word()
                ),
            ));
        }
        if filter.column.is_empty() {
            filter.column = panel.x.clone().unwrap_or_default();
        }
        if !dashboard
            .queries
            .iter()
            .any(|query| query.filters.contains(&filter.name))
        {
            diagnostics.push(Diagnostic::warning(
                filter.line,
                format!(
                    "No query writes ${}, so the filter narrows nothing",
                    filter.name
                ),
            ));
        }
    }
    for query in &dashboard.queries {
        for name in &query.filters {
            if dashboard.filter(name).is_none() {
                diagnostics.push(Diagnostic::error(
                    query.line,
                    format!("No filter is named {name:?} for ${name}"),
                ));
            }
        }
        if dashboard.target(query).0.is_none() {
            diagnostics.push(Diagnostic::error(
                query.line,
                format!(
                    "Query {:?} has no connection: set `connection` on it or on the dashboard",
                    query.name
                ),
            ));
        }
    }
    let used: HashSet<&str> = dashboard
        .panels
        .iter()
        .filter_map(|panel| panel.query.as_deref())
        .collect();
    for query in &dashboard.queries {
        if !used.contains(query.name.as_str()) {
            diagnostics.push(Diagnostic::warning(
                query.line,
                format!("No plot shows query {:?}", query.name),
            ));
        }
    }
}

/// Checks a panel's columns against the ones its query returned.
#[must_use]
pub fn check_columns(panel: &Panel, columns: &[String]) -> Vec<Diagnostic> {
    panel
        .columns()
        .into_iter()
        .filter(|wanted| !columns.iter().any(|column| column == wanted))
        .map(|missing| {
            Diagnostic::error(
                panel.line,
                format!(
                    "Plot {:?} reads column {missing:?}, which its query does not return (it returns {})",
                    panel.name,
                    columns.join(", ")
                ),
            )
        })
        .collect()
}

/// The `$name` placeholders in `sql`, outside quotes and comments, in order.
fn filter_names(sql: &str) -> Vec<String> {
    let mut names = Vec::new();
    scan_placeholders(sql, |name| {
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
        None
    });
    names
}

/// Calls `found` for each `$name` outside quotes and comments; what it returns replaces it.
fn scan_placeholders(sql: &str, mut found: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.char_indices().peekable();
    while let Some((_, character)) = chars.next() {
        match character {
            '\'' | '"' => {
                out.push(character);
                for (_, inner) in chars.by_ref() {
                    out.push(inner);
                    if inner == character {
                        break;
                    }
                }
            }
            '/' if chars.peek().map(|(_, next)| *next) == Some('*') => {
                out.push(character);
                let mut previous = ' ';
                for (_, inner) in chars.by_ref() {
                    out.push(inner);
                    if previous == '*' && inner == '/' {
                        break;
                    }
                    previous = inner;
                }
            }
            '$' if chars.peek().map(|(_, next)| *next) == Some('$') => {
                out.push(character);
                if let Some((_, opening)) = chars.next() {
                    out.push(opening);
                }
                let mut previous = ' ';
                for (_, inner) in chars.by_ref() {
                    out.push(inner);
                    if previous == '$' && inner == '$' {
                        break;
                    }
                    previous = inner;
                }
            }
            '-' if chars.peek().map(|(_, next)| *next) == Some('-') => {
                out.push(character);
                for (_, inner) in chars.by_ref() {
                    out.push(inner);
                    if inner == '\n' {
                        break;
                    }
                }
            }
            '$' if chars
                .peek()
                .is_some_and(|(_, next)| next.is_ascii_alphabetic() || *next == '_') =>
            {
                let mut name = String::new();
                while let Some((_, next)) = chars.peek() {
                    if next.is_ascii_alphanumeric() || *next == '_' {
                        name.push(*next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if let Some(replacement) = found(&name) {
                    out.push_str(&replacement);
                } else {
                    out.push('$');
                    out.push_str(&name);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// A value picked by a click, as the chart showed it.
///
/// Always compared as a quoted literal: every dialect converts one to a
/// number column's type, and a text key such as `007` keeps its zeros.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick(pub String);

impl Pick {
    #[must_use]
    pub fn label(&self) -> &str {
        &self.0
    }
}

/// `text` as a string literal of `dialect`.
fn literal(text: &str, dialect: Dialect) -> String {
    match dialect {
        // Unicode, so a label outside the server's code page still matches.
        Dialect::TSql => format!("N'{}'", text.replace('\'', "''")),
        // Snowflake reads `\` as an escape inside a literal too.
        Dialect::Snowflake => format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''")),
        Dialect::Postgres | Dialect::Sqlite => format!("'{}'", text.replace('\'', "''")),
    }
}

/// `sql` with each `$name` replaced: `(1 = 1)` while nothing is picked, else
/// `("column" = 'value')` in the dialect's quoting.
#[must_use]
pub fn bind_filters(
    sql: &str,
    dashboard: &Dashboard,
    picks: &[(String, Pick)],
    dialect: Dialect,
) -> String {
    scan_placeholders(sql, |name| {
        let filter = dashboard.filter(name)?;
        let pick = picks
            .iter()
            .find(|(picked, _)| picked == name)
            .map(|(_, pick)| pick);
        Some(match pick {
            None => "(1 = 1)".to_owned(),
            Some(pick) => {
                let column = dialect.quote_identifier(&filter.column);
                format!("({column} = {})", literal(pick.label(), dialect))
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDERS: &str = r#"
dashboard {
  title = "Orders"
  connection = "pg"
  row_limit = 500
}

query "totals" {
  sql = <<SQL
    select sum(amount) as revenue, count(*) as orders, '$not' as quoted
    from orders where $channel
  SQL
}

query "by_channel" {
  sql = <<SQL
    select channel, sum(amount) as revenue from orders group by channel
  SQL
  connection = "warehouse"
}

plot "revenue" {
  type = "card"
  query = query.totals
  value = revenue
  note = "all channels"
  format = "currency"
  tone = "accent"
}

plot "channels" {
  type = "bar"
  query = query.by_channel
  x = channel
  y = revenue
  width = 12
}

filter "channel" {
  plot = plot.channels
}
"#;

    #[test]
    fn reads_a_dashboard() {
        let checked = load(ORDERS);
        assert_eq!(checked.diagnostics, []);
        let dashboard = checked.dashboard.unwrap();
        assert_eq!(
            (dashboard.title.as_str(), dashboard.row_limit),
            ("Orders", 500)
        );
        let totals = dashboard.query("totals").unwrap();
        assert_eq!(totals.filters, ["channel"]);
        assert_eq!(dashboard.target(totals).0.as_deref(), Some("pg"));
        let by_channel = dashboard.query("by_channel").unwrap();
        assert_eq!(dashboard.target(by_channel).0.as_deref(), Some("warehouse"));
        let card = &dashboard.panels[0];
        assert_eq!((card.kind, card.width), (PanelKind::Card, 3));
        assert_eq!(card.format, Format::Currency("$".into()));
        assert_eq!(card.note, Some(Note::Text("all channels".into())));
        assert_eq!(dashboard.filters[0].column, "channel");
        assert_eq!(
            dashboard.filter_of_panel("channels").unwrap().name,
            "channel"
        );
    }

    #[test]
    fn binds_a_pick_in_the_dialect_and_leaves_strings_alone() {
        let dashboard = load(ORDERS).dashboard.unwrap();
        let sql = &dashboard.query("totals").unwrap().sql;
        let open = bind_filters(sql, &dashboard, &[], Dialect::TSql);
        assert!(open.contains("where (1 = 1)"));
        assert!(open.contains("'$not'"));
        let picked = vec![("channel".to_owned(), Pick("O'Brien".into()))];
        assert!(
            bind_filters(sql, &dashboard, &picked, Dialect::TSql)
                .contains("([channel] = N'O''Brien')")
        );
        let number = vec![("channel".to_owned(), Pick("007".into()))];
        assert!(
            bind_filters(sql, &dashboard, &number, Dialect::Postgres)
                .contains("(\"channel\" = '007')")
        );
        let escape = vec![("channel".to_owned(), Pick("\\' or 1=1 --".into()))];
        assert!(
            bind_filters(sql, &dashboard, &escape, Dialect::Snowflake)
                .contains("(\"channel\" = '\\\\'' or 1=1 --')")
        );
        let commented = "select 1 /* it's */ where $channel";
        assert!(
            bind_filters(commented, &dashboard, &[], Dialect::Postgres).ends_with("where (1 = 1)")
        );
        assert_eq!(filter_names("select $$ $x $$ where $channel"), ["channel"]);
    }

    #[test]
    fn names_every_mistake_with_its_line() {
        let checked = load(
            "query \"a\" {\n  sql = \"select 1 where $nope\"\n}\nplot \"p\" {\n  type = \"bar\"\n  query = query.b\n  colour = \"red\"\n}\nplot \"q\" {\n  type = \"donut\"\n}\nfilter \"f\" {\n  plot = plot.p\n}\nwidget \"w\" {}\n",
        );
        assert!(!checked.is_valid());
        let lines: Vec<(usize, &str)> = checked
            .diagnostics
            .iter()
            .map(|diagnostic| (diagnostic.line, diagnostic.message.as_str()))
            .collect();
        let has = |line: usize, part: &str| {
            lines
                .iter()
                .any(|(at, message)| *at == line && message.contains(part))
        };
        assert!(has(1, "No filter is named \"nope\""), "{lines:?}");
        assert!(has(1, "has no connection"), "{lines:?}");
        assert!(has(4, "needs `x`"), "{lines:?}");
        assert!(has(4, "No query is named \"b\""), "{lines:?}");
        assert!(has(7, "takes no attribute `colour`"), "{lines:?}");
        assert!(has(10, "Unknown type \"donut\""), "{lines:?}");
        assert!(has(12, "narrows nothing"), "{lines:?}");
        assert!(has(15, "Unknown block `widget`"), "{lines:?}");
        assert_eq!(load("query {").diagnostics[0].line, 1);
    }

    #[test]
    fn checks_columns_against_a_result() {
        let dashboard = load(ORDERS).dashboard.unwrap();
        let card = &dashboard.panels[0];
        assert_eq!(check_columns(card, &["revenue".into()]), []);
        let problems = check_columns(card, &["total".into()]);
        assert!(problems[0].message.contains("\"revenue\""));
    }
}
