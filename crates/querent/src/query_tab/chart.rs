//! The results window's Chart tab: what it draws and the menus that pick it.

use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::chart::PieChart;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, ElementId, FontWeight, Hsla, IntoElement,
    ParentElement as _, SharedString, Styled as _, Task, WeakEntity, Window, div, px,
};
use sql_db::ResultSet;

use super::{CopyAsDashboardPlot, QueryTab, ResultView};
use crate::chart_data::{
    self, Aggregate, ChartData, ChartKind, ChartSpec, ColumnRole, Encoding, Measure, Slice,
};
use crate::chart_plot::{PickHandler, SeriesPlot, full_value, series_color};

/// Columns a menu lists; more would not fit a screen.
const MAX_LISTED_COLUMNS: usize = 200;

/// The rows and the picks a chart was built from.
#[derive(Clone)]
struct ChartSource {
    result: Arc<ResultSet>,
    order: Option<Arc<Vec<usize>>>,
    spec: ChartSpec,
}

impl ChartSource {
    fn is_same(&self, other: &Self) -> bool {
        let same_order = match (&self.order, &other.order) {
            (None, None) => true,
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            (None, Some(_)) | (Some(_), None) => false,
        };
        same_order && self.spec == other.spec && Arc::ptr_eq(&self.result, &other.result)
    }
}

#[derive(Default)]
pub(super) struct ChartState {
    spec: ChartSpec,
    built_from: Option<ChartSource>,
    /// The chart, or why there is none; `None` until the first is built.
    chart: Option<Result<Arc<ChartData>, &'static str>>,
    task: Option<Task<()>>,
}

impl ChartState {
    /// Keeps the picks only while the columns they name are the same.
    pub(super) fn columns_changed(&mut self) {
        self.spec.encoding = None;
    }
}

impl QueryTab {
    pub(super) fn show_chart(&mut self, cx: &mut Context<Self>) {
        self.view = ResultView::Chart;
        self.refresh_chart(cx);
        cx.notify();
    }

    /// Builds the chart again, off the UI thread, when its rows or picks changed.
    pub(super) fn refresh_chart(&mut self, cx: &mut Context<Self>) {
        let Some(result) = self
            .shown_result
            .clone()
            .filter(|_| self.view == ResultView::Chart)
        else {
            return;
        };
        let source = ChartSource {
            result,
            order: self.results.read(cx).delegate().shown_rows(),
            spec: self.chart.spec,
        };
        if self
            .chart
            .built_from
            .as_ref()
            .is_some_and(|built_from| built_from.is_same(&source))
        {
            return;
        }
        self.chart.built_from = Some(source.clone());
        self.chart.task = Some(cx.spawn(async move |this, cx| {
            let chart = cx
                .background_executor()
                .spawn(async move {
                    let order = source.order.as_deref().map(Vec::as_slice);
                    chart_data::build(&source.result, order, source.spec).map(Arc::new)
                })
                .await;
            let shown = this.update(cx, |this, cx| {
                this.chart.chart = Some(chart);
                cx.notify();
            });
            if let Err(error) = shown {
                tracing::debug!(%error, "tab closed before its chart was built");
            }
        }));
    }

    fn set_chart_spec(&mut self, spec: ChartSpec, cx: &mut Context<Self>) {
        self.chart.spec = spec;
        self.refresh_chart(cx);
        cx.notify();
    }

    pub(super) fn render_chart(&self, cx: &mut Context<Self>) -> AnyElement {
        let message = |text: &'static str, cx: &App| {
            div()
                .p_3()
                .text_color(cx.theme().muted_foreground)
                .child(text)
                .into_any_element()
        };
        let body = match &self.chart.chart {
            None => message("Drawing…", cx),
            Some(Err(reason)) => message(reason, cx),
            Some(Ok(data)) => render_data("result-chart".into(), data, None, cx),
        };
        v_flex()
            .size_full()
            .child(self.render_chart_menus(cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_chart_menus(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let spec = self.chart.spec;
        let tab = cx.weak_entity();
        let kind = spec_menu(
            "chart-kind",
            format!("Chart: {}", spec.kind.label()),
            &tab,
            ChartKind::ALL
                .into_iter()
                .map(|kind| SpecChoice {
                    label: kind.label().into(),
                    checked: kind == spec.kind,
                    spec: ChartSpec { kind, ..spec },
                })
                .collect(),
        );
        let row = h_flex()
            .flex_wrap()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(kind);
        let Some(result) = &self.shown_result else {
            return row;
        };
        let Some(base) = spec
            .encoding
            .or_else(|| chart_data::starting_encoding(result))
        else {
            return row;
        };
        let picks = Picks {
            names: result
                .columns
                .iter()
                .take(MAX_LISTED_COLUMNS)
                .map(|column| column.name.clone().into())
                .collect(),
            roles: chart_data::column_roles(result),
            spec,
            base,
        };
        row.child(spec_menu(
            "chart-x",
            picks.x_label(),
            &tab,
            picks.x_choices(),
        ))
        .child(spec_menu(
            "chart-y",
            picks.y_label(),
            &tab,
            picks.y_choices(),
        ))
        .child(spec_menu(
            "chart-aggregate",
            picks.aggregate_label(),
            &tab,
            picks.aggregate_choices(),
        ))
        .child(spec_menu(
            "chart-split",
            picks.split_label(),
            &tab,
            picks.split_choices(),
        ))
        .child(div().flex_1())
        .child(
            Button::new("copy-dashboard-plot")
                .ghost()
                .compact()
                .xsmall()
                .label("Copy as dashboard plot")
                .tooltip("A query and a plot block for a .dash file, drawing this chart")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.copy_as_dashboard_plot(&CopyAsDashboardPlot, window, cx);
                })),
        )
    }

    /// The last run's SQL and this chart as `.dash` blocks, on the clipboard.
    pub(super) fn copy_as_dashboard_plot(
        &mut self,
        _: &CopyAsDashboardPlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snippet = self.dashboard_snippet();
        let message = match snippet {
            Ok(snippet) => {
                cx.write_to_clipboard(ClipboardItem::new_string(snippet));
                "Copied a query and a plot block to paste into a .dash file."
            }
            Err(reason) => reason,
        };
        window.push_notification(message, cx);
    }

    fn dashboard_snippet(&self) -> Result<String, &'static str> {
        let run = self.last_run.as_ref().ok_or("Run a query first.")?;
        let result = self.shown_result.as_ref().ok_or("Run a query first.")?;
        let Some(Ok(data)) = &self.chart.chart else {
            return Err("Draw a chart first.");
        };
        let encoding = self
            .chart
            .spec
            .encoding
            .or_else(|| chart_data::starting_encoding(result))
            .ok_or("The chart has no columns.")?;
        let name = |column: usize| result.columns.get(column).map(|column| column.name.clone());
        let (y, aggregate) = match encoding.measure {
            Measure::Rows => (None, sql_dash::Aggregate::Sum),
            Measure::Column { column, aggregate } => (
                name(column),
                match aggregate {
                    Aggregate::Sum => sql_dash::Aggregate::Sum,
                    Aggregate::Average => sql_dash::Aggregate::Average,
                    Aggregate::Count => sql_dash::Aggregate::Count,
                    Aggregate::Min => sql_dash::Aggregate::Min,
                    Aggregate::Max => sql_dash::Aggregate::Max,
                },
            ),
        };
        let kind = match data.kind {
            ChartKind::Auto | ChartKind::Bar => sql_dash::PanelKind::Bar,
            ChartKind::StackedBar => sql_dash::PanelKind::StackedBar,
            ChartKind::Line => sql_dash::PanelKind::Line,
            ChartKind::Area => sql_dash::PanelKind::Area,
            ChartKind::Scatter => sql_dash::PanelKind::Scatter,
            ChartKind::Pie => sql_dash::PanelKind::Pie,
            ChartKind::Histogram => sql_dash::PanelKind::Histogram,
            ChartKind::Heatmap => sql_dash::PanelKind::Heatmap,
        };
        let panel = sql_dash::Panel {
            name: "result".to_owned(),
            kind,
            title: Some(data.title.clone()),
            query: None,
            x: name(encoding.x),
            y,
            series: encoding.split.and_then(name),
            aggregate,
            value: None,
            note: None,
            text: None,
            format: sql_dash::Format::Plain,
            tone: sql_dash::Tone::Neutral,
            width: 6,
            line: 0,
        };
        Ok(sql_dash::plot_snippet("result", &run.sql, &panel))
    }
}

struct SpecChoice {
    label: SharedString,
    checked: bool,
    spec: ChartSpec,
}

/// The X, Y, aggregate and Split menus: automatic until one is picked from.
struct Picks {
    names: Vec<SharedString>,
    roles: Vec<ColumnRole>,
    spec: ChartSpec,
    /// The picks a choice changes one part of.
    base: Encoding,
}

impl Picks {
    fn name(&self, column: usize) -> SharedString {
        self.names.get(column).cloned().unwrap_or_default()
    }

    fn with(&self, encoding: Option<Encoding>) -> ChartSpec {
        ChartSpec {
            encoding,
            ..self.spec
        }
    }

    fn automatic(&self) -> SpecChoice {
        SpecChoice {
            label: "Auto".into(),
            checked: self.spec.encoding.is_none(),
            spec: self.with(None),
        }
    }

    fn column_choices<'a>(
        &'a self,
        picked: Option<usize>,
        encode: impl Fn(usize) -> Encoding + 'a,
    ) -> impl Iterator<Item = SpecChoice> + 'a {
        (0..self.names.len()).map(move |column| SpecChoice {
            label: self.name(column),
            checked: picked == Some(column),
            spec: self.with(Some(encode(column))),
        })
    }

    fn x_label(&self) -> String {
        match self.spec.encoding {
            Some(encoding) => format!("X: {}", self.name(encoding.x)),
            None => "X: Auto".to_owned(),
        }
    }

    fn x_choices(&self) -> Vec<SpecChoice> {
        let picked = self.spec.encoding.map(|encoding| encoding.x);
        let columns = self.column_choices(picked, |x| Encoding {
            x,
            split: self.base.split.filter(|split| *split != x),
            ..self.base
        });
        std::iter::once(self.automatic()).chain(columns).collect()
    }

    fn y_label(&self) -> String {
        match self.spec.encoding.map(|encoding| encoding.measure) {
            Some(Measure::Rows) => "Y: Rows".to_owned(),
            Some(Measure::Column { column, .. }) => format!("Y: {}", self.name(column)),
            None => "Y: Auto".to_owned(),
        }
    }

    fn y_choices(&self) -> Vec<SpecChoice> {
        let measure = self.spec.encoding.map(|encoding| encoding.measure);
        let picked = match measure {
            Some(Measure::Column { column, .. }) => Some(column),
            Some(Measure::Rows) | None => None,
        };
        let rows = SpecChoice {
            label: "Rows".into(),
            checked: measure == Some(Measure::Rows),
            spec: self.with(Some(Encoding {
                measure: Measure::Rows,
                ..self.base
            })),
        };
        let numbers = self
            .column_choices(picked, |column| Encoding {
                measure: Measure::Column {
                    column,
                    aggregate: self.aggregate().unwrap_or(Aggregate::Sum),
                },
                ..self.base
            })
            .zip(&self.roles)
            .filter(|(_, role)| **role == ColumnRole::Number)
            .map(|(choice, _)| choice);
        [self.automatic(), rows]
            .into_iter()
            .chain(numbers)
            .collect()
    }

    fn aggregate(&self) -> Option<Aggregate> {
        match self.base.measure {
            Measure::Column { aggregate, .. } => Some(aggregate),
            Measure::Rows => None,
        }
    }

    fn aggregate_label(&self) -> String {
        match (self.spec.encoding, self.aggregate()) {
            (Some(_), Some(aggregate)) => aggregate.label().to_owned(),
            (Some(_), None) => "Count".to_owned(),
            (None, _) => "Sum".to_owned(),
        }
    }

    /// Nothing to choose while y counts rows.
    fn aggregate_choices(&self) -> Vec<SpecChoice> {
        let Measure::Column { column, .. } = self.base.measure else {
            return Vec::new();
        };
        Aggregate::ALL
            .into_iter()
            .map(|aggregate| SpecChoice {
                label: aggregate.label().into(),
                checked: self.spec.encoding.is_some() && self.aggregate() == Some(aggregate),
                spec: self.with(Some(Encoding {
                    measure: Measure::Column { column, aggregate },
                    ..self.base
                })),
            })
            .collect()
    }

    fn split_label(&self) -> String {
        match self.spec.encoding.and_then(|encoding| encoding.split) {
            Some(split) => format!("Split: {}", self.name(split)),
            None => "Split: None".to_owned(),
        }
    }

    fn split_choices(&self) -> Vec<SpecChoice> {
        let picked = self.spec.encoding.and_then(|encoding| encoding.split);
        let none = SpecChoice {
            label: "None".into(),
            checked: picked.is_none(),
            spec: match self.spec.encoding {
                Some(encoding) => self.with(Some(Encoding {
                    split: None,
                    ..encoding
                })),
                None => self.spec,
            },
        };
        let columns = self
            .column_choices(picked, |split| Encoding {
                split: Some(split),
                ..self.base
            })
            .enumerate()
            .filter(|(column, _)| *column != self.base.x)
            .map(|(_, choice)| choice);
        std::iter::once(none).chain(columns).collect()
    }
}

fn spec_menu(
    id: &'static str,
    label: String,
    tab: &WeakEntity<QueryTab>,
    choices: Vec<SpecChoice>,
) -> impl IntoElement + use<> {
    let tab = tab.clone();
    Button::new(id)
        .ghost()
        .compact()
        .xsmall()
        .label(label)
        .dropdown_caret(true)
        .dropdown_menu(move |menu, _, _| {
            choices
                .iter()
                .fold(menu.scrollable(true).max_h(px(360.)), |menu, choice| {
                    let tab = tab.clone();
                    let spec = choice.spec;
                    menu.item(
                        PopupMenuItem::new(choice.label.clone())
                            .checked(choice.checked)
                            .on_click(move |_, _, cx| {
                                let picked = tab.update(cx, |tab, cx| tab.set_chart_spec(spec, cx));
                                if let Err(error) = picked {
                                    tracing::debug!(%error, "tab closed before a chart pick");
                                }
                            }),
                    )
                })
        })
}

/// The chart with its title, notes and key; `on_pick` hears clicks on its points.
/// `id` keeps each plot's hover apart when a window shows several.
pub(crate) fn render_data(
    id: ElementId,
    data: &Arc<ChartData>,
    on_pick: Option<PickHandler>,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let (plot, legend) = if data.kind == ChartKind::Pie {
        (render_pie(data, cx), pie_legend(&data.slices, cx))
    } else {
        // One series is named by the title, and a heatmap names its rows on the axis.
        let legend = if data.series.len() > 1 && data.kind != ChartKind::Heatmap {
            data.series
                .iter()
                .enumerate()
                .map(|(series, name)| (series_color(series, cx), name.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let plot = SeriesPlot::new(id, data.clone())
            .on_pick(on_pick)
            .into_any_element();
        (plot, legend)
    };
    v_flex()
        .size_full()
        .p_3()
        .gap_2()
        .child(
            h_flex()
                .flex_wrap()
                .gap_x_3()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(data.title.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(data.notices.join(" · ")),
                ),
        )
        .children((!legend.is_empty()).then(|| {
            h_flex()
                .flex_wrap()
                .gap_x_3()
                .gap_y_1()
                .text_xs()
                .text_color(muted)
                .children(legend.into_iter().map(|(color, name)| {
                    h_flex()
                        .gap_1()
                        .child(div().size_2().rounded_full().bg(color))
                        .child(div().max_w(px(200.)).truncate().child(name))
                }))
        }))
        .child(div().flex_1().min_h_0().child(plot))
        .into_any_element()
}

fn slice_color(slice: &Slice, cx: &App) -> Hsla {
    match slice.slot {
        Some(slot) => series_color(slot, cx),
        None => cx.theme().muted_foreground.opacity(0.6),
    }
}

fn share(value: f64, total: f64) -> String {
    let share = value / total * 100.;
    if share < 0.05 {
        "<0.1%".to_owned()
    } else {
        format!("{share:.1}%")
    }
}

fn pie_total(slices: &[Slice]) -> f64 {
    slices.iter().map(|slice| slice.value).sum()
}

fn pie_legend(slices: &[Slice], cx: &App) -> Vec<(Hsla, SharedString)> {
    let total = pie_total(slices);
    slices
        .iter()
        .map(|slice| {
            let label = format!("{} ({})", slice.label, share(slice.value, total));
            (slice_color(slice, cx), label.into())
        })
        .collect()
}

fn render_pie(data: &ChartData, cx: &App) -> AnyElement {
    let slices: Vec<(Slice, Hsla)> = data
        .slices
        .iter()
        .map(|slice| (slice.clone(), slice_color(slice, cx)))
        .collect();
    let total = pie_total(&data.slices);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "only the angle is drawn from it"
    )]
    let angle = |(slice, _): &(Slice, Hsla)| slice.value as f32;
    PieChart::new(slices)
        .id("result-pie")
        .value(angle)
        .color(|(_, color): &(Slice, Hsla)| *color)
        .pad_angle(0.01)
        .tooltip_name(|(slice, _): &(Slice, Hsla)| slice.label.clone())
        .tooltip_value(move |(slice, _): &(Slice, Hsla), _, _| {
            format!(
                "{} ({})",
                full_value(slice.value),
                share(slice.value, total)
            )
            .into()
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picks(encoding: Option<Encoding>) -> Picks {
        let base = Encoding {
            x: 0,
            measure: Measure::Column {
                column: 2,
                aggregate: Aggregate::Sum,
            },
            split: None,
        };
        Picks {
            names: ["day", "channel", "amount"]
                .map(SharedString::from)
                .to_vec(),
            roles: vec![ColumnRole::Time, ColumnRole::Category, ColumnRole::Number],
            spec: ChartSpec {
                kind: ChartKind::Bar,
                encoding,
            },
            base: encoding.unwrap_or(base),
        }
    }

    fn labels(choices: &[SpecChoice]) -> Vec<String> {
        choices
            .iter()
            .map(|choice| choice.label.to_string())
            .collect()
    }

    #[test]
    fn menus_offer_what_fits_each_place() {
        let picks = picks(None);
        assert_eq!(
            labels(&picks.x_choices()),
            ["Auto", "day", "channel", "amount"]
        );
        assert_eq!(labels(&picks.y_choices()), ["Auto", "Rows", "amount"]);
        assert_eq!(
            labels(&picks.split_choices()),
            ["None", "channel", "amount"]
        );
        assert_eq!(picks.x_label(), "X: Auto");
        // Picking one part starts from the automatic picks, and keeps the kind.
        let spec = picks.split_choices()[1].spec;
        assert_eq!(spec.kind, ChartKind::Bar);
        let encoding = spec.encoding.unwrap();
        assert_eq!((encoding.x, encoding.split), (0, Some(1)));
    }

    #[test]
    fn x_never_splits_by_itself() {
        let picks = picks(Some(Encoding {
            x: 0,
            measure: Measure::Rows,
            split: Some(1),
        }));
        let channel = picks.x_choices()[2].spec.encoding.unwrap();
        assert_eq!((channel.x, channel.split), (1, None));
        assert_eq!(picks.aggregate_label(), "Count");
        assert!(picks.aggregate_choices().is_empty());
    }

    #[test]
    fn a_thin_slice_is_not_nothing() {
        assert_eq!(share(1., 4.), "25.0%");
        assert_eq!(share(1., 100_000.), "<0.1%");
    }
}
