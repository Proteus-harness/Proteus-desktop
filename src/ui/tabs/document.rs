//! Classifies public document addresses before a caller labels or mounts them.

use gpui_kit::App;

use crate::ui::{chat, extensions, operations, terminal};

pub(super) enum Target<'a> {
    Operations,
    AgentTerminal(terminal::Address<'a>),
    SavedSubagent(chat::readonly::Target),
    Extension(extensions::Document<'a>),
}

impl<'a> Target<'a> {
    pub(super) fn resolve(id: &'a str, cx: &App) -> Option<Self> {
        if id == operations::TAB {
            return Some(Self::Operations);
        }
        if let Some(target) = terminal::Address::parse(id) {
            return Some(Self::AgentTerminal(target));
        }
        if let Some(target) = chat::readonly::Target::parse(id) {
            return Some(Self::SavedSubagent(target));
        }
        // Unrecognized native documents may still be valid extension addresses.
        extensions::document(id, cx).map(Self::Extension)
    }
}
