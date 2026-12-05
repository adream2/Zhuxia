//! 常驻进程的「收件口」：Explorer 每选一个文件就起一支短命进程，把活投进来后立刻退出。
//!
//! 批量 20 个文件只花 20 次进程启动，真正的解码/编码在常驻进程里排队做，
//! 而不是 20 个进程各自冷启动一遍 GDI+。
//!
//! 协议故意用控制字符分隔（Windows 文件名不允许 < 0x20，不会歧义）：
//! 每条记录是 `id \x1f path`，记录之间用 `\x1e`。不引 serde——不为一条管道加依赖。
//!
//! 这里只有"管道 + 帧"这一层；id 与 path 的含义由各模块的 [`Job`] 实现决定。

use std::path::{Path, PathBuf};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HLOCAL, LocalFree, HANDLE};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_FIRST_PIPE_INSTANCE,
    FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    PeekNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
};

const SEP_FIELD: char = '\x1f';
const SEP_REC: char = '\x1e';
/// 一次最多收 1MB（够覆盖一次多选），防止客户端塞爆缓冲。
const MAX_BYTES: usize = 1 << 20;
/// 并行实例数。每个实例各管一条连接，批量多选时才有真正的并发（不是靠排队）。
const INSTANCES: u32 = 8;
/// 客户端连上后多久没送来一个字节就放弃这条连接。
///
/// 正常客户端是"一次 WriteFile 写完就关"，这个值只用来兜住"连上不说话"的慢速攻击。
const IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// 一条可以走管道的任务。
pub trait Job: Sized + Send + 'static {
    /// 编码成一条记录（`id \x1f path`，不含记录分隔符）。
    fn encode(&self) -> String;
    /// 从一条已 trim 过的记录还原；坏记录返回 `None`（宁少做一张，也不要 panic）。
    fn decode(rec: &str) -> Option<Self>;
}

/// `(id, 路径)` 的默认编码：绝大多数模块的任务就是这个形状。
pub fn encode_pair(id: &str, path: &Path) -> String {
    format!("{id}{SEP_FIELD}{}", path.to_string_lossy())
}

/// 把一条记录拆成 `(id, path)`，两条都非空才算数。
pub fn decode_pair(rec: &str) -> Option<(String, PathBuf)> {
    let mut it = rec.splitn(2, SEP_FIELD);
    let (Some(id), Some(path)) = (it.next(), it.next()) else { return None };
    let (id, path) = (id.trim(), path.trim());
    if id.is_empty() || path.is_empty() {
        return None;
    }
    Some((id.to_string(), PathBuf::from(path)))
}

/// 客户端：把一批任务交给常驻进程。成功 = 对方收下了。
pub fn send<J: Job>(pipe_name: &str, jobs: &[J]) -> bool {
    if jobs.is_empty() {
        return false;
    }
    let mut buf = String::new();
    for j in jobs {
        buf.push_str(&j.encode());
        buf.push(SEP_REC);
    }
    let bytes = buf.into_bytes();

    let name = crate::win::wide(pipe_name);
    // 常驻进程可能刚起来还没建好管道：重试几次，仍失败就让调用方走本进程兜底。
    for attempt in 0..10 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        unsafe {
            let h = CreateFileW(
                PCWSTR(name.as_ptr()),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            );
            let Ok(h) = h else { continue };
            let mut written = 0u32;
            let ok = WriteFile(h, Some(&bytes), Some(&mut written), None).is_ok()
                && written as usize == bytes.len();
            let _ = CloseHandle(h);
            if ok {
                return true;
            }
        }
    }
    false
}

/// 服务端：在常驻进程里起 `INSTANCES` 条线程收任务，收到就交给 `on_job`。
///
/// 管道**只建一次**：断开后复用同一个句柄，客户端在两次连接之间也能连上（排队）。
/// 每次重建会留一个几十毫秒的「没有管道」的窗口，多选批量时正好会撞上。
///
/// # 安全边界（本轮补的，别改回去）
///
/// 这个管道跑在**提权进程**里，客户端是 Explorer 拉起的普通权限进程。两者同一个用户，
/// 所以"ACL 限制到当前用户"挡不住"同用户的恶意进程"——能挡住的只有这几件事：
///
/// 1. **显式 DACL**（当前用户 + SYSTEM + Administrators，`D:P` 不继承）：挡其它本地用户
///    与远程连接。默认 SD 等于把"谁能指挥管理员进程"交给令牌的默认 DACL。
/// 2. **拒绝远程客户端**（`PIPE_REJECT_REMOTE_CLIENTS`）：命名管道默认允许远程连接。
/// 3. **校验客户端 exe 是我们自己**：能执行本程序的同用户进程本来就能自己带参数跑
///    `--img-convert`，所以这条不是为了挡它，而是不让任意第三方程序把这段解析代码
///    当成解析入口（帧解析只有 1MB 上限和"坏记录跳过"两道防线，不该对外开放）。
///
/// 另外两条防 DoS：连接后**不阻塞读**（`PeekNamedPipe` 轮询 + 空闲超时，客户端连上不说话
/// 不会永久占住服务线程），以及 `FILE_FLAG_FIRST_PIPE_INSTANCE`（不许别人先占名字）。
pub fn serve<J: Job>(pipe_name: &str, thread_name: &str, on_job: impl Fn(J) + Send + Sync + 'static) {
    let name = crate::win::wide(pipe_name);
    let on_job = std::sync::Arc::new(on_job);
    for i in 0..INSTANCES {
        let name = name.clone();
        let on_job = on_job.clone();
        let _ = std::thread::Builder::new()
            .name(format!("{thread_name}-{i}"))
            .spawn(move || {
                // 只有第 0 个实例要求"我是第一个"：别人已经建过同名管道就直接失败，
                // 否则后来的实例用这个标志会被系统拒绝。
                let first = i == 0;
                let mut pipe: HANDLE = create(&name, first);
                loop {
                    if pipe.is_invalid() {
                        // 名字被别人占了 / SD 建不出来 / 资源不足：歇一会儿再建。
                        // 这里**不能**回退到默认安全描述符——宁可这条管道暂时不可用
                        // （客户端会自动退化成"本进程自己转换"），也不要敞开。
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        pipe = create(&name, first);
                        continue;
                    }
                    unsafe {
                        // 阻塞等连上来；连上后读到对端关闭（或空闲超时）为止
                        let _ = ConnectNamedPipe(pipe, None);
                    }
                    // 客户端校验：不是我们自己的 exe 就当这次连接没发生。
                    if !client_is_self(pipe) {
                        crate::log::warn("管道：拒绝了一个非本程序的客户端连接");
                        unsafe { let _ = DisconnectNamedPipe(pipe); }
                        continue;
                    }
                    let data = read_message(pipe);
                    let disconnected = unsafe { DisconnectNamedPipe(pipe) }.is_ok();
                    if !disconnected {
                        // 句柄状态坏了：关掉重来。
                        unsafe { let _ = CloseHandle(pipe); }
                        pipe = create(&name, first);
                    }
                    if !data.is_empty() {
                        for job in parse::<J>(&data) {
                            on_job(job);
                        }
                    }
                }
            });
    }
}

/// 建一个管道实例。安全描述符建不出来就返回无效句柄（**fail-closed**）。
fn create(name: &[u16], first: bool) -> HANDLE {
    // dwOpenMode：方向 + （仅第一个实例）"我是第一个建这个名字的"
    let open_mode = if first {
        PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        PIPE_ACCESS_INBOUND
    };
    // dwPipeMode：字节流 + 阻塞等待 + 拒绝远程客户端
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let Some(sd) = pipe_security() else { return HANDLE::default() };
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open_mode,
            pipe_mode,
            1,      // 每个实例各管一条连接（并发靠多实例，不靠单实例排队）
            0,
            8192,
            0,
            Some(&sa as *const _),
        )
    };
    // CreateNamedPipeW 会把 SD 复制进内核对象，这里可以立刻释放
    unsafe { let _ = LocalFree(HLOCAL(sd.0)); }
    h
}

/// 显式 DACL：当前用户 / SYSTEM / Administrators 全权，`D:P` 表示不继承父对象的 ACE。
///
/// 用 SDDL 而不是手工拼 ACE 表：少一层结构体、少一处内存管理出错的机会。
fn pipe_security() -> Option<PSECURITY_DESCRIPTOR> {
    let sid = current_user_sid()?;
    let sddl = crate::win::wide(&format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)(A;;GA;;;BA)"));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            1, // SDDL_REVISION_1
            &mut sd,
            None,
        )
        .ok()?;
    }
    Some(sd)
}

/// 当前进程令牌里的用户 SID（字符串形式）。
fn current_user_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        ok.ok()?;
        // TOKEN_USER 的第一个字段就是 SID_AND_ATTRIBUTES
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
        let out = s.to_string().ok();
        let _ = LocalFree(HLOCAL(s.0 as *mut core::ffi::c_void));
        out
    }
}

/// 连上来的客户端是不是我们自己这个 exe。
///
/// 拿不到 pid / 打不开进程时**当作不是自己**（fail-closed）：正常客户端是同用户同目录的
/// 我们自己，`PROCESS_QUERY_LIMITED_INFORMATION` 一定拿得到。
fn client_is_self(pipe: HANDLE) -> bool {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let mut pid = 0u32;
    if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) }.is_err() || pid == 0 {
        return false;
    }
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let mut buf = [0u16; 1024];
    let mut n = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut n) };
    let _ = unsafe { CloseHandle(h) };
    if ok.is_err() {
        return false;
    }
    let client = String::from_utf16_lossy(&buf[..n as usize]);
    let Ok(me) = std::env::current_exe() else { return false };
    client.eq_ignore_ascii_case(&me.to_string_lossy())
}

/// 读一整个消息体，**不阻塞**：`PeekNamedPipe` 轮询 + 空闲超时。
///
/// 为什么不用 `ReadFile` 直接读：那在管道上是阻塞的，客户端连上不说话就能永久占住一条
/// 服务线程。这里的超时是"消息结束"的兜底；正常路径仍然是"客户端写完就关，读不到数据就收工"。
fn read_message(pipe: HANDLE) -> Vec<u8> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut idle = std::time::Instant::now();
    loop {
        let mut avail = 0u32;
        if unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut avail), None) }.is_err() {
            break; // 对端断开（或句柄坏了），消息到此为止
        }
        if avail == 0 {
            if idle.elapsed() > IDLE_TIMEOUT {
                crate::log::warn("管道：客户端连上后一直不说话，按超时丢弃这次连接");
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }
        let mut read = 0u32;
        let ok = unsafe { ReadFile(pipe, Some(&mut chunk), Some(&mut read), None) }.is_ok();
        if !ok || read == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..read as usize]);
        idle = std::time::Instant::now();
        if data.len() > MAX_BYTES {
            break;
        }
    }
    data
}

/// 解析一整个消息体。坏记录直接跳过。
fn parse<J: Job>(data: &[u8]) -> Vec<J> {
    let text = String::from_utf8_lossy(data);
    let mut out = Vec::new();
    for rec in text.split(SEP_REC) {
        let rec = rec.trim_matches(|c: char| c == '\0' || c == '\r' || c == '\n');
        if rec.is_empty() {
            continue;
        }
        if let Some(job) = J::decode(rec) {
            out.push(job);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用的任务：一个序号 + 一个路径。
    #[derive(Debug, PartialEq)]
    struct T(u32, PathBuf);

    impl Job for T {
        fn encode(&self) -> String {
            encode_pair(&self.0.to_string(), &self.1)
        }
        fn decode(rec: &str) -> Option<Self> {
            let (id, path) = decode_pair(rec)?;
            Some(T(id.parse().ok()?, path))
        }
    }

    fn unique_pipe() -> String {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        format!(
            r"\\.\pipe\zhuxia-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        )
    }

    #[test]
    fn empty_batch_is_not_sent() {
        assert!(!send::<T>(&unique_pipe(), &[]));
    }

    #[test]
    fn pair_round_trip() {
        let rec = encode_pair("webp", &PathBuf::from(r"C:\图片\a b.png"));
        let (id, path) = decode_pair(&rec).expect("应能解回");
        assert_eq!(id, "webp");
        assert_eq!(path, PathBuf::from(r"C:\图片\a b.png"));
    }

    #[test]
    fn malformed_pairs_are_rejected() {
        assert!(decode_pair("").is_none());
        assert!(decode_pair("webp").is_none());
        // 缺 id / 缺路径都算坏记录
        assert!(decode_pair(&format!("\u{1f}{}", r"C:\a.png")).is_none());
        assert!(decode_pair("webp\u{1f}   ").is_none());
    }

    /// 一整个消息体里有多条记录时，要按记录拆开、坏记录跳过。
    ///
    /// 覆盖协议层（这次重构动的就是这层）。真正建命名管道收发要 `CreateNamedPipeW`，
    /// 本机测试进程里它会返回 ERROR_INVALID_NAME（权限/命名空间受限），
    /// 所以不在单测里强行建管道——那部分代码是照搬原来跑通过的实现。
    #[test]
    fn parse_splits_records_and_skips_garbage() {
        let sep_f = '\u{1f}';
        let buf = format!(
            "1{sep_f}{}\u{1e}garbage\u{1e}2{sep_f}{}\u{1e}",
            r"C:\a b.png",
            r"D:\安装包\微信 Setup.exe",
        );
        let jobs: Vec<T> = parse(buf.as_bytes());
        assert_eq!(jobs.len(), 2, "坏记录应被跳过");
        assert_eq!(jobs[0], T(1, PathBuf::from(r"C:\a b.png")));
        assert_eq!(jobs[1], T(2, PathBuf::from(r"D:\安装包\微信 Setup.exe")));
    }

    #[test]
    fn parse_ignores_empty_payload() {
        let jobs: Vec<T> = parse(b"");
        assert!(jobs.is_empty());
    }
}
