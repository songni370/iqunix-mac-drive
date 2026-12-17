//! Static keyboard data: the real 84-key MQ80 layout (derived from the official
//! VIA definition), keycode catalogues for VIA protocol 11/12/13, display label
//! overrides, Chinese search aliases, and lighting effect names.

use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

pub const ROWS: usize = 8;
pub const COLS: usize = 16;
pub const LAYERS: usize = 4;
pub const MATRIX_LEN: usize = ROWS * COLS;
pub const MQ80_VENDOR: u16 = 0x320F;
pub const MQ80_PRODUCT: u16 = 0x5055;
pub const MQ80_NAME: &str = "IQUNIX MQ80";
pub const MQ80_PROTOCOL_VERSION: u16 = 11;

/// Official MQ80 definition bytes (used for the draft definition fingerprint).
pub const MQ80_DEFINITION_BYTES: &[u8] =
    include_bytes!("../../../definition/IQUNIX MQ80 KB-USB.json");

/// Matrix index of the physical Caps Lock key (row 3, col 0).
pub const CAPS_INDEX: usize = 3 * COLS;
/// Matrix index of the physical Esc key (row 6, col 14).
pub const ESC_INDEX: usize = 6 * COLS + 14;

/// Physical key geometry, parsed from the MQ80 VIA definition (84 keys).
#[derive(Clone, Debug, Deserialize)]
pub struct KeyGeom {
    /// Matrix index (`row * 16 + col`).
    pub id: usize,
    pub r: usize,
    pub c: usize,
    /// Position / width in key units (16 units wide, 6 rows tall).
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Physical key legend.
    pub legend: String,
    /// Factory keycode for layer 0.
    pub value: u16,
    /// Keycap tone: 0 = light alpha key, 1 = grey modifier/function key.
    pub tone: u8,
}

static LAYOUT: OnceLock<Vec<KeyGeom>> = OnceLock::new();

pub fn layout() -> &'static [KeyGeom] {
    LAYOUT.get_or_init(|| {
        serde_json::from_str(include_str!("data/layout.json")).expect("embedded layout is valid")
    })
}

pub fn key_by_id(id: usize) -> Option<&'static KeyGeom> {
    layout().iter().find(|k| k.id == id)
}

pub fn key_by_coord(row: usize, col: usize) -> Option<&'static KeyGeom> {
    let id = row * COLS + col;
    key_by_id(id)
}

/// Layer labels used in the UI.
pub fn layer_label(layer: usize) -> String {
    match layer {
        0 => "基础层".into(),
        n => format!("层 {n}"),
    }
}

// ---------------------------------------------------------------------------
// Lighting effects
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectInfo {
    pub value: u8,
    pub zh: &'static str,
    pub en: &'static str,
}

/// MQ80 RGB Matrix effects (0..=18), matching the VIA definition menu order.
pub const EFFECTS: [EffectInfo; 19] = [
    EffectInfo {
        value: 0,
        zh: "关闭",
        en: "Off",
    },
    EffectInfo {
        value: 1,
        zh: "波浪",
        en: "Wave",
    },
    EffectInfo {
        value: 2,
        zh: "彩云",
        en: "Colour Cloud",
    },
    EffectInfo {
        value: 3,
        zh: "漩涡",
        en: "Vortex",
    },
    EffectInfo {
        value: 4,
        zh: "混色",
        en: "Mix Colour",
    },
    EffectInfo {
        value: 5,
        zh: "呼吸",
        en: "Breathe",
    },
    EffectInfo {
        value: 6,
        zh: "常亮",
        en: "Light",
    },
    EffectInfo {
        value: 7,
        zh: "渐暗",
        en: "Slowly Off",
    },
    EffectInfo {
        value: 8,
        zh: "石纹",
        en: "Stone",
    },
    EffectInfo {
        value: 9,
        zh: "激光",
        en: "Laser",
    },
    EffectInfo {
        value: 10,
        zh: "星空",
        en: "Starry",
    },
    EffectInfo {
        value: 11,
        zh: "花绽",
        en: "Flowers Open",
    },
    EffectInfo {
        value: 12,
        zh: "穿梭",
        en: "Traverse",
    },
    EffectInfo {
        value: 13,
        zh: "波浪条",
        en: "Wave Bar",
    },
    EffectInfo {
        value: 14,
        zh: "流星",
        en: "Meteor",
    },
    EffectInfo {
        value: 15,
        zh: "雨滴",
        en: "Rain",
    },
    EffectInfo {
        value: 16,
        zh: "扫描",
        en: "Scan",
    },
    EffectInfo {
        value: 17,
        zh: "触发彩",
        en: "Trigger Colour",
    },
    EffectInfo {
        value: 18,
        zh: "中心扩散",
        en: "Center Spread",
    },
];

pub const BRIGHTNESS_MAX: u8 = 9;
pub const SPEED_MAX: u8 = 4;

pub fn effect_info(value: u8) -> EffectInfo {
    EFFECTS.get(value as usize).copied().unwrap_or(EffectInfo {
        value,
        zh: "未知模式",
        en: "Unknown",
    })
}

pub fn effect_name_zh(value: u8) -> &'static str {
    effect_info(value).zh
}

pub fn effect_name_en(value: u8) -> &'static str {
    effect_info(value).en
}

/// Mint/teal colour name for the hue slider, approximating the design.
pub fn hue_color_name(hue: u8) -> &'static str {
    match hue {
        0..=10 => "珊瑚红",
        11..=32 => "琥珀橙",
        33..=52 => "暖金",
        53..=78 => "嫩绿",
        79..=104 => "翠绿",
        105..=138 => "薄荷青",
        139..=166 => "湖蓝",
        167..=192 => "天青",
        193..=218 => "靛蓝",
        219..=240 => "紫罗兰",
        241..=255 => "玫红",
    }
}

/// Convert QMK 0..=255 hue / saturation to RGB at a given value (0..=255).
pub fn hsv_to_rgb(hue: u8, sat: u8, val: u8) -> (u8, u8, u8) {
    if sat == 0 {
        return (val, val, val);
    }
    let h = (hue as f32 / 255.0 * 360.0).rem_euclid(360.0);
    let s = sat as f32 / 255.0;
    let v = val as f32 / 255.0;
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to_u8(r), to_u8(g), to_u8(b))
}

// ---------------------------------------------------------------------------
// Keycode catalogue
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeycodeEntry {
    pub value: u16,
    pub code: String,
    pub label: String,
    pub keycap: String,
    pub aliases: String,
}

#[derive(Clone, Debug)]
pub struct Catalog {
    pub entries: Vec<KeycodeEntry>,
    index: HashMap<u16, usize>,
    pub protocol_version: u16,
}

fn raw_entries(version: u16) -> Vec<(u16, String, String)> {
    let json = match version {
        11 => include_str!("../codes11.json"),
        12 => include_str!("../codes12.json"),
        _ => include_str!("../codes13.json"),
    };
    serde_json::from_str(json).expect("embedded keycode table is valid")
}

/// Display overrides: (keycap, full label, extra search aliases).
fn label_override(value: u16) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match value {
        0x0000 => ("—", "无 (KC_NO)", "无 清除 none no 空"),
        0x0001 => ("▽", "透明 (KC_TRNS)", "透明 穿透 trns transparent"),
        0x0028 => ("Return", "Return", "回车 确认 enter return"),
        0x0029 => ("Esc", "Esc", "退出 取消 escape"),
        0x002A => ("⌫", "Backspace", "退格 删除 backspace bspc"),
        0x002B => ("Tab", "Tab", "制表 跳格 tab"),
        0x002C => ("—", "Space", "空格 space spc"),
        0x0039 => ("Caps", "Caps Lock", "大写 锁定 caps"),
        0x0033 => (";", ";", "分号 冒号"),
        0x0034 => ("'", "'", "单引号 双引号 引号"),
        0x0035 => ("`", "`", "反引号 波浪号 顿号"),
        0x002D => ("-", "-", "减号 下划线"),
        0x002E => ("=", "=", "等号 加号"),
        0x002F => ("[", "[", "左中括号 左方括号"),
        0x0030 => ("]", "]", "右中括号 右方括号"),
        0x0031 => ("\\", "\\", "反斜杠 竖线"),
        0x0036 => (",", ",", "逗号 左尖括号"),
        0x0037 => (".", ".", "句号 点 右尖括号"),
        0x0038 => ("/", "/", "斜杠 问号"),
        0x0046 => ("Prt", "PrtSc", "截屏 打印屏幕 print screen"),
        0x0049 => ("Ins", "Insert", "插入 insert ins"),
        0x004A => ("Home", "Home", "主页 起始 home"),
        0x004B => ("PgUp", "PgUp", "上一页 页上 page up"),
        0x004C => ("Del", "Delete", "删除 delete del"),
        0x004D => ("End", "End", "结束 end"),
        0x004E => ("PgDn", "PgDn", "下一页 页下 page down"),
        0x004F => ("→", "→", "右 右箭头 右方向 right"),
        0x0050 => ("←", "←", "左 左箭头 左方向 left"),
        0x0051 => ("↓", "↓", "下 下箭头 下方向 down"),
        0x0052 => ("↑", "↑", "上 上箭头 上方向 up"),
        0x00A8 => ("Mute", "静音", "静音 mute"),
        0x00A9 => ("Vol+", "音量 +", "音量加 音量+ 大声 volume up"),
        0x00AA => ("Vol-", "音量 −", "音量减 音量- 小声 volume down"),
        0x00AB => ("Next", "下一曲", "下一曲 下一首 next"),
        0x00AC => ("Prev", "上一曲", "上一曲 上一首 previous prev"),
        0x00AE => ("Play", "播放 / 暂停", "播放 暂停 play pause"),
        0x00BD => ("Bri+", "亮度 +", "亮度加 亮度+ 屏幕亮度"),
        0x00BE => ("Bri-", "亮度 −", "亮度减 亮度- 屏幕亮度"),
        0x00E0 => ("Ctrl", "左 Control", "左ctrl 控制 control ctrl"),
        0x00E1 => ("Shift", "左 Shift", "左shift 换挡 shift"),
        0x00E2 => ("⌥", "左 Option", "左option 左alt 选项 option alt"),
        0x00E3 => ("⌘", "左 Command", "左command 左cmd 左win 命令 command cmd"),
        0x00E4 => ("Ctrl", "右 Control", "右ctrl 控制 control ctrl"),
        0x00E5 => ("Shift", "右 Shift", "右shift 换挡 shift"),
        0x00E6 => ("⌥", "右 Option", "右option 右alt 选项 option alt"),
        0x00E7 => ("⌘", "右 Command", "右command 右cmd 右win 命令 command cmd"),
        0x5221 => ("Fn", "Fn · MO(1)", "fn 层1 按住 功能键"),
        _ => return None,
    })
}

fn layer_entries(out: &mut Vec<(u16, String, String)>) {
    let ops = [
        (0x5200u16, "TO", "切换到层"),
        (0x5220, "MO", "按住进入层"),
        (0x5240, "DF", "默认层设为"),
        (0x5260, "TG", "切换层锁定"),
        (0x5280, "OSL", "单次进入层"),
        (0x52C0, "TT", "点按切换层"),
    ];
    for layer in 0..LAYERS {
        for (base, op, zh) in ops {
            let value = base + layer as u16;
            let label = if value == 0x5221 {
                "Fn · MO(1)".to_string()
            } else {
                format!("{op}({layer})")
            };
            // Marker suffix is picked up as an alias when building the entry.
            out.push((
                value,
                format!("{op}({layer})"),
                format!("{label}\u{1}{zh} {layer}"),
            ));
        }
    }
}

fn custom_entries(version: u16, out: &mut Vec<(u16, String, String)>) {
    let base: u16 = if version >= 12 { 0x7E00 } else { 0x7F00 };
    let custom = [
        ("2.4G 模式", "2.4g 无线 接收器"),
        ("蓝牙 1", "bt1 bluetooth 蓝牙"),
        ("蓝牙 2", "bt2 bluetooth 蓝牙"),
        ("蓝牙 3", "bt3 bluetooth 蓝牙"),
        ("USB 模式", "usb 有线 模式"),
        ("锁定 Win 键", "win lock 锁定"),
        ("Mac / Win 切换", "mac win 系统切换"),
        ("按键扫描延迟", "scan delay 延迟"),
        ("电量显示", "battery 电量"),
        ("键盘休眠", "sleep 休眠"),
        ("Logo 灯模式", "logo led 灯"),
        ("Logo 灯颜色", "logo led 灯 颜色"),
    ];
    for (i, (name, alias)) in custom.iter().enumerate() {
        let value = base + i as u16;
        out.push((
            value,
            format!("MQ80_{i}"),
            format!("{name}\u{1}MQ80 自定义 {alias}"),
        ));
    }
}

impl Catalog {
    fn build(version: u16) -> Self {
        let version = if version >= 13 {
            13
        } else if version == 12 {
            12
        } else {
            11
        };
        let mut raw = raw_entries(version);
        layer_entries(&mut raw);
        custom_entries(version, &mut raw);

        let mut entries: Vec<KeycodeEntry> = Vec::with_capacity(raw.len());
        let mut by_value: HashMap<u16, usize> = HashMap::new();
        for (value, code, label_raw) in raw {
            let (label, marker_aliases) = match label_raw.split_once('\u{1}') {
                Some((l, a)) => (l.to_string(), a.to_string()),
                None => (label_raw, String::new()),
            };
            let (keycap, full, extra) = match label_override(value) {
                Some((k, f, a)) => (k.to_string(), f.to_string(), a.to_string()),
                None => (label.clone(), label.clone(), String::new()),
            };
            let aliases = format!("{marker_aliases} {extra}").trim().to_string();
            let entry = KeycodeEntry {
                value,
                code,
                label: full,
                keycap,
                aliases,
            };
            if let Some(&idx) = by_value.get(&value) {
                // Later entries (overrides, layer/custom) win.
                entries[idx] = entry;
            } else {
                by_value.insert(value, entries.len());
                entries.push(entry);
            }
        }
        Catalog {
            entries,
            index: by_value,
            protocol_version: version,
        }
    }

    pub fn get(&self, value: u16) -> Option<&KeycodeEntry> {
        self.index.get(&value).map(|&i| &self.entries[i])
    }

    /// Full label used in panels, diffs and lists. Unknown codes stay as hex.
    pub fn label(&self, value: u16) -> String {
        match self.get(value) {
            Some(e) => e.label.clone(),
            None => format!("0x{value:04X}"),
        }
    }

    /// Compact label painted on a keycap.
    pub fn keycap(&self, value: u16) -> String {
        match self.get(value) {
            Some(e) => e.keycap.clone(),
            None => format!("0x{value:04X}"),
        }
    }

    /// Primary Chinese alias for display next to a label, if any.
    pub fn alias(&self, value: u16) -> String {
        if let Some((_, _, extra)) = label_override(value) {
            return extra.split_whitespace().next().unwrap_or("").to_string();
        }
        match self.get(value) {
            Some(e) => e
                .aliases
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_string(),
            None => String::new(),
        }
    }

    /// Search by Chinese, English, symbol, keycode name or raw hex value.
    /// Results are ranked: exact label/code/hex first, then substring matches.
    pub fn search(&self, query: &str) -> Vec<&KeycodeEntry> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let raw = parse_raw_keycode(&q);
        let mut scored: Vec<(u8, &KeycodeEntry)> = Vec::new();
        for e in &self.entries {
            let label = e.label.to_lowercase();
            let code = e.code.to_lowercase();
            let hex = format!("0x{:04x}", e.value);
            let hex_short = format!("0x{:x}", e.value);
            let aliases = e.aliases.to_lowercase();
            let score =
                if raw == Some(e.value) || label == q || code == q || hex == q || hex_short == q {
                    0
                } else if label.starts_with(&q) || code.starts_with(&q) || aliases.starts_with(&q) {
                    1
                } else if label.contains(&q)
                    || code.contains(&q)
                    || aliases.contains(&q)
                    || hex.contains(&q)
                    || hex_short.contains(&q)
                {
                    2
                } else {
                    continue;
                };
            scored.push((score, e));
        }
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
        scored.into_iter().map(|(_, e)| e).collect()
    }

    /// Turn a search query such as `0x0055` into a raw keycode, preserving
    /// unknown values instead of dropping them.
    pub fn raw_from_query(&self, query: &str) -> Option<u16> {
        parse_raw_keycode(&query.trim().to_lowercase())
    }
}

fn parse_raw_keycode(q: &str) -> Option<u16> {
    let hex = q.strip_prefix("0x")?;
    if hex.is_empty() || hex.len() > 4 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(hex, 16).ok()
}

static CATALOG_11: OnceLock<Catalog> = OnceLock::new();
static CATALOG_12: OnceLock<Catalog> = OnceLock::new();
static CATALOG_13: OnceLock<Catalog> = OnceLock::new();

pub fn catalog(protocol_version: u16) -> &'static Catalog {
    if protocol_version >= 13 {
        CATALOG_13.get_or_init(|| Catalog::build(13))
    } else if protocol_version == 12 {
        CATALOG_12.get_or_init(|| Catalog::build(12))
    } else {
        CATALOG_11.get_or_init(|| Catalog::build(11))
    }
}

/// Common keycodes shown in the picker's "常用键" section, in design order.
pub const COMMON_KEYS: [u16; 4] = [0x0029, 0x0039, 0x00E0, 0x00E3];

pub const MEDIA_KEYS: [u16; 9] = [
    0x00A8, 0x00A9, 0x00AA, 0x00AE, 0x00AC, 0x00AB, 0x00BD, 0x00BE, 0x0056,
];

pub fn layer_keys() -> Vec<u16> {
    let mut v = Vec::new();
    for layer in 0..LAYERS {
        v.push(0x5220 + layer as u16); // MO
        v.push(0x5200 + layer as u16); // TO
        v.push(0x5260 + layer as u16); // TG
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_has_84_unique_keys_at_caps() {
        let l = layout();
        assert_eq!(l.len(), 84);
        let unique: std::collections::HashSet<_> = l.iter().map(|k| k.id).collect();
        assert_eq!(unique.len(), 84);
        let caps = key_by_id(CAPS_INDEX).unwrap();
        assert_eq!(caps.legend, "Caps Lock");
        assert_eq!(caps.value, 0x0039);
        let esc = key_by_id(ESC_INDEX).unwrap();
        assert_eq!(esc.legend, "Esc");
        let max_x = l.iter().map(|k| k.x + k.w).fold(0.0f32, f32::max);
        assert!((max_x - 16.0).abs() < 0.001);
    }

    #[test]
    fn search_supports_chinese_english_hex_and_symbols() {
        let c = catalog(11);
        assert!(c.search("退出").iter().any(|e| e.value == 0x0029));
        assert!(c.search("Esc").iter().any(|e| e.value == 0x0029));
        assert!(c.search("KC_ESC").iter().any(|e| e.value == 0x0029));
        assert!(c.search("0x29").iter().any(|e| e.value == 0x0029));
        assert!(c.search("0x0029").iter().any(|e| e.value == 0x0029));
        assert!(c.search("回车").iter().any(|e| e.value == 0x0028));
        assert!(c.search("→").iter().any(|e| e.value == 0x004F));
        assert_eq!(c.label(0x0029), "Esc");
        assert_eq!(c.label(0x0039), "Caps Lock");
        assert_eq!(c.label(0x00E0), "左 Control");
        assert_eq!(c.label(0x00E3), "左 Command");
        assert_eq!(c.keycap(0x00E0), "Ctrl");
        assert_eq!(c.keycap(0x5221), "Fn");
        assert_eq!(c.label(0x1234), "0x1234");
    }

    #[test]
    fn raw_unknown_keycode_is_preserved() {
        let c = catalog(11);
        assert_eq!(c.raw_from_query("0x1234"), Some(0x1234));
        assert_eq!(c.raw_from_query("0xZZ"), None);
        assert!(c.search("0x1234").is_empty());
        assert_eq!(c.label(0x1234), "0x1234");
    }

    #[test]
    fn catalog_covers_19_effects_and_layer_codes() {
        assert_eq!(EFFECTS.len(), 19);
        assert_eq!(effect_name_zh(5), "呼吸");
        assert_eq!(effect_name_en(5), "Breathe");
        let c = catalog(11);
        assert_eq!(c.keycap(0x5221), "Fn");
        assert!(c.get(0x5201).is_some());
        assert!(c.get(0x7F00).is_some());
        assert!(catalog(13).get(0x7E00).is_some());
    }

    #[test]
    fn mint_hue_is_teal() {
        let (r, g, b) = hsv_to_rgb(121, 184, 255);
        assert!(g > 200 && g > r && b > r, "hsv(121,184,255) = {r},{g},{b}");
    }
}
