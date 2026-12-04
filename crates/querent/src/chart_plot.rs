// Copyright 2026 JetSquirrel
// Adapted from DuckLocal/src/spec/plot.rs, src/ui/palette.rs and src/ui/chart.rs (Apache-2.0)

//! Draws a chart's series: bars side by side or stacked, lines, areas, dots or a heatmap's cells on shared axes.

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel positions and tick counts are small"
)]

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::plot::label::Text;
use gpui_kit::component::plot::shape::Line;
use gpui_kit::component::plot::tooltip::{CrossLine, Dot, Tooltip, TooltipState};
use gpui_kit::component::plot::{Curve, PathCaches, Plot, PlotElement, PlotLabel};
use gpui_kit::{
    AnyElement, App, Bounds, Corners, DispatchPhase, ElementId, Hsla, IntoElement, MouseButton,
    MouseDownEvent, PathBuilder, Pixels, Point, SharedString, TextAlign, Window, fill, point, px,
    rgb, size,
};

use crate::cell_stats::{group_digits, rounded};
use crate::chart_data::{ChartData, ChartKind, ChartPoint, XAxis, value_range};

/// Eight hues kept apart under the common color-vision deficiencies, in an order that keeps
/// neighbors furthest apart.
const LIGHT: [u32; 8] = [
    0x2a_78d6, 0xeb_6834, 0x1b_af7a, 0xed_a100, 0xe8_7ba4, 0x00_8300, 0x62_50d6, 0xe3_4948,
];
/// The same hues for a dark surface, softened to sit with Solitude's.
pub const DARK: [u32; 8] = [
    0x5b_94cf, 0xd9_743f, 0x35_a37d, 0xc9_8f2e, 0xd0_628f, 0x5f_9440, 0x8f_86dd, 0xd0_5a5a,
];

pub fn series_color(slot: usize, cx: &App) -> Hsla {
    let palette = if cx.theme().mode.is_dark() {
        DARK
    } else {
        LIGHT
    };
    let color = palette
        .get(slot % palette.len())
        .copied()
        .unwrap_or(0x80_8080);
    rgb(color).into()
}

const LABEL_SIZE: f32 = 12.;
/// About the width of one character at that size.
const LABEL_CHARACTER: f32 = 7.;
const LABEL_GAP: f32 = 8.;
/// Between two labels of the x axis.
const X_LABEL_GAP: f32 = 28.;
const TOP_GAP: f32 = 18.;
const AXIS_HEIGHT: f32 = 22.;
const MAX_BAR_WIDTH: f32 = 56.;
const BAR_GAP: f32 = 2.;
const BAR_RADIUS: f32 = 3.;
const DOT_SIZE: f32 = 8.;
const HOVER_HALO: f32 = 20.;
const TICK_COUNT: usize = 5;
/// Bars at least this wide have room for their value.
const MIN_LABELED_BAR: f32 = 36.;
/// How near the pointer must be to a scatter's dot.
const HOVER_DISTANCE: f32 = 24.;
/// Characters of a heatmap row's name before it is cut.
const MAX_ROW_LABEL: usize = 24;
const CELL_GAP: f32 = 1.;

/// Called with the X label of the point a click lands on.
pub type PickHandler = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;

pub struct SeriesPlot {
    id: ElementId,
    data: Arc<ChartData>,
    on_pick: Option<PickHandler>,
}

impl SeriesPlot {
    pub fn new(id: impl Into<ElementId>, data: Arc<ChartData>) -> Self {
        Self {
            id: id.into(),
            data,
            on_pick: None,
        }
    }

    #[must_use]
    pub fn on_pick(mut self, on_pick: Option<PickHandler>) -> Self {
        self.on_pick = on_pick;
        self
    }

    /// A left click picks the point under it, as the tooltip would show it.
    fn listen_for_picks(&self, bounds: Bounds<Pixels>, window: &mut Window) {
        let Some(on_pick) = self.on_pick.clone() else {
            return;
        };
        let plot = Self::new(self.id.clone(), self.data.clone());
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || event.button != MouseButton::Left
                || !bounds.contains(&event.position)
            {
                return;
            }
            let frame = plot.frame(bounds);
            let at = point(
                event.position.x - bounds.origin.x,
                event.position.y - bounds.origin.y,
            );
            let picked = plot
                .hovered(&frame, at)
                .and_then(|(index, _)| plot.data.points.get(index))
                .map(|point| point.label.clone());
            if let Some(label) = picked {
                on_pick(label, window, cx);
            }
        });
    }

    fn frame(&self, bounds: Bounds<Pixels>) -> Frame {
        Frame::new(&self.data, bounds)
    }
}

/// Where a value lands between two pixels.
#[derive(Debug, Clone, Copy)]
struct Scale {
    from: f64,
    span: f64,
    start: f32,
    length: f32,
}

impl Scale {
    fn at(self, value: f64) -> f32 {
        if self.span == 0. {
            return self.start + self.length / 2.;
        }
        self.start + ((value - self.from) / self.span) as f32 * self.length
    }
}

/// The plot's geometry, shared by painting and hovering so they agree.
struct Frame {
    left: f32,
    right: f32,
    bottom: f32,
    y: Scale,
    y_ticks: Vec<f64>,
    y_labels: Vec<String>,
    /// For points placed at numbers or times; `None` for bands.
    x: Option<Scale>,
    bands: usize,
    /// A heatmap's rows, one per series, top to bottom; zero otherwise.
    rows: usize,
}

fn is_stacked(kind: ChartKind) -> bool {
    matches!(kind, ChartKind::StackedBar | ChartKind::Histogram)
}

impl Frame {
    fn new(data: &ChartData, bounds: Bounds<Pixels>) -> Self {
        let (low, high) = if is_stacked(data.kind) {
            // A stack reaches the sum of its values above zero, and of those below.
            extent(data.points.iter().flat_map(|point| {
                let values = point.values.iter().flatten();
                let above: f64 = values.clone().filter(|value| **value > 0.).sum();
                let below: f64 = values.filter(|value| **value < 0.).sum();
                [above, below]
            }))
        } else {
            extent(
                data.points
                    .iter()
                    .flat_map(|point| point.values.iter().flatten().copied()),
            )
        };
        // Dots show where they are; bars, lines and areas are measured from zero.
        let y_ticks = if data.kind == ChartKind::Scatter {
            nice_ticks(low, high, TICK_COUNT)
        } else {
            nice_ticks(low.min(0.), high.max(0.), TICK_COUNT)
        };
        let heatmap = data.kind == ChartKind::Heatmap;
        let y_labels = if heatmap {
            data.series.iter().map(ToString::to_string).collect()
        } else {
            format_ticks(&y_ticks)
        };
        let width = f32::from(bounds.size.width);
        let widest = y_labels
            .iter()
            .map(|label| label.chars().count().min(MAX_ROW_LABEL))
            .max()
            .unwrap_or(0) as f32;
        let left = (widest * LABEL_CHARACTER + LABEL_GAP).min(width / 2.);
        let bottom = (f32::from(bounds.size.height) - AXIS_HEIGHT).max(TOP_GAP);
        let (from, to) = extent(y_ticks.iter().copied());
        let y = Scale {
            from,
            span: to - from,
            start: bottom,
            length: TOP_GAP - bottom,
        };
        let x = (data.x_axis != XAxis::Bands).then(|| {
            let (from, to) = extent(data.points.iter().map(|point| point.position));
            Scale {
                from,
                span: to - from,
                start: left + DOT_SIZE,
                length: (width - left - 2. * DOT_SIZE).max(0.),
            }
        });
        // A scatter's bands are its categories, which several points share.
        let bands = match data.kind {
            ChartKind::Scatter => data
                .points
                .iter()
                .map(|point| point.position as usize + 1)
                .max()
                .unwrap_or(0),
            ChartKind::Auto
            | ChartKind::Bar
            | ChartKind::StackedBar
            | ChartKind::Histogram
            | ChartKind::Heatmap
            | ChartKind::Line
            | ChartKind::Area
            | ChartKind::Pie => data.points.len(),
        };
        Self {
            left,
            right: width,
            bottom,
            y,
            y_ticks,
            y_labels,
            x,
            bands,
            rows: if heatmap { data.series.len() } else { 0 },
        }
    }

    fn band_width(&self) -> f32 {
        (self.right - self.left) / self.bands.max(1) as f32
    }

    fn x_of(&self, point: &ChartPoint) -> f32 {
        match self.x {
            Some(scale) => scale.at(point.position),
            None => self.left + (point.position as f32 + 0.5) * self.band_width(),
        }
    }

    /// The left edge and the width of one of `series` bars side by side in a band.
    fn bar(&self, point: &ChartPoint, series: usize, count: usize) -> (f32, f32) {
        let gaps = BAR_GAP * count.saturating_sub(1) as f32;
        let room = self.band_width() * 0.8;
        let width = ((room - gaps) / count.max(1) as f32).clamp(1., MAX_BAR_WIDTH);
        let group = width * count as f32 + gaps;
        let left = self.x_of(point) - group / 2. + series as f32 * (width + BAR_GAP);
        (left, width)
    }

    fn row_height(&self) -> f32 {
        (self.bottom - TOP_GAP) / self.rows.max(1) as f32
    }

    /// The top of a heatmap's row.
    fn row_top(&self, row: usize) -> f32 {
        TOP_GAP + row as f32 * self.row_height()
    }

    fn zero(&self) -> f32 {
        let (low, high) = extent(self.y_ticks.iter().copied());
        self.y.at(0_f64.clamp(low, high))
    }

    /// `(text, x)` of each label along the x axis, thinned so none touch.
    fn x_labels(&self, data: &ChartData) -> Vec<(SharedString, f32)> {
        let candidates: Vec<(SharedString, f32)> = match (data.x_axis, self.x) {
            (XAxis::Numbers, Some(scale)) => {
                let (low, high) = extent(data.points.iter().map(|point| point.position));
                let ticks: Vec<f64> = nice_ticks(low, high, TICK_COUNT + 2)
                    .into_iter()
                    .filter(|tick| (low..=high).contains(tick))
                    .collect();
                format_ticks(&ticks)
                    .into_iter()
                    .zip(&ticks)
                    .map(|(label, tick)| (label.into(), scale.at(*tick)))
                    .collect()
            }
            (XAxis::Bands | XAxis::Numbers | XAxis::Times, _) => {
                let dates_only = data.points.iter().all(|point| is_midnight(&point.label));
                let mut labels: Vec<(SharedString, f32)> = data
                    .points
                    .iter()
                    .map(|point| {
                        let label = if dates_only {
                            point
                                .label
                                .get(..10)
                                .unwrap_or(&point.label)
                                .to_owned()
                                .into()
                        } else {
                            point.label.clone()
                        };
                        (label, self.x_of(point))
                    })
                    .collect();
                labels.sort_by(|left, right| left.1.total_cmp(&right.1));
                labels.dedup_by(|left, right| left.0 == right.0);
                labels
            }
        };
        let mut clear_from = self.left - LABEL_GAP;
        candidates
            .into_iter()
            .filter(|(label, center)| {
                let half = label_width(label) / 2.;
                let fits = center - half >= clear_from && center + half <= self.right;
                if fits {
                    clear_from = center + half + X_LABEL_GAP;
                }
                fits
            })
            .collect()
    }
}

/// `2026-09-14`, or that day with a time of zero.
fn is_midnight(label: &str) -> bool {
    label.len() >= 10
        && label.as_bytes().get(4) == Some(&b'-')
        && label.get(10..).is_some_and(|time| {
            time.chars()
                .all(|character| matches!(character, '0' | ':' | '.' | ' ' | 'T'))
        })
}

fn label_width(label: &str) -> f32 {
    label.chars().count() as f32 * LABEL_CHARACTER
}

/// The smallest and the largest of `values`; zeros for none.
fn extent(values: impl Iterator<Item = f64>) -> (f64, f64) {
    values
        .fold(None, |range: Option<(f64, f64)>, value| {
            Some(match range {
                Some((low, high)) => (low.min(value), high.max(value)),
                None => (value, value),
            })
        })
        .unwrap_or((0., 0.))
}

/// Round values over `low..=high`: about `count` steps of 1, 2 or 5 times a power of ten.
fn nice_ticks(low: f64, high: f64, count: usize) -> Vec<f64> {
    if !(low.is_finite() && high.is_finite()) || high <= low {
        return vec![low];
    }
    let rough = (high - low) / count.max(1) as f64;
    let power = 10_f64.powf(rough.log10().floor());
    let error = rough / power;
    let multiple = if error >= 50_f64.sqrt() {
        10.
    } else if error >= 10_f64.sqrt() {
        5.
    } else if error >= 2_f64.sqrt() {
        2.
    } else {
        1.
    };
    let step = multiple * power;
    let first = (low / step).floor() as i64;
    let last = (high / step).ceil() as i64;
    // Dividing by the inverse keeps 3 × 0.2 at 0.6 rather than 0.6000000000000001.
    let tick = |index: i64| {
        if power >= 1. {
            index as f64 * step
        } else {
            index as f64 * multiple / (1. / power).round()
        }
    };
    (first..=last).map(tick).collect()
}

fn unit(largest: f64) -> (f64, &'static str) {
    if largest >= 1e9 {
        (1e9, "B")
    } else if largest >= 1e6 {
        (1e6, "M")
    } else if largest >= 1e4 {
        (1e3, "K")
    } else {
        (1., "")
    }
}

/// An axis's labels in one unit, picked by its largest value.
fn format_ticks(ticks: &[f64]) -> Vec<String> {
    let largest = ticks.iter().fold(0_f64, |most, tick| most.max(tick.abs()));
    let (divisor, suffix) = unit(largest);
    ticks
        .iter()
        .map(|tick| {
            if *tick == 0. {
                "0".to_owned()
            } else {
                format!("{}{suffix}", rounded(tick / divisor))
            }
        })
        .collect()
}

/// A value over its bar, to one decimal.
fn short_value(value: f64) -> String {
    let (divisor, suffix) = unit(value.abs());
    let text = format!("{:.1}", value / divisor);
    format!("{}{suffix}", text.strip_suffix(".0").unwrap_or(&text))
}

/// A value in a tooltip.
pub fn full_value(value: f64) -> String {
    group_digits(&rounded(value))
}

impl IntoElement for SeriesPlot {
    type Element = PlotElement<Self>;

    fn into_element(self) -> Self::Element {
        PlotElement::new(self)
    }
}

impl SeriesPlot {
    fn paint_axes(&self, frame: &Frame, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let muted = cx.theme().muted_foreground;
        let mut labels = Vec::new();
        if frame.rows > 0 {
            for (row, label) in frame.y_labels.iter().enumerate() {
                let shown: String = if label.chars().count() > MAX_ROW_LABEL {
                    let cut: String = label.chars().take(MAX_ROW_LABEL - 1).collect();
                    format!("{cut}…")
                } else {
                    label.clone()
                };
                let y = frame.row_top(row) + frame.row_height() / 2.;
                labels.push(
                    Text::new(
                        shown,
                        point(px(frame.left - LABEL_GAP / 2.), px(y - LABEL_SIZE / 2.)),
                        muted,
                    )
                    .font_size(px(LABEL_SIZE))
                    .align(TextAlign::Right),
                );
            }
        }
        let ticks = if frame.rows > 0 {
            0
        } else {
            frame.y_ticks.len()
        };
        for (tick, label) in frame.y_ticks.iter().zip(&frame.y_labels).take(ticks) {
            let y = frame.y.at(*tick);
            let color = if *tick == 0. {
                cx.theme().muted_foreground.opacity(0.6)
            } else {
                cx.theme().border
            };
            let line = Bounds::new(
                bounds.origin + point(px(frame.left), px(y)),
                size(px(frame.right - frame.left), px(1.)),
            );
            window.paint_quad(fill(line, color));
            labels.push(
                Text::new(
                    label.clone(),
                    point(px(frame.left - LABEL_GAP / 2.), px(y - LABEL_SIZE / 2.)),
                    muted,
                )
                .font_size(px(LABEL_SIZE))
                .align(TextAlign::Right),
            );
        }
        for (label, center) in frame.x_labels(&self.data) {
            labels.push(
                Text::new(label, point(px(center), px(frame.bottom + 6.)), muted)
                    .font_size(px(LABEL_SIZE))
                    .align(TextAlign::Center),
            );
        }
        PlotLabel::new(labels).paint(&bounds, window, cx);
    }

    fn paint_bars(&self, frame: &Frame, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let count = self.data.series.len();
        let zero = frame.zero();
        let mut labels = Vec::new();
        for data_point in &self.data.points {
            for (series, value) in data_point.values.iter().enumerate() {
                let Some(value) = value else { continue };
                let (left, width) = frame.bar(data_point, series, count);
                let end = frame.y.at(*value);
                let (top, height) = (end.min(zero), (end - zero).abs());
                let bar = Bounds::new(
                    bounds.origin + point(px(left), px(top)),
                    size(px(width), px(height)),
                );
                // Only the data's end is rounded; the other stands on the axis.
                let radius = px(BAR_RADIUS.min(width / 2.).min(height));
                let corners = if *value >= 0. {
                    Corners {
                        top_left: radius,
                        top_right: radius,
                        ..Corners::default()
                    }
                } else {
                    Corners {
                        bottom_left: radius,
                        bottom_right: radius,
                        ..Corners::default()
                    }
                };
                window.paint_quad(fill(bar, series_color(series, cx)).corner_radii(corners));
                if count == 1 && width >= MIN_LABELED_BAR {
                    let y = if *value >= 0. {
                        top - LABEL_SIZE - 3.
                    } else {
                        top + height + 2.
                    };
                    let label = short_value(*value);
                    labels.push(
                        Text::new(
                            label,
                            point(px(left + width / 2.), px(y)),
                            cx.theme().muted_foreground,
                        )
                        .font_size(px(LABEL_SIZE))
                        .align(TextAlign::Center),
                    );
                }
            }
        }
        PlotLabel::new(labels).paint(&bounds, window, cx);
    }

    /// One bar per band with its series piled up; a histogram's bars touch.
    fn paint_stacked(
        &self,
        frame: &Frame,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let touching = self.data.kind == ChartKind::Histogram;
        for data_point in &self.data.points {
            let (left, width) = if touching {
                let width = (frame.band_width() - CELL_GAP).max(1.);
                (frame.x_of(data_point) - width / 2., width)
            } else {
                frame.bar(data_point, 0, 1)
            };
            let (mut above, mut below) = (0_f64, 0_f64);
            for (series, value) in data_point.values.iter().enumerate() {
                let Some(value) = value else { continue };
                let (from, to) = if *value >= 0. {
                    above += value;
                    (above - value, above)
                } else {
                    below += value;
                    (below - value, below)
                };
                let (start, end) = (frame.y.at(from), frame.y.at(to));
                let bar = Bounds::new(
                    bounds.origin + point(px(left), px(start.min(end))),
                    size(px(width), px((end - start).abs())),
                );
                window.paint_quad(fill(bar, series_color(series, cx)));
            }
        }
    }

    /// A cell per X and row, shaded from the smallest value to the largest.
    fn paint_heatmap(
        &self,
        frame: &Frame,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some((low, high)) = value_range(&self.data) else {
            return;
        };
        let color = series_color(0, cx);
        let width = (frame.band_width() - CELL_GAP).max(1.);
        let height = (frame.row_height() - CELL_GAP).max(1.);
        for data_point in &self.data.points {
            let left = frame.x_of(data_point) - width / 2.;
            for (row, value) in data_point.values.iter().enumerate() {
                let Some(value) = value else { continue };
                let share = if high > low {
                    ((value - low) / (high - low)) as f32
                } else {
                    1.
                };
                let cell = Bounds::new(
                    bounds.origin + point(px(left), px(frame.row_top(row))),
                    size(px(width), px(height)),
                );
                window.paint_quad(fill(cell, color.opacity(0.12 + 0.88 * share)));
            }
        }
    }

    /// The runs of points a series draws as one stroke; a gap in its values ends one.
    fn runs(&self, frame: &Frame, series: usize) -> Vec<Vec<(f32, f32)>> {
        let mut runs = vec![Vec::new()];
        for data_point in &self.data.points {
            match data_point.values.get(series).copied().flatten() {
                Some(value) => {
                    if let Some(run) = runs.last_mut() {
                        run.push((frame.x_of(data_point), frame.y.at(value)));
                    }
                }
                None => runs.push(Vec::new()),
            }
        }
        runs.retain(|run| !run.is_empty());
        runs
    }

    fn paint_lines(
        &self,
        frame: &Frame,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let colors: Vec<Hsla> = (0..self.data.series.len())
            .map(|series| series_color(series, cx))
            .collect();
        let caches = PathCaches::for_paint("chart-lines", window, cx);
        let mut slot = 0;
        for (series, color) in colors.into_iter().enumerate() {
            for run in self.runs(frame, series) {
                if self.data.kind == ChartKind::Area {
                    paint_area(&run, frame.zero(), color, bounds, window);
                }
                let line = Line::new()
                    .x(|(x, _): &(f32, f32)| Some(*x))
                    .y(|(_, y): &(f32, f32)| Some(*y))
                    .curve(Curve::Linear)
                    .stroke(color)
                    .stroke_width(px(2.));
                // A point alone between gaps has no stroke to show in.
                let line = if run.len() == 1 {
                    line.dot().dot_size(px(DOT_SIZE / 2.)).dot_fill(color)
                } else {
                    line
                }
                .data(run);
                caches.update(cx, |caches, _| {
                    line.paint_cached(&bounds, caches.slot(slot), window);
                });
                slot += 1;
            }
        }
    }

    fn paint_dots(&self, frame: &Frame, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let colors: Vec<Hsla> = (0..self.data.series.len())
            .map(|series| series_color(series, cx))
            .collect();
        let background = cx.theme().background;
        // One layer, so the scene orders thousands of dots as a group.
        window.paint_layer(|window| {
            for data_point in &self.data.points {
                let x = frame.x_of(data_point);
                for (value, color) in data_point.values.iter().zip(&colors) {
                    let Some(value) = value else { continue };
                    let origin = bounds.origin
                        + point(
                            px(x - DOT_SIZE / 2.),
                            px(frame.y.at(*value) - DOT_SIZE / 2.),
                        );
                    let dot = Bounds::new(origin, size(px(DOT_SIZE), px(DOT_SIZE)));
                    // A thin ring of the surface keeps overlapping dots apart.
                    window.paint_quad(
                        fill(dot, *color)
                            .corner_radii(px(DOT_SIZE / 2.))
                            .border_widths(px(1.))
                            .border_color(background),
                    );
                }
            }
        });
    }

    /// The point under the pointer, and for a scatter the series of its nearest dot.
    fn hovered(&self, frame: &Frame, position: Point<Pixels>) -> Option<(usize, Vec<usize>)> {
        let (x, y) = (f32::from(position.x), f32::from(position.y));
        if y > frame.bottom || x < frame.left {
            return None;
        }
        let present = |values: &[Option<f64>]| -> Vec<usize> {
            values
                .iter()
                .enumerate()
                .filter_map(|(series, value)| value.map(|_| series))
                .collect()
        };
        let points = self.data.points.iter().enumerate();
        if self.data.kind == ChartKind::Heatmap {
            let row = ((y - TOP_GAP) / frame.row_height()).floor();
            let band = ((x - frame.left) / frame.band_width()).floor();
            if row < 0. || band < 0. {
                return None;
            }
            let (row, band) = (row as usize, band as usize);
            let value = self
                .data
                .points
                .get(band)?
                .values
                .get(row)
                .copied()
                .flatten();
            return value.map(|_| (band, vec![row]));
        }
        if self.data.kind != ChartKind::Scatter {
            let (index, nearest) = points.min_by(|left, right| {
                let distance = |candidate: &ChartPoint| (frame.x_of(candidate) - x).abs();
                distance(left.1).total_cmp(&distance(right.1))
            })?;
            return Some((index, present(&nearest.values)));
        }
        let (index, series, distance) = points
            .flat_map(|(index, data_point)| {
                let dot_x = frame.x_of(data_point);
                data_point
                    .values
                    .iter()
                    .enumerate()
                    .filter_map(move |(series, value)| {
                        let dot_y = frame.y.at((*value)?);
                        Some((index, series, (dot_x - x).hypot(dot_y - y)))
                    })
            })
            .min_by(|left, right| left.2.total_cmp(&right.2))?;
        (distance <= HOVER_DISTANCE).then(|| (index, vec![series]))
    }
}

fn paint_area(
    run: &[(f32, f32)],
    zero: f32,
    color: Hsla,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let (Some(first), Some(last)) = (run.first(), run.last()) else {
        return;
    };
    let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
    let mut builder = PathBuilder::fill();
    builder.move_to(at(first.0, zero));
    for (x, y) in run {
        builder.line_to(at(*x, *y));
    }
    builder.line_to(at(last.0, zero));
    builder.close();
    match builder.build() {
        Ok(path) => window.paint_path(path, color.opacity(0.18)),
        // Two points at one place enclose nothing.
        Err(error) => tracing::debug!(%error, "area not drawn"),
    }
}

impl Plot for SeriesPlot {
    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let frame = self.frame(bounds);
        self.listen_for_picks(bounds, window);
        self.paint_axes(&frame, bounds, window, cx);
        match self.data.kind {
            ChartKind::Bar => self.paint_bars(&frame, bounds, window, cx),
            ChartKind::StackedBar | ChartKind::Histogram => {
                self.paint_stacked(&frame, bounds, window, cx);
            }
            ChartKind::Heatmap => self.paint_heatmap(&frame, bounds, window, cx),
            ChartKind::Line | ChartKind::Area => self.paint_lines(&frame, bounds, window, cx),
            ChartKind::Scatter => self.paint_dots(&frame, bounds, window, cx),
            ChartKind::Auto | ChartKind::Pie => {}
        }
    }

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn tooltip_state(
        &self,
        position: Point<Pixels>,
        bounds: Bounds<Pixels>,
        _: &App,
    ) -> Option<TooltipState> {
        let frame = self.frame(bounds);
        let (index, series) = self.hovered(&frame, position)?;
        let data_point = self.data.points.get(index)?;
        let x = frame.x_of(data_point);
        let dots = series
            .into_iter()
            .filter_map(|series| {
                let value = data_point.values.get(series).copied().flatten()?;
                let y = if frame.rows > 0 {
                    frame.row_top(series) + frame.row_height() / 2.
                } else {
                    frame.y.at(value)
                };
                Some(point(px(x), px(y)))
            })
            .collect();
        Some(TooltipState::new(index, point(px(x), position.y), dots))
    }

    fn tooltip(
        &self,
        state: &TooltipState,
        cursor: Point<Pixels>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let frame = self.frame(bounds);
        let data_point = self.data.points.get(state.index)?;
        // A scatter's state holds one dot; find the series it belongs to by where it is.
        let shown: Vec<(usize, f64)> = data_point
            .values
            .iter()
            .enumerate()
            .filter_map(|(series, value)| value.map(|value| (series, value)))
            .filter(|(series, value)| match self.data.kind {
                ChartKind::Scatter => state
                    .dots
                    .iter()
                    .any(|dot| (f32::from(dot.y) - frame.y.at(*value)).abs() < 0.5),
                ChartKind::Heatmap => state.dots.iter().any(|dot| {
                    let center = frame.row_top(*series) + frame.row_height() / 2.;
                    (f32::from(dot.y) - center).abs() < 0.5
                }),
                ChartKind::Auto
                | ChartKind::Bar
                | ChartKind::StackedBar
                | ChartKind::Histogram
                | ChartKind::Line
                | ChartKind::Area
                | ChartKind::Pie => true,
            })
            .collect();
        let mut tooltip = Tooltip::new(cursor, bounds.size)
            .gap(px(8.))
            .title(data_point.label.clone());
        tooltip = match self.data.kind {
            ChartKind::Scatter | ChartKind::Heatmap => tooltip,
            ChartKind::Bar | ChartKind::StackedBar | ChartKind::Histogram => tooltip.cross_line(
                CrossLine::new(state.cross_line)
                    .span(TOP_GAP, frame.bottom - TOP_GAP)
                    .band(px(frame.band_width())),
            ),
            ChartKind::Auto | ChartKind::Line | ChartKind::Area | ChartKind::Pie => tooltip
                .cross_line(CrossLine::new(state.cross_line).span(TOP_GAP, frame.bottom - TOP_GAP)),
        };
        let marks_dots = matches!(
            self.data.kind,
            ChartKind::Line | ChartKind::Area | ChartKind::Scatter
        );
        if marks_dots {
            let background = cx.theme().background;
            let dots: Vec<Dot> = state
                .dots
                .iter()
                .zip(&shown)
                .map(|(dot, (series, _))| {
                    Dot::new(*dot)
                        .size(px(DOT_SIZE))
                        .halo(px(HOVER_HALO))
                        .stroke(background)
                        .fill(series_color(*series, cx))
                })
                .collect();
            tooltip = tooltip.dots(dots);
        }
        let stacked_total = (self.data.kind == ChartKind::StackedBar && shown.len() > 1)
            .then(|| shown.iter().map(|(_, value)| value).sum::<f64>());
        for (series, value) in shown {
            let name = self.data.series.get(series).cloned().unwrap_or_default();
            let color = if self.data.kind == ChartKind::Heatmap {
                series_color(0, cx).opacity(0.6)
            } else {
                series_color(series, cx)
            };
            tooltip = tooltip.row(color, name, full_value(value));
        }
        if let Some(total) = stacked_total {
            tooltip = tooltip.row(
                cx.theme().muted_foreground,
                SharedString::from("Total"),
                full_value(total),
            );
        }
        Some(tooltip.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_are_round_and_cover_the_data() {
        assert_eq!(nice_ticks(0., 97., 5), [0., 20., 40., 60., 80., 100.]);
        assert_eq!(nice_ticks(0., 0.9, 5), [0., 0.2, 0.4, 0.6, 0.8, 1.]);
        assert_eq!(nice_ticks(-30., 47., 5), [-40., -20., 0., 20., 40., 60.]);
        assert_eq!(nice_ticks(5., 5., 5), [5.]);
        assert_eq!(nice_ticks(f64::NAN, 5., 5).len(), 1);
    }

    #[test]
    fn an_axis_speaks_one_unit() {
        assert_eq!(format_ticks(&[0., 2_500., 12_500.]), ["0", "2.5K", "12.5K"]);
        assert_eq!(
            format_ticks(&[0., 500_000., 1_500_000.]),
            ["0", "0.5M", "1.5M"]
        );
        assert_eq!(format_ticks(&[0., 2.5, 8_000.]), ["0", "2.5", "8000"]);
        assert_eq!(short_value(468_437.5), "468.4K");
        assert_eq!(short_value(-2_000_000.), "-2M");
        assert_eq!(short_value(12.), "12");
    }

    #[test]
    fn days_without_a_time_are_told_apart() {
        assert!(is_midnight("2026-09-14"));
        assert!(is_midnight("2026-09-14 00:00:00.000"));
        assert!(!is_midnight("2026-09-14 10:30:00"));
        assert!(!is_midnight("a long category name"));
    }
}
