//! Independent simulated-device data. Mock snapshots, drafts and backups all
//! live under `<mock root>` (default `<app support>/mock`, overridable with
//! `IQUNIX_DESKTOP_MOCK_DIR`) and are never mixed with real-device files.

use crate::backups::{
    archive_backup_at, format_time_label, list_backups, local_naive_to_rfc3339, BackupEntry,
    BackupKind,
};
use crate::data::{
    layout, CAPS_INDEX, COLS, ESC_INDEX, LAYERS, MATRIX_LEN, MQ80_NAME, MQ80_PRODUCT,
    MQ80_PROTOCOL_VERSION, MQ80_VENDOR,
};
use chrono::{Duration, Local, Utc};
use iqunix_core::draft::definition_fingerprint;
use iqunix_core::{Backup, Identity, Light, Map};
use std::path::{Path, PathBuf};

/// Root directory for all simulated data (drafts + backups).
pub fn mock_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("IQUNIX_DESKTOP_MOCK_DIR") {
        return PathBuf::from(dir);
    }
    iqunix_core::root().join("mock")
}

pub fn mock_backups_dir(root: &Path) -> PathBuf {
    root.join("Backups")
}

pub fn mock_drafts_dir(root: &Path) -> PathBuf {
    root.join("Drafts")
}

pub fn mock_identity() -> Identity {
    Identity {
        product: MQ80_NAME.into(),
        vendor: MQ80_VENDOR,
        product_id: MQ80_PRODUCT,
        protocol_version: MQ80_PROTOCOL_VERSION,
        layer_count: LAYERS,
        rows: 8,
        cols: COLS,
    }
}

pub fn mock_lighting() -> Light {
    Light {
        brightness: 3,
        effect: 5,
        effect_speed: 2,
        hue: 121,
        saturation: 184,
    }
}

fn base_layer() -> Vec<u16> {
    let mut layer = vec![0u16; MATRIX_LEN];
    for key in layout() {
        layer[key.id] = key.value;
    }
    layer
}

/// Four-layer factory keymap with small per-layer variations so switching
/// layers in the demo shows meaningful content.
pub fn mock_layers() -> Vec<Vec<u16>> {
    let base = base_layer();
    let mut l0 = base.clone();
    // Sanity: the definition value for Caps is the original key.
    l0[CAPS_INDEX] = 0x0039;

    let mut l1 = base.clone();
    // WASD become arrow keys on layer 1.
    l1[2 * COLS + 2] = 0x0052; // W -> Up
    l1[3 * COLS + 1] = 0x0050; // A -> Left
    l1[3 * COLS + 2] = 0x0051; // S -> Down
    l1[3 * COLS + 3] = 0x004F; // D -> Right

    let mut l2 = base.clone();
    // Q W E R T Y become media controls on layer 2.
    l2[2 * COLS + 1] = 0x00AE; // Q Play/Pause
    l2[2 * COLS + 2] = 0x00AC; // W Prev
    l2[2 * COLS + 3] = 0x00AB; // E Next
    l2[2 * COLS + 4] = 0x00A9; // R Vol+
    l2[2 * COLS + 5] = 0x00AA; // T Vol-
    l2[2 * COLS + 6] = 0x00A8; // Y Mute

    let mut l3 = base.clone();
    // F1..F12 become F13..F24 on layer 3.
    for key in layout() {
        if key.r == 0 && (0x3A..=0x45).contains(&key.value) {
            l3[key.id] = 0x0068 + (key.value - 0x3A);
        }
    }
    vec![l0, l1, l2, l3]
}

/// The simulated connected device's current snapshot.
pub fn mock_device() -> Backup {
    Backup {
        format: 1,
        created_at: iqunix_core::now(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        device: mock_identity(),
        keymap: Map {
            layers: mock_layers(),
        },
        lighting: Some(mock_lighting()),
        macros_base64: None,
    }
}

pub fn mock_fingerprint() -> String {
    definition_fingerprint(crate::data::MQ80_DEFINITION_BYTES)
}

fn snapshot_at(
    device: &Identity,
    layers: Vec<Vec<u16>>,
    lighting: Option<Light>,
    created_at: String,
) -> Backup {
    Backup {
        format: 1,
        created_at,
        app_version: env!("CARGO_PKG_VERSION").into(),
        device: device.clone(),
        keymap: Map { layers },
        lighting,
        macros_base64: None,
    }
}

/// Seed the four demo backups (only once per mock directory).
pub fn seed_mock_backups(root: &Path) -> anyhow::Result<Vec<BackupEntry>> {
    let dir = mock_backups_dir(root);
    let marker = dir.join(".seeded");
    if marker.exists() {
        return Ok(list_backups(&dir));
    }
    std::fs::create_dir_all(&dir)?;
    let device = mock_identity();
    let today = Local::now().date_naive();

    // 1. 写入键位前 · 自动 · 今天 14:32 — keymap already has Caps→Esc, brightness 3.
    let mut l = mock_layers();
    l[0][CAPS_INDEX] = 0x0029;
    let light = mock_lighting();
    let b1 = snapshot_at(
        &device,
        l.clone(),
        Some(light),
        local_naive_to_rfc3339(today, 14, 32),
    );
    archive_backup_at(
        &dir,
        BackupKind::Auto,
        "写入键位前",
        &b1,
        Some(local_naive_at(today, 14, 32)),
    )?;

    // 2. 办公配置 · 手动 · 昨天 18:06 — Caps→Esc and brightness 6.
    let mut l2 = l.clone();
    l2[0][CAPS_INDEX] = 0x0029;
    let mut light2 = light;
    light2.brightness = 6;
    let yesterday = today - Duration::days(1);
    let b2 = snapshot_at(
        &device,
        l2,
        Some(light2),
        local_naive_to_rfc3339(yesterday, 18, 6),
    );
    archive_backup_at(
        &dir,
        BackupKind::Manual,
        "办公配置",
        &b2,
        Some(local_naive_at(yesterday, 18, 6)),
    )?;

    // 3. 写入灯效前 · 自动 · 3 天前 09:43 — factory keymap, brightness 4 speed 3.
    let mut light3 = light;
    light3.brightness = 4;
    light3.effect_speed = 3;
    let d3 = today - Duration::days(3);
    let b3 = snapshot_at(
        &device,
        mock_layers(),
        Some(light3),
        local_naive_to_rfc3339(d3, 9, 43),
    );
    archive_backup_at(
        &dir,
        BackupKind::Auto,
        "写入灯效前",
        &b3,
        Some(local_naive_at(d3, 9, 43)),
    )?;

    // 4. 初始配置 · 手动 · 7 天前 11:20 — Esc→` on base layer, lighting off.
    let mut l4 = mock_layers();
    l4[0][ESC_INDEX] = 0x0035;
    let light4 = Light {
        brightness: 0,
        effect: 0,
        effect_speed: 2,
        hue: 121,
        saturation: 184,
    };
    let d4 = today - Duration::days(7);
    let b4 = snapshot_at(
        &device,
        l4,
        Some(light4),
        local_naive_to_rfc3339(d4, 11, 20),
    );
    archive_backup_at(
        &dir,
        BackupKind::Manual,
        "初始配置",
        &b4,
        Some(local_naive_at(d4, 11, 20)),
    )?;

    std::fs::write(&marker, "seeded\n")?;
    Ok(list_backups(&dir))
}

fn local_naive_at(date: chrono::NaiveDate, hour: u32, minute: u32) -> chrono::DateTime<Local> {
    use chrono::TimeZone;
    let naive = date.and_hms_opt(hour, minute, 0).expect("valid time");
    Local
        .from_local_datetime(&naive)
        .earliest()
        .unwrap_or_else(|| Local.from_utc_datetime(&naive))
}

/// A backup archive created during simulated writes (e.g. 写入键位前).
pub fn archive_mock_backup(
    root: &Path,
    kind: BackupKind,
    name: &str,
    backup: &Backup,
) -> anyhow::Result<BackupEntry> {
    let dir = mock_backups_dir(root);
    std::fs::create_dir_all(&dir)?;
    let marker = dir.join(".seeded");
    if !marker.exists() {
        let _ = std::fs::write(&marker, "seeded\n");
    }
    let mut b = backup.clone();
    b.created_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    b.macros_base64 = None;
    archive_backup_at(&dir, kind, name, &b, None)
}

/// Build an imported sample backup. `compatible = false` yields a different
/// vendor/matrix so the UI can demonstrate the incompatible view.
pub fn sample_import_backup(compatible: bool, base_device: &Identity) -> Backup {
    let mut layers = mock_layers();
    layers[0][CAPS_INDEX] = 0x0029;
    let mut light = mock_lighting();
    light.brightness = 5;
    let device = if compatible {
        Identity {
            product: "IQUNIX MQ80（导入）".into(),
            layer_count: base_device.layer_count,
            rows: base_device.rows,
            cols: base_device.cols,
            protocol_version: base_device.protocol_version,
            vendor: base_device.vendor,
            product_id: base_device.product_id,
        }
    } else {
        Identity {
            product: "VIA 通用键盘".into(),
            vendor: 0xFEED,
            product_id: 0x6060,
            protocol_version: 12,
            layer_count: 2,
            rows: 6,
            cols: 14,
        }
    };
    let layer_count = device.layer_count;
    let len = device.rows * device.cols;
    let keymap = if compatible {
        layers
    } else {
        let mut v = vec![vec![0u16; len]; layer_count];
        for (i, slot) in v[0].iter_mut().enumerate() {
            *slot = 0x0004 + (i as u16 % 26);
        }
        v
    };
    Backup {
        format: 1,
        created_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        app_version: "import".into(),
        device,
        keymap: Map { layers: keymap },
        lighting: Some(light),
        macros_base64: None,
    }
}

/// Format a mock backup time for tests / toasts.
pub fn seed_time_preview() -> String {
    format_time_label(&iqunix_core::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{catalog, MATRIX_LEN};

    #[test]
    fn mock_keymap_has_valid_shape_and_84_default_keys() {
        let b = mock_device();
        assert!(b.validate().is_ok());
        assert_eq!(b.keymap.layers.len(), 4);
        assert!(b.keymap.layers.iter().all(|l| l.len() == MATRIX_LEN));
        assert_eq!(b.keymap.layers[0][CAPS_INDEX], 0x0039);
        assert_eq!(b.keymap.layers[0][ESC_INDEX], 0x0029);
        let c = catalog(11);
        assert_eq!(c.label(b.keymap.layers[0][CAPS_INDEX]), "Caps Lock");
    }

    #[test]
    fn seeds_four_demo_backups_once() {
        let tmp = tempfile::tempdir().unwrap();
        let first = seed_mock_backups(tmp.path()).unwrap();
        assert_eq!(first.len(), 4);
        let names: Vec<_> = first.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"办公配置"));
        assert!(names.contains(&"写入键位前"));
        assert!(names.contains(&"写入灯效前"));
        assert!(names.contains(&"初始配置"));
        let manual = first.iter().find(|e| e.name == "办公配置").unwrap();
        assert_eq!(manual.kind, BackupKind::Manual);
        assert_eq!(manual.time_label, "昨天 18:06");
        let auto = first.iter().find(|e| e.name == "写入键位前").unwrap();
        assert_eq!(auto.kind, BackupKind::Auto);
        assert_eq!(auto.time_label, "今天 14:32");
        // Second call does not duplicate due to the marker.
        let second = seed_mock_backups(tmp.path()).unwrap();
        assert_eq!(second.len(), 4);
    }

    #[test]
    fn incompatible_sample_differs_in_device_and_matrix() {
        let base = mock_identity();
        let ok = sample_import_backup(true, &base);
        assert_eq!(ok.device.vendor, base.vendor);
        assert_eq!(ok.device.rows, base.rows);
        let bad = sample_import_backup(false, &base);
        assert_ne!(bad.device.vendor, base.vendor);
        assert_ne!(bad.device.layer_count, base.layer_count);
    }
}
