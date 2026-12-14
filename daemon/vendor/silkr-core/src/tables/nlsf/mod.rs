//! Multistage NLSF vector quantization codebooks.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

mod cb0_10;
mod cb0_16;
mod cb1_10;
mod cb1_16;

pub(crate) use cb0_10::CB0_10;
pub(crate) use cb0_16::CB0_16;
pub(crate) use cb1_10::CB1_10;
pub(crate) use cb1_16::CB1_16;

/// A multistage codebook with vectors of a fixed LPC order.
pub(crate) struct Codebook<const ORDER: usize> {
    vectors_q15: &'static [i16],
    rates_q5: &'static [i16],
    cdf: &'static [u16],
    min_delta_q15: &'static [i32],
    stages: &'static [StageLayout],
}

impl<const ORDER: usize> Codebook<ORDER> {
    pub(crate) fn stage_count(&self) -> usize {
        self.stages.len()
    }

    /// Returns the minimum spacing for each pair of adjacent frequencies,
    /// including the distances to the ends of the frequency range.
    pub(crate) fn min_delta_q15(&self) -> &'static [i32] {
        self.min_delta_q15
    }

    /// Returns the stage at the given zero-based index.
    pub(crate) fn stage(&self, index: usize) -> Option<Stage<ORDER>> {
        let stage = self.stages.get(index)?;
        let vector_end = stage.vector_start + stage.vector_count;
        let cdf_end = stage.cdf_start + stage.vector_count + 1;
        let (vectors, _) = self.vectors_q15.as_chunks::<ORDER>();
        Some(Stage {
            vectors_q15: &vectors[stage.vector_start..vector_end],
            rates_q5: &self.rates_q5[stage.vector_start..vector_end],
            cdf: &self.cdf[stage.cdf_start..cdf_end],
            middle_index: stage.middle_index,
        })
    }
}

/// The vectors, rate estimates, and probability model for one NLSF stage.
pub(crate) struct Stage<const ORDER: usize> {
    pub(crate) vectors_q15: &'static [[i16; ORDER]],
    pub(crate) rates_q5: &'static [i16],
    pub(crate) cdf: &'static [u16],
    pub(crate) middle_index: usize,
}

struct StageLayout {
    vector_start: usize,
    vector_count: usize,
    cdf_start: usize,
    middle_index: usize,
}

impl StageLayout {
    const fn new(
        vector_start: usize,
        vector_count: usize,
        cdf_start: usize,
        middle_index: usize,
    ) -> Self {
        Self {
            vector_start,
            vector_count,
            cdf_start,
            middle_index,
        }
    }
}
