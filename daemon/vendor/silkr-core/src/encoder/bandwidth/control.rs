// Derived from SKP_Silk_control_audio_bandwidth.c in the Skype SILK SDK 1.0.9.
// Copyright (c) 2006-2012, Skype Limited. See NOTICE for license terms.

use crate::InternalSampleRate::{self, Hz8000, Hz12000, Hz16000, Hz24000};
use crate::{BitRate, SampleRate};

use super::low_pass::{DOWN_FRAMES, LpState, Transition, UP_FRAMES};

const SWB_TO_WB: i32 = 25000;
const WB_TO_SWB: i32 = 30000;
const WB_TO_MB: i32 = 14000;
const MB_TO_WB: i32 = 18000;
const MB_TO_NB: i32 = 10000;
const NB_TO_MB: i32 = 14000;
const BITRATE_DEFICIT_THRESHOLD: i32 = 30_000_000;

#[derive(Clone, Copy)]
pub(crate) struct BandwidthSettings {
    pub(crate) current_rate: Option<InternalSampleRate>,
    pub(crate) api_rate: SampleRate,
    pub(crate) max_internal_rate: InternalSampleRate,
    pub(crate) target: BitRate,
    pub(crate) packet_size_ms: i32,
    pub(crate) voice_active: bool,
    pub(crate) wideband_detected: bool,
}

#[derive(Debug, Default)]
pub(crate) struct BandwidthState {
    pub(crate) bitrate_diff: i32,
    pub(crate) lp: LpState,
}

impl BandwidthState {
    /// Returns a candidate rate. Codec control applies it and resets the LP state on change.
    pub(crate) fn select_rate(&mut self, settings: BandwidthSettings) -> InternalSampleRate {
        let api_hz = settings.api_rate.hz();
        let limit_hz = api_hz.min(settings.max_internal_rate.hz());
        let target = settings.target.bps() as i32;
        let Some(current) = settings.current_rate else {
            let initial = match target {
                SWB_TO_WB.. => Hz24000,
                WB_TO_MB.. => Hz16000,
                MB_TO_NB.. => Hz12000,
                _ => Hz8000,
            };
            return InternalSampleRate::try_from(initial.hz().min(limit_hz))
                .expect("internal rate");
        };
        if current.hz() > limit_hz {
            return InternalSampleRate::try_from(limit_hz).expect("internal rate limit");
        }

        let mut selected = current;
        if api_hz > Hz8000.hz() {
            let (down_threshold, up_threshold) = match current {
                Hz8000 => (0, NB_TO_MB),
                Hz12000 => (MB_TO_NB, MB_TO_WB),
                Hz16000 => (WB_TO_MB, WB_TO_SWB),
                Hz24000 => (SWB_TO_WB, i32::MAX),
            };
            self.bitrate_diff = self
                .bitrate_diff
                .wrapping_add(
                    settings
                        .packet_size_ms
                        .wrapping_mul(target - down_threshold),
                )
                .min(0);

            if !settings.voice_active {
                if self.lp.frame == 0
                    && (self.bitrate_diff <= -BITRATE_DEFICIT_THRESHOLD
                        || (settings.wideband_detected && current == Hz24000))
                {
                    self.lp.frame = 1;
                    self.lp.mode = Transition::Down;
                } else if self.lp.frame >= DOWN_FRAMES && self.lp.mode == Transition::Down {
                    self.lp.frame = 0;
                    self.bitrate_diff = 0;
                    selected = match current {
                        Hz24000 => Hz16000,
                        Hz16000 => Hz12000,
                        Hz12000 | Hz8000 => Hz8000,
                    };
                }

                if self.lp.frame == 0
                    && current.hz() < api_hz
                    && target >= up_threshold
                    && (!settings.wideband_detected || current.hz() < Hz16000.hz())
                {
                    let higher = match current {
                        Hz8000 => Hz12000,
                        Hz12000 => Hz16000,
                        Hz16000 | Hz24000 => Hz24000,
                    };
                    if higher != current && higher.hz() <= settings.max_internal_rate.hz() {
                        self.lp.mode = Transition::Up;
                        self.bitrate_diff = 0;
                        selected = higher;
                    }
                }
            }
        }

        if self.lp.mode == Transition::Up && self.lp.frame >= UP_FRAMES && !settings.voice_active {
            self.lp.frame = 0;
            self.lp.delay = [0; 2];
        }
        selected
    }
}
