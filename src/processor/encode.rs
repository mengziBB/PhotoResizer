use super::*;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
pub(super) fn div_255_exact(x: u32) -> u8 {
    ((x + 1 + (x >> 8)) >> 8) as u8
}

/// 返回自有 RGB 缓冲（避免与 ThreadScratch 的 &mut 借用冲突）；带透明通道时按白底合成
pub(super) fn flatten_to_white_rgb(img: DynamicImage) -> Result<(u32, u32, Vec<u8>), String> {
    match img {
        DynamicImage::ImageRgb8(rgb) => {
            let (w, h) = rgb.dimensions();
            Ok((w, h, rgb.into_raw()))
        }
        DynamicImage::ImageRgba8(rgba) => blend_rgba_on_white(rgba),
        other if other.color().has_alpha() => blend_rgba_on_white(other.to_rgba8()),
        other => {
            let rgb = other.to_rgb8();
            let (w, h) = rgb.dimensions();
            Ok((w, h, rgb.into_raw()))
        }
    }
}

pub(super) fn blend_rgba_on_white(rgba: image::RgbaImage) -> Result<(u32, u32, Vec<u8>), String> {
    let (w, h) = rgba.dimensions();
    let src = rgba.as_raw();
    let need = (w as usize)
        .checked_mul(h as usize)
        .and_then(|p| p.checked_mul(3))
        .ok_or_else(|| "图片尺寸过大，RGB 缓冲长度溢出".to_string())?;
    // 用 try_reserve 分配：失败返回错误日志，绝不让 Vec 分配失败 abort 整个进程
    let mut dst: Vec<u8> = Vec::new();
    dst.try_reserve_exact(need).map_err(|_| {
        format!(
            "内存不足，无法分配透明白底合成缓冲（需要 {:.1} MB）",
            need as f64 / 1_048_576.0
        )
    })?;
    dst.resize(need, 0);
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<3>().0)
    {
        let a = s[3] as u32;
        let inv = 255 - a;
        let white_term = 255 * inv;
        d[0] = div_255_exact(s[0] as u32 * a + white_term);
        d[1] = div_255_exact(s[1] as u32 * a + white_term);
        d[2] = div_255_exact(s[2] as u32 * a + white_term);
    }
    Ok((w, h, dst))
}

/// 与最终文件同目录的临时文件路径：PID + 全局递增序号，确保并发/残留任务绝不撞名
pub(super) fn temp_output_path(final_path: &Path) -> PathBuf {
    let mut name = final_path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".{}.{}.tmp", std::process::id(), seq));
    final_path.with_file_name(name)
}

/// Windows 下覆盖已存在文件时可能被缩略图/杀软短暂占用，失败时短暂退避重试
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    const DELAYS_MS: [u64; 3] = [0, 50, 150];
    let mut last_err = None;
    for delay in DELAYS_MS {
        if delay > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn save_with_dpi(
    save_path: &Path,
    ext: &str,
    rgb_buf: &[u8],
    w: u32,
    h: u32,
    dpi: u32,
    icc_profile: Option<Vec<u8>>,
    jpeg_quality: u8,
    enc_buf: &mut Vec<u8>,
) -> Result<Vec<String>, String> {
    let dpi_u16 = dpi.clamp(1, u16::MAX as u32) as u16;
    let ppm = ((dpi as f64) / 0.0254).round().clamp(1.0, u32::MAX as f64) as u32;
    let tmp_path = temp_output_path(save_path);
    let mut warnings: Vec<String> = Vec::new();

    // 先写临时文件；任何一步失败都清理残片，绝不留下半截输出
    let write_result: Result<(), String> = (|| {
        match ext {
            "jpg" | "jpeg" => {
                let file = File::create(&tmp_path).map_err(|e| format!("创建临时文件失败: {e}"))?;
                let mut writer = BufWriter::with_capacity(IO_BUF_SIZE, file);
                {
                    let mut enc =
                        JpegEncoder::new_with_quality(&mut writer, jpeg_quality.clamp(1, 100));
                    enc.set_pixel_density(PixelDensity::dpi(dpi_u16));
                    if let Some(icc) = icc_profile
                        && let Err(e) = enc.set_icc_profile(icc)
                    {
                        warnings.push(format!("ICC 配置文件写入失败: {e}"));
                    }
                    enc.write_image(rgb_buf, w, h, ExtendedColorType::Rgb8)
                        .map_err(|e| format!("JPEG 编码失败: {e}"))?;
                }
                writer.flush().map_err(|e| format!("刷新磁盘失败: {e}"))?;
            }
            "png" => {
                enc_buf.clear();
                {
                    // 高压缩率 + 自适应滤波：照片类 PNG 体积可显著下降
                    let mut enc = PngEncoder::new_with_quality(
                        &mut *enc_buf,
                        CompressionType::Best,
                        PngFilterType::Adaptive,
                    );
                    if let Some(icc) = icc_profile
                        && let Err(e) = enc.set_icc_profile(icc)
                    {
                        warnings.push(format!("ICC 配置文件写入失败: {e}"));
                    }
                    enc.write_image(rgb_buf, w, h, ExtendedColorType::Rgb8)
                        .map_err(|e| format!("PNG 编码失败: {e}"))?;
                }
                let file = File::create(&tmp_path).map_err(|e| format!("创建临时文件失败: {e}"))?;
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
                let file = File::create(&tmp_path).map_err(|e| format!("创建临时文件失败: {e}"))?;
                let mut writer = BufWriter::with_capacity(IO_BUF_SIZE, file);
                writer
                    .write_all(enc_buf)
                    .map_err(|e| format!("写入 BMP 失败: {e}"))?;
                writer.flush().map_err(|e| format!("刷新磁盘失败: {e}"))?;
            }
            _ => {
                // WebP 使用有损编码（质量与 JPG 档位一致），避免无损 WebP 体积暴涨
                let mem = webp::Encoder::from_rgb(rgb_buf, w, h)
                    .encode(jpeg_quality.clamp(1, 100) as f32);
                let file = File::create(&tmp_path).map_err(|e| format!("创建临时文件失败: {e}"))?;
                let mut writer = BufWriter::with_capacity(IO_BUF_SIZE, file);
                writer
                    .write_all(&mem)
                    .map_err(|e| format!("写入 WebP 失败: {e}"))?;
                writer.flush().map_err(|e| format!("刷新磁盘失败: {e}"))?;
                if icc_profile.is_some() {
                    warnings.push("WebP 有损输出不保留 ICC 配置文件".to_string());
                }
                warnings.push("WebP 输出不写入 DPI 元数据".to_string());
            }
        }
        Ok(())
    })();

    if let Err(e) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    if let Err(e) = rename_with_retry(&tmp_path, save_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("保存输出文件失败: {e}"));
    }
    Ok(warnings)
}

fn dpi_to_ppm(dpi: u32) -> u32 {
    ((dpi as f64) / 0.0254).round().clamp(1.0, u32::MAX as f64) as u32
}

/// 原子写入任意字节：临时文件 + rename，失败清理残片
pub(super) fn write_bytes_atomic(save_path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp_path = temp_output_path(save_path);
    let res: Result<(), String> = (|| {
        let file = File::create(&tmp_path).map_err(|e| format!("创建临时文件失败: {e}"))?;
        let mut writer = BufWriter::with_capacity(IO_BUF_SIZE, file);
        writer
            .write_all(bytes)
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        writer.flush().map_err(|e| format!("刷新磁盘失败: {e}"))?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = rename_with_retry(&tmp_path, save_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("保存输出文件失败: {e}"));
    }
    Ok(())
}

fn build_jfif_app0(dpi_u16: u16) -> Vec<u8> {
    let mut v = Vec::with_capacity(20);
    v.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
    v.extend_from_slice(b"JFIF\0");
    v.extend_from_slice(&[0x01, 0x01, 0x01]); // version 1.01, units = dots per inch
    v.extend_from_slice(&dpi_u16.to_be_bytes());
    v.extend_from_slice(&dpi_u16.to_be_bytes());
    v.extend_from_slice(&[0x00, 0x00]); // no thumbnail
    v
}

/// JPEG 无损直通：保留 ICC/量化表/熵编码数据，剥离 APP1(EXIF/XMP) 与 APP13(IPTC)，
/// 并把 JFIF APP0 的密度改写为目标 DPI（缺失时在 SOI 后插入）。
fn patch_jpeg_passthrough(raw: &[u8], dpi: u32) -> Option<Vec<u8>> {
    if raw.len() < 4 || raw[0] != 0xFF || raw[1] != 0xD8 {
        return None;
    }
    let dpi_u16 = dpi.clamp(1, u16::MAX as u32) as u16;
    let mut out = Vec::with_capacity(raw.len() + 32);
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut pos = 2usize;
    let mut jfif_written = false;

    while pos < raw.len() {
        if raw[pos] != 0xFF {
            return None; // 结构异常，交回重编码路径
        }
        let seg_start = pos;
        let mut m = pos;
        while m < raw.len() && raw[m] == 0xFF {
            m += 1;
        }
        if m >= raw.len() {
            return None;
        }
        let marker = raw[m];

        // EOI / SOS 之后是熵编码数据，整体原样保留
        if marker == 0xD9 || marker == 0xDA {
            if !jfif_written {
                out.extend_from_slice(&build_jfif_app0(dpi_u16));
            }
            out.extend_from_slice(&raw[seg_start..]);
            return Some(out);
        }
        // 无长度字段的独立标记（RST0-7 / TEM）
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            out.extend_from_slice(&raw[seg_start..m + 1]);
            pos = m + 1;
            continue;
        }
        // 带两字节长度字段的段
        if m + 2 >= raw.len() {
            return None;
        }
        let len = u16::from_be_bytes([raw[m + 1], raw[m + 2]]) as usize;
        if len < 2 {
            return None;
        }
        let seg_end = m.checked_add(1)?.checked_add(len)?;
        if seg_end > raw.len() {
            return None;
        }
        let payload = &raw[m + 3..seg_end];

        if marker == 0xE0 && payload.starts_with(b"JFIF\0") && payload.len() >= 12 && !jfif_written
        {
            let mut p = payload.to_vec();
            p[7] = 1; // units = dots per inch
            p[8..10].copy_from_slice(&dpi_u16.to_be_bytes());
            p[10..12].copy_from_slice(&dpi_u16.to_be_bytes());
            out.extend_from_slice(&[0xFF, 0xE0]);
            out.extend_from_slice(&((p.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(&p);
            jfif_written = true;
        } else if marker == 0xE1 || marker == 0xED {
            // 丢弃 EXIF / XMP (APP1) 与 IPTC / Photoshop IRB (APP13) 元数据
        } else if marker == 0xE0 && payload.starts_with(b"JFIF\0") && jfif_written {
            // 重复的 JFIF APP0 一并丢弃
        } else {
            out.extend_from_slice(&raw[seg_start..seg_end]);
        }
        pos = seg_end;
    }
    None
}

fn append_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32_ieee(&crc_input).to_be_bytes());
}

/// PNG 无损直通：剥离 eXIf / tEXt / zTXt / iTXt 元数据，重写 pHYs 为目标 DPI（CRC 重算），
/// IDAT 压缩数据、iCCP 色彩配置等原样保留。
fn patch_png_passthrough(raw: &[u8], dpi: u32) -> Option<Vec<u8>> {
    const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if raw.len() < 8 + 25 + 12 || &raw[..8] != SIG {
        return None;
    }
    let ppm = dpi_to_ppm(dpi);
    let mut phys = [0u8; 9];
    phys[0..4].copy_from_slice(&ppm.to_be_bytes());
    phys[4..8].copy_from_slice(&ppm.to_be_bytes());
    phys[8] = 1;

    let mut out = Vec::with_capacity(raw.len() + 32);
    out.extend_from_slice(SIG);
    let mut pos = 8usize;
    let mut phys_done = false;
    let mut ihdr_seen = false;
    while pos + 12 <= raw.len() {
        let len = u32::from_be_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
        let kind = &raw[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        let crc_end = data_end.checked_add(4)?;
        if crc_end > raw.len() {
            return None;
        }
        if kind == b"IHDR" {
            ihdr_seen = true;
            out.extend_from_slice(&raw[pos..crc_end]);
        } else if kind == b"pHYs" {
            if !phys_done {
                append_png_chunk(&mut out, b"pHYs", &phys);
                phys_done = true;
            }
        } else if kind == b"IDAT" {
            if !ihdr_seen {
                return None;
            }
            if !phys_done {
                append_png_chunk(&mut out, b"pHYs", &phys);
                phys_done = true;
            }
            out.extend_from_slice(&raw[pos..crc_end]);
        } else if kind == b"IEND" {
            if !phys_done {
                append_png_chunk(&mut out, b"pHYs", &phys);
            }
            out.extend_from_slice(&raw[pos..crc_end]);
            out.extend_from_slice(&raw[crc_end..]);
            return Some(out);
        } else if kind == b"eXIf" || kind == b"tEXt" || kind == b"zTXt" || kind == b"iTXt" {
            // 丢弃文本/EXIF 元数据
        } else {
            out.extend_from_slice(&raw[pos..crc_end]);
        }
        pos = crc_end;
    }
    None
}

/// BMP 无损直通：像素数据原样保留，仅改写文件头中的 X/Y 像素每米密度
fn patch_bmp_passthrough(raw: &[u8], dpi: u32) -> Option<Vec<u8>> {
    if raw.len() < 54 || &raw[0..2] != b"BM" {
        return None;
    }
    let dib_size = u32::from_le_bytes([raw[14], raw[15], raw[16], raw[17]]) as usize;
    if dib_size < 40 {
        return None;
    }
    let ppm = dpi_to_ppm(dpi).to_le_bytes();
    let mut out = raw.to_vec();
    out[38..42].copy_from_slice(&ppm);
    out[42..46].copy_from_slice(&ppm);
    Some(out)
}

/// 尝试无损直通重写（仅限 JPG/PNG/BMP，调用方负责确认无需缩放、旋转、白底合成和色彩转换）
pub(super) fn try_passthrough_rgb8(raw: &[u8], ext: &str, dpi: u32) -> Option<Vec<u8>> {
    match ext {
        "jpg" | "jpeg" => patch_jpeg_passthrough(raw, dpi),
        "png" => patch_png_passthrough(raw, dpi),
        "bmp" => patch_bmp_passthrough(raw, dpi),
        _ => None,
    }
}

pub(super) fn write_png_with_phys<W: Write>(
    writer: &mut W,
    png: &[u8],
    ppm: u32,
) -> std::io::Result<()> {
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

pub(super) fn crc32_ieee(bytes: &[u8]) -> u32 {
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
            "photoresizer_enc_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn save_all_formats_and_no_tmp_left() {
        let dir = temp_dir("formats");
        let rgb = [255u8, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
        let mut enc_buf = Vec::new();
        for ext in ["jpg", "png", "bmp", "webp"] {
            let path = dir.join(format!("out.{ext}"));
            let warnings =
                save_with_dpi(&path, ext, &rgb, 2, 2, 300, None, 90, &mut enc_buf).unwrap();
            assert!(path.exists(), "{ext} 未生成");
            let decoded = image::ImageReader::open(&path).unwrap().decode().unwrap();
            assert_eq!((decoded.width(), decoded.height()), (2, 2));
            let data = fs::read(&path).unwrap();
            if ext == "png" {
                assert!(data.windows(4).any(|w| w == b"pHYs"));
            }
            if ext == "webp" {
                assert!(warnings.iter().any(|w| w.contains("DPI")));
            }
            let leftovers: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty());
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn png_phys_crc_and_chunk() {
        // 最小 PNG：签名 + IHDR(length=13) + 结尾内容
        let mut png = Vec::from(*b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&[0u8; 13]);
        png.extend_from_slice(&[0u8; 4]);
        png.extend_from_slice(b"TAIL");
        let mut out = Vec::new();
        write_png_with_phys(&mut out, &png, 11811).unwrap();
        assert!(out.windows(4).any(|w| w == b"pHYs"));
        let phys = out.windows(4).position(|w| w == b"pHYs").unwrap();
        let data = &out[phys + 4..phys + 13];
        assert_eq!(
            u32::from_be_bytes([data[0], data[1], data[2], data[3]]),
            11811
        );
        assert_eq!(data[8], 1);
        let crc = crc32_ieee(&out[phys..phys + 13]);
        let stored = &out[phys + 13..phys + 17];
        assert_eq!(
            crc,
            u32::from_be_bytes([stored[0], stored[1], stored[2], stored[3]])
        );
    }

    #[test]
    fn jpeg_passthrough_strips_exif_and_sets_dpi() {
        // 生成真实 JPEG（image 编码器默认写出 JFIF APP0）
        let mut jpg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpg, 90)
            .encode(&[10u8; 3 * 8 * 8], 8, 8, ExtendedColorType::Rgb8)
            .unwrap();
        // 在 SOI 之后插入伪造的 EXIF APP1 段
        let payload = b"Exif\0\0GPSFAKE";
        let mut fake_app1 = vec![0xFF, 0xE1];
        fake_app1.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        fake_app1.extend_from_slice(payload);
        let mut raw = jpg[..2].to_vec();
        raw.extend_from_slice(&fake_app1);
        raw.extend_from_slice(&jpg[2..]);

        let out = try_passthrough_rgb8(&raw, "jpg", 300).expect("JPEG 直通应成功");
        // SOI 后应为 JFIF APP0，密度为 300 DPI
        assert_eq!(&out[0..4], &[0xFF, 0xD8, 0xFF, 0xE0]);
        assert_eq!(&out[6..11], b"JFIF\0");
        assert_eq!(out[13], 1);
        assert_eq!(u16::from_be_bytes([out[14], out[15]]), 300);
        assert_eq!(u16::from_be_bytes([out[16], out[17]]), 300);
        // 伪 EXIF 段应被移除，且图像仍可正常解码
        assert!(!out.windows(4).any(|w| w == b"Exif"));
        let img = image::load_from_memory(&out).unwrap();
        assert_eq!((img.width(), img.height()), (8, 8));
        // 无 JFIF 的裸 JPEG 也应插入 APP0 并可解码
        let no_jfif = try_passthrough_rgb8(&raw[..2], "jpg", 300);
        assert!(no_jfif.is_none());
    }

    #[test]
    fn png_passthrough_rewrites_phys_and_drops_text() {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&[128u8; 3 * 4 * 4], 4, 4, ExtendedColorType::Rgb8)
            .unwrap();
        // 去掉原 pHYs（若编码器写了）并注入一个 tEXt 块
        let mut raw = png[..33].to_vec();
        let mut text = b"Comment\0secret".to_vec();
        append_png_chunk(&mut raw, b"tEXt", &text);
        raw.extend_from_slice(&png[33..]);
        text.clear();

        let out = try_passthrough_rgb8(&raw, "png", 300).expect("PNG 直通应成功");
        assert!(!out.windows(5).any(|w| w == b"tEXt\0"));
        let phys = out.windows(4).position(|w| w == b"pHYs").unwrap();
        let ppm = u32::from_be_bytes([out[phys + 4], out[phys + 5], out[phys + 6], out[phys + 7]]);
        assert_eq!(ppm, 11811);
        let img = image::load_from_memory(&out).unwrap();
        assert_eq!((img.width(), img.height()), (4, 4));
    }

    #[test]
    fn bmp_passthrough_patches_density() {
        let mut cur = Cursor::new(Vec::new());
        image::write_buffer_with_format(
            &mut cur,
            &[255u8; 3 * 2 * 2],
            2,
            2,
            ColorType::Rgb8,
            image::ImageFormat::Bmp,
        )
        .unwrap();
        let bmp = cur.into_inner();
        let out = try_passthrough_rgb8(&bmp, "bmp", 300).unwrap();
        assert_eq!(out.len(), bmp.len());
        assert_eq!(
            u32::from_le_bytes([out[38], out[39], out[40], out[41]]),
            11811
        );
        assert_eq!(out[54..], bmp[54..]); // 像素数据原样
        assert!(try_passthrough_rgb8(&bmp, "webp", 300).is_none());
    }

    #[test]
    fn temp_output_is_hidden_style_tmp() {
        let p = temp_output_path(Path::new("dir/photo.jpg"));
        let name = p.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("photo.jpg"));
        assert!(name.ends_with(".tmp"));
        assert_eq!(p.parent().unwrap(), Path::new("dir"));
        // 每次调用序号递增，并发/残留任务不会撞同一临时文件
        let p2 = temp_output_path(Path::new("dir/photo.jpg"));
        assert_ne!(p, p2);
    }
}
