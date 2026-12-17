//! VIA keyboard definition parsing, user import and VID/PID resolution.
//!
//! The layout/keymap/lighting semantics mirror `Sources/MQ80Core/Definition.swift`
//! and `DefinitionStore.swift`, while the bundled library index comes from the
//! existing [`crate::index`] function. The resource directory is supplied by
//! the caller so this module has no hard-coded installation path.

use anyhow::{bail, ensure, Context, Result};
use iqunix_device::{DeviceProfile, VIADevice};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::HashSet,
    fs,
    io::Write as _,
    ops::RangeInclusive,
    path::{Path, PathBuf},
};

const INVALID_DEFINITION_MESSAGE: &str =
    "无法解析这个键盘定义 JSON。请确认它是 VIA 的键盘定义（包含 name / vendorId / productId / matrix / layouts）。";
const MISSING_USB_ID_MESSAGE: &str = "该键盘定义缺少 vendorId 或 productId，无法自动匹配。";
const MISSING_LIBRARY_MESSAGE: &str =
    "没有找到内置 VIA 定义库（VIAKeyboardDefinitions），请检查资源目录是否包含 index.json 和 src/。";

const MQ80_JSON: &str = include_str!("../../../definition/IQUNIX MQ80 KB-USB.json");

// MARK: - Public data model

#[derive(Clone, Debug, PartialEq)]
pub struct KeyPosition {
    /// Matrix index = `row * cols + col`.
    pub id: usize,
    pub row: usize,
    pub col: usize,
    /// In keyboard units.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub color_hex: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LightingOption {
    pub value: i64,
    pub name: String,
}

impl LightingOption {
    pub fn new(value: i64, name: impl Into<String>) -> Self {
        Self {
            value,
            name: name.into(),
        }
    }
}

/// Best-effort description of the lighting controls declared by a keyboard
/// definition. Mirrors the Swift `LightingSpec` exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightingSpec {
    pub channel: i64,
    pub label: String,
    pub has_brightness: bool,
    pub brightness_range: RangeInclusive<i64>,
    pub has_effect: bool,
    pub effects: Vec<LightingOption>,
    pub has_speed: bool,
    pub speed_range: RangeInclusive<i64>,
    pub has_color: bool,
}

impl Default for LightingSpec {
    fn default() -> Self {
        Self::none()
    }
}

impl LightingSpec {
    pub fn none() -> Self {
        Self {
            channel: 0,
            label: String::new(),
            has_brightness: false,
            brightness_range: 0..=255,
            has_effect: false,
            effects: Vec::new(),
            has_speed: false,
            speed_range: 0..=4,
            has_color: false,
        }
    }

    pub fn is_supported(&self) -> bool {
        self.channel > 0
            && (self.has_brightness || self.has_effect || self.has_speed || self.has_color)
    }

    /// Convert into the device-layer lighting capability declaration.
    pub fn to_device_lighting(&self) -> Result<iqunix_device::LightingSpec> {
        if !self.is_supported() {
            return Ok(iqunix_device::LightingSpec::none());
        }
        let channel = u8::try_from(self.channel).context("灯效通道超出设备协议范围")?;
        let brightness_start =
            u8::try_from(*self.brightness_range.start()).context("亮度下限超出范围")?;
        let brightness_end =
            u8::try_from(*self.brightness_range.end()).context("亮度上限超出范围")?;
        let speed_start = u8::try_from(*self.speed_range.start()).context("速度下限超出范围")?;
        let speed_end = u8::try_from(*self.speed_range.end()).context("速度上限超出范围")?;
        let mut effects = Vec::with_capacity(self.effects.len());
        for option in &self.effects {
            let value = u8::try_from(option.value).context("灯效模式编号超出范围")?;
            effects.push(iqunix_device::LightingOption::new(
                value,
                option.name.clone(),
            ));
        }
        Ok(iqunix_device::LightingSpec {
            channel,
            label: if self.label.is_empty() {
                "Lighting".to_string()
            } else {
                self.label.clone()
            },
            has_brightness: self.has_brightness,
            brightness_range: brightness_start..=brightness_end,
            has_effect: self.has_effect,
            effects,
            has_speed: self.has_speed,
            speed_range: speed_start..=speed_end,
            has_color: self.has_color,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefinitionSource {
    #[serde(rename = "builtinMQ80")]
    BuiltinMQ80,
    #[serde(rename = "builtinLibrary")]
    BuiltinLibrary,
    #[serde(rename = "userImported")]
    UserImported,
}

impl DefinitionSource {
    pub fn title(&self) -> &'static str {
        match self {
            Self::BuiltinMQ80 => "内置 MQ80",
            Self::BuiltinLibrary => "内置 VIA 定义库",
            Self::UserImported => "用户导入",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyboardDefinition {
    pub name: String,
    pub vendor_id: String,
    pub product_id: String,
    pub rows: usize,
    pub cols: usize,
    pub keys: Vec<KeyPosition>,
    pub custom_keycode_names: Vec<String>,
    pub custom_keycode_titles: Vec<String>,
    pub lighting: LightingSpec,
    pub layout_option_labels: Vec<String>,
    pub has_encoders: bool,
}

impl KeyboardDefinition {
    pub fn effects(&self) -> &[LightingOption] {
        &self.lighting.effects
    }

    pub fn brightness_range(&self) -> RangeInclusive<i64> {
        self.lighting.brightness_range.clone()
    }

    pub fn speed_range(&self) -> RangeInclusive<i64> {
        self.lighting.speed_range.clone()
    }

    pub fn has_color(&self) -> bool {
        self.lighting.has_color
    }

    pub fn matrix_count(&self) -> usize {
        self.rows.saturating_mul(self.cols)
    }

    pub fn has_layout(&self) -> bool {
        !self.keys.is_empty()
    }

    pub fn matrix_index(&self, row: usize, col: usize) -> Option<usize> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        Some(row * self.cols + col)
    }

    pub fn key_for_matrix_index(&self, index: usize) -> Option<&KeyPosition> {
        self.keys.iter().find(|key| key.id == index)
    }

    pub fn key_at(&self, row: usize, col: usize) -> Option<&KeyPosition> {
        self.key_for_matrix_index(self.matrix_index(row, col)?)
    }

    /// Build the profile consumed by `iqunix_device::VIAController::open`.
    pub fn device_profile(&self) -> Result<DeviceProfile> {
        ensure!(
            (1..=iqunix_device::MAX_ROWS).contains(&self.rows)
                && (1..=iqunix_device::MAX_COLS).contains(&self.cols),
            "矩阵尺寸 {}×{} 无效",
            self.rows,
            self.cols
        );
        let lighting = self.lighting.to_device_lighting()?;
        let profile = DeviceProfile::new(self.rows, self.cols).with_lighting(lighting);
        profile.validate().map_err(anyhow::Error::from)?;
        Ok(profile)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedDefinition {
    pub definition: KeyboardDefinition,
    pub source: DefinitionSource,
    pub detail: String,
}

impl ResolvedDefinition {
    pub fn device_profile(&self) -> Result<DeviceProfile> {
        self.definition.device_profile()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LookupResult {
    Found(Box<ResolvedDefinition>),
    Ambiguous(Vec<ResolvedDefinition>),
    NotFound,
}

// MARK: - Parsing

/// Parse a VIA keyboard definition from JSON text.
pub fn parse_definition(json: &str) -> Result<KeyboardDefinition> {
    parse_definition_bytes(json.as_bytes())
}

/// Parse a VIA keyboard definition from raw bytes (UTF-8, optional BOM).
pub fn parse_definition_bytes(bytes: &[u8]) -> Result<KeyboardDefinition> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let root: Value = serde_json::from_slice(bytes).context(INVALID_DEFINITION_MESSAGE)?;
    parse_definition_value(&root).context(INVALID_DEFINITION_MESSAGE)
}

/// Parse a VIA keyboard definition file.
pub fn parse_definition_file(path: &Path) -> Result<KeyboardDefinition> {
    let bytes = fs::read(path).with_context(|| format!("无法读取定义文件 {}", path.display()))?;
    parse_definition_bytes(&bytes)
}

/// Parse from an already decoded JSON value. Returns `None` only for the same
/// cases as the Swift parser (not an object, or invalid matrix dimensions).
pub fn parse_definition_value(root: &Value) -> Option<KeyboardDefinition> {
    let root = root.as_object()?;

    let name = parse_name(root.get("name")).unwrap_or_else(|| "VIA Keyboard".to_string());
    let vendor_id = parse_usb_id(root.get("vendorId")).unwrap_or_else(|| "0x0000".to_string());
    let product_id = parse_usb_id(root.get("productId")).unwrap_or_else(|| "0x0000".to_string());

    let mut rows: i64 = 6;
    let mut cols: i64 = 16;
    if let Some(matrix) = root.get("matrix").and_then(Value::as_object) {
        if let Some(value) = json_int(matrix.get("rows")) {
            rows = value;
        }
        if let Some(value) = json_int(matrix.get("cols")) {
            cols = value;
        }
    }
    if rows <= 0 || cols <= 0 || rows > 32 || cols > 64 {
        return None;
    }
    let rows = rows as usize;
    let cols = cols as usize;

    let mut keys = Vec::new();
    if let Some(layouts) = root.get("layouts").and_then(Value::as_object) {
        if let Some(keymap_rows) = layouts.get("keymap").and_then(Value::as_array) {
            keys = parse_kle(keymap_rows, rows, cols);
        }
    }

    let mut custom_names = Vec::new();
    let mut custom_titles = Vec::new();
    if let Some(customs) = root.get("customKeycodes").and_then(Value::as_array) {
        if customs.iter().all(Value::is_object) {
            for custom in customs {
                let dict = custom.as_object()?;
                let short = dict.get("shortName").and_then(Value::as_str);
                let full = dict.get("name").and_then(Value::as_str);
                let title = dict.get("title").and_then(Value::as_str);
                custom_names.push(short.or(full).unwrap_or("Custom").to_string());
                custom_titles.push(title.or(full).or(short).unwrap_or("Custom").to_string());
            }
        }
    }

    let mut layout_option_labels = Vec::new();
    if let Some(labels) = root
        .get("layouts")
        .and_then(Value::as_object)
        .and_then(|layouts| layouts.get("labels"))
        .and_then(Value::as_array)
    {
        for label in labels {
            if let Some(text) = label.as_str() {
                layout_option_labels.push(text.to_string());
            } else if let Some(choices) = label.as_array() {
                if choices.iter().all(Value::is_string) {
                    if let Some(first) = choices.first().and_then(Value::as_str) {
                        layout_option_labels.push(first.to_string());
                    }
                }
            }
        }
    }

    let has_encoders = root.contains_key("encoders")
        || root
            .get("customFeatures")
            .and_then(Value::as_array)
            .is_some_and(|features| {
                features
                    .iter()
                    .any(|feature| feature.as_str() == Some("rotary-encoder"))
            });

    let lighting = parse_lighting(root);

    keys.sort_by(|a, b| {
        if (a.y - b.y).abs() > 0.01 {
            a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal)
        } else {
            a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal)
        }
    });

    Some(KeyboardDefinition {
        name,
        vendor_id,
        product_id,
        rows,
        cols,
        keys,
        custom_keycode_names: custom_names,
        custom_keycode_titles: custom_titles,
        lighting,
        layout_option_labels,
        has_encoders,
    })
}

fn parse_name(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Object(dict) => dict
            .get("options")
            .and_then(Value::as_array)
            .and_then(|options| {
                if options.iter().all(Value::is_string) {
                    options.first().and_then(Value::as_str)
                } else {
                    None
                }
            })
            .map(str::to_owned),
        _ => None,
    }
}

fn parse_kle(keymap_rows: &[Value], rows: usize, cols: usize) -> Vec<KeyPosition> {
    let mut keys = Vec::new();
    let mut seen = HashSet::new();
    for (row_index, row_value) in keymap_rows.iter().enumerate() {
        let Some(items) = row_value.as_array() else {
            continue;
        };
        let mut x = 0.0_f64;
        let mut y = row_index as f64;
        let mut width = 1.0_f64;
        let mut height = 1.0_f64;
        let mut color: Option<String> = None;
        let mut decal = false;
        for item in items {
            if let Value::Object(dict) = item {
                x += number_value(dict.get("x")).unwrap_or(0.0);
                y += number_value(dict.get("y")).unwrap_or(0.0);
                if let Some(value) = number_value(dict.get("w")) {
                    width = value;
                }
                if let Some(value) = number_value(dict.get("h")) {
                    height = value;
                }
                if let Some(value) = dict.get("c").and_then(Value::as_str) {
                    color = Some(value.to_string());
                }
                if let Some(value) = dict.get("d").and_then(Value::as_bool) {
                    decal = value;
                }
                continue;
            }
            let Some(label) = item.as_str() else {
                continue;
            };
            if decal {
                x += width;
                width = 1.0;
                height = 1.0;
                decal = false;
                continue;
            }
            // KLE labels look like "row,col" or "row,col\n\n\noption,value".
            // Only the first line carries the matrix position.
            let first_line = label.split('\n').next().unwrap_or(label);
            let mut parts = first_line.split(',');
            let row = parts
                .next()
                .and_then(|part| part.trim().parse::<i64>().ok());
            let col = parts
                .next()
                .and_then(|part| part.trim().parse::<i64>().ok());
            if let (Some(row), Some(col)) = (row, col) {
                if row >= 0 && col >= 0 {
                    let (row, col) = (row as usize, col as usize);
                    if row < rows && col < cols {
                        let matrix_index = row * cols + col;
                        // Layout options can reuse the same matrix position for
                        // alternative key shapes; keep the first (default) one only.
                        if seen.insert(matrix_index) {
                            keys.push(KeyPosition {
                                id: matrix_index,
                                row,
                                col,
                                x,
                                y,
                                width,
                                height,
                                color_hex: color.clone(),
                            });
                        }
                    }
                }
            }
            x += width;
            width = 1.0;
            height = 1.0;
        }
    }
    keys
}

// MARK: - Lighting parsing

fn parse_lighting(root: &Map<String, Value>) -> LightingSpec {
    // 1) V2 top-level `lighting` field (string preset or custom object).
    if let Some(lighting) = root.get("lighting") {
        if let Some(spec) = lighting_spec_from_v2(lighting) {
            if spec.is_supported() {
                return spec;
            }
        }
    }

    // 2) V3 `menus` / V2 `customMenus` with built-in names or explicit commands.
    let mut builder = LightingBuilder::new();
    for key in ["menus", "customMenus"] {
        let Some(menus) = root.get(key).and_then(Value::as_array) else {
            continue;
        };
        for menu in menus {
            match menu {
                Value::String(name) => builder.apply_builtin_preset(name),
                Value::Object(_) => walk_menu(menu, &mut builder),
                _ => {}
            }
        }
    }
    builder.spec()
}

fn lighting_spec_from_v2(value: &Value) -> Option<LightingSpec> {
    let mut preset_name: Option<String> = None;
    let mut effects: Option<Vec<LightingOption>> = None;
    let mut supported: Option<Vec<i64>> = None;
    match value {
        Value::String(name) => preset_name = Some(name.clone()),
        Value::Object(dict) => {
            preset_name = dict
                .get("extends")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let raw_effects = array_of_arrays(dict.get("underglowEffects"))
                .or_else(|| array_of_arrays(dict.get("effects")));
            if let Some(raw) = raw_effects {
                effects = Some(
                    raw.iter()
                        .enumerate()
                        .filter_map(|(index, entry)| {
                            let label = entry.first()?.as_str()?;
                            Some(LightingOption::new(index as i64, label))
                        })
                        .collect(),
                );
            }
            if let Some(raw) = dict
                .get("supportedLightingValues")
                .and_then(Value::as_array)
            {
                supported = Some(
                    raw.iter()
                        .filter_map(|value| json_int(Some(value)))
                        .collect(),
                );
            }
        }
        _ => {}
    }
    let preset = preset_name?;
    let values = supported.unwrap_or_default();
    match preset.as_str() {
        "none" => Some(LightingSpec::none()),
        "qmk_backlight" => Some(LightingSpec {
            channel: 1,
            label: "Backlight".to_string(),
            has_brightness: values.is_empty() || values.contains(&9),
            brightness_range: 0..=255,
            has_effect: values.is_empty() || values.contains(&10),
            effects: effects.unwrap_or_else(|| {
                vec![LightingOption::new(0, "Off"), LightingOption::new(1, "On")]
            }),
            has_speed: false,
            speed_range: 0..=0,
            has_color: false,
        }),
        "qmk_rgblight" | "qmk_backlight_rgblight" => Some(LightingSpec {
            channel: 2,
            label: "RGB Light".to_string(),
            has_brightness: values.is_empty() || values.contains(&128),
            brightness_range: 0..=255,
            has_effect: values.is_empty() || values.contains(&129),
            effects: effects.unwrap_or_else(standard_rgb_light_effects),
            has_speed: values.contains(&130),
            speed_range: 0..=4,
            has_color: values.contains(&131),
        }),
        // wt_* / vendor presets use custom commands; not supported generically.
        _ => Some(LightingSpec::none()),
    }
}

fn walk_menu(node: &Value, builder: &mut LightingBuilder) {
    match node {
        Value::Object(dict) => {
            apply_menu_node(dict, builder);
            for value in dict.values() {
                walk_menu(value, builder);
            }
        }
        Value::Array(values) => {
            for value in values {
                walk_menu(value, builder);
            }
        }
        _ => {}
    }
}

fn apply_menu_node(dict: &Map<String, Value>, builder: &mut LightingBuilder) {
    let Some(content) = dict.get("content").and_then(Value::as_array) else {
        return;
    };
    let Some(identifier) = content.first().and_then(Value::as_str) else {
        return;
    };
    builder.apply_explicit_command(identifier, dict);
}

struct LightingBuilder {
    channel: i64,
    label: String,
    has_brightness: bool,
    brightness_range: RangeInclusive<i64>,
    has_effect: bool,
    effects: Vec<LightingOption>,
    has_speed: bool,
    speed_range: RangeInclusive<i64>,
    has_color: bool,
}

impl LightingBuilder {
    fn new() -> Self {
        Self {
            channel: 0,
            label: String::new(),
            has_brightness: false,
            brightness_range: 0..=255,
            has_effect: false,
            effects: Vec::new(),
            has_speed: false,
            speed_range: 0..=4,
            has_color: false,
        }
    }

    fn spec(&self) -> LightingSpec {
        if self.channel <= 0 {
            return LightingSpec::none();
        }
        LightingSpec {
            channel: self.channel,
            label: if self.label.is_empty() {
                "Lighting".to_string()
            } else {
                self.label.clone()
            },
            has_brightness: self.has_brightness,
            brightness_range: self.brightness_range.clone(),
            has_effect: self.has_effect,
            effects: self.effects.clone(),
            has_speed: self.has_speed,
            speed_range: self.speed_range.clone(),
            has_color: self.has_color,
        }
    }

    fn upgrade_channel(&mut self, new_channel: i64, label: &str) {
        if new_channel >= self.channel {
            self.channel = new_channel;
            self.label = label.to_string();
        }
    }

    fn apply_builtin_preset(&mut self, name: &str) {
        match name {
            "qmk_rgb_matrix" => {
                self.upgrade_channel(3, "RGB Matrix");
                self.has_brightness = true;
                self.brightness_range = 0..=255;
                self.has_speed = true;
                self.speed_range = 0..=4;
                self.has_color = true;
                // Built-in menu doesn't expose a portable effect table here;
                // brightness/speed/color remain editable without touching effect.
                self.has_effect = false;
                self.effects = Vec::new();
            }
            "qmk_rgblight" => {
                self.upgrade_channel(2, "RGB Light");
                self.has_brightness = true;
                self.brightness_range = 0..=255;
                self.has_effect = true;
                self.effects = standard_rgb_light_effects();
                self.has_speed = true;
                self.speed_range = 0..=4;
                self.has_color = true;
            }
            "qmk_backlight" => {
                self.upgrade_channel(1, "Backlight");
                self.has_brightness = true;
                self.brightness_range = 0..=255;
                self.has_effect = true;
                self.effects = vec![LightingOption::new(0, "Off"), LightingOption::new(1, "On")];
            }
            "qmk_backlight_rgblight" => {
                self.upgrade_channel(2, "RGB Light");
                self.has_brightness = true;
                self.brightness_range = 0..=255;
                self.has_effect = true;
                self.effects = standard_rgb_light_effects();
                self.has_speed = true;
                self.speed_range = 0..=4;
                self.has_color = true;
            }
            _ => {}
        }
    }

    fn apply_explicit_command(&mut self, identifier: &str, dict: &Map<String, Value>) {
        let prefixes: [(&str, i64, &str); 3] = [
            ("id_qmk_rgb_matrix_", 3, "RGB Matrix"),
            ("id_qmk_rgblight_", 2, "RGB Light"),
            ("id_qmk_backlight_", 1, "Backlight"),
        ];
        let Some((prefix, channel, label)) = prefixes
            .iter()
            .find(|(prefix, _, _)| identifier.starts_with(prefix))
        else {
            return;
        };
        self.upgrade_channel(*channel, label);
        let suffix = &identifier[prefix.len()..];
        match suffix {
            "brightness" => {
                self.has_brightness = true;
                if let Some(range) = range_from_options(dict.get("options")) {
                    self.brightness_range = range;
                }
            }
            "effect" => {
                self.has_effect = true;
                if let Some(options) = array_of_arrays(dict.get("options")) {
                    self.effects = options
                        .iter()
                        .filter_map(|entry| {
                            if entry.len() < 2 {
                                return None;
                            }
                            let name = entry[0].as_str()?;
                            let value = json_int(entry.get(1))?;
                            let cleaned = name.replace("_MODE", "");
                            Some(LightingOption::new(value, swift_capitalized(&cleaned)))
                        })
                        .collect();
                }
            }
            "effect_speed" => {
                self.has_speed = true;
                if let Some(range) = range_from_options(dict.get("options")) {
                    self.speed_range = range;
                }
            }
            "color" => {
                self.has_color = true;
            }
            _ => {}
        }
    }
}

fn range_from_options(value: Option<&Value>) -> Option<RangeInclusive<i64>> {
    let values = value?.as_array()?;
    if values.len() < 2 {
        return None;
    }
    let low = json_int(values.first())?;
    let high = json_int(values.get(1))?;
    Some(low..=low.max(high))
}

fn swift_capitalized(text: &str) -> String {
    // Foundation's `capitalized` upper-cases the first letter of each word and
    // lower-cases the rest. Non-alphanumeric separators (including `_`, `-`
    // and `.`) remain in place and start a new word.
    let mut result = String::with_capacity(text.len());
    let mut first_in_word = true;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            if first_in_word {
                for upper in ch.to_uppercase() {
                    result.push(upper);
                }
                first_in_word = false;
            } else {
                for lower in ch.to_lowercase() {
                    result.push(lower);
                }
            }
        } else {
            result.push(ch);
            first_in_word = true;
        }
    }
    result
}

fn standard_rgb_light_effects() -> Vec<LightingOption> {
    const NAMES: [&str; 37] = [
        "All Off",
        "Solid Color",
        "Breathing 1",
        "Breathing 2",
        "Breathing 3",
        "Breathing 4",
        "Rainbow Mood 1",
        "Rainbow Mood 2",
        "Rainbow Mood 3",
        "Rainbow Swirl 1",
        "Rainbow Swirl 2",
        "Rainbow Swirl 3",
        "Rainbow Swirl 4",
        "Rainbow Swirl 5",
        "Rainbow Swirl 6",
        "Snake 1",
        "Snake 2",
        "Snake 3",
        "Snake 4",
        "Snake 5",
        "Snake 6",
        "Knight 1",
        "Knight 2",
        "Knight 3",
        "Christmas",
        "Gradient 1",
        "Gradient 2",
        "Gradient 3",
        "Gradient 4",
        "Gradient 5",
        "Gradient 6",
        "Gradient 7",
        "Gradient 8",
        "Gradient 9",
        "Gradient 10",
        "RGB Test",
        "Alternating",
    ];
    NAMES
        .iter()
        .enumerate()
        .map(|(index, name)| LightingOption::new(index as i64, *name))
        .collect()
}

// MARK: - Value helpers

fn number_value(value: Option<&Value>) -> Option<f64> {
    value?.as_f64()
}

fn json_int(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(int) = value.as_i64() {
        Some(int)
    } else if let Some(uint) = value.as_u64() {
        i64::try_from(uint).ok()
    } else {
        let float = value.as_f64()?;
        if float.is_finite() {
            Some(float.trunc() as i64)
        } else {
            None
        }
    }
}

fn array_of_arrays(value: Option<&Value>) -> Option<Vec<&Vec<Value>>> {
    let array = value?.as_array()?;
    let mut result = Vec::with_capacity(array.len());
    for item in array {
        result.push(item.as_array()?);
    }
    Some(result)
}

fn parse_usb_id(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => {
            let text = text.trim();
            let digits = text
                .strip_prefix("0x")
                .or_else(|| text.strip_prefix("0X"))
                .unwrap_or(text);
            parse_hex_u16_digits(digits).map(hex16)
        }
        Value::Number(number) => {
            let raw = if let Some(uint) = number.as_u64() {
                u16::try_from(uint).ok()?
            } else if let Some(int) = number.as_i64() {
                u16::try_from(int).ok()?
            } else {
                // Reject fractional/float JSON numbers instead of truncating.
                return None;
            };
            Some(hex16(raw))
        }
        _ => None,
    }
}

fn parse_hex_u16_digits(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(text, 16).ok()
}

fn parse_hex_u16(text: &str) -> Option<u16> {
    let text = text.trim();
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    parse_hex_u16_digits(digits)
}

fn normalize_hex16(value: &str) -> Option<u16> {
    parse_hex_u16(value)
}

fn hex16(value: u16) -> String {
    format!("0x{:04X}", value)
}

// MARK: - Built-in MQ80 and store

/// The built-in IQUNIX MQ80 definition, vendored from the official VIA JSON.
pub fn mq80_definition() -> &'static KeyboardDefinition {
    static MQ80: std::sync::OnceLock<KeyboardDefinition> = std::sync::OnceLock::new();
    MQ80.get_or_init(|| parse_definition(MQ80_JSON).expect("embedded MQ80 definition must parse"))
}

pub fn mq80_resolved() -> ResolvedDefinition {
    ResolvedDefinition {
        definition: mq80_definition().clone(),
        source: DefinitionSource::BuiltinMQ80,
        detail: "IQUNIX MQ80 KB-USB.json".to_string(),
    }
}

/// Default user-import directory. `IQUNIX_DRIVE_USER_DEFINITIONS` overrides it
/// (useful for isolated CLI/tests); otherwise it matches the Swift app path.
pub fn default_user_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("IQUNIX_DRIVE_USER_DEFINITIONS") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Library/Application Support/IQUNIX-DRIVE/Definitions")
}

/// Resolve a caller-supplied resource directory to the folder containing
/// `index.json` and `src/`. Accepts either `.../VIAKeyboardDefinitions` or a
/// parent `Resources` directory.
pub fn resolve_resource_root(resources: &Path) -> PathBuf {
    let candidates = [
        resources.to_path_buf(),
        resources.join("VIAKeyboardDefinitions"),
        resources.join("Resources/VIAKeyboardDefinitions"),
    ];
    for candidate in &candidates {
        if candidate.join("index.json").is_file() && candidate.join("src").is_dir() {
            return candidate.clone();
        }
    }
    resources.to_path_buf()
}

#[derive(Clone, Debug)]
pub struct DefinitionStore {
    pub resources: PathBuf,
    pub user_dir: PathBuf,
}

impl DefinitionStore {
    pub fn new(resources: impl Into<PathBuf>, user_dir: impl Into<PathBuf>) -> Self {
        Self {
            resources: resources.into(),
            user_dir: user_dir.into(),
        }
    }

    pub fn with_default_user_dir(resources: impl Into<PathBuf>) -> Self {
        Self::new(resources, default_user_dir())
    }

    pub fn user_definition_paths(&self) -> Vec<PathBuf> {
        let Ok(read_dir) = fs::read_dir(&self.user_dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = read_dir
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                let hidden = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('.'));
                !hidden
                    && path.is_file()
                    && path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            })
            .collect();
        paths.sort();
        paths
    }

    pub fn user_entries(&self) -> Vec<ResolvedDefinition> {
        self.user_definition_paths()
            .into_iter()
            .filter_map(|path| {
                let bytes = fs::read(&path).ok()?;
                let definition = parse_definition_bytes(&bytes).ok()?;
                // Invalid/missing IDs parse to 0x0000; never expose them as
                // matchable definitions even if the file was placed manually.
                if definition.vendor_id == "0x0000" || definition.product_id == "0x0000" {
                    return None;
                }
                let detail = path.file_name()?.to_string_lossy().into_owned();
                Some(ResolvedDefinition {
                    definition,
                    source: DefinitionSource::UserImported,
                    detail,
                })
            })
            .collect()
    }

    fn user_matches(&self, vendor_id: u16, product_id: u16) -> Vec<ResolvedDefinition> {
        let vendor = hex16(vendor_id);
        let product = hex16(product_id);
        self.user_entries()
            .into_iter()
            .filter(|entry| {
                entry.definition.vendor_id.eq_ignore_ascii_case(&vendor)
                    && entry.definition.product_id.eq_ignore_ascii_case(&product)
            })
            .collect()
    }

    fn library_matches(&self, vendor_id: u16, product_id: u16) -> Result<Vec<ResolvedDefinition>> {
        let root = resolve_resource_root(&self.resources);
        let entries = crate::index();
        let mut matches = Vec::new();
        for entry in entries {
            let Some(entry_vendor) = entry
                .get("vendorId")
                .and_then(Value::as_str)
                .and_then(normalize_hex16)
            else {
                continue;
            };
            let Some(entry_product) = entry
                .get("productId")
                .and_then(Value::as_str)
                .and_then(normalize_hex16)
            else {
                continue;
            };
            if entry_vendor != vendor_id || entry_product != product_id {
                continue;
            }
            let file = entry.get("file").and_then(Value::as_str).unwrap_or("");
            let id = entry
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(file)
                .to_string();
            let path = root.join(file);
            let bytes =
                fs::read(&path).with_context(|| format!("无法读取定义文件 {}", path.display()))?;
            let definition = parse_definition_bytes(&bytes)
                .with_context(|| format!("无法解析定义文件 {file}"))?;
            matches.push(ResolvedDefinition {
                definition,
                source: DefinitionSource::BuiltinLibrary,
                detail: id,
            });
        }
        Ok(matches)
    }

    /// Return every matching definition across all sources, ordered by priority
    /// (user, MQ80, built-in library). Useful for an ambiguity picker.
    pub fn candidates(&self, vendor_id: u16, product_id: u16) -> Result<Vec<ResolvedDefinition>> {
        let mut result = self.user_matches(vendor_id, product_id);
        if vendor_id == iqunix_device::MQ80_VENDOR_ID
            && product_id == iqunix_device::MQ80_PRODUCT_ID
        {
            result.push(mq80_resolved());
        }
        result.extend(self.library_matches(vendor_id, product_id)?);
        Ok(result)
    }

    /// Lookup without turning ambiguity into an error.
    pub fn lookup(&self, vendor_id: u16, product_id: u16) -> Result<LookupResult> {
        let mut users = self.user_matches(vendor_id, product_id);
        if users.len() == 1 {
            return Ok(LookupResult::Found(Box::new(users.remove(0))));
        }
        if users.len() > 1 {
            return Ok(LookupResult::Ambiguous(users));
        }
        if vendor_id == iqunix_device::MQ80_VENDOR_ID
            && product_id == iqunix_device::MQ80_PRODUCT_ID
        {
            return Ok(LookupResult::Found(Box::new(mq80_resolved())));
        }
        let mut library = self.library_matches(vendor_id, product_id)?;
        match library.len() {
            0 => Ok(LookupResult::NotFound),
            1 => Ok(LookupResult::Found(Box::new(library.remove(0)))),
            _ => Ok(LookupResult::Ambiguous(library)),
        }
    }

    /// Resolve a definition using user > MQ80 > library priority. Multiple
    /// matches in the selected tier are reported as an error listing choices.
    pub fn resolve(&self, vendor_id: u16, product_id: u16) -> Result<Option<ResolvedDefinition>> {
        match self.lookup(vendor_id, product_id)? {
            LookupResult::Found(found) => Ok(Some(*found)),
            LookupResult::NotFound => Ok(None),
            LookupResult::Ambiguous(candidates) => {
                let choices = candidates
                    .iter()
                    .map(|candidate| {
                        format!(
                            "{}（{}：{}）",
                            candidate.definition.name,
                            candidate.source.title(),
                            candidate.detail
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("；");
                bail!(
                    "发现 {} 个匹配 {}:{} 的定义，请选择或清理重复定义：{}",
                    candidates.len(),
                    hex16(vendor_id),
                    hex16(product_id),
                    choices
                )
            }
        }
    }

    pub fn resolve_for_device(&self, device: &VIADevice) -> Result<Option<ResolvedDefinition>> {
        self.resolve(device.vendor_id, device.product_id)
    }

    /// Parse, validate and atomically store a user definition under the user
    /// definitions directory. Returns the parsed definition.
    pub fn import_definition(&self, path: &Path) -> Result<KeyboardDefinition> {
        let bytes =
            fs::read(path).with_context(|| format!("无法读取定义文件 {}", path.display()))?;
        let definition = parse_definition_bytes(&bytes)?;
        ensure!(
            definition.vendor_id != "0x0000" && definition.product_id != "0x0000",
            MISSING_USB_ID_MESSAGE
        );
        self.store_user_definition(&definition, &bytes)?;
        Ok(definition)
    }

    /// Store already validated raw definition bytes in the user directory.
    pub fn store_user_definition(
        &self,
        definition: &KeyboardDefinition,
        bytes: &[u8],
    ) -> Result<PathBuf> {
        ensure!(
            definition.vendor_id != "0x0000" && definition.product_id != "0x0000",
            MISSING_USB_ID_MESSAGE
        );
        fs::create_dir_all(&self.user_dir)
            .with_context(|| format!("无法创建用户定义目录 {}", self.user_dir.display()))?;
        let safe_name: String = definition
            .name
            .chars()
            .map(|ch| match ch {
                '/' | '\\' | ':' => '-',
                ' ' => '_',
                ch if ch.is_control() => '_',
                ch => ch,
            })
            .collect();
        let safe_name = if safe_name.is_empty() {
            "keyboard"
        } else {
            &safe_name
        };
        let filename = format!(
            "{}_{}_{}.json",
            definition.vendor_id, definition.product_id, safe_name
        );
        let destination = self.user_dir.join(filename);
        let mut temp =
            tempfile::NamedTempFile::new_in(&self.user_dir).context("无法创建临时定义文件")?;
        temp.write_all(bytes).context("无法写入临时定义文件")?;
        temp.as_file().sync_all().context("无法同步临时定义文件")?;
        temp.persist(&destination)
            .map_err(|error| error.error)
            .with_context(|| format!("无法保存定义文件 {}", destination.display()))?;
        Ok(destination)
    }

    /// Check every entry of the bundled index against the supplied resources.
    pub fn check(&self) -> Result<LibraryReport> {
        check_library(&self.resources)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryFailure {
    pub file: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LibraryReport {
    pub total: usize,
    pub parsed: usize,
    pub failed: Vec<LibraryFailure>,
    pub no_layout: Vec<String>,
    pub total_keys: usize,
    pub lighting_supported: usize,
    pub encoders: usize,
}

impl LibraryReport {
    pub fn summary_line(&self) -> String {
        format!(
            "内置定义总数: {}  解析成功: {}  失败: {}  无布局: {}",
            self.total,
            self.parsed,
            self.failed.len(),
            self.no_layout.len()
        )
    }
}

/// Parse and validate every definition listed by [`crate::index`] using files
/// from `resources`.
pub fn check_library(resources: &Path) -> Result<LibraryReport> {
    let root = resolve_resource_root(resources);
    ensure!(
        root.is_dir() && root.join("index.json").is_file() && root.join("src").is_dir(),
        "{MISSING_LIBRARY_MESSAGE}"
    );
    let entries = crate::index();
    let mut report = LibraryReport {
        total: entries.len(),
        ..LibraryReport::default()
    };
    for entry in entries {
        let Some(file) = entry.get("file").and_then(Value::as_str) else {
            report.failed.push(LibraryFailure {
                file: "<missing file field>".to_string(),
                error: "索引条目缺少 file 字段".to_string(),
            });
            continue;
        };
        let path = root.join(file);
        let result = fs::read(&path)
            .with_context(|| format!("无法读取定义文件 {}", path.display()))
            .and_then(|bytes| parse_definition_bytes(&bytes));
        match result {
            Ok(definition) => {
                report.parsed += 1;
                report.total_keys += definition.keys.len();
                if definition.keys.is_empty() {
                    report.no_layout.push(file.to_string());
                }
                if definition.lighting.is_supported() {
                    report.lighting_supported += 1;
                }
                if definition.has_encoders {
                    report.encoders += 1;
                }
            }
            Err(error) => report.failed.push(LibraryFailure {
                file: file.to_string(),
                error: error.to_string(),
            }),
        }
    }
    Ok(report)
}

// MARK: - CLI

/// CLI entry point for definition subcommands. `args[0]` is the subcommand:
/// `import-definition FILE`, `check-definitions`, or `lookup-definition VID PID`.
pub fn cli(args: &[&str], resources: &Path) -> Result<()> {
    let Some(command) = args.first().copied() else {
        bail!("缺少子命令：import-definition FILE | check-definitions | lookup-definition VID PID");
    };
    match command {
        "import-definition" => {
            let Some(file) = args.iter().skip(1).find(|arg| !arg.starts_with("--")) else {
                bail!("用法: iqunixctl import-definition <VIA键盘定义.json>");
            };
            let store = DefinitionStore::with_default_user_dir(resources);
            let path = expand_tilde(file);
            let definition = store.import_definition(&path)?;
            println!(
                "已导入键盘定义：{}（VID {} / PID {}）",
                definition.name, definition.vendor_id, definition.product_id
            );
            println!("定义目录：{}", store.user_dir.display());
            Ok(())
        }
        "check-definitions" => {
            let report = check_library(resources)?;
            println!("内置定义总数: {}", report.total);
            println!(
                "解析成功: {}   失败: {}   无布局: {}",
                report.parsed,
                report.failed.len(),
                report.no_layout.len()
            );
            for failure in report.failed.iter().take(10) {
                println!("  失败: {} ({})", failure.file, failure.error);
            }
            for file in report.no_layout.iter().take(10) {
                println!("  无布局: {file}");
            }
            println!(
                "键位总数: {}   可用灯效: {}   带旋钮: {}",
                report.total_keys, report.lighting_supported, report.encoders
            );
            Ok(())
        }
        "lookup-definition" => {
            let (Some(vendor), Some(product)) = (args.get(1), args.get(2)) else {
                bail!("用法: iqunixctl lookup-definition <vid> <pid>（例如 320F 5055）");
            };
            let (Some(vendor_id), Some(product_id)) =
                (parse_hex_u16(vendor), parse_hex_u16(product))
            else {
                bail!("用法: iqunixctl lookup-definition <vid> <pid>（例如 320F 5055）");
            };
            let store = DefinitionStore::with_default_user_dir(resources);
            match store.lookup(vendor_id, product_id)? {
                LookupResult::NotFound => {
                    println!("没有匹配的定义");
                    Ok(())
                }
                LookupResult::Found(resolved) => {
                    print_resolved(&resolved);
                    Ok(())
                }
                LookupResult::Ambiguous(candidates) => {
                    println!("发现 {} 个匹配定义:", candidates.len());
                    for candidate in &candidates {
                        println!(
                            "  - {}（{}：{}）",
                            candidate.definition.name,
                            candidate.source.title(),
                            candidate.detail
                        );
                    }
                    bail!("存在多个匹配定义，请选择或清理重复定义");
                }
            }
        }
        other => bail!(
            "未知子命令 {other}（支持 import-definition、check-definitions、lookup-definition）"
        ),
    }
}

fn print_resolved(resolved: &ResolvedDefinition) {
    let definition = &resolved.definition;
    println!("匹配定义: {}", definition.name);
    println!("来源: {}  {}", resolved.source.title(), resolved.detail);
    println!(
        "VID/PID: {} / {}",
        definition.vendor_id, definition.product_id
    );
    println!(
        "矩阵: {} × {}   键位: {}",
        definition.rows,
        definition.cols,
        definition.keys.len()
    );
    if definition.lighting.is_supported() {
        println!(
            "灯效: {} · CH{}",
            definition.lighting.label, definition.lighting.channel
        );
    } else {
        println!("灯效: 未声明");
    }
    println!("自定义键: {} 个", definition.custom_keycode_names.len());
}

fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

// MARK: - Tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn resources() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Resources/VIAKeyboardDefinitions")
    }

    fn temp_store() -> (tempfile::TempDir, DefinitionStore) {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user");
        let store = DefinitionStore::new(resources(), user);
        (dir, store)
    }

    #[test]
    fn parses_mq80_embedded_definition() {
        let def = mq80_definition();
        assert_eq!(def.name, "IQUNIX MQ80 KB");
        assert_eq!(def.vendor_id, "0x320F");
        assert_eq!(def.product_id, "0x5055");
        assert_eq!((def.rows, def.cols), (8, 16));
        assert_eq!(def.keys.len(), 84);
        assert_eq!(
            def.keys.iter().map(|k| k.id).collect::<HashSet<_>>().len(),
            84
        );
        assert_eq!(def.custom_keycode_names.len(), 12);
        assert_eq!(def.custom_keycode_names[0], "2.4G MODE");
        assert_eq!(def.custom_keycode_names[1], "BT 1");
        assert_eq!(
            def.custom_keycode_titles[1],
            "Bluetooth working connection 1"
        );
        assert!(!def.has_encoders);
        let lighting = &def.lighting;
        assert!(lighting.is_supported());
        assert_eq!(lighting.channel, 3);
        assert_eq!(lighting.label, "RGB Matrix");
        assert!(lighting.has_brightness);
        assert_eq!(lighting.brightness_range, 0..=9);
        assert!(lighting.has_effect);
        assert_eq!(lighting.effects.len(), 19);
        assert_eq!(lighting.effects[0], LightingOption::new(0, "Off"));
        assert_eq!(lighting.effects[1], LightingOption::new(1, "Wave"));
        assert_eq!(lighting.effects[2], LightingOption::new(2, "Colour_Cloud"));
        assert_eq!(lighting.effects[18].value, 18);
        assert!(lighting.has_speed);
        assert_eq!(lighting.speed_range, 0..=4);
        assert!(lighting.has_color);
    }

    #[test]
    fn parses_kle_positions_sizes_colors_and_decals() {
        let json = r##"{
            "name": "Test",
            "vendorId": "1234",
            "productId": 4660,
            "matrix": {"rows": 2, "cols": 4},
            "layouts": {
                "labels": ["Top", ["Bottom", "Alt"], 5],
                "keymap": [
                    [
                        {"c": "#111111"},
                        "0,0",
                        {"x": 0.5, "w": 2, "h": 1.5, "c": "#222222"},
                        "0,1\n\n\n0,0",
                        {"w": 1, "d": true},
                        "0,2",
                        "0,3",
                        "9,9",
                        "bad"
                    ],
                    [
                        {"y": 0.25},
                        "1,0",
                        "1,1\n\n\n0,1",
                        "1,1"
                    ]
                ]
            },
            "customKeycodes": [
                {"name": "Full", "shortName": "Short", "title": "Title"},
                {"name": "OnlyFull"}
            ],
            "customFeatures": ["rotary-encoder"]
        }"##;
        let def = parse_definition(json).unwrap();
        assert_eq!(def.vendor_id, "0x1234");
        assert_eq!(def.product_id, "0x1234");
        assert_eq!((def.rows, def.cols), (2, 4));
        assert_eq!(def.layout_option_labels, vec!["Top", "Bottom"]);
        assert_eq!(def.custom_keycode_names, vec!["Short", "OnlyFull"]);
        assert_eq!(def.custom_keycode_titles, vec!["Title", "OnlyFull"]);
        assert!(def.has_encoders);
        // 0,0; 0,1; 0,3; 1,0; 1,1 (0,2 is skipped as a decal and decal advances x)
        assert_eq!(def.keys.len(), 5);
        let key = def.key_at(0, 0).unwrap();
        assert_eq!((key.x, key.y, key.width, key.height), (0.0, 0.0, 1.0, 1.0));
        assert_eq!(key.color_hex.as_deref(), Some("#111111"));
        let wide = def.key_at(0, 1).unwrap();
        assert_eq!((wide.x, wide.y), (1.5, 0.0));
        assert_eq!((wide.width, wide.height), (2.0, 1.5));
        assert_eq!(wide.color_hex.as_deref(), Some("#222222"));
        let after_decal = def.key_at(0, 3).unwrap();
        assert_eq!(after_decal.x, 4.5);
        assert_eq!(after_decal.width, 1.0);
        let second_row = def.key_at(1, 1).unwrap();
        assert_eq!(second_row.y, 1.25);
        assert_eq!(second_row.x, 1.0);
        // First occurrence wins for duplicate matrix positions and sorted by y/x.
        assert_eq!(def.keys.iter().filter(|k| k.id == 4 + 1).count(), 1);
        assert_eq!(def.keys[0].id, 0);
        assert_eq!(def.matrix_index(1, 3), Some(7));
        assert_eq!(def.matrix_index(2, 0), None);
        assert_eq!(def.key_for_matrix_index(7).map(|k| k.id), None);
        assert_eq!(def.key_for_matrix_index(5).unwrap().col, 1);
        assert_eq!(def.matrix_count(), 8);
    }

    #[test]
    fn normalizes_usb_ids_and_rejects_invalid_matrix() {
        let cases = [
            ("\"0xa455\"", "0xA455"),
            ("\"414B\"", "0x414B"),
            ("\"0X1012\"", "0x1012"),
            ("\" 0x4155 \"", "0x4155"),
            ("16715", "0x414B"),
        ];
        for (raw, expected) in cases {
            let json = format!(
                r#"{{"name":"X","vendorId":{},"productId":"0x0001","matrix":{{"rows":1,"cols":1}}}}"#,
                raw
            );
            let def = parse_definition(&json).unwrap();
            assert_eq!(def.vendor_id, expected, "raw {raw}");
        }
        let bad = parse_definition(r#"{"matrix":{"rows":0,"cols":2}}"#);
        assert!(bad.is_err());
        let bad = parse_definition(r#"{"matrix":{"rows":33,"cols":2}}"#);
        assert!(bad.is_err());
        let bad = parse_definition(r#"{"matrix":{"rows":2,"cols":65}}"#);
        assert!(bad.is_err());
        // Swift defaults: missing matrix is 6x16, missing IDs are 0x0000.
        let def = parse_definition(r#"{"name":{"options":["Named Object","Other"]}}"#).unwrap();
        assert_eq!(def.name, "Named Object");
        assert_eq!((def.rows, def.cols), (6, 16));
        assert_eq!(def.vendor_id, "0x0000");
        assert_eq!(def.product_id, "0x0000");
        assert!(parse_definition("[]").is_err());
    }

    #[test]
    fn parses_v2_lighting_presets_and_ranges() {
        let base = |lighting: &str| {
            let json = format!(
                r#"{{"name":"L","vendorId":"0x1","productId":"0x2","matrix":{{"rows":1,"cols":1}},"lighting":{lighting}}}"#
            );
            parse_definition(&json).unwrap().lighting
        };

        assert!(!base("\"none\"").is_supported());

        let backlight = base("\"qmk_backlight\"");
        assert!(backlight.is_supported());
        assert_eq!(backlight.channel, 1);
        assert!(backlight.has_brightness && backlight.has_effect);
        assert_eq!(backlight.effects.len(), 2);
        assert_eq!(backlight.speed_range, 0..=0);

        let backlight_limited =
            base(r#"{"extends":"qmk_backlight","supportedLightingValues":[9]}"#);
        assert!(backlight_limited.has_brightness);
        assert!(!backlight_limited.has_effect);

        let rgb = base(r#"{"extends":"qmk_rgblight","supportedLightingValues":[128,129,130,131]}"#);
        assert!(rgb.is_supported());
        assert_eq!(rgb.channel, 2);
        assert_eq!(rgb.label, "RGB Light");
        assert!(rgb.has_brightness && rgb.has_effect && rgb.has_speed && rgb.has_color);
        assert_eq!(rgb.effects.len(), 37);
        assert_eq!(rgb.effects[36], LightingOption::new(36, "Alternating"));

        let rgb_custom = base(
            r#"{"extends":"qmk_rgblight","underglowEffects":[["First",9],["Broken"],[3,"x"],["Second",4]]}"#,
        );
        assert_eq!(
            rgb_custom.effects,
            vec![
                LightingOption::new(0, "First"),
                LightingOption::new(1, "Broken"),
                LightingOption::new(3, "Second")
            ]
        );
        // When no supported values are listed, V2 rgblight enables speed/color only
        // if values contains them: Swift default [] -> false for speed/color.
        assert!(!rgb_custom.has_speed);
        assert!(!rgb_custom.has_color);

        let wt = base("\"wt_rgb_backlight\"");
        assert!(!wt.is_supported());
        assert_eq!(wt.channel, 0);
    }

    #[test]
    fn parses_menu_lighting_builtin_and_explicit_commands() {
        let json = r#"{
            "name":"Menu","vendorId":"0x1","productId":"0x2","matrix":{"rows":1,"cols":1},
            "menus":[
                "qmk_backlight",
                {
                    "label":"Lighting",
                    "content":[
                        {"label":"Brightness","type":"range","options":[0,255],
                         "content":["id_qmk_rgb_matrix_brightness",3,1]},
                        {"label":"Effect","type":"dropdown","options":[["WAVE_MODE",1],["SOLID_MODE",2]],
                         "content":["id_qmk_rgb_matrix_effect",3,2]},
                        {"label":"Speed","type":"range","options":[4,0],
                         "content":["id_qmk_rgb_matrix_effect_speed",3,3]},
                        {"label":"Color","type":"color","content":["id_qmk_rgb_matrix_color",3,4]}
                    ]
                }
            ]
        }"#;
        let lighting = parse_definition(json).unwrap().lighting;
        assert!(lighting.is_supported());
        assert_eq!(lighting.channel, 3);
        assert_eq!(lighting.label, "RGB Matrix");
        assert!(lighting.has_brightness);
        assert_eq!(lighting.brightness_range, 0..=255);
        assert!(lighting.has_effect);
        assert_eq!(
            lighting.effects,
            vec![
                LightingOption::new(1, "Wave"),
                LightingOption::new(2, "Solid")
            ]
        );
        assert!(lighting.has_speed);
        assert_eq!(lighting.speed_range, 4..=4);
        assert!(lighting.has_color);

        let builtin = parse_definition(
            r#"{"name":"M","vendorId":"0x1","productId":"0x2","matrix":{"rows":1,"cols":1},
                "customMenus":["qmk_rgb_matrix"]}"#,
        )
        .unwrap()
        .lighting;
        assert_eq!(builtin.channel, 3);
        assert!(!builtin.has_effect);
        assert!(builtin.has_brightness && builtin.has_speed && builtin.has_color);
    }

    #[test]
    fn user_import_validation_and_priority_lookup() {
        let (_tmp, store) = temp_store();
        let src_dir = tempfile::tempdir().unwrap();

        // Invalid JSON, bad matrix, missing IDs are rejected without writing.
        for (name, body) in [
            ("broken.json", "not json"),
            ("array.json", "[]"),
            (
                "matrix.json",
                r#"{"name":"Bad","vendorId":"0x1234","productId":"0x5678","matrix":{"rows":0,"cols":1}}"#,
            ),
            (
                "noids.json",
                r#"{"name":"NoIds","matrix":{"rows":1,"cols":1}}"#,
            ),
        ] {
            let path = src_dir.path().join(name);
            fs::write(&path, body).unwrap();
            assert!(store.import_definition(&path).is_err(), "{name}");
        }
        assert!(store.user_entries().is_empty());
        assert!(!store.user_dir.exists());

        // Import a user definition that shadows a library VID/PID.
        let user_json = r#"{
            "name":"My User Def","vendorId":"0x7654","productId":"0x0060",
            "matrix":{"rows":2,"cols":3},
            "layouts":{"keymap":[[{"w":1.5},"0,0","0,1","1,2"]]},
            "lighting":"qmk_backlight"
        }"#;
        let path = src_dir.path().join("user.json");
        fs::write(&path, user_json).unwrap();
        let imported = store.import_definition(&path).unwrap();
        assert_eq!(imported.name, "My User Def");
        assert_eq!(store.user_entries().len(), 1);
        let saved = store.user_dir.join("0x7654_0x0060_My_User_Def.json");
        assert!(saved.is_file());
        assert_eq!(fs::read_to_string(&saved).unwrap(), user_json);

        let resolved = store.resolve(0x7654, 0x0060).unwrap().unwrap();
        assert_eq!(resolved.source, DefinitionSource::UserImported);
        assert_eq!(resolved.detail, "0x7654_0x0060_My_User_Def.json");
        assert_eq!((resolved.definition.rows, resolved.definition.cols), (2, 3));

        // MQ80 built-in wins over the library (there is no MQ80 library entry).
        let mq80 = store.resolve(0x320F, 0x5055).unwrap().unwrap();
        assert_eq!(mq80.source, DefinitionSource::BuiltinMQ80);
        assert_eq!(mq80.definition.device_profile().unwrap().rows, 8);
        assert_eq!(
            mq80.definition.device_profile().unwrap().lighting.channel,
            3
        );

        // A library entry resolves when no user definition exists.
        let library = store.resolve(0x7654, 0x0060).unwrap();
        assert_eq!(library.unwrap().source, DefinitionSource::UserImported);

        let (_tmp2, clean_store) = temp_store();
        let library = clean_store.resolve(0x7654, 0x0060).unwrap().unwrap();
        assert_eq!(library.source, DefinitionSource::BuiltinLibrary);
        assert_eq!(library.detail, "0_sixty/0_sixty");
        assert_eq!(library.definition.name, "0-Sixty by ven0mtr0n");
        assert_eq!((library.definition.rows, library.definition.cols), (5, 12));
        assert!(!library.definition.keys.is_empty());
        let profile = library.device_profile().unwrap();
        assert_eq!((profile.rows, profile.cols), (5, 12));

        assert!(clean_store.resolve(0x0001, 0x0002).unwrap().is_none());
        assert_eq!(
            clean_store.lookup(0x0001, 0x0002).unwrap(),
            LookupResult::NotFound
        );
    }

    #[test]
    fn ambiguity_is_reported_and_exposed_as_candidates() {
        let tmp = tempfile::tempdir().unwrap();
        let store = DefinitionStore::new(resources(), tmp.path().join("user"));
        let def = |name: &str| {
            format!(
                r#"{{"name":"{name}","vendorId":"0xFFF0","productId":"0xFFF1","matrix":{{"rows":1,"cols":1}}}}"#
            )
        };
        let file_a = tmp.path().join("a.json");
        let file_b = tmp.path().join("b.json");
        fs::write(&file_a, def("Alpha")).unwrap();
        fs::write(&file_b, def("Beta")).unwrap();
        let imported = |path: &Path| store.import_definition(path).unwrap();
        imported(&file_a);
        imported(&file_b);
        // The imports are stored under distinct names, creating two user matches.
        assert_eq!(store.user_entries().len(), 2);
        let candidates = store.candidates(0xFFF0, 0xFFF1).unwrap();
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            store.lookup(0xFFF0, 0xFFF1).unwrap(),
            LookupResult::Ambiguous(candidates.clone())
        );
        let error = store.resolve(0xFFF0, 0xFFF1).unwrap_err().to_string();
        assert!(error.contains("发现 2 个匹配"));
        assert!(error.contains("Alpha"));
        assert!(error.contains("Beta"));
    }

    #[test]
    fn device_profile_conversion_and_lighting_bounds() {
        let def = parse_definition(
            r#"{"name":"D","vendorId":"0x1","productId":"0x2","matrix":{"rows":3,"cols":4},
                "lighting":"qmk_rgblight"}"#,
        )
        .unwrap();
        let profile = def.device_profile().unwrap();
        assert_eq!((profile.rows, profile.cols), (3, 4));
        assert_eq!(profile.lighting.channel, 2);
        assert_eq!(profile.lighting.effects.len(), 37);
        assert_eq!(profile.lighting.brightness_range, 0..=255);

        let no_lighting = parse_definition(
            r#"{"name":"D","vendorId":"0x1","productId":"0x2","matrix":{"rows":1,"cols":1},"lighting":"none"}"#,
        )
        .unwrap();
        assert!(!no_lighting
            .device_profile()
            .unwrap()
            .lighting
            .is_supported());

        let out_of_range = parse_definition(
            r#"{"name":"D","vendorId":"0x1","productId":"0x2","matrix":{"rows":1,"cols":1},
                "menus":[{"content":["id_qmk_rgb_matrix_effect",3,2],
                          "options":[["X_MODE",300]]}]}"#,
        )
        .unwrap();
        assert!(out_of_range.device_profile().is_err());
    }

    #[test]
    fn full_library_check_parses_all_1484() {
        let report = check_library(&resources()).unwrap();
        eprintln!(
            "definition library check: total={} parsed={} failed={} no_layout={} keys={} lighting={} encoders={}",
            report.total,
            report.parsed,
            report.failed.len(),
            report.no_layout.len(),
            report.total_keys,
            report.lighting_supported,
            report.encoders
        );
        assert_eq!(report.total, 1484);
        assert_eq!(report.parsed, 1484);
        assert!(report.failed.is_empty());
        assert!(report.no_layout.is_empty());
        assert!(report.total_keys > 10_000);
        assert!(report.lighting_supported > 500);
        // Spot-check a known definition's parsed shape.
        let sixty = parse_definition_file(&resources().join("src/0_sixty/0_sixty.json")).unwrap();
        assert_eq!((sixty.rows, sixty.cols), (5, 12));
        assert_eq!(sixty.keys.len(), 60);
        assert_eq!(sixty.lighting.channel, 0);
    }

    #[test]
    fn cli_check_definitions_and_errors() {
        let report = check_library(&resources()).unwrap();
        assert_eq!(report.parsed, 1484);
        let message = report.summary_line();
        assert!(message.contains("1484"));
        assert!(cli(&[], &resources()).is_err());
        assert!(cli(&["unknown"], &resources()).is_err());
        assert!(cli(&["lookup-definition", "zzzz", "5055"], &resources()).is_err());
        assert!(cli(&["import-definition"], &resources()).is_err());
        // Valid check-definitions runs and prints the 1484 summary.
        let root = resolve_resource_root(&resources());
        assert!(root.join("index.json").is_file());
        assert!(resolve_resource_root(&root.join("..")).ends_with("VIAKeyboardDefinitions"));
        cli(&["check-definitions"], &resources()).unwrap();
    }

    #[test]
    fn resource_root_accepts_resources_parent_and_rejects_missing() {
        let via_dir = resources();
        let resources_parent = via_dir.parent().unwrap();
        assert_eq!(resolve_resource_root(&via_dir), via_dir);
        assert_eq!(resolve_resource_root(resources_parent), via_dir);
        let missing = tempfile::tempdir().unwrap();
        assert!(check_library(missing.path()).is_err());
    }

    #[test]
    fn json_parsing_boundaries_bom_invalid_payloads_and_unicode_ids() {
        let body = r#"{"name":"BOM","vendorId":"0x1","productId":"0x2","matrix":{"rows":1,"cols":1}}"#;
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(body.as_bytes());
        let from_text = parse_definition(&format!("\u{FEFF}{body}")).unwrap();
        let from_bytes = parse_definition_bytes(&with_bom).unwrap();
        assert_eq!(from_text.name, "BOM");
        assert_eq!(from_text, from_bytes);

        let invalid = parse_definition("{broken").unwrap_err().to_string();
        assert!(invalid.contains(INVALID_DEFINITION_MESSAGE));
        let invalid_utf8 = parse_definition_bytes(&[0xFF, 0xFE]).unwrap_err().to_string();
        assert!(invalid_utf8.contains(INVALID_DEFINITION_MESSAGE));
        assert!(parse_definition("null").is_err());
        assert!(parse_definition_value(&Value::Null).is_none());
        assert!(parse_definition_file(Path::new("/definitely/missing/definition.json")).is_err());

        // Non-ASCII IDs must not panic on byte-prefix slicing.
        for raw in ["\"€\"", "\"0€\"", "\"é\""] {
            let json = format!(
                r#"{{"name":"Unicode","vendorId":{raw},"productId":{},"matrix":{{"rows":1,"cols":1}}}}"#,
                raw
            );
            let def = parse_definition(&json).unwrap();
            assert_eq!(def.vendor_id, "0x0000", "raw {raw}");
            assert_eq!(def.product_id, "0x0000", "raw {raw}");
        }
        // Floating-point JSON numbers are rejected instead of truncated.
        let float_id = parse_definition(
            r#"{"name":"Float","vendorId":4660.0,"productId":"0x0002","matrix":{"rows":1,"cols":1}}"#,
        )
        .unwrap();
        assert_eq!(float_id.vendor_id, "0x0000");
    }

    #[test]
    fn usb_ids_are_strict_lossless_u16_without_wraparound_or_truncation() {
        let cases = [
            ("\"0x1320F\"", "0x0000"),
            ("\"0x10000\"", "0x0000"),
            ("\"10000\"", "0x0000"),
            ("\"0xFFFFF\"", "0x0000"),
            ("\"+1234\"", "0x0000"),
            ("\"-1234\"", "0x0000"),
            ("\"0x 1234\"", "0x0000"),
            ("\"12.5\"", "0x0000"),
            ("\"0x1234zz\"", "0x0000"),
            ("\"0x\"", "0x0000"),
            ("\"\"", "0x0000"),
            ("65535", "0xFFFF"),
            ("0", "0x0000"),
            ("-1", "0x0000"),
            ("-65535", "0x0000"),
            ("65536", "0x0000"),
            ("4294967295", "0x0000"),
            ("4660.9", "0x0000"),
            ("4660.0", "0x0000"),
            ("true", "0x0000"),
            ("null", "0x0000"),
            ("[]", "0x0000"),
        ];
        for (raw, expected) in cases {
            let json = format!(
                r#"{{"name":"Strict","vendorId":{raw},"productId":"0x5055","matrix":{{"rows":1,"cols":1}}}}"#
            );
            let def = parse_definition(&json).unwrap();
            assert_eq!(def.vendor_id, expected, "raw {raw}");
        }
        assert_eq!(parse_hex_u16("0x320F"), Some(0x320F));
        assert_eq!(parse_hex_u16(" 5055 "), Some(0x5055));
        for raw in [
            "0x1320F",
            "0x10000",
            "10000",
            "0xFFFFF",
            "+1234",
            "-1234",
            "12.5",
            "0x",
            "0x1234zz",
            "€",
        ] {
            assert_eq!(parse_hex_u16(raw), None, "raw {raw}");
            assert!(cli(&["lookup-definition", raw, "5055"], &resources()).is_err());
        }
    }

    #[test]
    fn invalid_ids_cannot_be_imported_or_matched() {
        let tmp = tempfile::tempdir().unwrap();
        let user_dir = tmp.path().join("user");
        let store = DefinitionStore::new(resources(), &user_dir);
        let src_dir = tmp.path().join("src");
        fs::create_dir_all(&src_dir).unwrap();
        let invalid_vendor_ids = [
            "\"0x1320F\"",
            "\"0x10000\"",
            "\"10000\"",
            "\"-1\"",
            "\"+320F\"",
            "\"320F.5\"",
            "\"0x320Fz\"",
            "-1",
            "65536",
            "45071.5",
            "45071.0",
        ];
        for (index, raw) in invalid_vendor_ids.iter().enumerate() {
            let body = format!(
                r#"{{"name":"Bad {index}","vendorId":{raw},"productId":"0x5055","matrix":{{"rows":1,"cols":1}}}}"#
            );
            let path = src_dir.join(format!("bad-{index}.json"));
            fs::write(&path, &body).unwrap();
            let error = store.import_definition(&path).unwrap_err().to_string();
            assert!(error.contains(MISSING_USB_ID_MESSAGE), "raw {raw}: {error}");
            assert!(store.user_entries().is_empty(), "raw {raw}");
            // The spoofed real-device VID must not match this definition.
            let resolved = store.resolve(0x320F, 0x5055).unwrap().unwrap();
            assert_eq!(resolved.source, DefinitionSource::BuiltinMQ80, "raw {raw}");
            assert_eq!(
                store.lookup(0, 0x5055).unwrap(),
                LookupResult::NotFound,
                "raw {raw}"
            );
            assert!(store.candidates(0, 0x5055).unwrap().is_empty(), "raw {raw}");
        }
        assert!(!user_dir.exists());

        // A manually placed invalid-ID file is still ignored for matching.
        fs::create_dir_all(&user_dir).unwrap();
        fs::write(
            user_dir.join("manual-invalid.json"),
            r#"{"name":"Manual Bad","vendorId":"0x1320F","productId":"0x5055","matrix":{"rows":1,"cols":1}}"#,
        )
        .unwrap();
        assert!(store.user_entries().is_empty());
        assert_eq!(
            store.lookup(0x320F, 0x5055).unwrap(),
            LookupResult::Found(Box::new(mq80_resolved()))
        );
        assert_eq!(
            store.lookup(0, 0x5055).unwrap(),
            LookupResult::NotFound
        );
        assert!(store.resolve(0, 0x5055).unwrap().is_none());
    }

    #[test]
    fn import_error_messages_are_actionable_and_preserve_existing_files() {
        let (_tmp, store) = temp_store();
        let src_dir = tempfile::tempdir().unwrap();

        let missing = store
            .import_definition(&src_dir.path().join("missing.json"))
            .unwrap_err()
            .to_string();
        assert!(missing.contains("无法读取定义文件"));

        let invalid_utf8 = src_dir.path().join("invalid-utf8.json");
        fs::write(&invalid_utf8, [0xFF, 0xFE]).unwrap();
        let error = store.import_definition(&invalid_utf8).unwrap_err().to_string();
        assert!(error.contains(INVALID_DEFINITION_MESSAGE));

        let zero_id = src_dir.path().join("zero-id.json");
        fs::write(
            &zero_id,
            r#"{"name":"Zero","vendorId":"0x0000","productId":"0x1234","matrix":{"rows":1,"cols":1}}"#,
        )
        .unwrap();
        let error = store.import_definition(&zero_id).unwrap_err().to_string();
        assert!(error.contains(MISSING_USB_ID_MESSAGE));
        assert!(!store.user_dir.exists());

        let valid_json = r#"{"name":"Keep Me","vendorId":"0x1234","productId":"0x5678","matrix":{"rows":1,"cols":1}}"#;
        let valid = src_dir.path().join("valid.json");
        fs::write(&valid, valid_json).unwrap();
        store.import_definition(&valid).unwrap();
        // A failed re-import with the same name must not corrupt the saved file.
        let bad_same_name = src_dir.path().join("bad.json");
        fs::write(
            &bad_same_name,
            r#"{"name":"Keep Me","vendorId":"0x1234","productId":"0x5678","matrix":{"rows":0,"cols":1}}"#,
        )
        .unwrap();
        assert!(store.import_definition(&bad_same_name).is_err());
        let files: Vec<_> = fs::read_dir(&store.user_dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1, "no temp files should remain: {files:?}");
        assert_eq!(fs::read_to_string(&files[0]).unwrap(), valid_json);
        assert_eq!(store.user_entries().len(), 1);
    }

    #[test]
    fn user_directory_skips_corrupt_hidden_and_non_json_files() {
        let tmp = tempfile::tempdir().unwrap();
        let user_dir = tmp.path().join("user");
        fs::create_dir_all(&user_dir).unwrap();
        let valid = |name: &str, vid: &str, pid: &str| {
            format!(
                r#"{{"name":"{name}","vendorId":"{vid}","productId":"{pid}","matrix":{{"rows":1,"cols":1}}}}"#
            )
        };
        fs::write(user_dir.join("valid.JSON"), valid("Upper", "0x1111", "0x2222")).unwrap();
        fs::write(user_dir.join("corrupt.json"), "{not json").unwrap();
        fs::write(user_dir.join(".hidden.json"), valid("Hidden", "0x3333", "0x4444")).unwrap();
        fs::write(user_dir.join("notes.txt"), valid("Notes", "0x5555", "0x6666")).unwrap();
        let store = DefinitionStore::new(resources(), &user_dir);
        let entries = store.user_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].definition.name, "Upper");
        assert_eq!(entries[0].detail, "valid.JSON");
        assert!(store
            .resolve(0x1111, 0x2222)
            .unwrap()
            .is_some_and(|resolved| resolved.source == DefinitionSource::UserImported));
        assert!(store.resolve(0x3333, 0x4444).unwrap().is_none());
        assert!(store.resolve(0x5555, 0x6666).unwrap().is_none());
        assert_eq!(
            store.lookup(0x1111, 0x2222).unwrap(),
            LookupResult::Found(Box::new(entries[0].clone()))
        );
    }

    #[test]
    fn candidates_cover_all_tiers_while_lookup_prefers_user_definition() {
        let tmp = tempfile::tempdir().unwrap();
        let store = DefinitionStore::new(resources(), tmp.path().join("user"));
        let source_path = tmp.path().join("mq80-override.json");
        fs::write(
            &source_path,
            r#"{"name":"User MQ80","vendorId":"0x320F","productId":"0x5055","matrix":{"rows":1,"cols":1}}"#,
        )
        .unwrap();
        store.import_definition(&source_path).unwrap();

        let candidates = store.candidates(0x320F, 0x5055).unwrap();
        let sources: Vec<_> = candidates.iter().map(|item| item.source.clone()).collect();
        assert_eq!(
            sources,
            vec![
                DefinitionSource::UserImported,
                DefinitionSource::BuiltinMQ80
            ]
        );
        let resolved = store.resolve(0x320F, 0x5055).unwrap().unwrap();
        assert_eq!(resolved.source, DefinitionSource::UserImported);
        assert_eq!(resolved.definition.name, "User MQ80");
        match store.lookup(0x320F, 0x5055).unwrap() {
            LookupResult::Found(found) => assert_eq!(found.source, DefinitionSource::UserImported),
            other => panic!("expected single user match, got {other:?}"),
        }
    }

    #[test]
    fn check_library_and_cli_report_missing_or_incomplete_resources() {
        let missing = tempfile::tempdir().unwrap();
        let error = check_library(missing.path()).unwrap_err().to_string();
        assert!(error.contains(MISSING_LIBRARY_MESSAGE));
        assert!(cli(&["check-definitions"], missing.path()).is_err());

        let incomplete = tempfile::tempdir().unwrap();
        fs::write(incomplete.path().join("index.json"), "{\"entries\":[]}").unwrap();
        let error = check_library(incomplete.path()).unwrap_err().to_string();
        assert!(error.contains(MISSING_LIBRARY_MESSAGE));

        fs::create_dir(incomplete.path().join("src")).unwrap();
        let report = check_library(incomplete.path()).unwrap();
        assert_eq!(report.total, 1484);
        assert_eq!(report.parsed, 0);
        assert_eq!(report.failed.len(), 1484);
        assert!(report.failed[0].error.contains("无法读取定义文件"));
    }
}
