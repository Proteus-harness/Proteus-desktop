//! Persistent native control state for process-owned widget trees.

use super::lanes::Lanes;
use super::list::List;
use super::tree::{Layout, Tree};
use super::widget_action::WidgetAction;
use super::{terminal::TerminalView, view::DeclarativeView};
use crate::declarative::widget::Node;
use crate::ui::format::editor_needs_preview;
use crate::ui::layout_readiness::Token;
use gpui_kit::component::highlighter::preview_highlighter_factory;
use gpui_kit::component::input::{EditorState, InputEvent, InputState, Rope, TextareaState};
use gpui_kit::*;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(super) mod textarea;

#[cfg(test)]
mod tests;

pub(super) enum Text {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

impl Text {
    pub fn text<'a>(&self, cx: &'a App) -> &'a Rope {
        match self {
            Text::Line(state) => state.read(cx).text(),
            Text::Area(state) => state.read(cx).text(),
        }
    }

    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Text::Line(state) => state.read(cx).focus_handle(cx),
            Text::Area(state) => state.read(cx).focus_handle(cx),
        }
    }

    fn set_placeholder(&self, placeholder: String, window: &mut Window, cx: &mut App) {
        match self {
            Text::Line(state) => state.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            }),
            Text::Area(state) => state.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            }),
        }
    }

    fn set_value(&self, value: String, window: &mut Window, cx: &mut App) {
        match self {
            Text::Line(state) => state.update(cx, |input, cx| input.set_value(value, window, cx)),
            Text::Area(state) => state.update(cx, |input, cx| input.set_value(value, window, cx)),
        }
    }
}

pub(super) struct TextInput {
    pub state: Text,
    pub settings: bool,
    pub grow: bool,
    preview_open: bool,
    // Bindings may change while the native field with this id stays mounted.
    action: String,
    submit: Option<String>,
    lines: usize,
    value: String,
    // A change sent ahead of the next declaration makes a return to its old
    // value a user edit too, not just an echo of a programmatic update.
    reported_change: Cell<bool>,
    submitted_edit: u64,
    placeholder: String,
    _subscription: Subscription,
}

impl TextInput {
    fn action_for(&self, text: &Rope, event: &InputEvent) -> Option<&str> {
        match event {
            InputEvent::Change => {
                let differs = text != self.value.as_str();
                let reverted = self.settings && self.reported_change.replace(differs);
                (differs || reverted).then_some(self.action.as_str())
            }
            InputEvent::PressEnter { secondary, .. }
                if *secondary == matches!(self.state, Text::Area(_)) =>
            {
                self.submit.as_deref()
            }
            _ => None,
        }
    }
}

/// Embedded prose keeps only its source and disclosure state, without an
/// editor, highlighter or private scroll handle. Replacing the variant drops
/// the previous kind immediately, including same-id language changes. Editor
/// embedding mode changes also replace the entity: folding, wrap and scrollbar
/// policies belong to that mode, and stale callbacks cannot cross it.
pub(super) enum Code {
    Editor {
        state: Entity<EditorState>,
        embedded: bool,
        horizontal_overflow: bool,
        syntax_revision: Option<u64>,
    },
    Plain(super::plain_code::Plain),
}

impl Code {
    pub(super) fn editor(&self) -> Option<&Entity<EditorState>> {
        match self {
            Self::Editor { state, .. } => Some(state),
            Self::Plain(_) => None,
        }
    }

    pub(super) fn horizontal_overflow(&self) -> bool {
        matches!(
            self,
            Self::Editor {
                horizontal_overflow: true,
                ..
            }
        )
    }
}

#[derive(Default)]
pub(super) struct Fields {
    pub rich_text: HashMap<String, super::rich_text::RichText>,
    pub contents: HashMap<String, super::rich_text::Content>,
    pub disclosures: HashMap<String, bool>,
    /// Only nodes borrowed from the current accepted tree may change these
    /// gates. The address is an identity key, never dereferenced; copied drag
    /// previews and distinct occurrences with the same wire id cannot alias.
    pub disclosure_layout: HashMap<*const Node, Token>,
    // The wire permits duplicate leaf ids; those native entities are shared
    // between occurrences and cannot belong to only one visibility branch.
    shared_rich_text: HashSet<String>,
    shared_content: HashSet<String>,
    pub inputs: HashMap<String, TextInput>,
    pub codes: HashMap<String, Code>,
    pub terminals: HashMap<String, Entity<TerminalView>>,
    pub graphs: HashMap<String, Entity<super::graph::Graph>>,
    pub steps: HashMap<String, Entity<super::steps::Stepper>>,
    pub trees: HashMap<String, Entity<Tree>>,
    pub lanes: HashMap<String, Entity<Lanes>>,
    pub lists: HashMap<String, Entity<List>>,
    pub diffs: HashMap<String, Entity<crate::ui::diff::DiffView>>,
    pub pickers: HashMap<String, Entity<crate::ui::picker::Picker<serde_json::Value>>>,
    /// Local table queries survive frames in which the surface is not painted.
    pub table_queries: HashMap<SharedString, SharedString>,
}

impl Fields {
    pub(super) fn popup_stepper(&self, cx: &App) -> Option<Entity<super::steps::Stepper>> {
        if self.steps.len() != 1 {
            return None;
        }
        self.steps
            .values()
            .next()
            .filter(|stepper| !stepper.read(cx).disabled())
            .cloned()
    }

    fn set_input_preview(&mut self, id: &str, open: bool) {
        if let Some(input) = self.inputs.get_mut(id) {
            input.preview_open = open;
        }
    }
}

impl DeclarativeView {
    pub(super) fn prune_fields(&mut self, root: &Node) {
        // A native field belongs to its widget kind, not just its wire id.
        // Borrow the tree's String by value equality, without a second length.
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        enum Field<'a> {
            RichText(&'a String),
            Content(&'a String),
            Input(&'a String),
            Code(&'a String),
            Terminal(&'a String),
            Tree(&'a String),
            Graph(&'a String),
            Steps(&'a String),
            Lanes(&'a String),
            List(&'a String),
            Diff(&'a String),
            Picker(&'a String),
            Disclosure(&'a String),
        }

        let mut ids = HashSet::new();
        let fields = &mut self.fields;
        fields.shared_rich_text.clear();
        fields.shared_content.clear();
        let tracks_layout = self.layout_owner.is_some();
        root.visit(&mut |node| {
            // Only mounted kinds need pruning. Layout also needs to know about
            // shared leaves on the first frame, before any field is mounted.
            let field = match node {
                Node::RichText { id, .. } if tracks_layout || !fields.rich_text.is_empty() => {
                    Field::RichText(id)
                }
                Node::Content { id, .. } if tracks_layout || !fields.contents.is_empty() => {
                    Field::Content(id)
                }
                Node::Input { id, .. } if !fields.inputs.is_empty() => Field::Input(id),
                Node::Code { id, .. } if !fields.codes.is_empty() => Field::Code(id),
                Node::Terminal { id, .. } if !fields.terminals.is_empty() => Field::Terminal(id),
                Node::Tree { id, .. } if !fields.trees.is_empty() => Field::Tree(id),
                Node::Graph { id, .. } if !fields.graphs.is_empty() => Field::Graph(id),
                Node::Steps { id, .. } if !fields.steps.is_empty() => Field::Steps(id),
                Node::Lanes { id, .. } if !fields.lanes.is_empty() => Field::Lanes(id),
                Node::List { id, .. } if !fields.lists.is_empty() => Field::List(id),
                Node::Diff { id, .. } if !fields.diffs.is_empty() => Field::Diff(id),
                Node::Picker { id, .. } if !fields.pickers.is_empty() => Field::Picker(id),
                Node::Disclosure { id, .. } if !fields.disclosures.is_empty() => {
                    Field::Disclosure(id)
                }
                _ => return,
            };
            if !ids.insert(field) && tracks_layout {
                match field {
                    Field::RichText(id) => {
                        fields.shared_rich_text.insert(id.clone());
                    }
                    Field::Content(id) => {
                        fields.shared_content.insert(id.clone());
                    }
                    _ => {}
                }
            }
        });
        fields
            .rich_text
            .retain(|id, _| ids.contains(&Field::RichText(id)));
        fields
            .contents
            .retain(|id, _| ids.contains(&Field::Content(id)));
        fields
            .inputs
            .retain(|id, _| ids.contains(&Field::Input(id)));
        fields.codes.retain(|id, _| ids.contains(&Field::Code(id)));
        fields
            .terminals
            .retain(|id, _| ids.contains(&Field::Terminal(id)));
        fields.trees.retain(|id, _| ids.contains(&Field::Tree(id)));
        fields
            .graphs
            .retain(|id, _| ids.contains(&Field::Graph(id)));
        fields.steps.retain(|id, _| ids.contains(&Field::Steps(id)));
        fields.lanes.retain(|id, _| ids.contains(&Field::Lanes(id)));
        fields.lists.retain(|id, _| ids.contains(&Field::List(id)));
        fields.diffs.retain(|id, _| ids.contains(&Field::Diff(id)));
        fields
            .pickers
            .retain(|id, _| ids.contains(&Field::Picker(id)));
        fields
            .disclosures
            .retain(|id, _| ids.contains(&Field::Disclosure(id)));
    }

    pub(super) fn prepare_fields(
        &mut self,
        node: &Node,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.fields.disclosure_layout.clear();
        let layout_parent = self.layout_owner.clone();
        self.prepare_fields_in(
            node,
            self.settings_page(),
            layout_parent.as_ref(),
            &super::inline_content::Routes::default(),
            window,
            cx,
        );
    }

    fn prepare_fields_in(
        &mut self,
        node: &Node,
        settings: bool,
        layout_parent: Option<&Token>,
        routes: &super::inline_content::Routes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match node {
            Node::SettingRow { control, .. } => {
                self.prepare_fields_in(control, true, layout_parent, routes, window, cx)
            }
            Node::PanelEditor { children } => {
                for child in children {
                    self.prepare_fields_in(child, false, layout_parent, routes, window, cx);
                }
            }
            Node::RichText { id, html, inlines } => {
                let root;
                let parent = if self.fields.shared_rich_text.contains(id) {
                    root = self.layout_owner.clone();
                    root.as_ref()
                } else {
                    layout_parent
                };
                self.prepare_rich_text(id, html, inlines, parent, routes, window, cx);
            }
            Node::Content {
                id,
                language,
                source,
            } => {
                let root;
                let parent = if self.fields.shared_content.contains(id) {
                    root = self.layout_owner.clone();
                    root.as_ref()
                } else {
                    layout_parent
                };
                self.prepare_content(id, language, source, parent, window, cx);
            }
            Node::Sortable { items, .. } => {
                for item in items {
                    for child in &item.children {
                        self.prepare_fields_in(child, settings, layout_parent, routes, window, cx);
                    }
                }
            }

            Node::Steps {
                id,
                options,
                selected,
                empty_label,
                disabled,
                action,
            } => {
                if let Some(stepper) = self.fields.steps.get(id) {
                    stepper.update(cx, |stepper, cx| {
                        if stepper.sync_options(
                            options,
                            *selected,
                            empty_label.as_deref(),
                            *disabled,
                            action,
                        ) {
                            cx.notify();
                        }
                    });
                } else {
                    let send = self.widget_action(action, cx);
                    let stepper = cx.new(|_| {
                        super::steps::Stepper::new(
                            options.clone(),
                            *selected,
                            empty_label.clone(),
                            *disabled,
                            send,
                        )
                    });
                    self.fields.steps.insert(id.clone(), stepper);
                }
            }
            Node::Picker {
                id,
                title,
                back_action,
                options,
                action,
                placeholder,
                empty,
                search,
            } => {
                let options = options.iter().map(|option| crate::ui::picker::ChoiceRef {
                    label: option.label.as_str(),
                    value: &option.value,
                    selected: option.selected,
                    group: option.group.as_deref(),
                });
                let (this, action) = (cx.weak_entity(), action.clone());
                let pick = move |value, _: &mut Window, cx: &mut App| {
                    let _ = this.update(cx, |this, cx| this.act(action.clone(), Some(value), cx));
                };
                let back: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>> =
                    back_action.as_ref().map(|action| {
                        let (this, action) = (cx.weak_entity(), action.clone());
                        std::rc::Rc::new(move |_: &mut Window, cx: &mut App| {
                            let _ = this.update(cx, |this, cx| this.act(action.clone(), None, cx));
                        }) as std::rc::Rc<dyn Fn(&mut Window, &mut App)>
                    });
                if let Some(picker) = self.fields.pickers.get(id) {
                    picker.update(cx, |picker, cx| {
                        picker.set_header(title.clone().map(Into::into), back, cx);
                        picker.set_pick(pick);
                        picker.set_borrowed_options(
                            options,
                            placeholder.clone().into(),
                            empty.clone().into(),
                            window,
                            cx,
                        );
                        picker.set_searchable(*search, window, cx);
                    });
                } else {
                    let picker = cx.new(|cx| {
                        let mut picker = crate::ui::picker::Picker::new(
                            options
                                .map(crate::ui::picker::ChoiceRef::materialize)
                                .collect(),
                            placeholder.clone().into(),
                            empty.clone().into(),
                            window,
                            cx,
                            pick,
                        );
                        picker.set_header(title.clone().map(Into::into), back, cx);
                        picker.set_searchable(*search, window, cx);
                        picker
                    });
                    self.fields.pickers.insert(id.clone(), picker);
                }
            }
            Node::Disclosure {
                id, open, children, ..
            } => {
                self.fields.disclosures.entry(id.clone()).or_insert(*open);
                let branch = layout_parent.map(|parent| {
                    let gate = Token::branch();
                    let linked = gate.set_parent(parent);
                    debug_assert!(linked);
                    self.fields
                        .disclosure_layout
                        .insert(std::ptr::from_ref(node), gate.clone());
                    gate
                });
                for child in children {
                    self.prepare_fields_in(child, settings, branch.as_ref(), routes, window, cx);
                }
            }
            Node::Diff {
                id,
                patch,
                files,
                file_in_tab,
                ..
            } => {
                let titled = *file_in_tab && self.is_document();
                if let Some(diff) = self.fields.diffs.get(id) {
                    diff.update(cx, |diff, cx| {
                        diff.set_document_patch(patch, files, cx);
                        diff.set_file_in_tab(titled, cx);
                    });
                } else {
                    let diff = cx.new(|cx| {
                        let mut diff =
                            crate::ui::diff::DiffView::new(patch.clone(), files.clone(), cx);
                        diff.set_file_in_tab(titled, cx);
                        diff
                    });
                    self.fields.diffs.insert(id.clone(), diff);
                }
            }
            Node::Graph {
                id,
                nodes,
                edges,
                action,
            } => {
                if let Some(graph) = self.fields.graphs.get(id) {
                    graph.update(cx, |graph, cx| {
                        graph.action.rebind(action);
                        graph.set_data(Arc::clone(nodes), Arc::clone(edges), cx)
                    });
                } else {
                    let send = self.widget_action(action, cx);
                    let graph = cx.new(|_| {
                        super::graph::Graph::new(Arc::clone(nodes), Arc::clone(edges), send)
                    });
                    self.fields.graphs.insert(id.clone(), graph);
                }
            }
            Node::Input {
                id,
                value,
                placeholder,
                action,
                lines,
                submit,
                ..
            } => {
                let grow = settings && *lines > 1;
                if let Some(input) = self.fields.inputs.get_mut(id) {
                    let action_changed = input.action != *action;
                    let binding_changed = action_changed || input.settings != settings;
                    // An accepted tree may not be prepared until after another key
                    // delivered a newer edit. Its value cannot replace that draft.
                    let draft_ahead = settings
                        && !binding_changed
                        && input.submitted_edit > self.root_action_sequence;
                    let value_changed = !draft_ahead && input.value != *value;
                    let layout_changed =
                        input.grow != grow || input.lines != *lines || value_changed;
                    if value_changed || binding_changed {
                        input.reported_change.set(false);
                    }
                    if binding_changed {
                        input.submitted_edit = 0;
                    }
                    if action_changed {
                        input.action.clone_from(action);
                    }
                    if input.submit != *submit {
                        input.submit.clone_from(submit);
                    }
                    input.lines = *lines;
                    input.settings = settings;
                    input.grow = grow;
                    if input.placeholder != *placeholder {
                        input.placeholder = placeholder.clone();
                        input.state.set_placeholder(placeholder.clone(), window, cx);
                    }
                    if value_changed {
                        input.value = value.clone();
                        if input.state.text(cx) != value.as_str() {
                            input.state.set_value(value.clone(), window, cx);
                        }
                    }
                    if layout_changed && let Text::Area(state) = &input.state {
                        textarea::resize(state, *lines, grow, cx);
                    }
                } else {
                    let multi = *lines > 1;
                    let identity = id.clone();
                    let handle =
                        move |this: &mut DeclarativeView,
                              event: &InputEvent,
                              cx: &mut Context<DeclarativeView>| {
                            let Some(input) = this.fields.inputs.get(&identity) else {
                                return;
                            };
                            let text = input.state.text(cx);
                            let action = input.action_for(text, event);
                            if let Some(action) = action {
                                let settings_edit =
                                    input.settings && matches!(event, InputEvent::Change);
                                let sequence = this.send_action(
                                    action.to_owned(),
                                    Some(serde_json::Value::String(String::from(text))),
                                    cx,
                                );
                                if settings_edit
                                    && let Some(sequence) = sequence
                                    && let Some(input) = this.fields.inputs.get_mut(&identity)
                                {
                                    input.submitted_edit = sequence;
                                }
                            }
                        };
                    let (state, subscription) = if multi {
                        let state = cx.new(|cx| {
                            let mut input = TextareaState::new(window, cx)
                                .auto_grow(*lines, textarea::max_rows(value, *lines, grow))
                                .placeholder(placeholder.clone());
                            input.set_value(value.clone(), window, cx);
                            input
                        });
                        let input_id = id.clone();
                        let subscription = cx.subscribe(&state, move |this, state, event, cx| {
                            if matches!(event, InputEvent::Change)
                                && let Some(input) = this.fields.inputs.get(&input_id)
                            {
                                let (min_rows, grow) = (input.lines, input.grow);
                                textarea::resize(&state, min_rows, grow, cx);
                                if grow && editor_needs_preview(state.read(cx).text()) {
                                    this.fields.set_input_preview(&input_id, true);
                                }
                            }
                            handle(this, event, cx)
                        });
                        (Text::Area(state), subscription)
                    } else {
                        let state = cx.new(|cx| {
                            let mut input =
                                InputState::new(window, cx).placeholder(placeholder.clone());
                            input.set_value(value.clone(), window, cx);
                            input
                        });
                        let subscription =
                            cx.subscribe(&state, move |this, _, event, cx| handle(this, event, cx));
                        (Text::Line(state), subscription)
                    };
                    self.fields.inputs.insert(
                        id.clone(),
                        TextInput {
                            state,
                            settings,
                            grow,
                            preview_open: false,
                            action: action.clone(),
                            submit: submit.clone(),
                            lines: *lines,
                            value: value.clone(),
                            reported_change: Cell::new(false),
                            submitted_edit: 0,
                            placeholder: placeholder.clone(),
                            _subscription: subscription,
                        },
                    );
                }
            }
            Node::Code {
                id,
                text,
                language,
                wrap,
                embedded,
                ..
            } => {
                if *embedded && super::code_block::plain_language(language) {
                    match self.fields.codes.get_mut(id) {
                        Some(Code::Plain(plain)) => plain.set_source(text),
                        _ => {
                            self.fields.codes.insert(
                                id.clone(),
                                Code::Plain(super::plain_code::Plain::new(text)),
                            );
                        }
                    }
                    return;
                }
                let line_numbers = super::code_block::line_numbers(language, *wrap);
                let select_in_chat = *embedded && self.is_embedded_content();
                // Capture before creating/resetting a provider. A concurrent
                // grammar registration must still be noticed on the next root.
                let syntax_revision =
                    gpui_kit::component::highlighter::SyntaxHighlighter::language_revision();
                let (editor, refresh_highlighter) = match self.fields.codes.get_mut(id) {
                    Some(Code::Editor {
                        state,
                        embedded: mode,
                        syntax_revision: previous_revision,
                        ..
                    }) if mode == embedded => {
                        let refresh =
                            syntax_revision.is_none() || *previous_revision != syntax_revision;
                        *previous_revision = syntax_revision;
                        (state.clone(), refresh)
                    }
                    _ => {
                        let owner = embedded.then(|| cx.weak_entity());
                        let document = self.is_document();
                        let editor = cx.new(|cx| {
                            let mut editor = EditorState::new(window, cx)
                                .language(language.clone())
                                .rows(1)
                                .line_number(line_numbers)
                                .min_line_number_digits(if *embedded { 1 } else { 3 })
                                .show_trailing_empty_line(!*embedded)
                                .folding(!*embedded)
                                .soft_wrap(*wrap && !*embedded)
                                .scroll_beyond_last_line(if *embedded { Some(0) } else { None });
                            editor.set_readonly(true, cx);
                            if select_in_chat {
                                editor.enable_document_selection(cx);
                                let factory = preview_highlighter_factory(language, cx);
                                editor.set_highlighter_factory(factory, cx);
                            }
                            // The renderer belongs to this editor identity. It
                            // reads the current window when it paints.
                            if let Some(owner) = owner {
                                editor.set_scrollbar_renderer(Some(
                                    super::code_geometry::embedded_editor_scrollbar(
                                        owner,
                                        id.clone(),
                                        cx.entity_id(),
                                    ),
                                ));
                            } else {
                                editor.set_scrollbar_renderer(Some(
                                    super::code_geometry::standalone_editor_scrollbar(
                                        cx.weak_entity(),
                                        document,
                                    ),
                                ));
                            }
                            editor
                        });
                        self.fields.codes.insert(
                            id.clone(),
                            Code::Editor {
                                state: editor.clone(),
                                embedded: *embedded,
                                horizontal_overflow: false,
                                syntax_revision,
                            },
                        );
                        (editor, false)
                    }
                };
                editor.update(cx, |editor, cx| {
                    // Accepted roots also repeat unchanged code blocks. The
                    // setter resets the parser, so retain it for the same
                    // declared language/registry snapshot and let text edits
                    // update it normally. Unknown generations remain conservative.
                    if refresh_highlighter || editor.language_name().as_ref() != language.as_str() {
                        editor.set_highlighter(language.clone(), cx);
                        if select_in_chat {
                            let factory = preview_highlighter_factory(language, cx);
                            editor.set_highlighter_factory(factory, cx);
                        }
                    }
                    editor.set_line_number(line_numbers, window, cx);
                    editor.set_min_line_number_digits(if *embedded { 1 } else { 3 }, cx);
                    editor.set_show_trailing_empty_line(!*embedded, cx);
                    editor.set_scroll_beyond_last_line(
                        if *embedded { Some(0) } else { None },
                        window,
                        cx,
                    );
                    if *embedded {
                        editor.set_scroll_bounce(false, cx);
                    }
                    let current = editor.text();
                    let unchanged = match current.as_str() {
                        Some(slice) => slice == text.as_str(),
                        None => current == text.as_str(),
                    };
                    if !unchanged {
                        editor.set_value(text.clone(), window, cx);
                    }
                });
            }
            Node::Terminal { id, cwd } => {
                if !self.fields.terminals.contains_key(id) {
                    let terminal = cx.new(|cx| TerminalView::new(cwd.clone(), window, cx));
                    let focus = self.focus.clone();
                    let target = terminal.read(cx).focus_handle(cx);
                    cx.defer_in(window, move |_, window, cx| {
                        if focus.is_focused(window) {
                            target.focus(window, cx);
                        }
                    });
                    self.fields.terminals.insert(id.clone(), terminal);
                }
            }
            Node::Tree {
                id,
                rows,
                action,
                indent,
                chevrons,
                guides,
            } => {
                let layout = Layout {
                    indent: *indent,
                    chevrons: *chevrons,
                    guides: *guides,
                };
                if let Some(tree) = self.fields.trees.get(id) {
                    tree.update(cx, |tree, cx| {
                        tree.action.rebind(action);
                        tree.set_rows(Arc::clone(rows), layout, cx);
                    });
                } else {
                    let send = self.widget_action(action, cx);
                    let view = cx.weak_entity();
                    let natural = self.embedded;
                    let tree =
                        cx.new(|cx| Tree::new(Arc::clone(rows), layout, natural, view, cx, send));
                    self.fields.trees.insert(id.clone(), tree);
                }
            }
            Node::Lanes {
                id,
                columns,
                rows,
                action,
            } => {
                if let Some(lanes) = self.fields.lanes.get(id) {
                    lanes.update(cx, |lanes, cx| {
                        lanes.action.rebind(action);
                        lanes.set_columns(columns, cx);
                        lanes.set_rows(rows, cx);
                    });
                } else {
                    let send = self.widget_action(action, cx);
                    let view = cx.weak_entity();
                    let lanes = cx.new(|cx| {
                        let mut lanes = Lanes::new(rows, view, cx, send);
                        lanes.set_columns(columns, cx);
                        lanes
                    });
                    self.fields.lanes.insert(id.clone(), lanes);
                }
            }
            Node::List { id, rows, action } => {
                if let Some(list) = self.fields.lists.get(id) {
                    list.update(cx, |list, cx| {
                        list.action.rebind(action);
                        list.set_rows(rows, cx);
                    });
                } else {
                    let send = self.widget_action(action, cx);
                    let view = cx.weak_entity();
                    let list = cx.new(|cx| List::new(rows, view, cx, send));
                    self.fields.lists.insert(id.clone(), list);
                }
            }
            Node::Stack { children, .. }
            | Node::Card { children, .. }
            | Node::Fill { children }
            | Node::Bar { children, .. }
            | Node::Split { children, .. } => {
                for child in children {
                    self.prepare_fields_in(child, settings, layout_parent, routes, window, cx);
                }
            }
            Node::Tabs { tabs, .. } => {
                for tab in tabs {
                    for child in &tab.children {
                        self.prepare_fields_in(child, settings, layout_parent, routes, window, cx);
                    }
                }
            }
            _ => {}
        }
    }
}

impl DeclarativeView {
    fn widget_action(&self, action: &str, cx: &mut Context<Self>) -> WidgetAction {
        let this = cx.weak_entity();
        WidgetAction::new(action, move |name, value, cx| {
            let _ = this.update(cx, |this, cx| this.act(name, Some(value), cx));
        })
    }
}
