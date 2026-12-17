use std::ops::RangeInclusive;

pub const MQ80_VENDOR_ID: u16 = 0x320F;
pub const MQ80_PRODUCT_ID: u16 = 0x5055;
pub const MQ80_RECEIVER_PRODUCT_ID: u16 = 0x5088;

/// VIA Raw HID collection (Usage Page 0xFF60 / Usage 0x61).
pub const VIA_RAW_USAGE_PAGE: u32 = 0xFF60;
pub const VIA_RAW_USAGE: u32 = 0x61;

/// Every VIA Raw HID report in this project is 32 bytes, command in byte 0.
pub const REPORT_SIZE: usize = 32;
/// Maximum keymap/macro data bytes in one 0x12 / 0x0E / 0x13 frame.
pub const MAX_CHUNK_SIZE: usize = 28;
pub const MIN_PROTOCOL_VERSION: u16 = 9;
pub const MAX_LAYERS: usize = 8;
pub const MAX_ROWS: usize = 32;
pub const MAX_COLS: usize = 64;
pub const MAX_MACRO_BUFFER_SIZE: usize = 4096;

/// A VIA Raw HID interface discovered on the system.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VIADevice {
    pub product: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub location_id: u32,
    pub transport: String,
}

impl VIADevice {
    pub fn new(
        product: impl Into<String>,
        vendor_id: u16,
        product_id: u16,
        location_id: u32,
        transport: impl Into<String>,
    ) -> Self {
        Self {
            product: product.into(),
            vendor_id,
            product_id,
            location_id,
            transport: transport.into(),
        }
    }

    /// Stable identity string for selection and draft storage.
    pub fn id(&self) -> String {
        format!(
            "{:04X}:{:04X}:{:08X}",
            self.vendor_id, self.product_id, self.location_id
        )
    }

    pub fn is_mq80(&self) -> bool {
        self.is_mq80_usb() || self.is_mq80_receiver()
    }

    pub fn is_mq80_usb(&self) -> bool {
        self.vendor_id == MQ80_VENDOR_ID && self.product_id == MQ80_PRODUCT_ID
    }

    pub fn is_mq80_receiver(&self) -> bool {
        self.vendor_id == MQ80_VENDOR_ID && self.product_id == MQ80_RECEIVER_PRODUCT_ID
    }

    pub fn is_usb(&self) -> bool {
        self.transport.eq_ignore_ascii_case("USB")
    }

    /// Any known wireless transport / receiver must never receive writes.
    pub fn is_wireless(&self) -> bool {
        self.is_mq80_receiver() || !self.is_usb()
    }

    pub fn display_name(&self) -> String {
        if self.is_mq80_receiver() {
            return "MQ80 2.4G Receiver".to_string();
        }
        if !self.product.is_empty() {
            return self.product.clone();
        }
        format!("VIA 键盘 {:04X}:{:04X}", self.vendor_id, self.product_id)
    }

    /// True if this record refers to the same physical interface.
    pub fn same_physical_device(&self, other: &VIADevice) -> bool {
        self.vendor_id == other.vendor_id
            && self.product_id == other.product_id
            && self.location_id == other.location_id
    }
}

/// Information reported after opening a VIA device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub product: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub protocol_version: u16,
    pub layer_count: usize,
    pub rows: usize,
    pub cols: usize,
}

impl DeviceInfo {
    pub fn display_name(&self) -> String {
        if self.product_id == MQ80_RECEIVER_PRODUCT_ID {
            return "MQ80 2.4G Receiver".to_string();
        }
        if !self.product.is_empty() {
            return self.product.clone();
        }
        "VIA Keyboard".to_string()
    }
}

/// Matrix geometry and lighting capability supplied by the definition layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceProfile {
    pub rows: usize,
    pub cols: usize,
    pub lighting: LightingSpec,
}

impl DeviceProfile {
    pub fn new(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            lighting: LightingSpec::none(),
        }
    }

    pub fn with_lighting(mut self, lighting: LightingSpec) -> Self {
        self.lighting = lighting;
        self
    }

    pub fn matrix_len(&self) -> usize {
        self.rows.saturating_mul(self.cols)
    }

    pub fn layer_bytes(&self) -> Option<usize> {
        if self.rows == 0 || self.cols == 0 || self.rows > MAX_ROWS || self.cols > MAX_COLS {
            return None;
        }
        self.rows.checked_mul(self.cols)?.checked_mul(2)
    }

    pub fn validate(&self) -> Result<(), crate::error::DeviceError> {
        if self.layer_bytes().is_none() {
            return Err(crate::error::DeviceError::InvalidShape(format!(
                "矩阵尺寸 {}×{} 无效（允许 1–{} 行、1–{} 列）",
                self.rows, self.cols, MAX_ROWS, MAX_COLS
            )));
        }
        Ok(())
    }
}

/// One selectable lighting effect from a definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightingOption {
    pub value: u8,
    pub name: String,
}

impl LightingOption {
    pub fn new(value: u8, name: impl Into<String>) -> Self {
        Self {
            value,
            name: name.into(),
        }
    }
}

/// Description of VIA custom lighting controls for one channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightingSpec {
    pub channel: u8,
    pub label: String,
    pub has_brightness: bool,
    pub brightness_range: RangeInclusive<u8>,
    pub has_effect: bool,
    pub effects: Vec<LightingOption>,
    pub has_speed: bool,
    pub speed_range: RangeInclusive<u8>,
    pub has_color: bool,
}

impl LightingSpec {
    /// No custom lighting support.
    pub fn none() -> Self {
        Self {
            channel: 0,
            label: String::new(),
            has_brightness: false,
            brightness_range: 0..=255,
            has_effect: false,
            effects: Vec::new(),
            has_speed: false,
            speed_range: 0..=4,
            has_color: false,
        }
    }

    /// IQUNIX MQ80 `qmk_rgb_matrix` on channel 3:
    /// brightness 0–9, effects 0–18, speed 0–4, hue/saturation 0–255.
    pub fn mq80() -> Self {
        const EFFECTS: [(&str, u8); 19] = [
            ("OFF_MODE", 0),
            ("WAVE_MODE", 1),
            ("COLOUR_CLOUD_MODE", 2),
            ("VORTEX_MODE", 3),
            ("MIX_COLOUR_MODE", 4),
            ("BREATHE_MODE", 5),
            ("LIGHT_MODE", 6),
            ("SLOWLY_OFF_MODE", 7),
            ("STONE_MODE", 8),
            ("LASER_MODE", 9),
            ("STARRY_MODE", 10),
            ("FLOWERS_OPEN_MODE", 11),
            ("TRAVERSE_MODE", 12),
            ("WAVE_BAR_MODE", 13),
            ("METEOR_MODE", 14),
            ("RAIN_MODE", 15),
            ("SCAN_MODE", 16),
            ("TRIGGER_COLOUR_MODE", 17),
            ("CENTER_SPREAD_MODE", 18),
        ];
        Self {
            channel: 3,
            label: "Lighting".to_string(),
            has_brightness: true,
            brightness_range: 0..=9,
            has_effect: true,
            effects: EFFECTS
                .iter()
                .map(|(name, value)| LightingOption::new(*value, *name))
                .collect(),
            has_speed: true,
            speed_range: 0..=4,
            has_color: true,
        }
    }

    /// Standard VIA `qmk_backlight` (channel 1): brightness only.
    pub fn qmk_backlight() -> Self {
        Self {
            channel: 1,
            label: "Backlight".to_string(),
            has_brightness: true,
            brightness_range: 0..=255,
            has_effect: false,
            effects: Vec::new(),
            has_speed: false,
            speed_range: 0..=0,
            has_color: false,
        }
    }

    /// Standard VIA `qmk_rgblight` (channel 2): brightness, effect, color.
    pub fn qmk_rgblight() -> Self {
        Self {
            channel: 2,
            label: "RGB Light".to_string(),
            has_brightness: true,
            brightness_range: 0..=255,
            has_effect: true,
            effects: Vec::new(),
            has_speed: false,
            speed_range: 0..=0,
            has_color: true,
        }
    }

    pub fn is_supported(&self) -> bool {
        self.channel > 0
            && (self.has_brightness || self.has_effect || self.has_speed || self.has_color)
    }
}

/// Lighting snapshot. All fields are raw device values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct LightingState {
    pub brightness: u8,
    /// Lighting effect / mode id.
    pub effect: u8,
    pub effect_speed: u8,
    pub hue: u8,
    pub saturation: u8,
}

impl LightingState {
    pub const ZERO: Self = Self {
        brightness: 0,
        effect: 0,
        effect_speed: 0,
        hue: 0,
        saturation: 0,
    };

    pub const fn new(
        brightness: u8,
        effect: u8,
        effect_speed: u8,
        hue: u8,
        saturation: u8,
    ) -> Self {
        Self {
            brightness,
            effect,
            effect_speed,
            hue,
            saturation,
        }
    }
}

/// One keycode difference. `index` is the flat row-major matrix index within a layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyChange {
    pub layer: usize,
    pub index: usize,
    pub from: u16,
    pub to: u16,
}

impl KeyChange {
    pub const fn new(layer: usize, index: usize, from: u16, to: u16) -> Self {
        Self {
            layer,
            index,
            from,
            to,
        }
    }
}

/// Complete keymap snapshot: one flat vector per layer, row-major (`row * cols + col`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keymap {
    pub layers: Vec<Vec<u16>>,
}

impl Keymap {
    pub fn new(layers: Vec<Vec<u16>>) -> Self {
        Self { layers }
    }

    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }

    pub fn matrix_count(&self) -> usize {
        self.layers.first().map_or(0, Vec::len)
    }

    pub fn get(&self, layer: usize, index: usize) -> Option<u16> {
        self.layers.get(layer)?.get(index).copied()
    }

    pub fn set(&mut self, layer: usize, index: usize, value: u16) -> bool {
        match self
            .layers
            .get_mut(layer)
            .and_then(|row| row.get_mut(index))
        {
            Some(slot) => {
                *slot = value;
                true
            }
            None => false,
        }
    }

    /// Differences taking `self` as the desired state and `compared_to` as the baseline.
    /// Each change has `from = baseline value` and `to = self value`.
    pub fn differences(&self, compared_to: &Keymap) -> Vec<KeyChange> {
        Self::diff(compared_to, self)
    }

    /// Differences from `from` to `to`. Shapes are compared over the common prefix;
    /// callers writing to a device must validate full shape separately.
    pub fn diff(from: &Keymap, to: &Keymap) -> Vec<KeyChange> {
        let mut changes = Vec::new();
        let layer_total = from.layers.len().min(to.layers.len());
        for layer in 0..layer_total {
            let count = from.layers[layer].len().min(to.layers[layer].len());
            for index in 0..count {
                let before = from.layers[layer][index];
                let after = to.layers[layer][index];
                if before != after {
                    changes.push(KeyChange::new(layer, index, before, after));
                }
            }
        }
        changes
    }
}

/// Read-only macro buffer snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacrosBlob {
    pub count: usize,
    pub buffer_size: usize,
    pub data: Vec<u8>,
}

/// Result of a keymap write. `written` lists the semantic differences that were sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteReport {
    pub written: Vec<KeyChange>,
    pub verified: bool,
}
