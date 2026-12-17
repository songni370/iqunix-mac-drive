//! Blocking I/O jobs that run on dedicated worker threads.
//!
//! Only real-device operations and simulated delays live here; results are
//! delivered back to the UI thread via `slint::invoke_from_event_loop`.

use crate::backups::{archive_backup, BackupEntry, BackupKind};
use crate::state::ProbeData;
use iqunix_core::{apply, connect, snapshot, Backup};
use std::path::PathBuf;
use std::time::Duration;

fn fmt_err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

/// Probe the single USB MQ80 (or re-open the saved device id) and read a
/// fresh snapshot. Runs on a worker thread.
pub fn probe_real(device_id: Option<String>) -> std::result::Result<ProbeData, String> {
    let (_lock, mut controller) = connect(device_id.as_deref()).map_err(fmt_err)?;
    let id = controller.device().id();
    let name = controller.device().display_name();
    let snap = snapshot(&mut controller, false).map_err(fmt_err)?;
    Ok(ProbeData {
        device_id: id,
        device_name: name,
        snapshot: snap,
    })
}

/// Re-open the saved device id and apply only the user-selected regions.
/// `base` must equal the device's current state; `iqunix_core::apply` writes
/// the diff, archives a pre-write backup in `backup_dir` and verifies by
/// reading back. Returns the read-back snapshot.
pub fn apply_real(
    device_id: Option<String>,
    base: Backup,
    target: Backup,
    backup_dir: PathBuf,
) -> std::result::Result<Backup, String> {
    let (_lock, mut controller) = connect(device_id.as_deref()).map_err(fmt_err)?;
    apply(&mut controller, &base, &target, &backup_dir).map_err(fmt_err)
}

/// Read the current device snapshot and archive it as a named manual backup.
pub fn backup_real(
    device_id: Option<String>,
    name: String,
    backup_dir: PathBuf,
) -> std::result::Result<BackupEntry, String> {
    let (_lock, mut controller) = connect(device_id.as_deref()).map_err(fmt_err)?;
    let snap = match snapshot(&mut controller, true) {
        Ok(s) => s,
        Err(_) => snapshot(&mut controller, false).map_err(fmt_err)?,
    };
    let mut backup = snap;
    backup.created_at = iqunix_core::now();
    archive_backup(&backup_dir, BackupKind::Manual, &name, &backup).map_err(fmt_err)
}

/// Simulated operation latency so demo transitions feel like real I/O.
pub fn simulated_delay(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}
