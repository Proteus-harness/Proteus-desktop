use super::super::{Edge, PaneId, TabLayout};
use super::{blank, shape};

fn five() -> TabLayout {
    let mut layout = blank();
    for tab in ["a", "b", "c", "d", "e"] {
        layout.open(tab, |_| false);
    }
    layout
}

#[test]
fn closing_walks_the_whole_recently_visited_history() {
    let mut layout = five();
    for tab in ["c", "a", "e", "b"] {
        layout.activate(PaneId(0), tab);
    }
    for (closed, expected) in [("b", "e"), ("e", "a"), ("a", "c"), ("c", "d")] {
        layout.close(closed);
        assert_eq!(layout.active(PaneId(0)), Some(expected));
        assert_eq!(layout.validate(), Ok(()));
    }
}

#[test]
fn display_keeps_visit_order_but_leaves_reopening_to_the_live_layout() {
    let mut layout = five();
    layout.activate(PaneId(0), "e");
    layout.activate(PaneId(0), "b");
    layout.close("d");
    let mut display = layout.display_snapshot();
    display.retain(|id| id != "b");
    assert_eq!(display.active(PaneId(0)), Some("e"));
    assert_eq!(display.closed_ids().next(), None);
    assert_eq!(layout.active(PaneId(0)), Some("b"));
    assert_eq!(layout.take_closed(|_| true).unwrap().id, "d");
}

#[test]
fn preview_replacement_does_not_leave_a_closed_history_entry() {
    let mut layout = five();
    layout.activate(PaneId(0), "b");
    layout.open_preview("preview-one", |_| false);
    layout.open_preview("preview-two", |_| false);
    layout.close("preview-two");
    assert_eq!(layout.active(PaneId(0)), Some("b"));
    assert!(layout.take_closed(|_| true).is_none());
}

#[test]
fn reopen_restores_the_original_position_and_pin() {
    let mut layout = five();
    layout.set_pinned("b", true);
    layout.close("b");
    let closed = layout.take_closed(|_| true).unwrap();
    layout.restore_closed(&closed);
    assert_eq!(shape(&layout), "0[b^*, a, c, d, e]");
    layout.close("c");
    let closed = layout.take_closed(|_| true).unwrap();
    layout.restore_closed(&closed);
    assert_eq!(shape(&layout), "0[b^, a, c*, d, e]");
}

#[test]
fn reopen_skips_unavailable_and_already_open_pages_and_removed_panes() {
    let mut layout = five();
    layout.split("e", PaneId(0), Edge::Right);
    layout.close("e");
    layout.close("b");
    layout.close("c");
    layout.open("b", |_| false);
    let closed = layout.take_closed(|id| id != "c").unwrap();
    assert_eq!(closed.id, "e");
    layout.restore_closed(&closed);
    assert_eq!(shape(&layout), "0[a, d, b, e*]");
    assert!(layout.take_closed(|_| true).is_none());
}

#[test]
fn reopening_older_content_keeps_deferred_entries_in_their_original_order() {
    let mut layout = five();
    for tab in ["a", "b", "c", "d", "e"] {
        layout.close(tab);
    }
    let available = layout
        .take_closed_preserving(|id| id == "a", |id| matches!(id, "b" | "d" | "e"))
        .unwrap();
    assert_eq!(available.id, "a");
    assert_eq!(layout.closed_ids().collect::<Vec<_>>(), ["b", "d", "e"]);
    assert_eq!(
        layout
            .take_closed_preserving(|_| false, |_| true)
            .map(|tab| tab.id),
        None
    );
    assert_eq!(layout.closed_ids().collect::<Vec<_>>(), ["b", "d", "e"]);
    assert_eq!(layout.take_closed(|_| true).unwrap().id, "e");
    assert_eq!(layout.take_closed(|_| true).unwrap().id, "d");
    assert_eq!(layout.take_closed(|_| true).unwrap().id, "b");
}

#[test]
fn moving_and_invalidating_pages_never_fill_the_closed_stack() {
    let mut layout = five();
    layout.split("e", PaneId(0), Edge::Bottom);
    layout.move_tab("e", PaneId(0), None);
    layout.retain(|id| id != "b");
    assert!(layout.take_closed(|_| true).is_none());
}

#[test]
fn filtering_adjacent_tabs_preserves_pins_focus_and_visit_order() {
    let mut layout = five();
    layout.set_pinned("a", true);
    layout.set_pinned("b", true);
    layout.split("e", PaneId(0), Edge::Right);
    layout.open("f", |_| false);
    layout.open_preview("preview", |_| false);
    layout.activate(PaneId(0), "a");
    layout.activate(PaneId(0), "c");
    let mut expected = layout.clone();
    for id in ["b", "c", "e", "preview"] {
        expected.extract(id);
    }
    layout.retain(|id| matches!(id, "a" | "d" | "f"));
    assert_eq!(layout, expected);
    assert_eq!(layout.validate(), Ok(()));
}

#[test]
fn keyboard_close_protects_pins_and_moves_to_an_unpinned_page() {
    let mut layout = five();
    layout.set_pinned("a", true);
    layout.activate(PaneId(0), "a");
    layout.close_active();
    assert_eq!(shape(&layout), "0[a^, b*, c, d, e]");
    assert!(layout.take_closed(|_| true).is_none());
    layout.close_active();
    assert!(!layout.contains("b"));
    assert_eq!(layout.active(PaneId(0)), Some("a"));
    let closed = layout.take_closed(|_| true).unwrap();
    assert_eq!(closed.id, "b");
    layout.close_others("a");
    layout.close_active();
    assert_eq!(shape(&layout), "0[a^*]");
}

#[test]
fn keyboard_close_prefers_the_focused_pane_then_uses_reading_order() {
    let mut layout = five();
    layout.split("e", PaneId(0), Edge::Right);
    layout.set_pinned("e", true);
    layout.open("local", |_| false);
    layout.activate(PaneId(1), "e");
    layout.close_active();
    assert_eq!(layout.active(PaneId(1)), Some("local"));
    layout.close_active(); // Close the local tab, exposing the pin again.
    layout.close_active(); // Only the first pane has ordinary tabs now.
    assert_eq!(layout.focused, PaneId(0));
    assert_eq!(layout.active(PaneId(0)), Some("a"));
    assert!(layout.is_pinned("e"));
}

#[test]
fn reordering_the_active_restored_tab_does_not_visit_its_former_neighbor() {
    let mut layout = five();
    layout.activate(PaneId(0), "b");
    let mut layout: TabLayout =
        serde_json::from_str(&serde_json::to_string(&layout).unwrap()).unwrap();
    assert!(layout.pane(PaneId(0)).unwrap().history.is_empty());

    layout.move_tab("b", PaneId(0), Some("e"));
    assert_eq!(shape(&layout), "0[a, c, d, b*, e]");
    assert_eq!(layout.pane(PaneId(0)).unwrap().history, ["b"]);
    assert_eq!(layout.closed_ids().count(), 0);

    layout.close("b");
    assert_eq!(layout.active(PaneId(0)), Some("d"));
    assert_eq!(layout.validate(), Ok(()));
}
