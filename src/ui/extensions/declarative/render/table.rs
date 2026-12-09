//! Table filtering is local to the native widget.

use std::sync::{Arc, Weak};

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
        let search = search::field(&input)
            .small()
            .w_full()
            .max_w(prefs::scaled(240.))
            .aria_label("Фильтр таблицы")
            .cleanable(true);
        let (table, no_matches) = if MatchingRows::can_cache(self.rows.len(), &query) {
            let matched = window.with_id(self.id.clone(), |window| {
                window.use_keyed_state("matching-rows", cx, |_, _| MatchingRows::default())
            });
            matched.update(cx, |matched, _| matched.prepare(&self.rows, query));
            let indices = &matched.read(cx).indices;
            let rows = indices
                .iter()
                .map(|&index| self.rows[usize::from(index)].as_slice());
            (render(&self.columns, rows, cx), indices.is_empty())
        } else {
            let mut rows = self
                .rows
                .iter()
                .map(Vec::as_slice)
                .filter(|row| row_matches(row, &query))
                .peekable();
            let no_matches = !query.is_empty() && rows.peek().is_none();
            (render(&self.columns, rows, cx), no_matches)
        };
        v_flex()
            .min_w_0()
            .gap_2()
            .child(search)
            .child(table)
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

/// The filter is local window state. Keep row indices, never another owner
/// of a table payload. A different accepted row snapshot needs a fresh match.
#[derive(Default)]
struct MatchingRows {
    source: Weak<Vec<Vec<String>>>,
    query: Box<str>,
    indices: Box<[u16]>,
}

impl MatchingRows {
    fn can_cache(rows: usize, query: &str) -> bool {
        // Keep this per visible filtered table small even when everything
        // matches: up to 16 KiB of indices and 1 KiB of normalized query.
        (32..=8192).contains(&rows) && !query.is_empty() && query.len() <= 1024
    }

    fn prepare(&mut self, source: &Arc<Vec<Vec<String>>>, query: String) {
        let same_source = self.source.as_ptr() == Arc::as_ptr(source);
        if same_source && self.query.as_ref() == query {
            return;
        }
        // A cell containing the new normalized query must also contain any
        // previous query contained in it. Never reuse hits for a new snapshot.
        if same_source && !self.query.is_empty() && query.contains(self.query.as_ref()) {
            let mut indices = std::mem::take(&mut self.indices).into_vec();
            indices.retain(|&index| row_matches(&source[usize::from(index)], &query));
            self.indices = indices.into_boxed_slice();
        } else {
            self.indices = source
                .iter()
                .enumerate()
                .filter_map(|(index, row)| row_matches(row, &query).then_some(index as u16))
                .collect();
        }
        if !same_source {
            self.source = Arc::downgrade(source);
        }
        self.query = query.into_boxed_str();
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
                    .map(|cell| div().flex_1().min_w_0().child(faded(cell.as_str()))),
            )
    };
    v_flex()
        .min_w_0()
        .child(line(columns, true))
        .children(rows.into_iter().map(|row| line(row, false)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{MatchingRows, row_matches};

    #[test]
    fn matching_rows_follow_the_query_and_the_current_snapshot() {
        assert!(MatchingRows::can_cache(8192, "север"));
        assert!(!MatchingRows::can_cache(8193, "север"));
        assert!(!MatchingRows::can_cache(500, &"я".repeat(513)));
        assert!(!MatchingRows::can_cache(500, ""));
        assert!(!MatchingRows::can_cache(31, "юг"));
        let first = Arc::new(vec![
            vec!["Север".into()],
            vec!["ЮГ".into()],
            vec!["север".into()],
        ]);
        let mut matches = MatchingRows::default();
        matches.prepare(&first, "север".into());
        assert_eq!(matches.indices.as_ref(), &[0, 2]);
        assert_eq!(Arc::strong_count(&first), 1);
        matches.prepare(&first, "юг".into());
        assert_eq!(matches.indices.as_ref(), &[1]);

        let second = Arc::new(vec![vec!["ЮГ".into()], vec!["Север".into()]]);
        matches.prepare(&second, "юг".into());
        assert_eq!(matches.indices.as_ref(), &[0]);
        matches.prepare(&second, "восток".into());
        assert!(matches.indices.is_empty());
        assert_eq!(Arc::strong_count(&second), 1);
    }

    #[test]
    fn narrowing_and_broadening_keep_the_same_order_as_a_full_search() {
        let rows = Arc::new(vec![
            vec!["ФАЙЛЫ на сервере".into()],
            vec!["Серверные настройки".into()],
            vec!["Файлы локально".into()],
            vec!["ΟΣ".into()],
            vec!["ΟΣΑ".into()],
        ]);
        let mut matches = MatchingRows::default();
        for query in [
            "файлы",
            "файлы на",
            "файлы на сервере",
            "файлы",
            "фай",
            "ος",
            "οσα",
        ] {
            matches.prepare(&rows, query.into());
            let all: Vec<_> = rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| row_matches(row, query).then_some(index as u16))
                .collect();
            assert_eq!(matches.indices.as_ref(), all);
        }

        matches.prepare(&rows, "not found".into());
        assert!(matches.indices.is_empty());
        let replacement = Arc::new(vec![vec!["not found? now yes".into()]]);
        matches.prepare(&replacement, "not found?".into());
        assert_eq!(matches.indices.as_ref(), &[0]);
    }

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
