use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    Action, App, AppContext as _, ClipboardItem, Context, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, TextAlign, Window,
    actions, div, prelude::FluentBuilder as _, px,
};
use std::collections::BTreeMap;
use std::sync::Arc;

use sql_db::{Headers, ResultSet, Value};

use sql_text::grid_keys::{GridMotion, grid_target};

use crate::column_menu::{COLUMN_HEADER_GROUP, ColumnFilter, ColumnMenu, ColumnMenuButton};
use crate::themes::BASE_FONT_SIZE;

/// "Copy all rows" is offered up to this many; beyond it, Export CSV is the tool.
const MAX_COPIED_ROWS: usize = 100_000;
/// And only while the rows are small enough to build as one string on the UI thread.
const MAX_COPIED_BYTES: usize = 32 * 1024 * 1024;
/// Characters of one value the row viewer shows.
const MAX_VIEWED_CHARACTERS: usize = 20_000;

const CHARACTER_WIDTH: f32 = 7.5;
const MIN_COLUMN_WIDTH: f32 = 60.;
const MAX_COLUMN_WIDTH: f32 = 420.;
/// Room next to a column's name for a sort and a filter mark.
const HEADER_MARKS_WIDTH: f32 = 32.;
/// Rows sampled to size columns; scanning all rows would stall large results.
const WIDTH_SAMPLE_ROWS: usize = 200;

actions!(
    querent,
    [
        /// Copy the selected cells as tab-separated text, ready to paste into a spreadsheet.
        CopySelection,
        /// Copy the selected cells with a header line of their column names.
        CopySelectionWithHeaders
    ]
);

/// gpui-kit's padding around a cell at the grid's default size; a cell's own
/// element spreads over it so the selection fills the cell.
const CELL_PADDING_X: f32 = 8.;
const CELL_PADDING_Y: f32 = 4.;
/// The row-number column stays this narrow; long numbers are cut off rather than widen it.
const ROW_NUMBER_WIDTH: f32 = 32.;
const ROW_NUMBER_PADDING_X: f32 = 4.;
/// gpui-kit's row height at the grid's default size; [`row_height`] scales it.
const ROW_HEIGHT: f32 = 32.;

/// How much larger than the theme's base size the interface is drawn.
fn interface_scale(cx: &App) -> f32 {
    cx.theme().font_size / px(BASE_FONT_SIZE)
}

/// The grid's row and header height at the interface size; gpui-kit's own stays 32 px.
pub fn row_height(cx: &App) -> gpui_kit::Pixels {
    px((ROW_HEIGHT * interface_scale(cx)).round())
}

/// A rectangle of grid cells, from the cell first pressed to the one the pointer is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellRange {
    /// `(grid row, column)`.
    anchor: (usize, usize),
    focus: (usize, usize),
}

impl CellRange {
    fn rows(&self) -> std::ops::RangeInclusive<usize> {
        self.anchor.0.min(self.focus.0)..=self.anchor.0.max(self.focus.0)
    }

    fn columns(&self) -> std::ops::Range<usize> {
        self.anchor.1.min(self.focus.1)..self.anchor.1.max(self.focus.1) + 1
    }

    fn contains(&self, row: usize, column: usize) -> bool {
        self.rows().contains(&row) && self.columns().contains(&column)
    }
}

/// What a move of the keyboard's cell selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridSelect {
    Cell,
    /// From the cell the selection started on.
    Extend,
    /// Whole rows from the one the selection started on.
    Rows,
}

/// Move the grid's cell from the keyboard.
#[derive(Action, Debug, Clone, PartialEq, Eq)]
#[action(namespace = querent, no_json)]
pub struct MoveInGrid {
    pub motion: GridMotion,
    pub select: GridSelect,
}

/// Selected cells with what it takes to read them away from the grid.
pub struct SelectedCells {
    pub range: CellRange,
    /// The one column selected from its first shown row to its last.
    pub whole_column: Option<SharedString>,
    result: Arc<ResultSet>,
    order: Option<Arc<Vec<usize>>>,
}

impl SelectedCells {
    /// Row by row, in the order the grid shows them.
    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.range
            .rows()
            .filter_map(|grid_row| match &self.order {
                Some(order) => order.get(grid_row).copied(),
                None => Some(grid_row),
            })
            .filter_map(|row| self.result.rows.get(row))
            .flat_map(|row| {
                self.range
                    .columns()
                    .filter_map(move |column| row.get(column))
            })
    }

    /// The result was cut, so there may be rows these cells leave out.
    pub fn truncated(&self) -> bool {
        self.result.truncated
    }
}

/// The text a copy of the selected cells puts on the clipboard.
#[derive(Debug, PartialEq, Eq)]
pub enum CopiedRows {
    Nothing,
    TooMany(usize),
    Text(String),
}

/// The filtered columns of the result, by index.
pub type ColumnFilters = BTreeMap<usize, ColumnFilter>;

#[derive(Default)]
pub struct ResultsTable {
    result: Arc<ResultSet>,
    columns: Vec<Column>,
    /// Rows the filter keeps, in the order the server sent them; `None` keeps every row.
    filtered: Option<Arc<Vec<usize>>>,
    column_filters: ColumnFilters,
    /// Bumped per change of `column_filters`, so the tab knows to filter again.
    column_filters_revision: u64,
    /// Bumped per change of `sort`, so the tab knows to order the rows again.
    sort_revision: u64,
    /// The open header menu.
    column_menu: Option<Entity<ColumnMenu>>,
    /// The sort asked for; `order` follows it once the tab has sorted off the UI thread.
    sort: Option<(usize, ColumnSort)>,
    /// Row numbers of `result` as the grid shows them, after the filter and the sort; the rows are not copied.
    order: Option<Arc<Vec<usize>>>,
    /// Cells picked by pressing, dragging and Shift-clicking in the grid.
    cells: Option<CellRange>,
    /// The column the keyboard was on before it selected whole rows.
    column_before_rows: Option<usize>,
    /// The left button went down on a cell and has not been seen released.
    dragging: bool,
}

impl ResultsTable {
    pub fn set_result(&mut self, result: Arc<ResultSet>) {
        self.columns = result
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let widest_value = result
                    .rows
                    .iter()
                    .take(WIDTH_SAMPLE_ROWS)
                    .filter_map(|row| row.get(index))
                    .map(|value| value.to_string().chars().count())
                    .max()
                    .unwrap_or(0);
                #[expect(clippy::cast_precision_loss, reason = "character counts are small")]
                let text_width = |characters: usize| (characters + 2) as f32 * CHARACTER_WIDTH;
                let name_width = text_width(column.name.chars().count()) + HEADER_MARKS_WIDTH;
                let width = text_width(widest_value)
                    .max(name_width)
                    .clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH);
                let mut table_column = Column::new(
                    SharedString::from(format!("column-{index}")),
                    column.name.clone(),
                )
                .width(px(width));
                let first_value = result
                    .rows
                    .iter()
                    .take(WIDTH_SAMPLE_ROWS)
                    .filter_map(|row| row.get(index))
                    .find(|value| **value != Value::Null);
                if first_value.is_some_and(Value::is_numeric) {
                    table_column = table_column.text_right();
                }
                table_column
            })
            .collect();
        if !self.columns.is_empty() {
            self.columns.insert(0, row_number_column());
        }
        self.result = result;
        self.column_filters.clear();
        self.column_menu = None;
        self.filtered = None;
        self.sort = None;
        self.order = None;
        self.clear_selected();
    }

    /// Shows `rows` worked out for `sort`; false and unchanged if the grid has since got another result or sort.
    pub fn show_rows(&mut self, result: &Arc<ResultSet>, sort: Sort, rows: ShownRows) -> bool {
        if !Arc::ptr_eq(&self.result, result) || self.sort != sort {
            return false;
        }
        self.filtered = rows.filtered;
        self.order = rows.order;
        self.clear_selected();
        true
    }

    /// The rows the filters keep, as the grid shows them now.
    pub fn filtered(&self) -> Option<Arc<Vec<usize>>> {
        self.filtered.clone()
    }

    pub fn sort(&self) -> Sort {
        self.sort
    }

    pub fn sort_revision(&self) -> u64 {
        self.sort_revision
    }

    /// The rows the grid shows, in its order; `None` when that is every row as it arrived.
    pub fn shown_rows(&self) -> Option<Arc<Vec<usize>>> {
        self.order.clone()
    }

    pub fn shown_count(&self) -> usize {
        self.order
            .as_ref()
            .map_or(self.result.rows.len(), |order| order.len())
    }

    /// The row of the result set that grid row `row_index` shows.
    fn source_row(&self, row_index: usize) -> usize {
        self.order
            .as_ref()
            .and_then(|order| order.get(row_index).copied())
            .unwrap_or(row_index)
    }

    fn value(&self, row_index: usize, column_index: usize) -> Option<&Value> {
        self.result
            .rows
            .get(self.source_row(row_index))
            .and_then(|row| row.get(column_index))
    }

    pub fn clear(&mut self) {
        self.set_result(Arc::default());
    }

    /// The grid for a tab; the delegate keeps its own cell selection instead of the table's rows.
    pub fn new_grid(window: &mut Window, cx: &mut Context<TableState<Self>>) -> TableState<Self> {
        TableState::new(Self::default(), window, cx)
            .row_selectable(false)
            .col_selectable(false)
            // A moved column would leave `render_td`'s index and the copied columns out of step.
            .col_movable(false)
    }

    pub fn column_filters(&self) -> &ColumnFilters {
        &self.column_filters
    }

    pub fn column_filters_revision(&self) -> u64 {
        self.column_filters_revision
    }

    pub fn set_column_filter(&mut self, column: usize, filter: Option<ColumnFilter>) {
        match filter {
            Some(filter) => self.column_filters.insert(column, filter),
            None => self.column_filters.remove(&column),
        };
        self.column_filters_revision += 1;
    }

    pub fn clear_column_filters(&mut self) {
        self.column_filters.clear();
        self.column_filters_revision += 1;
    }

    pub fn column_menu_is_open(&self) -> bool {
        self.column_menu.is_some()
    }

    pub fn close_column_menu(&mut self) {
        self.column_menu = None;
    }

    fn open_column_menu(
        &mut self,
        column: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let table = cx.weak_entity();
        let sort = self.column_sort(column);
        let filter = self.column_filters.get(&column).cloned();
        let result = self.result.clone();
        self.column_menu =
            Some(cx.new(|cx| ColumnMenu::new(table, column, sort, filter, result, window, cx)));
    }

    fn column_sort(&self, column: usize) -> Option<ColumnSort> {
        self.sort
            .filter(|(sorted, _)| *sorted == column)
            .map(|(_, sort)| sort)
    }

    fn render_column_header(
        &self,
        column_index: usize,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement + use<> {
        let column = self.columns.get(column_index + 1);
        let menu = self
            .column_menu
            .clone()
            .filter(|menu| menu.read(cx).column() == column_index);
        let align_right = column.is_some_and(|column| column.align == TextAlign::Right);
        let name = column.map(|column| column.name.clone()).unwrap_or_default();
        let selected = self.cells.is_some_and(|range| {
            range.columns().contains(&column_index) && self.covers_every_row(range)
        });
        let button = ColumnMenuButton {
            sort: self.column_sort(column_index),
            filtered: self.column_filters.contains_key(&column_index),
            open: menu.is_some(),
        };
        let table = cx.weak_entity();
        let menu_button = Popover::new(("column-menu", column_index))
            .p_2()
            .when_some(menu.as_ref(), |popover, menu| {
                popover.track_focus(&menu.read(cx).search_focus(cx))
            })
            .open(menu.is_some())
            .on_open_change(move |open, window, cx| {
                let changed = table.update(cx, |table, cx| {
                    if *open {
                        table
                            .delegate_mut()
                            .open_column_menu(column_index, window, cx);
                    } else if table
                        .delegate()
                        .column_menu
                        .as_ref()
                        .is_some_and(|menu| menu.read(cx).column() == column_index)
                    {
                        // A click on another header opens its menu before this one closes.
                        table.delegate_mut().close_column_menu();
                    }
                    cx.notify();
                });
                if let Err(error) = changed {
                    tracing::debug!(%error, "grid closed before its column menu");
                }
            })
            .trigger(button)
            .content(move |_, _, _| div().children(menu.clone()))
            .into_any_element();
        let name = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .child(name)
            .into_any_element();
        // On the left of a right-aligned name, so the name stays over its numbers.
        let (first, last) = if align_right {
            (menu_button, name)
        } else {
            (name, menu_button)
        };
        // The header spreads over its cell's padding so the whole cell takes the click.
        h_flex()
            .group(COLUMN_HEADER_GROUP)
            .flex_1()
            .min_w_0()
            .mx(px(-CELL_PADDING_X))
            .my(px(-CELL_PADDING_Y))
            .px(px(CELL_PADDING_X))
            .h(row_height(cx))
            .gap_1()
            .hover(|header| header.bg(cx.theme().list_hover))
            .when(selected, |header| header.bg(cx.theme().selection))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                    let extend = event.modifiers.shift;
                    table.delegate_mut().press_column(column_index, extend);
                    table.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }),
            )
            .child(first)
            .child(last)
    }

    /// Asks for a sort; the grid keeps its order until the tab hands it the sorted rows.
    pub fn sort_by(&mut self, column_index: usize, sort: ColumnSort) {
        self.sort = Some((column_index, sort));
        self.sort_revision += 1;
    }

    /// Sorts on this thread, as the tab does off it.
    #[cfg(test)]
    fn sort_now(&mut self, column_index: usize, sort: ColumnSort) {
        self.sort_by(column_index, sort);
        let result = self.result.clone();
        let rows = ShownRows::new(&result, self.filtered.clone(), self.sort);
        assert!(self.show_rows(&result, self.sort, rows));
    }

    /// A press on a row number selects that whole row, or with Shift every row from the anchor.
    fn press_row(&mut self, row: usize, extend: bool) {
        let Some(last_column) = self.result.columns.len().checked_sub(1) else {
            return;
        };
        let anchor_row = match self.cells {
            Some(range) if extend => range.anchor.0,
            Some(_) | None => row,
        };
        self.cells = Some(CellRange {
            anchor: (anchor_row, 0),
            focus: (row, last_column),
        });
        self.dragging = true;
    }

    /// Stretches a selection of whole rows to the row number under a dragging pointer.
    fn drag_rows_to(&mut self, row: usize, button_down: bool) -> bool {
        let last_column = self.result.columns.len().saturating_sub(1);
        self.drag_to(row, last_column, button_down)
    }

    /// Selects every cell of the result, as the corner above the row numbers does.
    fn select_all(&mut self) {
        let (Some(last_row), Some(last_column)) = (
            self.shown_count().checked_sub(1),
            self.result.columns.len().checked_sub(1),
        ) else {
            return;
        };
        self.cells = Some(CellRange {
            anchor: (0, 0),
            focus: (last_row, last_column),
        });
        self.dragging = false;
    }

    fn clear_selected(&mut self) {
        self.cells = None;
        self.column_before_rows = None;
        self.dragging = false;
    }

    /// A left press on a cell starts a selection there, or with Shift stretches the current one.
    fn press_cell(&mut self, row: usize, column: usize, extend: bool) {
        self.column_before_rows = None;
        self.cells = Some(match self.cells {
            Some(range) if extend => CellRange {
                focus: (row, column),
                ..range
            },
            Some(_) | None => CellRange {
                anchor: (row, column),
                focus: (row, column),
            },
        });
        self.dragging = true;
    }

    /// Stretches the selection to the cell under a dragging pointer; true when it changed.
    fn drag_to(&mut self, row: usize, column: usize, button_down: bool) -> bool {
        if !button_down {
            self.dragging = false;
        }
        let Some(range) = self.cells.as_mut().filter(|_| self.dragging) else {
            return false;
        };
        let changed = range.focus != (row, column);
        range.focus = (row, column);
        changed
    }

    /// Moves the cell the keyboard is on, with `page` rows on screen, and returns where it landed.
    pub fn move_cursor(
        &mut self,
        motion: GridMotion,
        select: GridSelect,
        page: usize,
    ) -> Option<(usize, usize)> {
        let size = (self.shown_count(), self.result.columns.len());
        self.ensure_cursor();
        let range = self.cells?;
        let target = grid_target(range.focus, size, page, motion)?;
        self.cells = Some(match select {
            GridSelect::Cell => CellRange {
                anchor: target,
                focus: target,
            },
            GridSelect::Extend => CellRange {
                focus: target,
                ..range
            },
            GridSelect::Rows => CellRange {
                anchor: (range.anchor.0, 0),
                focus: (target.0, size.1 - 1),
            },
        });
        self.dragging = false;
        Some(target)
    }

    /// Puts the keyboard on the first cell when it is on none.
    pub fn ensure_cursor(&mut self) {
        if self.cells.is_none() && self.shown_count() > 0 && !self.result.columns.is_empty() {
            self.cells = Some(CellRange {
                anchor: (0, 0),
                focus: (0, 0),
            });
        }
    }

    pub fn select_cursor_row(&mut self) {
        if let Some(range) = self.cells {
            self.press_row(range.focus.0, false);
            self.column_before_rows = Some(range.focus.1);
            self.dragging = false;
        }
    }

    /// Back to one cell, where the selection started.
    pub fn collapse_selection(&mut self) {
        if let Some(range) = &mut self.cells {
            if let Some(column) = self.column_before_rows.take() {
                range.anchor.1 = column;
            }
            range.focus = range.anchor;
        }
    }

    /// The selection, unless it is a single cell with nothing to add up.
    pub fn selected_cells(&self) -> Option<SelectedCells> {
        let range = self.cells?;
        let columns = range.columns();
        let whole_column = (columns.len() == 1 && self.covers_every_row(range))
            .then(|| self.result.columns.get(columns.start))
            .flatten()
            .map(|column| column.name.clone().into());
        if range.anchor == range.focus && whole_column.is_none() {
            return None;
        }
        Some(SelectedCells {
            range,
            whole_column,
            result: self.result.clone(),
            order: self.order.clone(),
        })
    }

    fn covers_every_row(&self, range: CellRange) -> bool {
        let rows = range.rows();
        *rows.start() == 0 && rows.end() + 1 == self.shown_count()
    }

    /// A press on a column's name selects the column, or with Shift every column from the anchor.
    fn press_column(&mut self, column: usize, extend: bool) {
        let Some(last_row) = self.shown_count().checked_sub(1) else {
            return;
        };
        let anchor_column = match self.cells {
            Some(range) if extend => range.anchor.1,
            Some(_) | None => column,
        };
        self.cells = Some(CellRange {
            anchor: (0, anchor_column),
            focus: (last_row, column),
        });
        self.dragging = false;
    }

    /// The selected cells as tab-separated text, rows in the order the grid shows them.
    pub fn copy_selected(&self, headers: Headers) -> CopiedRows {
        let Some(range) = self.cells else {
            return CopiedRows::Nothing;
        };
        let count = range.rows().count();
        let total = self.result.rows.len().max(1);
        let estimated_bytes = self.result.estimated_bytes() / total * count;
        if count > MAX_COPIED_ROWS || estimated_bytes > MAX_COPIED_BYTES {
            return CopiedRows::TooMany(count);
        }
        let rows = range.rows().map(|row_index| self.source_row(row_index));
        CopiedRows::Text(sql_db::cells_as_tsv(
            &self.result,
            rows,
            range.columns(),
            headers,
        ))
    }
}

impl TableDelegate for ResultsTable {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.shown_count()
    }

    fn column(&self, column_index: usize, cx: &App) -> Column {
        let Some(mut column) = self.columns.get(column_index).cloned() else {
            return Column::new("missing", "");
        };
        column.width *= interface_scale(cx);
        column
    }

    fn render_th(
        &mut self,
        column_index: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if let Some(column) = data_column(column_index) {
            return self.render_column_header(column, cx).into_any_element();
        }
        // The empty corner spreads over its padding so the whole square takes the click.
        div()
            .id("select-all")
            .mx(px(-ROW_NUMBER_PADDING_X))
            .my(px(-CELL_PADDING_Y))
            .h(row_height(cx))
            .w(px(ROW_NUMBER_WIDTH) * interface_scale(cx))
            .hover(|corner| corner.bg(cx.theme().list_hover))
            .tooltip(|window, cx| {
                gpui_kit::component::tooltip::Tooltip::new("Select every cell; Ctrl+C copies them")
                    .build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|table, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    table.delegate_mut().select_all();
                    table.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    fn render_td(
        &mut self,
        row_index: usize,
        column_index: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(column_index) = data_column(column_index) else {
            let in_selection = self
                .cells
                .is_some_and(|range| range.rows().contains(&row_index));
            return div()
                .mx(px(-ROW_NUMBER_PADDING_X))
                .my(px(-CELL_PADDING_Y))
                .px(px(ROW_NUMBER_PADDING_X))
                .py(px(CELL_PADDING_Y))
                .text_xs()
                .text_color(if in_selection {
                    cx.theme().foreground
                } else {
                    cx.theme().muted_foreground
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                        let extend = event.modifiers.shift;
                        table.delegate_mut().press_row(row_index, extend);
                        table.focus_handle(cx).focus(window, cx);
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(move |table, event: &MouseMoveEvent, _, cx| {
                    let button_down = event.pressed_button == Some(MouseButton::Left);
                    if table.delegate_mut().drag_rows_to(row_index, button_down) {
                        cx.notify();
                    }
                }))
                .child((row_index + 1).to_string())
                .into_any_element();
        };
        let content = match self.value(row_index, column_index) {
            None | Some(Value::Null) => div().text_color(cx.theme().muted_foreground).child("NULL"),
            Some(value) => div().child(single_line(&value.to_string())),
        }
        // The grid's sized rows drop gpui-kit's own small text.
        .text_sm();
        let selected = self
            .cells
            .filter(|range| range.contains(row_index, column_index));
        // The editor's selection color, so a selection looks the same in the grid and the text.
        let fill = cx.theme().selection;
        let border = fill.alpha(1.);
        div()
            .mx(px(-CELL_PADDING_X))
            .my(px(-CELL_PADDING_Y))
            .px(px(CELL_PADDING_X))
            .py(px(CELL_PADDING_Y))
            .when_some(selected, |cell, range| {
                // The outline runs only along the rectangle's outer edges.
                let rows = range.rows();
                let columns = range.columns();
                cell.bg(fill)
                    .border_color(border)
                    .when(row_index == *rows.start(), Styled::border_t_1)
                    .when(row_index == *rows.end(), Styled::border_b_1)
                    .when(column_index == columns.start, Styled::border_l_1)
                    .when(column_index + 1 == columns.end, Styled::border_r_1)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                    let extend = event.modifiers.shift;
                    table
                        .delegate_mut()
                        .press_cell(row_index, column_index, extend);
                    table.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |table, event: &MouseMoveEvent, _, cx| {
                let button_down = event.pressed_button == Some(MouseButton::Left);
                if table
                    .delegate_mut()
                    .drag_to(row_index, column_index, button_down)
                {
                    cx.notify();
                }
            }))
            .child(content)
            .into_any_element()
    }

    fn cell_text(&self, row_index: usize, column_index: usize, _: &App) -> String {
        let Some(column_index) = data_column(column_index) else {
            return (row_index + 1).to_string();
        };
        self.value(row_index, column_index)
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    fn context_menu(
        &mut self,
        row_index: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let source_row = self.source_row(row_index);
        let copy_row = |label: &'static str, headers: Headers| {
            let result = self.result.clone();
            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                let text = sql_db::rows_as_tsv(&result, [source_row], headers);
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            })
        };
        let mut menu = menu
            .when(self.cells.is_some(), |menu| {
                menu.menu("Copy selection", Box::new(CopySelection))
                    .menu(
                        "Copy selection with headers",
                        Box::new(CopySelectionWithHeaders),
                    )
                    .separator()
            })
            .item(copy_row("Copy row", Headers::Omit))
            .item(copy_row("Copy row with headers", Headers::Include));
        if self.result.rows.len() <= MAX_COPIED_ROWS
            && self.result.estimated_bytes() <= MAX_COPIED_BYTES
        {
            let result = self.result.clone();
            let order = self.order.clone();
            menu = menu.item(PopupMenuItem::new("Copy all rows with headers").on_click(
                move |_, _, cx| {
                    let text = match &order {
                        Some(order) => {
                            sql_db::rows_as_tsv(&result, order.iter().copied(), Headers::Include)
                        }
                        None => {
                            sql_db::rows_as_tsv(&result, 0..result.rows.len(), Headers::Include)
                        }
                    };
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                },
            ));
        }
        let fields = row_fields(&self.result, source_row);
        let result = self.result.clone();
        menu.separator().item(
            PopupMenuItem::new("View row").on_click(move |_, window, cx| {
                let fields = fields.clone();
                let result = result.clone();
                window.open_dialog(cx, move |dialog, _, cx| {
                    dialog.title("Row").w(px(720.)).child(
                        div()
                            .id("row-values")
                            .max_h(px(520.))
                            .overflow_y_scroll()
                            .child(v_flex().gap_3().children(fields.iter().enumerate().map(
                                |(index, (name, value))| {
                                    let result = result.clone();
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(name.clone())
                                                .child(
                                                    Button::new(("copy-value", index))
                                                        .ghost()
                                                        .xsmall()
                                                        .label("Copy")
                                                        .tooltip("Copy the whole value")
                                                        .on_click(move |_, _, cx| {
                                                            let text = whole_value(
                                                                &result, source_row, index,
                                                            );
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(text),
                                                            );
                                                        }),
                                                ),
                                        )
                                        .child(div().text_sm().child(value.clone()))
                                },
                            ))),
                    )
                });
            }),
        )
    }
}

/// The result column a grid column shows; `None` for the row numbers, which come first.
fn data_column(table_column: usize) -> Option<usize> {
    table_column.checked_sub(1)
}

/// The narrow, pinned column of row numbers in grid order; not data, so never sorted or copied.
fn row_number_column() -> Column {
    Column::new("row-number", "")
        .width(px(ROW_NUMBER_WIDTH))
        .paddings(gpui_kit::Edges {
            top: px(CELL_PADDING_Y),
            bottom: px(CELL_PADDING_Y),
            left: px(ROW_NUMBER_PADDING_X),
            right: px(ROW_NUMBER_PADDING_X),
        })
        .text_right()
        .fixed_left()
        .resizable(false)
        .movable(false)
        .selectable(false)
}

/// The column the grid is sorted by, and which way.
pub type Sort = Option<(usize, ColumnSort)>;

/// The rows the grid shows: those the filters keep and the order to show them in.
#[derive(Debug, Default)]
pub struct ShownRows {
    filtered: Option<Arc<Vec<usize>>>,
    order: Option<Arc<Vec<usize>>>,
}

impl ShownRows {
    /// Orders `filtered`; slow for a large sorted result, so not for the UI thread.
    pub fn new(result: &ResultSet, filtered: Option<Arc<Vec<usize>>>, sort: Sort) -> Self {
        let order = shown_order(result, filtered.as_deref().map(Vec::as_slice), sort)
            .map(Arc::new)
            .or_else(|| filtered.clone());
        Self { filtered, order }
    }

    /// Whether [`ShownRows::new`] has no sorting to do.
    pub fn is_unsorted(sort: Sort) -> bool {
        matches!(sort, None | Some((_, ColumnSort::Default)))
    }
}

/// The row numbers the grid shows: the filtered rows, ordered by the sorted
/// column. `None` when the rows keep the order they arrived in.
fn shown_order(result: &ResultSet, filtered: Option<&[usize]>, sort: Sort) -> Option<Vec<usize>> {
    let (column_index, descending) = match sort {
        None | Some((_, ColumnSort::Default)) => return None,
        Some((column_index, ColumnSort::Ascending)) => (column_index, false),
        Some((column_index, ColumnSort::Descending)) => (column_index, true),
    };
    // Keys built once: a decimal parsed per comparison made a sort of a million rows take seconds.
    let keyed = |row: usize| {
        let key = result
            .rows
            .get(row)
            .and_then(|row| row.get(column_index))
            .map(Value::sort_key);
        (key, row)
    };
    let mut keys: Vec<_> = match filtered {
        Some(rows) => rows.iter().copied().map(keyed).collect(),
        None => (0..result.rows.len()).map(keyed).collect(),
    };
    // The row number breaks ties both ways, so rows that tie keep the order the server sent.
    if descending {
        keys.sort_unstable_by(|left, right| right.0.cmp(&left.0).then(left.1.cmp(&right.1)));
    } else {
        keys.sort_unstable();
    }
    Some(keys.into_iter().map(|(_, row)| row).collect())
}

/// Rows the column filters keep that contain `needle`, which must be lowercase.
pub fn matching_rows(result: &ResultSet, needle: &str, filters: &ColumnFilters) -> Vec<usize> {
    // Numbers are written into one buffer; text is searched where it lies.
    let mut number = String::new();
    let mut contains_needle = |value: &Value| match value {
        Value::Decimal(text)
        | Value::Text(text)
        | Value::Date(text)
        | Value::Time(text)
        | Value::Timestamp(text) => contains_lowercase(text, needle),
        Value::Null => contains_lowercase("NULL", needle),
        Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::Bytes(_) => {
            use std::fmt::Write as _;
            number.clear();
            if let Err(error) = write!(number, "{value}") {
                tracing::debug!(%error, "could not write a value to search it");
            }
            contains_lowercase(&number, needle)
        }
    };
    result
        .rows
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            let kept = filters
                .iter()
                .all(|(column, filter)| row.get(*column).is_some_and(|value| filter.keeps(value)));
            kept && (needle.is_empty() || row.iter().any(&mut contains_needle))
        })
        .map(|(index, _)| index)
        .collect()
}

/// Whether `text` contains `needle`, ignoring case; `needle` must be lowercase.
/// ASCII text is compared in place; other text is lowercased first, as some
/// letters change length.
fn contains_lowercase(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if !(text.is_ascii() && needle.is_ascii()) {
        return text.to_lowercase().contains(needle);
    }
    text.as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

/// A value as it is copied: all of it, and nothing for NULL.
fn whole_value(result: &ResultSet, row: usize, column: usize) -> String {
    match result.rows.get(row).and_then(|row| row.get(column)) {
        None | Some(Value::Null) => String::new(),
        Some(value) => value.to_string(),
    }
}

/// Each column's name and the row's whole value, for the row viewer.
fn row_fields(result: &ResultSet, row: usize) -> Arc<Vec<(SharedString, SharedString)>> {
    let values = result.rows.get(row).map_or(&[][..], Vec::as_slice);
    Arc::new(
        result
            .columns
            .iter()
            .zip(values)
            .map(|(column, value)| {
                let text = value.to_string();
                let shown = match text.char_indices().nth(MAX_VIEWED_CHARACTERS) {
                    Some((end, _)) => format!("{}…", text.get(..end).unwrap_or(&text)),
                    None => text,
                };
                (
                    SharedString::from(column.name.clone()),
                    SharedString::from(shown),
                )
            })
            .collect(),
    )
}

/// Characters of a value a cell draws; shaping a megabyte of JSON per frame stalls scrolling.
const MAX_CELL_CHARACTERS: usize = 500;

/// Grid cells are one line high; newlines in text values would be clipped.
pub fn single_line(text: &str) -> SharedString {
    let shown = match text.char_indices().nth(MAX_CELL_CHARACTERS) {
        Some((end, _)) => text.get(..end).unwrap_or(text),
        None => text,
    };
    let mut line = if shown.contains(['\n', '\r']) {
        shown.replace("\r\n", "⏎").replace(['\n', '\r'], "⏎")
    } else {
        shown.to_owned()
    };
    if shown.len() < text.len() {
        line.push('…');
    }
    line.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_stats::{SelectionStats, summarize};

    #[test]
    fn cells_show_one_short_line() {
        assert_eq!(single_line("a\r\nb\nc"), "a⏎b⏎c");
        let long = "é".repeat(MAX_CELL_CHARACTERS + 10);
        let shown = single_line(&long);
        assert_eq!(shown.chars().count(), MAX_CELL_CHARACTERS + 1);
        assert!(shown.ends_with('…'));
        assert_eq!(single_line("short"), "short");
    }

    #[test]
    fn presses_and_drags_select_a_rectangle() {
        let mut table = ResultsTable::default();
        assert!(!table.drag_to(3, 3, true));
        table.press_cell(4, 2, false);
        assert!(table.drag_to(1, 0, true));
        let range = table.cells.unwrap();
        assert_eq!(range.rows(), 1..=4);
        assert_eq!(range.columns(), 0..3);
        assert!(range.contains(2, 1) && !range.contains(2, 3));
        // A move with the button up ends the drag.
        assert!(!table.drag_to(9, 9, false));
        assert_eq!(table.cells.unwrap().focus, (1, 0));
        table.press_cell(6, 1, true);
        assert_eq!(table.cells.unwrap().anchor, (4, 2));
        table.press_cell(6, 1, false);
        assert_eq!(table.cells.unwrap().rows(), 6..=6);
    }

    #[test]
    fn the_corner_selects_every_cell_and_row_numbers_lead() {
        let mut table = ResultsTable::default();
        table.select_all();
        assert_eq!(table.cells, None);
        table.set_result(Arc::new(ResultSet::new(
            vec![
                sql_db::Column {
                    name: "a".to_owned(),
                    type_name: "int".to_owned(),
                },
                sql_db::Column {
                    name: "b".to_owned(),
                    type_name: "int".to_owned(),
                },
            ],
            vec![
                vec![Value::Int(1), Value::Int(2)],
                vec![Value::Int(3), Value::Int(4)],
            ],
        )));
        assert_eq!(table.columns.len(), 3);
        table.select_all();
        assert_eq!(
            table.copy_selected(Headers::Include),
            CopiedRows::Text("a\tb\n1\t2\n3\t4\n".to_owned())
        );
        table.press_row(1, false);
        assert_eq!(
            table.copy_selected(Headers::Omit),
            CopiedRows::Text("3\t4\n".to_owned())
        );
        table.press_row(0, true);
        assert_eq!(table.cells.unwrap().rows(), 0..=1);
        assert_eq!(table.cells.unwrap().columns(), 0..2);
        table.set_result(Arc::new(ResultSet::default()));
        assert!(table.columns.is_empty());
    }

    #[test]
    fn copies_selected_cells_in_grid_order() {
        let column = |name: &str| sql_db::Column {
            name: name.to_owned(),
            type_name: "int".to_owned(),
        };
        let mut table = ResultsTable::default();
        table.set_result(Arc::new(ResultSet::new(
            vec![column("id"), column("name"), column("note")],
            vec![
                vec![Value::Int(1), Value::Text("a".to_owned()), Value::Null],
                vec![Value::Int(2), Value::Null, Value::Null],
                vec![Value::Int(3), Value::Text("c\td".to_owned()), Value::Null],
            ],
        )));
        assert_eq!(table.copy_selected(Headers::Include), CopiedRows::Nothing);
        table.press_cell(0, 0, false);
        table.sort_now(0, ColumnSort::Descending);
        // Sorting clears the selection: its grid rows now show other rows.
        assert_eq!(table.copy_selected(Headers::Omit), CopiedRows::Nothing);
        table.press_cell(0, 0, false);
        table.drag_to(1, 1, true);
        assert_eq!(
            table.copy_selected(Headers::Include),
            CopiedRows::Text("id\tname\n3\t\"c\td\"\n2\t\n".to_owned())
        );
        assert_eq!(
            table.copy_selected(Headers::Omit),
            CopiedRows::Text("3\t\"c\td\"\n2\t\n".to_owned())
        );
    }

    #[test]
    fn the_keyboard_moves_and_extends_the_selection() {
        let column = |name: &str| sql_db::Column {
            name: name.to_owned(),
            type_name: "int".to_owned(),
        };
        let mut table = ResultsTable::default();
        let go = |table: &mut ResultsTable, motion, select| table.move_cursor(motion, select, 10);
        assert_eq!(go(&mut table, GridMotion::Down(1), GridSelect::Cell), None);
        table.set_result(Arc::new(ResultSet::new(
            vec![column("a"), column("b")],
            (0..5)
                .map(|row| vec![Value::Int(row), Value::Int(row * 10)])
                .collect(),
        )));
        table.ensure_cursor();
        assert_eq!(
            go(&mut table, GridMotion::Down(1), GridSelect::Cell),
            Some((1, 0))
        );
        go(&mut table, GridMotion::Right(1), GridSelect::Extend);
        go(&mut table, GridMotion::Down(1), GridSelect::Extend);
        assert_eq!(
            table.copy_selected(Headers::Omit),
            CopiedRows::Text("1\t10\n2\t20\n".to_owned())
        );
        table.collapse_selection();
        assert_eq!(
            table.copy_selected(Headers::Omit),
            CopiedRows::Text("1\n".to_owned())
        );
        table.select_cursor_row();
        go(&mut table, GridMotion::LastRow, GridSelect::Rows);
        assert_eq!(
            table.copy_selected(Headers::Omit),
            CopiedRows::Text("1\t10\n2\t20\n3\t30\n4\t40\n".to_owned())
        );
        table.collapse_selection();
        go(&mut table, GridMotion::Right(1), GridSelect::Cell);
        table.select_cursor_row();
        table.collapse_selection();
        assert_eq!(
            table.copy_selected(Headers::Omit),
            CopiedRows::Text("10\n".to_owned()),
            "the column is kept"
        );
    }

    #[test]
    fn sums_the_selected_cells() {
        let column = |name: &str| sql_db::Column {
            name: name.to_owned(),
            type_name: "decimal".to_owned(),
        };
        let mut table = ResultsTable::default();
        table.set_result(Arc::new(ResultSet::new(
            vec![column("amount"), column("note")],
            vec![
                vec![Value::Decimal("1000.10".to_owned()), Value::Null],
                vec![
                    Value::Decimal("-0.3".to_owned()),
                    Value::Text("5".to_owned()),
                ],
                vec![Value::Int(234), Value::Null],
            ],
        )));
        let summary = |table: &ResultsTable| {
            table.selected_cells().map(|cells| match summarize(&cells) {
                SelectionStats::Cells(text) => text.to_string(),
                SelectionStats::Column(stats) => stats.title.to_string(),
            })
        };
        assert_eq!(summary(&table), None);
        table.press_cell(0, 0, false);
        assert_eq!(summary(&table), None);
        table.select_all();
        assert_eq!(
            summary(&table).unwrap(),
            "Count 4 · Sum 1,233.80 · Avg 411.2667"
        );
        table.press_cell(1, 1, false);
        table.drag_to(2, 1, true);
        assert_eq!(summary(&table).unwrap(), "Count 1");
        // Sorted rows are read through the grid's order.
        table.sort_now(0, ColumnSort::Ascending);
        table.press_cell(0, 0, false);
        table.drag_to(1, 0, true);
        assert_eq!(summary(&table).unwrap(), "Count 2 · Sum 233.7 · Avg 116.85");
        table.press_column(0, false);
        assert_eq!(summary(&table).unwrap(), "amount");
    }

    #[test]
    fn searches_values_ignoring_case_without_formatting_text() {
        assert!(contains_lowercase("Customer NAME", "r na"));
        assert!(contains_lowercase("ÉCOLE", "éc"));
        assert!(contains_lowercase("anything", ""));
        assert!(!contains_lowercase("ab", "abc"));
        let result = ResultSet::new(
            ["d", "t", "x", "b"]
                .iter()
                .map(|name| sql_db::Column {
                    name: (*name).to_owned(),
                    type_name: String::new(),
                })
                .collect(),
            vec![
                vec![
                    Value::Decimal("12.50".to_owned()),
                    Value::Date("2026-03-01".to_owned()),
                    Value::Float(0.25),
                    Value::Bytes(vec![0xAB]),
                ],
                vec![
                    Value::Int(-7),
                    Value::Text("Straße".to_owned()),
                    Value::Bool(true),
                    Value::Null,
                ],
            ],
        );
        let found = |needle: &str| matching_rows(&result, needle, &ColumnFilters::new());
        assert_eq!(found("2.5"), [0]);
        assert_eq!(found("03-01"), [0]);
        assert_eq!(found("0.25"), [0]);
        assert_eq!(found("0xab"), [0]);
        assert_eq!(found("-7"), [1]);
        assert_eq!(found("straße"), [1]);
        assert_eq!(found("null"), [1]);
        assert_eq!(found("1"), [0, 1]);
    }

    #[test]
    fn a_number_column_starting_with_null_is_right_aligned() {
        let mut table = ResultsTable::default();
        table.set_result(Arc::new(ResultSet::new(
            vec![
                sql_db::Column {
                    name: "n".to_owned(),
                    type_name: "int".to_owned(),
                },
                sql_db::Column {
                    name: "t".to_owned(),
                    type_name: "text".to_owned(),
                },
            ],
            vec![
                vec![Value::Null, Value::Null],
                vec![Value::Int(1), Value::Text("a".to_owned())],
            ],
        )));
        let aligns: Vec<TextAlign> = table.columns.iter().map(|column| column.align).collect();
        assert_eq!(aligns[1..], [TextAlign::Right, TextAlign::Left]);
    }

    #[test]
    fn a_sorted_answer_for_an_old_result_or_sort_is_dropped() {
        let numbers = |values: &[i64]| {
            Arc::new(ResultSet::new(
                vec![sql_db::Column {
                    name: "n".to_owned(),
                    type_name: "int".to_owned(),
                }],
                values
                    .iter()
                    .map(|value| vec![Value::Int(*value)])
                    .collect(),
            ))
        };
        let mut table = ResultsTable::default();
        let old = numbers(&[2, 1]);
        table.set_result(old.clone());
        table.sort_by(0, ColumnSort::Ascending);
        let sort = table.sort();
        let sorted = ShownRows::new(&old, None, sort);
        // The grid keeps its rows until the sorted ones arrive.
        assert_eq!(table.shown_rows(), None);
        table.set_result(numbers(&[2, 1]));
        assert!(!table.show_rows(&old, sort, sorted));
        assert_eq!(table.shown_rows(), None);
        let current = table.result.clone();
        table.sort_by(0, ColumnSort::Descending);
        let stale = ShownRows::new(&current, None, sort);
        assert!(!table.show_rows(&current, sort, stale));
        let sort = table.sort();
        let sorted = ShownRows::new(&current, None, sort);
        assert!(table.show_rows(&current, sort, sorted));
        assert_eq!(table.shown_rows().as_deref(), Some(&vec![0, 1]));
    }

    #[test]
    fn sorts_by_a_column_without_moving_rows() {
        let result = ResultSet::new(
            vec![sql_db::Column {
                name: "n".to_owned(),
                type_name: "int".to_owned(),
            }],
            vec![
                vec![Value::Int(3)],
                vec![Value::Null],
                vec![Value::Int(1)],
                vec![Value::Int(3)],
            ],
        );
        let order = |filtered: Option<Vec<usize>>, sort| {
            ShownRows::new(&result, filtered.map(Arc::new), Some((0, sort)))
                .order
                .map(|order| order.to_vec())
        };
        assert_eq!(order(None, ColumnSort::Default), None);
        assert_eq!(order(None, ColumnSort::Ascending), Some(vec![1, 2, 0, 3]));
        assert_eq!(order(None, ColumnSort::Descending), Some(vec![0, 3, 2, 1]));
        // A filter narrows the rows before they are sorted.
        let no_filters = ColumnFilters::new();
        let threes = matching_rows(&result, "3", &no_filters);
        assert_eq!(threes, vec![0, 3]);
        assert_eq!(matching_rows(&result, "null", &no_filters), vec![1]);
        let without_nulls = ColumnFilters::from([(
            0,
            ColumnFilter::Except(std::collections::HashSet::from([(&Value::Null).into()])),
        )]);
        assert_eq!(matching_rows(&result, "", &without_nulls), vec![0, 2, 3]);
        assert_eq!(matching_rows(&result, "1", &without_nulls), vec![2]);
        assert_eq!(
            order(Some(vec![1, 2, 3]), ColumnSort::Descending),
            Some(vec![3, 2, 1])
        );
        assert_eq!(
            order(Some(threes.clone()), ColumnSort::Default),
            Some(threes)
        );
        assert_eq!(whole_value(&result, 1, 0), "");
        assert_eq!(whole_value(&result, 2, 0), "1");
        let fields = row_fields(&result, 2);
        assert_eq!(fields.as_slice(), [("n".into(), "1".into())]);
    }
}
