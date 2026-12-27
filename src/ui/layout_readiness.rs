//! Native layout observations retain only weak scalar readiness tokens.
//! An asynchronous content view owns its token; cached layout can therefore
//! recheck readiness without rendering the view or retaining its widgets.
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::{Rc, Weak},
};

thread_local! {
    static READINESS_EPOCH: Cell<u64> = const { Cell::new(0) };
}

fn changed() {
    // A token can outlive the observation and be released during thread
    // teardown. No layout can read the cache once its thread has exited.
    let _ = READINESS_EPOCH.try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)));
}

/// Readiness of one content view, initially waiting for its current source.
#[derive(Default)]
struct Readiness {
    ready: Cell<bool>,
    descendants_active: Cell<bool>,
    parent: RefCell<Parent>,
    branch: bool,
}

#[derive(Default)]
struct Parent {
    readiness: Weak<Readiness>,
    branch: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Token(Rc<Readiness>);

impl Token {
    /// An occurrence in an accepted tree owns this visibility gate. Dropping
    /// the occurrence also hides any of its still-retained descendants.
    pub(crate) fn branch() -> Self {
        Self(Rc::new(Readiness {
            branch: true,
            ready: Cell::new(false),
            descendants_active: Cell::new(false),
            parent: RefCell::default(),
        }))
    }

    pub(crate) fn set_ready(&self, ready: bool) {
        if self.0.ready.replace(ready) != ready {
            changed();
        }
    }

    /// A source/error fallback hides its retained nested content views.
    pub(crate) fn set_descendants_active(&self, active: bool) {
        if self.0.descendants_active.replace(active) != active {
            changed();
        }
    }

    /// Only a weak dependency is retained. Reject cycles rather than letting
    /// observation walk an invalid content topology forever.
    pub(crate) fn set_parent(&self, parent: &Token) -> bool {
        // Retained inline views can rebind the same already-validated edge.
        if self.0.parent.borrow().readiness.as_ptr() == Rc::as_ptr(&parent.0) {
            return true;
        }
        let mut ancestor = Some(parent.0.clone());
        while let Some(current) = ancestor {
            if Rc::ptr_eq(&self.0, &current) {
                return false;
            }
            ancestor = current.parent.borrow().readiness.upgrade();
        }
        *self.0.parent.borrow_mut() = Parent {
            readiness: Rc::downgrade(&parent.0),
            branch: parent.0.branch,
        };
        changed();
        true
    }
}

impl Drop for Readiness {
    fn drop(&mut self) {
        changed();
    }
}

impl Readiness {
    fn owner(&self) -> (Option<Rc<Self>>, bool) {
        let parent = self.parent.borrow();
        let owner = parent.readiness.upgrade();
        let retired = parent.branch && owner.is_none();
        (owner, retired)
    }

    fn effective_ready(&self) -> bool {
        // Ancestors can hide pending content, never make ready content pending.
        if self.ready.get() {
            return true;
        }
        let (mut ancestor, mut retired) = self.owner();
        while let Some(current) = ancestor {
            if !current.descendants_active.get() {
                return true;
            }
            (ancestor, retired) = current.owner();
        }
        retired
    }
}

#[derive(Clone, Default)]
struct TokenList {
    tokens: Vec<Weak<Readiness>>,
    checked: Cell<Option<(u64, bool)>>,
    pruned: Cell<Option<u64>>,
}

/// Bounded by the content views participating in one resident row's layout.
/// Released views leave dead weak references, removed on the next observation.
/// Reused measurement layouts share their token list until membership changes.
#[derive(Clone, Default)]
pub(crate) struct Observation {
    tokens: Option<Rc<TokenList>>,
    pending: bool,
}

impl Observation {
    fn tokens(&self) -> &[Weak<Readiness>] {
        self.tokens
            .as_ref()
            .map_or(&[], |list| list.tokens.as_slice())
    }

    fn push(&mut self, token: Weak<Readiness>) {
        let list = Rc::make_mut(self.tokens.get_or_insert_with(Rc::default));
        list.tokens.push(token);
        list.checked.set(None);
    }

    fn remove_retired(&mut self) {
        let Some(list) = &mut self.tokens else {
            return;
        };
        let epoch = (list.tokens.len() >= INDEX_AT).then(|| READINESS_EPOCH.with(Cell::get));
        if epoch.is_some() && list.pruned.get() == epoch {
            return;
        }
        if list.tokens.iter().any(|token| token.strong_count() == 0) {
            Rc::make_mut(list)
                .tokens
                .retain(|token| token.strong_count() > 0);
            if list.tokens.is_empty() {
                self.tokens = None;
                return;
            }
        }
        list.pruned.set(epoch);
    }

    pub(crate) fn is_ready(&self) -> bool {
        if self.pending {
            return false;
        }
        let Some(list) = &self.tokens else {
            return true;
        };
        let ready = || {
            list.tokens
                .iter()
                .filter_map(Weak::upgrade)
                .all(|ready| ready.effective_ready())
        };
        if list.tokens.len() < INDEX_AT {
            return ready();
        }
        // Cached measurements revisit large trees even on scroll-only
        // frames. Parent visibility, readiness changes and weak retirement
        // invalidate this result; adding a token clears this list's cache.
        let epoch = READINESS_EPOCH.with(Cell::get);
        if let Some((known, result)) = list.checked.get()
            && known == epoch
        {
            return result;
        }
        let result = ready();
        list.checked.set(Some((epoch, result)));
        result
    }
}

// Most rows have only a few asynchronous views. Large Markdown/extension
// rows need indexed deduplication, but cached rows do not need to retain it.
const INDEX_AT: usize = 96;

struct ActiveObservation {
    observation: Observation,
    known: Option<HashSet<*const Readiness>>,
    /// Dense cached observations often revisit the same views in paint order.
    replay: Option<usize>,
}

impl ActiveObservation {
    fn track(&mut self, token: &Rc<Readiness>) {
        let key = Rc::as_ptr(token);
        if let Some(at) = self.replay {
            let tokens = self.observation.tokens();
            if tokens.get(at).is_some_and(|cached| cached.as_ptr() == key) {
                self.replay = Some(at + 1);
                return;
            }
            if at > 0 && tokens[at - 1].as_ptr() == key {
                return;
            }
            // Only the layouts revisited in this frame call track. A
            // retained branch can therefore be missing from this traversal.
            // A forward match keeps replaying: the cursor only advances,
            // so skipped tokens are inspected at most once before a fallback.
            if let Some(skip) = tokens[at..]
                .iter()
                .position(|cached| cached.as_ptr() == key)
            {
                self.replay = Some(at + skip + 1);
                return;
            }
            // A backwards revisit or a new token needs exact indexed
            // membership for the whole observation, including skipped rows.
            self.replay = None;
        }
        let new = if self.observation.tokens().len() < INDEX_AT {
            !self
                .observation
                .tokens()
                .iter()
                .any(|other| other.as_ptr() == key)
        } else {
            self.insert_indexed(key)
        };
        if new {
            self.observation.push(Rc::downgrade(token));
        }
    }

    #[cold]
    fn insert_indexed(&mut self, key: *const Readiness) -> bool {
        // Raw addresses are only membership keys. The weak references
        // keep their allocations distinct until this active scope ends.
        self.known
            .get_or_insert_with(|| self.observation.tokens().iter().map(Weak::as_ptr).collect())
            .insert(key)
    }
}

thread_local! {
    static SCOPES: RefCell<Vec<ActiveObservation>> = const { RefCell::new(Vec::new()) };
}

struct Scope {
    depth: usize,
    active: bool,
}

impl Scope {
    fn new(mut observation: Observation) -> Self {
        observation.remove_retired();
        // Anonymous markers belong to this layout only. Retained asynchronous
        // state is represented by the independently updated tokens instead.
        observation.pending = false;
        let depth = SCOPES.with(|scopes| {
            let mut scopes = scopes.borrow_mut();
            let depth = scopes.len();
            scopes.push(ActiveObservation {
                replay: (observation.tokens().len() >= INDEX_AT).then_some(0),
                observation,
                known: None,
            });
            depth
        });
        Self {
            depth,
            active: true,
        }
    }

    fn finish(mut self) -> Observation {
        let observation = SCOPES.with(|scopes| {
            let mut scopes = scopes.borrow_mut();
            debug_assert_eq!(scopes.len(), self.depth + 1);
            scopes
                .pop()
                .expect("active native layout observation")
                .observation
        });
        self.active = false;
        observation
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if self.active {
            SCOPES.with(|scopes| scopes.borrow_mut().truncate(self.depth));
        }
    }
}

/// Run a layout, retaining live tokens from its previous cached layout.
/// The guard also restores the enclosing scope if the layout unwinds.
pub(crate) fn observe<T>(previous: Observation, layout: impl FnOnce() -> T) -> (T, Observation) {
    let scope = Scope::new(previous);
    let result = layout();
    (result, scope.finish())
}

/// Register a content view in every containing layout, including ready views
/// that can become pending again without the surrounding row being rendered.
pub(crate) fn track(token: &Token) {
    SCOPES.with(|scopes| {
        for scope in scopes.borrow_mut().iter_mut() {
            scope.track(&token.0);
        }
    });
}

/// Mark a temporary synchronous fallback in all containing layouts.
/// Cached asynchronous views should use a token rather than this marker.
pub(crate) fn pending() {
    SCOPES.with(|scopes| {
        for scope in scopes.borrow_mut().iter_mut() {
            scope.observation.pending = true;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn nested_pending_content_reaches_its_parent_without_tainting_later_layouts() {
        pending();
        let (value, clean) = observe(Observation::default(), || 7);
        assert_eq!(value, 7);
        assert!(clean.is_ready());
        let ((value, inner), outer) = observe(clean, || {
            observe(Observation::default(), || {
                pending();
                9
            })
        });
        assert_eq!(value, 9);
        assert!(!inner.is_ready());
        assert!(!outer.is_ready());
        assert!(observe(outer, || ()).1.is_ready());
    }

    #[::core::prelude::v1::test]
    fn cached_layout_rechecks_live_readiness_without_retaining_the_view() {
        let token = Token::default();
        let (_, first) = observe(Observation::default(), || track(&token));
        assert!(!first.is_ready());
        token.set_ready(true);
        assert!(first.is_ready());
        let (_, cached) = observe(first, || ());
        token.set_ready(false);
        assert!(!cached.is_ready());
        drop(token);
        assert!(cached.is_ready());
        let (_, pruned) = observe(cached, || ());
        assert!(pruned.tokens().is_empty());
    }

    #[::core::prelude::v1::test]
    fn tokens_are_deduplicated_and_propagated_to_every_enclosing_scope() {
        let token = Token::default();
        let (_, outer) = observe(Observation::default(), || {
            track(&token);
            let (_, inner) = observe(Observation::default(), || {
                track(&token);
                track(&token);
            });
            assert_eq!(inner.tokens().len(), 1);
            assert!(!inner.is_ready());
        });
        assert_eq!(outer.tokens().len(), 1);
        assert!(!outer.is_ready());
        token.set_ready(true);
        assert!(outer.is_ready());
    }

    #[::core::prelude::v1::test]
    fn warm_dense_layout_replays_tokens_without_rebuilding_the_membership_index() {
        let tokens: Vec<_> = (0..512).map(|_| Token::default()).collect();
        let (_, cold) = observe(Observation::default(), || tokens.iter().for_each(track));
        assert_eq!(cold.tokens().len(), tokens.len());
        let (_, warm) = observe(cold, || {
            for token in &tokens {
                track(token);
                track(token); // An adjacent nested observation may report it too.
            }
            SCOPES.with(|scopes| {
                assert!(scopes.borrow().last().unwrap().known.is_none());
            });
        });
        assert_eq!(warm.tokens().len(), tokens.len());

        let extra = Token::default();
        let (_, reordered) = observe(warm, || {
            tokens.iter().rev().for_each(track);
            track(&extra);
            track(&extra);
            SCOPES.with(|scopes| {
                assert!(scopes.borrow().last().unwrap().known.is_some());
            });
        });
        assert_eq!(reordered.tokens().len(), tokens.len() + 1);
        tokens.iter().for_each(|token| token.set_ready(true));
        assert!(!reordered.is_ready());
        extra.set_ready(true);
        assert!(reordered.is_ready());
    }

    #[::core::prelude::v1::test]
    fn partial_replay_keeps_skipped_dependencies_without_a_membership_table() {
        let tokens: Vec<_> = (0..512).map(|_| Token::default()).collect();
        tokens.iter().for_each(|token| token.set_ready(true));
        let (_, cold) = observe(Observation::default(), || tokens.iter().for_each(track));
        let (_, partial) = observe(cold, || {
            for token in tokens.iter().skip(30).take(329).step_by(9) {
                track(token);
                track(token);
            }
            SCOPES.with(|scopes| {
                assert!(scopes.borrow().last().unwrap().known.is_none());
            });
        });
        assert_eq!(partial.tokens().len(), 512);
        // An omitted visit is not a membership change or a readiness proof.
        tokens[128].set_ready(false);
        assert!(!partial.is_ready());
        tokens[128].set_ready(true);
        let fresh = Token::default();
        let (_, fallback) = observe(partial, || {
            track(&tokens[400]);
            track(&tokens[42]); // A backwards jump needs indexed membership.
            track(&fresh);
            track(&fresh);
            track(&tokens[489]);
            SCOPES.with(|scopes| {
                assert!(scopes.borrow().last().unwrap().known.is_some());
            });
        });
        assert_eq!(fallback.tokens().len(), 513);
        assert!(!fallback.is_ready());
        fresh.set_ready(true);
        assert!(fallback.is_ready());
    }

    #[::core::prelude::v1::test]
    fn large_observation_deduplicates_cached_and_nested_tokens_without_retaining_views() {
        let mut tokens: Vec<_> = (0..96).map(|_| Token::default()).collect();
        for token in &tokens {
            token.set_ready(true);
        }
        let (_, first) = observe(Observation::default(), || {
            tokens.iter().for_each(track);
        });
        assert_eq!(first.tokens().len(), 96);
        let retired = tokens.remove(20);
        drop(retired);
        let replacement = Token::default();
        let ((_, inner), outer) = observe(first, || {
            track(&replacement);
            observe(Observation::default(), || {
                tokens.iter().rev().for_each(track);
                track(&replacement);
                tokens.iter().for_each(track);
            })
        });
        assert_eq!(inner.tokens().len(), 96);
        assert_eq!(outer.tokens().len(), 96);
        assert!(!inner.is_ready());
        assert!(!outer.is_ready());
        replacement.set_ready(true);
        assert!(inner.is_ready());
        assert!(outer.is_ready());
        tokens[0].set_ready(false);
        assert!(!inner.is_ready());
        assert!(!outer.is_ready());
        drop(tokens);
        assert!(outer.is_ready());
    }

    #[::core::prelude::v1::test]
    fn parent_source_hides_pending_descendants_without_hiding_its_own_readiness() {
        let parent = Token::default();
        let child = Token::default();
        let grandchild = Token::default();
        assert!(child.set_parent(&parent));
        assert!(grandchild.set_parent(&child));
        parent.set_ready(true);
        parent.set_descendants_active(true);
        child.set_ready(true);
        child.set_descendants_active(true);
        let (_, observation) = observe(Observation::default(), || {
            track(&parent);
            track(&child);
            track(&grandchild);
        });
        assert!(!observation.is_ready());
        // Selecting the parent's source keeps its nested views alive, but
        // their pending previews no longer determine the displayed height.
        parent.set_descendants_active(false);
        assert!(observation.is_ready());
        parent.set_ready(false);
        assert!(!observation.is_ready());
        parent.set_ready(true);
        parent.set_descendants_active(true);
        assert!(!observation.is_ready());
        grandchild.set_ready(true);
        assert!(observation.is_ready());
    }

    #[::core::prelude::v1::test]
    fn content_parent_links_are_weak_and_reject_cycles() {
        let parent = Token::default();
        let child = Token::default();
        assert!(child.set_parent(&parent));
        assert!(!parent.set_parent(&child));
        assert!(!parent.set_parent(&parent));
        let weak_parent = Rc::downgrade(&parent.0);
        drop(parent);
        assert!(weak_parent.upgrade().is_none());
        let (_, observation) = observe(Observation::default(), || track(&child));
        assert!(!observation.is_ready());
        child.set_ready(true);
        assert!(observation.is_ready());
    }

    #[::core::prelude::v1::test]
    fn retiring_a_branch_only_hides_its_child_until_rebound() {
        let old = Token::branch();
        let child = Token::default();
        let sibling = Token::default();
        old.set_descendants_active(true);
        assert!(child.set_parent(&old));
        let (_, observation) = observe(Observation::default(), || {
            track(&child);
            track(&sibling);
        });
        assert!(!observation.is_ready());
        drop(old);
        assert!(!observation.is_ready(), "the sibling is still pending");
        sibling.set_ready(true);
        assert!(
            observation.is_ready(),
            "the retained child left the accepted tree"
        );

        let next = Token::branch();
        next.set_descendants_active(true);
        assert!(child.set_parent(&next));
        assert!(
            !observation.is_ready(),
            "the rebound child participates again"
        );
        child.set_ready(true);
        assert!(observation.is_ready());
    }

    #[::core::prelude::v1::test]
    fn hiding_one_content_branch_does_not_hide_a_pending_sibling() {
        let sibling = Token::default();
        let source_parent = Token::default();
        let hidden_child = Token::default();
        assert!(hidden_child.set_parent(&source_parent));
        source_parent.set_ready(true);
        source_parent.set_descendants_active(false);
        let (_, observation) = observe(Observation::default(), || {
            track(&sibling);
            track(&source_parent);
            track(&hidden_child);
        });
        assert!(!observation.is_ready());
        sibling.set_ready(true);
        assert!(observation.is_ready());
        source_parent.set_descendants_active(true);
        assert!(!observation.is_ready());
        hidden_child.set_ready(true);
        assert!(observation.is_ready());
    }

    #[::core::prelude::v1::test]
    fn unwinding_a_nested_layout_restores_the_stack_and_keeps_outer_pending() {
        let (_, outer) = observe(Observation::default(), || {
            let failed = std::panic::catch_unwind(|| {
                observe(Observation::default(), || {
                    pending();
                    panic!("synthetic layout failure");
                });
            });
            assert!(failed.is_err());
            assert!(observe(Observation::default(), || ()).1.is_ready());
        });
        assert!(!outer.is_ready());
        assert!(observe(Observation::default(), || ()).1.is_ready());
    }

    #[::core::prelude::v1::test]
    fn cached_layout_shares_its_live_token_list_until_the_next_real_edit() {
        let tokens: Vec<_> = (0..128).map(|_| Token::default()).collect();
        for token in &tokens {
            token.set_ready(true);
        }
        let (_, original) = observe(Observation::default(), || {
            for token in &tokens {
                track(token);
            }
        });
        let (_, repeated) = observe(original.clone(), || track(&tokens[47]));
        assert_eq!(original.tokens().as_ptr(), repeated.tokens().as_ptr());
        assert!(repeated.is_ready());

        let waiting = Token::default();
        let (_, expanded) = observe(repeated, || track(&waiting));
        assert_eq!(original.tokens().len(), 128);
        assert_eq!(expanded.tokens().len(), 129);
        assert!(!expanded.is_ready());
        drop(waiting);
        let (_, pruned) = observe(expanded.clone(), || {});
        assert_eq!(pruned.tokens().len(), 128);
        assert_eq!(expanded.tokens().len(), 129);
        assert!(pruned.is_ready());
    }
}
