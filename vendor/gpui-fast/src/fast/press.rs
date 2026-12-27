// Modified by Longbridge for gpui-fast.
//! Presses and releases without redrawing the whole window.
//!
//! Upstream calls `window.refresh()` when an element with click listeners is
//! pressed or released, and when the pressed state of any element with an id
//! changes. A refreshed frame bypasses every retained view, so each click
//! anywhere in the window built every view in it again.
//!
//! Only tooltip visibility still needs to redraw on a pending press or
//! release. The two things a frame drawn after them did tell
//! are told here instead:
//!
//! - The hover listener is told on release whether the pointer is still over
//!   its element ([`resync_hover_on_release`]). While a press is held, mouse
//!   moves report the element as not hovered, and the refreshed frame's paint
//!   used to report it hovered again.
//! - The pressed state shows only through an `active` or `group_active`
//!   style, so a change of it redraws the view of an element that has one,
//!   and the retained subtrees around it ([`ActiveRedraw`]), as a hover style
//!   does. Other elements redraw nothing.

use std::{cell::RefCell, rc::Rc};

use smallvec::SmallVec;

use crate::{
    App, DispatchPhase, EntityId, GlobalElementId, Hitbox, HoverListenerMode, MouseDownEvent,
    MouseUpEvent, Window,
};

/// Shared target for active styling and tooltip visibility. Elements
/// without either do not need to register pressed-state handlers.
#[derive(Clone)]
pub(crate) struct ActiveRedraw(Rc<(EntityId, SmallVec<[GlobalElementId; 2]>)>);

impl ActiveRedraw {
    pub(crate) fn new(window: &Window) -> Self {
        Self(Rc::new((
            window.current_view(),
            crate::fast::retained::enclosing_retained_subtrees(window),
        )))
    }

    pub(crate) fn redraw(&self, window: &mut Window, cx: &mut App) {
        let (view, subtrees) = &*self.0;
        crate::fast::retained::invalidate_retained_subtrees(window, subtrees);
        cx.notify(*view);
    }
}

/// Tells a hover listener on release whether the pointer is over its element.
///
/// Must be registered after the element's click listeners, whose capture
/// handler clears the pending press first. Like the mouse-move listener, it
/// says nothing while a wheel holds hover still; the freeze tells the
/// listeners when it ends.
pub(crate) fn resync_hover_on_release(
    window: &mut Window,
    pending_mouse_down: &Rc<RefCell<Option<MouseDownEvent>>>,
    hitbox: &Hitbox,
    mode: HoverListenerMode,
    update_hover: impl Fn(bool, &mut Window, &mut App) + 'static,
) {
    let pending_mouse_down = pending_mouse_down.clone();
    let hitbox = hitbox.clone();
    window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture
            && pending_mouse_down.borrow().is_none()
            && !crate::fast::layers::hover_freeze::frozen(window)
        {
            let is_hovered = !cx.has_active_drag() && mode.is_hovered(&hitbox, window);
            update_hover(is_hovered, window, cx);
        }
    });
}
