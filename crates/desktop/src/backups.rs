//! Backup file helpers: listing, named archive files and Chinese time labels.
//! Uses the format-1 `iqunix_core::Backup` JSON so files are interchangeable
//! with the CLI and the legacy app.

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Utc};
use iqunix_core::Backup;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupKind {
    Auto,
    Manual,
}

impl BackupKind {
    pub fn label(self) -> &'static str {
        match self {
            BackupKind::Auto => "自动",
            BackupKind::Manual => "手动",
        }
    }
}

#[derive(Clone, Debug)]
pub struct BackupEntry {
    pub id: u64,
    pub name: String,
    pub kind: BackupKind,
    pub created_at: String,
    pub time_label: String,
    pub backup: Backup,
    pub file_name: String,
    pub path: Option<PathBuf>,
    pub imported: bool,
}

impl BackupEntry {
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            BackupKind::Auto => "自动",
            BackupKind::Manual => "手动",
        }
    }
}

pub fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn sanitize_name(name: &str) -> String {
    let trimmed = name.trim();
    let cleaned: String = trimmed
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'..='\u{1f}' => '_',
            c => c,
        })
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "未命名".into()
    } else {
        cleaned
    }
}

fn local_stamp(dt: DateTime<Local>) -> String {
    dt.format("%Y%m%d-%H%M%S").to_string()
}

/// Parse `<Kind>-<Name>-<YYYYMMDD>-<HHMMSS>[-n].json` into (kind, name).
pub fn parse_backup_stem(stem: &str) -> (BackupKind, String) {
    let mut parts: Vec<&str> = stem.split('-').collect();
    let mut kind = BackupKind::Manual;
    if let Some(first) = parts.first() {
        let low = first.to_ascii_lowercase();
        if low == "auto" {
            kind = BackupKind::Auto;
            parts.remove(0);
        } else if low == "manual" || low == "keyboard" {
            kind = BackupKind::Manual;
            parts.remove(0);
        }
    }
    // Find the YYYYMMDD + HHMMSS pair.
    let mut cut = parts.len();
    for i in 0..parts.len().saturating_sub(1) {
        let a = parts[i];
        let b = parts[i + 1];
        if a.len() == 8
            && b.len() == 6
            && a.chars().all(|c| c.is_ascii_digit())
            && b.chars().all(|c| c.is_ascii_digit())
        {
            cut = i;
            break;
        }
    }
    let name = parts[..cut].join("-");
    let name = name.trim().to_string();
    let name = if name.is_empty() {
        match kind {
            BackupKind::Auto => "写入前自动备份".into(),
            BackupKind::Manual => "手动备份".into(),
        }
    } else {
        name
    };
    (kind, name)
}

pub fn format_time_label(created_at: &str) -> String {
    let dt = match DateTime::parse_from_rfc3339(created_at) {
        Ok(d) => d.with_timezone(&Local),
        Err(_) => return created_at.to_string(),
    };
    let today = Local::now().date_naive();
    let date = dt.date_naive();
    let time = dt.format("%H:%M").to_string();
    if date == today {
        format!("今天 {time}")
    } else if today.pred_opt() == Some(date) {
        format!("昨天 {time}")
    } else if date.year() == today.year() {
        format!("{} 月 {} 日 {time}", date.month(), date.day())
    } else {
        format!("{} 年 {} 月 {} 日", date.year(), date.month(), date.day())
    }
}

fn parse_created_at(s: &str) -> i64 {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.timestamp())
        .unwrap_or(0)
}

/// Load every valid format-1 backup JSON in `dir`; invalid files are skipped.
pub fn list_backups(dir: &Path) -> Vec<BackupEntry> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in read.flatten() {
        let path = item.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            != Some("json".into())
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(backup) = Backup::load(&path) else {
            continue;
        };
        let (kind, name) = parse_backup_stem(stem);
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(stem)
            .to_string();
        entries.push(BackupEntry {
            id: fnv1a(&format!("{}|{}", path.display(), backup.created_at)),
            name,
            kind,
            time_label: format_time_label(&backup.created_at),
            created_at: backup.created_at.clone(),
            backup,
            file_name,
            path: Some(path),
            imported: false,
        });
    }
    entries.sort_by_key(|a| std::cmp::Reverse(parse_created_at(&a.created_at)));
    entries
}

/// Atomic JSON write (same-directory temp file + rename).
pub fn write_json_atomic(path: &Path, backup: &Backup) -> anyhow::Result<()> {
    backup.save(path)
}

/// Save a named backup into `dir`; returns the created entry.
/// `kind_prefix` is `Auto` or `Manual`; `stamp` is optional local datetime.
pub fn archive_backup_at(
    dir: &Path,
    kind: BackupKind,
    name: &str,
    backup: &Backup,
    at: Option<DateTime<Local>>,
) -> anyhow::Result<BackupEntry> {
    let kind_prefix = match kind {
        BackupKind::Auto => "Auto",
        BackupKind::Manual => "Manual",
    };
    let safe = sanitize_name(name);
    let when = at.unwrap_or_else(Local::now);
    let stamp = local_stamp(when);
    fs::create_dir_all(dir)?;
    let mut n = 0u32;
    let path = loop {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let candidate = dir.join(format!("{kind_prefix}-{safe}-{stamp}{suffix}.json"));
        if !candidate.exists() {
            break candidate;
        }
        n += 1;
    };
    write_json_atomic(&path, backup)?;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    Ok(BackupEntry {
        id: fnv1a(&format!("{}|{}", path.display(), backup.created_at)),
        name: safe,
        kind,
        time_label: format_time_label(&backup.created_at),
        created_at: backup.created_at.clone(),
        backup: backup.clone(),
        file_name,
        path: Some(path),
        imported: false,
    })
}

pub fn archive_backup(
    dir: &Path,
    kind: BackupKind,
    name: &str,
    backup: &Backup,
) -> anyhow::Result<BackupEntry> {
    archive_backup_at(dir, kind, name, backup, None)
}

/// Convert a naive local date+time into a UTC RFC3339 string.
pub fn local_naive_to_rfc3339(date: NaiveDate, hour: u32, minute: u32) -> String {
    let naive = date.and_hms_opt(hour, minute, 0).expect("valid time");
    let local = Local
        .from_local_datetime(&naive)
        .earliest()
        .unwrap_or_else(|| Local.from_utc_datetime(&naive));
    local
        .with_timezone(&Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_backup_files() {
        let (k, n) = parse_backup_stem("Auto-写入键位前-20261217-143200");
        assert_eq!(k, BackupKind::Auto);
        assert_eq!(n, "写入键位前");
        let (k, n) = parse_backup_stem("Manual-办公配置-20261216-180600");
        assert_eq!(k, BackupKind::Manual);
        assert_eq!(n, "办公配置");
        let (k, n) = parse_backup_stem("Auto-20261217-143200");
        assert_eq!(k, BackupKind::Auto);
        assert_eq!(n, "写入前自动备份");
    }

    #[test]
    fn time_label_formats_today_and_yesterday() {
        let now = Local::now();
        let today = local_naive_to_rfc3339(now.date_naive(), 14, 32);
        assert_eq!(format_time_label(&today), "今天 14:32");
        let y = now.date_naive().pred_opt().unwrap();
        let yesterday = local_naive_to_rfc3339(y, 18, 6);
        assert_eq!(format_time_label(&yesterday), "昨天 18:06");
        let old = local_naive_to_rfc3339(NaiveDate::from_ymd_opt(2025, 3, 4).unwrap(), 9, 43);
        assert!(format_time_label(&old).starts_with("2025 年 3 月 4 日"));
    }
}
