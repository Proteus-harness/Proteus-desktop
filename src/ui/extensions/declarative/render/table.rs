//! Table filtering is local to the native widget.

use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::view::{DeclarativeView, WillResize};
use crate::ui::{fade::faded, prefs, search};

#[derive(IntoElement)]
pub(super) struct Filterable {
    pub id: SharedString,
    pub query: Option<SharedString>,
    pub columns: Vec<String>,
    pub rows: Arc<Vec<Vec<String>>>,
    pub owner: WeakEntity<DeclarativeView>,
}

impl Filterable {
    fn input(&self, window: &mut Window, cx: &mut App) -> Entity<InputState> {
        window.use_keyed_state(self.id.clone(), cx, |window, cx| {
            let input = InputState::new(window, cx).placeholder("Фильтр таблицы");
            let input = match &self.query {
                Some(query) => input.default_value(query.clone()),
                None => input,
            };
            let owner = self.owner.clone();
            let id = self.id.clone();
            cx.subscribe_self(move |input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.value();
                    let _ = owner.update(cx, |view, cx| {
                        if value.is_empty() {
                            view.fields.table_queries.remove(&id);
                        } else {
                            view.fields.table_queries.insert(id.clone(), value);
                        }
                        cx.emit(WillResize);
                        cx.notify();
                    });
                }
            })
            .detach();
            input
        })
    }
}

impl RenderOnce for Filterable {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let input = self.input(window, cx);
        let source = input.read(cx).text();
        let query = match source.as_str() {
            Some(text) => text.trim().to_lowercase(),
            None => String::from(source).trim().to_lowercase(),
        };
        let mut rows = self
            .rows
            .iter()
            .map(Vec::as_slice)
            .filter(|row| row_matches(row, &query))
            .peekable();
        let no_matches = !query.is_empty() && rows.peek().is_none();
        v_flex()
            .min_w_0()
            .gap_2()
            .child(
                search::field(&input)
                    .small()
                    .w_full()
                    .max_w(prefs::scaled(240.))
                    .aria_label("Фильтр таблицы")
                    .cleanable(true),
            )
            .child(render(&self.columns, rows, cx))
            .when(no_matches, |table| {
                table.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Ничего не найдено"),
                )
            })
    }
}

fn row_matches(row: &[String], query: &str) -> bool {
    query.is_empty()
        || row.iter().any(|cell| {
            // Avoid a second full scan of long text. Short IDs, counts and
            // paths often need no case mapping at all.
            if cell.len() <= 128
                && cell
                    .bytes()
                    .all(|byte| byte.is_ascii() && !byte.is_ascii_uppercase())
            {
                cell.contains(query)
            } else {
                cell.to_lowercase().contains(query)
            }
        })
}

pub(super) fn render<'a>(
    columns: &[String],
    rows: impl IntoIterator<Item = &'a [String]>,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let line = |cells: &[String], head: bool| {
        h_flex()
            .gap_3()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .text_xs()
            .when(head, |row| {
                row.text_color(theme.muted_foreground).font_semibold()
            })
            .children(
                cells
                    .iter()
                    .map(|cell| div().flex_1().min_w_0().child(faded(cell.clone()))),
            )
    };
    v_flex()
        .min_w_0()
        .child(line(columns, true))
        .children(rows.into_iter().map(|row| line(row, false)))
}

#[cfg(test)]
mod tests {
    use super::row_matches;

    #[test]
    fn table_search_matches_any_cell_including_cyrillic() {
        let row = ["grep".into(), "Поиск по файлам".into()];
        assert!(row_matches(&row, ""));
        assert!(row_matches(&row, "grep"));
        assert!(row_matches(&row, "поиск"));
        assert!(!row_matches(&row, "read_file"));
        assert!(row_matches(&["ΟΣ".into()], "ος"));
        assert!(!row_matches(&["ΟΣ".into()], "οσ"));
    }
}
