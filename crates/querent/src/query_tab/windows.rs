//! The tab's two windows, the editor and the results: moving between them and the keys of the grid.

use gpui_kit::component::input::EditorState;
use gpui_kit::{
    Bounds, ContentMask, Context, Entity, Focusable as _, IntoElement, Keystroke,
    ParentElement as _, ScrollStrategy, Styled as _, Window, canvas, div, fill, point, size,
};
use sql_db::Headers;
use sql_text::grid_keys::{GridCommand, GridMotion, GridOutcome, GridVisual};
use sql_text::vim::WindowMove;

use super::{QueryState, QueryTab, ResultView, TabEvent, vim_key};
use crate::results_table::{GridSelect, MoveInGrid};
use crate::settings;

/// The share of the monospace font's size one character is wide.
const CHARACTER_WIDTH: f32 = 0.6;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TabWindow {
    #[default]
    Editor,
    Results,
}

impl QueryTab {
    /// Focuses the window `ctrl-w` last left to the sidebar from.
    pub fn focus_last_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.last_window {
            TabWindow::Editor => self.focus_editor(window, cx),
            TabWindow::Results => self.focus_results(window, cx),
        }
    }

    pub fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn focus_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid_is_shown() {
            self.results.update(cx, |table, cx| {
                table.delegate_mut().ensure_cursor();
                cx.notify();
            });
            self.results.focus_handle(cx).focus(window, cx);
        } else {
            self.results_focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn move_window(
        &mut self,
        from: TabWindow,
        target: WindowMove,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last_window = from;
        match (from, target) {
            (TabWindow::Editor, WindowMove::Down | WindowMove::Next) => {
                self.focus_results(window, cx);
            }
            (TabWindow::Results, WindowMove::Up) => self.focus_editor(window, cx),
            (_, WindowMove::Left) => cx.emit(TabEvent::FocusSidebar),
            (TabWindow::Results, WindowMove::Next) => cx.emit(TabEvent::NextWindow),
            (TabWindow::Editor, WindowMove::Up | WindowMove::Right)
            | (TabWindow::Results, WindowMove::Down | WindowMove::Right) => {}
        }
    }

    pub(super) fn grid_is_shown(&self) -> bool {
        self.view == ResultView::Grid
            && match &self.state {
                QueryState::Idle | QueryState::Running { .. } => true,
                QueryState::Done { output, failed, .. } => {
                    *failed || !output.result_sets.is_empty()
                }
                QueryState::Cancelled { .. } | QueryState::Failed { .. } => false,
            }
    }

    /// Keeps the keys working when the grid that has the focus gives way to an error or a chart.
    pub(super) fn keep_results_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.grid_is_shown() && self.results.focus_handle(cx).is_focused(window) {
            let results_focus = self.results_focus.clone();
            window.defer(cx, move |window, cx| results_focus.focus(window, cx));
        }
    }

    pub(super) fn handle_grid_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let on_grid = self.results.focus_handle(cx).is_focused(window);
        if !settings::get(cx).vim_mode || !(on_grid || self.results_focus.is_focused(window)) {
            return false;
        }
        let Some(key) = vim_key(keystroke) else {
            return false;
        };
        match self.grid_keys.handle(key) {
            GridOutcome::Passed => return false,
            GridOutcome::Run(GridCommand::Window(target)) => {
                self.move_window(TabWindow::Results, target, window, cx);
            }
            GridOutcome::Run(command) if on_grid => self.run_grid_command(command, window, cx),
            GridOutcome::Pending | GridOutcome::Run(_) => {}
        }
        cx.notify();
        true
    }

    fn run_grid_command(
        &mut self,
        command: GridCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            GridCommand::Move(motion) => {
                let select = match self.grid_keys.visual() {
                    None => GridSelect::Cell,
                    Some(GridVisual::Cells) => GridSelect::Extend,
                    Some(GridVisual::Rows) => GridSelect::Rows,
                };
                self.move_in_grid(motion, select, cx);
            }
            GridCommand::Visual(Some(GridVisual::Rows)) => self.select_grid_row(cx),
            GridCommand::Visual(None) => self.collapse_grid_selection(cx),
            GridCommand::Yank => {
                self.copy_rows(Headers::Omit, window, cx);
                self.collapse_grid_selection(cx);
            }
            GridCommand::YankRow => {
                self.select_grid_row(cx);
                self.copy_rows(Headers::Omit, window, cx);
                self.collapse_grid_selection(cx);
            }
            GridCommand::Search => {
                self.filter_input.focus_handle(cx).focus(window, cx);
            }
            GridCommand::Visual(Some(GridVisual::Cells)) | GridCommand::Window(_) => {}
        }
    }

    pub(super) fn on_move_in_grid(
        &mut self,
        action: &MoveInGrid,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The header menu's search box passes on the arrows it does not use.
        if self.results.read(cx).delegate().column_menu_is_open() {
            return;
        }
        let select = match (action.select, self.grid_keys.visual()) {
            (GridSelect::Cell, Some(GridVisual::Cells)) => GridSelect::Extend,
            (GridSelect::Cell, Some(GridVisual::Rows)) => GridSelect::Rows,
            (select, _) => select,
        };
        self.move_in_grid(action.motion, select, cx);
    }

    fn move_in_grid(&mut self, motion: GridMotion, select: GridSelect, cx: &mut Context<Self>) {
        self.results.update(cx, |table, cx| {
            let page = table.visible_range().rows().len();
            let Some((row, column)) = table.delegate_mut().move_cursor(motion, select, page) else {
                return;
            };
            table
                .vertical_scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
            // Column 0 is the pinned row numbers.
            table.scroll_to_col(column + 1, cx);
            cx.notify();
        });
    }

    fn select_grid_row(&mut self, cx: &mut Context<Self>) {
        self.results.update(cx, |table, cx| {
            table.delegate_mut().select_cursor_row();
            cx.notify();
        });
    }

    fn collapse_grid_selection(&mut self, cx: &mut Context<Self>) {
        self.results.update(cx, |table, cx| {
            table.delegate_mut().collapse_selection();
            cx.notify();
        });
    }

    /// "VISUAL" while the grid is in visual mode, for the status bar.
    pub(super) fn grid_mode_label(&self) -> Option<&'static str> {
        self.grid_keys.visual().map(|visual| match visual {
            GridVisual::Cells => "VISUAL",
            GridVisual::Rows => "V-LINE",
        })
    }
}

/// The block cursor at the end of the text, where no character takes a range decoration.
pub(super) fn end_block_cursor(editor: &Entity<EditorState>) -> impl IntoElement + use<> {
    let editor = editor.clone();
    div().absolute().inset_0().child(
        canvas(
            |_, _, _| {},
            move |_, (), window, cx| {
                let theme = gpui_kit::component::Theme::global(cx);
                let (color, width) = (theme.caret, theme.mono_font_size * CHARACTER_WIDTH);
                let Some(geometry) = editor.read(cx).prepaint_caret_geometry() else {
                    return;
                };
                let caret = geometry.cursor_bounds();
                let height = geometry.line_height();
                // Vertical scrolling is not part of the caret's bounds; horizontal scrolling is.
                let top =
                    caret.top() + geometry.scroll_offset().y - (height - caret.size.height) / 2.;
                let cell = Bounds::new(point(caret.left(), top), size(width, height));
                let mask = ContentMask {
                    bounds: geometry.input_bounds(),
                };
                window.with_content_mask(Some(mask), |window| {
                    window.paint_quad(fill(cell, color));
                });
            },
        )
        .size_full(),
    )
}
