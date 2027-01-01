use super::*;

#[inline(always)]
pub(super) fn div_255_exact(x: u32) -> u8 {
    ((x + 1 + (x >> 8)) >> 8) as u8
}


/// 返回自有 RGB 缓冲（避免与 ThreadScratch 的 &mut 借用冲突）；带透明通道时按白底合成
pub(super) fn flatten_to_white_rgb(img: DynamicImage) -> (u32, u32, Vec<u8>) {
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

pub(super) fn blend_rgba_on_white(rgba: image::RgbaImage) -> (u32, u32, Vec<u8>) {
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

/// 与最终文件同目录的临时文件路径，避免跨盘 rename 失败
pub(super) fn temp_output_path(final_path: &Path) -> PathBuf {
    let mut name = final_path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{}.tmp", std::process::id()));
    final_path.with_file_name(name)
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
                    let mut enc = JpegEncoder::new_with_quality(&mut writer, jpeg_quality.clamp(1, 100));
                    enc.set_pixel_density(PixelDensity::dpi(dpi_u16));
                    if let Some(icc) = icc_profile {
                        if let Err(e) = enc.set_icc_profile(icc) {
                            warnings.push(format!("ICC 配置文件写入失败: {e}"));
                        }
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
                    if let Some(icc) = icc_profile {
                        if let Err(e) = enc.set_icc_profile(icc) {
                            warnings.push(format!("ICC 配置文件写入失败: {e}"));
                        }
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

    if let Err(e) = fs::rename(&tmp_path, save_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("保存输出文件失败: {e}"));
    }
    Ok(warnings)
}

pub(super) fn write_png_with_phys<W: Write>(writer: &mut W, png: &[u8], ppm: u32) -> std::io::Result<()> {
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
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("photoresizer_enc_{tag}_{}_{nanos}", std::process::id()));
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
            let warnings = save_with_dpi(&path, ext, &rgb, 2, 2, 300, None, 90, &mut enc_buf).unwrap();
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
        assert_eq!(u32::from_be_bytes([data[0], data[1], data[2], data[3]]), 11811);
        assert_eq!(data[8], 1);
        let crc = crc32_ieee(&out[phys..phys + 13]);
        let stored = &out[phys + 13..phys + 17];
        assert_eq!(crc, u32::from_be_bytes([stored[0], stored[1], stored[2], stored[3]]));
    }

    #[test]
    fn temp_output_is_hidden_style_tmp() {
        let p = temp_output_path(Path::new("dir/photo.jpg"));
        let name = p.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("photo.jpg"));
        assert!(name.ends_with(".tmp"));
        assert_eq!(p.parent().unwrap(), Path::new("dir"));
    }
}
