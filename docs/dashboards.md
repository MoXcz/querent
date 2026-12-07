# Dashboards

A `.dash` file describes a dashboard: queries on your saved connections, and the cards, charts, tables and text that show them. Open one with `Ctrl+O`, from the file tree, or as `querent orders.dash`; it opens in a window of its own. [`docs/examples/orders.dash`](examples/orders.dash) is a complete one.

```text
dashboard {
  title = "Orders"
  connection = "warehouse"      # a saved connection; a query can name its own
  row_limit = 5000              # rows each query keeps, default 10,000
}

query "totals" {
  sql = <<SQL
    select sum(amount) as revenue, count(*) as orders
    from orders
    where $channel
  SQL
}

plot "revenue" {
  type   = "card"
  query  = query.totals
  value  = revenue
  title  = "Revenue"
  format = "currency"
  tone   = "accent"
}

plot "channels" {
  type  = "bar"
  query = query.by_channel
  x     = channel
  y     = revenue
}

filter "channel" {
  plot = plot.channels
}
```

`//` and `#` start a comment. Text goes in quotes, SQL in a `<<SQL` heredoc that ends at a line holding `SQL` alone, and columns are written bare (`revenue`) or in quotes (`"Order Date"`).

## Blocks

| Block | Attributes |
| --- | --- |
| `dashboard` | `title`, `connection`, `database`, `row_limit` |
| `query "name"` | `sql` (required), `connection`, `database` |
| `plot "name"` | `type` (required), `title`, `query`, `x`, `y`, `series`, `aggregate`, `value`, `note`, `text`, `format`, `currency`, `tone`, `width` |
| `filter "name"` | `plot` (required), `column` |

## Plots

| `type` | Needs | Shows |
| --- | --- | --- |
| `text` | `text` | a note; runs no query |
| `card` | `query`, `value` | one number from the first row, with `note`: text in quotes, or a column of that row |
| `table` | `query` | the first 100 rows |
| `bar`, `stacked_bar`, `line`, `area`, `pie` | `query`, `x` | `y` combined per `x` by `aggregate` (`sum`, `average`, `count`, `min`, `max`); without `y`, rows are counted; `series` splits |
| `scatter` | `query`, `x`, `y` | one dot per row |
| `histogram` | `query`, `x` (numbers) | rows counted in equal ranges |
| `heatmap` | `query`, `x`, `series` | `series` values down, shaded by `y` |

`width` is out of 12 columns: cards default to 3, charts to 6, tables and text to 12. A card's `format` is `plain`, `number`, `integer`, `percent`, `currency` (with `currency = "€"`, default `$`), `bytes` or `duration` (seconds). A number, integer or currency longer than 12 characters is shortened to millions, billions or trillions (`$3.75B`). `tone` is `neutral`, `accent`, `success`, `warning` or `danger`.

## Filters

A filter makes a plot clickable. A click on one of its X values replaces `$name` in every query that writes it with `"column" = 'value'`, and runs those queries again; with nothing picked, `$name` is `(1 = 1)`. The column is the plot's `x` unless the filter names one. A `$name` inside a quoted string, a comment or a `$$` string is left as it is. The pick shows above the dashboard; click it, or the same value again, to clear it. Bar, stacked bar, line, area and heatmap plots can set a filter.

## Running

Queries run when the dashboard opens, when the file changes on disk, and on **Refresh**; never on a timer. At most four run at once, each on its own connection, and each keeps at most `row_limit` rows. Closing the window cancels the ones still running on the server.

A dashboard only reads: each query must be one `SELECT`, `WITH … SELECT`, `VALUES` or `TABLE` statement, and PostgreSQL and SQLite connections are opened read-only. On SQL Server, Fabric and Snowflake a call to a function the check does not know is refused, as for [agents](agents.md).

**Export HTML** saves the dashboard as it stands, with its charts drawn as SVG, as one file to share.

Errors in the file show at the top of the window with their line. `querent-cli check orders.dash` reports them without opening it, and `--run` also runs the queries and checks each plot's columns ([Agents](agents.md#commands)).

## From the editor

**Copy chart as dashboard plot**, in the Chart tab or the command palette, copies the last query and its chart as a `query` and a `plot` block.

**Open as notebook** in the command palette shows a tab's SQL as a dashboard on the tab's connection, one panel per cell. A line starting with `-- %%` begins a cell, and the words after it pick the plot; with none, the cell is a table.

```sql
-- %% bar x=channel y=revenue title="Revenue by channel"
select channel, sum(amount) as revenue from orders group by channel

-- %%
select * from orders order by id desc limit 20
```

A notebook from a saved file follows the file: saving it reloads the window.
