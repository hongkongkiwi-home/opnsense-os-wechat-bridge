//! Fixed-point arithmetic from `SKP_Silk_SigProc_FIX.h` and `SKP_Silk_macros.h`.
//!
//! These helpers are used by the codec ports. Explicit wrapping models the
//! SDK's two's-complement arithmetic in both debug and release builds.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

mod multiply;
mod shift;

pub(crate) use multiply::*;
pub(crate) use shift::*;

#[inline(always)]
pub(crate) fn add32(a: i32, b: i32) -> i32 {
    a.wrapping_add(b)
}

#[inline(always)]
pub(crate) fn sub32(a: i32, b: i32) -> i32 {
    a.wrapping_sub(b)
}

/// Divides toward zero. The quotient of `i32::MIN` and `-1` wraps to `i32::MIN`.
#[inline(always)]
pub(crate) fn div32(a: i32, b: core::num::NonZeroI32) -> i32 {
    a.wrapping_div(b.get())
}

#[inline(always)]
pub(crate) fn sat16(a: i32) -> i16 {
    a.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

#[inline(always)]
pub(crate) fn sat32(a: i64) -> i32 {
    a.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

#[inline(always)]
pub(crate) fn add_sat32(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}

#[inline(always)]
pub(crate) fn sub_sat32(a: i32, b: i32) -> i32 {
    a.saturating_sub(b)
}

/// Adds nonnegative inputs with saturation, using the SDK's sign-bit test.
#[inline(always)]
pub(crate) fn add_pos_sat32(a: i32, b: i32) -> i32 {
    let sum = a.wrapping_add(b);
    if sum < 0 { i32::MAX } else { sum }
}

/// Clamps to an inclusive interval whose two endpoints may be in either order.
#[inline(always)]
pub(crate) fn limit32(a: i32, bound1: i32, bound2: i32) -> i32 {
    a.clamp(bound1.min(bound2), bound1.max(bound2))
}

/// Returns the absolute value with the SDK's wraparound at `i32::MIN`.
#[inline(always)]
pub(crate) fn abs32(a: i32) -> i32 {
    a.wrapping_abs()
}

#[inline(always)]
pub(crate) fn clz16(a: i16) -> i32 {
    a.leading_zeros() as i32
}

#[inline(always)]
pub(crate) fn clz32(a: i32) -> i32 {
    a.leading_zeros() as i32
}

#[inline(always)]
pub(crate) fn clz64(a: i64) -> i32 {
    a.leading_zeros() as i32
}

/// Advances the SDK's pseudorandom generator by one step.
#[inline(always)]
pub(crate) fn rand32(seed: i32) -> i32 {
    mla32(907_633_515, seed, 196_314_165)
}

/// Converts an SDK constant with 0–62 fractional bits and an in-range result.
#[inline(always)]
pub(crate) const fn fix_const(value: f64, fractional_bits: u32) -> i32 {
    (value * (1_i64.wrapping_shl(fractional_bits) as f64) + 0.5) as i32
}
