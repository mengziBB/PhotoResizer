use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use serde_json::Value;
use windows_sys::Win32::Networking::WinInet::{
    HTTP_QUERY_CONTENT_LENGTH, HTTP_QUERY_FLAG_NUMBER, HTTP_QUERY_STATUS_CODE, HttpQueryInfoW,
    INTERNET_FLAG_NO_CACHE_WRITE, INTERNET_FLAG_NO_UI, INTERNET_FLAG_RELOAD, INTERNET_FLAG_SECURE,
    INTERNET_OPEN_TYPE_PRECONFIG, INTERNET_OPTION_CONNECT_TIMEOUT, INTERNET_OPTION_RECEIVE_TIMEOUT,
    INTERNET_OPTION_SEND_TIMEOUT, InternetCloseHandle, InternetOpenUrlW, InternetOpenW,
    InternetReadFile, InternetSetOptionW,
};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const API_LATEST_URL: &str = "https://api.github.com/repos/mengziBB/PhotoResizer/releases/latest";
const LATEST_PAGE_URL: &str = "https://github.com/mengziBB/PhotoResizer/releases/latest";
const RELEASES_ATOM_URL: &str = "https://github.com/mengziBB/PhotoResizer/releases.atom";
const DOWNLOAD_BASE_URL: &str = "https://github.com/mengziBB/PhotoResizer/releases/download";
const MAX_API_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: usize = 120 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    /// 例如 v4.6.0
    pub tag: String,
    /// 例如 4.6.0
    pub version: String,
    pub download_url: String,
    pub size: u64,
}

#[derive(Debug)]
pub enum UpdateEvent {
    CheckResult(Result<Option<UpdateInfo>, String>),
    DownloadProgress { downloaded: u64, total: u64 },
    DownloadDone(PathBuf),
    DownloadFailed(String),
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct InetHandle(*mut c_void);
impl Drop for InetHandle {
    fn drop(&mut self) {
        unsafe {
            InternetCloseHandle(self.0);
        }
    }
}

/// 通过 WinINet 发起 HTTPS GET（自动使用系统代理设置、自动跟随重定向）
fn http_get(
    url: &str,
    headers: Option<&str>,
    max_bytes: usize,
    mut on_progress: impl FnMut(u64),
) -> Result<Vec<u8>, String> {
    if !url.starts_with("https://") {
        return Err("仅允许 HTTPS 地址".to_string());
    }
    unsafe {
        let agent = wide(&format!("PhotoResizer/{}", CURRENT_VERSION));
        let h_internet = InetHandle(InternetOpenW(
            agent.as_ptr(),
            INTERNET_OPEN_TYPE_PRECONFIG,
            std::ptr::null(),
            std::ptr::null(),
            0,
        ));
        if h_internet.0.is_null() {
            return Err(format!(
                "初始化网络失败: {}",
                std::io::Error::last_os_error()
            ));
        }
        // 超时设置，避免网络不可达时长时间无响应
        for (opt, ms) in [
            (INTERNET_OPTION_CONNECT_TIMEOUT, 10_000u32),
            (INTERNET_OPTION_SEND_TIMEOUT, 15_000u32),
            (INTERNET_OPTION_RECEIVE_TIMEOUT, 20_000u32),
        ] {
            let val = ms;
            InternetSetOptionW(
                h_internet.0,
                opt,
                (&val as *const u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
        }

        let url_w = wide(url);
        let headers_w = headers.map(wide);
        let (hdr_ptr, hdr_len) = match &headers_w {
            Some(h) => (h.as_ptr(), u32::MAX),
            None => (std::ptr::null(), 0),
        };
        let flags = INTERNET_FLAG_SECURE
            | INTERNET_FLAG_RELOAD
            | INTERNET_FLAG_NO_UI
            | INTERNET_FLAG_NO_CACHE_WRITE;
        let h_url = InetHandle(InternetOpenUrlW(
            h_internet.0,
            url_w.as_ptr(),
            hdr_ptr,
            hdr_len,
            flags,
            0,
        ));
        if h_url.0.is_null() {
            return Err(format!("连接失败: {}", std::io::Error::last_os_error()));
        }

        // 检查 HTTP 状态码
        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let q_ok = HttpQueryInfoW(
            h_url.0,
            HTTP_QUERY_STATUS_CODE | HTTP_QUERY_FLAG_NUMBER,
            (&mut status as *mut u32).cast::<c_void>(),
            &mut status_len,
            std::ptr::null_mut(),
        );
        if q_ok == 0 {
            return Err(format!(
                "读取网络响应失败: {}",
                std::io::Error::last_os_error()
            ));
        }
        if !(200..300).contains(&status) {
            return Err(format!(
                "HTTP {status}（可能触发了 GitHub API 访问频率限制）"
            ));
        }

        let mut out: Vec<u8> = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut last_report = Instant::now();
        loop {
            let mut read: u32 = 0;
            let ok = InternetReadFile(
                h_url.0,
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len() as u32,
                &mut read,
            );
            if ok == 0 {
                return Err(format!("下载中断: {}", std::io::Error::last_os_error()));
            }
            if read == 0 {
                break;
            }
            out.extend_from_slice(&buf[..read as usize]);
            if out.len() > max_bytes {
                return Err(format!(
                    "下载内容超过上限 {:.0} MB，已中止",
                    max_bytes as f64 / 1_048_576.0
                ));
            }
            if last_report.elapsed() >= Duration::from_millis(120) {
                last_report = Instant::now();
                on_progress(out.len() as u64);
            }
        }
        on_progress(out.len() as u64);
        Ok(out)
    }
}

/// 解析版本号为数字段：v4.6.0 / 4.6.0-beta -> [4, 6, 0]
fn version_parts(v: &str) -> Option<Vec<u64>> {
    let core = v
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?;
    let parts: Vec<u64> = core
        .split('.')
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if parts.is_empty() { None } else { Some(parts) }
}

pub fn is_newer(remote: &str, current: &str) -> bool {
    let (Some(r), Some(c)) = (version_parts(remote), version_parts(current)) else {
        return false;
    };
    let n = r.len().max(c.len());
    for i in 0..n {
        let a = r.get(i).copied().unwrap_or(0);
        let b = c.get(i).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    false
}

fn parse_latest_release(body: &[u8]) -> Result<Option<UpdateInfo>, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("解析更新信息失败: {e}"))?;
    if let Some(msg) = v.get("message").and_then(|m| m.as_str()) {
        return Err(format!("GitHub API: {msg}"));
    }
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or_else(|| "更新信息缺少 tag_name".to_string())?;
    if !is_newer(tag, CURRENT_VERSION) {
        return Ok(None);
    }

    // 优先选择正式发布附件 PhotoResizer-vX.Y.Z.exe；其次任意 .exe 附件
    let mut chosen: Option<(String, u64)> = None;
    let mut fallback: Option<(String, u64)> = None;
    if let Some(assets) = v.get("assets").and_then(|a| a.as_array()) {
        for a in assets {
            let (Some(name), Some(url)) = (
                a.get("name").and_then(|n| n.as_str()),
                a.get("browser_download_url").and_then(|u| u.as_str()),
            ) else {
                continue;
            };
            let size = a.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
            if !name.to_ascii_lowercase().ends_with(".exe") || !url.starts_with("https://") {
                continue;
            }
            if name.to_ascii_lowercase().starts_with("photoresizer") {
                chosen = Some((url.to_string(), size));
                break;
            }
            if fallback.is_none() {
                fallback = Some((url.to_string(), size));
            }
        }
    }
    let Some((download_url, size)) = chosen.or(fallback) else {
        return Err(format!("版本 {tag} 未找到可下载的 Windows exe 附件"));
    };
    Ok(Some(UpdateInfo {
        tag: tag.to_string(),
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        download_url,
        size,
    }))
}

fn check_latest_api() -> Result<Option<UpdateInfo>, String> {
    let headers = "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n";
    let body = http_get(API_LATEST_URL, Some(headers), MAX_API_RESPONSE, |_| {})?;
    parse_latest_release(&body)
}

/// 打开 URL 并返回 Content-Length（0 表示未知），不读取正文
fn http_probe(url: &str) -> Result<u64, String> {
    if !url.starts_with("https://") {
        return Err("仅允许 HTTPS 地址".to_string());
    }
    unsafe {
        let agent = wide(&format!("PhotoResizer/{}", CURRENT_VERSION));
        let h_internet = InetHandle(InternetOpenW(
            agent.as_ptr(),
            INTERNET_OPEN_TYPE_PRECONFIG,
            std::ptr::null(),
            std::ptr::null(),
            0,
        ));
        if h_internet.0.is_null() {
            return Err(format!(
                "初始化网络失败: {}",
                std::io::Error::last_os_error()
            ));
        }
        for (opt, ms) in [
            (INTERNET_OPTION_CONNECT_TIMEOUT, 10_000u32),
            (INTERNET_OPTION_SEND_TIMEOUT, 15_000u32),
            (INTERNET_OPTION_RECEIVE_TIMEOUT, 20_000u32),
        ] {
            let val = ms;
            InternetSetOptionW(
                h_internet.0,
                opt,
                (&val as *const u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
        }
        let url_w = wide(url);
        let flags = INTERNET_FLAG_SECURE
            | INTERNET_FLAG_RELOAD
            | INTERNET_FLAG_NO_UI
            | INTERNET_FLAG_NO_CACHE_WRITE;
        let h_url = InetHandle(InternetOpenUrlW(
            h_internet.0,
            url_w.as_ptr(),
            std::ptr::null(),
            0,
            flags,
            0,
        ));
        if h_url.0.is_null() {
            return Err(format!("连接失败: {}", std::io::Error::last_os_error()));
        }
        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        if HttpQueryInfoW(
            h_url.0,
            HTTP_QUERY_STATUS_CODE | HTTP_QUERY_FLAG_NUMBER,
            (&mut status as *mut u32).cast::<c_void>(),
            &mut status_len,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(format!(
                "读取网络响应失败: {}",
                std::io::Error::last_os_error()
            ));
        }
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }

        // 正文长度（用于下载进度显示）
        let mut content_len: u32 = 0;
        let mut cl_len = std::mem::size_of::<u32>() as u32;
        let size = if HttpQueryInfoW(
            h_url.0,
            HTTP_QUERY_CONTENT_LENGTH | HTTP_QUERY_FLAG_NUMBER,
            (&mut content_len as *mut u32).cast::<c_void>(),
            &mut cl_len,
            std::ptr::null_mut(),
        ) != 0
        {
            content_len as u64
        } else {
            0
        };
        Ok(size)
    }
}

/// 网页方式：GET github.com/.../releases/latest（自动跟随 302 到 tag 页面），
/// 从页面 HTML 中解析 releases/tag/vX.Y.Z；不受 GitHub API 60 次/小时限流影响。
fn parse_tag_from_release_html(html: &str) -> Option<String> {
    let marker = "releases/tag/";
    let mut from = 0usize;
    while let Some(rel) = html[from..].find(marker) {
        let start = from + rel + marker.len();
        let rest = &html[start..];
        let tag: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
            .collect();
        let valid = tag
            .chars()
            .next()
            .is_some_and(|c| c == 'v' || c == 'V' || c.is_ascii_digit())
            && tag.chars().nth(1).is_some_and(|c| c.is_ascii_digit());
        if valid {
            return Some(tag);
        }
        // 跳过模板占位符（如 route-pattern 里的 releases/tag/*name）
        from = start;
        if from >= html.len() {
            break;
        }
    }
    None
}

fn build_update_for_tag(tag: String) -> Result<Option<UpdateInfo>, String> {
    if !is_newer(&tag, CURRENT_VERSION) {
        return Ok(None);
    }
    let download_url = format!("{DOWNLOAD_BASE_URL}/{tag}/PhotoResizer-{tag}.exe");
    let size = http_probe(&download_url)
        .map_err(|e| format!("版本 {tag} 的安装包地址不可用（{download_url}）: {e}"))?;
    Ok(Some(UpdateInfo {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        tag,
        download_url,
        size,
    }))
}

fn check_latest_web() -> Result<Option<UpdateInfo>, String> {
    let body = http_get(LATEST_PAGE_URL, None, MAX_API_RESPONSE, |_| {})?;
    let html = String::from_utf8_lossy(&body);
    let tag = parse_tag_from_release_html(&html)
        .ok_or_else(|| "未能从最新版本页面解析版本号".to_string())?;
    build_update_for_tag(tag)
}

/// GitHub Releases Atom 源：纯 XML、无需登录、不限流，页面结构变化时作为可靠回退
fn check_latest_atom() -> Result<Option<UpdateInfo>, String> {
    let body = http_get(RELEASES_ATOM_URL, None, MAX_API_RESPONSE, |_| {})?;
    let xml = String::from_utf8_lossy(&body);
    let tag = parse_tag_from_release_html(&xml)
        .ok_or_else(|| "未能从 Releases Atom 源解析版本号".to_string())?;
    build_update_for_tag(tag)
}

pub fn check_latest() -> Result<Option<UpdateInfo>, String> {
    // 依次尝试：releases/latest 页面重定向 → Releases Atom 源 → GitHub API
    let mut errors: Vec<String> = Vec::new();
    match check_latest_web() {
        Ok(info) => return Ok(info),
        Err(e) => errors.push(format!("页面解析失败（{e}）")),
    }
    match check_latest_atom() {
        Ok(info) => return Ok(info),
        Err(e) => errors.push(format!("Atom 源失败（{e}）")),
    }
    match check_latest_api() {
        Ok(info) => Ok(info),
        Err(e) => {
            errors.push(format!("API 失败（{e}）"));
            Err(errors.join("；"))
        }
    }
}

pub fn spawn_check(tx: Sender<UpdateEvent>) {
    std::thread::spawn(move || {
        let res = check_latest();
        let _ = tx.send(UpdateEvent::CheckResult(res));
    });
}

pub fn spawn_download(info: UpdateInfo, tx: Sender<UpdateEvent>) {
    std::thread::spawn(move || {
        let total = info.size;
        let mut last_sent = 0u64;
        let result = http_get(&info.download_url, None, MAX_DOWNLOAD_BYTES, |n| {
            let should_send =
                last_sent == 0 || n >= total || n.saturating_sub(last_sent) >= 256 * 1024;
            if should_send {
                last_sent = n;
                let _ = tx.send(UpdateEvent::DownloadProgress {
                    downloaded: n,
                    total,
                });
            }
        });
        let bytes = match result {
            Ok(b) => b,
            Err(e) => {
                let _ = tx.send(UpdateEvent::DownloadFailed(e));
                return;
            }
        };
        if bytes.len() < 1024 * 1024 || bytes.get(0..2) != Some(b"MZ") {
            let _ = tx.send(UpdateEvent::DownloadFailed(
                "下载的文件不是有效的 Windows 可执行文件".to_string(),
            ));
            return;
        }
        let path = std::env::temp_dir().join(format!("PhotoResizer_update_{}.exe", info.version));
        if let Err(e) = fs::write(&path, &bytes) {
            let _ = tx.send(UpdateEvent::DownloadFailed(format!("写入更新包失败: {e}")));
            return;
        }
        let _ = tx.send(UpdateEvent::DownloadDone(path));
    });
}

fn ps_quote(s: &str) -> String {
    s.replace('\'', "''")
}

/// 写入并启动一个隐藏的 PowerShell 更新脚本；脚本等待当前进程退出后替换 exe 并重新启动。
/// 启动成功后调用方应立即 `std::process::exit(0)`。
pub fn launch_updater(new_exe: &Path) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
    if !new_exe.is_file() {
        return Err("更新包不存在".to_string());
    }
    let target = current.to_string_lossy().to_string();
    let new_path = new_exe.to_string_lossy().to_string();
    let pid = std::process::id();
    let script_path = std::env::temp_dir().join(format!("PhotoResizer_update_{pid}.ps1"));
    let script = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\r\n\
$target = '{target}'\r\n\
$new = '{new}'\r\n\
$pidToWait = {pid}\r\n\
$deadline = (Get-Date).AddSeconds(40)\r\n\
while ((Get-Process -Id $pidToWait -ErrorAction SilentlyContinue) -and ((Get-Date) -lt $deadline)) {{ Start-Sleep -Milliseconds 300 }}\r\n\
Start-Sleep -Milliseconds 700\r\n\
$stage = $target + '.new'\r\n\
Copy-Item -LiteralPath $new -Destination $stage -Force\r\n\
if (Test-Path -LiteralPath $stage) {{\r\n\
  Remove-Item -LiteralPath ($target + '.old') -Force\r\n\
  if (Test-Path -LiteralPath $target) {{ Move-Item -LiteralPath $target -Destination ($target + '.old') -Force }}\r\n\
  Move-Item -LiteralPath $stage -Destination $target -Force\r\n\
}}\r\n\
if (Test-Path -LiteralPath $target) {{ Start-Process -FilePath $target }}\r\n\
Remove-Item -LiteralPath $new -Force\r\n\
Remove-Item -LiteralPath $PSCommandPath -Force\r\n",
        target = ps_quote(&target),
        new = ps_quote(&new_path),
        pid = pid,
    );
    // UTF-8 BOM，确保 Windows PowerShell 5.1 正确读取中文路径
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(script.replace('\n', "\r\n").as_bytes());
    fs::write(&script_path, bytes).map_err(|e| format!("写入更新脚本失败: {e}"))?;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("powershell")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("启动更新脚本失败: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison() {
        assert!(is_newer("v4.6.0", "4.5.2"));
        assert!(is_newer("v4.5.10", "4.5.2"));
        assert!(is_newer("4.6", "4.5.9"));
        assert!(!is_newer("v4.5.2", "4.5.2"));
        assert!(!is_newer("v4.5.1", "4.5.2"));
        assert!(!is_newer("bad", "4.5.2"));
        assert!(version_parts("v4.6.0-beta+1").is_some());
    }

    #[test]
    fn parse_release_picks_exe_asset() {
        let json = br#"{
            "tag_name": "v9.9.9",
            "assets": [
                {"name": "notes.txt", "size": 10, "browser_download_url": "https://example.com/a.txt"},
                {"name": "PhotoResizer-v9.9.9.exe", "size": 123456789, "browser_download_url": "https://example.com/PhotoResizer.exe"}
            ]
        }"#;
        let info = parse_latest_release(json).unwrap().unwrap();
        assert_eq!(info.tag, "v9.9.9");
        assert_eq!(info.version, "9.9.9");
        assert_eq!(info.download_url, "https://example.com/PhotoResizer.exe");
        assert_eq!(info.size, 123456789);
    }

    #[test]
    fn parse_tag_from_html_skips_route_template() {
        let html = r#"<meta name="route-pattern" content="/:user_id/:repository/releases/tag/*name" />
            <meta property="og:url" content="https://github.com/u/r/releases/tag/v4.5.2" />"#;
        assert_eq!(parse_tag_from_release_html(html).as_deref(), Some("v4.5.2"));
        assert_eq!(parse_tag_from_release_html("<html>no tag</html>"), None);
    }

    #[test]
    #[ignore]
    fn live_check_github() {
        let r = check_latest();
        println!("live check result: {r:?}");
        assert!(r.is_ok(), "GitHub 检查失败: {r:?}");
    }

    #[test]
    fn parse_release_ignores_older_or_error() {
        let older = br#"{"tag_name":"v0.0.1","assets":[]}"#;
        assert!(parse_latest_release(older).unwrap().is_none());
        let err = br#"{"message":"API rate limit exceeded"}"#;
        assert!(
            parse_latest_release(err)
                .unwrap_err()
                .contains("rate limit")
        );
    }
}
