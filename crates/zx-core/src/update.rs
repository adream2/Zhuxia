//! 软件更新：查最新 Release → 下载运行产物（zip）→ 校验 → 解压出可替换的 exe。
//!
//! 四条设计约束：
//!
//! 1. **更新源唯一且不可配**（`cfg::UPDATE_API`）。曾经支持"镜像前缀"，已移除：
//!    镜像在它那一侧终止 TLS，能同时替换 zip 与 `SHA256SUMS.txt`，哈希校验必然"通过"，
//!    而结果是**以管理员权限替换并运行**。要恢复加速，正确做法是给发布物加签名
//!    （内置公钥验签），而不是信任一个 HTTP 中转。
//! 2. **校验失败即停止（fail-closed）**。取不到校验文件、校验文件里没有这个包、
//!    哈希对不上——一律拒绝安装，并说清是哪一步、要不要重试。绝不"跳过校验继续装"。
//! 3. **失败要说人话**。以前检查更新是 `None` 就静默返回，用户只看到"没有更新"。
//!    这里把真实错误（HTTP 状态 / WinHTTP 错误码 / 限流分钟数）带出来，设置页直接展示。
//! 4. **预览版也要能收到更新**。本项目的预览版在 GitHub 上被标成 prerelease，
//!    `releases/latest` 永远返回 404；所以 404 时会退到 `releases` 列表取最新一条。
//!
//! 安装（替换正在运行的 exe）不在这里：那是宿主进程的活，见 `zhuxia::updater`。

use std::path::{Path, PathBuf};

use crate::http;

/// GitHub API 要求带 User-Agent，否则直接 403。
const UA: &str = concat!("Zhuxia/", env!("CARGO_PKG_VERSION"));

/// 查版本号的超时：国内直连常常是"能连上但很慢"，8 秒足够区分"慢"和"不通"。
const CHECK_TIMEOUT_MS: u32 = 8_000;
/// 下载的单块接收超时（不是总时长）：大文件在慢速链路上每块都可能要几秒。
const DOWNLOAD_TIMEOUT_MS: u32 = 20_000;
/// 安装包体积上限的兜底（正常只有 10–20 MB）。
const MAX_ASSET_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    pub url: String,
}

#[derive(Clone, Debug, Default)]
pub struct Release {
    pub tag: String,
    /// 去掉前缀 `v` 的版本号（`v0.0.6` → `0.0.6`）
    pub version: String,
    /// Release 说明（截断到几百字，够设置页展示重点即可）
    pub notes: String,
    /// Release 页面地址
    pub page: String,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, Default)]
pub struct Downloaded {
    pub zip: PathBuf,
    pub bytes: u64,
}

/// 更新包与临时文件的落点：`<exe>/update/`（与 settings.yaml 同级，卸载即可清干净）。
pub fn update_dir() -> PathBuf {
    crate::cfg::run_dir().join("update")
}

/// 语义化版本比较：`v0.0.6` 比 `0.0.5` 新。
pub fn is_newer(tag: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u32> {
        s.trim_start_matches('v')
            .split(['.', '-', '+'])
            .map(|p| p.parse::<u32>().unwrap_or(0))
            .collect()
    };
    let a = parse(tag);
    let b = parse(current);
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

/// 查最新版本。只有 GitHub 直连一条路——`check` 不提供任何"换源"开关，见模块注释。
///
/// 返回的错误串会带出真实原因，例如 `HTTP 403（GitHub API 限流…）` /
/// `连接 api.github.com 失败（Win32 12029）`。
pub fn check() -> Result<Release, String> {
    let api = crate::cfg::UPDATE_API.trim_end_matches('/');

    // 先问 latest（正式版），404 再退到列表（预览版全是 prerelease，latest 会 404）。
    let endpoints = [
        (format!("{api}/releases/latest"), "latest"),
        (format!("{api}/releases?per_page=10"), "list"),
    ];

    let mut errors: Vec<String> = Vec::new();
    for (endpoint, kind) in endpoints {
        match fetch_one(&endpoint, kind) {
            Ok(r) => return Ok(r),
            Err(e) => {
                // 404 是"这个仓库还没发过正式版"，交给下一个 endpoint 处理，
                // 不进错误列表——否则最终错误串会以一句吓人的 404 开头。
                if e.starts_with("HTTP 404") {
                    continue;
                }
                errors.push(e);
            }
        }
    }

    if errors.is_empty() {
        return Err("上游还没有发布任何可用版本（releases 为空）".into());
    }
    Err(format!(
        "{}。检查更新只走 GitHub 官方源，请确认网络能访问 api.github.com（必要时配置系统代理）",
        errors.join("；")
    ))
}

fn fetch_one(url: &str, kind: &str) -> Result<Release, String> {
    let resp = http::request(
        "GET",
        url,
        &[
            ("User-Agent", UA),
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
        ],
        None,
        // 空 = 走系统代理配置（与采样、图床一致）
        "",
        CHECK_TIMEOUT_MS,
    )?;

    match resp.status {
        200..=299 => {}
        403 | 429 => {
            let wait = resp
                .rate_reset
                .and_then(|t| {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()?
                        .as_secs();
                    Some(t.saturating_sub(now) / 60)
                })
                .map(|m| format!("，约 {m} 分钟后恢复"))
                .unwrap_or_default();
            return Err(format!("GitHub API 限流（未登录每小时 60 次）{wait}"));
        }
        404 => return Err("HTTP 404".into()),
        s => return Err(format!("HTTP {s}")),
    }

    let text = resp.text();
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| "返回内容不是 JSON（可能被代理错误页拦截）".to_string())?;

    let obj = if kind == "list" {
        // 列表接口：取第一条带运行产物的（GitHub 已按时间倒序）
        v.as_array()
            .and_then(|arr| arr.iter().find(|r| has_installer(r)).cloned())
            .ok_or_else(|| "releases 列表里没有带运行产物的版本".to_string())?
    } else {
        v
    };
    parse_release(&obj)
}

fn has_installer(v: &serde_json::Value) -> bool {
    v.get("assets")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter().any(|a| {
                a.get("name")
                    .and_then(|n| n.as_str())
                    .map(is_installer_name)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

fn parse_release(v: &serde_json::Value) -> Result<Release, String> {
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| "Release 缺少 tag_name".to_string())?;
    let version = tag.trim().trim_start_matches('v').to_string();
    if version.is_empty() {
        return Err(format!("版本号不可用：{tag}"));
    }
    let notes = v
        .get("body")
        .and_then(|b| b.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let notes = truncate_chars(&notes, 600);
    let page = v
        .get("html_url")
        .and_then(|p| p.as_str())
        .filter(|p| p.starts_with("https://"))
        .unwrap_or(crate::cfg::UPDATE_PAGE)
        .to_string();
    let assets = v
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let name = a.get("name")?.as_str()?.to_string();
                    let url = a.get("browser_download_url")?.as_str()?.to_string();
                    if !url.starts_with("https://") {
                        return None;
                    }
                    let size = a.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
                    Some(Asset { name, size, url })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    Ok(Release {
        tag: tag.to_string(),
        version,
        notes,
        page,
        assets,
    })
}

fn is_installer_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("zhuxia-") && n.ends_with("-win-x64.zip") && !n.contains("symbols")
}

/// 运行产物（`zhuxia-<version>-win-x64.zip`），排除源码包与符号包。
///
/// **只接受与 tag 版本号完全一致的包**。以前有个宽松兜底（随便一个 `*-win-x64.zip` 都行），
/// 结果是"界面说 v0.0.7、装进去 0.0.6"的静默降级——宁可报"没有运行产物"，也不装错版本。
pub fn installer_asset(r: &Release) -> Option<&Asset> {
    let exact = format!("zhuxia-{}-win-x64.zip", r.version);
    r.assets.iter().find(|a| a.name.eq_ignore_ascii_case(&exact))
}

/// 设置页「打开发布页」用的地址。
pub fn page_url(release: Option<&Release>) -> String {
    release
        .map(|r| r.page.clone())
        .unwrap_or_else(|| crate::cfg::UPDATE_PAGE.to_string())
}

/// 下载安装包。只有 GitHub 一条源（见模块注释）。
///
/// 进度回调是 `(已收字节, 总字节)`；总字节未知时为 `None`。
pub fn download(
    asset: &Asset,
    dest_dir: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Downloaded, String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("建更新目录失败：{e}"))?;
    let dest = dest_dir.join(&asset.name);

    // 上限取"API 报的大小 + 1MB"与硬上限里更小的那个：API 报的大小来自远端，
    // 单独信它等于让远端自己决定能写多少。
    let limit = if asset.size > 0 {
        (asset.size + 1024 * 1024).min(MAX_ASSET_BYTES)
    } else {
        MAX_ASSET_BYTES
    };
    let n = http::download_to_file(
        &asset.url,
        &[("User-Agent", UA), ("Accept", "application/octet-stream")],
        "",
        DOWNLOAD_TIMEOUT_MS,
        limit,
        &dest,
        on_progress,
    )
    .map_err(|e| {
        let _ = std::fs::remove_file(&dest);
        format!("下载失败（{e}）")
    })?;

    if asset.size > 0 && n != asset.size {
        let _ = std::fs::remove_file(&dest);
        return Err(format!(
            "下载失败（大小不符：收到 {n} 字节，预期 {} 字节；可能是网络中断或代理返回了错误页）",
            asset.size
        ));
    }
    Ok(Downloaded { zip: dest, bytes: n })
}

/// 用 Release 里的 `SHA256SUMS.txt` 校验安装包。**失败即拒绝安装**。
///
/// 与上一版的区别是语义：以前 `Ok(None)` 表示"跳过校验继续装"，而 `Ok(None)` 同时
/// 承担了"发布方没提供"、"校验文件取不到"、"校验文件里没这个包"三种情况——
/// 于是网络抖一下就能让安装跳过校验（实测三次里必有一次）。现在只有 `Ok(())` 能继续：
///
/// - 没有 `SHA256SUMS.txt` 资产 → 拒绝（本项目所有版本都带，缺了说明发布流程出问题）；
/// - 取不到 / 非 2xx → 拒绝，但**可以重试**（内建一次重试，减少抖动误报）；
/// - 校验文件里没有这个包 → 拒绝（文件被换或发布脚本改过）；
/// - 哈希对不上 → 拒绝，且包已被调用方删除。
pub fn verify_checksum(zip: &Path, asset_name: &str, release: &Release) -> Result<(), String> {
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .ok_or_else(|| {
            format!(
                "v{} 的 Release 没有 SHA256SUMS.txt，无法校验安装包来源，已停止自动安装；请打开 release 页手动下载核对",
                release.version
            )
        })?;

    // 一次重试：这是 200 字节的小请求，超时多半是抖动，不该让用户白等一次完整下载。
    let mut last = String::new();
    let mut text = None;
    for attempt in 0..2 {
        match http::request("GET", &sums_asset.url, &[("User-Agent", UA)], None, "", CHECK_TIMEOUT_MS) {
            Ok(resp) if (200..300).contains(&resp.status) => {
                text = Some(resp.text());
                break;
            }
            Ok(resp) => last = format!("HTTP {}", resp.status),
            Err(e) => last = e,
        }
        if attempt == 0 {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
    }
    let Some(text) = text else {
        return Err(format!(
            "取不到校验文件 SHA256SUMS.txt（{last}），已停止自动安装；可点重试"
        ));
    };

    let want = parse_sums(&text, asset_name).ok_or_else(|| {
        format!("校验文件里没有 {asset_name} 的 SHA256（发布流程异常或文件被替换），已停止自动安装")
    })?;
    let got = sha256_file(zip)?;
    if !got.eq_ignore_ascii_case(&want) {
        return Err("安装包 SHA256 校验失败（文件被篡改或下载损坏），已删除，请重试".into());
    }
    Ok(())
}

/// 解析 `sha256sum` 输出。格式：`<64 位十六进制>  <名字>` 或 `<hash> *<名字>`。
///
/// 遇到空行/残行要 `continue` 而不是提前返回：以前这里用 `?`，一行空行就让整份文件
/// 解析失败，进而"找不到哈希"→ 跳过校验（第二处 fail-open）。
fn parse_sums(text: &str, file: &str) -> Option<String> {
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let Some(hash) = it.next() else { continue };
        let name = it.next().unwrap_or("").trim_start_matches('*');
        if name == file && hash.len() == 64 {
            return Some(hash.to_string());
        }
    }
    None
}

/// 算文件 SHA256。安装前复核 staged exe 也用这个。
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("打开安装包失败：{e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取安装包失败：{e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 从安装包里解出 `zhuxia.exe`，写到 `dir/zhuxia.exe`。
///
/// 只认文件名（zip 里通常在根目录，`zhuxia-<ver>-win-x64/` 这种前缀也兼容），
/// 不信任条目路径——安装包是自己发的，但仍然只写一个固定文件，避免路径穿越。
pub fn stage_installer(zip: &Path, dir: &Path) -> Result<PathBuf, String> {
    let file = std::fs::File::open(zip).map_err(|e| format!("打开安装包失败：{e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("安装包损坏：{e}"))?;

    let mut idx = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| format!("读取安装包条目失败：{e}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(|e| format!("读取安装包条目名失败：{e}"))?.to_ascii_lowercase();
        let base = name.rsplit('/').next().unwrap_or("");
        if base == "zhuxia.exe" {
            idx = Some(i);
            break;
        }
    }
    let idx = idx.ok_or_else(|| "安装包里没有 zhuxia.exe".to_string())?;

    let mut entry = archive.by_index(idx).map_err(|e| format!("读取程序文件失败：{e}"))?;
    // 声明大小只是 zip 头里的一个字段，可以伪造；真正限制写出量的是下面的 take()。
    if entry.size() > MAX_ASSET_BYTES {
        return Err("安装包里的程序文件异常偏大".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("建目录失败：{e}"))?;
    let tmp = dir.join("zhuxia.exe.tmp");
    let final_path = dir.join("zhuxia.exe");
    let written = {
        let mut out = std::fs::File::create(&tmp).map_err(|e| format!("写临时文件失败：{e}"))?;
        let mut limited = std::io::Read::take(&mut entry, MAX_ASSET_BYTES + 1);
        let n = std::io::copy(&mut limited, &mut out).map_err(|e| format!("解压失败：{e}"))?;
        out.sync_all().ok();
        n
    };
    if written > MAX_ASSET_BYTES {
        let _ = std::fs::remove_file(&tmp);
        return Err("安装包里的程序文件异常偏大（解压后超过上限）".into());
    }
    // 解出来的必须像个 PE 程序：体积与 `MZ` 头各查一次，
    // 免得把代理返回的错误页（压缩成 zip 也能通过）当成新版本装上去。
    let len = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    let mut head = [0u8; 2];
    let ok_head = std::fs::File::open(&tmp)
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut head)
        })
        .map(|_| &head == b"MZ")
        .unwrap_or(false);
    if len < 1024 * 1024 || !ok_head {
        let _ = std::fs::remove_file(&tmp);
        return Err("解压出的程序文件不完整（不是有效的 exe）".into());
    }
    let _ = std::fs::remove_file(&final_path);
    std::fs::rename(&tmp, &final_path).map_err(|e| format!("落盘失败：{e}"))?;
    Ok(final_path)
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i >= max {
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(version: &str, assets: &[(&str, u64)]) -> Release {
        Release {
            tag: format!("v{version}"),
            version: version.to_string(),
            notes: String::new(),
            page: crate::cfg::UPDATE_PAGE.to_string(),
            assets: assets
                .iter()
                .map(|(n, s)| Asset {
                    name: (*n).to_string(),
                    size: *s,
                    url: format!("https://github.com/x/y/releases/download/v{version}/{n}"),
                })
                .collect(),
        }
    }

    #[test]
    fn version_compare_handles_prefix_and_segments() {
        assert!(is_newer("v0.0.6", "0.0.5"));
        assert!(is_newer("0.1.0", "0.0.9"));
        assert!(!is_newer("v0.0.5", "0.0.5"));
        assert!(!is_newer("0.0.4", "0.0.5"));
        // 段数不同的补 0 比较，不能因为少一段就判定为旧
        assert!(is_newer("1.0.0.1", "1.0.0"));
        assert!(!is_newer("1.0", "1.0.0"));
    }

    #[test]
    fn picks_runtime_zip_not_src_or_symbols() {
        let r = rel(
            "0.0.6",
            &[
                ("zhuxia-0.0.6-src.zip", 10),
                ("zhuxia-0.0.6-win-x64-symbols.zip", 10),
                ("SHA256SUMS.txt", 10),
                ("zhuxia-0.0.6-win-x64.zip", 20),
            ],
        );
        assert_eq!(installer_asset(&r).map(|a| a.name.as_str()), Some("zhuxia-0.0.6-win-x64.zip"));
        // 版本号对不上就不装：宁可报"没有运行产物"，也不能界面说 0.0.7 却装 0.0.6
        let r2 = rel("0.0.7", &[("zhuxia-0.0.6-win-x64.zip", 20)]);
        assert!(installer_asset(&r2).is_none(), "包名版本与 tag 不一致时必须拒绝");
        let r3 = rel("0.0.8", &[("zhuxia-0.0.8-src.zip", 10)]);
        assert!(installer_asset(&r3).is_none());
    }

    #[test]
    fn parses_release_json() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{
              "tag_name": "v0.0.6",
              "body": "  - 修复 A\n  - 修复 B  ",
              "html_url": "https://github.com/adream2/Zhuxia/releases/tag/v0.0.6",
              "assets": [
                {"name": "zhuxia-0.0.6-win-x64.zip", "size": 123, "browser_download_url": "https://github.com/a/b/releases/download/v0.0.6/zhuxia-0.0.6-win-x64.zip"},
                {"name": "evil.zip", "size": 1, "browser_download_url": "ftp://nope"}
              ]
            }"#,
        )
        .unwrap();
        let r = parse_release(&v).unwrap();
        assert_eq!(r.version, "0.0.6");
        assert_eq!(r.tag, "v0.0.6");
        assert_eq!(r.notes, "- 修复 A\n  - 修复 B");
        assert_eq!(r.assets.len(), 1, "非 https 的下载地址必须丢弃");
        assert_eq!(installer_asset(&r).unwrap().size, 123);
    }

    #[test]
    fn sums_parser_matches_name() {
        let text = "abc  zhuxia-0.0.6-win-x64.zip\n\
                    d3f1c2b4a5968778695a4b3c2d1e0f00112233445566778899aabbccddeeff00  zhuxia-0.0.6-src.zip\n";
        assert_eq!(
            parse_sums(text, "zhuxia-0.0.6-src.zip").as_deref(),
            Some("d3f1c2b4a5968778695a4b3c2d1e0f00112233445566778899aabbccddeeff00")
        );
        assert!(parse_sums(text, "zhuxia-0.0.6-win-x64.zip").is_none(), "长度不对的哈希不能用");
        assert!(parse_sums(text, "missing.zip").is_none());
    }

    /// 空行/残行不能让整份校验文件失效：以前用 `?` 提前返回，一行空行就静默跳过校验。
    #[test]
    fn sums_parser_survives_blank_and_short_lines() {
        let hash = "d3f1c2b4a5968778695a4b3c2d1e0f00112233445566778899aabbccddeeff00";
        let text = format!("\n   \n{hash} *zhuxia-0.0.6-win-x64.zip\nbroken-line\n");
        assert_eq!(parse_sums(&text, "zhuxia-0.0.6-win-x64.zip").as_deref(), Some(hash));
        // sha256sum 在 Windows/MSYS 下用二进制标记 `*`，两种前缀都要认
        let text2 = format!("{hash}  zhuxia-0.0.6-win-x64.zip\n");
        assert_eq!(parse_sums(&text2, "zhuxia-0.0.6-win-x64.zip").as_deref(), Some(hash));
    }

    /// 没有 `SHA256SUMS.txt` 资产 → 直接拒绝，不能"跳过校验继续装"。
    /// 这条在找 sums 之前就返回，不发网络请求，可以离线跑。
    #[test]
    fn verify_refuses_when_release_has_no_sums() {
        let r = rel("0.0.6", &[("zhuxia-0.0.6-win-x64.zip", 20)]);
        let err = verify_checksum(Path::new("nope.zip"), "zhuxia-0.0.6-win-x64.zip", &r)
            .expect_err("缺少校验文件时必须失败");
        assert!(err.contains("SHA256SUMS"), "错误要指名缺的是校验文件：{err}");
        assert!(err.contains("停止自动安装"), "要说清后果：{err}");
    }

    /// 造一个只含 `zhuxia.exe` 的 zip（内容以 MZ 开头、体积过阈值）。
    fn make_zip(path: &Path, entry: &str, payload: &[u8]) {
        use std::io::Write;
        let f = std::fs::File::create(path).unwrap();
        let mut w = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        w.start_file(entry, opt).unwrap();
        w.write_all(payload).unwrap();
        w.finish().unwrap();
    }

    #[test]
    fn stages_exe_and_rejects_non_pe() {
        let base = std::env::temp_dir().join(format!("zx-upd-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // 1. 正常包：体积够、MZ 头 → 解出 zhuxia.exe
        let good = base.join("good.zip");
        let mut payload = vec![0u8; 1_200_000];
        payload[0] = b'M';
        payload[1] = b'Z';
        make_zip(&good, "zhuxia-0.0.6-win-x64/zhuxia.exe", &payload);
        let out = stage_installer(&good, &base).unwrap();
        assert_eq!(out.file_name().unwrap(), "zhuxia.exe");
        assert_eq!(std::fs::metadata(&out).unwrap().len(), payload.len() as u64);

        // 2. 没有 zhuxia.exe 的包 → 明确报错，而不是装一个空壳
        let other = base.join("other.zip");
        make_zip(&other, "readme.txt", b"hello");
        assert!(stage_installer(&other, &base.join("other"))
            .unwrap_err()
            .contains("没有 zhuxia.exe"));

        // 3. 体积不够 / 头不对 → 拒绝（代理错误页压成 zip 也过不了这一关）
        let fake = base.join("fake.zip");
        make_zip(&fake, "zhuxia.exe", b"not an exe");
        assert!(stage_installer(&fake, &base.join("fake")).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}
