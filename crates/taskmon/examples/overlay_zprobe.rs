//! 现场探针：看**正在运行**的驻匣覆盖层（ZhuxiaTaskbarOverlay）相对任务栏的 z 序，
//! 然后模拟"任务栏把自己抬到最前"（Explorer 在点击任务栏时会这么做），
//! 采样它在接下来 4 秒里的 z 序位置——用来量"消失多久才被抬回来"。
//!
//! 用法：cargo run --example overlay_zprobe -p taskmon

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

fn main() {
    unsafe {
        let cls = wide("ZhuxiaTaskbarOverlay");
        let overlay = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null());
        let overlay = match overlay {
            Ok(h) => h,
            Err(_) => { println!("没找到 ZhuxiaTaskbarOverlay —— 先启动驻匣（任务栏形态）"); return; }
        };
        let tb = FindWindowW(windows::core::w!("Shell_TrayWnd"), PCWSTR::null())
            .expect("找不到 Shell_TrayWnd");

        let mut r = RECT::default();
        let _ = GetWindowRect(overlay, &mut r);
        let mut tr = RECT::default();
        let _ = GetWindowRect(tb, &mut tr);
        println!("覆盖层 {:?} rect=({},{})-({},{})", overlay, r.left, r.top, r.right, r.bottom);
        println!("任务栏 {:?} rect=({},{})-({},{})", tb, tr.left, tr.top, tr.right, tr.bottom);
        println!("覆盖层 owner = {:?}（任务栏 = {:?}）",
                 GetWindow(overlay, GW_OWNER).unwrap_or_default(), tb);
        println!("初始 rank = {:?}（Some(1)=紧贴任务栏上方）", rank_above(tb, overlay));

        println!("→ 模拟任务栏抬到最前 ...");
        let _ = SetWindowPos(tb, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);

        let t0 = std::time::Instant::now();
        let mut recovered: Option<u128> = None;
        while t0.elapsed().as_millis() < 5000 {
            let rank = rank_above(tb, overlay);
            let ms = t0.elapsed().as_millis();
            if rank.is_some() && recovered.is_none() && ms > 50 { recovered = Some(ms); }
            println!("  +{ms:>5}ms rank={rank:?}");
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        match recovered {
            Some(ms) => println!("结论：被盖住约 {ms}ms 后由 3 秒自愈定时器抬回来（这期间用户看到的就是「消失一下」）"),
            None => println!("结论：5 秒内没抬回来"),
        }
    }
}
