//! 截图模块的热键线程。
//!
//! 这个线程同时是**选区和贴图的 UI 线程**：`RegisterHotKey` 绑定线程，`WM_HOTKEY`
//! 就在这里被派发；选区窗口、文本输入窗、贴图窗也都建在这个线程上，消息循环天然共用。
//! 于是整个模块只有一条消息循环、一个窗口过程族，不需要像剪贴板那样再做一层
//! "dispatcher 窗口 + PostMessage 转发"。
//!
//! 热键解析/注册/禁用/冲突/注销都在 `zx_core::hotkey`（与剪贴板、图床共用同一套）；
//! 这里只负责"配置 → 槽位"和"`WM_HOTKEY` → 动作"。

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostThreadMessageW, SetTimer, TranslateMessage, MSG, WM_HOTKEY,
    WM_TIMER,
};

use zx_core::hotkey::{self, Slot};

use crate::overlay;

const ID_CAPTURE: i32 = 1;
/// 录屏入口，热键由 `capture.record.hotkey` 决定（空 = 不注册）。
///
/// 老版本写死 `Ctrl+Shift+R`——那是浏览器的强制刷新，全局注册等于把刷新抢走，
/// 而且没有配置项，用户除了"关掉整个录屏模块"别无他法。现在它是普通槽位。
const ID_RECORD: i32 = 2;
/// 截图热键被占用时依次尝试（微信默认把 Alt+A 拿去做截屏，冲突很常见）。
///
/// 只给截图留兜底：它是最常用的入口，失败了等于功能不存在。录屏/图床不兜底——
/// 悄悄绑一个用户没选过的键，比"注册失败"更让人困惑。
/// 列表里也不要放浏览器快捷键（`Ctrl+Shift+A` 是 Firefox 附加组件页）。
const CAPTURE_FALLBACKS: [&str; 3] = ["Ctrl+Alt+A", "Alt+Shift+A", "Ctrl+Alt+S"];
const WM_RELOAD_HOTKEY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 61;
const WM_TRIGGER: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 62;
const WM_TRIGGER_RECORD: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 63;

/// 线程定时器：定期检查 OCR 引擎是不是闲置了（`msg.hwnd` 为空的那种）。
///
/// 必须在**这个线程**上查：WinML 会话不是 `Send`，引擎缓存在本线程的
/// `thread_local` 里，别的线程释放不掉它。
const TIMER_OCR_IDLE: usize = 0x20;
const OCR_IDLE_TICK_MS: u32 = 15_000;

static TID: AtomicU32 = AtomicU32::new(0);

pub fn start() {
    // 线程 id 必须**在 start() 返回前**就绪：`--capture` 是紧跟着 `start()` 调
    // `trigger()` 的，晚一步就会因为 TID==0 而静默丢掉这次触发（之前就是这样）。
    let (tx, rx) = std::sync::mpsc::channel::<u32>();
    std::thread::Builder::new()
        .name("zx-capture-ui".into())
        .spawn(move || unsafe {
            let tid = windows::Win32::System::Threading::GetCurrentThreadId();
            TID.store(tid, Ordering::SeqCst);
            register_all();
            // 线程定时器（hwnd 传空）：只用来周期性放掉闲置的 OCR 引擎。
            let _ = SetTimer(HWND(std::ptr::null_mut()), TIMER_OCR_IDLE, OCR_IDLE_TICK_MS, None);
            let _ = tx.send(tid);
            let mut msg = MSG::default();
            loop {
                let r = GetMessageW(&mut msg, None, 0, 0);
                if r.0 == -1 || r.0 == 0 {
                    break;
                }
                match msg.message {
                    WM_HOTKEY => match msg.wParam.0 as i32 {
                        ID_CAPTURE => {
                            overlay::begin();
                        }
                        ID_RECORD => {
                            // 录制中再按 = 停止（toggle），免得又弹一层覆盖层
                            if crate::record::is_active() {
                                crate::record::stop();
                            } else {
                                overlay::begin_with(overlay::Mode::Record);
                            }
                        }
                        _ => {}
                    },
                    WM_RELOAD_HOTKEY => register_all(),
                    // 线程定时器（没有窗口）：窗口定时器走 `DispatchMessageW`，这里只管自己的。
                    WM_TIMER if msg.hwnd.0.is_null() => {
                        crate::ppocr::unload_if_idle();
                    }
                    WM_TRIGGER_RECORD => {
                        overlay::begin_with(overlay::Mode::Record);
                    }
                    WM_TRIGGER => {
                        overlay::begin();
                    }
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        })
        .ok();
    match rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(_) => {}
        Err(_) => zx_core::log::warn("截图 UI 线程 3 秒内没起来"),
    }
}

/// 从任意线程触发一次截图（`--capture` 命令行 / 托盘入口）。
pub fn trigger() {
    let tid = TID.load(Ordering::SeqCst);
    if tid == 0 {
        zx_core::log::warn("截图热键线程还没起来");
        return;
    }
    unsafe {
        let _ = PostThreadMessageW(tid, WM_TRIGGER, WPARAM(0), LPARAM(0));
    }
}

/// 从任意线程触发"框选即录"（`--record` / 托盘菜单）。
///
/// **必须投递到热键线程**：`overlay` 的状态是 thread_local，录制结束时 `record::run`
/// 会在调用线程上阻塞跑控制条消息循环。若从托盘/主线程直接调 `begin_with()`，
/// 阻塞的就是任务栏那条 UI 线程——录制期间整个任务栏会卡死。
pub fn trigger_record() {
    let tid = TID.load(Ordering::SeqCst);
    if tid == 0 {
        zx_core::log::warn("录屏热键线程还没起来");
        return;
    }
    unsafe {
        let _ = PostThreadMessageW(tid, WM_TRIGGER_RECORD, WPARAM(0), LPARAM(0));
    }
}

/// 配置里的热键变了：让热键线程整体重注册。
pub fn reload() {
    let tid = TID.load(Ordering::SeqCst);
    if tid == 0 {
        return;
    }
    unsafe {
        let _ = PostThreadMessageW(tid, WM_RELOAD_HOTKEY, WPARAM(0), LPARAM(0));
    }
}

/// 重新解析配置并注册全部热键；状态写进 `<exe>/hotkeys.capture.json` 给设置页读。
fn register_all() {
    let cfg = crate::cfg();
    let rec = cfg.record;
    let slots = [
        Slot {
            id: ID_CAPTURE,
            label: "截图",
            text: &cfg.hotkey,
            // 模块关掉就不再注册：以前这个开关写着"重启生效"，因为热键根本没跟着读它。
            enabled: cfg.enabled,
            fallbacks: &CAPTURE_FALLBACKS,
        },
        Slot {
            id: ID_RECORD,
            label: "录屏",
            text: &rec.hotkey,
            enabled: rec.enabled,
            fallbacks: &[],
        },
    ];
    let rows = hotkey::apply("capture", &slots);
    hotkey::publish("capture", &rows);
    zx_core::log::info(format!("截图/录屏热键：{}", hotkey::summary(&rows)));
}

