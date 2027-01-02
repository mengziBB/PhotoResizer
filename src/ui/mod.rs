use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Mesh, Pos2, Rect,
    RichText, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
};

use crate::model::{
    AppSettings, JobConfig, MAX_DPI, MAX_SIDE, PresetId, PresetSpec, WorkerEvent,
    load_presets_checked, load_settings_checked, presets_config_path, save_presets, save_settings,
    settings_config_path, validate_output_dims,
};
use crate::processor::{scan_images, spawn_batch_job};
use crate::update::{
    CURRENT_VERSION, UpdateEvent, UpdateInfo, launch_updater, spawn_check, spawn_download,
};

// 青春毛玻璃胶囊调色盘 (Youth Glass Capsule Palette)
const C_INK: Color32 = Color32::from_rgb(30, 41, 68);
const C_SUB: Color32 = Color32::from_rgb(82, 99, 134);
const C_CYAN: Color32 = Color32::from_rgb(56, 189, 248);
const C_INDIGO: Color32 = Color32::from_rgb(99, 102, 241);
const C_PINK: Color32 = Color32::from_rgb(244, 114, 182);
const C_MINT: Color32 = Color32::from_rgb(52, 211, 153);
const C_AMBER: Color32 = Color32::from_rgb(245, 158, 11);

const GLASS_CARD: Color32 = Color32::from_rgba_premultiplied(245, 249, 255, 200);
const GLASS_BORDER: Color32 = Color32::from_rgba_premultiplied(255, 255, 255, 238);

// 未选中胶囊：明显底色 + 清晰蓝紫描边，绝不与底板混成一片白板
const CHIP_UNSELECTED_BG: Color32 = Color32::from_rgb(238, 244, 255);
const CHIP_UNSELECTED_HOVER: Color32 = Color32::from_rgb(224, 237, 255);
const CHIP_UNSELECTED_BORDER: Color32 = Color32::from_rgb(142, 173, 232);

const GLASS_PILL: Color32 = Color32::from_rgb(242, 247, 255);
const GLASS_PILL_HOVER: Color32 = Color32::from_rgb(226, 238, 255);

// JPG / 有损 WebP 输出质量档位（默认 90：画质与体积的平衡点，持久化在 settings.json）
const JPEG_QUALITY_OPTIONS: &[(u8, &str, &str)] = &[
    (
        80,
        "标准 80",
        "文件最小，适合屏幕浏览、社交分享；放大细看有轻微压缩痕迹",
    ),
    (
        90,
        "推荐 90",
        "画质与体积黄金平衡（默认）：日常冲印与高清屏观看几乎无损",
    ),
    (
        100,
        "极限 100",
        "保留全部细节与原图噪点，文件最大（体积可能膨胀 2–4 倍）",
    ),
];

#[derive(Debug, Clone)]
enum UpdateNotice {
    Idle,
    Checking,
    Downloading {
        tag: String,
        downloaded: u64,
        total: u64,
    },
}

#[derive(Debug, Clone)]
struct PendingSaveConfirm {
    preset_id: PresetId,
    label: String,
    old_text: String,
    new_long: u32,
    new_short: Option<u32>,
    new_dpi: u32,
    new_text: String,
}

pub struct PhotoResizerApp {
    current_dir: PathBuf,
    files: Vec<PathBuf>,
    config_path: PathBuf,
    settings_path: PathBuf,
    presets: Vec<PresetSpec>,
    selected_preset: PresetId,
    long_edge_text: String,
    short_edge_text: String,
    dpi_text: String,
    split_orientation: bool,
    jpeg_quality: u8,

    confirm_save: Option<PendingSaveConfirm>,

    is_running: bool,
    cancel_flag: Arc<AtomicBool>,
    cancel_started: Option<Instant>,
    close_when_idle: bool,
    rx: Option<Receiver<WorkerEvent>>,
    done_count: usize,
    ok_count: usize,
    err_count: usize,
    total_count: usize,
    job_started: Option<Instant>,
    status_banner: String,
    log_failures_only: bool,
    logs: Vec<String>,

    update_rx: Option<Receiver<UpdateEvent>>,
    update_notice: UpdateNotice,
    manual_update_check: bool,
    update_prompt: Option<UpdateInfo>,
    update_toast: Option<(String, Instant)>,
}

impl PhotoResizerApp {
    pub fn new(initial_dir: PathBuf) -> Self {
        let config_path = presets_config_path();
        let settings_path = settings_config_path();
        let (settings, settings_warning) = load_settings_checked(&settings_path);
        let (presets, preset_warning) = load_presets_checked(&config_path);
        let default_preset = presets[0].clone();
        let files = scan_images(&initial_dir);
        let mut logs = vec![format!(
            "✦ 就绪 v{CURRENT_VERSION} · 检测到 {} 张图片 · Lanczos3 高画质缩放 · JPEG 质量 {}%",
            files.len(),
            settings.jpeg_quality,
        )];
        // 启动时后台检查 GitHub 最新 Release（有更新才显示横幅，失败静默）
        let (update_tx, update_rx) = mpsc::channel();
        spawn_check(update_tx);
        if let Some(w) = settings_warning {
            logs.push(format!("⚠ {w}"));
        }
        if let Some(w) = preset_warning {
            logs.push(format!("⚠ {w}"));
        }
        Self {
            current_dir: initial_dir,
            files,
            config_path,
            settings_path,
            presets,
            selected_preset: default_preset.id,
            long_edge_text: default_preset.long_edge.to_string(),
            short_edge_text: default_preset.short_edge.unwrap_or(900).to_string(),
            dpi_text: default_preset.dpi.to_string(),
            split_orientation: false,
            jpeg_quality: settings.jpeg_quality,
            confirm_save: None,
            is_running: false,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cancel_started: None,
            close_when_idle: false,
            rx: None,
            done_count: 0,
            ok_count: 0,
            err_count: 0,
            total_count: 0,
            job_started: None,
            status_banner: "等待启动".to_string(),
            log_failures_only: false,
            logs,
            update_rx: Some(update_rx),
            update_notice: UpdateNotice::Checking,
            manual_update_check: false,
            update_prompt: None,
            update_toast: None,
        }
    }

    fn show_update_toast(&mut self, message: impl Into<String>) {
        self.update_toast = Some((message.into(), Instant::now()));
    }

    /// 发现新版本时的确认弹窗：由用户决定立即更新或暂不更新
    fn show_update_prompt(&mut self, ctx: &egui::Context) {
        let Some(info) = self.update_prompt.clone() else {
            return;
        };
        let mut do_update = false;
        let mut do_cancel = false;
        egui::Window::new("发现新版本")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .min_width(400.0)
            .max_width(400.0)
            .frame(
                Frame::NONE
                    .fill(Color32::from_rgb(248, 250, 255))
                    .stroke(Stroke::new(1.6, CHIP_UNSELECTED_BORDER))
                    .corner_radius(CornerRadius::same(22))
                    .inner_margin(Margin::same(22))
                    .shadow(egui::Shadow {
                        offset: [0, 10],
                        blur: 30,
                        spread: 0,
                        color: Color32::from_rgba_premultiplied(60, 80, 150, 70),
                    }),
            )
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("✨ 发现新版本")
                        .size(19.0)
                        .strong()
                        .color(C_INK),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "新版本：{}　　当前版本：v{CURRENT_VERSION}",
                        info.tag
                    ))
                    .size(13.5)
                    .strong()
                    .color(C_INDIGO),
                );
                if info.size > 0 {
                    ui.label(
                        RichText::new(format!(
                            "安装包大小：{:.1} MB",
                            info.size as f64 / 1_048_576.0
                        ))
                        .size(12.5)
                        .color(C_SUB),
                    );
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new("是否现在从 GitHub 下载新版本并自动重启安装？")
                        .size(12.5)
                        .color(C_SUB),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let update_resp =
                            hero_gradient_capsule(ui, "立即更新", 118.0, 38.0, !self.is_running)
                                .on_hover_text(if self.is_running {
                                    "请先等待当前图片处理完成"
                                } else {
                                    "下载完成后自动重启并替换为新版本"
                                });
                        if widget_activated(ui, &update_resp) && !self.is_running {
                            do_update = true;
                        }
                        let cancel_resp = capsule_button(ui, "暂不更新", 98.0, 38.0, false, true);
                        if widget_activated(ui, &cancel_resp) {
                            do_cancel = true;
                        }
                    });
                });
            });
        if !do_update && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            do_cancel = true;
        }
        if do_update {
            self.update_prompt = None;
            self.start_download_update(info);
        } else if do_cancel {
            self.update_prompt = None;
            self.logs.push("ℹ 已暂缓本次更新".to_string());
            self.trim_logs();
        }
    }

    fn start_check_update(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        spawn_check(tx);
        self.update_rx = Some(rx);
        self.update_notice = UpdateNotice::Checking;
        self.manual_update_check = true;
        self.logs.push("🔄 正在检查更新…".to_string());
        self.trim_logs();
    }

    fn start_download_update(&mut self, info: UpdateInfo) {
        if self.update_rx.is_some() || self.is_running {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let total = info.size;
        self.update_rx = Some(rx);
        self.update_notice = UpdateNotice::Downloading {
            tag: info.tag.clone(),
            downloaded: 0,
            total,
        };
        self.logs.push(format!("⬇ 开始下载更新 {} …", info.tag));
        self.trim_logs();
        spawn_download(info, tx);
    }

    fn drain_update_events(&mut self) {
        let mut events: Vec<UpdateEvent> = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.update_rx {
            loop {
                match rx.try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.update_rx = None;
            if matches!(self.update_notice, UpdateNotice::Checking) {
                self.update_notice = UpdateNotice::Idle;
                if self.manual_update_check {
                    self.logs.push("⚠ 更新检查线程意外中断".to_string());
                }
            } else if matches!(self.update_notice, UpdateNotice::Downloading { .. }) {
                self.update_notice = UpdateNotice::Idle;
                self.logs.push("✗ 更新下载线程意外中断".to_string());
            }
            self.manual_update_check = false;
        }
        for ev in events {
            match ev {
                UpdateEvent::CheckResult(Ok(Some(info))) => {
                    self.update_rx = None;
                    self.manual_update_check = false;
                    self.update_notice = UpdateNotice::Idle;
                    self.update_prompt = Some(info.clone());
                    self.logs.push(format!(
                        "✨ 发现新版本 {}（当前 v{CURRENT_VERSION}），已弹出更新确认窗口",
                        info.tag
                    ));
                }
                UpdateEvent::CheckResult(Ok(None)) => {
                    self.update_rx = None;
                    self.update_notice = UpdateNotice::Idle;
                    if self.manual_update_check {
                        self.logs
                            .push(format!("ℹ 当前已是最新版本 v{CURRENT_VERSION}"));
                        self.show_update_toast(format!("✨ 当前已是最新版本 v{CURRENT_VERSION}"));
                    }
                    self.manual_update_check = false;
                }
                UpdateEvent::CheckResult(Err(e)) => {
                    self.update_rx = None;
                    self.update_notice = UpdateNotice::Idle;
                    self.logs.push(format!("⚠ 检查更新失败：{e}"));
                    self.manual_update_check = false;
                }
                UpdateEvent::DownloadProgress { downloaded, total } => {
                    if let UpdateNotice::Downloading {
                        downloaded: d,
                        total: t,
                        ..
                    } = &mut self.update_notice
                    {
                        *d = downloaded;
                        if total > 0 {
                            *t = total;
                        }
                    }
                }
                UpdateEvent::DownloadDone(path) => {
                    self.update_rx = None;
                    self.logs
                        .push("✓ 更新包下载完成，正在重启并安装新版本…".to_string());
                    match launch_updater(&path) {
                        Ok(()) => {
                            self.trim_logs();
                            std::process::exit(0);
                        }
                        Err(e) => {
                            self.update_notice = UpdateNotice::Idle;
                            self.logs.push(format!("✗ 启动安装更新失败：{e}"));
                        }
                    }
                }
                UpdateEvent::DownloadFailed(e) => {
                    self.update_rx = None;
                    self.update_notice = UpdateNotice::Idle;
                    self.logs.push(format!("✗ 更新下载失败：{e}"));
                }
            }
        }
        self.trim_logs();
    }

    fn current_preset(&self) -> Option<&PresetSpec> {
        self.presets.iter().find(|p| p.id == self.selected_preset)
    }

    fn is_current_dirty(&self) -> bool {
        let Some(p) = self.current_preset() else {
            return false;
        };
        let Ok(cur_long) = self.long_edge_text.trim().parse::<u32>() else {
            return true;
        };
        let Ok(cur_dpi) = self.dpi_text.trim().parse::<u32>() else {
            return true;
        };
        let cur_short = if p.short_edge.is_none() {
            None
        } else {
            match self.short_edge_text.trim().parse::<u32>() {
                Ok(v) => Some(v),
                Err(_) => return true,
            }
        };
        cur_long != p.long_edge || cur_short != p.short_edge || cur_dpi != p.dpi
    }

    fn apply_preset(&mut self, spec: &PresetSpec) {
        self.selected_preset = spec.id;
        self.long_edge_text = spec.long_edge.to_string();
        match spec.short_edge {
            Some(s) => self.short_edge_text = s.to_string(),
            None => self.short_edge_text = "自适应".to_string(),
        }
        self.dpi_text = spec.dpi.to_string();
    }

    fn request_save_preset(&mut self) {
        let Some(cur) = self.current_preset().cloned() else {
            return;
        };

        let new_long = match self.long_edge_text.trim().parse::<u32>() {
            Ok(v) if v > 0 && v <= MAX_SIDE => v,
            _ => {
                self.log_error(format!("保存失败：长边像素必须是 1–{MAX_SIDE} 的整数！"));
                return;
            }
        };

        let new_dpi = match self.dpi_text.trim().parse::<u32>() {
            Ok(v) if v > 0 && v <= MAX_DPI => v,
            _ => {
                self.log_error(format!("保存失败：DPI 必须是 1–{MAX_DPI} 的整数！"));
                return;
            }
        };

        let new_short = if cur.short_edge.is_none() {
            None
        } else {
            match self.short_edge_text.trim().parse::<u32>() {
                Ok(v) if v > 0 && v <= MAX_SIDE => Some(v),
                _ => {
                    self.log_error(format!("保存失败：短边像素必须是 1–{MAX_SIDE} 的整数！"));
                    return;
                }
            }
        };
        if let Some(s) = new_short
            && let Err(e) = validate_output_dims(new_long, s)
        {
            self.log_error(format!("保存失败：{e}"));
            return;
        }

        if new_long == cur.long_edge && new_short == cur.short_edge && new_dpi == cur.dpi {
            self.logs
                .push(format!("ℹ 「{}」参数未修改，无需保存。", cur.label));
            return;
        }

        let new_spec = PresetSpec {
            id: cur.id,
            label: cur.label.clone(),
            long_edge: new_long,
            short_edge: new_short,
            dpi: new_dpi,
        };

        self.confirm_save = Some(PendingSaveConfirm {
            preset_id: cur.id,
            label: cur.label.clone(),
            old_text: cur.display_values(),
            new_long,
            new_short,
            new_dpi,
            new_text: new_spec.display_values(),
        });
    }

    fn commit_save_preset(&mut self, pending: PendingSaveConfirm) {
        if let Some(slot) = self.presets.iter_mut().find(|p| p.id == pending.preset_id) {
            slot.long_edge = pending.new_long;
            slot.short_edge = pending.new_short;
            slot.dpi = pending.new_dpi;
        }
        match save_presets(&self.config_path, &self.presets) {
            Ok(()) => {
                self.logs.push(format!(
                    "💾 已保存预设「{}」 -> {}（presets.json）",
                    pending.label, pending.new_text
                ));
            }
            Err(e) => {
                self.logs.push(format!("✗ {e}"));
            }
        }
        self.confirm_save = None;
        self.trim_logs();
    }

    fn refresh_scan(&mut self) {
        self.files = scan_images(&self.current_dir);
        self.logs
            .push(format!("↻ 重新扫描：发现 {} 张图片", self.files.len()));
        self.trim_logs();
    }

    fn pick_folder(&mut self) {
        if let Some(folder) = rfd::FileDialog::new()
            .set_directory(&self.current_dir)
            .set_title("选择图片所在文件夹")
            .pick_folder()
        {
            self.current_dir = folder;
            self.files = scan_images(&self.current_dir);
            self.logs.clear();
            self.logs.push(format!(
                "📁 已切换目录：{} ({} 张)",
                self.current_dir.display(),
                self.files.len()
            ));
        }
    }

    fn open_output_folder(&self) {
        let open_path = if self.split_orientation {
            let l = self.current_dir.join("横构图_已处理");
            let p = self.current_dir.join("竖构图_已处理");
            if l.exists() && p.exists() {
                self.current_dir.clone()
            } else if l.exists() {
                l
            } else if p.exists() {
                p
            } else {
                self.current_dir.clone()
            }
        } else {
            let d = self.current_dir.join("已处理");
            if d.exists() {
                d
            } else {
                self.current_dir.clone()
            }
        };
        let _ = Command::new("explorer").arg(open_path).spawn();
    }

    /// 所有提示统一写入底部日志列表，不再弹出通知横幅
    fn log_error(&mut self, msg: impl AsRef<str>) {
        self.logs.push(format!("✗ {}", msg.as_ref()));
        self.trim_logs();
    }

    fn start_job(&mut self, ctx: &egui::Context) {
        if self.files.is_empty() {
            self.log_error("当前目录里还没有找到支持的图片文件 (JPG/PNG/BMP/WebP)。");
            return;
        }

        let target_long = match self.long_edge_text.trim().parse::<u32>() {
            Ok(v) if v > 0 && v <= MAX_SIDE => v,
            _ => {
                self.log_error(format!("长边像素必须是 1–{MAX_SIDE} 的整数！"));
                return;
            }
        };

        let dpi = match self.dpi_text.trim().parse::<u32>() {
            Ok(v) if v > 0 && v <= MAX_DPI => v,
            _ => {
                self.log_error(format!("DPI 必须是 1–{MAX_DPI} 的整数！"));
                return;
            }
        };

        let is_auto = self.selected_preset == PresetId::CustomLongAuto;
        let target_short = if is_auto {
            None
        } else {
            match self.short_edge_text.trim().parse::<u32>() {
                Ok(v) if v > 0 && v <= MAX_SIDE => Some(v),
                _ => {
                    self.log_error(format!("短边像素必须是 1–{MAX_SIDE} 的整数！"));
                    return;
                }
            }
        };
        if let Some(s) = target_short
            && let Err(e) = validate_output_dims(target_long, s)
        {
            self.log_error(e);
            return;
        }

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.is_running = true;
        // 每次任务使用独立的取消标志：即使上一次任务被超时放弃，也不会被新任务重新置为未取消
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancel_started = None;
        self.close_when_idle = false;
        self.done_count = 0;
        self.ok_count = 0;
        self.err_count = 0;
        self.total_count = self.files.len();
        self.job_started = Some(Instant::now());
        self.status_banner = "高画质并行处理中...".to_string();
        self.logs.clear();
        self.logs.push(format!(
            "🚀 启动处理 · Lanczos3 高画质缩放 · JPEG 质量 {}% · 共 {} 张",
            self.jpeg_quality, self.total_count
        ));
        let bmp_count = self
            .files
            .iter()
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("bmp"))
            })
            .count();
        if bmp_count > 0 {
            self.logs.push(format!(
                "⚠ 包含 {bmp_count} 张 BMP：BMP 为无压缩格式，输出体积会很大，建议改用 JPG 或 PNG"
            ));
        }

        let config = JobConfig {
            input_dir: self.current_dir.clone(),
            files: self.files.clone(),
            target_long,
            target_short,
            dpi,
            split_orientation: self.split_orientation,
            jpeg_quality: self.jpeg_quality,
        };

        spawn_batch_job(config, tx, ctx.clone(), Arc::clone(&self.cancel_flag));
    }

    fn drain_events(&mut self) {
        let mut finished = false;
        let mut disconnected = false;
        if let Some(rx) = &self.rx {
            loop {
                match rx.try_recv() {
                    Ok(evt) => match evt {
                        WorkerEvent::ItemDone {
                            ok,
                            filename,
                            detail,
                        } => {
                            self.done_count += 1;
                            if ok {
                                self.ok_count += 1;
                                self.logs.push(format!("✓ {filename} · {detail}"));
                            } else {
                                self.err_count += 1;
                                self.logs.push(format!("✗ {filename} · {detail}"));
                            }
                        }
                        WorkerEvent::Finished {
                            success,
                            failed,
                            cancelled,
                            elapsed_ms,
                            output_hint,
                        } => {
                            finished = true;
                            let secs = elapsed_ms as f64 / 1000.0;
                            let fps = if secs > 0.001 {
                                (success + failed + cancelled) as f64 / secs
                            } else {
                                (success + failed + cancelled) as f64
                            };
                            if cancelled > 0 {
                                self.status_banner = format!(
                                    "已停止！成功 {success} · 失败 {failed} · 跳过 {cancelled} · {:.2}s",
                                    secs
                                );
                                self.logs.push(format!(
                                    "■ 任务已取消：成功 {success} 张 · 失败 {failed} 张 · 跳过 {cancelled} 张 · 耗时 {:.2}s",
                                    secs
                                ));
                            } else {
                                self.status_banner = format!(
                                    "完成！成功 {success} · 失败 {failed} · {:.2}s ({:.1} 张/秒)",
                                    secs, fps
                                );
                                self.logs.push(format!(
                                    "✦ 全部完成！成功 {success} 张 · 失败 {failed} 张 · 耗时 {:.2}s · 输出至「{}」",
                                    secs, output_hint
                                ));
                            }
                        }
                        WorkerEvent::FatalError(msg) => {
                            finished = true;
                            self.status_banner = "任务中止".to_string();
                            self.logs.push(format!("✗ 错误：{msg}"));
                        }
                    },
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        // 发送端被丢弃说明后台线程已结束却没有发送 Finished（例如意外中止）
                        if !finished {
                            disconnected = true;
                        }
                        break;
                    }
                }
            }
        }
        if disconnected {
            finished = true;
            self.status_banner = "后台线程意外中断".to_string();
            self.logs
                .push("✗ 后台处理线程意外中断，已自动解除“处理中”锁定".to_string());
        }
        if finished {
            self.is_running = false;
            self.cancel_started = None;
            self.rx = None;
            self.files = scan_images(&self.current_dir);
        }
        self.trim_logs();
    }

    fn is_keep_log_line(line: &str) -> bool {
        line.starts_with('✗') || line.starts_with('⚠')
    }

    /// 日志最多保留 200 条（普通记录）；超出时优先淘汰最旧的普通记录，并设 1000 条硬上限防止 UI 卡顿
    fn trim_logs(&mut self) {
        const SOFT_CAP: usize = 200;
        const HARD_CAP: usize = 1000;
        while self.logs.len() > SOFT_CAP {
            if let Some(pos) = self.logs.iter().position(|l| !Self::is_keep_log_line(l)) {
                self.logs.remove(pos);
            } else if self.logs.len() > HARD_CAP {
                self.logs.remove(0);
            } else {
                break;
            }
        }
    }

    fn export_log(&mut self) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = self.current_dir.join(format!("处理日志_{secs}.txt"));
        match fs::write(&path, self.logs.join("\r\n")) {
            Ok(()) => self.logs.push(format!("📄 已导出日志：{}", path.display())),
            Err(e) => self.log_error(format!("导出日志失败: {e}")),
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if let Some(item) = dropped.first()
            && !self.is_running
        {
            let path = item.path();
            if path.as_os_str().is_empty() {
                return;
            }
            let dir = if path.is_dir() {
                path.to_path_buf()
            } else if let Some(parent) = path.parent() {
                parent.to_path_buf()
            } else {
                return;
            };
            self.current_dir = dir;
            self.files = scan_images(&self.current_dir);
            self.logs.clear();
            self.logs.push(format!(
                "📥 已拖入目录：{} ({} 张)",
                self.current_dir.display(),
                self.files.len()
            ));
        }
    }

    fn show_save_confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.confirm_save.clone() else {
            return;
        };

        let mut do_confirm = false;
        let mut do_cancel = false;

        egui::Window::new("确认保存预设修改")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                Frame::NONE
                    .fill(Color32::from_rgba_premultiplied(248, 251, 255, 250))
                    .stroke(Stroke::new(2.0, C_INDIGO))
                    .corner_radius(CornerRadius::same(22))
                    .inner_margin(Margin::same(20))
                    .shadow(egui::Shadow {
                        offset: [0, 12],
                        blur: 32,
                        spread: 2,
                        color: Color32::from_rgba_premultiplied(60, 80, 140, 80),
                    }),
            )
            .show(ctx, |ui| {
                ui.set_min_width(340.0);
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);

                ui.label(
                    RichText::new(format!("确定要覆盖保存预设「{}」吗？", pending.label))
                        .size(14.5)
                        .strong()
                        .color(C_INK),
                );
                ui.label(
                    RichText::new(format!("原数值：{}", pending.old_text))
                        .size(12.5)
                        .color(C_SUB),
                );
                ui.label(
                    RichText::new(format!("新数值：{}", pending.new_text))
                        .size(12.5)
                        .strong()
                        .color(C_INDIGO),
                );
                ui.label(
                    RichText::new("修改将写入程序同目录的 presets.json，重启后依然生效。")
                        .size(11.5)
                        .color(C_SUB),
                );

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let confirm_resp = hero_gradient_capsule(ui, "确认保存", 104.0, 34.0, true);
                        if widget_activated(ui, &confirm_resp) {
                            do_confirm = true;
                        }
                        let cancel_resp = capsule_button(ui, "取消", 84.0, 34.0, false, true);
                        if widget_activated(ui, &cancel_resp) {
                            do_cancel = true;
                        }
                    });
                });
            });

        if !do_confirm && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            do_cancel = true;
        }
        if do_confirm {
            self.commit_save_preset(pending);
        } else if do_cancel {
            self.confirm_save = None;
        }
    }
}

impl eframe::App for PhotoResizerApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events();
        self.drain_update_events();
        self.handle_dropped_files(&ctx);
        if self.update_rx.is_some() {
            // 后台检查/下载更新期间保持 6Hz 轮询，及时刷新进度和横幅
            ctx.request_repaint_after(std::time::Duration::from_millis(160));
        }

        // 取消超时保护：正常情况下顺序调度会在当前图片完成后立即停止；
        // 若某张图片卡在底层解码/缩放超过 10 秒无法响应取消，强制结束等待，保证停止/关闭一定可用。
        if self.is_running
            && self.cancel_flag.load(Ordering::Relaxed)
            && let Some(t) = self.cancel_started
            && t.elapsed() >= std::time::Duration::from_secs(10)
        {
            self.is_running = false;
            self.cancel_started = None;
            self.rx = None;
            self.status_banner = "已强制停止".to_string();
            self.logs.push(
                "■ 已强制停止：后台任务 10 秒内未响应取消，已停止等待（最多只会完成当前这一张图片）"
                    .to_string(),
            );
            self.trim_logs();
        }

        // 关闭窗口时若任务仍在运行：第一次点击先请求取消并拦截关闭，等当前写入安全完成后自动退出；
        // 若用户再次点击关闭（close_when_idle 已置位），不再拦截，直接允许窗口退出。
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.is_running && !self.close_when_idle {
                self.cancel_flag.store(true, Ordering::Relaxed);
                self.cancel_started.get_or_insert_with(Instant::now);
                self.close_when_idle = true;
                self.status_banner = "正在停止并安全收尾…（再次点击关闭可强制退出）".to_string();
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.request_repaint();
            }
        } else if self.close_when_idle && !self.is_running {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.is_running && self.cancel_started.is_some() {
            // 取消等待期间持续重绘，确保超时保护能够触发
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }

        let full_rect = ui.max_rect();
        paint_youth_backdrop(ui.painter(), full_rect);

        let dirty = self.is_current_dirty();

        let modal_open = self.confirm_save.is_some() || self.update_prompt.is_some();
        egui::CentralPanel::default()
            .frame(Frame::NONE.inner_margin(Margin::same(18)))
            .show(ui, |ui| {
                // 小屏/高缩放时窗口可缩小，内容自动出现纵向滚动条
                egui::ScrollArea::vertical()
                    .id_salt("main_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if modal_open {
                            ui.disable();
                        }
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 12.0);

                        // ── 目录选择毛玻璃卡片 ──
                        glass_card(ui, |ui| {
                            // 第一行：说明文字 + 当前目录路径
                            ui.label(
                                RichText::new("工作目录（支持直接拖入文件夹）")
                                    .size(11.5)
                                    .color(C_SUB),
                            );
                            let dir_str = self.current_dir.to_string_lossy();
                            let short = shorten_path(&dir_str, 46);
                            ui.label(RichText::new(short).size(13.5).strong().color(C_INK))
                                .on_hover_text(dir_str.as_ref());

                            ui.add_space(6.0);

                            // 第二行：待处理数量（左）· 刷新（中）· 选择文件夹（右）
                            let row_h = 44.0;
                            let cell_w = ui.available_width() / 3.0;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                ui.allocate_ui_with_layout(
                                    Vec2::new(cell_w, row_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        draw_count_badge(
                                            ui,
                                            &format!("{} 张待处理", self.files.len()),
                                        );
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    Vec2::new(cell_w, row_h),
                                    Layout::top_down(Align::Center),
                                    |ui| {
                                        let refresh_w = 140.0_f32.min((cell_w - 8.0).max(96.0));
                                        let r = capsule_button(
                                            ui,
                                            "刷新",
                                            refresh_w,
                                            row_h,
                                            false,
                                            !self.is_running,
                                        );
                                        if widget_activated(ui, &r) {
                                            self.refresh_scan();
                                        }
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    Vec2::new(cell_w, row_h),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        let pick_w = 180.0_f32.min((cell_w - 4.0).max(120.0));
                                        let r = capsule_button(
                                            ui,
                                            "选择文件夹",
                                            pick_w,
                                            row_h,
                                            true,
                                            !self.is_running,
                                        );
                                        if widget_activated(ui, &r) {
                                            self.pick_folder();
                                        }
                                    },
                                );
                            });
                        });

                        // ── 更新下载进度横幅（仅在确认更新并下载时显示）──
                        if let UpdateNotice::Downloading {
                            tag,
                            downloaded,
                            total,
                        } = self.update_notice.clone()
                        {
                            Frame::NONE
                                .fill(Color32::from_rgba_premultiplied(224, 242, 254, 235))
                                .stroke(Stroke::new(1.5, C_CYAN))
                                .corner_radius(CornerRadius::same(20))
                                .inner_margin(Margin::symmetric(16, 10))
                                .show(ui, |ui| {
                                    let pct = if total > 0 {
                                        (downloaded as f32 / total as f32).clamp(0.0, 1.0)
                                    } else {
                                        0.0
                                    };
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "⬇ 正在下载更新 {tag} … {:.0}%（{:.1}/{:.1} MB）",
                                                pct * 100.0,
                                                downloaded as f64 / 1_048_576.0,
                                                total as f64 / 1_048_576.0
                                            ))
                                            .size(12.5)
                                            .strong()
                                            .color(C_INK),
                                        );
                                    });
                                    capsule_progress_bar(ui, pct);
                                });
                        }

                        // ── 常用尺寸预设胶囊网格（未选中态也有清晰胶囊边框）──
                        glass_card(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("常用尺寸预设")
                                        .size(13.5)
                                        .strong()
                                        .color(C_INK),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new("1寸/2寸 默认 1500 DPI · 微调后可点「保存」")
                                            .size(11.2)
                                            .color(C_SUB),
                                    );
                                });
                            });
                            ui.add_space(5.0);

                            let avail = ui.available_width();
                            let cols = 3usize;
                            let gap = 9.0;
                            let chip_w = (avail - gap * (cols as f32 - 1.0)) / cols as f32;
                            let chip_h = 48.0;

                            let presets_snapshot = self.presets.clone();
                            let mut clicked_spec: Option<PresetSpec> = None;

                            for chunk in presets_snapshot.chunks(cols) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for spec in chunk {
                                        let active = self.selected_preset == spec.id;
                                        let is_dirty = active && dirty;
                                        let chip_resp = preset_capsule_chip(
                                            ui,
                                            spec,
                                            chip_w,
                                            chip_h,
                                            active,
                                            is_dirty,
                                            !self.is_running,
                                        );
                                        if widget_activated(ui, &chip_resp) {
                                            clicked_spec = Some(spec.clone());
                                        }
                                    }
                                });
                            }

                            if let Some(spec) = clicked_spec {
                                self.apply_preset(&spec);
                            }
                        });

                        // ── 参数胶囊输入区（原 JPG 质量位置改为「保存」按钮）──
                        glass_card(ui, |ui| {
                            let is_auto = self.selected_preset == PresetId::CustomLongAuto;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;

                                ui.vertical(|ui| {
                                    ui.label(RichText::new("长边 (px)").size(11.5).color(C_SUB));
                                    pill_text_input(
                                        ui,
                                        &mut self.long_edge_text,
                                        114.0,
                                        !self.is_running,
                                    );
                                });

                                ui.vertical(|ui| {
                                    ui.label(RichText::new("短边 (px)").size(11.5).color(C_SUB));
                                    pill_text_input(
                                        ui,
                                        &mut self.short_edge_text,
                                        114.0,
                                        !self.is_running && !is_auto,
                                    );
                                });

                                ui.vertical(|ui| {
                                    ui.label(RichText::new("DPI").size(11.5).color(C_SUB));
                                    pill_text_input(ui, &mut self.dpi_text, 92.0, !self.is_running);
                                });

                                ui.with_layout(Layout::right_to_left(Align::BOTTOM), |ui| {
                                    let save_label = if dirty { "保存修改*" } else { "保存" };
                                    let save_enabled = !self.is_running && dirty;
                                    let save_resp = save_capsule_button(
                                        ui,
                                        save_label,
                                        112.0,
                                        33.0,
                                        save_enabled,
                                    )
                                    .on_hover_text(
                                        "将当前微调后的长边 / 短边 / DPI 永久保存到所选预设",
                                    );
                                    if widget_activated(ui, &save_resp) {
                                        self.request_save_preset();
                                    }
                                });
                            });

                            ui.add_space(7.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                ui.label(RichText::new("JPG 质量").size(11.5).color(C_SUB));
                                for (q, label, tip) in JPEG_QUALITY_OPTIONS {
                                    let active = self.jpeg_quality == *q;
                                    let q_resp = capsule_button(
                                        ui,
                                        label,
                                        112.0,
                                        30.0,
                                        active,
                                        !self.is_running,
                                    )
                                    .on_hover_text(*tip);
                                    if widget_activated(ui, &q_resp) && self.jpeg_quality != *q {
                                        self.jpeg_quality = *q;
                                        let saved = save_settings(
                                            &self.settings_path,
                                            &AppSettings { jpeg_quality: *q },
                                        );
                                        if let Err(e) = saved {
                                            self.log_error(e);
                                        }
                                    }
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let busy = self.update_rx.is_some();
                                    let checking =
                                        matches!(self.update_notice, UpdateNotice::Checking);
                                    let downloading = matches!(
                                        self.update_notice,
                                        UpdateNotice::Downloading { .. }
                                    );
                                    let label = if checking && busy {
                                        "检查中…"
                                    } else if downloading && busy {
                                        "更新中…"
                                    } else {
                                        "检查更新"
                                    };
                                    let check_resp = capsule_button(
                                        ui,
                                        label,
                                        86.0,
                                        30.0,
                                        false,
                                        !busy && !self.is_running,
                                    )
                                    .on_hover_text("从 GitHub 获取最新版本 Release");
                                    if widget_activated(ui, &check_resp) {
                                        self.start_check_update();
                                    }
                                });
                            });

                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                capsule_toggle_row(
                                    ui,
                                    &mut self.split_orientation,
                                    "区分横竖构图 → 分别保存到「横构图_已处理 / 竖构图_已处理」",
                                    !self.is_running,
                                );
                            });
                        });

                        // ── 核心行动胶囊按钮 + 打开输出目录 ──
                        ui.horizontal(|ui| {
                            let avail = ui.available_width();
                            let open_w = 112.0;
                            let run_w = (avail - open_w - 10.0).max(180.0);
                            let run_label = if self.is_running {
                                format!("处理中... {}/{}", self.done_count, self.total_count)
                            } else {
                                "🚀 开始处理".to_string()
                            };

                            let run_resp = hero_gradient_capsule(
                                ui,
                                &run_label,
                                run_w,
                                48.0,
                                !self.is_running,
                            );
                            if widget_activated(ui, &run_resp) {
                                self.start_job(&ctx);
                            }

                            if self.is_running {
                                let stop_resp =
                                    capsule_button(ui, "■ 停止处理", open_w, 48.0, false, true);
                                if widget_activated(ui, &stop_resp) {
                                    self.cancel_flag.store(true, Ordering::Relaxed);
                                    self.cancel_started.get_or_insert_with(Instant::now);
                                    self.status_banner = "正在停止并安全收尾…".to_string();
                                    ctx.request_repaint();
                                }
                            } else {
                                let open_resp =
                                    capsule_button(ui, "打开输出", open_w, 48.0, false, true);
                                if widget_activated(ui, &open_resp) {
                                    self.open_output_folder();
                                }
                            }
                        });

                        // ── 进度胶囊条 + 实时日志（所有通知统一只显示在日志列表里，不再弹出横幅）──
                        glass_card(ui, |ui| {
                            let progress = if self.total_count > 0 {
                                self.done_count as f32 / self.total_count as f32
                            } else {
                                0.0
                            };
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&self.status_banner)
                                        .size(12.5)
                                        .strong()
                                        .color(C_INK),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let export_resp =
                                        capsule_button(ui, "导出日志", 78.0, 24.0, false, true);
                                    if widget_activated(ui, &export_resp) {
                                        self.export_log();
                                    }
                                    let filter_resp = capsule_button(
                                        ui,
                                        "仅看失败",
                                        82.0,
                                        24.0,
                                        self.log_failures_only,
                                        true,
                                    );
                                    if widget_activated(ui, &filter_resp) {
                                        self.log_failures_only = !self.log_failures_only;
                                    }
                                    if self.is_running
                                        && let Some(st) = self.job_started
                                    {
                                        ui.label(
                                            RichText::new(format!(
                                                "{:.1}s",
                                                st.elapsed().as_secs_f32()
                                            ))
                                            .size(12.0)
                                            .color(C_SUB),
                                        );
                                    }
                                });
                            });
                            capsule_progress_bar(ui, progress);
                            ui.add_space(4.0);

                            egui::ScrollArea::vertical()
                                .max_height(110.0)
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    if self.log_failures_only
                                        && !self.logs.iter().any(|l| Self::is_keep_log_line(l))
                                    {
                                        ui.label(
                                            RichText::new("暂无失败或告警记录")
                                                .size(11.5)
                                                .color(C_SUB),
                                        );
                                    }
                                    for line in &self.logs {
                                        if self.log_failures_only && !Self::is_keep_log_line(line) {
                                            continue;
                                        }
                                        let color = if line.starts_with('✗') {
                                            Color32::from_rgb(225, 29, 72)
                                        } else if line.starts_with('✓') {
                                            Color32::from_rgb(5, 150, 105)
                                        } else {
                                            C_SUB
                                        };
                                        ui.label(RichText::new(line).size(11.5).color(color));
                                    }
                                });
                        });
                    });
            });

        // 二次保存确认弹窗
        self.show_save_confirm_modal(&ctx);
        // 新版本确认弹窗
        self.show_update_prompt(&ctx);

        // 巨大气泡提示（自动消失，用于“已是最新版本”等轻量反馈）
        if let Some((message, started)) = self.update_toast.clone() {
            const TOAST_SECS: f32 = 2.6;
            let elapsed = started.elapsed().as_secs_f32();
            if elapsed >= TOAST_SECS {
                self.update_toast = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(
                    ((TOAST_SECS - elapsed) * 1000.0).min(200.0) as u64,
                ));
                egui::Area::new(egui::Id::unique("update_big_toast"))
                    .order(egui::Order::Foreground)
                    .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, 70.0))
                    .interactable(false)
                    .show(&ctx, |ui| {
                        Frame::NONE
                            .fill(Color32::from_rgb(255, 255, 255))
                            .stroke(Stroke::new(2.5, C_INDIGO))
                            .corner_radius(CornerRadius::same(34))
                            .inner_margin(Margin::symmetric(38, 24))
                            .shadow(egui::Shadow {
                                offset: [0, 12],
                                blur: 34,
                                spread: 0,
                                color: Color32::from_rgba_premultiplied(70, 90, 170, 90),
                            })
                            .show(ui, |ui| {
                                ui.label(RichText::new(message).size(25.0).strong().color(C_INK));
                            });
                    });
            }
        }
    }
}

mod widgets;
use widgets::*;
