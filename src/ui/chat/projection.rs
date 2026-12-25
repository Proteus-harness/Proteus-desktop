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

/// Fade the whole surface (including formatted output), not the turn footer.
/// Restore contrast for reading and selection without removing the archive icon.
pub(super) fn dim<T: Styled + InteractiveElement>(row: T) -> T {
    row.opacity(crate::ui::shared::OUTSIDE_CONTEXT_OPACITY)
        .group_hover(super::thread::ROW_GROUP, |style| style.opacity(1.))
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

    #[::core::prelude::v1::test]
    fn context_marks_refresh_without_moving_the_summary_or_interfering_with_copy() {
        use crate::ui::{chat::Session, prefs};
        use ::gpui::{TestAppContext, VisualTestContext};
        use std::rc::Rc;

        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            prefs::init_in_memory(cx);
            cx.set_reduce_motion(true);
        });
        let visual = app.add_empty_window();
        visual.simulate_resize(size(px(480.), px(480.)));
        let id = uuid::Uuid::new_v4();
        let summary = "## Задача\n1. Первый шаг\n2. Дальше\n";
        let chat = visual.update(|window, cx| {
            let mut session = Session::new("/synthetic/summary".into());
            let change = session.transcript.reset(serde_json::from_value(serde_json::json!([
                {"role":"assistant", "message_id":id, "text":"answer", "images":[], "streaming":false},
                {"role":"system", "text":format!("Контекст автоматически сжат\n{summary}"), "images":[], "streaming":false},
                {"role":"system", "text":"Контекст сжат", "images":[], "streaming":false}
            ])).unwrap());
            let chat = cx.new(|cx| {
                let mut chat = Chat::base(None, WeakEntity::new_invalid(), session,
                    Rc::new(|_, _, _| None), window, cx);
                chat.apply_change(change, cx);
                chat
            });
            window.replace_root(cx, |window, cx| Root::new(chat.clone(), window, cx));
            chat
        });
        fn draw(visual: &mut VisualTestContext) {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
        }
        draw(visual);
        assert!(visual.debug_bounds("chat-outside-context").is_none());
        let header = visual.debug_bounds("chat-compaction").unwrap();
        let note = visual.debug_bounds("chat-note").unwrap();
        chat.update(visual, |chat, cx| {
            chat.set_projection(
                ContextProjection {
                    revision: uuid::Uuid::new_v4(),
                    messages: [id].into(),
                    tools: Default::default(),
                },
                cx,
            );
        });
        draw(visual);
        assert!(visual.debug_bounds("chat-outside-context").is_some());
        assert_eq!(visual.debug_bounds("chat-compaction").unwrap(), header);
        let copy = visual.debug_bounds("chat-compaction-copy").unwrap();
        assert!(copy.left() >= header.right() && copy.right() <= px(480.));
        visual.simulate_click(copy.center(), Default::default());
        draw(visual);
        assert_eq!(
            visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
            summary
        );
        assert_eq!(visual.debug_bounds("chat-note").unwrap(), note);
        visual.simulate_click(header.center(), Default::default());
        draw(visual);
        assert!(visual.debug_bounds("chat-note").unwrap().top() > note.top());
        chat.update(visual, |chat, cx| chat.reset_projection(cx));
        draw(visual);
        assert!(visual.debug_bounds("chat-outside-context").is_none());
        visual.simulate_click(header.center(), Default::default());
        draw(visual);
        assert_eq!(visual.debug_bounds("chat-note").unwrap(), note);
    }
}
