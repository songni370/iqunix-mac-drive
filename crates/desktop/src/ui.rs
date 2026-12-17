//! Slint UI bindings: keeps `DesktopState` and the Slint view in sync and
//! dispatches real-device work to worker threads (results return through an
//! mpsc channel polled on the UI thread).

slint::include_modules!();

use crate::backups::BackupEntry;
use crate::data::{
    effect_name_en, effect_name_zh, hsv_to_rgb, hue_color_name, key_by_coord, key_by_id,
    layer_label, layout, COMMON_KEYS, EFFECTS, LAYERS, MEDIA_KEYS, MQ80_DEFINITION_BYTES,
};
use crate::mock::mock_lighting;
use crate::state::{
    format_light_field_value, layer_display, light_field_label, BackupFilter, BusyKind,
    DesktopState, Dialog, LightDiffField, MockReconnectScenario, Mode, PickerMode, PrimaryAction,
    Screen, ToastKind, WriteKind, WritePlan,
};
use crate::worker;
use anyhow::anyhow;
use iqunix_core::draft::{definition_fingerprint, Conflict, Resolution};
use iqunix_core::Light;
use slint::{Color, ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::OnceLock;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Options & worker events
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Auto,
    Light,
    Dark,
}

#[derive(Clone, Debug)]
pub struct UiOptions {
    pub demo: bool,
    pub offline: bool,
    pub screen: i32,
    pub theme: ThemeMode,
    pub width: f32,
    pub height: f32,
    pub snapshot: Option<PathBuf>,
    pub reduce_motion: bool,
    pub animate: bool,
    pub mock_dir: Option<PathBuf>,
}

impl Default for UiOptions {
    fn default() -> Self {
        Self {
            demo: true,
            offline: false,
            screen: 0,
            theme: ThemeMode::Auto,
            width: 1320.0,
            height: 800.0,
            snapshot: None,
            reduce_motion: false,
            animate: false,
            mock_dir: None,
        }
    }
}

enum WorkerEvent {
    StartupProbe(Result<crate::state::ProbeData, String>),
    RealReconnect(Result<crate::state::ProbeData, String>),
    RealWrite {
        kind: WriteKind,
        result: Result<iqunix_core::Backup, String>,
    },
    RealBackup(Result<BackupEntry, String>),
    MockWrite(WritePlan),
    MockReconnect,
}

struct AppCtx {
    state: DesktopState,
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
    dark: bool,
    demo: bool,
}

type Ctx = Rc<RefCell<AppCtx>>;

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Build the Slint window, bind state and run the event loop. Returns the
/// snapshot error (if any) after the loop exits so CLI snapshots fail loudly.
pub fn run(options: UiOptions) -> anyhow::Result<()> {
    let dark = resolve_dark(options.theme);
    let mut reduce_motion = options.reduce_motion;
    if options.snapshot.is_some() && !options.animate {
        // Deterministic screenshots: freeze the breathing preview unless the
        // caller explicitly asks for animation.
        reduce_motion = true;
    }
    if !options.reduce_motion && !(options.snapshot.is_some() && !options.animate) {
        reduce_motion = system_reduce_motion();
    }

    let mock_root = options
        .mock_dir
        .clone()
        .unwrap_or_else(crate::mock::mock_root);
    let mut state = DesktopState::new_mock(mock_root, options.offline, reduce_motion)?;
    if let Some(screen) = Screen::from_index(options.screen) {
        state.navigate(screen);
    }
    if options.demo || options.offline {
        state.dismiss_toast();
    }
    if !options.demo && !options.offline {
        state.dismiss_toast();
        state.real_probing = true;
        state.notice = Some("正在检测 USB MQ80…".into());
    }

    let (tx, rx) = mpsc::channel::<WorkerEvent>();
    let ctx: Ctx = Rc::new(RefCell::new(AppCtx {
        state,
        tx,
        rx,
        dark,
        demo: options.demo,
    }));

    let ui = AppWindow::new()?;
    ui.global::<Theme>().set_dark(dark);
    ui.window()
        .set_size(slint::LogicalSize::new(options.width, options.height));

    refresh(&ui, &ctx.borrow());

    install_callbacks(&ui, &ctx);

    // Background initial probe only in real startup mode; tests and --demo
    // never touch USB devices.
    if !options.demo && !options.offline {
        let tx = ctx.borrow().tx.clone();
        std::thread::spawn(move || {
            let res = worker::probe_real(None);
            let _ = tx.send(WorkerEvent::StartupProbe(res));
        });
    }

    let poll_timer = Timer::default();
    {
        let weak = ui.as_weak();
        let poll_ctx = ctx.clone();
        poll_timer.start(TimerMode::Repeated, Duration::from_millis(40), move || {
            let Some(ui) = weak.upgrade() else { return };
            let events: Vec<WorkerEvent> = {
                let c = poll_ctx.borrow();
                let mut out = Vec::new();
                while let Ok(ev) = c.rx.try_recv() {
                    out.push(ev);
                }
                out
            };
            if events.is_empty() {
                return;
            }
            for ev in events {
                apply_worker_event(&poll_ctx, ev);
                refresh(&ui, &poll_ctx.borrow());
            }
        });
    }

    let snapshot_result: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    if let Some(path) = options.snapshot.clone() {
        let ui_weak = ui.as_weak();
        let snap_err = snapshot_result.clone();
        ui.show()?;
        let delay = if options.animate { 900 } else { 320 };
        Timer::single_shot(Duration::from_millis(delay), move || {
            let Some(ui) = ui_weak.upgrade() else {
                let _ = slint::quit_event_loop();
                return;
            };
            if let Err(e) = save_snapshot(&ui, &path) {
                *snap_err.borrow_mut() = Some(e.to_string());
            }
            let _ = slint::quit_event_loop();
        });
        ui.run()?;
    } else {
        ui.show()?;
        ui.run()?;
    }
    drop(poll_timer);

    if let Some(err) = snapshot_result.borrow().clone() {
        return Err(anyhow!("save snapshot failed: {err}"));
    }
    Ok(())
}

fn save_snapshot(ui: &AppWindow, path: &std::path::Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let buf = ui.window().take_snapshot()?;
    let file = std::fs::File::create(path)?;
    let mut encoder = png::Encoder::new(file, buf.width(), buf.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(buf.as_bytes())?;
    writer.finish()?;
    Ok(())
}

fn resolve_dark(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
        ThemeMode::Auto => system_is_dark(),
    }
}

fn system_is_dark() -> bool {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                return s.trim().eq_ignore_ascii_case("Dark");
            }
        }
        false
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

fn system_reduce_motion() -> bool {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("defaults")
            .args(["read", "com.apple.universalaccess", "reduceMotion"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                return s.trim() == "1";
            }
        }
        false
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

// ---------------------------------------------------------------------------
// Worker results & async helpers
// ---------------------------------------------------------------------------

fn apply_worker_event(ctx: &Ctx, ev: WorkerEvent) {
    let mut c = ctx.borrow_mut();
    match ev {
        WorkerEvent::StartupProbe(Ok(data)) => {
            c.state.real_probing = false;
            c.state.adopt_real(data);
        }
        WorkerEvent::StartupProbe(Err(reason)) => {
            c.state.set_fallback_notice(&reason);
        }
        WorkerEvent::RealReconnect(res) => {
            c.state.finish_real_reconnect(res);
        }
        WorkerEvent::RealWrite { kind, result } => {
            c.state.finish_real_write(kind, result);
        }
        WorkerEvent::RealBackup(res) => {
            c.state.finish_real_backup(res);
        }
        WorkerEvent::MockWrite(plan) => {
            c.state.finish_mock_write(plan);
        }
        WorkerEvent::MockReconnect => {
            c.state.finish_mock_reconnect();
        }
    }
}

fn spawn_mock_delay(tx: &Sender<WorkerEvent>, ev: WorkerEvent, ms: u64) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        worker::simulated_delay(ms);
        let _ = tx.send(ev);
    });
}

fn start_write(st: &DesktopState, tx: &Sender<WorkerEvent>, plan: WritePlan) {
    match st.mode {
        Mode::Mock => spawn_mock_delay(tx, WorkerEvent::MockWrite(plan), 320),
        Mode::Real => {
            let device_id = st.device_id.clone();
            let base = st.draft.base.clone();
            let backup_dir = st.backup_dir.clone();
            let kind = plan.kind;
            let target = plan.target;
            let tx = tx.clone();
            std::thread::spawn(move || {
                let res = worker::apply_real(device_id, base, target, backup_dir);
                let _ = tx.send(WorkerEvent::RealWrite { kind, result: res });
            });
        }
    }
}

fn start_reconnect(st: &mut DesktopState, tx: &Sender<WorkerEvent>) {
    match st.mode {
        Mode::Mock => {
            let scenario = st.mock_reconnect_scenario;
            if st.start_mock_reconnect(scenario) {
                spawn_mock_delay(tx, WorkerEvent::MockReconnect, 320);
            }
        }
        Mode::Real => {
            if st.start_real_reconnect() {
                // Probe with `None` so a device appearing at another USB
                // location is reported to `finish_real_reconnect` (which asks
                // the user to verify instead of silently rebinding drafts).
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let res = worker::probe_real(None);
                    let _ = tx.send(WorkerEvent::RealReconnect(res));
                });
            }
        }
    }
}

fn handle_primary_action(st: &DesktopState, tx: &Sender<WorkerEvent>, action: PrimaryAction) {
    match action {
        PrimaryAction::None => {}
        PrimaryAction::Write(plan) => start_write(st, tx, plan),
        PrimaryAction::RealBackup(job) => {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let res = worker::backup_real(job.device_id, job.name, job.backup_dir);
                let _ = tx.send(WorkerEvent::RealBackup(res));
            });
        }
        PrimaryAction::Reconnect => {
            // Rare path (dialog PrimaryAction::Reconnect); state is already
            // mutable at call sites, so handled separately where needed.
        }
    }
}

// ---------------------------------------------------------------------------
// State -> view mapping
// ---------------------------------------------------------------------------

fn refresh(ui: &AppWindow, ctx: &AppCtx) {
    let st = &ctx.state;
    ui.global::<Theme>().set_dark(ctx.dark);

    // ---- navigation & device --------------------------------------------
    ui.set_screen_index(st.screen as i32);
    ui.set_is_mock(st.mode == Mode::Mock);
    ui.set_connected(st.connected);
    ui.set_busy(st.busy.is_some() || st.real_probing);
    ui.set_busy_label(if st.real_probing {
        "检测中".into()
    } else {
        busy_label(st.busy).into()
    });
    ui.set_device_title(st.device_name.clone().into());
    ui.set_device_short(short_device_name(st).into());
    ui.set_device_id_text(device_id_text(st).into());
    let (status_kind, status_text) = match (st.connected, st.busy) {
        (false, _) => (1, "已断开".to_string()),
        (true, Some(kind)) => (2, busy_label(Some(kind)).to_string()),
        (true, None) if st.real_probing => (2, "检测中".into()),
        (true, None) if st.mode == Mode::Mock => (2, "模拟设备".into()),
        (true, None) => (0, "USB 已连接".to_string()),
    };
    ui.set_status_kind(status_kind);
    ui.set_status_text(status_text.into());
    ui.set_mode_notice(st.mode_notice().into());
    ui.set_notice(st.notice.clone().unwrap_or_default().into());
    ui.set_version_text(env!("CARGO_PKG_VERSION").into());

    // ---- mapping ---------------------------------------------------------
    let lighting_screen = st.screen == Screen::Lighting;
    ui.set_selected_layer(st.selected_layer as i32);
    ui.set_has_keymap_changes(st.has_keymap_changes());
    ui.set_has_lighting_changes(st.has_lighting_changes());
    let km_diffs = st.key_diffs();
    ui.set_diff_count(km_diffs.len() as i32);
    ui.set_bar_summary(keymap_bar_summary(st, &km_diffs).into());
    ui.set_can_undo(st.can_undo());
    ui.set_can_redo(st.can_redo());
    ui.set_keys(ModelRc::new(VecModel::from(key_items(st, lighting_screen))));
    ui.set_layers(ModelRc::new(VecModel::from(layer_items(st))));

    let cat = st.catalog();
    let geom = st.selected_geom();
    let (base_val, draft_val) = st.selected_values().unwrap_or((0, 0));
    let changed = base_val != draft_val;
    ui.set_selected_key_title(geom.map(|g| g.legend.clone()).unwrap_or_default().into());
    ui.set_selected_key_context(
        format!(
            "{}  ·  {}",
            layer_label(st.selected_layer),
            cat.label(base_val)
        )
        .into(),
    );
    ui.set_selected_key_action(
        if changed {
            format!("→ {}", cat.label(draft_val))
        } else {
            String::new()
        }
        .into(),
    );
    ui.set_selected_key_changed(changed);

    let (search_show_sections, picker_mode_prop, picker_heading, picker_items) = build_picker(st);
    ui.set_search_text(st.search_query.clone().into());
    ui.set_picker_mode(picker_mode_prop);
    ui.set_picker_heading(picker_heading.into());
    ui.set_picker_show_sections(search_show_sections);
    ui.set_picker_items(ModelRc::new(VecModel::from(picker_items)));

    // ---- lighting --------------------------------------------------------
    let light = current_light(st);
    ui.set_light_effect(light.effect as i32);
    ui.set_light_effect_name(effect_name_zh(light.effect).into());
    ui.set_light_effect_en(effect_name_en(light.effect).into());
    ui.set_light_brightness(light.brightness as i32);
    ui.set_light_speed(light.effect_speed as i32);
    ui.set_light_hue(light.hue as i32);
    ui.set_light_saturation(light.saturation as i32);
    ui.set_light_hue_name(hue_color_name(light.hue).into());
    ui.set_light_sat_percent(((light.saturation as f32 / 255.0) * 100.0).round() as i32);
    ui.set_light_preview_enabled(light.effect != 0);
    ui.set_light_simulatable(light.effect != 0);
    ui.set_reduce_motion(st.reduce_motion);
    ui.set_effects(ModelRc::new(VecModel::from(
        EFFECTS
            .iter()
            .map(|e| EffectItem {
                value: e.value as i32,
                zh: e.zh.into(),
                en: e.en.into(),
            })
            .collect::<Vec<_>>(),
    )));
    let (lit_border, lit_glow, lit_fill) = lighting_colors(&light);
    ui.set_lit_border(lit_border);
    ui.set_lit_glow(lit_glow);
    ui.set_lit_fill(lit_fill);

    // ---- backups ---------------------------------------------------------
    ui.set_backup_filter(st.backup_filter as i32);
    let backup_items: Vec<BackupItem> = st
        .filtered_backups()
        .iter()
        .enumerate()
        .map(|(i, e)| BackupItem {
            index: i as i32,
            name: e.name.clone().into(),
            kind: e.kind_label().into(),
            time: e.time_label.clone().into(),
            selected: st.selected_backup == Some(e.id),
            imported: e.imported,
        })
        .collect();
    ui.set_backups(ModelRc::new(VecModel::from(backup_items)));
    ui.set_has_backups(
        !st.backups.is_empty() || !st.imported.is_empty() || st.screen == Screen::Backups,
    );

    let diff = st.current_diff();
    if let (Some(entry), Some(diff)) = (st.selected_entry(), diff) {
        ui.set_detail_visible(true);
        ui.set_detail_name(entry.name.clone().into());
        ui.set_detail_compatible(diff.compatible);
        ui.set_detail_badge(
            if diff.compatible {
                "设备与矩阵匹配"
            } else {
                "不兼容 · 仅可查看"
            }
            .into(),
        );
        ui.set_detail_mismatches(ModelRc::new(VecModel::from(
            diff.mismatches
                .iter()
                .map(|m| TextItem {
                    text: m.clone().into(),
                })
                .collect::<Vec<_>>(),
        )));
        ui.set_detail_key_count(diff.keymap.len() as i32);
        ui.set_detail_key_diffs(ModelRc::new(VecModel::from(
            diff.keymap
                .iter()
                .map(|d| DiffKeyItem {
                    layer: layer_display(d.layer).into(),
                    text: format!("{} → {}", cat.label(d.from), cat.label(d.to)).into(),
                })
                .collect::<Vec<_>>(),
        )));
        ui.set_restore_keymap(st.restore_keymap);
        ui.set_detail_light_count(diff.lighting.len() as i32);
        ui.set_detail_light_diffs(ModelRc::new(VecModel::from(
            diff.lighting
                .iter()
                .map(|d| DiffLightItem {
                    label: d.label.into(),
                    from: d.from_label.clone().into(),
                    to: d.to_label.clone().into(),
                })
                .collect::<Vec<_>>(),
        )));
        ui.set_restore_lighting(st.restore_lighting);
        ui.set_detail_has_macros(diff.has_macros);
        ui.set_restore_load_enabled(
            diff.compatible && st.restore_selected_count() > 0 && st.busy.is_none(),
        );
    } else {
        ui.set_detail_visible(false);
        ui.set_detail_name("".into());
        ui.set_detail_compatible(true);
        ui.set_detail_badge("".into());
        ui.set_detail_mismatches(ModelRc::new(VecModel::from(Vec::<TextItem>::new())));
        ui.set_detail_key_count(0);
        ui.set_detail_key_diffs(ModelRc::new(VecModel::from(Vec::<DiffKeyItem>::new())));
        ui.set_restore_keymap(false);
        ui.set_detail_light_count(0);
        ui.set_detail_light_diffs(ModelRc::new(VecModel::from(Vec::<DiffLightItem>::new())));
        ui.set_restore_lighting(false);
        ui.set_detail_has_macros(false);
        ui.set_restore_load_enabled(false);
    }
    ui.set_restore_summary(st.restore_summary().into());

    // ---- dialogs ---------------------------------------------------------
    let (dialog_id, title, body, note, subject, closable) = dialog_copy(st);
    ui.set_dialog(dialog_id);
    ui.set_dialog_title(title.into());
    ui.set_dialog_body(body.into());
    ui.set_dialog_note(note.into());
    ui.set_dialog_subject(subject.into());
    ui.set_dialog_closable(closable);
    ui.set_export_json(st.export_json.clone().into());
    ui.set_backup_name_input(st.backup_name_input.clone().into());
    ui.set_import_path_input(st.import_path_input.clone().into());

    let mut last_layer: Option<usize> = None;
    let pending_items: Vec<PendingEditItem> = if matches!(st.dialog, Dialog::WriteConfirm) {
        st.pending_edits
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let header = if last_layer != Some(p.diff.layer) {
                    last_layer = Some(p.diff.layer);
                    layer_display(p.diff.layer)
                } else {
                    String::new()
                };
                PendingEditItem {
                    index: i as i32,
                    header: header.into(),
                    title: position_legend(p.diff.index).into(),
                    change: format!("{} → {}", cat.label(p.diff.from), cat.label(p.diff.to)).into(),
                    include: p.include,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let pending_count = if matches!(st.dialog, Dialog::WriteConfirm) {
        st.pending_edits.iter().filter(|p| p.include).count() as i32
    } else {
        0
    };
    ui.set_pending_count(pending_count);
    ui.set_pending_edits(ModelRc::new(VecModel::from(pending_items)));

    let (conflicts, conflicts_ready, conflicts_heading, conflicts_sub) = build_conflicts(st);
    ui.set_conflicts(ModelRc::new(VecModel::from(conflicts)));
    ui.set_conflicts_ready(conflicts_ready);
    ui.set_conflicts_heading(conflicts_heading.into());
    ui.set_conflicts_sub(conflicts_sub.into());

    // ---- diagnostics / settings -----------------------------------------
    let identity = st.device_identity();
    ui.set_diag_mode(
        if ctx.demo {
            format!("{}（--demo 演示）", st.mode_notice())
        } else {
            st.mode_notice()
        }
        .into(),
    );
    ui.set_diag_device(
        format!(
            "{} · {:04X}:{:04X} · VIA {} · {} 层 · {}×{}",
            identity.product,
            identity.vendor,
            identity.product_id,
            identity.protocol_version,
            identity.layer_count,
            identity.rows,
            identity.cols,
        )
        .into(),
    );
    ui.set_diag_state(
        match (st.connected, st.busy) {
            (false, _) => "已断开 · 草稿保留".to_string(),
            (true, Some(k)) => format!("已连接 · {}", busy_label(Some(k))),
            (true, None) => "已连接 · 草稿已载入".to_string(),
        }
        .into(),
    );
    ui.set_diag_device_id(
        st.device_id
            .clone()
            .unwrap_or_else(|| "模拟设备（未使用 USB）".to_string())
            .into(),
    );
    ui.set_diag_backup_dir(st.backup_dir_display().into());
    ui.set_diag_draft_dir(st.draft_dir_display().into());
    ui.set_diag_mock_dir(st.mock_root.display().to_string().into());
    ui.set_diag_definition(definition_summary().into());
    ui.set_reconnect_scenario(st.mock_reconnect_scenario as i32);

    // ---- toast -----------------------------------------------------------
    if let Some(t) = &st.toast {
        ui.set_toast_text(t.message.clone().into());
        ui.set_toast_kind(match t.kind {
            ToastKind::Info => 0,
            ToastKind::Success => 1,
            ToastKind::Error => 2,
        });
        ui.set_toast_action_label(if t.action.is_some() {
            "查看备份".into()
        } else {
            "".into()
        });
    } else {
        ui.set_toast_text("".into());
        ui.set_toast_kind(0);
        ui.set_toast_action_label("".into());
    }
}

fn busy_label(kind: Option<BusyKind>) -> &'static str {
    match kind {
        Some(BusyKind::Probing) => "检测中…",
        Some(BusyKind::Reconnecting) => "重新连接中…",
        Some(BusyKind::WritingKeymap) => "写入中…",
        Some(BusyKind::WritingLighting) => "写入中…",
        Some(BusyKind::BackingUp) => "备份中…",
        None => "",
    }
}

fn short_device_name(st: &DesktopState) -> String {
    let name = st.device_name.trim();
    if name.contains("MQ80") {
        "MQ80".into()
    } else if let Some(last) = name.split_whitespace().last() {
        last.chars().take(8).collect()
    } else {
        "MQ80".into()
    }
}

fn device_id_text(st: &DesktopState) -> String {
    match &st.device_id {
        Some(id) => format!("设备 ID {id} · USB Raw HID"),
        None => format!(
            "模拟设备 · {}\n独立数据目录，不读写 USB 真机",
            st.device_name
        ),
    }
}

fn current_light(st: &DesktopState) -> Light {
    st.draft.draft.lighting.unwrap_or_else(mock_lighting)
}

fn lighting_colors(light: &Light) -> (Color, Color, Color) {
    if light.effect == 0 {
        let (r, g, b) = hsv_to_rgb(light.hue, 40, 180);
        return (
            Color::from_argb_u8(110, 120, 126, 132),
            Color::from_argb_u8(0, r, g, b),
            Color::from_rgb_u8(40, 44, 48),
        );
    }
    // Border/glow use a slightly softened vivid hue; the key fill is a deep
    // shade so the lit keys read like the dark preview in the design.
    let (br, bg, bb) = hsv_to_rgb(light.hue, (light.saturation as u16 * 160 / 255) as u8, 238);
    let glow = Color::from_argb_u8(170, br, bg, bb);
    let border = Color::from_rgb_u8(br, bg, bb);
    let fill_val = (26u16 + light.brightness as u16 * 7).min(170) as u8;
    let (fr, fg, fb) = hsv_to_rgb(light.hue, light.saturation, fill_val);
    (border, glow, Color::from_rgb_u8(fr, fg, fb))
}

fn definition_summary() -> String {
    static SUMMARY: OnceLock<String> = OnceLock::new();
    SUMMARY
        .get_or_init(|| {
            let fp = definition_fingerprint(MQ80_DEFINITION_BYTES);
            let short: String = fp.chars().take(12).collect();
            format!("MQ80 定义 · fingerprint {short}…")
        })
        .clone()
}

fn key_items(st: &DesktopState, lighting_screen: bool) -> Vec<KeyItem> {
    let cat = st.catalog();
    let layer = st.selected_layer;
    layout()
        .iter()
        .map(|g| {
            let (value, modified, selected) = if lighting_screen {
                (st.base_layer_key(0, g.id).unwrap_or(g.value), false, false)
            } else {
                let v = st.layer_key(layer, g.id).unwrap_or(g.value);
                let b = st.base_layer_key(layer, g.id).unwrap_or(g.value);
                (v, v != b, g.id == st.selected_key)
            };
            KeyItem {
                id: g.id as i32,
                x: g.x,
                y: g.y,
                w: g.w,
                h: g.h,
                legend: g.legend.clone().into(),
                label: cat.keycap(value).into(),
                tone: g.tone as i32,
                modified,
                selected,
            }
        })
        .collect()
}

fn layer_items(st: &DesktopState) -> Vec<LayerItem> {
    let count = st.draft.base.device.layer_count.clamp(1, LAYERS);
    (0..count)
        .map(|l| {
            let diffs = st.layer_diff_count(l);
            let active = l == st.selected_layer;
            LayerItem {
                index: l as i32,
                label: layer_label(l).into(),
                active,
                badge: diffs.to_string().into(),
                show_badge: active || diffs > 0,
                hot: diffs > 0,
            }
        })
        .collect()
}

fn glyph_for_value(value: u16) -> String {
    match value {
        0x00E0 | 0x00E4 => "⌃".into(),
        0x00E1 | 0x00E5 => "⇧".into(),
        0x00E2 | 0x00E6 => "⌥".into(),
        0x00E3 | 0x00E7 => "⌘".into(),
        v => crate::data::catalog(11).keycap(v),
    }
}

fn first_alias(text: &str) -> String {
    text.split_whitespace().next().unwrap_or("").to_string()
}

fn clean_hint(cat: &crate::data::Catalog, value: u16) -> String {
    let label = cat.label(value);
    let alias = first_alias(&cat.alias(value));
    if alias.is_empty() || alias.eq_ignore_ascii_case(&label) {
        String::new()
    } else {
        alias
    }
}

fn picker_row(cat: &crate::data::Catalog, value: u16, cur_val: u16, base_val: u16) -> PickerItem {
    let selected = value == cur_val;
    let title = cat.label(value);
    let (hint, trailing) = if selected {
        let alias = first_alias(&cat.alias(value));
        (
            if alias.is_empty() || alias.eq_ignore_ascii_case(&title) {
                String::new()
            } else {
                alias
            },
            String::new(),
        )
    } else if value == base_val {
        ("原键位".to_string(), String::new())
    } else {
        (String::new(), glyph_for_value(value))
    };
    PickerItem {
        value: value as i32,
        title: title.into(),
        hint: hint.into(),
        trailing: trailing.into(),
        selected,
    }
}

fn build_picker(st: &DesktopState) -> (bool, i32, String, Vec<PickerItem>) {
    let cat = st.catalog();
    let cur_val = st
        .layer_key(st.selected_layer, st.selected_key)
        .unwrap_or(0);
    let base_val = st
        .base_layer_key(st.selected_layer, st.selected_key)
        .unwrap_or(0);
    let query = st.search_query.trim();

    if !query.is_empty() {
        let mut items: Vec<PickerItem> = cat
            .search(query)
            .into_iter()
            .map(|e| PickerItem {
                value: e.value as i32,
                title: e.label.clone().into(),
                hint: clean_hint(cat, e.value).into(),
                trailing: cat.keycap(e.value).into(),
                selected: e.value == cur_val,
            })
            .collect();
        if let Some(raw) = cat.raw_from_query(query) {
            if !items.iter().any(|it| it.value == raw as i32) {
                items.insert(
                    0,
                    PickerItem {
                        value: raw as i32,
                        title: format!("0x{raw:04X}").into(),
                        hint: "原始键码".into(),
                        trailing: "".into(),
                        selected: raw == cur_val,
                    },
                );
            }
        }
        return (false, 0, format!("搜索结果 · {} 项", items.len()), items);
    }

    match st.picker_mode {
        PickerMode::Common => {
            let items = COMMON_KEYS
                .iter()
                .map(|&v| picker_row(cat, v, cur_val, base_val))
                .collect();
            (true, 0, String::new(), items)
        }
        PickerMode::Media => {
            let items = MEDIA_KEYS
                .iter()
                .map(|&v| PickerItem {
                    value: v as i32,
                    title: cat.label(v).into(),
                    hint: clean_hint(cat, v).into(),
                    trailing: cat.keycap(v).into(),
                    selected: v == cur_val,
                })
                .collect();
            (false, 1, "媒体控制".into(), items)
        }
        PickerMode::Layers => {
            let items = crate::data::layer_keys()
                .into_iter()
                .enumerate()
                .map(|(i, v)| {
                    let layer = i / 3;
                    PickerItem {
                        value: v as i32,
                        title: cat.label(v).into(),
                        hint: clean_hint(cat, v).into(),
                        trailing: layer_label(layer).into(),
                        selected: v == cur_val,
                    }
                })
                .collect();
            (false, 2, "层切换".into(), items)
        }
        PickerMode::All => {
            let items = cat
                .entries
                .iter()
                .map(|e| PickerItem {
                    value: e.value as i32,
                    title: e.label.clone().into(),
                    hint: clean_hint(cat, e.value).into(),
                    trailing: format!("0x{:04X}", e.value).into(),
                    selected: e.value == cur_val,
                })
                .collect();
            (false, 3, "全部键码".into(), items)
        }
    }
}

fn keymap_bar_summary(st: &DesktopState, diffs: &[crate::state::KeyDiff]) -> String {
    let cat = st.catalog();
    match diffs.len() {
        0 => String::new(),
        1 => {
            let d = &diffs[0];
            format!(
                "{}  {} → {}",
                layer_label(d.layer),
                cat.label(d.from),
                cat.label(d.to)
            )
        }
        _ => {
            let layers: std::collections::BTreeSet<usize> = diffs.iter().map(|d| d.layer).collect();
            if layers.len() == 1 {
                format!(
                    "{}  {} 处键位修改",
                    layer_label(diffs[0].layer),
                    diffs.len()
                )
            } else {
                format!("{} 个层  {} 处键位修改", layers.len(), diffs.len())
            }
        }
    }
}

fn position_legend(index: usize) -> String {
    match key_by_id(index) {
        Some(g) => g.legend.clone(),
        None => format!(
            "r{},c{}",
            index / crate::data::COLS,
            index % crate::data::COLS
        ),
    }
}

fn dialog_copy(st: &DesktopState) -> (i32, String, String, String, String, bool) {
    match &st.dialog {
        Dialog::None => (
            0,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            true,
        ),
        Dialog::WriteConfirm => (
            1,
            "写入键位？".into(),
            format!(
                "将向 {} 写入所选键位。写前会自动创建备份，写入后会回读验证。",
                st.device_name
            ),
            "仅写入勾选的键位；未勾选的草稿修改会继续保留。".into(),
            String::new(),
            true,
        ),
        Dialog::RevertConfirm => (
            2,
            "撤销键位修改？".into(),
            "将放弃草稿中的全部键位修改，恢复为键盘当前值。".into(),
            "键盘本身不会被修改；灯效草稿保持不变。".into(),
            String::new(),
            true,
        ),
        Dialog::Export { entry_id } => {
            let name = st
                .find_entry(*entry_id)
                .map(|e| e.name.clone())
                .unwrap_or_default();
            (
                3,
                "导出备份 JSON".into(),
                String::new(),
                String::new(),
                name,
                true,
            )
        }
        Dialog::Import => (
            4,
            "导入备份".into(),
            if st.mode == Mode::Mock {
                "模拟模式：可输入本机 JSON 文件路径，或使用下方示例。导入仅加入本次会话列表。"
                    .into()
            } else {
                "输入本机备份 JSON 文件路径。导入后仅加入本次会话列表，不会修改键盘。".into()
            },
            String::new(),
            String::new(),
            true,
        ),
        Dialog::NewBackup => (
            5,
            "立即备份".into(),
            "将当前键盘配置保存为一条手动备份。".into(),
            "写入本机备份目录，文件格式与 CLI / 旧版应用互通。".into(),
            String::new(),
            true,
        ),
        Dialog::DeleteConfirm { entry_id } => {
            let (name, file) = st
                .find_entry(*entry_id)
                .map(|e| (e.name.clone(), e.file_name.clone()))
                .unwrap_or_default();
            let subject = if file.is_empty() {
                format!("{name}（仅本次会话导入）")
            } else {
                format!("{name} · {file}")
            };
            (
                6,
                "删除备份？".into(),
                "此操作不可撤销，将从备份列表中移除这条记录。".into(),
                "仅删除本机备份，不会修改键盘配置。".into(),
                subject,
                true,
            )
        }
        Dialog::Diagnostics => (
            7,
            "连接诊断".into(),
            String::new(),
            String::new(),
            String::new(),
            true,
        ),
        Dialog::Conflicts => {
            let (heading, sub, closable) = conflict_copy(st);
            (8, heading, sub, String::new(), String::new(), closable)
        }
        Dialog::Settings => (
            9,
            "设置".into(),
            String::new(),
            String::new(),
            String::new(),
            true,
        ),
    }
}

fn conflict_copy(st: &DesktopState) -> (String, String, bool) {
    use crate::state::MergePurpose;
    match st.pending_merge.as_ref().map(|p| p.purpose) {
        Some(MergePurpose::Reconnect) => (
            "重新连接后发现冲突".into(),
            "同一位置在草稿与设备上被改成了不同值。请逐项选择保留草稿或采用设备当前值；键盘不会自动修改。".into(),
            false,
        ),
        Some(MergePurpose::Startup) => (
            "上次草稿与设备存在冲突".into(),
            "同一位置在草稿与设备上被改成了不同值。请逐项选择；键盘不会被自动修改。".into(),
            false,
        ),
        Some(MergePurpose::BackupLoad) => (
            "载入备份存在冲突".into(),
            "备份中的值与当前草稿或设备不一致。请逐项选择保留草稿或采用备份值。".into(),
            true,
        ),
        None => (
            "存在冲突".into(),
            "请逐项选择保留草稿或采用设备当前值。".into(),
            true,
        ),
    }
}

fn option_light_value(field: LightDiffField, v: Option<u8>) -> String {
    let cf = match field {
        LightDiffField::Effect => iqunix_core::draft::LightingField::Effect,
        LightDiffField::Brightness => iqunix_core::draft::LightingField::Brightness,
        LightDiffField::EffectSpeed => iqunix_core::draft::LightingField::EffectSpeed,
        LightDiffField::Hue => iqunix_core::draft::LightingField::Hue,
        LightDiffField::Saturation => iqunix_core::draft::LightingField::Saturation,
        LightDiffField::Presence => iqunix_core::draft::LightingField::Effect,
    };
    match v {
        Some(x) => format_light_field_value(cf, x),
        None => "未设置".into(),
    }
}

fn build_conflicts(st: &DesktopState) -> (Vec<ConflictItem>, bool, String, String) {
    let Some(pm) = &st.pending_merge else {
        return (Vec::new(), false, String::new(), String::new());
    };
    let (heading, sub, _) = conflict_copy(st);
    let cat = st.catalog();
    let items = pm
        .merge
        .conflicts()
        .iter()
        .enumerate()
        .map(|(idx, conflict)| {
            let choice = match pm.choices.get(idx) {
                Some(Some(Resolution::Local)) => 1,
                Some(Some(Resolution::Device)) => 2,
                _ => 0,
            };
            let (title, detail) = match conflict {
                Conflict::Key {
                    layer,
                    row,
                    col,
                    base,
                    local,
                    device,
                } => {
                    let legend = key_by_coord(*row, *col)
                        .map(|g| g.legend.clone())
                        .unwrap_or_else(|| format!("r{},c{}", row, col));
                    (
                        format!("{} · {}", layer_display(*layer), legend),
                        format!(
                            "基线 {} · 草稿 {} · 设备 {}",
                            cat.label(*base),
                            cat.label(*local),
                            cat.label(*device)
                        ),
                    )
                }
                Conflict::Lighting {
                    field,
                    base,
                    local,
                    device,
                } => {
                    let df = match field {
                        iqunix_core::draft::LightingField::Effect => LightDiffField::Effect,
                        iqunix_core::draft::LightingField::Brightness => LightDiffField::Brightness,
                        iqunix_core::draft::LightingField::EffectSpeed => {
                            LightDiffField::EffectSpeed
                        }
                        iqunix_core::draft::LightingField::Hue => LightDiffField::Hue,
                        iqunix_core::draft::LightingField::Saturation => LightDiffField::Saturation,
                    };
                    (
                        format!("灯效 · {}", light_field_label(*field)),
                        format!(
                            "基线 {} · 草稿 {} · 设备 {}",
                            option_light_value(df, *base),
                            option_light_value(df, *local),
                            option_light_value(df, *device)
                        ),
                    )
                }
                Conflict::LightingPresence {
                    base,
                    local,
                    device,
                } => {
                    let present = |l: &Option<Light>| match l {
                        Some(light) => format!("开启（{}）", effect_name_zh(light.effect)),
                        None => "无灯效".to_string(),
                    };
                    (
                        "灯效存在性".to_string(),
                        format!(
                            "基线 {} · 草稿 {} · 设备 {}",
                            present(base),
                            present(local),
                            present(device)
                        ),
                    )
                }
            };
            ConflictItem {
                index: idx as i32,
                title: title.into(),
                detail: detail.into(),
                choice,
            }
        })
        .collect();
    (items, st.conflicts_ready(), heading, sub)
}

// ---------------------------------------------------------------------------
// Callback wiring
// ---------------------------------------------------------------------------

fn install_callbacks(ui: &AppWindow, ctx: &Ctx) {
    let weak: Weak<AppWindow> = ui.as_weak();

    ui.on_nav_tab({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |index| {
            update(&weak, &ctx, |st, _tx| {
                if let Some(screen) = Screen::from_index(index) {
                    st.navigate(screen);
                    if screen == Screen::Backups {
                        st.refresh_backups();
                    }
                }
            })
        }
    });

    ui.on_open_settings({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.open_settings_dialog())
    });

    ui.on_open_diagnostics({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.open_diagnostics_dialog())
    });

    ui.on_dismiss_notice({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.dismiss_notice())
    });

    ui.on_device_reconnect({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || {
            let demo = ctx.borrow().demo;
            update(&weak, &ctx, |st, tx| {
                if !demo && st.mode == Mode::Mock && st.busy.is_none() {
                    st.real_probing = true;
                    st.notice = Some("正在重新检测 USB MQ80…".into());
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(WorkerEvent::StartupProbe(worker::probe_real(None)));
                    });
                } else {
                    start_reconnect(st, tx);
                }
            })
        }
    });

    ui.on_request_reconnect({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, start_reconnect)
    });

    ui.on_device_disconnect_demo({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.simulate_disconnect())
    });

    ui.on_select_layer({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |index| update(&weak, &ctx, |st, _| st.select_layer(index.max(0) as usize))
    });

    ui.on_select_key({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |id| update(&weak, &ctx, |st, _| st.select_key(id.max(0) as usize))
    });

    ui.on_pick_keycode({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |value| {
            update(&weak, &ctx, |st, _| {
                let _ = st.pick_keycode(value.clamp(0, u16::MAX as i32) as u16);
            })
        }
    });

    ui.on_search_edited({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |text| update(&weak, &ctx, |st, _| st.set_search_query(text.to_string()))
    });

    ui.on_set_picker_mode({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |mode| {
            update(&weak, &ctx, |st, _| {
                let mode = match mode {
                    1 => PickerMode::Media,
                    2 => PickerMode::Layers,
                    3 => PickerMode::All,
                    _ => PickerMode::Common,
                };
                st.set_picker_mode(mode);
            })
        }
    });

    ui.on_undo({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || {
            update(&weak, &ctx, |st, _| {
                let _ = st.undo();
            })
        }
    });

    ui.on_redo({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || {
            update(&weak, &ctx, |st, _| {
                let _ = st.redo();
            })
        }
    });

    ui.on_request_revert({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.request_revert_changes())
    });

    ui.on_request_write_keymap({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || {
            update(&weak, &ctx, |st, tx| {
                if let Some(plan) = st.request_write_keymap() {
                    start_write(st, tx, plan);
                }
            })
        }
    });

    ui.on_set_effect({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |v| {
            update(&weak, &ctx, |st, _| {
                let _ = st.set_effect(v);
            })
        }
    });
    ui.on_set_brightness({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |v| {
            update(&weak, &ctx, |st, _| {
                let _ = st.set_brightness(v);
            })
        }
    });
    ui.on_set_speed({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |v| {
            update(&weak, &ctx, |st, _| {
                let _ = st.set_speed(v);
            })
        }
    });
    ui.on_set_hue({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |v| {
            update(&weak, &ctx, |st, _| {
                let _ = st.set_hue(v);
            })
        }
    });
    ui.on_set_saturation({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |v| {
            update(&weak, &ctx, |st, _| {
                let _ = st.set_saturation(v);
            })
        }
    });

    ui.on_revert_lighting({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.revert_lighting())
    });

    ui.on_request_write_lighting({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || {
            update(&weak, &ctx, |st, tx| {
                if let Some(plan) = st.request_write_lighting() {
                    start_write(st, tx, plan);
                }
            })
        }
    });

    ui.on_set_backup_filter({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |filter| {
            update(&weak, &ctx, |st, _| {
                let filter = match filter {
                    1 => BackupFilter::Auto,
                    2 => BackupFilter::Manual,
                    _ => BackupFilter::All,
                };
                st.set_backup_filter(filter);
            })
        }
    });

    ui.on_select_backup({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |index| {
            update(&weak, &ctx, |st, _| {
                st.select_backup_index(index.max(0) as usize)
            })
        }
    });

    ui.on_toggle_restore_keymap({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.toggle_restore_keymap())
    });

    ui.on_toggle_restore_lighting({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.toggle_restore_lighting())
    });

    ui.on_load_backup_draft({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.request_load_backup_draft())
    });

    ui.on_open_new_backup({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.open_new_backup_dialog())
    });

    ui.on_open_import({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.open_import_dialog())
    });

    ui.on_import_sample({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |compatible| update(&weak, &ctx, |st, _| st.import_sample(compatible))
    });

    ui.on_open_export({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.open_export_dialog())
    });

    ui.on_open_delete({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.open_delete_dialog())
    });

    ui.on_open_backup_folder({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || {
            update(&weak, &ctx, |st, _| {
                if let Err(e) = st.open_backup_folder() {
                    st.toast = Some(crate::state::Toast {
                        message: format!("无法打开备份文件夹：{e:#}"),
                        kind: ToastKind::Error,
                        action: None,
                    });
                }
            })
        }
    });

    ui.on_close_dialog({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.close_dialog())
    });

    ui.on_dialog_primary({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || {
            update(&weak, &ctx, |st, tx| {
                let action = st.dialog_primary();
                match action {
                    PrimaryAction::Reconnect => start_reconnect(st, tx),
                    other => handle_primary_action(st, tx, other),
                }
            })
        }
    });

    ui.on_toggle_pending_edit({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |index| {
            update(&weak, &ctx, |st, _| {
                st.toggle_pending_edit(index.max(0) as usize)
            })
        }
    });

    ui.on_set_backup_name({
        let ctx = ctx.clone();
        move |text| ctx.borrow_mut().state.set_new_backup_name(text.to_string())
    });

    ui.on_set_import_path({
        let ctx = ctx.clone();
        move |text| ctx.borrow_mut().state.set_import_path(text.to_string())
    });

    ui.on_confirm_import_path({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.confirm_import_path())
    });

    ui.on_choose_conflict({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |index, choice| {
            update(&weak, &ctx, |st, _| {
                st.choose_conflict(index.max(0) as usize, choice)
            })
        }
    });

    ui.on_set_all_conflicts({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |choice| update(&weak, &ctx, |st, _| st.set_all_conflicts(choice))
    });

    ui.on_set_reconnect_scenario({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |scenario| {
            update(&weak, &ctx, |st, _| {
                st.mock_reconnect_scenario = match scenario {
                    1 => MockReconnectScenario::DeviceEqualsDraft,
                    2 => MockReconnectScenario::DeviceConflict,
                    _ => MockReconnectScenario::Unchanged,
                };
            })
        }
    });

    ui.on_set_reduce_motion({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move |on| {
            update(&weak, &ctx, |st, _| {
                st.reduce_motion = on;
            })
        }
    });

    ui.on_toast_action({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.toast_action())
    });

    ui.on_dismiss_toast({
        let weak = weak.clone();
        let ctx = ctx.clone();
        move || update(&weak, &ctx, |st, _| st.dismiss_toast())
    });
}

fn update(
    weak: &Weak<AppWindow>,
    ctx: &Ctx,
    f: impl FnOnce(&mut DesktopState, &Sender<WorkerEvent>),
) {
    let Some(ui) = weak.upgrade() else { return };
    {
        let mut c = ctx.borrow_mut();
        if c.state.real_probing {
            return;
        }
        let tx = c.tx.clone();
        f(&mut c.state, &tx);
    }
    refresh(&ui, &ctx.borrow());
}
