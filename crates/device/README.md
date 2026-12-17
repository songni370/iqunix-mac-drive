# iqunix-device

Rust VIA Raw HID device library used by the desktop app and CLI.

## Public API

- `discover_devices()` — enumerate VIA Raw HID interfaces (`0xFF60/0x61`), read-only.
- `select_device(&[VIADevice], Option<&VIADevice>)` — explicit target selection; returns
  `AmbiguousDevice` when multiple devices exist and none was requested.
- `open_hid(&VIADevice)` — macOS non-exclusive IOHIDManager/IOHIDDevice transport
  (32-byte reports, command in byte 0, one request in flight, default 400 ms timeout).
- `VIAController::open(transport, device, DeviceProfile)` — reads protocol version
  (`0x01`, requires >= 9) and layer count (`0x11`, 1–8) and validates the matrix profile.
- `VIAController::read_keymap()` — reads every layer in <= 28-byte `0x12` chunks that
  never cross a layer boundary. Result is `Keymap { layers: Vec<Vec<u16>> }`, each layer
  flat row-major (`row * cols + col`), keycodes decoded big-endian; short packets error
  and are never zero-padded.
- `VIAController::write_keymap(desired, verify, progress)` /
  `write_keymap_from_baseline(baseline, desired, verify, progress)` — full-shape
  validation and baseline re-read/check. MQ80 (`VID 0x320F`) sends `0x05` only for
  changed coordinates and never `0x13`; other VIA devices use continuous 28-byte `0x13`
  chunks. `verify = true` reads the complete keymap back and compares every coordinate.
- `VIAController::read_lighting()` / `apply_lighting(state, verify)` —
  `LightingState { brightness, effect, effect_speed, hue, saturation }`.
  `LightingSpec` declares channel, field support, ranges and effects. MQ80 channel 3
  (`0x07`/`0x08`/`0x09`, brightness 0–9, effects 0–18, speed 0–4, hue/sat 0–255).
- `VIAController::read_macros()` — read-only macro snapshot (`0x0C`/`0x0D`/`0x0E`);
  no macro write (`0x0F`/`0x10`), reset, EEPROM or bootloader commands exist.
- `SimulatedTransport` / `Fault` (module `mock`) — in-memory protocol simulator with
  request logging and injectable short/malformed/timeout responses for tests.

## Safety boundaries

- MQ80 2.4G receiver (`PID 0x5088`) and any non-USB transport reject all writes with
  `WirelessWriteForbidden`; reads remain available for diagnostics.
- Echo fields and response lengths are verified on every command (`0x01`, `0x05`,
  `0x07`, `0x08`, `0x09`, `0x0C`, `0x0D`, `0x0E`, `0x11`, `0x12`, `0x13`).
- Lighting values are range/effect validated before sending. `0x09` save uses the frame
  used by the previous Swift build (`[0x09, channel, 0x00]`).
- No raw-command escape hatch is exposed.

## Tests

`tests/protocol.rs` (21 tests) uses `SimulatedTransport` and covers device selection,
connect errors, layer-boundary chunking, full keymap reads, MQ80 diff writes preserving
all unchanged matrix slots, generic `0x13` chunk offsets, 4-byte header-only `0x13` echo,
baseline mismatch, echo/length errors, verification failure, lighting read/write/verify,
Swift-compatible `[0x09, channel, 0x00]` lighting save (including short ack), macro reads
and short packets, wireless and unknown-transport write rejection, invalid shapes and
timeouts. Two unit tests in `platform::macos` cover input-report callback filtering and
the 16-report buffer cap.

Run (macOS has no third-party dependencies):

```sh
printf '[workspace]\nmembers = ["."]\n' > /tmp/iqunix-device-check/Cargo.toml
```

or simply `cargo test -p iqunix-device` from the workspace root.

## Limitations

- Only macOS IOHID is implemented; other platforms return `UnsupportedPlatform`.
- Real-device IOHID paths (permissions, hot-plug, receiver enumeration, non-exclusive
  open/close ownership) were compiled, linked and reviewed, but not exercised against
  hardware in this task; only the pure callback filtering/capping logic has unit tests.
- Definitions (JSON parsing, keycodes, layouts) and backups/migration are owned by the
  coordinator; this crate receives `DeviceProfile` (rows, cols, lighting spec) directly.
- Generic VIA `0x13` is implemented and verified only against the simulator here; its
  `0x13` reply may be full echo or 4-byte header echo, both accepted.
- `0x09` saves lighting on channel 3; the MQ80 firmware's actual EEPROM behavior is
  verified on hardware by the coordinator.
