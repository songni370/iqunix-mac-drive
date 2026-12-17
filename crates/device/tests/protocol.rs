use iqunix_device::{
    DeviceError, DeviceProfile, Fault, KeyChange, Keymap, LightingSpec, LightingState,
    SimulatedTransport, Transport, VIAController, VIADevice, MQ80_PRODUCT_ID,
    MQ80_RECEIVER_PRODUCT_ID, MQ80_VENDOR_ID,
};

fn mq80_device() -> VIADevice {
    VIADevice::new(
        "IQUNIX MQ80 KB",
        MQ80_VENDOR_ID,
        MQ80_PRODUCT_ID,
        0x0314_0000,
        "USB",
    )
}

fn receiver_device() -> VIADevice {
    VIADevice::new(
        "MQ80 2.4G Receiver",
        MQ80_VENDOR_ID,
        MQ80_RECEIVER_PRODUCT_ID,
        0x0314_0001,
        "USB",
    )
}

fn generic_device() -> VIADevice {
    VIADevice::new("Generic VIA Keyboard", 0x1234, 0x5678, 0x0010_0000, "USB")
}

fn mq80_profile() -> DeviceProfile {
    DeviceProfile::new(8, 16).with_lighting(LightingSpec::mq80())
}

fn generic_profile() -> DeviceProfile {
    DeviceProfile::new(4, 8)
}

fn open_mq80(sim: SimulatedTransport) -> VIAController<SimulatedTransport> {
    VIAController::open(sim, mq80_device(), mq80_profile()).expect("open MQ80 controller")
}

fn open_generic(sim: SimulatedTransport) -> VIAController<SimulatedTransport> {
    VIAController::open(sim, generic_device(), generic_profile()).expect("open generic controller")
}

fn command_log(controller: &VIAController<SimulatedTransport>) -> Vec<u8> {
    controller
        .transport()
        .requests()
        .iter()
        .map(|report| report[0])
        .collect()
}

#[test]
fn device_selection_and_identity() {
    let a = mq80_device();
    let b = generic_device();
    let devices = vec![a.clone(), b.clone()];

    assert_eq!(a.id(), "320F:5055:03140000");
    assert_eq!(a.display_name(), "IQUNIX MQ80 KB");
    assert!(a.is_mq80() && a.is_mq80_usb() && a.is_usb() && !a.is_wireless());

    let receiver = receiver_device();
    assert!(receiver.is_mq80_receiver() && receiver.is_wireless());
    assert_eq!(receiver.display_name(), "MQ80 2.4G Receiver");

    let bluetooth = VIADevice::new("BT Board", 0x1111, 0x2222, 1, "Bluetooth");
    assert!(bluetooth.is_wireless() && !bluetooth.is_usb());

    assert_eq!(
        iqunix_device::select_device(&[], None),
        Err(DeviceError::DeviceNotFound)
    );
    assert_eq!(
        iqunix_device::select_device(&devices[..1], None),
        Ok(&devices[0])
    );
    assert_eq!(
        iqunix_device::select_device(&devices, None),
        Err(DeviceError::AmbiguousDevice(devices.clone()))
    );
    assert_eq!(
        iqunix_device::select_device(&devices, Some(&b)),
        Ok(&devices[1])
    );
    let unknown = VIADevice::new("Other", 0x9999, 0x9999, 9, "USB");
    assert_eq!(
        iqunix_device::select_device(&devices, Some(&unknown)),
        Err(DeviceError::DeviceNotFound)
    );

    assert!(DeviceProfile::new(0, 8).validate().is_err());
    assert!(DeviceProfile::new(33, 8).validate().is_err());
    assert!(DeviceProfile::new(8, 8).validate().is_ok());
}

#[test]
fn connect_reads_protocol_and_layer_count() {
    let sim = SimulatedTransport::new(8, 16, 4);
    let controller = open_mq80(sim);
    assert_eq!(controller.info().protocol_version, 0x000B);
    assert_eq!(controller.info().layer_count, 4);
    assert_eq!(controller.info().rows, 8);
    assert_eq!(controller.info().cols, 16);
    assert_eq!(controller.info().product, "IQUNIX MQ80 KB");
    assert!(controller.uses_per_key_write());
    assert_eq!(controller.device(), &mq80_device());

    let requests = controller.transport().requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0][0], 0x01);
    assert_eq!(requests[1][0], 0x11);
    assert!(requests[0][1..].iter().all(|&b| b == 0));
}

#[test]
fn connect_rejects_bad_protocol_and_layer_count() {
    let sim = SimulatedTransport::new(8, 16, 4).with_protocol_version(8);
    let err = VIAController::open(sim, mq80_device(), mq80_profile())
        .err()
        .unwrap();
    assert_eq!(err, DeviceError::UnsupportedProtocol(8));

    let mut sim = SimulatedTransport::new(8, 16, 4);
    sim.push_fault(Fault::Response(vec![0x01, 0x00]));
    let err = VIAController::open(sim, mq80_device(), mq80_profile())
        .err()
        .unwrap();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x01,
            expected: 3,
            actual: 2,
            ..
        }
    ));

    let mut sim = SimulatedTransport::new(8, 16, 4);
    sim.push_fault(Fault::Response(vec![0x02, 0x00, 0x0B]));
    let err = VIAController::open(sim, mq80_device(), mq80_profile())
        .err()
        .unwrap();
    assert!(matches!(
        err,
        DeviceError::ProtocolMismatch { expected: 0x01, .. }
    ));

    let sim = SimulatedTransport::new(8, 16, 0);
    let err = VIAController::open(sim, mq80_device(), mq80_profile())
        .err()
        .unwrap();
    assert_eq!(err, DeviceError::InvalidLayerCount(0));

    let sim = SimulatedTransport::new(8, 16, 9);
    let err = VIAController::open(sim, mq80_device(), mq80_profile())
        .err()
        .unwrap();
    assert_eq!(err, DeviceError::InvalidLayerCount(9));

    let mut sim = SimulatedTransport::new(8, 16, 4);
    sim.push_fault(Fault::ResponseFor {
        command: 0x11,
        response: vec![0x11],
    });
    let err = VIAController::open(sim, mq80_device(), mq80_profile())
        .err()
        .unwrap();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x11,
            expected: 2,
            actual: 1,
            ..
        }
    ));

    let mut sim = SimulatedTransport::new(8, 16, 4);
    sim.push_fault(Fault::Timeout);
    let err = VIAController::open(sim, mq80_device(), mq80_profile())
        .err()
        .unwrap();
    assert_eq!(err, DeviceError::Timeout { command: 0x01 });
}

#[test]
fn read_full_keymap_with_layer_chunk_boundaries() {
    let mut sim = SimulatedTransport::new(8, 16, 4);
    for layer in 0..4 {
        for index in 0..128 {
            sim.set_flat_keycode(layer, index, ((layer as u16) << 12) | index as u16);
        }
    }
    let expected = sim.keymap();
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    let keymap = controller.read_keymap().unwrap();
    assert_eq!(keymap, expected);
    assert_eq!(keymap.layers.len(), 4);
    assert!(keymap.layers.iter().all(|layer| layer.len() == 128));

    let requests = controller.transport().requests();
    assert_eq!(requests.len(), 40);
    assert!(requests.iter().all(|r| r[0] == 0x12));
    for layer in 0..4usize {
        let base = layer * 256;
        let layer_requests = &requests[layer * 10..(layer + 1) * 10];
        for (chunk_index, request) in layer_requests.iter().enumerate() {
            let offset = ((request[1] as usize) << 8) | request[2] as usize;
            let size = request[3] as usize;
            assert_eq!(offset, base + chunk_index * 28);
            assert_eq!(size, if chunk_index == 9 { 4 } else { 28 });
            assert!(size <= 28);
            assert!(offset + size <= base + 256, "chunk crossed layer boundary");
            assert!(request[4..].iter().all(|&b| b == 0));
        }
    }
}

#[test]
fn read_keymap_short_and_malformed_packets_error() {
    let mut sim = SimulatedTransport::new(8, 16, 4);
    sim.set_flat_keycode(0, 0, 0x0004);
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    // 31 bytes instead of 4 + 28 = 32: must not zero-pad the missing byte.
    let mut short = vec![0x12, 0x00, 0x00, 28];
    short.resize(31, 0);
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x12,
        response: short,
    });
    let err = controller.read_keymap().unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x12,
            expected: 32,
            actual: 31,
            ..
        }
    ));

    // Wrong echo offset in the 0x12 header.
    let mut bad_echo = vec![0x12, 0x00, 0x01, 28];
    bad_echo.resize(32, 0);
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x12,
        response: bad_echo,
    });
    let err = controller.read_keymap().unwrap_err();
    assert!(matches!(
        err,
        DeviceError::EchoMismatch { command: 0x12, .. }
    ));

    // Wrong command id.
    let mut wrong_command = vec![0x13, 0x00, 0x00, 28];
    wrong_command.resize(32, 0);
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x12,
        response: wrong_command,
    });
    let err = controller.read_keymap().unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ProtocolMismatch { expected: 0x12, .. }
    ));

    // Empty response is reported as a short packet, not padded.
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x12,
        response: Vec::new(),
    });
    let err = controller.read_keymap().unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x12,
            expected: 1,
            actual: 0,
            ..
        }
    ));

    // Timeout on a keymap read.
    controller.transport_mut().push_fault(Fault::Timeout);
    let err = controller.read_keymap().unwrap_err();
    assert_eq!(err, DeviceError::Timeout { command: 0x12 });
}

#[test]
fn mq80_diff_write_only_sends_0x05_for_changed_coordinates_and_verifies_all() {
    let mut sim = SimulatedTransport::new(8, 16, 4);
    for layer in 0..4 {
        for index in 0..128 {
            sim.set_flat_keycode(layer, index, ((layer as u16) << 12) | index as u16);
        }
    }
    let initial = sim.keymap();
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    let mut desired = initial.clone();
    // Layer 0, row 3, col 0 (flat index 48) -> 0x0004 (one visible key).
    assert!(desired.set(0, 3 * 16, 0x0004));
    // Layer 1, flat index 120 (row 7, col 8), an otherwise unused matrix slot.
    assert!(desired.set(1, 120, 0x1234));

    let mut progress = Vec::new();
    let report = controller
        .write_keymap(&desired, true, Some(&mut |value| progress.push(value)))
        .unwrap();
    assert!(report.verified);
    assert_eq!(
        report.written,
        vec![
            KeyChange::new(0, 48, 0x0030, 0x0004),
            KeyChange::new(1, 120, 0x1078, 0x1234),
        ]
    );
    assert!(!progress.is_empty());
    assert_eq!(*progress.last().unwrap(), 1.0);

    let requests = controller.transport().requests();
    let keymap_gets = requests.iter().filter(|r| r[0] == 0x12).count();
    let per_key = requests.iter().filter(|r| r[0] == 0x05).count();
    let buffer_writes = requests.iter().filter(|r| r[0] == 0x13).count();
    assert_eq!(keymap_gets, 80, "baseline read + full verification read");
    assert_eq!(per_key, 2);
    assert_eq!(buffer_writes, 0, "MQ80 must never send 0x13");

    let writes: Vec<&[u8; 32]> = requests.iter().filter(|r| r[0] == 0x05).collect();
    assert_eq!(&writes[0][..6], &[0x05, 0, 3, 0, 0x00, 0x04]);
    assert_eq!(&writes[1][..6], &[0x05, 1, 7, 8, 0x12, 0x34]);
    assert!(writes.iter().all(|r| r[6..].iter().all(|&b| b == 0)));

    // The simulated device ended up with exactly the desired keymap; 510 of 512
    // coordinates were never written and retained their original values.
    let final_keymap = controller.transport().keymap();
    assert_eq!(final_keymap, desired);
    let unchanged = final_keymap
        .layers
        .iter()
        .flatten()
        .zip(initial.layers.iter().flatten())
        .filter(|(after, before)| after == before)
        .count();
    assert_eq!(unchanged, 510);
}

#[test]
fn mq80_zero_diff_sends_no_writes_and_baseline_mismatch_aborts() {
    let mut sim = SimulatedTransport::new(8, 16, 4);
    sim.set_flat_keycode(0, 0, 0x0004);
    let baseline = sim.keymap();
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    let report = controller.write_keymap(&baseline, true, None).unwrap();
    assert!(report.written.is_empty());
    assert!(report.verified);
    let requests = controller.transport().requests();
    assert_eq!(requests.len(), 80);
    assert!(requests.iter().all(|r| r[0] == 0x12));

    // Device still holds baseline, so a wrong baseline aborts before any write.
    let mut wrong_baseline = baseline.clone();
    wrong_baseline.set(0, 0, 0x0005);
    controller.transport_mut().clear_requests();
    let err = controller
        .write_keymap_from_baseline(&wrong_baseline, &baseline, true, None)
        .unwrap_err();
    assert!(matches!(err, DeviceError::BaselineMismatch(_)));
    let requests = controller.transport().requests();
    assert_eq!(requests.len(), 40);
    assert!(requests.iter().all(|r| r[0] == 0x12));

    controller.transport_mut().clear_requests();
    let mut desired = baseline.clone();
    desired.set(2, 7, 0x5678);
    let report = controller
        .write_keymap_from_baseline(&baseline, &desired, true, None)
        .unwrap();
    assert_eq!(report.written.len(), 1);
    let requests = controller.transport().requests();
    assert_eq!(requests.iter().filter(|r| r[0] == 0x05).count(), 1);
    assert_eq!(requests.iter().filter(|r| r[0] == 0x13).count(), 0);
    assert_eq!(controller.transport().keycode(2, 0, 7), Some(0x5678));
}

#[test]
fn mq80_write_rejects_bad_echo_and_verification_mismatch() {
    let sim = SimulatedTransport::new(8, 16, 4);
    let baseline = sim.keymap();
    let mut desired = baseline.clone();
    desired.set(0, 0, 0x0004);
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    // Short 0x05 response.
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x05,
        response: vec![0x05, 0, 0, 0],
    });
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x05,
            expected: 6,
            actual: 4,
            ..
        }
    ));

    // Full-length 0x05 response with a wrong echo keycode.
    let mut wrong_echo = vec![0x05, 0, 0, 0, 0x00, 0x00];
    wrong_echo.resize(32, 0);
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x05,
        response: wrong_echo,
    });
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(
        err,
        DeviceError::EchoMismatch { command: 0x05, .. }
    ));

    // Wrong command in response.
    let mut wrong_command = vec![0x13, 0, 0, 0, 0x00, 0x04];
    wrong_command.resize(32, 0);
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x05,
        response: wrong_command,
    });
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ProtocolMismatch { expected: 0x05, .. }
    ));

    // Device acknowledges but does not actually store the new keycode.
    controller.transport_mut().set_ignore_keycode_writes(true);
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(err, DeviceError::VerificationFailed(_)));
    assert_eq!(controller.transport().keycode(0, 0, 0), Some(0));

    // Without verification the write returns success without a read-back.
    controller.transport_mut().clear_requests();
    let report = controller.write_keymap(&desired, false, None).unwrap();
    assert!(!report.verified);
    assert_eq!(report.written.len(), 1);
    let requests = controller.transport().requests();
    assert_eq!(requests.iter().filter(|r| r[0] == 0x12).count(), 40);
    assert_eq!(requests.iter().filter(|r| r[0] == 0x05).count(), 1);
}

#[test]
fn generic_via_uses_continuous_0x13_chunks_and_verifies() {
    let mut sim = SimulatedTransport::new(4, 8, 4);
    for layer in 0..4 {
        for index in 0..32 {
            sim.set_flat_keycode(layer, index, ((layer as u16) << 8) | index as u16);
        }
    }
    let initial = sim.keymap();
    let mut controller = open_generic(sim);
    assert!(!controller.uses_per_key_write());
    controller.transport_mut().clear_requests();

    let mut desired = initial.clone();
    // Changes on both sides of layer boundaries; generic path rewrites the full
    // flattened buffer.
    desired.set(0, 31, 0x00AA);
    desired.set(1, 0, 0x00BB);
    desired.set(3, 31, 0x00CC);

    let mut progress = Vec::new();
    let report = controller
        .write_keymap(&desired, true, Some(&mut |value| progress.push(value)))
        .unwrap();
    assert!(report.verified);
    assert_eq!(report.written.len(), 3);
    assert_eq!(*progress.last().unwrap(), 1.0);

    let requests = controller.transport().requests();
    let writes: Vec<&[u8; 32]> = requests.iter().filter(|r| r[0] == 0x13).collect();
    assert_eq!(writes.len(), 10, "256 bytes / 28-byte chunks");
    assert!(requests.iter().all(|r| r[0] != 0x05));
    // Baseline read (3 chunks/layer * 4 layers = 12) + 10 writes + verify 12.
    assert_eq!(requests.iter().filter(|r| r[0] == 0x12).count(), 24);

    let mut expected_flat = Vec::new();
    for layer in &desired.layers {
        for &value in layer {
            expected_flat.extend_from_slice(&value.to_be_bytes());
        }
    }
    let mut offset = 0usize;
    for (index, request) in writes.iter().enumerate() {
        let reported_offset = ((request[1] as usize) << 8) | request[2] as usize;
        let size = request[3] as usize;
        assert_eq!(reported_offset, offset);
        assert_eq!(size, if index == 9 { 4 } else { 28 });
        assert_eq!(&request[4..4 + size], &expected_flat[offset..offset + size]);
        assert!(request[4 + size..].iter().all(|&b| b == 0));
        offset += size;
    }
    assert_eq!(offset, 256);
    // Continuous chunks cross layer boundaries because 28 does not divide 64.
    let write_offsets: Vec<usize> = writes
        .iter()
        .map(|r| ((r[1] as usize) << 8) | r[2] as usize)
        .collect();
    assert_eq!(
        write_offsets,
        vec![0, 28, 56, 84, 112, 140, 168, 196, 224, 252]
    );
    assert_eq!(controller.transport().keymap(), desired);
}

#[test]
fn generic_via_errors_on_short_packet_bad_echo_and_readback_mismatch() {
    let sim = SimulatedTransport::new(4, 8, 4);
    let baseline = sim.keymap();
    let mut desired = baseline.clone();
    desired.set(0, 0, 0x0004);
    let mut controller = open_generic(sim);
    controller.transport_mut().clear_requests();

    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x13,
        response: vec![0x13, 0x00, 0x00],
    });
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x13,
            expected: 4,
            actual: 3,
            ..
        }
    ));

    let mut bad_header = vec![0x13, 0x00, 0x01, 28];
    bad_header.resize(32, 0);
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x13,
        response: bad_header,
    });
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(
        err,
        DeviceError::EchoMismatch { command: 0x13, .. }
    ));

    let mut bad_data = vec![0x13, 0x00, 0x00, 28];
    bad_data.resize(32, 0xFF);
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x13,
        response: bad_data,
    });
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(
        err,
        DeviceError::EchoMismatch { command: 0x13, .. }
    ));

    controller.transport_mut().set_ignore_keycode_writes(true);
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(err, DeviceError::VerificationFailed(_)));

    // Invalid shape is rejected before touching the transport.
    controller.transport_mut().set_ignore_keycode_writes(false);
    controller.transport_mut().clear_requests();
    let mut short_layer = desired.clone();
    short_layer.layers[0].pop();
    let err = controller
        .write_keymap(&short_layer, true, None)
        .unwrap_err();
    assert!(matches!(err, DeviceError::InvalidShape(_)));
    assert!(controller.transport().requests().is_empty());
}

#[test]
fn mq80_lighting_read_write_and_verify() {
    let sim = SimulatedTransport::new(8, 16, 4).with_lighting(LightingState::new(5, 1, 2, 0, 255));
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    let state = controller.read_lighting().unwrap();
    assert_eq!(state, LightingState::new(5, 1, 2, 0, 255));
    let requests = controller.transport().requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(&requests[0][..4], &[0x08, 3, 1, 0]);
    assert_eq!(&requests[1][..4], &[0x08, 3, 2, 0]);
    assert_eq!(&requests[2][..4], &[0x08, 3, 3, 0]);
    assert_eq!(&requests[3][..4], &[0x08, 3, 4, 0]);
    assert!(requests.iter().all(|r| r[4..].iter().all(|&b| b == 0)));

    let desired = LightingState::new(7, 5, 3, 120, 200);
    controller.transport_mut().clear_requests();
    controller.apply_lighting(&desired, true).unwrap();
    assert_eq!(controller.transport().lighting(), desired);

    let requests = controller.transport().requests();
    assert_eq!(
        command_log(&controller),
        vec![0x07, 0x07, 0x07, 0x07, 0x09, 0x08, 0x08, 0x08, 0x08]
    );
    assert_eq!(&requests[0][..4], &[0x07, 3, 1, 7]);
    assert_eq!(&requests[1][..4], &[0x07, 3, 2, 5]);
    assert_eq!(&requests[2][..4], &[0x07, 3, 3, 3]);
    assert_eq!(&requests[3][..5], &[0x07, 3, 4, 120, 200]);
    assert_eq!(&requests[4][..3], &[0x09, 3, 0]);
    assert!(requests[0][4..].iter().all(|&b| b == 0));
    assert!(requests[2][4..].iter().all(|&b| b == 0));
    assert!(requests[3][5..].iter().all(|&b| b == 0));

    // verify = false stops right after custom save (no 0x08 read-back).
    controller.transport_mut().clear_requests();
    let desired2 = LightingState::new(4, 6, 1, 50, 100);
    controller.apply_lighting(&desired2, false).unwrap();
    assert_eq!(command_log(&controller), vec![0x07, 0x07, 0x07, 0x07, 0x09]);
}

#[test]
fn mq80_lighting_rejects_invalid_short_echo_and_readback_mismatch() {
    let sim = SimulatedTransport::new(8, 16, 4).with_lighting(LightingState::new(5, 1, 2, 0, 255));
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    // Short get response (missing value byte).
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x08,
        response: vec![0x08, 3, 1],
    });
    let err = controller.read_lighting().unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x08,
            expected: 4,
            actual: 3,
            ..
        }
    ));

    // Wrong channel echo on get.
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x08,
        response: vec![0x08, 4, 1, 5],
    });
    let err = controller.read_lighting().unwrap_err();
    assert!(matches!(
        err,
        DeviceError::EchoMismatch { command: 0x08, .. }
    ));

    // Wrong command in get response.
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x08,
        response: vec![0x07, 3, 1, 5],
    });
    let err = controller.read_lighting().unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ProtocolMismatch { expected: 0x08, .. }
    ));

    // Color get needs two bytes (hue + saturation): use a color-only profile.
    let color_only_profile = DeviceProfile::new(8, 16).with_lighting(LightingSpec {
        channel: 3,
        label: "Color".into(),
        has_brightness: false,
        brightness_range: 0..=255,
        has_effect: false,
        effects: Vec::new(),
        has_speed: false,
        speed_range: 0..=0,
        has_color: true,
    });
    let mut color_sim = SimulatedTransport::new(8, 16, 4);
    color_sim.set_lighting(LightingState::new(0, 0, 0, 12, 34));
    let mut color_controller =
        VIAController::open(color_sim, mq80_device(), color_only_profile).unwrap();
    color_controller
        .transport_mut()
        .push_fault(Fault::ResponseFor {
            command: 0x08,
            response: vec![0x08, 3, 4, 12],
        });
    let err = color_controller.read_lighting().unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x08,
            expected: 5,
            actual: 4,
            ..
        }
    ));

    // Invalid values are rejected before any command is sent.
    controller.transport_mut().clear_requests();
    let err = controller
        .apply_lighting(&LightingState::new(10, 1, 2, 0, 255), true)
        .unwrap_err();
    assert!(matches!(err, DeviceError::InvalidValue(_)));
    let err = controller
        .apply_lighting(&LightingState::new(5, 19, 2, 0, 255), true)
        .unwrap_err();
    assert!(matches!(err, DeviceError::InvalidValue(_)));
    let err = controller
        .apply_lighting(&LightingState::new(5, 1, 5, 0, 255), true)
        .unwrap_err();
    assert!(matches!(err, DeviceError::InvalidValue(_)));
    assert!(controller.transport().requests().is_empty());

    // Short / mismatched 0x07 echo.
    controller.transport_mut().clear_requests();
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x07,
        response: vec![0x07, 3, 1],
    });
    let err = controller
        .apply_lighting(&LightingState::new(5, 1, 2, 0, 255), false)
        .unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x07,
            expected: 4,
            ..
        }
    ));

    let mut wrong_echo = vec![0x07, 3, 1, 6];
    wrong_echo.resize(32, 0);
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x07,
        response: wrong_echo,
    });
    let err = controller
        .apply_lighting(&LightingState::new(5, 1, 2, 0, 255), false)
        .unwrap_err();
    assert!(matches!(
        err,
        DeviceError::EchoMismatch { command: 0x07, .. }
    ));

    // Save echo wrong channel.
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x09,
        response: vec![0x09, 2, 1],
    });
    let desired = LightingState::new(5, 1, 2, 0, 255);
    let err = controller.apply_lighting(&desired, false).unwrap_err();
    assert!(matches!(
        err,
        DeviceError::EchoMismatch { command: 0x09, .. }
    ));

    // Device acknowledges writes but read-back differs.
    controller.transport_mut().set_ignore_lighting_writes(true);
    let desired = LightingState::new(8, 4, 3, 10, 20);
    let err = controller.apply_lighting(&desired, true).unwrap_err();
    assert!(matches!(err, DeviceError::VerificationFailed(_)));
}

#[test]
fn unsupported_lighting_is_noop_without_requests() {
    let mut sim = SimulatedTransport::new(8, 16, 4);
    sim.set_lighting(LightingState::new(5, 1, 2, 0, 255));
    let mut controller =
        VIAController::open(sim, mq80_device(), DeviceProfile::new(8, 16)).unwrap();
    controller.transport_mut().clear_requests();
    assert_eq!(controller.read_lighting().unwrap(), LightingState::ZERO);
    controller
        .apply_lighting(&LightingState::new(3, 2, 1, 4, 5), true)
        .unwrap();
    assert!(controller.transport().requests().is_empty());
}

#[test]
fn macros_are_read_only_and_chunked() {
    let buffer: Vec<u8> = (0..60).map(|i| (i * 3) as u8).collect();
    let sim = SimulatedTransport::new(8, 16, 4).with_macros(3, buffer.clone());
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    let blob = controller.read_macros().unwrap();
    assert_eq!(blob.count, 3);
    assert_eq!(blob.buffer_size, 60);
    assert_eq!(blob.data, buffer);

    let requests = controller.transport().requests();
    assert_eq!(command_log(&controller), vec![0x0C, 0x0D, 0x0E, 0x0E, 0x0E]);
    assert_eq!(&requests[2][..4], &[0x0E, 0, 0, 28]);
    assert_eq!(&requests[3][..4], &[0x0E, 0, 28, 28]);
    assert_eq!(&requests[4][..4], &[0x0E, 0, 56, 4]);
    assert!(requests[2][4 + 28..].iter().all(|&b| b == 0));

    // 512-byte buffer uses 19 chunks (18 * 28 + 8).
    let mut sim = SimulatedTransport::new(8, 16, 4);
    sim.set_macro_buffer(vec![0xFF; 512]);
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();
    let blob = controller.read_macros().unwrap();
    assert_eq!(blob.buffer_size, 512);
    assert_eq!(blob.data.len(), 512);
    assert_eq!(blob.count, 16);
    let requests = controller.transport().requests();
    assert_eq!(requests.iter().filter(|r| r[0] == 0x0E).count(), 19);
    assert_eq!(&requests[20][..4], &[0x0E, 0x01, 0xF8, 8]);
    assert!(requests.iter().all(|r| matches!(r[0], 0x0C..=0x0E)));
}

#[test]
fn macros_error_on_bad_metadata_short_chunks_and_bad_echo() {
    let count_fault = {
        let mut sim = SimulatedTransport::new(8, 16, 4);
        sim.push_fault(Fault::ResponseFor {
            command: 0x0C,
            response: vec![0x0C],
        });
        let mut controller = open_mq80(sim);
        controller.read_macros().unwrap_err()
    };
    assert!(matches!(
        count_fault,
        DeviceError::ShortResponse {
            command: 0x0C,
            expected: 2,
            actual: 1,
            ..
        }
    ));

    let wrong_count_command = {
        let mut sim = SimulatedTransport::new(8, 16, 4);
        sim.push_fault(Fault::ResponseFor {
            command: 0x0C,
            response: vec![0x0D, 0x10],
        });
        let mut controller = open_mq80(sim);
        controller.read_macros().unwrap_err()
    };
    assert!(matches!(
        wrong_count_command,
        DeviceError::ProtocolMismatch { expected: 0x0C, .. }
    ));

    let zero_size = {
        let sim = SimulatedTransport::new(8, 16, 4).with_macros(16, Vec::new());
        let mut controller = open_mq80(sim);
        controller.read_macros().unwrap_err()
    };
    assert_eq!(zero_size, DeviceError::InvalidMacroBufferSize(0));

    let oversized = {
        let sim = SimulatedTransport::new(8, 16, 4).with_macros(16, vec![0u8; 4097]);
        let mut controller = open_mq80(sim);
        controller.read_macros().unwrap_err()
    };
    assert_eq!(oversized, DeviceError::InvalidMacroBufferSize(4097));

    let short_chunk = {
        let mut sim = SimulatedTransport::new(8, 16, 4);
        sim.push_fault(Fault::ResponseFor {
            command: 0x0E,
            response: vec![0x0E, 0, 0, 28, 1, 2, 3],
        });
        let mut controller = open_mq80(sim);
        controller.read_macros().unwrap_err()
    };
    assert!(matches!(
        short_chunk,
        DeviceError::ShortResponse {
            command: 0x0E,
            expected: 32,
            actual: 7,
            ..
        }
    ));

    let bad_echo = {
        let mut sim = SimulatedTransport::new(8, 16, 4);
        sim.push_fault(Fault::ResponseFor {
            command: 0x0E,
            response: {
                let mut response = vec![0x0E, 0, 4, 28];
                response.resize(32, 0);
                response
            },
        });
        let mut controller = open_mq80(sim);
        controller.read_macros().unwrap_err()
    };
    assert!(matches!(
        bad_echo,
        DeviceError::EchoMismatch { command: 0x0E, .. }
    ));
}

#[test]
fn wireless_and_non_usb_writes_are_forbidden_but_reads_work() {
    let mut sim = SimulatedTransport::new(8, 16, 4);
    sim.set_flat_keycode(0, 0, 0x0004);
    let mut controller = VIAController::open(sim, receiver_device(), mq80_profile()).unwrap();
    controller.transport_mut().clear_requests();

    // Reads are allowed for diagnostics.
    let keymap = controller.read_keymap().unwrap();
    assert_eq!(keymap.get(0, 0), Some(0x0004));
    assert_eq!(
        controller.read_lighting().unwrap(),
        LightingState::new(5, 1, 2, 0, 255)
    );
    assert_eq!(controller.read_macros().unwrap().buffer_size, 512);

    controller.transport_mut().clear_requests();
    let mut desired = keymap.clone();
    desired.set(0, 0, 0x0005);
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(err, DeviceError::WirelessWriteForbidden(_)));
    let err = controller
        .write_keymap_from_baseline(&keymap, &desired, true, None)
        .unwrap_err();
    assert!(matches!(err, DeviceError::WirelessWriteForbidden(_)));
    let err = controller
        .apply_lighting(&LightingState::new(1, 2, 3, 4, 5), true)
        .unwrap_err();
    assert!(matches!(err, DeviceError::WirelessWriteForbidden(_)));
    assert!(controller.transport().requests().is_empty());

    // Non-USB transport is also rejected even with a generic VIA device.
    let bt_device = VIADevice::new("BT VIA", 0x1234, 0x5678, 7, "Bluetooth");
    let mut controller = VIAController::open(
        SimulatedTransport::new(4, 8, 4),
        bt_device,
        generic_profile(),
    )
    .unwrap();
    controller.transport_mut().clear_requests();
    let desired = Keymap::new(vec![vec![0; 32]; 4]);
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(err, DeviceError::WirelessWriteForbidden(_)));
    assert!(controller.transport().requests().is_empty());
}

#[test]
fn shape_validation_rejects_wrong_layers_and_layer_lengths() {
    let sim = SimulatedTransport::new(8, 16, 4);
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    let three_layers = Keymap::new(vec![vec![0; 128]; 3]);
    let five_layers = Keymap::new(vec![vec![0; 128]; 5]);
    let short_layer = Keymap::new(vec![vec![0; 127], vec![0; 128], vec![0; 128], vec![0; 128]]);
    let long_layer = Keymap::new(vec![vec![0; 129], vec![0; 128], vec![0; 128], vec![0; 128]]);

    for bad in [three_layers, five_layers, short_layer, long_layer] {
        let err = controller.write_keymap(&bad, true, None).unwrap_err();
        assert!(matches!(err, DeviceError::InvalidShape(_)));
        let err = controller
            .write_keymap_from_baseline(&bad, &bad, true, None)
            .unwrap_err();
        assert!(matches!(err, DeviceError::InvalidShape(_)));
    }
    assert!(controller.transport().requests().is_empty());
}

#[test]
fn simulated_transport_echoes_raw_reports_and_timeouts_are_reported() {
    let mut sim = SimulatedTransport::new(8, 16, 4);
    let mut report = [0u8; 32];
    report[0] = 0x01;
    let response = sim.request(&report).unwrap();
    assert_eq!(response.len(), 32);
    assert_eq!(&response[..3], &[0x01, 0x00, 0x0B]);

    sim.push_fault(Fault::Timeout);
    let err = sim.request(&report).unwrap_err();
    assert_eq!(err, DeviceError::Timeout { command: 0x01 });
}

#[test]
fn unknown_connection_transports_reject_all_writes_without_requests() {
    // Missing / empty, SPI and an unrecognized transport string are all treated
    // as unknown connections: reads work, writes are refused before any frame.
    for transport in ["", "SPI", "Unknown", "Bluetooth Low Energy"] {
        let device = VIADevice::new("Unknown VIA", 0x1234, 0x5678, 0x42, transport);
        assert!(!device.is_usb());
        assert!(device.is_wireless());

        let mut sim = SimulatedTransport::new(4, 8, 4);
        sim.set_flat_keycode(0, 0, 0x0004);
        let mut controller = VIAController::open(
            sim,
            device,
            DeviceProfile::new(4, 8).with_lighting(LightingSpec::mq80()),
        )
        .unwrap();
        controller.transport_mut().clear_requests();

        let baseline = controller.read_keymap().unwrap();
        assert_eq!(baseline.get(0, 0), Some(0x0004));
        assert_eq!(controller.read_lighting().unwrap().brightness, 5);
        controller.transport_mut().clear_requests();

        let mut desired = baseline.clone();
        desired.set(0, 0, 0x0005);
        let err = controller.write_keymap(&desired, true, None).unwrap_err();
        assert!(matches!(err, DeviceError::WirelessWriteForbidden(_)));
        let err = controller
            .write_keymap_from_baseline(&baseline, &desired, true, None)
            .unwrap_err();
        assert!(matches!(err, DeviceError::WirelessWriteForbidden(_)));
        let err = controller
            .apply_lighting(&LightingState::new(1, 2, 3, 4, 5), true)
            .unwrap_err();
        assert!(matches!(err, DeviceError::WirelessWriteForbidden(_)));
        assert!(
            controller.transport().requests().is_empty(),
            "transport {transport:?} must not receive writes"
        );
    }

    // An MQ80 device that reports an unknown transport is still rejected even
    // though its vendor/product ids look like the wired model.
    let mq80_unknown_transport = VIADevice::new(
        "IQUNIX MQ80 KB",
        MQ80_VENDOR_ID,
        MQ80_PRODUCT_ID,
        0x0314_0000,
        "",
    );
    assert!(mq80_unknown_transport.is_mq80_usb());
    assert!(mq80_unknown_transport.is_wireless());
    let sim = SimulatedTransport::new(8, 16, 1);
    let mut controller = VIAController::open(sim, mq80_unknown_transport, mq80_profile()).unwrap();
    controller.transport_mut().clear_requests();
    let desired = controller.transport().keymap();
    let err = controller.write_keymap(&desired, false, None).unwrap_err();
    assert!(matches!(err, DeviceError::WirelessWriteForbidden(_)));
    assert!(controller.transport().requests().is_empty());

    // USB matching is case-insensitive, matching IOKit strings such as "USB".
    let usb_lower = VIADevice::new("Generic VIA", 0x1234, 0x5678, 0x43, "usb");
    assert!(usb_lower.is_usb());
    assert!(!usb_lower.is_wireless());
    let mut controller = VIAController::open(
        SimulatedTransport::new(4, 8, 1),
        usb_lower,
        DeviceProfile::new(4, 8),
    )
    .unwrap();
    controller.transport_mut().clear_requests();
    let mut keymap = Keymap::new(vec![vec![0; 32]]);
    keymap.set(0, 0, 0x0004);
    let report = controller.write_keymap(&keymap, true, None).unwrap();
    assert!(report.verified);
    assert_eq!(report.written.len(), 1);
}

#[test]
fn mq80_lighting_save_matches_swift_frame_and_short_ack() {
    let sim = SimulatedTransport::new(8, 16, 4).with_lighting(LightingState::new(5, 1, 2, 0, 255));
    let mut controller = open_mq80(sim);
    controller.transport_mut().clear_requests();

    let desired = LightingState::new(6, 3, 2, 10, 20);
    controller.apply_lighting(&desired, false).unwrap();
    let requests = controller.transport().requests();
    let save = requests.last().expect("save request");
    let mut expected_save = [0u8; 32];
    expected_save[..3].copy_from_slice(&[0x09, 3, 0]);
    assert_eq!(
        *save, expected_save,
        "0x09 save must be [0x09, channel, 0] padded to 32 bytes like Swift"
    );

    // Older Swift firmware replies with only command/channel; accept that ack.
    controller.transport_mut().clear_requests();
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x09,
        response: vec![0x09, 3],
    });
    controller
        .apply_lighting(&LightingState::new(4, 2, 1, 30, 40), false)
        .unwrap();

    // A non-zero third byte or token-length save ack is still rejected.
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x09,
        response: vec![0x09, 3, 1],
    });
    let err = controller
        .apply_lighting(&LightingState::new(4, 2, 1, 30, 40), false)
        .unwrap_err();
    assert!(matches!(
        err,
        DeviceError::EchoMismatch { command: 0x09, .. }
    ));

    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x09,
        response: vec![0x09],
    });
    let err = controller
        .apply_lighting(&LightingState::new(4, 2, 1, 30, 40), false)
        .unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x09,
            expected: 2,
            actual: 1,
            ..
        }
    ));
}

#[test]
fn generic_via_accepts_header_only_0x13_echo_and_rejects_partial_echo() {
    let sim = SimulatedTransport::new(4, 8, 4);
    let baseline = sim.keymap();
    let mut desired = baseline.clone();
    desired.set(0, 0, 0x0004);
    let mut controller = open_generic(sim);
    controller.transport_mut().clear_requests();

    // A partial 0x13 echo (neither header-only nor a full echo) is rejected.
    controller.transport_mut().push_fault(Fault::ResponseFor {
        command: 0x13,
        response: vec![0x13, 0x00, 0x00, 0x1C, 0xFF],
    });
    let err = controller.write_keymap(&desired, true, None).unwrap_err();
    assert!(matches!(
        err,
        DeviceError::ShortResponse {
            command: 0x13,
            expected: 32,
            actual: 5,
            ..
        }
    ));

    // A 4-byte header-only echo is a valid firmware reply; the write continues
    // and verification reads the complete keymap back.
    let wrapped = HeaderOnlyEchoTransport {
        inner: SimulatedTransport::new(4, 8, 4),
    };
    let mut controller = VIAController::open(wrapped, generic_device(), generic_profile()).unwrap();
    let desired = Keymap::new(vec![
        {
            let mut layer = vec![0u16; 32];
            layer[0] = 0x0004;
            layer
        },
        vec![0u16; 32],
        vec![0u16; 32],
        vec![0u16; 32],
    ]);
    controller.transport_mut().inner.clear_requests();
    let report = controller.write_keymap(&desired, true, None).unwrap();
    assert!(report.verified);
    assert_eq!(controller.transport().inner.keymap(), desired);
    assert_eq!(
        controller
            .transport()
            .inner
            .requests()
            .iter()
            .filter(|r| r[0] == 0x13)
            .count(),
        10
    );
}

struct HeaderOnlyEchoTransport {
    inner: SimulatedTransport,
}

impl Transport for HeaderOnlyEchoTransport {
    fn request(&mut self, report: &[u8; 32]) -> Result<Vec<u8>, DeviceError> {
        let response = self.inner.request(report)?;
        if report[0] == 0x13 && report[3] as usize > 0 {
            Ok(response[..4].to_vec())
        } else {
            Ok(response)
        }
    }
}
