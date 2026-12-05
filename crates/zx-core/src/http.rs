//! WinHTTP 客户端：GET / POST / PUT / PATCH + JSON。
//!
//! **这是全仓库唯一一份**。以前 `imgbed` 和 `taskmon` 各写了一份 78~250 行的
//! WinHTTP 封装，结果两份质量分叉：一份有状态码检查/响应体上限/限流头解析，
//! 另一份不查状态码、4 MB 静默截断，还丢过端口（`host:9090` 被当成主机名）。
//! 修好的边界传不过去，是这个仓库最贵的一课。
//!
//! 为什么不用 reqwest：常驻进程 + 单 exe 的取向里，TLS 栈（rustls/openssl）与异步运行时
//! 是纯成本；WinHTTP 是系统组件，零依赖、走系统 TLS、自动跟随代理设置。
//!
//! 代理：WinHTTP 的 `AUTOMATIC_PROXY` 读的是 **WinHTTP** 的代理配置，不是 IE/WinINET
//! 的那份（Clash 的"系统代理"改的是后者）。所以设置里留了手动代理；只支持 HTTP(S)
//! CONNECT，SOCKS5 明确报错——WinHTTP 本来就不支持。

use windows::core::PCWSTR;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::*;

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    /// `x-ratelimit-remaining`（403 限流时要靠它区分"权限不足"和"被限流"）
    pub rate_remaining: Option<u32>,
    /// `x-ratelimit-reset`（Unix 秒）
    pub rate_reset: Option<u64>,
}

impl Response {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

pub fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    proxy: &str,
    timeout_ms: u32,
) -> Result<Response, String> {
    request_limited(method, url, headers, body, proxy, timeout_ms, MAX_BODY)
}

/// 同上，但可以指定响应体上限。
///
/// 接口类响应都很小（8 MB 绰绰有余），**取原图**则可能是手机直出的 10–20 MB。
/// 以前两者共用一个写死的上限，于是面板那句"支持 30 MB"是空头承诺，
/// 而失败文案又写成"链接不可访问"，把用户引向完全错误的方向。
pub fn request_limited(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    proxy: &str,
    timeout_ms: u32,
    max_body: usize,
) -> Result<Response, String> {
    let (secure, host, port, path) = split_url(url)?;
    let proxy = proxy.trim();
    if proxy.starts_with("socks") {
        return Err("WinHTTP 不支持 SOCKS 代理；请填 HTTP 代理地址（例如 http://127.0.0.1:7890）".into());
    }

    unsafe {
        let agent = crate::win::wide("Zhuxia/0.1");
        let (access, proxy_w) = if proxy.is_empty() {
            (WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None)
        } else {
            // WinHttpOpen 的代理参数要 `host:port`，带 scheme 会被当成主机名。
            let p = proxy.trim_start_matches("http://").trim_start_matches("https://");
            (WINHTTP_ACCESS_TYPE_NAMED_PROXY, Some(crate::win::wide(p)))
        };
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            access,
            proxy_w.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr())),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(format!("WinHttpOpen 失败（{}）", last_error()));
        }

        let _ = WinHttpSetTimeouts(session, 8_000, 8_000, timeout_ms as i32, timeout_ms as i32);

        let host_w = crate::win::wide(&host);
        let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), port, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err(format!("连接 {host} 失败（{}）", last_error()));
        }

        let verb = crate::win::wide(method);
        let path_w = crate::win::wide(&path);
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let req = WinHttpOpenRequest(
            connect,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err(format!("WinHttpOpenRequest 失败（{}）", last_error()));
        }
        pin_redirect_policy(req);

        let mut header_block: Vec<u16> = Vec::new();
        for (k, v) in headers {
            header_block.extend(format!("{k}: {v}").encode_utf16());
            header_block.extend([13u16, 10u16]);
        }
        // 结尾必须再补一个空行，否则最后一个头会被 WinHTTP 当成残缺
        header_block.extend([13u16, 10u16]);
        let hdr = Some(header_block.as_slice());

        let body_len = body.map(|b| b.len()).unwrap_or(0) as u32;
        let sent = WinHttpSendRequest(
            req,
            hdr,
            body.map(|b| b.as_ptr() as *const _),
            body_len,
            body_len,
            0,
        );

        // 错误信息必须在**失败之后**才取：`last_error()` 读的是线程的即时错误码，
        // 在调用前求值只会得到 0（"系统未给出错误码"），把真实原因藏起来。
        let out = if sent.is_err() {
            Err(format!("发送请求失败（{}）", last_error()))
        } else if WinHttpReceiveResponse(req, std::ptr::null_mut()).is_err() {
            Err(format!("接收响应失败（{}）", last_error()))
        } else {
            let status = status_code(req).unwrap_or(0);
            // 按 Content-Length 预分配：8MB 的响应走 `extend_from_slice` 会重分配 ~9 次
            let expect = header_text(req, "content-length")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let mut body: Vec<u8> = Vec::with_capacity(expect.min(max_body));
            let mut too_big = false;
            loop {
                let mut buf = [0u8; 16 * 1024];
                let mut got = 0u32;
                if WinHttpReadData(req, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut got).is_err() {
                    break;
                }
                if got == 0 {
                    break;
                }
                body.extend_from_slice(&buf[..got as usize]);
                if body.len() > max_body {
                    too_big = true;
                    break;
                }
            }
            if too_big {
                // 以前这里是静默 break：调用方拿到 200 + 半截 body，报错变成
                // "响应不是 JSON"，真实原因（超过上限）被彻底掩盖
                Err(format!("响应超过 {} MB 上限", max_body / 1024 / 1024))
            } else {
                Ok(Response {
                    status,
                    body,
                    rate_remaining: header_num(req, "x-ratelimit-remaining"),
                    rate_reset: header_num(req, "x-ratelimit-reset").map(u64::from),
                })
            }
        };

        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);
        out
    }
}

/// 流式 GET 到文件，边收边回调进度。
///
/// 为什么单独一份而不是复用 `request_limited`：更新包 10–20 MB，整个读进内存再落盘
/// 既浪费峰值内存，也没法在中途告诉用户"下载到哪了"——而后者正是这次要补的体验。
///
/// 语义：
/// - 只接受 2xx（GitHub asset 会 302 到 objects.githubusercontent.com，WinHTTP 默认跟随）；
/// - 先写 `<目标>.part`，成功后再改名，**半截文件不会伪装成可用安装包**；
/// - `on_progress(已收字节, 总字节)`，总字节来自 Content-Length，未知时为 `None`；
/// - 超过 `max_bytes` 直接失败（不是截断），避免对端吐无限数据把磁盘写满。
pub fn download_to_file(
    url: &str,
    headers: &[(&str, &str)],
    proxy: &str,
    timeout_ms: u32,
    max_bytes: u64,
    dest: &std::path::Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, String> {
    let (secure, host, port, path) = split_url(url)?;
    let proxy = proxy.trim();
    if proxy.starts_with("socks") {
        return Err("WinHTTP 不支持 SOCKS 代理；请填 HTTP 代理地址（例如 http://127.0.0.1:7890）".into());
    }
    let part = dest.with_extension("part");
    let _ = std::fs::remove_file(&part);

    let mut file = std::fs::File::create(&part).map_err(|e| format!("创建临时文件失败：{e}"))?;

    let out = unsafe {
        let agent = crate::win::wide("Zhuxia/0.1");
        let (access, proxy_w) = if proxy.is_empty() {
            (WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None)
        } else {
            let p = proxy.trim_start_matches("http://").trim_start_matches("https://");
            (WINHTTP_ACCESS_TYPE_NAMED_PROXY, Some(crate::win::wide(p)))
        };
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            access,
            proxy_w.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr())),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(format!("WinHttpOpen 失败（{}）", last_error()));
        }
        // 连接/发送给 20 秒；接收给调用方的时间（大文件在慢速链路上每块都可能 10s+）
        let _ = WinHttpSetTimeouts(session, 20_000, 20_000, timeout_ms as i32, timeout_ms as i32);

        let host_w = crate::win::wide(&host);
        let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), port, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err(format!("连接 {host} 失败（{}）", last_error()));
        }
        let verb = crate::win::wide("GET");
        let path_w = crate::win::wide(&path);
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let req = WinHttpOpenRequest(
            connect, PCWSTR(verb.as_ptr()), PCWSTR(path_w.as_ptr()),
            PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err(format!("WinHttpOpenRequest 失败（{}）", last_error()));
        }
        pin_redirect_policy(req);
        let mut header_block: Vec<u16> = Vec::new();
        for (k, v) in headers {
            header_block.extend(format!("{k}: {v}").encode_utf16());
            header_block.extend([13u16, 10u16]);
        }
        header_block.extend([13u16, 10u16]);

        // 同 request_limited：错误码要在失败之后取，否则永远是 0
        let result: Result<u64, String> = if WinHttpSendRequest(req, Some(header_block.as_slice()), None, 0, 0, 0).is_err() {
            Err(format!("发送请求失败（{}）", last_error()))
        } else if WinHttpReceiveResponse(req, std::ptr::null_mut()).is_err() {
            Err(format!("接收响应失败（{}）", last_error()))
        } else {
            let status = status_code(req).unwrap_or(0);
            if !(200..300).contains(&status) {
                Err(format!("HTTP {status}"))
            } else {
                let total = header_text(req, "content-length")
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|n| *n > 0);
                let mut got: u64 = 0;
                let mut io_err: Option<String> = None;
                loop {
                    let mut buf = [0u8; 64 * 1024];
                    let mut n = 0u32;
                    if WinHttpReadData(req, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut n).is_err() {
                        io_err = Some(format!("读取响应失败（{}）", last_error()));
                        break;
                    }
                    if n == 0 { break; }
                    let chunk = &buf[..n as usize];
                    if let Err(e) = std::io::Write::write_all(&mut file, chunk) {
                        io_err = Some(format!("写入文件失败：{e}"));
                        break;
                    }
                    got += u64::from(n);
                    on_progress(got, total);
                    if got > max_bytes {
                        io_err = Some(format!("安装包超过 {} MB 上限", max_bytes / 1024 / 1024));
                        break;
                    }
                    // 拖动进度条时别把 UI 线程饿着：每块之间让一下（16ms 的粒度太粗，这里用 yield）
                    std::thread::yield_now();
                }
                match io_err {
                    Some(e) => Err(e),
                    None => Ok(got),
                }
            }
        };
        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);
        result
    };

    match out {
        Ok(n) => {
            if let Err(e) = std::io::Write::flush(&mut file) {
                let _ = std::fs::remove_file(&part);
                return Err(format!("落盘失败：{e}"));
            }
            drop(file);
            if let Err(e) = std::fs::rename(&part, dest) {
                let _ = std::fs::remove_file(&part);
                return Err(format!("重命名临时文件失败：{e}"));
            }
            Ok(n)
        }
        Err(e) => {
            // 失败一定清掉半截文件：否则下次「继续下载」会把它当成完整包去校验，
            // 报出来的是"哈希不匹配"，真实原因（网络断了）被盖掉。
            drop(file);
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

/// 钉死重定向策略：允许跟随（GitHub asset 会 302 到 objects.githubusercontent.com），
/// 但**禁止 https → http 降级**。
///
/// 不显式设置就依赖 WinHTTP 的默认值——默认值在各 Windows 版本上并不一致，而这条链路
/// 下载的是会被提权执行的东西，不能把安全属性寄托在"系统的默认行为"上。
fn pin_redirect_policy(req: *mut core::ffi::c_void) {
    let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    let bytes = policy.to_ne_bytes();
    unsafe {
        let _ = WinHttpSetOption(Some(req as *const _), WINHTTP_OPTION_REDIRECT_POLICY, Some(&bytes));
    }
}

fn status_code(req: *mut core::ffi::c_void) -> Option<u16> {    unsafe {
        let mut code = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut code as *mut _ as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .ok()?;
        Some(code as u16)
    }
}

/// 单次响应体的硬上限。超过就报错，**不截断**——半截 JSON 只会把错误归因带到别处。
const MAX_BODY: usize = 8 * 1024 * 1024;

/// 读一个响应头的文本值。不存在时返回 None。
fn header_text(req: *mut core::ffi::c_void, name: &str) -> Option<String> {
    let name_w = crate::win::wide(name);
    unsafe {
        let mut len = 0u32;
        // 第一次只问长度：必然返回 ERROR_INSUFFICIENT_BUFFER，长度里是所需字节数。
        let _ = WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_CUSTOM,
            PCWSTR(name_w.as_ptr()),
            None,
            &mut len,
            std::ptr::null_mut(),
        );
        if len == 0 || len > 4096 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize / 2) + 1];
        let mut len2 = (buf.len() * 2) as u32;
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_CUSTOM,
            PCWSTR(name_w.as_ptr()),
            Some(buf.as_mut_ptr() as *mut _),
            &mut len2,
            std::ptr::null_mut(),
        )
        .ok()?;
        let used = (len2 as usize / 2).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..used]).trim().to_string())
    }
}

/// 读一个数值响应头（`WINHTTP_QUERY_CUSTOM` + 头名）。不存在时返回 None。
fn header_num(req: *mut core::ffi::c_void, name: &str) -> Option<u32> {
    header_text(req, name)?.parse::<u32>().ok()
}

fn last_error() -> String {
    unsafe {
        let e = GetLastError();
        if e.0 == 0 {
            "系统未给出错误码".into()
        } else {
            format!("Win32 {}", e.0)
        }
    }
}

fn split_url(url: &str) -> Result<(bool, String, u16, String), String> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("不支持的 URL：{url}"));
    };
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        // 只处理纯数字端口；IPv6 字面量在这种场景用不到
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
            (h.to_string(), p.parse::<u16>().map_err(|_| "端口不合法".to_string())?)
        }
        _ => (host_port.to_string(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(format!("URL 缺少主机名：{url}"));
    }
    Ok((secure, host, port, path.to_string()))
}

#[cfg(test)]
mod tests {
    use super::split_url;

    #[test]
    fn splits_https_with_path_and_port() {
        let (s, h, p, path) = split_url("https://api.github.com/repos/a/b/contents/x.png").unwrap();
        assert!(s);
        assert_eq!(h, "api.github.com");
        assert_eq!(p, 443);
        assert_eq!(path, "/repos/a/b/contents/x.png");

        let (s, h, p, _) = split_url("http://127.0.0.1:7890/x").unwrap();
        assert!(!s);
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 7890);
    }

    #[test]
    fn rejects_unknown_scheme() {
        assert!(split_url("ftp://x/y").is_err());
    }
}
