//! 录屏开录前的倒计时大字窗。
//!
//! 之前倒计时只是控制条里的一行 11.5px 小字（`{n}s`），在 58×24 的胶囊里几乎
//! 不可能看见——用户反馈"倒计时看不到"。这里改成独立的一层：
//!
//! - 盖住（并压暗）**将要录制的区域**，一眼就知道录的是哪一块；
//! - 中间一个直径可控的深色圆盘 + 超大数字 + 每秒清空的环形进度；
//! - 下面两行说明：正在等待开始 + 怎么取消（录制热键是全局的，倒计时期间按它就是取消）。
//!
//! 三条硬约束：
//!
//! 1. **不吃输入**：`WS_EX_TRANSPARENT`，用户还能在倒计时里把窗口摆好、点一下目标程序。
//! 2. **不抢焦点**：`WS_EX_NOACTIVATE`。
//! 3. **不能拖慢**：不自己开线程、也不自己起定时器，跟着控制条那条 120ms 的消息
//!    循环重画（`tick`）。全屏选区下每次重画 ≈ 一次全屏 layered blit，只持续倒计时
//!    那几秒，可以接受；要再省只能拆成"压暗层 + 卡片小窗"两层，暂不做。
//!
//! 注意：倒计时期间**不抓帧**，所以这层窗再大也不会进画面。

use std::sync::atomic::Ordering;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::WindowsAndMessaging::*;
use zx_ui::Canvas;

use super::source::Rect;
use super::UiState;
use crate::design;

const CLASS: &str = "ZhuxiaRecCountdown";

/// 每秒一圈的环形进度用多少段折线近似（多了没必要，少了显棱角）
const ARC_SEGS: usize = 96;

pub struct Countdown {
    hwnd: HWND,
    /// 窗口是否已经销毁（Drop 里再兜一次，避免重复 DestroyWindow）
    closed: bool,
    canvas: Canvas,
    /// 当前显示的数字（秒）
    left: u32,
    /// 这个数字是什么时候出现的（算环形进度）
    shown: Instant,
    dpi: u32,
    /// 录制区域的像素尺寸（角标用）
    sel_w: i32,
    sel_h: i32,
}

/// 开一个倒计时窗，盖住 `sel`（夹在虚拟桌面内），首帧直接显示 `secs`。
/// 失败返回 None，不影响录制。
pub fn spawn(sel: Rect, bounds: Rect, secs: u32) -> Option<Countdown> {
    crate::register_class_dbl(CLASS, wndproc);

    let left = sel.x.max(bounds.x);
    let top = sel.y.max(bounds.y);
    let w = (sel.right().min(bounds.right()) - left).max(1);
    let h = (sel.bottom().min(bounds.bottom()) - top).max(1);

    let hwnd = zx_ui::window::create_window(
        CLASS,
        "驻匣 · 录屏倒计时",
        WS_POPUP,
        // TRANSPARENT：点击穿透，倒计时里还能摆窗口
        WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
        w,
        h,
    )?;
    // DPI 直接按"选区所在显示器"问，别用 GetDpiForWindow——那会问到窗口当前所在的
    // 屏幕（刚建出来还在默认位置），多屏不同缩放下就错了一档。
    let dpi = crate::screen::dpi_for(sel.into());
    unsafe {
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, left, top, w, h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
    }
    let mut cd = Countdown {
        hwnd,
        closed: false,
        canvas: Canvas::new(w, h, dpi),
        left: secs,
        shown: Instant::now(),
        dpi,
        sel_w: w,
        sel_h: h,
    };
    // 首帧必须直接画当前秒数：画 0 的话，控制条下一次定时器（≤120ms）到来之前，
    // 屏幕上会闪一个"0"。
    cd.paint(secs);
    Some(cd)
}

impl Countdown {
    /// 跟着控制条的定时器走。返回 false = 已经结束（窗口已销毁）。
    pub fn tick(&mut self, state: &UiState) -> bool {
        let left = state.countdown.load(Ordering::SeqCst);
        // 归零（开录了）或用户取消（热键/托盘）都要立刻消失
        if left == 0 || state.stop.load(Ordering::SeqCst) {
            self.close();
            // 录制线程在等这面旗：窗真的销毁了才能开始抓帧
            state.countdown_done.store(true, Ordering::SeqCst);
            return false;
        }
        if left != self.left {
            self.left = left;
            self.shown = Instant::now();
        }
        self.paint(left);
        true
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn paint(&mut self, left: u32) {
        let c = &mut self.canvas;
        let (w, h) = (c.w as f32, c.h as f32);
        let s = self.dpi as f32 / 96.0;
        c.clear(0x00000000);
        // 压暗 26%：够看出"这块被选中了"，又不至于让人看不清下面的窗口
        c.fill_rect(0.0, 0.0, w, h, 0x42000000);

        // 四角标记录制范围（纯压暗在大片白色页面上边界感很弱）
        let cl = (34.0 * s).min(w / 3.0).min(h / 3.0);
        let t = 2.5 * s;
        let col = 0xFFE24B4A;
        for (right, bottom) in [(false, false), (true, false), (false, true), (true, true)] {
            let x = if right { w - cl } else { 0.0 };
            let y = if bottom { h - cl } else { 0.0 };
            // 两个直角边，拐角在内侧
            let hy = if bottom { y + cl - t } else { y };
            let vx = if right { x + cl - t } else { x };
            c.fill_rect(x, hy, cl, t, col);
            c.fill_rect(vx, y, t, cl, col);
        }

        // 整块信息放进一张深色卡片里。上一版把数字和说明直接压在下层界面上，
        // 遇到深色终端/网页面就糊成一片（用户看不出那是"倒计时"，只当是画面脏了）。
        let fs = 14.0 * s;
        let sub_small = (fs * 0.86).max(9.0);
        // 热键是可配的，也可能是关的（空串）——文案跟着配置走，别再写死。
        let hk = crate::cfg().record.hotkey;
        let line2 = if hk.trim().is_empty() {
            "现在还能摆好窗口 · 到点自动开始".to_string()
        } else {
            format!("按 {hk} 可取消 · 现在还能摆好窗口")
        };
        let sub_h = fs * 1.7 + sub_small * 1.7;
        let avail_h = (h - 24.0 * s).max(60.0 * s);
        let mut d = (w.min(h) * 0.42).clamp(120.0 * s, 360.0 * s);
        // 选区很小（比如只框一个按钮）时塞不下说明行：先保住数字，再把两行说明让掉
        let wide_enough = avail_h >= d + 30.0 * s + sub_h;
        if !wide_enough {
            // 不许用 clamp：min > max 会 panic，而且小到 60px 的选区本来也放不下圆盘
            d = d.min((avail_h - 26.0 * s).max(24.0 * s));
        }
        let text_w = design::measure(c, &line2, sub_small, 400)
            .max(design::measure(c, "即将开始录制", fs, 600));
        let card_w = (d + 96.0 * s)
            .max(if wide_enough { text_w + 56.0 * s } else { 0.0 })
            .min((w - 24.0 * s).max(24.0 * s));
        let card_h = if wide_enough {
            d + 30.0 * s + sub_h
        } else {
            d + 26.0 * s
        };
        let card_h = card_h.min(avail_h);
        let cx = w / 2.0;
        let card_y = (h - card_h) / 2.0;
        let card_x = cx - card_w / 2.0;
        c.fill_round(card_x, card_y, card_w, card_h, 22.0 * s, 0xEE101010);
        c.stroke_round(
            card_x + 0.5,
            card_y + 0.5,
            card_w - 1.0,
            card_h - 1.0,
            22.0 * s,
            1.0,
            0x26FFFFFF,
        );

        // 圆盘中心在卡片上部，下面留给两行说明
        let cy = card_y + 15.0 * s + d / 2.0;
        let r = d / 2.0;
        c.fill_ellipse(cx - r, cy - r, d, d, 0x14FFFFFF);

        // 环形进度：1 秒走完一圈。折线近似，避免额外画弧 API。
        let frac = 1.0 - (self.shown.elapsed().as_millis() as f32 / 1000.0).min(1.0);
        let ring_r = r - 5.0 * s;
        c.stroke_ellipse(
            cx - ring_r,
            cy - ring_r,
            ring_r * 2.0,
            ring_r * 2.0,
            3.0 * s,
            0x33FFFFFF,
        );
        let segs = ((ARC_SEGS as f32) * frac).round().max(0.0) as usize;
        if segs > 1 {
            let mut pts = Vec::with_capacity(segs + 1);
            for i in 0..=segs {
                let a = -std::f32::consts::FRAC_PI_2
                    + std::f32::consts::TAU * (frac * i as f32 / segs as f32);
                pts.push((cx + ring_r * a.cos(), cy + ring_r * a.sin()));
            }
            c.polyline(&pts, 4.0 * s, 0xFFE24B4A);
        }

        // 数字本体：占圆盘的大半，粗体
        let size = (d * 0.66).max(56.0 * s);
        design::text(
            c,
            &left.to_string(),
            cx - r,
            cy - size * 0.72,
            d,
            size * 1.44,
            size,
            0xFFFFFFFF,
            zx_ui::TextAlign::Center,
            zx_ui::VAlign::Center,
            700,
        );

        // 说明两行（都在卡片里，不会再被下层界面干扰）。放不下的极小区块干脆不画。
        if wide_enough {
            let sub_y = cy + r + 12.0 * s;
            design::text(
                c,
                "即将开始录制",
                card_x,
                sub_y,
                card_w,
                fs * 1.7,
                fs,
                0xF2FFFFFF,
                zx_ui::TextAlign::Center,
                zx_ui::VAlign::Center,
                600,
            );
            design::text(
                c,
                &line2,
                card_x,
                sub_y + fs * 1.7,
                card_w,
                sub_small * 1.7,
                sub_small,
                0xB3FFFFFF,
                zx_ui::TextAlign::Center,
                zx_ui::VAlign::Center,
                400,
            );
        }

        // 左上角角标：录的是多大的区域（确认"位置对不对"最直接的依据）
        let badge = format!("录制区域  {} × {}", self.sel_w, self.sel_h);
        let bw = design::measure(c, &badge, 11.5 * s, 500) + 20.0 * s;
        let bh = 24.0 * s;
        let bx = 8.0 * s;
        let by = 8.0 * s;
        c.fill_round(bx, by, bw, bh, 7.0 * s, 0xCC141414);
        design::text(
            c,
            &badge,
            bx,
            by,
            bw,
            bh,
            11.5 * s,
            0xFFE8E8E6,
            zx_ui::TextAlign::Center,
            zx_ui::VAlign::Center,
            500,
        );
        // present 的坐标是"屏幕绝对坐标"：UpdateLayeredWindow 按它定位，
        // 必须拿窗口自己的位置，不能传 0,0。
        let mut rc = windows::Win32::Foundation::RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rc);
        }
        self.canvas.present(self.hwnd, rc.left, rc.top);
    }
}

impl Drop for Countdown {
    fn drop(&mut self) {
        // 用户直接按热键结束、或者控制条被关掉时，倒计时窗不能留在屏幕上
        self.close();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    zx_ui::guard_proc!(DefWindowProcW(hwnd, msg, w, l), { wndproc_inner(hwnd, msg, w, l) })
}

unsafe fn wndproc_inner(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            // 分层窗口的内容全由 UpdateLayeredWindow 决定，这里只是把绘制区认掉
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}
