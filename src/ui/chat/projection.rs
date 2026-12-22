//! Decoration only: absence from a sample never removes a transcript row.
use super::Chat;
use crate::api::ContextProjection;
use crate::transcript::{Entry, Role};
use crate::ui::tip::Tip as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::*;

impl Chat {
    /// Usage advertises the capability. Don't probe old servers (which would
    /// return the full context map), nor request the same lists on each tick.
    pub(super) fn projection_revision(
        &mut self,
        revision: Option<uuid::Uuid>,
        cx: &mut Context<Self>,
    ) {
        self.projection_supported = revision.is_some();
        match revision {
            Some(id) if id != self.projection.revision => self.refresh_projection(cx),
            None => self.reset_projection(cx),
            _ => {}
        }
    }

    pub(super) fn reset_projection(&mut self, cx: &mut Context<Self>) {
        self.projection_supported = false;
        self.projection_requests.retire_connection();
        self.set_projection(ContextProjection::default(), cx);
    }

    fn set_projection(&mut self, next: ContextProjection, cx: &mut Context<Self>) {
        if self.projection.revision != next.revision {
            self.projection = next;
            // Fixed-size marks do not alter row heights or the reading anchor.
            self.thread_view.update(cx, |_, cx| cx.notify());
        }
    }

    pub(super) fn refresh_projection(&mut self, cx: &mut Context<Self>) {
        if self.projection_supported
            && self.api.is_some()
            && let Some(generation) = self.projection_requests.request()
        {
            self.fetch_projection(generation, cx);
        }
    }

    fn fetch_projection(&mut self, generation: u64, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        let dir = self.session.dir().to_owned();
        let since = self.projection.revision;
        cx.spawn(async move |chat, cx| {
            let response = cx
                .background_executor()
                .spawn(async move { api.context_projection(&dir, since) })
                .await;
            chat.update(cx, |chat, cx| {
                let done = chat.projection_requests.finish(generation);
                if done.apply {
                    match response {
                        Ok(Some(next)) => chat.set_projection(next, cx),
                        Ok(None) => {} // Same revision.
                        // The decision is unknown. Don't leave stale marks on
                        // screen or interfere with the next regular refresh.
                        Err(_) => chat.set_projection(ContextProjection::default(), cx),
                    }
                }
                if let Some(next) = done.next {
                    chat.fetch_projection(next, cx);
                }
            })
            .ok();
        })
        .detach();
    }
}

impl ContextProjection {
    pub(super) fn excludes(&self, row: &Entry) -> bool {
        match row.role {
            Role::Assistant | Role::Reasoning => {
                row.message_id.is_some_and(|id| self.messages.contains(&id))
            }
            Role::System => row
                .tool
                .as_ref()
                .is_some_and(|tool| self.tools.contains(&tool.call_id)),
            Role::User => false,
        }
    }

    pub(super) fn mark(&self, entry: &Entry) -> Option<Div> {
        self.excludes(entry)
            .then(|| marker("Вне контекста последнего запроса к модели. В истории чата сохранено."))
    }
}

pub(super) fn marker(hint: impl Into<SharedString>) -> Div {
    h_flex()
        .flex_none()
        .debug_selector(|| "chat-outside-context".into())
        .child(Icon::new(Lucide::Archive).xsmall().tone(IconTone::Muted))
        .tip_text(hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Transcript;
    use proteus_contracts::domain::{Event, ToolCall};
    #[::core::prelude::v1::test]
    fn context_hints_match_ids_not_position_and_do_not_remove_history() {
        let mut transcript = Transcript::default();
        let thread = uuid::Uuid::nil();
        let id = uuid::Uuid::new_v4();
        transcript.push_user(Some(id), "text", vec![]);
        for call in ["included", "hidden"] {
            transcript.apply_runtime_owned(
                thread,
                Event::ToolCallRequested {
                    call: ToolCall::new(call, "shell", serde_json::json!({})),
                    parent_call_id: None,
                },
            );
        }
        let projection: ContextProjection = serde_json::from_value(serde_json::json!({
            "revision":uuid::Uuid::new_v4(),"messages":[id],"tools":["hidden"]
        }))
        .unwrap();
        let rows = transcript.entries();
        assert_eq!(rows.len(), 3);
        assert!(!projection.excludes(&rows[0]));
        assert!(!projection.excludes(&rows[1]));
        assert!(projection.excludes(&rows[2]));
        assert!(!ContextProjection::default().excludes(&rows[2]));
        let mut assistant = rows[0].clone();
        assistant.role = Role::Assistant;
        assert!(projection.excludes(&assistant));
        assistant.message_id = None;
        assert!(!projection.excludes(&assistant));
    }
}
