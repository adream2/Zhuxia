//! 剪贴板的全局快捷键。
//!
//! 对照参考实现的 `register_hotkey` / `globalShortcut`：
//! - 主界面（默认 `Alt+C`）
//! - 纯文本粘贴（默认未绑定；留空 = 关闭）
//! - 顺序粘贴（默认 `Alt+Shift+V`）
//! - 面板内搜索（默认 `Alt+Shift+F`，打开面板并直接聚焦搜索框）
//! - 单条记录的快捷键（右键「设置这条的快捷键」）
//!
//! 注册/禁用/冲突/注销全部交给 `zx_core::hotkey`：这里只负责"配置 → 槽位"和
//! "热键 id → 动作"。`RegisterHotKey` 绑定线程，所以注册与派发都在同一条线程里，
//! 配置改动后用 `PostThreadMessage` 让该线程整体重注册。
//!
//! 默认值刻意避开 `Alt+V` / `Alt+F`：它们是 Firefox 的「查看」「文件」菜单，
//! 全局抢走会让浏览器菜单失灵（Windows 只把裸 `Alt+Shift` 当输入法切换）。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostThreadMessageW, TranslateMessage, MSG, WM_HOTKEY,
};

use zx_core::hotkey::{self, Slot};

/// 解析规则只有一份，放在 `zx-core`（截图模块用同一套）。
pub use zx_core::hotkey::parse;

const WM_RELOAD_HOTKEYS: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 41;
const ID_MAIN: i32 = 1;
const ID_PLAIN: i32 = 2;
const ID_SEQUENTIAL: i32 = 3;
const ID_SEARCH: i32 = 4;
const ITEM_BASE: i32 = 100;
const ITEM_MAX: i32 = 220;
/// 前面这 4 个是固定主热键，之后的下标才是"单条记录的快捷键"。
const MAIN_COUNT: usize = 4;

static HOTKEY_TID: AtomicU32 = AtomicU32::new(0);
static ITEM_MAP: Mutex<Vec<(i32, i64)>> = Mutex::new(Vec::new());

pub fn start() {
    std::thread::Builder::new()
        .name("zx-clip-hotkey".into())
        .spawn(|| {
            unsafe {
                let tid = windows::Win32::System::Threading::GetCurrentThreadId();
                HOTKEY_TID.store(tid, Ordering::SeqCst);
                register_all();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.message == WM_HOTKEY {
                        dispatch(msg.wParam.0 as i32);
                        continue;
                    }
                    if msg.message == WM_RELOAD_HOTKEYS {
                        register_all();
                        continue;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })
        .ok();
}

/// 配置或条目快捷键变了：让热键线程重注册。
pub fn reload() {
    let tid = HOTKEY_TID.load(Ordering::SeqCst);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_RELOAD_HOTKEYS, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(0));
        }
    }
}

pub fn reload_item_hotkeys() {
    reload();
}

/// 整组重注册；状态写到 `<exe>/hotkeys.clipboard.json` 给设置页读。
fn register_all() {
    let cfg = crate::cfg();
    let entries: Vec<(i64, String)> = crate::store::store()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .hotkey_entries()
        .into_iter()
        .take(ITEM_MAX as usize)
        .collect();

    // 模块关掉就整组不注册：热键跟着 enabled 走，关掉立刻把按键还回去。
    let on = cfg.enabled;
    let mut slots: Vec<Slot> = vec![
        Slot {
            id: ID_MAIN,
            label: "剪贴板面板",
            text: &cfg.hotkey,
            enabled: on,
            fallbacks: &[],
        },
        Slot {
            id: ID_PLAIN,
            label: "纯文本粘贴",
            text: &cfg.plain_paste_hotkey,
            enabled: on,
            fallbacks: &[],
        },
        Slot {
            id: ID_SEQUENTIAL,
            label: "顺序粘贴",
            text: &cfg.sequential_hotkey,
            enabled: on,
            fallbacks: &[],
        },
        Slot {
            id: ID_SEARCH,
            label: "面板内搜索",
            text: &cfg.search_hotkey,
            enabled: on,
            fallbacks: &[],
        },
    ];
    for (i, (_, text)) in entries.iter().enumerate() {
        slots.push(Slot {
            id: ITEM_BASE + i as i32,
            label: "记录快捷键",
            text,
            enabled: on,
            fallbacks: &[],
        });
    }

    let rows = hotkey::apply("clipboard", &slots);
    hotkey::publish("clipboard", &rows);

    // 只把**真正注册成功**的记录收进映射：失败还留在里面，按下去会粘贴一条
    // 根本没有快捷键绑定的记录。
    // `split_at` 而不是切片下标：主热键数量以后变多时不会越界 panic。
    let (main, items) = rows.split_at(MAIN_COUNT.min(rows.len()));
    let map: Vec<(i32, i64)> = items
        .iter()
        .enumerate()
        .filter(|(_, st)| !st.active.is_empty())
        .filter_map(|(i, st)| entries.get(i).map(|(id, _)| (st.id, *id)))
        .collect();
    *ITEM_MAP.lock().unwrap_or_else(|p| p.into_inner()) = map;

    // 只报"真失败"：模块关掉或用户把热键留空时 error 里也有话，那是主动选的，
    // 不是故障。记录级热键可能上百条，失败只汇总一行，别把日志刷满。
    for st in main.iter().filter(|s| !s.error.is_empty() && !s.off) {
        zx_core::log::warn(format!("剪贴板热键「{}」：{}", st.label, st.error));
    }
    let item_fail = items.iter().filter(|s| !s.error.is_empty() && !s.off).count();
    if item_fail > 0 {
        zx_core::log::warn(format!("有 {item_fail} 条记录的快捷键注册失败（重复或被占用）"));
    }
    zx_core::log::info(format!("剪贴板热键：{}", hotkey::summary(main)));
}

fn dispatch(id: i32) {
    match id {
        ID_MAIN => crate::panel::toggle(),
        ID_PLAIN => crate::paste::paste_latest(true),
        ID_SEQUENTIAL => crate::paste::paste_next(),
        ID_SEARCH => crate::panel::show_search(),
        _ => {
            let item = ITEM_MAP
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .find(|(h, _)| *h == id)
                .map(|(_, e)| *e);
            if let Some(entry_id) = item {
                let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
                crate::paste::paste_entry(entry_id, false, true, Some(fg));
            }
        }
    }
}
