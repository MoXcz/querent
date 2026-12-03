use std::io::Write;
use std::ops::Range;

use crate::{ResultSet, Value};

/// The rows of `result_set` to write: the chosen row numbers in their order, or all of them.
fn chosen<'a>(
    result_set: &'a ResultSet,
    rows: Option<&'a [usize]>,
) -> impl Iterator<Item = &'a Vec<Value>> {
    let all = rows.is_none().then(|| result_set.rows.iter());
    let some = rows
        .into_iter()
        .flatten()
        .filter_map(|row| result_set.rows.get(*row));
    all.into_iter().flatten().chain(some)
}

/// Writes a header row of column names, then one row per chosen row.
/// NULL becomes an empty field so spreadsheets read it as blank.
pub fn write_csv(
    result_set: &ResultSet,
    rows: Option<&[usize]>,
    writer: impl Write,
) -> csv::Result<()> {
    let mut csv_writer = csv::Writer::from_writer(writer);
    csv_writer.write_record(result_set.columns.iter().map(|column| column.name.as_str()))?;
    for row in chosen(result_set, rows) {
        csv_writer.write_record(row.iter().map(csv_field))?;
    }
    csv_writer.flush()?;
    Ok(())
}

/// Writes the chosen rows as a JSON array with one object per row and line.
/// Two columns with one name keep the later value, as JSON objects do.
pub fn write_json(
    result_set: &ResultSet,
    rows: Option<&[usize]>,
    mut writer: impl Write,
) -> std::io::Result<()> {
    writer.write_all(b"[")?;
    for (index, row) in chosen(result_set, rows).enumerate() {
        writer.write_all(if index == 0 { b"\n" } else { b",\n" })?;
        let object: serde_json::Map<String, serde_json::Value> = result_set
            .columns
            .iter()
            .zip(row)
            .map(|(column, value)| (column.name.clone(), json_value(value)))
            .collect();
        serde_json::to_writer(&mut writer, &object)?;
    }
    writer.write_all(b"\n]\n")?;
    writer.flush()
}

/// Numbers stay numbers; decimals, dates and bytes are text, so no digit is lost.
#[must_use]
pub fn json_value(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(flag) => serde_json::Value::Bool(*flag),
        Value::Int(number) => serde_json::Value::from(*number),
        // JSON has no NaN or infinity; they are written as text.
        Value::Float(number) => serde_json::Number::from_f64(*number)
            .map_or_else(|| serde_json::Value::String(value.to_string()), Into::into),
        Value::Decimal(_)
        | Value::Text(_)
        | Value::Bytes(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Timestamp(_) => serde_json::Value::String(value.to_string()),
    }
}

/// Whether copied rows start with the column names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Headers {
    Include,
    Omit,
}

/// The chosen rows as tab-separated text, the form spreadsheets paste; a value
/// holding a tab, a quote or a line break is quoted.
#[must_use]
pub fn rows_as_tsv(
    result_set: &ResultSet,
    rows: impl IntoIterator<Item = usize>,
    headers: Headers,
) -> String {
    cells_as_tsv(result_set, rows, 0..result_set.columns.len(), headers)
}

/// The chosen rows, cut to `columns`, as tab-separated text, like [`rows_as_tsv`].
#[must_use]
pub fn cells_as_tsv(
    result_set: &ResultSet,
    rows: impl IntoIterator<Item = usize>,
    columns: Range<usize>,
    headers: Headers,
) -> String {
    let mut writer = csv::WriterBuilder::new()
        .delimiter(b'\t')
        .from_writer(Vec::new());
    let mut written = match headers {
        Headers::Include => writer.write_record(
            result_set
                .columns
                .get(columns.clone())
                .unwrap_or_default()
                .iter()
                .map(|column| column.name.as_str()),
        ),
        Headers::Omit => Ok(()),
    };
    for row in rows.into_iter().filter_map(|row| result_set.rows.get(row)) {
        let cells = row.get(columns.clone()).unwrap_or_default();
        written = written.and_then(|()| writer.write_record(cells.iter().map(csv_field)));
    }
    // Writing to memory cannot fail; an empty string is the fallback all the same.
    written
        .ok()
        .and_then(|()| writer.into_inner().ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn csv_field(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(_)
        | Value::Int(_)
        | Value::Float(_)
        | Value::Decimal(_)
        | Value::Text(_)
        | Value::Bytes(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Timestamp(_) => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Column;

    fn column(name: &str) -> Column {
        Column {
            name: name.to_owned(),
            type_name: "NVarChar".to_owned(),
        }
    }

    #[test]
    fn writes_chosen_rows_as_json() {
        let result_set = ResultSet {
            columns: vec![column("z"), column("a")],
            rows: vec![
                vec![Value::Int(1), Value::Text("a\"b".to_owned())],
                vec![Value::Float(f64::NAN), Value::Null],
                vec![Value::Decimal("1.50".to_owned()), Value::Bool(true)],
            ],
            ..ResultSet::default()
        };
        let mut all = Vec::new();
        write_json(&result_set, None, &mut all).unwrap();
        assert_eq!(
            String::from_utf8(all).unwrap(),
            "[\n{\"z\":1,\"a\":\"a\\\"b\"},\n{\"z\":\"NaN\",\"a\":null},\n{\"z\":\"1.50\",\"a\":true}\n]\n"
        );
        let mut some = Vec::new();
        write_json(&result_set, Some(&[2, 7]), &mut some).unwrap();
        assert_eq!(
            String::from_utf8(some).unwrap(),
            "[\n{\"z\":\"1.50\",\"a\":true}\n]\n"
        );
        let mut none = Vec::new();
        write_json(&ResultSet::default(), None, &mut none).unwrap();
        assert_eq!(String::from_utf8(none).unwrap(), "[\n]\n");
        let mut csv = Vec::new();
        write_csv(&result_set, Some(&[1, 0]), &mut csv).unwrap();
        assert_eq!(String::from_utf8(csv).unwrap(), "z,a\nNaN,\n1,\"a\"\"b\"\n");
    }

    #[test]
    fn copies_chosen_rows_as_tab_separated_text() {
        let result_set = ResultSet {
            columns: vec![column("id"), column("note")],
            rows: vec![
                vec![Value::Int(1), Value::Text("plain".to_owned())],
                vec![Value::Int(2), Value::Text("a\tb".to_owned())],
                vec![Value::Int(3), Value::Null],
            ],
            ..ResultSet::default()
        };
        assert_eq!(
            rows_as_tsv(&result_set, [2, 1, 9], Headers::Include),
            "id\tnote\n3\t\n2\t\"a\tb\"\n"
        );
        assert_eq!(rows_as_tsv(&result_set, [0], Headers::Omit), "1\tplain\n");
        assert_eq!(
            cells_as_tsv(&result_set, [0, 1], 1..2, Headers::Include),
            "note\nplain\n\"a\tb\"\n"
        );
    }

    #[test]
    fn quotes_special_characters_and_round_trips() {
        let result_set = ResultSet {
            columns: vec![column("name"), column("note, with comma"), column("amount")],
            rows: vec![
                vec![
                    Value::Text("say \"hi\"".to_owned()),
                    Value::Text("line one\nline two".to_owned()),
                    Value::Decimal("12.50".to_owned()),
                ],
                vec![Value::Text("a,b".to_owned()), Value::Null, Value::Int(-3)],
            ],
            truncated: false,
            ..ResultSet::default()
        };
        let mut bytes = Vec::new();
        write_csv(&result_set, None, &mut bytes).unwrap();

        let mut reader = csv::Reader::from_reader(bytes.as_slice());
        assert_eq!(
            reader.headers().unwrap(),
            vec!["name", "note, with comma", "amount"]
        );
        let rows: Vec<csv::StringRecord> = reader.records().map(Result::unwrap).collect();
        assert_eq!(rows[0], vec!["say \"hi\"", "line one\nline two", "12.50"]);
        assert_eq!(rows[1], vec!["a,b", "", "-3"]);
    }

    #[test]
    fn writes_bytes_bools_and_dates_as_displayed() {
        let result_set = ResultSet {
            columns: vec![column("b"), column("flag"), column("day")],
            rows: vec![vec![
                Value::Bytes(vec![0x0a, 0xff]),
                Value::Bool(true),
                Value::Date("2024-02-29".to_owned()),
            ]],
            truncated: false,
            ..ResultSet::default()
        };
        let mut bytes = Vec::new();
        write_csv(&result_set, None, &mut bytes).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "b,flag,day\n0x0AFF,1,2024-02-29\n"
        );
    }

    #[test]
    fn empty_result_writes_only_the_header() {
        let result_set = ResultSet {
            columns: vec![column("id")],
            ..ResultSet::default()
        };
        let mut bytes = Vec::new();
        write_csv(&result_set, None, &mut bytes).unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), "id\n");
    }
}
