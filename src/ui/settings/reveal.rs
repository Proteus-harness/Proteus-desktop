//! Keeps the control the keyboard reached in the visible part of the page:
//! each card cell tracks a focus handle of its own, and the cell holding the
//! focused control scrolls into view once per focus change.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::base::ElementExt as _;
use gpui_kit::*;

/// Room kept between a revealed cell and the edge of the page.
const MARGIN: f32 = 24.;

/// Focus identities belong to this settings view, not the UI thread.
#[derive(Default)]
pub(super) struct Owner {
    cells: RefCell<Vec<FocusHandle>>,
    focused: RefCell<Option<FocusHandle>>,
}

struct Page {
    owner: Rc<Owner>,
    scroll: ScrollHandle,
    next: usize,
}

thread_local! {
    /// Only the page currently being built is shared with row constructors.
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

pub(super) fn begin(owner: &Rc<Owner>, scroll: ScrollHandle) {
    PAGE.replace(Some(Page {
        owner: owner.clone(),
        scroll,
        next: 0,
    }));
}

pub(super) fn end() {
    PAGE.replace(None);
}

/// A card cell; outside a page it is a plain container.
pub(super) fn cell(cx: &App) -> Div {
    let Some((owner, scroll, handle)) = PAGE.with_borrow_mut(|page| {
        let page = page.as_mut()?;
        let mut cells = page.owner.cells.borrow_mut();
        if page.next == cells.len() {
            cells.push(cx.focus_handle());
        }
        let handle = cells[page.next].clone();
        page.next += 1;
        Some((page.owner.clone(), page.scroll.clone(), handle))
    }) else {
        return div();
    };
    div()
        .track_focus(&handle)
        .on_prepaint(move |bounds, window, cx| {
            reveal(&owner, &handle, &scroll, bounds, window, cx);
        })
}

fn reveal(
    owner: &Owner,
    cell: &FocusHandle,
    scroll: &ScrollHandle,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(focused) = window.focused(cx) else {
        owner.focused.replace(None);
        return;
    };
    // Nested cells come first, so the closest one moves the page.
    if owner.focused.borrow().as_ref() == Some(&focused) || !cell.contains(&focused, window) {
        return;
    }
    owner.focused.replace(Some(focused));
    if !window.last_input_was_keyboard() {
        return;
    }
    let view = scroll.bounds();
    let (top, bottom) = (view.top() + px(MARGIN), view.bottom() - px(MARGIN));
    let shift = if bounds.top() < top || bounds.size.height > bottom - top {
        top - bounds.top()
    } else if bounds.bottom() > bottom {
        bottom - bounds.bottom()
    } else {
        return;
    };
    let mut offset = scroll.offset();
    offset.y = (offset.y + shift).clamp(-scroll.max_offset().y, px(0.));
    scroll.set_offset(offset);
    window.request_animation_frame();
}
