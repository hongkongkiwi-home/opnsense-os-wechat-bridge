//! Owned state for the fixed-point encoder.

// Derived from the Skype SILK SDK 1.0.9 fixed-point implementation.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::{define::MAX_FRAME_LENGTH, params::SignalType};
use crate::pitch::encode;
use crate::resampler::Resampler;
use crate::{InternalSampleRate, SampleRate};

use super::{
    bandwidth::{control::BandwidthState, detect::DetectSwbState, high_pass::HpState},
    lbrr::Redundancy,
    nsq::NsqState,
    prediction::coefs,
    shaping::{self, prefilter::Prefilter},
    vad::VadState,
};

pub(super) const PCM_HISTORY: usize =
    2 * MAX_FRAME_LENGTH + shaping::LOOKAHEAD_MS * InternalSampleRate::Hz24000.hz() as usize / 1000;

#[repr(align(4))]
pub(super) struct PcmHistory(pub(super) [i16; PCM_HISTORY]);

pub(super) struct EncoderState {
    pub(super) rate: Option<InternalSampleRate>,
    pub(super) api_rate: Option<SampleRate>,
    pub(super) packet_ms: usize,
    pub(super) resampler: Option<Resampler>,
    pub(super) signal: PcmHistory,
    pub(super) bandwidth: BandwidthState,
    pub(super) detection: DetectSwbState,
    pub(super) vad: VadState,
    pub(super) hp: HpState,
    pub(super) pitch: encode::History,
    pub(super) previous_signal: SignalType,
    pub(super) first_frame: bool,
    pub(super) shaping: shaping::AnalysisState,
    pub(super) prefilter: Prefilter,
    pub(super) prediction: coefs::History,
    pub(super) gain_index: i32,
    pub(super) nsq: NsqState,
    pub(super) redundancy: Redundancy,
    pub(super) frame_counter: usize,
    pub(super) buffered_ms: i32,
    pub(super) voice_active: bool,
    pub(super) silent_frames: usize,
    pub(super) in_dtx: bool,
}

impl Default for EncoderState {
    fn default() -> Self {
        Self {
            rate: None,
            api_rate: None,
            packet_ms: 0,
            resampler: None,
            signal: PcmHistory([0; PCM_HISTORY]),
            bandwidth: BandwidthState::default(),
            detection: DetectSwbState::default(),
            vad: VadState::default(),
            hp: HpState::default(),
            pitch: encode::History::default(),
            previous_signal: SignalType::Unvoiced,
            first_frame: true,
            shaping: shaping::AnalysisState::default(),
            prefilter: Prefilter::default(),
            prediction: coefs::History::default(),
            gain_index: 1,
            nsq: NsqState::default(),
            redundancy: Redundancy::default(),
            frame_counter: 0,
            buffered_ms: 0,
            voice_active: false,
            silent_frames: 0,
            in_dtx: false,
        }
    }
}

impl EncoderState {
    pub(super) fn reset_for_rate_change(&mut self, rate: InternalSampleRate) {
        self.rate = Some(rate);
        self.bandwidth.lp.reset_for_rate_change();
        self.pitch.previous_lag = 100;
        self.previous_signal = SignalType::Unvoiced;
        self.first_frame = true;
        self.shaping = shaping::AnalysisState {
            // The active-speech gain average belongs to the full encoder lifetime.
            average_gain_q16: self.shaping.average_gain_q16,
            ..shaping::AnalysisState::default()
        };
        self.prefilter = Prefilter::default();
        self.prediction.previous_nlsf_q15.fill(0);
        self.gain_index = 1;
        self.nsq = NsqState {
            previous_lag: 100,
            ..NsqState::default()
        };
        self.redundancy.reset_for_rate_change();
    }
}
