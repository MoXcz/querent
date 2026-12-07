//! A dashboard as it stands, as one HTML file with its charts as inline SVG.

#![expect(
    clippy::cast_precision_loss,
    reason = "chart positions are small numbers"
)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use sql_dash::{Dashboard, PanelKind, Pick, Tone};
use sql_db::ResultSet;

use crate::chart_data::{ChartData, ChartKind, XAxis, value_range};
use crate::chart_plot::DARK;

const WIDTH: f64 = 600.;
const HEIGHT: f64 = 260.;
const LEFT: f64 = 56.;
const TOP: f64 = 12.;
const BOTTOM: f64 = 28.;
const TABLE_ROWS: usize = 100;

pub fn page(
    dashboard: &Dashboard,
    results: &HashMap<String, Arc<ResultSet>>,
    charts: &HashMap<String, Arc<ChartData>>,
    picks: &[(String, Pick)],
) -> String {
    let mut html = String::new();
    writeln!(
        html,
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n<header><h1>{}</h1>",
        escape(&dashboard.title),
        escape(&dashboard.title)
    )
    .ok();
    for (name, pick) in picks {
        let column = dashboard
            .filter(name)
            .map_or(name.as_str(), |filter| filter.column.as_str());
        writeln!(
            html,
            "<span class=\"pick\">{} = {}</span>",
            escape(column),
            escape(pick.label())
        )
        .ok();
    }
    writeln!(html, "</header>\n<main>").ok();
    for panel in &dashboard.panels {
        let result = panel.query.as_ref().and_then(|query| results.get(query));
        let tone = match panel.tone {
            Tone::Neutral => "",
            Tone::Accent => " accent",
            Tone::Success => " success",
            Tone::Warning => " warning",
            Tone::Danger => " danger",
        };
        writeln!(
            html,
            "<section class=\"panel {}{tone}\" style=\"grid-column: span {}\">",
            panel.kind.word(),
            panel.width
        )
        .ok();
        let title = match (panel.kind.is_chart(), charts.get(&panel.name)) {
            (true, Some(chart)) => Some(chart.title.clone()),
            (true, None) | (false, _) => panel.title.clone(),
        };
        if let Some(title) = title {
            writeln!(html, "<h2>{}</h2>", escape(&title)).ok();
        }
        match (panel.kind, result) {
            (PanelKind::Text, _) => {
                writeln!(
                    html,
                    "<p>{}</p>",
                    escape(panel.text.as_deref().unwrap_or_default())
                )
                .ok();
            }
            (_, None) => {
                writeln!(html, "<p class=\"missing\">No result</p>").ok();
            }
            (PanelKind::Card, Some(result)) => {
                let (value, note) = crate::dashboard::card_text(panel, result);
                writeln!(html, "<p class=\"value\">{}</p>", escape(&value)).ok();
                if let Some(note) = note {
                    writeln!(html, "<p class=\"note\">{}</p>", escape(&note)).ok();
                }
            }
            (PanelKind::Table, Some(result)) => html.push_str(&table(result)),
            (_, Some(_)) => match charts.get(&panel.name) {
                Some(chart) => {
                    if !chart.notices.is_empty() {
                        writeln!(
                            html,
                            "<p class=\"note\">{}</p>",
                            escape(&chart.notices.join(" · "))
                        )
                        .ok();
                    }
                    html.push_str(&legend(chart));
                    html.push_str(&svg(chart));
                }
                None => {
                    writeln!(html, "<p class=\"missing\">No chart</p>").ok();
                }
            },
        }
        writeln!(html, "</section>").ok();
    }
    writeln!(
        html,
        "</main>\n<div id=\"tip\"></div>\n<script>{SCRIPT}</script>\n</body>\n</html>"
    )
    .ok();
    html
}

const STYLE: &str = "
:root { color-scheme: dark; --bg: #121212; --surface: #191919; --border: #323232; --text: #e5e5e5; --muted: #949494; --accent: #6991b7; --ok: #929d83; --warn: #e5a72a; --err: #c95757; }
* { box-sizing: border-box; }
body { margin: 0; background: var(--bg); color: var(--text); font: 14px/1.5 system-ui, sans-serif; }
header { display: flex; flex-wrap: wrap; align-items: center; gap: 12px; padding: 16px 24px; border-bottom: 1px solid var(--border); }
h1 { font-size: 20px; margin: 0; }
h2 { font-size: 13px; font-weight: 500; color: var(--muted); margin: 0 0 8px; }
.pick { border: 1px solid var(--border); padding: 2px 8px; font-size: 12px; }
main { display: grid; grid-template-columns: repeat(12, 1fr); gap: 12px; padding: 16px 24px; }
.panel { background: var(--surface); border: 1px solid var(--border); padding: 12px; min-width: 0; overflow: auto; }
.card { border-left-width: 4px; }
.card.accent { border-left-color: var(--accent); }
.card.success { border-left-color: var(--ok); }
.card.warning { border-left-color: var(--warn); }
.card.danger { border-left-color: var(--err); }
.value { font-size: clamp(18px, 2.2vw, 28px); font-weight: 600; margin: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.note, .missing { color: var(--muted); font-size: 12px; margin: 4px 0; }
table { border-collapse: collapse; font-size: 12px; }
th, td { text-align: left; padding: 3px 12px 3px 0; border-top: 1px solid var(--border); white-space: nowrap; }
th { color: var(--muted); font-weight: 500; border-top: 0; }
.legend { display: flex; flex-wrap: wrap; gap: 4px 12px; font-size: 12px; color: var(--muted); }
.legend i { display: inline-block; width: 8px; height: 8px; border-radius: 50%; margin-right: 4px; }
svg { display: block; width: 100%; height: auto; max-height: 340px; }
svg text { fill: var(--muted); font-size: 11px; }
[data-tip]:hover { opacity: 0.8; }
.hit { fill-opacity: 0; }
.hit:hover { fill-opacity: 1; opacity: 1; }
#tip { position: fixed; display: none; pointer-events: none; z-index: 10; background: #222; border: 1px solid var(--border); border-radius: 4px; padding: 4px 8px; font-size: 12px; white-space: pre; }
@media (max-width: 720px) { main { grid-template-columns: 1fr; } .panel { grid-column: auto !important; } }
";

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn color(slot: usize) -> String {
    format!(
        "#{:06x}",
        DARK.get(slot % DARK.len()).copied().unwrap_or(0x80_8080)
    )
}

fn table(result: &ResultSet) -> String {
    let mut html = String::from("<table><thead><tr>");
    for column in &result.columns {
        write!(html, "<th>{}</th>", escape(&column.name)).ok();
    }
    html.push_str("</tr></thead><tbody>");
    for row in result.rows.iter().take(TABLE_ROWS) {
        html.push_str("<tr>");
        for value in row {
            write!(
                html,
                "<td>{}</td>",
                escape(&crate::cell_stats::shortened(value))
            )
            .ok();
        }
        html.push_str("</tr>");
    }
    html.push_str("</tbody></table>");
    if result.rows.len() > TABLE_ROWS {
        write!(html, "<p class=\"note\">The first {TABLE_ROWS} rows</p>").ok();
    }
    html
}

fn legend(chart: &ChartData) -> String {
    let names: Vec<String> = if chart.kind == ChartKind::Pie {
        chart
            .slices
            .iter()
            .enumerate()
            .map(|(index, slice)| {
                format!(
                    "<span><i style=\"background:{}\"></i>{}</span>",
                    color(slice.slot.unwrap_or(index)),
                    escape(&slice.label)
                )
            })
            .collect()
    } else if chart.series.len() > 1 && chart.kind != ChartKind::Heatmap {
        chart
            .series
            .iter()
            .enumerate()
            .map(|(index, name)| {
                format!(
                    "<span><i style=\"background:{}\"></i>{}</span>",
                    color(index),
                    escape(name)
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    if names.is_empty() {
        String::new()
    } else {
        format!("<div class=\"legend\">{}</div>", names.concat())
    }
}

/// The chart drawn as the window draws it, in a fixed 600 × 260 box.
pub fn svg(chart: &ChartData) -> String {
    let mut body = String::new();
    match chart.kind {
        ChartKind::Pie => pie(chart, &mut body),
        ChartKind::Heatmap => heatmap(chart, &mut body),
        ChartKind::Auto
        | ChartKind::Bar
        | ChartKind::StackedBar
        | ChartKind::Histogram
        | ChartKind::Line
        | ChartKind::Area
        | ChartKind::Scatter => series(chart, &mut body),
    }
    format!(
        "<svg viewBox=\"0 0 {WIDTH} {HEIGHT}\" role=\"img\" aria-label=\"{}\" xmlns=\"http://www.w3.org/2000/svg\">{body}</svg>",
        escape(&chart.title)
    )
}

fn pie(chart: &ChartData, body: &mut String) {
    let total: f64 = chart.slices.iter().map(|slice| slice.value).sum();
    if total <= 0. {
        return;
    }
    let (cx, cy, radius) = (WIDTH / 2., HEIGHT / 2., HEIGHT / 2. - 10.);
    let mut angle = -std::f64::consts::FRAC_PI_2;
    for slice in &chart.slices {
        let sweep = slice.value / total * std::f64::consts::TAU;
        let fill = slice.slot.map_or_else(|| "#737373".to_owned(), color);
        if sweep >= std::f64::consts::TAU - 1e-9 {
            write!(
                body,
                "<circle cx=\"{cx}\" cy=\"{cy}\" r=\"{radius}\" fill=\"{fill}\"/>"
            )
            .ok();
            break;
        }
        let (x1, y1) = (cx + radius * angle.cos(), cy + radius * angle.sin());
        angle += sweep;
        let (x2, y2) = (cx + radius * angle.cos(), cy + radius * angle.sin());
        let large = u8::from(sweep > std::f64::consts::PI);
        write!(
            body,
            "<path d=\"M{cx:.1},{cy:.1} L{x1:.1},{y1:.1} A{radius:.1},{radius:.1} 0 {large} 1 {x2:.1},{y2:.1} Z\" fill=\"{fill}\" stroke=\"#121212\"><title>{}: {}</title></path>",
            escape(&slice.label),
            slice.value
        )
        .ok();
    }
}

fn heatmap(chart: &ChartData, body: &mut String) {
    let Some((low, high)) = value_range(chart) else {
        return;
    };
    let rows = chart.series.len().max(1) as f64;
    let columns = chart.points.len().max(1) as f64;
    let left = 110.;
    let (cell_width, cell_height) = ((WIDTH - left) / columns, (HEIGHT - TOP - BOTTOM) / rows);
    for (row, name) in chart.series.iter().enumerate() {
        let y = TOP + row as f64 * cell_height;
        write!(
            body,
            "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\">{}</text>",
            left - 6.,
            y + cell_height / 2. + 4.,
            escape(&shorten(name, 16))
        )
        .ok();
        for (column, point) in chart.points.iter().enumerate() {
            let Some(value) = point.values.get(row).copied().flatten() else {
                continue;
            };
            let share = if high > low {
                (value - low) / (high - low)
            } else {
                1.
            };
            write!(
                body,
                "<rect x=\"{:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"{}\" fill-opacity=\"{:.2}\"><title>{} · {}: {value}</title></rect>",
                left + column as f64 * cell_width,
                (cell_width - 1.).max(1.),
                (cell_height - 1.).max(1.),
                color(0),
                0.12 + 0.88 * share,
                escape(&point.label),
                escape(name)
            )
            .ok();
        }
    }
    x_labels(
        chart,
        left,
        |index| left + (index as f64 + 0.5) * cell_width,
        body,
    );
}

/// Where values and points land in the box.
struct Axes {
    from: f64,
    to: f64,
    band: f64,
    /// For points placed at numbers or times: the smallest and the span.
    positions: Option<(f64, f64)>,
}

impl Axes {
    fn new(chart: &ChartData, ticks: &[f64], low: f64, high: f64) -> Self {
        let from = ticks.first().copied().unwrap_or(low);
        let to = ticks.last().copied().unwrap_or(high);
        let positions = (chart.x_axis != XAxis::Bands).then(|| {
            let from = chart
                .points
                .iter()
                .map(|point| point.position)
                .fold(f64::INFINITY, f64::min);
            let to = chart
                .points
                .iter()
                .map(|point| point.position)
                .fold(f64::NEG_INFINITY, f64::max);
            (from, if to > from { to - from } else { 1. })
        });
        Self {
            from,
            to,
            band: (WIDTH - LEFT) / chart.points.len().max(1) as f64,
            positions,
        }
    }

    fn y(&self, value: f64) -> f64 {
        let span = if self.to > self.from {
            self.to - self.from
        } else {
            1.
        };
        HEIGHT - BOTTOM - (value - self.from) / span * (HEIGHT - BOTTOM - TOP)
    }

    fn x(&self, index: usize, position: f64) -> f64 {
        match self.positions {
            Some((from, span)) => LEFT + 8. + (position - from) / span * (WIDTH - LEFT - 16.),
            None => LEFT + (index as f64 + 0.5) * self.band,
        }
    }

    fn zero(&self) -> f64 {
        self.y(0_f64.clamp(self.from, self.to))
    }
}

/// Bars, stacks, lines, areas and dots on one value axis.
fn series(chart: &ChartData, body: &mut String) {
    let stacked = matches!(chart.kind, ChartKind::StackedBar | ChartKind::Histogram);
    let values: Vec<f64> = if stacked {
        chart
            .points
            .iter()
            .flat_map(|point| {
                let present = point.values.iter().flatten();
                let above: f64 = present.clone().filter(|value| **value > 0.).sum();
                let below: f64 = present.filter(|value| **value < 0.).sum();
                [above, below]
            })
            .collect()
    } else {
        chart
            .points
            .iter()
            .flat_map(|point| point.values.iter().flatten().copied())
            .collect()
    };
    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !low.is_finite() || !high.is_finite() {
        return;
    }
    let (low, high) = if chart.kind == ChartKind::Scatter {
        (low, high)
    } else {
        (low.min(0.), high.max(0.))
    };
    let ticks = ticks(low, high);
    let axes = Axes::new(chart, &ticks, low, high);
    for tick in &ticks {
        write!(
            body,
            "<line x1=\"{LEFT}\" x2=\"{WIDTH}\" y1=\"{0:.1}\" y2=\"{0:.1}\" stroke=\"#323232\"/><text x=\"{1:.1}\" y=\"{2:.1}\" text-anchor=\"end\">{3}</text>",
            axes.y(*tick),
            LEFT - 6.,
            axes.y(*tick) + 4.,
            crate::cell_stats::rounded(*tick)
        )
        .ok();
    }
    match chart.kind {
        ChartKind::Bar | ChartKind::Auto => bars(chart, &axes, body),
        ChartKind::StackedBar | ChartKind::Histogram => stacks(chart, &axes, body),
        ChartKind::Line | ChartKind::Area => lines(chart, &axes, body),
        ChartKind::Scatter => dots(chart, &axes, body),
        ChartKind::Pie | ChartKind::Heatmap => {}
    }
    x_labels(
        chart,
        LEFT,
        |index| {
            chart
                .points
                .get(index)
                .map_or(LEFT, |point| axes.x(index, point.position))
        },
        body,
    );
}

fn bars(chart: &ChartData, axes: &Axes, body: &mut String) {
    let count = chart.series.len().max(1) as f64;
    let width = (axes.band * 0.8 / count).min(56.);
    let zero = axes.zero();
    for (index, point) in chart.points.iter().enumerate() {
        for (slot, value) in point.values.iter().enumerate() {
            let Some(value) = value else { continue };
            let left = axes.x(index, point.position) - width * count / 2. + slot as f64 * width;
            let (top, height) = (axes.y(*value).min(zero), (axes.y(*value) - zero).abs());
            write!(body, "<rect x=\"{left:.1}\" y=\"{top:.1}\" width=\"{:.1}\" height=\"{height:.1}\" fill=\"{}\"><title>{}{}: {value}</title></rect>", (width - 1.).max(1.), color(slot), escape(&point.label), series_suffix(chart, slot)).ok();
        }
    }
}

/// ` · web` when the chart has several series, to say which bar the value is.
fn series_suffix(chart: &ChartData, slot: usize) -> String {
    match chart.series.get(slot) {
        Some(name) if chart.series.len() > 1 => format!(" · {}", escape(name)),
        Some(_) | None => String::new(),
    }
}

fn stacks(chart: &ChartData, axes: &Axes, body: &mut String) {
    let width = if chart.kind == ChartKind::Histogram {
        axes.band - 1.
    } else {
        (axes.band * 0.8).min(56.)
    };
    for (index, point) in chart.points.iter().enumerate() {
        let (mut above, mut below) = (0., 0.);
        for (slot, value) in point.values.iter().enumerate() {
            let Some(value) = value else { continue };
            let (start, end) = if *value >= 0. {
                above += value;
                (above - value, above)
            } else {
                below += value;
                (below - value, below)
            };
            let (top, height) = (
                axes.y(end).min(axes.y(start)),
                (axes.y(end) - axes.y(start)).abs(),
            );
            write!(body, "<rect x=\"{:.1}\" y=\"{top:.1}\" width=\"{:.1}\" height=\"{height:.1}\" fill=\"{}\"><title>{}{}: {value}</title></rect>", axes.x(index, point.position) - width / 2., width.max(1.), color(slot), escape(&point.label), series_suffix(chart, slot)).ok();
        }
    }
}

/// Shows each shape's `<title>` at once beside the pointer, rather than the browser's late plain one.
const SCRIPT: &str = "
const tip = document.getElementById('tip');
document.querySelectorAll('svg title').forEach((title) => {
  title.parentElement.dataset.tip = title.textContent;
  title.remove();
});
document.addEventListener('mousemove', (event) => {
  const shape = event.target.closest('[data-tip]');
  if (!shape) { tip.style.display = 'none'; return; }
  tip.textContent = shape.dataset.tip;
  tip.style.display = 'block';
  const left = event.clientX + 12, top = event.clientY + 12;
  tip.style.left = Math.min(left, innerWidth - tip.offsetWidth - 4) + 'px';
  tip.style.top = (top + tip.offsetHeight > innerHeight ? event.clientY - tip.offsetHeight - 8 : top) + 'px';
});
document.documentElement.addEventListener('mouseleave', () => { tip.style.display = 'none'; });
";

fn lines(chart: &ChartData, axes: &Axes, body: &mut String) {
    let zero = axes.zero();
    for slot in 0..chart.series.len() {
        let line: Vec<(f64, f64)> = chart
            .points
            .iter()
            .enumerate()
            .filter_map(|(index, point)| {
                Some((
                    axes.x(index, point.position),
                    axes.y(point.values.get(slot).copied().flatten()?),
                ))
            })
            .collect();
        let points: Vec<String> = line.iter().map(|(x, y)| format!("{x:.1},{y:.1}")).collect();
        if chart.kind == ChartKind::Area
            && let (Some(first), Some(last)) = (line.first(), line.last())
        {
            write!(body, "<polygon points=\"{:.1},{zero:.1} {} {:.1},{zero:.1}\" fill=\"{}\" fill-opacity=\"0.18\"/>", first.0, points.join(" "), last.0, color(slot)).ok();
        }
        write!(
            body,
            "<polyline points=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"2\"/>",
            points.join(" "),
            color(slot)
        )
        .ok();
    }
    // A dot per value, shown under the pointer, so a line has something to hover.
    let series = |slot: usize| chart.series.get(slot).map_or_default(|name| escape(name));
    for (index, point) in chart.points.iter().enumerate() {
        for (slot, value) in point.values.iter().enumerate() {
            let Some(value) = value else { continue };
            write!(body, "<circle class=\"hit\" cx=\"{:.1}\" cy=\"{:.1}\" r=\"5\" fill=\"{}\"><title>{} · {}: {value}</title></circle>", axes.x(index, point.position), axes.y(*value), color(slot), escape(&point.label), series(slot)).ok();
        }
    }
}

fn dots(chart: &ChartData, axes: &Axes, body: &mut String) {
    for (index, point) in chart.points.iter().enumerate() {
        for (slot, value) in point.values.iter().enumerate() {
            let Some(value) = value else { continue };
            write!(body, "<circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"3.5\" fill=\"{}\"><title>{}: {value}</title></circle>", axes.x(index, point.position), axes.y(*value), color(slot), escape(&point.label)).ok();
        }
    }
}

/// About eight labels along the bottom, evenly picked.
fn x_labels(chart: &ChartData, left: f64, x: impl Fn(usize) -> f64, body: &mut String) {
    let count = chart.points.len();
    if count == 0 {
        return;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a few labels"
    )]
    let room = ((WIDTH - left) / 80.).floor().max(1.) as usize;
    let step = count.div_ceil(room).max(1);
    for (index, point) in chart.points.iter().enumerate().step_by(step) {
        write!(
            body,
            "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\">{}</text>",
            x(index),
            HEIGHT - 8.,
            escape(&shorten(&point.label, 14))
        )
        .ok();
    }
}

fn shorten(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let cut: String = text.chars().take(most - 1).collect();
    format!("{cut}…")
}

/// About five round ticks from `low` to `high`.
fn ticks(low: f64, high: f64) -> Vec<f64> {
    if high <= low {
        return vec![low];
    }
    let rough = (high - low) / 5.;
    let power = 10_f64.powf(rough.log10().floor());
    let step = [1., 2., 5., 10.]
        .into_iter()
        .map(|multiple| multiple * power)
        .find(|step| *step >= rough)
        .unwrap_or(10. * power);
    let first = (low / step).floor();
    let last = (high / step).ceil();
    let mut ticks = Vec::new();
    let mut tick = first;
    while tick <= last + 1e-9 {
        ticks.push(tick * step);
        tick += 1.;
    }
    ticks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chart_data::ChartPoint;

    fn chart(kind: ChartKind) -> ChartData {
        ChartData {
            kind,
            title: "Revenue <by> day".into(),
            notices: Vec::new(),
            x_axis: XAxis::Bands,
            series: vec!["web".into(), "app".into()],
            points: vec![
                ChartPoint {
                    label: "Mon".into(),
                    position: 0.,
                    values: vec![Some(3.), Some(1.)],
                },
                ChartPoint {
                    label: "Tue".into(),
                    position: 1.,
                    values: vec![Some(5.), None],
                },
            ],
            slices: Vec::new(),
        }
    }

    #[test]
    fn every_kind_draws_and_escapes_its_text() {
        for kind in [
            ChartKind::Bar,
            ChartKind::StackedBar,
            ChartKind::Histogram,
            ChartKind::Line,
            ChartKind::Area,
            ChartKind::Scatter,
            ChartKind::Heatmap,
        ] {
            let svg = svg(&chart(kind));
            assert!(svg.starts_with("<svg"), "{kind:?}");
            assert!(svg.contains("Revenue &lt;by&gt; day"), "{kind:?}");
            assert!(svg.contains("Mon"), "{kind:?}");
            assert!(!svg.contains("NaN"), "{kind:?}");
            // Every kind has something under the pointer with a tooltip.
            assert!(svg.contains("</title>"), "{kind:?}");
        }
        assert!(svg(&chart(ChartKind::Line)).contains("class=\"hit\""));
        let mut hostile = chart(ChartKind::Bar);
        hostile.series[0] = "<script>x</script>".into();
        let drawn = svg(&hostile);
        assert!(drawn.contains("· &lt;script&gt;x&lt;/script&gt;"));
        assert!(!drawn.contains("<script>"));
        assert_eq!(ticks(0., 9.), [0., 2., 4., 6., 8., 10.]);
    }

    #[test]
    fn a_page_holds_its_cards_tables_and_charts() {
        let dashboard = sql_dash::load(
            "dashboard {\n  title = \"Q&A\"\n  connection = \"pg\"\n}\nquery \"q\" { sql = \"select 1\" }\nplot \"total\" {\n  type = \"card\"\n  query = query.q\n  value = n\n  tone = \"accent\"\n}\nplot \"rows\" {\n  type = \"table\"\n  query = query.q\n}\nplot \"bars\" {\n  type = \"bar\"\n  query = query.q\n  x = n\n}\n",
        )
        .dashboard
        .unwrap();
        let result = Arc::new(ResultSet::new(
            vec![sql_db::Column {
                name: "n".into(),
                type_name: String::new(),
            }],
            vec![vec![sql_db::Value::Int(7)]],
        ));
        let results = HashMap::from([("q".to_owned(), result)]);
        let charts = HashMap::from([("bars".to_owned(), Arc::new(chart(ChartKind::Bar)))]);
        let html = page(
            &dashboard,
            &results,
            &charts,
            &[("f".into(), Pick("web".into()))],
        );
        assert!(html.contains("<title>Q&amp;A</title>"));
        assert!(html.contains("class=\"panel card accent\""));
        assert!(html.contains("<p class=\"value\">7</p>"));
        assert!(html.contains("<td>7</td>"));
        assert!(html.contains("<svg"));
        assert!(html.contains("f = web"));
        assert!(html.contains("<div id=\"tip\">"));
    }
}
