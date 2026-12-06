//! 图床热键线程：默认 `Ctrl+Shift+U` 上传剪贴板图片。
//!
//! 没有窗口，只有热键 + 消息循环。热键绑定线程，所以注册与处理必须在同一条线程上；
//! 工作线程（上传）是另一条，热键回调只负责把任务丢进队列。
//!
//! 注册/禁用/冲突/注销统一走 `zx_core::hotkey`，状态写到
//! `<exe>/hotkeys.imgbed.json` 给设置面板（独立进程）读。

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostThreadMessageW, MSG, TranslateMessage, WM_HOTKEY, WM_TIMER,
};

use zx_core::hotkey::{self, Slot};

const ID_UPLOAD: i32 = 1;
const WM_RELOAD: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 63;
const WM_UPLOAD_CLIPBOARD: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 64;

static TID: AtomicU32 = AtomicU32::new(0);

pub fn start() {
    let (tx, rx) = std::sync::mpsc::channel::<u32>();
    std::thread::Builder::new()
        .name("zx-imgbed-hotkey".into())
        .spawn(move || unsafe {
            let tid = windows::Win32::System::Threading::GetCurrentThreadId();
            TID.store(tid, Ordering::SeqCst);
            register_all();
            let _ = tx.send(tid);
            let mut msg = MSG::default();
            loop {
                let r = GetMessageW(&mut msg, None, 0, 0);
                if r.0 == -1 || r.0 == 0 {
                    break;
                }
                match msg.message {
                    WM_HOTKEY if msg.wParam.0 as i32 == ID_UPLOAD => {
                        crate::queue::submit(crate::queue::Job::Clipboard);
                    }
                    WM_UPLOAD_CLIPBOARD => {
                        crate::queue::submit(crate::queue::Job::Clipboard);
                    }
                    WM_RELOAD => register_all(),
                    WM_TIMER => {}
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        })
        .ok();
    if rx.recv_timeout(std::time::Duration::from_secs(3)).is_err() {
        zx_core::log::warn("图床热键线程 3 秒内没起来");
    }
}

/// 从任意线程触发"上传剪贴板图片"（托盘菜单）。
pub fn trigger() {
    let tid = TID.load(Ordering::SeqCst);
    if tid == 0 {
        zx_core::log::warn("图床热键线程还没起来");
        return;
    }
    unsafe {
        let _ = PostThreadMessageW(tid, WM_UPLOAD_CLIPBOARD, WPARAM(0), LPARAM(0));
    }
}

pub fn reload() {
    let tid = TID.load(Ordering::SeqCst);
    if tid == 0 {
        return;
    }
    unsafe {
        let _ = PostThreadMessageW(tid, WM_RELOAD, WPARAM(0), LPARAM(0));
    }
}

fn register_all() {
    let cfg = crate::cfg();
    let slots = [Slot {
        id: ID_UPLOAD,
        label: "图床上传",
        text: &cfg.hotkey,
        // 模块关掉就整条不注册；热键单独留空也是关闭，两者互不覆盖。
        enabled: cfg.enabled,
        // 不兜底：图床是低频操作，悄悄换一个用户没选过的键只会制造困惑。
        fallbacks: &[],
    }];
    let rows = hotkey::apply("imgbed", &slots);
    hotkey::publish("imgbed", &rows);
    zx_core::log::info(format!("图床热键：{}", hotkey::summary(&rows)));
}

/// 给设置页读状态用：(实际生效, 配置值, 错误)。
pub fn state() -> (String, String, String) {
    let rows = hotkey::read("imgbed");
    match hotkey::find(&rows, ID_UPLOAD) {
        Some(st) => (st.active.clone(), st.wanted.clone(), st.error.clone()),
        None => (String::new(), String::new(), String::new()),
    }
}

