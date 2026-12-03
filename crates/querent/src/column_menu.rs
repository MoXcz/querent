//! The menu a grid column's header button opens: sort, and the values to keep.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::separator::Separator;
use gpui_kit::component::table::{ColumnSort, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable, Sizable as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window, div,
    prelude::FluentBuilder as _, rems, uniform_list,
};
use sql_db::{ResultSet, Value};

use crate::cell_stats::group_digits;
use crate::results_table::{ResultsTable, single_line};

/// Hovering a header with this group shows its menu button.
pub const COLUMN_HEADER_GROUP: &str = "column-header";

const MENU_WIDTH_REMS: f32 = 17.5;
const ROW_HEIGHT_REMS: f32 = 1.75;
const MAX_VISIBLE_ROWS: u8 = 9;
/// Values the list shows, as in Excel; a search still looks through all of them.
const MAX_LISTED_VALUES: usize = 10_000;

/// What makes two cells of a column the same value; `None` is NULL.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CellKey(Option<Box<str>>);

impl From<&Value> for CellKey {
    fn from(value: &Value) -> Self {
        Self((*value != Value::Null).then(|| value.to_string().into()))
    }
}

/// The values a column may have to keep its row; holds whichever list is shorter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnFilter {
    Only(HashSet<CellKey>),
    Except(HashSet<CellKey>),
}

impl ColumnFilter {
    /// `None` when every value is ticked.
    fn from_ticks(values: &[DistinctValue], unticked: &HashSet<usize>) -> Option<Self> {
        if unticked.is_empty() {
            return None;
        }
        let keys = |ticked: bool| {
            values
                .iter()
                .enumerate()
                .filter(|(index, _)| unticked.contains(index) != ticked)
                .map(|(_, value)| value.key.clone())
                .collect()
        };
        Some(if unticked.len() * 2 > values.len() {
            Self::Only(keys(true))
        } else {
            Self::Except(keys(false))
        })
    }

    pub fn keeps(&self, value: &Value) -> bool {
        self.keeps_key(&CellKey::from(value))
    }

    fn keeps_key(&self, key: &CellKey) -> bool {
        match self {
            Self::Only(kept) => kept.contains(key),
            Self::Except(dropped) => !dropped.contains(key),
        }
    }
}

#[derive(Debug, Clone)]
struct DistinctValue {
    key: CellKey,
}

impl DistinctValue {
    fn text(&self) -> &str {
        self.key.0.as_deref().unwrap_or("NULL")
    }

    fn matches(&self, needle: &str) -> bool {
        self.text().to_lowercase().contains(needle)
    }

    /// Built as a row is drawn, not for every value of a column of unique ids.
    fn label(&self) -> SharedString {
        match self.key.0.as_deref() {
            Some("") => "(empty)".into(),
            Some(text) => single_line(text),
            None => "NULL".into(),
        }
    }
}

/// The column's values once each, in the order the grid sorts them.
fn distinct_values(result: &ResultSet, column: usize) -> Vec<DistinctValue> {
    let mut first_seen: HashMap<CellKey, &Value> = HashMap::new();
    for value in result.rows.iter().filter_map(|row| row.get(column)) {
        first_seen.entry(CellKey::from(value)).or_insert(value);
    }
    let mut values: Vec<(CellKey, &Value)> = first_seen.into_iter().collect();
    values.sort_by_cached_key(|(_, value)| value.sort_key());
    values
        .into_iter()
        .map(|(key, _)| DistinctValue { key })
        .collect()
}

/// The positions in `values` that contain `needle`, which must be lowercase.
fn matching_values(values: &[DistinctValue], needle: &str) -> Vec<usize> {
    values
        .iter()
        .enumerate()
        .filter(|(_, value)| needle.is_empty() || value.matches(needle))
        .map(|(index, _)| index)
        .collect()
}

/// The unticked values and, during a search, those it leaves out of the list.
fn with_unlisted(
    values: &[DistinctValue],
    unticked: &HashSet<usize>,
    needle: &str,
) -> HashSet<usize> {
    let listed: HashSet<usize> = matching_values(values, needle).into_iter().collect();
    (0..values.len())
        .filter(|index| unticked.contains(index) || !listed.contains(index))
        .collect()
}

pub struct ColumnMenu {
    table: WeakEntity<TableState<ResultsTable>>,
    column: usize,
    sort: Option<ColumnSort>,
    filter: Option<ColumnFilter>,
    /// The result was cut, so there may be values it does not have.
    truncated: bool,
    search: Entity<InputState>,
    /// `None` until they are collected.
    values: Option<Arc<Vec<DistinctValue>>>,
    unticked: HashSet<usize>,
    /// Positions in `values` that match the search.
    found: Vec<usize>,
    _collect_task: Task<()>,
    search_task: Option<Task<()>>,
    _subscription: Subscription,
}

impl ColumnMenu {
    /// Takes what it shows as arguments: the table is being updated while it is built.
    pub fn new(
        table: WeakEntity<TableState<ResultsTable>>,
        column: usize,
        sort: Option<ColumnSort>,
        filter: Option<ColumnFilter>,
        result: Arc<ResultSet>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let subscription = cx.subscribe_in(
            &search,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.schedule_search(cx),
                InputEvent::PressEnter { .. } => this.apply(window, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            },
        );
        search.focus_handle(cx).focus(window, cx);
        let truncated = result.truncated;
        let collect_task = cx.spawn(async move |this, cx| {
            let values = cx
                .background_executor()
                .spawn(async move { distinct_values(&result, column) })
                .await;
            let collected = this.update(cx, |this, cx| {
                if let Some(filter) = &this.filter {
                    this.unticked = values
                        .iter()
                        .enumerate()
                        .filter(|(_, value)| !filter.keeps_key(&value.key))
                        .map(|(index, _)| index)
                        .collect();
                }
                this.values = Some(Arc::new(values));
                this.schedule_search(cx);
            });
            if let Err(error) = collected {
                tracing::debug!(%error, "column menu closed before its values were collected");
            }
        });
        Self {
            table,
            column,
            sort,
            filter,
            truncated,
            search,
            values: None,
            unticked: HashSet::new(),
            found: Vec::new(),
            _collect_task: collect_task,
            search_task: None,
            _subscription: subscription,
        }
    }

    pub fn column(&self) -> usize {
        self.column
    }

    pub fn search_focus(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }

    fn needle(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        let Some(values) = self.values.clone() else {
            return;
        };
        let needle = self.needle(cx);
        self.search_task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { matching_values(&values, &needle) })
                .await;
            let shown = this.update(cx, |this, cx| {
                this.found = found;
                cx.notify();
            });
            if let Err(error) = shown {
                tracing::debug!(%error, "column menu closed before its search ended");
            }
        }));
    }

    fn update_table(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut ResultsTable)) {
        let updated = self.table.update(cx, |table, cx| {
            change(table.delegate_mut());
            table.delegate_mut().close_column_menu();
            cx.notify();
        });
        if let Err(error) = updated {
            tracing::debug!(%error, "grid closed before its column menu");
        }
    }

    /// Sorts, or goes back to the server's order when already sorted that way.
    fn choose_sort(&self, sort: ColumnSort, cx: &mut Context<Self>) {
        let sort = if self.sort == Some(sort) {
            ColumnSort::Default
        } else {
            sort
        };
        let column = self.column;
        self.update_table(cx, |table| table.sort_by(column, sort));
    }

    fn can_apply(&self) -> bool {
        self.found
            .iter()
            .any(|index| !self.unticked.contains(index))
    }

    fn apply(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(values) = self.values.clone().filter(|_| self.can_apply()) else {
            return;
        };
        let dropped = with_unlisted(&values, &self.unticked, &self.needle(cx));
        if dropped.len() == values.len() {
            return;
        }
        let filter = ColumnFilter::from_ticks(&values, &dropped);
        let column = self.column;
        self.update_table(cx, |table| table.set_column_filter(column, filter));
    }

    fn clear_filter(&self, cx: &mut Context<Self>) {
        let column = self.column;
        self.update_table(cx, |table| table.set_column_filter(column, None));
    }

    fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.unticked.remove(&index) {
            self.unticked.insert(index);
        }
        cx.notify();
    }

    /// Ticks or unticks the values the search found.
    fn set_all(&mut self, ticked: bool, cx: &mut Context<Self>) {
        for index in &self.found {
            if ticked {
                self.unticked.remove(index);
            } else {
                self.unticked.insert(*index);
            }
        }
        cx.notify();
    }

    fn render_sort(
        &self,
        id: &'static str,
        label: &'static str,
        icon: LucideIcon,
        sort: ColumnSort,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        Button::new(id)
            .ghost()
            .small()
            .w_full()
            .accessibility_label(label)
            // A button centers its own icon and label.
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(Icon::new(icon).small())
                    .child(label),
            )
            .selected(self.sort == Some(sort))
            .on_click(cx.listener(move |this, _, _, cx| this.choose_sort(sort, cx)))
    }

    fn render_values(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(values) = &self.values else {
            return Vec::new();
        };
        range
            .filter_map(|position| {
                let index = *self.found.get(position)?;
                let value = values.get(index)?;
                let is_null = value.key.0.is_none();
                let label = value.label();
                Some(
                    value_row(
                        Checkbox::new(("column-value", index))
                            .checked(!self.unticked.contains(&index))
                            .accessibility_label(label.clone())
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx))),
                        div()
                            .id(("column-value-label", index))
                            .when(is_null, |label| {
                                label.text_color(cx.theme().muted_foreground)
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx))),
                    )
                    .into_any_element(),
                )
            })
            .collect()
    }

    fn render_select_all(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ticked = self
            .found
            .iter()
            .filter(|index| !self.unticked.contains(index))
            .count();
        let all = ticked == self.found.len();
        value_row(
            Checkbox::new("column-select-all")
                .checked(all)
                .indeterminate(ticked > 0 && !all)
                .accessibility_label("Select all")
                .on_click(cx.listener(move |this, _, _, cx| this.set_all(!all, cx))),
            div()
                .id("column-select-all-label")
                .child("Select all")
                .on_click(cx.listener(move |this, _, _, cx| this.set_all(!all, cx))),
        )
    }
}

fn value_row(
    checkbox: Checkbox,
    label: gpui_kit::Stateful<gpui_kit::Div>,
) -> impl IntoElement + use<> {
    h_flex()
        .w_full()
        .h(rems(ROW_HEIGHT_REMS))
        .px_2()
        .gap_2()
        .text_sm()
        .child(checkbox)
        .child(label.flex_1().min_w_0().truncate())
}

impl Render for ColumnMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let listed = self.found.len().min(MAX_LISTED_VALUES);
        let visible_rows = u8::try_from(listed)
            .unwrap_or(MAX_VISIBLE_ROWS)
            .min(MAX_VISIBLE_ROWS);
        let muted = cx.theme().muted_foreground;
        let note = move |text: &'static str| div().px_2().text_xs().text_color(muted).child(text);
        let list = if self.values.is_none() {
            note("Collecting values…").into_any_element()
        } else if self.found.is_empty() {
            note("No values found").into_any_element()
        } else {
            v_flex()
                .child(self.render_select_all(cx))
                .child(
                    uniform_list(
                        "column-values",
                        listed,
                        cx.processor(|this, range: Range<usize>, _, cx| {
                            this.render_values(range, cx)
                        }),
                    )
                    .h(rems(f32::from(visible_rows) * ROW_HEIGHT_REMS)),
                )
                .into_any_element()
        };
        v_flex()
            .w(rems(MENU_WIDTH_REMS))
            .gap_1()
            .child(self.render_sort(
                "column-sort-ascending",
                "Sort ascending",
                LucideIcon::ArrowUp,
                ColumnSort::Ascending,
                cx,
            ))
            .child(self.render_sort(
                "column-sort-descending",
                "Sort descending",
                LucideIcon::ArrowDown,
                ColumnSort::Descending,
                cx,
            ))
            .child(Separator::horizontal().my_1())
            .child(
                Input::new(&self.search)
                    .small()
                    .prefix(Icon::new(LucideIcon::Search).small()),
            )
            .child(list)
            .children((self.found.len() > listed).then(|| {
                div().px_2().text_xs().text_color(muted).child(format!(
                    "Showing the first {} of {} values; search to find the rest",
                    group_digits(&listed.to_string()),
                    group_digits(&self.found.len().to_string())
                ))
            }))
            .children(
                self.truncated
                    .then(|| note("Only values in the rows that were loaded")),
            )
            .child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .child(
                        Button::new("column-apply")
                            .primary()
                            .small()
                            .label("Apply")
                            .disabled(!self.can_apply())
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    )
                    .children(self.filter.is_some().then(|| {
                        Button::new("column-clear")
                            .ghost()
                            .small()
                            .label("Clear filter")
                            .on_click(cx.listener(|this, _, _, cx| this.clear_filter(cx)))
                    })),
            )
    }
}

/// Opens the menu; shows how the column is sorted and filtered, or a chevron on hover.
#[derive(IntoElement)]
pub struct ColumnMenuButton {
    pub sort: Option<ColumnSort>,
    pub filtered: bool,
    pub open: bool,
}

impl Selectable for ColumnMenuButton {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl RenderOnce for ColumnMenuButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let sort_icon = match self.sort {
            Some(ColumnSort::Ascending) => Some(LucideIcon::ArrowUp),
            Some(ColumnSort::Descending) => Some(LucideIcon::ArrowDown),
            Some(ColumnSort::Default) | None => None,
        };
        let icon = |name: LucideIcon| Icon::new(name).size_3().flex_none();
        let marked = sort_icon.is_some() || self.filtered;
        h_flex()
            .flex_none()
            .h_5()
            .min_w_5()
            .px_1()
            .gap_0p5()
            .justify_center()
            .rounded(cx.theme().radius)
            .when(!marked && !self.open, |button| {
                button
                    .invisible()
                    .group_hover(COLUMN_HEADER_GROUP, gpui_kit::Styled::visible)
            })
            .hover(|button| button.bg(cx.theme().secondary_hover))
            .when(self.open, |button| button.bg(cx.theme().secondary_hover))
            .children(sort_icon.map(icon))
            .children(self.filtered.then(|| icon(LucideIcon::ListFilter)))
            .children((!marked).then(|| icon(LucideIcon::ChevronDown)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(values: Vec<Value>) -> ResultSet {
        ResultSet::new(
            vec![sql_db::Column {
                name: "v".to_owned(),
                type_name: "text".to_owned(),
            }],
            values.into_iter().map(|value| vec![value]).collect(),
        )
    }

    fn text(value: &str) -> Value {
        Value::Text(value.to_owned())
    }

    #[test]
    fn lists_each_value_once_in_grid_order() {
        let labels = |values: Vec<Value>| -> Vec<String> {
            distinct_values(&result(values), 0)
                .iter()
                .map(|value| value.label().to_string())
                .collect()
        };
        assert_eq!(
            labels(vec![
                Value::Int(10),
                Value::Int(9),
                Value::Null,
                Value::Int(10),
                Value::Null
            ]),
            ["NULL", "9", "10"]
        );
        assert_eq!(
            labels(vec![text("b"), text(""), text("a")]),
            ["(empty)", "a", "b"]
        );
        // The text NULL is not the missing value.
        assert_eq!(labels(vec![text("NULL"), Value::Null]), ["NULL", "NULL"]);
    }

    #[test]
    fn search_finds_values_past_what_a_label_shows() {
        let long = format!("{}Needle", "x".repeat(1_000));
        let values = distinct_values(&result(vec![text(&long), text("other"), Value::Null]), 0);
        assert_eq!(matching_values(&values, "needle"), [2]);
        assert_eq!(matching_values(&values, "null"), [0]);
        assert_eq!(matching_values(&values, ""), [0, 1, 2]);
    }

    #[test]
    fn applying_a_search_keeps_only_its_ticked_matches() {
        let values = distinct_values(&result(vec![text("app"), text("apple"), text("web")]), 0);
        let dropped = |unticked: &[usize], needle: &str| {
            let unticked = unticked.iter().copied().collect();
            let mut dropped: Vec<usize> = with_unlisted(&values, &unticked, needle)
                .into_iter()
                .collect();
            dropped.sort_unstable();
            dropped
        };
        assert_eq!(dropped(&[], "app"), [2]);
        assert_eq!(dropped(&[1], "app"), [1, 2]);
        assert_eq!(dropped(&[1], ""), [1]);
    }

    #[test]
    fn a_filter_holds_the_shorter_list_and_keeps_the_ticked_values() {
        let values = distinct_values(&result(vec![text("a"), text("b"), text("c")]), 0);
        assert_eq!(ColumnFilter::from_ticks(&values, &HashSet::new()), None);
        let except = ColumnFilter::from_ticks(&values, &HashSet::from([0])).unwrap();
        assert!(matches!(&except, ColumnFilter::Except(keys) if keys.len() == 1));
        let only = ColumnFilter::from_ticks(&values, &HashSet::from([0, 2])).unwrap();
        assert!(matches!(&only, ColumnFilter::Only(keys) if keys.len() == 1));
        let kept = |filter: &ColumnFilter| -> Vec<bool> {
            ["a", "b", "c"]
                .iter()
                .map(|value| filter.keeps(&text(value)))
                .collect()
        };
        assert_eq!(kept(&except), [false, true, true]);
        assert_eq!(kept(&only), [false, true, false]);
    }
}
