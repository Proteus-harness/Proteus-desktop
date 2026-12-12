// Адаптировано из Zed: crates/agent_ui/src/conversation_view/thread_view.rs
// (render_activity_bar, plan summary and pending permission controls).
//! One retained strip attached to the top of the composer. Public extension
//! places, context, pending requests and fixed contributions share one surface.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::requests::{approval_icon, request_fresh};
use super::{Chat, ComposerSlot};
use crate::ui::extensions::{self, ActivityContribution, ActivitySummary, Host};
use crate::ui::kit::{self, ButtonLabel as _};
use crate::ui::{fade, motion, prefs};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ActivityId {
    Approval(String),
    Question(String),
    Extension(&'static str),
}

impl ActivityId {
    fn key(&self, chat: EntityId) -> SharedString {
        let (kind, id) = match self {
            Self::Approval(id) => ("approval", id.as_str()),
            Self::Question(id) => ("question", id.as_str()),
            Self::Extension(id) => ("extension", *id),
        };
        format!("composer-activity-{chat}-{kind}-{id}").into()
    }

    fn pending(&self) -> bool {
        matches!(self, Self::Approval(_) | Self::Question(_))
    }
}

#[derive(Default)]
pub(super) struct DockState {
    live: Vec<ActivityId>,
    selected: Option<ActivityId>,
}

impl DockState {
    fn sync_rendered<'a>(&mut self, rendered: impl Iterator<Item = &'a ActivityId> + Clone) {
        // A stale selection still needs the normal fallback, even when the
        // rendered list has not changed.
        if self.live.iter().eq(rendered.clone())
            && self
                .selected
                .as_ref()
                .is_none_or(|id| self.live.contains(id))
        {
            return;
        }
        self.sync(rendered.cloned().collect());
    }

    /// An arriving request opens without replacing the answer being edited.
    /// Explicitly collapsing an existing request remains retained.
    fn sync(&mut self, live: Vec<ActivityId>) {
        let selected_live = self.selected.as_ref().filter(|id| live.contains(id));
        // Nothing can displace a still-open request.
        if !selected_live.is_some_and(ActivityId::pending) {
            let fresh = live
                .iter()
                .find(|id| id.pending() && !self.live.contains(id));
            if let Some(fresh) = fresh {
                self.selected = Some(fresh.clone());
            } else if selected_live.is_none() && self.selected.is_some() {
                self.selected = live.iter().find(|id| id.pending()).cloned();
            }
        }
        self.live = live;
    }

    pub fn selected(&self) -> Option<&ActivityId> {
        self.selected.as_ref()
    }

    fn present(&self, extras_start: bool, extras_end: bool) -> bool {
        !self.live.is_empty() || extras_start || extras_end
    }

    pub fn pending_target(&self) -> Option<ActivityId> {
        self.selected
            .as_ref()
            .filter(|id| id.pending())
            .or_else(|| self.live.iter().find(|id| id.pending()))
            .cloned()
    }

    fn toggle(&mut self, id: &ActivityId) -> Option<ActivityId> {
        let previous = self.selected.take();
        if previous.as_ref() != Some(id) {
            self.selected = Some(id.clone());
        }
        previous
    }
}

struct Activity {
    id: ActivityId,
    label: String,
    icon: Lucide,
    summary: Option<String>,
}

// A selection owns its contextual caption; only a collapsed strip can
// advertise the first available caption.
fn take_activity_caption(
    activities: &mut [Activity],
    selected: Option<&ActivityId>,
) -> Option<String> {
    let take_caption = |activity: &mut Activity| {
        activity
            .summary
            .take()
            .filter(|text| !text.trim().is_empty())
    };
    match selected {
        Some(selected) => activities
            .iter_mut()
            .find(|activity| &activity.id == selected)
            .and_then(take_caption),
        None => activities.iter_mut().find_map(take_caption),
    }
}

impl Chat {
    pub(super) fn render_activity_dock(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.codex.is_some() {
            return self.render_codex_dock(window, cx);
        }
        let muted_foreground = cx.theme().muted_foreground;
        let max_details = prefs::scaled(360.)
            .to_pixels(window.rem_size())
            .min(window.viewport_size().height * 0.4);
        let contributions: Vec<_> = extensions::ordered(cx)
            .into_iter()
            .filter(|entry| {
                entry.manifest.surfaces.activity.is_some() && extensions::is_enabled(entry.id(), cx)
            })
            .collect();
        self.extension_activities
            .retain(|id, _| contributions.iter().any(|entry| entry.id() == *id));
        for entry in &contributions {
            if !self.extension_activities.contains_key(entry.id()) {
                let host = Host::new(self.workspace.clone(), entry.id())
                    .for_chat(cx.weak_entity(), self.session.key.clone());
                self.extension_activities
                    .insert(entry.id(), ActivityContribution::new(host, window, cx));
            }
        }
        let mut activities = Vec::new();
        if let Some(pending) = &self.session.pending {
            activities.extend(pending.approvals.iter().map(|request| Activity {
                id: ActivityId::Approval(request.approval_id.clone()),
                label: "Нужно разрешение".to_owned(),
                icon: approval_icon(request),
                summary: None,
            }));
            activities.extend(pending.user_inputs.iter().map(|request| {
                Activity {
                    id: ActivityId::Question(request.request_id.clone()),
                    label: request
                        .title
                        .clone()
                        .filter(|title| !title.trim().is_empty())
                        .or_else(|| {
                            request
                                .questions
                                .first()
                                .map(|question| question.header.clone())
                                .filter(|title| !title.trim().is_empty())
                        })
                        .unwrap_or_else(|| "Вопрос".to_owned()),
                    icon: Lucide::MessageCircleQuestionMark,
                    summary: None,
                }
            }));
        }
        let old = self.activity_dock.selected.clone();
        for entry in contributions {
            let contribution = self
                .extension_activities
                .get_mut(entry.id())
                .expect("visible contribution was built above");
            let (close_requested, summary) = contribution.poll_summary(cx);
            if close_requested
                && self.activity_dock.selected.as_ref() == Some(&ActivityId::Extension(entry.id()))
            {
                self.activity_dock.selected = None;
            }
            if let Some(ActivitySummary {
                label,
                icon,
                current,
            }) = summary
            {
                activities.push(Activity {
                    id: ActivityId::Extension(entry.id()),
                    label,
                    icon,
                    summary: current,
                });
            } else {
                contribution.clear_details();
            }
        }
        self.activity_dock
            .sync_rendered(activities.iter().map(|item| &item.id));
        self.animate_dock_change(old, cx);
        // Auto-open is decided after Chat's normal animation driver.
        motion::drive(window, cx);
        let selected = self.activity_dock.selected.clone();
        let summary = take_activity_caption(&mut activities, selected.as_ref());
        let approval_target = self.activity_dock.pending_target();
        let (mut approval_preview, approval_actions) = approval_target
            .as_ref()
            .and_then(|activity| {
                let expanded = selected.as_ref() == Some(activity);
                self.render_pending_approval(
                    activity,
                    expanded,
                    expanded || motion::moving(&activity.key(cx.entity_id()), expanded, cx),
                    window,
                    cx,
                )
            })
            .map_or((None, None), |(preview, actions)| (preview, Some(actions)));
        let mut triggers = Vec::new();
        let mut details = Vec::new();
        for activity in activities {
            let key = activity.id.key(cx.entity_id());
            let open = selected.as_ref() == Some(&activity.id);
            let id = activity.id.clone();
            let trigger = kit::button(key.clone())
                .icon(activity.icon)
                .faded_label(activity.label)
                .quiet(cx)
                .xsmall()
                .px_1()
                .selected(open)
                .toggled(open)
                .max_w(prefs::scaled(240.))
                .child(motion::chevron(
                    SharedString::from(format!("{key}-chevron")),
                    open,
                    muted_foreground,
                    cx,
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let old = this.activity_dock.toggle(&id);
                    this.animate_dock_change(old, cx);
                    this.focus(window, cx);
                    cx.notify();
                }));
            triggers.push(
                motion::rise_in_if(
                    div().child(trigger),
                    SharedString::from(format!("{key}-arrive")),
                    request_fresh(&activity.id, self),
                    cx,
                )
                .into_any_element(),
            );
            if !open && !motion::moving(&key, open, cx) {
                if let ActivityId::Extension(id) = activity.id {
                    if let Some(contribution) = self.extension_activities.get_mut(id) {
                        contribution.clear_details();
                    }
                }
                continue;
            }
            let content = match activity.id {
                ActivityId::Extension(id) => self
                    .extension_activities
                    .get_mut(id)
                    .and_then(|contribution| contribution.details(window, cx))
                    .map(|view| div().p_3().child(view).into_any_element()),
                ActivityId::Approval(_) if approval_target.as_ref() == Some(&activity.id) => {
                    approval_preview.take()
                }
                ActivityId::Approval(_) => None,
                ActivityId::Question(id) => self.render_question(&id, window, cx),
            };
            if let Some(content) = content {
                details.extend(motion::reveal(key.clone(), open, cx, || {
                    div()
                        .id(SharedString::from(format!("{key}-details")))
                        .w_full()
                        .max_h(max_details)
                        .overflow_y_scroll()
                        .when(!open, |body| {
                            body.capture_any_mouse_down(|_, _, cx| cx.stop_propagation())
                                .capture_any_mouse_up(|_, _, cx| cx.stop_propagation())
                        })
                        .child(content)
                        .into_any_element()
                }));
            }
        }
        let start = (self.extras)(cx.entity_id(), ComposerSlot::Start, cx);
        let end = (self.extras)(cx.entity_id(), ComposerSlot::End, cx);
        if !self.activity_dock.present(start.is_some(), end.is_some()) {
            return None;
        }
        // Keep the strip's own geometry independent of selection. The
        // composer is bottom-anchored: details grow above this stable row.
        Some(
            v_flex()
                .w_full()
                .children(details)
                .children(approval_actions)
                .child(
                    h_flex()
                        .id("composer-activity-strip")
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .max_h(prefs::scaled(96.))
                        .overflow_y_scroll()
                        .restrict_scroll_to_axis()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .children(start)
                        .children(triggers)
                        .children(summary.map(|summary| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .max_w(prefs::scaled(320.))
                                .text_xs()
                                .text_color(muted_foreground)
                                .child(fade::faded(summary))
                        }))
                        .children(end),
                )
                .into_any_element(),
        )
    }

    fn animate_dock_change(&self, previous: Option<ActivityId>, cx: &mut Context<Self>) {
        if previous == self.activity_dock.selected {
            return;
        }
        if let Some(previous) = previous {
            motion::toggled(previous.key(cx.entity_id()), false, cx);
        }
        if let Some(selected) = &self.activity_dock.selected {
            motion::toggled(selected.key(cx.entity_id()), true, cx);
        }
    }

    /// A tab outside the rendered layout has no pointer boundary or active probes.
    pub(in crate::ui) fn release_hidden_activities(&mut self, cx: &mut Context<Self>) {
        super::scroller::ChatScroller::on_hidden(&self.scroller, cx);
        if !self.extension_activities.is_empty() {
            self.extension_activities.clear();
            cx.notify();
        }
    }

    /// Returns true only when the details were already selected.
    pub(super) fn reveal_pending_activity(
        &mut self,
        id: &ActivityId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.activity_dock.selected() == Some(id) {
            return true;
        }
        let old = self.activity_dock.selected.replace(id.clone());
        self.animate_dock_change(old, cx);
        cx.notify();
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{ActivityId, DockState};
    fn approval(id: &str) -> ActivityId {
        ActivityId::Approval(id.into())
    }
    fn question(id: &str) -> ActivityId {
        ActivityId::Question(id.into())
    }
    fn extension(id: &'static str) -> ActivityId {
        ActivityId::Extension(id)
    }

    #[::core::prelude::v1::test]
    fn pending_arrival_selection_and_completion_preserve_the_answer_being_edited() {
        let mut state = DockState::default();
        state.sync(vec![extension("contribution")]);
        assert_eq!(state.selected(), None);
        state.toggle(&extension("contribution"));
        state.sync(vec![
            approval("a"),
            question("q"),
            extension("contribution"),
        ]);
        assert_eq!(state.selected(), Some(&approval("a")));
        state.toggle(&question("q"));
        state.sync(vec![
            approval("a"),
            approval("b"),
            question("q"),
            extension("contribution"),
        ]);
        assert_eq!(state.selected(), Some(&question("q")));
        state.sync(vec![approval("b"), extension("contribution")]);
        assert_eq!(state.selected(), Some(&approval("b")));
        state.sync(vec![extension("contribution")]);
        assert_eq!(state.selected(), None);
    }

    #[::core::prelude::v1::test]
    fn folded_requests_stay_folded_but_keyboard_target_keeps_stable_identity() {
        let mut state = DockState::default();
        state.sync(vec![approval("a"), approval("b")]);
        state.toggle(&approval("b"));
        assert_eq!(state.pending_target(), Some(approval("b")));
        state.toggle(&approval("b"));
        state.sync(vec![approval("a"), approval("b")]);
        assert_eq!(state.selected(), None);
        assert_eq!(state.pending_target(), Some(approval("a")));
        state.sync(vec![approval("b"), approval("c")]);
        assert_eq!(state.selected(), Some(&approval("c")));
    }

    #[::core::prelude::v1::test]
    fn extension_arrival_and_disable_never_replace_a_pending_answer() {
        let mut state = DockState::default();
        state.sync(vec![question("editing")]);
        state.sync(vec![
            question("editing"),
            extension("one"),
            extension("two"),
        ]);
        assert_eq!(state.selected(), Some(&question("editing")));
        assert_eq!(state.pending_target(), Some(question("editing")));
        state.sync(vec![question("editing"), extension("two")]);
        assert_eq!(state.selected(), Some(&question("editing")));
        state.toggle(&extension("two"));
        assert_eq!(state.pending_target(), Some(question("editing")));
        state.sync(vec![question("editing")]);
        assert_eq!(state.selected(), Some(&question("editing")));
    }

    #[::core::prelude::v1::test]
    fn disappearing_extension_does_not_open_another_extension_or_become_a_keyboard_target() {
        let mut state = DockState::default();
        state.sync(vec![extension("one"), extension("two")]);
        assert_eq!(state.selected(), None);
        assert_eq!(state.pending_target(), None);
        state.toggle(&extension("one"));
        state.sync(vec![extension("two")]);
        assert_eq!(state.selected(), None);
        assert_eq!(state.pending_target(), None);
        state.sync(vec![extension("two"), approval("new")]);
        assert_eq!(state.selected(), Some(&approval("new")));
    }

    #[::core::prelude::v1::test]
    fn hiding_the_last_contribution_removes_an_empty_dock_but_keeps_host_widgets() {
        let mut state = DockState::default();
        assert!(!state.present(false, false));
        state.sync(vec![extension("contribution")]);
        assert!(state.present(false, false));
        state.toggle(&extension("contribution"));
        state.sync(Vec::new());
        assert_eq!(state.selected(), None);
        assert!(!state.present(false, false));
        assert!(state.present(true, false));
        assert!(state.present(false, true));
        state.sync(vec![approval("pending")]);
        assert!(state.present(false, false));
    }

    #[::core::prelude::v1::test]
    fn unchanged_render_keeps_collapsed_requests_but_repairs_a_stale_selection() {
        let mut state = DockState::default();
        let rendered = [approval("approval"), extension("present")];
        state.sync_rendered(rendered.iter());
        state.toggle(&approval("approval"));
        state.sync_rendered(rendered.iter());
        assert_eq!(state.selected(), None);
        assert_eq!(state.pending_target(), Some(approval("approval")));

        state.toggle(&extension("vanished"));
        state.sync_rendered(rendered.iter());
        assert_eq!(state.selected(), Some(&approval("approval")));

        let only_extension = &rendered[1..];
        state.sync_rendered(only_extension.iter());
        state.toggle(&question("vanished"));
        state.sync_rendered(only_extension.iter());
        assert_eq!(state.selected(), None);
        assert_eq!(state.pending_target(), None);
    }
}
