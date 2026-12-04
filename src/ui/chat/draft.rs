// Адаптировано из Zed: crates/agent_ui/src/conversation_view/message_queue.rs
// (failed sends retain their complete content instead of replacing new input).
use std::{cell::OnceCell, rc::Rc};

use gpui_kit::*;

use super::Chat;
use super::attachments::Attachments;

/// A complete unsent message kept apart from whatever is being typed now.
pub(super) struct SavedDraft {
    pub id: String,
    // Keep one existing buffer shared by any live Copy closures.
    text: Rc<String>,
    caption: OnceCell<SharedString>,
    pub attachments: Attachments,
}

impl SavedDraft {
    pub fn new(text: String, attachments: Attachments) -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            text: Rc::new(text),
            caption: OnceCell::new(),
            attachments,
        }
    }

    pub(super) fn text(&self) -> &Rc<String> {
        &self.text
    }

    /// The retained text does not change while the composer redraws.
    pub(super) fn caption(&self) -> SharedString {
        self.caption
            .get_or_init(|| crate::ui::format::clip_slice(&self.text, 200).into())
            .clone()
    }
}

impl Chat {
    pub(super) fn has_draft(&self, cx: &App) -> bool {
        !self.composer.read(cx).is_blank()
            || !self.attachments.is_empty()
            || self.attachments_loading
    }

    /// Restoring never overwrites work typed since the failed request. Swap
    /// the current draft into the retained messages before opening this one.
    pub(super) fn restore_draft(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.attachments_loading {
            return;
        }
        let Some(index) = self.saved_drafts.iter().position(|draft| draft.id == id) else {
            return;
        };
        let saved = self.saved_drafts.remove(index);
        self.attachment_generation = self.attachment_generation.wrapping_add(1);
        if self.has_draft(cx) {
            self.saved_drafts.push(SavedDraft::new(
                String::from(self.composer.read(cx).text()),
                std::mem::take(&mut self.attachments),
            ));
        }
        self.attachments = saved.attachments;
        self.composer.update(cx, |state, cx| {
            state.set_value(saved.text.as_str(), window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn saved_caption_is_bounded_without_truncating_the_draft() {
        let line = "я🦀".repeat(125);
        let original = format!("   \n\t\r\n  {line}  \nmore text");
        let draft = SavedDraft::new(original.clone(), Attachments::default());
        let expected = "я🦀".repeat(100);

        assert_eq!(draft.caption().as_ref(), expected);
        assert_eq!(draft.caption().as_ref(), expected);
        assert_eq!(draft.text().as_str(), original);
    }
}
