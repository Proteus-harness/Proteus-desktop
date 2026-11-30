//! Ordering by identity, independent of widget geometry and persistence.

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

#[cfg(test)]
mod tests {
    use super::move_before;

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
