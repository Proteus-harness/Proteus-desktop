// Modified by Longbridge for gpui-fast.
//! Tests of how retained subtrees record what they read. See
//! [`crate::fast::dependencies`].

use crate::fast::dependencies::merge_sorted;
use std::rc::Rc;

#[test]
fn observed_reads_follow_notifications_without_tracking_unrelated_updates() {
    use crate::{AppContext as _, Context, TestAppContext};

    let app = TestAppContext::single();
    let (model, observer) = app.update(|cx| {
        let model = cx.new(|_| (0_u32, 0_u32));
        let observer = cx.new(|cx: &mut Context<()>| {
            cx.observe(&model, |_, _, cx| cx.notify()).detach();
        });
        (model, observer)
    });
    let reads = app.update(|cx| {
        let recording = cx.begin_recording_dependencies();
        observer.read(cx);
        assert_eq!(model.read_observed(cx).0, 0);
        let reads = cx.finish_recording_dependencies(recording).all;
        assert!(reads.entities.contains(&observer.entity_id()));
        assert!(!reads.entities.contains(&model.entity_id()));
        reads
    });

    app.update(|cx| model.update(cx, |state, _| state.1 += 1));
    app.update(|cx| {
        assert!(!cx.dependencies_changed(&reads, true));
        model.update(cx, |state, cx| {
            state.0 += 1;
            cx.notify();
        });
    });
    app.update(|cx| {
        assert!(cx.dependencies_changed(&reads, false));
        assert_eq!(model.read_observed(cx).0, 1);
    });
}

#[test]
fn merging_sorted_lists_shares_one_that_holds_the_other() {
    let all: Rc<[u32]> = Rc::from([1, 3, 5, 7]);
    let some: Rc<[u32]> = Rc::from([3, 7]);
    let empty: Rc<[u32]> = Rc::from([]);

    assert!(Rc::ptr_eq(&merge_sorted(&all, &some), &all));
    assert!(Rc::ptr_eq(&merge_sorted(&some, &all), &all));
    assert!(Rc::ptr_eq(&merge_sorted(&all, &empty), &all));
    assert!(Rc::ptr_eq(&merge_sorted(&empty, &some), &some));

    let other: Rc<[u32]> = Rc::from([2, 3, 8]);
    assert_eq!(&*merge_sorted(&all, &other), &[1, 2, 3, 5, 7, 8]);
    assert_eq!(&*merge_sorted(&other, &all), &[1, 2, 3, 5, 7, 8]);
}

/// A subtree built again, frame after frame, reading what it read before,
/// takes the list of what it read that it had, rather than a new one.
#[test]
fn a_subtree_built_again_reading_the_same_takes_the_list_it_had() {
    use crate::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, TestAppContext,
        Window, div,
    };

    struct Shared(u32);
    struct Reader(Entity<Shared>);
    impl Render for Reader {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().child(format!("{}", self.0.read(cx).0))
        }
    }
    struct Readers(Vec<Entity<Reader>>);
    impl Render for Readers {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().children(self.0.iter().cloned())
        }
    }

    let mut cx = TestAppContext::single();
    let window = cx.add_window(|_, cx| {
        let shared = cx.new(|_| Shared(0));
        Readers((0..3).map(|_| cx.new(|_| Reader(shared.clone()))).collect())
    });
    let lists = |cx: &mut TestAppContext| {
        cx.update_window(window.into(), |_, window, cx| {
            // Every reader built again, reading what it read before.
            window.refresh();
            window.draw(cx).clear(cx);
            window
                .rendered_frame
                .retained
                .records
                .iter()
                .filter(|record| record.own_dependencies.entities.len() == 2)
                .map(|record| record.own_dependencies.entities.clone())
                .collect::<Vec<_>>()
        })
        .unwrap()
    };
    let first = lists(&mut cx);
    assert_eq!(first.len(), 3, "each reader reads itself and the model");
    let second = lists(&mut cx);
    assert_eq!(second.len(), 3);
    for (first, second) in first.iter().zip(&second) {
        assert!(
            Rc::ptr_eq(first, second),
            "a subtree built again reading the same should take the list it had"
        );
    }
}

#[test]
fn rendering_sibling_parts_keeps_reads_and_only_real_updates_invalidate_them() {
    use crate::{AppContext as _, Context, Empty, IntoElement, Render, TestAppContext, Window};

    struct Owner(u32);
    impl Render for Owner {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Empty
        }
    }

    TestAppContext::single().update(|cx| {
        let owner = cx.new(|_| Owner(0));
        let first = cx.begin_recording_dependencies();
        drop(owner.render_part(cx, |_, _| Empty.into_any_element()));
        let reads = cx.finish_recording_dependencies(first).all;
        assert!(reads.entities.contains(&owner.entity_id()));

        let second = cx.begin_recording_dependencies();
        drop(owner.render_part(cx, |_, _| Empty.into_any_element()));
        let _ = cx.finish_recording_dependencies(second);
        assert!(!cx.dependencies_changed(&reads, true));

        let change = cx.begin_recording_dependencies();
        owner.update(cx, |owner, _| owner.0 += 1);
        let _ = cx.finish_recording_dependencies(change);
        assert!(cx.dependencies_changed(&reads, false));

        let third = cx.begin_recording_dependencies();
        drop(owner.render_part(cx, |_, _| Empty.into_any_element()));
        let fresh = cx.finish_recording_dependencies(third).all;
        owner.update(cx, |owner, cx| {
            owner.0 += 1;
            cx.notify();
        });
        assert!(cx.dependencies_changed(&fresh, false));
    });
}

#[test]
fn dependency_unions_are_sorted_unique_and_keep_the_superset_allocation() {
    let set = |mask: u32| -> Rc<[u32]> { (0..7).filter(|i| mask & (1 << i) != 0).collect() };
    for left in 0..128 {
        for right in 0..128 {
            let (a, b) = (set(left), set(right));
            let union = merge_sorted(&a, &b);
            assert_eq!(union, set(left | right));
            if left | right == left {
                assert!(Rc::ptr_eq(&union, &a));
            } else if left | right == right {
                assert!(Rc::ptr_eq(&union, &b));
            }
        }
    }

    // Sparse reads, including a miss after a shared prefix.
    let dense: Rc<[u32]> = (0..128).collect();
    let hits = Rc::from([0, 64, 127]);
    assert!(Rc::ptr_eq(&merge_sorted(&hits, &dense), &dense));
    let misses = Rc::from([0, 64, 128]);
    assert!(merge_sorted(&dense, &misses).iter().copied().eq(0..129));
}

#[test]
fn replayed_leaf_reads_invalidate_the_subtree_but_are_not_its_own_reads() {
    use crate::fast::dependencies::{StateVersion, note_global_read, note_state_read};
    use crate::{AppContext as _, TestAppContext};
    use std::any::TypeId;

    TestAppContext::single().update(|cx| {
        let owner = cx.new(|_| ());
        let rows: Vec<_> = (0..32).map(|i| cx.new(|_| i)).collect();
        let state = StateVersion::default();
        let recording = cx.begin_recording_dependencies();
        for row in rows.iter().rev() {
            row.read(cx);
            note_global_read(cx, TypeId::of::<u32>());
            note_state_read(cx, &state);
        }
        let leaf = cx.finish_recording_dependencies(recording);
        assert!(Rc::ptr_eq(&leaf.all.entities, &leaf.own.entities));
        assert!(Rc::ptr_eq(&leaf.all.globals, &leaf.own.globals));
        assert!(Rc::ptr_eq(&leaf.all.states, &leaf.own.states));

        let recording = cx.begin_recording_dependencies();
        owner.read(cx);
        cx.replay_dependencies(&leaf.all);
        note_global_read(cx, TypeId::of::<bool>());
        let parent = cx.finish_recording_dependencies(recording);
        assert_eq!(parent.all.entities.len(), rows.len() + 1);
        assert_eq!(&*parent.own.entities, &[owner.entity_id()]);
        assert_eq!(parent.all.globals.len(), 2);
        assert_eq!(&*parent.own.globals, &[TypeId::of::<bool>()]);
        assert!(parent.own.states.is_empty());
        assert!(!cx.dependencies_changed(&parent.all, false));
        state.bump();
        assert!(cx.dependencies_changed(&parent.all, false));
        assert!(!cx.dependencies_changed(&parent.own, false));
    });
}

#[test]
fn pruning_drops_released_entities_but_keeps_the_leased_owner() {
    use crate::{AppContext as _, TestAppContext};

    let app = TestAppContext::single();
    let (owner, reads) = app.update(|cx| {
        let owner = cx.new(|_| ());
        let transient = cx.new(|_| ());
        let recording = cx.begin_recording_dependencies();
        owner.read(cx);
        transient.read(cx);
        let reads = cx.finish_recording_dependencies(recording).all;
        assert_eq!(reads.entities.len(), 2);
        assert!(
            reads
                .clone()
                .without_released_entities(cx)
                .shares_entities_with(&reads)
        );
        (owner, reads)
    });
    app.update(|cx| {
        owner.update(cx, |_, cx| {
            let live = reads.without_released_entities(cx);
            assert_eq!(&*live.entities, &[owner.entity_id()]);
        });
    });
}

#[test]
fn replayed_runs_match_sort_and_dedup_including_reused_entity_slots() {
    use crate::{EntityId, TestAppContext};

    TestAppContext::single().update(|cx| {
        let sorted: Vec<_> = (1_u64..=192).map(EntityId::from).collect();
        let mut check = |ids: &[EntityId]| {
            let mut expected = ids.to_vec();
            expected.sort_unstable();
            expected.dedup();
            let recording = cx.begin_recording_dependencies();
            cx.entities.extend_accessed_recorded(ids);
            let reads = cx.finish_recording_dependencies(recording);
            assert_eq!(&*reads.all.entities, &expected);
            assert!(Rc::ptr_eq(&reads.own.entities, &reads.all.entities));
        };
        for len in [0, 1, 63, 64, 127, 128, 129, 192] {
            check(&sorted[..len]);
            check(&sorted[..len].repeat(3));
            check(&sorted[..len].iter().copied().rev().collect::<Vec<_>>());
        }
        let mut log = sorted.repeat(3);
        // The middle run differs only in one generation. Neither id may be lost.
        log[256] = EntityId::from(sorted[64].as_u64() + (2 << 32));
        assert_ne!(log[256], sorted[64]);
        check(&log);
        log.extend_from_slice(&sorted[..8]);
        check(&log);
    });
}

#[test]
fn global_reads_with_more_types_than_hint_slots_keep_every_type() {
    use crate::{TestAppContext, fast::dependencies::note_global_read};
    use std::any::TypeId;

    // More than 64 types guarantees collisions irrespective of their hashes.
    macro_rules! types {
        ($($n:literal),*) => { [$(TypeId::of::<[u8; $n]>()),*] };
    }
    let mut globals = types!(
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
        48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64
    );
    TestAppContext::single().update(|cx| {
        let recording = cx.begin_recording_dependencies();
        for id in globals.iter().cycle().take(globals.len() * 4) {
            note_global_read(cx, *id);
            note_global_read(cx, *id);
        }
        let so_far = cx.dependencies_so_far(&recording);
        let reads = cx.finish_recording_dependencies(recording);
        globals.sort_unstable();
        assert_eq!(&*reads.all.globals, &globals);
        assert!(Rc::ptr_eq(&reads.all.globals, &so_far.globals));
    });
}

#[test]
fn nested_replays_preserve_own_reads_across_siblings_and_new_recordings() {
    use crate::fast::dependencies::{StateVersion, note_global_read, note_state_read};
    use crate::{AppContext as _, TestAppContext};
    use std::any::TypeId;

    TestAppContext::single().update(|cx| {
        let root = cx.new(|_| ());
        let child = cx.new(|_| ());
        let model = cx.new(|_| ());
        let state = StateVersion::default();
        let leaf = cx.begin_recording_dependencies();
        model.read(cx);
        note_global_read(cx, TypeId::of::<bool>());
        note_state_read(cx, &state);
        let leaf = cx.finish_recording_dependencies(leaf).all;

        for count in [2, 1025, 1] {
            let outer = cx.begin_recording_dependencies();
            root.read(cx);
            for _ in 0..count {
                let inner = cx.begin_recording_dependencies();
                child.read(cx);
                cx.replay_dependencies(&leaf);
                note_global_read(cx, TypeId::of::<u32>());
                let so_far = cx.dependencies_so_far(&inner);
                let inner = cx.finish_recording_dependencies(inner);
                assert_eq!(&*so_far.entities, &[child.entity_id()]);
                assert_eq!(&*inner.own.globals, &[TypeId::of::<u32>()]);
                assert_eq!(inner.all.state_read_count(&state), 1);
                assert_eq!(inner.own.state_read_count(&state), 0);
            }
            root.read(cx);
            let so_far = cx.dependencies_so_far(&outer);
            let outer = cx.finish_recording_dependencies(outer);
            assert_eq!(&*so_far.entities, &[root.entity_id()]);
            assert_eq!(&*outer.own.entities, &[root.entity_id()]);
            assert_eq!(outer.all.entities.len(), 3);
            assert!(outer.own.globals.is_empty());
            assert_eq!(outer.all.globals.len(), 2);
            assert_eq!(outer.all.state_read_count(&state), count);
            assert_eq!(outer.own.state_read_count(&state), 0);
            assert!(!cx.dependencies_changed(&outer.all, false));
            model.update(cx, |_, cx| cx.notify());
            assert!(cx.dependencies_changed(&outer.all, false));
            assert!(!cx.dependencies_changed(&outer.own, false));
        }
    });
}
