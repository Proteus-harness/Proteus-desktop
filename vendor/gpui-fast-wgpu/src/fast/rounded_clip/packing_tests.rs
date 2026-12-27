use super::{Clip, ClipSets};

fn pack_clip_sets(sets: &[Vec<Clip>], alignment: u32) -> (Vec<Clip>, Vec<u32>) {
    let mut packed = ClipSets::default();
    for clips in sets {
        packed.push(clips);
    }
    let mut flags = Vec::new();
    packed.pack_flags(alignment, &mut flags);
    (packed.clips, flags)
}

fn clip(index: usize) -> Clip {
    let base = index as f32;
    Clip {
        bounds: [base + 0.25, -base - 0.5, base + 17., base + 23.],
        horizontal: [1., 3., 5., 7.],
        vertical: [2., 4., 6., 8.],
    }
}

/// Previous production packing, including its temporary Vec per flags row.
fn previous_pack(sets: &[Vec<Clip>], alignment: u32) -> (Vec<Clip>, Vec<u32>) {
    let mut all = Vec::new();
    let mut flags = vec![0u32; (alignment / 4) as usize];
    for clips in sets {
        let start = all.len() as u32;
        all.extend_from_slice(clips);
        let mut row = vec![0u32; (alignment / 4) as usize];
        row[0] = clips.len() as u32;
        row[1] = start;
        flags.extend(row);
    }
    (all, flags)
}

#[test]
fn packed_clip_bytes_match_the_previous_layout() {
    for alignment in [16, 32, 64, 128, 256, 512, 1024] {
        for count in [0, 1, 8, 64, 512] {
            for mixed in [false, true] {
                let sets: Vec<_> = (0..count)
                    .map(|index| {
                        // Empty and deeper sets still consume one flags row;
                        // they must not shift subsequent dynamic offsets.
                        let depth = if mixed { index % 9 } else { 1 };
                        (0..depth).map(|level| clip(index * 9 + level)).collect()
                    })
                    .collect();
                let (previous_clips, previous_flags) = previous_pack(&sets, alignment);
                let (clips, flags) = pack_clip_sets(&sets, alignment);
                assert_eq!(
                    bytemuck::cast_slice::<Clip, u8>(&clips),
                    bytemuck::cast_slice::<Clip, u8>(&previous_clips)
                );
                assert_eq!(
                    bytemuck::cast_slice::<u32, u8>(&flags),
                    bytemuck::cast_slice::<u32, u8>(&previous_flags)
                );

                // Independent protocol oracle: shader sees vec4<u32> at
                // (set + 1) * alignment; only count/start are nonzero.
                let row_words = (alignment / 4) as usize;
                assert_eq!(flags.len(), (sets.len() + 1) * row_words);
                assert!(flags[..row_words].iter().all(|word| *word == 0));
                let mut start = 0;
                for (index, set) in sets.iter().enumerate() {
                    let row = &flags[(index + 1) * row_words..(index + 2) * row_words];
                    assert_eq!(row[0], set.len() as u32);
                    assert_eq!(row[1], start);
                    assert!(row[2..].iter().all(|word| *word == 0));
                    start += set.len() as u32;
                }
                assert_eq!(clips.len(), start as usize);
            }
        }
    }
}

#[test]
fn packing_preserves_float_bits_and_empty_set_offsets() {
    let special = Clip {
        bounds: [
            f32::from_bits(0x7fc01234),
            -0.,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ],
        horizontal: [f32::MIN_POSITIVE, f32::from_bits(1), -1., 1.],
        vertical: [0., 0.5, 100., -100.],
    };
    let sets = [
        vec![],
        vec![special],
        vec![],
        vec![clip(5), special],
        vec![],
    ];
    let (clips, flags) = pack_clip_sets(&sets, 256);
    let expected = [special, clip(5), special];
    assert_eq!(
        bytemuck::cast_slice::<Clip, u8>(&clips),
        bytemuck::cast_slice::<Clip, u8>(&expected)
    );
    for (index, (count, start)) in [(0, 0), (1, 0), (0, 1), (2, 1), (0, 3)]
        .into_iter()
        .enumerate()
    {
        let row = &flags[(index + 1) * 64..(index + 2) * 64];
        assert_eq!(row[..2], [count, start]);
        assert!(row[2..].iter().all(|word| *word == 0));
    }
}
