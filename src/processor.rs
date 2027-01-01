use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use fast_image_resize::images::Image as FirImage;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::jpeg::{JpegEncoder, PixelDensity};
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::{ColorType, DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageReader};
use rayon::prelude::*;

use crate::model::{JobConfig, WorkerEvent};

const SUPPORTED_EXTS: &[&str] = &["jpg", "jpeg", "png", "bmp", "webp"];
const IO_BUF_SIZE: usize = 1024 * 1024; // 1 MiB 顺序写缓冲
// JPEG 质量由 JobConfig.jpeg_quality 传入，默认 92（画质与体积平衡）
const REPAINT_THROTTLE_MS: u64 = 33;

/// IEC 61966-2-1 精确 sRGB (u8) -> Linear RGB (u16, 65536 级精度) 查找表
fn srgb_to_linear_lut() -> &'static [u16; 256] {
    static LUT: OnceLock<[u16; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0u16; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let s = i as f64 / 255.0;
            let lin = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            *slot = (lin * 65535.0).round().clamp(0.0, 65535.0) as u16;
        }
        t
    })
}

/// IEC 61966-2-1 精确 Linear RGB (u16) -> sRGB (u8) 查找表
fn linear_to_srgb_lut() -> &'static [u8; 65536] {
    static LUT: OnceLock<Box<[u8; 65536]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = Box::new([0u8; 65536]);
        for i in 0..65536 {
            let lin = i as f64 / 65535.0;
            let s = if lin <= 0.003_130_8 {
                lin * 12.92
            } else {
                1.055 * lin.powf(1.0 / 2.4) - 0.055
            };
            t[i] = (s * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        t
    })
}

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
        Self {
            resizer: Resizer::new(),
            read_buf: Vec::with_capacity(4 * 1024 * 1024),
            lin_src: Vec::with_capacity(32 * 1024 * 1024),
            lin_dst: Vec::with_capacity(32 * 1024 * 1024),
            dst_srgb: Vec::with_capacity(16 * 1024 * 1024),
            canvas_buf: Vec::with_capacity(16 * 1024 * 1024),
            enc_buf: Vec::with_capacity(8 * 1024 * 1024),
        }
    }
}

thread_local! {
    static SCRATCH: RefCell<ThreadScratch> = RefCell::new(ThreadScratch::new());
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

/// 扫描指定文件夹（不递归）内的支持图片，自动去重并排序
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
    files.sort();
    files
}

fn sort_files_lpt(files: &mut [PathBuf]) {
    files.sort_by_cached_key(|p| {
        std::cmp::Reverse(fs::metadata(p).map(|m| m.len()).unwrap_or(0))
    });
}

/// 后台全核并行批处理（16位线性光 Lanczos3 AVX2 + JPEG 100% + 无损 fdeflate PNG）
pub fn spawn_batch_job(mut config: JobConfig, tx: Sender<WorkerEvent>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        // 预先初始化 sRGB 线性查找表，避免线程启动竞争
        let _ = srgb_to_linear_lut();
        let _ = linear_to_srgb_lut();

        let started = Instant::now();
        LAST_REPAINT_MS.store(0, Ordering::Relaxed);

        let (landscape_dir, portrait_dir, default_dir) = if config.split_orientation {
            let l = config.input_dir.join("横构图_已处理");
            let p = config.input_dir.join("竖构图_已处理");
            if let Err(e) = fs::create_dir_all(&l).and_then(|_| fs::create_dir_all(&p)) {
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

        let results: Vec<bool> = config
            .files
            .par_iter()
            .map(|path| {
                let filename = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown")
                    .to_string();

                let process_res = SCRATCH.with(|cell| {
                    let mut scratch = cell.borrow_mut();
                    process_single_image(
                        path,
                        &config,
                        landscape_dir.as_deref(),
                        portrait_dir.as_deref(),
                        default_dir.as_deref(),
                        &mut scratch,
                    )
                });

                match process_res {
                    Ok(detail) => {
                        let _ = tx.send(WorkerEvent::ItemDone {
                            ok: true,
                            filename,
                            detail,
                        });
                        throttled_repaint(&ctx);
                        true
                    }
                    Err(err) => {
                        let _ = tx.send(WorkerEvent::ItemDone {
                            ok: false,
                            filename,
                            detail: err,
                        });
                        throttled_repaint(&ctx);
                        false
                    }
                }
            })
            .collect();

        let success = results.iter().filter(|&&v| v).count();
        let failed = results.len() - success;
        let output_hint = if config.split_orientation {
            "横构图_已处理 / 竖构图_已处理".to_string()
        } else {
            "已处理".to_string()
        };

        let _ = tx.send(WorkerEvent::Finished {
            success,
            failed,
            elapsed_ms: started.elapsed().as_millis(),
            output_hint,
        });
        ctx.request_repaint();
    });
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
        let len = meta.len() as usize;
        if scratch.read_buf.capacity() < len {
            scratch.read_buf.reserve(len - scratch.read_buf.capacity());
        }
    }
    file.read_to_end(&mut scratch.read_buf)
        .map_err(|e| format!("读取失败: {e}"))?;

    let reader = ImageReader::new(Cursor::new(scratch.read_buf.as_slice()))
        .with_guessed_format()
        .map_err(|e| format!("识别格式失败: {e}"))?;
    let mut decoder = reader.into_decoder().map_err(|e| format!("创建解码器失败: {e}"))?;
    // 关键修复 1：提取原图 ICC 色彩配置文件（Display P3 / Adobe RGB / ProPhoto 等）
    let icc_profile = decoder.icc_profile().ok().flatten();
    // 关键修复 2：读取 EXIF 旋转方向并自动纠偏，防止手机/相机竖拍图被误判成横构图
    let orientation = decoder.orientation().ok();
    let mut decoded = DynamicImage::from_decoder(decoder).map_err(|e| format!("解码失败: {e}"))?;
    if let Some(o) = orientation {
        decoded.apply_orientation(o);
    }

    let (orig_w, orig_h, mut owned_rgb) = flatten_to_white_rgb(decoded);
    if orig_w == 0 || orig_h == 0 {
        return Err("图片尺寸无效".to_string());
    }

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

    enum OutTarget {
        Src,
        Dst,
        Canvas,
    }

    let (target_kind, out_w, out_h, mode_tag) = match config.target_short {
        None => {
            let max_edge = orig_w.max(orig_h);
            if max_edge == config.target_long {
                (OutTarget::Src, orig_w, orig_h, format!("直通 {orig_w}×{orig_h}"))
            } else {
                let ratio = config.target_long as f64 / max_edge as f64;
                let new_w = ((orig_w as f64 * ratio).round() as u32).max(1);
                let new_h = ((orig_h as f64 * ratio).round() as u32).max(1);
                resize_best_lanczos3(&mut owned_rgb, orig_w, orig_h, new_w, new_h, icc_profile.is_some(), scratch)?;
                (OutTarget::Dst, new_w, new_h, format!("自适应 {new_w}×{new_h}"))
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

                resize_best_lanczos3(&mut owned_rgb, orig_w, orig_h, new_w, new_h, icc_profile.is_some(), scratch)?;

                if new_w == target_w && new_h == target_h {
                    (
                        OutTarget::Dst,
                        target_w,
                        target_h,
                        format!("{dir_tag} {target_w}×{target_h}"),
                    )
                } else {
                    let canvas_len = (target_w as usize) * (target_h as usize) * 3;
                    if scratch.canvas_buf.len() < canvas_len {
                        scratch.canvas_buf.resize(canvas_len, 255);
                    }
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

    let filename = img_path.file_name().ok_or("无法解析文件名")?;
    let save_path = out_dir.join(filename);
    let ext = img_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "jpg".to_string());

    let icc_tag = if icc_profile.is_some() { "保留ICC" } else { "sRGB线性" };
    save_with_dpi(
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
    let q_tag = if matches!(ext.as_str(), "jpg" | "jpeg") {
        format!(" · JPEG {}%", config.jpeg_quality)
    } else {
        String::new()
    };
    Ok(format!("{mode_tag} · {} DPI · {icc_tag}{q_tag}", config.dpi))
}

/// 带 ICC 配置文件时在原色彩空间直做 Lanczos3（避免对 Adobe RGB 等套用错误的 sRGB 曲线）；
/// 无 ICC（默认 sRGB）时走 16 位线性光 Lanczos3 提升高反差细边缘精度。
fn resize_best_lanczos3(
    owned_src: &mut [u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    has_icc: bool,
    scratch: &mut ThreadScratch,
) -> Result<(), String> {
    let src_samples = (src_w as usize) * (src_h as usize) * 3;
    if !has_icc {
        return resize_linear_u16_lanczos3(&owned_src[..src_samples], src_w, src_h, dst_w, dst_h, scratch);
    }

    let dst_samples = (dst_w as usize) * (dst_h as usize) * 3;
    if scratch.dst_srgb.len() < dst_samples {
        scratch.dst_srgb.resize(dst_samples, 0);
    }
    let src_fir = FirImage::from_slice_u8(src_w, src_h, &mut owned_src[..src_samples], PixelType::U8x3)
        .map_err(|e| format!("构造源图像失败: {e}"))?;
    let mut dst_fir = FirImage::from_slice_u8(dst_w, dst_h, &mut scratch.dst_srgb[..dst_samples], PixelType::U8x3)
        .map_err(|e| format!("构造目标图像失败: {e}"))?;
    let resize_opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    scratch
        .resizer
        .resize(&src_fir, &mut dst_fir, &resize_opts)
        .map_err(|e| format!("Lanczos3 缩放失败: {e}"))
}

/// 最高印刷画质缩放：sRGB(u8) -> 16位线性光(u16) -> Lanczos3 AVX2 -> sRGB(u8)
fn resize_linear_u16_lanczos3(
    src_srgb: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    scratch: &mut ThreadScratch,
) -> Result<(), String> {
    let to_lin = srgb_to_linear_lut();
    let to_srgb = linear_to_srgb_lut();

    let src_samples = (src_w as usize) * (src_h as usize) * 3;
    let src_lin_bytes = src_samples * 2;
    if scratch.lin_src.len() < src_lin_bytes {
        scratch.lin_src.resize(src_lin_bytes, 0);
    }

    // sRGB u8 -> Linear u16（小端字节序，匹配本机 x86_64 U16x3 布局）
    for (&b, out_pair) in src_srgb[..src_samples]
        .iter()
        .zip(scratch.lin_src[..src_lin_bytes].chunks_exact_mut(2))
    {
        let le = to_lin[b as usize].to_ne_bytes();
        out_pair[0] = le[0];
        out_pair[1] = le[1];
    }

    let dst_samples = (dst_w as usize) * (dst_h as usize) * 3;
    let dst_lin_bytes = dst_samples * 2;
    if scratch.lin_dst.len() < dst_lin_bytes {
        scratch.lin_dst.resize(dst_lin_bytes, 0);
    }

    let src_fir = FirImage::from_slice_u8(
        src_w,
        src_h,
        &mut scratch.lin_src[..src_lin_bytes],
        PixelType::U16x3,
    )
    .map_err(|e| format!("构造 16 位线性源图像失败: {e}"))?;

    let mut dst_fir = FirImage::from_slice_u8(
        dst_w,
        dst_h,
        &mut scratch.lin_dst[..dst_lin_bytes],
        PixelType::U16x3,
    )
    .map_err(|e| format!("构造 16 位线性目标图像失败: {e}"))?;

    let resize_opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    scratch
        .resizer
        .resize(&src_fir, &mut dst_fir, &resize_opts)
        .map_err(|e| format!("Lanczos3 线性空间缩放失败: {e}"))?;

    if scratch.dst_srgb.len() < dst_samples {
        scratch.dst_srgb.resize(dst_samples, 0);
    }

    // Linear u16 -> sRGB u8
    for (in_pair, out_b) in scratch.lin_dst[..dst_lin_bytes]
        .chunks_exact(2)
        .zip(scratch.dst_srgb[..dst_samples].iter_mut())
    {
        let val = u16::from_ne_bytes([in_pair[0], in_pair[1]]);
        *out_b = to_srgb[val as usize];
    }

    Ok(())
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

#[inline(always)]
fn div_255_exact(x: u32) -> u8 {
    ((x + 1 + (x >> 8)) >> 8) as u8
}

/// 返回自有 RGB 缓冲（避免与 ThreadScratch 的 &mut 借用冲突）；带透明通道时按白底合成
fn flatten_to_white_rgb(img: DynamicImage) -> (u32, u32, Vec<u8>) {
    match img {
        DynamicImage::ImageRgb8(rgb) => {
            let (w, h) = rgb.dimensions();
            (w, h, rgb.into_raw())
        }
        DynamicImage::ImageRgba8(rgba) => blend_rgba_on_white(rgba),
        other if other.color().has_alpha() => blend_rgba_on_white(other.to_rgba8()),
        other => {
            let rgb = other.to_rgb8();
            let (w, h) = rgb.dimensions();
            (w, h, rgb.into_raw())
        }
    }
}

fn blend_rgba_on_white(rgba: image::RgbaImage) -> (u32, u32, Vec<u8>) {
    let (w, h) = rgba.dimensions();
    let src = rgba.as_raw();
    let mut dst = vec![0u8; (w as usize) * (h as usize) * 3];
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(3)) {
        let a = s[3] as u32;
        let inv = 255 - a;
        let white_term = 255 * inv;
        d[0] = div_255_exact(s[0] as u32 * a + white_term);
        d[1] = div_255_exact(s[1] as u32 * a + white_term);
        d[2] = div_255_exact(s[2] as u32 * a + white_term);
    }
    (w, h, dst)
}

#[allow(clippy::too_many_arguments)]
fn save_with_dpi(
    save_path: &Path,
    ext: &str,
    rgb_buf: &[u8],
    w: u32,
    h: u32,
    dpi: u32,
    icc_profile: Option<Vec<u8>>,
    jpeg_quality: u8,
    enc_buf: &mut Vec<u8>,
) -> Result<(), String> {
    let dpi_u16 = dpi.clamp(1, u16::MAX as u32) as u16;
    let ppm = ((dpi as f64) / 0.0254).round().clamp(1.0, u32::MAX as f64) as u32;

    match ext {
        "jpg" | "jpeg" => {
            let file = File::create(save_path).map_err(|e| format!("创建文件失败: {e}"))?;
            let writer = BufWriter::with_capacity(IO_BUF_SIZE, file);
            let mut enc = JpegEncoder::new_with_quality(writer, jpeg_quality.clamp(1, 100));
            enc.set_pixel_density(PixelDensity::dpi(dpi_u16));
            if let Some(icc) = icc_profile {
                let _ = enc.set_icc_profile(icc);
            }
            enc.write_image(rgb_buf, w, h, ExtendedColorType::Rgb8)
                .map_err(|e| format!("JPEG 编码失败: {e}"))?;
        }
        "png" => {
            enc_buf.clear();
            {
                let mut enc = PngEncoder::new_with_quality(
                    &mut *enc_buf,
                    CompressionType::Fast,
                    PngFilterType::NoFilter,
                );
                if let Some(icc) = icc_profile {
                    let _ = enc.set_icc_profile(icc);
                }
                enc.write_image(rgb_buf, w, h, ExtendedColorType::Rgb8)
                    .map_err(|e| format!("PNG 编码失败: {e}"))?;
            }
            let file = File::create(save_path).map_err(|e| format!("创建文件失败: {e}"))?;
            let mut writer = BufWriter::with_capacity(IO_BUF_SIZE, file);
            write_png_with_phys(&mut writer, enc_buf, ppm)
                .map_err(|e| format!("写入 PNG 失败: {e}"))?;
            writer.flush().map_err(|e| format!("刷新磁盘失败: {e}"))?;
        }
        "bmp" => {
            enc_buf.clear();
            image::write_buffer_with_format(
                &mut Cursor::new(&mut *enc_buf),
                rgb_buf,
                w,
                h,
                ColorType::Rgb8,
                image::ImageFormat::Bmp,
            )
            .map_err(|e| format!("BMP 编码失败: {e}"))?;
            if enc_buf.len() > 46 {
                let ppm_le = ppm.to_le_bytes();
                enc_buf[38..42].copy_from_slice(&ppm_le);
                enc_buf[42..46].copy_from_slice(&ppm_le);
            }
            let file = File::create(save_path).map_err(|e| format!("创建文件失败: {e}"))?;
            let mut writer = BufWriter::with_capacity(IO_BUF_SIZE, file);
            writer
                .write_all(enc_buf)
                .map_err(|e| format!("写入 BMP 失败: {e}"))?;
            writer.flush().map_err(|e| format!("刷新磁盘失败: {e}"))?;
        }
        _ => {
            let file = File::create(save_path).map_err(|e| format!("创建文件失败: {e}"))?;
            let writer = BufWriter::with_capacity(IO_BUF_SIZE, file);
            let mut enc = WebPEncoder::new_lossless(writer);
            if let Some(icc) = icc_profile {
                let _ = enc.set_icc_profile(icc);
            }
            enc.write_image(rgb_buf, w, h, ExtendedColorType::Rgb8)
                .map_err(|e| format!("WebP 编码失败: {e}"))?;
        }
    }

    Ok(())
}

fn write_png_with_phys<W: Write>(writer: &mut W, png: &[u8], ppm: u32) -> std::io::Result<()> {
    const IHDR_END: usize = 33;
    if png.len() < IHDR_END || &png[12..16] != b"IHDR" {
        return writer.write_all(png);
    }

    let mut chunk_data = [0u8; 9];
    chunk_data[0..4].copy_from_slice(&ppm.to_be_bytes());
    chunk_data[4..8].copy_from_slice(&ppm.to_be_bytes());
    chunk_data[8] = 1;

    let mut crc_input = [0u8; 13];
    crc_input[0..4].copy_from_slice(b"pHYs");
    crc_input[4..13].copy_from_slice(&chunk_data);
    let crc = crc32_ieee(&crc_input);

    writer.write_all(&png[..IHDR_END])?;
    writer.write_all(&9u32.to_be_bytes())?;
    writer.write_all(b"pHYs")?;
    writer.write_all(&chunk_data)?;
    writer.write_all(&crc.to_be_bytes())?;
    writer.write_all(&png[IHDR_END..])
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}
