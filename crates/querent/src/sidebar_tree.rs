//! Keyboard movement shared by the sidebar's trees.

use gpui_kit::{Context, ScrollStrategy, UniformListScrollHandle};

/// Rows a half-page step moves by.
const HALF_PAGE_ROWS: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeStep {
    Next,
    Previous,
    HalfPageDown,
    HalfPageUp,
    First,
    Last,
}

/// The row a step reaches; the first move lands on the first row.
fn target(cursor: Option<usize>, rows: usize, step: TreeStep) -> Option<usize> {
    let last = rows.checked_sub(1)?;
    let target = match (cursor, step) {
        (_, TreeStep::Last) => last,
        (None, _) | (_, TreeStep::First) => 0,
        (Some(row), TreeStep::Next) => row + 1,
        (Some(row), TreeStep::Previous) => row.saturating_sub(1),
        (Some(row), TreeStep::HalfPageDown) => row + HALF_PAGE_ROWS,
        (Some(row), TreeStep::HalfPageUp) => row.saturating_sub(HALF_PAGE_ROWS),
    };
    Some(target.min(last))
}

pub trait SidebarTree: Sized + 'static {
    fn row_count(&self) -> usize;
    /// The row the keyboard is on.
    fn cursor(&mut self) -> &mut Option<usize>;
    fn scroll(&self) -> &UniformListScrollHandle;
    /// Does what a click on the row does.
    fn activate(&mut self, row: usize, cx: &mut Context<Self>);

    fn step(&mut self, step: TreeStep, cx: &mut Context<Self>) {
        let rows = self.row_count();
        let reached = target(*self.cursor(), rows, step);
        *self.cursor() = reached;
        if let Some(row) = reached {
            self.scroll().scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn activate_cursor(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = *self.cursor() {
            self.activate(row, cx);
        }
    }

    fn clear_cursor(&mut self, cx: &mut Context<Self>) {
        *self.cursor() = None;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_stay_on_the_rows() {
        assert_eq!(target(None, 0, TreeStep::Next), None);
        assert_eq!(target(None, 3, TreeStep::Next), Some(0));
        assert_eq!(target(None, 3, TreeStep::Last), Some(2));
        assert_eq!(target(Some(2), 3, TreeStep::Next), Some(2));
        assert_eq!(target(Some(0), 3, TreeStep::Previous), Some(0));
        assert_eq!(target(Some(4), 40, TreeStep::HalfPageDown), Some(19));
        // Rows may have gone since the last step.
        assert_eq!(target(Some(30), 5, TreeStep::Previous), Some(4));
    }
}
