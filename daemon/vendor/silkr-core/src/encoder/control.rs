//! Encoder bandwidth, input resampling, and coding quality setup.

// Derived from SKP_Silk_control_codec_FIX.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::codec::define::{FRAME_DURATION_MS, MAX_DEL_DEC_STATES, frame_length};
use crate::options::MAX_API_FRAME_LENGTH;
use crate::resampler::Resampler;
use crate::tables::rate_control::{
    SNR_TABLE_Q1, TARGET_RATE_TABLE_MB, TARGET_RATE_TABLE_NB, TARGET_RATE_TABLE_SWB,
    TARGET_RATE_TABLE_WB,
};
use crate::{Complexity, EncodeOptions, Error, InternalSampleRate, SampleRate};

use super::{bandwidth::control::BandwidthSettings, shaping, state::EncoderState};

const LBRR_LOSS_THRESHOLD: i32 = 1;

pub(super) struct EncoderControl {
    pub(super) options: EncodeOptions,
    pub(super) rate: InternalSampleRate,
    pub(super) target_bps: i32,
    pub(super) packet_ms: usize,
    pub(super) snr_db_q7: i32,
    pub(super) shaping: shaping::Settings,
    pub(super) delayed_decision_states: usize,
    pub(super) lbrr_gain_increase: Option<usize>,
    pub(super) fec_snr_comp_q8: i32,
}

impl EncoderControl {
    pub(super) fn prepare(
        state: &mut EncoderState,
        options: EncodeOptions,
        frames_per_packet: usize,
    ) -> Result<Self, Error> {
        let packet_ms = FRAME_DURATION_MS as usize * frames_per_packet;
        let rate = state.bandwidth.select_rate(BandwidthSettings {
            current_rate: state.rate,
            api_rate: options.sample_rate,
            max_internal_rate: options.max_internal_sample_rate,
            target: options.bit_rate,
            packet_size_ms: state.packet_ms as i32,
            voice_active: state.voice_active,
            wideband_detected: state.detection.wideband,
        });
        let rate_changed = state.rate != Some(rate);
        if rate_changed || state.api_rate != Some(options.sample_rate) {
            state.setup_resampler(options.sample_rate, rate)?;
            state.api_rate = Some(options.sample_rate);
        }
        if state.packet_ms != packet_ms {
            state.redundancy.reset_packet_size();
            state.packet_ms = packet_ms;
        }
        if rate_changed {
            state.reset_for_rate_change(rate);
        }

        let target_bps = options.bit_rate.bps() as i32;
        let loss = i32::from(options.packet_loss_percentage.percent());
        let lbrr_min_rate = match rate {
            InternalSampleRate::Hz8000 => 9000,
            InternalSampleRate::Hz12000 => 12000,
            InternalSampleRate::Hz16000 => 15000,
            InternalSampleRate::Hz24000 => 18000,
        };
        let lbrr_gain_increase =
            (options.use_in_band_fec && target_bps >= lbrr_min_rate && loss > LBRR_LOSS_THRESHOLD)
                .then(|| (8 - (loss >> 1)).max(0) as usize);
        let fec_snr_comp_q8 =
            lbrr_gain_increase.map_or(0, |increase| (6 << 8) - ((increase as i32) << 7));
        Ok(Self {
            options,
            rate,
            target_bps,
            packet_ms,
            snr_db_q7: snr_db_q7(rate, target_bps),
            shaping: shaping::Settings::new(rate, options.complexity),
            delayed_decision_states: match options.complexity {
                Complexity::Low => 1,
                Complexity::Medium => 2,
                Complexity::High => MAX_DEL_DEC_STATES,
            },
            lbrr_gain_increase,
            fec_snr_comp_q8,
        })
    }

    pub(super) fn detect_input_bandwidth(&self, state: &mut EncoderState, input: &[i16]) {
        if self
            .options
            .sample_rate
            .hz()
            .min(self.options.max_internal_sample_rate.hz())
            == 24000
            && !state.detection.superwideband
            && !state.detection.wideband
        {
            state.detection.detect(input);
        }
    }
}

impl EncoderState {
    fn setup_resampler(
        &mut self,
        api_rate: SampleRate,
        rate: InternalSampleRate,
    ) -> Result<(), Error> {
        let api_hz = api_rate.hz() as i32;
        let rate_hz = rate.hz() as i32;
        if api_hz == rate_hz {
            self.resampler = None;
            return Ok(());
        }

        let mut resampler = Resampler::new(api_hz, rate_hz).map_err(|_| resample_error())?;
        if let Some(old_rate) = self.rate {
            let old_hz = old_rate.hz() as i32;
            let old_span =
                2 * frame_length(old_rate) + shaping::LOOKAHEAD_MS * old_hz as usize / 1000;
            // Keep up to 45 ms of history at 48 kHz, with room for a fractional sample.
            let mut history = [0; MAX_API_FRAME_LENGTH * 3];
            let api_span = if api_hz == old_hz {
                history[..old_span].copy_from_slice(&self.signal.0[..old_span]);
                old_span
            } else {
                let mut to_api = Resampler::new(old_hz, api_hz).map_err(|_| resample_error())?;
                to_api
                    .process(&self.signal.0[..old_span], &mut history)
                    .map_err(|_| resample_error())?;
                old_span * api_hz as usize / old_hz as usize
            };
            resampler
                .process(&history[..api_span], &mut self.signal.0)
                .map_err(|_| resample_error())?;
        }
        self.resampler = Some(resampler);
        Ok(())
    }
}

fn snr_db_q7(rate: InternalSampleRate, target_bps: i32) -> i32 {
    let rates = match rate {
        InternalSampleRate::Hz8000 => &TARGET_RATE_TABLE_NB,
        InternalSampleRate::Hz12000 => &TARGET_RATE_TABLE_MB,
        InternalSampleRate::Hz16000 => &TARGET_RATE_TABLE_WB,
        InternalSampleRate::Hz24000 => &TARGET_RATE_TABLE_SWB,
    };
    let upper = rates.partition_point(|&rate| rate < target_bps);
    let lower = upper - 1;
    let fraction_q6 = ((target_bps - rates[lower]) << 6) / (rates[upper] - rates[lower]);
    (SNR_TABLE_Q1[lower] << 6) + fraction_q6 * (SNR_TABLE_Q1[upper] - SNR_TABLE_Q1[lower])
}

pub(super) const fn resample_error() -> Error {
    Error::Codec {
        operation: "encoder resampling",
        status: -9,
    }
}
