//! 录屏 UI 自检：按时开一场真录制，途中抓两张全屏图核对排版。
//!
//! 验三件事：
//! 1. 倒计时是不是大字、盖住录制区域；
//! 2. 控制条（含按钮文字/悬停）落在选区外侧，位置一眼能找到；
//! 3. 全屏录制时控制条缩成小胶囊后还在。
//!
//! ```bash
//! cargo run -p capture --example record_ui_probe            # 默认：区域录制
//! ZHUXIA_PROBE_FULL=1 cargo run -p capture --example record_ui_probe
//! ```

use std::time::Duration;

use capture::record;

fn shot(path: &str) {
    if let Some(f) = capture::screen::Frame::grab() {
        let b = f.bounds();
        let mut cv = zx_ui::Canvas::new(b.right - b.left, b.bottom - b.top, 96);
        f.blit_into(&mut cv);
        if let Some(png) = cv.png_bytes() {
            let _ = std::fs::write(path, png);
            println!("已存 {path}");
        }
    }
}

fn main() {
    let full = std::env::var("ZHUXIA_PROBE_FULL").is_ok();
    // 倒计时 3 秒 + 录 5 秒，够拍两张
    std::env::set_var("ZHUXIA_RECORD_COUNTDOWN", "3");
    std::env::set_var("ZHUXIA_RECORD_AUTO", "5000");
    std::env::set_var("ZHUXIA_RECORD_FPS", "10");
    let out = std::env::args().nth(1).unwrap_or_else(|| "record_ui_probe.mp4".into());
    std::env::set_var("ZHUXIA_RECORD_OUT", &out);

    let (vx, vy, vw, vh) = unsafe {
        use windows::Win32::UI::WindowsAndMessaging::*;
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    // 小选区（验证倒计时卡片塞不下说明行时的降级）
    let small = std::env::var("ZHUXIA_PROBE_SMALL").ok().and_then(|v| {
        let mut it = v.split('x');
        Some((
            it.next()?.trim().parse::<i32>().ok()?,
            it.next()?.trim().parse::<i32>().ok()?,
        ))
    });
    // 贴屏幕底部的选区：验证"下方放不下 → 落到屏幕正下方"
    let bottom = std::env::var("ZHUXIA_PROBE_BOTTOM").is_ok();
    let sel = if let Some((sw, sh)) = small {
        let y = if bottom { vy + vh - sh - 24 } else { vy + (vh - sh) / 2 };
        record::source::Rect::new(vx + (vw - sw) / 2, y, sw, sh)
    } else if full {
        record::source::Rect::new(vx, vy, vw, vh)
    } else {
        // 跟自检一致的 55% × 50% 居中选区
        let w = (vw as f32 * 0.55) as i32;
        let h = (vh as f32 * 0.5) as i32;
        record::source::Rect::new(vx + (vw - w) / 2, vy + (vh - h) / 2, w, h)
    };

    let sel2 = (sel.x, sel.y, sel.w, sel.h);
    std::thread::spawn(move || {
        // 倒计时第 2 秒：拍大字倒计时 + 控制条
        std::thread::sleep(Duration::from_millis(1400));
        shot("probe-countdown.png");
        // 开录后：拍正常录制中的控制条
        std::thread::sleep(Duration::from_millis(3400));
        shot("probe-recording.png");
        // 把光标挪到「停止」按钮上，核对悬停底色 + 手型光标
        use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;
        let (x, y, w, h) = sel2;
        // 控制条贴选区正下方居中，宽高随 DPI 变——别按 247 这类常数硬算，
        // 直接问窗口自己的矩形（150% 缩放下按常数算会点到窗外，误报"光标不对"）。
        let (bx, by, bw, bh) = unsafe {
            use windows::core::PCWSTR;
            use windows::Win32::Foundation::RECT;
            use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect};
            let title: Vec<u16> = "驻匣 · 录屏".encode_utf16().chain(std::iter::once(0)).collect();
            let hwnd = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())).unwrap_or_default();
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            (r.left, r.top, r.right - r.left, r.bottom - r.top)
        };
        let _ = (x, y, w, h);
        unsafe {
            let _ = SetCursorPos(bx + bw - 25, by + bh / 2);
        }
        std::thread::sleep(Duration::from_millis(500));
        shot("probe-hover.png");
        // 光标形状：按钮上必须是手型（用户"看不出能点"就是这一步没收）
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetCursorInfo(&mut ci);
            let hand = LoadCursorW(None, IDC_HAND).unwrap_or_default();
            let sizeall = LoadCursorW(None, IDC_SIZEALL).unwrap_or_default();
            println!(
                "光标：hand={} sizeall={} other={:#x}",
                ci.hCursor == hand,
                ci.hCursor == sizeall,
                ci.hCursor.0 as usize
            );
        }
        // 再挪到条子左边的空白处，确认那里是移动光标
        unsafe {
            let _ = SetCursorPos(bx + 20, by + bh / 2);
        }
        std::thread::sleep(Duration::from_millis(400));
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetCursorInfo(&mut ci);
            let hand = LoadCursorW(None, IDC_HAND).unwrap_or_default();
            let sizeall = LoadCursorW(None, IDC_SIZEALL).unwrap_or_default();
            println!(
                "空白处光标：hand={} sizeall={}",
                ci.hCursor == hand,
                ci.hCursor == sizeall
            );
        }
    });

    let ok = record::run(sel);
    println!("录制结束：ok={ok}");
    std::thread::sleep(Duration::from_millis(600));
    shot("probe-after.png");
}
