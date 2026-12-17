//! Platform HID access. macOS uses non-exclusive IOHIDManager/IOHIDDevice.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::IoHidTransport;

#[cfg(target_os = "macos")]
pub fn discover_via_devices() -> Result<Vec<crate::model::VIADevice>, crate::error::DeviceError> {
    macos::discover()
}

#[cfg(target_os = "macos")]
pub fn open_hid_transport(
    device: &crate::model::VIADevice,
) -> Result<IoHidTransport, crate::error::DeviceError> {
    macos::open(device)
}

#[cfg(not(target_os = "macos"))]
#[derive(Debug)]
pub struct IoHidTransport;

#[cfg(not(target_os = "macos"))]
impl crate::transport::Transport for IoHidTransport {
    fn request(
        &mut self,
        _report: &[u8; crate::model::REPORT_SIZE],
    ) -> Result<Vec<u8>, crate::error::DeviceError> {
        Err(crate::error::DeviceError::UnsupportedPlatform)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn discover_via_devices() -> Result<Vec<crate::model::VIADevice>, crate::error::DeviceError> {
    Err(crate::error::DeviceError::UnsupportedPlatform)
}

#[cfg(not(target_os = "macos"))]
pub fn open_hid_transport(
    _device: &crate::model::VIADevice,
) -> Result<IoHidTransport, crate::error::DeviceError> {
    Err(crate::error::DeviceError::UnsupportedPlatform)
}
