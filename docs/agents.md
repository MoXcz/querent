# Agents

`querent-cli` lets a coding agent use the connections saved in Querent: list them, read a schema, and run one query that only reads. It prints one JSON object and never writes.

## Install

The Windows installer puts `querent-cli` beside Querent and can add that folder to PATH. Otherwise, in Querent, run **Install querent-cli** from the command palette, or press Install under Settings > Updates. It downloads the `querent-cli` built for the same version, checks its minisign signature, and puts it in `~/.local/bin` on Linux or `%LOCALAPPDATA%\Programs\Querent` on Windows; the notification says when that folder is not on `PATH`. Each Querent update replaces that copy too.

Each release also has the bare binaries (`querent-cli-vX.Y.Z-x86_64-linux`, `querent-cli-vX.Y.Z-x86_64-windows.exe`) with `.sha256` and `.minisig` files, for installing by hand.

To build it instead:

```sh
cargo build --release -p querent-cli    # target/release/querent-cli
```

## Turn it on per connection

Edit the connection in Querent and tick **Agents**. Until then `schema` and `query` refuse it with `agent_access_off`. Ticking **Production** turns Agents off; tick it again to allow an agent on a production connection.

| Driver | What stops a write |
| --- | --- |
| PostgreSQL | the statement check, and every transaction starts read-only (`default_transaction_read_only`) |
| SQLite | the statement check, and the file is opened read-only |
| SQL Server, Fabric, Snowflake | the statement check only; save the connection with a login that has no write rights |

The statement check accepts one `SELECT`, `WITH … SELECT`, `VALUES` or `TABLE` statement. On SQL Server, Fabric and Snowflake it also refuses a call to a function it does not know, since the server would not stop that function from writing, so some reads are refused there too. On PostgreSQL and SQLite the server refuses writes itself, so any function may be called, except a list that acts outside the transaction (`pg_terminate_backend`, `dblink_exec`, `set_config`, advisory locks and the like). The list is best-effort: save the connection with a login that has no rights to such functions. `--plan actual` runs the statement, so it always takes only known functions.

## Commands

```sh
querent-cli connections
querent-cli schema -c warehouse
querent-cli schema -c warehouse --table sales.orders
querent-cli query -c warehouse --sql "select top 10 * from sales.orders" --limit 20
querent-cli query -c warehouse --sql-file report.sql --format md
querent-cli profile -c warehouse --table sales.orders
querent-cli explain -c warehouse --sql "select * from sales.orders where id = 7"
querent-cli check reports/orders.dash --run
querent-cli open -c warehouse --sql "select top 10 * from sales.orders" --run
querent-cli open --state
querent-cli dbt show fct_orders --project ~/analytics
querent-cli iceberg preview lake demo.services --limit 20
```

`connections` lists each saved connection with its `group` (the user's sidebar section, or `null`), `driver`, `environment` and `agent_access`; only `read_only` ones take the other commands, in whatever group. `query` returns `columns` with their types, `rows`, `row_count`, `truncated` (the server had more rows than `--limit`, default 100) and `elapsed_ms`. `--timeout SECONDS` (default 60) and Ctrl+C cancel the query on the server.

`profile` looks the table up in the catalog, then computes on the server each column's `count`, `nulls`, `distinct`, `min`, `max` and, for numbers, `quartiles` (`p25`, `p50`, `p75`). `explain` checks the statement as `query` does and returns the plan as a tree of `{operator, object, detail, cost, rows, children}`; with the default estimated plan nothing runs. SQLite and Snowflake estimate no cost or rows. `--plan actual` runs the statement and adds `actual_rows` and `actual_ms` to each step, on SQL Server, Fabric and PostgreSQL. `check FILE` validates a [dashboard](dashboards.md) file without a database; `--run` also runs its queries, read-only, on connections with agent access, and checks each plot's columns. A file with errors exits 1 with kind `invalid_dashboard` and a `diagnostics` list of `{severity, line, message}`. `--help` on each command lists its options and output.

## dbt and Iceberg

`querent-cli dbt` reads a dbt project from what dbt wrote in `target/`, as the dbt sidebar does: no dbt install and no database. `dbt list` gives the models, sources, seeds and snapshots (`--filter`, `--kind`); `dbt show NODE` gives a node's columns, its direct parents and children, and its SQL with every `ref()` and `source()` resolved, ready for `query`; `dbt lineage NODE` follows parents and children, every step with `--all`. Without `--project` it looks for `dbt_project.yml` in the current folder and up to four below. A project with no `target/manifest.json` exits 1 with `no_manifest`: run `dbt parse`.

`querent-cli iceberg` reads the REST catalogs added in the Iceberg sidebar, with their saved credentials. Tick **Agents** in a catalog's dialog first; other catalogs are refused with `agent_access_off`. `iceberg catalogs` lists them all; `tables CATALOG`, `table CATALOG NS.TABLE` (fields, partitioning, properties, snapshots), `files CATALOG NS.TABLE` and `preview CATALOG NS.TABLE` (the first rows, deletes applied) read one; `--snapshot ID` reads an earlier snapshot. Table properties whose names suggest a credential read `<withheld>`.

## Working in the open window

`open` hands the running Querent window SQL for a new tab, or files to open, so you see an agent's work and carry on from it. `--run` also runs the SQL there; it needs a connection with **Agents** ticked, and SQL that passes the statement check with only known functions on every database, since the tab's session is not opened read-only. A `.dash` file runs its queries as it opens, so `open` refuses one whose connections do not all have **Agents** ticked. `open --state` prints the window's tabs: id, title, file and connection, and for tabs on a connection with **Agents** ticked, their SQL and the first 20 rows of their result. A result that ran on another connection before the tab was switched stays withheld, and so do tabs on other connections (`withheld: true`).

The window listens on a port on `127.0.0.1` only, and writes the port with a random token to `endpoint.json` in the config folder: owner-only on Linux and macOS, and under your user profile on Windows. A request without the token is refused. With no window running, `open` exits 1 with `not_running`; a `timeout` means nothing was opened.

## Errors

An error is `{"error": {"kind", "message", "hint"}}` on stderr; `invalid_dashboard` adds `diagnostics`.

| Exit | Kinds |
| --- | --- |
| 0 | done |
| 1 | `config`, `auth`, `connect`, `sql`, `connection_lost`, `io`, `invalid_dashboard`, `not_running`, `no_manifest` |
| 2 | `argument`, `unknown_connection`, `unknown_table`, `unknown_node`, `unknown_catalog` |
| 3 | `agent_access_off`, `not_read_only` |
| 4 | `timeout` |
| 130 | `interrupted` (Ctrl+C) |

Secrets come from the keychain or `secrets.toml`, as in the app; `connections` never prints them. Entra sign-in reuses the token the app saved; a sign-in prompt goes to stderr.

## Agent skill

[`skills/querent/SKILL.md`](../skills/querent/SKILL.md) tells an agent how to use the CLI and write dashboards; `references/` holds the `.dash` syntax. Copy the whole folder into the agent's skills folder, such as `~/.claude/skills/` or `~/.agents/skills/`.
