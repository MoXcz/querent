//! `querent-cli`: Querent's saved connections, their schemas and read-only
//! queries as JSON, for agents. Errors are JSON on stderr with a stable exit code.

mod check;
mod dbt;
mod error;
mod iceberg;
mod open;
mod output;
mod run;

use std::io::{Read as _, Write as _};
use std::process::ExitCode;
use std::time::Duration;

use tracing_subscriber::EnvFilter;

use crate::error::{CliError, ErrorKind};
use crate::output::Format;
use crate::run::{Request, Work};
use sql_db::PlanMode;

const HELP: &str = "\
querent-cli: Querent's saved connections for agents, read-only

Usage:
  querent-cli connections                    Saved connections, without secrets
  querent-cli schema -c NAME [OPTIONS]       Tables, views and their columns
  querent-cli query -c NAME --sql SQL [...]  Run one reading statement
  querent-cli profile -c NAME --table TABLE  Each column's counts, range and quartiles
  querent-cli check FILE [--run]             Problems in a .dash dashboard file
  querent-cli explain -c NAME --sql SQL      A plan (--plan estimated|actual) of one reading statement
  querent-cli open [--sql SQL] [PATH ...]    Show SQL or files in the running Querent window
  querent-cli open --state                   What the Querent window shows
  querent-cli dbt list|show|lineage          A dbt project's nodes, SQL and lineage, from target/
  querent-cli iceberg catalogs|tables|table|files|preview
                                             Iceberg catalogs saved in Querent
  querent-cli --version

Run `querent-cli <command> --help` for its options. Output is one JSON
object on stdout. An error is {\"error\": {kind, message, hint?}} on stderr.

Exit codes: 0 done; 1 failed (kinds config, auth, connect, sql,
connection_lost, io, invalid_dashboard, not_running, no_manifest); 2 a mistake in the call (argument,
unknown_connection, unknown_table, unknown_node, unknown_catalog); 3 refused (agent_access_off, not_read_only); 4 timeout;
130 Ctrl+C. A timeout and Ctrl+C cancel the query on the server.

A connection is only usable here once the user ticks \"Agents\" in its
settings in Querent; marking it Production turns that off.
";

const CONNECTIONS_HELP: &str = "\
Usage: querent-cli connections

Output: {connections: [{name, group, driver, environment, agent_access,
read_only_enforced, note?}]}. group is the sidebar section the user put it
in, or null. agent_access is off or read_only; only read_only connections
take schema and query, whatever their group. read_only_enforced is true
where the server refuses writes (PostgreSQL, SQLite); elsewhere only the
statement check stands, and note says to use a login without write rights.
";

const SCHEMA_HELP: &str = "\
Usage: querent-cli schema -c NAME [--database DB] [--table TABLE] [--timeout SECONDS]

Options:
  -c, --connection NAME  A saved connection with agent access
  --database DB          Instead of the connection's own database
  --table TABLE          One table or view, as NAME or SCHEMA.NAME
  --timeout SECONDS      Stop after this long, default 60

Output: {connection, database, detail, relations: [{schema, name, kind,
column_count, columns?}], routines, hint?}. Up to 40 tables and views and
400 columns, detail is full and each relation has columns: [{name, type,
nullable}]; past that detail is summary, with names only. --table gives
{connection, database, table: {schema, name, kind, columns}}. A SQL Server,
Fabric or Snowflake connection with no database lists {databases} instead.
";

const QUERY_HELP: &str = "\
Usage: querent-cli query -c NAME (--sql SQL | --sql-file FILE) [OPTIONS]

Run one statement that only reads: SELECT, WITH … SELECT, VALUES or TABLE.
Anything else, two statements, or a call to a function it does not know is
refused with not_read_only (exit 3) before connecting.

Options:
  -c, --connection NAME  A saved connection with agent access
  --sql SQL              The statement
  --sql-file FILE        UTF-8 file holding it; - reads stdin
  --database DB          Instead of the connection's own database
  --limit N              Rows to return, default 100
  --format FORMAT        json (default), csv, or md for a Markdown table
  --timeout SECONDS      Cancel on the server after this long, default 60

Output (json): {connection, database, read_only_enforced, columns: [{name,
type}], rows: [[...]], row_count, truncated, elapsed_ms, rows_affected?,
messages?}. truncated means the server had more rows than --limit. Numbers
stay numbers; decimals, dates and bytes are strings.
";

const PROFILE_HELP: &str = "\
Usage: querent-cli profile -c NAME --table TABLE [--database DB] [--timeout SECONDS]

Computes on the server, in one scan per 48 columns: per column the count of
values, nulls, distinct values, min and max, and the 25%, 50% and 75%
quartiles of number columns. The table is looked up in the catalog first.

Options:
  -c, --connection NAME  A saved connection with agent access
  --table TABLE          A table or view, as NAME or SCHEMA.NAME
  --database DB          Instead of the connection's own database
  --timeout SECONDS      Cancel on the server after this long, default 60

Output: {connection, database, table: {schema, name, kind}, rows, columns:
[{name, type, count, nulls, distinct?, min?, max?, quartiles?: {p25, p50,
p75}}], elapsed_ms}. A field is missing when the type has no such
aggregate (distinct of xml or json, min of bit or uuid) or every value is NULL.
";

const EXPLAIN_HELP: &str = "\
Usage: querent-cli explain -c NAME (--sql SQL | --sql-file FILE) [OPTIONS]

The plan of one statement that only reads, checked as query checks it.
The estimated plan does not run the statement: SQL Server and Fabric send
SHOWPLAN_XML, PostgreSQL EXPLAIN (FORMAT JSON), SQLite EXPLAIN QUERY PLAN,
Snowflake EXPLAIN USING JSON. --plan actual runs it, so it takes only functions the
check knows, and reports the rows and time of each step (SQL Server and Fabric: STATISTICS XML; PostgreSQL:
EXPLAIN ANALYZE); SQLite and Snowflake have none.

Options:
  -c, --connection NAME  A saved connection with agent access
  --sql SQL              The statement
  --sql-file FILE        UTF-8 file holding it; - reads stdin
  --plan PLAN            estimated (default) or actual
  --database DB          Instead of the connection's own database
  --timeout SECONDS      Cancel on the server after this long, default 60

Output: {connection, database, plan, statements: [node], total_cost,
elapsed_ms}; node is {operator, object?, detail?, cost?, rows?,
actual_rows?, actual_ms?, children?}. cost is the
estimated cost of the step and all under it, in the server's own units;
SQLite and Snowflake estimate no cost or rows (total_cost is null).
";

const CHECK_HELP: &str = "\
Usage: querent-cli check FILE [--run] [--timeout SECONDS]

Checks a .dash dashboard file without a database: its syntax, the
attributes each block takes, and that queries, plots and filters name ones
that exist. --run also runs each query, read-only and on connections with
agent access, and checks that every plot's columns are among its query's.

Output: {file, valid: true, diagnostics: [{severity, line, message}],
queries?: [{name, connection, columns, rows, truncated} | {name,
connection, error}]}; warnings may be listed. With an error the exit code
is 1 and stderr holds {error: {kind: invalid_dashboard, message, hint,
diagnostics}}.
";

const OPEN_HELP: &str = "\
Usage: querent-cli open [--sql SQL | --sql-file FILE] [-c NAME] [--database DB] [--run] [PATH ...]
       querent-cli open --state [--active]

Hands the Querent window that is running SQL for a new tab, on connection
NAME (default: the connection of the tab in front), and opens each PATH as
the window's Open does: a .sql file in a tab, a .dash file as a dashboard, a
folder in the file tree. The user sees it and carries on from there.

--run also runs the SQL in the tab. It needs -c with a connection whose
agent_access is read_only, and one statement that only reads and calls only
functions the check knows, since the tab's session is not read-only;
otherwise agent_access_off or not_read_only (exit 3) and nothing opens.
A .dash PATH runs its queries as it opens, so each connection it uses needs
agent access too.

Output: {delivered: true, tab_id}; tab_id is null when no SQL was sent.
Delivered means the window has it: read --state for how a run went.

--state opens nothing and prints what the window shows: {schema_version,
active_tab, tabs: [{id, title, path, connection, database, modified, sql?,
result?, withheld?}]}. sql and result are there only for tabs on a
connection with agent access; others have withheld: true, and so does a
result that ran on a connection without it. result is
{status: idle|running|done|failed|cancelled, elapsed_ms, error?, line?,
result_sets?, shown_result_set?, rows_affected?, columns?, rows?,
row_count?, truncated?}: the result set the tab shows, its first 20 rows,
each cell cut at 1,000 characters. --active keeps only the tab in front.

Exit 1 with kind not_running when no window is up, timeout (exit 4) when it
does not answer in time; then nothing was opened.
";

const DBT_HELP: &str = "\
Usage: querent-cli dbt list [--filter TEXT] [--kind KIND] [--project DIR]
       querent-cli dbt show NODE [--project DIR]
       querent-cli dbt lineage NODE [--direction up|down] [--all] [--project DIR]

Reads a dbt project from what dbt wrote in target/ (manifest.json, and
compiled/ after a compile). Runs no dbt and reaches no database. Without
--project, looks for dbt_project.yml here and up to 4 folders below.

NODE is a unique id (model.shop.orders), a name (orders), or source.table
for a source.

list: {project: {name, root, adapter, has_catalog}, nodes: [{unique_id,
kind, name, folder, materialized, tags, relation_name, stale}]}. Models,
sources, seeds and snapshots unless --kind (model, source, seed, snapshot,
test, analysis, macro, exposure). --filter matches part of a name, or
tag:NAME or group:NAME. stale: the file changed since the manifest was written.

show: {project, node: {... as list, description, file, columns: [{name,
type, description}], upstream, downstream, sql?: {text, origin, stale},
sql_error?}}. sql has every ref() and source() resolved: origin compiled
is dbt's own output, rendered is filled in from the manifest. Run it with
querent-cli query against the connection for the project's warehouse.

lineage: {project, node, upstream?: [{unique_id, kind, name, steps}],
downstream?}. Direct parents and children; --all follows every step.

Errors: no_manifest (exit 1) when target/manifest.json is missing: the
user runs dbt parse. unknown_node (exit 2).
";

const ICEBERG_HELP: &str = "\
Usage: querent-cli iceberg catalogs
       querent-cli iceberg tables CATALOG [--namespace NS]
       querent-cli iceberg table CATALOG NS.TABLE
       querent-cli iceberg files CATALOG NS.TABLE [--snapshot ID]
       querent-cli iceberg preview CATALOG NS.TABLE [--snapshot ID] [--limit N]
Each but catalogs takes --timeout SECONDS (default 60).

The Iceberg REST catalogs added in Querent's sidebar, with the credential
it saved. Only catalogs where the user ticked \"Agents\" take the commands
after catalogs; others are refused with agent_access_off (exit 3).

catalogs: {catalogs: [{name, uri, warehouse, agent_access}]}.
tables: {catalog, namespaces: [{namespace, tables}], truncated}; 4 levels
deep, truncated when deeper namespaces were left out.
table: {catalog, location, format_version, current_snapshot, fields: [{id,
name, type, required}], partition: [{name, transform}], properties,
snapshots: [{id, parent, sequence_number, time, operation, summary}]}.
Properties and summary values whose names look like credentials read
<withheld>.
files: {catalog, snapshot, files: [{status, content, path, format,
partition, records, bytes}], file_count, truncated}; the first 1,000.
preview: {catalog, snapshot, columns, rows, row_count, truncated}; the
current snapshot's rows, or --snapshot's, with deletes applied; --limit
defaults to 100, at most 10000. catalogs shows each uri without a user,
password or query.

Errors: unknown_catalog, unknown_table (exit 2); connect (exit 1) when the
catalog cannot be reached.
";

const DEFAULT_LIMIT: usize = 100;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

fn main() -> ExitCode {
    // Logs go to stderr at warn, so stdout stays one JSON object.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_env("QUERENT_CLI_LOG")
                .unwrap_or_else(|_| EnvFilter::new("warn,mssql_tds=off")),
        )
        .init();
    let result = arguments().and_then(|arguments| dispatch(&arguments));
    let result = result.and_then(|text| {
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{text}")?;
        stdout.flush()?;
        Ok(())
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", error.to_json());
            ExitCode::from(error.kind.exit_code())
        }
    }
}

fn arguments() -> Result<Vec<String>, CliError> {
    std::env::args_os()
        .skip(1)
        .map(|argument| {
            argument
                .into_string()
                .map_err(|_| CliError::argument("an argument is not valid UTF-8"))
        })
        .collect()
}

fn dispatch(arguments: &[String]) -> Result<String, CliError> {
    let Some((command, rest)) = arguments.split_first() else {
        return Ok(HELP.trim_end().to_owned());
    };
    let wants_help = rest
        .iter()
        .any(|argument| argument == "--help" || argument == "-h");
    match command.as_str() {
        "--help" | "-h" | "help" => Ok(HELP.trim_end().to_owned()),
        "--version" => Ok(format!("querent-cli {}", env!("CARGO_PKG_VERSION"))),
        "connections" if wants_help => Ok(CONNECTIONS_HELP.trim_end().to_owned()),
        "schema" if wants_help => Ok(SCHEMA_HELP.trim_end().to_owned()),
        "query" if wants_help => Ok(QUERY_HELP.trim_end().to_owned()),
        "profile" if wants_help => Ok(PROFILE_HELP.trim_end().to_owned()),
        "explain" if wants_help => Ok(EXPLAIN_HELP.trim_end().to_owned()),
        "check" if wants_help => Ok(CHECK_HELP.trim_end().to_owned()),
        "open" if wants_help => Ok(OPEN_HELP.trim_end().to_owned()),
        "dbt" if wants_help => Ok(DBT_HELP.trim_end().to_owned()),
        "iceberg" if wants_help => Ok(ICEBERG_HELP.trim_end().to_owned()),
        "dbt" => dbt_command(rest),
        "iceberg" => iceberg_command(rest),
        "check" => check_command(rest),
        "open" => open::send(&open_request(rest)?),
        "connections" => {
            Flags::parse(rest, &[], "connections")?;
            run::list_connections()
        }
        "schema" => {
            let mut flags = Flags::parse(rest, SCHEMA_FLAGS, "schema")?;
            run::run(Request {
                connection: flags.required("--connection")?,
                database: flags.take("--database"),
                timeout: flags.timeout()?,
                work: Work::Schema {
                    table: flags.take("--table"),
                },
            })
        }
        "profile" => {
            let mut flags = Flags::parse(rest, PROFILE_FLAGS, "profile")?;
            let table = flags.required("--table").map_err(|error| {
                error.with_hint("Run querent-cli schema -c NAME to list the tables")
            })?;
            run::run(Request {
                connection: flags.required("--connection")?,
                database: flags.take("--database"),
                timeout: flags.timeout()?,
                work: Work::Profile { table },
            })
        }
        "explain" => {
            let mut flags = Flags::parse(rest, EXPLAIN_FLAGS, "explain")?;
            let sql = flags.sql()?;
            let mode = match flags.take("--plan").as_deref() {
                None | Some("estimated") => PlanMode::Estimated,
                Some("actual") => PlanMode::Actual,
                Some(other) => {
                    return Err(CliError::argument(format!("unknown plan {other:?}"))
                        .with_hint("Use --plan estimated or --plan actual"));
                }
            };
            run::run(Request {
                connection: flags.required("--connection")?,
                database: flags.take("--database"),
                timeout: flags.timeout()?,
                work: Work::Explain { sql, mode },
            })
        }
        "query" => {
            let mut flags = Flags::parse(rest, QUERY_FLAGS, "query")?;
            let sql = flags.sql()?;
            let limit = match flags.take("--limit") {
                None => DEFAULT_LIMIT,
                Some(text) => text
                    .parse::<usize>()
                    .ok()
                    .filter(|limit| *limit > 0)
                    .ok_or_else(|| CliError::argument("--limit takes a whole number above 0"))?,
            };
            let format = flags
                .take("--format")
                .map_or(Ok(Format::Json), |text| Format::try_from(text.as_str()))?;
            run::run(Request {
                connection: flags.required("--connection")?,
                database: flags.take("--database"),
                timeout: flags.timeout()?,
                work: Work::Query { sql, limit, format },
            })
        }
        other => Err(CliError::argument(format!("unknown command {other:?}"))
            .with_hint("Run querent-cli --help")),
    }
}

/// `check FILE [--run] [--timeout SECONDS]`: one positional argument and a switch.
fn check_command(arguments: &[String]) -> Result<String, CliError> {
    let mut file = None;
    let mut run_queries = false;
    let mut timeout = DEFAULT_TIMEOUT;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--run" => run_queries = true,
            "--timeout" => {
                let seconds = arguments
                    .next()
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|seconds| *seconds > 0)
                    .ok_or_else(|| {
                        CliError::argument("--timeout takes a whole number of seconds above 0")
                    })?;
                timeout = Duration::from_secs(seconds);
            }
            flag if flag.starts_with('-') => {
                return Err(CliError::argument(format!("unexpected argument {flag:?}"))
                    .with_hint("Run querent-cli check --help"));
            }
            path if file.is_none() => file = Some(std::path::PathBuf::from(path)),
            _ => return Err(CliError::argument("check takes one file")),
        }
    }
    let file = file.ok_or_else(|| {
        CliError::argument("check needs a file").with_hint("querent-cli check dashboard.dash")
    })?;
    check::check(&file, run_queries, timeout)
}

/// `open`'s flags, switches and paths, which `Flags` does not take.
fn open_request(arguments: &[String]) -> Result<sql_config::handoff::Request, CliError> {
    use sql_config::handoff::{OpenRequest, Request};
    let mut open = OpenRequest::default();
    let (mut state, mut active) = (false, false);
    let mut arguments = arguments.iter();
    let value = |flag: &str, arguments: &mut std::slice::Iter<'_, String>| {
        arguments
            .next()
            .cloned()
            .ok_or_else(|| CliError::argument(format!("{flag} needs a value")))
    };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--state" => state = true,
            "--active" => active = true,
            "--run" => open.run = true,
            "-c" | "--connection" => open.connection = Some(value(argument, &mut arguments)?),
            "--database" => open.database = Some(value(argument, &mut arguments)?),
            "--sql" | "--sql-file" if open.sql.is_some() => {
                return Err(CliError::argument("give --sql or --sql-file once"));
            }
            "--sql" => open.sql = Some(value(argument, &mut arguments)?),
            "--sql-file" => open.sql = Some(read_sql_file(&value(argument, &mut arguments)?)?),
            flag if flag.starts_with('-') => {
                return Err(CliError::argument(format!("unexpected argument {flag:?}"))
                    .with_hint("Run querent-cli open --help"));
            }
            path => open.paths.push(std::path::absolute(path)?),
        }
    }
    if state {
        if open != OpenRequest::default() {
            return Err(CliError::argument(
                "--state opens nothing; give it alone or with --active",
            ));
        }
        return Ok(Request::State { active });
    }
    if active {
        return Err(CliError::argument("--active goes with --state"));
    }
    if open.sql.is_none() && open.paths.is_empty() {
        return Err(CliError::argument("open needs --sql, --sql-file or a path")
            .with_hint("querent-cli open --sql \"select 1\" -c NAME"));
    }
    Ok(Request::Open(open))
}

/// A subcommand's positional arguments, flags with values, and switches.
struct Parsed {
    positional: Vec<String>,
    flags: Flags,
    switches: Vec<&'static str>,
}

fn parse_mixed(
    arguments: &[String],
    known: &[Flag],
    switches: &[&'static str],
    command: &str,
) -> Result<Parsed, CliError> {
    let mut positional = Vec::new();
    let mut values = Vec::new();
    let mut on = Vec::new();
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        if let Some(switch) = switches.iter().find(|switch| **switch == argument) {
            on.push(*switch);
        } else if known.iter().any(|flag| flag.long == argument) {
            values.push(argument.clone());
            let value = arguments
                .next()
                .ok_or_else(|| CliError::argument(format!("{argument} needs a value")))?;
            values.push(value.clone());
        } else if argument.starts_with('-') {
            return Err(
                CliError::argument(format!("unexpected argument {argument:?}"))
                    .with_hint(format!("Run querent-cli {command} --help")),
            );
        } else {
            positional.push(argument.clone());
        }
    }
    Ok(Parsed {
        positional,
        flags: Flags::parse(&values, known, command)?,
        switches: on,
    })
}

/// The positional arguments, exactly `count` of them, named in the error.
fn exactly<const N: usize>(
    positional: Vec<String>,
    names: &str,
    command: &str,
) -> Result<[String; N], CliError> {
    <[String; N]>::try_from(positional).map_err(|_| {
        CliError::argument(format!("{command} takes {names}"))
            .with_hint(format!("Run querent-cli {command} --help"))
    })
}

fn dbt_command(arguments: &[String]) -> Result<String, CliError> {
    let Some((sub, rest)) = arguments.split_first() else {
        return Err(CliError::argument("dbt needs list, show or lineage")
            .with_hint("Run querent-cli dbt --help"));
    };
    let known = [
        Flag {
            long: "--project",
            short: None,
        },
        Flag {
            long: "--filter",
            short: None,
        },
        Flag {
            long: "--kind",
            short: None,
        },
        Flag {
            long: "--direction",
            short: None,
        },
    ];
    let mut parsed = parse_mixed(rest, &known, &["--all"], "dbt")?;
    let project = parsed.flags.take("--project").map(std::path::PathBuf::from);
    let filter = parsed.flags.take("--filter");
    let kind = parsed.flags.take("--kind");
    let direction = parsed.flags.take("--direction");
    let every_step = parsed.switches.contains(&"--all");
    let unexpected = |what: &str| {
        Err(
            CliError::argument(format!("dbt {sub} does not take {what}"))
                .with_hint("Run querent-cli dbt --help"),
        )
    };
    let work = match sub.as_str() {
        "list" => {
            exactly::<0>(parsed.positional, "no NODE", "dbt list")?;
            if direction.is_some() || every_step {
                return unexpected("--direction or --all");
            }
            dbt::DbtWork::List {
                filter,
                kind: kind.as_deref().map(dbt::parse_kind).transpose()?,
            }
        }
        "show" => {
            let [node] = exactly::<1>(parsed.positional, "one NODE", "dbt show")?;
            if filter.is_some() || kind.is_some() || direction.is_some() || every_step {
                return unexpected("--filter, --kind, --direction or --all");
            }
            dbt::DbtWork::Show { node }
        }
        "lineage" => {
            let [node] = exactly::<1>(parsed.positional, "one NODE", "dbt lineage")?;
            if filter.is_some() || kind.is_some() {
                return unexpected("--filter or --kind");
            }
            let directions = match direction.as_deref() {
                None => vec![sql_dbt::Direction::Upstream, sql_dbt::Direction::Downstream],
                Some("up") => vec![sql_dbt::Direction::Upstream],
                Some("down") => vec![sql_dbt::Direction::Downstream],
                Some(other) => {
                    return Err(CliError::argument(format!("unknown direction {other:?}"))
                        .with_hint("Use --direction up or --direction down"));
                }
            };
            dbt::DbtWork::Lineage {
                node,
                directions,
                every_step,
            }
        }
        other => {
            return Err(CliError::argument(format!("unknown dbt command {other:?}"))
                .with_hint("Use dbt list, dbt show or dbt lineage"));
        }
    };
    dbt::run(project.as_deref(), &work)
}

fn iceberg_command(arguments: &[String]) -> Result<String, CliError> {
    let Some((sub, rest)) = arguments.split_first() else {
        return Err(
            CliError::argument("iceberg needs catalogs, tables, table, files or preview")
                .with_hint("Run querent-cli iceberg --help"),
        );
    };
    let known = [
        Flag {
            long: "--namespace",
            short: None,
        },
        Flag {
            long: "--snapshot",
            short: None,
        },
        Flag {
            long: "--limit",
            short: None,
        },
        Flag {
            long: "--timeout",
            short: None,
        },
    ];
    let mut parsed = parse_mixed(rest, &known, &[], "iceberg")?;
    let timed = parsed.flags.0.contains_key("--timeout");
    let timeout = parsed.flags.timeout()?;
    let namespace = parsed.flags.take("--namespace");
    let snapshot = parsed
        .flags
        .take("--snapshot")
        .map(|text| {
            text.parse::<i64>()
                .map_err(|_| CliError::argument("--snapshot takes a snapshot id"))
        })
        .transpose()?;
    let limit = parsed
        .flags
        .take("--limit")
        .map(|text| {
            text.parse::<usize>()
                .ok()
                .filter(|limit| (1..=iceberg::MAX_PREVIEW_ROWS).contains(limit))
                .ok_or_else(|| CliError::argument("--limit takes a whole number from 1 to 10000"))
        })
        .transpose()?;
    let refuse = |what: &str| -> Result<String, CliError> {
        Err(
            CliError::argument(format!("iceberg {sub} does not take {what}"))
                .with_hint("Run querent-cli iceberg --help"),
        )
    };
    let (catalog, work) = match sub.as_str() {
        "catalogs" => {
            exactly::<0>(parsed.positional, "no arguments", "iceberg catalogs")?;
            if namespace.is_some() || snapshot.is_some() || limit.is_some() || timed {
                return refuse("--namespace, --snapshot, --limit or --timeout");
            }
            return iceberg::list_catalogs();
        }
        "tables" => {
            let [catalog] = exactly::<1>(parsed.positional, "CATALOG", "iceberg tables")?;
            if snapshot.is_some() || limit.is_some() {
                return refuse("--snapshot or --limit");
            }
            let namespace = namespace.map(|text| text.split('.').map(str::to_owned).collect());
            (catalog, iceberg::IcebergWork::Tables { namespace })
        }
        "table" | "files" | "preview" => {
            let [catalog, table] = exactly::<2>(parsed.positional, "CATALOG NS.TABLE", "iceberg")?;
            if namespace.is_some() {
                return refuse("--namespace");
            }
            let work = match sub.as_str() {
                "table" if snapshot.is_some() || limit.is_some() => {
                    return refuse("--snapshot or --limit");
                }
                "table" => iceberg::IcebergWork::Table { table },
                "files" if limit.is_some() => return refuse("--limit"),
                "files" => iceberg::IcebergWork::Files { table, snapshot },
                _ => iceberg::IcebergWork::Preview {
                    table,
                    snapshot,
                    limit: limit.unwrap_or(DEFAULT_LIMIT),
                },
            };
            (catalog, work)
        }
        other => {
            return Err(
                CliError::argument(format!("unknown iceberg command {other:?}"))
                    .with_hint("Use catalogs, tables, table, files or preview"),
            );
        }
    };
    iceberg::run(&iceberg::IcebergRequest {
        catalog,
        timeout,
        work,
    })
}

fn read_sql_file(path: &str) -> Result<String, CliError> {
    let text = if path == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text
    } else {
        std::fs::read_to_string(path)
            .map_err(|error| CliError::new(ErrorKind::Io, format!("{path}: {error}")))?
    };
    Ok(text)
}

/// A flag that takes a value, with its short form.
struct Flag {
    long: &'static str,
    short: Option<&'static str>,
}

const SCHEMA_FLAGS: &[Flag] = &[
    Flag {
        long: "--connection",
        short: Some("-c"),
    },
    Flag {
        long: "--database",
        short: None,
    },
    Flag {
        long: "--table",
        short: None,
    },
    Flag {
        long: "--timeout",
        short: None,
    },
];

const PROFILE_FLAGS: &[Flag] = &[
    Flag {
        long: "--connection",
        short: Some("-c"),
    },
    Flag {
        long: "--table",
        short: None,
    },
    Flag {
        long: "--database",
        short: None,
    },
    Flag {
        long: "--timeout",
        short: None,
    },
];

const EXPLAIN_FLAGS: &[Flag] = &[
    Flag {
        long: "--connection",
        short: Some("-c"),
    },
    Flag {
        long: "--plan",
        short: None,
    },
    Flag {
        long: "--sql",
        short: None,
    },
    Flag {
        long: "--sql-file",
        short: None,
    },
    Flag {
        long: "--database",
        short: None,
    },
    Flag {
        long: "--timeout",
        short: None,
    },
];

const QUERY_FLAGS: &[Flag] = &[
    Flag {
        long: "--connection",
        short: Some("-c"),
    },
    Flag {
        long: "--sql",
        short: None,
    },
    Flag {
        long: "--sql-file",
        short: None,
    },
    Flag {
        long: "--database",
        short: None,
    },
    Flag {
        long: "--limit",
        short: None,
    },
    Flag {
        long: "--format",
        short: None,
    },
    Flag {
        long: "--timeout",
        short: None,
    },
];

/// Flag values by long name; every flag takes one value and appears at most once.
#[derive(Debug)]
struct Flags(std::collections::BTreeMap<&'static str, String>);

impl Flags {
    fn parse(arguments: &[String], known: &[Flag], command: &str) -> Result<Self, CliError> {
        let mut values = std::collections::BTreeMap::new();
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let Some(flag) = known
                .iter()
                .find(|flag| flag.long == argument || flag.short == Some(argument.as_str()))
            else {
                return Err(
                    CliError::argument(format!("unexpected argument {argument:?}"))
                        .with_hint(format!("Run querent-cli {command} --help")),
                );
            };
            let Some(value) = arguments.next() else {
                return Err(CliError::argument(format!("{} needs a value", flag.long)));
            };
            if values.insert(flag.long, value.clone()).is_some() {
                return Err(CliError::argument(format!("{} is given twice", flag.long)));
            }
        }
        Ok(Self(values))
    }

    fn take(&mut self, long: &str) -> Option<String> {
        self.0.remove(long)
    }

    fn required(&mut self, long: &'static str) -> Result<String, CliError> {
        self.take(long).ok_or_else(|| {
            CliError::argument(format!("{long} is required"))
                .with_hint("Run querent-cli connections to see the saved names")
        })
    }

    /// The statement from `--sql` or `--sql-file`, exactly one of them.
    fn sql(&mut self) -> Result<String, CliError> {
        match (self.take("--sql"), self.take("--sql-file")) {
            (Some(sql), None) => Ok(sql),
            (None, Some(path)) => read_sql_file(&path),
            (Some(_), Some(_)) | (None, None) => Err(CliError::argument(
                "pass exactly one of --sql and --sql-file",
            )),
        }
    }

    fn timeout(&mut self) -> Result<Duration, CliError> {
        match self.take("--timeout") {
            None => Ok(DEFAULT_TIMEOUT),
            Some(text) => text
                .parse::<u64>()
                .ok()
                .filter(|seconds| *seconds > 0)
                .map(Duration::from_secs)
                .ok_or_else(|| {
                    CliError::argument("--timeout takes a whole number of seconds above 0")
                }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(arguments: &[&str]) -> Vec<String> {
        arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect()
    }

    #[test]
    fn explain_takes_a_known_plan_and_refuses_writes_first() {
        let error = dispatch(&strings(&[
            "explain", "-c", "x", "--sql", "select 1", "--plan", "nonsense",
        ]))
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Argument);
        let error = dispatch(&strings(&[
            "explain",
            "-c",
            "x",
            "--plan",
            "actual",
            "--sql",
            "delete from t",
        ]))
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotReadOnly);
        let error = dispatch(&strings(&[
            "query",
            "-c",
            "x",
            "--sql",
            "select pg_terminate_backend(1)",
        ]))
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotReadOnly);
    }

    #[test]
    fn flags_take_one_value_each_and_reject_strangers() {
        let mut flags = Flags::parse(
            &strings(&["-c", "warehouse", "--sql", "select 1"]),
            QUERY_FLAGS,
            "query",
        )
        .unwrap();
        assert_eq!(flags.take("--connection").as_deref(), Some("warehouse"));
        assert_eq!(flags.timeout().unwrap(), DEFAULT_TIMEOUT);
        let error = |arguments: &[&str]| {
            Flags::parse(&strings(arguments), QUERY_FLAGS, "query")
                .unwrap_err()
                .message
        };
        assert!(error(&["--sqll", "x"]).contains("unexpected"));
        assert!(error(&["--sql"]).contains("needs a value"));
        assert!(error(&["--sql", "a", "--sql", "b"]).contains("twice"));
    }

    #[test]
    fn a_write_is_refused_before_any_connection_is_looked_up() {
        let error = dispatch(&strings(&[
            "query",
            "-c",
            "no such connection",
            "--sql",
            "delete from orders",
        ]))
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotReadOnly);
        assert_eq!(error.kind.exit_code(), 3);
        let error = dispatch(&strings(&[
            "query", "-c", "x", "--sql", "select 1", "--limit", "0",
        ]))
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Argument);
        assert_eq!(
            dispatch(&strings(&["nope"])).unwrap_err().kind,
            ErrorKind::Argument
        );
        let error = dispatch(&strings(&[
            "explain",
            "-c",
            "no such connection",
            "--sql",
            "drop table orders",
        ]))
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotReadOnly);
        let error = dispatch(&strings(&["profile", "-c", "x"])).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Argument);
        assert!(error.message.contains("--table"));
    }
}
