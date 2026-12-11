//! Fixed composer contributions use the ordinary Badge/Popup process roles.
//! Their owning chat retains the summary probe only while it is visible;
//! disclosure details mount on demand and share that exact bound runtime.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::*;

use super::view::DeclarativeView;
use super::{Host, SurfaceKind, installed, runtime};
use crate::declarative::presentation::{Face, Presentation};

pub(in crate::ui) struct ActivitySummary {
    pub label: String,
    pub icon: Lucide,
    /// The first presentation line is the package's compact contextual hint.
    pub current: Option<String>,
}

impl ActivitySummary {
    fn from_view(id: &str, view: &DeclarativeView, cx: &App) -> Option<Self> {
        let extension = installed(id)?;
        if !super::super::is_enabled(id, cx) || extension.manifest.surfaces.activity.is_none() {
            return None;
        }
        let error = view.error(cx);
        let presentation = view.presentation.as_ref();
        if error.is_none() && presentation.is_none_or(|presentation| presentation.hidden) {
            return None;
        }
        let label = activity_label(presentation, &extension.manifest.title).to_owned();
        let current = error.or_else(|| {
            presentation
                .and_then(|presentation| presentation.lines.first())
                .filter(|line| !line.is_empty())
                .cloned()
        });
        Some(Self {
            label,
            icon: super::icon(extension.manifest.icon.as_deref()),
            current,
        })
    }
}

fn activity_label<'a>(presentation: Option<&'a Presentation>, package_title: &'a str) -> &'a str {
    let Some(presentation) = presentation else {
        return package_title;
    };
    match &presentation.face {
        Face::Text { text, .. } if !text.trim().is_empty() => text,
        _ if !presentation.title.trim().is_empty() => &presentation.title,
        _ => package_title,
    }
}

pub(in crate::ui) struct ActivityContribution {
    host: Host,
    summary: Entity<DeclarativeView>,
    details: Option<AnyView>,
    popup_epoch: u64,
    _summary: Subscription,
}

impl ActivityContribution {
    pub(in crate::ui) fn new<T: 'static>(
        host: Host,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Self {
        let runtime = runtime(&host, window, cx).expect("activity comes from the catalog");
        let summary = cx.new(|cx| {
            DeclarativeView::new(runtime, host.clone(), SurfaceKind::Badge, None, window, cx)
        });
        Self {
            _summary: cx.observe(&summary, |_, _, cx| cx.notify()),
            host,
            summary,
            details: None,
            popup_epoch: 0,
        }
    }

    /// Consume the close signal even when the current presentation is hidden.
    pub(in crate::ui) fn poll_summary(&mut self, cx: &App) -> (bool, Option<ActivitySummary>) {
        let view = self.summary.read(cx);
        let epoch = view.popup_closed(cx);
        let close_requested = epoch != std::mem::replace(&mut self.popup_epoch, epoch);
        (
            close_requested,
            ActivitySummary::from_view(self.host.extension(), view, cx),
        )
    }

    /// The dock releases the child once its closing reveal has settled.
    pub(in crate::ui) fn clear_details(&mut self) {
        self.details = None;
    }

    /// A child of the dock, not a detachable panel with a focus/rehost adapter.
    pub(in crate::ui) fn details(&mut self, window: &mut Window, cx: &mut App) -> Option<AnyView> {
        if let Some(view) = &self.details {
            return Some(view.clone());
        }
        installed(self.host.extension())?
            .manifest
            .surfaces
            .popup
            .as_ref()?;
        let runtime =
            runtime(&self.host, window, cx).expect("catalog lists installed extensions only");
        let view: AnyView = cx
            .new(|cx| {
                let mut view = DeclarativeView::new(
                    runtime,
                    self.host.clone(),
                    SurfaceKind::Popup,
                    None,
                    window,
                    cx,
                );
                view.embedded = true;
                view
            })
            .into();
        self.details = Some(view.clone());
        Some(view)
    }
}
