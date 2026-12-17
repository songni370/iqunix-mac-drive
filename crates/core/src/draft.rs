//! 编辑草稿的本地持久化与断线重连三方合并。
//!
//! 草稿由 [`EditDraft`] 表示，保存编辑起点（`base`）与用户改动（`draft`）两份
//! [`Backup`]；重连后再读到的设备状态为 `current`，三方合并规则如下：
//!
//! - 键位按坐标（`layer`、`row`、`col`）逐项比较：只有本地改动取本地值，只有设备
//!   改动取设备值，两边改成相同值直接采纳，两边改成不同值才产生冲突。
//! - 灯效按字段（亮度、模式、速度、色相、饱和度）逐字段合并；灯效存在性变化在两边
//!   都改且结果不一致时作为整体冲突。
//! - 冲突必须由调用方逐项明确选择 [`Resolution::Local`] 或 [`Resolution::Device`]，
//!   选择不完整时不会返回合并结果。
//!
//! 草稿按设备身份、定义指纹和运行模式（真机/模拟）分目录隔离，原子写入磁盘，
//! 且永远不写入宏数据（`macrosBase64` 恒为 `null`）。
//!
//! # 调用示例
//!
//! ```
//! use iqunix_core::draft::*;
//! use iqunix_core::{apply, snapshot};
//! use iqunix_device::{SimulatedTransport, VIAController};
//!
//! # fn demo(
//! #     controller: &mut VIAController<SimulatedTransport>,
//! #     definition_json: &[u8],
//! #     store: &DraftStore,
//! #     backup_dir: &std::path::Path,
//! # ) -> anyhow::Result<()> {
//! let fingerprint = definition_fingerprint(definition_json);
//! let current = snapshot(controller, false)?; // 不读取宏
//! let scope = DraftScope::new(&current.device, fingerprint.clone(), DeviceMode::Simulated)?;
//!
//! // 连接/重连：有草稿则三方合并，否则以当前设备为基线新建草稿。
//! let mut draft = match store.load(&scope)? {
//!     Some(mut draft) => {
//!         let merge = draft.merge_with(&current)?;
//!         // GUI 可用 merge.conflicts() 列出冲突，让用户逐项选择。
//!         let target = merge.resolve_with(|conflict| {
//!             let _ = conflict;
//!             Resolution::Device // 示例：全部保留设备值
//!         })?;
//!         draft.commit_merge(&current, target)?;
//!         draft
//!     }
//!     None => EditDraft::new(current.clone(), fingerprint, DeviceMode::Simulated)?,
//! };
//!
//! // 编辑（仅改本地内存）。
//! draft.set_key(0, 3, 0, 41)?;
//!
//! // 退出或编辑后保存；没有差异时自动清除旧文件。
//! store.save_if_changed(&draft)?;
//!
//! // 写入设备前仍走 crate::apply 的重新读取、基线核对与写前备份流程。
//! if draft.has_changes() {
//!     apply(controller, &draft.base, &draft.draft, backup_dir)?;
//! }
//! # Ok(())
//! # }
//! ```

use crate::{Backup, Identity, Light, Map};
use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// 草稿文件格式版本。
pub const DRAFT_FORMAT: u8 = 1;
/// 单个草稿文件大小上限（两份备份序列化后仍应远小于此值）。
pub const MAX_DRAFT_BYTES: u64 = 8_000_000;
const DRAFT_FILE_NAME: &str = "draft.json";

/// 运行模式：真机与模拟设备使用完全独立的草稿存储目录。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceMode {
    /// 真实 USB / Raw HID 设备。
    Real,
    /// 模拟器、离线开发或测试。
    Simulated,
}

impl DeviceMode {
    fn dir_name(self) -> &'static str {
        match self {
            DeviceMode::Real => "real",
            DeviceMode::Simulated => "simulated",
        }
    }
}

/// 草稿作用域：设备身份 + 定义指纹 + 运行模式。
///
/// 三者任一不同都会落到不同的路径，加载时还会再次核对文件内记录，防止串用其他
/// 设备或其他定义版本的草稿。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftScope {
    pub device: Identity,
    pub definition_fingerprint: String,
    pub mode: DeviceMode,
}

impl DraftScope {
    pub fn new(
        device: &Identity,
        definition_fingerprint: impl Into<String>,
        mode: DeviceMode,
    ) -> Result<Self> {
        let scope = Self {
            device: device.clone(),
            definition_fingerprint: definition_fingerprint.into(),
            mode,
        };
        scope.validate()?;
        Ok(scope)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.definition_fingerprint.trim().is_empty(),
            "定义指纹不能为空"
        );
        ensure!(self.definition_fingerprint.len() <= 512, "定义指纹过长");
        Ok(())
    }

    /// 设备身份在路径中使用的稳定片段（包含全部影响矩阵与协议的字段）。
    pub fn identity_key(&self) -> String {
        format!(
            "v{:04x}-p{:04x}-{}x{}x{}-via{}-{}",
            self.device.vendor,
            self.device.product_id,
            self.device.rows,
            self.device.cols,
            self.device.layer_count,
            self.device.protocol_version,
            path_component(&self.device.product, 80),
        )
    }

    /// 相对存储根目录的路径：`<mode>/<identity>/<fingerprint>/draft.json`。
    pub fn relative_path(&self) -> PathBuf {
        PathBuf::from(self.mode.dir_name())
            .join(self.identity_key())
            .join(path_component(&self.definition_fingerprint, 120))
            .join(DRAFT_FILE_NAME)
    }
}

/// 计算定义文件内容的稳定指纹（FNV-1a 64 位，十六进制）。
///
/// 调用方也可以传入自己的指纹字符串（例如内容哈希），只要同一份定义始终得到
/// 同一个值即可。
pub fn definition_fingerprint(definition: &[u8]) -> String {
    format!("fnv1a64:{:016x}", fnv1a64(definition))
}

/// 编辑草稿文档：`base` 是开始编辑时的设备快照，`draft` 是包含本地改动的目标状态。
///
/// 两个备份都不含宏数据；即使传入的 [`Backup`] 带有 `macros_base64`，构造、保存与
/// 合并结果都会将其清空，加载到带宏数据的草稿文件会被拒绝。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditDraft {
    pub format: u8,
    pub updated_at: String,
    pub scope: DraftScope,
    pub base: Backup,
    pub draft: Backup,
}

impl EditDraft {
    /// 以设备当前快照为基线和初始草稿新建一份无差异草稿。
    pub fn new(
        mut base: Backup,
        definition_fingerprint: impl Into<String>,
        mode: DeviceMode,
    ) -> Result<Self> {
        base.macros_base64 = None;
        let scope = DraftScope::new(&base.device, definition_fingerprint, mode)?;
        let draft = Self {
            format: DRAFT_FORMAT,
            updated_at: crate::now(),
            scope,
            draft: base.clone(),
            base,
        };
        draft.validate()?;
        Ok(draft)
    }

    /// 从已有基线和草稿构造文档，清空宏数据并校验全部约束。
    pub fn from_parts(scope: DraftScope, mut base: Backup, mut draft: Backup) -> Result<Self> {
        base.macros_base64 = None;
        draft.macros_base64 = None;
        let document = Self {
            format: DRAFT_FORMAT,
            updated_at: crate::now(),
            scope,
            base,
            draft,
        };
        document.validate()?;
        Ok(document)
    }

    /// 清空基线与草稿中的宏字段（不读取、不保留任何宏内容）。
    pub fn strip_macros(&mut self) {
        self.base.macros_base64 = None;
        self.draft.macros_base64 = None;
    }

    /// 校验格式、形状、设备身份、作用域以及“不得包含宏数据”的约束。
    pub fn validate(&self) -> Result<()> {
        ensure!(self.format == DRAFT_FORMAT, "草稿格式版本无效");
        self.scope.validate()?;
        ensure!(
            self.base.macros_base64.is_none() && self.draft.macros_base64.is_none(),
            "草稿禁止包含宏数据"
        );
        self.base.validate().context("草稿基线备份无效")?;
        self.draft.validate().context("草稿目标备份无效")?;
        self.base.compatible(&self.draft)?;
        ensure!(
            self.base.device == self.scope.device,
            "草稿基线设备与作用域不一致"
        );
        ensure!(
            self.draft.device == self.scope.device,
            "草稿目标设备与作用域不一致"
        );
        Ok(())
    }

    /// 基线与草稿之间是否存在键位或灯效差异。
    pub fn has_changes(&self) -> bool {
        self.draft.keymap != self.base.keymap || self.draft.lighting != self.base.lighting
    }

    /// 键位差异数量（按坐标计数）。
    pub fn changed_key_count(&self) -> usize {
        self.base
            .keymap
            .layers
            .iter()
            .zip(&self.draft.keymap.layers)
            .map(|(b, d)| b.iter().zip(d).filter(|(x, y)| x != y).count())
            .sum()
    }

    /// 修改草稿中的一个键位；返回是否有实际变化。
    pub fn set_key(&mut self, layer: usize, row: usize, col: usize, keycode: u16) -> Result<bool> {
        self.validate()?;
        let device = &self.draft.device;
        ensure!(
            layer < device.layer_count && row < device.rows && col < device.cols,
            "键位坐标超出范围"
        );
        let index = row * device.cols + col;
        let slot = self
            .draft
            .keymap
            .layers
            .get_mut(layer)
            .and_then(|l| l.get_mut(index))
            .context("键位坐标超出范围")?;
        if *slot == keycode {
            return Ok(false);
        }
        *slot = keycode;
        self.updated_at = crate::now();
        Ok(true)
    }

    /// 修改草稿的灯效（`None` 表示无灯效）；返回是否有实际变化。
    pub fn set_lighting(&mut self, lighting: Option<Light>) -> Result<bool> {
        self.validate()?;
        if self.draft.lighting == lighting {
            return Ok(false);
        }
        self.draft.lighting = lighting;
        self.updated_at = crate::now();
        Ok(true)
    }

    /// 用当前设备快照做断线三方合并。
    pub fn merge_with(&self, current: &Backup) -> Result<Merge> {
        self.validate()?;
        merge(&self.base, &self.draft, current)
    }

    /// 合并解决后更新草稿：`base` 变为当前设备快照，`draft` 变为合并目标。
    pub fn commit_merge(&mut self, current: &Backup, mut resolved: Backup) -> Result<()> {
        self.validate()?;
        current.validate().context("设备备份无效")?;
        resolved.validate().context("合并结果无效")?;
        ensure!(
            current.device == self.scope.device,
            "当前设备与草稿作用域不一致"
        );
        ensure!(
            resolved.device == self.scope.device,
            "合并结果设备与草稿作用域不一致"
        );
        let mut base = current.clone();
        base.macros_base64 = None;
        resolved.macros_base64 = None;
        let next = Self {
            format: DRAFT_FORMAT,
            updated_at: crate::now(),
            scope: self.scope.clone(),
            base,
            draft: resolved,
        };
        next.validate()?;
        *self = next;
        Ok(())
    }
}

/// 草稿存储：所有文件位于调用方指定的根目录下。
///
/// 写入使用同目录临时文件 + `sync_all` + 原子重命名覆盖，读取会校验文件大小、
/// JSON 结构、作用域与宏字段约束。清理只删除当前草稿文件及因此变空的目录，
/// 不会删除根目录或同设备其他定义指纹的草稿。
#[derive(Clone, Debug)]
pub struct DraftStore {
    root: PathBuf,
}

impl DraftStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 应用默认草稿目录：`<应用支持目录>/Drafts`。
    pub fn app_default() -> Self {
        Self::new(crate::root().join("Drafts"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 该作用域对应的草稿文件路径。
    pub fn path(&self, scope: &DraftScope) -> PathBuf {
        self.root.join(scope.relative_path())
    }

    pub fn exists(&self, scope: &DraftScope) -> bool {
        self.path(scope).is_file()
    }

    /// 原子保存（覆盖）草稿；序列化前强制清除宏数据并回读校验。
    pub fn save(&self, draft: &EditDraft) -> Result<()> {
        let mut stored = draft.clone();
        stored.strip_macros();
        stored.validate()?;
        let path = self.path(&stored.scope);
        let dir = path.parent().expect("草稿路径必须包含父目录");
        fs::create_dir_all(dir).with_context(|| format!("无法创建草稿目录 {}", dir.display()))?;
        let tmp = tempfile::NamedTempFile::new_in(dir).context("无法创建草稿临时文件")?;
        serde_json::to_writer_pretty(tmp.as_file(), &stored).context("无法序列化草稿")?;
        tmp.as_file().sync_all().context("无法同步草稿临时文件")?;
        let verify: EditDraft =
            serde_json::from_slice(&fs::read(tmp.path())?).context("草稿回读校验失败")?;
        verify.validate()?;
        ensure!(verify == stored, "草稿回读校验失败");
        tmp.persist(&path)
            .map_err(|e| anyhow!(e.error))
            .context("无法保存草稿")?;
        Ok(())
    }

    /// 加载草稿；文件不存在返回 `Ok(None)`，损坏、作用域不符或含宏数据返回错误。
    pub fn load(&self, scope: &DraftScope) -> Result<Option<EditDraft>> {
        scope.validate()?;
        let path = self.path(scope);
        let metadata = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("无法读取草稿 {}", path.display())),
        };
        ensure!(metadata.is_file(), "草稿路径不是文件");
        ensure!(metadata.len() < MAX_DRAFT_BYTES, "草稿文件过大");
        let data = fs::read(&path).with_context(|| format!("无法读取草稿 {}", path.display()))?;
        let draft: EditDraft = serde_json::from_slice(&data)
            .with_context(|| format!("草稿格式无效 {}", path.display()))?;
        draft.validate()?;
        ensure!(
            draft.scope == *scope,
            "草稿与当前设备、定义或运行模式不匹配"
        );
        Ok(Some(draft))
    }

    /// 删除草稿文件并清理因此变空的目录；返回是否确实删除了文件。
    pub fn clear(&self, scope: &DraftScope) -> Result<bool> {
        scope.validate()?;
        let path = self.path(scope);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("无法清除草稿 {}", path.display())),
        }
        let mut dir = path.parent();
        while let Some(current) = dir {
            if current == self.root.as_path() || !current.starts_with(&self.root) {
                break;
            }
            if fs::remove_dir(current).is_err() {
                break;
            }
            dir = current.parent();
        }
        Ok(true)
    }

    /// 退出/失焦时调用：有差异则保存并返回 `true`，无差异则清除旧草稿并返回 `false`。
    pub fn save_if_changed(&self, draft: &EditDraft) -> Result<bool> {
        draft.validate()?;
        if draft.has_changes() {
            self.save(draft)?;
            Ok(true)
        } else {
            self.clear(&draft.scope)?;
            Ok(false)
        }
    }
}

/// 灯效中可合并的字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LightingField {
    Brightness,
    Effect,
    EffectSpeed,
    Hue,
    Saturation,
}

impl LightingField {
    pub const ALL: [LightingField; 5] = [
        LightingField::Brightness,
        LightingField::Effect,
        LightingField::EffectSpeed,
        LightingField::Hue,
        LightingField::Saturation,
    ];

    fn get(self, light: &Light) -> u8 {
        match self {
            LightingField::Brightness => light.brightness,
            LightingField::Effect => light.effect,
            LightingField::EffectSpeed => light.effect_speed,
            LightingField::Hue => light.hue,
            LightingField::Saturation => light.saturation,
        }
    }

    fn set(self, light: &mut Light, value: u8) {
        match self {
            LightingField::Brightness => light.brightness = value,
            LightingField::Effect => light.effect = value,
            LightingField::EffectSpeed => light.effect_speed = value,
            LightingField::Hue => light.hue = value,
            LightingField::Saturation => light.saturation = value,
        }
    }
}

/// 冲突位置与三方取值。列表顺序稳定：先按键位 `layer/row/col`，再按灯效字段顺序。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Conflict {
    /// 同一键位在本地与设备上都从基线改成了不同值。
    Key {
        layer: usize,
        row: usize,
        col: usize,
        base: u16,
        local: u16,
        device: u16,
    },
    /// 灯效同一字段在本地与设备上都从基线改成了不同值。
    Lighting {
        field: LightingField,
        base: Option<u8>,
        local: Option<u8>,
        device: Option<u8>,
    },
    /// 灯效整体存在性（有/无）在本地与设备上都被改动且结果不同。
    LightingPresence {
        base: Option<Light>,
        local: Option<Light>,
        device: Option<Light>,
    },
}

/// 冲突解决选择：明确保留本地值还是采用设备当前值。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Resolution {
    Local,
    Device,
}

/// 三方合并结果。
///
/// 无冲突时直接调用 `resolve(&[])` 或 [`Merge::resolve_with`] 即可得到最终目标；
/// 有冲突时必须为 [`Merge::conflicts`] 中的每一项给出选择，否则 [`Merge::resolve`]
/// 返回错误。
#[derive(Clone, Debug)]
pub struct Merge {
    current: Backup,
    keymap: Vec<Vec<u16>>,
    lighting: Option<Light>,
    conflicts: Vec<Conflict>,
}

impl Merge {
    /// 是否存在需要用户决定的冲突。
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }

    /// 冲突清单（未解决）。
    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    /// 合并时读取到的设备快照（可作为写入前的基线）。
    pub fn current(&self) -> &Backup {
        &self.current
    }

    /// 按与 [`Merge::conflicts`] 一一对应的明确选择生成目标备份。
    ///
    /// `choices` 长度必须等于冲突数量；无冲突时传空切片。
    pub fn resolve(&self, choices: &[Resolution]) -> Result<Backup> {
        ensure!(
            choices.len() == self.conflicts.len(),
            "需要为每个冲突明确选择保留本地值或设备值"
        );
        let device = &self.current.device;
        let cols = device.cols;
        let mut keymap = self.keymap.clone();
        let mut lighting = self.lighting;
        for (conflict, choice) in self.conflicts.iter().zip(choices) {
            match conflict {
                Conflict::Key {
                    layer,
                    row,
                    col,
                    local,
                    device,
                    ..
                } => {
                    let value = match choice {
                        Resolution::Local => *local,
                        Resolution::Device => *device,
                    };
                    keymap[*layer][row * cols + col] = value;
                }
                Conflict::Lighting {
                    field,
                    local,
                    device,
                    ..
                } => {
                    let light = lighting.as_mut().context("灯效冲突缺少目标灯效")?;
                    let value = match choice {
                        Resolution::Local => local.context("灯效冲突缺少本地值")?,
                        Resolution::Device => device.context("灯效冲突缺少设备值")?,
                    };
                    field.set(light, value);
                }
                Conflict::LightingPresence { local, device, .. } => {
                    lighting = match choice {
                        Resolution::Local => *local,
                        Resolution::Device => *device,
                    };
                }
            }
        }
        Ok(self.build(keymap, lighting))
    }

    /// 通过回调逐项决定每个冲突的取舍（回调必须返回明确选择）。
    pub fn resolve_with<F>(&self, mut choose: F) -> Result<Backup>
    where
        F: FnMut(&Conflict) -> Resolution,
    {
        let choices: Vec<Resolution> = self.conflicts.iter().map(&mut choose).collect();
        self.resolve(&choices)
    }

    /// 对所有冲突统一采用同一种选择。
    pub fn resolve_all(&self, resolution: Resolution) -> Result<Backup> {
        self.resolve(&vec![resolution; self.conflicts.len()])
    }

    /// 仅在没有冲突时返回合并目标；存在冲突时报错。
    pub fn clean_target(&self) -> Result<Backup> {
        ensure!(
            self.conflicts.is_empty(),
            "草稿与设备存在冲突，需要逐项选择"
        );
        self.resolve(&[])
    }

    fn build(&self, keymap: Vec<Vec<u16>>, lighting: Option<Light>) -> Backup {
        Backup {
            format: 1,
            created_at: crate::now(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            device: self.current.device.clone(),
            keymap: Map { layers: keymap },
            lighting,
            macros_base64: None,
        }
    }
}

/// 对基线 `base`、本地草稿 `draft`、重连后设备现值 `current` 做三方合并。
///
/// 三份备份必须格式有效、矩阵与协议兼容且设备身份完全一致。返回的 [`Merge`]
/// 中未解决冲突的临时值不影响最终结果：必须经 [`Merge::resolve`] 等明确选择后
/// 才生成目标 [`Backup`]。
pub fn merge(base: &Backup, draft: &Backup, current: &Backup) -> Result<Merge> {
    base.validate().context("基线备份无效")?;
    draft.validate().context("草稿备份无效")?;
    current.validate().context("设备备份无效")?;
    current.compatible(base).context("设备与基线不兼容")?;
    current.compatible(draft).context("设备与草稿不兼容")?;
    ensure!(
        base.device == draft.device && base.device == current.device,
        "设备身份不一致"
    );

    let device = &current.device;
    let mut keymap = Vec::with_capacity(device.layer_count);
    let mut conflicts = Vec::new();
    for layer in 0..device.layer_count {
        let mut merged_layer = Vec::with_capacity(device.rows * device.cols);
        for row in 0..device.rows {
            for col in 0..device.cols {
                let index = row * device.cols + col;
                let b = base.keymap.layers[layer][index];
                let d = draft.keymap.layers[layer][index];
                let c = current.keymap.layers[layer][index];
                let value = if d == c {
                    d
                } else if d == b {
                    c
                } else if c == b {
                    d
                } else {
                    conflicts.push(Conflict::Key {
                        layer,
                        row,
                        col,
                        base: b,
                        local: d,
                        device: c,
                    });
                    c
                };
                merged_layer.push(value);
            }
        }
        keymap.push(merged_layer);
    }

    let lighting = merge_lighting(
        base.lighting.as_ref(),
        draft.lighting.as_ref(),
        current.lighting.as_ref(),
        &mut conflicts,
    );

    Ok(Merge {
        current: current.clone(),
        keymap,
        lighting,
        conflicts,
    })
}

fn merge_lighting(
    base: Option<&Light>,
    draft: Option<&Light>,
    current: Option<&Light>,
    conflicts: &mut Vec<Conflict>,
) -> Option<Light> {
    if draft == current {
        return draft.copied();
    }
    if draft == base {
        return current.copied();
    }
    if current == base {
        return draft.copied();
    }
    match (base, draft, current) {
        (base, Some(d), Some(c)) => {
            let mut out = *c;
            for field in LightingField::ALL {
                let bv = base.map(|l| field.get(l));
                let dv = field.get(d);
                let cv = field.get(c);
                let value = if dv == cv {
                    dv
                } else if Some(dv) == bv {
                    cv
                } else if Some(cv) == bv {
                    dv
                } else {
                    conflicts.push(Conflict::Lighting {
                        field,
                        base: bv,
                        local: Some(dv),
                        device: Some(cv),
                    });
                    cv
                };
                field.set(&mut out, value);
            }
            Some(out)
        }
        _ => {
            conflicts.push(Conflict::LightingPresence {
                base: base.copied(),
                local: draft.copied(),
                device: current.copied(),
            });
            current.copied()
        }
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn path_component(input: &str, max_encoded: usize) -> String {
    let encoded = percent_encode(input);
    if encoded.len() <= max_encoded {
        format!("e-{encoded}")
    } else {
        format!("h-{:016x}", fnv1a64(input.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        Identity {
            product: "MQ80".into(),
            vendor: 0x320f,
            product_id: 0x5055,
            protocol_version: 13,
            layer_count: 2,
            rows: 2,
            cols: 3,
        }
    }

    fn keymap(layers: &[&[u16]]) -> Map {
        Map {
            layers: layers.iter().map(|l| l.to_vec()).collect(),
        }
    }

    fn light() -> Light {
        Light {
            brightness: 3,
            effect: 5,
            effect_speed: 2,
            hue: 120,
            saturation: 200,
        }
    }

    fn base_backup() -> Backup {
        Backup {
            format: 1,
            created_at: "2026-01-01T00:00:00Z".into(),
            app_version: "test".into(),
            device: identity(),
            keymap: keymap(&[&[1, 2, 3, 4, 5, 6], &[7, 8, 9, 10, 11, 12]]),
            lighting: Some(light()),
            macros_base64: None,
        }
    }

    fn test_scope(mode: DeviceMode) -> DraftScope {
        DraftScope::new(&identity(), "fnv1a64:test-definition", mode).unwrap()
    }

    fn store() -> (tempfile::TempDir, DraftStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = DraftStore::new(dir.path().join("drafts"));
        (dir, store)
    }

    fn draft_with_change() -> EditDraft {
        let mut draft =
            EditDraft::new(base_backup(), "fnv1a64:test-definition", DeviceMode::Real).unwrap();
        assert!(draft.set_key(0, 1, 2, 41).unwrap());
        draft
    }

    #[test]
    fn definition_fingerprint_is_stable_and_sensitive() {
        let a = definition_fingerprint(b"{\"definition\":1}");
        let b = definition_fingerprint(b"{\"definition\":1}");
        let c = definition_fingerprint(b"{\"definition\":2}");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("fnv1a64:"));
        assert_eq!(a.len(), "fnv1a64:".len() + 16);
    }

    #[test]
    fn scope_paths_isolate_identity_fingerprint_and_mode() {
        let real = test_scope(DeviceMode::Real);
        let simulated = test_scope(DeviceMode::Simulated);
        let root = PathBuf::from("/tmp/drafts");
        let store = DraftStore::new(&root);
        assert_ne!(store.path(&real), store.path(&simulated));
        assert!(store.path(&real).starts_with(root.join("real")));
        assert!(store.path(&simulated).starts_with(root.join("simulated")));

        let other_fp =
            DraftScope::new(&identity(), "fnv1a64:other-definition", DeviceMode::Real).unwrap();
        assert_ne!(store.path(&real), store.path(&other_fp));

        let mut other_identity = identity();
        other_identity.product = "MQ80-Pro".into();
        let other_device =
            DraftScope::new(&other_identity, "fnv1a64:test-definition", DeviceMode::Real).unwrap();
        assert_ne!(store.path(&real), store.path(&other_device));

        let mut other_shape = identity();
        other_shape.rows = 3;
        let other_matrix =
            DraftScope::new(&other_shape, "fnv1a64:test-definition", DeviceMode::Real).unwrap();
        assert_ne!(store.path(&real), store.path(&other_matrix));
    }

    #[test]
    fn scope_paths_encode_untrusted_names() {
        let mut evil = identity();
        evil.product = "../../etc/passwd".into();
        let scope = DraftScope::new(&evil, "../../../fingerprint/", DeviceMode::Simulated).unwrap();
        let root = tempfile::tempdir().unwrap();
        let store = DraftStore::new(root.path());
        let path = store.path(&scope);
        assert!(path.starts_with(root.path()));
        assert!(path
            .components()
            .all(|c| !matches!(c, std::path::Component::ParentDir)));
        assert_eq!(path.file_name().unwrap(), "draft.json");

        let long_fp = "x".repeat(500);
        let long_scope = DraftScope::new(&identity(), long_fp.clone(), DeviceMode::Real).unwrap();
        let long_path = store.path(&long_scope);
        assert!(long_path.starts_with(root.path()));
        for component in long_path.components() {
            assert!(component.as_os_str().len() <= 255);
        }
        assert_eq!(long_scope.definition_fingerprint, long_fp);

        let empty_fp = DraftScope::new(&identity(), "   ", DeviceMode::Real);
        assert!(empty_fp.is_err());
    }

    #[test]
    fn save_load_overwrite_clear_are_atomic_and_never_store_macros() {
        let (_dir, store) = store();
        let scope = test_scope(DeviceMode::Real);
        assert!(store.load(&scope).unwrap().is_none());
        assert!(!store.exists(&scope));
        assert!(!store.clear(&scope).unwrap());

        let macro_payload = "MACRO_PAYLOAD_SHOULD_NOT_PERSIST";
        let mut base = base_backup();
        base.macros_base64 = Some(macro_payload.into());
        let mut draft = EditDraft::new(base, "fnv1a64:test-definition", DeviceMode::Real).unwrap();
        draft.set_key(0, 0, 0, 99).unwrap();
        // 即使调用方在内存里塞回宏字段，save 也必须剥离。
        draft.base.macros_base64 = Some(macro_payload.into());
        draft.draft.macros_base64 = Some(macro_payload.into());
        store.save(&draft).unwrap();

        let path = store.path(&scope);
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains(macro_payload));
        assert!(text.contains("\"macrosBase64\": null"));
        assert!(text.contains("\"definitionFingerprint\""));

        let loaded = store.load(&scope).unwrap().unwrap();
        assert_eq!(loaded.base.macros_base64, None);
        assert_eq!(loaded.draft.macros_base64, None);
        assert_eq!(loaded.scope, scope);
        assert_eq!(loaded.base.keymap, base_backup().keymap);
        assert_eq!(loaded.draft.keymap.layers[0][0], 99);
        assert_eq!(loaded.updated_at, draft.updated_at);

        // 再次保存原子覆盖，而不是因为目标存在而失败。
        let mut updated = loaded;
        updated.set_key(0, 0, 0, 100).unwrap();
        store.save(&updated).unwrap();
        assert_eq!(store.load(&scope).unwrap().unwrap(), updated);

        // 真机与模拟草稿互不干扰。
        let simulated = test_scope(DeviceMode::Simulated);
        assert!(store.load(&simulated).unwrap().is_none());

        assert!(store.clear(&scope).unwrap());
        assert!(!store.exists(&scope));
        assert!(store.load(&scope).unwrap().is_none());
        assert!(!store.clear(&scope).unwrap());
        // 空目录已清理到根目录为止，根目录本身仍在。
        assert!(store.root().exists());
    }

    #[test]
    fn load_rejects_corrupt_scope_mismatch_and_macro_payload() {
        let (_dir, store) = store();
        let real = test_scope(DeviceMode::Real);
        let simulated = test_scope(DeviceMode::Simulated);
        let draft = draft_with_change();
        store.save(&draft).unwrap();

        // 把模拟草稿文件原样复制到真机路径：作用域不匹配必须拒绝。
        let real_path = store.path(&real);
        let simulated_path = store.path(&simulated);
        fs::create_dir_all(simulated_path.parent().unwrap()).unwrap();
        fs::copy(&real_path, &simulated_path).unwrap();
        let err = store.load(&simulated).unwrap_err();
        assert!(err.to_string().contains("不匹配") || format!("{err:#}").contains("不匹配"));

        // 注入宏数据后加载必须失败。
        let original = fs::read_to_string(&real_path).unwrap();
        let with_macros = original.replacen(
            "\"macrosBase64\": null",
            "\"macrosBase64\": \"MACRO_PAYLOAD_SHOULD_NOT_LOAD\"",
            1,
        );
        assert_ne!(with_macros, original);
        fs::write(&real_path, &with_macros).unwrap();
        let err = store.load(&real).unwrap_err();
        assert!(format!("{err:#}").contains("宏"));

        // 损坏的 JSON 必须报错而不是当作没有草稿。
        fs::write(&real_path, b"{ not json").unwrap();
        assert!(store.load(&real).is_err());

        // 文件过大拒绝。
        fs::write(&real_path, vec![b' '; MAX_DRAFT_BYTES as usize + 1]).unwrap();
        assert!(store.load(&real).is_err());
    }

    #[test]
    fn edit_draft_sanitizes_and_tracks_changes() {
        let mut base = base_backup();
        base.macros_base64 = Some("QUFB".into());
        let mut draft =
            EditDraft::new(base, "fnv1a64:test-definition", DeviceMode::Simulated).unwrap();
        assert_eq!(draft.base.macros_base64, None);
        assert_eq!(draft.draft.macros_base64, None);
        assert!(!draft.has_changes());
        assert_eq!(draft.changed_key_count(), 0);

        assert!(!draft.set_key(0, 1, 2, 6).unwrap());
        assert!(draft.set_key(0, 1, 2, 41).unwrap());
        assert!(draft.has_changes());
        assert_eq!(draft.changed_key_count(), 1);
        assert!(draft.set_key(2, 0, 0, 1).is_err());
        assert!(draft.set_key(0, 2, 0, 1).is_err());
        assert!(draft.set_key(0, 0, 3, 1).is_err());

        let mut new_light = light();
        new_light.brightness = 7;
        assert!(draft.set_lighting(Some(new_light)).unwrap());
        assert!(!draft.set_lighting(Some(new_light)).unwrap());
        assert!(draft.set_lighting(Some(light())).unwrap());

        // 选回原值自动消除差异。
        assert!(draft.set_key(0, 1, 2, 6).unwrap());
        assert!(!draft.has_changes());
        assert_eq!(draft.changed_key_count(), 0);

        // 写入设备类字段的限制由 DraftScope/validate 负责。
        let wrong_device = BaseWithDifferentDevice::make();
        assert!(
            EditDraft::from_parts(test_scope(DeviceMode::Real), wrong_device, base_backup())
                .is_err()
        );
    }

    struct BaseWithDifferentDevice;
    impl BaseWithDifferentDevice {
        fn make() -> Backup {
            let mut b = base_backup();
            b.device.product = "OTHER".into();
            b
        }
    }

    #[test]
    fn merge_with_no_changes_returns_device_state_without_macros() {
        let base = base_backup();
        let mut current = base.clone();
        current.macros_base64 = Some("QUFB".into());
        let merge = super::merge(&base, &base, &current).unwrap();
        assert!(merge.is_clean());
        assert!(merge.conflicts().is_empty());
        assert_eq!(merge.current().keymap, current.keymap);
        let target = merge.resolve(&[]).unwrap();
        assert_eq!(target.keymap, current.keymap);
        assert_eq!(target.lighting, current.lighting);
        assert_eq!(target.device, current.device);
        assert_eq!(target.macros_base64, None);
        target.validate().unwrap();
        assert_eq!(merge.clean_target().unwrap().keymap, current.keymap);
    }

    #[test]
    fn merge_combines_disjoint_key_and_lighting_changes() {
        let base = base_backup();

        let mut draft = base.clone();
        draft.keymap.layers[0][0] = 50; // 本地改键 (0,0,0)
        let mut local_light = light();
        local_light.brightness = 9;
        draft.lighting = Some(local_light);

        let mut current = base.clone();
        current.keymap.layers[1][5] = 60; // 设备改键 (1,1,2)
        let mut device_light = light();
        device_light.hue = 240;
        current.lighting = Some(device_light);

        let merge = super::merge(&base, &draft, &current).unwrap();
        assert!(merge.is_clean());
        let target = merge.resolve(&[]).unwrap();
        assert_eq!(target.keymap.layers[0][0], 50);
        assert_eq!(target.keymap.layers[1][5], 60);
        assert_eq!(target.keymap.layers[0][1], 2);
        let l = target.lighting.unwrap();
        assert_eq!(l.brightness, 9);
        assert_eq!(l.hue, 240);
        assert_eq!(l.effect, 5);
        assert_eq!(l.effect_speed, 2);
        assert_eq!(l.saturation, 200);
        assert_eq!(target.macros_base64, None);
        target.validate().unwrap();
    }

    #[test]
    fn merge_accepts_identical_changes_on_both_sides() {
        let base = base_backup();
        let mut draft = base.clone();
        draft.keymap.layers[0][3] = 77;
        let mut current = draft.clone();
        current.lighting = Some(light());
        let merge = super::merge(&base, &draft, &current).unwrap();
        assert!(merge.is_clean());
        let target = merge.resolve(&[]).unwrap();
        assert_eq!(target.keymap.layers[0][3], 77);
    }

    #[test]
    fn merge_reports_key_conflicts_and_requires_explicit_resolution() {
        let base = base_backup();
        let mut draft = base.clone();
        draft.keymap.layers[0][0] = 50; // (0,0,0) 冲突
        draft.keymap.layers[1][4] = 70; // (1,1,1) 冲突
        draft.keymap.layers[0][2] = 80; // 仅本地
        let mut current = base.clone();
        current.keymap.layers[0][0] = 51;
        current.keymap.layers[1][4] = 71;
        current.keymap.layers[1][0] = 90; // 仅设备

        let merge = super::merge(&base, &draft, &current).unwrap();
        assert!(!merge.is_clean());
        assert_eq!(
            merge.conflicts(),
            &[
                Conflict::Key {
                    layer: 0,
                    row: 0,
                    col: 0,
                    base: 1,
                    local: 50,
                    device: 51,
                },
                Conflict::Key {
                    layer: 1,
                    row: 1,
                    col: 1,
                    base: 11,
                    local: 70,
                    device: 71,
                },
            ]
        );

        assert!(merge.resolve(&[]).is_err());
        assert!(merge.resolve(&[Resolution::Local]).is_err());
        assert!(merge.clean_target().is_err());
        assert!(merge
            .resolve(&[Resolution::Local, Resolution::Local, Resolution::Device])
            .is_err());

        let mixed = merge
            .resolve(&[Resolution::Local, Resolution::Device])
            .unwrap();
        assert_eq!(mixed.keymap.layers[0][0], 50);
        assert_eq!(mixed.keymap.layers[1][4], 71);
        assert_eq!(mixed.keymap.layers[0][2], 80);
        assert_eq!(mixed.keymap.layers[1][0], 90);
        assert_eq!(mixed.keymap.layers[0][1], 2);
        mixed.validate().unwrap();

        let all_local = merge.resolve_all(Resolution::Local).unwrap();
        assert_eq!(all_local.keymap.layers[0][0], 50);
        assert_eq!(all_local.keymap.layers[1][4], 70);
        assert_eq!(all_local.keymap.layers[1][0], 90);

        let all_device = merge.resolve_all(Resolution::Device).unwrap();
        assert_eq!(all_device.keymap.layers[0][0], 51);
        assert_eq!(all_device.keymap.layers[1][4], 71);
        assert_eq!(all_device.keymap.layers[0][2], 80);

        let by_callback = merge
            .resolve_with(|conflict| match conflict {
                Conflict::Key { layer: 0, .. } => Resolution::Local,
                _ => Resolution::Device,
            })
            .unwrap();
        assert_eq!(by_callback.keymap.layers[0][0], 50);
        assert_eq!(by_callback.keymap.layers[1][4], 71);
    }

    #[test]
    fn merge_lighting_field_by_field_and_conflicts_only_changed_fields() {
        let base = base_backup();
        let mut draft = base.clone();
        let mut dl = light();
        dl.brightness = 9; // 仅本地
        dl.effect = 8; // 双方改不同
        draft.lighting = Some(dl);
        let mut current = base.clone();
        let mut cl = light();
        cl.effect = 12; // 双方改不同
        cl.hue = 240; // 仅设备
        current.lighting = Some(cl);

        let merge = super::merge(&base, &draft, &current).unwrap();
        assert_eq!(
            merge.conflicts(),
            &[Conflict::Lighting {
                field: LightingField::Effect,
                base: Some(5),
                local: Some(8),
                device: Some(12),
            }]
        );
        assert_eq!(
            merge.resolve(&[]).unwrap_err().to_string(),
            "需要为每个冲突明确选择保留本地值或设备值"
        );

        let local = merge.resolve(&[Resolution::Local]).unwrap();
        let l = local.lighting.unwrap();
        assert_eq!(l.brightness, 9);
        assert_eq!(l.effect, 8);
        assert_eq!(l.hue, 240);
        assert_eq!(l.effect_speed, 2);
        assert_eq!(l.saturation, 200);

        let device = merge.resolve(&[Resolution::Device]).unwrap();
        let l = device.lighting.unwrap();
        assert_eq!(l.brightness, 9);
        assert_eq!(l.effect, 12);
        assert_eq!(l.hue, 240);
    }

    #[test]
    fn merge_lighting_presence_changes() {
        // 仅本地添加灯效：直接采纳。
        let base = base_backup();
        let mut none_base = base.clone();
        none_base.lighting = None;
        let mut draft = none_base.clone();
        draft.lighting = Some(light());
        let merge = super::merge(&none_base, &draft, &none_base).unwrap();
        assert!(merge.is_clean());
        assert_eq!(merge.resolve(&[]).unwrap().lighting, Some(light()));

        // 仅设备添加灯效：直接采纳设备值。
        let merge = super::merge(&none_base, &none_base, &draft).unwrap();
        assert!(merge.is_clean());
        assert_eq!(merge.resolve(&[]).unwrap().lighting, Some(light()));

        // 基线无灯效，双方各自添加成不同灯效：按字段合并并能逐字段选择。
        let mut current = none_base.clone();
        let mut cl = light();
        cl.effect = 12;
        current.lighting = Some(cl);
        let merge = super::merge(&none_base, &draft, &current).unwrap();
        assert_eq!(
            merge.conflicts(),
            &[Conflict::Lighting {
                field: LightingField::Effect,
                base: None,
                local: Some(5),
                device: Some(12),
            }]
        );
        let local = merge.resolve(&[Resolution::Local]).unwrap();
        assert_eq!(local.lighting.unwrap().effect, 5);
        assert_eq!(local.lighting.unwrap().brightness, 3);
        let device = merge.resolve(&[Resolution::Device]).unwrap();
        assert_eq!(device.lighting.unwrap().effect, 12);

        // 基线与草稿都有灯效，设备变成无灯效且本地也改了灯效：整体存在性冲突。
        let mut draft = base.clone();
        let mut dl = light();
        dl.brightness = 8;
        draft.lighting = Some(dl);
        let mut current = base.clone();
        current.lighting = None;
        let merge = super::merge(&base, &draft, &current).unwrap();
        assert_eq!(
            merge.conflicts(),
            &[Conflict::LightingPresence {
                base: Some(light()),
                local: Some(dl),
                device: None,
            }]
        );
        assert_eq!(
            merge.resolve(&[Resolution::Local]).unwrap().lighting,
            Some(dl)
        );
        assert_eq!(merge.resolve(&[Resolution::Device]).unwrap().lighting, None);

        // 本地删除灯效、设备未改：采纳本地删除结果。
        let mut draft_removed = base.clone();
        draft_removed.lighting = None;
        let merge = super::merge(&base, &draft_removed, &base).unwrap();
        assert!(merge.is_clean());
        assert_eq!(merge.resolve(&[]).unwrap().lighting, None);
    }

    #[test]
    fn merge_rejects_incompatible_devices_and_matrices() {
        let base = base_backup();
        let mut different_product = base.clone();
        different_product.device.product = "MQ80-Pro".into();
        let err = super::merge(&base, &base, &different_product).unwrap_err();
        assert!(err.to_string().contains("不兼容") || err.to_string().contains("身份"));

        let mut different_layers = base.clone();
        different_layers.keymap.layers[0].pop();
        assert!(super::merge(&base, &base, &different_layers).is_err());

        let mut bad_light = base.clone();
        // Backup::validate 不检查灯效范围，但矩阵/格式错误必须报错。
        bad_light.format = 2;
        assert!(super::merge(&base, &base, &bad_light).is_err());
    }

    #[test]
    fn reconnect_flow_commits_merge_and_persists_or_clears() {
        let (_dir, store) = store();
        let scope = test_scope(DeviceMode::Real);

        // 编辑期间保存草稿。
        let draft = draft_with_change(); // 改 (0,1,2) -> 41
        assert!(draft.has_changes());
        assert!(store.save_if_changed(&draft).unwrap());
        assert!(store.exists(&scope));

        // 断线重连：设备改动了另一个键。
        let mut current = base_backup();
        current.keymap.layers[0][0] = 25;
        let mut reloaded = store.load(&scope).unwrap().unwrap();
        let merge = reloaded.merge_with(&current).unwrap();
        assert!(merge.is_clean());
        let target = merge.resolve(&[]).unwrap();
        assert_eq!(target.keymap.layers[0][0], 25);
        assert_eq!(target.keymap.layers[0][5], 41);

        reloaded.commit_merge(&current, target.clone()).unwrap();
        assert_eq!(reloaded.base.keymap, current.keymap);
        assert_eq!(reloaded.draft.keymap, target.keymap);
        assert!(reloaded.has_changes());
        assert_eq!(reloaded.changed_key_count(), 1);
        store.save(&reloaded).unwrap();

        // 再次重连且设备已经是合并后的状态：合并结果无差异。
        let mut again = store.load(&scope).unwrap().unwrap();
        let merge = again.merge_with(&target).unwrap();
        assert!(merge.is_clean());
        let resolved = merge.resolve(&[]).unwrap();
        again.commit_merge(&target, resolved).unwrap();
        assert!(!again.has_changes());
        // 退出时无差异会清除旧草稿。
        assert!(!store.save_if_changed(&again).unwrap());
        assert!(!store.exists(&scope));
    }

    #[test]
    fn reconnect_with_conflict_keeps_draft_until_user_resolves() {
        let (_dir, store) = store();
        let scope = test_scope(DeviceMode::Real);
        let draft = draft_with_change(); // (0,1,2) -> 41
        store.save(&draft).unwrap();

        let mut current = base_backup();
        current.keymap.layers[0][5] = 55; // 与草稿冲突
        let mut reloaded = store.load(&scope).unwrap().unwrap();
        let merge = reloaded.merge_with(&current).unwrap();
        assert_eq!(merge.conflicts().len(), 1);
        // 未解决前原草稿仍然保留在磁盘上。
        assert_eq!(store.load(&scope).unwrap().unwrap(), reloaded);

        let target = merge.resolve_with(|_| Resolution::Device).unwrap();
        reloaded.commit_merge(&current, target).unwrap();
        assert!(!reloaded.has_changes());
        assert!(!store.save_if_changed(&reloaded).unwrap());
        assert!(!store.exists(&scope));
    }

    #[test]
    fn real_and_simulated_drafts_coexist_and_clear_independently() {
        let (_dir, store) = store();
        let real = test_scope(DeviceMode::Real);
        let simulated = test_scope(DeviceMode::Simulated);

        let mut real_draft = draft_with_change(); // (0,1,2) -> 41
        let mut sim_draft = EditDraft::new(
            base_backup(),
            "fnv1a64:test-definition",
            DeviceMode::Simulated,
        )
        .unwrap();
        assert!(sim_draft.set_key(0, 0, 0, 88).unwrap());

        store.save(&real_draft).unwrap();
        store.save(&sim_draft).unwrap();
        assert!(store.path(&real).starts_with(store.root().join("real")));
        assert!(store
            .path(&simulated)
            .starts_with(store.root().join("simulated")));
        assert_eq!(store.load(&real).unwrap().unwrap(), real_draft);
        assert_eq!(store.load(&simulated).unwrap().unwrap(), sim_draft);

        // 覆盖真机草稿不影响模拟草稿。
        assert!(real_draft.set_key(0, 0, 0, 77).unwrap());
        store.save(&real_draft).unwrap();
        assert_eq!(store.load(&simulated).unwrap().unwrap(), sim_draft);
        assert_eq!(store.load(&real).unwrap().unwrap(), real_draft);

        // 清除真机草稿不会删除模拟草稿或根目录。
        assert!(store.clear(&real).unwrap());
        assert!(!store.exists(&real));
        assert_eq!(store.load(&simulated).unwrap().unwrap(), sim_draft);
        assert!(store.root().exists());
    }

    #[test]
    fn load_rejects_scope_fields_tampered_inside_file() {
        let (_dir, store) = store();
        let real = test_scope(DeviceMode::Real);
        store.save(&draft_with_change()).unwrap();
        let path = store.path(&real);
        let original = fs::read_to_string(&path).unwrap();

        // 把文件内记录的 mode 改成 simulated：即使文件放在真机路径也必须拒绝。
        let tampered_mode = original.replacen("\"mode\": \"real\"", "\"mode\": \"simulated\"", 1);
        assert_ne!(tampered_mode, original);
        fs::write(&path, &tampered_mode).unwrap();
        assert!(store.load(&real).is_err());

        // 篡改内嵌定义指纹同样拒绝，防止串用其他定义版本的草稿。
        let tampered_fp = original.replacen(
            "\"definitionFingerprint\": \"fnv1a64:test-definition\"",
            "\"definitionFingerprint\": \"fnv1a64:other-definition\"",
            1,
        );
        assert_ne!(tampered_fp, original);
        fs::write(&path, &tampered_fp).unwrap();
        assert!(store.load(&real).is_err());
    }

    #[test]
    fn merge_and_commit_merge_strip_macros_from_every_input() {
        let mut base = base_backup();
        base.macros_base64 = Some("QUFB".into());
        let mut draft = base.clone();
        draft.macros_base64 = Some("QUJD".into());
        draft.keymap.layers[0][0] = 50;
        let mut current = base.clone();
        current.macros_base64 = Some("REVG".into());
        current.keymap.layers[1][5] = 60;

        let merge = super::merge(&base, &draft, &current).unwrap();
        assert!(merge.is_clean());
        let target = merge.resolve(&[]).unwrap();
        assert_eq!(target.macros_base64, None);
        assert_eq!(target.keymap.layers[0][0], 50);
        assert_eq!(target.keymap.layers[1][5], 60);
        target.validate().unwrap();
        // 输入备份不被就地修改。
        assert_eq!(base.macros_base64.as_deref(), Some("QUFB"));
        assert_eq!(draft.macros_base64.as_deref(), Some("QUJD"));
        assert_eq!(current.macros_base64.as_deref(), Some("REVG"));

        // commit_merge 同样剥离带宏的 current 与 resolved，且不修改入参。
        let mut edit =
            EditDraft::new(base_backup(), "fnv1a64:test-definition", DeviceMode::Real).unwrap();
        let mut resolved_target = base_backup();
        resolved_target.keymap.layers[0][0] = 60;
        resolved_target.macros_base64 = Some("R0hJ".into());
        edit.commit_merge(&current, resolved_target.clone())
            .unwrap();
        assert_eq!(edit.base.macros_base64, None);
        assert_eq!(edit.base.keymap, current.keymap);
        assert_eq!(edit.draft.macros_base64, None);
        assert_eq!(edit.draft.keymap.layers[0][0], 60);
        assert_eq!(edit.scope, test_scope(DeviceMode::Real));
        assert_eq!(resolved_target.macros_base64.as_deref(), Some("R0hJ"));
        assert_eq!(current.macros_base64.as_deref(), Some("REVG"));

        // from_parts 也会清除基线与草稿两端的宏字段。
        let mut part_base = base_backup();
        part_base.macros_base64 = Some("QUFB".into());
        let mut part_draft = base_backup();
        part_draft.macros_base64 = Some("QUJD".into());
        let from_parts =
            EditDraft::from_parts(test_scope(DeviceMode::Real), part_base, part_draft).unwrap();
        assert_eq!(from_parts.base.macros_base64, None);
        assert_eq!(from_parts.draft.macros_base64, None);
        from_parts.validate().unwrap();
    }

    #[test]
    fn merge_handles_identical_side_changes_and_absent_base_lighting() {
        // 本地与设备对同一键位、同一灯效字段改成相同值：不冲突。
        let base = base_backup();
        let mut both = light();
        both.brightness = 9;
        let mut draft = base.clone();
        draft.lighting = Some(both);
        draft.keymap.layers[0][0] = 42;
        let mut current = draft.clone();
        current.lighting = Some(both);
        let merge = super::merge(&base, &draft, &current).unwrap();
        assert!(merge.is_clean());
        let target = merge.resolve(&[]).unwrap();
        assert_eq!(target.lighting, Some(both));
        assert_eq!(target.keymap.layers[0][0], 42);

        // 双方改相同字段又各自改不同字段：仅冲突字段需选择，相同字段直接保留。
        let mut draft = base.clone();
        let mut dl = light();
        dl.brightness = 9;
        dl.effect_speed = 4;
        draft.lighting = Some(dl);
        let mut current = base.clone();
        let mut cl = light();
        cl.brightness = 9;
        cl.effect_speed = 1;
        current.lighting = Some(cl);
        let merge = super::merge(&base, &draft, &current).unwrap();
        assert_eq!(
            merge.conflicts(),
            &[Conflict::Lighting {
                field: LightingField::EffectSpeed,
                base: Some(2),
                local: Some(4),
                device: Some(1),
            }]
        );
        let local = merge
            .resolve(&[Resolution::Local])
            .unwrap()
            .lighting
            .unwrap();
        assert_eq!(local.brightness, 9);
        assert_eq!(local.effect_speed, 4);
        let device = merge
            .resolve(&[Resolution::Device])
            .unwrap()
            .lighting
            .unwrap();
        assert_eq!(device.brightness, 9);
        assert_eq!(device.effect_speed, 1);

        // 基线有灯效、设备删除而本地未改：直接采纳设备删除。
        let mut current = base.clone();
        current.lighting = None;
        let merge = super::merge(&base, &base, &current).unwrap();
        assert!(merge.is_clean());
        assert_eq!(merge.resolve(&[]).unwrap().lighting, None);

        // 仅设备改键取设备值，仅本地改键取本地值。
        let mut current = base.clone();
        current.keymap.layers[1][0] = 91;
        let merge = super::merge(&base, &base, &current).unwrap();
        assert!(merge.is_clean());
        assert_eq!(merge.resolve(&[]).unwrap().keymap.layers[1][0], 91);
        let mut draft = base.clone();
        draft.keymap.layers[1][2] = 92;
        let merge = super::merge(&base, &draft, &base).unwrap();
        assert!(merge.is_clean());
        assert_eq!(merge.resolve(&[]).unwrap().keymap.layers[1][2], 92);
    }

    #[test]
    fn merge_conflict_order_is_row_major_and_counts_keys_across_layers() {
        let base = base_backup();
        let mut draft = base.clone();
        let mut current = base.clone();
        // 在 (0,0,2)、(0,1,0)、(1,0,1) 同时制造冲突，顺序应按 layer/row/col。
        for (layer, row, col, local, device) in [
            (0usize, 0usize, 2usize, 30u16, 31u16),
            (0, 1, 0, 20, 21),
            (1, 0, 1, 40, 41),
        ] {
            let index = row * 3 + col;
            draft.keymap.layers[layer][index] = local;
            current.keymap.layers[layer][index] = device;
        }
        let merge = super::merge(&base, &draft, &current).unwrap();
        let coords: Vec<(usize, usize, usize)> = merge
            .conflicts()
            .iter()
            .map(|c| match c {
                Conflict::Key {
                    layer, row, col, ..
                } => (*layer, *row, *col),
                _ => panic!("应为键位冲突"),
            })
            .collect();
        assert_eq!(coords, vec![(0, 0, 2), (0, 1, 0), (1, 0, 1)]);

        // 逐项选择后落点与行主序索引一致。
        let target = merge
            .resolve(&[Resolution::Device, Resolution::Local, Resolution::Local])
            .unwrap();
        assert_eq!(target.keymap.layers[0][2], 31);
        assert_eq!(target.keymap.layers[0][3], 20);
        assert_eq!(target.keymap.layers[1][1], 40);
        assert_eq!(target.keymap.layers[1][2], 9);
        target.validate().unwrap();

        let mut edit = EditDraft::new(base, "fnv1a64:test-definition", DeviceMode::Real).unwrap();
        edit.draft = draft;
        assert_eq!(edit.changed_key_count(), 3);
    }

    #[test]
    fn save_if_changed_clears_stale_draft_after_reverting_edits() {
        let (_dir, store) = store();
        let scope = test_scope(DeviceMode::Real);
        let mut draft = draft_with_change();
        assert!(store.save_if_changed(&draft).unwrap());
        assert!(store.exists(&scope));

        // 改回基线值后不再有差异：旧的磁盘草稿被清除，空目录回收。
        assert!(draft.set_key(0, 1, 2, 6).unwrap());
        assert!(!draft.has_changes());
        assert_eq!(draft.changed_key_count(), 0);
        assert!(!store.save_if_changed(&draft).unwrap());
        assert!(!store.exists(&scope));
        assert!(store.root().exists());
        assert!(!store.path(&scope).parent().unwrap().exists());
    }

    #[test]
    fn save_and_commit_merge_reject_invalid_inputs_without_side_effects() {
        let (_dir, store) = store();
        let scope = test_scope(DeviceMode::Real);

        let mut bad = draft_with_change();
        bad.format = 2;
        assert!(store.save(&bad).is_err());
        assert!(!store.exists(&scope));

        // 设备与作用域不一致时 commit_merge 拒绝且不改动现有草稿。
        let mut other = base_backup();
        other.device.product = "OTHER".into();
        let mut edit = draft_with_change();
        let before = edit.clone();
        assert!(edit.commit_merge(&other, base_backup()).is_err());
        assert_eq!(edit, before);

        // 合并结果设备不一致同样拒绝。
        let mut resolved_other = base_backup();
        resolved_other.device.product = "OTHER".into();
        assert!(edit.commit_merge(&base_backup(), resolved_other).is_err());
        assert_eq!(edit, before);
    }
}
