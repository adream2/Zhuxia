//! 现场验证：给**正在运行**的驻匣覆盖层补上 owner 绑定（就是修复后的代码在
//! `WM_CREATE` 里做的那一步），然后反复把任务栏抬到最前，看它还掉不掉下去。
//!
//! 用法：cargo run --example overlay_owner_probe -p taskmon
//!
//! 结束时会把 owner 还原成 0，不动用户当前的运行状态。

use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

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
    let _ = SetWindowPos(tb, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
}

fn main() {
    unsafe {
        let cls = wide("ZhuxiaTaskbarOverlay");
        let overlay = match FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()) {
            Ok(h) => h,
            Err(_) => { println!("没找到 ZhuxiaTaskbarOverlay —— 先启动驻匣（任务栏形态）"); return; }
        };
        let tb = FindWindowW(windows::core::w!("Shell_TrayWnd"), PCWSTR::null())
            .expect("找不到 Shell_TrayWnd");
        let old_owner = GetWindowLongPtrW(overlay, GWLP_HWNDPARENT);
        println!("覆盖层 {:?}，当前 owner = {old_owner:?}（任务栏 = {:?}）", overlay, tb);

        for i in 1..=3 {
            raise_taskbar(tb);
            std::thread::sleep(std::time::Duration::from_millis(120));
            println!("  绑 owner 前，第 {i} 次抬任务栏：rank = {:?}", rank_above(tb, overlay));
        }

        SetWindowLongPtrW(overlay, GWLP_HWNDPARENT, tb.0 as isize);
        std::thread::sleep(std::time::Duration::from_millis(120));
        println!("→ 已绑定 owner = {:?}", GetWindow(overlay, GW_OWNER).unwrap_or_default());

        let mut ok = true;
        for i in 1..=3 {
            raise_taskbar(tb);
            std::thread::sleep(std::time::Duration::from_millis(150));
            let r = rank_above(tb, overlay);
            if r.is_none() { ok = false; }
            println!("  绑 owner 后，第 {i} 次抬任务栏：rank = {r:?}");
        }
        println!("结论：{}", if ok { "三次都在任务栏上方，不再被盖住" } else { "仍然被盖住，方案无效" });

        // 还原，别改用户的运行状态
        SetWindowLongPtrW(overlay, GWLP_HWNDPARENT, old_owner);
        println!("已还原 owner = {:?}", GetWindow(overlay, GW_OWNER).unwrap_or_default());
    }
}
