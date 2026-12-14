// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use super::{filters, rom, state::MAX_BATCH};
use crate::fixed::{rshift_round32, sat16, smlawb, sub32};

pub(super) const FRACTIONAL_ORDER: usize = 6;

fn lq_pair(state: &mut [i32; 2], sample: i16) -> [i16; 2] {
    let input_q10 = i32::from(sample) << 10;
    let even = filters::allpass(&mut state[0], input_q10, rom::UP2_LQ_EVEN);
    let odd = filters::allpass(&mut state[1], input_q10, rom::UP2_LQ_ODD);
    [
        sat16(rshift_round32(even, 10)),
        sat16(rshift_round32(odd, 10)),
    ]
}

pub(super) fn up2(state: &mut [i32; 2], output: &mut [i16], input: &[i16]) {
    let (pairs, _) = output.as_chunks_mut::<2>();
    for (&sample, pair) in input.iter().zip(pairs) {
        *pair = lq_pair(state, sample);
    }
}

pub(super) fn up4(state: &mut [i32; 2], output: &mut [i16], input: &[i16]) {
    let (groups, _) = output.as_chunks_mut::<4>();
    for (&sample, group) in input.iter().zip(groups) {
        let [even, odd] = lq_pair(state, sample);
        *group = [even, even, odd, odd];
    }
}

pub(super) fn up2_hq(state: &mut [i32; 6], output: &mut [i16], input: &[i16]) {
    let [even0, even1, odd0, odd1, notch0, notch1] = state;
    let [b0, b1, a, gain] = rom::UP2_HQ_NOTCH.map(i32::from);
    let (pairs, _) = output.as_chunks_mut::<2>();
    for (&sample, pair) in input.iter().zip(pairs) {
        let input_q10 = i32::from(sample) << 10;
        let even = filters::allpass(even0, input_q10, rom::UP2_HQ_EVEN[0]);
        let even = filters::allpass(even1, even, rom::UP2_HQ_EVEN[1]);
        let even = smlawb(smlawb(even, *notch1, a), *notch0, b1);
        let filtered = smlawb(even, *notch0, b0);
        *notch1 = sub32(even, *notch1);
        pair[0] = sat16(smlawb(256, filtered, gain) >> 9);

        let odd = filters::allpass(odd0, input_q10, rom::UP2_HQ_ODD[0]);
        let odd = filters::allpass(odd1, odd, rom::UP2_HQ_ODD[1]);
        let odd = smlawb(smlawb(odd, *notch0, a), *notch1, b1);
        let filtered = smlawb(odd, *notch1, b0);
        *notch0 = sub32(odd, *notch0);
        pair[1] = sat16(smlawb(256, filtered, gain) >> 9);
    }
}

#[derive(Clone, Copy)]
pub(super) enum Iir {
    Up2,
    Up2Hq,
    Arma4(&'static [i16; 7]),
}

impl Iir {
    pub(super) fn input_shift(self) -> u32 {
        match self {
            Self::Up2 | Self::Up2Hq => 1,
            Self::Arma4(_) => 0,
        }
    }

    pub(super) fn interpolate(
        self,
        state: &mut [i32; 6],
        history: &mut [i16; FRACTIONAL_ORDER],
        output: &mut [i16],
        input: &[i16],
        batch_size: usize,
        step_q16: usize,
    ) {
        let mut filtered = [0; 2 * MAX_BATCH + FRACTIONAL_ORDER];
        filtered[..FRACTIONAL_ORDER].copy_from_slice(history);
        let mut output = output.iter_mut();
        for chunk in input.chunks(batch_size) {
            let len = chunk.len() << self.input_shift();
            let tail = &mut filtered[FRACTIONAL_ORDER..FRACTIONAL_ORDER + len];
            match self {
                Self::Up2 => {
                    let mut pair_state = [state[0], state[1]];
                    up2(&mut pair_state, tail, chunk);
                    state[..2].copy_from_slice(&pair_state);
                }
                Self::Up2Hq => up2_hq(state, tail, chunk),
                Self::Arma4(coefficients) => {
                    let mut arma_state = [state[0], state[1], state[2], state[3]];
                    filters::arma4(&mut arma_state, tail, chunk, coefficients);
                    state[..4].copy_from_slice(&arma_state);
                }
            }
            for (index_q16, slot) in (0..(len << 16)).step_by(step_q16).zip(&mut output) {
                let phase = ((index_q16 & 0xffff) * rom::FRACTIONAL.len()) >> 16;
                let start = index_q16 >> 16;
                *slot = filters::fractional_fir(
                    &filtered[start..start + FRACTIONAL_ORDER],
                    &rom::FRACTIONAL[phase],
                    &rom::FRACTIONAL[rom::FRACTIONAL.len() - 1 - phase],
                );
            }
            filtered.copy_within(len..len + FRACTIONAL_ORDER, 0);
        }
        history.copy_from_slice(&filtered[..FRACTIONAL_ORDER]);
    }
}
