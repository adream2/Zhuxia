//! 全局键盘钩子：只取"按了一下"这件事，不查输入法、不画东西。
//!
//! 低级键盘钩子的回调必须在毫秒级返回：超过 300ms 系统会**静默摘钩**，
//! 且不会告诉任何调用方。所以这里只有一次 `enabled` 判断 + 一次限流的
//! `PostMessage`，查询与绘制都在提示窗线程做。
//!
//! 与按键回显是两条**独立的** `WH_KEYBOARD_LL`：Windows 允许同进程装多条，
//! 回调链按安装顺序串起来，互不影响。

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;

static HOOK: AtomicIsize = AtomicIsize::new(0);

/// 钩子是否真的装上了（面板状态页与日志用）。
pub(crate) fn active() -> bool {
    HOOK.load(Ordering::SeqCst) != 0
}

/// 独立线程装钩子并跑消息循环：低级钩子的回调就投递在安装它的线程上。
pub(crate) fn start() {
    // 幂等：重复调用会多装一条钩子、多一个消息循环线程，退出时也不会自己摘
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("zx-tip-hook".into())
        .spawn(|| unsafe {
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), None, 0) {
                Ok(h) => {
                    HOOK.store(h.0 as isize, Ordering::SeqCst);
                    zx_core::log::info("输入法提示：键盘钩子已安装");
                }
                Err(e) => {
                    // 装不上不影响热键呼出：模块降级运行，不是死路
                    zx_core::log::warn(format!("输入法提示：键盘钩子安装失败（{e}），只能手动呼出"));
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

unsafe extern "system" fn key_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // panic 屏障：回调里 panic 会穿过 extern "system" 边界直接终止进程
    zx_ui::guard_proc!(CallNextHookEx(None, code, wp, lp), { key_proc_inner(code, wp, lp) })
}

unsafe fn key_proc_inner(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code < 0 || !crate::enabled() || lp.0 == 0 {
        return CallNextHookEx(None, code, wp, lp);
    }
    let msg = wp.0 as u32;
    if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
        let info = *(lp.0 as *const KBDLLHOOKSTRUCT);
        // 程序注入的键（手势/边缘滚动会发 Ctrl+Tab 之类）不代表用户在切输入法。
        if info.flags.0 & LLKHF_INJECTED.0 == 0 {
            crate::overlay::request_recompute();
        }
    }
    CallNextHookEx(None, code, wp, lp)
}
