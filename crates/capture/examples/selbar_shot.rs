//! 选区操作条（松手后那一排按钮）的取证截图。
//!
//! ```text
//! cargo run --example selbar_shot -p capture -- selected
//! cargo run --example selbar_shot -p capture -- selected-full
//! ```
//!
//! 场景沿用 `overlay` 里的自检钩子（`ZHUXIA_CAPTURE_SELFTEST_STAGE`），
//! 拍的是覆盖层窗口矩形——覆盖层自己是分层窗口，屏幕 BitBlt 能把子控件一起拍进来。
//! 产物在临时目录：`sel_<场景>.bmp`。

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowW, GetWindowRect, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
};

/// 关覆盖层：`close()` 是私有的，投一条 WM_CLOSE 效果一样。
fn close_overlay() {
    if let Some(h) = capture::overlay::hwnd() {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                h,
                windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                windows::Win32::Foundation::WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

fn pump(ms: u64) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(ms) {
        let mut m = MSG::default();
        unsafe {
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                let _ = DispatchMessageW(&m);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn shot(rc: RECT, path: &str) {
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    if w <= 0 || h <= 0 {
        println!("窗口矩形无效");
        return;
    }
    unsafe {
        let src = GetDC(None);
        let mem = CreateCompatibleDC(src);
        let bmp = CreateCompatibleBitmap(src, w, h);
        let old = SelectObject(mem, bmp);
        let _ = BitBlt(mem, 0, 0, w, h, src, rc.left, rc.top, SRCCOPY);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let got = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, src);
        if got == 0 {
            println!("截图失败");
            return;
        }
        let mut f = std::fs::File::create(path).unwrap();
        let filesize = 54 + buf.len();
        let mut hdr = Vec::new();
        hdr.extend_from_slice(b"BM");
        hdr.extend_from_slice(&(filesize as u32).to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&54u32.to_le_bytes());
        hdr.extend_from_slice(&40u32.to_le_bytes());
        hdr.extend_from_slice(&w.to_le_bytes());
        hdr.extend_from_slice(&(-h).to_le_bytes());
        hdr.extend_from_slice(&1u16.to_le_bytes());
        hdr.extend_from_slice(&32u16.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&(buf.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&[0u8; 16]);
        use std::io::Write;
        f.write_all(&hdr).unwrap();
        f.write_all(&buf).unwrap();
        println!("已存 {path}（{w}×{h}）");
    }
}

fn main() {
    let scene = std::env::args().nth(1).unwrap_or_else(|| "selected".into());
    let act = std::env::args().nth(2);
    std::env::set_var("ZHUXIA_CAPTURE_SELFTEST_STAGE", &scene);
    if let Some(a) = &act {
        std::env::set_var("ZHUXIA_CAPTURE_SELFTEST_ACT", a);
    }
    capture::overlay::register();
    if !capture::overlay::begin() {
        eprintln!("覆盖层没起来");
        return;
    }
    pump(700);

    // 动作场景不截图，只确认结果窗口有没有真的出来
    if let Some(a) = &act {
        let cls = match a.as_str() {
            "ocr" => "ZhuxiaCaptureOcr",
            _ => "",
        };
        if cls.is_empty() {
            println!("{a}：无结果窗口可查（钉图/二维码要人眼确认）");
            pump(400);
            close_overlay();
            return;
        }
        let w: Vec<u16> = cls.encode_utf16().chain(std::iter::once(0)).collect();
        let found = unsafe {
            FindWindowW(
                windows::core::PCWSTR(w.as_ptr()),
                windows::core::PCWSTR::null(),
            )
            .unwrap_or_default()
        };
        pump(1500);
        println!(
            "{a}：结果窗口 {}",
            if found.is_invalid() {
                "没出现（失败）"
            } else {
                "已出现（通过）"
            }
        );
        if !found.is_invalid() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    found,
                    windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                    windows::Win32::Foundation::WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        pump(300);
        close_overlay();
        pump(200);
        return;
    }

    let cls: Vec<u16> = "ZhuxiaCaptureOverlay"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let win: HWND = unsafe {
        FindWindowW(
            windows::core::PCWSTR(cls.as_ptr()),
            windows::core::PCWSTR::null(),
        )
        .unwrap_or_default()
    };
    let mut rc = RECT::default();
    let ok = unsafe { GetWindowRect(win, &mut rc) }.is_ok();
    if !ok || win.is_invalid() {
        eprintln!("找不到覆盖层窗口");
        return;
    }
    let path = std::env::temp_dir().join(format!("sel_{scene}.bmp"));
    shot(rc, &path.to_string_lossy());
    pump(200);
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            win,
            windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
            windows::Win32::Foundation::WPARAM(0),
            LPARAM(0),
        );
    }
    pump(200);
}
