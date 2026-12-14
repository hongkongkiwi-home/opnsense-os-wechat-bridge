//! Schur recursion and reflection-to-prediction step-up conversion.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::MAX_LPC_ORDER;
use crate::dsp::math::divide_q;
use crate::fixed::{add32, lshift32, rshift_round32, sat16, smlawb, smlaww, smmul};

pub(crate) fn schur(correlations: &[i32], reflections_q15: &mut [i16]) -> i32 {
    let order = reflections_q15.len();
    let mut work = schur_input(correlations, order);
    let headroom = correlations[0].leading_zeros();
    for pair in &mut work[..=order] {
        let value = if headroom < 2 {
            pair[0] >> 1
        } else {
            lshift32(pair[0], headroom - 2)
        };
        *pair = [value; 2];
    }

    for (stage, reflection) in reflections_q15.iter_mut().enumerate() {
        let denominator = (work[0][1] >> 15).max(1);
        *reflection = sat16((work[stage + 1][0] / denominator).wrapping_neg());
        update_schur(&mut work[..=order], stage, |value, other| {
            smlawb(value, lshift32(other, 1), i32::from(*reflection))
        });
    }
    work[0][1]
}

/// Uses high-word products to derive Q16 reflections from conditioned correlations.
pub(crate) fn schur64(correlations: &[i32], reflections_q16: &mut [i32]) -> Option<i32> {
    let order = reflections_q16.len();
    let mut work = schur_input(correlations, order);
    if work[0][1] <= 0 {
        reflections_q16.fill(0);
        return Some(0);
    }

    for (stage, reflection) in reflections_q16.iter_mut().enumerate() {
        let denominator = work[0][1];
        let numerator = work[stage + 1][0].wrapping_neg();
        if denominator == 0 || denominator == i32::MIN || numerator == i32::MIN {
            return None;
        }
        let reflection_q31 = divide_q(numerator, denominator, 31);
        *reflection = rshift_round32(reflection_q31, 15);
        update_schur(&mut work[..=order], stage, |value, other| {
            add32(value, smmul(lshift32(other, 1), reflection_q31))
        });
    }
    Some(work[0][1])
}

fn schur_input(correlations: &[i32], order: usize) -> [[i32; 2]; MAX_LPC_ORDER + 1] {
    assert!(order <= MAX_LPC_ORDER && correlations.len() == order + 1);
    let mut work = [[0; 2]; MAX_LPC_ORDER + 1];
    for (pair, &correlation) in work.iter_mut().zip(correlations) {
        *pair = [correlation; 2];
    }
    work
}

fn update_schur(work: &mut [[i32; 2]], stage: usize, update: impl Fn(i32, i32) -> i32) {
    for backward in 0..work.len() - stage - 1 {
        let forward = backward + stage + 1;
        let first = work[forward][0];
        let second = work[backward][1];
        work[forward][0] = update(first, second);
        work[backward][1] = update(second, first);
    }
}

pub(crate) fn k2a(reflections_q15: &[i16], prediction_q24: &mut [i32]) {
    step_up(reflections_q15, prediction_q24, 9, |value, other, rc| {
        smlawb(value, lshift32(other, 1), rc)
    });
}

pub(crate) fn k2a_q16(reflections_q16: &[i32], prediction_q24: &mut [i32]) {
    step_up(reflections_q16, prediction_q24, 8, smlaww);
}

fn step_up<T: Copy + Into<i32>>(
    reflections: &[T],
    prediction: &mut [i32],
    shift: u32,
    update: impl Fn(i32, i32, i32) -> i32,
) {
    assert_eq!(reflections.len(), prediction.len());
    assert!(prediction.len() <= MAX_LPC_ORDER);
    let mut previous = [0; MAX_LPC_ORDER];
    for (stage, &reflection) in reflections.iter().enumerate() {
        let reflection = reflection.into();
        previous[..stage].copy_from_slice(&prediction[..stage]);
        for (coefficient, &other) in prediction[..stage]
            .iter_mut()
            .zip(previous[..stage].iter().rev())
        {
            *coefficient = update(*coefficient, other, reflection);
        }
        prediction[stage] = lshift32(reflection, shift).wrapping_neg();
    }
}
