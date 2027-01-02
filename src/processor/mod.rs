use std::fs::{self, File};
use std::io::{BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use fast_image_resize::images::Image as FirImage;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::jpeg::{JpegEncoder, PixelDensity};
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::{ColorType, DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageReader};

use crate::model::{JobConfig, WorkerEvent, validate_output_dims};

const SUPPORTED_EXTS: &[&str] = &["jpg", "jpeg", "png", "bmp", "webp"];
const IO_BUF_SIZE: usize = 1024 * 1024; // 1 MiB 顺序写缓冲
const MAX_INPUT_SIDE: u32 = 30000; // 单张输入图片最大边长，防止异常尺寸耗尽内存
const MAX_INPUT_ALLOC: u64 = 1024 * 1024 * 1024; // 单张图片解码最大分配 1 GiB
const MAX_INPUT_FILE_BYTES: u64 = 256 * 1024 * 1024; // 单个输入文件体积上限 256 MB，防止异常大文件耗尽内存
// JPEG / 有损 WebP 质量由 JobConfig.jpeg_quality 传入（界面默认 90，可在设置中调整）
const REPAINT_THROTTLE_MS: u64 = 33;

mod color;
mod encode;
use color::*;
use encode::*;

struct ThreadScratch {
    resizer: Resizer,
    read_buf: Vec<u8>,
    lin_src: Vec<u8>,
    lin_dst: Vec<u8>,
    dst_srgb: Vec<u8>,
    canvas_buf: Vec<u8>,
    enc_buf: Vec<u8>,
}

impl ThreadScratch {
    fn new() -> Self {
        // 初始只保留极小容量，真正需要时由 ensure_len 按实际图片尺寸惰性增长
        Self {
            resizer: Resizer::new(),
            read_buf: Vec::with_capacity(128 * 1024),
            lin_src: Vec::new(),
            lin_dst: Vec::new(),
            dst_srgb: Vec::new(),
            canvas_buf: Vec::new(),
            enc_buf: Vec::new(),
        }
    }

    /// 释放全部大缓冲（批次结束时由每个 Rayon 线程调用）
    fn release(&mut self) {
        self.read_buf = Vec::new();
        self.lin_src = Vec::new();
        self.lin_dst = Vec::new();
        self.dst_srgb = Vec::new();
        self.canvas_buf = Vec::new();
        self.enc_buf = Vec::new();
    }
}

static LAST_REPAINT_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn throttled_repaint(ctx: &eframe::egui::Context) {
    let now = now_ms();
    let prev = LAST_REPAINT_MS.load(Ordering::Relaxed);
    if now.saturating_sub(prev) >= REPAINT_THROTTLE_MS
        && LAST_REPAINT_MS
            .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        ctx.request_repaint();
    }
}

/// 自然排序：忽略大小写，数字段按数值比较（IMG_2 排在 IMG_10 前面）
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let a = a.to_lowercase();
    let b = b.to_lowercase();
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let si = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let na = a[si..i].trim_start_matches('0');
            let nb = b[sj..j].trim_start_matches('0');
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ord = ab[i].cmp(&bb[j]);
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        }
    }
    (ab.len() - i).cmp(&(bb.len() - j))
}

/// 扫描指定文件夹（不递归）内的支持图片，按不区分大小写的自然顺序排序
pub fn scan_images(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let lower = ext.to_ascii_lowercase();
        if SUPPORTED_EXTS.contains(&lower.as_str()) {
            files.push(path);
        }
    }
    files.sort_by(|a, b| {
        let an = a.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|s| s.to_str()).unwrap_or("");
        natural_cmp(an, bn).then_with(|| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()))
    });
    files
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知内部错误".to_string()
    }
}

/// 仅在容量不足时尝试扩容；分配失败返回 Err 而不是直接 abort
fn ensure_len(buf: &mut Vec<u8>, need: usize, what: &str) -> Result<(), String> {
    if buf.len() < need {
        buf.try_reserve(need - buf.len()).map_err(|_| {
            format!(
                "内存不足，无法分配{what}（需要 {:.1} MB）",
                need as f64 / 1_048_576.0
            )
        })?;
        buf.resize(need, 0);
    }
    Ok(())
}

fn sort_files_lpt(files: &mut [PathBuf]) {
    files.sort_by_cached_key(|p| std::cmp::Reverse(fs::metadata(p).map(|m| m.len()).unwrap_or(0)));
}

/// 后台批处理：外层顺序调度每张图片，让 fast_image_resize 内部 Rayon 线程池用满所有核心。
/// 避免外层 Rayon par_iter 与缩放库内部 Rayon par_iter 嵌套并行导致的线程饥饿/死锁。
/// `cancel` 置为 true 后，尚未开始处理的图片会被跳过，正在写入的图片会安全写完。
pub fn spawn_batch_job(
    mut config: JobConfig,
    tx: Sender<WorkerEvent>,
    ctx: eframe::egui::Context,
    cancel: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        // 顶层兜底：即使任务线程本身意外 panic，也必须通知 UI，绝不让界面永远停在“处理中”
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_batch_job(&mut config, &tx, &ctx, &cancel);
        }));
        if let Err(payload) = result {
            let _ = tx.send(WorkerEvent::FatalError(format!(
                "处理线程异常中止: {}",
                panic_payload_message(&*payload)
            )));
            ctx.request_repaint();
        }
    });
}

fn run_batch_job(
    config: &mut JobConfig,
    tx: &Sender<WorkerEvent>,
    ctx: &eframe::egui::Context,
    cancel: &AtomicBool,
) {
    // 预先初始化 sRGB 线性查找表，避免线程启动竞争
    let _ = srgb_to_linear_lut();
    let _ = linear_to_srgb_lut();

    let started = Instant::now();
    LAST_REPAINT_MS.store(0, Ordering::Relaxed);

    let (landscape_dir, portrait_dir, default_dir) = if config.split_orientation {
        let l = config.input_dir.join("横构图_已处理");
        let p = config.input_dir.join("竖构图_已处理");
        let created = fs::create_dir_all(&l).and_then(|_| fs::create_dir_all(&p));
        if let Err(e) = created {
            let _ = tx.send(WorkerEvent::FatalError(format!("无法创建输出文件夹: {e}")));
            ctx.request_repaint();
            return;
        }
        (Some(l), Some(p), None)
    } else {
        let d = config.input_dir.join("已处理");
        if let Err(e) = fs::create_dir_all(&d) {
            let _ = tx.send(WorkerEvent::FatalError(format!("无法创建输出文件夹: {e}")));
            ctx.request_repaint();
            return;
        }
        (None, None, Some(d))
    };

    sort_files_lpt(&mut config.files);

    // 顺序调度，单线程独占一份缓冲；无 thread_local/RefCell，编译期杜绝重入借用
    let mut scratch = ThreadScratch::new();

    // 结果状态：1 = 成功，0 = 失败，2 = 已取消跳过
    let mut results: Vec<u8> = Vec::with_capacity(config.files.len());
    for path in &config.files {
        if cancel.load(Ordering::Relaxed) {
            results.push(2);
            continue;
        }
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();

        // 单张图片隔离：即使解码器或某处意外 panic，也只记录该图片失败
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            process_single_image(
                path,
                config,
                landscape_dir.as_deref(),
                portrait_dir.as_deref(),
                default_dir.as_deref(),
                &mut scratch,
            )
        }));
        let process_res = match caught {
            Ok(r) => r,
            Err(payload) => {
                // 丢弃可能处于半更新状态的缓冲；顺序独占 &mut，不存在二次借用 panic
                scratch.release();
                Err(format!(
                    "内部错误（已隔离，不影响其他图片）: {}",
                    panic_payload_message(&*payload)
                ))
            }
        };

        match process_res {
            Ok(detail) => {
                let _ = tx.send(WorkerEvent::ItemDone {
                    ok: true,
                    filename,
                    detail,
                });
                throttled_repaint(ctx);
                results.push(1);
            }
            Err(err) => {
                let _ = tx.send(WorkerEvent::ItemDone {
                    ok: false,
                    filename,
                    detail: err,
                });
                throttled_repaint(ctx);
                results.push(0);
            }
        }
    }

    // 批次结束：释放缓冲
    scratch.release();

    let success = results.iter().filter(|&&v| v == 1).count();
    let failed = results.iter().filter(|&&v| v == 0).count();
    let cancelled = results.iter().filter(|&&v| v == 2).count();
    let output_hint = if config.split_orientation {
        "横构图_已处理 / 竖构图_已处理".to_string()
    } else {
        "已处理".to_string()
    };

    let _ = tx.send(WorkerEvent::Finished {
        success,
        failed,
        cancelled,
        elapsed_ms: started.elapsed().as_millis(),
        output_hint,
    });
    ctx.request_repaint();
}

fn process_single_image(
    img_path: &Path,
    config: &JobConfig,
    landscape_dir: Option<&Path>,
    portrait_dir: Option<&Path>,
    default_dir: Option<&Path>,
    scratch: &mut ThreadScratch,
) -> Result<String, String> {
    scratch.read_buf.clear();
    let mut file = File::open(img_path).map_err(|e| format!("打开失败: {e}"))?;
    if let Ok(meta) = file.metadata() {
        let file_len = meta.len();
        if file_len > MAX_INPUT_FILE_BYTES {
            return Err(format!(
                "文件过大：{:.1} MB，超过单文件上限 {} MB，已跳过",
                file_len as f64 / 1_048_576.0,
                MAX_INPUT_FILE_BYTES / 1_048_576
            ));
        }
        let len = file_len as usize;
        // 只预留容量，绝不改变 len：read_buf 已被 clear，read_to_end 从 0 位置写入
        if scratch.read_buf.capacity() < len {
            scratch
                .read_buf
                .try_reserve(len - scratch.read_buf.len())
                .map_err(|_| {
                    format!(
                        "内存不足，无法分配文件读取缓冲（需要 {:.1} MB）",
                        len as f64 / 1_048_576.0
                    )
                })?;
        }
    }
    file.read_to_end(&mut scratch.read_buf)
        .map_err(|e| format!("读取失败: {e}"))?;

    let mut reader = ImageReader::new(Cursor::new(scratch.read_buf.as_slice()))
        .with_guessed_format()
        .map_err(|e| format!("识别格式失败: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_INPUT_SIDE);
    limits.max_image_height = Some(MAX_INPUT_SIDE);
    limits.max_alloc = Some(MAX_INPUT_ALLOC);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("创建解码器失败: {e}"))?;
    // 提取原图 ICC 与 EXIF ColorSpace（无 ICC 时用于判断 Adobe RGB）及 EXIF 方向
    let exif_color_space = decoder
        .exif_metadata()
        .ok()
        .flatten()
        .and_then(|exif| parse_exif_colorspace(&exif));
    let icc_profile = decoder.icc_profile().ok().flatten();
    let orientation = decoder.orientation().ok();
    let mut decoded = DynamicImage::from_decoder(decoder).map_err(|e| format!("解码失败: {e}"))?;
    if let Some(o) = orientation {
        decoded.apply_orientation(o);
    }
    let decoded_color = decoded.color();
    let is_rgb8 = decoded_color == image::ColorType::Rgb8;
    let has_alpha = decoded_color.has_alpha();

    let (orig_w, orig_h, mut owned_rgb) = flatten_to_white_rgb(decoded)?;
    if orig_w == 0 || orig_h == 0 {
        return Err("图片尺寸无效".to_string());
    }

    // 没有 ICC 但 EXIF 标记为 Adobe RGB 时，先转换到 sRGB，避免整个流程按 sRGB 解析造成偏色
    let mut exif_color_note: &'static str = "";
    if icc_profile.is_none() {
        match exif_color_space {
            Some(2) => {
                adobe_rgb_to_srgb_inplace(&mut owned_rgb);
                exif_color_note = "EXIF AdobeRGB→sRGB";
            }
            Some(65535) => {
                exif_color_note = "EXIF色彩空间未校准·按sRGB处理";
            }
            _ => {}
        }
    }

    // sRGB / Display P3 等 sRGB 传递曲线的 ICC 仍可安全走 16 位线性光管线；
    // Adobe RGB、ProPhoto 等不同 TRC 的 ICC 在原色彩空间直接缩放，避免套错曲线
    let prefer_linear = match &icc_profile {
        Some(icc) => icc_uses_srgb_trc(icc),
        None => true,
    };

    let is_landscape = orig_w >= orig_h;
    let out_dir = if config.split_orientation {
        if is_landscape {
            landscape_dir.ok_or("缺少横构图输出目录")?
        } else {
            portrait_dir.ok_or("缺少竖构图输出目录")?
        }
    } else {
        default_dir.ok_or("缺少默认输出目录")?
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum OutTarget {
        Src,
        Dst,
        Canvas,
    }

    let (target_kind, out_w, out_h, mode_tag) = match config.target_short {
        None => {
            let max_edge = orig_w.max(orig_h);
            if max_edge == config.target_long {
                validate_output_dims(orig_w, orig_h)?;
                (
                    OutTarget::Src,
                    orig_w,
                    orig_h,
                    format!("直通 {orig_w}×{orig_h}"),
                )
            } else {
                let ratio = config.target_long as f64 / max_edge as f64;
                let new_w = ((orig_w as f64 * ratio).round() as u32).max(1);
                let new_h = ((orig_h as f64 * ratio).round() as u32).max(1);
                validate_output_dims(new_w, new_h)?;
                resize_best_lanczos3(
                    &mut owned_rgb,
                    orig_w,
                    orig_h,
                    new_w,
                    new_h,
                    prefer_linear,
                    scratch,
                )?;
                (
                    OutTarget::Dst,
                    new_w,
                    new_h,
                    format!("自适应 {new_w}×{new_h}"),
                )
            }
        }
        Some(short_val) => {
            let req_long = config.target_long.max(short_val);
            let req_short = config.target_long.min(short_val);
            let (target_w, target_h) = if is_landscape {
                (req_long, req_short)
            } else {
                (req_short, req_long)
            };
            validate_output_dims(target_w, target_h)?;

            let dir_tag = if config.split_orientation {
                if is_landscape { "横" } else { "竖" }
            } else {
                "填充"
            };

            if orig_w == target_w && orig_h == target_h {
                (
                    OutTarget::Src,
                    target_w,
                    target_h,
                    format!("{dir_tag}直通 {target_w}×{target_h}"),
                )
            } else {
                let ratio = (target_w as f64 / orig_w as f64).min(target_h as f64 / orig_h as f64);
                let new_w = ((orig_w as f64 * ratio).round() as u32).clamp(1, target_w);
                let new_h = ((orig_h as f64 * ratio).round() as u32).clamp(1, target_h);

                resize_best_lanczos3(
                    &mut owned_rgb,
                    orig_w,
                    orig_h,
                    new_w,
                    new_h,
                    prefer_linear,
                    scratch,
                )?;

                if new_w == target_w && new_h == target_h {
                    (
                        OutTarget::Dst,
                        target_w,
                        target_h,
                        format!("{dir_tag} {target_w}×{target_h}"),
                    )
                } else {
                    let canvas_len = (target_w as usize) * (target_h as usize) * 3;
                    ensure_len(&mut scratch.canvas_buf, canvas_len, "画布缓冲")?;
                    let dst_len = (new_w as usize) * (new_h as usize) * 3;
                    composite_white_borders_only(
                        &mut scratch.canvas_buf[..canvas_len],
                        target_w as usize,
                        target_h as usize,
                        &scratch.dst_srgb[..dst_len],
                        new_w as usize,
                        new_h as usize,
                    );
                    (
                        OutTarget::Canvas,
                        target_w,
                        target_h,
                        format!("{dir_tag} {target_w}×{target_h}"),
                    )
                }
            }
        }
    };

    let filename = img_path.file_name().ok_or("无法解析文件名")?;
    let save_path = out_dir.join(filename);
    let ext = img_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "jpg".to_string());

    // 无损直通：尺寸已匹配，无需缩放/白边/旋转/色彩转换/透明合成时，不改像素数据，
    // 只剥离 EXIF/文本元数据（保留 ICC）并改写 DPI 元数据；WebP 不支持写 DPI，仍走重编码。
    let orientation_is_normal = matches!(
        orientation,
        None | Some(image::metadata::Orientation::NoTransforms)
    );
    if target_kind == OutTarget::Src
        && is_rgb8
        && !has_alpha
        && exif_color_note.is_empty()
        && orientation_is_normal
        && matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "bmp")
        && let Some(rewritten) = try_passthrough_rgb8(&scratch.read_buf, &ext, config.dpi)
    {
        write_bytes_atomic(&save_path, &rewritten)?;
        let icc_note = if icc_profile.is_some() {
            "保留ICC"
        } else {
            "sRGB"
        };
        return Ok(format!(
            "原图 {orig_w}×{orig_h} → 无损直通 {out_w}×{out_h} · {} DPI · {icc_note}·未重编码（已移除EXIF/文本元数据）",
            config.dpi
        ));
    }

    let final_slice: &[u8] = match target_kind {
        OutTarget::Src => &owned_rgb,
        OutTarget::Dst => {
            let need = (out_w as usize) * (out_h as usize) * 3;
            &scratch.dst_srgb[..need]
        }
        OutTarget::Canvas => {
            let need = (out_w as usize) * (out_h as usize) * 3;
            &scratch.canvas_buf[..need]
        }
    };

    let icc_present = icc_profile.is_some();
    // 直通回退到重编码时不能标成“16 位线性光”，如实说明未缩放只重编码
    let icc_tag = if target_kind == OutTarget::Src {
        if has_alpha {
            "直通重编码·透明白底合成"
        } else if !exif_color_note.is_empty() {
            exif_color_note
        } else if icc_present {
            "直通重编码·保留ICC·未缩放"
        } else {
            "直通重编码·未缩放"
        }
    } else {
        match (icc_present, prefer_linear) {
            (true, true) => "保留ICC·16位线性光",
            (true, false) => "保留ICC·原色彩空间缩放",
            (false, _) if !exif_color_note.is_empty() => exif_color_note,
            (false, _) => "sRGB·16位线性光",
        }
    };
    let warnings = save_with_dpi(
        &save_path,
        &ext,
        final_slice,
        out_w,
        out_h,
        config.dpi,
        icc_profile,
        config.jpeg_quality,
        &mut scratch.enc_buf,
    )?;
    let format_tag = match ext.as_str() {
        "jpg" | "jpeg" => format!(" · JPEG {}%", config.jpeg_quality),
        "png" => " · PNG高压缩".to_string(),
        "webp" => format!(" · WebP有损{}%", config.jpeg_quality),
        "bmp" => " · BMP无压缩（体积大）".to_string(),
        _ => String::new(),
    };
    let mut detail = format!(
        "原图 {orig_w}×{orig_h} → {mode_tag} · {} DPI · {icc_tag}{format_tag}",
        config.dpi
    );
    if !warnings.is_empty() {
        detail.push_str(&format!(" · ⚠ {}", warnings.join("；")));
    }
    Ok(detail)
}

#[inline]
fn composite_white_borders_only(
    canvas: &mut [u8],
    tw: usize,
    th: usize,
    src: &[u8],
    sw: usize,
    sh: usize,
) {
    let paste_x = (tw - sw) / 2;
    let paste_y = (th - sh) / 2;
    let dst_stride = tw * 3;
    let src_stride = sw * 3;
    let left_bytes = paste_x * 3;
    let right_start = left_bytes + src_stride;

    if paste_y > 0 {
        canvas[..paste_y * dst_stride].fill(255);
    }

    for row in 0..sh {
        let row_base = (paste_y + row) * dst_stride;
        if left_bytes > 0 {
            canvas[row_base..row_base + left_bytes].fill(255);
        }
        let s_base = row * src_stride;
        canvas[row_base + left_bytes..row_base + right_start]
            .copy_from_slice(&src[s_base..s_base + src_stride]);
        if right_start < dst_stride {
            canvas[row_base + right_start..row_base + dst_stride].fill(255);
        }
    }

    let bottom_y = paste_y + sh;
    if bottom_y < th {
        canvas[bottom_y * dst_stride..th * dst_stride].fill(255);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sort_orders_numbers() {
        let mut v = vec!["IMG_10.jpg", "img_2.JPG", "IMG_1.jpg", "a10.png", "a2.png"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            vec!["a2.png", "a10.png", "IMG_1.jpg", "img_2.JPG", "IMG_10.jpg"]
        );
    }

    #[test]
    fn composite_white_borders_centers_source() {
        let mut canvas = vec![0u8; 6 * 4 * 3];
        let src = vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        composite_white_borders_only(&mut canvas, 6, 4, &src, 2, 2);
        // 四个角必须为白色
        for (x, y) in [(0, 0), (5, 0), (0, 3), (5, 3)] {
            let i = (y * 6 + x) * 3;
            assert_eq!(&canvas[i..i + 3], &[255, 255, 255]);
        }
        // 2x2 原图居中到 (2,1)
        let center = (6 + 2) * 3;
        assert_eq!(&canvas[center..center + 3], &[10, 20, 30]);
        let last = (2 * 6 + 3) * 3;
        assert_eq!(&canvas[last..last + 3], &[100, 110, 120]);
    }

    #[test]
    fn process_single_image_reads_and_resizes_real_jpeg() {
        let dir = std::env::temp_dir().join(format!("photoresizer_proc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();
        let inp = dir.join("test.jpg");
        // 用编码器生成真实 JPEG 文件
        let mut raw = Vec::new();
        JpegEncoder::new_with_quality(&mut raw, 90)
            .encode(&[200u8; 3 * 8 * 8], 8, 8, ExtendedColorType::Rgb8)
            .unwrap();
        fs::write(&inp, &raw).unwrap();

        let cfg = JobConfig {
            input_dir: dir.clone(),
            files: vec![inp.clone()],
            target_long: 4,
            target_short: Some(4),
            dpi: 300,
            split_orientation: false,
            jpeg_quality: 90,
        };
        let mut scratch = ThreadScratch::new();
        let res = process_single_image(&inp, &cfg, None, None, Some(&out), &mut scratch);
        assert!(res.is_ok(), "处理真实 JPEG 失败: {:?}", res.err());
        let saved = out.join("test.jpg");
        assert!(saved.exists());
        let decoded = ImageReader::open(&saved).unwrap().decode().unwrap();
        assert_eq!((decoded.width(), decoded.height()), (4, 4));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn process_single_image_uses_lossless_passthrough_when_size_matches() {
        let dir = std::env::temp_dir().join(format!("photoresizer_pass_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();
        let inp = dir.join("same.jpg");
        let mut raw = Vec::new();
        JpegEncoder::new_with_quality(&mut raw, 85)
            .encode(&[120u8; 3 * 8 * 8], 8, 8, ExtendedColorType::Rgb8)
            .unwrap();
        fs::write(&inp, &raw).unwrap();

        let cfg = JobConfig {
            input_dir: dir.clone(),
            files: vec![inp.clone()],
            target_long: 8,
            target_short: Some(8),
            dpi: 300,
            split_orientation: false,
            jpeg_quality: 90,
        };
        let mut scratch = ThreadScratch::new();
        let detail =
            process_single_image(&inp, &cfg, None, None, Some(&out), &mut scratch).unwrap();
        assert!(detail.contains("无损直通"), "detail={detail}");
        assert!(
            !detail.contains("16位线性光"),
            "直通不应标成16位线性光: {detail}"
        );
        let saved = out.join("same.jpg");
        let saved_bytes = fs::read(&saved).unwrap();
        // 应改写 JFIF 密度到 300 DPI，且可正常解码为 8x8
        assert_eq!(saved_bytes[0..4], [0xFF, 0xD8, 0xFF, 0xE0]);
        assert_eq!(u16::from_be_bytes([saved_bytes[14], saved_bytes[15]]), 300);
        let decoded = ImageReader::open(&saved).unwrap().decode().unwrap();
        assert_eq!((decoded.width(), decoded.height()), (8, 8));
        let _ = fs::remove_dir_all(dir);
    }

    fn write_small_jpegs(dir: &Path, count: usize) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for i in 0..count {
            let mut raw = Vec::new();
            let rgb = vec![(i * 30) as u8; 3 * 32 * 24];
            JpegEncoder::new_with_quality(&mut raw, 90)
                .encode(&rgb, 32, 24, ExtendedColorType::Rgb8)
                .unwrap();
            let p = dir.join(format!("img_{i}.jpg"));
            fs::write(&p, &raw).unwrap();
            paths.push(p);
        }
        paths
    }

    fn wait_batch_finished(
        rx: &std::sync::mpsc::Receiver<WorkerEvent>,
        timeout: std::time::Duration,
    ) -> (usize, usize, usize, usize) {
        let deadline = Instant::now() + timeout;
        let mut done = 0usize;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(rem) {
                Ok(WorkerEvent::ItemDone { ok, .. }) => {
                    if ok {
                        done += 1;
                    }
                }
                Ok(WorkerEvent::Finished {
                    success,
                    failed,
                    cancelled,
                    ..
                }) => return (done, success, failed, cancelled),
                Ok(WorkerEvent::FatalError(e)) => panic!("批次异常: {e}"),
                Err(e) => panic!("等待批次结束超时/通道异常: {e}"),
            }
        }
    }

    #[test]
    fn batch_job_completes_without_deadlock() {
        let dir = std::env::temp_dir().join(format!("photoresizer_batch_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let files = write_small_jpegs(&dir, 6);
        let cfg = JobConfig {
            input_dir: dir.clone(),
            files,
            target_long: 16,
            target_short: Some(16),
            dpi: 300,
            split_orientation: false,
            jpeg_quality: 90,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_batch_job(
            cfg,
            tx,
            eframe::egui::Context::default(),
            Arc::new(AtomicBool::new(false)),
        );
        let (done, success, failed, cancelled) =
            wait_batch_finished(&rx, std::time::Duration::from_secs(30));
        assert_eq!((done, success, failed, cancelled), (6, 6, 0, 0));
        assert_eq!(fs::read_dir(dir.join("已处理")).unwrap().count(), 6);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn batch_job_honors_cancel_before_start() {
        let dir = std::env::temp_dir().join(format!("photoresizer_cancel_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let files = write_small_jpegs(&dir, 4);
        let cfg = JobConfig {
            input_dir: dir.clone(),
            files,
            target_long: 16,
            target_short: Some(16),
            dpi: 300,
            split_orientation: false,
            jpeg_quality: 90,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_batch_job(
            cfg,
            tx,
            eframe::egui::Context::default(),
            Arc::new(AtomicBool::new(true)),
        );
        let (done, success, failed, cancelled) =
            wait_batch_finished(&rx, std::time::Duration::from_secs(10));
        assert_eq!((done, success, failed, cancelled), (0, 0, 0, 4));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn scan_images_natural_sorted_and_filtered() {
        let dir = std::env::temp_dir().join(format!("photoresizer_scan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in ["b10.JPG", "B2.jpg", "a1.png", "note.txt"] {
            fs::write(dir.join(name), b"x").unwrap();
        }
        let files = scan_images(&dir);
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["a1.png", "B2.jpg", "b10.JPG"]);
        let _ = fs::remove_dir_all(dir);
    }
}
