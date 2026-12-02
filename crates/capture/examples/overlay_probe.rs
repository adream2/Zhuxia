//! 覆盖层自检：开一次截图覆盖层，跑一段时间消息循环后自己退出。
//!
//! ```bash
//! ZHUXIA_CAPTURE_SELFTEST_STAGE=crop ZHUXIA_CAPTURE_SELFTEST_UI=8000 \
//!   cargo run -p capture --example overlay_probe
//! ```
use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
};

fn main() {
    capture::overlay::register();
    if !capture::overlay::begin() {
        eprintln!("覆盖层没起来");
        return;
    }
    let ms = std::env::var("ZHUXIA_CAPTURE_SELFTEST_UI")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(3000);
    let deadline = Instant::now() + Duration::from_millis(ms);
    let mut msg = MSG::default();
    while Instant::now() < deadline {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}
