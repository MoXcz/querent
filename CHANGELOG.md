# Changelog

Querent shows a version's section once, at the first start after an update, and under "What's new" in the command palette. The release job copies the same section into the GitHub release, and fails when the tag has no section here.

## Unreleased

### Agents

- `querent-cli dbt list`, `dbt show` and `dbt lineage` read a dbt project from `target/`, as the dbt sidebar does: its models and sources, a model's columns and its SQL with `ref()` resolved, and its lineage. No dbt install or database is needed.
- `querent-cli iceberg catalogs`, `tables`, `table`, `files` and `preview` read the Iceberg catalogs saved in Querent. A catalog needs the new **Agents** box ticked in its dialog first.
- New error kinds: `unknown_node` and `unknown_catalog` (exit 2), `no_manifest` (exit 1).

## 0.13.0

### Connections

- Connection groups: named, collapsible sections of the database sidebar for a long list of connections (Prod, Dev, Clients, Agents). Pick or type a group in the connection form, or right-click a connection > Move to group. Right-click a group to rename or ungroup it. Closing a group keeps its connections connected, and the sidebar remembers which groups are closed.
- Connections an agent may use show a small Agents tag.

### Agents

- `querent-cli connections` adds each connection's `group`, or `null`.

## 0.12.2

### Database explorer

- With By schema on, the tree shows database, then schema, then that schema's Tables, Views, Stored Procedures and Functions, so one schema's tables and views sit together. Kinds a schema has none of are left out. Flat is unchanged.
- While filtering, the folders holding a match open by themselves.

## 0.12.1

### Dashboards

- Hovering one chart of a dashboard no longer draws a dot in another chart, and its tooltip stays while the pointer is on it.
- An exported dashboard shows each value on hover, lines included.

## 0.12.0

### Agents

- `querent-cli open` hands the running Querent window SQL for a new tab, with `-c` and `--database`, or files to open; `--run` also runs the SQL there, on a connection with Agents ticked and only with reading SQL. The command prints the new tab's id.
- `querent-cli open --state` prints the window's tabs, and for tabs on a connection with Agents ticked, their SQL and the first 20 rows of their result. `--active` keeps the tab in front.
- The window listens on `127.0.0.1` only, behind a random token in an owner-only `endpoint.json` in the config folder. With no window running, `open` exits 1 with the new kind `not_running`.
- The agent skill carries the dashboard syntax in `skills/querent/references/`, so the folder works on its own.

### Dashboards

- A card's number longer than 12 characters shows as millions, billions or trillions (`$3.75B`) instead of wrapping.

## 0.11.0

### Dashboards

- A `.dash` file describes a dashboard: queries on your saved connections, each on its own, and cards, charts, tables and text that show them. Open one with `Ctrl+O`, from the file tree, or as `querent orders.dash`; it opens in its own window. See `docs/dashboards.md` and `docs/examples/orders.dash`.
- Cards format their number as currency, percent, bytes, a duration or a plain number, with a note and a colored edge.
- A `filter` makes a chart clickable: a click on a bar narrows every query that writes `$name` to that value.
- Queries run on open, on Refresh and when the file changes on disk, never on a timer; at most four at once, each read-only and capped at the file's row limit. Closing the window cancels them on the server.
- **Export HTML** saves the dashboard as one file with its charts as SVG.
- **Open as notebook** shows a tab's `-- %%` cells as a dashboard, one panel per cell.
- **Copy chart as dashboard plot** copies the last query and its chart as `.dash` blocks.
- `querent` opens the files named on its command line.

### Agents

- `querent-cli check FILE` reports a dashboard's problems with their lines; `--run` also runs its queries and checks each plot's columns.

## 0.10.0

### Charts

- **Stacked bar** piles each X's series into one bar, with their total in the tooltip.
- **Histogram** counts rows in equal ranges of a number column, with round edges; a Split stacks the counts.
- **Heatmap** puts X across and the Split's values down, and shades each cell by its value.

### Profiles and plans

- The Profile tab draws the distribution of each number column's loaded values.
- **Run for actual plan** in the Plan tab runs one reading statement and shows each step's actual rows and time beside the estimate, on SQL Server, Fabric and PostgreSQL.

### Agents

- On PostgreSQL and SQLite connections, `querent-cli` lets a query call any function, since the server refuses writes there. On SQL Server, Fabric and Snowflake more common read-only functions pass the check.
- `querent-cli explain --plan actual` returns the actual plan.

## 0.9.2

- Querent has an icon: a database cylinder whose tail makes it a Q. It shows on the Windows program and installer, in the taskbar, and in the Linux app launcher after `scripts/install-linux.sh`.

## 0.9.1

### Window

- On Linux and Windows, Querent draws its own title bar with the sidebar toggle and Settings: drag it to move the window, double-click it to maximize, and use its window buttons. On GNOME this gives Querent a title bar and buttons it did not have. **System title bar** in Settings lets the Linux window manager draw them instead. macOS keeps its native title bar. `Ctrl+Shift+B` still shows or hides the sidebar.

### Windows

- A per-user installer, `querent-vX.Y.Z-x86_64-windows-setup.exe`, needs no administrator rights. It installs Querent and `querent-cli` into `%LOCALAPPDATA%\Programs\Querent`, adds a Start menu entry, and can add the folder to PATH. Updates replace both programs there.

### Other

- Profiles group the digits of number minimums and maximums.
- Built with Rust 1.100 and the newest versions of every dependency, including gpui-kit 0.12.

## 0.9.0

### Profiles

- A **Profile** tab above the results describes every column at once: count, nulls, distinct values, minimum, quartiles and maximum of the loaded rows.
- **Profile on server** computes the same over every row the server has, by running the query again inside aggregates; Cancel stops it on the server. It is also under a selected column's statistics.

### Plans

- **Explain** in the toolbar shows the estimated plan of the statement under the cursor in a **Plan** tab, without running it: each step with its table, condition, estimated rows and a bar for its share of the cost. SQL Server and Fabric, PostgreSQL, SQLite and Snowflake are supported.

### Agents

- `querent-cli profile -c NAME --table TABLE` profiles a table on the server, and `querent-cli explain -c NAME --sql ...` returns the estimated plan of one reading statement.

## 0.8.2

- **Install querent-cli** in the command palette, or Install under Settings > Updates, downloads `querent-cli` for this version, checks its signature, and puts it in `~/.local/bin` on Linux or `%LOCALAPPDATA%\Programs\Querent` on Windows. Each Querent update replaces it too.
- Releases carry `querent-cli` as a bare signed binary, and the archives hold only Querent again.

## 0.8.1

- The release archives include `querent-cli`, and `scripts/install-linux.sh` installs it next to Querent. An update replaces `querent-cli` too when it sits in the same folder as Querent.
- Querent keeps a log in `logs/querent.log` in its config folder, up to four files of 2 MB. It holds no SQL, connection strings or secrets.
- When Querent crashes, it writes a report with the error and the log's last lines. The next start offers to open or delete it.

## 0.8.0

### Agents

- `querent-cli` gives coding agents the connections saved in Querent: `connections` lists them, `schema` reads tables and columns, and `query` runs one statement that only reads and prints JSON, CSV or a Markdown table. A timeout or Ctrl+C cancels the query on the server.
- A connection's **Agents** box allows it. It is off by default, and ticking Production turns it off. PostgreSQL connections open read-only and SQLite files are opened read-only; on SQL Server, Fabric and Snowflake, save the connection with a login that has no write rights.
- `skills/querent/SKILL.md` tells an agent how to use it. See `docs/agents.md`.

## 0.7.3

- Sorting a large result no longer freezes the window: the grid keeps its rows until the sorted ones are ready. Sorting a million rows by a number or decimal column takes a quarter of a second instead of two to seven.
- The row filter is up to twice as fast on large results.
- A number column whose first value is NULL is right-aligned like its numbers.
- A column header menu lists the first 10,000 values and says how many there are; search finds the rest.
- Grid rows and the row-number column grow with the interface size.
- An older session save can no longer finish after a newer one and bring back old tabs.

## 0.7.2

- Tab accepts the selected completion, as Enter does. With the menu closed it still indents.

## 0.7.1

### Charts

- A **Chart** tab above the results draws the rows the grid shows as bars, lines, areas, dots or a pie. Auto picks the chart and its columns.
- Menus change the chart, X, Y, how rows that share an X combine, and a column to split into series. Hover to read the values.
- What a chart leaves out or merges is said next to its title.

### Keyboard

- Arrow keys, Home, End, Page Up and Page Down move the cell in the results grid, and Shift extends the selection.
- With vim keys on, the grid takes motions and counts, `v` and `V`, `y` and `yy`, and `/` for the row filter.
- `Ctrl+W` then `h`, `j`, `k`, `l` or `w` moves between the sidebar, the editor and the results. In the sidebar, `j`, `k` and the arrow keys move along the rows, and Enter, Space or `o` opens one.

### Fixes

- The vim block cursor stays visible at the end of the text, after an edit and in visual mode.

## 0.7.0

### Results grid

- A button in each column header opens a menu to sort the column and to tick the values to keep. Filters on several columns combine, and the exports follow them. It replaces the sort arrow.
- Click a column's name to select it and see its count, nulls, distinct values, sum, average, standard deviation, minimum, quartiles and maximum, or the most common value of a column that is not all numbers.
- Select two or more cells to see their count, sum and average under the grid.
- Results and Messages are tabs, with the row count beside one **Export** menu for CSV and JSON.

### Window

- Hide or show the sidebar with the button in the status bar or `Ctrl+Shift+B` (`Cmd+B` on macOS).
- **Interface size** in Settings makes text, icons and controls smaller or larger.
- The toolbar has a Format button. Cancel shows above the results while a query runs.
- The status bar shows the connection, time, and rows × columns separately.
- A first start without connections offers to add one, or to open a file or folder.

## 0.6.0

- The dbt view shows lineage in a panel under the tree instead of inside it. Select a model or source to see what it reads and what reads it; models no longer expand into `↑` and `↓` rows.
- Clicking an entry in the panel shows that node's lineage without moving the tree. **Back** returns to the previous one, **All steps** lists everything upstream and downstream with how many steps away it is, and **Show in tree** (or a double-click) opens only the folders that lead to it.
- Show in tree keeps the filter when it already matches the node.

## 0.5.1

- **Preview Rows** on an Iceberg table shows its first rows in the grid, up to the row limit, with rows removed by delete files left out. On a snapshot it shows the table as it was then; on a data file, what that file holds.

## 0.5.0

### Iceberg catalogs

- An **Iceberg** view in the sidebar shows the tables of an Iceberg REST catalog. Add one with "Add Iceberg catalog" in the command palette, or **Add** in the view; a token or client credential is kept in the system keychain.
- Expand a table to see its location, schema, partitioning, properties, metadata files and snapshots. Expand a snapshot to see its manifests, and a manifest to see its data and delete files with their partition, row count and size.
- Right-click a table, snapshot or manifest to open its schema, snapshots, manifests or files in the results grid, where they can be filtered, copied and exported.
- Manifests and data files are read from local disk for now; tables on object storage show their snapshots but not their files.

## 0.4.4

- Selections are easier to see: every built-in theme now selects in its blue at 40% opacity on dark themes and 25% on light ones, where it was a grey close to the background. Selected text in the editor, selected cells in the results grid and the selected row in the sidebar trees all use it.
- A user theme sets it with `selection.background`; write the alpha out (`#rrggbbaa`) to go above the 30% gpui-kit allows otherwise.

## 0.4.3

- **Copy error** next to a failed query's error copies the whole message, since the text cannot be selected. Under Messages, **Copy messages** copies every message.
- Error notifications (a file that cannot be saved or opened, a failed format, a dbt model that needs compiling, a bad connection string) have a **Copy** button and stay until closed.

## 0.4.2

- The results grid numbers its rows in a narrow column on the left, which stays in place when you scroll sideways. Large numbers are cut off so the column stays narrow.
- Click the empty corner above the row numbers to select every cell, then `Ctrl+C` copies the whole result (`Ctrl+Shift+C` with column names).
- Click a row number to select that row; drag down the numbers or Shift-click another to select several rows.

## 0.4.1

- `Ctrl+Enter` now runs up to the next `;` or `GO` line, not the next blank line. A `delete from t` followed by a blank line and `where ...` runs with its `where`, and dbt models with blank lines run whole. Without any `;` in the tab it runs the whole tab; select a query to run only it.
- To end statements at blank lines again, set "Ctrl+Enter runs up to" in Settings to "Also at a blank line". Even then, a blank line inside parentheses, after a comma or a word such as `from`, or in a `with` before its main `select` no longer cuts the statement.

## 0.4.0

### dbt projects

- A folder with a dbt project (`dbt_project.yml`, up to four folders down) adds a **dbt** view to the sidebar, read from `target/manifest.json`. No dbt install is needed.
- Models, sources, seeds, snapshots, tests, analyses, macros and exposures, grouped by folder, with each model's materialization and tags. Filter by name, `tag:x` or `group:x`.
- Expand a model to see what it reads and what reads it; click one to jump there.
- Right-click a model to open its file or its compiled SQL, preview its rows, select from its table or view, or show it in the Database view. Preview Database on the project switches previews to another database, such as `analytics_dev`.
- Models edited since dbt last ran are marked **changed**.
- Completion inside `ref('` and `source('` offers the project's models and sources.

### Fixes

- Vim normal mode shows a solid block cursor, with the character under it in the background color, and the block shows on empty lines too.

## 0.3.1

- Select a block of cells in the results grid: click a cell, then drag or Shift-click to another. A border marks the selection.
- `Ctrl+C` copies the selected cells and `Ctrl+Shift+C` adds a line of their column names (Cmd on macOS). They paste into Excel or Google Sheets one value per cell. Right-click also offers both.
- Shift-click and Ctrl-click no longer select whole rows; select across every column instead, or right-click a row to copy it.

## 0.3.0

### Folders

- **Open Folder** (`ctrl-shift-o`) shows a folder of `.sql` files in the sidebar, under the new Files view. Dropping a folder on the window opens it too. Open folders come back after a restart.
- The tree hides dotfiles and whatever `.gitignore` lists. "All files" shows them.
- Click a file to open it. The tree follows files added, renamed or deleted in other programs, and an open tab follows a rename.
- The filter box finds files by name or path and opens the folders that hold them.
- Right-click for New File, New Folder, Rename, Delete (to the trash), Open and Run, Copy Path and Reveal in File Manager.
- A file opened from a folder starts on the connection you last ran one of that folder's files on.
- **Find in Folder** (`ctrl-alt-f`) searches the text of every file, as plain text or a regular expression. Click a line to open the file there.

## 0.2.2

- **Check for updates** in the command palette, and once at start, looks for a newer release on GitHub. Querent installs it when you agree, after checking its signature.
- Completion offers tables and columns in other databases (`other_db.schema.table`).
- Copy, cut and paste with nothing selected act on the whole line.
