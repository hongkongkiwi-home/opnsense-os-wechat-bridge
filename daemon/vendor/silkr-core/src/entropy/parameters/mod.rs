//! Frame parameter coding and the packet's conditional probability context.

// Derived from SKP_Silk_encode_parameters.c and SKP_Silk_decode_parameters.c.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

mod models;

use crate::InternalSampleRate;
use crate::codec::{
    define::{LTP_ORDER, MAX_FRAME_LENGTH, MAX_FRAMES_PER_PACKET, NB_SUBFR, frame_length},
    params::{DecodeParameters, EncodeParameters, FrameTermination, SignalType, VoicedParameters},
};
use crate::tables::{entropy as tables_entropy, ltp};

use super::{
    pulses,
    range::{RangeDecoder, RangeEncoder, RangeError},
};
use models::{Model, gain_model, lag_model, nlsf_model, pitch_contour_model, type_model};

#[derive(Default)]
struct History {
    previous_type_offset: Option<usize>,
    frames: usize,
    ended: bool,
}

impl History {
    fn can_code(&self) -> bool {
        !self.ended && self.frames < MAX_FRAMES_PER_PACKET
    }

    fn advance(&mut self, type_offset: usize, termination: FrameTermination) {
        self.previous_type_offset = Some(type_offset);
        self.frames += 1;
        self.ended = termination != FrameTermination::More;
    }
}

pub(crate) struct ParameterEncoder<'a> {
    coder: RangeEncoder<'a>,
    rate: InternalSampleRate,
    history: History,
}

impl<'a> ParameterEncoder<'a> {
    pub(crate) fn new(rate: InternalSampleRate, payload: &'a mut [u8]) -> Self {
        Self {
            coder: RangeEncoder::new(payload),
            rate,
            history: History::default(),
        }
    }

    pub(crate) fn encode_frame(
        &mut self,
        params: &EncodeParameters,
        excitation: &[i8],
        termination: FrameTermination,
    ) -> Result<(), RangeError> {
        self.encode_frame_with_suffix(params, excitation, termination, 0)
            .map(|_| ())
    }

    /// If the suffix cannot fit, encode Last and return the original main length
    /// so channel feedback can still match the SDK on subsequent packets.
    pub(crate) fn encode_frame_with_suffix(
        &mut self,
        params: &EncodeParameters,
        excitation: &[i8],
        mut termination: FrameTermination,
        suffix_bytes: usize,
    ) -> Result<Option<usize>, RangeError> {
        if !self.history.can_code()
            || (termination == FrameTermination::More
                && self.history.frames + 1 == MAX_FRAMES_PER_PACKET)
        {
            return Err(RangeError::DecoderCheckFailed);
        }
        if excitation.len() != frame_length(self.rate) {
            return Err(RangeError::CdfOutOfRange);
        }
        let coder = &mut self.coder;
        let previous = self.history.previous_type_offset;
        if previous.is_none() {
            let rate = tables_entropy::SAMPLING_RATES_KHZ
                .iter()
                .position(|&khz| khz as u32 * 1000 == self.rate.hz())
                .ok_or(RangeError::IllegalSamplingRate)?;
            coder.encode(rate, &tables_entropy::SAMPLING_RATES_CDF)?;
        }

        let signal = params.signal_type();
        let type_offset = signal.type_offset(params.quant_offset);
        type_model(previous).encode(coder, type_offset)?;
        for (subframe, &index) in params.gain_indices.iter().enumerate() {
            gain_model(signal, subframe == 0 && previous.is_none()).encode(coder, index)?;
        }
        for (stage, &index) in params.nlsf_indices.iter().enumerate() {
            let Some(model) = nlsf_model(self.rate, signal, stage) else {
                break;
            };
            model.encode(coder, index)?;
        }
        coder.encode(
            params.nlsf_interp_q2,
            &tables_entropy::NLSF_INTERPOLATION_FACTOR_CDF,
        )?;
        if let Some(voiced) = params.voiced {
            lag_model(self.rate).encode(coder, voiced.lag_index)?;
            pitch_contour_model(self.rate).encode(coder, voiced.contour_index)?;
            coder.encode(voiced.periodicity_index, &ltp::LTP_PER_INDEX_CDF)?;
            for index in voiced.ltp_indices {
                coder.encode(index, ltp::GAIN_CDFS[voiced.periodicity_index])?;
            }
            coder.encode(voiced.ltp_scale_index, &tables_entropy::LTP_SCALE_CDF)?;
        }
        coder.encode(params.seed, &tables_entropy::SEED_CDF)?;
        pulses::encode(coder, excitation, signal, params.quant_offset)?;
        coder.encode(usize::from(params.vad), &tables_entropy::VAD_FLAG_CDF)?;
        let cdf = &tables_entropy::FRAME_TERMINATION_CDF;
        // A carry can change earlier bytes, so decide before committing the symbol.
        let mut original_length = None;
        if suffix_bytes > 0 {
            let main = coder.byte_length_after(termination as usize, cdf)?;
            // Preserve the SDK's capacity error if the main payload itself
            // overflows, even when a shorter Last symbol would fit.
            if main <= crate::MAX_PACKET_BYTES && main + suffix_bytes > crate::MAX_PACKET_BYTES {
                termination = FrameTermination::Last;
                original_length = Some(main);
            }
        }
        coder.encode(termination as usize, cdf)?;
        self.history.advance(type_offset, termination);
        Ok(original_length)
    }

    pub(crate) fn byte_length(&self) -> Result<usize, RangeError> {
        Ok(self.coder.bit_length()?.div_ceil(8))
    }

    /// Finishes the arithmetic payload. The caller may append the indicated LBRR packet.
    pub(crate) fn finish(self) -> Result<usize, RangeError> {
        self.byte_length()?;
        if !self.history.ended {
            return Err(RangeError::DecoderCheckFailed);
        }
        self.coder.finish()
    }
}

pub(crate) struct ParameterDecoder<'a> {
    coder: RangeDecoder<'a>,
    history: History,
    rate: Option<InternalSampleRate>,
}

impl<'a> ParameterDecoder<'a> {
    pub(crate) fn new(payload: &'a [u8]) -> Result<Self, RangeError> {
        Ok(Self {
            coder: RangeDecoder::new(payload)?,
            history: History::default(),
            rate: None,
        })
    }

    /// Reads one frame's quantized indices and excitation for decoder synthesis.
    pub(crate) fn decode_frame(
        &mut self,
        excitation: &mut [i32; MAX_FRAME_LENGTH],
    ) -> Result<DecodeParameters, RangeError> {
        let coder = &mut self.coder;
        if !self.history.can_code() {
            return coder.fail(RangeError::DecoderCheckFailed);
        }
        let rate = match self.rate {
            Some(rate) => rate,
            None => {
                let index = coder.decode(
                    &tables_entropy::SAMPLING_RATES_CDF,
                    tables_entropy::SAMPLING_RATES_OFFSET as usize,
                )?;
                let hz = tables_entropy::SAMPLING_RATES_KHZ[index] as u32 * 1000;
                match InternalSampleRate::try_from(hz) {
                    Ok(rate) => rate,
                    Err(_) => return coder.fail(RangeError::IllegalSamplingRate),
                }
            }
        };
        let previous = self.history.previous_type_offset;
        let type_offset = type_model(previous).decode(coder)?;
        let signal = if type_offset < 2 {
            SignalType::Voiced
        } else {
            SignalType::Unvoiced
        };
        let mut indices = EncodeParameters {
            quant_offset: type_offset & 1 != 0,
            gain_indices: Default::default(),
            nlsf_indices: Default::default(),
            nlsf_interp_q2: 0,
            voiced: None,
            seed: 0,
            vad: false,
        };
        for (subframe, index) in indices.gain_indices.iter_mut().enumerate() {
            *index = gain_model(signal, subframe == 0 && previous.is_none()).decode(coder)?;
        }
        for (stage, index) in indices.nlsf_indices.iter_mut().enumerate() {
            let Some(model) = nlsf_model(rate, signal, stage) else {
                break;
            };
            *index = model.decode(coder)?;
        }
        indices.nlsf_interp_q2 = coder.decode(
            &tables_entropy::NLSF_INTERPOLATION_FACTOR_CDF,
            tables_entropy::NLSF_INTERPOLATION_FACTOR_OFFSET as usize,
        )?;
        if signal == SignalType::Voiced {
            indices.voiced = Some(decode_voiced(coder, rate)?);
        }
        indices.seed = coder.decode(
            &tables_entropy::SEED_CDF,
            tables_entropy::SEED_OFFSET as usize,
        )?;
        let rate_level = pulses::decode(
            coder,
            &mut excitation[..frame_length(rate)],
            signal,
            indices.quant_offset,
        )?;
        indices.vad = coder.decode(
            &tables_entropy::VAD_FLAG_CDF,
            tables_entropy::VAD_FLAG_OFFSET as usize,
        )? != 0;
        let termination = match coder.decode(
            &tables_entropy::FRAME_TERMINATION_CDF,
            tables_entropy::FRAME_TERMINATION_OFFSET as usize,
        )? {
            0 => FrameTermination::Last,
            1 => FrameTermination::More,
            2 => FrameTermination::LbrrPrevious,
            3 => FrameTermination::LbrrTwoBack,
            _ => return coder.fail(RangeError::DecoderCheckFailed),
        };
        let bytes_left = coder.bytes_left()?;
        if (termination == FrameTermination::Last) != (bytes_left == 0)
            || (termination == FrameTermination::More
                && self.history.frames + 1 == MAX_FRAMES_PER_PACKET)
        {
            return coder.fail(RangeError::DecoderCheckFailed);
        }
        if bytes_left == 0 {
            coder.check_padding()?;
        }
        self.rate = Some(rate);
        self.history.advance(type_offset, termination);
        Ok(DecodeParameters {
            rate,
            indices,
            rate_level,
            termination,
            bytes_left,
        })
    }
}

fn decode_voiced(
    coder: &mut RangeDecoder<'_>,
    rate: InternalSampleRate,
) -> Result<VoicedParameters, RangeError> {
    let lag_index = lag_model(rate).decode(coder)?;
    let contour_index = pitch_contour_model(rate).decode(coder)?;
    let periodicity_index = coder.decode(
        &ltp::LTP_PER_INDEX_CDF,
        ltp::LTP_PER_INDEX_CDF_OFFSET as usize,
    )?;
    let model = Model(
        ltp::GAIN_CDFS[periodicity_index],
        ltp::LTP_GAIN_CDF_OFFSETS[periodicity_index] as usize,
    );
    let mut ltp_indices = [0; NB_SUBFR];
    for index in &mut ltp_indices {
        *index = model.decode(coder)?;
    }
    Ok(VoicedParameters {
        lag_index,
        contour_index,
        periodicity_index,
        ltp_indices,
        ltp_scale_index: coder.decode(
            &tables_entropy::LTP_SCALE_CDF,
            tables_entropy::LTP_SCALE_OFFSET as usize,
        )?,
    })
}

impl DecodeParameters {
    /// Interpolation is disabled on the first frame after a decoder reset.
    pub(crate) fn interpolation_q2(&self, first_after_reset: bool) -> usize {
        if first_after_reset {
            4
        } else {
            self.indices.nlsf_interp_q2
        }
    }

    /// Expands the voiced LTP codebook indices and scaling into Q14 values.
    pub(crate) fn ltp_q14(&self) -> ([[i16; LTP_ORDER]; NB_SUBFR], i16) {
        self.indices
            .voiced
            .map_or(([[0; LTP_ORDER]; NB_SUBFR], 0), |voiced| {
                let book = ltp::GAIN_VECTORS_Q14[voiced.periodicity_index];
                let coefficients = voiced.ltp_indices.map(|index| book[index]);
                (coefficients, ltp::LTP_SCALES_Q14[voiced.ltp_scale_index])
            })
    }
}
