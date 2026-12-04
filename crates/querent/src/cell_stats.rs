//! What the selected grid cells add up to, and a selected column's statistics.

use std::collections::{HashMap, HashSet};

use gpui_kit::SharedString;
use sql_db::{ColumnProfile, Profile, ResultSet, Value};

use crate::column_menu::CellKey;
use crate::results_table::{SelectedCells, single_line};

/// Characters of one value among a column's statistics.
const MAX_VALUE_CHARACTERS: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionStats {
    /// One line: count, sum and average.
    Cells(SharedString),
    Column(ColumnStats),
}

/// A column described as pandas' `describe` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnStats {
    pub title: SharedString,
    pub entries: Vec<(&'static str, SharedString)>,
    /// They cover the loaded rows only; the server has more.
    pub truncated: bool,
}

pub fn summarize(cells: &SelectedCells) -> SelectionStats {
    match &cells.whole_column {
        Some(name) => SelectionStats::Column(ColumnStats {
            title: name.clone(),
            entries: describe(cells.values()),
            truncated: cells.truncated(),
        }),
        None => SelectionStats::Cells(add_up(cells.values()).into()),
    }
}

/// "Count 3 · Sum 1,234.50 · Avg 411.5". NULLs are not counted, and the sum
/// and average cover only the numbers.
fn add_up<'a>(values: impl Iterator<Item = &'a Value>) -> String {
    let mut count = 0_usize;
    let mut numbers = 0_usize;
    let mut sum = Sum::default();
    for value in values.filter(|value| **value != Value::Null) {
        count += 1;
        numbers += usize::from(sum.add(value));
    }
    let count = format!("Count {}", grouped(count));
    if numbers == 0 {
        return count;
    }
    format!(
        "{count} · Sum {} · Avg {}",
        group_digits(&sum.to_string()),
        group_digits(&rounded(sum.as_f64() / as_f64(numbers)))
    )
}

/// The usual numbers for a column of numbers; otherwise its most common value and its range.
fn describe<'a>(values: impl Iterator<Item = &'a Value>) -> Vec<(&'static str, SharedString)> {
    let mut present: Vec<&Value> = Vec::new();
    let mut nulls = 0_usize;
    for value in values {
        if *value == Value::Null {
            nulls += 1;
        } else {
            present.push(value);
        }
    }
    let mut frequencies: HashMap<CellKey, (usize, &Value)> = HashMap::new();
    for value in &present {
        frequencies
            .entry(CellKey::from(*value))
            .or_insert((0, value))
            .0 += 1;
    }
    let mut entries = vec![
        ("Count", grouped(present.len()).into()),
        ("Nulls", grouped(nulls).into()),
        ("Distinct", grouped(frequencies.len()).into()),
    ];
    let (Some(min), Some(max)) = (
        present.iter().min_by(|left, right| left.compare(right)),
        present.iter().max_by(|left, right| left.compare(right)),
    ) else {
        return entries;
    };

    let mut sum = Sum::default();
    let all_numbers = present.iter().all(|value| sum.add(value));
    if !all_numbers {
        // Ties go to the smaller value, so the answer does not depend on hashing.
        let top = frequencies
            .values()
            .max_by(|left, right| left.0.cmp(&right.0).then_with(|| right.1.compare(left.1)));
        if let Some((frequency, value)) = top {
            entries.push(("Top", shortened(value)));
            entries.push(("Freq", grouped(*frequency).into()));
        }
        entries.push(("Min", shortened(min)));
        entries.push(("Max", shortened(max)));
        return entries;
    }

    let mut numbers: Vec<f64> = present.iter().filter_map(|value| number(value)).collect();
    numbers.sort_by(f64::total_cmp);
    let shown = |number: f64| SharedString::from(group_digits(&rounded(number)));
    let exact = |value: &Value| SharedString::from(group_digits(&value.to_string()));
    entries.push(("Sum", group_digits(&sum.to_string()).into()));
    entries.push(("Avg", shown(sum.as_f64() / as_f64(numbers.len()))));
    entries.extend(standard_deviation(&numbers).map(|deviation| ("Std", shown(deviation))));
    entries.push(("Min", exact(min)));
    for (label, share) in [("25%", 0.25), ("50%", 0.5), ("75%", 0.75)] {
        entries.extend(quantile(&numbers, share).map(|value| (label, shown(value))));
    }
    entries.push(("Max", exact(max)));
    entries
}

pub fn shortened(value: &Value) -> SharedString {
    let text = single_line(&value.to_string());
    match text.char_indices().nth(MAX_VALUE_CHARACTERS) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or(&text)).into(),
        None => text,
    }
}

pub fn number(value: &Value) -> Option<f64> {
    match value {
        #[expect(clippy::cast_precision_loss, reason = "statistics are shown rounded")]
        Value::Int(number) => Some(*number as f64),
        Value::Float(number) => Some(*number),
        Value::Decimal(text) => text.parse().ok(),
        Value::Null
        | Value::Bool(_)
        | Value::Text(_)
        | Value::Bytes(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Timestamp(_) => None,
    }
}

/// Each column of the loaded rows as a server profile reports it, so one view shows both.
pub fn profile_rows(result: &ResultSet) -> Profile {
    let columns = result
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let present: Vec<&Value> = result
                .rows
                .iter()
                .filter_map(|row| row.get(index))
                .filter(|value| **value != Value::Null)
                .collect();
            let distinct: HashSet<CellKey> =
                present.iter().map(|value| CellKey::from(*value)).collect();
            let numbers: Option<Vec<f64>> = present.iter().map(|value| number(value)).collect();
            let quartiles =
                numbers
                    .filter(|numbers| !numbers.is_empty())
                    .and_then(|mut numbers| {
                        numbers.sort_by(f64::total_cmp);
                        Some([
                            quantile(&numbers, 0.25)?,
                            quantile(&numbers, 0.5)?,
                            quantile(&numbers, 0.75)?,
                        ])
                    });
            ColumnProfile {
                name: column.name.clone(),
                type_name: column.type_name.clone(),
                count: as_u64(present.len()),
                nulls: as_u64(result.rows.len() - present.len()),
                distinct: Some(as_u64(distinct.len())),
                min: present
                    .iter()
                    .min_by(|left, right| left.compare(right))
                    .map(|value| (*value).clone()),
                max: present
                    .iter()
                    .max_by(|left, right| left.compare(right))
                    .map(|value| (*value).clone()),
                quartiles,
            }
        })
        .collect();
    Profile {
        rows: as_u64(result.rows.len()),
        columns,
    }
}

/// Per column, how many numbers fall in each of `bins` equal ranges from its
/// smallest to its largest; `None` for a column that is not all numbers or
/// holds one value.
pub fn distributions(result: &ResultSet, bins: usize) -> Vec<Option<Vec<usize>>> {
    (0..result.columns.len())
        .map(|index| {
            let numbers: Option<Vec<f64>> = result
                .rows
                .iter()
                .filter_map(|row| row.get(index))
                .filter(|value| **value != Value::Null)
                .map(number)
                .collect();
            let numbers: Vec<f64> = numbers?.into_iter().filter(|n| n.is_finite()).collect();
            let low = numbers.iter().copied().reduce(f64::min)?;
            let high = numbers.iter().copied().reduce(f64::max)?;
            if high <= low || bins == 0 {
                return None;
            }
            let mut counts = vec![0_usize; bins];
            let width = (high - low) / as_f64(bins);
            for number in numbers {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped to the bins"
                )]
                let bin = (((number - low) / width).floor().max(0.) as usize).min(bins - 1);
                if let Some(count) = counts.get_mut(bin) {
                    *count += 1;
                }
            }
            Some(counts)
        })
        .collect()
}

fn as_u64(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX)
}

/// The sample deviation (n - 1), as pandas and SQL's `STDEV`; `None` for fewer than two.
fn standard_deviation(numbers: &[f64]) -> Option<f64> {
    let mut mean = 0.;
    let mut squares = 0.;
    for (index, number) in numbers.iter().enumerate() {
        let from_old_mean = number - mean;
        mean += from_old_mean / as_f64(index + 1);
        squares += from_old_mean * (number - mean);
    }
    (numbers.len() > 1).then(|| (squares / as_f64(numbers.len() - 1)).sqrt())
}

/// Between the two nearest of the sorted numbers, in proportion, as pandas does.
fn quantile(sorted: &[f64], share: f64) -> Option<f64> {
    let position = as_f64(sorted.len().checked_sub(1)?) * share;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "between 0 and the last index"
    )]
    let below = position.floor() as usize;
    let low = *sorted.get(below)?;
    let high = sorted.get(below + 1).copied().unwrap_or(low);
    Some(low + (high - low) * position.fract())
}

#[expect(clippy::cast_precision_loss, reason = "row counts are far below 2^52")]
fn as_f64(count: usize) -> f64 {
    count as f64
}

fn grouped(count: usize) -> String {
    group_digits(&count.to_string())
}

/// A running sum, exact for integers and decimals until it meets a float or overflows.
#[derive(Debug, Clone, Copy)]
enum Sum {
    /// `units` × 10^-`scale`.
    Exact {
        units: i128,
        scale: u32,
    },
    Float(f64),
}

impl Default for Sum {
    fn default() -> Self {
        Self::Exact { units: 0, scale: 0 }
    }
}

impl Sum {
    /// False when `value` is not a number.
    fn add(&mut self, value: &Value) -> bool {
        let added = match value {
            Value::Int(number) => Self::Exact {
                units: i128::from(*number),
                scale: 0,
            },
            Value::Float(number) => Self::Float(*number),
            Value::Decimal(text) => match parse_decimal(text) {
                Some((units, scale)) => Self::Exact { units, scale },
                None => match text.parse() {
                    Ok(number) => Self::Float(number),
                    Err(_) => return false,
                },
            },
            Value::Null
            | Value::Bool(_)
            | Value::Text(_)
            | Value::Bytes(_)
            | Value::Date(_)
            | Value::Time(_)
            | Value::Timestamp(_) => return false,
        };
        *self = self
            .exact_sum(added)
            .unwrap_or_else(|| Self::Float(self.as_f64() + added.as_f64()));
        true
    }

    fn exact_sum(self, other: Self) -> Option<Self> {
        let (
            Self::Exact { units, scale },
            Self::Exact {
                units: other_units,
                scale: other_scale,
            },
        ) = (self, other)
        else {
            return None;
        };
        let common = scale.max(other_scale);
        let at_common = |units: i128, scale: u32| {
            10_i128
                .checked_pow(common - scale)
                .and_then(|factor| units.checked_mul(factor))
        };
        let units = at_common(units, scale)?.checked_add(at_common(other_units, other_scale)?)?;
        Some(Self::Exact {
            units,
            scale: common,
        })
    }

    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        reason = "only for averages and sums that are no longer exact"
    )]
    fn as_f64(self) -> f64 {
        match self {
            Self::Exact { units, scale } => units as f64 / 10_f64.powi(scale as i32),
            Self::Float(number) => number,
        }
    }
}

impl std::fmt::Display for Sum {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Exact { units, scale: 0 } => write!(formatter, "{units}"),
            Self::Exact { units, scale } => {
                let sign = if units < 0 { "-" } else { "" };
                let width = scale as usize + 1;
                let digits = format!("{:0>width$}", units.unsigned_abs());
                let (whole, fraction) = digits.split_at(digits.len() - scale as usize);
                write!(formatter, "{sign}{whole}.{fraction}")
            }
            Self::Float(number) => formatter.write_str(&rounded(number)),
        }
    }
}

/// The digits of a plain decimal as an integer, and how many follow the point.
fn parse_decimal(text: &str) -> Option<(i128, u32)> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let units = format!("{whole}{fraction}").parse().ok()?;
    Some((units, u32::try_from(fraction.len()).ok()?))
}

/// Up to four decimals, or scientific notation when that would hide the value.
pub fn rounded(number: f64) -> String {
    let magnitude = number.abs();
    if number != 0. && number.is_finite() && !(1e-4..1e15).contains(&magnitude) {
        return format!("{number:.4e}");
    }
    let text = format!("{number:.4}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// "1234567.5" as "1,234,567.5"; text that is not a plain number is unchanged.
pub fn group_digits(number: &str) -> String {
    let (sign, unsigned) = match number.strip_prefix('-') {
        Some(unsigned) => ("-", unsigned),
        None => ("", number),
    };
    let (whole, fraction) = match unsigned.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (unsigned, None),
    };
    if !whole.bytes().all(|byte| byte.is_ascii_digit()) {
        return number.to_owned();
    }
    let mut grouped = sign.to_owned();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    if let Some(fraction) = fraction {
        grouped.push('.');
        grouped.push_str(fraction);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spreads_numbers_over_equal_ranges() {
        let column = |name: &str| sql_db::Column {
            name: name.to_owned(),
            type_name: String::new(),
        };
        let rows = [0, 1, 2, 9, 10]
            .into_iter()
            .map(|number| vec![Value::Int(number), Value::Text("a".into()), Value::Int(3)])
            .collect();
        let result = ResultSet::new(vec![column("n"), column("t"), column("same")], rows);
        assert_eq!(distributions(&result, 2), [Some(vec![3, 2]), None, None]);
    }

    #[test]
    fn profiles_loaded_rows_like_the_server() {
        let column = |name: &str| sql_db::Column {
            name: name.to_owned(),
            type_name: String::new(),
        };
        let text = |text: &str| Value::Text(text.to_owned());
        let result = ResultSet::new(
            vec![column("n"), column("label")],
            vec![
                vec![Value::Int(1), text("a")],
                vec![Value::Int(2), text("b")],
                vec![Value::Int(3), text("b")],
                vec![Value::Int(4), Value::Null],
                vec![Value::Null, text("c")],
            ],
        );
        let profile = profile_rows(&result);
        assert_eq!(profile.rows, 5);
        let [n, label] = profile.columns.as_slice() else {
            panic!("two columns");
        };
        assert_eq!((n.count, n.nulls, n.distinct), (4, 1, Some(4)));
        assert_eq!(n.quartiles, Some([1.75, 2.5, 3.25]));
        assert_eq!(
            (&n.min, &n.max),
            (&Some(Value::Int(1)), &Some(Value::Int(4)))
        );
        assert_eq!((label.distinct, label.quartiles), (Some(3), None));
        assert_eq!(label.max, Some(text("c")));
    }

    fn text(entries: &[(&'static str, SharedString)]) -> String {
        entries
            .iter()
            .map(|(label, value)| format!("{label} {value}"))
            .collect::<Vec<_>>()
            .join(" | ")
    }

    #[test]
    fn describes_numbers_as_pandas_does() {
        // pandas.Series([1, 2, 3, 4, None]).describe()
        let values = [
            Value::Int(4),
            Value::Decimal("1.00".to_owned()),
            Value::Null,
            Value::Int(3),
            Value::Float(2.),
        ];
        assert_eq!(
            text(&describe(values.iter())),
            "Count 4 | Nulls 1 | Distinct 4 | Sum 10 | Avg 2.5 | Std 1.291 | Min 1.00 | 25% 1.75 | 50% 2.5 | 75% 3.25 | Max 4"
        );
        assert_eq!(
            text(&describe([Value::Int(1_500)].iter())),
            "Count 1 | Nulls 0 | Distinct 1 | Sum 1,500 | Avg 1,500 | Min 1,500 | 25% 1,500 | 50% 1,500 | 75% 1,500 | Max 1,500"
        );
    }

    #[test]
    fn describes_other_columns_by_their_values() {
        let word = |word: &str| Value::Text(word.to_owned());
        let values = [
            word("web"),
            word("app"),
            word("web"),
            Value::Null,
            word("app"),
        ];
        assert_eq!(
            text(&describe(values.iter())),
            "Count 4 | Nulls 1 | Distinct 2 | Top app | Freq 2 | Min app | Max web"
        );
        // One value that is no number makes sums and quantiles meaningless.
        let mixed = [Value::Int(1), word("n/a")];
        assert!(!text(&describe(mixed.iter())).contains("Sum"));
        assert_eq!(
            text(&describe([Value::Null].iter())),
            "Count 0 | Nulls 1 | Distinct 0"
        );
    }

    #[test]
    fn sums_stay_exact_until_a_float_or_an_overflow() {
        let sum = |values: &[Value]| {
            let mut sum = Sum::default();
            for value in values {
                assert!(sum.add(value));
            }
            sum.to_string()
        };
        let decimal = |text: &str| Value::Decimal(text.to_owned());
        assert_eq!(sum(&[decimal("0.1"), decimal("0.2")]), "0.3");
        assert_eq!(sum(&[decimal("-0.05"), decimal("0.01")]), "-0.04");
        assert_eq!(
            sum(&[Value::Int(i64::MAX), Value::Int(1)]),
            "9223372036854775808"
        );
        assert_eq!(sum(&[Value::Int(1), Value::Float(0.5)]), "1.5");
        let huge = "9".repeat(38);
        assert_eq!(
            sum(&[decimal(&huge), decimal(&huge), decimal("0.01")]),
            "2.0000e38"
        );
        assert!(!Sum::default().add(&Value::Text("7".to_owned())));
        assert_eq!(rounded(0.000_012), "1.2000e-5");
        assert_eq!(group_digits("-1234567.1234"), "-1,234,567.1234");
        assert_eq!(group_digits("NaN"), "NaN");
        assert_eq!(group_digits("2.0000e38"), "2.0000e38");
    }
}
