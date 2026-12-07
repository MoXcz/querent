# Querent dashboard files (`.dash`)

A `.dash` file holds queries on connections saved in Querent and the panels that show their results. Querent opens it in a window of its own. Check every edit with `querent-cli check FILE --run`.

```text
dashboard {
  title      = "Orders"
  connection = "warehouse"   # a saved connection; a query can name its own
  row_limit  = 5000          # rows each query keeps, default 10000
}

query "totals" {
  sql = <<SQL
    select sum(amount) as revenue, count(*) as orders
    from orders
    where $channel
  SQL
}

query "by_channel" {
  sql = <<SQL
    select channel, sum(amount) as revenue
    from orders
    group by channel
  SQL
}

plot "revenue" {
  type   = "card"
  query  = query.totals
  value  = revenue
  title  = "Revenue"
  note   = "all time"
  format = "currency"
  tone   = "accent"
}

plot "channels" {
  type  = "bar"
  query = query.by_channel
  x     = channel
  y     = revenue
  title = "Revenue by channel"
}

filter "channel" {
  plot = plot.channels
}
```

## Syntax

- `//` and `#` start a comment.
- Text goes in double quotes. SQL goes in a `<<SQL` heredoc, which ends at a line that holds only `SQL`.
- Columns are written bare (`revenue`), or in quotes when the name has spaces (`"Order Date"`).
- References are `query.NAME` and `plot.NAME`.

## Blocks

| Block | Attributes |
| --- | --- |
| `dashboard` (one, no name) | `title`, `connection`, `database`, `row_limit` |
| `query "name"` | `sql` (required), `connection`, `database` |
| `plot "name"` | `type` (required), `title`, `query`, `x`, `y`, `series`, `aggregate`, `value`, `note`, `text`, `format`, `currency`, `tone`, `width` |
| `filter "name"` | `plot` (required), `column` |

Each query must be one statement that only reads: `SELECT`, `WITH … SELECT`, `VALUES` or `TABLE`. It uses the SQL dialect of its connection's driver.

## Plot types

| `type` | Needs | Shows |
| --- | --- | --- |
| `text` | `text` | a note; runs no query |
| `card` | `query`, `value` | one number from the first row. `note` is either text in quotes or a column of that row. |
| `table` | `query` | the first 100 rows |
| `bar`, `stacked_bar`, `line`, `area`, `pie` | `query`, `x` | `y` combined for each `x` by `aggregate` (`sum`, `average`, `count`, `min`, `max`). Without `y`, rows are counted. `series` splits the result. |
| `scatter` | `query`, `x`, `y` | one dot per row |
| `histogram` | `query`, `x` (numbers) | rows counted in equal ranges |
| `heatmap` | `query`, `x`, `series` | `series` values down the side, shaded by `y` |

- `width` is out of 12 columns. Cards default to 3, charts to 6, and tables and text to 12.
- A card's `format` is one of:
  - `plain`
  - `number`
  - `integer`
  - `percent`
  - `currency`, with `currency = "€"`; the default is `$`
  - `bytes`
  - `duration`, in seconds

  A `number`, `integer` or `currency` value longer than 12 characters shows as millions, billions or trillions (`$3.75B`).
- `tone` is one of `neutral`, `accent`, `success`, `warning` or `danger`.

## Filters

- A `filter` makes its plot clickable. Only `bar`, `stacked_bar`, `line`, `area` and `heatmap` plots can set a filter.
- A click on one of the plot's X values replaces `$NAME` in every query with `("column" = 'value')`. With nothing picked, `$NAME` becomes `(1 = 1)`.
- The column is the plot's `x`, unless the filter names one with `column`.
- Write `$NAME` where a condition goes, such as `where $channel` or `and $channel`. Inside a quoted string, a comment or a `$$` string it is left as it is.

## Notebooks

A `.sql` file can be shown as a dashboard with **Open as notebook** in Querent's command palette. A line starting with `-- %%` starts a cell, and the words after it choose the plot. A cell with nothing after `-- %%` is a table.

```sql
-- %% bar x=channel y=revenue title="Revenue by channel"
select channel, sum(amount) as revenue from orders group by channel

-- %%
select * from orders order by id desc limit 20
```
