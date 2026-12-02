//! 取资源管理器当前选中项。
//!
//! 路线：`IShellWindows`（ROT 里枚举所有 shell 窗口）→ 按前台 HWND 匹配
//! `IWebBrowser2` → `IServiceProvider::QueryService(SID_STopLevelBrowser)` 拿
//! `IShellBrowser` → `QueryActiveShellView` → `IFolderView2::GetSelection`。
//! 这是 Explorer（Win10 与 Win11 都一样）一直在的 shell 架构，拿到的就是
//! 完整文件路径，不猜不拼。Win10 1809 起 Win11 22H2 的 WinUI 化改造都没有动它。
//!
//! 调用线程需要 COM（预览窗线程 `CoInitializeEx(APARTMENTTHREADED)`）。
//! 拿不到就返回空表：宿主不弹窗、不打断用户，键盘钩子也什么都不吞。

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    IFolderView2, IShellWindows, IWebBrowser2, ShellWindows, SIGDN_FILESYSPATH, SID_STopLevelBrowser,
};
use windows::Win32::UI::Shell::IShellBrowser;
use windows::Win32::System::Com::IServiceProvider;
use windows::core::{Interface, VARIANT};

/// 前台的资源管理器窗口当前选中的文件（多选时按视图顺序，通常只预览第一个）。
pub fn selected_in(top: HWND) -> Vec<PathBuf> {
    unsafe {
        // 重复调用安全：已初始化时返回 S_FALSE / RPC_E_CHANGED_MODE 都不影响后续
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(wins): Result<IShellWindows, _> =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)
        else {
            return Vec::new();
        };
        let Ok(count) = wins.Count() else {
            return Vec::new();
        };
        for i in 0..count.max(0) {
            let Ok(disp) = wins.Item(&VARIANT::from(i)) else { continue };
            let Ok(web) = disp.cast::<IWebBrowser2>() else { continue };
            // HWND 属性是框架窗口句柄，与 GetForegroundWindow 拿到的是同一个
            let Ok(h) = web.HWND() else { continue };
            if h.0 != top.0 as isize {
                continue;
            }
            let Ok(svc) = disp.cast::<IServiceProvider>() else { continue };
            let Ok(browser) = svc.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) else {
                continue;
            };
            let Ok(view) = browser.QueryActiveShellView() else { continue };
            let Ok(fv) = view.cast::<IFolderView2>() else { continue };
            // 第二个参数 FALSE：什么都没选中就返回空，不回落到「视作文件夹本身」
            let Ok(arr) = fv.GetSelection(false) else { continue };
            let Ok(n) = arr.GetCount() else { continue };
            let mut out = Vec::with_capacity(n as usize);
            for k in 0..n {
                let Ok(item) = arr.GetItemAt(k) else { continue };
                let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH) else { continue };
                let path = name.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(name.as_ptr().cast()));
                if !path.is_empty() {
                    out.push(PathBuf::from(path));
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        Vec::new()
    }
}

/// 同目录文件表（预览窗里 `←→` 切换用的清单）。只列文件，按名称排序（不区分大小写）。
/// 拿不到目录或目录读不了时，回落成只有当前文件一个。
pub fn siblings_of(path: &PathBuf) -> (Vec<PathBuf>, usize) {
    let mut files: Vec<PathBuf> = match path.parent().map(std::fs::read_dir) {
        Some(Ok(rd)) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect(),
        _ => Vec::new(),
    };
    if files.is_empty() {
        return (vec![path.clone()], 0);
    }
    files.sort_by_key(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    let idx = files
        .iter()
        .position(|p| p == path)
        .unwrap_or(0);
    (files, idx)
}
