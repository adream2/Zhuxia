//! 提示窗：贴在**输入光标**旁边的一块分层窗口，只要还在输入就一直跟着。
//!
//! 形态与右下角结果提示卡、按键回显同源：`zx_ui::Canvas` 离屏画完
//! 一次 `UpdateLayeredWindow` 上屏，不抢焦点、不进 Alt+Tab、不建渲染进程。
//!
//! 显示/隐藏规则（默认 `sticky` 模式）：
//! - 150ms 轮询前台窗口的输入光标；有光标就贴着画，光标移动跟着移；
//! - 状态（中/英、锁定键…）一变立刻重画，不用等按键；
//! - 光标消失 / 切到没有输入位置的地方，150ms 内自动收起；
//! - 卡片**点击穿透**：它贴在手边，绝不能挡住"点行尾"这种操作。
//!
//! `flash` 模式（旧行为）只给"不想要常驻"的人：状态变化时闪一下就消失。
//!
//! 手动呼出（热键/托盘/设置页）在任何模式下都必须给出反馈：有光标就贴身显示，
//! 没有光标就闪一下并带一句说明。

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, MapWindowPoints, MonitorFromPoint, PAINTSTRUCT,
    MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::*;
use zx_ui::{luma, Canvas, TextAlign, VAlign};

use crate::content::{self, Item};

const CLASS: &str = "ZhuxiaInputTip";
const TITLE: &str = "驻匣 · 输入法提示";

pub(crate) const WM_TIP_SHOW: u32 = WM_APP + 320;
pub(crate) const WM_TIP_HIDE: u32 = WM_APP + 321;
pub(crate) const WM_TIP_APPLY: u32 = WM_APP + 322;
const WM_TIP_RECOMPUTE: u32 = WM_APP + 323;
const WM_TIP_FORCE: u32 = WM_APP + 324;

const TIMER_HIDE: usize = 1;
const TIMER_COMPUTE: usize = 2;
const TIMER_POLL: usize = 3;
const HOTKEY_ID: i32 = 1;

/// 光标轮询间隔：150ms。250ms 时连续打字会明显落后半拍。
const POLL_MS: u32 = 150;
/// IME 状态的重查间隔。`WM_IME_CONTROL` 是**跨进程同步消息**（每条带 40ms 超时），
/// 不能跟着 150ms 轮询一起刷——否则每秒要往目标应用塞十几条消息。
/// 按键触发的那一刻会强制重查，所以切中英/按 Caps 依然是实时的。
const IME_REFRESH_MS: u64 = 300;
/// 两次重算之间至少隔这么久：连打时不必每个键都查一遍输入法。
const RECOMPUTE_THROTTLE_MS: u32 = 40;
/// 按键后稍等一下再查：CapsLock 的切换状态是在按键交给系统之后才更新的。
const COMPUTE_DELAY_MS: u32 = 45;

static HWND_ATOM: AtomicIsize = AtomicIsize::new(0);
static LAST_REQ_TICK: AtomicU32 = AtomicU32::new(0);
static COMPUTE_PENDING: AtomicBool = AtomicBool::new(false);
static HOTKEY_ON: AtomicBool = AtomicBool::new(false);

fn slot() -> &'static Mutex<Vec<Item>> {
    static S: OnceLock<Mutex<Vec<Item>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

pub(crate) fn ready() -> bool {
    HWND_ATOM.load(Ordering::SeqCst) != 0
}

fn hwnd() -> Option<HWND> {
    let h = HWND_ATOM.load(Ordering::SeqCst);
    if h == 0 {
        None
    } else {
        Some(HWND(h as *mut core::ffi::c_void))
    }
}

pub(crate) fn post(msg: u32) {
    if let Some(h) = hwnd() {
        unsafe {
            let _ = PostMessageW(h, msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// 钩子线程调：限流后通知提示窗线程"该重算状态了"。
pub(crate) fn request_recompute() {
    let now = unsafe { GetTickCount() };
    let last = LAST_REQ_TICK.load(Ordering::Relaxed);
    if now.wrapping_sub(last) < RECOMPUTE_THROTTLE_MS {
        return;
    }
    LAST_REQ_TICK.store(now, Ordering::Relaxed);
    post(WM_TIP_RECOMPUTE);
}

/// 让常驻的提示立刻按光标重画一次（热键/面板预览用；光标不动也能确认效果）。
pub(crate) fn force_tick() {
    post(WM_TIP_FORCE);
}

/// 闪一张卡片（flash 模式与手动呼出的兜底路径）。窗口还没建好就返回 false。
pub(crate) fn show_items(items: Vec<Item>) -> bool {
    if !ready() {
        return false;
    }
    *slot().lock().unwrap_or_else(|p| p.into_inner()) = items;
    post(WM_TIP_SHOW);
    true
}

// ---------- 窗口线程 ----------

pub(crate) fn start() {
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("zx-tip-window".into())
        .spawn(|| unsafe {
            if !ensure_window() {
                return;
            }
            // UIA 的 COM 按线程初始化，必须在这个线程里做一次
            crate::uia::init();
            // 窗口这时才有句柄：热键必须挂在它上面（也才有线程消息队列收 WM_HOTKEY）
            with_win(|w| {
                w.apply_hotkey();
                w.sync_timers();
                if !crate::enabled() {
                    w.hide();
                }
            });
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        })
        .ok();
}

/// 画在哪：贴着光标 / 固定角落 / 由配置与老规则决定（闪一下时用）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Anchor {
    Caret((i32, i32, i32, i32)),
    Corner(u8),
    /// 只知道输入框、不知道光标（Chromium contenteditable）：贴到框内右上角，绝不遮字。
    Field(RECT),
    /// 跟鼠标走，带位置好做"变没变"比较。
    Mouse((i32, i32)),
    /// flash：优先光标，其次鼠标，最后配置里的固定位置。
    Auto,
}

struct TipWin {
    hwnd: HWND,
    canvas: Option<Canvas>,
    /// 只用来量文字的小画布，省得为估算宽度反复建正式画布。
    probe: Option<Canvas>,
    dpi: u32,
    /// 上一次真正上屏的内容与位置：没变化就不重画。
    last: Vec<Item>,
    last_anchor: Option<Anchor>,
    /// 上一次"没有可显示内容"的窗口：换窗口才记一条日志，别按 150ms 刷。
    empty_logged: isize,
    /// 上次查 IME 的时间与结果：位置每 150ms 查一次，状态不必这么勤（见 IME_REFRESH_MS）。
    last_ime_at: Option<Instant>,
    last_ime: Option<crate::ime::ImeState>,
    /// 上次查 IME 时的前台窗口：换了窗口必须立刻重查，不能把上一个应用的中/英带过来。
    last_ime_fg: isize,
    visible: bool,
}

static WIN: OnceLock<Mutex<usize>> = OnceLock::new();

fn win_slot() -> &'static Mutex<usize> {
    WIN.get_or_init(|| Mutex::new(0))
}

fn with_win<R>(f: impl FnOnce(&mut TipWin) -> R) -> Option<R> {
    let g = win_slot().lock().unwrap_or_else(|p| p.into_inner());
    if *g == 0 {
        return None;
    }
    Some(f(unsafe { &mut *(*g as *mut TipWin) }))
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    zx_ui::guard_proc!(DefWindowProcW(hwnd, msg, wp, lp), { wnd_proc_inner(hwnd, msg, wp, lp) })
}

unsafe fn wnd_proc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIP_SHOW => {
            with_win(|w| w.show_slot());
            LRESULT(0)
        }
        WM_TIP_FORCE => {
            with_win(|w| w.force_show());
            LRESULT(0)
        }
        WM_TIP_HIDE => {
            with_win(|w| w.hide());
            LRESULT(0)
        }
        WM_TIP_APPLY => {
            with_win(|w| {
                w.apply_hotkey();
                if !crate::enabled() {
                    w.hide();
                } else if !crate::sticky() {
                    // 从常驻切到"闪一下"：先把常驻的那张收掉，否则它会一直挂着
                    w.hide();
                }
                w.sync_timers();
            });
            LRESULT(0)
        }
        WM_TIP_RECOMPUTE => {
            // 合并连打：已经排了一次就不再排队
            if !COMPUTE_PENDING.swap(true, Ordering::AcqRel) {
                let _ = SetTimer(hwnd, TIMER_COMPUTE, COMPUTE_DELAY_MS, None);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_COMPUTE => {
            let _ = KillTimer(hwnd, TIMER_COMPUTE);
            COMPUTE_PENDING.store(false, Ordering::Release);
            with_win(|w| {
                if crate::sticky() {
                    // 按键触发：强制重查光标（不吃 UIA 缓存），否则卡片会落后一个字
                    w.tick(false, true);
                } else {
                    w.auto_flash();
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_POLL => {
            with_win(|w| w.tick(false, false));
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_HIDE => {
            let _ = KillTimer(hwnd, TIMER_HIDE);
            with_win(|w| w.hide());
            LRESULT(0)
        }
        WM_HOTKEY if wp.0 as i32 == HOTKEY_ID => {
            // 热键是"我要看"的明确指令：模块关着也给日志，开着就一定上屏
            if !crate::show_now() {
                zx_core::log::info("输入法提示：热键被按下，但模块未启用");
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            unsafe {
                let _ = SetCursor(LoadCursorW(None, IDC_ARROW).unwrap_or_default());
            }
            LRESULT(1)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn ensure_window() -> bool {
    if hwnd().is_some() {
        return true;
    }
    zx_ui::window::register_class(CLASS, wnd_proc, None);
    let Some(h) = zx_ui::window::create_window(
        CLASS,
        TITLE,
        WS_POPUP,
        // WS_EX_TRANSPARENT：点击穿透。卡片贴在插入点旁边，正好是"点行尾"的位置，
        // 绝不能把用户这一下点击吃掉。
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        320,
        44,
    ) else {
        zx_core::log::warn("输入法提示：提示窗创建失败");
        return false;
    };
    let dpi = zx_ui::window::dpi_of(h).clamp(96, 288);
    unsafe {
        let _ = ShowWindow(h, SW_HIDE);
    }
    let ptr = Box::into_raw(Box::new(TipWin {
        hwnd: h,
        canvas: None,
        probe: None,
        dpi,
        last: Vec::new(),
        last_anchor: None,
        empty_logged: 0,
        last_ime_at: None,
        last_ime: None,
        last_ime_fg: 0,
        visible: false,
    }));
    *win_slot().lock().unwrap_or_else(|p| p.into_inner()) = ptr as usize;
    HWND_ATOM.store(h.0 as isize, Ordering::SeqCst);
    true
}

impl TipWin {
    /// 当前状态。`fresh = true`（按键 / 手动呼出）时一定重查 IME；
    /// 轮询则按 `IME_REFRESH_MS` 节流，复用上次结果——减少跨进程消息。
    fn state_now(&mut self, fg: HWND, fresh: bool) -> content::LiveState {
        let mut st = crate::live_state_locks();
        let key = fg.0 as isize;
        let due = self.last_ime_fg != key
            || self
                .last_ime_at
                .map(|t| t.elapsed().as_millis() as u64 >= IME_REFRESH_MS)
                .unwrap_or(true);
        if fresh || due {
            st.ime = crate::ime::query(fg);
            self.last_ime = st.ime;
            self.last_ime_at = Some(Instant::now());
            self.last_ime_fg = key;
        } else {
            st.ime = self.last_ime;
        }
        st
    }

    /// 常驻跟随：按当前光标与状态决定要不要重画/收起。返回是否处于显示状态。
    fn tick(&mut self, force: bool, fresh: bool) -> bool {
        if !crate::enabled() {
            self.hide();
            return false;
        }
        let fg = unsafe { GetForegroundWindow() };
        // Win32 光标优先（原生输入框）；没有就问 UIA：能给出真光标就用，
        // 只给得出输入框（Chromium contenteditable）就贴到框外，绝不遮住正在打的字。
        let spot = match caret_rect(fg) {
            Some(r) => Anchor::Caret(r),
            None => match crate::uia::input_point(fg, !fresh) {
                Some(crate::uia::InputPoint::Caret(r)) => Anchor::Caret(r),
                Some(crate::uia::InputPoint::Field(rc)) => Anchor::Field(rc),
                None if crate::corner_fallback() => Anchor::Corner(default_corner_code()),
                None => {
                    // 没有输入位置：这就是"不需要输入"的地方，收起。
                    self.hide();
                    self.last.clear();
                    self.last_anchor = None;
                    self.empty_logged = 0;
                    return false;
                }
            },
        };
        // 跟鼠标模式：位置换成鼠标，但"有没有输入位置"仍按上面的判定来
        // （不然在桌面上也会跟着鼠标乱跑）
        let anchor = if crate::follow_mouse() {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            Anchor::Mouse((pt.x, pt.y))
        } else {
            spot
        };
        let state = self.state_now(fg, fresh);
        let items = content::build(&state, &crate::options());
        if items.is_empty() {
            // 一个窗口只记一次：没有 IME 上下文 + 锁定键全关 → 真的没东西可显示，
            // 这时"没提示"是正确行为，日志里得能看出来，不然只会被当成不生效。
            let key = fg.0 as isize;
            if self.empty_logged != key {
                self.empty_logged = key;
                zx_core::log::info(format!(
                    "输入法提示：该窗口没有可显示内容（输入法上下文={} Caps={} Num={} Scroll={}），已收起",
                    state.ime.is_some(),
                    state.caps,
                    state.num,
                    state.scroll
                ));
            }
            self.hide();
            return false;
        }
        self.empty_logged = 0;
        if !force && self.visible && self.last == items && self.last_anchor == Some(anchor) {
            return true;
        }
        self.last = items.clone();
        self.last_anchor = Some(anchor);
        self.paint(&items, anchor, true);
        true
    }

    /// flash 模式：状态**真的变了**才闪一张。
    ///
    /// 不能用 `visible` 判重：闪完窗口就隐藏了，下一次按键 `visible=false`，
    /// 同样的内容会再闪一遍——那就成了"每按一键都闪"，跟"状态变化提示"的初衷相反。
    fn auto_flash(&mut self) {
        if !crate::enabled() {
            self.hide();
            return;
        }
        let fg = unsafe { GetForegroundWindow() };
        let state = self.state_now(fg, true);
        let items = content::build(&state, &crate::options());
        if items.is_empty() {
            self.hide();
            return;
        }
        // 上一次也是自动闪的、内容又一样 → 状态没变，不重复打扰
        if self.last == items && self.last_anchor == Some(Anchor::Auto) {
            return;
        }
        self.last = items.clone();
        self.last_anchor = Some(Anchor::Auto);
        self.paint(&items, Anchor::Auto, false);
    }

    /// 显式给一组内容闪一下（flash 模式的热键路径）。
    fn show_slot(&mut self) {
        let items = slot().lock().unwrap_or_else(|p| p.into_inner()).clone();
        if items.is_empty() {
            self.hide();
            return;
        }
        if !crate::enabled() {
            return;
        }
        self.last = items.clone();
        self.last_anchor = None;
        self.paint(&items, Anchor::Auto, false);
    }

    /// 手动呼出：常驻模式下贴光标重画；没有光标就闪一下，别让按键没反应。
    fn force_show(&mut self) {
        if !crate::enabled() {
            return;
        }
        if crate::sticky() && self.tick(true, true) {
            return;
        }
        let mut items = content::build(&crate::live_state(), &crate::options());
        if items.is_empty() {
            items = content::fallback();
        }
        self.paint(&items, Anchor::Auto, false);
    }

    fn hide(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_HIDE);
            if self.visible {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        self.visible = false;
    }

    /// 常驻模式开 150ms 轮询；flash 模式关掉它。
    fn sync_timers(&mut self) {
        unsafe {
            if crate::enabled() && crate::sticky() {
                let _ = SetTimer(self.hwnd, TIMER_POLL, POLL_MS, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_POLL);
            }
        }
        // 轮询一起来就先画一帧（force：改字号/内容后立刻生效），
        // 别让用户等一轮轮询或等下一次状态变化才看到
        if crate::enabled() && crate::sticky() {
            self.tick(true, true);
        }
    }

    fn apply_hotkey(&mut self) {
        unsafe {
            if HOTKEY_ON.swap(false, Ordering::SeqCst) {
                let _ = UnregisterHotKey(self.hwnd, HOTKEY_ID);
            }
        }
        let text = crate::hotkey_text();
        if !crate::enabled() || text.trim().is_empty() {
            return;
        }
        let Some((mods, vk)) = zx_core::hotkey::parse(&text) else {
            zx_core::log::warn(format!("输入法提示：热键「{text}」格式无效（需要至少一个修饰键）"));
            return;
        };
        match unsafe { RegisterHotKey(self.hwnd, HOTKEY_ID, mods, vk as u32) } {
            Ok(()) => {
                HOTKEY_ON.store(true, Ordering::SeqCst);
                zx_core::log::info(format!("输入法提示：呼出热键 {text} 已注册"));
            }
            Err(e) => zx_core::log::warn(format!(
                "输入法提示：热键「{text}」注册失败（可能被其它程序占用）：{e}"
            )),
        }
    }

    /// 量尺寸 → 建画布 → 画 → 上屏。`sticky = false` 时按停留时长自动收起。
    fn paint(&mut self, items: &[Item], anchor: Anchor, sticky: bool) {
        let fg = unsafe { GetForegroundWindow() };
        let dpi = dpi_for(fg, self.hwnd);
        let s = dpi as f32 / 96.0;
        let font = crate::font_px() as f32 * s;
        let chip_font = (font * 0.92).round().max(9.0 * s);

        if self.probe.is_none() {
            self.probe = Some(Canvas::new(8, 8, dpi));
        }
        let Some(probe) = self.probe.as_mut() else { return };

        // 先量文字再定尺寸：宁可为一次上屏多算几毫秒，也不要截字。
        let primary = items.iter().find(|i| i.primary);
        let primary_w = primary.map(|i| probe.measure(&i.text, font, true)).unwrap_or(0.0);
        let chips: Vec<(f32, &Item)> = items
            .iter()
            .filter(|i| !i.primary)
            .map(|i| (probe.measure(&i.text, chip_font, false), i))
            .collect();

        let pad_x = 9.0 * s;
        // 紧凑：上下只留 3px，卡片高度接近一行文字，遮住的面积尽量小
        let pad_y = 3.0 * s;
        let gap = 5.0 * s;
        let badge_h = (font + 8.0 * s).max(18.0 * s);
        let primary_box = primary_w + 16.0 * s;
        let chip_boxes: Vec<f32> = chips.iter().map(|(w, _)| w + 14.0 * s).collect();

        let mut inner = if primary.is_some() { primary_box } else { 0.0 };
        for (i, bw) in chip_boxes.iter().enumerate() {
            if i > 0 || primary.is_some() {
                inner += gap;
            }
            inner += bw;
        }

        let w = (pad_x * 2.0 + inner).ceil().max(46.0 * s) as i32;
        let h = (badge_h + pad_y * 2.0).ceil().max(26.0 * s) as i32;

        let need = match &self.canvas {
            Some(c) => c.w != w || c.h != h || c.dpi != dpi,
            None => true,
        };
        if need {
            self.canvas = Some(Canvas::new(w, h, dpi));
        }
        let Some(c) = self.canvas.as_mut() else { return };

        let light = zx_core::win::apps_light();
        let p = zx_ui::theme::for_window(light);
        c.clear(0);
        let radius = h as f32 / 2.0;
        c.fill_round(0.0, 0.0, w as f32, h as f32, radius, p.card_solid);
        c.stroke_round(0.5, 0.5, w as f32 - 1.0, h as f32 - 1.0, radius, 1.0 * s, p.card_border);

        let mut x = pad_x;
        if let Some(first) = primary {
            let native = first.text == "中";
            let bg = if native { p.accent } else { p.highlight };
            // 强调色在浅色主题里是深蓝、深色主题里是浅蓝：文字色跟着亮度走
            let fg_color = if native {
                if luma(p.accent) > 0.55 { 0xFF1A1A1A } else { 0xFFFFFFFF }
            } else {
                p.text
            };
            c.fill_round(x, pad_y, primary_box, badge_h, badge_h / 2.0, bg);
            c.text_ex(&first.text, x, pad_y, primary_box, badge_h, font, fg_color,
                      TextAlign::Center, VAlign::Center, true, false);
            x += primary_box + gap;
        }
        for (chip, box_w) in chips.iter().zip(chip_boxes.iter()) {
            c.fill_round(x, pad_y, *box_w, badge_h, badge_h / 2.0, p.highlight);
            c.text(chip.1.text.as_str(), x, pad_y, *box_w, badge_h, chip_font, p.label,
                   TextAlign::Center, VAlign::Center);
            x += *box_w + gap;
        }

        let (wx, wy) = match anchor {
            Anchor::Caret(r) => caret_place(w, h, s, r),
            Anchor::Corner(code) => corner_place(w, h, s, code, work_area_at_foreground()),
            Anchor::Field(rc) => field_place(w, h, s, rc),
            Anchor::Mouse((x, y)) => {
                let work = work_area_at(x, y);
                let m = (8.0 * s) as i32;
                (
                    clamp_to(x + (12.0 * s) as i32, w, work.left, work.right, m),
                    clamp_to(y + (18.0 * s) as i32, h, work.top, work.bottom, m),
                )
            }
            Anchor::Auto => place_auto(w, h, s),
        };
        c.present(self.hwnd, wx, wy);

        self.dpi = dpi;
        self.visible = true;
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0,
                                 SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            if sticky {
                // 常驻：不设收起的闹钟，等光标离开
                let _ = KillTimer(self.hwnd, TIMER_HIDE);
            } else {
                let _ = SetTimer(self.hwnd, TIMER_HIDE, crate::duration_ms(), None);
            }
        }
    }
}

/// 目标 DPI：优先跟着前台窗口（提示就贴在它的光标上），取不到再退回自己的。
fn dpi_for(fg: HWND, own: HWND) -> u32 {
    unsafe {
        let d = if !fg.is_invalid() { GetDpiForWindow(fg) } else { 0 };
        if d != 0 {
            return d.clamp(96, 288);
        }
        let d = GetDpiForWindow(own);
        if d != 0 { d.clamp(96, 288) } else { 96 }
    }
}

/// 诊断用：后台窗口的光标矩形（屏幕坐标）。
pub(crate) fn caret_rect_for(fg: HWND) -> Option<(i32, i32, i32, i32)> {
    caret_rect(fg)
}

/// 前台窗口的输入光标矩形（屏幕坐标）。取不到返回 None。
fn caret_rect(fg: HWND) -> Option<(i32, i32, i32, i32)> {
    if fg.is_invalid() {
        return None;
    }
    unsafe {
        // `MapWindowPoints` 跨进程会给目标窗口发同步消息：前台应用卡住时
        // 这里会一起卡，而且 150ms 一次的轮询会持续把提示线程压在这个调用上。
        if IsHungAppWindow(fg).as_bool() {
            return None;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        if tid == 0 {
            return None;
        }
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut gti).is_err() || gti.hwndCaret.is_invalid() {
            return None;
        }
        // rcCaret 是 hwndCaret 的**客户区**坐标，先换算到屏幕
        let mut pts = [
            POINT { x: gti.rcCaret.left, y: gti.rcCaret.top },
            POINT { x: gti.rcCaret.right, y: gti.rcCaret.bottom },
        ];
        MapWindowPoints(gti.hwndCaret, HWND(std::ptr::null_mut()), &mut pts);
        let (l, t, r, b) = (pts[0].x, pts[0].y, pts[1].x, pts[1].y);
        // 宽度必须像"光标"：宽矩形是选区/整行/整块，拿它当光标会跑到行尾。
        // 高度上限防的是"整页"这种脏数据。
        if r < l || b < t || r - l > 12 || b - t > 600 {
            return None;
        }
        // 高度可能是 0（部分自绘输入框只报位置）：给个最小高度，卡片才对得上这一行
        let b = if b - t < 8 { t + 16 } else { b };
        Some((l, t, r, b))
    }
}

fn work_area_at(x: i32, y: i32) -> RECT {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
        }
    }
}

/// 前台窗口所在显示器的工作区（角落兜底用；窗口拿不到就用鼠标位置）。
fn work_area_at_foreground() -> RECT {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_invalid() {
            let mut r = RECT::default();
            if GetWindowRect(fg, &mut r).is_ok() {
                return work_area_at((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            }
        }
    }
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    work_area_at(pt.x, pt.y)
}

/// 把 `v` 夹进 `[lo + m, hi - size - m]` 区间。区间可能反过来（窗口比屏幕还大），
/// 这时退到左/上边界——`clamp(min, max)` 在 min > max 时会 panic，这里不能用它。
fn clamp_to(v: i32, size: i32, lo: i32, hi: i32, m: i32) -> i32 {
    let min = lo + m;
    let max = (hi - size - m).max(min);
    v.max(min).min(max)
}

/// 贴光标：默认放在**光标右上方**（横向在光标右边，纵向在这一行文字之上）。
///
/// 为什么不是同一行右侧：地址栏、搜索框这类单行输入，文字紧挨着光标，
/// 同一行右侧会直接压住后面的字（用户实测"输入被遮挡"）。
/// 放到这一行之上就只压上方的区域，当前正在输入的内容始终完整可见。
/// 上方放不下（贴顶）才落到下方。
fn caret_place(w: i32, h: i32, s: f32, caret: (i32, i32, i32, i32)) -> (i32, i32) {
    let work = work_area_at(caret.2, caret.3);
    caret_place_in(w, h, s, caret, work, crate::anchor_code())
}

/// 同上，但工作区与方位由调用方给（单测用真实屏幕会让断言依赖分辨率）。
fn caret_place_in(
    w: i32,
    h: i32,
    s: f32,
    caret: (i32, i32, i32, i32),
    work: RECT,
    anchor: u8,
) -> (i32, i32) {
    let (l, t, r, b) = caret;
    let m = (6.0 * s) as i32;
    let gap = (3.0 * s) as i32;
    let side_gap = (5.0 * s) as i32;
    let (x, y) = match anchor {
        // 上方：左缘对齐；顶部放不下就落到下方
        1 => (l, if t - h - gap >= work.top + m { t - h - gap } else { b + gap }),
        // 下方：左缘对齐；底部放不下就翻到上方
        2 => (l, if b + gap + h <= work.bottom - m { b + gap } else { t - h - gap }),
        // 默认：右侧 + 这一行之上（右上）
        _ => {
            let x = if r + side_gap + w <= work.right - m {
                r + side_gap
            } else if l - w - side_gap >= work.left + m {
                l - w - side_gap
            } else {
                (r - w).max(work.left + m)
            };
            let y = if t - h - gap >= work.top + m { t - h - gap } else { b + gap };
            (x, y)
        }
    };
    (
        clamp_to(x, w, work.left, work.right, m),
        clamp_to(y, h, work.top, work.bottom, m),
    )
}

/// 只有输入框、没有光标：贴在**输入框内的右上角**。
///
/// 这个位置在聊天输入框里通常是空白（文字从左边开始），既挨着输入区又不遮字；
/// 之前贴在框的下方，用户觉得"右下角别扭"。
fn field_place(w: i32, h: i32, s: f32, rc: RECT) -> (i32, i32) {
    field_place_in(w, h, s, rc, work_area_at(rc.left, rc.top))
}

/// 真正的摆放逻辑：工作区从外面传。
/// 不这么拆，测试就只能去读真实显示器——CI 的 1024×768 会把坐标夹到 958，
/// 结果测试在本地过、在流水线上挂（`field_anchor_goes_to_the_box_top_right`）。
fn field_place_in(w: i32, h: i32, s: f32, rc: RECT, work: RECT) -> (i32, i32) {
    let m = (6.0 * s) as i32;
    let inset = (10.0 * s) as i32;
    let top = (4.0 * s) as i32;
    // 框太矮（单行）就贴到框的上方外侧，别把整行压住
    let y = if rc.bottom - rc.top >= h + top {
        rc.top + top
    } else {
        rc.top - h - top
    };
    (
        clamp_to(rc.right - w - inset, w, work.left, work.right, m),
        clamp_to(y, h, work.top, work.bottom, m),
    )
}

/// 固定位置：按给定工作区摆（与按键回显的六宫格一致）。
fn corner_place(w: i32, h: i32, s: f32, code: u8, work: RECT) -> (i32, i32) {
    let m = (8.0 * s) as i32;
    let margin = (48.0 * s) as i32;
    let (vw, vh) = (work.right - work.left, work.bottom - work.top);
    let x = match code {
        2 | 5 => work.left + margin,
        3 | 6 => work.left + vw - w - margin,
        _ => work.left + (vw - w) / 2,
    };
    let y = if matches!(code, 1..=3) {
        work.top + margin
    } else {
        work.top + vh - h - margin
    };
    (
        clamp_to(x, w, work.left, work.right, m),
        clamp_to(y, h, work.top, work.bottom, m),
    )
}

/// 无光标时的兜底位置：跟随"闪一下"的位置设置，`caret` 就退到下中。
fn default_corner_code() -> u8 {
    match crate::position_code() {
        0 => 4,
        c => c,
    }
}

/// flash 模式：优先光标（Win32 → UIA），其次鼠标，最后配置里的固定位置。
fn place_auto(w: i32, h: i32, s: f32) -> (i32, i32) {
    let fg = unsafe { GetForegroundWindow() };
    if let Some(r) = caret_rect(fg) {
        return caret_place(w, h, s, r);
    }
    if let Some(crate::uia::InputPoint::Caret(r)) = crate::uia::input_point(fg, true) {
        return caret_place(w, h, s, r);
    }
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let code = crate::position_code();
    if code == 0 {
        let work = work_area_at(pt.x, pt.y);
        let m = (8.0 * s) as i32;
        return (
            clamp_to(pt.x + (14.0 * s) as i32, w, work.left, work.right, m),
            clamp_to(pt.y + (20.0 * s) as i32, h, work.top, work.bottom, m),
        );
    }
    corner_place(w, h, s, code, work_area_at(pt.x, pt.y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_keeps_card_inside_the_work_area() {
        assert_eq!(clamp_to(500, 100, 0, 1920, 8), 500);
        assert_eq!(clamp_to(-50, 100, 0, 1920, 8), 8);
        assert_eq!(clamp_to(1900, 100, 0, 1920, 8), 1812);
    }

    #[test]
    fn clamp_does_not_panic_when_the_card_is_wider_than_the_screen() {
        // 4K 副屏缩到 800 宽也可能发生；min > max 时 clamp() 会 panic，这里必须退到左上
        assert_eq!(clamp_to(0, 3000, 0, 800, 8), 8);
    }

    /// 默认：光标右上方——不压当前这一行的文字。
    #[test]
    fn bubble_sits_above_right_of_the_caret() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let (x, y) = caret_place_in(60, 24, 1.0, (100, 100, 102, 120), work, 0);
        assert_eq!(x, 107, "横向在光标右侧（102 + 5）");
        assert_eq!(y, 73, "纵向在这一行之上（100 - 24 - 3），不压正在打的字");

        // 贴顶：上方放不下，落到这一行下方
        let (_, y) = caret_place_in(60, 24, 1.0, (100, 10, 102, 30), work, 0);
        assert_eq!(y, 33);
    }

    /// 可配置的上方 / 下方：左缘对齐，放不下时互相翻。
    #[test]
    fn configurable_above_and_below() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let (x, y) = caret_place_in(60, 24, 1.0, (100, 100, 102, 120), work, 1);
        assert_eq!((x, y), (100, 73), "上方：100 - 24 - 3");
        let (x, y) = caret_place_in(60, 24, 1.0, (100, 100, 102, 120), work, 2);
        assert_eq!((x, y), (100, 123), "下方：120 + 3");

        let (_, y) = caret_place_in(60, 24, 1.0, (100, 10, 102, 30), work, 1);
        assert_eq!(y, 33);
        let (_, y) = caret_place_in(60, 24, 1.0, (100, 1060, 102, 1078), work, 2);
        assert_eq!(y, 1033);
    }

    #[test]
    fn full_width_field_keeps_bubble_near_the_caret() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let (x, _) = caret_place_in(60, 24, 1.0, (2, 300, 1915, 320), work, 0);
        assert_eq!(x, 1854, "不能甩回屏幕最左边");
    }

    #[test]
    fn field_anchor_goes_to_the_box_top_right() {
        let rc = RECT { left: 881, top: 1237, right: 2010, bottom: 1301 };
        // 显式给一块够大的工作区：位置逻辑不该依赖跑测试的那块屏
        let work = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let (x, y) = field_place_in(60, 27, 1.0, rc, work);
        assert_eq!(x, 2010 - 60 - 10, "贴在框内右侧，留 10px");
        assert_eq!(y, 1237 + 4, "贴在框内顶部，留 4px");
    }

    #[test]
    fn corner_codes_stay_on_their_side() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let (x, y) = corner_place(60, 24, 1.0, 1, work); // 上中
        assert_eq!(x, (1920 - 60) / 2);
        assert_eq!(y, 48);
        let (x, y) = corner_place(60, 24, 1.0, 6, work); // 下右
        assert_eq!(x, 1920 - 60 - 48);
        assert_eq!(y, 1080 - 24 - 48);
    }

    #[test]
    fn unknown_corner_code_falls_back_to_bottom_center() {
        // position_code 里 0 表示"跟随光标"，退到角落时不能原样当编号用
        assert_eq!(default_corner_code(), 4, "配置为 caret 时兜底位置应是下中");
    }
}
