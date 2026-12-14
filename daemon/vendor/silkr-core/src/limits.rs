use crate::{Error, FRAME_DURATION_MS};

/// Inclusive per-operation limits. Each absent limit is unbounded.
/// Duration includes padded and concealed frames. Byte counts include framing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Limits {
    pub max_input_bytes: Option<u64>,
    pub max_output_bytes: Option<u64>,
    pub max_duration_ms: Option<u64>,
}

impl Limits {
    /// Check before copying or otherwise retaining the input.
    pub fn check_input(self, bytes: usize) -> Result<(), Error> {
        check(bytes as u64, self.max_input_bytes, "maxInputBytes")
    }

    pub(crate) fn check_output(self, bytes: usize) -> Result<(), Error> {
        check(bytes as u64, self.max_output_bytes, "maxOutputBytes")
    }

    pub(crate) fn check_frames(self, frames: usize) -> Result<(), Error> {
        let ms = (frames as u64)
            .checked_mul(FRAME_DURATION_MS)
            .ok_or(Error::DurationOverflow)?;
        check(ms, self.max_duration_ms, "maxDurationMs")
    }
}

fn check(value: u64, limit: Option<u64>, name: &'static str) -> Result<(), Error> {
    if limit.is_some_and(|max| value > max) {
        Err(Error::LimitExceeded(name))
    } else {
        Ok(())
    }
}
