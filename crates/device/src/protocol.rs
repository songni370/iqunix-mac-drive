use crate::error::{first_differences_detail, DeviceError};
use crate::model::{
    DeviceInfo, DeviceProfile, KeyChange, Keymap, LightingState, MacrosBlob, VIADevice,
    WriteReport, MAX_CHUNK_SIZE, MAX_LAYERS, MAX_MACRO_BUFFER_SIZE, MIN_PROTOCOL_VERSION,
    REPORT_SIZE,
};
use crate::transport::Transport;

/// VIA command ids used by this crate. Dangerous commands (reset/bootloader) are
/// intentionally not exposed.
pub mod cmd {
    pub const GET_PROTOCOL_VERSION: u8 = 0x01;
    pub const SET_KEYCODE: u8 = 0x05;
    pub const CUSTOM_SET_VALUE: u8 = 0x07;
    pub const CUSTOM_GET_VALUE: u8 = 0x08;
    pub const CUSTOM_SAVE: u8 = 0x09;
    pub const MACRO_GET_COUNT: u8 = 0x0C;
    pub const MACRO_GET_BUFFER_SIZE: u8 = 0x0D;
    pub const MACRO_GET_BUFFER: u8 = 0x0E;
    pub const GET_LAYER_COUNT: u8 = 0x11;
    pub const KEYMAP_GET_BUFFER: u8 = 0x12;
    pub const KEYMAP_SET_BUFFER: u8 = 0x13;
}

/// Synchronous VIA protocol controller. All operations are serialized through
/// `&mut self`; the transport is never called concurrently.
pub struct VIAController<T: Transport> {
    transport: T,
    device: VIADevice,
    profile: DeviceProfile,
    info: DeviceInfo,
    layer_count: usize,
    layer_bytes: usize,
    per_key_write: bool,
}

impl<T: Transport> VIAController<T> {
    /// Open a VIA device: read protocol version and layer count, then validate
    /// the supplied profile geometry.
    pub fn open(
        mut transport: T,
        device: VIADevice,
        profile: DeviceProfile,
    ) -> Result<Self, DeviceError> {
        profile.validate()?;
        let layer_bytes = profile
            .layer_bytes()
            .ok_or_else(|| DeviceError::InvalidShape("矩阵尺寸无效".to_string()))?;

        let protocol_version = Self::read_protocol_version(&mut transport)?;
        if protocol_version < MIN_PROTOCOL_VERSION {
            return Err(DeviceError::UnsupportedProtocol(protocol_version));
        }
        let layer_count = Self::read_layer_count(&mut transport)?;
        if layer_count == 0 || usize::from(layer_count) > MAX_LAYERS {
            return Err(DeviceError::InvalidLayerCount(layer_count));
        }
        let layer_count = layer_count as usize;
        if layer_bytes
            .checked_mul(layer_count)
            .is_none_or(|total| total > u16::MAX as usize)
        {
            return Err(DeviceError::InvalidShape(
                "总键位缓冲区超出 16 位偏移范围".to_string(),
            ));
        }

        let info = DeviceInfo {
            product: device.product.clone(),
            vendor_id: device.vendor_id,
            product_id: device.product_id,
            protocol_version,
            layer_count,
            rows: profile.rows,
            cols: profile.cols,
        };
        let per_key_write = device.is_mq80();

        Ok(Self {
            transport,
            device,
            profile,
            info,
            layer_count,
            layer_bytes,
            per_key_write,
        })
    }

    pub fn device(&self) -> &VIADevice {
        &self.device
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    pub fn profile(&self) -> &DeviceProfile {
        &self.profile
    }

    pub fn layer_count(&self) -> usize {
        self.layer_count
    }

    /// MQ80 family uses per-key `0x05` writes; other VIA devices use `0x13` chunks.
    pub fn uses_per_key_write(&self) -> bool {
        self.per_key_write
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    pub fn into_inner(self) -> T {
        self.transport
    }

    fn read_protocol_version(transport: &mut T) -> Result<u16, DeviceError> {
        let response = send_request(transport, &[cmd::GET_PROTOCOL_VERSION])?;
        expect_command(&response, cmd::GET_PROTOCOL_VERSION, 3)?;
        Ok(((response[1] as u16) << 8) | response[2] as u16)
    }

    fn read_layer_count(transport: &mut T) -> Result<u8, DeviceError> {
        let response = send_request(transport, &[cmd::GET_LAYER_COUNT])?;
        expect_command(&response, cmd::GET_LAYER_COUNT, 2)?;
        Ok(response[1])
    }

    fn ensure_writable(&self) -> Result<(), DeviceError> {
        if self.device.is_mq80_receiver() {
            return Err(DeviceError::WirelessWriteForbidden(format!(
                "{} 是 2.4G 接收器，请改用 USB 数据线连接（Fn+5）",
                self.device.display_name()
            )));
        }
        if !self.device.is_usb() {
            return Err(DeviceError::WirelessWriteForbidden(format!(
                "{} 的传输方式为「{}」，仅允许对 USB 有线设备写入",
                self.device.display_name(),
                self.device.transport
            )));
        }
        Ok(())
    }

    fn validate_keymap_shape(&self, keymap: &Keymap) -> Result<(), DeviceError> {
        if keymap.layers.len() != self.layer_count {
            return Err(DeviceError::InvalidShape(format!(
                "期望 {} 层，实际 {} 层",
                self.layer_count,
                keymap.layers.len()
            )));
        }
        let expected = self.profile.matrix_len();
        for (layer, values) in keymap.layers.iter().enumerate() {
            if values.len() != expected {
                return Err(DeviceError::InvalidShape(format!(
                    "第 {} 层期望 {} 个键位，实际 {} 个",
                    layer,
                    expected,
                    values.len()
                )));
            }
        }
        Ok(())
    }

    // MARK: Keymap

    /// Read every layer completely. Reads are chunked by layer with chunks of at
    /// most 28 bytes so a request never crosses a layer boundary.
    pub fn read_keymap(&mut self) -> Result<Keymap, DeviceError> {
        let mut layers = Vec::with_capacity(self.layer_count);
        for layer in 0..self.layer_count {
            let base = layer * self.layer_bytes;
            let mut raw = Vec::with_capacity(self.layer_bytes);
            let mut offset = 0usize;
            while offset < self.layer_bytes {
                let size = MAX_CHUNK_SIZE.min(self.layer_bytes - offset);
                let absolute = base + offset;
                let payload = [
                    cmd::KEYMAP_GET_BUFFER,
                    ((absolute >> 8) & 0xFF) as u8,
                    (absolute & 0xFF) as u8,
                    size as u8,
                ];
                let response = send_request(&mut self.transport, &payload)?;
                expect_command(&response, cmd::KEYMAP_GET_BUFFER, 4 + size)?;
                verify_echo_header(&response, &payload)?;
                raw.extend_from_slice(&response[4..4 + size]);
                offset += size;
            }
            if raw.len() != self.layer_bytes {
                return Err(DeviceError::InvalidShape(format!(
                    "第 {} 层读取到 {} 字节，期望 {} 字节",
                    layer,
                    raw.len(),
                    self.layer_bytes
                )));
            }
            let mut keycodes = Vec::with_capacity(self.profile.matrix_len());
            for pair in raw.as_chunks::<2>().0 {
                keycodes.push(((pair[0] as u16) << 8) | pair[1] as u16);
            }
            layers.push(keycodes);
        }
        Ok(Keymap::new(layers))
    }

    /// Write a complete desired keymap and optionally verify it by reading the
    /// whole keymap back.
    ///
    /// - MQ80: reads the current keymap, sends `0x05` only for changed
    ///   coordinates, never `0x13`, then verifies every coordinate.
    /// - Generic VIA: writes the flattened keymap with continuous 28-byte `0x13`
    ///   chunks, then verifies every coordinate.
    pub fn write_keymap(
        &mut self,
        desired: &Keymap,
        verify: bool,
        progress: Option<&mut dyn FnMut(f64)>,
    ) -> Result<WriteReport, DeviceError> {
        self.ensure_writable()?;
        self.validate_keymap_shape(desired)?;
        let current = self.read_keymap()?;
        self.write_keymap_against_current(&current, desired, verify, progress)
    }

    /// Re-read the device, require it to still match `baseline`, then write
    /// `desired`. The baseline check protects against concurrent edits or a
    /// different physical device.
    pub fn write_keymap_from_baseline(
        &mut self,
        baseline: &Keymap,
        desired: &Keymap,
        verify: bool,
        progress: Option<&mut dyn FnMut(f64)>,
    ) -> Result<WriteReport, DeviceError> {
        self.ensure_writable()?;
        self.validate_keymap_shape(baseline)?;
        self.validate_keymap_shape(desired)?;
        let current = self.read_keymap()?;
        if current.layers != baseline.layers {
            return Err(DeviceError::BaselineMismatch(first_differences_detail(
                baseline, &current,
            )));
        }
        self.write_keymap_against_current(&current, desired, verify, progress)
    }

    fn write_keymap_against_current(
        &mut self,
        current: &Keymap,
        desired: &Keymap,
        verify: bool,
        mut progress: Option<&mut dyn FnMut(f64)>,
    ) -> Result<WriteReport, DeviceError> {
        let changes = desired.differences(current);
        if self.per_key_write {
            self.write_per_key(&changes, &mut progress)?;
        } else {
            self.write_buffer_chunks(desired, &mut progress)?;
        }
        if let Some(callback) = progress.as_mut() {
            callback(1.0);
        }
        if verify {
            let read_back = self.read_keymap()?;
            if read_back.layers != desired.layers {
                return Err(DeviceError::VerificationFailed(first_differences_detail(
                    desired, &read_back,
                )));
            }
        }
        Ok(WriteReport {
            written: changes,
            verified: verify,
        })
    }

    /// MQ80 path: only changed coordinates are sent, one `0x05` each.
    fn write_per_key(
        &mut self,
        changes: &[KeyChange],
        progress: &mut Option<&mut dyn FnMut(f64)>,
    ) -> Result<(), DeviceError> {
        let total = changes.len().max(1);
        for (written, change) in changes.iter().enumerate() {
            let row = change.index / self.profile.cols;
            let col = change.index % self.profile.cols;
            let payload = [
                cmd::SET_KEYCODE,
                change.layer as u8,
                row as u8,
                col as u8,
                ((change.to >> 8) & 0xFF) as u8,
                (change.to & 0xFF) as u8,
            ];
            let response = send_request(&mut self.transport, &payload)?;
            expect_command(&response, cmd::SET_KEYCODE, payload.len())?;
            verify_full_echo(&response, &payload, cmd::SET_KEYCODE)?;
            let count = written + 1;
            if count % 32 == 0 && count < total {
                if let Some(callback) = progress.as_mut() {
                    callback(count as f64 / total as f64);
                }
            }
        }
        Ok(())
    }

    /// Generic VIA path: flatten all layers big-endian, write continuous chunks
    /// of up to 28 bytes with `0x13`.
    fn write_buffer_chunks(
        &mut self,
        desired: &Keymap,
        progress: &mut Option<&mut dyn FnMut(f64)>,
    ) -> Result<(), DeviceError> {
        let total = self.layer_count * self.layer_bytes;
        let mut raw = Vec::with_capacity(total);
        for layer in &desired.layers {
            for &value in layer {
                raw.push(((value >> 8) & 0xFF) as u8);
                raw.push((value & 0xFF) as u8);
            }
        }
        let mut offset = 0usize;
        while offset < total {
            let size = MAX_CHUNK_SIZE.min(total - offset);
            let mut payload = Vec::with_capacity(4 + size);
            payload.push(cmd::KEYMAP_SET_BUFFER);
            payload.push(((offset >> 8) & 0xFF) as u8);
            payload.push((offset & 0xFF) as u8);
            payload.push(size as u8);
            payload.extend_from_slice(&raw[offset..offset + size]);
            let response = send_request(&mut self.transport, &payload)?;
            expect_command(&response, cmd::KEYMAP_SET_BUFFER, 4)?;
            verify_echo_header(&response, &payload[..4])?;
            // Firmware may reply with either a full echo (32 bytes) or only the
            // 4-byte header echo. Any other partial length is malformed.
            if response.len() != 4 && response.len() < payload.len() {
                return Err(DeviceError::ShortResponse {
                    command: cmd::KEYMAP_SET_BUFFER,
                    expected: payload.len(),
                    actual: response.len(),
                    response,
                });
            }
            if response.len() >= payload.len() && response[..payload.len()] != payload[..] {
                return Err(DeviceError::EchoMismatch {
                    command: cmd::KEYMAP_SET_BUFFER,
                    expected: payload.clone(),
                    got: response,
                });
            }
            offset += size;
            if offset.is_multiple_of(112) || offset == total {
                if let Some(callback) = progress.as_mut() {
                    callback(offset as f64 / total.max(1) as f64);
                }
            }
        }
        Ok(())
    }

    // MARK: Lighting

    pub fn lighting_spec(&self) -> &crate::model::LightingSpec {
        &self.profile.lighting
    }

    /// Read the lighting fields declared by the profile's `LightingSpec`.
    /// Unsupported lighting returns all zeros without issuing requests.
    pub fn read_lighting(&mut self) -> Result<LightingState, DeviceError> {
        let spec = self.profile.lighting.clone();
        if !spec.is_supported() {
            return Ok(LightingState::ZERO);
        }
        let channel = spec.channel;
        let mut state = LightingState::ZERO;
        if spec.has_brightness {
            let values = self.custom_get(channel, 1, 1)?;
            state.brightness = values[0];
        }
        if spec.has_effect {
            let values = self.custom_get(channel, 2, 1)?;
            state.effect = values[0];
        }
        if spec.has_speed {
            let values = self.custom_get(channel, 3, 1)?;
            state.effect_speed = values[0];
        }
        if spec.has_color {
            let values = self.custom_get(channel, 4, 2)?;
            state.hue = values[0];
            state.saturation = values[1];
        }
        Ok(state)
    }

    /// Validate, write and optionally verify lighting. Only `0x07`/`0x09` are
    /// used and only for the fields enabled by the profile.
    pub fn apply_lighting(
        &mut self,
        state: &LightingState,
        verify: bool,
    ) -> Result<(), DeviceError> {
        self.ensure_writable()?;
        let spec = self.profile.lighting.clone();
        if !spec.is_supported() {
            return Ok(());
        }
        validate_lighting(&spec, state)?;
        let channel = spec.channel;
        if spec.has_brightness {
            self.custom_set(channel, 1, &[state.brightness])?;
        }
        if spec.has_effect {
            self.custom_set(channel, 2, &[state.effect])?;
        }
        if spec.has_speed {
            self.custom_set(channel, 3, &[state.effect_speed])?;
        }
        if spec.has_color {
            self.custom_set(channel, 4, &[state.hue, state.saturation])?;
        }
        self.custom_save(channel)?;

        if verify {
            let read_back = self.read_lighting()?;
            if !lighting_matches(&read_back, state, &spec) {
                return Err(DeviceError::VerificationFailed(format!(
                    "灯效回读不一致：期望 {}/{}/{}/{}/{}，实际 {}/{}/{}/{}/{}",
                    state.brightness,
                    state.effect,
                    state.effect_speed,
                    state.hue,
                    state.saturation,
                    read_back.brightness,
                    read_back.effect,
                    read_back.effect_speed,
                    read_back.hue,
                    read_back.saturation
                )));
            }
        }
        Ok(())
    }

    fn custom_get(
        &mut self,
        channel: u8,
        value_id: u8,
        min_values: usize,
    ) -> Result<Vec<u8>, DeviceError> {
        let payload = [cmd::CUSTOM_GET_VALUE, channel, value_id, 0x00];
        let response = send_request(&mut self.transport, &payload)?;
        expect_command(&response, cmd::CUSTOM_GET_VALUE, 3 + min_values)?;
        if response[1] != channel || response[2] != value_id {
            return Err(DeviceError::EchoMismatch {
                command: cmd::CUSTOM_GET_VALUE,
                expected: payload[..3].to_vec(),
                got: response[..3].to_vec(),
            });
        }
        Ok(response[3..].to_vec())
    }

    fn custom_set(&mut self, channel: u8, value_id: u8, values: &[u8]) -> Result<(), DeviceError> {
        let mut payload = Vec::with_capacity(3 + values.len());
        payload.push(cmd::CUSTOM_SET_VALUE);
        payload.push(channel);
        payload.push(value_id);
        payload.extend_from_slice(values);
        let response = send_request(&mut self.transport, &payload)?;
        expect_command(&response, cmd::CUSTOM_SET_VALUE, payload.len())?;
        verify_full_echo(&response, &payload, cmd::CUSTOM_SET_VALUE)?;
        Ok(())
    }

    fn custom_save(&mut self, channel: u8) -> Result<(), DeviceError> {
        // Match the shipped Swift controller: channel followed by zero padding.
        let payload = [cmd::CUSTOM_SAVE, channel, 0x00];
        let response = send_request(&mut self.transport, &payload)?;
        expect_command(&response, cmd::CUSTOM_SAVE, 2)?;
        if response[1] != channel {
            return Err(DeviceError::EchoMismatch {
                command: cmd::CUSTOM_SAVE,
                expected: payload[..2].to_vec(),
                got: response[..2].to_vec(),
            });
        }
        if response.len() >= 3 && response[2] != 0x00 {
            return Err(DeviceError::EchoMismatch {
                command: cmd::CUSTOM_SAVE,
                expected: payload.to_vec(),
                got: response[..3].to_vec(),
            });
        }
        Ok(())
    }

    // MARK: Macros (read-only)

    /// Read macro metadata and raw buffer. This crate exposes no macro write API.
    pub fn read_macros(&mut self) -> Result<MacrosBlob, DeviceError> {
        let count_response = send_request(&mut self.transport, &[cmd::MACRO_GET_COUNT])?;
        expect_command(&count_response, cmd::MACRO_GET_COUNT, 2)?;
        let count = count_response[1] as usize;

        let size_response = send_request(&mut self.transport, &[cmd::MACRO_GET_BUFFER_SIZE])?;
        expect_command(&size_response, cmd::MACRO_GET_BUFFER_SIZE, 3)?;
        let buffer_size = ((size_response[1] as usize) << 8) | size_response[2] as usize;
        if buffer_size == 0 || buffer_size > MAX_MACRO_BUFFER_SIZE {
            return Err(DeviceError::InvalidMacroBufferSize(buffer_size));
        }

        let mut data = Vec::with_capacity(buffer_size);
        let mut offset = 0usize;
        while offset < buffer_size {
            let size = MAX_CHUNK_SIZE.min(buffer_size - offset);
            let payload = [
                cmd::MACRO_GET_BUFFER,
                ((offset >> 8) & 0xFF) as u8,
                (offset & 0xFF) as u8,
                size as u8,
            ];
            let response = send_request(&mut self.transport, &payload)?;
            expect_command(&response, cmd::MACRO_GET_BUFFER, 4 + size)?;
            verify_echo_header(&response, &payload)?;
            data.extend_from_slice(&response[4..4 + size]);
            offset += size;
        }
        if data.len() != buffer_size {
            return Err(DeviceError::InvalidShape(format!(
                "宏缓冲区读取到 {} 字节，期望 {} 字节",
                data.len(),
                buffer_size
            )));
        }
        Ok(MacrosBlob {
            count,
            buffer_size,
            data,
        })
    }
}

fn send_request<T: Transport>(transport: &mut T, payload: &[u8]) -> Result<Vec<u8>, DeviceError> {
    if payload.is_empty() || payload.len() > REPORT_SIZE {
        return Err(DeviceError::InvalidRequest(format!(
            "报文长度 {} 超出 1–{} 字节范围",
            payload.len(),
            REPORT_SIZE
        )));
    }
    let mut report = [0u8; REPORT_SIZE];
    report[..payload.len()].copy_from_slice(payload);
    let response = transport.request(&report)?;
    if response.is_empty() {
        return Err(DeviceError::ShortResponse {
            command: payload[0],
            expected: 1,
            actual: 0,
            response,
        });
    }
    Ok(response)
}

fn expect_command(
    response: &[u8],
    expected_command: u8,
    minimum_length: usize,
) -> Result<(), DeviceError> {
    if response.len() < minimum_length {
        return Err(DeviceError::ShortResponse {
            command: expected_command,
            expected: minimum_length,
            actual: response.len(),
            response: response.to_vec(),
        });
    }
    if response[0] != expected_command {
        return Err(DeviceError::ProtocolMismatch {
            expected: expected_command,
            got: response.to_vec(),
        });
    }
    Ok(())
}

fn verify_echo_header(response: &[u8], request_prefix: &[u8]) -> Result<(), DeviceError> {
    if response.len() < request_prefix.len() || response[..request_prefix.len()] != *request_prefix
    {
        return Err(DeviceError::EchoMismatch {
            command: request_prefix[0],
            expected: request_prefix.to_vec(),
            got: response.to_vec(),
        });
    }
    Ok(())
}

fn verify_full_echo(response: &[u8], payload: &[u8], command: u8) -> Result<(), DeviceError> {
    if response.len() < payload.len() || response[..payload.len()] != *payload {
        return Err(DeviceError::EchoMismatch {
            command,
            expected: payload.to_vec(),
            got: response.to_vec(),
        });
    }
    Ok(())
}

fn validate_lighting(
    spec: &crate::model::LightingSpec,
    state: &LightingState,
) -> Result<(), DeviceError> {
    if spec.has_brightness && !spec.brightness_range.contains(&state.brightness) {
        return Err(DeviceError::InvalidValue(format!(
            "亮度 {} 超出范围 {}–{}",
            state.brightness,
            spec.brightness_range.start(),
            spec.brightness_range.end()
        )));
    }
    if spec.has_effect
        && !spec.effects.is_empty()
        && !spec
            .effects
            .iter()
            .any(|option| option.value == state.effect)
    {
        return Err(DeviceError::InvalidValue(format!(
            "灯效模式 {} 不在定义列表中",
            state.effect
        )));
    }
    if spec.has_speed && !spec.speed_range.contains(&state.effect_speed) {
        return Err(DeviceError::InvalidValue(format!(
            "灯效速度 {} 超出范围 {}–{}",
            state.effect_speed,
            spec.speed_range.start(),
            spec.speed_range.end()
        )));
    }
    Ok(())
}

fn lighting_matches(
    actual: &LightingState,
    expected: &LightingState,
    spec: &crate::model::LightingSpec,
) -> bool {
    (!spec.has_brightness || actual.brightness == expected.brightness)
        && (!spec.has_effect || actual.effect == expected.effect)
        && (!spec.has_speed || actual.effect_speed == expected.effect_speed)
        && (!spec.has_color
            || (actual.hue == expected.hue && actual.saturation == expected.saturation))
}
