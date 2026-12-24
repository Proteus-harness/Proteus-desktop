//! Ordering by identity, independent of widget geometry and persistence.

/// Project known rows in saved order, followed by the remaining rows in discovery
/// order. Unknown saved IDs are ignored, repeated saved IDs keep their original
/// repetitions and the first known row wins. This also orders plain ID lists.
///
/// The catalog can already be in the requested order; avoid the membership
/// pass for strictly increasing keys without a saved override.
pub(crate) fn saved_then_rest<'a, T: Copy, U>(
    saved: &[String],
    known: impl Iterator<Item = T> + Clone,
    id: impl Fn(T) -> &'a str,
    project: impl FnMut(T) -> Option<U>,
) -> Vec<U> {
    if saved.is_empty() && known.clone().map(&id).is_sorted_by(|a, b| a < b) {
        // Don't make a complete unfiltered catalog grow incrementally.
        let mut rows = Vec::with_capacity(known.size_hint().0);
        rows.extend(known.filter_map(project));
        return rows;
    }
    // Avoid a fresh catalog scan for every preference and every remaining
    // ID. Tiny lists are cheaper to scan than to hash.
    if known.size_hint().1.is_none_or(|n| n > 32) || saved.len() > 32 {
        if saved.is_empty() {
            // With no overrides, only first discovery matters. Project it
            // immediately instead of building a row index and scanning again.
            let mut seen = std::collections::HashSet::with_capacity(known.size_hint().0);
            return known
                .filter(|row| seen.insert(id(*row)))
                .filter_map(project)
                .collect();
        }
        let mut first = std::collections::HashMap::with_capacity(known.size_hint().0);
        for row in known.clone() {
            first.entry(id(row)).or_insert((row, false));
        }
        let mut project = project;
        let mut result = Vec::with_capacity(first.len());
        for key in saved {
            if let Some((row, seen)) = first.get_mut(key.as_str()) {
                *seen = true;
                result.extend(project(*row));
            }
        }
        for row in known {
            if let Some((_, false)) = first.remove(id(row)) {
                result.extend(project(row));
            }
        }
        return result;
    }
    let mut rows: Vec<_> = saved
        .iter()
        .filter_map(|saved| known.clone().find(|row| id(*row) == saved))
        .collect();
    for row in known {
        let key = id(row);
        if !rows.iter().any(|&existing| id(existing) == key) {
            rows.push(row);
        }
    }
    rows.into_iter().filter_map(project).collect()
}

/// Moves the first matching item before the first matching target, or to the end.
/// Unknown identities and moves to the current position leave the order unchanged.
pub(crate) fn move_before<T: PartialEq>(rows: &mut [T], id: &T, before: Option<&T>) -> bool {
    let Some(from) = rows.iter().position(|row| row == id) else {
        return false;
    };
    let to = match before {
        Some(target) if target == id => return false,
        Some(target) => {
            let Some(at) = rows.iter().position(|row| row == target) else {
                return false;
            };
            at - usize::from(from < at)
        }
        None => rows.len() - 1,
    };
    match from.cmp(&to) {
        std::cmp::Ordering::Less => rows[from..=to].rotate_left(1),
        std::cmp::Ordering::Greater => rows[to..=from].rotate_right(1),
        std::cmp::Ordering::Equal => return false,
    }
    true
}

/// Count the shared prefix and suffix without letting them overlap.
/// A caller can keep both edges while replacing the intervening span using
/// identity, equality or another comparison appropriate for its rows.
pub(crate) fn shared_ends_by<T>(
    old: &[T],
    new: &[T],
    mut same: impl FnMut(&T, &T) -> bool,
) -> (usize, usize) {
    let prefix = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| same(a, b))
        .count();
    (prefix, suffix)
}

#[cfg(test)]
mod tests {
    use super::{move_before, saved_then_rest, shared_ends_by};

    #[test]
    fn large_catalog_keeps_first_row_repeated_preferences_and_projection_order() {
        let known: Vec<_> = (0..80).map(|i| (format!("id{}", i % 40), i)).collect();
        let saved = ["id8", "missing", "id3", "id8"].map(String::from);
        let mut visited = Vec::new();
        let result = saved_then_rest(
            &saved,
            known.iter(),
            |row| row.0.as_str(),
            |row| {
                visited.push(row.1);
                (row.1 % 2 == 0).then_some(row.1)
            },
        );
        let expected: Vec<_> = [8, 3, 8]
            .into_iter()
            .chain((0..40).filter(|i| ![3, 8].contains(i)))
            .collect();
        assert_eq!(visited, expected);
        assert_eq!(
            result,
            expected
                .into_iter()
                .filter(|i| i % 2 == 0)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn unpinned_catalog_projects_first_discoveries_without_a_second_identity_pass() {
        use std::cell::Cell;

        // No saved order, and the second identity falls out of sorted order.
        let known: Vec<_> = (0..8_192)
            .map(|row| (format!("id-{:04}", 4_095 - row % 4_096), row))
            .collect();
        let identity_reads = Cell::new(0);
        let result = saved_then_rest(
            &[],
            known.iter(),
            |row| {
                identity_reads.set(identity_reads.get() + 1);
                row.0.as_str()
            },
            // A filtered first row must not expose a later duplicate.
            |row| (row.1 % 2 == 0).then_some(row.1),
        );
        assert_eq!(result, (0..4_096).step_by(2).collect::<Vec<_>>());
        assert_eq!(identity_reads.get(), known.len() + 2);
    }

    #[test]
    fn shared_ends_do_not_overlap_even_with_duplicate_keys() {
        assert_eq!(shared_ends_by(&[0, 0], &[0, 0, 0], i32::eq), (2, 0));
        assert_eq!(shared_ends_by(&[0, 1, 0], &[0, 0, 0], i32::eq), (1, 1));
        assert_eq!(shared_ends_by(&[], &[0, 0], i32::eq), (0, 0));
    }

    #[test]
    fn moves_both_directions_and_keeps_stale_targets_in_place() {
        let mut rows = ["a", "b", "c", "d"];
        assert!(move_before(&mut rows, &"a", Some(&"c")));
        assert_eq!(rows, ["b", "a", "c", "d"]);
        assert!(move_before(&mut rows, &"d", Some(&"a")));
        assert_eq!(rows, ["b", "d", "a", "c"]);
        assert!(move_before(&mut rows, &"d", None));
        assert_eq!(rows, ["b", "a", "c", "d"]);
        let order = rows;
        for (id, target) in [
            ("d", None),
            ("a", Some("c")),
            ("a", Some("a")),
            ("missing", None),
            ("a", Some("gone")),
        ] {
            assert!(!move_before(&mut rows, &id, target.as_ref()));
            assert_eq!(rows, order);
        }
    }
}
