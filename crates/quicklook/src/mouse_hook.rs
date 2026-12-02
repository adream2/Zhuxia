//! 预览窗开着时才生效的鼠标钩子：
//! - 滚轮在窗内 → 转成 `WM_MOUSEWHEEL` 投给预览窗（`WS_EX_NOACTIVATE` 窗口拿不到焦点滚轮）；
//! - 左键点在窗外 → 收起预览，并把这次点击放过去（Explorer 照常响应）。
//!
//! 不开预览时回调只做一次 `ql_open()` 判断，立刻 `CallNextHookEx`。
//! 回调里不查窗、不做 COM，只 `GetWindowRect` + `PtInRect`。

use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::PtInRect;
use windows::Win32::UI::WindowsAndMessaging::*;

static HOOK: AtomicIsize = AtomicIsize::new(0);

pub fn start() {
    if HOOK.load(Ordering::SeqCst) != 0 {
        return;
    }
    std::thread::Builder::new()
        .name("zx-quicklook-mouse".into())
        .spawn(|| unsafe {
            match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0) {
                Ok(h) => {
                    HOOK.store(h.0 as isize, Ordering::SeqCst);
                    zx_core::log::info("快速预览：鼠标钩子已安装");
                }
                Err(e) => {
                    zx_core::log::warn(format!("快速预览：鼠标钩子安装失败（{e}）"));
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

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    zx_ui::guard_proc!(CallNextHookEx(None, code, wparam, lparam), {
        mouse_proc_inner(code, wparam, lparam)
    })
}

unsafe fn mouse_proc_inner(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 || !crate::window::ql_open() {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let info = *(lparam.0 as *const MSLLHOOKSTRUCT);
    // 自己/别的程序注入的鼠标事件不管（手势边缘滚动会注入滚轮）
    if info.flags & LLMHF_INJECTED != 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let Some(hwnd) = crate::window::ql_hwnd() else {
        return CallNextHookEx(None, code, wparam, lparam);
    };
    let msg = wparam.0 as u32;
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let inside = PtInRect(&rect, info.pt).as_bool();

    match msg {
        WM_MOUSEWHEEL => {
            if inside {
                let delta = ((info.mouseData >> 16) as i16) as i32;
                let w = WPARAM((((delta as u32) & 0xFFFF) << 16) as usize);
                let _ = PostMessageW(hwnd, WM_MOUSEWHEEL, w, LPARAM(0));
                return LRESULT(1);
            }
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
            if !inside => {
                crate::window::post_close();
                // 不吞：这次点击同时交给 Explorer，用户点哪就响应哪
            }
        _ => {}
    }
    let _ = POINT::default();
    CallNextHookEx(None, code, wparam, lparam)
}
