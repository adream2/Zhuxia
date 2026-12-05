//! Windows 基础工具：时间、DPI、注册表、提权、系统主题、窗口矩形。

use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT, WIN32_ERROR};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

/// `%SystemRoot%`（通常 `C:\Windows`，但别假设）。
pub fn system_root() -> String {
    std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string())
}

/// 系统目录下某个可执行文件的全路径。
///
/// 为什么不用裸名：`CreateProcess` 与 `LoadLibrary` 的搜索顺序**第一位是 exe 所在目录**，
/// 而便携版通常解压在用户可写的目录（下载/桌面）。裸名调用等于把"以谁的身份执行哪个文件"
/// 交给了一个普通用户能放东西的目录。系统组件一律用全路径。
pub fn system32(name: &str) -> String {
    format!(r"{}\System32\{name}", system_root())
}

/// 系统目录根下的可执行文件（`explorer.exe` 这类不在 System32 里的）。
pub fn system_dir_exe(name: &str) -> String {
    format!(r"{}\{name}", system_root())
}

/// 把所有"裸名 DLL 搜索"从本进程里关掉：只从 System32 找。
///
/// 默认搜索顺序是 exe 目录 → System32 → Windows → 当前目录 → PATH。第一步就落在
/// 用户可写目录上，等于给 `uxtheme.dll` 这种裸名加载留了一个预置劫持点。本程序是提权的，
/// 这个点不能留。**必须在 main 最开头调用**（任何窗口/线程/DLL 加载之前）。
///
/// 代价：不再从 exe 目录加载任何 DLL。本项目没有依赖这一点（`target/debug` 下本来就没有
/// DLL，WebView2 的 loader 是静态链接的），调之前若将来要加同目录 DLL 得显式全路径加载。
pub fn harden_dll_search() {
    use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
}

/// 当前用户是否能在 `dir` 里创建文件。
///
/// 用"真写一个探针文件"判断而不是解析 ACL：ACL 里有继承、拒绝项、所有者覆盖等一堆特例，
/// 读 ACL 容易得出与内核不一致的结论；写一次是唯一可靠的问法。探针立刻删掉。
pub fn dir_writable(dir: &std::path::Path) -> bool {
    let probe = dir.join(format!(".zx-probe-{}.tmp", std::process::id()));
    let ok = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
    if ok { let _ = std::fs::remove_file(&probe); }
    ok
}

/// exe 所在目录是否**当前用户可写**（便携版解压在下载/桌面时成立）。
///
/// 这不是"配置项"，是安全判据：程序默认以管理员运行，而这个目录里的 exe、文件、
/// `settings.yaml` 会被重建/重读。目录可写 = 同用户的任何进程都能换掉它们。
///
/// 结果缓存一次：设置面板每次刷新状态都会问，而目录权限在一次运行里不会变
/// （写探针虽然快，但没必要每帧建删一个文件）。
pub fn run_dir_untrusted() -> bool {
    static CACHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else { return false };
        let Some(dir) = exe.parent() else { return false };
        dir_writable(dir)
    })
}

/// 归一路径：小写、去掉 `\\?\` 前缀、去掉尾部反斜杠。只用于比较，不用于 IO。
fn normalize(p: &str) -> String {
    let s = p.trim();
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    let s = s.trim_end_matches('\\');
    // `C:` 这种裸盘符补回 `C:\`（trim 会把根目录的反斜杠吃掉）
    let s = if s.len() == 2 && s.ends_with(':') { return format!("{s}\\") } else { s };
    s.to_lowercase()
}

/// 这个目录是不是"普通用户写不了"的位置（系统目录 / Program Files / 盘符根）。
///
/// 用来挡住一条提权路径：转换任务由**管理员**进程执行，而任务里的路径来自管道。
/// 不做判断的话，任何同用户进程都能让管理员把文件写进 `System32`（配合 junction
/// 还能把源文件目录指到任何地方）。这里先用 `canonicalize` 解掉 junction/软链接，
/// 再比前缀——所以"建一个指向 System32 的 junction"这条路也走不通。
///
/// 注意：这是一道**行为闸门**，不是权限校验。用户自己就能写的目录（桌面/文档/
/// `C:\ProgramData` 下层）一律放行，因为挡在那里没有安全收益，只会误伤。
pub fn is_protected_dir(dir: &std::path::Path) -> bool {
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let d = normalize(&real.to_string_lossy());
    // 盘符根（`c:\`）本身就别落文件
    if d.len() <= 3 && d.ends_with(":\\") {
        return true;
    }
    let mut roots: Vec<String> = Vec::new();
    for key in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                roots.push(normalize(&v));
            }
        }
    }
    roots.iter().any(|r| d == *r || d.starts_with(&format!("{r}\\")))
}


pub fn local_time_string() -> String {
    unsafe {
        let t = GetLocalTime();
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }
}

pub fn local_date_string() -> String {
    unsafe {
        let t = GetLocalTime();
        format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
    }
}

/// 读 HKCU/HKLM 下的 DWORD；缺失或失败返回 `default`。
pub fn reg_dword(root: usize, sub: &str, value: &str, default: u32) -> u32 {
    let sub_w = wide(sub);
    let val_w = wide(value);
    let hkey = windows::Win32::System::Registry::HKEY(root as *mut _);
    let mut data: u32 = 0;
    let mut cb = 4u32;
    unsafe {
        let rc: WIN32_ERROR = RegGetValueW(
            hkey,
            PCWSTR(sub_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut _),
            Some(&mut cb),
        );
        if rc.is_ok() { data } else { default }
    }
}

pub fn hkcu_dword(sub: &str, value: &str, default: u32) -> u32 {
    reg_dword(HKEY_CURRENT_USER.0 as usize, sub, value, default)
}

/// 用系统默认程序打开一个路径（文件、文件夹或 URL）。
pub fn shell_open(target: &str) {
    let t = wide(target);
    unsafe {
        ShellExecuteW(HWND::default(), w!("open"), PCWSTR(t.as_ptr()),
                      PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// 读 REG_BINARY（EDID 之类的原始块）；缺失或失败返回 `None`。
pub fn reg_bytes(root: windows::Win32::System::Registry::HKEY, sub: &str, value: &str) -> Option<Vec<u8>> {
    use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_BINARY};
    let sub_w = wide(sub);
    let val_w = wide(value);
    let mut cb = 0u32;
    unsafe {
        // 先问长度（缓冲区为 NULL），再按长度取
        let rc = RegGetValueW(root, PCWSTR(sub_w.as_ptr()), PCWSTR(val_w.as_ptr()),
                              RRF_RT_REG_BINARY, None, None, Some(&mut cb));
        if !rc.is_ok() || cb == 0 || cb > 64 * 1024 { return None; }
        let mut buf = vec![0u8; cb as usize];
        let rc = RegGetValueW(root, PCWSTR(sub_w.as_ptr()), PCWSTR(val_w.as_ptr()),
                              RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut cb));
        if !rc.is_ok() { return None; }
        buf.truncate(cb as usize);
        Some(buf)
    }
}

/// 系统任务栏是否为浅色（`SystemUsesLightTheme`，缺失按深色）。
pub fn taskbar_light() -> bool {
    hkcu_dword(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "SystemUsesLightTheme",
        0,
    ) != 0
}

/// 应用（窗口）主题是否浅色（`AppsUseLightTheme`，缺失按浅色）。
pub fn apps_light() -> bool {
    hkcu_dword(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
        1,
    ) != 0
}

/// 当前进程是否真的能行使管理员权限。
///
/// 注意：不能用 TokenElevation —— UAC 关闭时令牌是"完整管理员"但 TokenIsElevated=0，
/// 会误判成普通权限（实测会因此跳过 ETW / 把 SRUM 的 flags 选错）。
/// 改成查令牌里 Administrators 组是否启用：UAC 开且未提权时该 SID 是 deny-only，返回 false。
pub fn is_admin() -> bool {
    use windows::Win32::Security::CheckTokenMembership;
    unsafe {
        let mut is_member = windows::Win32::Foundation::BOOL(0);
        let administrators = windows::Win32::Security::SID_IDENTIFIER_AUTHORITY { Value: [0, 0, 0, 0, 0, 5] };
        let mut psid = windows::Win32::Security::PSID::default();
        if windows::Win32::Security::AllocateAndInitializeSid(
            &administrators, 2, 32, 544, 0, 0, 0, 0, 0, 0, &mut psid).is_err() {
            return token_elevated();
        }
        let ok = CheckTokenMembership(None, psid, &mut is_member).is_ok();
        let _ = windows::Win32::Security::FreeSid(psid);
        if ok { is_member.as_bool() } else { token_elevated() }
    }
}

fn token_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() { return false; }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

/// 给一个参数补引号，规则与 `CommandLineToArgvW` 的反解析一致。
///
/// 不做这一步直接拼字符串，`--settings "a b"` 会被拆成两个参数，路径里的引号/反斜杠
/// 也会被吃掉。Windows 的规则是：引号内的 `\` 只有在引号前才需要翻倍。
fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::with_capacity(a.len() + 2);
    out.push('"');
    // 本文件不依赖 `std::iter::repeat_n`（较新工具链才有），直接循环追加
    fn push_n(out: &mut String, ch: char, n: usize) {
        for _ in 0..n {
            out.push(ch);
        }
    }
    let mut backslashes = 0usize;
    for ch in a.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                // 引号前：反斜杠翻倍，再补一个转义引号
                push_n(&mut out, '\\', backslashes * 2 + 1);
                out.push('"');
                backslashes = 0;
            }
            c => {
                push_n(&mut out, '\\', backslashes);
                backslashes = 0;
                out.push(c);
            }
        }
    }
    // 结尾：反斜杠要翻倍，否则会把收尾的引号转义掉
    push_n(&mut out, '\\', backslashes * 2);
    out.push('"');
    out
}

/// 把参数列表拼成一条命令行（每个参数按需加引号）。
pub fn quote_args(args: &[String]) -> String {
    args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ")
}

/// 提权重启后子进程的标记参数。
///
/// 只有它能让单实例获取多等一会儿（父进程还没退干净）。普通重复启动不背这个延迟。
pub const AFTER_ELEVATE_ARG: &str = "--after-elevate";

/// 以管理员身份重启自己（UAC），**保留原命令行参数**。
///
/// 以前用 `ShellExecuteW` 且不传参数，于是 `zhuxia.exe --open-settings` 在未提权时
/// 走 UAC 重启后参数就丢了——用户点了"打开设置"却什么都没发生。
///
/// 返回是否成功发起。父进程不必等子进程：子进程拿单实例互斥时会自己重试
/// （见 `taskmon::runtime::acquire_single_instance`）。
pub fn relaunch_elevated(args: &[String]) -> bool {
    // 打一个"我是提权后的自己"的标记：单实例那一步据此放宽重试窗口
    let mut args: Vec<String> = args.iter().filter(|a| *a != AFTER_ELEVATE_ARG).cloned().collect();
    args.push(AFTER_ELEVATE_ARG.to_string());
    let Ok(exe) = std::env::current_exe() else { return false };
    let file = wide(&exe.to_string_lossy());
    let params = wide(&quote_args(&args));
    let verb = w!("runas");
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            lpVerb: verb,
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut info).is_ok()
    }
}

pub fn dpi_scale_i(v: f32, dpi: u32) -> i32 { (v * dpi as f32 / 96.0).round() as i32 }

pub fn rect_of(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r).is_ok() && r.right > r.left {
            Some(r)
        } else {
            None
        }
    }
}


/// 首个满足条件的子窗口（按类名，忽略标题——26H2 上部分骨架窗口按类名找不到）。
pub fn find_child_by_class(parent: HWND, class: &str) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let cls = wide(class);
    unsafe {
        let mut h = FindWindowExW(parent, HWND::default(), PCWSTR(cls.as_ptr()), windows::core::PCWSTR::null()).unwrap_or_default();
        if !h.is_invalid() { return h; }
        let mut cur = GetWindow(parent, GW_CHILD).unwrap_or_default();
        while !cur.is_invalid() {
            let mut buf = [0u16; 128];
            let n = GetClassNameW(cur, &mut buf);
            if n > 0 && String::from_utf16_lossy(&buf[..n as usize]).eq_ignore_ascii_case(class) {
                return cur;
            }
            cur = match GetWindow(cur, GW_HWNDNEXT) { Ok(v) => v, Err(_) => break };
        }
        h = HWND::default();
        h
    }
}

#[cfg(test)]
mod tests {
    use super::quote_args;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn plain_args_are_not_quoted() {
        assert_eq!(quote_args(&v(&["--open-settings", "abc"])), "--open-settings abc");
    }

    #[test]
    fn args_with_spaces_get_quoted() {
        // 提权重启时最容易踩到的就是带空格的路径
        assert_eq!(
            quote_args(&v(&["--settings", r"C:\Program Files\a b.txt"])),
            r#"--settings "C:\Program Files\a b.txt""#
        );
    }

    #[test]
    fn empty_arg_is_preserved_as_empty_pair() {
        assert_eq!(quote_args(&v(&["--x", ""])), "--x \"\"");
    }

    #[test]
    fn quotes_and_trailing_backslashes_survive_a_roundtrip() {
        // 不含空格的参数不加引号，结尾反斜杠也就不需要处理
        assert_eq!(quote_args(&v(&[r"C:\dir\"])), r"C:\dir\");
        // 一旦要加引号，结尾反斜杠必须翻倍，否则会把收尾引号转义掉
        assert_eq!(quote_args(&v(&[r"C:\my dir\"])), r#""C:\my dir\\""#);
        // 参数里的引号要转义
        assert_eq!(quote_args(&v(&[r#"a"b"#])), r#""a\"b""#);
    }
}
