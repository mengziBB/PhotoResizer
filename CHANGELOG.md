# Changelog

## v4.5.0

### 无损直通（核心新增）
- 当图片尺寸已经匹配、无需缩放/白边/旋转、无透明通道且无需 EXIF AdobeRGB→sRGB 转换时，不再重新编码：
  - JPEG：保留 ICC/量化表/熵编码数据，剥离 APP1(EXIF/XMP) 与 APP13(IPTC)，改写或插入 JFIF APP0 密度为目标 DPI
  - PNG：剥离 eXIf / tEXt / zTXt / iTXt，重写 pHYs 并重算 CRC，IDAT 与 iCCP 原样保留
  - BMP：仅改写文件头中的像素密度字段，像素数据原样保留
  - WebP 因不支持写入 DPI，仍走有损重编码并在日志提示
- 直通回退到重编码时，日志如实显示「直通重编码·未缩放」，不再误标成「16位线性光」
- 直通产物仍采用临时文件 + 原子重命名，失败时自动清理

### 文件备份与恢复
- `presets.json` 损坏时自动复制为 `presets.json.bak` 后再回退默认预设
- `settings.json` 损坏时自动备份为 `settings.json.bak` 并回退默认设置；质量值非法时给出日志告警

### 工程质量
- CI 新增 `cargo fmt --all -- --check` 与 `cargo clippy --all-targets -- -D warnings` 静态检查
- CI 构建产物统一重命名为 `PhotoResizer.exe` 后上传
- 按 rustfmt 统一代码格式，并按 clippy 建议替换若干集合 API 与合并条件判断
- 新增 5 项测试：JPEG/PNG/BMP 无损直通改写、真实流程尺寸匹配直通、预设/设置损坏备份（测试总数 21 项）

## v4.4.2

- EXIF ColorSpace 解析按规范经 IFD0 的 ExifIFDPointer (0x8769) 跳转 ExifIFD 读取，IFD0 直接值作为兜底；偏移计算全部 checked，损坏 EXIF 不再可能溢出
- 修正 ICC `curv` 查找表的比较方向（设备编码值 → 线性光 PCS 应与 sRGB 解码曲线比较），容差收紧至 0.002，sRGB `curv` 表 ICC 现在能正确识别并走 16 位线性光路径
- 日志增加硬上限 1000 条：优先保留失败/告警记录，超过硬上限时丢弃最旧记录，防止大量失败时界面卡顿
- 保存预设确认弹窗支持 `Esc` 取消
- “刷新 / 选择文件夹”按钮宽度随窗口列宽自适应，最小窗口下不再挤压溢出
- 新增测试：ExifIFD 小端/大端解析、sRGB/gamma 2.2 `curv` 表识别（测试总数 17 项）

## v4.4.1（紧急修复）

- 修复 v4.4.0 中“文件读取缓冲按需增长”误把 `read_buf` 长度扩成全零、导致所有图片报
  `创建解码器失败: The image format could not be determined` 的回归问题
- 新增真实 JPEG 读取→缩放→保存的回归测试（测试总数 15 项）

## v4.4.0（稳定性与画质优化）

### 稳定性
- 长边 / 短边 / DPI 增加上限校验，并用 `try_reserve` 防止超大尺寸导致 OOM 崩溃
- 工作线程缓冲改为按需增长，批次结束后释放，不再每线程常驻约 108 MB
- `panic = "unwind"` + 单张图片 `catch_unwind` 隔离：异常图片只记录失败，不拖垮整批任务
- 所有输出先写同目录临时文件再原子重命名，失败自动清理残片
- 支持中途停止处理；关闭窗口时自动取消并等待当前文件安全写完
- 解码器设置边长与内存分配上限，防御异常图片 / 解压炸弹

### 画质与体积
- sRGB / Display P3 等 sRGB 传递曲线的 ICC 图片也走 16 位线性光 Lanczos3，原始 ICC 原样保留
- Adobe RGB / ProPhoto 等不同 TRC 的 ICC 保持原色彩空间缩放，并在日志中如实标注
- PNG 改用高压缩率 + 自适应滤波，体积显著降低
- WebP 改为有损编码（质量跟随 JPG 档位），并告警提示不写入 ICC/DPI
- BMP 处理前在日志中提醒无压缩、体积很大
- ICC 配置写入失败不再静默忽略，会记录在结果日志中
- 无 ICC 但 EXIF ColorSpace 标记 Adobe RGB 的图片，自动转换到 sRGB 后处理
- 输出日志记录「原图尺寸 → 输出尺寸」

### 界面与交互
- 主界面支持纵向滚动，最小窗口高度降至 600，适配小屏和高缩放
- 自绘按钮 / 预设 / 开关支持手型光标、Tab 聚焦、回车/空格触发及无障碍标签
- 横竖构图开关整条胶囊区域均可点击切换
- 修复分横竖模式下「打开输出」只判断横构图目录的问题
- 日志保留失败/告警记录，新增「仅看失败」筛选与「导出日志」
- JPG/WebP 质量档位持久化到 `settings.json`

### 工程质量
- 新增 14 项单元/集成测试，并接入 GitHub Actions CI
- `presets.json` / `settings.json` 原子写入；预设损坏时给出日志告警
- 文件扫描改为不区分大小写的自然排序（IMG_2 排在 IMG_10 前）
- `ui.rs`、`processor.rs` 拆分为子模块：`ui/widgets.rs`、`processor/color.rs`、`processor/encode.rs`
- 清理过期注释与文案，补充 MIT LICENSE 与 README

## v4.3.0
- 保留 ICC 配置文件；读取 EXIF 方向自动纠正
- WebP 无损输出；移除顶部标题区与线程数徽标
- 预设顺序调整为 1寸、2寸置顶；自定义长边默认 3500
- JPG 质量档位改为 80 / 90 / 100，默认 90
- 移除全部弹出通知横幅，结果统一显示在底部日志

## v4.1.0
- JPG 输出质量可调（85 / 92 / 95 / 100，默认 92），修复文件体积异常增大

## v4.0.0
- 初始版本：16 位线性光 Lanczos3（AVX2 SIMD + Rayon 并行）
- 印刷尺寸预设、横竖构图分拣、DPI 写入、图标与毛玻璃胶囊界面
