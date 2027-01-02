use super::*;

/// IEC 61966-2-1 精确 sRGB (u8) -> Linear RGB (u16, 65536 级精度) 查找表
pub(super) fn srgb_to_linear_lut() -> &'static [u16; 256] {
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
pub(super) fn linear_to_srgb_lut() -> &'static [u8; 65536] {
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

pub(super) fn resize_best_lanczos3(
    owned_src: &mut [u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    prefer_linear: bool,
    scratch: &mut ThreadScratch,
) -> Result<(), String> {
    let src_samples = (src_w as usize) * (src_h as usize) * 3;
    if prefer_linear {
        return resize_linear_u16_lanczos3(
            &owned_src[..src_samples],
            src_w,
            src_h,
            dst_w,
            dst_h,
            scratch,
        );
    }

    let dst_samples = (dst_w as usize) * (dst_h as usize) * 3;
    ensure_len(&mut scratch.dst_srgb, dst_samples, "目标图像缓冲")?;
    let src_fir =
        FirImage::from_slice_u8(src_w, src_h, &mut owned_src[..src_samples], PixelType::U8x3)
            .map_err(|e| format!("构造源图像失败: {e}"))?;
    let mut dst_fir = FirImage::from_slice_u8(
        dst_w,
        dst_h,
        &mut scratch.dst_srgb[..dst_samples],
        PixelType::U8x3,
    )
    .map_err(|e| format!("构造目标图像失败: {e}"))?;
    let resize_opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    scratch
        .resizer
        .resize(&src_fir, &mut dst_fir, &resize_opts)
        .map_err(|e| format!("Lanczos3 缩放失败: {e}"))
}

/// 16 位线性光缩放：sRGB(u8) -> 线性光(u16) -> Lanczos3 AVX2 -> sRGB(u8)
pub(super) fn resize_linear_u16_lanczos3(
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
    ensure_len(&mut scratch.lin_src, src_lin_bytes, "线性源图像缓冲")?;

    // sRGB u8 -> Linear u16（小端字节序，匹配本机 x86_64 U16x3 布局）
    for (&b, out_pair) in src_srgb[..src_samples]
        .iter()
        .zip(scratch.lin_src[..src_lin_bytes].as_chunks_mut::<2>().0)
    {
        let le = to_lin[b as usize].to_ne_bytes();
        out_pair[0] = le[0];
        out_pair[1] = le[1];
    }

    let dst_samples = (dst_w as usize) * (dst_h as usize) * 3;
    let dst_lin_bytes = dst_samples * 2;
    ensure_len(&mut scratch.lin_dst, dst_lin_bytes, "线性目标图像缓冲")?;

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

    ensure_len(&mut scratch.dst_srgb, dst_samples, "目标图像缓冲")?;

    // Linear u16 -> sRGB u8
    for (in_pair, out_b) in scratch.lin_dst[..dst_lin_bytes]
        .as_chunks::<2>()
        .0
        .iter()
        .zip(scratch.dst_srgb[..dst_samples].iter_mut())
    {
        let val = u16::from_ne_bytes([in_pair[0], in_pair[1]]);
        *out_b = to_srgb[val as usize];
    }

    Ok(())
}

/// 从 EXIF 原始字节中读取 ColorSpace (0xA001)：1=sRGB，2=Adobe RGB，65535=未校准
/// 按 EXIF 规范优先从 IFD0 的 ExifIFDPointer (0x8769) 跳入 ExifIFD 读取；若无子表则兼容回退扫描 IFD0。
pub(super) fn parse_exif_colorspace(exif: &[u8]) -> Option<u16> {
    let tiff = if exif.starts_with(b"Exif\0\0") {
        &exif[6..]
    } else {
        exif
    };
    let le = match tiff.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let rd16 = |off: usize| -> Option<u16> {
        let end = off.checked_add(2)?;
        let s = tiff.get(off..end)?;
        Some(if le {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let rd32 = |off: usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let s = tiff.get(off..end)?;
        Some(if le {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    let find_colorspace_in_ifd = |ifd_off: usize| -> Option<u16> {
        let count = rd16(ifd_off)? as usize;
        for i in 0..count {
            let entry = ifd_off.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
            if rd16(entry)? == 0xA001 {
                let ty = rd16(entry + 2)?;
                let n = rd32(entry + 4)?;
                if ty == 3 && n >= 1 {
                    return rd16(entry + 8);
                }
                return None;
            }
        }
        None
    };

    if rd16(2)? != 42 {
        return None;
    }
    let ifd0 = rd32(4)? as usize;
    let count0 = rd16(ifd0)? as usize;
    let mut exif_ifd_ptr: Option<usize> = None;
    let mut direct_cs: Option<u16> = None;

    for i in 0..count0 {
        let entry = ifd0.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        let tag = rd16(entry)?;
        if tag == 0x8769 {
            let ty = rd16(entry + 2)?;
            let n = rd32(entry + 4)?;
            if ty == 4 && n >= 1 {
                exif_ifd_ptr = Some(rd32(entry + 8)? as usize);
            }
        } else if tag == 0xA001 && direct_cs.is_none() {
            let ty = rd16(entry + 2)?;
            let n = rd32(entry + 4)?;
            if ty == 3 && n >= 1 {
                direct_cs = rd16(entry + 8);
            }
        }
    }

    if let Some(sub_off) = exif_ifd_ptr
        && let Some(cs) = find_colorspace_in_ifd(sub_off)
    {
        return Some(cs);
    }
    direct_cs
}

/// Adobe RGB (1998) 解码查找表：u8 -> 线性光 0.0..1.0（gamma = 563/256）
pub(super) fn adobe_rgb_decode_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0.0f32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            *slot = (i as f64 / 255.0).powf(563.0 / 256.0) as f32;
        }
        t
    })
}

/// sRGB 编码查找表（12 位精度，线性光 -> u8）
pub(super) fn srgb_encode_lut_4k() -> &'static [u8; 4097] {
    static LUT: OnceLock<Box<[u8; 4097]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = Box::new([0u8; 4097]);
        for (i, slot) in t.iter_mut().enumerate() {
            let lin = i as f64 / 4096.0;
            let s = if lin <= 0.003_130_8 {
                lin * 12.92
            } else {
                1.055 * lin.powf(1.0 / 2.4) - 0.055
            };
            *slot = (s * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        t
    })
}

/// 无 ICC 但 EXIF 标记 Adobe RGB 的图片：按 Adobe RGB(1998) → XYZ → sRGB 转换（原地写回）
pub(super) fn adobe_rgb_to_srgb_inplace(rgb: &mut [u8]) {
    let dec = adobe_rgb_decode_lut();
    let enc = srgb_encode_lut_4k();
    for px in rgb.as_chunks_mut::<3>().0 {
        let r = dec[px[0] as usize];
        let g = dec[px[1] as usize];
        let b = dec[px[2] as usize];
        // 组合矩阵：Adobe RGB(1998) -> XYZ(D65) -> sRGB（白点保持 1,1,1）
        let sr = 1.39828 * r - 0.39828 * g;
        let sg = g;
        let sb = -0.04294 * g + 1.04294 * b;
        px[0] = enc[(sr.clamp(0.0, 1.0) * 4096.0).round() as usize];
        px[1] = enc[(sg.clamp(0.0, 1.0) * 4096.0).round() as usize];
        px[2] = enc[(sb.clamp(0.0, 1.0) * 4096.0).round() as usize];
    }
}

pub(super) fn read_be_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let s = bytes.get(off..off + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

pub(super) fn read_be_u16(bytes: &[u8], off: usize) -> Option<u16> {
    let s = bytes.get(off..off + 2)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

/// 判断单个 ICC TRC 标签是否等价于 sRGB 传递曲线（para 类型 3，或与 sRGB 曲线吻合的查找表）
pub(super) fn trc_is_srgb(tag: &[u8]) -> Option<bool> {
    let kind = tag.get(0..4)?;
    match kind {
        b"para" => {
            // 参数曲线：function type 3 即 sRGB 传递函数；其余 gamma 曲线不等价
            Some(read_be_u16(tag, 8)? == 3)
        }
        b"curv" => {
            let count = read_be_u32(tag, 8)? as usize;
            if count == 0 {
                return Some(false); // 恒等曲线
            }
            if count == 1 {
                return Some(false); // 纯 gamma
            }
            let data = tag.get(12..12 + count * 2)?;
            let step = (count / 64).max(1);
            let mut i = 0usize;
            while i < count {
                let v = read_be_u16(data, i * 2)? as f64 / 65535.0;
                let s = i as f64 / (count - 1) as f64;
                // ICC TRC curv 表映射方向为：编码值(sRGB) -> 线性光(PCS)
                let expected = if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                };
                if (v - expected).abs() > 0.002 {
                    return Some(false);
                }
                i += step;
            }
            Some(true)
        }
        _ => Some(false),
    }
}

/// ICC 的 RGB 三条 TRC 均为 sRGB 曲线（如 sRGB、Display P3、Rec.2020 等）时，
/// 可以直接套用 sRGB LUT 做 16 位线性光缩放，原始 ICC 仍原样写回，颜色空间不变。
pub(super) fn icc_uses_srgb_trc(profile: &[u8]) -> bool {
    fn parse(profile: &[u8]) -> Option<bool> {
        if profile.len() < 132 {
            return None;
        }
        let count = read_be_u32(profile, 128)? as usize;
        if count == 0 || 132usize.checked_add(count.checked_mul(12)?)? > profile.len() {
            return None;
        }
        let mut tags: [Option<&[u8]>; 3] = [None; 3];
        for i in 0..count {
            let base = 132 + i * 12;
            let sig = profile.get(base..base + 4)?;
            let off = read_be_u32(profile, base + 4)? as usize;
            let size = read_be_u32(profile, base + 8)? as usize;
            let slot = match sig {
                b"rTRC" => 0,
                b"gTRC" => 1,
                b"bTRC" => 2,
                _ => continue,
            };
            tags[slot] = Some(profile.get(off..off.checked_add(size)?)?);
        }
        // 三条通道缺一不可，且都必须匹配 sRGB 曲线
        let mut all_srgb = true;
        for tag in tags {
            all_srgb &= trc_is_srgb(tag?)?;
        }
        Some(all_srgb)
    }

    if let Some(ok) = parse(profile) {
        return ok;
    }
    // 兜底：部分简化 ICC 未提供标准 tag 表，改看描述文本
    let needle = String::from_utf8_lossy(&profile[..profile.len().min(4096)]).to_ascii_lowercase();
    needle.contains("srgb") || needle.contains("display p3")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_icc(trc: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; 128];
        p.extend_from_slice(&3u32.to_be_bytes()); // tag count
        let data_off = 132 + 3 * 12;
        for (i, sig) in [b"rTRC", b"gTRC", b"bTRC"].iter().enumerate() {
            let off = data_off + i * trc.len();
            p.extend_from_slice(*sig);
            p.extend_from_slice(&(off as u32).to_be_bytes());
            p.extend_from_slice(&(trc.len() as u32).to_be_bytes());
        }
        for _ in 0..3 {
            p.extend_from_slice(trc);
        }
        p
    }

    #[test]
    fn srgb_luts_sane() {
        let a = srgb_to_linear_lut();
        let b = linear_to_srgb_lut();
        assert_eq!(a[0], 0);
        assert_eq!(a[255], 65535);
        assert_eq!(b[0], 0);
        assert_eq!(b[65535], 255);
        // 中间灰度 128 应映射到约 0.2159 线性值
        assert!((a[128] as i32 - 14146).abs() < 50);
    }

    #[test]
    fn icc_trc_detection() {
        let mut srgb_para = Vec::from(*b"para");
        srgb_para.extend_from_slice(&[0, 0, 0, 0, 0, 3]);
        assert_eq!(trc_is_srgb(&srgb_para), Some(true));
        let mut gamma_para = Vec::from(*b"para");
        gamma_para.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(trc_is_srgb(&gamma_para), Some(false));
        let mut gamma_curv = Vec::from(*b"curv");
        gamma_curv.extend_from_slice(&[0, 0, 0, 0]);
        gamma_curv.extend_from_slice(&1u32.to_be_bytes());
        gamma_curv.extend_from_slice(&0x0233u16.to_be_bytes());
        assert_eq!(trc_is_srgb(&gamma_curv), Some(false));

        assert!(icc_uses_srgb_trc(&fake_icc(&srgb_para)));
        assert!(!icc_uses_srgb_trc(&fake_icc(&gamma_curv)));
    }

    #[test]
    fn parse_exif_colorspace_little_endian() {
        let mut exif = Vec::new();
        exif.extend_from_slice(b"Exif\0\0");
        exif.extend_from_slice(b"II");
        exif.extend_from_slice(&42u16.to_le_bytes());
        exif.extend_from_slice(&8u32.to_le_bytes());
        exif.extend_from_slice(&1u16.to_le_bytes()); // IFD count
        exif.extend_from_slice(&0xA001u16.to_le_bytes());
        exif.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        exif.extend_from_slice(&1u32.to_le_bytes()); // count
        exif.extend_from_slice(&2u16.to_le_bytes()); // Adobe RGB
        exif.extend_from_slice(&[0, 0]);
        assert_eq!(parse_exif_colorspace(&exif), Some(2));
        assert_eq!(parse_exif_colorspace(b"bad"), None);
    }

    #[test]
    fn parse_exif_colorspace_in_exif_ifd_le_and_be() {
        // 小端：IFD0 -> 0x8769 ExifIFDPointer -> ExifIFD -> 0xA001 ColorSpace=2 (Adobe RGB)
        let mut le = Vec::from(*b"Exif\0\0II");
        le.extend_from_slice(&42u16.to_le_bytes());
        le.extend_from_slice(&8u32.to_le_bytes());
        // IFD0 at 8 (1 entry + next=0 -> 18 bytes, ExifIFD at 26)
        le.extend_from_slice(&1u16.to_le_bytes());
        le.extend_from_slice(&0x8769u16.to_le_bytes());
        le.extend_from_slice(&4u16.to_le_bytes()); // LONG
        le.extend_from_slice(&1u32.to_le_bytes());
        le.extend_from_slice(&26u32.to_le_bytes());
        le.extend_from_slice(&0u32.to_le_bytes());
        // ExifIFD at 26
        le.extend_from_slice(&1u16.to_le_bytes());
        le.extend_from_slice(&0xA001u16.to_le_bytes());
        le.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        le.extend_from_slice(&1u32.to_le_bytes());
        le.extend_from_slice(&2u16.to_le_bytes());
        le.extend_from_slice(&0u16.to_le_bytes());
        le.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse_exif_colorspace(&le), Some(2));

        // 大端：IFD0 -> 0x8769 ExifIFDPointer -> ExifIFD -> 0xA001 ColorSpace=65535
        let mut be = Vec::from(*b"Exif\0\0MM");
        be.extend_from_slice(&42u16.to_be_bytes());
        be.extend_from_slice(&8u32.to_be_bytes());
        be.extend_from_slice(&1u16.to_be_bytes());
        be.extend_from_slice(&0x8769u16.to_be_bytes());
        be.extend_from_slice(&4u16.to_be_bytes());
        be.extend_from_slice(&1u32.to_be_bytes());
        be.extend_from_slice(&26u32.to_be_bytes());
        be.extend_from_slice(&0u32.to_be_bytes());
        be.extend_from_slice(&1u16.to_be_bytes());
        be.extend_from_slice(&0xA001u16.to_be_bytes());
        be.extend_from_slice(&3u16.to_be_bytes());
        be.extend_from_slice(&1u32.to_be_bytes());
        be.extend_from_slice(&65535u16.to_be_bytes());
        be.extend_from_slice(&0u16.to_be_bytes());
        be.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(parse_exif_colorspace(&be), Some(65535));
    }

    #[test]
    fn icc_srgb_curv_table_detected_correctly() {
        let mut srgb_curv = Vec::from(*b"curv\0\0\0\0");
        srgb_curv.extend_from_slice(&1024u32.to_be_bytes());
        for i in 0..1024 {
            let s = i as f64 / 1023.0;
            let lin = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            srgb_curv.extend_from_slice(&((lin * 65535.0).round() as u16).to_be_bytes());
        }
        assert_eq!(trc_is_srgb(&srgb_curv), Some(true));
        assert!(icc_uses_srgb_trc(&fake_icc(&srgb_curv)));

        // 纯 gamma 2.2 的 curv 查找表在暗部与 sRGB 明显不同，应判为 false
        let mut g22_curv = Vec::from(*b"curv\0\0\0\0");
        g22_curv.extend_from_slice(&1024u32.to_be_bytes());
        for i in 0..1024 {
            let s = i as f64 / 1023.0;
            let lin = s.powf(2.2);
            g22_curv.extend_from_slice(&((lin * 65535.0).round() as u16).to_be_bytes());
        }
        assert_eq!(trc_is_srgb(&g22_curv), Some(false));
        assert!(!icc_uses_srgb_trc(&fake_icc(&g22_curv)));
    }

    #[test]
    fn adobe_white_and_black_are_stable() {
        let mut px = vec![255, 255, 255, 0, 0, 0];
        adobe_rgb_to_srgb_inplace(&mut px);
        assert!(px[0] >= 250 && px[1] >= 250 && px[2] >= 250);
        assert_eq!(&px[3..6], &[0, 0, 0]);
    }
}
