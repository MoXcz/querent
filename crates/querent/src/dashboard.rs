//! A dashboard from a `.dash` file or a `-- %%` notebook, in its own window.
//!
//! Queries run on open and on Refresh, never on a timer: at most
//! [`MAX_RUNNING`] at once, each read-only on its own connection and capped
//! at the file's row limit. Closing the window cancels them on the server.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, TitleBar, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, prelude::FluentBuilder as _,
    px, relative, rems,
};
use sql_dash::{
    Aggregate, Checked, Dashboard, Note, Panel, PanelKind, Pick, Severity, Tone, runner,
};
use sql_db::{CancelHandle, QueryError, ResultSet, Value};

use crate::cell_stats::{number, shortened};
use crate::chart_data::{self, ChartData, ChartKind, ChartSpec, Encoding, Measure};
use crate::chart_plot::PickHandler;
use crate::query_tab::chart::render_data;
use crate::{connections, tokio_bridge};

/// Queries a dashboard runs at once; the rest wait their turn.
const MAX_RUNNING: usize = 4;
/// Rows a table panel draws; the query may hold more.
const TABLE_ROWS: usize = 100;
const RELOAD_DEBOUNCE: Duration = Duration::from_millis(300);

/// What a dashboard window shows.
#[derive(Debug, Clone)]
pub enum DashSource {
    File(PathBuf),
    /// A `.sql` text cut into cells, on the tab's connection.
    Notebook {
        title: String,
        text: String,
        connection: String,
        database: String,
        /// Its file, read again when it changes on disk.
        file: Option<PathBuf>,
    },
}

impl DashSource {
    fn file(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(path),
            Self::Notebook { file, .. } => file.as_deref(),
        }
    }

    fn checked(&self, text: Option<String>) -> Checked {
        match self {
            Self::File(_) => sql_dash::load(&text.unwrap_or_default()),
            Self::Notebook {
                title,
                text: written,
                connection,
                database,
                ..
            } => sql_dash::notebook::load(
                text.as_deref().unwrap_or(written),
                title,
                connection,
                Some(database),
            ),
        }
    }
}

enum QueryState {
    Running,
    Done {
        result: Arc<ResultSet>,
        elapsed: Duration,
    },
    Failed(SharedString),
}

struct RunningQuery {
    cancel: CancelHandle,
    task: Task<()>,
    generation: u64,
}

pub struct DashboardView {
    source: DashSource,
    checked: Option<Checked>,
    load_error: Option<SharedString>,
    results: HashMap<String, QueryState>,
    charts: HashMap<String, Result<Arc<ChartData>, SharedString>>,
    picks: Vec<(String, Pick)>,
    running: HashMap<String, RunningQuery>,
    semaphore: Arc<tokio::sync::Semaphore>,
    generation: u64,
    load_task: Option<Task<()>>,
    export_task: Option<Task<()>>,
    _watcher: Option<notify::RecommendedWatcher>,
    _watch_task: Option<Task<()>>,
}

/// Whether `path` names a dashboard file, whatever the case of its extension.
pub(crate) fn is_dashboard(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("dash"))
}

/// Opens `source` in a window of its own.
pub fn open(source: DashSource, cx: &mut App) {
    let options = crate::window_options(1200., 860., cx);
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title("Querent dashboard");
        cx.new(|cx| DashboardView::new(source, window, cx))
    });
    if let Err(error) = opened {
        tracing::warn!(%error, "could not open the dashboard window");
    }
}

impl DashboardView {
    fn new(source: DashSource, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (watcher, watch_task) = match source.file() {
            Some(path) => Self::watch(path, window, cx),
            None => (None, None),
        };
        let mut view = Self {
            source,
            checked: None,
            load_error: None,
            results: HashMap::new(),
            charts: HashMap::new(),
            picks: Vec::new(),
            running: HashMap::new(),
            semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_RUNNING)),
            generation: 0,
            load_task: None,
            export_task: None,
            _watcher: watcher,
            _watch_task: watch_task,
        };
        view.load(false, window, cx);
        view
    }

    /// Reloads when the file changes on disk, a moment after the last write.
    fn watch(
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Option<notify::RecommendedWatcher>, Option<Task<()>>) {
        use notify::Watcher as _;
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<()>();
        // notify reports canonical paths.
        let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let folder = target.parent().unwrap_or(&target).to_path_buf();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if event.kind.is_access() || !event.paths.contains(&target) {
                return;
            }
            if sender.send(()).is_err() {
                tracing::debug!("dashboard watcher outlived its window");
            }
        });
        // Editors save by renaming over the file, so the folder is what stays watched.
        let watcher = watcher.and_then(|mut watcher| {
            watcher.watch(&folder, notify::RecursiveMode::NonRecursive)?;
            Ok(watcher)
        });
        let watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                tracing::warn!(%error, "cannot watch the dashboard file; reload it by hand");
                return (None, None);
            }
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            while receiver.recv().await.is_some() {
                cx.background_executor().timer(RELOAD_DEBOUNCE).await;
                while receiver.try_recv().is_ok() {}
                let reloaded = this.update_in(cx, |this, window, cx| this.load(true, window, cx));
                if reloaded.is_err() {
                    return;
                }
            }
        });
        (Some(watcher), Some(task))
    }

    /// Reads and checks the source, then runs every query. A notebook reads
    /// its file only once it changed on disk; at first it has the tab's text.
    fn load(&mut self, from_disk: bool, window: &mut Window, cx: &mut Context<Self>) {
        let file = match &self.source {
            DashSource::File(path) => Some(path.clone()),
            DashSource::Notebook { file, .. } => file.clone().filter(|_| from_disk),
        };
        self.load_task = Some(cx.spawn_in(window, async move |this, cx| {
            let text = match file {
                Some(file) => {
                    let read = cx
                        .background_executor()
                        .spawn(async move { crate::query_tab::read_sql_file(&file) })
                        .await;
                    Some(read.map(|file| file.text))
                }
                None => None,
            };
            let updated = this.update_in(cx, |this, window, cx| {
                match text {
                    Some(Err(message)) => {
                        this.load_error = Some(message.into());
                    }
                    Some(Ok(text)) => {
                        this.load_error = None;
                        this.checked = Some(this.source.checked(Some(text)));
                    }
                    None => {
                        this.load_error = None;
                        this.checked = Some(this.source.checked(None));
                    }
                }
                if let Some(dashboard) = this.dashboard() {
                    window.set_window_title(&format!("{} - Querent", dashboard.title));
                }
                this.picks.retain(|(name, _)| {
                    this.checked
                        .as_ref()
                        .and_then(|checked| checked.dashboard.as_ref())
                        .is_some_and(|dashboard| dashboard.filter(name).is_some())
                });
                this.run(None, cx);
            });
            if let Err(error) = updated {
                tracing::debug!(%error, "dashboard closed while it loaded");
            }
        }));
    }

    fn dashboard(&self) -> Option<&Dashboard> {
        self.checked.as_ref()?.dashboard.as_ref()
    }

    /// Runs every query, or those named in `only`, cancelling their earlier runs.
    fn run(&mut self, only: Option<&HashSet<String>>, cx: &mut Context<Self>) {
        let Some(dashboard) = self.dashboard().cloned() else {
            self.cancel_all();
            self.results.clear();
            self.charts.clear();
            cx.notify();
            return;
        };
        let panels: HashSet<&str> = dashboard
            .panels
            .iter()
            .map(|panel| panel.name.as_str())
            .collect();
        self.charts.retain(|name, _| panels.contains(name.as_str()));
        let names: HashSet<&str> = dashboard
            .queries
            .iter()
            .map(|query| query.name.as_str())
            .collect();
        self.results.retain(|name, _| names.contains(name.as_str()));
        for query in &dashboard.queries {
            if only.is_some_and(|only| !only.contains(&query.name)) {
                continue;
            }
            if let Some(previous) = self.running.remove(&query.name) {
                previous.cancel.cancel();
                previous.task.detach();
            }
            let (connection, _) = dashboard.target(query);
            let connection = connection.unwrap_or_default();
            let Some(saved) = connections::find(cx, &connection) else {
                self.fail(
                    &query.name,
                    format!("No saved connection is named {connection:?}."),
                );
                continue;
            };
            let config = match saved.config() {
                Ok(config) => config,
                Err(error) => {
                    self.fail(&query.name, format!("Connection {connection}: {error}"));
                    continue;
                }
            };
            let prepared = match runner::prepare(&dashboard, query, config, &self.picks) {
                Ok(prepared) => prepared,
                Err(refused) => {
                    self.fail(&query.name, format!("{refused}."));
                    continue;
                }
            };
            self.start(prepared, cx);
        }
        cx.notify();
    }

    fn fail(&mut self, name: &str, message: String) {
        self.results
            .insert(name.to_owned(), QueryState::Failed(message.into()));
    }

    fn start(&mut self, prepared: runner::Prepared, cx: &mut Context<Self>) {
        let name = prepared.name.clone();
        let cancel = CancelHandle::new();
        let semaphore = self.semaphore.clone();
        let work = tokio_bridge::spawn(cx, {
            let cancel = cancel.clone();
            async move {
                let Ok(_permit) = semaphore.acquire_owned().await else {
                    return Err(QueryError::Cancelled);
                };
                if cancel_requested(&cancel) {
                    return Err(QueryError::Cancelled);
                }
                let started = Instant::now();
                let result = runner::run(prepared, &cancel).await?;
                Ok((result, started.elapsed()))
            }
        });
        self.generation += 1;
        let generation = self.generation;
        let task = cx.spawn({
            let name = name.clone();
            async move |this, cx| {
                let outcome = work.await;
                let updated = this.update(cx, |this, cx| {
                    this.finish(&name, generation, outcome, cx);
                });
                if let Err(error) = updated {
                    tracing::debug!(%error, "dashboard closed before a query finished");
                }
            }
        });
        self.results.insert(name.clone(), QueryState::Running);
        self.running.insert(
            name,
            RunningQuery {
                cancel,
                task,
                generation,
            },
        );
    }

    fn finish(
        &mut self,
        name: &str,
        generation: u64,
        outcome: anyhow::Result<Result<(Arc<ResultSet>, Duration), QueryError>>,
        cx: &mut Context<Self>,
    ) {
        if self.running.get(name).map(|running| running.generation) != Some(generation) {
            return;
        }
        self.running.remove(name);
        let state = match outcome {
            Ok(Ok((result, elapsed))) => QueryState::Done { result, elapsed },
            Ok(Err(QueryError::Cancelled)) => QueryState::Failed("Cancelled.".into()),
            Ok(Err(error)) => QueryState::Failed(error.to_string().into()),
            Err(error) => QueryState::Failed(format!("the query task failed: {error}").into()),
        };
        self.results.insert(name.to_owned(), state);
        self.build_charts(name);
        cx.notify();
    }

    /// The charts of the panels that show `query`, from its new result.
    fn build_charts(&mut self, query: &str) {
        let Some(dashboard) = self.dashboard().cloned() else {
            return;
        };
        let Some(QueryState::Done { result, .. }) = self.results.get(query) else {
            return;
        };
        let result = result.clone();
        for panel in dashboard
            .panels
            .iter()
            .filter(|panel| panel.kind.is_chart() && panel.query.as_deref() == Some(query))
        {
            let chart = chart_spec(panel, &result).and_then(|spec| {
                let mut data =
                    chart_data::build(&result, None, spec).map_err(SharedString::from)?;
                if let Some(title) = &panel.title {
                    data.title.clone_from(title);
                }
                Ok(Arc::new(data))
            });
            self.charts.insert(panel.name.clone(), chart);
        }
    }

    /// A click on a value: sets the filter, or clears it when it is already that value.
    fn pick(&mut self, filter: &str, label: &str, cx: &mut Context<Self>) {
        let pick = Pick(label.to_owned());
        let same = self
            .picks
            .iter()
            .any(|(name, picked)| name == filter && *picked == pick);
        self.picks.retain(|(name, _)| name != filter);
        if !same {
            self.picks.push((filter.to_owned(), pick));
        }
        self.rerun_filtered(filter, cx);
    }

    fn clear_pick(&mut self, filter: &str, cx: &mut Context<Self>) {
        self.picks.retain(|(name, _)| name != filter);
        self.rerun_filtered(filter, cx);
    }

    fn rerun_filtered(&mut self, filter: &str, cx: &mut Context<Self>) {
        let Some(dashboard) = self.dashboard() else {
            return;
        };
        let affected: HashSet<String> = dashboard
            .queries
            .iter()
            .filter(|query| query.filters.iter().any(|name| name == filter))
            .map(|query| query.name.clone())
            .collect();
        self.run(Some(&affected), cx);
    }

    fn cancel_all(&mut self) {
        for (_, running) in self.running.drain() {
            running.cancel.cancel();
            // Detached, so the cancel request still reaches the server.
            running.task.detach();
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.source {
            DashSource::File(_) => self.load(true, window, cx),
            DashSource::Notebook { .. } => self.run(None, cx),
        }
    }

    fn export_html(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dashboard) = self.dashboard().cloned() else {
            window.push_notification("The dashboard has errors; fix them before exporting.", cx);
            return;
        };
        let results: HashMap<String, Arc<ResultSet>> = self
            .results
            .iter()
            .filter_map(|(name, state)| match state {
                QueryState::Done { result, .. } => Some((name.clone(), result.clone())),
                QueryState::Running | QueryState::Failed(_) => None,
            })
            .collect();
        let charts: HashMap<String, Arc<ChartData>> = self
            .charts
            .iter()
            .filter_map(|(name, chart)| {
                chart
                    .as_ref()
                    .ok()
                    .map(|chart| (name.clone(), chart.clone()))
            })
            .collect();
        let html = crate::dash_html::page(&dashboard, &results, &charts, &self.picks);
        let folder = self
            .source
            .file()
            .and_then(Path::parent)
            .map_or_else(std::env::temp_dir, Path::to_path_buf);
        let name = format!("{}.html", file_name_of(&dashboard.title));
        let chosen = cx.prompt_for_new_path(&folder, Some(&name));
        self.export_task = Some(cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let written = cx
                .background_executor()
                .spawn({
                    let path = path.clone();
                    async move { std::fs::write(&path, html) }
                })
                .await;
            let shown = cx.update(|window, cx| {
                let note = match written {
                    Ok(()) => Notification::success(format!("Saved {}", path.display())),
                    Err(error) => {
                        Notification::error(format!("Could not save {}: {error}", path.display()))
                    }
                };
                window.push_notification(note, cx);
            });
            if let Err(error) = shown {
                tracing::debug!(%error, "dashboard closed before the export finished");
            }
        }));
    }
}

/// Whether the query should not start: cancelled while it waited its turn.
fn cancel_requested(cancel: &CancelHandle) -> bool {
    let waiting = cancel.cancelled();
    futures_now(waiting)
}

/// Polls `future` once: done means the cancel already happened.
fn futures_now(future: impl std::future::Future<Output = ()>) -> bool {
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    future.as_mut().poll(&mut context).is_ready()
}

fn file_name_of(title: &str) -> String {
    let name: String = title
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect();
    if name.trim_matches('_').is_empty() {
        "dashboard".to_owned()
    } else {
        name
    }
}

impl Drop for DashboardView {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

/// A panel's chart: its columns found by name in its query's result.
fn chart_spec(panel: &Panel, result: &ResultSet) -> Result<ChartSpec, SharedString> {
    let index = |name: &Option<String>| -> Result<Option<usize>, SharedString> {
        let Some(name) = name else { return Ok(None) };
        result
            .columns
            .iter()
            .position(|column| column.name == *name)
            .map(Some)
            .ok_or_else(|| format!("The query returns no column {name:?}.").into())
    };
    let x = index(&panel.x)?.ok_or_else(|| SharedString::from("The plot has no x."))?;
    let measure = match index(&panel.y)? {
        Some(column) => Measure::Column {
            column,
            aggregate: match panel.aggregate {
                Aggregate::Sum => chart_data::Aggregate::Sum,
                Aggregate::Average => chart_data::Aggregate::Average,
                Aggregate::Count => chart_data::Aggregate::Count,
                Aggregate::Min => chart_data::Aggregate::Min,
                Aggregate::Max => chart_data::Aggregate::Max,
            },
        },
        None => Measure::Rows,
    };
    let kind = match panel.kind {
        PanelKind::Bar => ChartKind::Bar,
        PanelKind::StackedBar => ChartKind::StackedBar,
        PanelKind::Line => ChartKind::Line,
        PanelKind::Area => ChartKind::Area,
        PanelKind::Scatter => ChartKind::Scatter,
        PanelKind::Pie => ChartKind::Pie,
        PanelKind::Histogram => ChartKind::Histogram,
        PanelKind::Heatmap => ChartKind::Heatmap,
        PanelKind::Text | PanelKind::Card | PanelKind::Table => {
            return Err("Not a chart.".into());
        }
    };
    Ok(ChartSpec {
        kind,
        encoding: Some(Encoding {
            x,
            measure,
            split: index(&panel.series)?,
        }),
    })
}

/// A card's number and note, as its format and its row give them.
pub(crate) fn card_text(panel: &Panel, result: &ResultSet) -> (String, Option<String>) {
    let row = result.rows.first();
    let cell = |name: &str| -> Option<&Value> {
        let index = result
            .columns
            .iter()
            .position(|column| column.name == name)?;
        row?.get(index)
    };
    let value = panel.value.as_deref().and_then(cell).map_or_else(
        || "–".to_owned(),
        |value| match number(value) {
            Some(number) if *value != Value::Null => {
                sql_dash::format::format_number(number, &panel.format)
            }
            Some(_) | None => value.to_string(),
        },
    );
    let note = match &panel.note {
        Some(Note::Text(text)) => Some(text.clone()),
        Some(Note::Column(column)) => cell(column).map(ToString::to_string),
        None => None,
    };
    (value, note)
}

fn tone_color(tone: Tone, cx: &App) -> Hsla {
    let theme = cx.theme();
    match tone {
        Tone::Neutral => theme.border,
        Tone::Accent => theme.primary,
        Tone::Success => theme.success,
        Tone::Warning => theme.warning,
        Tone::Danger => theme.danger,
    }
}

impl DashboardView {
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let title = self.dashboard().map_or_else(
            || SharedString::from("Dashboard"),
            |dashboard| dashboard.title.clone().into(),
        );
        let running = self.running.len();
        let failed = self
            .results
            .values()
            .filter(|state| matches!(state, QueryState::Failed(_)))
            .count();
        let slowest = self
            .results
            .values()
            .filter_map(|state| match state {
                QueryState::Done { elapsed, .. } => Some(*elapsed),
                QueryState::Running | QueryState::Failed(_) => None,
            })
            .max();
        let status = if running > 0 {
            format!("{running} running")
        } else if failed > 0 {
            format!("{failed} failed")
        } else {
            slowest.map_or_else(String::new, |slowest| {
                format!("slowest query {:.2}s", slowest.as_secs_f64())
            })
        };
        let chips = self.picks.iter().map(|(name, pick)| {
            let filter = name.clone();
            let column = self
                .dashboard()
                .and_then(|dashboard| dashboard.filter(name))
                .map_or_else(|| name.clone(), |filter| filter.column.clone());
            Button::new(SharedString::from(format!("pick-{name}")))
                .xsmall()
                .outline()
                .label(format!("{column} = {}", pick.label()))
                .icon(IconName::Close)
                .tooltip("Clear this filter")
                .on_click(cx.listener(move |this, _, _, cx| this.clear_pick(&filter, cx)))
        });
        h_flex()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children((running > 0).then(|| Spinner::new().small()))
            .child(div().text_sm().text_color(muted).child(status))
            .children(chips)
            .child(div().flex_1())
            .child(
                Button::new("export-html")
                    .small()
                    .ghost()
                    .icon(LucideIcon::Download)
                    .label("Export HTML")
                    .disabled(self.dashboard().is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.export_html(window, cx))),
            )
            .child(
                Button::new("refresh")
                    .small()
                    .primary()
                    .label("Refresh")
                    .tooltip("Run every query again")
                    .disabled(running > 0)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
    }

    fn render_diagnostics(&self, cx: &App) -> Option<impl IntoElement> {
        let mut lines: Vec<(bool, String)> = Vec::new();
        if let Some(error) = &self.load_error {
            lines.push((true, error.to_string()));
        }
        if let Some(checked) = &self.checked {
            lines.extend(checked.diagnostics.iter().map(|diagnostic| {
                let at = if diagnostic.line == 0 {
                    String::new()
                } else {
                    format!("Line {}: ", diagnostic.line)
                };
                (
                    diagnostic.severity == Severity::Error,
                    format!("{at}{}", diagnostic.message),
                )
            }));
        }
        (!lines.is_empty()).then(|| {
            v_flex()
                .gap_1()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_sm()
                .children(lines.into_iter().map(|(error, line)| {
                    div()
                        .text_color(if error {
                            cx.theme().danger
                        } else {
                            cx.theme().warning
                        })
                        .child(line)
                }))
        })
    }

    fn render_panel(&self, panel: &Panel, cx: &mut Context<Self>) -> AnyElement {
        let body = self.panel_body(panel, cx);
        self.render_panel_frame(panel, body, cx)
    }

    fn panel_body(&self, panel: &Panel, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let state = panel
            .query
            .as_ref()
            .and_then(|query| self.results.get(query));
        match (panel.kind, state) {
            (PanelKind::Text, _) => div()
                .text_sm()
                .text_color(muted)
                .child(panel.text.clone().unwrap_or_default())
                .into_any_element(),
            (_, None | Some(QueryState::Running)) => h_flex()
                .flex_1()
                .justify_center()
                .child(Spinner::new())
                .into_any_element(),
            (_, Some(QueryState::Failed(message))) => div()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(message.clone())
                .into_any_element(),
            (PanelKind::Card, Some(QueryState::Done { result, .. })) => {
                let (value, note) = card_text(panel, result);
                // Long text gets smaller rather than wrapping at its separators.
                let number = div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .map(|number| {
                        if value.chars().count() <= 10 {
                            number.text_3xl()
                        } else {
                            number.text_2xl()
                        }
                    })
                    .child(value);
                v_flex()
                    .gap_1()
                    .child(number)
                    .children(
                        note.map(|note| div().text_sm().text_color(muted).truncate().child(note)),
                    )
                    .into_any_element()
            }
            (PanelKind::Table, Some(QueryState::Done { result, .. })) => {
                render_table(&panel.name, result, cx)
            }
            (_, Some(QueryState::Done { .. })) => match self.charts.get(&panel.name) {
                Some(Ok(data)) => {
                    let on_pick = self.pick_handler(panel, cx);
                    render_data(
                        ElementId::Name(format!("dash-plot-{}", panel.name).into()),
                        data,
                        on_pick,
                        cx,
                    )
                }
                Some(Err(message)) => div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(message.clone())
                    .into_any_element(),
                None => div().into_any_element(),
            },
        }
    }

    fn render_panel_frame(
        &self,
        panel: &Panel,
        body: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let height = match panel.kind {
            PanelKind::Text => None,
            PanelKind::Card => Some(rems(8.)),
            PanelKind::Table
            | PanelKind::Bar
            | PanelKind::StackedBar
            | PanelKind::Line
            | PanelKind::Area
            | PanelKind::Scatter
            | PanelKind::Pie
            | PanelKind::Histogram
            | PanelKind::Heatmap => Some(rems(20.)),
        };
        // Charts show their own title; the rest get theirs here.
        let title = (!panel.kind.is_chart())
            .then(|| panel.title.clone())
            .flatten();
        let filtered_by = self
            .dashboard()
            .and_then(|dashboard| dashboard.filter_of_panel(&panel.name))
            .is_some();
        let share = f32::from(panel.width) / f32::from(sql_dash::model::GRID_COLUMNS);
        div()
            .w(relative(share))
            .p_1p5()
            .child(
                v_flex()
                    .when_some(height, gpui_kit::Styled::h)
                    .gap_1()
                    .p_3()
                    .bg(cx.theme().secondary)
                    .border_1()
                    .border_color(cx.theme().border)
                    .when(panel.kind == PanelKind::Card, |card| {
                        card.border_l_4().border_color(tone_color(panel.tone, cx))
                    })
                    .rounded(cx.theme().radius)
                    .children(title.map(|title| {
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted)
                            .child(title)
                    }))
                    .child(div().flex_1().min_h_0().child(body))
                    .children(filtered_by.then(|| {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Click a value to filter the dashboard")
                    })),
            )
            .into_any_element()
    }

    fn pick_handler(&self, panel: &Panel, cx: &mut Context<Self>) -> Option<PickHandler> {
        let filter = self.dashboard()?.filter_of_panel(&panel.name)?.name.clone();
        let view = cx.weak_entity();
        Some(std::rc::Rc::new(
            move |label: SharedString, _window: &mut Window, cx: &mut App| {
                let picked = view.update(cx, |view, cx| view.pick(&filter, &label, cx));
                if let Err(error) = picked {
                    tracing::debug!(%error, "dashboard closed before a pick");
                }
            },
        ))
    }
}

fn render_table(name: &str, result: &ResultSet, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let cell = |text: SharedString| div().flex_none().w(px(140.)).pr_2().truncate().child(text);
    let header = h_flex()
        .text_color(muted)
        .font_weight(FontWeight::MEDIUM)
        .children(
            result
                .columns
                .iter()
                .map(|column| cell(column.name.clone().into())),
        );
    let rows = result.rows.iter().take(TABLE_ROWS).map(|row| {
        h_flex()
            .border_t_1()
            .border_color(cx.theme().border)
            .children(row.iter().map(|value| cell(shortened(value))))
    });
    let more = (result.rows.len() > TABLE_ROWS || result.truncated).then(|| {
        div()
            .text_color(muted)
            .pt_1()
            .child(format!("The first {TABLE_ROWS} rows"))
    });
    div()
        .id(ElementId::Name(format!("table-{name}").into()))
        .size_full()
        .overflow_scroll()
        .text_xs()
        .child(v_flex().child(header).children(rows).children(more))
        .into_any_element()
}

impl Render for DashboardView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panels: Vec<AnyElement> = self
            .dashboard()
            .map_or_default(|dashboard| dashboard.panels.clone())
            .iter()
            .map(|panel| self.render_panel(panel, cx))
            .collect();
        let title = self.dashboard().map_or_else(
            || "Dashboard".to_owned(),
            |dashboard| dashboard.title.clone(),
        );
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .when(crate::workspace::DRAWS_TITLE_BAR, |view| {
                view.child(
                    TitleBar::new().h(rems(2.125)).child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{title} - Querent")),
                    ),
                )
            })
            .child(self.render_header(cx))
            .children(self.render_diagnostics(cx))
            .child(
                div()
                    .id("dashboard-panels")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2p5()
                    .child(h_flex().flex_wrap().items_start().children(panels)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sql_db::Column;

    fn result(columns: &[&str], rows: Vec<Vec<Value>>) -> ResultSet {
        ResultSet::new(
            columns
                .iter()
                .map(|name| Column {
                    name: (*name).to_owned(),
                    type_name: String::new(),
                })
                .collect(),
            rows,
        )
    }

    fn panel(text: &str) -> Panel {
        let checked = sql_dash::load(&format!(
            "dashboard {{ connection = \"pg\" }}\nquery \"q\" {{ sql = \"select 1\" }}\n{text}"
        ));
        checked
            .dashboard
            .unwrap_or_else(|| panic!("{:?}", checked.diagnostics))
            .panels
            .remove(0)
    }

    #[test]
    fn a_card_formats_its_value_and_reads_its_note() {
        let card = panel(
            "plot \"c\" {\n  type = \"card\"\n  query = query.q\n  value = revenue\n  note = day\n  format = \"currency\"\n}",
        );
        let rows = result(
            &["revenue", "day"],
            vec![vec![
                Value::Decimal("1234.5".into()),
                Value::Text("Mon".into()),
            ]],
        );
        assert_eq!(
            card_text(&card, &rows),
            ("$1,234.50".to_owned(), Some("Mon".to_owned()))
        );
        assert_eq!(card_text(&card, &result(&["revenue"], Vec::new())).0, "–");
    }

    #[test]
    fn a_chart_finds_its_columns_by_name() {
        let bar = panel(
            "plot \"b\" {\n  type = \"stacked_bar\"\n  query = query.q\n  x = day\n  y = revenue\n  series = channel\n  aggregate = \"max\"\n}",
        );
        let rows = result(&["channel", "day", "revenue"], Vec::new());
        let spec = chart_spec(&bar, &rows).unwrap();
        assert_eq!(spec.kind, ChartKind::StackedBar);
        assert_eq!(
            spec.encoding,
            Some(Encoding {
                x: 1,
                measure: Measure::Column {
                    column: 2,
                    aggregate: chart_data::Aggregate::Max,
                },
                split: Some(0),
            })
        );
        assert!(chart_spec(&bar, &result(&["day"], Vec::new())).is_err());
    }

    #[test]
    fn a_cancel_before_the_start_is_seen() {
        let cancel = CancelHandle::new();
        assert!(!cancel_requested(&cancel));
        cancel.cancel();
        assert!(cancel_requested(&cancel));
    }
}
