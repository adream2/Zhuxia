//! 录制控制栏。设计见 `docs/RECORD.md`。
//!
//! 三条硬约束（都不是审美问题）：
//!
//! 1. **不能大**。v1 是 420×154 常驻，占 1440p 屏幕 1.7%；现在常态 247×34
//!    （开麦克风 277×34，缩成胶囊 96×26），尺寸随 DPI 等比放大。
//! 2. **不能入镜**。抓屏拍的是屏幕像素，任何可见窗口都会进画面。所以：
//!    区域录制时贴选区外侧；全屏录制时只在前 3 秒显示完整控制条，之后缩成
//!    96×26 的小胶囊——它仍然可点（暂停/停止），右键还能彻底隐藏。
//! 3. **不能抢焦点**。`WS_EX_NOACTIVATE`——点控制栏不能让被录的程序失活，
//!    否则录「某个程序的操作」时，一点它就看不见效果了。
//!
//! 交互上踩过的坑：
//!
//! - 整个窗口都 `IDC_SIZEALL`（四向箭头）会让用户以为「这条子只能拖」，完全看不出
//!   上面有按钮。现在**按区域换光标**：按钮上是手型，空白处才是移动。
//! - 按钮只有图标、没有文字，也没有悬停底色，同样"看不出能点"。现在两个主按钮
//!   都带文字（暂停/继续、停止），悬停有底色。
//! - 3 秒没动就缩到 58×24 的胶囊，用户根本找不回来自哪个条。现在区域录制**不再
//!   自动缩**；全屏录制才缩（缩了也不销毁，仍然可点）。

use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use zx_ui::Canvas;

use super::countdown::Countdown;
use super::source::Rect;
use super::{Outcome, UiState};
use crate::design;

const CLASS: &str = "ZhuxiaRecordBar";
/// 常态高度（按钮 24 + 上下各 5）
const H: i32 = 34;
/// 全屏录制收缩后的小胶囊：只留红点 + 计时 + 停止
const MINI_H: i32 = 26;
const MINI_W: i32 = 96;
/// 条子会入镜时（全屏录制，或下方放不下只能贴屏幕底部），完整条停留多久
/// 之后缩成胶囊，避免大面积入镜
const FULLSCREEN_FULL_MS: u64 = 3000;
/// 刚出现时的高亮脉冲时长：告诉用户"控制条在这儿"
const PULSE_MS: u64 = 1600;
/// 允许缩胶囊时，鼠标离开条子多久后缩回去
const IDLE_MINI_MS: u64 = 2000;

/// `WM_MOUSELEAVE`。windows 0.58 只导出了 `WM_NCMOUSELEAVE`，这条漏了（值取自 winuser.h）。
/// 不写成具名常量的话，`match` 会把它当成"绑定任意值"，后面的所有分支全部不可达。
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_REC_DONE: u32 = WM_APP + 121;
const WM_REC_CMD: u32 = WM_APP + 122;

const CMD_PAUSE: usize = 1;
const CMD_RESUME: usize = 2;
const CMD_FINISH: usize = 3;
const CMD_DISCARD: usize = 4;
const CMD_MIC: usize = 5;
const CMD_HIDE: usize = 6;

/// 一个可点区域（窗口坐标，逻辑像素）
#[derive(Clone, Copy)]
struct Btn {
    x: f32,
    w: f32,
    h: f32,
}

/// 控制条布局。**绘制与命中区共用这一份**——之前两边各写一套魔数（画在 136、
/// 命中判 132），一点点改动就会"看着点得到、其实点不到"。
#[derive(Clone)]
struct Layout {
    /// DPI 缩放系数（96dpi = 1.0）
    s: f32,
    w: i32,
    h: i32,
    dot: (f32, f32, f32),
    time: Btn,
    time_px: f32,
    info: Option<Btn>,
    sep: Option<f32>,
    mic: Option<Btn>,
    pause: Option<Btn>,
    stop: Btn,
}

fn btn(x: f32, w: f32, h: f32) -> Btn {
    Btn { x, w, h }
}

/// 按 DPI 缩放系数 `s` 生成布局。**所有尺寸都是逻辑像素 × s**：进程是
/// `PER_MONITOR_AWARE_V2`，窗口的宽高就是物理像素，不乘 s 的话 125%/150% 的屏上
/// 条子只剩 27/23 个逻辑像素高、10px 的字缩成 8px，用户只会觉得"看不清、点不到"。
fn layout(mini: bool, mic: bool, s: f32) -> Layout {
    if mini {
        return Layout {
            s,
            w: (MINI_W as f32 * s).round() as i32,
            h: (MINI_H as f32 * s).round() as i32,
            dot: (11.0 * s, MINI_H as f32 * s / 2.0, 3.5 * s),
            time: btn(20.0 * s, 44.0 * s, 18.0 * s),
            time_px: 11.0 * s,
            info: None,
            sep: None,
            mic: None,
            pause: None,
            stop: btn(66.0 * s, 24.0 * s, 18.0 * s),
        };
    }
    let h = H as f32 * s;
    let bh = 24.0 * s;
    let mut x = 10.0 * s;
    let dot = (x + 3.5 * s, h / 2.0, 3.5 * s);
    x += 10.0 * s;
    let time = btn(x, 48.0 * s, bh);
    x += time.w + 4.0 * s;
    let info = btn(x, 52.0 * s, bh);
    x += info.w + 6.0 * s;
    let sep = x;
    x += 9.0 * s;
    let mic_btn = if mic {
        let b = btn(x, 26.0 * s, bh);
        x += b.w + 4.0 * s;
        Some(b)
    } else {
        None
    };
    // 按钮宽度按「两个字 + 左右各 6px」给足：中文按 em 计算，留窄了会被裁成
    // 一个字（上一版就是这样，"暂停"只剩"暂"）
    let pause = btn(x, 46.0 * s, bh);
    x += pause.w + 4.0 * s;
    let stop = btn(x, 50.0 * s, bh);
    x += stop.w + 8.0 * s;
    Layout {
        w: x.ceil() as i32,
        h: (H as f32 * s).round() as i32,
        s,
        dot,
        time,
        time_px: 12.0 * s,
        info: Some(info),
        sep: Some(sep),
        mic: mic_btn,
        pause: Some(pause),
        stop,
    }
}

/// 按钮悬停底色
fn pill(c: &mut Canvas, b: &Btn, h: f32, s: f32, argb: u32) {
    let y = (h - b.h) / 2.0;
    c.fill_round(b.x, y, b.w, b.h, 7.0 * s, argb);
}

/// 命中结果。`Body` = 空白处（只能拖），其余都是按钮。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    None,
    Body,
    Mic,
    Pause,
    Stop,
}

fn hit(l: &Layout, x: f32, y: f32) -> Hit {
    if x < 0.0 || y < 0.0 || x > l.w as f32 || y > l.h as f32 {
        return Hit::None;
    }
    // 横向比画出来的放宽 2px：小按钮也好点。纵向不判——条子只有 34px 高，
    // 整条高度都算按钮区，误点风险反而比"点不中"小。
    let inside = |b: &Btn| x >= b.x - 2.0 && x <= b.x + b.w + 2.0;
    if let Some(m) = l.mic {
        if inside(&m) {
            return Hit::Mic;
        }
    }
    if let Some(p) = l.pause {
        if inside(&p) {
            return Hit::Pause;
        }
    }
    if inside(&l.stop) {
        return Hit::Stop;
    }
    Hit::Body
}

struct Bar {
    hwnd: HWND,
    canvas: Canvas,
    /// 当前布局（跟着 mini / mic 变）
    layout: Layout,
    mic: bool,
    /// 悬停在哪个按钮上（`Hit::None` = 不在任何按钮上）。用来画底色和选光标。
    hot: Hit,
    mini: bool,
    /// 拖动起点（窗口 + 鼠标）
    drag: Option<(i32, i32, i32, i32)>,
    /// 全屏录制：到点缩成胶囊（不销毁，仍然可点）
    mini_at: Option<Instant>,
    /// 允许"缩成胶囊"：全屏录制，或者条子不得不落在录制区域里（贴不住选区下方）。
    /// 区域录制、条子在选区外面时一直保持完整条。
    auto_mini: bool,
    /// 贴屏幕下沿摆的条：换尺寸时保持底边不动（贴选区下方时保持顶边不动）
    anchor_bottom: bool,
    /// 最后一次鼠标在条子上移动的时间（判断要不要缩回胶囊）
    idle: Instant,
    /// 建窗时间（画出现脉冲）
    born: Instant,
    /// 被用户右键隐藏了（录制继续，靠热键停）。窗口隐藏，消息循环照跑。
    hidden: bool,
    /// 已经给窗口下过 TrackMouseEvent(TME_LEAVE)（拿到 WM_MOUSELEAVE 才能清悬停）
    tracking: bool,
    /// 倒计时大字窗（有倒计时才有）
    countdown: Option<Countdown>,
}

thread_local! {
    static BAR: Cell<*mut Bar> = const { Cell::new(std::ptr::null_mut()) };
}

fn with_bar<R>(f: impl FnOnce(&mut Bar) -> R) -> Option<R> {
    BAR.with(|c| {
        let p = c.get();
        if p.is_null() { None } else { Some(unsafe { f(&mut *p) }) }
    })
}

fn fmt_ms(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}", s / 60, s % 60)
}

fn fmt_bytes(b: u64) -> String {
    if b >= 1024 * 1024 * 1024 {
        format!("{:.1}G", b as f64 / 1073741824.0)
    } else if b >= 1024 * 1024 {
        format!("{:.0}M", b as f64 / 1048576.0)
    } else {
        format!("{}K", b / 1024)
    }
}

/// 选区是否（近似）铺满整个虚拟桌面。
///
/// 全屏时任何窗口都会入镜，所以这里不是"放哪"的问题，是"能留多久"。
fn is_fullscreen(sel: Rect, bounds: Rect) -> bool {
    let tol = 8;
    sel.x <= bounds.x + tol
        && sel.y <= bounds.y + tol
        && sel.right() >= bounds.right() - tol
        && sel.bottom() >= bounds.bottom() - tol
}

/// 选区所在显示器的有效 DPI。自检可用 `ZHUXIA_RECORD_BAR_DPI` 强制一个值。
fn dpi_for(sel: Rect) -> u32 {
    // 自检用：强制缩放系数（120/144/192…），否则问选区所在显示器
    if let Ok(v) = std::env::var("ZHUXIA_RECORD_BAR_DPI") {
        if let Ok(v) = v.trim().parse::<u32>() {
            return v.clamp(96, 384);
        }
    }
    let r: windows::Win32::Foundation::RECT = sel.into();
    crate::screen::dpi_for(r)
}

/// 选区所在**显示器的工作区**（已扣掉任务栏）。多屏时各屏任务栏可能不一样，
/// 所以不用虚拟桌面边界，也不写死任务栏高度。
fn work_area(sel: Rect, bounds: Rect) -> Rect {
    use windows::Win32::Foundation::RECT as WinRect;
    let r: WinRect = sel.into();
    match crate::screen::work_area(r) {
        Some(w) => Rect::new(w.left, w.top, w.right - w.left, w.bottom - w.top),
        None => bounds,
    }
}

/// 控制条落位：**始终贴选区正下方居中**；下方放不下就落到屏幕正下方居中。
///
/// 为什么不贴选区左右：用户的视线还在选区里，右边多出来一条根本注意不到
/// （"工具栏所在位置不好确认"就是这么来的）。"选区下面那条"是所有截图/录屏
/// 工具的固定位置，找起来不用想。落位只用同一套规则，不再有第三、第四种摆法。
fn place(sel: Rect, bounds: Rect, wa: Rect, w: i32, h: i32, s: f32) -> (i32, i32, bool, bool) {
    // 间距也按 DPI 走，否则 150% 下"贴边"会显得更近
    let gap = (10.0 * s).round().max(6.0) as i32;
    let lo_x = wa.x.max(bounds.x) + 4;
    let hi_x = (wa.right() - w - 4).max(lo_x);
    // 首选：选区正下方居中
    let below = sel.bottom() + gap;
    if below + h <= wa.bottom() - 4 {
        return ((sel.x + (sel.w - w) / 2).clamp(lo_x, hi_x), below, false, false);
    }
    // 下方不够：屏幕（显示器工作区）正下方居中，不压任务栏。
    // 这一支贴底，后面缩成胶囊时也要保持底边不动（不然会往上飘一截）。
    let mut x = (wa.x + (wa.w - w) / 2).clamp(lo_x, hi_x);
    let y = (wa.bottom() - h - gap).max(wa.y + 4);
    // 贴底时条子已经落在选区里了（选区一直延伸到屏幕底部，比如最大化窗口）：
    // 能横着让开就让开，让不开就承认"会入镜"，交给上层缩小/隐藏。
    if y < sel.bottom() && y + h > sel.y {
        let right = sel.right() + gap;
        let left = sel.x - gap - w;
        if right + w <= wa.right() - 4 {
            x = right.clamp(lo_x, hi_x);
        } else if left >= wa.x.max(bounds.x) + 4 {
            x = left.clamp(lo_x, hi_x);
        }
    }
    let overlaps = x < sel.right() && x + w > sel.x && y < sel.bottom() && y + h > sel.y;
    (x, y, true, overlaps)
}

/// 开控制栏并跑消息循环，直到用户停止/丢弃。
pub fn run(state: Arc<UiState>, sel: Rect, bounds: Rect) -> Outcome {
    crate::register_class_dbl(CLASS, wndproc);

    // 只有真的开了麦克风才加这个按钮——没麦克风时不该多占 26px 屏幕
    let mic = state
        .audio_label
        .lock()
        .map(|g| g.contains("麦克风"))
        .unwrap_or(false);
    let full = is_fullscreen(sel, bounds);
    // 窗口尺寸就是物理像素：先把选区所在显示器的 DPI 拿到，整个布局按它放大
    let s = dpi_for(sel) as f32 / 96.0;
    let l = layout(false, mic, s);
    let (w, h) = (l.w, l.h);

    // 位置：选区正下方居中；下方放不下（含整屏录制）→ 屏幕正下方居中
    let (x, y, anchor_bottom, in_frame) = place(sel, bounds, work_area(sel, bounds), w, h, s);

    let Some(hwnd) = zx_ui::window::create_window(
        CLASS,
        "驻匣 · 录屏",
        WS_POPUP,
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w,
        h,
    ) else {
        return Outcome::Discarded;
    };
    let mut bar = Box::new(Bar {
        hwnd,
        canvas: Canvas::new(w, h, (96.0 * s).round() as u32),
        layout: l,
        mic,
        hot: Hit::None,
        // 全屏录制也从完整条开始：先让用户看清"控制条在这儿"，再收缩
        mini: false,
        drag: None,
        // 全屏录制、或者条子躲不开录制区域（躲不开就会被录进去）：完整条只留 3 秒，
        // 之后缩成小胶囊少占画面
        mini_at: if full || in_frame {
            Some(Instant::now() + std::time::Duration::from_millis(FULLSCREEN_FULL_MS))
        } else {
            None
        },
        auto_mini: full || in_frame,
        anchor_bottom,
        idle: Instant::now(),
        born: Instant::now(),
        hidden: false,
        tracking: false,
        countdown: None,
    });
    unsafe {
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
    }
    // 倒计时：大字窗盖住录制区域，同时控制条上也在跳秒
    let counting = state.countdown.load(Ordering::SeqCst);
    if counting > 0 {
        bar.countdown = super::countdown::spawn(sel, bounds, counting);
        // 没起得来也要放行：录制线程会等这面旗，等不到就白等 500ms
        if bar.countdown.is_none() {
            state.countdown_done.store(true, Ordering::SeqCst);
        }
        // 倒计时窗后建，会盖在同为 topmost 的控制条上面（全屏录制时两者会重叠）。
        // 再抬一次控制条，保证它始终在最上层、不被压暗。
        unsafe {
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
        }
    }
    bar.draw(&state);
    let ptr = Box::into_raw(bar);
    BAR.with(|c| c.set(ptr));

    unsafe { let _ = SetTimer(hwnd, 1, 120, None); }

    unsafe {
        let mut stale = MSG::default();
        while PeekMessageW(&mut stale, None, WM_REC_DONE, WM_REC_DONE, PM_REMOVE).as_bool() {}
        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 == -1 || r.0 == 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }

    let outcome = if state.discard.load(Ordering::SeqCst) {
        Outcome::Discarded
    } else {
        Outcome::Finished
    };
    let raw = BAR.with(|c| c.replace(std::ptr::null_mut()));
    if !raw.is_null() {
        unsafe {
            let mut b = Box::from_raw(raw);
            // 倒计时窗可能还在（用户直接按热键结束）
            b.countdown = None;
            let h = b.hwnd;
            drop(b);
            let _ = DestroyWindow(h);
        }
    }
    outcome
}

impl Bar {
    /// 换布局并重建画布。水平保持居中，垂直按 `anchor_bottom`（贴选区下方→顶边不动，
    /// 贴屏幕下沿→底边不动），缩成胶囊时不会跳出屏幕也不会往上飘。
    fn resize(&mut self, mini: bool) {
        if self.mini == mini {
            return;
        }
        self.mini = mini;
        let l = layout(mini, self.mic, self.layout.s);
        let (w, h) = (l.w, l.h);
        unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            // 水平始终居中（落位规则就是居中的），垂直按锚点：贴选区下方→顶边不动，
            // 贴屏幕下沿→底边不动
            let x = (r.left + r.right) / 2 - w / 2;
            let y = if self.anchor_bottom { r.bottom - h } else { r.top };
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let dpi = (96.0 * self.layout.s).round() as u32;
        self.layout = l;
        self.canvas = Canvas::new(w, h, dpi);
        self.hot = Hit::None;
        if let Some(st) = super::state() {
            self.draw(&st);
        }
    }

    fn hide(&mut self) {
        self.hidden = true;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn draw(&mut self, state: &UiState) {
        if self.hidden {
            return;
        }
        let l = self.layout.clone();
        let s = l.s;
        let c = &mut self.canvas;
        c.clear(0x00000000);
        let (w, h) = (c.w as f32, c.h as f32);
        let radius = h / 2.0;
        let bg = if self.mini { 0xD0141414 } else { 0xDC141414 };
        c.fill_round(0.0, 0.0, w, h, radius, bg);
        c.stroke_round(0.5, 0.5, w - 1.0, h - 1.0, radius, 1.0, 0x1AFFFFFF);

        // 刚出现：内描一圈红色脉冲，先把视线钉到这条上（1.6 秒淡出）
        let born = self.born.elapsed().as_millis() as u64;
        if born < PULSE_MS {
            let k = 1.0 - born as f32 / PULSE_MS as f32;
            let a = (k * 200.0) as u32;
            let col = (a << 24) | 0x00E24B4A;
            c.stroke_round(
                1.5 * s,
                1.5 * s,
                w - 3.0 * s,
                h - 3.0 * s,
                radius - 1.5 * s,
                2.0 * s,
                col,
            );
        }

        let counting = state.countdown.load(Ordering::Relaxed);
        let paused = state.paused.load(Ordering::Relaxed);
        let elapsed = state.elapsed_ms.load(Ordering::Relaxed);
        let bytes = state.bytes.load(Ordering::Relaxed);
        let low_disk = state.disk_low.load(Ordering::Relaxed);

        let dot = if counting > 0 || low_disk {
            0xFFE8A33D
        } else if paused {
            0xFF8A8A8A
        } else {
            0xFFE24B4A
        };
        // 倒计时那几秒让红点呼吸一下：静止的圆点看不出"还在等"
        let r = if counting > 0 {
            let phase = (born % 1000) as f32 / 1000.0;
            l.dot.2 * (1.0 + (phase * std::f32::consts::PI).sin() * 0.34)
        } else {
            l.dot.2
        };
        c.fill_ellipse(l.dot.0 - r, l.dot.1 - r, r * 2.0, r * 2.0, dot);

        let time = if counting > 0 {
            format!("{counting}s")
        } else {
            fmt_ms(elapsed)
        };
        design::text(
            c,
            &time,
            l.time.x,
            0.0,
            l.time.w,
            h,
            l.time_px,
            if low_disk { 0xFFE8A33D } else { 0xFFE8E8E6 },
            zx_ui::TextAlign::Near,
            zx_ui::VAlign::Center,
            600,
        );

        // 参数与体积（小字灰）；暂停时直接写「已暂停」，比灰掉计时更明确
        if let Some(info) = l.info {
            let (text, col) = if paused {
                ("已暂停".to_string(), 0xFFE8A33D)
            } else {
                (
                    format!("{}fps {}", state.fps.load(Ordering::Relaxed), fmt_bytes(bytes)),
                    0xFF888780,
                )
            };
            design::text(
                c,
                &text,
                info.x,
                0.0,
                info.w,
                h,
                10.0 * s,
                col,
                zx_ui::TextAlign::Near,
                zx_ui::VAlign::Center,
                400,
            );
        }
        if let Some(sep) = l.sep {
            c.fill_rect(sep, 9.0 * s, 1.0 * s, h - 18.0 * s, 0x24FFFFFF);
        }

        // 麦克风：话筒 + 静音斜杠
        if let Some(m) = l.mic {
            let muted = state.mic_muted.load(Ordering::Relaxed);
            if self.hot == Hit::Mic {
                pill(c, &m, h, s, if muted { 0x33E24B4A } else { 0x2EFFFFFF });
            }
            let col = if muted {
                0xFFE24B4A
            } else if self.hot == Hit::Mic {
                0xFFF5F5F3
            } else {
                0xFFB4B2A9
            };
            let cy = h / 2.0;
            let mx = m.x + m.w / 2.0 - 3.0 * s;
            c.fill_round(mx, cy - 5.5 * s, 4.0 * s, 7.0 * s, 2.0 * s, col);
            c.fill_rect(mx + 1.75 * s, cy + 1.5 * s, 0.8 * s, 2.2 * s, col);
            c.fill_rect(mx - 0.8 * s, cy + 3.4 * s, 5.4 * s, 0.8 * s, col);
            if muted {
                c.fill_polygon_stroked(
                    &[
                        (mx - 1.5 * s, cy + 5.0 * s),
                        (mx + 5.5 * s, cy - 4.5 * s),
                        (mx + 6.3 * s, cy - 3.7 * s),
                        (mx - 0.7 * s, cy + 5.8 * s),
                    ],
                    0xFFE24B4A,
                    0xFFE24B4A,
                    0.5 * s,
                );
            }
        }

        // 暂停 / 继续（文字按钮）
        if let Some(p) = l.pause {
            let hot = self.hot == Hit::Pause;
            if hot {
                pill(c, &p, h, s, 0x2EFFFFFF);
            }
            let col = if hot { 0xFFF5F5F3 } else { 0xFFD3D1C7 };
            design::text(
                c,
                if paused { "继续" } else { "暂停" },
                p.x,
                0.0,
                p.w,
                h,
                10.5 * s,
                col,
                zx_ui::TextAlign::Center,
                zx_ui::VAlign::Center,
                500,
            );
        }

        // 停止（小胶囊里只留红方块）
        {
            let st = l.stop;
            let hot = self.hot == Hit::Stop;
            // 停止常驻一层淡红底：全条里唯一"会结束录制"的动作，得看得出来是按钮
            pill(c, &st, h, s, if hot { 0x5CE24B4A } else { 0x2EE24B4A });
            let cy = h / 2.0;
            if self.mini {
                let icon = if hot { 0xFFFF6B69 } else { 0xFFF09595 };
                let sq = 8.0 * s;
                c.fill_round(st.x + (st.w - sq) / 2.0, cy - sq / 2.0, sq, sq, 1.5 * s, icon);
            } else {
                design::text(
                    c,
                    "停止",
                    st.x,
                    0.0,
                    st.w,
                    h,
                    10.5 * s,
                    if hot { 0xFFFFFFFF } else { 0xFFF3A9A8 },
                    zx_ui::TextAlign::Center,
                    zx_ui::VAlign::Center,
                    600,
                );
            }
        }

        let mut r = RECT::default();
        unsafe { let _ = GetWindowRect(self.hwnd, &mut r); }
        self.canvas.present(self.hwnd, r.left, r.top);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // panic 屏障：回调里 panic 会穿过 extern "system" 边界直接终止进程
    zx_ui::guard_proc!(DefWindowProcW(hwnd, msg, w, l), { wndproc_inner(hwnd, msg, w, l) })
}

unsafe fn wndproc_inner(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let mut quit = false;
            let mut to_mini = false;
            with_bar(|b| {
                if let Some(at) = b.mini_at {
                    if !b.mini && Instant::now() >= at {
                        to_mini = true;
                    }
                }
            });
            if !to_mini {
                // 悬停展开过之后，鼠标离开 2 秒再缩回小胶囊（全屏录制专属）
                with_bar(|b| {
                    if b.auto_mini
                        && !b.mini
                        && b.mini_at.is_none()
                        && b.drag.is_none()
                        && b.idle.elapsed().as_millis() as u64 >= IDLE_MINI_MS
                    {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        let mut r = RECT::default();
                        let _ = GetWindowRect(b.hwnd, &mut r);
                        let inside = pt.x >= r.left
                            && pt.x < r.right
                            && pt.y >= r.top
                            && pt.y < r.bottom;
                        if !inside {
                            to_mini = true;
                        }
                    }
                });
            }
            if to_mini {
                with_bar(|b| {
                    b.mini_at = None;
                    b.resize(true);
                });
            }
            let Some(st) = super::state() else { return LRESULT(0) };
            // 倒计时窗：归零/取消就销毁
            with_bar(|b| {
                if let Some(cd) = b.countdown.as_mut() {
                    if !cd.tick(&st) {
                        b.countdown = None;
                    }
                }
            });
            if st.stop.load(Ordering::SeqCst) {
                quit = true;
            } else {
                with_bar(|b| b.draw(&st));
            }
            if quit {
                let _ = PostMessageW(hwnd, WM_REC_DONE, WPARAM(1), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            with_bar(|b| {
                // 鼠标离开要能收到通知，否则按钮的悬停底色会一直挂着（看起来像卡住）
                if !b.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: b.hwnd,
                        dwHoverTime: 0,
                    };
                    if TrackMouseEvent(&mut tme).is_ok() {
                        b.tracking = true;
                    }
                }
                // 拖动移动窗口（超过 4px 才算拖，避免和点击冲突）
                if let Some((mx, my, wx, wy)) = b.drag {
                    let (dx, dy) = (pt.x - mx, pt.y - my);
                    if dx.abs() + dy.abs() > 4 {
                        let _ = SetWindowPos(
                            b.hwnd,
                            HWND_TOPMOST,
                            wx + dx,
                            wy + dy,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                }
                let mut expanded = false;
                if b.mini && b.mini_at.is_none() {
                    b.resize(false);
                    expanded = true;
                }
                // 相对坐标必须在**窗口可能移动过之后**再算：拖动会挪位置，展开胶囊会
                // 改宽度并把左边界推走（水平居中）。用移动前的矩形算出来的命中是错的。
                let mut r = RECT::default();
                let _ = GetWindowRect(b.hwnd, &mut r);
                let (lx, ly) = (pt.x - r.left, pt.y - r.top);
                b.idle = Instant::now();
                let h = hit(&b.layout, lx as f32, ly as f32);
                if h != b.hot || expanded {
                    b.hot = h;
                    if let Some(st) = super::state() {
                        b.draw(&st);
                    }
                }
                // 光标：按钮上手型，空白处移动十字——"这条子能点"全靠这一步
                let cur = match h {
                    Hit::Mic | Hit::Pause | Hit::Stop => IDC_HAND,
                    _ => IDC_SIZEALL,
                };
                let _ = SetCursor(LoadCursorW(None, cur).unwrap_or_default());
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_bar(|b| {
                b.tracking = false;
                if b.hot != Hit::None {
                    b.hot = Hit::None;
                    if let Some(st) = super::state() {
                        b.draw(&st);
                    }
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            // 只有客户区才按按钮/空白换光标；非客户区交回系统
            if (l.0 as u32 & 0xFFFF) != HTCLIENT {
                return DefWindowProcW(hwnd, msg, w, l);
            }
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let cur = with_bar(|b| {
                let mut r = RECT::default();
                let _ = GetWindowRect(b.hwnd, &mut r);
                match hit(&b.layout, (pt.x - r.left) as f32, (pt.y - r.top) as f32) {
                    Hit::Mic | Hit::Pause | Hit::Stop => IDC_HAND,
                    _ => IDC_SIZEALL,
                }
            })
            .unwrap_or(IDC_ARROW);
            let _ = SetCursor(LoadCursorW(None, cur).unwrap_or_default());
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            with_bar(|b| {
                let mut r = RECT::default();
                let _ = GetWindowRect(b.hwnd, &mut r);
                b.drag = Some((pt.x, pt.y, r.left, r.top));
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let act = with_bar(|b| {
                let mut r = RECT::default();
                let _ = GetWindowRect(b.hwnd, &mut r);
                let (lx, ly) = (pt.x - r.left, pt.y - r.top);
                let dragged = b
                    .drag
                    .map(|(mx, my, _, _)| (pt.x - mx).abs() + (pt.y - my).abs() > 4)
                    .unwrap_or(false);
                b.drag = None;
                if dragged {
                    return 0; // 刚才是拖动，不当作点击
                }
                match hit(&b.layout, lx as f32, ly as f32) {
                    Hit::Pause => 2,
                    Hit::Stop => 3,
                    Hit::Mic => 4,
                    _ => 0,
                }
            })
            .unwrap_or(0);
            let cmd = match act {
                2 => {
                    let paused = super::state().map(|s| s.paused.load(Ordering::SeqCst)).unwrap_or(false);
                    if paused { CMD_RESUME } else { CMD_PAUSE }
                }
                3 => CMD_FINISH,
                4 => CMD_MIC,
                _ => 0,
            };
            if cmd > 0 {
                let _ = PostMessageW(hwnd, WM_REC_CMD, WPARAM(cmd), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            // 倒计时期间不给菜单：TrackPopupMenu 是模态循环，会把这条 120ms 的定时器
            // 整个卡住——倒计时窗销毁不了，录制线程等不到握手，头几帧就带着压暗和数字；
            // 菜单开着的那几秒还会一直留在画面上。要停用热键。
            let counting = super::state()
                .map(|s| s.countdown.load(Ordering::SeqCst) > 0)
                .unwrap_or(false);
            if counting {
                return LRESULT(0);
            }
            // 右键只留几个动作，避免录制中要读菜单
            let paused = super::state().map(|s| s.paused.load(Ordering::SeqCst)).unwrap_or(false);
            let toggle_id = if paused { CMD_RESUME } else { CMD_PAUSE } as u32;
            let items = vec![
                zx_ui::menu::Item::new(toggle_id, if paused { "继续录制" } else { "暂停录制" }),
                zx_ui::menu::Item::new(CMD_FINISH as u32, "停止并保存"),
                zx_ui::menu::Item::sep(),
                zx_ui::menu::Item::new(CMD_DISCARD as u32, "丢弃这段"),
                zx_ui::menu::Item::new(CMD_HIDE as u32, {
                    // 热键可配也可能关着，菜单文案不能写死
                    let hk = crate::cfg().record.hotkey;
                    if hk.trim().is_empty() {
                        "隐藏控制条".to_string()
                    } else {
                        format!("隐藏控制条（{hk} 停止）")
                    }
                }),
            ];
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let cmd = zx_ui::menu::popup(hwnd, pt.x, pt.y, &items);
            if cmd > 0 {
                let _ = PostMessageW(hwnd, WM_REC_CMD, WPARAM(cmd as usize), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if w.0 as u16 == 0x1B {
                // Esc = 停止并保存（不丢弃，误触不该丢文件）
                let _ = PostMessageW(hwnd, WM_REC_CMD, WPARAM(CMD_FINISH), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_REC_CMD => {
            let cmd = w.0;
            let Some(st) = super::state() else { return LRESULT(0) };
            match cmd {
                CMD_PAUSE => {
                    st.paused.store(true, Ordering::SeqCst);
                }
                CMD_RESUME => {
                    st.paused.store(false, Ordering::SeqCst);
                }
                CMD_FINISH => {
                    st.stop.store(true, Ordering::SeqCst);
                    let _ = PostMessageW(hwnd, WM_REC_DONE, WPARAM(1), LPARAM(0));
                }
                CMD_DISCARD => {
                    st.discard.store(true, Ordering::SeqCst);
                    st.stop.store(true, Ordering::SeqCst);
                    let _ = PostMessageW(hwnd, WM_REC_DONE, WPARAM(1), LPARAM(0));
                }
                CMD_MIC => {
                    // 只是把混音里麦克风的增益归零，不重开设备——所以立刻生效
                    let now = st.mic_muted.load(Ordering::SeqCst);
                    st.mic_muted.store(!now, Ordering::SeqCst);
                }
                CMD_HIDE => {
                    // 隐藏窗口但**不退出消息循环**：定时器照跑、热键照样能停。
                    // 全屏录制时不想让控制条入镜就用这一条。
                    with_bar(|b| b.hide());
                }
                _ => {}
            }
            with_bar(|b| b.draw(&st));
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_REC_DONE => {
            let _ = KillTimer(hwnd, 1);
            unsafe { PostQuitMessage(0); }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(st) = super::state() {
                st.stop.store(true, Ordering::SeqCst);
            }
            unsafe { PostQuitMessage(0); }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// 布局/命中必须在所有 DPI、有没有麦克风、完整条/胶囊下都成立。
    /// 这条覆盖的是"按钮被裁成半个字、看着能点其实点不到"那类问题——纯算术，不用屏幕。
    #[test]
    fn layout_fits_and_hit_matches_draw() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            for mini in [false, true] {
                for mic in [false, true] {
                    let l = layout(mini, mic, s);
                    assert!(l.w > 0 && l.h > 0, "尺寸 s={s} mini={mini} mic={mic}");
                    // 最后一个按钮要装得下（右侧还留 4px 内边距）
                    assert!(
                        l.stop.x + l.stop.w <= l.w as f32 - 4.0 * s + 0.5,
                        "stop 出界 s={s} mini={mini} mic={mic}"
                    );
                    // 相邻按钮不重叠
                    if let (Some(m), Some(p)) = (l.mic, l.pause) {
                        assert!(p.x >= m.x + m.w - 0.5, "mic/pause 重叠 s={s}");
                    }
                    if let Some(p) = l.pause {
                        assert!(l.stop.x >= p.x + p.w - 0.5, "pause/stop 重叠 s={s}");
                    }
                    if !mic {
                        assert!(l.mic.is_none());
                    }
                    if mini {
                        // 胶囊只留红点 + 计时 + 停止方块
                        assert!(l.pause.is_none() && l.info.is_none() && l.mic.is_none());
                    } else if let (Some(sep), Some(info)) = (l.sep, l.info) {
                        assert!(sep > info.x && sep < l.pause.unwrap().x, "竖线位置 s={s}");
                    }
                    // 每个按钮中心命中自己
                    let cy = l.h as f32 / 2.0;
                    if let Some(m) = l.mic {
                        assert_eq!(hit(&l, m.x + m.w / 2.0, cy), Hit::Mic, "s={s}");
                    }
                    if let Some(p) = l.pause {
                        assert_eq!(hit(&l, p.x + p.w / 2.0, cy), Hit::Pause, "s={s}");
                    }
                    assert_eq!(hit(&l, l.stop.x + l.stop.w / 2.0, cy), Hit::Stop, "s={s}");
                    // 计时那一格是"可拖的空白"，不是按钮
                    assert_eq!(hit(&l, l.time.x + 2.0, cy), Hit::Body, "s={s}");
                    // 条子外面不算命中（否则边缘会误触发按钮）
                    assert_eq!(hit(&l, -5.0, cy), Hit::None, "s={s}");
                    assert_eq!(hit(&l, l.w as f32 + 5.0, cy), Hit::None, "s={s}");
                }
            }
        }
    }

    /// 按钮里的中文真的放得下——上一版「暂停」被裁成「暂」就是因为按钮宽度是按
    /// ASCII 估的。这条用真实字体度量，任何 DPI 下都管用。
    #[test]
    fn button_labels_fit() {
        let mut cv = Canvas::new(8, 8, 96);
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let l = layout(false, true, s);
            let p = l.pause.expect("完整条有暂停按钮");
            let w = design::measure(&mut cv, "暂停", 10.5 * s, 500);
            assert!(w + 6.0 * s <= p.w, "「暂停」宽 {w} 放不进 {}（s={s}）", p.w);
            let st = l.stop;
            let w2 = design::measure(&mut cv, "停止", 10.5 * s, 600);
            assert!(w2 + 6.0 * s <= st.w, "「停止」宽 {w2} 放不进 {}（s={s}）", st.w);
            // 计时格要装得下最长常见值 "00:00"（一小时以上也够）
            let tw = design::measure(&mut cv, "00:00", l.time_px, 600);
            assert!(tw <= l.time.w, "计时宽 {tw} 放不进 {}（s={s}）", l.time.w);
        }
    }

    /// 首选落位：选区正下方 10px（按 DPI 缩放）、水平居中。
    #[test]
    fn place_below_selection() {
        let bounds = Rect::new(0, 0, 1920, 1080);
        let wa = Rect::new(0, 0, 1920, 1040); // 40px 任务栏
        let sel = Rect::new(400, 200, 800, 400);
        let (x, y, anchor_bottom, in_frame) = place(sel, bounds, wa, 247, 34, 1.0);
        assert_eq!(y, 610, "选区下沿 600 + 间距 10");
        assert_eq!(x, 400 + (800 - 247) / 2);
        assert!(!anchor_bottom);
        assert!(!in_frame);
        // 150% 缩放时间距也跟着放大
        let (_, y15, _, _) = place(sel, bounds, wa, 371, 51, 1.5);
        assert_eq!(y15, 615);
    }

    /// 下方放不下（最大化窗口 / 整屏录制）→ 贴工作区下沿居中，且不许压任务栏。
    #[test]
    fn place_falls_back_to_screen_bottom() {
        let bounds = Rect::new(0, 0, 1920, 1080);
        let wa = Rect::new(0, 0, 1920, 1040);
        let sel = Rect::new(0, 40, 1920, 1000); // 横跨整屏、下沿贴工作区
        let (x, y, anchor_bottom, in_frame) = place(sel, bounds, wa, 247, 34, 1.0);
        assert_eq!(y, 1040 - 34 - 10, "贴工作区下沿，不压任务栏");
        assert!(anchor_bottom, "贴底的条缩胶囊时要保持底边");
        assert!(in_frame, "横着让不开，只能承认会入镜");
        assert_eq!(x, (1920 - 247) / 2);
    }

    /// 贴底时如果横向能让开，就别把自己录进画面。
    #[test]
    fn place_shifts_sideways_to_stay_out_of_frame() {
        let bounds = Rect::new(0, 0, 1920, 1080);
        let wa = Rect::new(0, 0, 1920, 1040);
        let sel = Rect::new(200, 400, 1200, 640); // 右边界 1400，下方没空间
        let (x, y, _, in_frame) = place(sel, bounds, wa, 247, 34, 1.0);
        assert_eq!(y, 1040 - 34 - 10);
        assert_eq!(x, 1400 + 10, "挪到选区右边");
        assert!(!in_frame);
    }
}
