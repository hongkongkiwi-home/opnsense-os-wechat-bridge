use crate::Error;

pub const FRAME_DURATION_MS: u64 = 20;

pub(crate) const fn samples_per_frame(rate_hz: u32) -> usize {
    rate_hz as usize * FRAME_DURATION_MS as usize / 1000
}

pub(crate) const MAX_API_FRAME_LENGTH: usize = SampleRate::Hz48000.samples_per_frame();

/// A supported mono PCM sample rate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum SampleRate {
    Hz8000 = 8000,
    Hz12000 = 12000,
    Hz16000 = 16000,
    #[default]
    Hz24000 = 24000,
    Hz32000 = 32000,
    Hz44100 = 44100,
    Hz48000 = 48000,
}

impl SampleRate {
    pub const fn hz(self) -> u32 {
        self as u32
    }

    pub const fn samples_per_frame(self) -> usize {
        samples_per_frame(self.hz())
    }
}

impl TryFrom<u32> for SampleRate {
    type Error = Error;

    fn try_from(hz: u32) -> Result<Self, Error> {
        match hz {
            8000 => Ok(Self::Hz8000),
            12000 => Ok(Self::Hz12000),
            16000 => Ok(Self::Hz16000),
            24000 => Ok(Self::Hz24000),
            32000 => Ok(Self::Hz32000),
            44100 => Ok(Self::Hz44100),
            48000 => Ok(Self::Hz48000),
            _ => Err(Error::InvalidOption("sampleRate")),
        }
    }
}

/// The maximum internal rate of the fixed-point SILK engine.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum InternalSampleRate {
    Hz8000 = 8000,
    Hz12000 = 12000,
    Hz16000 = 16000,
    #[default]
    Hz24000 = 24000,
}

impl InternalSampleRate {
    pub const fn hz(self) -> u32 {
        self as u32
    }
}

impl TryFrom<u32> for InternalSampleRate {
    type Error = Error;

    fn try_from(hz: u32) -> Result<Self, Error> {
        match hz {
            8000 => Ok(Self::Hz8000),
            12000 => Ok(Self::Hz12000),
            16000 => Ok(Self::Hz16000),
            24000 => Ok(Self::Hz24000),
            _ => Err(Error::InvalidOption("maxInternalSampleRate")),
        }
    }
}

/// The encoder's quality and CPU trade-off.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum Complexity {
    Low = 0,
    Medium = 1,
    #[default]
    High = 2,
}

impl TryFrom<u32> for Complexity {
    type Error = Error;

    fn try_from(value: u32) -> Result<Self, Error> {
        match value {
            0 => Ok(Self::Low),
            1 => Ok(Self::Medium),
            2 => Ok(Self::High),
            _ => Err(Error::InvalidOption("complexity")),
        }
    }
}

/// The requested active speech bit rate, from 5,000 to 100,000 bits per second.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BitRate(u32);

impl BitRate {
    pub const fn bps(self) -> u32 {
        self.0
    }
}

impl Default for BitRate {
    fn default() -> Self {
        Self(24000)
    }
}

impl TryFrom<u32> for BitRate {
    type Error = Error;

    fn try_from(value: u32) -> Result<Self, Error> {
        if (5000..=100000).contains(&value) {
            Ok(Self(value))
        } else {
            Err(Error::InvalidOption("bitRate"))
        }
    }
}

/// The expected uplink packet loss, from 0 to 100 percent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PacketLossPercentage(u8);

impl PacketLossPercentage {
    pub const fn percent(self) -> u8 {
        self.0
    }
}

impl TryFrom<u32> for PacketLossPercentage {
    type Error = Error;

    fn try_from(value: u32) -> Result<Self, Error> {
        if value <= 100 {
            Ok(Self(value as u8))
        } else {
            Err(Error::InvalidOption("packetLossPercentage"))
        }
    }
}

/// Parameters for encoding signed 16-bit little-endian mono PCM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncodeOptions {
    pub sample_rate: SampleRate,
    pub bit_rate: BitRate,
    pub max_internal_sample_rate: InternalSampleRate,
    pub complexity: Complexity,
    pub use_dtx: bool,
    pub use_in_band_fec: bool,
    pub packet_loss_percentage: PacketLossPercentage,
    pub tencent_header: bool,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            sample_rate: SampleRate::default(),
            bit_rate: BitRate::default(),
            max_internal_sample_rate: InternalSampleRate::default(),
            complexity: Complexity::default(),
            use_dtx: false,
            use_in_band_fec: false,
            packet_loss_percentage: PacketLossPercentage::default(),
            tencent_header: true,
        }
    }
}

/// Parameters for decoding into signed 16-bit little-endian mono PCM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeOptions {
    pub sample_rate: SampleRate,
    /// Synthesize missing audio for an explicit zero-length packet.
    pub loss_concealment: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            sample_rate: SampleRate::default(),
            loss_concealment: true,
        }
    }
}
