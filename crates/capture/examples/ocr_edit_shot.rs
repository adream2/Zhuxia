//! 真实 OCR 结果窗口的「编辑后叠字」取证：开窗口 → 打字 → 退格 → 全选 → 截图。
//!
//! `cargo run --example ocr_edit_shot -p capture -- <场景>`
//!
//! 场景：
//!   type    在正文末尾逐字输入（触发自动换行重排）
//!   back    连按退格删掉半行
//!   select  全选（高亮）+ 删掉
//!   shrink  SetWindowText 缩短到 3 行
//!
//! 每步结束后把窗口矩形裁下来存成 BMP，自己看有没有叠字。

use std::io::Write;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetWindowRect, PeekMessageW, TranslateMessage, MSG,
    PM_REMOVE,
};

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

/// 按窗口类找结果窗口。
///
/// 不能用 `GetForegroundWindow`：show() 走的是不抢焦点的显示方式，前台窗口可能
/// 还是终端——那样截下来的就是整个桌面/终端，跟这次要验证的布局毫无关系。
fn find_win() -> HWND {
    let cls: Vec<u16> = "ZhuxiaCaptureOcr"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowW(
            windows::core::PCWSTR(cls.as_ptr()),
            windows::core::PCWSTR::null(),
        )
        .unwrap_or_default()
    }
}

unsafe fn shot(rc: RECT, path: &str) {
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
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
    let got = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
    SelectObject(mem, old);
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    let _ = DeleteDC(mem);
    ReleaseDC(None, src);
    if got == 0 {
        println!("截图失败");
        return;
    }

    // 32bpp BMP（BI_RGB，alpha 忽略）
    let mut f = std::fs::File::create(path).unwrap();
    let filesize = 54 + buf.len();
    let mut hdr = Vec::new();
    hdr.extend_from_slice(b"BM");
    hdr.extend_from_slice(&(filesize as u32).to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes());
    hdr.extend_from_slice(&54u32.to_le_bytes());
    hdr.extend_from_slice(&40u32.to_le_bytes());
    hdr.extend_from_slice(&w.to_le_bytes());
    hdr.extend_from_slice(&(-h).to_le_bytes()); // 负高度 = 自上而下
    hdr.extend_from_slice(&1u16.to_le_bytes());
    hdr.extend_from_slice(&32u16.to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes());
    hdr.extend_from_slice(&(buf.len() as u32).to_le_bytes());
    hdr.extend_from_slice(&[0u8; 16]);
    f.write_all(&hdr).unwrap();
    f.write_all(&buf).unwrap();
    println!("已存 {path}");
}

fn body_text() -> String {
    let mut s = String::new();
    for i in 1..=14 {
        s.push_str(&format!(
            "第 {i} 行：这是 OCR 识别出来的一段文字，可以直接在框里修改，改完再复制。\n"
        ));
        if i % 3 == 0 {
            s.push_str("　　缩进这一段用来测试换行与行高是否一致。\n");
        }
    }
    s
}

fn main() {
    let scene = std::env::args().nth(1).unwrap_or_else(|| "back".into());
    let out_dir = std::env::temp_dir();
    capture::ocr::show(body_text(), None, POINT { x: 240, y: 160 });
    pump(600);

    let win: HWND = {
        let w = find_win();
        if w.is_invalid() { unsafe { GetForegroundWindow() } } else { w }
    };
    let mut rc = RECT::default();
    let _ = unsafe { GetWindowRect(win, &mut rc) };
    println!("窗口 {rc:?}  场景 {scene}");

    unsafe {
        // 焦点在 EDIT 末尾（show() 已把光标放到末尾）
        let edit = {
            let g = windows::Win32::UI::Input::KeyboardAndMouse::GetFocus();
            if g.is_invalid() { win } else { g }
        };

        match scene.as_str() {
            "type" => {
                for _ in 0..60 {
                    let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        edit, 0x0102, windows::Win32::Foundation::WPARAM(0x6D4B),
                        windows::Win32::Foundation::LPARAM(1),
                    );
                }
            }
            "back" => {
                for _ in 0..45 {
                    let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        edit, 0x0102, windows::Win32::Foundation::WPARAM(0x08),
                        windows::Win32::Foundation::LPARAM(1),
                    );
                }
            }
            "select" => {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    edit, 0x00B1, windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(-1),
                );
            }
            "shrink" => {
                let short: Vec<u16> = "只有三行\r\n第二行\r\n第三行\r\n"
                    .encode_utf16().chain(std::iter::once(0)).collect();
                let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                    edit, windows::core::PCWSTR(short.as_ptr()),
                );
            }
            // 模拟「整理」的写入路径：全选 → EM_REPLACESEL(TRUE) → 再 EM_UNDO。
            // 这一段验证两件事：① EM_REPLACESEL 确实能整段换掉正文；
            // ② 它同步发出的 EN_CHANGE 不会把窗口过程里的 with_win 卷进重入 panic。
            // 打完字再 EM_UNDO：确认这个真实窗口里撤销到底有没有，参照组
            "undotest" => {
                let n0 = windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW(edit);
                for _ in 0..3 {
                    windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        edit, 0x0102, windows::Win32::Foundation::WPARAM(0x71),
                        windows::Win32::Foundation::LPARAM(1),
                    );
                }
                pump(150);
                let n1 = windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW(edit);
                let r = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    edit, 0x00C7, windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
                pump(150);
                let n2 = windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW(edit);
                println!("打字 {n0} → {n1}；EM_UNDO ret={} → {n2}", r.0);
            }
            "tidy" => {
                let src = {
                    let n = windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW(edit);
                    let mut buf = vec![0u16; n as usize + 1];
                    let got = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(edit, &mut buf);
                    String::from_utf16_lossy(&buf[..got.max(0) as usize])
                };
                let before = src.clone();
                let after = capture::tidy::Tidy::Squeeze.apply(&src);
                let after = capture::tidy::Tidy::DropBlank.apply(&after);
                let body: Vec<u16> = after.encode_utf16().chain(std::iter::once(0)).collect();
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    edit, 0x00B1, windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(-1),
                );
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    edit, 0x00C2, windows::Win32::Foundation::WPARAM(1),
                    windows::Win32::Foundation::LPARAM(body.as_ptr() as isize),
                );
                pump(200);
                shot(rc, &out_dir.join("ocr_tidy_after.bmp").to_string_lossy());
                let undone = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    edit, 0x00C7, windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
                pump(200);
                let n = windows::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW(edit);
                let mut buf = vec![0u16; n as usize + 1];
                let got = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(edit, &mut buf);
                let now = String::from_utf16_lossy(&buf[..got.max(0) as usize]);
                println!(
                    "整理：{} → {} 字；EM_UNDO 返回 {}，撤销后 {} 字，还原={}",
                    before.chars().count(),
                    after.chars().count(),
                    undone.0,
                    now.chars().count(),
                    now == before
                );
            }
            "repaint" => {
                for _ in 0..60 {
                    let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        edit, 0x0102, windows::Win32::Foundation::WPARAM(0x6D4B),
                        windows::Win32::Foundation::LPARAM(1),
                    );
                }
                pump(300);
                shot(rc, &out_dir.join("ocr_repaint_before.bmp").to_string_lossy());
                // 强制整块重绘：残影若消失，说明是「增量绘制没擦干净」而非字形本身重叠
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(edit, None, true);
                let _ = windows::Win32::Graphics::Gdi::UpdateWindow(edit);
            }
            _ => {}
        }
        pump(400);
        shot(rc, &out_dir.join(format!("ocr_{scene}.bmp")).to_string_lossy());
    }
    pump(300);
    capture::ocr::close();
    pump(100);
}
