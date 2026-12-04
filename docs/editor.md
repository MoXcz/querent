# Editor

## Explorer

Click a connection to use it in the current tab and expand its databases (warehouses and lakehouses on Fabric). The tab's database picker lists the same databases; type to filter it, or type a name that is not listed and pick "Use …".

Expand a database to browse its tables, views, procedures and functions.

- Right-click for Select Top 1000 Rows, Script as SELECT or CREATE, and Copy name.
- Double-click to insert a name at the cursor.

On SQL Server and PostgreSQL an expanded table lists its keys, checks and indexes under its columns. Its CREATE script includes them, with defaults, identity and computed columns. The script leaves out a default constraint's own name, triggers, partitioning, and XML, spatial and hash indexes; a PostgreSQL `serial` column is written as an identity column.

## Results

Above the grid sit a tab per result set, Chart, Profile, Plan, Messages, the row count, and an Export menu for CSV and JSON.

| To | Do |
| --- | --- |
| Move with the keyboard | arrow keys, or vim keys ([Vim](vim.md#results-grid)) |
| Keep only matching rows | type in "Filter rows" under the grid |
| Sort | click the button that shows in a column's header and pick ascending or descending (NULL first, numbers by value); pick it again to undo |
| Keep only some values of a column | click the same button, tick the values and press Apply (after a search, Apply keeps only the ticked matches); a mark in the header shows the filter. A new run clears it |
| Select cells | click a cell, then drag or Shift-click to another; a border marks the rectangle |
| Select whole rows | click a row number; drag down the numbers or Shift-click another for more |
| Select the whole result | click the empty corner above the row numbers |
| Describe a column | click its name: count, nulls, distinct values, sum, average, standard deviation, minimum, quartiles and maximum, or the most common value of a column that is not all numbers; Shift-click another name selects the columns between |
| Add up cells | select two or more; their count, sum and average show under the grid; text counts too, but the sum and average cover only the numbers |
| Copy the selected cells | `Ctrl+C`; `Ctrl+Shift+C` adds a line of their column names (Cmd on macOS), or right-click |
| Copy a row, with or without column names, or every row | right-click a row |
| See a value longer than 500 characters | right-click a row and view its full values; each has a Copy button |

The exports and "Copy all rows" write the rows the grid shows, in its order. Copied cells and rows are tab-separated, so they paste into Excel or Google Sheets one value per cell. In the grid, `Ctrl+Shift+C` copies; it cancels a running query everywhere else in the tab.

### Chart

The **Chart** tab draws the rows the grid shows, so filters apply to it. Auto picks the chart and its columns: a line over dates, bars over categories, dots over numbers. The menus change one part at a time.

| Menu | Picks |
| --- | --- |
| Chart | Auto, Bar, Stacked bar, Line, Area, Scatter, Pie, Histogram or Heatmap |
| X | the column along the axis, or the pie's slices |
| Y | the number measured, or Rows to count them |
| Sum | how the rows that share an X combine: Sum, Average, Count, Min or Max |
| Split | a column whose values each get a series |

A **stacked bar** piles each X's series into one bar; the tooltip adds their total. A **histogram** counts rows in about √n equal ranges of a number X, with round edges, and ignores Y; a Split stacks its counts. A **heatmap** puts X across and the Split's values down, shading each cell from the smallest value to the largest (up to 40 rows), so it needs a Split.

A scatter chart draws each row and combines nothing. What a chart leaves out or merges is said next to its title: up to 8 series, 100 categories, 1,500 points on a line and 4,000 dots, and loaded rows only when the row limit cut the result.

### Profile

The **Profile** tab describes every column at once: count, nulls, distinct values, minimum, the 25%, 50% and 75% quartiles of number columns, maximum, and for number columns the distribution of the loaded rows over 24 equal ranges. It first covers the loaded rows. **Profile on server** runs the last query again inside one aggregate query per 48 columns, so the numbers cover every row the server has; Cancel stops it there. The button is also under a selected column's statistics, and in the command palette.

Only a run of one `SELECT` that returned one result can be profiled on the server, since the statement runs again. SQL Server cannot profile a query that ends in `ORDER BY`, starts with `WITH`, or returns two columns with one name or a column with none, since it wraps the query in a CTE. A type with no order (`bit`, `uuid` on PostgreSQL) gets no minimum or maximum, and one with no equality (`xml`, `json`) no distinct count.

### Plan

**Explain** in the toolbar, or "Explain statement" in the command palette, shows the estimated plan of the selection or the statement under the cursor; nothing runs. Each step shows its table or index, a condition, its estimated rows, and a bar for its own share of the total cost. **Copy plan** copies the plan as the server sent it.

| Database | Asks for | Costs and rows |
| --- | --- | --- |
| SQL Server, Fabric | `SET SHOWPLAN_XML ON`, then the batch | yes |
| PostgreSQL | `EXPLAIN (FORMAT JSON)` | yes |
| SQLite | `EXPLAIN QUERY PLAN` | no |
| Snowflake | `EXPLAIN USING JSON` | partitions and bytes in the step's text |

PostgreSQL, SQLite and Snowflake explain one statement at a time.

**Run for actual plan** in the Plan tab, or "Explain statement with an actual run" in the command palette, runs the statement and shows each step's actual rows next to the estimate, its time, and bars for its own share of the time. It takes one statement that only reads, and works on SQL Server and Fabric (`SET STATISTICS XML ON`) and PostgreSQL (`EXPLAIN (ANALYZE, FORMAT JSON)`); SQLite and Snowflake have none.

### Errors

When the server reports where a statement failed, the error starts with the tab's line number and a button jumps to that line. **Copy error** puts the whole message on the clipboard, and under Messages **Copy messages** copies them all. Error notifications have a **Copy** button too. SQL Server and PostgreSQL report a line for most errors; SQLite and Snowflake only for syntax errors.

### Open transactions

The status line starts with "Open transaction" when a run on SQL Server, PostgreSQL or SQLite left one open on the tab's connection. Closing that tab or the window then asks first, because the server rolls the transaction back.

### Row limit

With a row limit set in Settings, a single read-only statement stops on the server once the limit is reached. These still read to the end and keep only the first rows, so nothing they write is cut short:

- a script with several statements
- a statement calling a function that is not a common built-in, since it might write
- a run inside an open transaction

## Completion

While you type, a menu offers tables after `from` and `join`, the columns of `alias.`, and keywords. Tab or Enter accepts the selected entry; `Ctrl+N` and `Ctrl+P` or the arrow keys move through the menu. Hover over a table or column to see its columns or type.

On SQL Server, Fabric and Snowflake, names can reach into another database on the same connection: after `from`, the menu also offers database names, `DBBI_RH.` offers that database's schemas, and `DBBI_RH.dbo.` its tables. Columns of `DBBI_RH.dbo.WB_Empleados e` complete after `e.`. The other database's names load the first time you use it, so the menu fills in a moment later.

Tables and columns are read once per database in the background; "Refresh schema" in the command palette reads them again. PostgreSQL, SQLite and Snowflake tabs also underline syntax errors.

A language server can add its own completions; see [Settings](settings.md#language-servers).

## Files

A tab can hold a `.sql` file. Open one with `Ctrl+O` or by dropping it on the window. The tab title is the file name, with `*` while it has unsaved changes; closing it then asks first.

| Encoding read | When |
| --- | --- |
| UTF-8 | by default |
| UTF-16 | the file starts with a byte order mark, as SQL Server Management Studio writes them |
| Windows-1252 | the file is not valid UTF-8 |

Files are always saved as UTF-8.

When another program changes a tab's file, the tab takes the new text the next time you switch to it or back to the app. A tab with changes of its own keeps them and warns that saving will overwrite the file.

## Session and history

Tabs and their text come back after a restart, from `~/.config/querent/session.json`. Every run is kept in `history.jsonl` next to it, except statements that look like they set a password; the tab's own text is still saved with the session.

Both files are readable only by you, since queries can hold sensitive values. "Clear query history" in the command palette empties the history.

## Without the UI

```sh
cargo run -p sql_db --example query -- "<connection string>" "select top 10 * from sys.tables"
```
