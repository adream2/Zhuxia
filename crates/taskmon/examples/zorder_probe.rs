//! 叠放次序探针：验证「任务栏把自己抬到最前时，贴在它上面的覆盖层是否被压到下面」，
//! 以及「把覆盖层登记成任务栏的 owned window 之后是否还能保持在它上方」。
//!
//! 用法：cargo run --example zorder_probe -p taskmon
//!
//! 探针会在任务栏右侧贴一块品红色方块（约 200×任务栏高），
//! 三次把任务栏抬到 topmost，并在每次之后打印自己相对任务栏的 z 序位置。
//! 结束时窗口自行销毁，不会留下东西。

use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "ZhuxiaZOrderProbe";

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, w, l)
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

/// 自己相对任务栏的 z 序位置：Some(1) = 正好在任务栏上方，Some(n) = 上方第 n 个；
/// None = 被压在任务栏下面（或已经不在同一条链上）。
unsafe fn rank_above(tb: HWND, me: HWND) -> Option<i32> {
    let mut cur = GetWindow(tb, GW_HWNDPREV).unwrap_or_default();
    let mut d = 1;
    while !cur.is_invalid() && d < 300 {
        if cur == me { return Some(d); }
        cur = GetWindow(cur, GW_HWNDPREV).unwrap_or_default();
        d += 1;
    }
    None
}

unsafe fn raise_taskbar(tb: HWND) {
    let _ = SetWindowPos(tb, HWND_TOPMOST, 0, 0, 0, 0,
                         SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
}

unsafe fn paint(hwnd: HWND, w: i32, h: i32, argb: u32) {
    let screen = GetDC(None);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32,
            biCompression: BI_RGB.0, ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let dib = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
    let memdc = CreateCompatibleDC(screen);
    SelectObject(memdc, dib);
    let px = bits as *mut u32;
    for i in 0..(w * h) as usize { *px.add(i) = argb; }

    let size = SIZE { cx: w, cy: h };
    let mut r = RECT::default();
    let _ = GetWindowRect(hwnd, &mut r);
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8, BlendFlags: 0,
        SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = UpdateLayeredWindow(hwnd, screen, Some(&POINT { x: r.left, y: r.top }), Some(&size),
                                memdc, Some(&POINT { x: 0, y: 0 }), COLORREF(0), Some(&blend), ULW_ALPHA);
    let _ = DeleteDC(memdc);
    let _ = DeleteObject(dib);
    ReleaseDC(None, screen);
}

fn main() {
    unsafe {
        let tb = FindWindowW(windows::core::w!("Shell_TrayWnd"), PCWSTR::null())
            .expect("找不到 Shell_TrayWnd");
        let mut tr = RECT::default();
        let _ = GetWindowRect(tb, &mut tr);
        println!("任务栏 rect = ({},{})-({},{})", tr.left, tr.top, tr.right, tr.bottom);

        let cls = wide(CLASS);
        let hinst = GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let h = (tr.bottom - tr.top) - 8;
        let w = 200;
        let x = tr.right - w - 340;
        let y = tr.bottom - h - 4;
        let me = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            PCWSTR(cls.as_ptr()), windows::core::w!("probe"), WS_POPUP,
            x, y, w, h, None, None, hinst, None,
        ).unwrap();
        paint(me, w, h, 0xFF00_00FF); // 品红不透明，肉眼可见
        let _ = ShowWindow(me, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(me, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        std::thread::sleep(std::time::Duration::from_millis(300));

        println!("[1] 刚建好，自己相对任务栏 = {:?}（Some(1) = 正上方）", rank_above(tb, me));

        raise_taskbar(tb);
        std::thread::sleep(std::time::Duration::from_millis(300));
        println!("[2] 任务栏 SetWindowPos(HWND_TOPMOST) 之后 = {:?}  ← None 就是被盖住了", rank_above(tb, me));

        // 重新抬上来，再登记成任务栏的 owned window（GWLP_HWNDPARENT = owner）
        let _ = SetWindowPos(me, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let prev = SetWindowLongPtrW(me, GWLP_HWNDPARENT, tb.0 as isize);
        let owner = HWND(GetWindowLongPtrW(me, GWLP_HWNDPARENT) as *mut _);
        println!("[3] 设 owner 前旧值 = {prev:?}，GetWindow(GW_OWNER) = {:?}（任务栏 = {:?}）",
                 GetWindow(me, GW_OWNER).unwrap_or_default(), tb);

        std::thread::sleep(std::time::Duration::from_millis(200));
        println!("[4] 设完 owner，自己相对任务栏 = {:?}", rank_above(tb, me));

        raise_taskbar(tb);
        std::thread::sleep(std::time::Duration::from_millis(400));
        println!("[5] 设 owner 后再抬任务栏 = {:?}  ← 若仍是 Some(1) 说明结构性方案成立", rank_above(tb, me));

        // 再来一次，确认不是偶然
        raise_taskbar(tb);
        std::thread::sleep(std::time::Duration::from_millis(400));
        println!("[6] 第二次抬任务栏 = {:?}", rank_above(tb, me));

        // 自己也抬一次（相当于 place() / reassert_topmost 里的 SetWindowPos(HWND_TOPMOST)），
        // 再看 owner 关系还在不在、任务栏再抬一次还稳不稳
        let _ = SetWindowPos(me, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        std::thread::sleep(std::time::Duration::from_millis(200));
        println!("[7] 自己 SetWindowPos(TOPMOST) 之后：rank={:?} owner={:?}",
                 rank_above(tb, me), GetWindow(me, GW_OWNER).unwrap_or_default());
        raise_taskbar(tb);
        std::thread::sleep(std::time::Duration::from_millis(400));
        println!("[8] 再抬任务栏 = {:?}", rank_above(tb, me));

        std::thread::sleep(std::time::Duration::from_millis(1500));
        let _ = DestroyWindow(me);
        let _ = UnregisterClassW(PCWSTR(cls.as_ptr()), hinst);
        let _ = owner;
    }
}
