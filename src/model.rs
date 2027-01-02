use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 输出边长上限（px）
pub const MAX_SIDE: u32 = 30000;
/// 输出总像素上限（约 120MP，RGB 缓冲约 360 MB）
pub const MAX_PIXELS: u64 = 120_000_000;
/// DPI 上限（JPEG JFIF 密度字段为 u16）
pub const MAX_DPI: u32 = 65535;

/// 校验输出尺寸是否在上限内；返回 Err 时可直接作为日志错误信息
pub fn validate_output_dims(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("输出尺寸无效（宽高必须大于 0）".to_string());
    }
    if w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!(
            "输出尺寸过大：单边不能超过 {MAX_SIDE} px（当前 {w}×{h}）"
        ));
    }
    let pixels = w as u64 * h as u64;
    if pixels > MAX_PIXELS {
        return Err(format!(
            "输出像素过多：最多 {} 万像素（当前 {:.1} 万），请减小长边/短边",
            MAX_PIXELS / 10_000,
            pixels as f64 / 10_000.0
        ));
    }
    Ok(())
}

/// 常用印刷尺寸与自定义模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PresetId {
    Inch4,
    Inch5,
    Inch6,
    Large6,
    Inch7,
    Inch8,
    Small12,
    Inch16,
    Inch1,
    Inch2,
    CustomFit,
    CustomLongAuto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetSpec {
    pub id: PresetId,
    pub label: String,
    pub long_edge: u32,
    pub short_edge: Option<u32>,
    pub dpi: u32,
}

impl PresetSpec {
    pub fn sub_label(&self) -> String {
        match self.short_edge {
            Some(s) => format!("{}×{} · {}", s, self.long_edge, self.dpi),
            None => format!("长边 {} · 自适应", self.long_edge),
        }
    }

    pub fn display_values(&self) -> String {
        match self.short_edge {
            Some(s) => format!("长边 {} × 短边 {} · {} DPI", self.long_edge, s, self.dpi),
            None => format!("长边 {} × 短边自适应 · {} DPI", self.long_edge, self.dpi),
        }
    }
}

pub fn default_presets() -> Vec<PresetSpec> {
    vec![
        PresetSpec {
            id: PresetId::Inch1,
            label: "1寸".into(),
            long_edge: 2067,
            short_edge: Some(1476),
            dpi: 1500,
        },
        PresetSpec {
            id: PresetId::Inch2,
            label: "2寸".into(),
            long_edge: 2835,
            short_edge: Some(1949),
            dpi: 1500,
        },
        PresetSpec {
            id: PresetId::Inch4,
            label: "4寸".into(),
            long_edge: 1200,
            short_edge: Some(900),
            dpi: 300,
        },
        PresetSpec {
            id: PresetId::Inch5,
            label: "5寸".into(),
            long_edge: 1535,
            short_edge: Some(1063),
            dpi: 300,
        },
        PresetSpec {
            id: PresetId::Inch6,
            label: "6寸".into(),
            long_edge: 1800,
            short_edge: Some(1200),
            dpi: 300,
        },
        PresetSpec {
            id: PresetId::Large6,
            label: "大6寸".into(),
            long_edge: 1800,
            short_edge: Some(1350),
            dpi: 300,
        },
        PresetSpec {
            id: PresetId::Inch7,
            label: "7寸".into(),
            long_edge: 2100,
            short_edge: Some(1500),
            dpi: 300,
        },
        PresetSpec {
            id: PresetId::Inch8,
            label: "8寸".into(),
            long_edge: 2400,
            short_edge: Some(1800),
            dpi: 300,
        },
        PresetSpec {
            id: PresetId::Small12,
            label: "小12寸".into(),
            long_edge: 3543,
            short_edge: Some(2362),
            dpi: 300,
        },
        PresetSpec {
            id: PresetId::Inch16,
            label: "16寸".into(),
            long_edge: 4800,
            short_edge: Some(3600),
            dpi: 300,
        },
        PresetSpec {
            id: PresetId::CustomFit,
            label: "自定义尺寸".into(),
            long_edge: 1200,
            short_edge: Some(900),
            dpi: 300,
        },
        PresetSpec {
            id: PresetId::CustomLongAuto,
            label: "自定义长边".into(),
            long_edge: 3500,
            short_edge: None,
            dpi: 300,
        },
    ]
}

pub fn presets_config_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
        .join("presets.json")
}

/// 损坏文件备份为 `xxx.json.bak`，返回备份路径（失败返回 None）
fn backup_corrupt_file(path: &Path) -> Option<PathBuf> {
    // 不覆盖已有备份：presets.json.bak、presets.json.bak.1、.2 … 依次顺延，最多尝试 99 次
    let mut bak = path.with_extension("json.bak");
    let mut n = 1u32;
    while bak.exists() && n < 100 {
        bak = path.with_extension(format!("json.bak.{n}"));
        n += 1;
    }
    if bak.exists() {
        return None;
    }
    fs::copy(path, &bak).ok().map(|_| bak)
}

/// 读取 EXE 同目录的 presets.json；文件不存在静默用默认预设，损坏时备份 `.bak` 并回退默认
pub fn load_presets_checked(path: &Path) -> (Vec<PresetSpec>, Option<String>) {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (default_presets(), None),
        Err(e) => {
            return (
                default_presets(),
                Some(format!("预设文件读取失败（{e}），已使用默认预设")),
            );
        }
    };
    let saved = match serde_json::from_str::<Vec<PresetSpec>>(&raw) {
        Ok(saved) => saved,
        Err(_) => {
            let msg = match backup_corrupt_file(path) {
                Some(bak) => format!(
                    "presets.json 内容损坏，已回退为默认预设；损坏文件已备份为 {}",
                    bak.file_name().unwrap_or(bak.as_os_str()).to_string_lossy()
                ),
                None => "presets.json 内容损坏，已回退为默认预设（备份失败，原文件保留未改动）"
                    .to_string(),
            };
            return (default_presets(), Some(msg));
        }
    };

    let mut merged = default_presets();
    for item in saved {
        if let Some(slot) = merged.iter_mut().find(|p| p.id == item.id) {
            slot.long_edge = item.long_edge.max(1);
            slot.short_edge = item.short_edge.map(|v| v.max(1));
            slot.dpi = item.dpi.max(1);
        }
    }
    (merged, None)
}

pub fn save_presets(path: &Path, presets: &[PresetSpec]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(presets).map_err(|e| format!("序列化配置失败: {e}"))?;
    // 原子写入：先写同目录临时文件，再重命名覆盖
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json.as_bytes()).map_err(|e| format!("写入 presets.json 失败: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("保存 presets.json 失败: {e}")
    })
}

/// 软件级设置（与尺寸预设分开保存到 settings.json）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub jpeg_quality: u8,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self { jpeg_quality: 90 }
    }
}

pub fn settings_config_path() -> PathBuf {
    presets_config_path().with_file_name("settings.json")
}

/// 读取设置；文件不存在静默用默认值，损坏时备份 `.bak` 并告警，质量值不在三档内回退 90
pub fn load_settings_checked(path: &Path) -> (AppSettings, Option<String>) {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (AppSettings::default(), None);
        }
        Err(e) => {
            return (
                AppSettings::default(),
                Some(format!("设置文件读取失败（{e}），已使用默认设置")),
            );
        }
    };
    let mut s = match serde_json::from_str::<AppSettings>(&raw) {
        Ok(s) => s,
        Err(_) => {
            let msg = match backup_corrupt_file(path) {
                Some(bak) => format!(
                    "settings.json 内容损坏，已恢复默认设置；损坏文件已备份为 {}",
                    bak.file_name().unwrap_or(bak.as_os_str()).to_string_lossy()
                ),
                None => "settings.json 内容损坏，已恢复默认设置（备份失败，原文件保留未改动）"
                    .to_string(),
            };
            return (AppSettings::default(), Some(msg));
        }
    };
    let mut warn = None;
    if !matches!(s.jpeg_quality, 80 | 90 | 100) {
        warn = Some(format!(
            "settings.json 中 JPEG 质量 {} 不在 80/90/100 档位内，已回退为 90",
            s.jpeg_quality
        ));
        s.jpeg_quality = 90;
    }
    (s, warn)
}

pub fn save_settings(path: &Path, settings: &AppSettings) -> Result<(), String> {
    let json =
        serde_json::to_string_pretty(settings).map_err(|e| format!("序列化设置失败: {e}"))?;
    // 原子写入：先写同目录临时文件，再重命名覆盖
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json.as_bytes()).map_err(|e| format!("写入 settings.json 失败: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("保存 settings.json 失败: {e}")
    })
}

/// 单次批处理任务参数（Lanczos3 + 可调 JPEG/WebP 质量）
#[derive(Debug, Clone)]
pub struct JobConfig {
    pub input_dir: PathBuf,
    pub files: Vec<PathBuf>,
    pub target_long: u32,
    pub target_short: Option<u32>,
    pub dpi: u32,
    pub split_orientation: bool,
    pub jpeg_quality: u8,
}

/// 后台工作线程回传给 UI 的消息
#[derive(Debug, Clone)]
pub enum WorkerEvent {
    ItemDone {
        ok: bool,
        filename: String,
        detail: String,
    },
    Finished {
        success: usize,
        failed: usize,
        cancelled: usize,
        elapsed_ms: u128,
        output_hint: String,
    },
    FatalError(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "photoresizer_test_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn default_presets_order_and_custom_long() {
        let p = default_presets();
        assert_eq!(p[0].id, PresetId::Inch1);
        assert_eq!(p[1].id, PresetId::Inch2);
        let custom = p.iter().find(|x| x.id == PresetId::CustomLongAuto).unwrap();
        assert_eq!(custom.long_edge, 3500);
        assert_eq!(custom.short_edge, None);
    }

    #[test]
    fn validate_output_dims_limits() {
        assert!(validate_output_dims(1200, 900).is_ok());
        assert!(validate_output_dims(0, 900).is_err());
        assert!(validate_output_dims(MAX_SIDE + 1, 10).is_err());
        assert!(validate_output_dims(20000, 20000).is_err());
    }

    #[test]
    fn presets_roundtrip_and_corruption_warning() {
        let dir = temp_dir("presets");
        let path = dir.join("presets.json");
        let mut presets = default_presets();
        presets[0].long_edge = 2222;
        save_presets(&path, &presets).unwrap();
        let (loaded, warn) = load_presets_checked(&path);
        assert!(warn.is_none());
        assert_eq!(loaded[0].long_edge, 2222);

        fs::write(&path, "{broken json").unwrap();
        let (loaded, warn) = load_presets_checked(&path);
        assert!(warn.is_some());
        assert_eq!(loaded[0].long_edge, default_presets()[0].long_edge);
        assert!(!dir.join("presets.json.tmp").exists());
        // 损坏文件应自动备份为 presets.json.bak
        let bak = dir.join("presets.json.bak");
        assert!(bak.exists());
        assert_eq!(fs::read_to_string(&bak).unwrap(), "{broken json");
        // 第二次损坏不得覆盖第一份备份，应生成 .bak.1
        fs::write(&path, "{broken again").unwrap();
        let (_, warn2) = load_presets_checked(&path);
        assert!(warn2.unwrap().contains("presets.json.bak.1"));
        assert_eq!(fs::read_to_string(&bak).unwrap(), "{broken json");
        assert_eq!(
            fs::read_to_string(dir.join("presets.json.bak.1")).unwrap(),
            "{broken again"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_roundtrip_and_fallback() {
        let dir = temp_dir("settings");
        let path = dir.join("settings.json");
        assert_eq!(load_settings_checked(&path).0.jpeg_quality, 90);
        save_settings(&path, &AppSettings { jpeg_quality: 100 }).unwrap();
        assert_eq!(load_settings_checked(&path).0.jpeg_quality, 100);
        fs::write(&path, r#"{"jpeg_quality": 37}"#).unwrap();
        let (s, warn) = load_settings_checked(&path);
        assert_eq!(s.jpeg_quality, 90);
        assert!(warn.is_some());
        fs::write(&path, "not json").unwrap();
        let (s, warn) = load_settings_checked(&path);
        assert_eq!(s.jpeg_quality, 90);
        assert!(warn.is_some());
        assert!(dir.join("settings.json.bak").exists());
        let _ = fs::remove_dir_all(dir);
    }
}
