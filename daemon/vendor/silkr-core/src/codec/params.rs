//! Quantized frame parameters and bitstream enums
//! (from `SKP_Silk_structs.h` and `SKP_Silk_define.h`).

use crate::InternalSampleRate;

use super::define::{NB_SUBFR, NLSF_MSVQ_MAX_CB_STAGES};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum SignalType {
    #[default]
    Voiced = 0,
    Unvoiced = 1,
}

impl SignalType {
    pub(crate) fn type_offset(self, quant_offset: bool) -> usize {
        2 * self as usize + usize::from(quant_offset)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum FrameTermination {
    Last = 0,
    More = 1,
    LbrrPrevious = 2,
    LbrrTwoBack = 3,
}

impl FrameTermination {
    pub(crate) fn fec_delay(self) -> Option<usize> {
        match self {
            Self::Last | Self::More => None,
            Self::LbrrPrevious => Some(1),
            Self::LbrrTwoBack => Some(2),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VoicedParameters {
    pub(crate) lag_index: usize,
    pub(crate) contour_index: usize,
    pub(crate) periodicity_index: usize,
    pub(crate) ltp_indices: [usize; NB_SUBFR],
    pub(crate) ltp_scale_index: usize,
}

/// Quantized frame parameters in bitstream form, before signal reconstruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EncodeParameters {
    pub(crate) quant_offset: bool,
    pub(crate) gain_indices: [usize; NB_SUBFR],
    /// Unused slots past the selected codebook's stage count are ignored.
    pub(crate) nlsf_indices: [usize; NLSF_MSVQ_MAX_CB_STAGES],
    pub(crate) nlsf_interp_q2: usize,
    pub(crate) voiced: Option<VoicedParameters>,
    pub(crate) seed: usize,
    pub(crate) vad: bool,
}

impl EncodeParameters {
    pub(crate) const fn signal_type(&self) -> SignalType {
        if self.voiced.is_some() {
            SignalType::Voiced
        } else {
            SignalType::Unvoiced
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DecodeParameters {
    pub(crate) rate: InternalSampleRate,
    pub(crate) indices: EncodeParameters,
    pub(crate) rate_level: usize,
    pub(crate) termination: FrameTermination,
    /// Bytes following the arithmetic prefix consumed so far, including any LBRR payload.
    pub(crate) bytes_left: usize,
}
