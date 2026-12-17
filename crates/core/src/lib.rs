use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use iqunix_device::*;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub product: String,
    #[serde(rename = "vendorID")]
    pub vendor: u16,
    #[serde(rename = "productID")]
    pub product_id: u16,
    pub protocol_version: u16,
    pub layer_count: usize,
    pub rows: usize,
    pub cols: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Map {
    pub layers: Vec<Vec<u16>>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Copy)]
#[serde(rename_all = "camelCase")]
pub struct Light {
    pub brightness: u8,
    pub effect: u8,
    pub effect_speed: u8,
    pub hue: u8,
    pub saturation: u8,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    pub format: u8,
    pub created_at: String,
    pub app_version: String,
    pub device: Identity,
    pub keymap: Map,
    pub lighting: Option<Light>,
    pub macros_base64: Option<String>,
}
pub fn root() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME"))
        .join("Library/Application Support/IQUNIX-DRIVE")
}
pub fn backups() -> PathBuf {
    root().join("Backups")
}
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
impl Backup {
    pub fn validate(&self) -> Result<()> {
        let d = &self.device;
        ensure!(
            self.format == 1
                && (1..=MAX_ROWS).contains(&d.rows)
                && (1..=MAX_COLS).contains(&d.cols)
                && (1..=MAX_LAYERS).contains(&d.layer_count)
                && self.keymap.layers.len() == d.layer_count
                && self
                    .keymap
                    .layers
                    .iter()
                    .all(|l| l.len() == d.rows * d.cols),
            "备份格式或矩阵无效"
        );
        if let Some(m) = &self.macros_base64 {
            STANDARD.decode(m)?;
        }
        Ok(())
    }
    pub fn compatible(&self, b: &Self) -> Result<()> {
        self.validate()?;
        b.validate()?;
        let (a, b) = (&self.device, &b.device);
        ensure!(
            (
                a.vendor,
                a.product_id,
                a.rows,
                a.cols,
                a.layer_count,
                a.protocol_version
            ) == (
                b.vendor,
                b.product_id,
                b.rows,
                b.cols,
                b.layer_count,
                b.protocol_version
            ),
            "设备、协议或矩阵不兼容"
        );
        Ok(())
    }
    pub fn load(path: &Path) -> Result<Self> {
        ensure!(path.metadata()?.len() < 4_000_000, "备份过大");
        let v: Self = serde_json::from_slice(&fs::read(path)?)?;
        v.validate()?;
        Ok(v)
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(tmp.as_file(), self)?;
        tmp.as_file().sync_all()?;
        ensure!(*self == Self::load(tmp.path())?, "备份校验失败");
        tmp.persist_noclobber(path)
            .context("无法保存，目标文件可能已经存在")?;
        Ok(())
    }
    pub fn archive(&self, dir: &Path, prefix: &str) -> Result<PathBuf> {
        let path = dir.join(format!(
            "{}-{}.json",
            prefix,
            chrono::Local::now().format("%Y%m%d-%H%M%S-%f")
        ));
        let mut b = self.clone();
        b.created_at = now();
        b.save(&path)?;
        Ok(path)
    }
}
pub fn snapshot<T: Transport>(c: &mut VIAController<T>, macros: bool) -> Result<Backup> {
    let i = c.info();
    let device = Identity {
        product: i.product.clone(),
        vendor: i.vendor_id,
        product_id: i.product_id,
        protocol_version: i.protocol_version,
        layer_count: i.layer_count,
        rows: i.rows,
        cols: i.cols,
    };
    let keymap = Map {
        layers: c.read_keymap()?.layers,
    };
    let lighting = c
        .lighting_spec()
        .is_supported()
        .then(|| c.read_lighting().ok())
        .flatten()
        .map(|l| Light {
            brightness: l.brightness,
            effect: l.effect,
            effect_speed: l.effect_speed,
            hue: l.hue,
            saturation: l.saturation,
        });
    let macros_base64 = if macros {
        Some(STANDARD.encode(c.read_macros()?.data))
    } else {
        None
    };
    Ok(Backup {
        format: 1,
        created_at: now(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        device,
        keymap,
        lighting,
        macros_base64,
    })
}
pub fn apply<T: Transport>(
    c: &mut VIAController<T>,
    base: &Backup,
    draft: &Backup,
    dir: &Path,
) -> Result<Backup> {
    ensure!(
        c.device().is_mq80_usb() && c.device().is_usb(),
        "仅支持 MQ80 USB 写入"
    );
    let current = snapshot(c, false)?;
    current.compatible(base)?;
    current.compatible(draft)?;
    ensure!(
        current.keymap == base.keymap && current.lighting == base.lighting,
        "键盘已变化，请重新读取并核对"
    );
    if current.lighting != draft.lighting {
        let l = draft.lighting.context("缺少灯效")?;
        ensure!(
            current.lighting.is_some()
                && l.effect <= 18
                && l.brightness <= 9
                && l.effect_speed <= 4,
            "灯效不可用或超出范围"
        );
    }
    if current.keymap == draft.keymap && current.lighting == draft.lighting {
        return Ok(current);
    }
    current
        .archive(dir, "Auto")
        .context("写前备份失败，已取消")?;
    if current.keymap != draft.keymap {
        c.write_keymap_from_baseline(
            &Keymap::new(current.keymap.layers.clone()),
            &Keymap::new(draft.keymap.layers.clone()),
            true,
            None,
        )?;
    }
    if current.lighting != draft.lighting {
        let l = draft.lighting.unwrap();
        c.apply_lighting(
            &LightingState {
                brightness: l.brightness,
                effect: l.effect,
                effect_speed: l.effect_speed,
                hue: l.hue,
                saturation: l.saturation,
            },
            true,
        )?;
    }
    let read = snapshot(c, false)?;
    ensure!(
        read.keymap == draft.keymap && read.lighting == draft.lighting,
        "回读不一致，请核对写前备份"
    );
    Ok(read)
}
pub fn index() -> Vec<serde_json::Value> {
    let mut data: serde_json::Value = serde_json::from_str(include_str!(
        "../../../Resources/VIAKeyboardDefinitions/index.json"
    ))
    .unwrap();
    std::mem::take(data["entries"].as_array_mut().unwrap())
}
pub fn resources() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(contents) = exe.parent().and_then(Path::parent) {
            let bundled = contents.join("Resources/VIAKeyboardDefinitions");
            if bundled.join("index.json").is_file() {
                return bundled;
            }
        }
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Resources/VIAKeyboardDefinitions")
}

pub fn connect(id: Option<&str>) -> Result<(fs::File, VIAController<IoHidTransport>)> {
    let devices = discover_devices()?;
    let matching: Vec<_> = devices
        .into_iter()
        .filter(|d| id.map_or_else(|| d.is_mq80_usb(), |v| d.id() == v))
        .collect();
    ensure!(
        matching.len() == 1,
        "请连接一把 MQ80 USB 键盘，或选择具体设备"
    );
    let d = &matching[0];
    ensure!(d.is_usb() && !d.is_wireless(), "仅支持有线连接");
    let resolved = definitions::DefinitionStore::with_default_user_dir(resources())
        .resolve_for_device(d)?
        .context("缺少键盘定义")?;
    let profile = if d.is_mq80_usb() {
        ensure!(
            resolved.definition.rows == 8 && resolved.definition.cols == 16,
            "MQ80 矩阵不匹配"
        );
        DeviceProfile::new(8, 16).with_lighting(LightingSpec::mq80())
    } else {
        resolved.device_profile()?
    };
    fs::create_dir_all(root())?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root().join(format!("{}.lock", d.id())))?;
    lock.try_lock().context("设备正忙")?;
    let c = open_controller(d, profile)?;
    ensure!(
        (9..=13).contains(&c.info().protocol_version),
        "未知 VIA 版本"
    );
    Ok((lock, c))
}

pub mod definitions;

pub mod git_backup;

pub mod draft;
