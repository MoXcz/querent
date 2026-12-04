//! Numbers as a card shows them.

use crate::model::Format;

/// `value` in `format`; `None` when the format needs a number and `value` is not one.
#[must_use]
pub fn format_number(value: f64, format: &Format) -> String {
    match format {
        Format::Plain => trimmed(value, 6),
        Format::Number => group_digits(&trimmed(value, 2)),
        #[expect(clippy::cast_possible_truncation, reason = "rounded for display")]
        Format::Integer => group_digits(&format!("{}", value.round() as i64)),
        Format::Percent => format!("{}%", group_digits(&trimmed(value * 100., 1))),
        Format::Currency(symbol) => {
            let sign = if value < 0. { "-" } else { "" };
            format!(
                "{sign}{symbol}{}",
                group_digits(&format!("{:.2}", value.abs()))
            )
        }
        Format::Bytes => bytes(value),
        Format::Duration => duration(value),
    }
}

/// At most `decimals` decimals, without trailing zeros.
fn trimmed(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

fn bytes(value: f64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut size = value;
    let mut unit = 0;
    while size.abs() >= 1024. && unit + 1 < UNITS.len() {
        size /= 1024.;
        unit += 1;
    }
    let decimals = usize::from(unit != 0);
    format!(
        "{} {}",
        trimmed(size, decimals),
        UNITS.get(unit).unwrap_or(&"B")
    )
}

fn duration(seconds: f64) -> String {
    if seconds.abs() < 60. {
        return format!("{}s", trimmed(seconds, 1));
    }
    #[expect(clippy::cast_possible_truncation, reason = "rounded to whole seconds")]
    let total = seconds.round() as i64;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    match (hours, seconds) {
        (0, 0) => format!("{minutes}m"),
        (0, _) => format!("{minutes}m {seconds}s"),
        (_, 0) if minutes == 0 => format!("{hours}h"),
        (_, 0) => format!("{hours}h {minutes}m"),
        (_, _) => format!("{hours}h {minutes}m {seconds}s"),
    }
}

/// "1234567.5" as "1,234,567.5"; text that is not a plain number stays as it is.
#[must_use]
pub fn group_digits(number: &str) -> String {
    let (sign, unsigned) = match number.strip_prefix('-') {
        Some(unsigned) => ("-", unsigned),
        None => ("", number),
    };
    let (whole, fraction) = match unsigned.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (unsigned, None),
    };
    if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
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
    fn formats_each_kind() {
        assert_eq!(format_number(1234.5678, &Format::Number), "1,234.57");
        assert_eq!(format_number(1234.5, &Format::Integer), "1,235");
        assert_eq!(format_number(0.256, &Format::Percent), "25.6%");
        assert_eq!(
            format_number(-1234.5, &Format::Currency("€".into())),
            "-€1,234.50"
        );
        assert_eq!(format_number(1536., &Format::Bytes), "1.5 KB");
        assert_eq!(format_number(512., &Format::Bytes), "512 B");
        assert_eq!(format_number(3725., &Format::Duration), "1h 2m 5s");
        assert_eq!(format_number(90., &Format::Duration), "1m 30s");
        assert_eq!(format_number(4.26, &Format::Duration), "4.3s");
        assert_eq!(format_number(2.5, &Format::Plain), "2.5");
    }
}
