//! Half-sine tapers for LPC analysis.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::UNITY_Q16;
use crate::fixed::smulwb;

const FREQUENCIES_Q16: [i32; 27] = [
    12111, 9804, 8235, 7100, 6239, 5565, 5022, 4575, 4202, 3885, 3612, 3375, 3167, 2984, 2820,
    2674, 2542, 2422, 2313, 2214, 2123, 2038, 1961, 1889, 1822, 1760, 1702,
];

#[derive(Clone, Copy)]
pub(crate) enum Slope {
    Rising,
    Falling,
}

pub(crate) fn apply(output: &mut [i16], input: &[i16], slope: Slope) {
    let length = input.len();
    assert_eq!(output.len(), length);
    assert!((16..=120).contains(&length) && length.is_multiple_of(4));
    let frequency = FREQUENCIES_Q16[length / 4 - 4];
    let cosine = smulwb(frequency, -frequency);
    let (mut first, mut second) = match slope {
        Slope::Rising => (0, frequency + (length as i32 >> 3)),
        Slope::Falling => (UNITY_Q16, UNITY_Q16 + (cosine >> 1) + (length as i32 >> 4)),
    };
    for (source, windowed) in input
        .as_chunks::<4>()
        .0
        .iter()
        .zip(output.as_chunks_mut::<4>().0)
    {
        windowed[0] = smulwb((first + second) >> 1, i32::from(source[0])) as i16;
        windowed[1] = smulwb(second, i32::from(source[1])) as i16;
        first = (smulwb(second, cosine) + 2 * second - first + 1).min(UNITY_Q16);
        windowed[2] = smulwb((first + second) >> 1, i32::from(source[2])) as i16;
        windowed[3] = smulwb(first, i32::from(source[3])) as i16;
        second = (smulwb(first, cosine) + 2 * first - second).min(UNITY_Q16);
    }
}
