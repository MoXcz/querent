//! Column profiles computed on the server: count, nulls, distinct, min, max
//! and quartiles, from one generated query per batch of columns.

use crate::catalog::Dialect;
use crate::{CancelHandle, CatalogObject, Column, Connection, QueryError, ResultSet, Value};

/// Columns per generated query; wide tables take several.
const COLUMNS_PER_QUERY: usize = 48;
const QUARTILES: [f64; 3] = [0.25, 0.5, 0.75];
const SOURCE: &str = "profile_source";

/// What a profile reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileSource<'a> {
    /// A table or view the caller found in the catalog.
    Table(&'a CatalogObject),
    /// One statement that only reads; anything else is refused.
    Query(&'a str),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub rows: u64,
    pub columns: Vec<ColumnProfile>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnProfile {
    pub name: String,
    pub type_name: String,
    /// Values that are not NULL.
    pub count: u64,
    pub nulls: u64,
    /// `None` when the type has no equality, such as `xml` or `json`.
    pub distinct: Option<u64>,
    /// `None` when the type has no order, or every value is NULL.
    pub min: Option<Value>,
    pub max: Option<Value>,
    /// 25%, 50% and 75%, interpolated; only for numbers.
    pub quartiles: Option<[f64; 3]>,
}

/// Which aggregates a column's type supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Number,
    /// `min` and `max` work.
    Ordered,
    /// Only `count(distinct …)` works, such as `bit` or `uuid` on PostgreSQL.
    Equality,
    /// Only counts, such as `xml`, `json` or `variant`.
    Opaque,
}

impl Shape {
    /// The shape of a type as a catalog or a result names it.
    #[must_use]
    pub fn of(dialect: Dialect, type_name: &str) -> Self {
        let lower = type_name.to_ascii_lowercase();
        let base = lower.split('(').next().unwrap_or(&lower).trim();
        match dialect {
            Dialect::TSql => tsql_shape(base),
            Dialect::Postgres => postgres_shape(base),
            Dialect::Sqlite => sqlite_shape(base),
            Dialect::Snowflake => snowflake_shape(base),
        }
    }

    fn has_distinct(self) -> bool {
        match self {
            Self::Number | Self::Ordered | Self::Equality => true,
            Self::Opaque => false,
        }
    }

    fn has_range(self) -> bool {
        match self {
            Self::Number | Self::Ordered => true,
            Self::Equality | Self::Opaque => false,
        }
    }
}

/// Declared names (`int`, `nvarchar`) and the wire names results carry (`IntN`, `NVarChar`).
fn tsql_shape(base: &str) -> Shape {
    match base {
        "tinyint" | "smallint" | "int" | "bigint" | "decimal" | "numeric" | "float" | "real"
        | "money" | "smallmoney" | "int1" | "int2" | "int4" | "int8" | "intn" | "flt4" | "flt8"
        | "fltn" | "decimaln" | "numericn" | "moneyn" | "money4" => Shape::Number,
        "char" | "varchar" | "nchar" | "nvarchar" | "date" | "time" | "datetime" | "datetime2"
        | "smalldatetime" | "datetimeoffset" | "binary" | "varbinary" | "uniqueidentifier"
        | "bigchar" | "bigvarchar" | "bigbinary" | "bigvarbinary" | "guid" | "daten" | "timen"
        | "datetim4" | "datetimen" | "datetime2n" | "datetimeoffsetn" => Shape::Ordered,
        "bit" | "bitn" => Shape::Equality,
        _ => Shape::Opaque,
    }
}

/// `min` and `max` cover numbers, strings, dates and times, `inet`, `interval` and `money`.
fn postgres_shape(base: &str) -> Shape {
    match base {
        "smallint" | "integer" | "bigint" | "int2" | "int4" | "int8" | "decimal" | "numeric"
        | "real" | "double precision" | "float4" | "float8" => Shape::Number,
        "text"
        | "varchar"
        | "character varying"
        | "char"
        | "character"
        | "bpchar"
        | "name"
        | "citext"
        | "date"
        | "time"
        | "timetz"
        | "time without time zone"
        | "time with time zone"
        | "timestamp"
        | "timestamptz"
        | "timestamp without time zone"
        | "timestamp with time zone"
        | "interval"
        | "inet"
        | "money"
        | "oid" => Shape::Ordered,
        "boolean" | "bool" | "uuid" | "bytea" | "jsonb" => Shape::Equality,
        _ => Shape::Opaque,
    }
}

/// SQLite compares any two values; only the numeric affinities get quartiles.
fn sqlite_shape(base: &str) -> Shape {
    let numeric = ["int", "real", "floa", "doub", "numeric", "decimal"];
    if numeric.iter().any(|part| base.contains(part)) {
        Shape::Number
    } else {
        Shape::Ordered
    }
}

fn snowflake_shape(base: &str) -> Shape {
    match base {
        "number" | "decimal" | "numeric" | "int" | "integer" | "bigint" | "smallint"
        | "tinyint" | "byteint" | "float" | "float4" | "float8" | "double" | "double precision"
        | "real" | "fixed" => Shape::Number,
        "varchar" | "char" | "character" | "string" | "text" | "date" | "time" | "datetime"
        | "timestamp" | "timestamp_ntz" | "timestamp_ltz" | "timestamp_tz" => Shape::Ordered,
        "boolean" | "binary" | "varbinary" => Shape::Equality,
        _ => Shape::Opaque,
    }
}

/// One generated statement and the order of its answer's columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileQuery {
    pub sql: String,
    shapes: Vec<Shape>,
}

/// The statements that profile `columns` of `source`, one per batch.
#[must_use]
pub fn profile_queries(
    dialect: Dialect,
    source: ProfileSource<'_>,
    columns: &[Column],
) -> Vec<ProfileQuery> {
    columns
        .chunks(COLUMNS_PER_QUERY)
        .map(|batch| profile_query(dialect, source, batch))
        .collect()
}

fn source_body(dialect: Dialect, source: ProfileSource<'_>) -> String {
    match source {
        ProfileSource::Table(object) => {
            format!("select * from {}", object.qualified_name(dialect))
        }
        ProfileSource::Query(sql) => sql.trim().trim_end_matches(';').trim_end().to_owned(),
    }
}

/// The answer is one row: the row count, then per column `count`, and
/// `count(distinct)`, `min` and `max` where the type has them, then three
/// quartiles per number column.
fn profile_query(dialect: Dialect, source: ProfileSource<'_>, columns: &[Column]) -> ProfileQuery {
    let shapes: Vec<Shape> = columns
        .iter()
        .map(|column| Shape::of(dialect, &column.type_name))
        .collect();
    let quote = |name: &str| dialect.quote_identifier(name);
    let rows = match dialect {
        Dialect::TSql => "count_big(*)",
        Dialect::Postgres | Dialect::Sqlite | Dialect::Snowflake => "count(*)",
    };
    let count = |expression: String| match dialect {
        Dialect::TSql => format!("count_big({expression})"),
        Dialect::Postgres | Dialect::Sqlite | Dialect::Snowflake => format!("count({expression})"),
    };
    let mut aggregates = vec![rows.to_owned()];
    for (column, shape) in columns.iter().zip(&shapes) {
        let name = quote(&column.name);
        aggregates.push(count(name.clone()));
        if shape.has_distinct() {
            aggregates.push(count(format!("distinct {name}")));
        }
        if shape.has_range() {
            aggregates.push(format!("min({name})"));
            aggregates.push(format!("max({name})"));
        }
    }
    let numbers: Vec<(usize, &Column)> = columns
        .iter()
        .zip(&shapes)
        .filter(|(_, shape)| **shape == Shape::Number)
        .map(|(column, _)| column)
        .enumerate()
        .collect();
    let body = source_body(dialect, source);
    // T-SQL needs a name for every column of a CTE.
    let named = |aggregates: Vec<String>| -> Vec<String> {
        aggregates
            .into_iter()
            .enumerate()
            .map(|(index, aggregate)| format!("{aggregate} as {}", quote(&format!("a{index}"))))
            .collect()
    };
    let sql = match dialect {
        Dialect::Postgres | Dialect::Snowflake => {
            for (_, column) in &numbers {
                let name = quote(&column.name);
                let ordered = match dialect {
                    Dialect::Postgres => format!("{name}::double precision"),
                    Dialect::TSql | Dialect::Sqlite | Dialect::Snowflake => name,
                };
                aggregates.extend(QUARTILES.map(|share| {
                    format!("percentile_cont({share}) within group (order by {ordered})")
                }));
            }
            format!(
                "with {SOURCE} as (\n{body}\n)\nselect {}\nfrom {SOURCE}",
                named(aggregates).join(",\n  ")
            )
        }
        Dialect::TSql => tsql_query(&body, &named(aggregates), &numbers),
        Dialect::Sqlite => sqlite_query(&body, aggregates, &numbers, named),
    };
    ProfileQuery { sql, shapes }
}

/// T-SQL's `percentile_cont` is a window function only, so the quartiles come
/// from a second scan joined to the aggregates.
fn tsql_query(body: &str, aggregates: &[String], numbers: &[(usize, &Column)]) -> String {
    let aggregates = format!("select {}\nfrom {SOURCE}", aggregates.join(",\n  "));
    if numbers.is_empty() {
        return format!("with {SOURCE} as (\n{body}\n)\n{aggregates}");
    }
    let quartiles: Vec<String> = numbers
        .iter()
        .flat_map(|(index, column)| {
            let name = Dialect::TSql.quote_identifier(&column.name);
            QUARTILES.into_iter().enumerate().map(move |(part, share)| {
                format!(
                    "percentile_cont({share}) within group (order by {name}) over () as [q{index}_{part}]"
                )
            })
        })
        .collect();
    format!(
        "with {SOURCE} as (\n{body}\n),\nprofile_counts as (\n{aggregates}\n),\nprofile_quartiles as (\nselect top (1) {}\nfrom {SOURCE}\n)\nselect profile_counts.*, profile_quartiles.*\nfrom profile_counts left join profile_quartiles on 1 = 1",
        quartiles.join(",\n  ")
    )
}

/// SQLite has no `percentile_cont`: each number column's values are numbered
/// in order and the quartiles interpolated between neighbours.
fn sqlite_query(
    body: &str,
    mut aggregates: Vec<String>,
    numbers: &[(usize, &Column)],
    named: impl FnOnce(Vec<String>) -> Vec<String>,
) -> String {
    let mut ctes = vec![format!("{SOURCE} as (\n{body}\n)")];
    for (index, column) in numbers {
        let name = Dialect::Sqlite.quote_identifier(&column.name);
        ctes.push(format!(
            "profile_sorted_{index} as (select value, row_number() over (order by value) - 1 as position, count(*) over () as total from (select {name} as value from {SOURCE} where {name} is not null))"
        ));
        for share in QUARTILES {
            let at = format!("{share} * (total - 1)");
            let low = format!("max(case when position = cast({at} as integer) then value end)");
            let high =
                format!("max(case when position = cast({at} as integer) + 1 then value end)");
            aggregates.push(format!(
                "(select {low} + (coalesce({high}, {low}) - {low}) * max({at} - cast({at} as integer)) from profile_sorted_{index})"
            ));
        }
    }
    format!(
        "with {}\nselect {}\nfrom {SOURCE}",
        ctes.join(",\n"),
        named(aggregates).join(",\n  ")
    )
}

/// Reads the one-row answer of `query` into profiles of `columns`.
pub fn read_profile(
    query: &ProfileQuery,
    columns: &[Column],
    result: &ResultSet,
) -> Result<Profile, QueryError> {
    let unexpected =
        || QueryError::Server("the profile query returned an unexpected answer".into());
    let row = result.rows.first().ok_or_else(unexpected)?;
    let mut values = row.iter();
    let mut next = || values.next().ok_or_else(unexpected);
    let rows = whole_number(next()?).ok_or_else(unexpected)?;
    let mut profiles = Vec::with_capacity(columns.len());
    for (column, shape) in columns.iter().zip(&query.shapes) {
        let count = whole_number(next()?).ok_or_else(unexpected)?;
        let distinct = if shape.has_distinct() {
            Some(whole_number(next()?).ok_or_else(unexpected)?)
        } else {
            None
        };
        let (min, max) = if shape.has_range() {
            let present = |value: &Value| (*value != Value::Null).then(|| value.clone());
            (present(next()?), present(next()?))
        } else {
            (None, None)
        };
        profiles.push(ColumnProfile {
            name: column.name.clone(),
            type_name: column.type_name.clone(),
            count,
            nulls: rows.saturating_sub(count),
            distinct,
            min,
            max,
            quartiles: None,
        });
    }
    for (profile, shape) in profiles.iter_mut().zip(&query.shapes) {
        if *shape != Shape::Number {
            continue;
        }
        let quartiles = [next()?, next()?, next()?].map(fraction);
        if let [Some(low), Some(middle), Some(high)] = quartiles {
            profile.quartiles = Some([low, middle, high]);
        }
    }
    Ok(Profile {
        rows,
        columns: profiles,
    })
}

fn whole_number(value: &Value) -> Option<u64> {
    match value {
        Value::Int(number) => u64::try_from(*number).ok(),
        Value::Decimal(text) | Value::Text(text) => text.trim().parse().ok(),
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a count the driver sent as a float is whole and not negative"
        )]
        Value::Float(number) if *number >= 0.0 => Some(*number as u64),
        Value::Float(_)
        | Value::Null
        | Value::Bool(_)
        | Value::Bytes(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Timestamp(_) => None,
    }
}

fn fraction(value: &Value) -> Option<f64> {
    match value {
        #[expect(clippy::cast_precision_loss, reason = "quartiles are shown rounded")]
        Value::Int(number) => Some(*number as f64),
        Value::Float(number) => Some(*number),
        Value::Decimal(text) | Value::Text(text) => text.trim().parse().ok(),
        Value::Null
        | Value::Bool(_)
        | Value::Bytes(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Timestamp(_) => None,
    }
}

impl Connection {
    /// Profiles `columns` of `source` on the server; `cancel` stops it there.
    pub async fn profile(
        &mut self,
        dialect: Dialect,
        source: ProfileSource<'_>,
        columns: &[Column],
        cancel: &CancelHandle,
    ) -> Result<Profile, QueryError> {
        if let ProfileSource::Query(sql) = source
            && !sql_text::read_only::is_read_only_query(sql)
        {
            return Err(QueryError::Server(
                "only one statement that only reads can be profiled".into(),
            ));
        }
        let mut profile = Profile {
            rows: 0,
            columns: Vec::with_capacity(columns.len()),
        };
        let queries = profile_queries(dialect, source, columns);
        for (query, batch) in queries.iter().zip(columns.chunks(COLUMNS_PER_QUERY)) {
            let output = self.execute(&query.sql, cancel).await?;
            let result = output
                .result_sets
                .iter()
                .find(|set| !set.columns.is_empty())
                .ok_or_else(|| QueryError::Server("the profile query returned no rows".into()))?;
            let part = read_profile(query, batch, result)?;
            profile.rows = part.rows;
            profile.columns.extend(part.columns);
        }
        Ok(profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ObjectKind;

    fn column(name: &str, type_name: &str) -> Column {
        Column {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
        }
    }

    fn orders() -> CatalogObject {
        CatalogObject {
            schema: "sales".to_owned(),
            name: "orders".to_owned(),
            kind: ObjectKind::Table,
        }
    }

    #[test]
    fn shapes_follow_each_dialects_types() {
        assert_eq!(Shape::of(Dialect::TSql, "decimal(18,2)"), Shape::Number);
        assert_eq!(Shape::of(Dialect::TSql, "IntN"), Shape::Number);
        assert_eq!(Shape::of(Dialect::TSql, "NVarChar"), Shape::Ordered);
        assert_eq!(Shape::of(Dialect::TSql, "bit"), Shape::Equality);
        assert_eq!(Shape::of(Dialect::TSql, "text"), Shape::Opaque);
        assert_eq!(Shape::of(Dialect::TSql, "xml"), Shape::Opaque);
        assert_eq!(Shape::of(Dialect::Postgres, "text"), Shape::Ordered);
        assert_eq!(Shape::of(Dialect::Postgres, "uuid"), Shape::Equality);
        assert_eq!(Shape::of(Dialect::Postgres, "json"), Shape::Opaque);
        assert_eq!(
            Shape::of(Dialect::Postgres, "double precision"),
            Shape::Number
        );
        assert_eq!(Shape::of(Dialect::Sqlite, "BIGINT"), Shape::Number);
        assert_eq!(Shape::of(Dialect::Sqlite, ""), Shape::Ordered);
        assert_eq!(Shape::of(Dialect::Snowflake, "fixed"), Shape::Number);
        assert_eq!(Shape::of(Dialect::Snowflake, "variant"), Shape::Opaque);
    }

    #[test]
    fn a_postgres_profile_is_one_scan_with_quartiles() {
        let object = orders();
        let queries = profile_queries(
            Dialect::Postgres,
            ProfileSource::Table(&object),
            &[column("id", "int4"), column("note", "json")],
        );
        assert_eq!(queries.len(), 1);
        let sql = &queries[0].sql;
        assert!(sql.starts_with("with profile_source as (\nselect * from \"sales\".\"orders\"\n)"));
        assert!(sql.contains("count(distinct \"id\") as \"a2\""));
        assert!(
            sql.contains("percentile_cont(0.5) within group (order by \"id\"::double precision)")
        );
        assert!(!sql.contains("min(\"note\")"));
        assert!(!sql.contains("distinct \"note\""));
    }

    #[test]
    fn tsql_joins_window_quartiles_to_the_counts() {
        let queries = profile_queries(
            Dialect::TSql,
            ProfileSource::Query("select * from dbo.t;  "),
            &[
                column("amount", "decimal(10,2)"),
                column("name", "nvarchar"),
            ],
        );
        let sql = &queries[0].sql;
        assert!(sql.starts_with("with profile_source as (\nselect * from dbo.t\n)"));
        assert!(sql.contains("count_big(*)"));
        assert!(sql.contains("over () as [q0_1]"));
        assert!(sql.contains("left join profile_quartiles on 1 = 1"));
        let without_numbers = profile_queries(
            Dialect::TSql,
            ProfileSource::Query("select name from t"),
            &[column("name", "nvarchar")],
        );
        assert!(!without_numbers[0].sql.contains("percentile_cont"));
    }

    #[test]
    fn wide_tables_take_several_queries() {
        let columns: Vec<Column> = (0..=COLUMNS_PER_QUERY)
            .map(|index| column(&format!("c{index}"), "int"))
            .collect();
        let object = orders();
        let queries = profile_queries(Dialect::Sqlite, ProfileSource::Table(&object), &columns);
        assert_eq!(queries.len(), 2);
    }

    #[test]
    fn reads_the_answer_in_the_order_it_was_asked() {
        let columns = [
            column("amount", "numeric"),
            column("note", "json"),
            column("name", "text"),
        ];
        let object = orders();
        let queries = profile_queries(Dialect::Postgres, ProfileSource::Table(&object), &columns);
        let row = vec![
            Value::Int(10),
            Value::Int(8),
            Value::Int(5),
            Value::Decimal("1.50".into()),
            Value::Decimal("99".into()),
            Value::Int(10),
            Value::Int(0),
            Value::Int(0),
            Value::Null,
            Value::Null,
            Value::Float(2.0),
            Value::Float(5.5),
            Value::Decimal("10".into()),
        ];
        let result = ResultSet::new(Vec::new(), vec![row]);
        let profile = read_profile(&queries[0], &columns, &result).unwrap();
        assert_eq!(profile.rows, 10);
        let [amount, note, name] = profile.columns.as_slice() else {
            panic!("three columns");
        };
        assert_eq!(
            (amount.count, amount.nulls, amount.distinct),
            (8, 2, Some(5))
        );
        assert_eq!(amount.min, Some(Value::Decimal("1.50".into())));
        assert_eq!(amount.quartiles, Some([2.0, 5.5, 10.0]));
        assert_eq!((note.count, note.distinct, &note.min), (10, None, &None));
        assert_eq!((name.nulls, &name.max, name.quartiles), (10, &None, None));
        assert!(read_profile(&queries[0], &columns, &ResultSet::default()).is_err());
    }

    #[tokio::test]
    async fn profiles_a_sqlite_table_with_interpolated_quartiles() {
        let path = std::env::temp_dir().join(format!("querent_profile_{}.db", std::process::id()));
        std::fs::remove_file(&path).ok();
        {
            let setup = rusqlite::Connection::open(&path).unwrap();
            setup
                .execute_batch(
                    "create table t (n integer, label text, empty real);
                     insert into t values (1, 'a', null), (2, 'b', null), (3, 'b', null), (4, null, null), (null, 'c', null);",
                )
                .unwrap();
        }
        let config = crate::SqliteConfig {
            path: path.clone(),
            max_rows: 100,
            read_only: true,
        };
        let mut connection = Connection::connect(crate::ConnectionConfig::Sqlite(config))
            .await
            .unwrap();
        let object = CatalogObject {
            schema: "main".to_owned(),
            name: "t".to_owned(),
            kind: ObjectKind::Table,
        };
        let columns = [
            column("n", "INTEGER"),
            column("label", "TEXT"),
            column("empty", "REAL"),
        ];
        let profile = connection
            .profile(
                Dialect::Sqlite,
                ProfileSource::Table(&object),
                &columns,
                &CancelHandle::new(),
            )
            .await
            .unwrap();
        assert_eq!(profile.rows, 5);
        let [n, label, empty] = profile.columns.as_slice() else {
            panic!("three columns");
        };
        assert_eq!((n.count, n.nulls, n.distinct), (4, 1, Some(4)));
        assert_eq!(
            (&n.min, &n.max),
            (&Some(Value::Int(1)), &Some(Value::Int(4)))
        );
        // Positions 0.75, 1.5 and 2.25 of 1, 2, 3, 4, as percentile_cont gives.
        assert_eq!(n.quartiles, Some([1.75, 2.5, 3.25]));
        assert_eq!((label.count, label.distinct), (4, Some(3)));
        assert_eq!(label.max, Some(Value::Text("c".into())));
        assert_eq!(label.quartiles, None);
        assert_eq!(
            (empty.count, empty.nulls, &empty.min, empty.quartiles),
            (0, 5, &None, None)
        );
        connection.close().await.unwrap();
        std::fs::remove_file(&path).ok();
    }
}
