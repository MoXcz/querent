//! The results half of a tab: the grid, the result-set bar, messages and CSV export.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, RopeExt as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::table::DataTable;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, Size, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    Action, Anchor, AnyElement, AsyncApp, ClipboardItem, Context, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Styled as _,
    WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};
use sql_db::{Headers, QueryOutput, ResultSet};

use super::{CancelQuery, ExportCsv, ExportJson, QueryState, QueryTab, ResultView};
use crate::KEY_CONTEXT;
use crate::cell_stats::{SelectionStats, group_digits, summarize};
use crate::results_table::{
    ColumnFilters, CopiedRows, CopySelection, CopySelectionWithHeaders, ShownRows, Sort,
    matching_rows, row_height,
};

/// Wait after the last key before the grid is filtered.
const FILTER_DELAY: std::time::Duration = std::time::Duration::from_millis(150);
/// Wait after the selection last changed before it is summed, so a drag is summed once.
const SUMMARY_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

#[derive(Clone, Copy)]
enum ExportFormat {
    Csv,
    Json,
}

impl ExportFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

/// Which rows of a result pass the filters.
enum RowFilter {
    /// The rows the grid already keeps; `None` is every row.
    Keep(Option<Arc<Vec<usize>>>),
    /// Rows that contain the lowercase text and pass the column filters.
    Matching(String, ColumnFilters),
}

/// Messages drawn at once; a loop of `PRINT`s can produce far more.
const MAX_SHOWN_MESSAGES: usize = 1_000;

impl QueryTab {
    pub(super) fn show_result_set(
        &mut self,
        output: &QueryOutput,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let shown = output.result_sets.get(index).cloned().unwrap_or_default();
        self.show_result(index, shown, cx);
    }

    pub(super) fn show_result(
        &mut self,
        index: usize,
        shown: Arc<ResultSet>,
        cx: &mut Context<Self>,
    ) {
        self.shown_index = index;
        self.grid_keys.reset();
        if shown.columns.is_empty() && matches!(self.view, ResultView::Chart | ResultView::Profile)
        {
            self.view = ResultView::Grid;
        }
        let same_columns = self
            .shown_result
            .as_ref()
            .is_some_and(|previous| previous.columns == shown.columns);
        if !same_columns {
            self.chart.columns_changed();
        }
        self.shown_result = Some(shown.clone());
        self.results.update(cx, |table, cx| {
            table.delegate_mut().set_result(shown);
            table.refresh(cx);
            cx.notify();
        });
        // The filter text stays while results change, so it applies to this one too.
        self.schedule_filter(cx);
        self.refresh_chart(cx);
        self.refresh_local_profile(cx);
        cx.notify();
    }

    /// Narrows the grid to the rows that contain the filter text, off the UI thread.
    pub(super) fn schedule_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_stale = true;
        self.schedule_rows(cx);
    }

    /// Works out the rows the grid shows and their order off the UI thread,
    /// since sorting a million rows takes a while; the grid keeps its rows until then.
    fn schedule_rows(&mut self, cx: &mut Context<Self>) {
        let Some(result) = self.shown_result.clone() else {
            self.rows_task = None;
            return;
        };
        let table = self.results.read(cx).delegate();
        let sort = table.sort();
        let filter = if self.filter_stale {
            let needle = self.filter_input.read(cx).value().trim().to_lowercase();
            let filters = table.column_filters().clone();
            RowFilter::Matching(needle, filters)
        } else {
            RowFilter::Keep(table.filtered())
        };
        let filter = match filter {
            RowFilter::Matching(needle, filters) if needle.is_empty() && filters.is_empty() => {
                RowFilter::Keep(None)
            }
            filter @ (RowFilter::Matching(..) | RowFilter::Keep(_)) => filter,
        };
        if let RowFilter::Keep(filtered) = &filter
            && ShownRows::is_unsorted(sort)
        {
            self.rows_task = None;
            let rows = ShownRows::new(&result, filtered.clone(), sort);
            self.show_rows(&result, sort, rows, cx);
            return;
        }
        self.rows_task = Some(cx.spawn(async move |this, cx| {
            if matches!(filter, RowFilter::Matching(..)) {
                cx.background_executor().timer(FILTER_DELAY).await;
            }
            let rows = cx
                .background_executor()
                .spawn({
                    let result = result.clone();
                    async move {
                        let filtered = match filter {
                            RowFilter::Keep(filtered) => filtered,
                            RowFilter::Matching(needle, filters) => {
                                Some(Arc::new(matching_rows(&result, &needle, &filters)))
                            }
                        };
                        ShownRows::new(&result, filtered, sort)
                    }
                })
                .await;
            let applied = this.update(cx, |this, cx| this.show_rows(&result, sort, rows, cx));
            if let Err(error) = applied {
                tracing::debug!(%error, "tab closed before the rows were filtered");
            }
        }));
    }

    fn show_rows(
        &mut self,
        result: &Arc<ResultSet>,
        sort: Sort,
        rows: ShownRows,
        cx: &mut Context<Self>,
    ) {
        // Another result may be in the grid by now.
        let current = self
            .shown_result
            .as_ref()
            .is_some_and(|shown| Arc::ptr_eq(shown, result));
        if !current {
            return;
        }
        let shown = self.results.update(cx, |table, cx| {
            let shown = table.delegate_mut().show_rows(result, sort, rows);
            cx.notify();
            shown
        });
        if shown {
            self.filter_stale = false;
        }
        cx.notify();
    }

    /// Filters or sorts again when a header menu changed the column filters or the sort.
    pub(super) fn on_grid_changed(&mut self, cx: &mut Context<Self>) {
        let table = self.results.read(cx).delegate();
        let (filters, sort) = (table.column_filters_revision(), table.sort_revision());
        if filters != self.seen_column_filters {
            self.seen_column_filters = filters;
            self.seen_sort = sort;
            self.schedule_filter(cx);
        } else if sort != self.seen_sort {
            self.seen_sort = sort;
            self.schedule_rows(cx);
        }
        self.summarize_selection(cx);
        self.refresh_chart(cx);
    }

    /// Adds up the selected cells off the UI thread; does nothing while the selection is unchanged.
    fn summarize_selection(&mut self, cx: &mut Context<Self>) {
        let selected = self.results.read(cx).delegate().selected_cells();
        let range = selected.as_ref().map(|cells| cells.range);
        if range == self.summarized {
            return;
        }
        self.summarized = range;
        self.selection_stats = None;
        self.summary_task = selected.map(|cells| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SUMMARY_DELAY).await;
                let stats = cx
                    .background_executor()
                    .spawn(async move { summarize(&cells) })
                    .await;
                let shown = this.update(cx, |this, cx| {
                    this.selection_stats = Some(stats);
                    cx.notify();
                });
                if let Err(error) = shown {
                    tracing::debug!(%error, "tab closed before the selection was summed");
                }
            })
        });
        cx.notify();
    }

    /// Puts the selected grid cells on the clipboard as tab-separated text.
    pub(super) fn copy_rows(
        &mut self,
        headers: Headers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.results.read(cx).delegate().copy_selected(headers) {
            CopiedRows::Nothing => {}
            CopiedRows::TooMany(count) => window.push_notification(
                format!("{count} rows are too many to copy; use Export CSV."),
                cx,
            ),
            CopiedRows::Text(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
        }
    }

    /// Puts the cursor at the start of a 1-based line of the editor.
    pub fn go_to_line(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            let offset = editor.text().line_start_offset(line.saturating_sub(1));
            editor.set_selected_range(offset..offset, cx);
            editor.focus(window, cx);
        });
    }

    pub(super) fn select_result_set(&mut self, index: usize, cx: &mut Context<Self>) {
        self.view = ResultView::Grid;
        let QueryState::Done { output, .. } = &self.state else {
            return;
        };
        let Some(shown) = output.result_sets.get(index).cloned() else {
            return;
        };
        self.show_result(index, shown, cx);
    }

    /// Runs the last statement again without the row limit, after a truncated result.
    pub(super) fn rerun_without_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.last_run.clone() else {
            return;
        };
        let fields = self.connection_fields(cx);
        if fields.connection.as_ref() != Some(&run.connection) || fields.database != run.database {
            window.push_notification(
                "The tab's connection or database changed since that run; run it again yourself.",
                cx,
            );
            return;
        }
        self.without_row_limit = true;
        self.start_query(run.sql, run.lines_before, window, cx);
    }

    pub(super) fn export_csv(&mut self, _: &ExportCsv, _: &mut Window, cx: &mut Context<Self>) {
        self.export(ExportFormat::Csv, cx);
    }

    pub(super) fn export_json(&mut self, _: &ExportJson, _: &mut Window, cx: &mut Context<Self>) {
        self.export(ExportFormat::Json, cx);
    }

    /// Saves the rows the grid shows, in its order, to a file the user picks.
    fn export(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        let Some(result_set) = self
            .shown_result
            .clone()
            .filter(|result| !result.columns.is_empty())
        else {
            self.export_notice = Some("Nothing to export: run a query that returns rows.".into());
            cx.notify();
            return;
        };
        let directory = export_directory();
        let shown_rows = self.results.read(cx).delegate().shown_rows();
        let suggested_name = export_file_name(
            self.number,
            &self.connection_fields(cx).database,
            format.extension(),
        );
        let chosen_path = cx.prompt_for_new_path(&directory, Some(&suggested_name));

        self.export_task = Some(cx.spawn(async move |this, cx| {
            let path = match chosen_path.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    let notice = format!("Export failed: no save dialog ({error}).");
                    report_export(&this, notice, cx);
                    return;
                }
            };
            let written = cx
                .background_executor()
                .spawn({
                    let path = path.clone();
                    let result_set = result_set.clone();
                    let shown_rows = shown_rows.clone();
                    async move {
                        let rows = shown_rows.as_deref().map(Vec::as_slice);
                        write_export_file(&path, &result_set, rows, format)
                    }
                })
                .await;
            let notice = match written {
                Ok(()) => {
                    let mut notice = format!(
                        "Exported {} rows to {}",
                        shown_rows
                            .as_ref()
                            .map_or(result_set.rows.len(), |rows| rows.len()),
                        path.display()
                    );
                    if result_set.truncated {
                        notice.push_str(" (only the rows shown; the result was truncated)");
                    }
                    notice
                }
                Err(error) => format!("Export failed: {error:#}"),
            };
            report_export(&this, notice, cx);
        }));
    }

    /// A spinner, the elapsed time and Cancel above the grid while a query runs.
    pub(super) fn render_running_banner(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let QueryState::Running {
            started,
            cancelling,
            ..
        } = &self.state
        else {
            return None;
        };
        let cancelling = *cancelling;
        Some(
            h_flex()
                .gap_2()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().accent)
                .text_sm()
                .child(Spinner::new().small())
                .child(format!(
                    "{} {:.1}s",
                    if cancelling {
                        "Cancelling…"
                    } else {
                        "Running…"
                    },
                    started.elapsed().as_secs_f64()
                ))
                .child(div().flex_1())
                .child(
                    Button::new("cancel-running")
                        .xsmall()
                        .icon(LucideIcon::CircleStop)
                        .label("Cancel")
                        .disabled(cancelling)
                        .tooltip_with_action(
                            "Stop the query on the server",
                            &CancelQuery,
                            Some(KEY_CONTEXT),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_query(&CancelQuery, window, cx);
                        })),
                ),
        )
    }

    /// The filter, what the selected cells add up to and the no-limit rerun, under the grid.
    pub(super) fn render_results_footer(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let result = self
            .shown_result
            .as_ref()
            .filter(|result| !result.columns.is_empty())?;
        // Results shown without a query, such as an Iceberg preview, have nothing to run again.
        let column_filters = self.results.read(cx).delegate().column_filters().len();
        let can_rerun = result.truncated && self.last_run.is_some();
        Some(
            h_flex()
                .justify_between()
                .gap_3()
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    h_flex()
                        .flex_none()
                        .gap_2()
                        .child(
                            div()
                                .w(px(220.))
                                .child(Input::new(&self.filter_input).xsmall()),
                        )
                        .children((column_filters > 0).then(|| {
                            Button::new("clear-column-filters")
                                .ghost()
                                .xsmall()
                                .label(if column_filters == 1 {
                                    "Clear column filter".to_owned()
                                } else {
                                    format!("Clear {column_filters} column filters")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.results.update(cx, |table, cx| {
                                        table.delegate_mut().clear_column_filters();
                                        cx.notify();
                                    });
                                }))
                        })),
                )
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_3()
                        .children(match self.selection_stats.as_ref().filter(|_| self.view == ResultView::Grid) {
                            Some(SelectionStats::Cells(summary)) => Some(
                                div()
                                    .flex_none()
                                    .text_color(cx.theme().foreground)
                                    .child(summary.clone()),
                            ),
                            Some(SelectionStats::Column(_)) | None => None,
                        })
                        .children(result.truncated.then(|| {
                            div().truncate().child(
                                "First rows only: the row limit or the 1 GB result budget was reached",
                            )
                        }))
                        .children(can_rerun.then(|| {
                            Button::new("rerun-without-limit")
                                .ghost()
                                .xsmall()
                                .label("Run again without limit")
                                .tooltip("Runs the same SQL again without the row limit")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.rerun_without_limit(window, cx);
                                }))
                        })),
                ),
        )
    }

    /// The selected column's statistics, between the grid and its footer.
    fn render_column_stats(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let stats = match &self.selection_stats {
            Some(SelectionStats::Column(stats)) => stats,
            Some(SelectionStats::Cells(_)) | None => return None,
        };
        let muted = cx.theme().muted_foreground;
        Some(
            h_flex()
                .flex_wrap()
                .gap_x_4()
                .gap_y_1()
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .text_xs()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(stats.title.clone()),
                )
                .children(stats.entries.iter().map(|(label, value)| {
                    h_flex()
                        .gap_1()
                        .child(div().text_color(muted).child(*label))
                        .child(value.clone())
                }))
                .children(
                    stats
                        .truncated
                        .then(|| div().text_color(muted).child("loaded rows only")),
                )
                .child(
                    Button::new("column-profile-on-server")
                        .ghost()
                        .xsmall()
                        .icon(LucideIcon::DatabaseZap)
                        .label("Profile on server")
                        .tooltip("Every column of every row, computed by the server")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.profile_on_server(window, cx);
                        })),
                ),
        )
    }

    /// After a run: its result in place of the last one's messages. A chart stays up.
    pub(super) fn leave_messages(&mut self) {
        if self.view == ResultView::Messages {
            self.view = ResultView::Grid;
        }
    }

    /// A plan needs no run, so it shows over whatever the last run left.
    fn render_plan_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let output = match &self.state {
            QueryState::Done { output, .. } => Some(output),
            QueryState::Idle
            | QueryState::Running { .. }
            | QueryState::Failed { .. }
            | QueryState::Cancelled { .. } => None,
        };
        let empty = QueryOutput::default();
        v_flex()
            .size_full()
            .child(self.render_result_switcher(output.unwrap_or(&empty), cx))
            .child(div().flex_1().min_h_0().child(self.render_plan(cx)))
            .into_any_element()
    }

    pub(super) fn render_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.view == ResultView::Plan {
            return self.render_plan_view(cx);
        }
        match &self.state {
            QueryState::Cancelled { elapsed } => div()
                .size_full()
                .p_3()
                .text_color(cx.theme().muted_foreground)
                .child(format!(
                    "Query cancelled after {:.1}s.",
                    elapsed.as_secs_f64()
                ))
                .into_any_element(),
            QueryState::Failed { message, line } => v_flex()
                .size_full()
                .p_3()
                .gap_2()
                .child(div().text_color(cx.theme().danger).child(message.clone()))
                .child(
                    h_flex()
                        .gap_1()
                        .children(line.map(|line| go_to_line_button(line, cx)))
                        .child(copy_button("copy-error", "Copy error", message.to_string())),
                )
                .into_any_element(),
            QueryState::Done { output, failed, .. } if output.result_sets.is_empty() && !failed => {
                div()
                    .size_full()
                    .p_3()
                    .text_color(cx.theme().muted_foreground)
                    .child(match output.rows_affected {
                        Some(count) => format!("{count} rows affected."),
                        None => "Statement completed.".to_owned(),
                    })
                    .into_any_element()
            }
            QueryState::Done {
                output,
                failed,
                error_line,
                ..
            } if self.view == ResultView::Messages => v_flex()
                .size_full()
                .child(self.render_result_switcher(output, cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .p_3()
                        .gap_1()
                        .text_sm()
                        .children(hidden_messages(output.messages.len()).map(|hidden| {
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{hidden} earlier messages are not shown."))
                        }))
                        .children(
                            output
                                .messages
                                .iter()
                                .enumerate()
                                .skip(hidden_messages(output.messages.len()).unwrap_or(0))
                                .map(|(index, message)| {
                                    let is_error = *failed && index + 1 == output.messages.len();
                                    div()
                                        .when(is_error, |line| line.text_color(cx.theme().danger))
                                        .child(message.clone())
                                }),
                        )
                        .child(message_actions(output, *failed, *error_line, cx)),
                )
                .into_any_element(),
            QueryState::Idle | QueryState::Running { .. } | QueryState::Done { .. } => v_flex()
                .size_full()
                .children(self.render_running_banner(cx))
                .children(match &self.state {
                    QueryState::Done { output, .. } => {
                        Some(self.render_result_switcher(output, cx))
                    }
                    QueryState::Idle
                    | QueryState::Running { .. }
                    | QueryState::Failed { .. }
                    | QueryState::Cancelled { .. } => None,
                })
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        // What is on screen is the previous run's until this one ends.
                        .when(self.is_running(), |body| body.opacity(0.35))
                        .child(self.render_result_body(cx)),
                )
                .children(self.render_results_footer(cx))
                .into_any_element(),
        }
        .into_any_element()
    }

    fn render_result_body(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.view {
            ResultView::Chart => self.render_chart(cx),
            ResultView::Profile => self.render_profile(cx),
            ResultView::Grid | ResultView::Messages | ResultView::Plan => self.render_grid(cx),
        }
    }

    fn render_grid(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .on_action(cx.listener(|this, _: &CopySelection, window, cx| {
                this.copy_rows(Headers::Omit, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &CopySelectionWithHeaders, window, cx| {
                    this.copy_rows(Headers::Include, window, cx);
                }),
            )
            .child(
                div().flex_1().min_h_0().child(
                    DataTable::new(&self.results)
                        .stripe(true)
                        .bordered(false)
                        .with_size(Size::Size(row_height(cx))),
                ),
            )
            .children(self.render_column_stats(cx))
            .into_any_element()
    }

    /// Above the grid: a tab per result set and one for messages, the row count and Export.
    pub(super) fn render_result_switcher(
        &self,
        output: &QueryOutput,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let result_count = output.result_sets.len();
        let charted = self
            .shown_result
            .as_ref()
            .is_some_and(|result| !result.columns.is_empty());
        let mut views: Vec<(SharedString, SwitcherView)> = (0..result_count)
            .map(|index| {
                let label = if result_count == 1 {
                    "Result".into()
                } else {
                    format!("Result {}", index + 1).into()
                };
                (label, SwitcherView::Result(index))
            })
            .collect();
        if charted {
            views.push(("Chart".into(), SwitcherView::Chart));
            views.push(("Profile".into(), SwitcherView::Profile));
        }
        if self.has_plan() {
            views.push(("Plan".into(), SwitcherView::Plan));
        }
        if !output.messages.is_empty() {
            let label = format!("Messages · {}", output.messages.len());
            views.push((label.into(), SwitcherView::Messages));
        }
        let shown = match self.view {
            ResultView::Grid => SwitcherView::Result(self.shown_index),
            ResultView::Chart => SwitcherView::Chart,
            ResultView::Profile => SwitcherView::Profile,
            ResultView::Plan => SwitcherView::Plan,
            ResultView::Messages => SwitcherView::Messages,
        };
        let selected = views.iter().position(|(_, view)| *view == shown);
        let tabs: Vec<Tab> = views
            .iter()
            .map(|(label, _)| Tab::new().label(label.clone()))
            .collect();
        if tabs.is_empty() {
            return div().into_any_element();
        }
        let result = self.shown_result.as_ref().filter(|result| {
            matches!(self.view, ResultView::Grid | ResultView::Chart) && !result.columns.is_empty()
        });
        let row_count = result.map(|result| {
            let shown = self.results.read(cx).delegate().shown_count();
            row_count_text(shown, result.rows.len())
        });
        let export = result.is_some().then(|| export_menu(cx));
        TabBar::new("result-views")
            .underline()
            .small()
            .w_full()
            .px_2()
            .selected_index(selected.unwrap_or_default())
            .on_click(cx.listener(move |this, index: &usize, _, cx| {
                match views.get(*index).map(|(_, view)| *view) {
                    Some(SwitcherView::Result(index)) => this.select_result_set(index, cx),
                    Some(SwitcherView::Chart) => this.show_chart(cx),
                    Some(SwitcherView::Profile) => this.show_profile(cx),
                    Some(SwitcherView::Plan) => {
                        this.view = ResultView::Plan;
                        cx.notify();
                    }
                    Some(SwitcherView::Messages) => {
                        this.view = ResultView::Messages;
                        cx.notify();
                    }
                    None => {}
                }
            }))
            .children(tabs)
            .suffix(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .children(row_count)
                    .children(export),
            )
            .into_any_element()
    }
}

/// A tab above the results.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SwitcherView {
    Result(usize),
    Chart,
    Profile,
    Plan,
    Messages,
}

fn export_menu(cx: &mut Context<QueryTab>) -> impl IntoElement + use<> {
    let tab = cx.weak_entity();
    Button::new("export")
        .ghost()
        .compact()
        .xsmall()
        .icon(LucideIcon::Download)
        .label("Export")
        .dropdown_caret(true)
        .tooltip("Save the rows shown to a file")
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let item = |label: &'static str, action: Box<dyn Action>, format: ExportFormat| {
                let tab = tab.clone();
                PopupMenuItem::new(label)
                    .action(action)
                    .on_click(move |_, _, cx| {
                        let exported = tab.update(cx, |tab, cx| tab.export(format, cx));
                        if let Err(error) = exported {
                            tracing::debug!(%error, "tab closed before the export");
                        }
                    })
            };
            menu.item(item("CSV", Box::new(ExportCsv), ExportFormat::Csv))
                .item(item("JSON", Box::new(ExportJson), ExportFormat::Json))
        })
}

fn row_count_text(shown: usize, total: usize) -> String {
    let total_text = group_digits(&total.to_string());
    let noun = if total == 1 { "row" } else { "rows" };
    if shown == total {
        format!("{total_text} {noun}")
    } else {
        format!(
            "{} of {total_text} {noun}",
            group_digits(&shown.to_string())
        )
    }
}

/// Under Messages: go to the error's line, and copy the error or every message.
fn message_actions(
    output: &QueryOutput,
    failed: bool,
    error_line: Option<usize>,
    cx: &mut Context<QueryTab>,
) -> impl IntoElement {
    let error = output.messages.last().filter(|_| failed).cloned();
    h_flex()
        .gap_1()
        .children(error_line.map(|line| go_to_line_button(line, cx)))
        .children(error.map(|error| copy_button("copy-error", "Copy error", error)))
        .child(copy_button(
            "copy-messages",
            "Copy messages",
            output.messages.join("\n"),
        ))
}

/// Error text cannot be selected, so a button copies it.
fn copy_button(id: &'static str, label: &'static str, text: String) -> impl IntoElement {
    Button::new(id)
        .ghost()
        .xsmall()
        .label(label)
        .on_click(move |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            window.push_notification("Copied.", cx);
        })
}

fn go_to_line_button(line: usize, cx: &mut Context<QueryTab>) -> impl IntoElement {
    h_flex().child(
        Button::new("go-to-error-line")
            .ghost()
            .xsmall()
            .label(format!("Go to line {line}"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.go_to_line(line, window, cx);
            })),
    )
}

/// How many of `count` messages are left out, the oldest first.
fn hidden_messages(count: usize) -> Option<usize> {
    count
        .checked_sub(MAX_SHOWN_MESSAGES)
        .filter(|hidden| *hidden > 0)
}

fn report_export(this: &WeakEntity<QueryTab>, notice: String, cx: &mut AsyncApp) {
    let updated = this.update(cx, |tab, cx| {
        tab.export_notice = Some(notice.into());
        cx.notify();
    });
    if let Err(error) = updated {
        tracing::debug!(%error, "tab closed before the export finished");
    }
}

fn write_export_file(
    path: &Path,
    result_set: &ResultSet,
    rows: Option<&[usize]>,
    format: ExportFormat,
) -> anyhow::Result<()> {
    let file =
        std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let writer = std::io::BufWriter::new(file);
    match format {
        ExportFormat::Csv => sql_db::write_csv(result_set, rows, writer)
            .with_context(|| format!("writing {}", path.display())),
        ExportFormat::Json => sql_db::write_json(result_set, rows, writer)
            .with_context(|| format!("writing {}", path.display())),
    }
}

/// Downloads, else home, else the working directory.
fn export_directory() -> PathBuf {
    directories::UserDirs::new()
        .and_then(|directories| {
            directories
                .download_dir()
                .map(Path::to_path_buf)
                .or_else(|| Some(directories.home_dir().to_path_buf()))
        })
        .unwrap_or_else(|| PathBuf::from("."))
}

fn export_file_name(tab_number: usize, database: &str, extension: &str) -> String {
    let stem: String = database
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect();
    if stem.is_empty() {
        format!("query-{tab_number}.{extension}")
    } else {
        format!("{stem}-query-{tab_number}.{extension}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_counts_name_the_filtered_rows() {
        assert_eq!(row_count_text(1, 1), "1 row");
        assert_eq!(row_count_text(50_000, 50_000), "50,000 rows");
        assert_eq!(row_count_text(12, 1_500), "12 of 1,500 rows");
    }

    #[test]
    fn export_file_name_is_safe() {
        assert_eq!(export_file_name(2, "", "csv"), "query-2.csv");
        assert_eq!(
            export_file_name(3, "dbo/sales data", "json"),
            "dbo_sales_data-query-3.json"
        );
    }
}
