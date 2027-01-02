#Requires -Version 7.0
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

Write-Host "✦ 开始编译「照片尺寸调整工具」v4.4.2 (Release / AVX2 / Fat LTO)..." -ForegroundColor Cyan

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "未检测到 cargo，请先安装 Rust (https://rustup.rs/) 并重启终端。"
}

cargo build --release --target x86_64-pc-windows-msvc

$rawExe = Join-Path $PSScriptRoot "target\x86_64-pc-windows-msvc\release\photo_resizer.exe"
$namedExe = Join-Path $PSScriptRoot "照片尺寸调整工具.exe"
if (-not (Test-Path $rawExe)) {
    throw "编译未生成目标文件: $rawExe"
}

Copy-Item -Path $rawExe -Destination $namedExe -Force
$sizeMb = [Math]::Round((Get-Item $namedExe).Length / 1MB, 2)
Write-Host "✦ 编译完成！生成路径: $namedExe ($sizeMb MB)" -ForegroundColor Green
Write-Host "  提示：可将「照片尺寸调整工具.exe」复制到任意图片文件夹中双击运行（微调预设会保存在同目录 presets.json）。" -ForegroundColor Gray
