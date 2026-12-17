use std::collections::VecDeque;

use crate::error::DeviceError;
use crate::model::{Keymap, LightingState, MAX_CHUNK_SIZE, MAX_MACRO_BUFFER_SIZE, REPORT_SIZE};
use crate::protocol::cmd;
use crate::transport::Transport;

/// Scripted transport fault returned instead of normal simulated behavior.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Simulate a missing response / timeout.
    Timeout,
    /// Return this exact raw response for the next request (e.g. a short packet
    /// or a malformed echo).
    Response(Vec<u8>),
    /// Return this exact raw response for the next request carrying `command`;
    /// other commands pass through normally.
    ResponseFor { command: u8, response: Vec<u8> },
}

/// In-memory VIA Raw HID device implementing the observed MQ80/generic command
/// set. Useful for tests and for trying the protocol layer without hardware.
/// It intentionally has no macro-write or destructive commands.
pub struct SimulatedTransport {
    rows: usize,
    cols: usize,
    layer_count: usize,
    protocol_version: u16,
    keymap: Vec<Vec<u16>>,
    lighting: LightingState,
    macro_count: usize,
    macro_buffer: Vec<u8>,
    ignore_keycode_writes: bool,
    ignore_lighting_writes: bool,
    requests: Vec<[u8; REPORT_SIZE]>,
    faults: VecDeque<Fault>,
}

impl SimulatedTransport {
    pub fn new(rows: usize, cols: usize, layer_count: usize) -> Self {
        Self {
            rows,
            cols,
            layer_count,
            protocol_version: 0x000B,
            keymap: vec![vec![0u16; rows * cols]; layer_count],
            lighting: LightingState::new(5, 1, 2, 0, 255),
            macro_count: 16,
            macro_buffer: vec![0xFF; 512],
            ignore_keycode_writes: false,
            ignore_lighting_writes: false,
            requests: Vec::new(),
            faults: VecDeque::new(),
        }
    }

    pub fn with_protocol_version(mut self, version: u16) -> Self {
        self.protocol_version = version;
        self
    }

    pub fn with_keycode(mut self, layer: usize, index: usize, value: u16) -> Self {
        self.set_flat_keycode(layer, index, value);
        self
    }

    pub fn with_lighting(mut self, lighting: LightingState) -> Self {
        self.lighting = lighting;
        self
    }

    pub fn with_macros(mut self, count: usize, buffer: Vec<u8>) -> Self {
        self.macro_count = count;
        self.macro_buffer = buffer;
        self
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn layer_count(&self) -> usize {
        self.layer_count
    }

    pub fn keymap(&self) -> Keymap {
        Keymap::new(self.keymap.clone())
    }

    pub fn keycode(&self, layer: usize, row: usize, col: usize) -> Option<u16> {
        self.keymap.get(layer)?.get(row * self.cols + col).copied()
    }

    pub fn set_keycode(&mut self, layer: usize, row: usize, col: usize, value: u16) -> bool {
        let cols = self.cols;
        match self
            .keymap
            .get_mut(layer)
            .and_then(|values| values.get_mut(row * cols + col))
        {
            Some(slot) => {
                *slot = value;
                true
            }
            None => false,
        }
    }

    pub fn set_flat_keycode(&mut self, layer: usize, index: usize, value: u16) -> bool {
        match self
            .keymap
            .get_mut(layer)
            .and_then(|values| values.get_mut(index))
        {
            Some(slot) => {
                *slot = value;
                true
            }
            None => false,
        }
    }

    pub fn lighting(&self) -> LightingState {
        self.lighting
    }

    pub fn set_lighting(&mut self, lighting: LightingState) {
        self.lighting = lighting;
    }

    pub fn macro_count(&self) -> usize {
        self.macro_count
    }

    pub fn macro_buffer(&self) -> &[u8] {
        &self.macro_buffer
    }

    pub fn set_macro_buffer(&mut self, buffer: Vec<u8>) {
        self.macro_buffer = buffer;
    }

    pub fn set_macro_count(&mut self, count: usize) {
        self.macro_count = count;
    }

    pub fn requests(&self) -> &[[u8; REPORT_SIZE]] {
        &self.requests
    }

    pub fn clear_requests(&mut self) {
        self.requests.clear();
    }

    pub fn push_fault(&mut self, fault: Fault) {
        self.faults.push_back(fault);
    }

    pub fn set_ignore_keycode_writes(&mut self, ignore: bool) {
        self.ignore_keycode_writes = ignore;
    }

    pub fn set_ignore_lighting_writes(&mut self, ignore: bool) {
        self.ignore_lighting_writes = ignore;
    }

    fn layer_bytes(&self) -> usize {
        self.rows * self.cols * 2
    }

    fn total_keymap_bytes(&self) -> usize {
        self.layer_count * self.layer_bytes()
    }

    fn flat_keymap_bytes(&self) -> Vec<u8> {
        let mut flat = Vec::with_capacity(self.total_keymap_bytes());
        for layer in &self.keymap {
            for &value in layer {
                flat.push(((value >> 8) & 0xFF) as u8);
                flat.push((value & 0xFF) as u8);
            }
        }
        flat
    }

    fn write_flat_bytes(&mut self, offset: usize, data: &[u8]) {
        let layer_bytes = self.layer_bytes();
        for (index, &byte) in data.iter().enumerate() {
            let absolute = offset + index;
            if absolute >= self.total_keymap_bytes() {
                break;
            }
            let layer = absolute / layer_bytes;
            let position = absolute % layer_bytes;
            let key_index = position / 2;
            let current = self.keymap[layer][key_index];
            let updated = if position.is_multiple_of(2) {
                ((byte as u16) << 8) | (current & 0x00FF)
            } else {
                (current & 0xFF00) | byte as u16
            };
            self.keymap[layer][key_index] = updated;
        }
    }

    fn handle(&mut self, report: &[u8; REPORT_SIZE]) -> Vec<u8> {
        let command = report[0];
        match command {
            cmd::GET_PROTOCOL_VERSION => padded(&[
                cmd::GET_PROTOCOL_VERSION,
                ((self.protocol_version >> 8) & 0xFF) as u8,
                (self.protocol_version & 0xFF) as u8,
            ]),
            cmd::GET_LAYER_COUNT => padded(&[cmd::GET_LAYER_COUNT, self.layer_count as u8]),
            cmd::KEYMAP_GET_BUFFER => {
                let offset = ((report[1] as usize) << 8) | report[2] as usize;
                let size = report[3] as usize;
                if size == 0 || size > MAX_CHUNK_SIZE || offset + size > self.total_keymap_bytes() {
                    return vec![0xFF; REPORT_SIZE];
                }
                let flat = self.flat_keymap_bytes();
                let mut response = Vec::with_capacity(4 + size);
                response.extend_from_slice(&report[..4]);
                response.extend_from_slice(&flat[offset..offset + size]);
                padded(&response)
            }
            cmd::KEYMAP_SET_BUFFER => {
                let offset = ((report[1] as usize) << 8) | report[2] as usize;
                let size = report[3] as usize;
                if size == 0 || size > MAX_CHUNK_SIZE || offset + size > self.total_keymap_bytes() {
                    return vec![0xFF; REPORT_SIZE];
                }
                if !self.ignore_keycode_writes {
                    let mut data = Vec::with_capacity(size);
                    data.extend_from_slice(&report[4..4 + size]);
                    self.write_flat_bytes(offset, &data);
                }
                report.to_vec()
            }
            cmd::SET_KEYCODE => {
                if report.len() >= 6 {
                    let layer = report[1] as usize;
                    let row = report[2] as usize;
                    let col = report[3] as usize;
                    let value = ((report[4] as u16) << 8) | report[5] as u16;
                    if !self.ignore_keycode_writes {
                        self.set_keycode(layer, row, col, value);
                    }
                }
                report.to_vec()
            }
            cmd::CUSTOM_GET_VALUE => {
                let channel = report[1];
                let value_id = report[2];
                let mut response = vec![cmd::CUSTOM_GET_VALUE, channel, value_id];
                if channel == 3 {
                    match value_id {
                        1 => response.push(self.lighting.brightness),
                        2 => response.push(self.lighting.effect),
                        3 => response.push(self.lighting.effect_speed),
                        4 => {
                            response.push(self.lighting.hue);
                            response.push(self.lighting.saturation);
                        }
                        _ => {}
                    }
                }
                padded(&response)
            }
            cmd::CUSTOM_SET_VALUE => {
                let channel = report[1];
                let value_id = report[2];
                if !self.ignore_lighting_writes && channel == 3 {
                    match value_id {
                        1 => self.lighting.brightness = report[3],
                        2 => self.lighting.effect = report[3],
                        3 => self.lighting.effect_speed = report[3],
                        4 => {
                            self.lighting.hue = report[3];
                            self.lighting.saturation = report[4];
                        }
                        _ => {}
                    }
                }
                report.to_vec()
            }
            cmd::CUSTOM_SAVE => report.to_vec(),
            cmd::MACRO_GET_COUNT => padded(&[cmd::MACRO_GET_COUNT, self.macro_count as u8]),
            cmd::MACRO_GET_BUFFER_SIZE => {
                let size = self.macro_buffer.len().min(0xFFFF);
                padded(&[
                    cmd::MACRO_GET_BUFFER_SIZE,
                    ((size >> 8) & 0xFF) as u8,
                    (size & 0xFF) as u8,
                ])
            }
            cmd::MACRO_GET_BUFFER => {
                let offset = ((report[1] as usize) << 8) | report[2] as usize;
                let size = report[3] as usize;
                if size == 0
                    || size > MAX_CHUNK_SIZE
                    || offset + size > self.macro_buffer.len()
                    || self.macro_buffer.len() > MAX_MACRO_BUFFER_SIZE
                {
                    return vec![0xFF; REPORT_SIZE];
                }
                let mut response = Vec::with_capacity(4 + size);
                response.extend_from_slice(&report[..4]);
                response.extend_from_slice(&self.macro_buffer[offset..offset + size]);
                padded(&response)
            }
            _ => vec![0xFF; REPORT_SIZE],
        }
    }
}

impl Transport for SimulatedTransport {
    fn request(&mut self, report: &[u8; REPORT_SIZE]) -> Result<Vec<u8>, DeviceError> {
        self.requests.push(*report);
        if matches!(
            self.faults.front(),
            Some(Fault::Timeout) | Some(Fault::Response(_))
        ) {
            if let Some(fault) = self.faults.pop_front() {
                return match fault {
                    Fault::Timeout => Err(DeviceError::Timeout { command: report[0] }),
                    Fault::Response(response) => Ok(response),
                    Fault::ResponseFor { .. } => unreachable!(),
                };
            }
        }
        if let Some(position) = self.faults.iter().position(
            |fault| matches!(fault, Fault::ResponseFor { command, .. } if *command == report[0]),
        ) {
            if let Some(Fault::ResponseFor { response, .. }) = self.faults.remove(position) {
                return Ok(response);
            }
        }
        Ok(self.handle(report))
    }
}

fn padded(bytes: &[u8]) -> Vec<u8> {
    let mut response = vec![0u8; REPORT_SIZE];
    let count = bytes.len().min(REPORT_SIZE);
    response[..count].copy_from_slice(&bytes[..count]);
    response
}
