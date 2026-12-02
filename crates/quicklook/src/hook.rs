//! 触发钩子：独立的 `WH_KEYBOARD_LL`。
//!
//! 回调纪律与按键回显一致：**只做「取 vk + 查前台类名/焦点 + PostMessage」**，
//! 低级键盘钩子的回调拖慢 300ms 会被系统静默摘钩。COM / 读盘 / 渲染全在预览窗线程。
//!
//! 键位语义（预览窗开着时才接管，且只接管这几个键；其它键与带修饰键的组合一律放行）：
//! - 空格：关（开着）/ 在资源管理器前台时开（关着）
//! - Esc：关（窗口层处理全屏时的第一次 Esc）
//! - `←→↑↓`：同目录切换；Shift+`←→`：媒体快进退
//! - Enter：用默认程序打开
//! - F11 全屏、PgUp/PgDn 翻页或滚动、Home/End PDF 首末页
//! - Ctrl+C 复制路径、Ctrl+E 在资源管理器定位、M 静音
//!
//! 打开预览前要确认「焦点真在文件列表上」：地址栏/搜索框里敲空格不能弹预览。

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::window::{post_close, post_nav, post_open};
use crate::{WM_QL_ACTION, WM_QL_KEY};

const VK_SPACE: u16 = 0x20;
const VK_ESCAPE: u16 = 0x1B;
const VK_RETURN: u16 = 0x0D;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_F11: u16 = 0x7A;

static HOOK: AtomicIsize = AtomicIsize::new(0);
/// 空格按住状态：区分"一次按下"与"按住不放的自动重复"。
static SPACE_HELD: AtomicBool = AtomicBool::new(false);
/// 模块开关（启动时从配置读，配置热更后由 `refresh_enabled` 刷新）。
static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn refresh_enabled() {
    ENABLED.store(zx_core::cfg::cfg().quicklook().enabled, Ordering::Relaxed);
}

/// 模块入口：装钩子 + 消息循环（低级键盘钩子要求装它的线程跑消息泵）。
pub fn start() {
    refresh_enabled();
    if HOOK.load(Ordering::SeqCst) != 0 || !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    std::thread::Builder::new()
        .name("zx-quicklook-hook".into())
        .spawn(|| unsafe {
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), None, 0) {
                Ok(h) => {
                    HOOK.store(h.0 as isize, Ordering::SeqCst);
                    zx_core::log::info("快速预览：键盘钩子已安装");
                }
                Err(e) => {
                    zx_core::log::warn(format!("快速预览：键盘钩子安装失败（{e}）"));
                    return;
                }
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        })
        .ok();
}

pub(crate) fn class_of(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    unsafe {
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

fn has_child(hwnd: HWND, class: windows::core::PCWSTR) -> bool {
    unsafe { !FindWindowExW(hwnd, HWND::default(), class, PCWSTR::null()).unwrap_or_default().is_invalid() }
}

/// 前台窗口是不是「能选文件的资源管理器窗口」（含桌面与打开/保存对话框）。
pub(crate) fn is_file_host(hwnd: HWND) -> bool {
    match class_of(hwnd).as_str() {
        "CabinetWClass" | "ExploreWClass" => true,
        // 桌面（Win10/Win11 都是 WorkerW + SHELLDLL_DefView，旧版是 Progman）
        "WorkerW" | "Progman" => has_child(hwnd, windows::core::w!("SHELLDLL_DefView")),
        // 通用文件对话框：带 DUIViewWndClassName 才是新版文件选择器
        "#32770" => has_child(hwnd, windows::core::w!("DUIViewWndClassName")),
        _ => false,
    }
}

/// 前台窗口的键盘焦点是否落在文件列表上。
///
/// Explorer 的文件视图焦点控件是 `DirectUIHWND`；地址栏/搜索框是 `Edit`。
/// 在地址栏里敲空格是输入，不能弹预览。拿不到焦点信息时按"是"处理（宁可弹错不可不弹）。
fn focus_is_file_list(fg: HWND) -> bool {
    unsafe {
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut gti).is_err() {
            return true;
        }
        let focus = gti.hwndFocus;
        if focus.is_invalid() || focus == fg {
            return true;
        }
        matches!(
            class_of(focus).as_str(),
            "DirectUIHWND" | "SysListView32" | "UIItemsView" | "SHELLDLL_DefView" | "CtrlNotifySink"
        )
    }
}

/// 当前按着哪些修饰键（左右 Win 都算）：bit0 Ctrl、bit1 Shift、bit2 Alt、bit3 Win。
fn mods_bits() -> u32 {
    unsafe {
        const DOWN: u16 = 0x8000;
        let down = |vk: i32| (GetAsyncKeyState(vk) as u16 & DOWN) != 0;
        let ctrl = down(VK_CONTROL.0 as i32);
        let shift = down(VK_SHIFT.0 as i32);
        let alt = down(VK_MENU.0 as i32);
        let win = down(VK_LWIN.0 as i32) || down(VK_RWIN.0 as i32);
        (ctrl as u32) | ((shift as u32) << 1) | ((alt as u32) << 2) | ((win as u32) << 3)
    }
}

unsafe extern "system" fn key_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // panic 屏障：回调里 panic 会穿过 extern "system" 边界直接终止进程
    zx_ui::guard_proc!(CallNextHookEx(None, code, wparam, lparam), {
        key_proc_inner(code, wparam, lparam)
    })
}

unsafe fn key_proc_inner(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let msg = wparam.0 as u32;
    let info = *(lparam.0 as *const KBDLLHOOKSTRUCT);
    if info.flags.0 & LLKHF_INJECTED.0 != 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let vk = info.vkCode as u16;
    let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
    if !down && !up {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let mods = mods_bits();
    let plain = mods == 0;

    // ---------- 预览窗开着 ----------
    if crate::window::ql_open() {
        // 前台已经不是 Explorer / 预览窗（切到别的程序了）：全部放行，交给 700ms 定时器收起。
        if !crate::window::foreground_ours() {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        let fg = GetForegroundWindow();
        // 带 Alt / Win 的组合是系统快捷键，放行
        if mods & (4 | 8) != 0 {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        if vk == VK_SPACE {
            if plain && down && !SPACE_HELD.swap(true, Ordering::SeqCst) {
                // 在**另一个**资源管理器里按空格：直接切到这个窗口的选中项。
                // 之前只认「打开时那个」窗口，切过去按空格会被放行、预览窗一直挂着旧内容。
                if fg != HWND(crate::window::current_explorer() as *mut core::ffi::c_void)
                    && is_file_host(fg)
                {
                    post_open(fg);
                } else {
                    post_close();
                }
            }
            if up {
                SPACE_HELD.store(false, Ordering::SeqCst);
            }
            return LRESULT(1);
        }
        if !down {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        let handled = match vk {
            VK_ESCAPE => {
                crate::window::post(WM_QL_KEY, WPARAM(VK_ESCAPE as usize), LPARAM(mods as isize));
                true
            }
            VK_LEFT | VK_UP => {
                if vk == VK_LEFT && mods & 2 != 0 {
                    crate::window::post(WM_QL_KEY, WPARAM(vk as usize), LPARAM(mods as isize));
                } else {
                    post_nav(-1);
                }
                true
            }
            VK_RIGHT | VK_DOWN => {
                if vk == VK_RIGHT && mods & 2 != 0 {
                    crate::window::post(WM_QL_KEY, WPARAM(vk as usize), LPARAM(mods as isize));
                } else {
                    post_nav(1);
                }
                true
            }
            VK_RETURN => {
                crate::window::post(WM_QL_ACTION, WPARAM(1), LPARAM(0));
                true
            }
            VK_F11 | VK_PRIOR | VK_NEXT | VK_HOME | VK_END => {
                crate::window::post(WM_QL_KEY, WPARAM(vk as usize), LPARAM(mods as isize));
                true
            }
            0x43 | 0x45 if mods & 1 != 0 => {
                // Ctrl+C / Ctrl+E
                crate::window::post(WM_QL_KEY, WPARAM(vk as usize), LPARAM(mods as isize));
                true
            }
            0x4D if plain => {
                // M 静音
                crate::window::post(WM_QL_KEY, WPARAM(vk as usize), LPARAM(mods as isize));
                true
            }
            _ => false,
        };
        return if handled {
            LRESULT(1)
        } else {
            CallNextHookEx(None, code, wparam, lparam)
        };
    }

    // ---------- 预览窗关着：只认裸空格 ----------
    if vk == VK_SPACE {
        if plain && down
            && !SPACE_HELD.swap(true, Ordering::SeqCst) {
                let fg = GetForegroundWindow();
                if ENABLED.load(Ordering::Relaxed) && is_file_host(fg) && focus_is_file_list(fg) {
                    post_open(fg);
                    // 吞掉这次空格：否则 Explorer 会顺手把复选框勾上
                    return LRESULT(1);
                }
            }
        if up {
            SPACE_HELD.store(false, Ordering::SeqCst);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}
