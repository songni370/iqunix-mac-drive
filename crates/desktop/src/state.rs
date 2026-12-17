//! Application state machine shared by the Slint UI and tests.
//!
//! Real-device sessions and simulated sessions are strictly separated:
//! - `Mode::Real` uses `iqunix_core::connect` / `apply` / `snapshot` in a
//!   worker thread, `DraftStore::app_default()` (mode `real`) and
//!   `iqunix_core::backups()`.
//! - `Mode::Mock` uses an in-memory simulated MQ80, `DraftStore` + backups
//!   inside an independent mock directory, and never touches HID.

use crate::backups::{format_time_label, list_backups, BackupEntry, BackupKind};
use crate::data::{
    catalog, effect_name_zh, hsv_to_rgb, hue_color_name, key_by_id, layer_label, Catalog, KeyGeom,
    CAPS_INDEX, COLS, MQ80_DEFINITION_BYTES,
};
use crate::mock::{
    archive_mock_backup, mock_device, mock_drafts_dir, mock_fingerprint, mock_lighting, mock_root,
    sample_import_backup, seed_mock_backups,
};
use anyhow::{anyhow, Result};
use iqunix_core::draft::{
    definition_fingerprint, merge, DeviceMode, DraftScope, DraftStore, EditDraft, LightingField,
    Merge, Resolution,
};
use iqunix_core::{Backup, Identity, Light};
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Mapping = 0,
    Lighting = 1,
    Backups = 2,
}

impl Screen {
    pub fn from_index(v: i32) -> Option<Self> {
        match v {
            0 => Some(Screen::Mapping),
            1 => Some(Screen::Lighting),
            2 => Some(Screen::Backups),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Mock,
    Real,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerMode {
    Common = 0,
    Media = 1,
    Layers = 2,
    All = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupFilter {
    All = 0,
    Auto = 1,
    Manual = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MockReconnectScenario {
    Unchanged = 0,
    DeviceEqualsDraft = 1,
    DeviceConflict = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusyKind {
    Probing,
    Reconnecting,
    WritingKeymap,
    WritingLighting,
    BackingUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToastAction {
    OpenBackup(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
    pub action: Option<ToastAction>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Dialog {
    None,
    WriteConfirm,
    RevertConfirm,
    Export { entry_id: u64 },
    Import,
    NewBackup,
    DeleteConfirm { entry_id: u64 },
    Diagnostics,
    Conflicts,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteKind {
    Keymap,
    Lighting,
}

#[derive(Clone, Debug)]
pub struct WritePlan {
    pub kind: WriteKind,
    pub count: usize,
    pub target: Backup,
}

#[derive(Clone, Debug)]
pub struct RealBackupJob {
    pub device_id: Option<String>,
    pub name: String,
    pub backup_dir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ProbeData {
    pub device_id: String,
    pub device_name: String,
    pub snapshot: Backup,
}

pub enum PrimaryAction {
    None,
    Write(WritePlan),
    RealBackup(RealBackupJob),
    Reconnect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyDiff {
    pub layer: usize,
    pub index: usize,
    pub from: u16,
    pub to: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEdit {
    pub diff: KeyDiff,
    pub include: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightDiffField {
    Effect,
    Brightness,
    EffectSpeed,
    Hue,
    Saturation,
    Presence,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightDiff {
    pub field: LightDiffField,
    pub label: &'static str,
    pub from_label: String,
    pub to_label: String,
}

#[derive(Clone, Debug)]
pub struct BackupDiff {
    pub compatible: bool,
    pub mismatches: Vec<String>,
    pub keymap: Vec<KeyDiff>,
    pub lighting: Vec<LightDiff>,
    pub has_macros: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergePurpose {
    Reconnect,
    Startup,
    BackupLoad,
}

#[derive(Clone, Debug)]
pub struct PendingMerge {
    pub purpose: MergePurpose,
    pub merge: Merge,
    pub current: Backup,
    pub choices: Vec<Option<Resolution>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditOp {
    Key {
        layer: usize,
        index: usize,
        old: u16,
        new: u16,
    },
}

// ---------------------------------------------------------------------------
// Diff helpers
// ---------------------------------------------------------------------------

pub fn key_diffs_between(from: &Backup, to: &Backup) -> Vec<KeyDiff> {
    let mut out = Vec::new();
    let layers = from.keymap.layers.len().min(to.keymap.layers.len());
    for layer in 0..layers {
        let a = &from.keymap.layers[layer];
        let b = &to.keymap.layers[layer];
        for index in 0..a.len().min(b.len()) {
            if a[index] != b[index] {
                out.push(KeyDiff {
                    layer,
                    index,
                    from: a[index],
                    to: b[index],
                });
            }
        }
    }
    out
}

pub fn light_field_value(light: &Light, field: LightingField) -> u8 {
    match field {
        LightingField::Brightness => light.brightness,
        LightingField::Effect => light.effect,
        LightingField::EffectSpeed => light.effect_speed,
        LightingField::Hue => light.hue,
        LightingField::Saturation => light.saturation,
    }
}

pub fn light_field_label(field: LightingField) -> &'static str {
    match field {
        LightingField::Brightness => "亮度",
        LightingField::Effect => "模式",
        LightingField::EffectSpeed => "速度",
        LightingField::Hue => "色相",
        LightingField::Saturation => "饱和度",
    }
}

pub fn format_light_field_value(field: LightingField, value: u8) -> String {
    match field {
        LightingField::Effect => effect_name_zh(value).to_string(),
        LightingField::Saturation => format!("{}%", (value as f32 / 255.0 * 100.0).round() as u32),
        _ => value.to_string(),
    }
}

pub fn lighting_diffs_between(from: Option<Light>, to: Option<Light>) -> Vec<LightDiff> {
    match (from, to) {
        (None, None) => Vec::new(),
        (Some(a), Some(b)) => {
            let mut out = Vec::new();
            let order = [
                (LightDiffField::Effect, LightingField::Effect, "模式"),
                (
                    LightDiffField::Brightness,
                    LightingField::Brightness,
                    "亮度",
                ),
                (
                    LightDiffField::EffectSpeed,
                    LightingField::EffectSpeed,
                    "速度",
                ),
                (LightDiffField::Hue, LightingField::Hue, "色相"),
                (
                    LightDiffField::Saturation,
                    LightingField::Saturation,
                    "饱和度",
                ),
            ];
            for (df, cf, label) in order {
                let va = light_field_value(&a, cf);
                let vb = light_field_value(&b, cf);
                if va != vb {
                    out.push(LightDiff {
                        field: df,
                        label,
                        from_label: format_light_field_value(cf, va),
                        to_label: format_light_field_value(cf, vb),
                    });
                }
            }
            out
        }
        (Some(_), None) => vec![LightDiff {
            field: LightDiffField::Presence,
            label: "灯效",
            from_label: "开启".into(),
            to_label: "无灯效".into(),
        }],
        (None, Some(_)) => vec![LightDiff {
            field: LightDiffField::Presence,
            label: "灯效",
            from_label: "无灯效".into(),
            to_label: "开启".into(),
        }],
    }
}

pub fn compatibility_mismatches(current: &Identity, backup: &Identity) -> Vec<String> {
    let mut out = Vec::new();
    if (current.vendor, current.product_id) != (backup.vendor, backup.product_id) {
        out.push(format!(
            "设备不匹配：当前 {:04X}:{:04X} · 备份 {}（{:04X}:{:04X}）",
            current.vendor, current.product_id, backup.product, backup.vendor, backup.product_id
        ));
    }
    if (current.rows, current.cols) != (backup.rows, backup.cols) {
        out.push(format!(
            "矩阵不匹配：当前 {}×{} · 备份 {}×{}",
            current.rows, current.cols, backup.rows, backup.cols
        ));
    }
    if current.layer_count != backup.layer_count {
        out.push(format!(
            "层数不匹配：当前 {} 层 · 备份 {} 层",
            current.layer_count, backup.layer_count
        ));
    }
    if current.protocol_version != backup.protocol_version {
        out.push(format!(
            "协议版本不匹配：当前 VIA {} · 备份 VIA {}",
            current.protocol_version, backup.protocol_version
        ));
    }
    out
}

pub fn layer_display(layer: usize) -> String {
    layer_label(layer)
}

/// Human label for any matrix coordinate (visible key legend or hidden slot).
pub fn position_label(layer: usize, index: usize) -> String {
    match key_by_id(index) {
        Some(k) => format!("{} · {}", layer_label(layer), k.legend),
        None => format!(
            "{} · 不可见位 r{},c{}",
            layer_label(layer),
            index / COLS,
            index % COLS
        ),
    }
}

pub fn position_legend(index: usize) -> String {
    match key_by_id(index) {
        Some(k) => k.legend.clone(),
        None => format!("r{},c{}", index / COLS, index % COLS),
    }
}

/// Fingerprint for real-device draft scopes: the MQ80 definition fingerprint
/// combined with the concrete device id (vendor:product:USB location). Two
/// keyboards of the same model on different ports get separate drafts.
pub fn real_scope_fingerprint(device_id: &str) -> String {
    format!(
        "{}|device={}",
        definition_fingerprint(MQ80_DEFINITION_BYTES),
        device_id
    )
}

// ---------------------------------------------------------------------------
// DesktopState
// ---------------------------------------------------------------------------

pub struct DesktopState {
    pub screen: Screen,
    pub mode: Mode,
    pub connected: bool,
    pub real_probing: bool,
    pub device_id: Option<String>,
    pub device_name: String,
    pub notice: Option<String>,
    pub reduce_motion: bool,
    pub startup_disconnected: bool,

    pub draft: EditDraft,
    pub draft_store: DraftStore,
    pub backup_dir: PathBuf,
    pub mock_root: PathBuf,
    pub mock_device: Option<Backup>,
    pub mock_reconnect_scenario: MockReconnectScenario,

    pub backups: Vec<BackupEntry>,
    pub imported: Vec<BackupEntry>,
    pub backup_filter: BackupFilter,
    pub selected_backup: Option<u64>,
    pub restore_keymap: bool,
    pub restore_lighting: bool,

    pub selected_layer: usize,
    pub selected_key: usize,
    pub search_query: String,
    pub picker_mode: PickerMode,
    pub undo_stack: Vec<EditOp>,
    pub redo_stack: Vec<EditOp>,

    pub pending_edits: Vec<PendingEdit>,
    pub pending_merge: Option<PendingMerge>,
    pub pending_delete: Option<u64>,
    pub export_json: String,
    pub backup_name_input: String,
    pub import_path_input: String,
    pub dialog: Dialog,
    pub busy: Option<BusyKind>,
    pub toast: Option<Toast>,
}

impl DesktopState {
    /// Simulated-mode state. `mock_root` is the isolated directory for mock
    /// drafts and backups; real files are never read or written here.
    pub fn new_mock(
        mock_root: PathBuf,
        initial_disconnected: bool,
        reduce_motion: bool,
    ) -> Result<Self> {
        fs::create_dir_all(&mock_root)?;
        let backups_dir = crate::mock::mock_backups_dir(&mock_root);
        let _ = seed_mock_backups(&mock_root);
        let store = DraftStore::new(mock_drafts_dir(&mock_root));
        let fp = mock_fingerprint();
        let factory_device = mock_device();
        let scope = DraftScope::new(&factory_device.device, fp.clone(), DeviceMode::Simulated)?;
        let loaded = store.load(&scope).ok().flatten();
        // For simulated data the persisted draft baseline is the simulated
        // device state (the mock device can change across reconnect demos).
        let (device, draft) = match loaded {
            Some(existing) => {
                let device = existing.base.clone();
                let mut d = existing;
                if let Ok(m) = d.merge_with(&device) {
                    if m.is_clean() {
                        if let Ok(target) = m.clean_target() {
                            let _ = d.commit_merge(&device, target);
                        }
                    }
                }
                let _ = store.save_if_changed(&d);
                (device, d)
            }
            None => {
                let mut d =
                    EditDraft::new(factory_device.clone(), fp.clone(), DeviceMode::Simulated)?;
                // Demo seed: Caps Lock -> Esc on the base layer and lighting
                // brightness 6 (device value is 3). Matches the design mock.
                d.set_key(0, 3, 0, 0x0029)?;
                let mut light = mock_lighting();
                light.brightness = 6;
                d.set_lighting(Some(light))?;
                let _ = store.save_if_changed(&d);
                (factory_device, d)
            }
        };
        let device_name = device.device.product.clone();
        let mut st = Self {
            screen: Screen::Mapping,
            mode: Mode::Mock,
            connected: !initial_disconnected,
            real_probing: false,
            device_id: None,
            device_name,
            notice: None,
            reduce_motion,
            startup_disconnected: initial_disconnected,
            draft,
            draft_store: store,
            backup_dir: backups_dir,
            mock_root,
            mock_device: Some(device),
            mock_reconnect_scenario: MockReconnectScenario::Unchanged,
            backups: Vec::new(),
            imported: Vec::new(),
            backup_filter: BackupFilter::All,
            selected_backup: None,
            restore_keymap: false,
            restore_lighting: false,
            selected_layer: 0,
            selected_key: CAPS_INDEX,
            search_query: String::new(),
            picker_mode: PickerMode::Common,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            pending_edits: Vec::new(),
            pending_merge: None,
            pending_delete: None,
            export_json: String::new(),
            backup_name_input: String::new(),
            import_path_input: String::new(),
            dialog: Dialog::None,
            busy: None,
            toast: None,
        };
        st.refresh_backups();
        st.ensure_backup_selection();
        Ok(st)
    }

    /// Real-mode state built from a freshly probed device snapshot.
    pub fn new_real(
        device_id: String,
        snapshot: Backup,
        initial_disconnected: bool,
        reduce_motion: bool,
    ) -> Result<Self> {
        Self::new_real_with(
            device_id,
            snapshot,
            initial_disconnected,
            reduce_motion,
            DraftStore::app_default(),
            real_backups_dir(),
        )
    }

    /// Real-mode state with explicit draft store and backup directory (used
    /// by tests and by `new_real`). The draft scope fingerprint includes both
    /// the definition fingerprint and the concrete `device_id` (which carries
    /// the USB location), so two same-model keyboards never share a draft.
    pub fn new_real_with(
        device_id: String,
        snapshot: Backup,
        initial_disconnected: bool,
        reduce_motion: bool,
        store: DraftStore,
        backup_dir: PathBuf,
    ) -> Result<Self> {
        let fp = real_scope_fingerprint(&device_id);
        let scope = DraftScope::new(&snapshot.device, fp.clone(), DeviceMode::Real)?;
        let mut pending_merge = None;
        let mut draft = match store.load(&scope) {
            Ok(Some(existing)) => {
                let m = existing.merge_with(&snapshot)?;
                if m.is_clean() {
                    let mut d = existing;
                    let target = m.clean_target()?;
                    d.commit_merge(&snapshot, target)?;
                    let _ = store.save_if_changed(&d);
                    d
                } else {
                    let n = m.conflicts().len();
                    pending_merge = Some(PendingMerge {
                        purpose: MergePurpose::Startup,
                        current: snapshot.clone(),
                        choices: vec![None; n],
                        merge: m,
                    });
                    existing
                }
            }
            Ok(None) => EditDraft::new(snapshot.clone(), fp.clone(), DeviceMode::Real)?,
            Err(err) => return Err(err),
        };
        let device_name = snapshot.device.product.clone();
        let _ = fs::create_dir_all(&backup_dir);
        let mut st = Self {
            screen: Screen::Mapping,
            mode: Mode::Real,
            connected: !initial_disconnected,
            real_probing: false,
            device_id: Some(device_id),
            device_name,
            notice: None,
            reduce_motion,
            startup_disconnected: initial_disconnected,
            draft: {
                let _ = &mut draft;
                draft
            },
            draft_store: store,
            backup_dir,
            mock_root: mock_root(),
            mock_device: None,
            mock_reconnect_scenario: MockReconnectScenario::Unchanged,
            backups: Vec::new(),
            imported: Vec::new(),
            backup_filter: BackupFilter::All,
            selected_backup: None,
            restore_keymap: false,
            restore_lighting: false,
            selected_layer: 0,
            selected_key: CAPS_INDEX,
            search_query: String::new(),
            picker_mode: PickerMode::Common,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            pending_edits: Vec::new(),
            pending_merge: None,
            pending_delete: None,
            export_json: String::new(),
            backup_name_input: String::new(),
            import_path_input: String::new(),
            dialog: Dialog::None,
            busy: None,
            toast: None,
        };
        st.pending_merge = pending_merge;
        if st.pending_merge.is_some() {
            st.dialog = Dialog::Conflicts;
        }
        st.refresh_backups();
        st.ensure_backup_selection();
        Ok(st)
    }

    pub fn catalog(&self) -> &'static Catalog {
        catalog(self.draft.base.device.protocol_version)
    }

    pub fn device_identity(&self) -> &Identity {
        &self.draft.base.device
    }

    // ---- persistence -----------------------------------------------------

    fn persist(&mut self) {
        if let Err(e) = self.draft_store.save_if_changed(&self.draft) {
            self.toast = Some(Toast {
                message: format!("草稿保存失败：{e:#}"),
                kind: ToastKind::Error,
                action: None,
            });
        }
    }

    fn set_toast(&mut self, kind: ToastKind, message: impl Into<String>) {
        self.toast = Some(Toast {
            message: message.into(),
            kind,
            action: None,
        });
    }

    fn set_toast_action(
        &mut self,
        kind: ToastKind,
        message: impl Into<String>,
        action: ToastAction,
    ) {
        self.toast = Some(Toast {
            message: message.into(),
            kind,
            action: Some(action),
        });
    }

    pub fn dismiss_toast(&mut self) {
        self.toast = None;
    }

    pub fn toast_action(&mut self) {
        if let Some(ToastAction::OpenBackup(id)) =
            self.toast.as_ref().and_then(|t| t.action.clone())
        {
            self.toast = None;
            self.screen = Screen::Backups;
            self.dialog = Dialog::None;
            self.backup_filter = BackupFilter::All;
            self.refresh_backups();
            if self.find_entry(id).is_some() {
                self.select_backup_by_id(id);
            }
        }
    }

    pub fn dismiss_notice(&mut self) {
        self.notice = None;
    }

    // ---- keymap queries --------------------------------------------------

    pub fn key_diffs(&self) -> Vec<KeyDiff> {
        key_diffs_between(&self.draft.base, &self.draft.draft)
    }

    pub fn layer_diff_count(&self, layer: usize) -> usize {
        let (Some(a), Some(b)) = (
            self.draft.base.keymap.layers.get(layer),
            self.draft.draft.keymap.layers.get(layer),
        ) else {
            return 0;
        };
        a.iter().zip(b.iter()).filter(|(x, y)| x != y).count()
    }

    pub fn all_diff_count(&self) -> usize {
        self.key_diffs().len()
    }

    pub fn has_keymap_changes(&self) -> bool {
        self.draft.base.keymap != self.draft.draft.keymap
    }

    pub fn has_lighting_changes(&self) -> bool {
        self.draft.base.lighting != self.draft.draft.lighting
    }

    pub fn has_any_changes(&self) -> bool {
        self.has_keymap_changes() || self.has_lighting_changes()
    }

    pub fn selected_geom(&self) -> Option<&'static KeyGeom> {
        key_by_id(self.selected_key)
    }

    /// (base value, draft value) for the selected key on the selected layer.
    pub fn selected_values(&self) -> Option<(u16, u16)> {
        let l = self.selected_layer;
        let i = self.selected_key;
        let base = *self.draft.base.keymap.layers.get(l)?.get(i)?;
        let draft = *self.draft.draft.keymap.layers.get(l)?.get(i)?;
        Some((base, draft))
    }

    pub fn layer_key(&self, layer: usize, index: usize) -> Option<u16> {
        self.draft
            .draft
            .keymap
            .layers
            .get(layer)?
            .get(index)
            .copied()
    }

    pub fn base_layer_key(&self, layer: usize, index: usize) -> Option<u16> {
        self.draft
            .base
            .keymap
            .layers
            .get(layer)?
            .get(index)
            .copied()
    }

    pub fn split_layers(&self) -> usize {
        let mut layers = std::collections::BTreeSet::new();
        for d in self.key_diffs() {
            layers.insert(d.layer);
        }
        layers.len()
    }

    // ---- keymap editing --------------------------------------------------

    pub fn select_layer(&mut self, layer: usize) {
        if layer < self.draft.base.device.layer_count {
            self.selected_layer = layer;
        }
    }

    pub fn select_key(&mut self, id: usize) {
        if key_by_id(id).is_some() {
            self.selected_key = id;
        }
    }

    pub fn set_search_query(&mut self, q: String) {
        if self.search_query != q {
            self.search_query = q;
        }
    }

    pub fn set_picker_mode(&mut self, mode: PickerMode) {
        self.picker_mode = mode;
    }

    fn set_draft_key(&mut self, layer: usize, index: usize, value: u16) -> bool {
        let Some(base) = self.draft.base.keymap.layers.get(layer) else {
            return false;
        };
        if index >= base.len() {
            return false;
        }
        let row = index / COLS;
        let col = index % COLS;
        self.draft
            .set_key(layer, row, col, value)
            .unwrap_or_default()
    }

    /// Rebind the selected key to `value` (draft only, never writes hardware).
    pub fn pick_keycode(&mut self, value: u16) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let layer = self.selected_layer;
        let index = self.selected_key;
        let Some(old) = self.layer_key(layer, index) else {
            return false;
        };
        if old == value {
            return false;
        }
        if !self.set_draft_key(layer, index, value) {
            return false;
        }
        self.undo_stack.push(EditOp::Key {
            layer,
            index,
            old,
            new: value,
        });
        self.redo_stack.clear();
        self.persist();
        true
    }

    pub fn undo(&mut self) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let Some(op) = self.undo_stack.pop() else {
            return false;
        };
        let EditOp::Key {
            layer,
            index,
            old,
            new,
        } = op;
        if !self.set_draft_key(layer, index, old) {
            self.undo_stack.push(op);
            return false;
        }
        self.redo_stack.push(EditOp::Key {
            layer,
            index,
            old,
            new,
        });
        self.selected_layer = layer.min(self.draft.base.device.layer_count.saturating_sub(1));
        if key_by_id(index).is_some() {
            self.selected_key = index;
        }
        self.persist();
        true
    }

    pub fn redo(&mut self) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let Some(op) = self.redo_stack.pop() else {
            return false;
        };
        let EditOp::Key {
            layer,
            index,
            old,
            new,
        } = op;
        if !self.set_draft_key(layer, index, new) {
            self.redo_stack.push(op);
            return false;
        }
        self.undo_stack.push(EditOp::Key {
            layer,
            index,
            old,
            new,
        });
        self.selected_layer = layer.min(self.draft.base.device.layer_count.saturating_sub(1));
        if key_by_id(index).is_some() {
            self.selected_key = index;
        }
        self.persist();
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Bottom "撤销修改": instant for a single change, confirmation otherwise.
    pub fn request_revert_changes(&mut self) {
        if self.busy.is_some() {
            return;
        }
        let diffs = self.key_diffs();
        if diffs.is_empty() {
            return;
        }
        if diffs.len() == 1 && diffs[0].layer == self.selected_layer {
            self.revert_key_changes();
        } else {
            self.dialog = Dialog::RevertConfirm;
        }
    }

    pub fn revert_key_changes(&mut self) {
        let diffs = self.key_diffs();
        let mut any = false;
        for d in diffs {
            if let Some(base) = self.base_layer_key(d.layer, d.index) {
                any |= self.set_draft_key(d.layer, d.index, base);
            }
        }
        if any {
            self.undo_stack.clear();
            self.redo_stack.clear();
            self.dialog = Dialog::None;
            self.persist();
            self.set_toast(ToastKind::Info, "已撤销修改 · 草稿恢复为键盘当前值");
        }
    }

    // ---- writing keymap --------------------------------------------------

    /// Returns a plan for a single change (write directly); opens a grouped
    /// confirmation dialog when several keys or layers are involved.
    pub fn request_write_keymap(&mut self) -> Option<WritePlan> {
        if !self.connected || self.busy.is_some() {
            return None;
        }
        let diffs = self.key_diffs();
        if diffs.is_empty() {
            return None;
        }
        if diffs.len() == 1 {
            return self.plan_keymap_write(&diffs);
        }
        self.pending_edits = diffs
            .into_iter()
            .map(|diff| PendingEdit {
                diff,
                include: true,
            })
            .collect();
        self.dialog = Dialog::WriteConfirm;
        None
    }

    pub fn toggle_pending_edit(&mut self, index: usize) {
        if let Some(p) = self.pending_edits.get_mut(index) {
            p.include = !p.include;
        }
    }

    pub fn confirm_write_keymap(&mut self) -> Option<WritePlan> {
        let diffs: Vec<KeyDiff> = self
            .pending_edits
            .iter()
            .filter(|p| p.include)
            .map(|p| p.diff.clone())
            .collect();
        if diffs.is_empty() {
            return None;
        }
        self.dialog = Dialog::None;
        self.plan_keymap_write(&diffs)
    }

    fn plan_keymap_write(&mut self, diffs: &[KeyDiff]) -> Option<WritePlan> {
        if !self.connected || self.busy.is_some() {
            return None;
        }
        let mut target = self.draft.base.clone();
        target.macros_base64 = None;
        target.created_at = iqunix_core::now();
        let mut count = 0usize;
        for d in diffs {
            if let Some(val) = self.layer_key(d.layer, d.index) {
                if let Some(slot) = target
                    .keymap
                    .layers
                    .get_mut(d.layer)
                    .and_then(|l| l.get_mut(d.index))
                {
                    *slot = val;
                    count += 1;
                }
            }
        }
        if count == 0 {
            return None;
        }
        self.busy = Some(BusyKind::WritingKeymap);
        self.pending_edits.clear();
        Some(WritePlan {
            kind: WriteKind::Keymap,
            count,
            target,
        })
    }

    // ---- lighting edits --------------------------------------------------

    fn current_draft_light(&self) -> Light {
        self.draft.draft.lighting.unwrap_or_else(mock_lighting)
    }

    fn update_light(&mut self, f: impl FnOnce(&mut Light)) -> bool {
        if self.busy.is_some() {
            return false;
        }
        if self.draft.base.lighting.is_none() {
            self.set_toast(ToastKind::Error, "灯效读取失败，请重新检测设备");
            return false;
        }
        let mut light = self.current_draft_light();
        let before = light;
        f(&mut light);
        if before == light {
            return false;
        }
        let res = self.draft.set_lighting(Some(light)).unwrap_or(false);
        if res {
            self.persist();
        }
        res
    }

    pub fn set_effect(&mut self, value: i32) -> bool {
        let v = value.clamp(0, 18) as u8;
        self.update_light(|l| l.effect = v)
    }

    pub fn set_brightness(&mut self, value: i32) -> bool {
        let v = value.clamp(0, 9) as u8;
        self.update_light(|l| l.brightness = v)
    }

    pub fn set_speed(&mut self, value: i32) -> bool {
        let v = value.clamp(0, 4) as u8;
        self.update_light(|l| l.effect_speed = v)
    }

    pub fn set_hue(&mut self, value: i32) -> bool {
        let v = value.clamp(0, 255) as u8;
        self.update_light(|l| l.hue = v)
    }

    pub fn set_saturation(&mut self, value: i32) -> bool {
        let v = value.clamp(0, 255) as u8;
        self.update_light(|l| l.saturation = v)
    }

    pub fn revert_lighting(&mut self) {
        if self.busy.is_some() {
            return;
        }
        if self.has_lighting_changes() {
            let base_light = self.draft.base.lighting;
            let _ = self.draft.set_lighting(base_light);
            self.persist();
            self.set_toast(ToastKind::Info, "已撤销灯效修改 · 恢复为键盘当前值");
        }
    }

    pub fn request_write_lighting(&mut self) -> Option<WritePlan> {
        if !self.connected || self.busy.is_some() || !self.has_lighting_changes() {
            return None;
        }
        let mut target = self.draft.base.clone();
        target.macros_base64 = None;
        target.created_at = iqunix_core::now();
        target.lighting = self.draft.draft.lighting;
        self.busy = Some(BusyKind::WritingLighting);
        Some(WritePlan {
            kind: WriteKind::Lighting,
            count: 1,
            target,
        })
    }

    // ---- write completion ------------------------------------------------

    fn merge_device_snapshot(&mut self, new_device: Backup) -> Result<()> {
        let m = self.draft.merge_with(&new_device)?;
        if !m.is_clean() {
            return Err(anyhow!("设备当前值与草稿冲突"));
        }
        let target = m.clean_target()?;
        self.draft.commit_merge(&new_device, target)?;
        Ok(())
    }

    pub fn finish_mock_write(&mut self, plan: WritePlan) {
        let (backup_name, toast_text, kind_str) = match plan.kind {
            WriteKind::Keymap => (
                "写入键位前",
                format!("模拟写入完成 · 已回读验证 · {} 个键", plan.count),
                "keys",
            ),
            WriteKind::Lighting => (
                "写入灯效前",
                "模拟写入完成 · 已回读验证 · 灯效".to_string(),
                "light",
            ),
        };
        let _ = kind_str;
        let current = self.mock_device.clone().unwrap_or_else(mock_device);
        let created =
            match archive_mock_backup(&self.mock_root, BackupKind::Auto, backup_name, &current) {
                Ok(e) => e,
                Err(e) => {
                    self.busy = None;
                    self.set_toast(ToastKind::Error, format!("写前备份失败，键盘未修改：{e:#}"));
                    return;
                }
            };
        let mut new_device = plan.target.clone();
        new_device.created_at = iqunix_core::now();
        new_device.macros_base64 = None;
        if let Err(e) = self.merge_device_snapshot(new_device.clone()) {
            self.busy = None;
            self.set_toast(ToastKind::Error, format!("模拟写入回读不一致：{e:#}"));
            return;
        }
        self.mock_device = Some(new_device);
        self.persist();
        self.refresh_backups();
        self.busy = None;
        self.set_toast_action(
            ToastKind::Success,
            toast_text,
            ToastAction::OpenBackup(created.id),
        );
    }

    pub fn finish_real_write(
        &mut self,
        kind: WriteKind,
        result: std::result::Result<Backup, String>,
    ) {
        self.busy = None;
        match result {
            Ok(read) => {
                let merge_res = self.draft.merge_with(&read);
                match merge_res {
                    Ok(m) if m.is_clean() => {
                        if let Ok(target) = m.clean_target() {
                            let _ = self.draft.commit_merge(&read, target);
                        }
                    }
                    Ok(m) => {
                        let n = m.conflicts().len();
                        self.pending_merge = Some(PendingMerge {
                            purpose: MergePurpose::Reconnect,
                            current: read.clone(),
                            choices: vec![None; n],
                            merge: m,
                        });
                        self.dialog = Dialog::Conflicts;
                    }
                    Err(e) => {
                        self.set_toast(ToastKind::Error, format!("写入后核对失败：{e:#}"));
                        return;
                    }
                }
                self.persist();
                self.refresh_backups();
                let auto_id = self
                    .backups
                    .iter()
                    .find(|b| b.kind == BackupKind::Auto)
                    .map(|b| b.id);
                let msg = match kind {
                    WriteKind::Keymap => "写入完成 · 已回读验证 · 键位",
                    WriteKind::Lighting => "写入完成 · 已回读验证 · 灯效",
                };
                match auto_id {
                    Some(id) => {
                        self.set_toast_action(ToastKind::Success, msg, ToastAction::OpenBackup(id))
                    }
                    None => self.set_toast(ToastKind::Success, msg),
                }
            }
            Err(msg) => {
                if msg.contains("写前备份") {
                    self.set_toast(ToastKind::Error, format!("写前备份失败，键盘未修改：{msg}"));
                } else {
                    self.connected = false;
                    self.persist();
                    self.set_toast(
                        ToastKind::Error,
                        format!(
                            "写入中断，实际结果待核对；草稿已保留。重新检测后将读回核对（{msg}）"
                        ),
                    );
                }
            }
        }
    }

    // ---- connection / reconnect -----------------------------------------

    pub fn simulate_disconnect(&mut self) {
        if self.mode == Mode::Mock && self.connected && self.busy.is_none() {
            self.connected = false;
            self.mock_reconnect_scenario = MockReconnectScenario::Unchanged;
            self.dialog = Dialog::None;
            self.persist();
            self.set_toast(ToastKind::Info, "模拟已断开 · 草稿已保留");
        }
    }

    pub fn start_mock_reconnect(&mut self, scenario: MockReconnectScenario) -> bool {
        if self.mode != Mode::Mock || self.busy.is_some() {
            return false;
        }
        self.mock_reconnect_scenario = scenario;
        self.busy = Some(BusyKind::Reconnecting);
        true
    }

    fn mock_reconnect_current(&self) -> Backup {
        let mut current = self.mock_device.clone().unwrap_or_else(mock_device);
        match self.mock_reconnect_scenario {
            MockReconnectScenario::Unchanged => {}
            MockReconnectScenario::DeviceEqualsDraft => {
                if let (Some(layer), Some(val)) = (
                    current.keymap.layers.get_mut(0),
                    self.draft
                        .draft
                        .keymap
                        .layers
                        .first()
                        .and_then(|l| l.get(CAPS_INDEX)),
                ) {
                    if let Some(slot) = layer.get_mut(CAPS_INDEX) {
                        *slot = *val;
                    }
                }
            }
            MockReconnectScenario::DeviceConflict => {
                if let Some(slot) = current
                    .keymap
                    .layers
                    .get_mut(0)
                    .and_then(|l| l.get_mut(CAPS_INDEX))
                {
                    *slot = 0x00E0; // 左 Control — different from both base and draft.
                }
            }
        }
        current.created_at = iqunix_core::now();
        current
    }

    pub fn finish_mock_reconnect(&mut self) {
        if self.mode != Mode::Mock {
            self.busy = None;
            return;
        }
        let scenario = self.mock_reconnect_scenario;
        let current = self.mock_reconnect_current();
        self.mock_device = Some(current.clone());
        let before = self.all_diff_count();
        let merge_res = self.draft.merge_with(&current);
        self.busy = None;
        self.connected = true;
        match merge_res {
            Ok(m) if m.is_clean() => {
                if let Ok(target) = m.clean_target() {
                    let _ = self.draft.commit_merge(&current, target);
                }
                self.persist();
                let after = self.all_diff_count();
                let msg = if scenario == MockReconnectScenario::DeviceEqualsDraft
                    && before > 0
                    && after == 0
                {
                    "已重新连接（模拟）· 设备值已与草稿一致，差异已消除".to_string()
                } else {
                    "已重新连接（模拟）· 已读回并核对草稿".to_string()
                };
                self.set_toast(ToastKind::Success, msg);
            }
            Ok(m) => {
                let n = m.conflicts().len();
                self.pending_merge = Some(PendingMerge {
                    purpose: MergePurpose::Reconnect,
                    current,
                    choices: vec![None; n],
                    merge: m,
                });
                self.dialog = Dialog::Conflicts;
                self.set_toast(
                    ToastKind::Info,
                    format!("已重新连接（模拟）· 发现 {n} 处冲突，请选择保留哪一边"),
                );
            }
            Err(e) => {
                self.set_toast(ToastKind::Error, format!("重连核对失败：{e:#}"));
            }
        }
    }

    pub fn start_real_reconnect(&mut self) -> bool {
        if self.mode != Mode::Real || self.busy.is_some() {
            return false;
        }
        self.busy = Some(BusyKind::Reconnecting);
        true
    }

    pub fn finish_real_reconnect(&mut self, result: std::result::Result<ProbeData, String>) {
        self.busy = None;
        if self.mode != Mode::Real {
            return;
        }
        match result {
            Ok(data) => {
                // A device id embeds the USB location. Only the exact same
                // physical port/device may automatically inherit the draft;
                // a different location could be another keyboard of the same
                // model, so ask the user to verify instead of rebinding.
                let saved_id = self.device_id.clone();
                if saved_id.as_deref() != Some(data.device_id.as_str()) {
                    let old = saved_id.as_deref().unwrap_or("未知设备");
                    self.connected = false;
                    let msg = format!(
                        "设备位置已变化（原 {}，现 {}）。请核对是否仍为同一把键盘；草稿未绑定到新设备。",
                        old, data.device_id
                    );
                    self.notice = Some(msg.clone());
                    self.set_toast(ToastKind::Error, msg);
                    return;
                }
                self.device_name = data.device_name;
                let current = data.snapshot;
                let before = self.all_diff_count();
                match self.draft.merge_with(&current) {
                    Ok(m) if m.is_clean() => {
                        if let Ok(target) = m.clean_target() {
                            let _ = self.draft.commit_merge(&current, target);
                        }
                        self.connected = true;
                        self.persist();
                        let after = self.all_diff_count();
                        let msg = if before > 0 && after == 0 {
                            "已重新连接 · 设备值已与草稿一致，差异已消除"
                        } else {
                            "已重新连接 · 已读回并核对草稿"
                        };
                        self.set_toast(ToastKind::Success, msg);
                    }
                    Ok(m) => {
                        let n = m.conflicts().len();
                        self.connected = true;
                        self.pending_merge = Some(PendingMerge {
                            purpose: MergePurpose::Reconnect,
                            current,
                            choices: vec![None; n],
                            merge: m,
                        });
                        self.dialog = Dialog::Conflicts;
                        self.set_toast(
                            ToastKind::Info,
                            format!("已重新连接 · 发现 {n} 处冲突，请选择保留哪一边"),
                        );
                    }
                    Err(e) => {
                        self.set_toast(ToastKind::Error, format!("重连核对失败：{e:#}"));
                    }
                }
            }
            Err(msg) => {
                self.connected = false;
                self.set_toast(ToastKind::Error, format!("仍未检测到原设备：{msg}"));
            }
        }
    }

    /// Initial auto-probe failed: stay in mock mode with an explicit notice.
    pub fn set_fallback_notice(&mut self, reason: &str) {
        self.real_probing = false;
        self.notice = Some(format!(
            "未检测到 MQ80 USB（{reason}），已使用模拟模式。模拟数据与真机草稿完全隔离。"
        ));
    }

    /// Initial auto-probe succeeded while showing mock state: adopt real mode.
    pub fn adopt_real(&mut self, data: ProbeData) {
        let screen = self.screen;
        let reduce_motion = self.reduce_motion;
        let disconnected = self.startup_disconnected;
        match DesktopState::new_real(data.device_id, data.snapshot, disconnected, reduce_motion) {
            Ok(mut real) => {
                real.screen = screen;
                *self = real;
            }
            Err(e) => self.notice = Some(format!("无法加载设备草稿，保留模拟模式：{e:#}")),
        }
    }

    pub fn mode_notice(&self) -> String {
        match self.mode {
            Mode::Mock => "模拟模式：独立模拟数据 · 不会读写真机".into(),
            Mode::Real => "真机模式：MQ80 USB · Raw HID".into(),
        }
    }

    // ---- conflicts -------------------------------------------------------

    pub fn conflict_count(&self) -> usize {
        self.pending_merge
            .as_ref()
            .map(|p| p.merge.conflicts().len())
            .unwrap_or(0)
    }

    pub fn choose_conflict(&mut self, index: usize, choice: i32) {
        let Some(pm) = self.pending_merge.as_mut() else {
            return;
        };
        if index < pm.choices.len() {
            pm.choices[index] = match choice {
                1 => Some(Resolution::Local),
                2 => Some(Resolution::Device),
                _ => None,
            };
        }
    }

    pub fn set_all_conflicts(&mut self, choice: i32) {
        let res = match choice {
            1 => Some(Resolution::Local),
            2 => Some(Resolution::Device),
            _ => None,
        };
        if let Some(pm) = self.pending_merge.as_mut() {
            pm.choices.fill(res);
        }
    }

    pub fn conflicts_ready(&self) -> bool {
        self.pending_merge
            .as_ref()
            .is_some_and(|p| p.choices.iter().all(|c| c.is_some()))
    }

    pub fn confirm_conflicts(&mut self) {
        if !self.conflicts_ready() {
            return;
        }
        let Some(pm) = self.pending_merge.take() else {
            return;
        };
        let choices: Vec<Resolution> = pm.choices.iter().map(|c| c.unwrap()).collect();
        let resolved = match pm.merge.resolve(&choices) {
            Ok(r) => r,
            Err(e) => {
                self.pending_merge = Some(pm);
                self.set_toast(ToastKind::Error, format!("无法应用冲突选择：{e:#}"));
                return;
            }
        };
        match pm.purpose {
            MergePurpose::Reconnect | MergePurpose::Startup => {
                if let Err(e) = self.draft.commit_merge(&pm.current, resolved) {
                    self.set_toast(ToastKind::Error, format!("合并草稿失败：{e:#}"));
                    return;
                }
                if self.mode == Mode::Mock {
                    self.mock_device = Some(pm.current.clone());
                }
                self.connected = true;
                self.persist();
                self.dialog = Dialog::None;
                let msg = if pm.purpose == MergePurpose::Startup {
                    "已按选择核对上次草稿 · 键盘不会被自动修改"
                } else {
                    "已重新连接 · 冲突已按选择处理"
                };
                self.set_toast(ToastKind::Success, msg);
            }
            MergePurpose::BackupLoad => {
                let (km, lt) = (self.restore_keymap, self.restore_lighting);
                let new_draft = match EditDraft::from_parts(
                    self.draft.scope.clone(),
                    self.draft.base.clone(),
                    resolved,
                ) {
                    Ok(d) => d,
                    Err(e) => {
                        self.set_toast(ToastKind::Error, format!("载入草稿失败：{e:#}"));
                        return;
                    }
                };
                self.draft = new_draft;
                self.undo_stack.clear();
                self.redo_stack.clear();
                self.persist();
                self.dialog = Dialog::None;
                self.navigate_after_backup_load(km, lt);
            }
        }
    }

    fn navigate_after_backup_load(&mut self, keymap_selected: bool, lighting_selected: bool) {
        let has_key = self.has_keymap_changes() && keymap_selected;
        let has_light = self.has_lighting_changes() && lighting_selected;
        let parts = match (has_key, has_light) {
            (true, true) => "键位与灯效",
            (true, false) => "键位",
            (false, true) => "灯效",
            (false, false) => "无变化",
        };
        if has_key {
            self.screen = Screen::Mapping;
        } else if has_light {
            self.screen = Screen::Lighting;
        }
        self.set_toast(
            ToastKind::Success,
            format!("已载入草稿（{parts}）· 尚未写入键盘，确认后再写入"),
        );
    }

    // ---- backups ---------------------------------------------------------

    pub fn refresh_backups(&mut self) {
        self.backups = list_backups(&self.backup_dir);
        if let Some(id) = self.selected_backup {
            if self.find_entry(id).is_none() {
                self.selected_backup = None;
            }
        }
    }

    fn ensure_backup_selection(&mut self) {
        if self.selected_backup.is_some() {
            return;
        }
        let list: Vec<(u64, String)> = self
            .filtered_backups()
            .iter()
            .map(|e| (e.id, e.name.clone()))
            .collect();
        if list.is_empty() {
            self.restore_keymap = false;
            self.restore_lighting = false;
            return;
        }
        // Prefer the "办公配置" demo backup when present, otherwise the first.
        let pick = list
            .iter()
            .find(|(_, n)| n == "办公配置")
            .map(|(id, _)| *id)
            .unwrap_or(list[0].0);
        self.select_backup_by_id(pick);
    }

    pub fn set_backup_filter(&mut self, filter: BackupFilter) {
        self.backup_filter = filter;
        let visible: Vec<u64> = self.filtered_backups().iter().map(|e| e.id).collect();
        match self.selected_backup {
            Some(id) if visible.contains(&id) => {}
            _ => {
                self.selected_backup = None;
                self.ensure_backup_selection();
                if self.selected_backup.is_none() {
                    self.restore_keymap = false;
                    self.restore_lighting = false;
                }
            }
        }
    }

    pub fn filtered_backups(&self) -> Vec<&BackupEntry> {
        let want = |k: BackupKind| match self.backup_filter {
            BackupFilter::All => true,
            BackupFilter::Auto => k == BackupKind::Auto,
            BackupFilter::Manual => k == BackupKind::Manual,
        };
        let mut list: Vec<&BackupEntry> = self
            .backups
            .iter()
            .chain(self.imported.iter())
            .filter(|e| want(e.kind))
            .collect();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        list
    }

    pub fn find_entry(&self, id: u64) -> Option<&BackupEntry> {
        self.backups
            .iter()
            .chain(self.imported.iter())
            .find(|e| e.id == id)
    }

    pub fn selected_entry(&self) -> Option<&BackupEntry> {
        self.selected_backup.and_then(|id| self.find_entry(id))
    }

    pub fn select_backup_index(&mut self, idx: usize) {
        let id = self.filtered_backups().get(idx).map(|e| e.id);
        if let Some(id) = id {
            self.select_backup_by_id(id);
        }
    }

    pub fn select_backup_by_id(&mut self, id: u64) {
        if self.find_entry(id).is_none() {
            return;
        }
        self.selected_backup = Some(id);
        let Some(entry) = self.find_entry(id) else {
            return;
        };
        let diff = backup_diff_for(&self.draft.base, entry);
        if !diff.compatible {
            self.restore_keymap = false;
            self.restore_lighting = false;
        } else {
            // Default: keymap if it has changes; otherwise lighting (matches
            // the design where only keymap is ticked for 办公配置).
            self.restore_keymap = !diff.keymap.is_empty();
            self.restore_lighting = diff.keymap.is_empty() && !diff.lighting.is_empty();
        }
    }

    pub fn current_diff(&self) -> Option<BackupDiff> {
        let entry = self.selected_entry()?;
        Some(backup_diff_for(&self.draft.base, entry))
    }

    pub fn toggle_restore_keymap(&mut self) {
        if let Some(diff) = self.current_diff() {
            if diff.compatible {
                self.restore_keymap = !self.restore_keymap;
            }
        }
    }

    pub fn toggle_restore_lighting(&mut self) {
        if let Some(diff) = self.current_diff() {
            if diff.compatible {
                self.restore_lighting = !self.restore_lighting;
            }
        }
    }

    pub fn restore_selected_count(&self) -> usize {
        match self.current_diff() {
            Some(diff) if diff.compatible => {
                let k = if self.restore_keymap {
                    diff.keymap.len()
                } else {
                    0
                };
                let l = if self.restore_lighting {
                    diff.lighting.len()
                } else {
                    0
                };
                k + l
            }
            _ => 0,
        }
    }

    pub fn restore_summary(&self) -> String {
        let Some(entry) = self.selected_entry() else {
            return "未选择备份".into();
        };
        let Some(diff) = self.current_diff() else {
            return String::new();
        };
        if !diff.compatible {
            return format!(
                "不兼容 · 仅可查看与导出（{} 项不匹配）",
                diff.mismatches.len()
            );
        }
        let mut parts = Vec::new();
        if self.restore_keymap && !diff.keymap.is_empty() {
            parts.push("键位");
        }
        if self.restore_lighting && !diff.lighting.is_empty() {
            parts.push("灯效");
        }
        let count = self.restore_selected_count();
        if parts.is_empty() {
            let total = diff.keymap.len() + diff.lighting.len();
            if total == 0 {
                format!("{} · 与键盘当前配置一致", entry.name)
            } else {
                "未选择恢复内容".into()
            }
        } else {
            format!("已选择{} · {} 处变化", parts.join("、"), count)
        }
    }

    /// Load the selected backup's chosen categories into the editor draft.
    /// Never writes hardware.
    pub fn request_load_backup_draft(&mut self) {
        if self.busy.is_some() {
            return;
        }
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        let diff = backup_diff_for(&self.draft.base, &entry);
        if !diff.compatible || self.restore_selected_count() == 0 {
            return;
        }
        let base = self.draft.base.clone();
        let mut target = base.clone();
        target.created_at = iqunix_core::now();
        target.macros_base64 = None;
        if self.restore_keymap {
            target.keymap = entry.backup.keymap.clone();
        }
        if self.restore_lighting {
            target.lighting = entry.backup.lighting;
        }
        let (km, lt) = (self.restore_keymap, self.restore_lighting);
        match merge(&self.draft.base, &self.draft.draft, &target) {
            Ok(m) if m.is_clean() => {
                let resolved = match m.clean_target() {
                    Ok(r) => r,
                    Err(e) => {
                        self.set_toast(ToastKind::Error, format!("载入草稿失败：{e:#}"));
                        return;
                    }
                };
                match EditDraft::from_parts(self.draft.scope.clone(), base, resolved) {
                    Ok(d) => {
                        self.draft = d;
                        self.undo_stack.clear();
                        self.redo_stack.clear();
                        self.persist();
                        self.navigate_after_backup_load(km, lt);
                    }
                    Err(e) => {
                        self.set_toast(ToastKind::Error, format!("载入草稿失败：{e:#}"));
                    }
                }
            }
            Ok(m) => {
                let n = m.conflicts().len();
                self.pending_merge = Some(PendingMerge {
                    purpose: MergePurpose::BackupLoad,
                    current: target,
                    choices: vec![None; n],
                    merge: m,
                });
                self.dialog = Dialog::Conflicts;
            }
            Err(e) => {
                self.set_toast(ToastKind::Error, format!("载入草稿失败：{e:#}"));
            }
        }
    }

    // ---- backup manage ---------------------------------------------------

    pub fn open_new_backup_dialog(&mut self) {
        if self.busy.is_some() {
            return;
        }
        self.backup_name_input = "手动备份".into();
        self.dialog = Dialog::NewBackup;
    }

    pub fn set_new_backup_name(&mut self, name: String) {
        self.backup_name_input = name;
    }

    pub fn set_import_path(&mut self, path: String) {
        self.import_path_input = path;
    }

    /// Confirm "立即备份". Mock creates it immediately; real returns a job.
    pub fn confirm_new_backup(&mut self) -> Option<RealBackupJob> {
        let name = self.backup_name_input.trim().to_string();
        let name = if name.is_empty() {
            "手动备份".to_string()
        } else {
            name
        };
        self.dialog = Dialog::None;
        match self.mode {
            Mode::Mock => {
                if !self.connected {
                    self.set_toast(ToastKind::Error, "设备未连接，无法立即备份");
                    return None;
                }
                let current = self.mock_device.clone().unwrap_or_else(mock_device);
                match archive_mock_backup(&self.mock_root, BackupKind::Manual, &name, &current) {
                    Ok(entry) => {
                        self.refresh_backups();
                        self.backup_filter = BackupFilter::All;
                        self.select_backup_by_id(entry.id);
                        self.set_toast(ToastKind::Success, format!("已创建模拟备份：{name}"));
                    }
                    Err(e) => self.set_toast(ToastKind::Error, format!("备份失败：{e:#}")),
                }
                None
            }
            Mode::Real => {
                if !self.connected {
                    self.set_toast(ToastKind::Error, "设备未连接，无法立即备份");
                    return None;
                }
                self.busy = Some(BusyKind::BackingUp);
                Some(RealBackupJob {
                    device_id: self.device_id.clone(),
                    name,
                    backup_dir: self.backup_dir.clone(),
                })
            }
        }
    }

    pub fn finish_real_backup(&mut self, result: std::result::Result<BackupEntry, String>) {
        self.busy = None;
        match result {
            Ok(entry) => {
                self.refresh_backups();
                if self.find_entry(entry.id).is_some() {
                    self.backup_filter = BackupFilter::All;
                    self.select_backup_by_id(entry.id);
                }
                self.set_toast(ToastKind::Success, format!("已创建备份：{}", entry.name));
            }
            Err(e) => self.set_toast(ToastKind::Error, format!("备份失败：{e}")),
        }
    }

    pub fn open_import_dialog(&mut self) {
        self.import_path_input.clear();
        self.dialog = Dialog::Import;
    }

    pub fn import_sample(&mut self, compatible: bool) {
        let backup = sample_import_backup(compatible, &self.draft.base.device);
        let name = if compatible {
            "导入示例 · 办公配置"
        } else {
            "导入示例 · 旧设备（不兼容）"
        };
        let created_at = backup.created_at.clone();
        let entry = BackupEntry {
            id: crate::backups::fnv1a(&format!("import|{name}|{created_at}")),
            name: name.into(),
            kind: BackupKind::Manual,
            time_label: format_time_label(&created_at),
            created_at,
            backup,
            file_name: String::new(),
            path: None,
            imported: true,
        };
        let id = entry.id;
        self.imported.push(entry);
        self.backup_filter = BackupFilter::All;
        self.dialog = Dialog::None;
        self.select_backup_by_id(id);
        self.set_toast(
            ToastKind::Success,
            format!("已导入备份（仅本次会话）：{name}"),
        );
    }

    pub fn confirm_import_path(&mut self) {
        let path = PathBuf::from(self.import_path_input.trim());
        if self.import_path_input.trim().is_empty() {
            self.set_toast(ToastKind::Error, "请输入备份 JSON 文件路径");
            return;
        }
        match Backup::load(&path) {
            Ok(backup) => {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("导入的备份");
                let (kind, name) = crate::backups::parse_backup_stem(stem);
                let created_at = backup.created_at.clone();
                let entry = BackupEntry {
                    id: crate::backups::fnv1a(&format!("import|{}|{}", path.display(), created_at)),
                    name: name.clone(),
                    kind,
                    time_label: format_time_label(&created_at),
                    created_at,
                    backup,
                    file_name: path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string(),
                    path: None,
                    imported: true,
                };
                let id = entry.id;
                self.imported.push(entry);
                self.backup_filter = BackupFilter::All;
                self.dialog = Dialog::None;
                self.select_backup_by_id(id);
                self.set_toast(ToastKind::Success, format!("已导入备份：{name}"));
            }
            Err(e) => {
                self.set_toast(ToastKind::Error, format!("无法导入备份：{e:#}"));
            }
        }
    }

    pub fn open_export_dialog(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let json = serde_json::to_string_pretty(&entry.backup).unwrap_or_default();
        let id = entry.id;
        self.export_json = json;
        self.dialog = Dialog::Export { entry_id: id };
    }

    pub fn save_export(&mut self) {
        let Dialog::Export { entry_id } = self.dialog else {
            return;
        };
        let Some(entry) = self.find_entry(entry_id) else {
            return;
        };
        // 固定脚本，文件名和路径不拼入 AppleScript。用户取消时保留预览。
        let result = std::process::Command::new("/usr/bin/osascript")
            .args(["-e",r#"try
                return POSIX path of (choose file name with prompt "导出到新文件" default name "MQ80.json")
            on error number -128
                return ""
            end try"#]).output();
        let path = match result {
            Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
                .trim_end_matches('\n')
                .to_owned(),
            _ => {
                self.set_toast(ToastKind::Error, "无法打开保存窗口");
                return;
            }
        };
        if path.is_empty() {
            return;
        }
        let result = entry.backup.save(std::path::Path::new(&path));
        self.dialog = Dialog::None;
        match result {
            Ok(()) => self.set_toast(ToastKind::Success, format!("已导出到 {path}")),
            Err(e) => self.set_toast(
                ToastKind::Error,
                format!("导出失败，请选择未使用的文件名：{e:#}"),
            ),
        }
    }

    pub fn open_delete_dialog(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let id = entry.id;
        self.pending_delete = Some(id);
        self.dialog = Dialog::DeleteConfirm { entry_id: id };
    }

    pub fn confirm_delete(&mut self) {
        let Some(id) = self.pending_delete.take() else {
            self.dialog = Dialog::None;
            return;
        };
        let Some(entry) = self.find_entry(id).cloned() else {
            self.dialog = Dialog::None;
            return;
        };
        if entry.imported {
            self.imported.retain(|e| e.id != id);
            self.dialog = Dialog::None;
            if self.selected_backup == Some(id) {
                self.selected_backup = None;
                self.ensure_backup_selection();
            }
            self.set_toast(ToastKind::Info, format!("已移除导入的备份：{}", entry.name));
            return;
        }
        if let Some(path) = &entry.path {
            match fs::remove_file(path) {
                Ok(()) => {
                    self.dialog = Dialog::None;
                    self.selected_backup = None;
                    self.refresh_backups();
                    self.ensure_backup_selection();
                    self.set_toast(ToastKind::Info, format!("已删除备份：{}", entry.name));
                }
                Err(e) => {
                    self.dialog = Dialog::None;
                    self.set_toast(ToastKind::Error, format!("删除失败：{e}"));
                }
            }
        }
    }

    pub fn backup_dir_display(&self) -> String {
        self.backup_dir.display().to_string()
    }

    pub fn draft_dir_display(&self) -> String {
        self.draft_store.root().display().to_string()
    }

    pub fn open_backup_folder(&mut self) -> Result<PathBuf> {
        let dir = self.backup_dir.clone();
        fs::create_dir_all(&dir)?;
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open").arg(&dir).spawn()?;
        }
        Ok(dir)
    }

    // ---- screen / dialogs ------------------------------------------------

    pub fn navigate(&mut self, screen: Screen) {
        self.screen = screen;
    }

    pub fn open_diagnostics_dialog(&mut self) {
        self.dialog = Dialog::Diagnostics;
    }

    pub fn open_settings_dialog(&mut self) {
        self.dialog = Dialog::Settings;
    }

    pub fn close_dialog(&mut self) {
        match self.dialog {
            Dialog::Conflicts => {
                // Conflicts require a choice; only BackupLoad can be dismissed.
                if let Some(pm) = &self.pending_merge {
                    if pm.purpose == MergePurpose::BackupLoad {
                        self.pending_merge = None;
                        self.dialog = Dialog::None;
                    }
                }
            }
            _ => {
                self.dialog = Dialog::None;
                self.pending_delete = None;
            }
        }
    }

    /// Handle the dialog's primary button. Returns follow-up work for the UI.
    pub fn dialog_primary(&mut self) -> PrimaryAction {
        match self.dialog.clone() {
            Dialog::None => PrimaryAction::None,
            Dialog::WriteConfirm => match self.confirm_write_keymap() {
                Some(plan) => PrimaryAction::Write(plan),
                None => PrimaryAction::None,
            },
            Dialog::RevertConfirm => {
                self.revert_key_changes();
                PrimaryAction::None
            }
            Dialog::Export { .. } => {
                self.save_export();
                PrimaryAction::None
            }
            Dialog::Import => {
                if self.mode == Mode::Real {
                    self.confirm_import_path();
                } else {
                    self.dialog = Dialog::None;
                }
                PrimaryAction::None
            }
            Dialog::NewBackup => match self.confirm_new_backup() {
                Some(job) => PrimaryAction::RealBackup(job),
                None => PrimaryAction::None,
            },
            Dialog::DeleteConfirm { .. } => {
                self.confirm_delete();
                PrimaryAction::None
            }
            Dialog::Diagnostics => {
                self.dialog = Dialog::None;
                if !self.connected {
                    PrimaryAction::Reconnect
                } else {
                    PrimaryAction::None
                }
            }
            Dialog::Conflicts => {
                self.confirm_conflicts();
                PrimaryAction::None
            }
            Dialog::Settings => {
                self.dialog = Dialog::None;
                PrimaryAction::None
            }
        }
    }
}

/// Real backups directory (`<app support>/Backups`, override for tests).
pub fn real_backups_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("IQUNIX_DESKTOP_BACKUP_DIR") {
        return PathBuf::from(dir);
    }
    iqunix_core::backups()
}

pub fn backup_diff_for(current: &Backup, entry: &BackupEntry) -> BackupDiff {
    let mismatches = compatibility_mismatches(&current.device, &entry.backup.device);
    let compatible = mismatches.is_empty();
    let has_macros = entry.backup.macros_base64.is_some();
    if !compatible {
        return BackupDiff {
            compatible: false,
            mismatches,
            keymap: Vec::new(),
            lighting: Vec::new(),
            has_macros,
        };
    }
    let keymap = key_diffs_between(current, &entry.backup);
    let lighting = lighting_diffs_between(current.lighting, entry.backup.lighting);
    BackupDiff {
        compatible: true,
        mismatches,
        keymap,
        lighting,
        has_macros,
    }
}

/// Lighting colour helpers exposed to the UI.
pub fn lighting_color_strings(light: &Light) -> (String, String, String, String) {
    let (r, g, b) = hsv_to_rgb(light.hue, light.saturation, 255);
    let vivid = format!("#{r:02x}{g:02x}{b:02x}");
    let (r2, g2, b2) = hsv_to_rgb(light.hue, (light.saturation as u16 * 105 / 255) as u8, 242);
    let soft = format!("#{r2:02x}{g2:02x}{b2:02x}");
    let (r3, g3, b3) = hsv_to_rgb(
        light.hue,
        light.saturation,
        (60 + light.brightness as u16 * 195 / 9) as u8,
    );
    let key_fill = format!("#{r3:02x}{g3:02x}{b3:02x}");
    let hue_name = hue_color_name(light.hue).to_string();
    (vivid, soft, key_fill, hue_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::MQ80_DEFINITION_BYTES;

    const DEV_A: &str = "320F:5055:00100000";
    const DEV_B: &str = "320F:5055:00200000";

    fn real_state(dir: &std::path::Path, device_id: &str, snapshot: Backup) -> DesktopState {
        let store = DraftStore::new(dir.join("Drafts"));
        DesktopState::new_real_with(
            device_id.to_string(),
            snapshot,
            false,
            true,
            store,
            dir.join("Backups"),
        )
        .unwrap()
    }

    #[test]
    fn real_scope_fingerprint_contains_definition_and_device_id() {
        let fp = real_scope_fingerprint(DEV_A);
        assert!(fp.contains(&definition_fingerprint(MQ80_DEFINITION_BYTES)));
        assert!(fp.contains(DEV_A));
        assert_ne!(fp, real_scope_fingerprint(DEV_B));
        assert_ne!(fp, mock_fingerprint());
    }

    #[test]
    fn same_model_devices_on_different_locations_do_not_share_drafts() {
        let tmp = tempfile::tempdir().unwrap();
        let snapshot = mock_device();

        let mut a = real_state(tmp.path(), DEV_A, snapshot.clone());
        assert_eq!(a.device_id.as_deref(), Some(DEV_A));
        assert_eq!(a.draft.scope.mode, DeviceMode::Real);
        assert!(a.draft.scope.definition_fingerprint.contains(DEV_A));
        assert!(!a.draft.scope.definition_fingerprint.contains(DEV_B));
        assert!(a.pick_keycode(0x0029));
        assert_eq!(a.all_diff_count(), 1);

        // A second keyboard of the same model at another USB location must
        // start clean instead of inheriting the first keyboard's draft.
        let b = real_state(tmp.path(), DEV_B, snapshot.clone());
        assert_eq!(b.device_id.as_deref(), Some(DEV_B));
        assert_eq!(b.all_diff_count(), 0);
        assert_ne!(a.draft.scope.relative_path(), b.draft.scope.relative_path());
        assert!(!b.draft.has_changes());

        // The original keyboard still reloads its own draft.
        let reloaded = real_state(tmp.path(), DEV_A, snapshot);
        assert_eq!(reloaded.all_diff_count(), 1);
        assert_eq!(reloaded.draft.draft.keymap.layers[0][CAPS_INDEX], 0x0029);
    }

    #[test]
    fn reconnect_rejects_changed_usb_location_and_keeps_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let mut st = real_state(tmp.path(), DEV_A, mock_device());
        assert!(st.pick_keycode(0x0029));
        assert_eq!(st.all_diff_count(), 1);
        let original_scope = st.draft.scope.clone();

        st.connected = false;
        assert!(st.start_real_reconnect());
        let mut other_snapshot = mock_device();
        other_snapshot.keymap.layers[0][CAPS_INDEX] = 0x0029;
        st.finish_real_reconnect(Ok(ProbeData {
            device_id: DEV_B.to_string(),
            device_name: "IQUNIX MQ80".into(),
            snapshot: other_snapshot,
        }));

        // Same model, different USB location: no automatic rebinding.
        assert_eq!(st.device_id.as_deref(), Some(DEV_A));
        assert!(!st.connected);
        assert!(st.busy.is_none());
        assert_eq!(st.draft.scope, original_scope);
        assert_eq!(st.draft.draft.keymap.layers[0][CAPS_INDEX], 0x0029);
        assert_eq!(st.all_diff_count(), 1);
        let toast = st.toast.as_ref().expect("toast prompt");
        assert_eq!(toast.kind, ToastKind::Error);
        assert!(toast.message.contains("位置已变化"), "{}", toast.message);
        assert!(toast.message.contains("核对"), "{}", toast.message);
        assert!(st.notice.as_deref().unwrap_or("").contains("位置已变化"));

        // Nothing was saved under device B's scope.
        let b_scope = DraftScope::new(
            &crate::mock::mock_identity(),
            real_scope_fingerprint(DEV_B),
            DeviceMode::Real,
        )
        .unwrap();
        assert!(st.draft_store.load(&b_scope).unwrap().is_none());
    }

    #[test]
    fn reconnect_same_device_merges_and_keeps_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let mut st = real_state(tmp.path(), DEV_A, mock_device());
        assert!(st.pick_keycode(0x0029));
        st.connected = false;
        assert!(st.start_real_reconnect());
        let current = mock_device();
        st.finish_real_reconnect(Ok(ProbeData {
            device_id: DEV_A.to_string(),
            device_name: "IQUNIX MQ80".into(),
            snapshot: current,
        }));
        assert!(st.connected);
        assert_eq!(st.device_id.as_deref(), Some(DEV_A));
        assert_eq!(st.all_diff_count(), 1);
        assert_eq!(st.draft.draft.keymap.layers[0][CAPS_INDEX], 0x0029);
        match st.toast.as_ref().map(|t| t.kind) {
            Some(ToastKind::Success) => {}
            other => panic!("expected success toast, got {other:?}"),
        }
    }

    #[test]
    fn reconnect_failure_keeps_offline_and_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let mut st = real_state(tmp.path(), DEV_A, mock_device());
        assert!(st.pick_keycode(0x0029));
        st.connected = false;
        assert!(st.start_real_reconnect());
        st.finish_real_reconnect(Err("未找到设备".into()));
        assert!(!st.connected);
        assert_eq!(st.device_id.as_deref(), Some(DEV_A));
        assert_eq!(st.all_diff_count(), 1);
    }
}

#[cfg(test)]
mod workflows {
    use super::*;
    #[test]
    fn cross_layer_partial_write_does_not_commit_other_keys_or_lights() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = DesktopState::new_mock(tmp.path().into(), false, true).unwrap();
        s.select_layer(2);
        s.select_key(CAPS_INDEX);
        let original = s.layer_key(2, CAPS_INDEX);
        assert!(s.pick_keycode(0x04));
        assert!(s.undo());
        assert_eq!(s.layer_key(2, CAPS_INDEX), original);
        assert!(s.redo());
        assert_eq!(s.split_layers(), 2);
        assert!(s.request_write_keymap().is_none());
        assert!(matches!(s.dialog, Dialog::WriteConfirm));
        s.toggle_pending_edit(1);
        let plan = s.confirm_write_keymap().unwrap();
        assert_eq!(plan.count, 1);
        let before = s.draft.base.lighting;
        s.finish_mock_write(plan);
        assert_eq!(s.draft.base.lighting, before);
        assert_eq!(s.key_diffs().len(), 1);
        let remaining = s.key_diffs()[0].layer;
        let light = s.request_write_lighting().unwrap();
        s.finish_mock_write(light);
        assert_eq!(s.key_diffs()[0].layer, remaining);
        assert!(!s.has_lighting_changes());
        let again = DesktopState::new_mock(tmp.path().into(), false, true).unwrap();
        assert_eq!(again.key_diffs().len(), 1);
    }
    #[test]
    fn offline_reconnect_and_restore_only_change_the_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = DesktopState::new_mock(tmp.path().into(), false, true).unwrap();
        s.simulate_disconnect();
        assert!(s.request_write_keymap().is_none());
        assert!(s.request_write_lighting().is_none());
        assert!(s.start_mock_reconnect(MockReconnectScenario::Unchanged));
        s.finish_mock_reconnect();
        assert!(s.connected && s.has_keymap_changes());
        s.revert_key_changes();
        s.revert_lighting();
        let original = s.draft.base.clone();
        let id = s.backups.iter().find(|e| e.name == "办公配置").unwrap().id;
        s.select_backup_by_id(id);
        s.request_load_backup_draft();
        assert!(s.has_keymap_changes());
        assert!(!s.has_lighting_changes());
        assert_eq!(s.draft.base, original);
        assert_eq!(s.mock_device.unwrap().keymap, original.keymap);
    }
}
