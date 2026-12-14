//! Low-bitrate redundancy for a preceding packet.

// Derived from SKP_Silk_encode_frame_FIX.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{
    define::{MAX_LBRR_DELAY, MAX_PACKET_BYTES},
    params::{EncodeParameters, FrameTermination},
};
use crate::fixed::fix_const;
use crate::lpc::gain::{MAX_GAIN_INDEX, dequantize};
use crate::{Complexity, InternalSampleRate};

use super::{control::EncoderControl, frame::Analysis, nsq::NsqState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LbrrUsage {
    None,
    NextPacket,
    TwoPacketsLater,
}

pub(crate) struct LbrrSlot {
    pub(crate) payload: [u8; MAX_PACKET_BYTES],
    pub(crate) bytes: usize,
    pub(crate) usage: LbrrUsage,
}

pub(crate) fn reset_slots(slots: &mut [LbrrSlot; MAX_LBRR_DELAY]) {
    for slot in slots {
        slot.usage = LbrrUsage::None;
    }
}

const LBRR_ACTIVITY_Q8: i32 = fix_const(0.5_f32 as f64, 8);

pub(super) struct Redundancy {
    nsq: NsqState,
    gain_index: i32,
    slots: [LbrrSlot; MAX_LBRR_DELAY],
    oldest: usize,
}

impl Default for Redundancy {
    fn default() -> Self {
        Self {
            nsq: NsqState::default(),
            gain_index: 0,
            slots: core::array::from_fn(|_| LbrrSlot {
                payload: [0; MAX_PACKET_BYTES],
                bytes: 0,
                usage: LbrrUsage::None,
            }),
            oldest: 0,
        }
    }
}

impl Redundancy {
    pub(super) fn reset_packet_size(&mut self) {
        reset_slots(&mut self.slots);
    }

    pub(super) fn reset_for_rate_change(&mut self) {
        // Codec setup clears only the redundant quantizer's PCM and inverse gain.
        self.nsq.reconstructed.fill(0);
        self.nsq.previous_inverse_gain_q16 = crate::codec::define::UNITY_Q16;
        self.slots.iter_mut().for_each(|slot| slot.bytes = 0);
        self.reset_packet_size();
        self.oldest = 0;
    }

    pub(super) fn encode_frame(
        &mut self,
        (main_nsq, main_gain_index): (&NsqState, i32),
        analysis: &Analysis,
        control: &EncoderControl,
        mut params: EncodeParameters,
        conditional: bool,
        pulses: &mut [i8],
    ) -> EncodeParameters {
        let parameters_only_bps = match control.rate {
            InternalSampleRate::Hz8000 => 13500,
            InternalSampleRate::Hz12000 => 15500,
            InternalSampleRate::Hz16000 => 17500,
            InternalSampleRate::Hz24000 => 19500,
        };
        if control.options.complexity == Complexity::Low
            || control.target_bps <= parameters_only_bps
        {
            pulses.fill(0);
            if let Some(voiced) = &mut params.voiced {
                voiced.ltp_scale_index = 0;
            }
        } else {
            if !conditional {
                self.nsq.clone_from(main_nsq);
                self.gain_index = main_gain_index;
                params.gain_indices[0] = (params.gain_indices[0]
                    + control.lbrr_gain_increase.expect("LBRR is enabled"))
                .min(MAX_GAIN_INDEX as usize);
            }
            let gains_q16 = dequantize(&params.gain_indices, &mut self.gain_index, conditional);
            let mut quantizer = analysis.quantizer(control, params.seed);
            quantizer.gains_q16 = &gains_q16;
            params.seed = analysis.quantize(&mut self.nsq, control, quantizer, pulses);
        }
        params
    }

    pub(super) fn terminator(&self) -> FrameTermination {
        if self.slots[self.oldest].usage == LbrrUsage::TwoPacketsLater {
            FrameTermination::LbrrTwoBack
        } else if self.slots[self.previous()].usage == LbrrUsage::NextPacket {
            FrameTermination::LbrrPrevious
        } else {
            FrameTermination::Last
        }
    }

    pub(super) fn suffix(&self, terminator: FrameTermination) -> &[u8] {
        let slot = match terminator {
            FrameTermination::LbrrPrevious => &self.slots[self.previous()],
            FrameTermination::LbrrTwoBack => &self.slots[self.oldest],
            _ => return &[],
        };
        &slot.payload[..slot.bytes]
    }

    pub(super) fn store(&mut self, payload: &[u8], activity_q8: i32) {
        let slot = &mut self.slots[self.oldest];
        slot.payload[..payload.len()].copy_from_slice(payload);
        slot.bytes = payload.len();
        slot.usage = if !payload.is_empty() && activity_q8 > LBRR_ACTIVITY_Q8 {
            LbrrUsage::NextPacket
        } else {
            LbrrUsage::None
        };
        self.oldest = (self.oldest + 1) % MAX_LBRR_DELAY;
    }

    fn previous(&self) -> usize {
        (self.oldest + MAX_LBRR_DELAY - 1) % MAX_LBRR_DELAY
    }
}
