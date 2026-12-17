use std::fmt;

use crate::model::VIADevice;

/// Errors returned by device discovery, transport and VIA protocol operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceError {
    DeviceNotFound,
    AmbiguousDevice(Vec<VIADevice>),
    PermissionDenied,
    OpenFailed(i32),
    Timeout {
        command: u8,
    },
    NotConnected,
    InvalidRequest(String),
    ShortResponse {
        command: u8,
        expected: usize,
        actual: usize,
        response: Vec<u8>,
    },
    ProtocolMismatch {
        expected: u8,
        got: Vec<u8>,
    },
    EchoMismatch {
        command: u8,
        expected: Vec<u8>,
        got: Vec<u8>,
    },
    UnsupportedProtocol(u16),
    InvalidLayerCount(u8),
    InvalidShape(String),
    InvalidValue(String),
    InvalidMacroBufferSize(usize),
    BaselineMismatch(String),
    VerificationFailed(String),
    WirelessWriteForbidden(String),
    UnsupportedPlatform,
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeviceNotFound => write!(f, "未找到 VIA Raw HID 设备"),
            Self::AmbiguousDevice(devices) => {
                let names: Vec<String> = devices.iter().map(|d| d.id()).collect();
                write!(f, "发现多个 VIA 设备，请明确选择目标：{}", names.join(", "))
            }
            Self::PermissionDenied => write!(
                f,
                "没有 HID 访问权限。请在「系统设置 → 隐私与安全性 → 输入监控」中授权"
            ),
            Self::OpenFailed(code) => {
                write!(f, "打开键盘失败（IOKit 0x{:08X}）", *code as u32)
            }
            Self::Timeout { command } => write!(f, "键盘应答超时（命令 0x{command:02X}）"),
            Self::NotConnected => write!(f, "键盘未连接"),
            Self::InvalidRequest(detail) => write!(f, "无效请求：{detail}"),
            Self::ShortResponse {
                command,
                expected,
                actual,
                response,
            } => write!(
                f,
                "命令 0x{command:02X} 应答过短：期望至少 {expected} 字节，实际 {actual} 字节（{}）",
                hex_bytes(response)
            ),
            Self::ProtocolMismatch { expected, got } => write!(
                f,
                "协议应答不匹配：期望 0x{expected:02X}，收到 {}",
                hex_bytes(got)
            ),
            Self::EchoMismatch {
                command,
                expected,
                got,
            } => write!(
                f,
                "命令 0x{command:02X} 回显不一致：期望 {}，收到 {}",
                hex_bytes(expected),
                hex_bytes(got)
            ),
            Self::UnsupportedProtocol(version) => {
                write!(f, "不支持的 VIA 协议版本 0x{version:04X}（需要 9 或更高）")
            }
            Self::InvalidLayerCount(count) => {
                write!(f, "协议返回无效层数：{count}（允许 1–8）")
            }
            Self::InvalidShape(detail) => write!(f, "键位矩阵形状无效：{detail}"),
            Self::InvalidValue(detail) => write!(f, "参数无效：{detail}"),
            Self::InvalidMacroBufferSize(size) => {
                write!(f, "宏缓冲区大小无效：{size}（允许 1–4096）")
            }
            Self::BaselineMismatch(detail) => write!(f, "设备当前状态与预期基线不一致：{detail}"),
            Self::VerificationFailed(detail) => write!(f, "写入校验失败：{detail}"),
            Self::WirelessWriteForbidden(detail) => write!(f, "禁止无线写入：{detail}"),
            Self::UnsupportedPlatform => write!(f, "当前平台不支持 HID 设备访问"),
        }
    }
}

impl std::error::Error for DeviceError {}

pub fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn first_differences_detail(
    expected: &crate::model::Keymap,
    actual: &crate::model::Keymap,
) -> String {
    let changes = expected.differences(actual);
    if changes.is_empty() {
        return "键位回读不一致".to_string();
    }
    let mut parts = Vec::new();
    for change in changes.iter().take(5) {
        parts.push(format!(
            "L{}#{} 期望 0x{:04X} 实际 0x{:04X}",
            change.layer, change.index, change.to, change.from
        ));
    }
    if changes.len() > 5 {
        parts.push(format!("另有 {} 处差异", changes.len() - 5));
    }
    parts.join("；")
}
