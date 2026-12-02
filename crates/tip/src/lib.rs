//! 输入法状态提示（ImTip 式）：在**输入光标旁**常驻显示
//! 中/英、全/半角、中英标点、大写/小键盘/滚动锁。
//!
//! ```text
//! 150ms 轮询 ──▶ 取输入位置：GetGUIThreadInfo（原生光标）
//!   ▲                          └─ 没有 ──▶ UI Automation（Chromium/Electron）
//!   │                                        ├─ 窄矩形 = 真插入点
//!   │                                        └─ 只有输入框 = 贴框内右上角
//! 按键钩子 ──▶ 催一次「立刻重查」（绕过缓存，避免落后一个字）
//!                     │
//!                     ▼
//!        中英 = IME 打开状态（IMC_GETOPENSTATUS，实测转换模式的 NATIVE 位不动）
//!              全角/标点 = 转换模式
//!                     │
//!              内容或位置变了才重画（分层窗 + GDI+）
//! ```
//!
//! 为什么不全靠键盘钩子：低级键盘钩子的回调超过 300ms 会被系统**静默摘钩**，
//! 而 IME/UIA 查询都要连到别的进程。钩子只做「限流 + PostMessage」，
//! 真正的工作全在提示窗线程里做。
//!
//! 与其它模块的关系：只通过 `zx_core` 读写配置、写日志，不 `use` gesture / taskmon。
//! 复用 `zx_ui` 的画布与主题，外观与结果提示卡、按键回显保持同一套 token。

pub mod content;
mod ime;
mod overlay;
mod uia;
mod watch;

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// 当前生效的提示配置（每次现读，改完 settings.yaml 1 秒内生效）。
pub fn cfg() -> zx_core::TipSettings {
    zx_core::cfg::cfg().tip()
}

// ---------- 配置快照（钩子与窗口线程都读这里，避免热路径反复读 YAML） ----------

static ENABLED: AtomicBool = AtomicBool::new(false);
static SHOW_IME: AtomicBool = AtomicBool::new(true);
static SHOW_SHAPE: AtomicBool = AtomicBool::new(false);
static SHOW_PUNCT: AtomicBool = AtomicBool::new(false);
static SHOW_LOCKS: AtomicBool = AtomicBool::new(true);
/// true = 贴着输入光标常驻（默认）；false = 状态变化时闪一下。
static STICKY: AtomicBool = AtomicBool::new(true);
/// 没有可见光标时是否退回屏幕角落常驻。
static CORNER_FALLBACK: AtomicBool = AtomicBool::new(false);
/// 0 = 光标右侧，1 = 上方，2 = 下方。
static ANCHOR: AtomicU8 = AtomicU8::new(0);
/// true = 跟鼠标走（contenteditable 拿不到光标几何时的兜底）。
static FOLLOW_MOUSE: AtomicBool = AtomicBool::new(false);
/// 0 = 跟随光标，1–6 = 六个固定位置（与按键回显同一套编号）。
static POSITION: AtomicU8 = AtomicU8::new(0);
static DURATION_MS: AtomicI32 = AtomicI32::new(1500);
static FONT_PX: AtomicI32 = AtomicI32::new(13);

fn hotkey_slot() -> &'static Mutex<String> {
    static H: OnceLock<Mutex<String>> = OnceLock::new();
    H.get_or_init(|| Mutex::new("Ctrl+Alt+I".into()))
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(crate) fn sticky() -> bool {
    STICKY.load(Ordering::Relaxed)
}

pub(crate) fn corner_fallback() -> bool {
    CORNER_FALLBACK.load(Ordering::Relaxed)
}

pub(crate) fn follow_mouse() -> bool {
    FOLLOW_MOUSE.load(Ordering::Relaxed)
}

pub(crate) fn anchor_code() -> u8 {
    ANCHOR.load(Ordering::Relaxed)
}

pub(crate) fn position_code() -> u8 {
    POSITION.load(Ordering::Relaxed)
}

pub(crate) fn duration_ms() -> u32 {
    DURATION_MS.load(Ordering::Relaxed).clamp(400, 6000) as u32
}

pub(crate) fn font_px() -> i32 {
    FONT_PX.load(Ordering::Relaxed).clamp(9, 32)
}

pub(crate) fn hotkey_text() -> String {
    hotkey_slot().lock().unwrap_or_else(|p| p.into_inner()).clone()
}

pub(crate) fn options() -> content::Options {
    content::Options {
        show_ime: SHOW_IME.load(Ordering::Relaxed),
        show_shape: SHOW_SHAPE.load(Ordering::Relaxed),
        show_punct: SHOW_PUNCT.load(Ordering::Relaxed),
        show_locks: SHOW_LOCKS.load(Ordering::Relaxed),
    }
}

/// 配置热更新：把设置推给快照，并通知窗口线程重挂热键/收起（如果刚被关掉）。
pub fn apply(s: &zx_core::TipSettings) {
    ENABLED.store(s.enabled, Ordering::Relaxed);
    SHOW_IME.store(s.show_ime, Ordering::Relaxed);
    SHOW_SHAPE.store(s.show_shape, Ordering::Relaxed);
    SHOW_PUNCT.store(s.show_punct, Ordering::Relaxed);
    SHOW_LOCKS.store(s.show_locks, Ordering::Relaxed);
    STICKY.store(s.sticky, Ordering::Relaxed);
    CORNER_FALLBACK.store(s.corner_fallback, Ordering::Relaxed);
    FOLLOW_MOUSE.store(s.follow == "mouse", Ordering::Relaxed);
    ANCHOR.store(match s.anchor {
        "above" => 1,
        "below" => 2,
        _ => 0,
    }, Ordering::Relaxed);
    POSITION.store(position_code_of(s.position), Ordering::Relaxed);
    DURATION_MS.store(s.duration_ms.clamp(400, 6000) as i32, Ordering::Relaxed);
    FONT_PX.store(s.font_size.clamp(9, 32), Ordering::Relaxed);
    *hotkey_slot().lock().unwrap_or_else(|p| p.into_inner()) = s.hotkey.clone();
    overlay::post(overlay::WM_TIP_APPLY);
}

/// 位置名 → 内部编号。未知值按"跟随光标"，未知就应该最不容易打扰。
pub fn position_code_of(pos: &str) -> u8 {
    match pos.trim() {
        "top-center" => 1,
        "top-left" => 2,
        "top-right" => 3,
        "bottom-left" => 5,
        "bottom-right" => 6,
        "bottom-center" => 4,
        _ => 0,
    }
}

/// 只读三个锁定键（`GetKeyState` 是本进程调用，几乎不要钱）。
///
/// 拆出来是因为 IME 状态要跨进程问，不能跟着 150ms 轮询一起刷：
/// 轮询只负责"光标在哪"，`ime` 字段由调用方按需填。
pub(crate) fn live_state_locks() -> content::LiveState {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL, VK_NUMLOCK, VK_SCROLL};

    let toggled = |vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| unsafe {
        GetKeyState(vk.0 as i32) as u16 & 0x0001 != 0
    };
    content::LiveState {
        ime: None,
        caps: toggled(VK_CAPITAL),
        num: toggled(VK_NUMLOCK),
        scroll: toggled(VK_SCROLL),
    }
}

/// 当前实时状态：前台窗口的输入法 + 三个锁定键。
///
/// 只在"确实需要最新值"的地方用（手动呼出、探针、闪一下）；
/// 150ms 轮询走 `live_state_locks` + 节流的 IME 查询，不然每秒要发十几条跨进程消息。
pub(crate) fn live_state() -> content::LiveState {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let fg = unsafe { GetForegroundWindow() };
    let mut st = live_state_locks();
    st.ime = ime::query(fg);
    st
}

/// 手动呼出一次（热键 / 托盘 / 设置页「立即显示」）。
///
/// 与自动触发不同：**只要模块开着就一定给反馈**。没检测到输入法时显示一句
/// 说明，而不是"按了没反应"。
pub fn show_now() -> bool {
    if !enabled() {
        zx_core::log::info("输入法提示：模块已关闭，忽略本次呼出");
        return false;
    }
    if !overlay::ready() {
        zx_core::log::warn("输入法提示：提示窗还没起来，本次呼出丢弃");
        return false;
    }
    if sticky() {
        // 常驻模式：光标在哪就贴着哪重画一帧（没有光标时窗口线程会闪一下兜底）
        overlay::force_tick();
        return true;
    }
    let mut items = content::build(&live_state(), &options());
    if items.is_empty() {
        items = content::fallback();
    }
    overlay::show_items(items);
    true
}

/// 主动收起（设置页关掉模块、退出时用）。
pub fn hide() {
    overlay::post(overlay::WM_TIP_HIDE);
}

/// 模块入口：宿主在 `modules::install()` 里调一次。
pub fn start() {
    apply(&cfg());
    overlay::start();
    watch::start();
    maintenance();

    let c = cfg();
    zx_core::log::info(format!(
        "输入法提示已启动：enabled={} 模式={} 显示中英={} 全半角={} 标点={} 锁定键={} 跟随={} 相对光标={} 位置={} 无光标兜底={} 热键={}",
        c.enabled,
        if c.sticky { "常驻跟随光标" } else { "变化时闪一下" },
        c.show_ime,
        c.show_shape,
        c.show_punct,
        c.show_locks,
        c.follow,
        c.anchor,
        c.position,
        c.corner_fallback,
        if c.hotkey.is_empty() { "（无）" } else { c.hotkey.as_str() },
    ));
}

/// 托盘开关：写回 `settings.yaml → tip.enabled`，立即生效（会被 mtime 轮询再确认一次）。
pub fn set_enabled(on: bool) {
    zx_core::cfg::update_cfg(|s| {
        let t = s.tip.get_or_insert_with(Default::default);
        t.enabled = Some(on);
    });
    // 自己写盘后不必等 1 秒轮询：托盘点击要"按下去就有反应"。
    apply(&cfg());
    if !on {
        hide();
    }
    zx_core::log::info(if on { "输入法提示已开启" } else { "输入法提示已关闭" });
}

pub fn is_enabled() -> bool {
    enabled()
}

/// 自检样张：不依赖真实输入法，直接把四种状态画出来。
pub fn preview_sample() -> bool {
    overlay::show_items(vec![
        content::Item::primary("中"),
        content::Item::chip("全角"),
        content::Item::chip("中文标点"),
        content::Item::chip("大写"),
    ])
}

/// 命令行探针：把"为什么不显示"需要的所有事实摊成多行。
pub fn probe() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowTextW,
    };

    let fg = unsafe { GetForegroundWindow() };
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(fg, &mut buf) };
    let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(fg, &mut buf) };
    let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);

    let s = live_state();
    let caret = overlay::caret_rect_for(fg);
    let t0 = std::time::Instant::now();
    let uia_caret = uia::input_point(fg, false);
    let uia_ms = t0.elapsed().as_micros() as f64 / 1000.0;
    format!(
        "前台={class}「{title}」 hwnd={fg:?}
光标={caret:?} UIA光标={uia_caret:?}（UIA {uia_ms:.1}ms；都为 None = 该窗口不报告插入点）
中英={} 全半角={} 标点={} Caps={} Num={} Scroll={}
{}
UIA: {}",
        match s.ime {
            Some(i) if i.native => "中",
            Some(_) => "英",
            None => "无（该窗口没有输入法上下文）",
        },
        match s.ime {
            Some(i) if i.full_shape => "全角",
            Some(_) => "半角",
            None => "-",
        },
        match s.ime {
            Some(i) if i.punct => "中文",
            Some(_) => "英文",
            None => "-",
        },
        s.caps,
        s.num,
        s.scroll,
        ime::probe_report(fg),
        uia::probe(fg),
    )
}

/// 维护线程：settings.yaml 变了就重读（与 gesture / clipboard 同一套路）。
///
/// 面板是独立进程，改完配置广播 `WM_APP_RELOAD`；权限不一致时广播会被 UIPI 拦，
/// 所以这里还有一条 1 秒一次的 mtime 轮询兜底。
fn maintenance() {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("zx-tip-maint".into())
        .spawn(|| {
            let mut last = settings_mtime();
            let mut last_request = String::new();
            let mut last_status = std::time::Instant::now() - Duration::from_secs(9);
            loop {
                std::thread::sleep(Duration::from_millis(1000));

                let mtime = settings_mtime();
                if mtime != last {
                    last = mtime;
                    zx_core::cfg::reload();
                    apply(&cfg());
                    zx_core::log::info("输入法提示配置已重载");
                }

                // 设置页「立即显示」：面板进程没法直接调到这里，用运行目录里的请求文件递。
                if let Some(req) = take_show_request(&mut last_request) {
                    if req {
                        show_now();
                    }
                }

                if last_status.elapsed() >= Duration::from_secs(5) {
                    last_status = std::time::Instant::now();
                    write_status_file();
                }
            }
        })
        .ok();
}

/// 读 `tip-show.txt`：内容变了才算一次新请求；文件太旧（>10s）不认，
/// 免得面板写完就被杀、第二天常驻启动时莫名其妙弹一下。
fn take_show_request(last: &mut String) -> Option<bool> {
    let path = zx_core::cfg::run_dir().join("tip-show.txt");
    let Ok(text) = std::fs::read_to_string(&path) else { return None };
    let req = text.trim().to_string();
    if req.is_empty() || req == *last {
        return None;
    }
    *last = req;
    let fresh = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|d| d <= Duration::from_secs(10))
        .unwrap_or(false);
    Some(fresh)
}

/// `<exe>/tip-status.txt`：给面板进程读的运行状态（与 gesture-status.txt 同一套路）。
fn write_status_file() {
    let text = format!(
        "enabled={}\nwindow={}\nhook={}\n",
        enabled(),
        overlay::ready(),
        watch::active()
    );
    let _ = std::fs::write(zx_core::cfg::run_dir().join("tip-status.txt"), text);
}

fn settings_mtime() -> Option<std::time::SystemTime> {
    zx_core::cfg::settings_path()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_position_name_maps_to_a_distinct_code() {
        let all = [
            ("caret", 0u8),
            ("top-center", 1),
            ("top-left", 2),
            ("top-right", 3),
            ("bottom-center", 4),
            ("bottom-left", 5),
            ("bottom-right", 6),
        ];
        for (name, code) in all {
            assert_eq!(position_code_of(name), code, "{name} 的位置编号变了");
        }
        assert_eq!(position_code_of("garbage"), 0, "未知值必须退回跟随光标");
        assert_eq!(position_code_of(""), 0);
    }

    #[test]
    fn defaults_follow_the_caret_and_stay_visible() {
        let d = zx_core::TipSettings::default();
        assert!(d.enabled, "缺省应当开启，否则功能等于不存在");
        assert!(d.sticky, "缺省必须贴着光标常驻：闪一下太容易错过");
        assert!(!d.corner_fallback, "没有光标就别在角落硬挂着");
        assert!(d.show_ime && d.show_locks);
        assert!(!d.show_shape && !d.show_punct);
        assert_eq!(d.position, "caret");
    }
}
