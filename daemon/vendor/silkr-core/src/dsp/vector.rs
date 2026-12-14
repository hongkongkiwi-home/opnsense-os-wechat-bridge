//! Vector energy, dot products, and scaling.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::fixed::{add_rshift_u32, smlabb, smlalbb, smulbb, smull, smulwb};

/// Returns the accumulated energy and its right shift.
pub(crate) fn sum_sqr_shift(input: &[i16]) -> (i32, u32) {
    let mut energy = 0;
    let mut shift = 0;
    // The SDK peels a halfword before loading word-aligned pairs. Pairing
    // determines where contributions are rounded after the first overflow.
    let input = match input.split_first() {
        Some((&first, rest)) if input.as_ptr().addr() & 2 != 0 => {
            energy = square(first);
            rest
        }
        _ => input,
    };

    let (pairs, tail) = input.as_chunks::<2>();
    for &[first, second] in pairs {
        let pair_energy = square(first).wrapping_add(square(second));
        energy = add_rshift_u32(energy, pair_energy, shift);
        if (energy as i32) < 0 {
            energy >>= 2;
            shift += 2;
        }
    }
    if let &[last] = tail {
        energy = add_rshift_u32(energy, square(last), shift);
    }
    if energy >= 1 << 30 {
        energy >>= 2;
        shift += 2;
    }
    (energy as i32, shift)
}

fn square(sample: i16) -> u32 {
    smulbb(i32::from(sample), i32::from(sample)) as u32
}

pub(crate) fn inner_prod_aligned(left: &[i16], right: &[i16]) -> i32 {
    assert_eq!(left.len(), right.len());
    left.iter().zip(right).fold(0, |sum, (&left, &right)| {
        smlabb(sum, i32::from(left), i32::from(right))
    })
}

pub(crate) fn inner_prod16_aligned_64(left: &[i16], right: &[i16]) -> i64 {
    assert_eq!(left.len(), right.len());
    left.iter()
        .zip(right)
        .fold(0, |sum, (&left, &right)| smlalbb(sum, left, right))
}

pub(crate) fn array_maxabs(input: &[i16]) -> i16 {
    input
        .iter()
        .map(|sample| sample.saturating_abs())
        .max()
        .unwrap_or(0)
}

pub(crate) fn scale_copy_vector16(output: &mut [i16], input: &[i16], gain_q16: i32) {
    assert_eq!(output.len(), input.len());
    for (output, &input) in output.iter_mut().zip(input) {
        *output = smulwb(gain_q16, i32::from(input)) as i16;
    }
}

pub(crate) fn scale_vector32_q26_lshift_18(data: &mut [i32], gain_q26: i32) {
    for sample in data {
        *sample = (smull(*sample, gain_q26) >> 8) as i32;
    }
}
