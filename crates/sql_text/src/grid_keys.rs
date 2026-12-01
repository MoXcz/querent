//! Vim keys for a grid of cells, as a pure state machine, and where its motions land.

use crate::vim::{Key, WindowMove};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridMotion {
    Left(usize),
    Right(usize),
    Up(usize),
    Down(usize),
    /// Half a screen per count.
    HalfPageUp(usize),
    HalfPageDown(usize),
    PageUp,
    PageDown,
    FirstColumn,
    LastColumn,
    FirstRow,
    LastRow,
    /// A row by its number, from 1.
    Row(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridVisual {
    Cells,
    Rows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridCommand {
    Move(GridMotion),
    /// Visual mode began, changed or ended.
    Visual(Option<GridVisual>),
    /// Copy the selection, then leave visual mode.
    Yank,
    YankRow,
    Search,
    Window(WindowMove),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridOutcome {
    /// Not a grid key; the app handles it.
    Passed,
    /// Part of a command.
    Pending,
    Run(GridCommand),
}

/// Counts above this are typos.
const MAX_COUNT: usize = 10_000_000;

#[derive(Debug, Default)]
pub struct GridKeys {
    count: Option<usize>,
    prefix: Option<Key>,
    visual: Option<GridVisual>,
}

impl GridKeys {
    #[must_use]
    pub fn visual(&self) -> Option<GridVisual> {
        self.visual
    }

    /// Forgets visual mode and any unfinished command, as a mouse click does.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn handle(&mut self, key: Key) -> GridOutcome {
        if let Some(prefix) = self.prefix.take() {
            return self.finish(prefix, key);
        }
        if let Key::Char(digit) = key
            && let Some(value) = digit.to_digit(10)
            && (value > 0 || self.count.is_some())
        {
            let count = self.count.unwrap_or(0).saturating_mul(10);
            self.count = Some(count.saturating_add(value as usize).min(MAX_COUNT));
            return GridOutcome::Pending;
        }
        let typed = self.count.take();
        let count = typed.unwrap_or(1);
        let motion = match key {
            Key::Char('h' | 'b') | Key::Backspace => GridMotion::Left(count),
            Key::Char('l' | 'w' | 'e' | ' ') => GridMotion::Right(count),
            Key::Char('j') => GridMotion::Down(count),
            Key::Char('k') => GridMotion::Up(count),
            Key::Char('0' | '^') => GridMotion::FirstColumn,
            Key::Char('$') => GridMotion::LastColumn,
            Key::Char('G') => typed.map_or(GridMotion::LastRow, GridMotion::Row),
            Key::Ctrl('d') => GridMotion::HalfPageDown(count),
            Key::Ctrl('u') => GridMotion::HalfPageUp(count),
            Key::Char('g') | Key::Ctrl('w') => {
                self.count = typed;
                self.prefix = Some(key);
                return GridOutcome::Pending;
            }
            Key::Char('y') if self.visual.is_none() => {
                self.prefix = Some(key);
                return GridOutcome::Pending;
            }
            Key::Char('y') => {
                self.visual = None;
                return GridOutcome::Run(GridCommand::Yank);
            }
            Key::Char('v') => return self.toggle(GridVisual::Cells),
            Key::Char('V') => return self.toggle(GridVisual::Rows),
            Key::Char('/') => return GridOutcome::Run(GridCommand::Search),
            Key::Escape | Key::Ctrl('[') if self.visual.take().is_some() => {
                return GridOutcome::Run(GridCommand::Visual(None));
            }
            Key::Escape if typed.is_some() => return GridOutcome::Pending,
            Key::Char(_) | Key::Ctrl(_) | Key::Escape | Key::Enter => return GridOutcome::Passed,
        };
        GridOutcome::Run(GridCommand::Move(motion))
    }

    fn finish(&mut self, prefix: Key, key: Key) -> GridOutcome {
        let typed = self.count.take();
        let command = match (prefix, key) {
            (Key::Char('g'), Key::Char('g')) => Some(GridCommand::Move(
                typed.map_or(GridMotion::FirstRow, GridMotion::Row),
            )),
            (Key::Char('y'), Key::Char('y')) => Some(GridCommand::YankRow),
            (Key::Ctrl('w'), _) => WindowMove::for_key(key).map(GridCommand::Window),
            _ => None,
        };
        command.map_or(GridOutcome::Pending, GridOutcome::Run)
    }

    fn toggle(&mut self, wanted: GridVisual) -> GridOutcome {
        self.visual = (self.visual != Some(wanted)).then_some(wanted);
        GridOutcome::Run(GridCommand::Visual(self.visual))
    }
}

/// The `(row, column)` a motion reaches from `cell` in a grid of `rows` by
/// `columns`, with `page` rows on screen; `None` for an empty grid.
#[must_use]
pub fn grid_target(
    cell: (usize, usize),
    (rows, columns): (usize, usize),
    page: usize,
    motion: GridMotion,
) -> Option<(usize, usize)> {
    let last_row = rows.checked_sub(1)?;
    let last_column = columns.checked_sub(1)?;
    let (row, column) = cell;
    let half_page = (page / 2).max(1);
    let down = |count: usize| row.saturating_add(count);
    let (row, column) = match motion {
        GridMotion::Left(count) => (row, column.saturating_sub(count)),
        GridMotion::Right(count) => (row, column.saturating_add(count)),
        GridMotion::Up(count) => (row.saturating_sub(count), column),
        GridMotion::Down(count) => (down(count), column),
        GridMotion::HalfPageUp(count) => {
            (row.saturating_sub(half_page.saturating_mul(count)), column)
        }
        GridMotion::HalfPageDown(count) => (down(half_page.saturating_mul(count)), column),
        GridMotion::PageUp => (row.saturating_sub(page), column),
        GridMotion::PageDown => (down(page), column),
        GridMotion::FirstColumn => (row, 0),
        GridMotion::LastColumn => (row, last_column),
        GridMotion::FirstRow => (0, column),
        GridMotion::LastRow => (last_row, column),
        GridMotion::Row(number) => (number.saturating_sub(1), column),
    };
    Some((row.min(last_row), column.min(last_column)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(keys: &mut GridKeys, text: &str) -> GridOutcome {
        let mut outcome = GridOutcome::Pending;
        for character in text.chars() {
            outcome = keys.handle(Key::Char(character));
        }
        outcome
    }

    fn moved(text: &str) -> GridMotion {
        match press(&mut GridKeys::default(), text) {
            GridOutcome::Run(GridCommand::Move(motion)) => motion,
            outcome @ (GridOutcome::Passed | GridOutcome::Pending | GridOutcome::Run(_)) => {
                panic!("{text} gave {outcome:?}")
            }
        }
    }

    #[test]
    fn counts_and_prefixes_make_motions() {
        assert_eq!(moved("j"), GridMotion::Down(1));
        assert_eq!(moved("12j"), GridMotion::Down(12));
        assert_eq!(moved("10l"), GridMotion::Right(10));
        assert_eq!(moved("0"), GridMotion::FirstColumn);
        assert_eq!(moved("G"), GridMotion::LastRow);
        assert_eq!(moved("42G"), GridMotion::Row(42));
        assert_eq!(moved("gg"), GridMotion::FirstRow);
        assert_eq!(moved("7gg"), GridMotion::Row(7));
        let mut keys = GridKeys::default();
        assert_eq!(press(&mut keys, "gx"), GridOutcome::Pending);
        assert_eq!(
            press(&mut keys, "k"),
            GridOutcome::Run(GridCommand::Move(GridMotion::Up(1)))
        );
    }

    #[test]
    fn visual_mode_yanks_and_ends() {
        let mut keys = GridKeys::default();
        assert_eq!(
            press(&mut keys, "v"),
            GridOutcome::Run(GridCommand::Visual(Some(GridVisual::Cells)))
        );
        press(&mut keys, "V");
        assert_eq!(keys.visual(), Some(GridVisual::Rows));
        assert_eq!(press(&mut keys, "y"), GridOutcome::Run(GridCommand::Yank));
        assert_eq!(keys.visual(), None);
        assert_eq!(
            press(&mut keys, "yy"),
            GridOutcome::Run(GridCommand::YankRow)
        );
        press(&mut keys, "v");
        assert_eq!(
            keys.handle(Key::Escape),
            GridOutcome::Run(GridCommand::Visual(None))
        );
        assert_eq!(keys.handle(Key::Escape), GridOutcome::Passed);
    }

    #[test]
    fn app_keys_pass_and_ctrl_w_moves_between_windows() {
        let mut keys = GridKeys::default();
        assert_eq!(keys.handle(Key::Ctrl('c')), GridOutcome::Passed);
        assert_eq!(keys.handle(Key::Enter), GridOutcome::Passed);
        assert_eq!(keys.handle(Key::Ctrl('w')), GridOutcome::Pending);
        assert_eq!(
            keys.handle(Key::Char('k')),
            GridOutcome::Run(GridCommand::Window(WindowMove::Up))
        );
    }

    #[test]
    fn motions_stop_at_the_edges() {
        let target = |cell, motion| grid_target(cell, (100, 4), 20, motion);
        assert_eq!(target((0, 0), GridMotion::Up(3)), Some((0, 0)));
        assert_eq!(target((98, 1), GridMotion::Down(5)), Some((99, 1)));
        assert_eq!(target((5, 1), GridMotion::Right(9)), Some((5, 3)));
        assert_eq!(target((5, 1), GridMotion::HalfPageDown(1)), Some((15, 1)));
        assert_eq!(target((50, 1), GridMotion::PageUp), Some((30, 1)));
        assert_eq!(target((5, 2), GridMotion::Row(1_000)), Some((99, 2)));
        assert_eq!(target((5, 2), GridMotion::Row(1)), Some((0, 2)));
        assert_eq!(target((5, 2), GridMotion::LastColumn), Some((5, 3)));
        assert_eq!(grid_target((0, 0), (0, 4), 20, GridMotion::Down(1)), None);
        assert_eq!(grid_target((9, 9), (3, 0), 20, GridMotion::Down(1)), None);
    }
}
