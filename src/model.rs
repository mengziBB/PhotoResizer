use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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
        PresetSpec { id: PresetId::Inch1,   label: "1寸".into(),   long_edge: 2067, short_edge: Some(1476), dpi: 1500 },
        PresetSpec { id: PresetId::Inch2,   label: "2寸".into(),   long_edge: 2835, short_edge: Some(1949), dpi: 1500 },
        PresetSpec { id: PresetId::Inch4,   label: "4寸".into(),   long_edge: 1200, short_edge: Some(900),  dpi: 300 },
        PresetSpec { id: PresetId::Inch5,   label: "5寸".into(),   long_edge: 1535, short_edge: Some(1063), dpi: 300 },
        PresetSpec { id: PresetId::Inch6,   label: "6寸".into(),   long_edge: 1800, short_edge: Some(1200), dpi: 300 },
        PresetSpec { id: PresetId::Large6,  label: "大6寸".into(), long_edge: 1800, short_edge: Some(1350), dpi: 300 },
        PresetSpec { id: PresetId::Inch7,   label: "7寸".into(),   long_edge: 2100, short_edge: Some(1500), dpi: 300 },
        PresetSpec { id: PresetId::Inch8,   label: "8寸".into(),   long_edge: 2400, short_edge: Some(1800), dpi: 300 },
        PresetSpec { id: PresetId::Small12, label: "小12寸".into(), long_edge: 3543, short_edge: Some(2362), dpi: 300 },
        PresetSpec { id: PresetId::Inch16,  label: "16寸".into(),  long_edge: 4800, short_edge: Some(3600), dpi: 300 },
        PresetSpec { id: PresetId::CustomFit,      label: "自定义尺寸".into(), long_edge: 1200, short_edge: Some(900), dpi: 300 },
        PresetSpec { id: PresetId::CustomLongAuto, label: "自定义长边".into(), long_edge: 3500, short_edge: None,      dpi: 300 },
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

/// 读取 EXE 同目录的 presets.json；若不存在或损坏则回退默认预设
pub fn load_presets(path: &Path) -> Vec<PresetSpec> {
    let Ok(raw) = fs::read_to_string(path) else {
        return default_presets();
    };
    let Ok(saved) = serde_json::from_str::<Vec<PresetSpec>>(&raw) else {
        return default_presets();
    };

    let mut merged = default_presets();
    for item in saved {
        if let Some(slot) = merged.iter_mut().find(|p| p.id == item.id) {
            slot.long_edge = item.long_edge.max(1);
            slot.short_edge = item.short_edge.map(|v| v.max(1));
            slot.dpi = item.dpi.max(1);
        }
    }
    merged
}

pub fn save_presets(path: &Path, presets: &[PresetSpec]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(presets).map_err(|e| format!("序列化配置失败: {e}"))?;
    fs::write(path, json.as_bytes()).map_err(|e| format!("写入 presets.json 失败: {e}"))
}

/// 单次批处理任务参数（全局锁定最高印刷画质：16位线性光 Lanczos3 + JPEG 100%）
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
        elapsed_ms: u128,
        output_hint: String,
    },
    FatalError(String),
}
