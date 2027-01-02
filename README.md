# PhotoResizer · 照片尺寸调整工具

高印刷画质的 Windows 批量图片尺寸处理工具，使用 Rust + egui 编写，青春毛玻璃胶囊风格界面，单文件 EXE 即开即用。

![screenshot](docs/screenshot.png)

## 功能特性

- **批量处理**：扫描当前目录内的 JPG / JPEG / PNG / BMP / WebP 图片并并行处理
- **印刷级缩放**：16 位线性光空间 Lanczos3 重采样（AVX2 加速）；无 ICC 或 sRGB 传递曲线 ICC（sRGB / Display P3）的图片走 16 位线性光，Adobe RGB / ProPhoto 等在原色彩空间直接缩放
- **色彩管理**：保留原图 ICC 配置文件（Display P3 / Adobe RGB 等）；无 ICC 但 EXIF 标记 Adobe RGB 时自动转换到 sRGB；ICC 写入失败会在日志告警
- **稳定可靠**：输入尺寸上限校验、解码资源限制、线程缓冲按需分配并批次结束后释放、单张图片异常隔离、临时文件 + 原子重命名输出、可中途停止并安全收尾
- **无损直通**：尺寸已匹配且无需旋转/白边/透明合成/色彩转换的 JPG / PNG / BMP 不重编码像素，仅剥离 EXIF/文本元数据（保留 ICC）并改写 DPI；避免二次有损压缩与文件膨胀
- **配置自愈**：`presets.json` / `settings.json` 损坏时自动备份为 `.bak` 并回退默认值，不会直接丢失
- **推送更新**：启动自动检查 GitHub 最新 Release，发现新版本显示横幅，一键下载并替换重启；使用系统 WinINet（自动跟随系统代理）
- **方向纠正**：读取 EXIF 方向并自动旋转，手机/相机竖拍照片不再被误判为横构图
- **透明处理**：RGBA 透明像素自动按白底合成
- **尺寸预设**：1寸 / 2寸 / 4寸 / 5寸 / 6寸 / 大6寸 / 7寸 / 8寸 / 小12寸 / 16寸 / 自定义尺寸 / 自定义长边
- **预设保存**：微调后的预设可保存到 EXE 同目录的 `presets.json`
- **JPG 质量可选**：标准 80 / 推荐 90 / 极限 100（默认 90，画质与体积平衡），选择会保存到 `settings.json`
- **格式体积优化**：PNG 使用高压缩率 + 自适应滤波；WebP 使用有损编码（质量跟随 JPG 档位）；BMP 无压缩会在处理前提醒
- **DPI 写入**：JPEG / PNG / BMP 写入准确 DPI；WebP 不支持写入 DPI 与 ICC 会在日志中明确提示
- **输出分拣**：可选区分横竖构图，分别保存到 `横构图_已处理` / `竖构图_已处理`；默认输出到 `已处理`
- **实时日志**：底部日志记录每张图片的「原图尺寸 → 输出尺寸」与结果，支持仅看失败、导出日志；失败/告警记录优先保留（最多 1000 条，防止界面卡顿），无多余弹窗

## 界面说明

- 顶部：工作目录与当前路径，下方为 `待处理数量` / `刷新` / `选择文件夹`
- 常用尺寸预设：三列胶囊网格，点击即可切换
- 参数区：长边、短边、DPI、保存预设、JPG 质量、横竖构图区分开关
- 操作区：开始处理 / 打开输出，下方为进度条与实时日志

## 运行

直接运行 Release 中的 `PhotoResizer-v4.6.1.exe`（可重命名为 `照片尺寸调整工具.exe`）即可。软件默认扫描 EXE 所在目录的图片，也可以点击“选择文件夹”或把文件夹拖进窗口。

处理结果输出到当前目录下的 `已处理` 文件夹（开启横竖构图区分时为 `横构图_已处理` 和 `竖构图_已处理`）。

## 从源码编译

环境要求：

- Rust 1.85+（edition 2024）
- Windows x64，MSVC 工具链

```powershell
cargo build --release --target x86_64-pc-windows-msvc
```

或直接运行：

```powershell
.\build.ps1
```

生成的可执行文件位于 `target\x86_64-pc-windows-msvc\release\photo_resizer.exe`。

## 项目结构

```text
.
├─ .cargo/config.toml      # target-cpu=x86-64-v3（AVX2/FMA）
├─ assets/                 # 应用图标（ico 多尺寸 / 64px png / 内嵌 rgba）
├─ build.rs                # 嵌入 Windows 图标与文件描述
├─ src/
│  ├─ main.rs              # 窗口初始化、中文字体、主题
│  ├─ model.rs             # 预设模型、任务参数、设置与预设持久化
│  ├─ processor/
│  │  ├─ mod.rs            # 批处理调度、单图流程、白边合成
│  │  ├─ color.rs          # sRGB/Adobe LUT、ICC/EXIF 解析、Lanczos3 缩放
│  │  └─ encode.rs         # 原子写入、JPEG/PNG/BMP/WebP 编码与 DPI 写入
│  └─ ui/
│     ├─ mod.rs            # 应用状态、事件处理与主界面布局
│     └─ widgets.rs        # 毛玻璃背景与自绘胶囊控件
├─ .github/workflows/ci.yml # Windows 测试 + Release 构建 CI
├─ CHANGELOG.md
├─ LICENSE（MIT）
└─ README.md
```

## 说明

- 输出保持原扩展名与原文件名。照片类素材如需更小体积，可在界面选择“标准 80”或“推荐 90”。
- 预设默认值：1寸 2067×1476@1500、2寸 2835×1949@1500、自定义长边 3500（短边自适应）@300。
- 元数据策略：保留原图 ICC 与方向信息（方向已物理纠正）；其余 EXIF（相机、GPS、拍摄时间等）不写入输出，以保护隐私并减小体积。无损直通路径同样会剥离 EXIF/文本元数据并保留 ICC。
- 输出尺寸限制：单边 ≤ 30000 px，总像素 ≤ 1.2 亿；输入图片单边 ≤ 30000 px、单文件 ≤ 256 MB、解码分配 ≤ 1 GiB。
- 已知限制：有损 WebP 输出不写入 ICC 与 DPI（会在日志中提示）；BMP 为无压缩格式，文件体积较大。

## 测试与 CI

```powershell
cargo test --release --target x86_64-pc-windows-msvc
```

GitHub Actions 会在 Windows 上自动执行 `cargo fmt --check`、`cargo clippy -D warnings`、单元测试，并构建、重命名（`PhotoResizer.exe`）后上传可执行文件。
