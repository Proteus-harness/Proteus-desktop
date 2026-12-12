//! Esc on the settings screen undoes the nearest thing first: a pending
//! removal, a search, an extension subpage, then open forms; finally it
//! leaves for the chat. Unsaved changes keep the
//! screen open, since leaving drops them.

use gpui_kit::component::input::InputState;
use gpui_kit::*;

use super::{SettingsEvent, SettingsView, reveal_key};
use crate::settings::catalog::PageId;

impl SettingsView {
    pub(super) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.removing.take().is_some() {
            cx.notify();
            return;
        }
        if clear_focused(&self.tool_search.clone(), window, cx) {
            self.tool_query.clear();
            cx.notify();
            return;
        }
        if clear_focused(&self.catalogs.search.clone(), window, cx) {
            self.catalogs.query.clear();
            cx.notify();
            return;
        }
        if self.page == PageId::Catalog && self.catalogs.selected.is_some() {
            self.deselect_catalog_entry(cx);
            return;
        }
        if self.page == PageId::Catalog && self.catalog_back(window, cx) {
            return;
        }
        if self.search.read(cx).text().len() != 0 {
            self.search
                .update(cx, |search, cx| search.set_value("", window, cx));
            self.query.clear();
            cx.notify();
            return;
        }
        // Адаптировано из Zed: crates/settings_ui/src/settings_ui.rs
        // (pop_sub_page). Back leaves the actual subpage in one keypress,
        // regardless of which control inside it currently holds focus.
        if matches!(self.page, PageId::Extension(_)) {
            self.select_page(PageId::Extensions, window, cx);
            self.page_focus.focus(window, cx);
            return;
        }
        if !self.open.is_empty() {
            for key in self.open.drain() {
                crate::ui::motion::toggled(reveal_key(&key), false, cx);
            }
            // The focused field may have been inside a form just closed.
            self.nav_focus.focus(window, cx);
            cx.notify();
            return;
        }
        self.request_close(cx);
    }

    /// All explicit close commands use the same unsaved-edit guard.
    pub(in crate::ui) fn request_close(&mut self, cx: &mut Context<Self>) {
        if self.check_close(cx) {
            cx.emit(SettingsEvent::Close);
        }
    }

    /// Guard shared by explicit close and navigation that replaces this view.
    pub(in crate::ui) fn check_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.has_unsaved_changes() {
            let text = if self.storage.saving() {
                "Дождитесь сохранения формата новых чатов"
            } else if self.saving {
                "Профиль сохраняется: дождитесь завершения"
            } else if self.catalogs.busy {
                "Операция с пакетом выполняется: дождитесь завершения"
            } else {
                "Есть несохранённые изменения: сохраните или сбросьте их"
            };
            // The catalog page has no save bar to show the warning.
            if self.page == PageId::Catalog {
                self.catalog_message(Err(anyhow::anyhow!(text)));
                cx.notify();
            } else {
                self.show_feedback(text, true, cx);
            }
            return false;
        }
        true
    }
}

/// Empties a search field that holds the keys and some text.
fn clear_focused(input: &Entity<InputState>, window: &mut Window, cx: &mut App) -> bool {
    let state = input.read(cx);
    if state.text().len() == 0 || !state.focus_handle(cx).is_focused(window) {
        return false;
    }
    input.update(cx, |input, cx| input.set_value("", window, cx));
    true
}
