//! 实机联调小工具：触发预览 + 抓图。
//!
//! - `cargo run --example ql_live -- trigger <标题片段>`：找到 Explorer 窗口，向预览窗投 WM_QL_OPEN
//! - `cargo run --example ql_live -- shot <out.bmp>`：把预览窗矩形从屏幕抓下来（BMP）
//!
//! 不模拟按键：钩子会忽略 `LLKHF_INJECTED`，这里直接投窗口消息走同一套打开流程。

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, RedrawWindow, RDW_ALLCHILDREN, RDW_INVALIDATE, RDW_UPDATENOW, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::*;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("trigger") => trigger(args.get(2).map(|s| s.as_str()).unwrap_or("qlprobe")),
        Some("shot") => shot(args.get(2).map(|s| s.as_str()).unwrap_or("shot.bmp"), 0),
        Some("shotpad") => {
            let pad = args.get(3).and_then(|s| s.parse::<i32>().ok()).unwrap_or(32);
            shot(args.get(2).map(|s| s.as_str()).unwrap_or("shot.bmp"), pad);
        }
        Some("nav") => nav(args.get(2).and_then(|s| s.parse::<isize>().ok()).unwrap_or(1)),
        Some("close") => post_msg(0x8000 + 301, 0, 0),
        Some("windows") => list_windows(),
        Some("click") => {
            let x = args.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
            let y = args.get(3).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
            click(x, y);
        }
        Some("move") => {
            let x = args.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
            let y = args.get(3).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
            post_msg(WM_MOUSEMOVE, 0, ((y as isize) << 16) | (x as isize & 0xFFFF));
        }
        Some("wheel") => {
            let d = args.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(120);
            post_msg(WM_MOUSEWHEEL, (((d as u32) & 0xFFFF) << 16) as usize, 0);
        }
        Some("key") => {
            let vk = args.get(2).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0x22);
            post_msg(0x8000 + 309, vk, 0);
        }
        _ => println!("用法：ql_live trigger <标题片段> | ql_live shot <out.bmp>"),
    }
}

fn trigger(title_part: &str) {
    struct Ctx {
        title: String,
        explorer: isize,
        preview: isize,
    }
    unsafe extern "system" fn cb(hwnd: HWND, l: LPARAM) -> BOOL {
        let ctx = &mut *(l.0 as *mut Ctx);
        let mut cls = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut cls);
        let cls = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
        if cls == "ZhuxiaQuickLook" {
            // ZHUXIA_QL_PID：多实例（比如还挂着一个提权的老进程）时只认指定的那个
            let want_isize = std::env::var("ZHUXIA_QL_PID").ok().and_then(|v| v.parse::<u32>().ok());
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if want_isize.map(|w| w == pid).unwrap_or(true) {
                ctx.preview = hwnd.0 as isize;
            }
        }
        if cls == "CabinetWClass" {
            let mut t = [0u16; 512];
            let n = GetWindowTextW(hwnd, &mut t);
            let t = String::from_utf16_lossy(&t[..n.max(0) as usize]);
            if t.to_lowercase().contains(&ctx.title.to_lowercase()) {
                ctx.explorer = hwnd.0 as isize;
            }
        }
        true.into()
    }
    unsafe {
        let mut ctx = Ctx { title: title_part.to_string(), explorer: 0, preview: 0 };
        let _ = EnumWindows(Some(cb), LPARAM((&mut ctx as *mut Ctx) as isize));
        println!("explorer={:#x} preview={:#x}", ctx.explorer, ctx.preview);
        if ctx.explorer == 0 || ctx.preview == 0 {
            println!("✗ 没找到窗口（常驻进程要先起来）");
            return;
        }
        // 先把 Explorer 提到前台：预览窗 700ms 发现前台不是它就会自动收起。
        // 后台进程直接 SetForegroundWindow 会被前台锁拒绝，先 AttachThreadInput。
        let ex = HWND(ctx.explorer as *mut core::ffi::c_void);
        let tid = GetWindowThreadProcessId(ex, None);
        let cur = GetCurrentThreadId();
        let _ = AttachThreadInput(cur, tid, true);
        let _ = SetForegroundWindow(ex);
        let _ = AttachThreadInput(cur, tid, false);
        std::thread::sleep(std::time::Duration::from_millis(150));
        let _ = PostMessageW(
            HWND(ctx.preview as *mut core::ffi::c_void),
            0x8000 + 300,
            WPARAM(ctx.explorer as usize),
            LPARAM(0),
        );
        println!("已投递 WM_QL_OPEN");
    }
}

fn list_windows() {
    unsafe extern "system" fn cb(hwnd: HWND, l: LPARAM) -> BOOL {
        let mut cls = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut cls);
        let cls = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
        if cls == "ZhuxiaQuickLook" {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            println!(
                "hwnd={:#x} pid={} visible={} rect=({},{} {}x{})",
                hwnd.0 as isize,
                pid,
                IsWindowVisible(hwnd).as_bool(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top
            );
        }
        let _ = l;
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(0));
    }
}

fn click(x: i32, y: i32) {
    let lp = ((y as isize) << 16) | (x as isize & 0xFFFF);
    post_msg(WM_LBUTTONDOWN, 0, lp);
    std::thread::sleep(std::time::Duration::from_millis(40));
    post_msg(WM_LBUTTONUP, 0, lp);
}

fn nav(delta: isize) {
    post_msg(0x8000 + 302, 0, delta);
    println!("已投递 NAV {delta}");
}

fn post_msg(msg: u32, w: usize, l: isize) {
    unsafe {
        let cls: Vec<u16> = "ZhuxiaQuickLook".encode_utf16().chain([0]).collect();
        let Ok(hwnd) =
            FindWindowW(windows::core::PCWSTR(cls.as_ptr()), windows::core::PCWSTR::null())
        else {
            println!("✗ 没找到预览窗");
            return;
        };
        let _ = PostMessageW(hwnd, msg, WPARAM(w), LPARAM(l));
    }
}

fn shot(out: &str, pad: i32) {
    unsafe {
        let cls: Vec<u16> = "ZhuxiaQuickLook".encode_utf16().chain([0]).collect();
        let Ok(hwnd) =
            FindWindowW(windows::core::PCWSTR(cls.as_ptr()), windows::core::PCWSTR::null())
        else {
            println!("✗ 没找到预览窗");
            return;
        };
        if hwnd.is_invalid() {
            println!("✗ 预览窗句柄无效");
            return;
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let (w, h) = (r.right - r.left + pad * 2, r.bottom - r.top + pad * 2);
        let (sx, sy) = (r.left - pad, r.top - pad);
        if w <= 0 || h <= 0 {
            println!("✗ 窗口尺寸为 0");
            return;
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp);
        // PrintWindow 比从屏幕 BitBlt 可靠：GDI 窗口不依赖 DWM 合成时机，
        // 也不会被别的顶层窗遮住。
        // 先强制重画一次再 BitBlt：GDI 窗口在别的进程里不一定会因为 InvalidateRect
        // 立刻合成到屏幕，直接抓会拿到上一帧。
        let _ = RedrawWindow(hwnd, None, None, RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN);
        std::thread::sleep(std::time::Duration::from_millis(80));
        let _ = BitBlt(mem, 0, 0, w, h, screen, sx, sy, SRCCOPY);

        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let got = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(pixels.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        );
        println!("GetDIBits lines={got}");

        let header_size = 54usize;
        let size = header_size + pixels.len();
        let mut bytes = Vec::with_capacity(size);
        bytes.extend_from_slice(b"BM");
        bytes.extend_from_slice(&(size as u32).to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(&(header_size as u32).to_le_bytes());
        bytes.extend_from_slice(&40u32.to_le_bytes());
        bytes.extend_from_slice(&w.to_le_bytes());
        bytes.extend_from_slice(&(-h).to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&32u16.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
        for _ in 0..4 {
            bytes.extend_from_slice(&2835u32.to_le_bytes());
        }
        bytes.extend_from_slice(&pixels);
        match std::fs::write(out, &bytes) {
            Ok(_) => println!("✓ 抓图 {w}x{h} → {out}"),
            Err(e) => println!("✗ 写文件失败：{e}"),
        }

        let _ = SelectObject(mem, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}
