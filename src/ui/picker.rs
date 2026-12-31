// Адаптировано из Zed: crates/picker/src/picker.rs (query, selection and reveal-selected scrolling)
// and crates/agent_ui/src/language_model_selector.rs (group headings).
//! A searchable, virtualized single-choice control. Callers supply labels and
//! values and may group adjacent choices; headings never become choices.

use gpui_kit::component::input::{Escape, InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;

use super::kit::{ButtonLabel as _, Hint as _};
use super::{fade, prefs, selection};

pub(super) const VISIBLE: usize = 8;
const MIN_NARROW_OPTIONS: usize = 128;

#[derive(Clone, PartialEq)]
pub(super) struct Choice<T, S = SharedString> {
    pub label: S,
    pub value: T,
    pub selected: bool,
    pub group: Option<S>,
}

pub(super) type ChoiceRef<'a, T> = Choice<&'a T, &'a str>;

impl<T> Choice<T> {
    fn borrowed(&self) -> ChoiceRef<'_, T> {
        Choice {
            label: self.label.as_ref(),
            value: &self.value,
            selected: self.selected,
            group: self.group.as_deref(),
        }
    }
}

impl<T: Clone> ChoiceRef<'_, T> {
    pub(super) fn materialize(self) -> Choice<T> {
        Choice {
            label: self.label.into(),
            value: self.value.clone(),
            selected: self.selected,
            group: self.group.map(Into::into),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct MatchedChoice {
    option: usize,
    row: usize,
}

impl MatchedChoice {
    fn heading_at<'a, T>(&self, row: usize, option: &'a Choice<T>) -> Option<&'a SharedString> {
        if row == self.row {
            None
        } else {
            option.group.as_ref()
        }
    }
}

type Pick<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;
type Back = Rc<dyn Fn(&mut Window, &mut App)>;
type RenderLabel<T> = Rc<dyn Fn(&Choice<T>, &mut Window, &mut App) -> AnyElement>;

pub(super) struct Picker<T: Clone + PartialEq + 'static> {
    search: Entity<InputState>,
    searchable: bool,
    title: Option<SharedString>,
    back: Option<Back>,
    list_focus: FocusHandle,
    options: Vec<Choice<T>>,
    matches: Vec<MatchedChoice>,
    matched_query: Option<String>,
    cursor: usize,
    empty: SharedString,
    placeholder: SharedString,
    scroll: UniformListScrollHandle,
    pick: Pick<T>,
    render_label: Option<RenderLabel<T>>,
    marked_selection: bool,
    height_limit: Option<fn(&Window) -> Pixels>,
    _search: Subscription,
}

impl<T: Clone + PartialEq + 'static> Picker<T> {
    pub fn new(
        options: Vec<Choice<T>>,
        placeholder: SharedString,
        empty: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
        pick: impl Fn(T, &mut Window, &mut App) + 'static,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.clone()));
        let subscription = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter(None, cx);
            }
        });
        let mut picker = Self {
            search,
            searchable: true,
            title: None,
            back: None,
            list_focus: cx.focus_handle(),
            options,
            matches: Vec::new(),
            matched_query: None,
            cursor: 0,
            empty,
            placeholder,
            scroll: UniformListScrollHandle::new(),
            pick: Rc::new(pick),
            render_label: None,
            marked_selection: false,
            height_limit: None,
            _search: subscription,
        };
        picker.filter(None, cx);
        picker
    }

    pub fn set_options(
        &mut self,
        options: Vec<Choice<T>>,
        placeholder: SharedString,
        empty: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_captions(placeholder, empty, window, cx);
        if self.options != options {
            self.replace_options(|| options, cx);
        }
    }

    /// Leave an equivalent retained list in place without first cloning
    /// incoming labels and payloads. The source need not live past this call.
    pub fn set_borrowed_options<'a>(
        &mut self,
        options: impl ExactSizeIterator<Item = ChoiceRef<'a, T>> + Clone,
        placeholder: SharedString,
        empty: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_captions(placeholder, empty, window, cx);
        if self.options.len() != options.len()
            || !self
                .options
                .iter()
                .zip(options.clone())
                .all(|(current, incoming)| current.borrowed() == incoming)
        {
            self.replace_options(|| options.map(ChoiceRef::materialize).collect(), cx);
        }
    }

    fn update_captions(
        &mut self,
        placeholder: SharedString,
        empty: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.empty != empty {
            self.empty = empty;
            if self.matches.is_empty() {
                cx.notify();
            }
        }
        if self.placeholder != placeholder {
            self.placeholder = placeholder.clone();
            self.search.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
    }

    fn replace_options(&mut self, build: impl FnOnce() -> Vec<Choice<T>>, cx: &mut Context<Self>) {
        // Keep only the cursor value while copying the next extension catalog.
        // A row can own an arbitrary JSON payload, not just a short name.
        let mut old = std::mem::take(&mut self.options);
        let cursor = self
            .matches
            .get(self.cursor)
            .map(|item| old.swap_remove(item.option).value);
        drop(old);
        self.options = build();
        self.matched_query = None;
        self.filter(cursor, cx);
    }

    pub fn set_pick(&mut self, pick: impl Fn(T, &mut Window, &mut App) + 'static) {
        self.pick = Rc::new(pick);
    }

    /// A committed widget choice uses the panel's accent and checkmark;
    /// moving the keyboard cursor should not move either of them.
    pub fn marked_selection(mut self) -> Self {
        self.marked_selection = true;
        self
    }

    /// Customize only the caption; row geometry, selection, focus and keys
    /// remain shared with every other picker.
    pub fn render_label(
        mut self,
        render: impl Fn(&Choice<T>, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.render_label = Some(Rc::new(render));
        self
    }

    /// Bound the list and its header together, leaving the list itself scrollable.
    pub fn height_limit(mut self, limit: fn(&Window) -> Pixels) -> Self {
        self.set_height_limit(limit);
        self
    }

    pub fn set_height_limit(&mut self, limit: fn(&Window) -> Pixels) {
        self.height_limit = Some(limit);
    }

    pub fn set_header(
        &mut self,
        title: Option<SharedString>,
        back: Option<Back>,
        cx: &mut Context<Self>,
    ) {
        let changed = self.title != title || self.back.is_some() != back.is_some();
        self.title = title;
        self.back = back;
        if changed {
            cx.notify();
        }
    }

    /// The same rows, cursor and keyboard handling serve compact selectors.
    pub fn set_searchable(
        &mut self,
        searchable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.searchable == searchable {
            return;
        }
        let focused = self.focus(cx).contains_focused(window, cx);
        self.searchable = searchable;
        let clear_filter = !searchable && self.search.read(cx).text().len() != 0;
        if !searchable {
            self.search
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if clear_filter {
            self.filter(None, cx);
        } else {
            // Showing or hiding an empty search only changes the header.
            cx.notify();
        }
        if focused {
            self.focus(cx).focus(window, cx);
        }
    }

    pub fn focus(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }

    pub fn search_focus(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }

    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.list_focus.contains_focused(window, cx)
    }

    fn current(&self) -> Option<&Choice<T>> {
        self.matches
            .get(self.cursor)
            .map(|item| &self.options[item.option])
    }

    fn reveal_cursor(&self) {
        if let Some(item) = self.matches.get(self.cursor) {
            // Start at the first heading when the first choice is selected.
            let row = if self.cursor == 0 { 0 } else { item.row };
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    fn filter(&mut self, keep: Option<T>, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        if self.options.len() < MIN_NARROW_OPTIONS {
            // Short menus keep the ordinary contiguous scan.
            self.matches = Vec::new();
            self.matches = matching(&self.options, &query);
        } else {
            rematch(
                &self.options,
                &query,
                self.matched_query.as_deref(),
                &mut self.matches,
            );
        }
        self.cursor = keep
            .as_ref()
            .and_then(|value| {
                self.matches
                    .iter()
                    .position(|item| &self.options[item.option].value == value)
            })
            .or_else(|| {
                query
                    .is_empty()
                    .then(|| {
                        self.matches
                            .iter()
                            .position(|item| self.options[item.option].selected)
                    })
                    .flatten()
            })
            .unwrap_or(0);
        // A pasted megabyte is still a valid search, but need not become
        // a second retained search buffer merely to accelerate later typing.
        self.matched_query =
            (self.options.len() >= MIN_NARROW_OPTIONS && query.len() <= 256).then_some(query);
        self.reveal_cursor();
        cx.notify();
    }

    fn keys(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.searchable
            && event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.shift
            && event.keystroke.key == "f"
        {
            super::search::focus(&self.search, window, cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "up" | "down" | "pageup" | "pagedown" if !self.matches.is_empty() => {
                let count = self.matches.len();
                let row = self.matches[self.cursor].row;
                self.cursor = match event.keystroke.key.as_str() {
                    "up" => (self.cursor + count - 1) % count,
                    "down" => (self.cursor + 1) % count,
                    "pageup" => self
                        .matches
                        .partition_point(|item| item.row < row.saturating_sub(VISIBLE)),
                    _ => {
                        self.matches
                            .partition_point(|item| item.row <= row + VISIBLE)
                            - 1
                    }
                };
                self.reveal_cursor();
                cx.notify();
            }
            // Back is a real header button: its focused Enter
            // must reach the native press/release handler, not commit a row.
            "enter"
                if self.list_focus.is_focused(window)
                    || self.search_focus(cx).is_focused(window) =>
            {
                if let Some(choice) = self.current() {
                    (self.pick)(choice.value.clone(), window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// A rendered row may still receive the pointer event immediately after a
/// refresh. Its captured index is a hint, not the current choice's identity.
fn clicked_match<T: PartialEq>(
    options: &[Choice<T>],
    matches: &[MatchedChoice],
    index: usize,
    value: &T,
) -> Option<usize> {
    let same_value = |item: &MatchedChoice| &options[item.option].value == value;
    if matches.get(index).is_some_and(same_value) {
        Some(index)
    } else {
        matches.iter().position(same_value)
    }
}

fn rematch<T>(
    options: &[Choice<T>],
    query: &str,
    previous_query: Option<&str>,
    matches: &mut Vec<MatchedChoice>,
) {
    if previous_query == Some(query) {
        return;
    }
    // Query is already lowercased and trimmed. A literal extension can only
    // add terms or lengthen the final term; every new match matched before.
    // Recalculate section headings from the surviving original option order.
    // For broad results, release the old index and keep the contiguous scan.
    if previous_query.is_some_and(|previous| query.starts_with(previous))
        && matches.len() <= options.len() / 2
    {
        let previous = std::mem::take(matches);
        *matches = matching_choices(
            query,
            previous
                .into_iter()
                .map(|item| (item.option, &options[item.option])),
        );
    } else {
        *matches = Vec::new();
        *matches = matching(options, query);
    }
}

fn matching<T>(options: &[Choice<T>], query: &str) -> Vec<MatchedChoice> {
    matching_choices(query, options.iter().enumerate())
}

fn matching_choices<'a, T: 'a>(
    query: &str,
    choices: impl Iterator<Item = (usize, &'a Choice<T>)>,
) -> Vec<MatchedChoice> {
    let terms: Vec<_> = query.split_whitespace().collect();
    let mut matches = Vec::new();
    let mut row = 0;
    let mut previous_group = None;
    // Identifiers and provider model labels are usually ASCII. Reuse one
    // short filter buffer, without caching a second copy of every label.
    let mut ascii_label = String::new();
    // Consecutive model choices often share a provider name. Only normalize
    // it when a query term is missing from the choice's own label.
    let mut folded_group: Option<(&str, String)> = None;
    for (index, option) in choices {
        let group = option
            .group
            .as_ref()
            .filter(|group| !group.trim().is_empty());
        if !terms.is_empty() {
            let unicode_label;
            let label: &str = if option.label.is_ascii() {
                ascii_label.clear();
                ascii_label.push_str(&option.label);
                ascii_label.make_ascii_lowercase();
                &ascii_label
            } else {
                // Unicode folding can depend on surrounding characters
                // (such as final sigma), so keep whole-string semantics.
                unicode_label = option.label.to_lowercase();
                &unicode_label
            };
            if !terms.iter().all(|term| {
                if label.contains(term) {
                    return true;
                }
                let Some(group) = group.map(SharedString::as_str) else {
                    return false;
                };
                if folded_group.as_ref().is_none_or(|(name, _)| *name != group) {
                    folded_group = Some((group, group.to_lowercase()));
                }
                folded_group
                    .as_ref()
                    .is_some_and(|(_, heading)| heading.contains(term))
            }) {
                continue;
            }
        }
        if group.is_some() && group != previous_group {
            row += 1;
        }
        previous_group = group;
        matches.push(MatchedChoice { option: index, row });
        row += 1;
    }
    matches
}

fn row_count(matches: &[MatchedChoice]) -> usize {
    matches.last().map_or(0, |item| item.row + 1)
}

/// A heading immediately precedes its first choice. Locate the first row
/// once, then walk the visible range without a second index for hidden rows.
fn visible_matches(
    matches: &[MatchedChoice],
    range: std::ops::Range<usize>,
) -> impl Iterator<Item = (usize, usize, &MatchedChoice)> {
    let mut index = matches.partition_point(|item| item.row < range.start);
    range.map(move |row| {
        if matches[index].row < row {
            index += 1;
        }
        (row, index, &matches[index])
    })
}

impl<T: Clone + PartialEq + 'static> Render for Picker<T> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = row_count(&self.matches);
        // UniformList measures one snapped row and repeats it. Rounding the
        // whole column instead can invent a scroll range at fractional scales.
        let row_height = window.pixel_snap(super::kit::compact_row_height().to_pixels(window.rem_size()));
        let has_header = self.searchable || self.title.is_some() || self.back.is_some();
        let focused = self.contains_focused(window, cx);
        let rows = uniform_list(
            "picker-rows",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                visible_matches(&this.matches, range)
                    .map(|(row, index, item)| {
                        let option = &this.options[item.option];
                        if let Some(title) = item.heading_at(row, option) {
                            return h_flex()
                                .id(("picker-heading", row))
                                .role(Role::Heading)
                                .aria_label(title.clone())
                                .w_full()
                                .min_w_0()
                                .h(row_height)
                                .px_2()
                                .items_center()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .when(row > 0, |header| {
                                    header.border_t_1().border_color(cx.theme().border)
                                })
                                .child(fade::caption("caption", title.clone()))
                                .into_any_element();
                        }
                        let marked = option.selected && this.marked_selection;
                        let cursor = index == this.cursor;
                        let value = option.value.clone();
                        let label = match &this.render_label {
                            Some(render) => render(option, window, cx),
                            None => {
                                fade::caption("caption", option.label.clone()).into_any_element()
                            }
                        };
                        h_flex()
                            .id(("picker-row", row))
                            .role(Role::ListBoxOption)
                            .aria_label(option.label.clone())
                            .aria_selected(option.selected)
                            .relative()
                            .w_full()
                            .min_w_0()
                            .group("picker-selection")
                            .h(row_height)
                            .px_2()
                            .gap(prefs::scaled(super::control_metrics::CHECK_GAP))
                            .items_center()
                            .text_sm()
                            .cursor_pointer()
                            .child(
                                selection::background(
                                    option.selected,
                                    cursor && focused,
                                    "picker-selection",
                                    true,
                                    cx,
                                )
                                .when(marked, |bg| {
                                    bg.bg(crate::ui::shared::choice_fill(cx.theme().list_active_border))
                                }),
                            )
                            .child(div().flex_1().min_w_0().child(label))
                            .when(marked, |row| {
                                row.child(
                                    Icon::new(IconName::Check)
                                        .size(prefs::scaled(super::control_metrics::CHECK))
                                        .text_color(cx.theme().link),
                                )
                            })
                            .when(cursor && focused && super::kit::keyboard(), |row| {
                                row.child(selection::focus(cx))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let Some(index) =
                                    clicked_match(&this.options, &this.matches, index, &value)
                                else {
                                    return;
                                };
                                this.cursor = index;
                                cx.notify();
                                (this.pick)(value.clone(), window, cx);
                            }))
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .h(row_height * count.min(VISIBLE));
        v_flex()
            .id("picker")
            .track_focus(&self.list_focus)
            .tab_stop(true)
            .when_some(self.height_limit, |body, limit| body.max_h(limit(window)))
            .w_full()
            .min_w_0()
            .gap_1()
            .capture_key_down(cx.listener(Self::keys))
            // The input dispatches Escape before raw key handlers. Let an
            // empty field dismiss its popup without a separate collapse step.
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.search.read(cx).text().len() == 0 {
                    cx.propagate();
                } else {
                    this.search.update(cx, |input, cx| input.clean(window, cx));
                    cx.stop_propagation();
                }
            }))
            .when(has_header, |body| {
                let mut header = h_flex().w_full().min_w_0().items_center().gap_1();
                if self.back.is_some() {
                    header = header.child(
                        super::kit::button("picker-back")
                            .debug_selector(|| "picker-back".into())
                            .small()
                            .quiet(cx)
                            .icon(IconName::ChevronLeft)
                            .hint("Назад", cx)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(back) = this.back.clone() {
                                    back(window, cx);
                                }
                            })),
                    );
                }
                if self.searchable {
                    // A picker already owns this line. Don't collapse the field
                    // to a toolbar icon and leave an empty header next to it.
                    header = header.child(
                        div()
                            .debug_selector(|| "picker-search".into())
                            .flex_1()
                            .min_w_0()
                            .child(
                                super::search::field(&self.search)
                                    .aria_label(
                                        self.title
                                            .clone()
                                            .unwrap_or_else(|| self.placeholder.clone()),
                                    )
                                    .small()
                                    .cleanable(true)
                                    .w_full(),
                            ),
                    );
                } else if let Some(title) = self.title.clone() {
                    header = header.child(
                        div()
                            .px_2()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(fade::faded(title)),
                    );
                }
                body.child(header)
            })
            .when(count > 0, |body| {
                body.child(crate::ui::wheel::fades::tracked(
                    rows,
                    self.scroll.clone(),
                    cx.theme().popover,
                    false,
                ))
            })
            .when(count == 0, |body| {
                body.child(
                    div()
                        .px_2()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(self.empty.clone()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(debug_assertions)]
    #[::core::prelude::v1::test]
    fn compact_untitled_picker_keeps_its_back_action() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let clicks = Rc::new(std::cell::Cell::new(0));
        let back = clicks.clone();
        let (picker, cx) = app.add_window_view(|window, cx| {
            let mut picker =
                Picker::<()>::new(Vec::new(), "".into(), "".into(), window, cx, |_, _, _| {});
            picker.set_searchable(false, window, cx);
            picker.set_header(
                None,
                Some(Rc::new(move |_, _| back.set(back.get() + 1))),
                cx,
            );
            picker
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let back = cx.debug_bounds("picker-back").expect("compact back button");
        cx.simulate_click(back.center(), Default::default());
        assert_eq!(clicks.get(), 1);

        picker.update(cx, |picker, cx| picker.set_header(None, None, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("picker-back").is_none());
    }

    #[::core::prelude::v1::test]
    fn query_filters_unicode_words_without_changing_option_identity() {
        let options: Vec<_> = ["OpenAI / Обычная", "Local / Обычная", "OpenAI / Быстрая"]
            .into_iter()
            .enumerate()
            .map(|(value, label)| Choice {
                label: label.into(),
                value,
                selected: value == 1,
                group: None,
            })
            .collect();
        let indices = |query| {
            matching(&options, query)
                .into_iter()
                .map(|choice| choice.option)
                .collect::<Vec<_>>()
        };
        assert_eq!(indices("openai обыч"), vec![0]);
        assert_eq!(indices("обычная"), vec![0, 1]);
        assert!(indices("none").is_empty());
        assert_eq!(indices(""), vec![0, 1, 2]);
    }

    #[::core::prelude::v1::test]
    fn toggling_empty_search_keeps_the_current_choice() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(gpui_kit::init);
        let cx = app.add_empty_window();
        cx.update(|window, cx| {
            let options = ["A", "B"].map(|label| Choice {
                label: label.into(),
                value: label,
                selected: label == "A",
                group: None,
            });
            let picker = cx.new(|cx| {
                Picker::new(
                    options.to_vec(),
                    "".into(),
                    "".into(),
                    window,
                    cx,
                    |_, _, _| {},
                )
            });
            picker.update(cx, |picker, cx| {
                picker.cursor = 1;
                for search in [false, true] {
                    picker.set_searchable(search, window, cx);
                    assert_eq!(picker.current().unwrap().value, "B");
                }
                picker
                    .search
                    .update(cx, |input, cx| input.set_value("B", window, cx));
                picker.filter(None, cx);
                assert_eq!(picker.matches.len(), 1);
                picker.set_searchable(false, window, cx);
                assert_eq!(picker.matches.len(), 2);
                assert_eq!(picker.current().unwrap().value, "A");
            });
        });
    }

    fn visible_rows<'a, T>(
        options: &'a [Choice<T>],
        matches: &[MatchedChoice],
    ) -> Vec<(usize, Option<&'a str>)> {
        visible_matches(matches, 0..row_count(matches))
            .map(|(row, index, item)| {
                let heading = item.heading_at(row, &options[item.option]);
                (index, heading.map(SharedString::as_str))
            })
            .collect()
    }

    #[::core::prelude::v1::test]
    fn provider_queries_keep_matching_sections_and_only_options_are_selectable() {
        let options = [
            ("OpenAI", "Astra"),
            ("OpenAI", "Sol"),
            ("OpenCode Go", "DeepSeek Flash"),
            ("OpenCode Go", "Astra"),
        ]
        .map(|(group, label)| Choice {
            label: label.into(),
            value: (group, label),
            selected: false,
            group: Some(group.into()),
        });
        let choices = matching(&options, "astra");
        assert_eq!(
            visible_rows(&options, &choices),
            [
                (0, Some("OpenAI")),
                (0, None),
                (1, Some("OpenCode Go")),
                (1, None),
            ],
        );
        assert_eq!(
            choices,
            [
                MatchedChoice { option: 0, row: 1 },
                MatchedChoice { option: 3, row: 3 },
            ],
        );
        let choices = matching(&options, "opencode flash");
        assert_eq!(choices, [MatchedChoice { option: 2, row: 1 }]);
        assert_eq!(
            visible_rows(&options, &choices),
            [(0, Some("OpenCode Go")), (0, None)]
        );
    }
    #[::core::prelude::v1::test]
    fn ascii_reuse_keeps_short_labels_and_contextual_unicode_folding() {
        let options =
            ["LONG-LOCAL-ALIAS", "Go", "ΟΣ", "ΟΣA", "İ", "Локальная GO"].map(|label| Choice {
                label: label.into(),
                value: label,
                selected: false,
                group: Some("LOCAL".into()),
            });
        let found = |query| {
            matching(&options, query)
                .into_iter()
                .map(|item| options[item.option].value)
                .collect::<Vec<_>>()
        };
        assert_eq!(found("local go"), ["Go", "Локальная GO"]);
        assert!(found("alias go").is_empty());
        assert_eq!(found("ος"), ["ΟΣ"]);
        assert_eq!(found("οσa"), ["ΟΣA"]);
        assert_eq!(found("i\u{307}"), ["İ"]);
    }

    #[::core::prelude::v1::test]
    fn grouped_queries_reuse_unicode_headings_without_changing_visible_sections() {
        let options = [
            (Some("  ΟΣ  "), "Астра"),
            (Some("OpenAI"), "Unrelated"),
            (Some("  ΟΣ  "), "Астра local"),
            (Some("   "), "ος астра"),
            (Some("  ΟΣ  "), "Астра remote"),
            (Some("  ΟΣ  "), "Rejected"),
        ]
        .map(|(group, label)| Choice {
            label: label.into(),
            value: label,
            selected: label.ends_with("remote"),
            group: group.map(Into::into),
        });
        let choices = matching(&options, "ος астра");
        assert_eq!(
            choices,
            [
                MatchedChoice { option: 0, row: 1 },
                MatchedChoice { option: 2, row: 2 },
                MatchedChoice { option: 3, row: 3 },
                MatchedChoice { option: 4, row: 5 },
            ],
        );
        assert_eq!(
            visible_rows(&options, &choices),
            [
                (0, Some("  ΟΣ  ")),
                (0, None),
                (1, None),
                (2, None),
                (3, Some("  ΟΣ  ")),
                (3, None),
            ],
        );
    }

    #[::core::prelude::v1::test]
    fn narrowing_search_recomputes_headings_and_replacement_discards_prior_indices() {
        let labels = [
            (Some("  ΟΣ  "), "Астра"),
            (Some("OpenAI"), "Unrelated"),
            (Some("  ΟΣ  "), "Астра local"),
            (Some("   "), "ος астра"),
            (Some("  ΟΣ  "), "Астра remote"),
            (Some("  ΟΣ  "), "Rejected"),
            (Some("OpenAI"), "Sol"),
            (None, "ΟΣA"),
            (None, "İ"),
            (None, "branch"),
            (None, "beta"),
            (None, "gamma"),
        ];
        let mut options = labels.map(|(group, label)| Choice {
            label: label.into(),
            value: label,
            selected: label.ends_with("remote"),
            group: group.map(Into::into),
        });
        let mut previous = None;
        let mut actual = Vec::new();
        for raw in [
            "",
            "Ο",
            "ΟΣ",
            "ΟΣ ",
            "ΟΣ А",
            "ΟΣ Астр",
            "ΟΣ Астра remote",
            "ΟΣ Астра r",
            "ΟΣ Астра",
            "ΟΣA",
            "İ",
            "",
            "branch",
            "branchx",
            "branchxy",
        ] {
            let query = raw.trim().to_lowercase();
            rematch(&options, &query, previous.as_deref(), &mut actual);
            assert_eq!(actual, matching(&options, &query), "{raw:?}");
            previous = Some(query);
        }
        options.reverse();
        rematch(&options, "branch", None, &mut actual);
        assert_eq!(actual, matching(&options, "branch"));
    }

    #[::core::prelude::v1::test]
    fn virtual_ranges_keep_the_choice_index_at_group_boundaries() {
        let matches = [
            MatchedChoice { option: 0, row: 1 },
            MatchedChoice { option: 2, row: 2 },
            MatchedChoice { option: 5, row: 4 },
        ];
        let cells = [(0, 0), (1, 0), (2, 1), (3, 2), (4, 2)];
        for start in 0..=row_count(&matches) {
            for end in start..=row_count(&matches) {
                let actual = visible_matches(&matches, start..end)
                    .map(|(row, index, _)| (row, index))
                    .collect::<Vec<_>>();
                assert_eq!(actual, &cells[start..end]);
            }
        }
        assert_eq!(visible_matches(&[], 0..0).next(), None);
    }

    #[::core::prelude::v1::test]
    fn pointer_row_follows_visible_value_across_options_refresh() {
        let choice = |value: &'static str| Choice {
            label: value.into(),
            value,
            selected: false,
            group: None,
        };
        let options = [choice("retained"), choice("other")];
        let all = matching(&options, "");
        assert_eq!(clicked_match(&options, &all, 1, &"retained"), Some(0));
        assert_eq!(clicked_match(&options, &all, 1, &"removed"), None);
        let filtered = matching(&options, "other");
        assert_eq!(clicked_match(&options, &filtered, 0, &"retained"), None);
    }

    #[::core::prelude::v1::test]
    fn replaced_picker_options_refilter_even_when_the_query_did_not_change() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(gpui_kit::init);
        let cx = app.add_empty_window();
        cx.update(|window, cx| {
            let choices = |labels: &[&str]| {
                labels
                    .iter()
                    .enumerate()
                    .map(|(value, label)| Choice {
                        label: (*label).into(),
                        value,
                        selected: false,
                        group: None,
                    })
                    .chain((labels.len()..MIN_NARROW_OPTIONS).map(|value| Choice {
                        label: format!("unrelated-{value}").into(),
                        value,
                        selected: false,
                        group: None,
                    }))
                    .collect::<Vec<_>>()
            };
            let picker = cx.new(|cx| {
                Picker::new(
                    choices(&["old", "other", "feature", "last"]),
                    "".into(),
                    "".into(),
                    window,
                    cx,
                    |_, _, _| {},
                )
            });
            picker.update(cx, |picker, cx| {
                picker
                    .search
                    .update(cx, |input, cx| input.set_value("feature", window, cx));
                picker.filter(None, cx);
                assert_eq!(picker.current().unwrap().label.as_ref(), "feature");
                let next = choices(&["feature-new", "old", "other", "last"]);
                picker.set_borrowed_options(
                    next.iter().map(Choice::borrowed),
                    "".into(),
                    "".into(),
                    window,
                    cx,
                );
                assert_eq!(picker.matches.len(), 1);
                assert_eq!(picker.current().unwrap().label.as_ref(), "feature-new");
                picker.set_options(
                    choices(&["x", "feature-new", "feature-two", "y"]),
                    "".into(),
                    "".into(),
                    window,
                    cx,
                );
                assert_eq!(picker.matches.len(), 2);
                assert_eq!(picker.current().unwrap().label.as_ref(), "feature-new");
            });
        });
    }

    #[::core::prelude::v1::test]
    fn changing_the_empty_caption_preserves_the_current_row() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(gpui_kit::init);
        let cx = app.add_empty_window();
        cx.update(|window, cx| {
            let choices = ["First alias", "Second alias"].map(|label| Choice {
                label: label.into(),
                value: 1,
                selected: false,
                group: None,
            });
            let picker = cx.new(|cx| {
                Picker::new(
                    choices.to_vec(),
                    "".into(),
                    "None".into(),
                    window,
                    cx,
                    |_, _, _| {},
                )
            });
            picker.update(cx, |picker, cx| {
                picker.cursor = 1;
                picker.set_options(choices.to_vec(), "".into(), "Missing".into(), window, cx);
                assert_eq!(picker.current().unwrap().label.as_ref(), "Second alias");
                picker.set_borrowed_options(
                    choices.iter().map(Choice::borrowed),
                    "".into(),
                    "Empty".into(),
                    window,
                    cx,
                );
                assert_eq!(picker.current().unwrap().label.as_ref(), "Second alias");
                picker.set_options(Vec::new(), "".into(), "Empty".into(), window, cx);
                picker.set_borrowed_options(
                    std::iter::empty(),
                    "".into(),
                    "No entries".into(),
                    window,
                    cx,
                );
                assert!(picker.current().is_none());
                assert_eq!(picker.empty.as_ref(), "No entries");
            });
        });
    }
}
