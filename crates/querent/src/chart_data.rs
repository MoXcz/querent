//! What a chart of a result draws: rows grouped into points and series, with no drawing in it.

use std::collections::HashMap;

use gpui_kit::SharedString;
use sql_db::{ResultSet, Value};

use crate::cell_stats::{group_digits, number};
use crate::column_menu::CellKey;
use crate::results_table::single_line;

/// The palette's size; more series could not be told apart.
pub const MAX_SERIES: usize = 8;
const MAX_CATEGORIES: usize = 100;
/// A chart is at most a couple of thousand pixels wide.
const MAX_POINTS: usize = 1_500;
const MAX_SCATTER_POINTS: usize = 4_000;
const MAX_SLICES: usize = 8;
/// Values looked at to tell what a column holds.
const ROLE_SAMPLE: usize = 200;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChartKind {
    #[default]
    Auto,
    Bar,
    Line,
    Area,
    Scatter,
    Pie,
}

impl ChartKind {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Bar,
        Self::Line,
        Self::Area,
        Self::Scatter,
        Self::Pie,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Bar => "Bar",
            Self::Line => "Line",
            Self::Area => "Area",
            Self::Scatter => "Scatter",
            Self::Pie => "Pie",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aggregate {
    Sum,
    Average,
    Count,
    Min,
    Max,
}

impl Aggregate {
    pub const ALL: [Self; 5] = [Self::Sum, Self::Average, Self::Count, Self::Min, Self::Max];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sum => "Sum",
            Self::Average => "Average",
            Self::Count => "Count",
            Self::Min => "Min",
            Self::Max => "Max",
        }
    }
}

/// What y measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    /// The number of rows.
    Rows,
    Column {
        column: usize,
        aggregate: Aggregate,
    },
}

/// The columns picked for a chart, by index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Encoding {
    pub x: usize,
    pub measure: Measure,
    pub split: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChartSpec {
    pub kind: ChartKind,
    /// `None` picks the columns from what they hold.
    pub encoding: Option<Encoding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnRole {
    Number,
    Time,
    Category,
}

/// How points are placed along x.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XAxis {
    /// Side by side, in order.
    Bands,
    /// At their number.
    Numbers,
    /// At their time; the labels are the points' own.
    Times,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartPoint {
    pub label: SharedString,
    pub position: f64,
    /// One per series; `None` where the result has nothing.
    pub values: Vec<Option<f64>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Slice {
    pub label: SharedString,
    pub value: f64,
    /// Place in the palette; `None` for the slices folded together.
    pub slot: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartData {
    /// Never [`ChartKind::Auto`].
    pub kind: ChartKind,
    pub title: String,
    /// What the chart leaves out or merges.
    pub notices: Vec<String>,
    pub x_axis: XAxis,
    pub series: Vec<SharedString>,
    pub points: Vec<ChartPoint>,
    /// For a pie, in place of `points`.
    pub slices: Vec<Slice>,
}

pub fn column_roles(result: &ResultSet) -> Vec<ColumnRole> {
    (0..result.columns.len())
        .map(|column| {
            let mut sample = result
                .rows
                .iter()
                .filter_map(|row| row.get(column))
                .filter(|value| **value != Value::Null)
                .take(ROLE_SAMPLE)
                .peekable();
            if sample.peek().is_none() {
                return ColumnRole::Category;
            }
            let values: Vec<&Value> = sample.collect();
            if values.iter().all(|value| value.is_numeric()) {
                ColumnRole::Number
            } else if values.iter().all(|value| is_time(value)) {
                ColumnRole::Time
            } else {
                ColumnRole::Category
            }
        })
        .collect()
}

/// SQLite keeps dates as text, so text that reads as a time is one.
fn is_time(value: &Value) -> bool {
    match value {
        Value::Date(_) | Value::Timestamp(_) => true,
        Value::Text(text) => text.len() >= 10 && time_position(text).is_some(),
        Value::Null
        | Value::Bool(_)
        | Value::Int(_)
        | Value::Float(_)
        | Value::Decimal(_)
        | Value::Bytes(_)
        | Value::Time(_) => false,
    }
}

/// The picks to start from when the user changes one part of an automatic chart.
pub fn starting_encoding(result: &ResultSet) -> Option<Encoding> {
    let roles = column_roles(result);
    let x = automatic_x(&roles)?;
    let measure = automatic_columns(result, &roles, x)
        .first()
        .map_or(Measure::Rows, |column| Measure::Column {
            column: *column,
            aggregate: Aggregate::Sum,
        });
    Some(Encoding {
        x,
        measure,
        split: None,
    })
}

/// The first time column, else the first category, else the first column.
fn automatic_x(roles: &[ColumnRole]) -> Option<usize> {
    let first = |role| roles.iter().position(|candidate| *candidate == role);
    first(ColumnRole::Time)
        .or_else(|| first(ColumnRole::Category))
        .or_else(|| (!roles.is_empty()).then_some(0))
}

/// The numeric columns besides `x`; adding ids up means nothing, so they only serve alone.
fn automatic_columns(result: &ResultSet, roles: &[ColumnRole], x: usize) -> Vec<usize> {
    let numeric: Vec<usize> = (0..roles.len())
        .filter(|column| *column != x && roles.get(*column) == Some(&ColumnRole::Number))
        .collect();
    let is_id = |column: &usize| {
        let name = column_name(result, *column).to_lowercase();
        name == "id" || name.ends_with("_id") || name.starts_with("id_")
    };
    let measures: Vec<usize> = numeric
        .iter()
        .copied()
        .filter(|column| !is_id(column))
        .collect();
    if measures.is_empty() {
        numeric
    } else {
        measures
    }
}

fn automatic_measures(result: &ResultSet, roles: &[ColumnRole], x: usize) -> Vec<Measure> {
    let columns = automatic_columns(result, roles, x);
    if columns.is_empty() {
        return vec![Measure::Rows];
    }
    columns
        .into_iter()
        .map(|column| Measure::Column {
            column,
            aggregate: Aggregate::Sum,
        })
        .collect()
}

fn column_name(result: &ResultSet, column: usize) -> &str {
    result
        .columns
        .get(column)
        .map_or("", |column| column.name.as_str())
}

/// Builds the chart of the rows at `order`, or of every row, or says why there is none.
pub fn build(
    result: &ResultSet,
    order: Option<&[usize]>,
    spec: ChartSpec,
) -> Result<ChartData, &'static str> {
    let roles = column_roles(result);
    let rows: Vec<&[Value]> = match order {
        Some(order) => order
            .iter()
            .filter_map(|row| result.rows.get(*row).map(Vec::as_slice))
            .collect(),
        None => result.rows.iter().map(Vec::as_slice).collect(),
    };
    if rows.is_empty() {
        return Err("There are no rows to chart.");
    }
    let (x, measures, split) = if let Some(encoding) = spec.encoding {
        (encoding.x, vec![encoding.measure], encoding.split)
    } else {
        let x = automatic_x(&roles).ok_or("There are no columns to chart.")?;
        (x, automatic_measures(result, &roles, x), None)
    };
    let x_role = roles.get(x).copied().ok_or("The X column is gone.")?;
    let counts_rows = measures == [Measure::Rows];
    let kind = match (spec.kind, x_role) {
        (ChartKind::Auto, ColumnRole::Time) => ChartKind::Line,
        (ChartKind::Auto, ColumnRole::Number) if !counts_rows && split.is_none() => {
            ChartKind::Scatter
        }
        (ChartKind::Auto, ColumnRole::Number | ColumnRole::Category) => ChartKind::Bar,
        (kind, _) => kind,
    };
    let request = Request {
        result,
        rows,
        x,
        x_role,
        // A pie has one ring, so it takes the first measure and no split.
        split: split.filter(|_| kind != ChartKind::Pie),
        measures: if kind == ChartKind::Pie {
            measures.into_iter().take(1).collect()
        } else {
            measures
        },
        kind,
    };
    let mut data = if kind == ChartKind::Scatter {
        request.scatter()?
    } else {
        request.grouped()?
    };
    if result.truncated {
        data.notices
            .insert(0, "Loaded rows only: the result was cut".to_owned());
    }
    Ok(data)
}

struct Request<'a> {
    result: &'a ResultSet,
    rows: Vec<&'a [Value]>,
    x: usize,
    x_role: ColumnRole,
    measures: Vec<Measure>,
    split: Option<usize>,
    kind: ChartKind,
}

#[derive(Debug, Clone, Copy, Default)]
struct Group {
    count: usize,
    sum: f64,
    min: f64,
    max: f64,
}

impl Group {
    fn add(&mut self, value: f64) {
        if self.count == 0 {
            (self.min, self.max) = (value, value);
        }
        self.count += 1;
        self.sum += value;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
    }

    fn value(self, measure: Measure) -> f64 {
        let count = as_f64(self.count);
        match measure {
            Measure::Rows
            | Measure::Column {
                aggregate: Aggregate::Count,
                ..
            } => count,
            Measure::Column { aggregate, .. } => match aggregate {
                Aggregate::Sum | Aggregate::Count => self.sum,
                Aggregate::Average => self.sum / count,
                Aggregate::Min => self.min,
                Aggregate::Max => self.max,
            },
        }
    }
}

/// A band along x while it is being filled, one group per series.
struct Band<'a> {
    x: &'a Value,
    groups: HashMap<usize, Group>,
}

/// Names for the values of a column, in the order they first appear.
#[derive(Default)]
struct Names {
    places: HashMap<CellKey, usize>,
    labels: Vec<SharedString>,
}

impl Names {
    fn place(&mut self, value: &Value) -> usize {
        let next = self.labels.len();
        let place = *self.places.entry(CellKey::from(value)).or_insert(next);
        if place == next {
            self.labels.push(label_of(value));
        }
        place
    }
}

/// A row of a scatter chart, before its values are spread over the series.
struct Dot {
    label: SharedString,
    position: f64,
    /// One per measured column.
    values: Vec<Option<f64>>,
    /// The series its split value belongs to.
    split_place: usize,
}

impl Dot {
    fn values_by_split(&self, series_count: usize) -> Vec<Option<f64>> {
        let value = self.values.first().copied().flatten();
        (0..series_count)
            .map(|index| value.filter(|_| index == self.split_place))
            .collect()
    }
}

impl Request<'_> {
    fn name(&self, column: usize) -> &str {
        column_name(self.result, column)
    }

    fn measure_name(&self, measure: Measure, combined: bool) -> String {
        match measure {
            Measure::Rows => "Rows".to_owned(),
            Measure::Column { column, aggregate } if combined || aggregate != Aggregate::Sum => {
                format!("{} of {}", aggregate.label(), self.name(column))
            }
            Measure::Column { column, .. } => self.name(column).to_owned(),
        }
    }

    fn title(&self, combined: bool) -> String {
        const MAX_NAMED: usize = 3;
        let mut names: Vec<String> = self
            .measures
            .iter()
            .take(MAX_NAMED)
            .map(|measure| self.measure_name(*measure, combined))
            .collect();
        if self.measures.len() > MAX_NAMED {
            names.push(format!("{} more", self.measures.len() - MAX_NAMED));
        }
        let split = self
            .split
            .map(|split| format!(" and {}", self.name(split)))
            .unwrap_or_default();
        format!("{} by {}{split}", names.join(", "), self.name(self.x))
    }

    fn is_ordered(&self) -> bool {
        self.x_role != ColumnRole::Category
    }

    fn grouped(&self) -> Result<ChartData, &'static str> {
        let mut bands: Vec<Band> = Vec::new();
        let mut places: HashMap<CellKey, usize> = HashMap::new();
        let mut series = Names::default();
        let mut skipped = 0_usize;
        let mut combined = false;
        for row in &self.rows {
            let Some(x) = row.get(self.x) else { continue };
            if self.is_ordered() && *x == Value::Null {
                skipped += 1;
                continue;
            }
            let place = *places.entry(CellKey::from(x)).or_insert_with(|| {
                bands.push(Band {
                    x,
                    groups: HashMap::new(),
                });
                bands.len() - 1
            });
            let Some(band) = bands.get_mut(place) else {
                continue;
            };
            let split = self
                .split
                .and_then(|split| row.get(split))
                .map(|value| series.place(value));
            for (index, measure) in self.measures.iter().enumerate() {
                let value = match measure {
                    Measure::Rows => Some(1.),
                    Measure::Column {
                        column,
                        aggregate: Aggregate::Count,
                    } => row
                        .get(*column)
                        .filter(|value| **value != Value::Null)
                        .map(|_| 1.),
                    Measure::Column { column, .. } => row
                        .get(*column)
                        .and_then(number)
                        .filter(|value| value.is_finite()),
                };
                if let Some(value) = value {
                    let group = band.groups.entry(split.unwrap_or(index)).or_default();
                    combined |= group.count > 0;
                    group.add(value);
                }
            }
        }
        if bands.iter().all(|band| band.groups.is_empty()) {
            return Err("The Y column has no numbers to chart.");
        }
        if self.is_ordered() {
            bands.sort_by(|left, right| left.x.compare(right.x));
        }
        let labels = if self.split.is_some() {
            series.labels
        } else {
            self.measures
                .iter()
                .map(|measure| self.measure_name(*measure, combined).into())
                .collect()
        };
        let measure_of = |place: usize| {
            let index = if self.split.is_some() { 0 } else { place };
            self.measures.get(index).copied().unwrap_or(Measure::Rows)
        };
        let points = bands
            .iter()
            .enumerate()
            .map(|(index, band)| ChartPoint {
                label: label_of(band.x),
                position: as_f64(index),
                values: (0..labels.len())
                    .map(|place| {
                        band.groups
                            .get(&place)
                            .map(|group| group.value(measure_of(place)))
                    })
                    .collect(),
            })
            .collect();
        let mut data = ChartData {
            kind: self.kind,
            title: self.title(combined),
            notices: self.skipped_notice(skipped).into_iter().collect(),
            x_axis: XAxis::Bands,
            series: labels,
            points,
            slices: Vec::new(),
        };
        if self.kind == ChartKind::Pie {
            to_slices(&mut data)?;
            return Ok(data);
        }
        keep_largest_series(&mut data);
        self.limit_points(&mut data);
        if self.kind != ChartKind::Bar {
            self.place_points(&mut data);
        }
        Ok(data)
    }

    fn skipped_notice(&self, skipped: usize) -> Option<String> {
        (skipped > 0).then(|| {
            format!(
                "{} rows without {} left out",
                group_digits(&skipped.to_string()),
                self.name(self.x)
            )
        })
    }

    fn limit_points(&self, data: &mut ChartData) {
        let total = data.points.len();
        let shown_total = group_digits(&total.to_string());
        if self.is_ordered() && self.kind != ChartKind::Bar {
            if total > MAX_POINTS {
                let size = total.div_ceil(MAX_POINTS);
                data.points = data.points.chunks(size).filter_map(averaged).collect();
                data.notices
                    .push(format!("Each point averages {size} of {shown_total}"));
            }
        } else if total > MAX_CATEGORIES {
            if self.is_ordered() {
                data.points.truncate(MAX_CATEGORIES);
                data.notices
                    .push(format!("The first {MAX_CATEGORIES} of {shown_total}"));
            } else {
                keep_largest_points(&mut data.points);
                data.notices
                    .push(format!("The largest {MAX_CATEGORIES} of {shown_total}"));
            }
        }
    }

    /// Places points at their number or time when every one has it.
    fn place_points(&self, data: &mut ChartData) {
        let positions: Option<Vec<f64>> = match self.x_role {
            ColumnRole::Category => None,
            ColumnRole::Number => data
                .points
                .iter()
                .map(|point| point.label.parse().ok())
                .collect(),
            ColumnRole::Time => data
                .points
                .iter()
                .map(|point| time_position(&point.label))
                .collect(),
        };
        let Some(positions) = positions else { return };
        for (point, position) in data.points.iter_mut().zip(positions) {
            point.position = position;
        }
        data.x_axis = if self.x_role == ColumnRole::Number {
            XAxis::Numbers
        } else {
            XAxis::Times
        };
    }

    /// One point per row, so nothing is added up.
    fn scatter(&self) -> Result<ChartData, &'static str> {
        let columns: Vec<usize> = self
            .measures
            .iter()
            .filter_map(|measure| match measure {
                Measure::Rows => None,
                Measure::Column { column, .. } => Some(*column),
            })
            .collect();
        if columns.is_empty() {
            return Err("A scatter chart needs a numeric Y column.");
        }
        let mut series = Names::default();
        let mut categories = Names::default();
        let mut skipped = 0_usize;
        let mut dots: Vec<Dot> = Vec::new();
        for row in &self.rows {
            let Some(x) = row.get(self.x) else { continue };
            let position = match self.x_role {
                ColumnRole::Number => number(x).filter(|position| position.is_finite()),
                ColumnRole::Time => time_position(&x.to_string()),
                ColumnRole::Category => Some(as_f64(categories.place(x))),
            };
            let values: Vec<Option<f64>> = columns
                .iter()
                .map(|column| {
                    row.get(*column)
                        .and_then(number)
                        .filter(|value| value.is_finite())
                })
                .collect();
            let Some(position) = position.filter(|_| values.iter().any(Option::is_some)) else {
                skipped += 1;
                continue;
            };
            let split_place = self
                .split
                .and_then(|split| row.get(split))
                .map_or(0, |value| series.place(value));
            dots.push(Dot {
                label: label_of(x),
                position,
                values,
                split_place,
            });
        }
        if dots.is_empty() {
            return Err("No row has both an X and a numeric Y.");
        }
        let labels = if self.split.is_some() {
            series.labels
        } else {
            columns
                .iter()
                .map(|column| SharedString::from(self.name(*column).to_owned()))
                .collect()
        };
        let total = dots.len();
        let step = total.div_ceil(MAX_SCATTER_POINTS);
        let points = dots
            .into_iter()
            .step_by(step)
            .map(|dot| ChartPoint {
                values: if self.split.is_some() {
                    dot.values_by_split(labels.len())
                } else {
                    dot.values
                },
                label: dot.label,
                position: dot.position,
            })
            .collect();
        let mut data = ChartData {
            kind: ChartKind::Scatter,
            title: self.scatter_title(),
            notices: Vec::new(),
            x_axis: match self.x_role {
                ColumnRole::Number => XAxis::Numbers,
                ColumnRole::Time => XAxis::Times,
                ColumnRole::Category => XAxis::Bands,
            },
            series: labels,
            points,
            slices: Vec::new(),
        };
        if skipped > 0 {
            data.notices.push(format!(
                "{} rows without both values left out",
                group_digits(&skipped.to_string())
            ));
        }
        if step > 1 {
            data.notices.push(format!(
                "One of every {step} of {} rows",
                group_digits(&total.to_string())
            ));
        }
        keep_largest_series(&mut data);
        Ok(data)
    }

    fn scatter_title(&self) -> String {
        let names: Vec<&str> = self
            .measures
            .iter()
            .filter_map(|measure| match measure {
                Measure::Rows => None,
                Measure::Column { column, .. } => Some(self.name(*column)),
            })
            .collect();
        format!("{} by {}", names.join(", "), self.name(self.x))
    }
}

fn label_of(value: &Value) -> SharedString {
    let text = value.to_string();
    if text.is_empty() {
        "(empty)".into()
    } else {
        single_line(&text)
    }
}

#[expect(clippy::cast_precision_loss, reason = "counts are far below 2^52")]
fn as_f64(count: usize) -> f64 {
    count as f64
}

fn magnitude(values: &[Option<f64>]) -> f64 {
    values.iter().flatten().map(|value| value.abs()).sum()
}

fn keep_largest_series(data: &mut ChartData) {
    let total = data.series.len();
    if total <= MAX_SERIES {
        return;
    }
    let size = |series: usize| -> f64 {
        data.points
            .iter()
            .filter_map(|point| point.values.get(series).copied().flatten())
            .map(f64::abs)
            .sum()
    };
    let mut largest: Vec<usize> = (0..total).collect();
    largest.sort_by(|left, right| size(*right).total_cmp(&size(*left)));
    largest.truncate(MAX_SERIES);
    largest.sort_unstable();
    let kept = |values: &[Option<f64>]| -> Vec<Option<f64>> {
        largest
            .iter()
            .map(|series| values.get(*series).copied().flatten())
            .collect()
    };
    for point in &mut data.points {
        point.values = kept(&point.values);
    }
    data.series = largest
        .iter()
        .filter_map(|series| data.series.get(*series).cloned())
        .collect();
    data.points
        .retain(|point| point.values.iter().any(Option::is_some));
    data.notices
        .push(format!("The largest {MAX_SERIES} of {total} series"));
}

/// Keeps the largest points, in the order they were in.
fn keep_largest_points(points: &mut Vec<ChartPoint>) {
    let mut sizes: Vec<f64> = points
        .iter()
        .map(|point| magnitude(&point.values))
        .collect();
    sizes.sort_by(|left, right| right.total_cmp(left));
    let smallest_kept = sizes.get(MAX_CATEGORIES - 1).copied().unwrap_or(0.);
    let mut room = MAX_CATEGORIES;
    points.retain(|point| {
        let keeps = room > 0 && magnitude(&point.values) >= smallest_kept;
        room -= usize::from(keeps);
        keeps
    });
}

/// One point in the place of several neighbors.
fn averaged(points: &[ChartPoint]) -> Option<ChartPoint> {
    let first = points.first()?;
    let values = (0..first.values.len())
        .map(|series| {
            let present: Vec<f64> = points
                .iter()
                .filter_map(|point| point.values.get(series).copied().flatten())
                .collect();
            (!present.is_empty()).then(|| present.iter().sum::<f64>() / as_f64(present.len()))
        })
        .collect();
    Some(ChartPoint {
        label: first.label.clone(),
        position: first.position,
        values,
    })
}

/// Largest first, the smallest folded into "Other". Zero and below are no share of a whole.
fn to_slices(data: &mut ChartData) -> Result<(), &'static str> {
    let mut slices: Vec<(SharedString, f64)> = data
        .points
        .iter()
        .filter_map(|point| {
            let value = point.values.first().copied().flatten()?;
            (value > 0.).then(|| (point.label.clone(), value))
        })
        .collect();
    let dropped = data.points.len() - slices.len();
    if slices.is_empty() {
        return Err("A pie needs values above zero.");
    }
    slices.sort_by(|left, right| right.1.total_cmp(&left.1));
    let folded = if slices.len() > MAX_SLICES {
        slices.split_off(MAX_SLICES - 1)
    } else {
        Vec::new()
    };
    data.slices = slices
        .into_iter()
        .enumerate()
        .map(|(slot, (label, value))| Slice {
            label,
            value,
            slot: Some(slot),
        })
        .collect();
    if !folded.is_empty() {
        data.slices.push(Slice {
            label: format!("Other ({})", folded.len()).into(),
            value: folded.iter().map(|(_, value)| value).sum(),
            slot: None,
        });
    }
    if dropped > 0 {
        data.notices
            .push(format!("{dropped} without a value above zero left out"));
    }
    data.points.clear();
    Ok(())
}

/// Seconds since 1970 for `YYYY-MM-DD`, with or without a time; a time zone is not applied.
fn time_position(text: &str) -> Option<f64> {
    let (date, time) = match text.get(10..) {
        Some(rest) => (text.get(..10)?, rest.trim_start_matches(['T', ' '])),
        None => (text, ""),
    };
    let mut parts = date.splitn(3, '-').map(str::parse::<i64>);
    let (year, month, day) = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut seconds = 0.;
    for (part, unit) in time.splitn(3, ':').zip([3600., 60., 1.]) {
        let digits: String = part
            .chars()
            .take_while(|character| character.is_ascii_digit() || *character == '.')
            .collect();
        if !digits.is_empty() {
            seconds += digits.parse::<f64>().ok()? * unit;
        }
    }
    #[expect(clippy::cast_precision_loss, reason = "days are far below 2^52")]
    let days = days_from_civil(year, month, day) as f64;
    Some(days * 86_400. + seconds)
}

/// Howard Hinnant's `days_from_civil`.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(names: &[&str], rows: Vec<Vec<Value>>) -> ResultSet {
        let columns = names
            .iter()
            .map(|name| sql_db::Column {
                name: (*name).to_owned(),
                type_name: String::new(),
            })
            .collect();
        ResultSet::new(columns, rows)
    }

    fn text(text: &str) -> Value {
        Value::Text(text.to_owned())
    }

    fn date(text: &str) -> Value {
        Value::Date(text.to_owned())
    }

    fn orders() -> ResultSet {
        result(
            &["order_id", "day", "channel", "amount"],
            vec![
                vec![
                    Value::Int(1),
                    date("2026-09-02"),
                    text("web"),
                    Value::Decimal("10.5".to_owned()),
                ],
                vec![
                    Value::Int(2),
                    date("2026-09-01"),
                    text("app"),
                    Value::Int(4),
                ],
                vec![Value::Int(3), date("2026-09-02"), text("app"), Value::Null],
                vec![
                    Value::Int(4),
                    date("2026-09-02"),
                    text("web"),
                    Value::Int(2),
                ],
            ],
        )
    }

    fn shown(data: &ChartData) -> Vec<(String, Vec<Option<f64>>)> {
        data.points
            .iter()
            .map(|point| (point.label.to_string(), point.values.clone()))
            .collect()
    }

    #[test]
    fn an_automatic_chart_follows_the_columns() {
        let data = build(&orders(), None, ChartSpec::default()).unwrap();
        assert_eq!((data.kind, data.x_axis), (ChartKind::Line, XAxis::Times));
        // Ids are not measures, and days come in order.
        assert_eq!(data.title, "Sum of amount by day");
        assert_eq!(
            shown(&data),
            [
                ("2026-09-01".to_owned(), vec![Some(4.)]),
                ("2026-09-02".to_owned(), vec![Some(12.5)])
            ]
        );
        assert!((data.points[1].position - data.points[0].position - 86_400.).abs() < 1e-6);
        let words = result(&["word"], vec![vec![text("a")], vec![text("a")]]);
        let data = build(&words, None, ChartSpec::default()).unwrap();
        assert_eq!(
            (data.kind, data.title.as_str()),
            (ChartKind::Bar, "Rows by word")
        );
        assert_eq!(shown(&data), [("a".to_owned(), vec![Some(2.)])]);
        assert!(build(&result(&["a"], Vec::new()), None, ChartSpec::default()).is_err());
    }

    #[test]
    fn picks_group_and_split() {
        let spec = |aggregate| ChartSpec {
            kind: ChartKind::Bar,
            encoding: Some(Encoding {
                x: 1,
                measure: Measure::Column {
                    column: 3,
                    aggregate,
                },
                split: Some(2),
            }),
        };
        let data = build(&orders(), None, spec(Aggregate::Average)).unwrap();
        assert_eq!(data.series, ["web", "app"]);
        assert_eq!(data.title, "Average of amount by day and channel");
        assert_eq!(
            shown(&data),
            [
                ("2026-09-01".to_owned(), vec![None, Some(4.)]),
                ("2026-09-02".to_owned(), vec![Some(6.25), None])
            ]
        );
        // Count is of the values that are there.
        let data = build(&orders(), None, spec(Aggregate::Count)).unwrap();
        assert_eq!(data.points[1].values, [Some(2.), None]);
        // Only the rows the grid shows.
        let data = build(&orders(), Some(&[0]), spec(Aggregate::Max)).unwrap();
        assert_eq!(shown(&data), [("2026-09-02".to_owned(), vec![Some(10.5)])]);
    }

    #[test]
    fn a_scatter_adds_nothing_up() {
        let points = result(
            &["x", "y"],
            vec![
                vec![Value::Float(1.5), Value::Int(3)],
                vec![Value::Float(1.5), Value::Int(4)],
                vec![Value::Null, Value::Int(9)],
            ],
        );
        let data = build(&points, None, ChartSpec::default()).unwrap();
        assert_eq!(
            (data.kind, data.x_axis),
            (ChartKind::Scatter, XAxis::Numbers)
        );
        assert_eq!(data.points.len(), 2);
        assert_eq!(data.notices, ["1 rows without both values left out"]);
        let spec = ChartSpec {
            kind: ChartKind::Scatter,
            encoding: Some(Encoding {
                x: 0,
                measure: Measure::Rows,
                split: None,
            }),
        };
        assert!(build(&points, None, spec).is_err());
    }

    #[test]
    fn a_pie_folds_the_smallest_and_drops_what_is_no_share() {
        let rows = (1..=10)
            .map(|index| vec![text(&format!("c{index}")), Value::Int(index)])
            .chain([vec![text("negative"), Value::Int(-5)]])
            .collect();
        let spec = ChartSpec {
            kind: ChartKind::Pie,
            encoding: None,
        };
        let data = build(&result(&["c", "n"], rows), None, spec).unwrap();
        assert_eq!(data.slices.len(), MAX_SLICES);
        assert_eq!(data.slices[0].label, "c10");
        assert_eq!(data.slices[7].label, "Other (3)");
        assert!((data.slices[7].value - 6.).abs() < f64::EPSILON);
        assert_eq!(data.notices, ["1 without a value above zero left out"]);
    }

    #[test]
    fn too_much_to_draw_is_cut_and_said() {
        let rows = (0..300)
            .map(|index| vec![text(&format!("c{index}")), Value::Int(index)])
            .collect();
        let data = build(&result(&["c", "n"], rows), None, ChartSpec::default()).unwrap();
        assert_eq!(data.points.len(), MAX_CATEGORIES);
        assert_eq!(data.points[0].label, "c200");
        assert_eq!(data.notices, ["The largest 100 of 300"]);
        let rows = (0..4_000)
            .map(|index| vec![Value::Int(index), Value::Int(index)])
            .collect();
        let spec = ChartSpec {
            kind: ChartKind::Line,
            encoding: None,
        };
        let data = build(&result(&["n", "v"], rows), None, spec).unwrap();
        assert!(data.points.len() <= MAX_POINTS);
        assert_eq!(data.points[0].values, [Some(1.)]);
        let rows = (0..12)
            .map(|index| vec![text("x"), text(&format!("s{index}")), Value::Int(index)])
            .collect();
        let spec = ChartSpec {
            kind: ChartKind::Bar,
            encoding: Some(Encoding {
                x: 0,
                measure: Measure::Column {
                    column: 2,
                    aggregate: Aggregate::Sum,
                },
                split: Some(1),
            }),
        };
        let data = build(&result(&["x", "s", "n"], rows), None, spec).unwrap();
        assert_eq!(data.series.len(), MAX_SERIES);
        assert_eq!(data.series[0], "s4");
    }

    #[test]
    fn text_that_reads_as_a_time_is_one() {
        let roles = |value: Value| column_roles(&result(&["a"], vec![vec![value]]));
        assert_eq!(roles(text("2026-09-01")), [ColumnRole::Time]);
        assert_eq!(roles(text("2026-09-01 10:00")), [ColumnRole::Time]);
        assert_eq!(roles(text("2026-09")), [ColumnRole::Category]);
        assert_eq!(roles(text("555-12-3400")), [ColumnRole::Category]);
        assert_eq!(roles(Value::Null), [ColumnRole::Category]);
    }

    #[test]
    fn reads_times() {
        assert_eq!(time_position("1970-01-01"), Some(0.));
        assert_eq!(time_position("1970-01-02 00:01:01.5"), Some(86_461.5));
        assert_eq!(time_position("2000-03-01T00:00:00Z"), Some(951_868_800.));
        assert_eq!(time_position("2026-13-01"), None);
        assert_eq!(time_position("soon"), None);
    }
}
