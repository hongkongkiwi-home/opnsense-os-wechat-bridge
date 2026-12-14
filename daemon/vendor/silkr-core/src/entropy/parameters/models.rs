use crate::InternalSampleRate;
use crate::codec::{
    define::{MAX_LPC_ORDER, MIN_LPC_ORDER},
    params::SignalType,
};
use crate::tables::{gain, nlsf, pitch_lag, type_offset};

use super::{RangeDecoder, RangeEncoder, RangeError};

pub(super) struct Model(pub(super) &'static [u16], pub(super) usize);

impl Model {
    pub(super) fn encode(
        &self,
        coder: &mut RangeEncoder<'_>,
        index: usize,
    ) -> Result<(), RangeError> {
        coder.encode(index, self.0)
    }

    pub(super) fn decode(&self, coder: &mut RangeDecoder<'_>) -> Result<usize, RangeError> {
        coder.decode(self.0, self.1)
    }
}

pub(super) fn type_model(previous: Option<usize>) -> Model {
    let cdf = previous.map_or(&type_offset::TYPE_OFFSET_CDF, |index| {
        &type_offset::TYPE_OFFSET_JOINT_CDF[index]
    });
    Model(cdf, type_offset::TYPE_OFFSET_CDF_OFFSET as usize)
}

pub(super) fn gain_model(signal: SignalType, independent: bool) -> Model {
    if independent {
        Model(
            &gain::GAIN_CDF[signal as usize],
            gain::GAIN_CDF_OFFSET as usize,
        )
    } else {
        Model(&gain::DELTA_GAIN_CDF, gain::DELTA_GAIN_CDF_OFFSET as usize)
    }
}

pub(super) fn nlsf_model(
    rate: InternalSampleRate,
    signal: SignalType,
    stage: usize,
) -> Option<Model> {
    fn model<const ORDER: usize>(book: &nlsf::Codebook<ORDER>, index: usize) -> Option<Model> {
        book.stage(index)
            .map(|stage| Model(stage.cdf, stage.middle_index))
    }

    if rate == InternalSampleRate::Hz8000 {
        let books: [&nlsf::Codebook<MIN_LPC_ORDER>; 2] = [&nlsf::CB0_10, &nlsf::CB1_10];
        model(books[signal as usize], stage)
    } else {
        let books: [&nlsf::Codebook<MAX_LPC_ORDER>; 2] = [&nlsf::CB0_16, &nlsf::CB1_16];
        model(books[signal as usize], stage)
    }
}

pub(super) fn lag_model(rate: InternalSampleRate) -> Model {
    use pitch_lag::*;
    match rate {
        InternalSampleRate::Hz8000 => Model(&PITCH_LAG_NB_CDF, PITCH_LAG_NB_CDF_OFFSET as usize),
        InternalSampleRate::Hz12000 => Model(&PITCH_LAG_MB_CDF, PITCH_LAG_MB_CDF_OFFSET as usize),
        InternalSampleRate::Hz16000 => Model(&PITCH_LAG_WB_CDF, PITCH_LAG_WB_CDF_OFFSET as usize),
        InternalSampleRate::Hz24000 => Model(&PITCH_LAG_SWB_CDF, PITCH_LAG_SWB_CDF_OFFSET as usize),
    }
}

pub(super) fn pitch_contour_model(rate: InternalSampleRate) -> Model {
    use pitch_lag::*;
    if rate == InternalSampleRate::Hz8000 {
        Model(&PITCH_CONTOUR_NB_CDF, PITCH_CONTOUR_NB_CDF_OFFSET as usize)
    } else {
        Model(&PITCH_CONTOUR_CDF, PITCH_CONTOUR_CDF_OFFSET as usize)
    }
}
