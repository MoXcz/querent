//! Profiles and estimated plans against live servers. Each needs a database
//! holding `customers (id int primary key, name text)` and
//! `orders (id int primary key, customer_id int, amount decimal(10,2))` with rows:
//! `QUERENT_PG_URL=postgres://… QUERENT_SQLSERVER='Server=…;Database=…;User ID=…;Password=…;TrustServerCertificate=True' cargo test -p sql_db --test profile_plan -- --ignored`

use sql_db::{CancelHandle, CatalogObject, Column, ObjectKind, ProfileSource};

use helpers::{
    connect, explains_the_join, profiles_every_type_of, profiles_orders, runs_for_an_actual_plan,
};

#[cfg(test)]
mod helpers {
    use super::{CancelHandle, CatalogObject, Column, ObjectKind, ProfileSource};
    use sql_db::PlanMode;
    use sql_db::{Connection, ConnectionSettings, Dialect};

    pub async fn connect(variable: &str) -> (Connection, Dialect) {
        let text = std::env::var(variable).unwrap_or_else(|_| panic!("set {variable}"));
        let config = ConnectionSettings::from_connection_string(&text)
            .unwrap()
            .config()
            .unwrap();
        let dialect = config.dialect();
        (Connection::connect(config).await.unwrap(), dialect)
    }

    pub fn column(name: &str, type_name: &str) -> Column {
        Column {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
        }
    }

    pub async fn profiles_orders(variable: &str, schema: &str, types: [&str; 3]) {
        let (mut connection, dialect) = connect(variable).await;
        let orders = CatalogObject {
            schema: schema.to_owned(),
            name: "orders".to_owned(),
            kind: ObjectKind::Table,
        };
        let columns = [
            column("id", types[0]),
            column("customer_id", types[1]),
            column("amount", types[2]),
        ];
        let cancel = CancelHandle::new();
        let table = connection
            .profile(dialect, ProfileSource::Table(&orders), &columns, &cancel)
            .await
            .unwrap();
        assert!(table.rows > 0);
        let id = &table.columns[0];
        assert_eq!(
            (id.count, id.nulls, id.distinct),
            (table.rows, 0, Some(table.rows))
        );
        assert!(id.min.is_some() && id.max.is_some());
        let [low, middle, high] = id.quartiles.unwrap();
        assert!(low <= middle && middle <= high);

        let query = connection
            .profile(
                dialect,
                ProfileSource::Query(&format!(
                    "select amount from {} where id <= 10;",
                    orders.qualified_name(dialect)
                )),
                &[column("amount", types[2])],
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(query.rows, 10);
        assert!(query.columns[0].quartiles.is_some());
    }

    pub async fn explains_the_join(variable: &str, expect_cost: bool) {
        let (mut connection, dialect) = connect(variable).await;
        let cancel = CancelHandle::new();
        let plan = connection
            .explain(
                dialect,
                "select c.name, o.amount from orders o join customers c on c.id = o.customer_id",
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(plan.roots.len(), 1);
        let steps = plan.roots[0].flatten();
        assert!(steps.len() >= 3, "{steps:#?}");
        assert_eq!(plan.total_cost().is_some(), expect_cost);
        // The session runs statements again once the plan is read.
        let output = connection.execute("select 1", &cancel).await.unwrap();
        assert_eq!(output.result_sets[0].rows.len(), 1);
    }

    /// Profiles a query as the app does: with the column types its own run reported.
    pub async fn profiles_every_type_of(variable: &str, sql: &str) {
        let (mut connection, dialect) = connect(variable).await;
        let cancel = CancelHandle::new();
        let output = connection.execute(sql, &cancel).await.unwrap();
        let columns = output.result_sets[0].columns.clone();
        let profile = connection
            .profile(dialect, ProfileSource::Query(sql), &columns, &cancel)
            .await
            .unwrap();
        assert_eq!(profile.rows, 1);
        assert!(profile.columns.iter().all(|column| column.count == 1));
    }

    pub async fn runs_for_an_actual_plan(variable: &str) {
        let (mut connection, dialect) = connect(variable).await;
        let cancel = CancelHandle::new();
        let plan = connection
            .plan(
                dialect,
                "select c.name, o.amount from orders o join customers c on c.id = o.customer_id",
                PlanMode::Actual,
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(plan.mode, PlanMode::Actual);
        assert_eq!(plan.roots[0].actual_rows, Some(1000.0));
        let write = connection
            .plan(dialect, "delete from orders", PlanMode::Actual, &cancel)
            .await;
        assert!(write.is_err());
        // The session runs statements normally afterwards.
        let output = connection
            .execute("select count(*) from orders", &cancel)
            .await
            .unwrap();
        assert_eq!(output.result_sets.len(), 1);
    }
}

#[tokio::test]
#[ignore = "needs a PostgreSQL server"]
async fn postgres_profiles_a_table_and_a_query() {
    profiles_orders("QUERENT_PG_URL", "public", ["int4", "int4", "numeric"]).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL server"]
async fn postgres_explains_one_statement_only() {
    explains_the_join("QUERENT_PG_URL", true).await;
    let (mut connection, dialect) = connect("QUERENT_PG_URL").await;
    let two = connection
        .explain(
            dialect,
            "select 1; delete from orders",
            &CancelHandle::new(),
        )
        .await;
    assert!(two.is_err());
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn sql_server_profiles_a_table_and_a_query() {
    profiles_orders("QUERENT_SQLSERVER", "dbo", ["int", "int", "decimal(10,2)"]).await;
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn sql_server_explains_without_running() {
    explains_the_join("QUERENT_SQLSERVER", true).await;
    let (mut connection, dialect) = connect("QUERENT_SQLSERVER").await;
    let cancel = CancelHandle::new();
    connection
        .explain(dialect, "delete from orders", &cancel)
        .await
        .unwrap();
    let output = connection
        .execute("select count(*) from orders", &cancel)
        .await
        .unwrap();
    assert_ne!(
        output.result_sets[0].rows[0][0],
        sql_db::Value::Int(0),
        "the delete ran"
    );
    let sneaky = connection
        .explain(
            dialect,
            "set showplan_xml off\ngo\ndelete from orders",
            &cancel,
        )
        .await;
    assert!(sneaky.is_err());
}

#[tokio::test]
#[ignore = "needs a PostgreSQL server"]
async fn postgres_profiles_types_without_an_order() {
    profiles_every_type_of(
        "QUERENT_PG_URL",
        "select true as b, '{\"a\":1}'::json as j, '{\"a\":1}'::jsonb as jb, '0e3b5c9a-1f43-4c5e-9d3a-2b1f0c7e8a11'::uuid as g, 'text' as t, 2.5::money as m, '{1,2}'::int[] as arr, timestamptz '2024-01-01 10:00+00' as ts, 1.5::float8 as f",
    )
    .await;
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn sql_server_profiles_types_without_an_order() {
    profiles_every_type_of(
        "QUERENT_SQLSERVER",
        "select cast(1 as bit) as b, cast('<a/>' as xml) as x, cast('0E3B5C9A-1F43-4C5E-9D3A-2B1F0C7E8A11' as uniqueidentifier) as g, N'text' as t, cast(2.5 as money) as m, cast('2024-01-01 10:00 +00:00' as datetimeoffset) as ts, cast(1.5 as float) as f, cast('x' as varchar(max)) as vm",
    )
    .await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL server"]
async fn postgres_gives_an_actual_plan() {
    runs_for_an_actual_plan("QUERENT_PG_URL").await;
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn sql_server_gives_an_actual_plan() {
    runs_for_an_actual_plan("QUERENT_SQLSERVER").await;
}
