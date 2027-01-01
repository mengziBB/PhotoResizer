use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Mesh, Pos2, Rect,
    RichText, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
};

use crate::model::{
    JobConfig, PresetId, PresetSpec, WorkerEvent, load_presets, presets_config_path, save_presets,
};
use crate::processor::{scan_images, spawn_batch_job};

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

// JPG 输出质量档位（默认 90：画质与体积的平衡点）
const DEFAULT_JPEG_QUALITY: u8 = 90;
const JPEG_QUALITY_OPTIONS: &[(u8, &str, &str)] = &[
    (80, "标准 80", "文件最小，适合屏幕浏览、社交分享；放大细看有轻微压缩痕迹"),
    (90, "推荐 90", "画质与体积黄金平衡（默认）：日常冲印与高清屏观看几乎无损"),
    (100, "极限 100", "保留全部细节与原图噪点，文件最大（体积可能膨胀 2–4 倍）"),
];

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
    presets: Vec<PresetSpec>,
    selected_preset: PresetId,
    long_edge_text: String,
    short_edge_text: String,
    dpi_text: String,
    split_orientation: bool,
    jpeg_quality: u8,

    confirm_save: Option<PendingSaveConfirm>,

    is_running: bool,
    rx: Option<Receiver<WorkerEvent>>,
    done_count: usize,
    ok_count: usize,
    err_count: usize,
    total_count: usize,
    job_started: Option<Instant>,
    status_banner: String,
    logs: Vec<String>,
}

impl PhotoResizerApp {
    pub fn new(initial_dir: PathBuf) -> Self {
        let config_path = presets_config_path();
        let presets = load_presets(&config_path);
        let default_preset = presets[0].clone();
        let files = scan_images(&initial_dir);
        let initial_log = format!(
            "✦ 就绪 · 检测到 {} 张图片 · 16位线性光 Lanczos3 · JPEG 质量 {}%",
            files.len(),
            DEFAULT_JPEG_QUALITY,
        );
        Self {
            current_dir: initial_dir,
            files,
            config_path,
            presets,
            selected_preset: default_preset.id,
            long_edge_text: default_preset.long_edge.to_string(),
            short_edge_text: default_preset.short_edge.unwrap_or(900).to_string(),
            dpi_text: default_preset.dpi.to_string(),
            split_orientation: false,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
            confirm_save: None,
            is_running: false,
            rx: None,
            done_count: 0,
            ok_count: 0,
            err_count: 0,
            total_count: 0,
            job_started: None,
            status_banner: "等待启动".to_string(),
            logs: vec![initial_log],
        }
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
            Ok(v) if v > 0 => v,
            _ => {
                self.log_error("保存失败：长边像素必须是大于 0 的整数！");
                return;
            }
        };

        let new_dpi = match self.dpi_text.trim().parse::<u32>() {
            Ok(v) if v > 0 => v,
            _ => {
                self.log_error("保存失败：DPI 必须是大于 0 的整数！");
                return;
            }
        };

        let new_short = if cur.short_edge.is_none() {
            None
        } else {
            match self.short_edge_text.trim().parse::<u32>() {
                Ok(v) if v > 0 => Some(v),
                _ => {
                    self.log_error("保存失败：短边像素必须是大于 0 的整数！");
                    return;
                }
            }
        };

        if new_long == cur.long_edge && new_short == cur.short_edge && new_dpi == cur.dpi {
            self.logs.push(format!("ℹ 「{}」参数未修改，无需保存。", cur.label));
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
        self.logs.push(format!("↻ 重新扫描：发现 {} 张图片", self.files.len()));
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
            if d.exists() { d } else { self.current_dir.clone() }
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
            Ok(v) if v > 0 => v,
            _ => {
                self.log_error("长边像素必须是大于 0 的整数！");
                return;
            }
        };

        let dpi = match self.dpi_text.trim().parse::<u32>() {
            Ok(v) if v > 0 => v,
            _ => {
                self.log_error("DPI 必须是大于 0 的整数！");
                return;
            }
        };

        let is_auto = self.selected_preset == PresetId::CustomLongAuto;
        let target_short = if is_auto {
            None
        } else {
            match self.short_edge_text.trim().parse::<u32>() {
                Ok(v) if v > 0 => Some(v),
                _ => {
                    self.log_error("短边像素必须是大于 0 的整数！");
                    return;
                }
            }
        };

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.is_running = true;
        self.done_count = 0;
        self.ok_count = 0;
        self.err_count = 0;
        self.total_count = self.files.len();
        self.job_started = Some(Instant::now());
        self.status_banner = "高画质并行处理中...".to_string();
        self.logs.clear();
        self.logs.push(format!(
            "🚀 启动处理 · 16位线性光 Lanczos3 · JPEG 质量 {}% · 共 {} 张",
            self.jpeg_quality,
            self.total_count
        ));

        let config = JobConfig {
            input_dir: self.current_dir.clone(),
            files: self.files.clone(),
            target_long,
            target_short,
            dpi,
            split_orientation: self.split_orientation,
            jpeg_quality: self.jpeg_quality,
        };

        spawn_batch_job(config, tx, ctx.clone());
    }

    fn drain_events(&mut self) {
        let mut finished = false;
        if let Some(rx) = &self.rx {
            while let Ok(evt) = rx.try_recv() {
                match evt {
                    WorkerEvent::ItemDone { ok, filename, detail } => {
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
                        elapsed_ms,
                        output_hint,
                    } => {
                        finished = true;
                        let secs = elapsed_ms as f64 / 1000.0;
                        let fps = if secs > 0.001 {
                            (success + failed) as f64 / secs
                        } else {
                            (success + failed) as f64
                        };
                        self.status_banner = format!(
                            "完成！成功 {success} · 失败 {failed} · {:.2}s ({:.1} 张/秒)",
                            secs, fps
                        );
                        self.logs.push(format!(
                            "✦ 全部完成！成功 {success} 张 · 失败 {failed} 张 · 耗时 {:.2}s · 输出至「{}」",
                            secs, output_hint
                        ));
                    }
                    WorkerEvent::FatalError(msg) => {
                        finished = true;
                        self.status_banner = "任务中止".to_string();
                        self.logs.push(format!("✗ 错误：{msg}"));
                    }
                }
            }
        }
        if finished {
            self.is_running = false;
            self.rx = None;
            self.files = scan_images(&self.current_dir);
        }
        self.trim_logs();
    }

    fn trim_logs(&mut self) {
        if self.logs.len() > 200 {
            let drop_n = self.logs.len() - 200;
            self.logs.drain(0..drop_n);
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
                        if hero_gradient_capsule(ui, "确认保存", 104.0, 34.0, true).clicked() {
                            do_confirm = true;
                        }
                        if capsule_button(ui, "取消", 84.0, 34.0, false, true).clicked() {
                            do_cancel = true;
                        }
                    });
                });
            });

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
        self.handle_dropped_files(&ctx);

        let full_rect = ui.max_rect();
        paint_youth_backdrop(ui.painter(), full_rect);

        let dirty = self.is_current_dirty();

        let modal_open = self.confirm_save.is_some();
        egui::CentralPanel::default()
            .frame(Frame::NONE.inner_margin(Margin::same(18)))
            .show(ui, |ui| {
                if modal_open {
                    ui.disable();
                }
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 12.0);

                // ── 目录选择毛玻璃卡片 ──
                glass_card(ui, |ui| {
                    // 第一行：说明文字 + 当前目录路径
                    ui.label(RichText::new("工作目录（支持直接拖入文件夹）").size(11.5).color(C_SUB));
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
                                draw_count_badge(ui, &format!("{} 张待处理", self.files.len()));
                            },
                        );
                        ui.allocate_ui_with_layout(
                            Vec2::new(cell_w, row_h),
                            Layout::top_down(Align::Center),
                            |ui| {
                                if capsule_button(ui, "刷新", 140.0, row_h, false, !self.is_running).clicked() {
                                    self.refresh_scan();
                                }
                            },
                        );
                        ui.allocate_ui_with_layout(
                            Vec2::new(cell_w, row_h),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                if capsule_button(ui, "选择文件夹", 180.0, row_h, true, !self.is_running).clicked() {
                                    self.pick_folder();
                                }
                            },
                        );
                    });
                });

                // ── 常用尺寸预设胶囊网格（未选中态也有清晰胶囊边框）──
                glass_card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("常用尺寸预设").size(13.5).strong().color(C_INK));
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
                                if preset_capsule_chip(
                                    ui,
                                    spec,
                                    chip_w,
                                    chip_h,
                                    active,
                                    is_dirty,
                                    !self.is_running,
                                )
                                .clicked()
                                {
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
                            pill_text_input(ui, &mut self.long_edge_text, 114.0, !self.is_running);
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
                            if save_capsule_button(ui, save_label, 112.0, 33.0, save_enabled)
                                .on_hover_text("将当前微调后的长边 / 短边 / DPI 永久保存到所选预设")
                                .clicked()
                            {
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
                            if capsule_button(ui, label, 112.0, 30.0, active, !self.is_running)
                                .on_hover_text(*tip)
                                .clicked()
                            {
                                self.jpeg_quality = *q;
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        Frame::NONE
                            .fill(Color32::from_rgb(236, 244, 255))
                            .stroke(Stroke::new(1.5, CHIP_UNSELECTED_BORDER))
                            .corner_radius(CornerRadius::same(24))
                            .inner_margin(Margin::symmetric(14, 9))
                            .show(ui, |ui| {
                                let _ = capsule_toggle(
                                    ui,
                                    &mut self.split_orientation,
                                    "区分横竖构图 → 分别保存到「横构图_已处理 / 竖构图_已处理」",
                                    !self.is_running,
                                );
                            });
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

                    if hero_gradient_capsule(ui, &run_label, run_w, 48.0, !self.is_running).clicked() {
                        self.start_job(&ctx);
                    }

                    if capsule_button(ui, "打开输出", open_w, 48.0, false, true).clicked() {
                        self.open_output_folder();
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
                        ui.label(RichText::new(&self.status_banner).size(12.5).strong().color(C_INK));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if self.is_running
                                && let Some(st) = self.job_started
                            {
                                ui.label(
                                    RichText::new(format!("{:.1}s", st.elapsed().as_secs_f32()))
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
                            for line in &self.logs {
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

        // 二次保存确认弹窗
        self.show_save_confirm_modal(&ctx);
    }
}

fn paint_youth_backdrop(painter: &egui::Painter, rect: Rect) {
    let mut mesh = Mesh::default();
    let tl = Color32::from_rgb(224, 244, 255);
    let tr = Color32::from_rgb(235, 233, 255);
    let br = Color32::from_rgb(255, 229, 242);
    let bl = Color32::from_rgb(220, 248, 244);

    mesh.colored_vertex(rect.left_top(), tl);
    mesh.colored_vertex(rect.right_top(), tr);
    mesh.colored_vertex(rect.right_bottom(), br);
    mesh.colored_vertex(rect.left_bottom(), bl);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));

    let orb1 = Pos2::new(rect.left() + rect.width() * 0.14, rect.top() + rect.height() * 0.16);
    let orb2 = Pos2::new(rect.left() + rect.width() * 0.88, rect.top() + rect.height() * 0.24);
    let orb3 = Pos2::new(rect.left() + rect.width() * 0.78, rect.top() + rect.height() * 0.86);
    let orb4 = Pos2::new(rect.left() + rect.width() * 0.20, rect.top() + rect.height() * 0.82);

    painter.circle_filled(orb1, 130.0, Color32::from_rgba_premultiplied(125, 211, 252, 55));
    painter.circle_filled(orb2, 115.0, Color32::from_rgba_premultiplied(244, 114, 182, 48));
    painter.circle_filled(orb3, 145.0, Color32::from_rgba_premultiplied(167, 139, 250, 44));
    painter.circle_filled(orb4, 100.0, Color32::from_rgba_premultiplied(110, 231, 183, 46));
}

fn glass_card(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    Frame::NONE
        .fill(GLASS_CARD)
        .stroke(Stroke::new(1.5, GLASS_BORDER))
        .corner_radius(CornerRadius::same(22))
        .inner_margin(Margin::symmetric(16, 12))
        .shadow(egui::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_rgba_premultiplied(120, 140, 200, 32),
        })
        .show(ui, add_contents);
}

fn draw_count_badge(ui: &mut Ui, text: &str) {
    Frame::NONE
        .fill(Color32::from_rgb(224, 242, 254))
        .stroke(Stroke::new(1.5, Color32::from_rgb(125, 190, 240)))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(13.0).strong().color(Color32::from_rgb(2, 132, 199)));
        });
}

fn capsule_button(
    ui: &mut Ui,
    label: &str,
    width: f32,
    height: f32,
    accent: bool,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    let painter = ui.painter();

    let (fill, stroke_col, text_col) = if !enabled {
        (
            Color32::from_rgb(235, 240, 248),
            Color32::from_rgb(195, 207, 224),
            Color32::from_rgb(148, 163, 184),
        )
    } else if accent {
        let base = if resp.hovered() {
            Color32::from_rgb(59, 130, 246)
        } else {
            C_INDIGO
        };
        (base, Color32::from_rgba_premultiplied(255, 255, 255, 210), Color32::WHITE)
    } else {
        let base = if resp.hovered() { GLASS_PILL_HOVER } else { GLASS_PILL };
        (base, CHIP_UNSELECTED_BORDER, C_INK)
    };

    let radius = CornerRadius::same((height / 2.0) as u8);
    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(rect, radius, Stroke::new(1.5, stroke_col), StrokeKind::Inside);
    let font_size = if height >= 40.0 { 15.5 } else { 13.0 };
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(font_size),
        text_col,
    );
    resp
}

fn save_capsule_button(
    ui: &mut Ui,
    label: &str,
    width: f32,
    height: f32,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    let painter = ui.painter();
    let radius = CornerRadius::same((height / 2.0) as u8);

    if enabled {
        let (l, r) = if resp.hovered() {
            (Color32::from_rgb(245, 158, 11), Color32::from_rgb(244, 114, 182))
        } else {
            (C_AMBER, C_PINK)
        };
        paint_horizontal_gradient_pill(painter, rect, l, r, radius);
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.8, Color32::WHITE),
            StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(13.0),
            Color32::WHITE,
        );
    } else {
        painter.rect_filled(rect, radius, Color32::from_rgb(233, 239, 248));
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.5, Color32::from_rgb(186, 200, 224)),
            StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(13.0),
            Color32::from_rgb(138, 154, 180),
        );
    }
    resp
}

fn preset_capsule_chip(
    ui: &mut Ui,
    spec: &PresetSpec,
    width: f32,
    height: f32,
    selected: bool,
    dirty: bool,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    let painter = ui.painter();
    let radius = CornerRadius::same((height / 2.0) as u8);
    let title = if dirty {
        format!("{}*", spec.label)
    } else {
        spec.label.clone()
    };
    let sub = spec.sub_label();

    if selected {
        paint_horizontal_gradient_pill(painter, rect, C_CYAN, C_INDIGO, radius);
        let stroke_col = if dirty { C_AMBER } else { Color32::WHITE };
        painter.rect_stroke(rect, radius, Stroke::new(2.2, stroke_col), StrokeKind::Inside);
        painter.text(
            Pos2::new(rect.center().x, rect.center().y - 7.5),
            Align2::CENTER_CENTER,
            &title,
            FontId::proportional(13.5),
            Color32::WHITE,
        );
        painter.text(
            Pos2::new(rect.center().x, rect.center().y + 9.0),
            Align2::CENTER_CENTER,
            &sub,
            FontId::proportional(10.0),
            Color32::from_rgba_premultiplied(240, 249, 255, 240),
        );
    } else {
        // 未选中态也使用清晰饱满的蓝白胶囊底色 + 1.8px 明显描边
        let fill = if resp.hovered() && enabled {
            CHIP_UNSELECTED_HOVER
        } else {
            CHIP_UNSELECTED_BG
        };
        let border = if resp.hovered() && enabled {
            C_CYAN
        } else {
            CHIP_UNSELECTED_BORDER
        };
        painter.rect_filled(rect, radius, fill);
        painter.rect_stroke(rect, radius, Stroke::new(1.8, border), StrokeKind::Inside);
        painter.text(
            Pos2::new(rect.center().x, rect.center().y - 7.5),
            Align2::CENTER_CENTER,
            &title,
            FontId::proportional(13.0),
            if enabled { C_INK } else { C_SUB },
        );
        painter.text(
            Pos2::new(rect.center().x, rect.center().y + 9.0),
            Align2::CENTER_CENTER,
            &sub,
            FontId::proportional(10.0),
            C_SUB,
        );
    }

    resp
}

fn hero_gradient_capsule(
    ui: &mut Ui,
    label: &str,
    width: f32,
    height: f32,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    let painter = ui.painter();
    let radius = CornerRadius::same((height / 2.0) as u8);

    let (c_left, c_right) = if !enabled {
        (Color32::from_rgb(148, 163, 184), Color32::from_rgb(191, 203, 224))
    } else if resp.is_pointer_button_down_on() {
        (Color32::from_rgb(37, 99, 235), Color32::from_rgb(219, 39, 119))
    } else if resp.hovered() {
        (Color32::from_rgb(56, 189, 248), Color32::from_rgb(244, 114, 182))
    } else {
        (C_INDIGO, C_PINK)
    };

    paint_horizontal_gradient_pill(painter, rect, c_left, c_right, radius);
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(2.0, Color32::from_rgba_premultiplied(255, 255, 255, 235)),
        StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(15.5),
        Color32::WHITE,
    );
    resp
}

fn paint_horizontal_gradient_pill(
    painter: &egui::Painter,
    rect: Rect,
    left: Color32,
    right: Color32,
    _radius: CornerRadius,
) {
    let r = (rect.height() * 0.5).min(rect.width() * 0.5);
    let cy = rect.center().y;
    let lx = rect.left() + r;
    let rx = rect.right() - r;

    painter.circle_filled(Pos2::new(lx, cy), r, left);
    painter.circle_filled(Pos2::new(rx, cy), r, right);

    if rx > lx {
        let mut mesh = Mesh::default();
        mesh.colored_vertex(Pos2::new(lx, rect.top()), left);
        mesh.colored_vertex(Pos2::new(rx, rect.top()), right);
        mesh.colored_vertex(Pos2::new(rx, rect.bottom()), right);
        mesh.colored_vertex(Pos2::new(lx, rect.bottom()), left);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(Shape::mesh(mesh));
    }
}

fn pill_text_input(ui: &mut Ui, text: &mut String, width: f32, enabled: bool) -> bool {
    let mut changed = false;
    Frame::NONE
        .fill(if enabled {
            Color32::from_rgba_premultiplied(255, 255, 255, 240)
        } else {
            Color32::from_rgba_premultiplied(235, 240, 248, 175)
        })
        .stroke(Stroke::new(
            1.5,
            if enabled {
                CHIP_UNSELECTED_BORDER
            } else {
                Color32::from_rgb(203, 213, 225)
            },
        ))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            changed = ui
                .add_enabled(
                    enabled,
                    egui::TextEdit::singleline(text)
                        .desired_width(width - 24.0)
                        .frame(Frame::NONE)
                        .font(FontId::proportional(13.0))
                        .text_color(C_INK),
                )
                .changed();
        });
    changed
}

fn capsule_toggle(ui: &mut Ui, value: &mut bool, label: &str, enabled: bool) -> egui::Response {
    let desired = Vec2::new(56.0, 30.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    ui.spacing_mut().item_spacing.x = 10.0;
    let (rect, mut resp) = ui.allocate_exact_size(desired, sense);
    if resp.clicked() && enabled {
        *value = !*value;
        resp.mark_changed();
    }
    let radius = CornerRadius::same(15);
    let bg = if *value {
        C_MINT
    } else {
        Color32::from_rgb(180, 196, 220)
    };
    ui.painter().rect_filled(rect, radius, bg);
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.6, Color32::WHITE),
        StrokeKind::Inside,
    );
    let knob_x = if *value {
        rect.right() - 15.0
    } else {
        rect.left() + 15.0
    };
    ui.painter()
        .circle_filled(Pos2::new(knob_x, rect.center().y), 11.0, Color32::WHITE);
    ui.label(
        RichText::new(label)
            .size(14.5)
            .strong()
            .color(if enabled { C_INK } else { C_SUB }),
    );
    resp
}

fn capsule_progress_bar(ui: &mut Ui, progress: f32) {
    let height = 10.0;
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let radius = CornerRadius::same(5);
    ui.painter()
        .rect_filled(rect, radius, Color32::from_rgba_premultiplied(219, 234, 254, 220));
    let p = progress.clamp(0.0, 1.0);
    if p > 0.0 {
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new((rect.width() * p).max(10.0), height));
        paint_horizontal_gradient_pill(ui.painter(), fill_rect, C_CYAN, C_PINK, radius);
    }
}

fn shorten_path(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max_chars {
        return path.to_string();
    }
    let keep = (max_chars - 3) / 2;
    let head: String = chars[..keep].iter().collect();
    let tail: String = chars[chars.len() - keep..].iter().collect();
    format!("{head}...{tail}")
}
