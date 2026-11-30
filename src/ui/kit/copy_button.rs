use std::time::Duration;

use gpui_kit::component::*;
use gpui_kit::*;

use super::{ButtonLabel as _, Hint as _};

/// Share clipboard feedback while letting dynamic sources resolve on click.
/// A missing source leaves the clipboard and the control unchanged.
pub(crate) fn copy_button<F: Fn(&mut App) -> Option<String> + 'static>(
    id: impl Into<ElementId>,
    hint: &'static str,
    source: F,
) -> CopyButton<F> {
    CopyButton {
        id: id.into(),
        hint,
        source,
        label: None,
        disabled: false,
    }
}

#[derive(IntoElement)]
pub(crate) struct CopyButton<F: Fn(&mut App) -> Option<String> + 'static> {
    id: ElementId,
    hint: &'static str,
    source: F,
    label: Option<&'static str>,
    disabled: bool,
}

impl<F: Fn(&mut App) -> Option<String> + 'static> CopyButton<F> {
    pub(crate) fn label(mut self, label: &'static str) -> Self {
        self.label = Some(label);
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

#[derive(Default)]
struct Feedback {
    copied: bool,
    revision: u64,
}

impl<F: Fn(&mut App) -> Option<String> + 'static> RenderOnce for CopyButton<F> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let feedback = window.use_keyed_state((self.id.clone(), "copy-feedback"), cx, |_, _| {
            Feedback::default()
        });
        let copied = feedback.read(cx).copied;
        let button = super::button(self.id).disabled(self.disabled);
        let button = if let Some(label) = self.label {
            button
                .faded_label(if copied {
                    "Скопировано"
                } else {
                    label
                })
                .small()
        } else {
            button
                .quiet(cx)
                .xsmall()
                .icon(if copied {
                    IconName::Check
                } else {
                    IconName::Copy
                })
                .hint(
                    if copied {
                        "Скопировано"
                    } else {
                        self.hint
                    },
                    cx,
                )
        };
        button.on_click(move |_, _, cx| {
            cx.stop_propagation();
            let Some(text) = (self.source)(cx) else {
                return;
            };
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            let revision = feedback.update(cx, |feedback, cx| {
                feedback.copied = true;
                feedback.revision = feedback.revision.wrapping_add(1);
                cx.notify();
                feedback.revision
            });
            let feedback = feedback.downgrade();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = feedback.update(cx, |feedback, cx| {
                    if feedback.revision == revision {
                        feedback.copied = false;
                        cx.notify();
                    }
                });
            })
            .detach();
        })
    }
}
