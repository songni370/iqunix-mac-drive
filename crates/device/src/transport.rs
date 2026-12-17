use crate::error::DeviceError;

/// Raw 32-byte VIA report transport. One request is in flight at a time.
///
/// The request buffer is always [REPORT_SIZE] bytes with the command in byte 0
/// and unused trailing bytes zeroed. The returned response is the raw report
/// received from the device (not padded or truncated by the transport).
pub trait Transport {
    fn request(&mut self, report: &[u8; crate::model::REPORT_SIZE])
        -> Result<Vec<u8>, DeviceError>;
}
