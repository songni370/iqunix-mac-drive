//! `iqunix-device` — VIA Raw HID transport and protocol library for IQUNIX keyboards.
//!
//! The crate is deliberately split into a pure protocol controller and a
//! transport trait:
//! - [`Transport`] exchanges one 32-byte VIA report at a time.
//! - [`SimulatedTransport`](mock::SimulatedTransport) implements the wire
//!   protocol in memory for tests and offline development.
//! - [`IoHidTransport`] talks to macOS IOHIDManager/IOHIDDevice using a
//!   non-exclusive open (keyboard typing keeps working).
//! - [`VIAController`] implements strict VIA reads/writes for the MQ80 and
//!   generic VIA keymaps, MQ80 lighting and read-only macros.
//!
//! Safety rules enforced here:
//! - Short or malformed responses are errors; data is never zero-padded.
//! - MQ80 writes use per-key `0x05` only for changed coordinates and then
//!   verify the complete keymap by reading every layer back.
//! - Generic VIA writes use standard `0x13` continuous 28-byte chunks.
//! - Writes to 2.4G receivers or non-USB transports are rejected.
//! - No macro write, reset, EEPROM or bootloader commands exist in this crate.

pub mod error;
pub mod mock;
pub mod model;
pub mod platform;
pub mod protocol;
pub mod transport;

pub use error::DeviceError;
pub use mock::{Fault, SimulatedTransport};
pub use model::{
    DeviceInfo, DeviceProfile, KeyChange, Keymap, LightingOption, LightingSpec, LightingState,
    MacrosBlob, VIADevice, WriteReport, MAX_CHUNK_SIZE, MAX_COLS, MAX_LAYERS,
    MAX_MACRO_BUFFER_SIZE, MAX_ROWS, MIN_PROTOCOL_VERSION, MQ80_PRODUCT_ID,
    MQ80_RECEIVER_PRODUCT_ID, MQ80_VENDOR_ID, REPORT_SIZE, VIA_RAW_USAGE, VIA_RAW_USAGE_PAGE,
};
pub use platform::IoHidTransport;
pub use protocol::VIAController;
pub use transport::Transport;

/// Enumerate VIA Raw HID interfaces (Usage Page 0xFF60 / Usage 0x61).
/// This only reads system device metadata and never opens the device.
pub fn discover_devices() -> Result<Vec<VIADevice>, DeviceError> {
    platform::discover_via_devices()
}

/// Pick a device from a discovery list.
///
/// With `wanted = Some`, the exact vendor/product/location record must exist.
/// Without `wanted`, a single device is selected automatically; multiple
/// devices return [`DeviceError::AmbiguousDevice`] so the caller can ask the
/// user to confirm the target.
pub fn select_device<'a>(
    devices: &'a [VIADevice],
    wanted: Option<&VIADevice>,
) -> Result<&'a VIADevice, DeviceError> {
    if let Some(wanted) = wanted {
        return devices
            .iter()
            .find(|candidate| candidate.same_physical_device(wanted))
            .ok_or(DeviceError::DeviceNotFound);
    }
    match devices {
        [] => Err(DeviceError::DeviceNotFound),
        [only] => Ok(only),
        _ => Err(DeviceError::AmbiguousDevice(devices.to_vec())),
    }
}

/// Open the exact physical Raw HID interface described by `device`.
pub fn open_hid(device: &VIADevice) -> Result<IoHidTransport, DeviceError> {
    platform::open_hid_transport(device)
}

/// Open a real macOS device and read its protocol version and layer count.
pub fn open_controller(
    device: &VIADevice,
    profile: DeviceProfile,
) -> Result<VIAController<IoHidTransport>, DeviceError> {
    let transport = open_hid(device)?;
    VIAController::open(transport, device.clone(), profile)
}

/// Discover, select and open a real device in one call.
pub fn open_selected_controller(
    profile: DeviceProfile,
    wanted: Option<&VIADevice>,
) -> Result<VIAController<IoHidTransport>, DeviceError> {
    let devices = discover_devices()?;
    let selected = select_device(&devices, wanted)?.clone();
    open_controller(&selected, profile)
}
