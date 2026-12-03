//! `querent-cli`: Querent's saved connections, their schemas and read-only
//! queries as JSON, for agents. Errors are JSON on stderr with a stable exit code.

mod error;
mod output;
mod run;

use std::io::{Read as _, Write as _};
use std::process::ExitCode;
use std::time::Duration;

use tracing_subscriber::EnvFilter;

use crate::error::{CliError, ErrorKind};
use crate::output::Format;
use crate::run::{Request, Work};

const HELP: &str = "\
querent-cli: Querent's saved connections for agents, read-only

Usage:
  querent-cli connections                    Saved connections, without secrets
  querent-cli schema -c NAME [OPTIONS]       Tables, views and their columns
  querent-cli query -c NAME --sql SQL [...]  Run one reading statement
  querent-cli --version

Run `querent-cli <command> --help` for its options. Output is one JSON
object on stdout. An error is {\"error\": {kind, message, hint?}} on stderr.

Exit codes: 0 done; 1 failed (kinds config, auth, connect, sql,
connection_lost, io); 2 a mistake in the call (argument, unknown_connection,
unknown_table); 3 refused (agent_access_off, not_read_only); 4 timeout;
130 Ctrl+C. A timeout and Ctrl+C cancel the query on the server.

A connection is only usable here once the user ticks \"Agents\" in its
settings in Querent; marking it Production turns that off.
";

const CONNECTIONS_HELP: &str = "\
Usage: querent-cli connections

Output: {connections: [{name, driver, environment, agent_access,
read_only_enforced, note?}]}. agent_access is off or read_only; only
read_only connections take schema and query. read_only_enforced is true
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
        "query" => {
            let mut flags = Flags::parse(rest, QUERY_FLAGS, "query")?;
            let sql = match (flags.take("--sql"), flags.take("--sql-file")) {
                (Some(sql), None) => sql,
                (None, Some(path)) => read_sql_file(&path)?,
                (Some(_), Some(_)) | (None, None) => {
                    return Err(CliError::argument(
                        "pass exactly one of --sql and --sql-file",
                    ));
                }
            };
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
    }
}
