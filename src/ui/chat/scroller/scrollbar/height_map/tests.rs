use super::*;

fn check(map: &HeightMap, oracle: &[Option<(f64, bool)>]) {
    assert_eq!(map.total_rows(), oracle.len());
    assert_eq!(map.measured_rows(), oracle.iter().flatten().count());
    let mut prefix = 0.;
    for (row, expected) in oracle.iter().enumerate() {
        assert!((map.prefix(row) - prefix).abs() < 0.00001);
        assert_eq!(map.lookup(row), *expected);
        let height = expected.map_or(map.prior, |(height, _)| height);
        assert_eq!(map.estimate(row), Some(height));
        if height > 0. {
            let pixel = prefix + height * 0.37;
            let (target, fraction) = map.target(pixel).unwrap();
            assert_eq!(target, row, "inverse at pixel {pixel}");
            assert!((fraction - 0.37).abs() < 0.00001);
        }
        prefix += height;
    }
    assert!((map.total_height() - prefix).abs() < 0.00001);
    assert!((map.prefix(usize::MAX) - prefix).abs() < 0.00001);
    assert_eq!(map.lookup(oracle.len()), None);
    assert_eq!(map.estimate(oracle.len()), None);
    if !oracle.is_empty() {
        assert_eq!(map.target(prefix), Some((oracle.len(), 0.)));
    }
    let spans: Vec<_> = map.tree.iter().copied().collect();
    assert!(spans.iter().all(|span| span.rows > 0));
    assert!(spans.windows(2).all(|pair| !pair[0].joins(pair[1])));
    assert_eq!(map.span_count(), spans.len());
}

#[test]
fn cold_zero_batch_matches_individual_height_facts_and_inverse() {
    for (rows, prior, excluded) in [
        (0..64, 100., false),
        (32..96, 41.375, false),
        (450..512, 100.125, false),
        (30..80, 56., true),
    ] {
        let base = || {
            let mut map = HeightMap::new(512, prior);
            map.set(170, 38.375);
            map.set(405, 119.25);
            if excluded {
                map.exclude_disk(12..90);
            }
            if rows.start != 0 && !excluded {
                map.set(rows.start - 1, 0.);
            }
            if rows.end < 512 && !excluded {
                map.set(rows.end, 0.);
            }
            map
        };
        let mut expected = base();
        for row in rows.clone().rev() {
            assert!(expected.set_limited(row, 0., DEFAULT_MAX_SPANS, rows.clone()));
        }
        let mut candidate = base();
        assert!(candidate.set_zero_run(rows.clone(), DEFAULT_MAX_SPANS));
        assert_eq!(candidate.revision(), expected.revision());
        assert!(candidate.tree.iter().eq(expected.tree.iter()));
        assert_eq!(candidate.cold_spans(512), expected.cold_spans(512));
        for row in 0..=512 {
            assert_eq!(candidate.lookup(row), expected.lookup(row));
            let pixel = expected.prefix(row);
            assert_eq!(candidate.prefix(row).to_bits(), pixel.to_bits());
            assert_eq!(candidate.target(pixel), expected.target(pixel));
            assert_eq!(
                candidate.target(pixel + 0.125),
                expected.target(pixel + 0.125)
            );
        }
        // Later measurements need not share the fast path's fixed grid.
        // Exercise both sides of the old zero span after subsequent splits.
        for index in 0..24 {
            let row = (index * 89 + rows.start * 13) % 512;
            let height = [0.1, 99.3, 32.25, 0.][index % 4];
            assert_eq!(candidate.set(row, height), expected.set(row, height));
            assert_eq!(candidate.revision(), expected.revision());
            for at in 0..=512 {
                assert_eq!(
                    candidate.prefix(at).to_bits(),
                    expected.prefix(at).to_bits()
                );
            }
        }
    }
}

#[test]
fn cold_zero_batch_does_not_modify_partial_or_unproven_ranges() {
    let mut map = HeightMap::new(120, 100.);
    map.exclude_disk(40..70);
    assert!(!map.set_zero_run(35..50, DEFAULT_MAX_SPANS));
    assert!(!map.set_zero_run(0..20, 3));
    map.set(60, 0.1);
    let revision = map.revision();
    let before = map.cold_spans(120);
    assert!(!map.set_zero_run(0..20, DEFAULT_MAX_SPANS));
    assert_eq!(map.revision(), revision);
    assert_eq!(map.cold_spans(120), before);

    let mut map = HeightMap::new(120, 100.);
    map.merge_cold(
        &[ColdSpan {
            rows: 120,
            pixels: 11_100.,
            kind: 2,
        }],
        120,
        4096,
    );
    assert!(!map.set_zero_run(30..45, DEFAULT_MAX_SPANS));
    assert_eq!(map.estimate(30), Some(92.5));
}

#[test]
fn sparse_updates_match_a_dense_layout_through_rebases_and_invalidations() {
    let mut map = HeightMap::with_limit(64, 100., 4096);
    let mut oracle = vec![None; 64];
    let mut random = 0x8a37_241d_u64;
    for _ in 0..3000 {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        let value = (random >> 24) as usize;
        match value % 5 {
            0 | 1 if !oracle.is_empty() => {
                let row = (value / 5) % oracle.len();
                let height = [0., 1.25, 36., 100., 5000.][(value / 31) % 5];
                let expected = Some((height, true));
                assert_eq!(map.set(row, height), oracle[row] != expected);
                oracle[row] = expected;
            }
            2 => {
                let a = (value / 5) % (oracle.len() + 1);
                let b = (value / 137) % (oracle.len() + 1);
                let range = a.min(b)..a.max(b);
                map.invalidate(range.clone());
                for (_, fresh) in oracle[range].iter_mut().flatten() {
                    *fresh = false;
                }
            }
            3 => {
                let total = value / 5 % 128;
                map.resize(total);
                oracle.resize(total, None);
            }
            _ => {
                let total = value / 5 % 128;
                let prefix = value / 127 % (oracle.len() + 1);
                map.rebase(prefix, total);
                oracle.truncate(prefix.min(total));
                oracle.resize(total, None);
            }
        }
        check(&map, &oracle);
    }
}

#[test]
fn a_gigantic_unknown_history_needs_one_span_and_measuring_does_not_reestimate_neighbors() {
    let total = 1_000_000_000;
    let mut map = HeightMap::new(total, 80.);
    assert_eq!(map.span_count(), 1);
    assert_eq!(map.accounted_bytes(), SPAN_BYTES);
    let before = map.prefix(700_000_000);
    assert!(map.set(20, 50_000.));
    assert_eq!(map.span_count(), 3);
    assert_eq!(map.estimate(19), Some(80.));
    assert_eq!(map.estimate(21), Some(80.));
    assert_eq!(map.prefix(700_000_000) - before, 50_000. - 80.);
    assert_eq!(map.prefix(20), 20. * 80.);
    assert_eq!(map.target(20. * 80. + 25_000.), Some((20, 0.5)));
    map.resize(total + 1000);
    assert_eq!(map.lookup(20), Some((50_000., true)));
    assert_eq!(map.span_count(), 3);
}

#[test]
fn folded_runs_coalesce_and_inverse_skips_zero_height_members() {
    let mut map = HeightMap::new(10_000, 100.);
    for row in 0..10_000 {
        assert!(map.set(row, 0.));
        assert!(map.span_count() <= 2);
    }
    assert_eq!(map.span_count(), 1);
    assert_eq!(map.target(0.), Some((10_000, 0.)));
    assert!(map.set(5000, 40.));
    assert_eq!(map.target(0.), Some((5000, 0.)));
    assert_eq!(map.target(20.), Some((5000, 0.5)));
    assert_eq!(map.target(40.), Some((10_000, 0.)));
    map.invalidate(2000..7000);
    assert_eq!(map.total_height(), 40.);
    assert_eq!(map.lookup(5000), Some((40., false)));
    assert_eq!(map.lookup(1000), Some((0., true)));
}

#[test]
fn admission_does_not_discard_existing_estimates_or_allocate_the_new_fact() {
    let mut map = HeightMap::with_limit(10, 100., 3);
    assert!(map.set(5, 40.));
    assert_eq!(map.span_count(), 3);
    assert!(map.set(6, 40.));
    assert_eq!(map.span_count(), 3);
    let height = map.total_height();
    assert!(!map.set_limited(1, 5000., 3, 0..10));
    assert_eq!(map.lookup(1), None);
    assert_eq!(map.lookup(5), Some((40., true)));
    assert_eq!(map.total_height(), height);
    assert_eq!(map.accounted_bytes(), 3 * SPAN_BYTES);
}

#[test]
fn compaction_retains_extent_and_the_protected_reading_coordinates() {
    let mut map = HeightMap::new(300, 100.);
    for row in 0..300 {
        map.set(row, [0., 35., 5000., 80.][row % 4]);
    }
    let height = map.total_height();
    let prefix: Vec<_> = (120..=160).map(|row| map.prefix(row)).collect();
    let facts: Vec<_> = (120..160).map(|row| map.lookup(row)).collect();
    assert!(map.compact(120..160, 45));
    assert!(map.span_count() <= 42);
    assert_eq!(map.total_height(), height);
    assert_eq!(
        (120..=160).map(|row| map.prefix(row)).collect::<Vec<_>>(),
        prefix
    );
    assert_eq!(
        (120..160).map(|row| map.lookup(row)).collect::<Vec<_>>(),
        facts
    );
    assert_eq!(
        map.lookup(0),
        None,
        "a coarse span is not an exact row fact"
    );
    assert!(map.compact(0..0, 1));
    assert_eq!(map.span_count(), 1);
    assert_eq!(map.total_height(), height);
    let (row, fraction) = map.target(height * 0.37).unwrap();
    let projected = map.prefix(row) + map.estimate(row).unwrap() * fraction;
    assert!((projected - height * 0.37).abs() < 0.000001);
}

#[test]
fn a_bounded_sequential_walk_keeps_cold_aggregate_height_instead_of_forgetting_it() {
    let mut map = HeightMap::with_limit(1000, 100., 32);
    let mut expected = 1000. * 100.;
    for row in 0..1000 {
        let height = [0., 31., 81., 1000.][row % 4];
        expected += height - 100.;
        assert!(map.set_limited(row, height, 32, row.saturating_sub(10)..row + 1));
        assert!(map.span_count() <= 32);
        assert!((map.total_height() - expected).abs() < 0.000001);
        assert_eq!(map.lookup(row), Some((height, true)));
    }
}

#[test]
fn layout_reset_and_revision_rebase_drop_only_the_disallowed_facts() {
    let mut map = HeightMap::new(20, 100.);
    map.set(4, 5000.);
    map.set(10, 40.);
    map.set(19, 20.);
    map.rebase(10, 25);
    assert_eq!(map.lookup(4), Some((5000., true)));
    assert_eq!(map.lookup(10), None);
    assert_eq!(map.lookup(19), None);
    assert_eq!(map.estimate(24), Some(100.));
    let height = map.total_height();
    map.invalidate_all();
    assert_eq!(map.total_height(), height);
    assert_eq!(map.lookup(4), Some((5000., false)));
    map.reset(25, 60.);
    assert_eq!(map.span_count(), 1);
    assert_eq!(map.lookup(4), None);
    assert_eq!(map.total_height(), 25. * 60.);
}

#[test]
fn unchanged_facts_and_freshness_do_not_publish_a_new_revision() {
    let mut map = HeightMap::new(20, 100.);
    let empty = map.revision();
    map.resize(20);
    map.invalidate(0..20);
    map.invalidate_all();
    map.reset(20, 100.);
    assert_eq!(map.revision(), empty);
    assert!(map.set(4, 50.));
    let measured = map.revision();
    assert!(measured > empty);
    assert!(!map.set(4, 50.));
    map.invalidate(5..10);
    assert_eq!(map.revision(), measured);
    map.invalidate(4..5);
    let stale = map.revision();
    assert!(stale > measured);
    map.invalidate(4..5);
    assert_eq!(map.revision(), stale);
}

#[test]
fn warming_a_compacted_pair_preserves_mass_in_either_measurement_order() {
    for order in [[0, 1], [1, 0]] {
        let mut map = HeightMap::new(2, 100.);
        map.set(0, 20.);
        map.set(1, 80.);
        assert!(map.compact(0..0, 1));
        assert_eq!(map.total_height(), 100.);
        assert_eq!(map.estimate(0), Some(50.));
        for row in order {
            assert!(map.set(row, [20., 80.][row]));
            assert_eq!(map.total_height(), 100., "order={order:?}, row={row}");
        }
        assert_eq!(map.prefix(1), 20.);
        assert_eq!(map.target(60.), Some((1, 0.5)));
        assert_eq!(map.measured_rows(), 2);
    }
}

#[test]
fn refining_an_interior_coarse_row_distributes_only_the_retained_remainder() {
    let mut map = HeightMap::new(5, 100.);
    for (row, height) in [10., 20., 40., 50., 80.].into_iter().enumerate() {
        map.set(row, height);
    }
    map.compact(0..0, 1);
    assert!(map.set(2, 40.));
    assert_eq!(map.total_height(), 200.);
    assert_eq!(map.lookup(2), Some((40., true)));
    for row in [0, 1, 3, 4] {
        assert_eq!(map.estimate(row), Some(40.));
        assert_eq!(map.lookup(row), None);
    }
    assert_eq!(map.span_count(), 3);
}

#[test]
fn the_last_approximate_row_and_facts_exceeding_the_aggregate_can_change_extent() {
    let mut map = HeightMap::new(2, 100.);
    map.set(0, 20.);
    map.set(1, 80.);
    map.compact(0..0, 1);
    map.set(0, 20.);
    assert_eq!(map.total_height(), 100.);
    assert_eq!(map.estimate(1), Some(80.));
    map.set(1, 90.);
    assert_eq!(
        map.total_height(),
        110.,
        "a genuine change to the last row is observable"
    );
    map.compact(0..0, 1);
    map.set(0, 150.);
    assert_eq!(
        map.total_height(),
        150.,
        "the new fact exceeds all retained mass"
    );
    assert_eq!(map.estimate(1), Some(0.));
    map.set(1, 90.);
    assert_eq!(map.total_height(), 240.);
}

#[test]
fn window_estimates_match_point_queries_across_span_boundaries() {
    fn check(map: &HeightMap) {
        for start in 0..=map.total_rows() + 1 {
            let expected: Vec<_> = (start..map.total_rows())
                .map(|row| map.estimate(row).unwrap())
                .collect();
            let runs = map.estimate_runs_from(start);
            let actual: Vec<_> = runs
                .flat_map(|(height, rows)| std::iter::repeat_n(height, rows))
                .collect();
            assert_eq!(actual, expected);
        }
    }
    let mut map = HeightMap::new(0, 80.);
    check(&map);
    map.resize(32);
    map.set(3, 0.);
    map.set(4, 0.);
    map.set(7, 140.);
    map.invalidate(7..8);
    map.set(19, 33.);
    map.set(22, 123.);
    check(&map);
    assert!(map.compact(16..32, 3));
    check(&map);
}

#[test]
fn cold_import_coalesces_equal_slices_without_changing_native_or_unknown_rows() {
    let mut map = HeightMap::with_limit(60, 50., 128);
    map.set(4, 30.);
    map.exclude_disk(8..10);
    let cold = [
        ColdSpan {
            rows: 2,
            pixels: 40.,
            kind: 1,
        },
        ColdSpan {
            rows: 3,
            pixels: 60.,
            kind: 1,
        },
        ColdSpan {
            rows: 3,
            pixels: 60.,
            kind: 1,
        },
        ColdSpan {
            rows: 2,
            pixels: 40.,
            kind: 1,
        },
        ColdSpan {
            rows: 5,
            pixels: 50.,
            kind: 2,
        },
    ];
    // A partly restored last record and an in-flight disclosure do not
    // overwrite native rows, or turn imported estimates into fresh facts.
    map.merge_cold_protected(&cold, 12, 128, 4..10);
    assert_eq!(map.span_count(), 6);
    assert_eq!(map.lookup(3), Some((20., false)));
    assert_eq!(map.lookup(4), Some((30., true)));
    assert_eq!(map.lookup(7), Some((20., false)));
    assert_eq!(map.lookup(8), None);
    assert_eq!(map.lookup(10), None); // imported approximation, not a measurement
    assert_eq!(map.estimate(10), Some(10.));
    assert_eq!(map.estimate(12), Some(50.));
    assert_eq!(map.prefix(12), 290.);
    assert_eq!(map.total_height(), 2690.);
    assert_eq!(map.target(290.), Some((12, 0.)));
    assert_eq!(
        map.cold_spans(12)[3],
        ColdSpan {
            rows: 2,
            pixels: 100.,
            kind: 0
        }
    );
}

#[::core::prelude::v1::test]
fn importing_a_short_proven_prefix_retains_the_large_native_suffix() {
    let total = 10_000;
    let mut map = HeightMap::with_limit(total, 40., total + 2);
    for row in 100..total {
        assert!(map.set(row, if row % 2 == 0 { 24. } else { 36. }));
    }
    let anchor = 6001;
    let resident_span = |map: &HeightMap| {
        let (_, _, span) = map.tree.find((), &Row(anchor), Bias::Right);
        std::ptr::from_ref(span.unwrap())
    };
    let before = resident_span(&map);
    let span_count = map.span_count();
    let old_prefix = map.prefix(anchor);
    let old_height = map.total_height();
    let cached = [ColdSpan {
        rows: 50,
        pixels: 50. * 52.,
        kind: 1,
    }];
    map.merge_cold_protected(&cached, 8, total + 2, 5900..6100);
    assert_eq!(map.total_rows(), total);
    assert_eq!(map.lookup(7), Some((52., false)));
    assert_eq!(map.lookup(8), None, "unproven cache rows must stay unknown");
    assert_eq!(map.estimate(8), Some(40.));
    assert_eq!(map.lookup(anchor), Some((36., true)));
    assert_eq!(map.prefix(anchor), old_prefix + 96.);
    assert_eq!(map.total_height(), old_height + 96.);
    assert_eq!(map.span_count(), span_count + 1);
    assert_eq!(resident_span(&map), before, "share the untouched suffix");
}

#[::core::prelude::v1::test]
fn invalidating_an_unmeasured_interval_at_capacity_keeps_native_facts_fresh() {
    let mut map = HeightMap::with_limit(20, 100., 5);
    assert!(map.set(3, 40.));
    assert!(map.set(4, 40.));
    assert!(map.set(10, 60.));
    assert_eq!(map.span_count(), 5);
    assert_eq!(map.invalidation_growth(&(6..9)), None);
    assert_eq!(map.invalidation_growth(&(3..5)), Some(0));
    assert_eq!(map.invalidation_growth(&(4..5)), Some(1));
    let before = map.revision();
    map.invalidate(6..9);
    assert_eq!(map.revision(), before);
    assert_eq!(map.lookup(3), Some((40., true)));
    assert_eq!(map.lookup(10), Some((60., true)));
}

#[::core::prelude::v1::test]
fn an_aligned_invalidation_at_capacity_keeps_unrelated_facts_and_the_span_cap() {
    for (rows, other_fresh) in [(3..5, true), (4..5, false)] {
        let mut map = HeightMap::with_limit(20, 100., 5);
        assert!(map.set(3, 40.));
        assert!(map.set(4, 40.));
        assert!(map.set(10, 60.));
        let total = map.total_height();
        map.invalidate(rows);
        assert_eq!(map.total_height(), total);
        assert!(map.span_count() <= 5);
        assert_eq!(map.lookup(4), Some((40., false)));
        assert_eq!(map.lookup(10), Some((60., other_fresh)));
    }
}

#[::core::prelude::v1::test]
fn cold_export_does_not_reserve_layout_storage_outside_its_prefix() {
    const ROWS: usize = 4096;
    let mut map = HeightMap::with_limit(ROWS, 20., ROWS + 2);
    map.set(0, 0.);
    map.set(2, 14.);
    for row in 16..ROWS {
        map.set(row, if row % 2 == 0 { 22. } else { 31. });
    }
    let prefix = map.cold_spans(6);
    assert_eq!(
        prefix,
        [
            ColdSpan {
                rows: 1,
                pixels: 0.,
                kind: 1
            },
            ColdSpan {
                rows: 1,
                pixels: 20.,
                kind: 0
            },
            ColdSpan {
                rows: 1,
                pixels: 14.,
                kind: 1
            },
            ColdSpan {
                rows: 3,
                pixels: 60.,
                kind: 0
            }
        ]
    );
    assert!(map.span_count() > 4000);
    assert!(
        prefix.capacity() <= 6,
        "retained capacity {}",
        prefix.capacity()
    );
    assert_eq!(map.cold_spans(0).capacity(), 0);
    let complete = map.cold_spans(ROWS + 90);
    assert_eq!(complete.iter().map(|span| span.rows).sum::<usize>(), ROWS);
}

#[::core::prelude::v1::test]
fn fresh_measurement_queries_match_a_row_oracle_at_partial_spans_and_edges() {
    let mut map = HeightMap::new(80, 10.);
    for row in 1..78 {
        map.set(row, 18. + (row / 4 % 3) as f64);
    }
    map.invalidate(9..65);
    map.invalidate(69..76);
    for start in 0..=82 {
        for end in start..=82 {
            let expected = (start..end).any(|row| map.lookup(row).is_some_and(|(_, fresh)| fresh));
            assert_eq!(map.has_measured(&(start..end)), expected, "{start}..{end}");
        }
    }
    let measured = map.measured_rows();
    map.invalidate_all();
    assert!(!map.has_measured(&(0..80)));
    assert_eq!(map.measured_rows(), measured);
}

#[::core::prelude::v1::test]
fn late_cold_cache_leaves_native_and_excluded_rows_and_consumes_their_input() {
    let mut map = HeightMap::with_limit(50_000, 54., 16 * 1024);
    for row in 0..1024 {
        map.set(row, 45.);
    }
    map.exclude_disk(760..900);
    map.invalidate(921..960);
    let mut spans = (0..1023)
        .map(|row| ColdSpan {
            rows: 1,
            pixels: f64::from((row % 37) + 10),
            kind: 1,
        })
        .collect::<Vec<_>>();
    // Break inside the last cold span: its tail must still land behind the
    // native prefix, before the next imported scalar.
    spans.extend([
        ColdSpan {
            rows: 3,
            pixels: 108.,
            kind: 1,
        },
        ColdSpan {
            rows: 1,
            pixels: 71.,
            kind: 1,
        },
    ]);
    map.merge_cold_protected(&spans, 1027, 16 * 1024, 0..1024);
    for row in 0..1024 {
        assert_eq!(map.lookup(row), Some((45., !(921..960).contains(&row))));
    }
    assert!(!map.has_disk_eligible_rows(&(760..900)));
    assert_eq!(map.lookup(1024), Some((36., false)));
    assert_eq!(map.lookup(1025), Some((36., false)));
    assert_eq!(map.lookup(1026), Some((71., false)));
    assert_eq!(map.lookup(1027), None);
}

#[::core::prelude::v1::test]
fn sparse_reinvalidation_preserves_stale_scales_and_only_expires_live_facts() {
    let mut map = HeightMap::with_limit(50_000, 54., 16 * 1024);
    for row in 0..4096 {
        map.set(row, (row % 47) as f64);
    }
    map.invalidate_all();
    for row in [33, 2077, 3000] {
        let value = map.estimate(row).unwrap();
        assert!(map.set(row, value));
    }
    let old_extent = map.total_height();
    let old_spans = map.span_count();
    let revision = map.revision();
    map.invalidate(11..2500);
    assert_eq!(map.span_count(), old_spans);
    assert_eq!(map.total_height(), old_extent);
    assert_eq!(map.revision(), revision + 1);
    for row in 0..4096 {
        assert_eq!(map.lookup(row), Some(((row % 47) as f64, row == 3000)));
    }
    map.invalidate_all();
    assert_eq!(map.lookup(3000), Some(((3000 % 47) as f64, false)));
    assert_eq!(map.total_height(), old_extent);
}

#[::core::prelude::v1::test]
fn a_layout_reset_preserves_disclosure_boundaries_but_not_old_measurements() {
    let mut map = HeightMap::with_limit(50_000, 54., 16 * 1024);
    for row in 0..4096 {
        map.set(row, (row % 47) as f64);
    }
    for rows in [10..17, 2020..2050, 8192..8320] {
        map.exclude_disk(rows);
    }
    map.invalidate(400..1000);
    map.reset(50_017, 32.);
    assert_eq!(map.span_count(), 7);
    assert_eq!(map.total_height(), 50_017. * 32.);
    for row in [0, 10, 800, 2049, 4095, 8192, 8320, 50_016] {
        assert_eq!(map.lookup(row), None);
        assert_eq!(map.estimate(row), Some(32.));
    }
    assert!(!map.has_disk_eligible_rows(&(10..17)));
    assert!(!map.has_disk_eligible_rows(&(2020..2050)));
    assert!(!map.has_disk_eligible_rows(&(8192..8320)));
    assert!(map.has_disk_eligible_rows(&(8191..8193)));
    assert!(map.has_disk_eligible_rows(&(50_000..50_017)));
}

#[::core::prelude::v1::test]
fn pressure_compaction_keeps_disk_policy_and_extent_without_losing_protected_facts() {
    for excluded in [false, true] {
        let mut map = HeightMap::with_limit(50_000, 54., 16 * 1024);
        for row in 0..4096 {
            map.set(row, (row % 47) as f64);
        }
        if excluded {
            map.exclude_disk(1009..1017);
        }
        let original_height = map.total_height();
        let before = map.prefix(2048);
        assert!(map.compact(2048..2050, 4));
        assert_eq!(map.total_height(), original_height);
        assert_eq!(map.prefix(2048), before);
        assert_eq!(map.lookup(2048), Some(((2048 % 47) as f64, true)));
        assert_eq!(map.has_disk_eligible_rows(&(0..2048)), !excluded);
        assert!(map.has_disk_eligible_rows(&(2047..2049)));
        assert!(!map.has_disk_eligible_rows(&(50_000..50_001)));
        if excluded {
            assert!(!map.has_disk_eligible_rows(&(2047..2048)));
        }
    }
}

#[::core::prelude::v1::test]
fn cold_merge_preflight_respects_exclusive_prefix_and_disclosures() {
    let protected = 4_096;
    let mut map = HeightMap::new(0, 54.);
    let spans = (0..protected).map(|i| Span {
        rows: 1,
        pixels: 20. + i as f64,
        kind: if i % 2 == 0 {
            Kind::Measured
        } else {
            Kind::Stale
        },
        persistent: true,
    });
    let excluded = Span {
        rows: 3,
        pixels: 162.,
        kind: Kind::Unknown,
        persistent: false,
    };
    let eligible = Span {
        rows: 7,
        pixels: 378.,
        kind: Kind::Unknown,
        persistent: true,
    };
    map.tree = SumTree::from_iter(spans.chain([excluded, eligible]), ());
    assert!(!map.can_merge_cold_prefix(0));
    assert!(!map.can_merge_cold_prefix(protected + 3));
    assert!(map.can_merge_cold_prefix(protected + 4));
    assert!(map.can_merge_cold_prefix(usize::MAX));

    map.exclude_disk(protected + 3..protected + 10);
    assert!(!map.can_merge_cold_prefix(usize::MAX));
}

#[::core::prelude::v1::test]
fn cold_export_prefix_matches_persistent_non_unknown_wire_spans() {
    let mut map = HeightMap::new(100, 54.);
    map.set(10, 40.);
    map.set(19, 0.);
    map.invalidate(19..20);
    map.exclude_disk(10..11);
    for prefix in [0, 10, 11, 19, 20, 100, usize::MAX] {
        assert_eq!(
            map.has_cold_export(prefix),
            map.cold_spans(prefix).iter().any(|span| span.kind != 0),
        );
    }
    assert!(!map.has_cold_export(19));
    assert!(map.has_cold_export(20));
    let mut coarse = HeightMap::new(100, 54.);
    coarse.set(30, 65.);
    coarse.compact(0..0, 1);
    assert!(coarse.has_cold_export(100));
}

#[test]
fn observation_runs_match_scalar_lookup_across_zero_and_stale_spans() {
    let mut map = HeightMap::new(0, 44.);
    map.tree = SumTree::from_iter(
        (0..1400).map(|i| {
            let rows = 1 + (i % 7);
            let height = [0., 24.5, 262.25, 41.][i % 4];
            let kind = [
                Kind::Unknown,
                Kind::Measured,
                Kind::Measured,
                Kind::Stale,
                Kind::Approx,
            ][i % 5];
            Span {
                rows,
                pixels: height * rows as f64,
                kind,
                persistent: i % 3 != 0,
            }
        }),
        (),
    );
    let total = map.total_rows();
    let mut matches = map.fresh_matches();
    let mut random = 0x99e21198_u64;
    let shuffled = (0..20_000).map(|_| {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        (random >> 16) as usize % (total + 9)
    });
    for row in (0..total)
        .chain((0..total).rev())
        .chain(shuffled)
        .chain([usize::MAX, 0])
    {
        for height in [0., 24.5, 262.25, 41., f64::NAN] {
            assert_eq!(
                matches(row, height),
                map.lookup(row) == Some((height, true))
            );
        }
    }
}
