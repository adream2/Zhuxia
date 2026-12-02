//! 预览浮窗：一个顶层窗口 + 按需渲染工作线程。
//!
//! 交互对齐 QuickLook：
//! - 空格开关，Esc 关，`←→↑↓` 同目录切换，Enter 用默认程序打开；
//! - 滚轮：图片缩放 / 文本与列表滚动 / PDF 翻页 / 媒体调音量；
//! - 拖动图片平移，双击回到适配，F11 全屏；
//! - Ctrl+C 复制路径，Ctrl+E 在资源管理器里定位，M 静音，Shift+←→ 快进退。
//!
//! 线程模型（v1 卡死事故的教训，别改）：
//! - **窗口线程**：建窗、收消息、GDI+ 上屏。**不做任何可能阻塞的事**——
//!   选区 COM、解码、媒体建项、ShellExecute 全在工作线程，结果用 PostMessage 投回；
//! - **渲染工作线程**：每代一个，解码完用 `WM_QL_CONTENT` 投回，代次不符直接丢弃；
//! - 单例状态用裸指针 + 单线程纪律，**不用 Mutex**：同步派发（WM_PAINT/TIMER）
//!   会重入消息处理器，非重入锁二次加锁就是窗口线程永久死锁。
//!
//! 窗口是**非分层**窗口（`WM_PAINT` 里 `Canvas::blit`）：视频交给 EVR 画进
//! 子窗口，分层窗口做不到。不抢焦点（`WS_EX_NOACTIVATE`），Explorer 的选区保持原样。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::sync::Arc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetDC, GetMonitorInfoW, InvalidateRect, MonitorFromWindow, ReleaseDC,
    ScreenToClient, UpdateWindow, PAINTSTRUCT, MONITOR_DEFAULTTONEAREST, MONITORINFO,
};
use windows::Win32::System::Com::CoInitializeEx;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use zx_ui::{Canvas, TextAlign, VAlign};

use crate::render::{self, Content};
use crate::selection;
use crate::{
    WM_QL_ABORT, WM_QL_ACTION, WM_QL_CLOSE, WM_QL_CONTENT, WM_QL_KEY, WM_QL_MEDIA, WM_QL_NAV,
    WM_QL_OPEN, WM_QL_OPENED, WM_QL_RESIZE,
};

/// 工作线程投回的「打开结果」：选中项文件表 + 首个文件的预览内容。
struct OpenResult {
    files: Vec<PathBuf>,
    idx: usize,
    content: Content,
}

const CLASS: &str = "ZhuxiaQuickLook";

/// 顶部标题栏高度（逻辑像素）：文件名 + 窗口按钮。
const TITLE_H: f32 = 40.0;
/// 底部信息条高度（逻辑像素）：提示文字 / 播放控件。
const HEADER_H: f32 = 34.0;
/// 信息卡 / 文本卡的默认窗口尺寸（逻辑像素）。
const DEFAULT_W: f32 = 720.0;
const DEFAULT_H: f32 = 580.0;
/// 圆角半径（物理像素在 set_round_region 里按 DPI 传）。
const RADIUS: i32 = 12;
/// 预览图最长边：超过就先缩，避免每帧缩放原图（4000×3000 单帧要 ~80ms）。
const MAX_SIDE: i32 = 1920;

// ---------- 主题（深色预览底） ----------
const BG: u32 = 0xFFF4F4F6;
const TEXT_MAIN: u32 = 0xFF1D1D1F;
const TEXT_DIM: u32 = 0xFF6E6E73;
const TEXT_ACCENT: u32 = 0xFF0071E3;
/// 浅色底上的分隔线/轨道：深色低透明度。
const HAIRLINE: u32 = 0x1F000000;
const TRACK_BG: u32 = 0x33000000;
const TRACK_FG: u32 = 0xFF0071E3;

// ---------- 跨线程共享状态 ----------

static QL_HWND: AtomicIsize = AtomicIsize::new(0);
static OPEN: AtomicBool = AtomicBool::new(false);
/// 打开预览时的资源管理器窗口：前台离开它就自动收起。
static EXPLORER: AtomicIsize = AtomicIsize::new(0);
/// 渲染代次：每次换文件 +1；投回的旧代次内容直接丢弃。
static GEN: AtomicUsize = AtomicUsize::new(0);
/// 打开预览的起始时刻（毫秒），用来量「按空格到出图」的真实耗时。
static OPEN_AT: AtomicUsize = AtomicUsize::new(0);
/// 最近一次打开的分段耗时（毫秒）：选中 / 目录 / 读文件，最后合成一行日志。
static T_SEL: AtomicUsize = AtomicUsize::new(0);
static T_DIR: AtomicUsize = AtomicUsize::new(0);
static T_LOAD: AtomicUsize = AtomicUsize::new(0);
static N_DIR: AtomicUsize = AtomicUsize::new(0);

pub fn ql_open() -> bool {
    OPEN.load(Ordering::SeqCst)
}

/// 前台是不是「预览窗自己」或「打开它时那个 Explorer」。
/// 钩子靠这个判断：用户切到别的程序后，按键一律放行。
/// 前台是不是「预览窗自己」或**任意**一个资源管理器 / 桌面 / 文件对话框。
///
/// 早先这里只认「打开时那一个」Explorer，导致用户在另一个资源管理器里按空格
/// 钩子直接放行，预览窗继续挂着上一个窗口的内容。
pub fn foreground_ours() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return false;
    }
    if let Some(h) = ql_hwnd() {
        if fg == h {
            return true;
        }
    }
    crate::hook::is_file_host(fg)
}

/// 当前预览关联的资源管理器窗口句柄。
pub fn current_explorer() -> isize {
    EXPLORER.load(Ordering::SeqCst)
}

pub fn ql_hwnd() -> Option<HWND> {
    let h = QL_HWND.load(Ordering::SeqCst);
    if h == 0 {
        None
    } else {
        Some(HWND(h as *mut core::ffi::c_void))
    }
}

pub fn post_open(explorer: HWND) {
    if let Some(h) = ql_hwnd() {
        unsafe {
            let _ = PostMessageW(h, WM_QL_OPEN, WPARAM(explorer.0 as usize), LPARAM(0));
        }
    }
}

pub fn post_close() {
    if let Some(h) = ql_hwnd() {
        unsafe {
            let _ = PostMessageW(h, WM_QL_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn post_nav(delta: i32) {
    if let Some(h) = ql_hwnd() {
        unsafe {
            let _ = PostMessageW(h, WM_QL_NAV, WPARAM(0), LPARAM(delta as isize));
        }
    }
}

pub fn post(msg: u32, w: WPARAM, l: LPARAM) {
    if let Some(h) = ql_hwnd() {
        unsafe {
            let _ = PostMessageW(h, msg, w, l);
        }
    }
}

// ---------- 窗口线程 ----------

struct PreviewWin {
    hwnd: HWND,
    /// 视频子窗口（EVR 画在这里，父窗口画标题栏与控制条）。
    video: HWND,
    dpi: u32,
    canvas: Option<Canvas>,
    files: Vec<PathBuf>,
    idx: usize,
    content: Option<Content>,
    /// 当前图片 / PDF 页的 GpImage（窗口线程持有，换内容时释放）。
    gp_img: usize,
    /// WebP 转 BGRA 的像素缓冲：GpBitmap 直接引用这块内存，必须同生命周期。
    img_buf: Vec<u8>,
    /// 当前 GpImage 的实际像素尺寸（大图已预缩，和 Content 里的原始尺寸不同）。
    img_w: i32,
    img_h: i32,
    media: Option<Arc<crate::media::Player>>,
    video_active: bool,
    /// 预览窗内容区最大宽高（逻辑像素）。
    max_w: i32,
    max_h: i32,
    /// 整窗背景缓存：抓屏模糊 + 浅色蒙层。尺寸变化时由 render 拉伸复用，
    /// 只有窗口位置真的挪了才重抓（模糊底图肉眼分不出拉伸与原尺寸）。
    bg: Option<Canvas>,
    /// 当前文件的字节数（切内容时算一次，底栏信息用）。
    file_size: u64,
    /// 视频真实像素尺寸（Shell 属性，不是 EVR 的理想尺寸）。
    video_dims: Option<(u32, u32)>,
    /// 系统预览处理器（Office/WPS 等）：自己画在 ph_wnd 里，我们只负责摆位。
    ph: Option<crate::preview_handler::Handler>,
    /// 缩略图任务是否在跑。
    thumb_pending: bool,
    /// 文本选区：(锚点, 焦点)，坐标是 (行号, 字符列)。文本预览是自绘的，
    /// 没有原生控件，所以选区得自己记、自己画。
    sel: Option<((usize, usize), (usize, usize))>,
    /// 是否正在拖选（按下后到松开之间）。
    sel_drag: bool,
    /// 字符步进（px）。绘制时算一次存下来——命中测试要用，而绘制期间 canvas 被借用走了。
    text_adv: f32,
    ph_wnd: HWND,
    /// 用户手动拖出来的尺寸（物理像素）。有值时不再按内容自动摆窗，
    /// 双击标题栏可以清掉它、回到自适应。
    user_size: Option<(i32, i32)>,
    /// 钉住：不因前台切换自动收起。
    pinned: bool,
    /// 鼠标悬停的按钮：0 无、1 钉住、2 关闭。
    hover: u8,
    /// 拖动标题栏：屏幕坐标 + 窗口原始位置。
    win_drag: Option<(POINT, i32, i32)>,

    // ---- 视图状态 ----
    /// 1.0 = 适配窗口；图片/PDF 用。
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    /// 文本/压缩包/文件夹的滚动像素。
    scroll: f32,
    /// PDF 当前页（0 基）与总页数。
    pdf_page: u32,
    pdf_total: u32,
    /// 拖动平移的起点（鼠标客户区坐标 + 当时 pan）。
    drag: Option<(POINT, f32, f32)>,
    fullscreen: bool,
    /// 全屏前的窗口矩形。
    restore: Option<(i32, i32, i32, i32)>,

    // ---- 媒体 ----
    media_pos: f64,
    media_dur: f64,
    volume: f64,
    muted: bool,
}

pub fn start() {
    if QL_HWND.load(Ordering::SeqCst) != 0 {
        return;
    }

    // 窗口线程要 STA：系统预览处理器（IPreviewHandler）是套间对象。
    // 早前只有工作线程初始化了 COM，导致这里的 CoCreateInstance 静默失败。
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }

    // 窗口建在**调用线程**（宿主主线程）上：主线程随后进入 run_loop，
    // 消息自然派发到这里。早前在子线程建窗，某些机器上 CreateWindowExW
    // 会静默返回 NULL（无错误码），排查成本极高；主线程建窗也能顺带避开
    // 「子线程窗口类原子」这一类宿主环境差异。
    let settings = zx_core::cfg::cfg().quicklook();
    unsafe {
        zx_ui::window::register_class(CLASS, wnd_proc, Some(light_brush()));
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cls_w = zx_core::win::wide(CLASS);
        let title_w = zx_core::win::wide("驻匣 · 快速预览");
        let mut made: Option<HWND> = None;
        for attempt in 0..3 {
            let r = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                windows::core::PCWSTR(cls_w.as_ptr()),
                windows::core::PCWSTR(title_w.as_ptr()),
                WS_POPUP | WS_THICKFRAME,
                0,
                0,
                100,
                100,
                None,
                None,
                hinst,
                None,
            );
            match r {
                Ok(h) if !h.is_invalid() => {
                    made = Some(h);
                    break;
                }
                other => {
                    zx_core::log::warn(format!(
                        "快速预览：第 {} 次建窗失败 {other:?} err={:?}",
                        attempt + 1,
                        windows::Win32::Foundation::GetLastError()
                    ));
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
            }
        }
        let Some(hwnd) = made else {
            zx_core::log::warn("快速预览：窗口创建失败（已重试 3 次）");
            return;
        };

        let video = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::w!("STATIC"),
            windows::core::PCWSTR::null(),
            WS_CHILD,
            0,
            0,
            1,
            1,
            hwnd,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();

        let ph_wnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::w!("STATIC"),
            windows::core::PCWSTR::null(),
            WS_CHILD,
            0,
            0,
            1,
            1,
            hwnd,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();

        let win = Box::into_raw(Box::new(PreviewWin {
            hwnd,
            video,
            dpi: zx_ui::window::dpi_of(hwnd),
            canvas: None,
            files: Vec::new(),
            idx: 0,
            content: None,
            gp_img: 0,
            img_buf: Vec::new(),
            img_w: 0,
            img_h: 0,
            media: None,
            video_active: false,
            max_w: settings.max_width,
            max_h: settings.max_height,
            bg: None,
            file_size: 0,
            video_dims: None,
            ph: None,
            thumb_pending: false,
            sel: None,
            sel_drag: false,
            text_adv: 7.8,
            ph_wnd,
            user_size: None,
            pinned: false,
            hover: 0,
            win_drag: None,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            scroll: 0.0,
            pdf_page: 0,
            pdf_total: 0,
            drag: None,
            fullscreen: false,
            restore: None,
            media_pos: 0.0,
            media_dur: 0.0,
            volume: 1.0,
            muted: false,
        }));
        WIN_PTR.store(win as usize, Ordering::SeqCst);
        QL_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        zx_core::log::info("快速预览：窗口已就绪（主线程创建）");
    }
}

/// 单例窗口指针。**不用 Mutex**：所有消息处理器都在窗口线程，同步派发会重入；
/// 裸指针 + 单线程纪律，重入也只会看到一致的半更新状态，不会死锁。
static WIN_PTR: AtomicUsize = AtomicUsize::new(0);

fn with_win<R>(f: impl FnOnce(&mut PreviewWin) -> R) -> Option<R> {
    let p = WIN_PTR.load(Ordering::SeqCst);
    if p == 0 {
        return None;
    }
    Some(f(unsafe { &mut *(p as *mut PreviewWin) }))
}

unsafe fn light_brush() -> windows::Win32::Graphics::Gdi::HBRUSH {
    windows::Win32::Graphics::Gdi::CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00F6F4F4))
}

const TIMER_FG: usize = 1;
/// windows crate 没导出这个常量（属于 TrackMouseEvent 的回调消息）。
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_MEDIA: usize = 2;

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    zx_ui::guard_proc!(DefWindowProcW(hwnd, msg, w, l), { wnd_proc_inner(hwnd, msg, w, l) })
}

unsafe fn wnd_proc_inner(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        // 去非客户区：加了 WS_THICKFRAME 才有 sizing loop，但不要它的边框，
        // 客户区必须铺满整个窗口矩形（圆角交给 DWM）。
        WM_NCCALCSIZE if w.0 != 0 => LRESULT(0),
        // 边缘 7px 命中给系统 → 系统自动换光标并进入 sizing loop。
        WM_NCHITTEST => {
            let fullscreen = with_win(|w| w.fullscreen).unwrap_or(false);
            if fullscreen {
                return LRESULT(HTCLIENT as isize);
            }
            let mut pt = POINT {
                x: (l.0 & 0xFFFF) as i16 as i32,
                y: ((l.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let mut r = RECT::default();
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
                let _ = GetClientRect(hwnd, &mut r);
            }
            let edge = (7.0 * with_win(|w| w.scale()).unwrap_or(1.0)) as i32;
            let (lft, rgt) = (pt.x <= edge, pt.x >= r.right - edge);
            let (top, bot) = (pt.y <= edge, pt.y >= r.bottom - edge);
            let hit = match (lft, rgt, top, bot) {
                (true, _, true, _) => HTTOPLEFT,
                (_, true, true, _) => HTTOPRIGHT,
                (true, _, _, true) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, _, _, _) => HTLEFT,
                (_, true, _, _) => HTRIGHT,
                (_, _, true, _) => HTTOP,
                (_, _, _, true) => HTBOTTOM,
                _ => HTCLIENT,
            };
            LRESULT(hit as isize)
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(l.0 as *mut MINMAXINFO);
            let s = with_win(|w| w.scale()).unwrap_or(1.0);
            mmi.ptMinTrackSize = POINT { x: (360.0 * s) as i32, y: (260.0 * s) as i32 };
            LRESULT(0)
        }
        // 用户拖着边框改尺寸：记住目标尺寸，之后切文件不再按内容重排。
        WM_SIZING => {
            let r = &*(l.0 as *const RECT);
            let size = (r.right - r.left, r.bottom - r.top);
            with_win(|win| win.user_size = Some(size));
            LRESULT(1)
        }
        WM_SIZE => {
            // 程序自己 SetWindowPos 时窗口往往还藏着，交给 show_window 处理，
            // 否则会提前 ShowWindow，前功尽弃（又闪）。
            if IsWindowVisible(hwnd).as_bool() {
                with_win(|win| win.on_resized());
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // 截图/录屏/打印工具走 PrintWindow 时把当前画布交出去（否则抓到一片背景色）
        WM_PRINTCLIENT => {
            with_win(|win| {
                if let Some(c) = &mut win.canvas {
                    c.blit(windows::Win32::Graphics::Gdi::HDC(w.0 as *mut core::ffi::c_void), 0, 0);
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            // 只 blit 已经画好的画布：绘制全部在 render() 里做，这里不做任何逻辑，
            // 避免重入时状态半更新（视频播放时子窗口自己画，父窗口不用管内容区）。
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            with_win(|win| {
                if let Some(c) = &mut win.canvas {
                    c.blit(hdc, 0, 0);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER if w.0 == TIMER_FG => {
            let still_ok = with_win(|win| {
                let cur = GetForegroundWindow();
                cur.0 as isize == EXPLORER.load(Ordering::SeqCst) || cur.0 == win.hwnd.0
            })
            .unwrap_or(false);
            // 前台切走了就收起（全屏 / 钉住时不收：用户可能在看图或故意留着）
            let keep = with_win(|w| w.fullscreen || w.pinned).unwrap_or(false);
            if ql_open() && !still_ok && !keep {
                with_win(|win| win.close());
            }
            LRESULT(0)
        }
        WM_TIMER if w.0 == TIMER_MEDIA => {
            with_win(|win| win.tick_media());
            LRESULT(0)
        }
        WM_QL_OPEN => {
            with_win(|win| win.on_open(HWND(w.0 as *mut core::ffi::c_void)));
            LRESULT(0)
        }
        WM_QL_CLOSE => {
            with_win(|win| win.close());
            LRESULT(0)
        }
        WM_QL_NAV => {
            with_win(|win| win.navigate(l.0 as i32));
            LRESULT(0)
        }
        WM_QL_CONTENT => {
            let gen = w.0;
            let ptr = l.0 as usize;
            if ptr != 0 {
                let content = *Box::from_raw(ptr as *mut Content);
                with_win(|win| win.on_content(gen, content));
            }
            LRESULT(0)
        }
        WM_QL_OPENED => {
            let gen = w.0;
            let ptr = l.0 as usize;
            if ptr != 0 {
                let result = *Box::from_raw(ptr as *mut OpenResult);
                with_win(|win| win.on_opened(gen, result));
            }
            LRESULT(0)
        }
        WM_QL_ABORT => {
            with_win(|win| win.close());
            LRESULT(0)
        }
        WM_QL_MEDIA => {
            let gen = w.0;
            let ptr = l.0 as usize;
            if ptr != 0 {
                let (is_video, p) = *Box::from_raw(ptr as *mut (bool, Arc<crate::media::Player>));
                with_win(|win| win.on_media_ready(gen, is_video, p));
            }
            LRESULT(0)
        }
        WM_QL_RESIZE => {
            let ptr = l.0 as usize;
            if ptr != 0 {
                let (vw, vh) = *Box::from_raw(ptr as *mut (i32, i32));
                with_win(|win| {
                    win.fit_window_to_video(vw, vh);
                    win.repaint();
                });
            }
            LRESULT(0)
        }
        WM_QL_ACTION if w.0 == 1 => {
            with_win(|win| win.open_current_with_default_app());
            LRESULT(0)
        }
        WM_QL_KEY => {
            with_win(|win| win.on_key(w.0 as u16, l.0 as u32));
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((w.0 >> 16) as i16) as i32;
            with_win(|win| win.on_wheel(delta));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (l.0 & 0xFFFF) as i16 as f32;
            let y = ((l.0 >> 16) & 0xFFFF) as i16 as f32;
            with_win(|win| win.on_lbutton_down(x, y));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (l.0 & 0xFFFF) as i16 as f32;
            let y = ((l.0 >> 16) & 0xFFFF) as i16 as f32;
            with_win(|win| win.on_mouse_move(x, y));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            with_win(|win| win.on_lbutton_up());
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = (
                (l.0 & 0xFFFF) as i16 as f32,
                ((l.0 >> 16) & 0xFFFF) as i16 as f32,
            );
            with_win(|win| win.on_double_click(x, y));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_win(|win| {
                if win.hover != 0 {
                    win.hover = 0;
                    win.repaint();
                }
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            with_win(|win| win.stop_media());
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

impl PreviewWin {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn content_h(&self) -> f32 {
        let s = self.scale();
        (self.canvas.as_ref().map(|c| c.h).unwrap_or(0) as f32 - (TITLE_H + HEADER_H) * s).max(1.0)
    }

    fn content_top(&self) -> f32 {
        TITLE_H * self.scale()
    }

    // ----- 开 / 关 / 切换 -----

    /// 打开预览。窗口线程这里不做任何可能阻塞的事（见模块头）。
    fn on_open(&mut self, explorer: HWND) {
        EXPLORER.store(explorer.0 as isize, Ordering::SeqCst);
        OPEN.store(true, Ordering::SeqCst);
        OPEN_AT.store(now_ms(), Ordering::SeqCst);
        self.reset_view();
        self.files.clear();
        let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        // 700ms 是给真实用户的「切走就收」；联调/截图时可用环境变量放慢，
        // 否则后台投消息的测试脚本根本抢不到一帧。
        let fg_ms = std::env::var("ZHUXIA_QL_AUTOCLOSE_MS")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(700);
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_FG, fg_ms, None);
        }
        // 这里**不摆窗也不显示**：先按默认尺寸亮出来，等首帧到了再改成实际尺寸，
        // 就是用户看到的那两下跳。等工作线程把尺寸算出来，一次摆到位、一次上屏。
        self.content = Some(Content::Busy { label: "读取选中项…".into() });

        let explorer_id = explorer.0 as isize;
        std::thread::Builder::new()
            .name("zx-ql-open".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
                let t0 = std::time::Instant::now();
                let paths = selection::selected_in(HWND(explorer_id as *mut core::ffi::c_void));
                let t_sel = t0.elapsed().as_millis();
                T_SEL.store(t_sel as usize, Ordering::SeqCst);
                let Some(path) = paths.into_iter().next() else {
                    // 什么都没选中：静默收起（空格在 Explorer 里只是选中当前项）
                    post(WM_QL_ABORT, WPARAM(0), LPARAM(0));
                    return;
                };
                let t1 = std::time::Instant::now();
                let (files, idx) = selection::siblings_of(&path);
                let t_dir = t1.elapsed().as_millis();
                T_DIR.store(t_dir as usize, Ordering::SeqCst);
                N_DIR.store(files.len(), Ordering::SeqCst);
                let t2 = std::time::Instant::now();
                let content = render::load(&files[idx]);
                let t_load = t2.elapsed().as_millis();
                T_LOAD.store(t_load as usize, Ordering::SeqCst);
                let payload = Box::into_raw(Box::new(OpenResult { files, idx, content }));
                if let Some(h) = ql_hwnd() {
                    let _ = PostMessageW(h, WM_QL_OPENED, WPARAM(gen), LPARAM(payload as isize));
                }
            })
            .ok();
    }

    fn on_opened(&mut self, gen: usize, result: OpenResult) {
        if gen != GEN.load(Ordering::SeqCst) || !ql_open() {
            return;
        }
        self.files = result.files;
        self.idx = result.idx;
        self.set_content(result.content);
        self.repaint();
        let started = OPEN_AT.load(Ordering::SeqCst);
        if started > 0 {
            zx_core::log::info(format!(
                "快速预览：首帧 {} ms（选中 {} / 目录 {} ms / {} 项 / 读文件 {} ms）",
                now_ms().saturating_sub(started),
                T_SEL.load(Ordering::SeqCst),
                T_DIR.load(Ordering::SeqCst),
                N_DIR.load(Ordering::SeqCst),
                T_LOAD.load(Ordering::SeqCst),
            ));
        }
    }

    fn navigate(&mut self, delta: i32) {
        // 只有一个文件时左右键/箭头按钮不该"原地重载"（会白闪一次）
        if self.files.len() < 2 || !ql_open() {
            return;
        }
        let n = self.files.len() as i32;
        self.idx = ((self.idx as i32) + delta).rem_euclid(n) as usize;
        self.reset_view();
        let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        self.set_content(Content::Busy { label: "加载中…".into() });
        self.repaint();

        let Some(path) = self.files.get(self.idx).cloned() else { return };
        std::thread::Builder::new()
            .name("zx-ql-render".into())
            .spawn(move || {
                let content = render::load(&path);
                if let Some(h) = ql_hwnd() {
                    unsafe {
                        let _ = PostMessageW(
                            h,
                            WM_QL_CONTENT,
                            WPARAM(gen),
                            LPARAM(Box::into_raw(Box::new(content)) as isize),
                        );
                    }
                }
            })
            .ok();
    }

    /// PDF 换页（工作线程渲染，占位先上屏）。
    fn goto_page(&mut self, page: i32) {
        // 内置多页（Office）：页图都在内存里，切页不重解析
        if let Some(Content::Pages { pages, index, .. }) = &self.content {
            if pages.is_empty() {
                return;
            }
            let target = page.clamp(0, pages.len() as i32 - 1) as usize;
            if target == *index {
                return;
            }
            let Some(p) = pages.get(target) else { return };
            let (w, h, png) = (p.w, p.h, p.png.clone()); // Arc clone，不拷贝像素
            // 先解码再改 index：解码失败要留在原页，不能切到一个空白的页
            self.release_gp_img();
            let bmp = decode_gp_from_bytes(&png);
            if bmp == 0 {
                zx_core::log::warn("快速预览：页面解码失败，保持原页");
                return;
            }
            self.gp_img = bmp;
            self.img_w = w as i32;
            self.img_h = h as i32;
            if let Some(Content::Pages { index, .. }) = &mut self.content {
                *index = target;
            }
            self.pdf_page = target as u32;
            self.pdf_total = if let Some(Content::Pages { pages, .. }) = &self.content {
                pages.len() as u32
            } else {
                0
            };
            self.repaint();
            return;
        }
        if self.pdf_total == 0 {
            return;
        }
        let target = page.clamp(0, self.pdf_total as i32 - 1) as u32;
        if target == self.pdf_page {
            return;
        }
        let Some(path) = self.files.get(self.idx).cloned() else { return };
        let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        self.pdf_page = target;
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.set_content(Content::Busy { label: format!("第 {} 页加载中…", target + 1) });
        self.repaint();
        std::thread::Builder::new()
            .name("zx-ql-pdf".into())
            .spawn(move || {
                let content = render::load_pdf_page(&path, target);
                if let Some(h) = ql_hwnd() {
                    unsafe {
                        let _ = PostMessageW(
                            h,
                            WM_QL_CONTENT,
                            WPARAM(gen),
                            LPARAM(Box::into_raw(Box::new(content)) as isize),
                        );
                    }
                }
            })
            .ok();
    }

    fn close(&mut self) {
        if !ql_open() {
            return;
        }
        OPEN.store(false, Ordering::SeqCst);
        self.stop_media();
        self.release_gp_img();
        self.content = None;
        self.files.clear();
        self.fullscreen = false;
        self.restore = None;
        self.hover = 0;
        self.win_drag = None;
        self.bg = None;
        // 钉住是「本次预览」的临时状态：不清掉的话，关过一次之后自动收起永远失效
        self.pinned = false;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_FG);
            let _ = KillTimer(self.hwnd, TIMER_MEDIA);
            self.stop_ph();
            // 直接藏：关窗不需要重抓背景，别为 DwmFlush 多等 34ms
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.scroll = 0.0;
        self.pdf_page = 0;
        self.pdf_total = 0;
        self.drag = None;
        self.media_pos = 0.0;
        self.media_dur = 0.0;
        self.stop_media();
    }

    /// 换内容：定窗、解编码图、起媒体，然后重画。
    fn set_content(&mut self, content: Content) {
        self.file_size = self
            .files
            .get(self.idx)
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0);
        self.stop_media();
        self.stop_ph();
        self.thumb_pending = false;
        self.sel = None;
        if self.sel_drag {
            // 拖选途中换了内容：必须还给系统，否则鼠标一直被我们捕获
            self.sel_drag = false;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.release_gp_img();
        self.video_active = false;
        self.video_dims = None;

        if let Content::Media { is_video } = content {
            if is_video {
                self.video_dims =
                    self.files.get(self.idx).and_then(|p| crate::props::video_size(p));
            }
            self.show_window(DEFAULT_W, if is_video { DEFAULT_H } else { 280.0 });
            self.start_media(is_video);
            self.content = Some(content);
            return;
        }

        // 图片尺寸要等 GDI+ 解完才知道（编码格式的尺寸可能拿不到），这里先不摆窗，
        // 否则会先闪一下默认大小再跳到正确比例。
        if !matches!(content, Content::Image { .. }) {
            if let Some((aw, ah)) = content.aspect() {
                self.fit_window(aw, ah);
            } else {
                self.show_window(DEFAULT_W, DEFAULT_H);
            }
        }

        // 内置渲染不支持的 Office 老格式：与 QuickLook 一致，预览处理器优先，
        // 再试 Shell 缩略图（都是即时/百毫秒级），都不行就停在信息卡。
        if matches!(content, Content::Info(_))
            && self
                .files
                .get(self.idx)
                .map(|p| crate::render::is_system_previewable(p) || crate::render::ph_forced(p))
                .unwrap_or(false)
            && !self.start_ph() {
                self.spawn_thumb();
            }

        if let Content::Image { w, h, data } = &content {
            // 头部尺寸已知（绝大多数格式都能读到）：先按目标尺寸摆好窗，
            // 边显示「解码中」边解码，避免"先默认大小、再跳成正确比例"。
            let known = *w > 0 && *h > 0;
            if known {
                self.fit_window(*w as f32, *h as f32);
            }
            self.content = Some(Content::Busy { label: "解码图片…".into() });
            self.repaint_now();
            let (iw, ih) = self.make_image_gp(data, *w, *h);
            self.img_w = iw;
            self.img_h = ih;
            if self.gp_img == 0 || iw <= 0 || ih <= 0 {
                self.content = Some(crate::info::of_path(
                    self.files.get(self.idx).map(|p| p.as_path()).unwrap_or(std::path::Path::new("")),
                    "图片解码失败",
                ));
                return;
            }
            if !known || iw != *w as i32 || ih != *h as i32 {
                self.fit_window(iw as f32, ih as f32);
            }
        }
        if let Content::Page { bytes, page, total, .. } = &content {
            self.gp_img = decode_gp_from_bytes(bytes);
            if self.gp_img == 0 {
                self.content = Some(crate::info::of_path(
                    self.files.get(self.idx).map(|p| p.as_path()).unwrap_or(std::path::Path::new("")),
                    "页面解码失败",
                ));
                return;
            }
            self.pdf_page = *page;
            self.pdf_total = *total;
        }
        if let Content::Pages { pages, index, .. } = &content {
            if let Some(p) = pages.get(*index) {
                self.fit_window(p.w as f32, p.h as f32);
                self.zoom = 1.0;
                self.pan_x = 0.0;
                self.pan_y = 0.0;
                // 页面存的是 PNG，这里才解码成位图（一页约 200 KB → 3.5 MB，用完只留位图）
                self.gp_img = decode_gp_from_bytes(&p.png);
                let (iw, ih) = if self.gp_img != 0 {
                    (p.w as i32, p.h as i32)
                } else {
                    (0, 0)
                };
                self.img_w = iw;
                self.img_h = ih;
                if iw <= 0 || ih <= 0 {
                    self.content = Some(crate::info::of_path(
                        self.files.get(self.idx).map(|p| p.as_path()).unwrap_or(std::path::Path::new("")),
                        "页面解码失败",
                    ));
                    return;
                }
                self.pdf_page = *index as u32;
                self.pdf_total = pages.len() as u32;
            }
        }
        self.content = Some(content);

        // 文本预览：把字符步进算好（命中测试要用，绘制期间 canvas 被借用走）
        if matches!(self.content, Some(Content::Text { .. })) {
            let s = self.scale();
            self.text_adv = match self.canvas.as_mut() {
                Some(c) => (c.measure_named("MMMMMMMMMM", 13.0 * s, "Consolas", 400) / 10.0).max(1.0),
                None => 7.8 * s,
            };
        }
    }

    fn on_content(&mut self, gen: usize, content: Content) {
        if gen != GEN.load(Ordering::SeqCst) || !ql_open() {
            return;
        }
        self.thumb_pending = false;
        let t0 = std::time::Instant::now();
        let kind = content_kind(&content);
        self.set_content(content);
        self.repaint();
        zx_core::log::info(format!(
            "快速预览：内容就绪 {} ms（{kind}）",
            t0.elapsed().as_micros() as f64 / 1000.0
        ));
    }

    // ----- 输入 -----

    fn on_key(&mut self, vk: u16, mods: u32) {
        let ctrl = mods & 1 != 0;
        let shift = mods & 2 != 0;
        match vk {
            0x1B => {
                // Esc：全屏先退全屏
                if self.fullscreen {
                    self.toggle_fullscreen();
                } else {
                    self.close();
                }
            }
            0x7A => self.toggle_fullscreen(),               // F11
            0x21 => self.on_page_key(-1),                   // PgUp
            0x22 => self.on_page_key(1),                    // PgDn
            0x24 => self.goto_page(0),                      // Home
            0x23 => self.goto_page(self.pdf_total as i32 - 1), // End
            0x43 if ctrl => {
                // 有选区就复制选区，没有才是复制路径
                match self.selected_text() {
                    Some(text) => self.copy_text(text),
                    None => self.copy_path(),
                }
            }
            0x41 if ctrl => self.select_all(),              // Ctrl+A
            0x45 if ctrl => self.reveal_in_explorer(),      // Ctrl+E
            0x4D => self.toggle_mute(),                     // M
            0x25 if shift => self.seek(-5.0),
            0x27 if shift => self.seek(5.0),
            _ => {}
        }
    }

    /// 后台取 Shell 缩略图。成功就把内容换成位图，失败保持信息卡（不回帖子，避免闪一下）。
    fn spawn_thumb(&mut self) {
        if self.thumb_pending {
            return;
        }
        let Some(path) = self.files.get(self.idx).cloned() else {
            return;
        };
        self.thumb_pending = true;

        let gen = GEN.load(Ordering::SeqCst);
        std::thread::Builder::new()
            .name("zx-ql-thumb".into())
            .spawn(move || {
                let Some(content) = crate::thumbnail::of(&path) else {
                    return;
                };
                if let Some(h) = ql_hwnd() {
                    unsafe {
                        let _ = PostMessageW(
                            h,
                            WM_QL_CONTENT,
                            WPARAM(gen),
                            LPARAM(Box::into_raw(Box::new(content)) as isize),
                        );
                    }
                }
            })
            .ok();
    }

    fn on_page_key(&mut self, dir: i32) {
        if matches!(self.content, Some(Content::Page { .. }) | Some(Content::Pages { .. })) {
            self.goto_page(self.pdf_page as i32 + dir);
        } else if matches!(
            self.content,
            Some(Content::Text { .. }) | Some(Content::Archive { .. }) | Some(Content::Folder { .. })
        ) {
            let page = self.content_h() * 0.9;
            self.scroll_by(-dir as f32 * page);
        }
    }

    fn on_wheel(&mut self, delta: i32) {
        let notches = delta as f32 / 120.0;
        if matches!(
            self.content,
            Some(Content::Image { .. }) | Some(Content::Page { .. }) | Some(Content::Pages { .. })
        ) {
            self.zoom_at_cursor((1.12f32).powf(notches));
        } else if matches!(
            self.content,
            Some(Content::Text { .. }) | Some(Content::Archive { .. }) | Some(Content::Folder { .. })
        ) {
            let step = TEXT_LINE_H * self.scale() * 3.0;
            self.scroll_by(-notches * step);
        } else if matches!(self.content, Some(Content::Media { .. })) {
            if let Some(p) = self.media.as_ref() {
                let v = (p.volume() + notches as f64 * 0.08).clamp(0.0, 1.0);
                p.set_volume(v);
                self.volume = v;
                self.muted = false;
            }
            self.repaint();
        }
    }

    fn scroll_by(&mut self, dy: f32) {
        let max = self.max_scroll();
        self.scroll = (self.scroll + dy).clamp(0.0, max);
        self.repaint();
    }

    fn max_scroll(&self) -> f32 {
        let s = self.scale();
        let ch = self.content_h();
        let total = match &self.content {
            Some(Content::Text { lines, .. }) => lines.len() as f32 * 21.0 * s,
            Some(Content::Archive { entries, .. }) => (entries.len() as f32 + 1.0) * 25.0 * s,
            Some(Content::Folder { entries, .. }) => (entries.len() as f32 + 1.0) * 25.0 * s,
            _ => 0.0,
        };
        (total - ch).max(0.0)
    }

    fn zoom_at_cursor(&mut self, factor: f32) {
        let old = self.zoom;
        let new = (old * factor).clamp(0.05, 12.0);
        if (new - old).abs() < f32::EPSILON {
            return;
        }
        // 以光标为锚点缩放（光标下的像素保持不动）；拿不到光标就绕窗口中心。
        let s = self.scale();
        let (cw, ch_full) = self.canvas_size();
        let top = TITLE_H * s;
        let ch = ch_full - (TITLE_H + HEADER_H) * s;
        let (cx, cy) = (cw / 2.0, ch / 2.0);
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let mx = pt.x as f32;
        let my = pt.y as f32 - top;
        if !(0.0..cw).contains(&mx) || !(0.0..ch).contains(&my) {
            self.zoom = new;
            self.repaint();
            return;
        }
        let ratio = new / old;
        self.pan_x = (mx - cx) - ((mx - cx) - self.pan_x) * ratio;
        self.pan_y = (my - cy) - ((my - cy) - self.pan_y) * ratio;
        self.zoom = new;
        self.repaint();
    }

    fn on_lbutton_down(&mut self, x: f32, y: f32) {
        let s = self.scale();
        let cw = self.canvas.as_ref().map(|c| c.w as f32).unwrap_or(1.0);

        // 标题栏：先判按钮，再判拖动
        if y < TITLE_H * s {
            let btns = self.btn_rects(cw);
            for (i, r) in btns.iter().enumerate() {
                if hit(*r, x, y) {
                    match i {
                        0 => self.navigate(-1),
                        1 => self.navigate(1),
                        2 => self.toggle_fullscreen(),
                        3 => self.open_current_with_default_app(),
                        4 => self.toggle_pin(),
                        5 => self.close(),
                        _ => {}
                    }
                    return;
                }
            }
            let mut r = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut r);
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                self.win_drag = Some((pt, r.left, r.top));
                let _ = SetCapture(self.hwnd);
            }
            return;
        }

        // 底部条：播放控件
        if self.media.is_some() {
            let footer_top = self.canvas.as_ref().map(|c| c.h as f32).unwrap_or(0.0) - HEADER_H * s;
            if let Some((play_rect, track)) = self.media_bar_rects(cw, footer_top) {
                if hit(play_rect, x, y) {
                    if let Some(p) = self.media.as_ref() {
                        p.toggle_pause();
                    }
                    self.repaint();
                    return;
                }
                if hit(track, x, y) {
                    let frac = ((x - track.0) / track.2.max(1.0)) as f64;
                    if let Some(p) = self.media.as_ref() {
                        p.seek_fraction(frac);
                    }
                    self.media_pos = frac * self.media_dur;
                    self.repaint();
                    return;
                }
            }
            // 视频画面点一下就暂停/继续
            if self.video_active && y < self.content_h() + TITLE_H * s {
                if let Some(p) = self.media.as_ref() {
                    p.toggle_pause();
                }
                self.repaint();
                return;
            }
        }

        // 文本内容：按下开始选字（不再拖动平移，那是看图/看 PDF 的行为）
        if matches!(self.content, Some(Content::Text { .. })) {
            if let Some(p) = self.text_hit(x, y) {
                self.sel = Some((p, p));
                self.sel_drag = true;
                unsafe {
                    let _ = SetCapture(self.hwnd);
                }
                self.repaint();
                return;
            }
        }

        if matches!(
            self.content,
            Some(Content::Image { .. }) | Some(Content::Page { .. }) | Some(Content::Pages { .. })
        ) {
            self.drag = Some((POINT { x: x as i32, y: y as i32 }, self.pan_x, self.pan_y));
            unsafe {
                let _ = SetCapture(self.hwnd);
            }
        }
    }

    /// 文本预览里，屏幕坐标 → (行号, 字符列)。
    fn text_hit(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let Some(Content::Text { lines, .. }) = self.content.as_ref() else {
            return None;
        };
        if lines.is_empty() {
            return None;
        }
        let s = self.scale();
        let line_h = TEXT_LINE_H * s;
        let pad = TEXT_PAD * s;
        let top = self.content_top();

        // 行号 = 内容区里的第几行（-pad 是因为首行上面有内边距）
        let raw = (y - top - pad + self.scroll) / line_h;
        // 点在文本上方/下方时贴到首行/末行，拖选不会因为拖出边界而丢
        let line = (raw.floor().max(0.0) as usize).min(lines.len() - 1);
        let col = self.text_col_at(x, &lines[line]);
        Some((line, col))
    }

    /// 屏幕 x → 该行第几个字符。按「等宽 + 中文双宽」估：
    /// 与绘制完全一致的排版模型做不到（字体回退不透明），但对选字够用。
    fn text_col_at(&self, x: f32, line: &str) -> usize {
        let s = self.scale();
        let gutter = TEXT_GUTTER * s;
        let adv = self.text_adv();
        let px = (x - gutter).max(0.0);

        let mut acc = 0.0f32;
        for (i, ch) in line.chars().enumerate() {
            let w = char_cells(ch) * adv;
            if px < acc + w * 0.5 {
                return i;
            }
            acc += w;
        }
        line.chars().count()
    }

    /// 字符步进（由 `set_content` 按当前 DPI 预先算好）。
    fn text_adv(&self) -> f32 {
        self.text_adv
    }

    /// 选中的文本；没有选区或选区为空时返回 None。
    fn selected_text(&self) -> Option<String> {
        let Some(Content::Text { lines, .. }) = self.content.as_ref() else {
            return None;
        };
        let (a, b) = self.sel?;
        if a == b {
            return None;
        }

        let text = slice_lines(lines, a, b);
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        unsafe {
            use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
            let mut t = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut t);
        }
        let s = self.scale();
        if self.sel_drag {
            if let Some(p) = self.text_hit(x, y) {
                if let Some(sel) = self.sel.as_mut() {
                    sel.1 = p;
                }
                self.repaint();
            }
            return;
        }
        if let Some((start, wx, wy)) = self.win_drag {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            let nx = wx + (pt.x - start.x);
            let ny = wy + (pt.y - start.y);
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    nx,
                    ny,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            return;
        }
        if let Some((start, px, py)) = self.drag {
            self.pan_x = px + (x - start.x as f32);
            self.pan_y = py + (y - start.y as f32);
            self.repaint();
            return;
        }

        // 悬停反馈：按钮高亮 + 手型光标
        let cw = self.canvas.as_ref().map(|c| c.w as f32).unwrap_or(1.0);
        let btns = self.btn_rects(cw);
        let hover = btns
            .iter()
            .position(|r| hit(*r, x, y))
            .map(|i| i as u8 + 1)
            .unwrap_or(0);
        if hover != self.hover {
            self.hover = hover;
            self.repaint();
        }
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{LoadCursorW, SetCursor, IDC_HAND, IDC_SIZEALL};
            let draggable = matches!(
                self.content,
                Some(Content::Image { .. })
                    | Some(Content::Page { .. })
                    | Some(Content::Pages { .. })
            );
            let cur = if hover != 0 {
                LoadCursorW(None, IDC_HAND)
            } else if y < TITLE_H * s || draggable {
                LoadCursorW(None, IDC_SIZEALL)
            } else {
                LoadCursorW(None, IDC_ARROW)
            };
            let _ = cur.map(|c| SetCursor(c));
        }
    }

    fn on_lbutton_up(&mut self) {
        if self.sel_drag {
            self.sel_drag = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            return;
        }
        if self.drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        if self.win_drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            // 窗口移动后背景对不上，重抓一次（rebuild 内部会先把自己藏起来）
            let mut r = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut r);
            }
            self.bg = None;
            self.rebuild_background();
            let _ = r;
            self.repaint();
        }
    }

    fn on_double_click(&mut self, x: f32, y: f32) {
        let _ = x;
        // 双击标题栏：把「用户尺寸」丢掉，回到按内容自适应
        if y < TITLE_H * self.scale() && self.user_size.is_some() {
            self.user_size = None;
            // 有些格式（BMP 等）读头拿不到尺寸，退回解码后的实际像素尺寸。
            let dims = self
                .content
                .as_ref()
                .and_then(|c| c.aspect())
                .or_else(|| {
                    (self.img_w > 0 && self.img_h > 0)
                        .then_some((self.img_w as f32, self.img_h as f32))
                });
            if let Some((aw, ah)) = dims {
                self.fit_window(aw, ah);
            } else {
                self.show_window(DEFAULT_W, DEFAULT_H);
            }
            self.repaint();
            return;
        }
        if matches!(self.content, Some(Content::Image { .. }) | Some(Content::Page { .. })) {
            self.zoom = 1.0;
            self.pan_x = 0.0;
            self.pan_y = 0.0;
            self.repaint();
        }
    }

    fn toggle_fullscreen(&mut self) {
        let s = self.scale();
        if self.fullscreen {
            if let Some((x, y, w, h)) = self.restore.take() {
                unsafe {
                    self.hide_for_capture();
                    let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
                }
                self.resize_canvas();
                self.bg = None;
                self.rebuild_background();
                self.fullscreen = false;
                let _ = (w, h, s);
            }
        } else {
            let mut r = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut r);
            }
            self.restore = Some((r.left, r.top, r.right - r.left, r.bottom - r.top));
            let ex = HWND(EXPLORER.load(Ordering::SeqCst) as *mut core::ffi::c_void);
            let mon = unsafe { MonitorFromWindow(ex, MONITOR_DEFAULTTONEAREST) };
            let mut info =
                MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            unsafe {
                let _ = GetMonitorInfoW(mon, &mut info);
                let m = info.rcMonitor;
                self.hide_for_capture();
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    m.left,
                    m.top,
                    m.right - m.left,
                    m.bottom - m.top,
                    SWP_NOACTIVATE,
                );
            }
            self.resize_canvas();
            self.bg = None;
            self.rebuild_background();
            self.fullscreen = true;
            let _ = s;
        }
        self.repaint();
    }

    /// 复制任意文本（与复制路径一样走后台线程：剪贴板可能被别的进程占着）。
    fn copy_text(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        std::thread::Builder::new()
            .name("zx-ql-clip".into())
            .spawn(move || {
                for _ in 0..5 {
                    if set_clipboard_text(&text) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                zx_core::log::warn("快速预览：复制文本失败（剪贴板被占用）");
            })
            .ok();
    }

    /// Ctrl+A：选中全部文本。
    fn select_all(&mut self) {
        let Some(Content::Text { lines, .. }) = self.content.as_ref() else {
            return;
        };
        let last = lines.len().saturating_sub(1);
        let col = lines.get(last).map(|l| l.chars().count()).unwrap_or(0);
        self.sel = Some(((0, 0), (last, col)));
        self.repaint();
    }

    fn copy_path(&mut self) {
        let Some(path) = self.files.get(self.idx) else { return };
        let text = path.to_string_lossy().to_string();
        // 剪贴板可能被别的进程占着（OpenClipboard 失败），放工作线程重试，窗口线程不等
        std::thread::Builder::new()
            .name("zx-ql-clip".into())
            .spawn(move || {
                for _ in 0..5 {
                    if set_clipboard_text(&text) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                zx_core::log::warn("快速预览：复制路径失败（剪贴板被占用）");
            })
            .ok();
    }

    fn reveal_in_explorer(&mut self) {
        let Some(path) = self.files.get(self.idx).cloned() else { return };
        std::thread::Builder::new()
            .name("zx-ql-reveal".into())
            .spawn(move || unsafe {
                let arg: Vec<u16> = format!("/select,\"{}\"", path.to_string_lossy())
                    .encode_utf16()
                    .chain([0])
                    .collect();
                ShellExecuteW(
                    None,
                    windows::core::w!("open"),
                    windows::core::w!("explorer.exe"),
                    PCWSTR(arg.as_ptr()),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            })
            .ok();
    }

    fn toggle_mute(&mut self) {
        if let Some(p) = self.media.as_ref() {
            p.toggle_mute();
            self.muted = p.is_muted();
            self.repaint();
        }
    }

    fn seek(&mut self, delta: f64) {
        if let Some(p) = self.media.as_ref() {
            p.seek_by(delta);
            self.media_pos = p.position();
            self.repaint();
        }
    }

    // ----- 媒体 -----

    fn start_media(&mut self, is_video: bool) {
        let Some(path) = self.files.get(self.idx).cloned() else { return };
        let gen = GEN.load(Ordering::SeqCst);
        let hwnd_id = self.hwnd.0 as isize;
        self.video_active = is_video;
        let video = self.video;
        let video_id = video.0 as isize;
        if is_video {
            self.layout_video();
            unsafe {
                let _ = ShowWindow(video, SW_SHOWNA);
            }
        }
        zx_core::log::info(format!("快速预览：起媒体（视频={is_video}）{path:?}"));
        std::thread::Builder::new()
            .name("zx-ql-media".into())
            .spawn(move || {
                let host = if is_video {
                    HWND(video_id as *mut core::ffi::c_void)
                } else {
                    HWND(hwnd_id as *mut core::ffi::c_void)
                };
                match crate::media::Player::start(host, &path) {
                    Some(p) => {
                        let payload = Box::into_raw(Box::new((is_video, p)));
                        if let Some(h) = ql_hwnd() {
                            unsafe {
                                let _ = PostMessageW(
                                    h,
                                    WM_QL_MEDIA,
                                    WPARAM(gen),
                                    LPARAM(payload as isize),
                                );
                            }
                        }
                    }
                    None => {
                        zx_core::log::info("快速预览：MFPlay 起不来（缺解码器？），落信息卡");
                        let card = crate::info::of_path(&path, "无法播放（系统缺少对应解码器）");
                        if let Some(h) = ql_hwnd() {
                            unsafe {
                                let _ = PostMessageW(
                                    h,
                                    WM_QL_CONTENT,
                                    WPARAM(gen),
                                    LPARAM(Box::into_raw(Box::new(card)) as isize),
                                );
                            }
                        }
                    }
                }
            })
            .ok();
    }

    fn on_media_ready(&mut self, gen: usize, is_video: bool, p: Arc<crate::media::Player>) {
        if gen != GEN.load(Ordering::SeqCst) || !ql_open() {
            return;
        }
        self.media_dur = p.duration();
        self.volume = p.volume();
        self.media = Some(p.clone());
        // 媒体就绪后内容区要再缩一次：起播时 self.media 还没设，视频子窗口按
        // 「没有控制条」的高度铺满了，把控制条整个盖住（实测就是一条黑边）。
        self.layout_video();
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_MEDIA, 250, None);
        }
        if is_video {
            crate::media::poll_ideal_size(p.clone(), self.hwnd.0 as isize, WM_QL_RESIZE);
        }
        self.repaint();
    }

    fn tick_media(&mut self) {
        let Some(p) = self.media.clone() else { return };
        self.media_pos = p.position();
        self.media_dur = p.duration();
        if self.media_dur > 0.0 {
            self.media_pos = self.media_pos.min(self.media_dur);
        }
        self.muted = p.is_muted();
        // 播完自动关（真实的 STOPPED，而不是刚建好时的 EMPTY）
        if p.finished() {
            self.close();
            return;
        }
        self.repaint();
    }

    fn stop_media(&mut self) {
        if let Some(p) = self.media.take() {
            p.stop();
        }
        self.video_active = false;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_MEDIA);
            let _ = ShowWindow(self.video, SW_HIDE);
        }
    }

    // ----- 窗口摆放与绘制 -----

    fn canvas_size(&self) -> (f32, f32) {
        self.canvas.as_ref().map(|c| (c.w as f32, c.h as f32)).unwrap_or((1.0, 1.0))
    }

    /// 内容纵横比 → 窗口尺寸（限制在配置的 max 内，小图最多放大 1.5 倍）。
    fn fit_window(&mut self, aw: f32, ah: f32) {
        if aw <= 0.0 || ah <= 0.0 {
            return;
        }
        // 用户拖过边框：尺寸归他，切文件只重绘不重排（否则等于每次都被强行拉回去）。
        if self.user_size.is_some() {
            return;
        }
        let max_w = self.max_w as f32;
        let max_h = self.max_h as f32 - TITLE_H - HEADER_H;
        let s = (max_w / aw).min(max_h / ah).clamp(0.05, 1.5);
        // 小图（图标、表情、2×2 测试图）按比例算出来的窗口只有几十像素，
        // 给个下限，图仍按 100% 居中显示，四周留呼吸位。
        let cw = (aw * s).max(520.0);
        let ch = (ah * s).max(400.0);
        self.show_window(cw, ch + HEADER_H);
    }

    fn fit_window_to_video(&mut self, vw: i32, vh: i32) {
        if !ql_open() || vw <= 0 || vh <= 0 {
            return;
        }
        self.video_active = true;
        let s = self.scale();
        self.fit_window((vw as f32 / s).max(200.0), (vh as f32 / s).max(120.0));
        self.layout_video();
    }

    /// 摆窗（逻辑尺寸 → 物理像素）、居中到 Explorer 所在显示器的工作区。
    ///
    /// **这里不显示窗口**：显示统一走 `repaint()` 的"先画后显"路径，
    /// 否则窗口会先以空表面出现一帧，就是肉眼看到的"闪一下"。
    fn show_window(&mut self, cw: f32, ch: f32) {
        if self.fullscreen {
            return;
        }
        // 用户拖过边框：尺寸和位置都归他，切文件只重绘内容，不动窗口。
        if self.user_size.is_none() {
            let s = self.scale();
            let ex = HWND(EXPLORER.load(Ordering::SeqCst) as *mut core::ffi::c_void);
            let mon = unsafe { MonitorFromWindow(ex, MONITOR_DEFAULTTONEAREST) };
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            unsafe {
                let _ = GetMonitorInfoW(mon, &mut info);
            }
            let wa = info.rcWork;
            let max_w = ((wa.right - wa.left) as f32 * 0.94) as i32;
            let max_h = ((wa.bottom - wa.top) as f32 * 0.94) as i32;
            let w = ((cw * s).round() as i32).min(max_w).max(240);
            let h = ((ch * s).round() as i32).min(max_h).max(160);
            let x = wa.left + ((wa.right - wa.left) - w) / 2;
            let y = wa.top + ((wa.bottom - wa.top) - h) / 2;
            unsafe {
                let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
            }
        }
        self.resize_canvas();
        // **只有完全没有背景时才抓屏**。内容切换导致窗口微调位置时继续用旧背景
        // （模糊色块拉伸一下看不出来），这样打开/翻页全程不需要"隐藏→等 DWM"，
        // 也就不会闪。窗口真被拖走时才由拖动结束/全屏路径重抓。
        if self.bg.is_none() {
            self.rebuild_background();
        }
    }

    /// 用户拖边框改变了窗口尺寸：重排画布、圆角、视频子窗口，再重画一帧。
    fn on_resized(&mut self) {
        self.resize_canvas();
        self.apply_chrome();
        self.layout_video();
        self.layout_ph();
        self.repaint();
    }

    fn resize_canvas(&mut self) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        let canvas = self.canvas.get_or_insert_with(|| {
            let mut c = Canvas::new(r.right, r.bottom, self.dpi);
            // 5 = TextRenderingHintClearTypeGridFit：小字号代码才不糊
            c.set_text_hint(5);
            // 0 = PixelOffsetModeNone：画布默认的 Half 会让字形平移半像素
            c.set_pixel_offset(0);
            c
        });
        canvas.resize(r.right, r.bottom);
    }

    /// 视频子窗口铺满内容区。
    fn layout_video(&mut self) {
        if self.video.is_invalid() {
            return;
        }
        let ch = self.content_h();
        let top = self.content_top();
        let s = self.scale();
        let pad = (10.0 * s) as i32;
        let w = (self.canvas.as_ref().map(|c| c.w).unwrap_or(1) - pad * 2).max(1);
        let h = (ch as i32 - pad * 2).max(1);
        unsafe {
            let _ = SetWindowPos(self.video, HWND_TOP, pad, top as i32 + pad, w, h, SWP_NOACTIVATE);
        }
        zx_ui::painter::set_round_region(self.video, w, h, (8.0 * s) as i32);
    }

    /// 系统预览处理器子窗口摆位：铺满内容区，并同步它的绘制矩形。
    fn layout_ph(&mut self) {
        if self.ph_wnd.is_invalid() || self.ph.is_none() {
            return;
        }
        let s = self.scale();
        let pad = (10.0 * s) as i32;
        let ch = self.content_h();
        let top = self.content_top();
        let w = (self.canvas.as_ref().map(|c| c.w).unwrap_or(1) - pad * 2).max(1);
        let h = (ch as i32 - pad * 2).max(1);
        let rc = RECT { left: 0, top: 0, right: w, bottom: h };
        unsafe {
            let _ = SetWindowPos(
                self.ph_wnd,
                HWND_TOP,
                pad,
                top as i32 + pad,
                w,
                h,
                SWP_NOACTIVATE,
            );
            if let Some(p) = &self.ph {
                let _ = p.inner.SetWindow(self.ph_wnd, &rc);
                let _ = p.inner.SetRect(&rc);
            }
        }
    }

    /// 试试用系统预览器渲染当前文件。成功则内容区由它接管（`Content::Info` 的兜底文案会被盖住）。
    fn start_ph(&mut self) -> bool {
        if self.ph_wnd.is_invalid() {
            return false;
        }
        let Some(path) = self.files.get(self.idx).cloned() else {
            return false;
        };
        let Some(h) = crate::preview_handler::Handler::open(&path) else {
            zx_core::log::info("快速预览：系统预览器不可用（无 CLSID 或创建失败）");
            return false;
        };
        if !h.init_file(&path) {
            zx_core::log::info("快速预览：系统预览器不接受该文件（Initialize 失败）");
            return false;
        }
        self.ph = Some(h);
        unsafe {
            let _ = ShowWindow(self.ph_wnd, SW_SHOWNOACTIVATE);
        }
        self.layout_ph();
        if let Some(p) = &self.ph {
            let rc = unsafe { p.inner.DoPreview() };
            match &rc {
                Ok(()) => zx_core::log::info("快速预览：系统预览器已渲染"),
                Err(e) => zx_core::log::warn(format!("快速预览：预览器 DoPreview 失败（{e}）")),
            }
        }
        true
    }

    fn stop_ph(&mut self) {
        if let Some(p) = self.ph.take() {
            unsafe {
                let _ = p.inner.Unload();
            }
        }
        if !self.ph_wnd.is_invalid() {
            unsafe {
                let _ = ShowWindow(self.ph_wnd, SW_HIDE);
            }
        }
    }

    /// 播放控件在信息条里的位置：按钮在左、进度条在第二行。
    ///
    /// `w` / `ch` 必须由调用方传进来：渲染时 `self.canvas` 已经被 take 走，
    /// 这里再去读 `canvas_size()` 只会拿到 (1,1)（首版进度条画在 y=34 就是这么来的）。
    fn media_bar_rects(&self, w: f32, ch: f32) -> Option<(Rect4, Rect4)> {
        self.media.as_ref()?;
        let s = self.scale();
        // 单行播放器：按钮居中、进度条与其垂直居中对齐，时间靠右。
        let bar_h = 34.0 * s;
        let play = (12.0 * s, ch + (bar_h - 22.0 * s) / 2.0, 22.0 * s, 22.0 * s);
        let track_x = 44.0 * s;
        let track_w = (w - track_x - 150.0 * s).max(40.0);
        let track = (track_x, ch + bar_h / 2.0 - 2.0 * s, track_w, 4.0 * s);
        Some((play, track))
    }

    fn repaint(&mut self) {
        self.render();
        unsafe {
            // 窗口还没显示（刚摆好位）：先把画好的位图贴到窗口表面再显示，
            // 这样第一帧就是完整画面，不会出现"空窗口一闪"。
            if !IsWindowVisible(self.hwnd).as_bool() {
                if let Some(c) = self.canvas.as_mut() {
                    let hdc = GetDC(self.hwnd);
                    c.blit(hdc, 0, 0);
                    ReleaseDC(self.hwnd, hdc);
                }
                self.apply_chrome();
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                let started = OPEN_AT.load(Ordering::SeqCst);
                if started > 0 {
                    zx_core::log::info(format!(
                        "快速预览：上屏 {} ms",
                        now_ms().saturating_sub(started)
                    ));
                }
            }
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn repaint_now(&mut self) {
        self.repaint();
        unsafe {
            let _ = UpdateWindow(self.hwnd);
        }
    }

    /// 圆角/投影/边框色：显示前后都可以调，幂等。
    fn apply_chrome(&self) {
        let (w, h) = self.canvas_size();
        apply_window_chrome(self.hwnd, w as i32, h as i32, self.scale());
        zx_ui::painter::set_round_region(self.hwnd, 0, 0, 0);
        let _ = h;
    }

    /// 全量画一帧到离屏画布（窗口线程；WM_PAINT 只负责 blit）。
    fn render(&mut self) {
        let Some(mut canvas) = self.canvas.take() else { return };
        let s = self.scale();
        let (w, h) = (canvas.w as f32, canvas.h as f32);
        let top = TITLE_H * s;
        let ch = (h - (TITLE_H + HEADER_H) * s).max(1.0);

        // 背景：抓屏 → 缩小模糊 → 深色蒙层，已经缓存成整窗大小（见 build_backdrop）。
        match self.bg.take() {
            Some(bg) => {
                canvas.draw_canvas(&bg, 0.0, 0.0, w, h);
                self.bg = Some(bg);
            }
            None => {
                canvas.clear(BG);
                canvas.gradient_rect(0.0, 0.0, w, h, 0xFFFBFBFC, 0xFFEDEEF1, 90.0);
            }
        }

        let video_live = self.video_active && self.media.is_some();
        if !video_live {
            if let Some(content) = self.content.take() {
                draw_content(&mut canvas, &content, self, w, ch, top, s);
                self.content = Some(content);
            }
        }
        draw_title(&mut canvas, self, w, ch, s);
        draw_header(&mut canvas, self, w, h - HEADER_H * s, s);
        if self.media.is_some() {
            draw_media_controls(&mut canvas, self, w, h - HEADER_H * s, s);
        }
        self.canvas = Some(canvas);
    }

    /// 标题栏按钮：[上一个, 下一个, 全屏, 打开, 置顶, 关闭]。
    ///
    /// 顺序从左到右；右侧两个（置顶/关闭）与前面四个之间留一道稍大的间隔。
    fn btn_rects(&self, w: f32) -> [(f32, f32, f32, f32); 6] {
        let s = self.scale();
        let size = 26.0 * s;
        let gap = 6.0 * s;
        let y = (TITLE_H * s - size) / 2.0;
        let close = (w - 14.0 * s - size, y, size, size);
        let pin = (close.0 - gap - size, y, size, size);
        let open = (pin.0 - 16.0 * s - size, y, size, size);
        let full = (open.0 - gap - size, y, size, size);
        let next = (full.0 - gap - size, y, size, size);
        let prev = (next.0 - gap - size, y, size, size);
        [prev, next, full, open, pin, close]
    }

    /// 隐藏窗口，并等到 DWM 真把这一帧从合成里去掉。**抓屏前必须调用**：
    /// 隐藏是异步的，立刻 BitBlt 会抓到「上一帧的自己」，浅色背景下会看到
    /// 一层套一层的重影（实测 875×940 的窗口里嵌着上一次 686×704 的自己）。
    fn hide_for_capture(&self) {
        unsafe {
            let was_visible = IsWindowVisible(self.hwnd).as_bool();
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            if was_visible {
                let _ = DwmFlush();
                std::thread::sleep(std::time::Duration::from_millis(34));
                let _ = DwmFlush();
            }
        }
    }

    /// 抓当前窗口背后的屏幕 → 缩小 → 放大（近似高斯模糊）→ 浅色蒙层。
    ///
    /// 窗口必须是**隐藏**状态，否则会把自己抓进去。调用方负责先 ShowWindow(SW_HIDE)。
    fn rebuild_background(&mut self) {
        let (w, h) = self.canvas_size();
        if w < 8.0 || h < 8.0 {
            return;
        }
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        // 抓屏前必须先把自己藏掉，否则会把上一帧的自己拍进背景。
        self.hide_for_capture();

        // 一步缩到 1/40：省掉"全窗大位图 + 全尺寸缩放"两次昂贵操作。
        let bw = ((w / 40.0).round() as i32).max(6);
        let bh = ((h / 40.0).round() as i32).max(6);
        let mut bg = Canvas::new(w as i32, h as i32, self.dpi);
        {
            let mut small = Canvas::new(bw, bh, self.dpi);
            small.capture_from_screen_scaled(r.left, r.top, w as i32, h as i32);
            bg.set_interp(6); // HighQualityBilinear
            bg.draw_canvas(&small, 0.0, 0.0, w, h);
        }
        // 蒙层：浅色高不透明度——既能透出背后色块（磨砂感），又保证黑字清晰。
        bg.fill_rect(0.0, 0.0, w, h, 0xF2F5F5F7);
        bg.gradient_rect(0.0, 0.0, w, h * 0.45, 0x66FFFFFF, 0x00FFFFFF, 90.0);
        self.bg = Some(bg);
    }

    fn toggle_pin(&mut self) {
        self.pinned = !self.pinned;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                if self.pinned { HWND_TOPMOST } else { HWND_NOTOPMOST },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        self.repaint();
    }

    fn open_current_with_default_app(&mut self) {
        let Some(path) = self.files.get(self.idx).cloned() else { return };
        // ShellExecute 可能走 DDE 同步对话（Office / 包管理器接管时），不能在窗口线程等
        std::thread::Builder::new()
            .name("zx-ql-openfile".into())
            .spawn(move || {
                let w: Vec<u16> =
                    path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
                unsafe {
                    ShellExecuteW(
                        None,
                        PCWSTR::null(),
                        PCWSTR(w.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                }
            })
            .ok();
    }

    /// 图片数据 → GpImage。返回像素尺寸（编码格式拿不到时从 GDI+ 反查）。
    fn make_image_gp(&mut self, data: &render::ImageData, w: u32, h: u32) -> (i32, i32) {
        match data {
            render::ImageData::Encoded(bytes) => {
                self.gp_img = decode_gp_from_bytes(bytes);
                if self.gp_img == 0 {
                    return (0, 0);
                }
                let (iw, ih) = if w > 0 && h > 0 {
                    (w as i32, h as i32)
                } else {
                    gp_dimensions(self.gp_img)
                };
                // 大图先缩到 2400 边长：否则每帧都要用 HighQualityBicubic 缩放
                // 12MP 原图，滚轮缩放会一顿一顿的（实测 4000×3000 单帧 ~80ms）。
                let scaled = scale_gp_down(self.gp_img, iw, ih, MAX_SIDE);
                if scaled != self.gp_img {
                    unsafe {
                        windows::Win32::Graphics::GdiPlus::GdipDisposeImage(
                            self.gp_img as *mut windows::Win32::Graphics::GdiPlus::GpImage,
                        );
                    }
                    self.gp_img = scaled;
                    gp_dimensions(scaled)
                } else {
                    (iw, ih)
                }
            }
            render::ImageData::Rgba(rgba) => self.make_image_gp_rgba(rgba, w, h),
        }
    }

    /// 把非预乘 RGBA 变成 GDI+ 位图（页面渲染出来的都是这个格式）。
    fn make_image_gp_rgba(&mut self, rgba: &[u8], w: u32, h: u32) -> (i32, i32) {
        if w == 0 || h == 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
            return (0, 0);
        }
        // 画布与 GDI+ 都是 BGRA；渲染器给的是 RGBA，这里必须换序，
        // 否则红色会变蓝（首版就是这个毛病）。
        self.img_buf.clear();
        self.img_buf.reserve(rgba.len());
        for px in rgba.as_chunks::<4>().0 {
            self.img_buf.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        let mut bmp: *mut windows::Win32::Graphics::GdiPlus::GpBitmap = std::ptr::null_mut();
        unsafe {
            let st = windows::Win32::Graphics::GdiPlus::GdipCreateBitmapFromScan0(
                w as i32,
                h as i32,
                (w as i32) * 4,
                0x0026_200A, // PixelFormat32bppARGB
                Some(self.img_buf.as_mut_ptr()),
                &mut bmp,
            );
            if st.0 != 0 || bmp.is_null() {
                return (0, 0);
            }
        }
        self.gp_img = bmp as usize;
        (w as i32, h as i32)
    }

    fn release_gp_img(&mut self) {
        if self.gp_img != 0 {
            unsafe {
                windows::Win32::Graphics::GdiPlus::GdipDisposeImage(
                    self.gp_img as *mut windows::Win32::Graphics::GdiPlus::GpImage,
                );
            }
            self.gp_img = 0;
        }
        self.img_buf = Vec::new();
    }

    /// 实际显示比例（适配比例 × 用户缩放）。信息卡/文本没有这个概念，返回 None。
    fn zoom_percent(&self, cw: f32, ch: f32) -> Option<f32> {
        let (ow, oh) = match &self.content {
            Some(Content::Image { w, h, .. }) | Some(Content::Page { w, h, .. }) => {
                (*w as f32, *h as f32)
            }
            Some(Content::Pages { pages, index, .. }) => {
                let p = pages.get(*index)?;
                (p.w as f32, p.h as f32)
            }
            _ => return None,
        };
        let (iw, ih) = if self.img_w > 0 && self.img_h > 0 {
            (self.img_w as f32, self.img_h as f32)
        } else {
            (ow, oh)
        };
        let base = (cw / iw).min(ch / ih).min(1.0);
        // 百分比相对**原始像素**：大图预缩过，不能拿缩放后的尺寸当 100%。
        Some(base * self.zoom * iw / ow * 100.0)
    }

    /// 底栏那行「一眼看清」的信息：大小 · 分辨率/时长 · 编码/行数/页数。
    ///
    /// 只挑关键项，不堆参数——用户要的是「这文件多大、什么规格」。
    fn info_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.file_size > 0 {
            parts.push(crate::render::fmt_size(self.file_size));
        }
        let ext = self
            .files
            .get(self.idx)
            .and_then(|p| p.extension().map(|e| e.to_string_lossy().to_uppercase()))
            .unwrap_or_default();
        match &self.content {
            Some(Content::Image { .. }) => {
                if self.img_w > 0 && self.img_h > 0 {
                    parts.push(format!("{} × {}", self.img_w, self.img_h));
                }
                if !ext.is_empty() {
                    parts.push(ext);
                }
            }
            Some(Content::Media { is_video }) => {
                if *is_video {
                    if let Some((w, h)) = self.video_dims {
                        parts.push(format!("{w} × {h}"));
                    }
                }
                let d = self.media.as_ref().map(|p| p.duration()).unwrap_or(0.0);
                if d > 0.0 {
                    parts.push(fmt_time(d));
                }
                if !ext.is_empty() {
                    parts.push(ext);
                }
            }
            Some(Content::Page { w, h, .. }) => {
                if *w > 0 && *h > 0 {
                    parts.push(format!("{w} × {h}"));
                }
                if !ext.is_empty() {
                    parts.push(ext);
                }
            }
            // 内置渲染的 Office：必须明确告诉用户"这不是原版排版"，
            // 否则图表/分栏/合并单元格缺失会让人以为文件本身就是这样。
            Some(Content::Pages { pages, index, .. }) => {
                if let Some(p) = pages.get(*index) {
                    parts.push(format!("{} × {}", p.w, p.h));
                }
                if !ext.is_empty() {
                    parts.push(ext);
                }
                parts.push("近似排版".into());
                if let Some(Content::Pages { note, .. }) = &self.content {
                    if !note.is_empty() {
                        parts.push(note.clone());
                    }
                }
            }
            // 压缩包的格式名、项数、解压后大小都在 note 里，这里不再重复
            Some(Content::Archive { .. }) => {}
            Some(Content::Folder { entries, .. }) => {
                parts.push(format!("{} 项", entries.len()));
            }
            _ => {}
        }
        let note = self.note_of();
        if !note.is_empty() {
            parts.push(note);
        }
        parts.join("   ·   ")
    }

    fn note_of(&self) -> String {
        match &self.content {
            Some(Content::Page { note, .. }) => note.clone(),
            Some(Content::Text { note, .. }) => note.clone(),
            Some(Content::Archive { note, .. }) => note.clone(),
            Some(Content::Folder { note, .. }) => note.clone(),
            Some(Content::Info(card)) if !card.note.is_empty() => card.note.clone(),
            Some(Content::Busy { label }) => label.clone(),
            _ => String::new(),
        }
    }
}

// ---------------------------------------------------------------- 绘制

fn hit(r: (f32, f32, f32, f32), x: f32, y: f32) -> bool {
    x >= r.0 && x <= r.0 + r.2 && y >= r.1 && y <= r.1 + r.3
}

#[allow(clippy::too_many_arguments)]
fn draw_content(canvas: &mut Canvas, content: &Content, win: &PreviewWin, w: f32, ch: f32, top: f32, s: f32) {
    match content {
        Content::Image { .. } | Content::Pages { .. } => {
            if win.gp_img != 0 {
                let (iw, ih) = (win.img_w.max(1) as f32, win.img_h.max(1) as f32);
                let pad = 10.0 * s;
                let (x, y, dw, dh) = image_rect(win, w - pad * 2.0, ch - pad * 2.0, iw, ih);
                let (x, y) = (x + pad, y + top + pad);
                let (dw, dh) = (dw.min(w - pad * 2.0), dh.min(ch - pad * 2.0));
                canvas.clip_round(x, y, dw, dh, 8.0 * s);
                // 预览是"看一眼"，双线性足够；HighQualityBicubic 在软件光栅下
                // 1200×900 一帧要 45ms，滚轮缩放会明显拖尾。
                canvas.set_interp(6); // InterpolationModeHighQualityBilinear
                canvas.draw_image(
                    win.gp_img as *mut windows::Win32::Graphics::GdiPlus::GpImage,
                    x,
                    y,
                    dw,
                    dh,
                );
                canvas.set_interp(7); // 恢复 HighQualityBicubic
                canvas.reset_clip();
            }
        }
        Content::Page { w: iw, h: ih, .. } => {
            if win.gp_img != 0 {
                let pad = 10.0 * s;
                let (x, y, dw, dh) = image_rect(win, w - pad * 2.0, ch - pad * 2.0, *iw as f32, *ih as f32);
                let (x, y) = (x + pad, y + top + pad);
                canvas.clip_round(x, y, dw, dh, 8.0 * s);
                canvas.draw_image(
                    win.gp_img as *mut windows::Win32::Graphics::GdiPlus::GpImage,
                    x,
                    y,
                    dw,
                    dh,
                );
                canvas.reset_clip();
            }
        }
        Content::Text { lines, spans, .. } => draw_text(canvas, lines, spans, win, w, ch, top, s),
        Content::Archive { entries, .. } => {
            let rows: Vec<(&str, String, bool)> = entries
                .iter()
                .map(|e| (e.name.as_str(), crate::info::fmt_size(e.size), e.is_dir))
                .collect();
            draw_list(canvas, &rows, win, w, ch, top, s, ("名称", "大小"));
        }
        Content::Folder { entries, .. } => {
            let rows: Vec<(&str, String, bool)> = entries
                .iter()
                .map(|e| (e.name.as_str(), if e.is_dir { String::new() } else { crate::info::fmt_size(e.size) }, e.is_dir))
                .collect();
            draw_list(canvas, &rows, win, w, ch, top, s, ("名称", "大小"));
        }
        Content::Media { is_video } => {
            if !*is_video {
                draw_audio_card(canvas, win, w, ch, top, s);
            }
        }
        Content::Info(card) => draw_info_card(canvas, card, w, ch, top, s),
        Content::Busy { label } => {
            canvas.text(label, 0.0, top, w, ch, 13.0 * s, TEXT_DIM, TextAlign::Center, VAlign::Center);
        }
    }
}

/// 图片显示矩形：适配窗口（只缩不放）× 缩放，再叠加平移。
fn image_rect(win: &PreviewWin, cw: f32, ch: f32, iw: f32, ih: f32) -> (f32, f32, f32, f32) {
    if iw <= 0.0 || ih <= 0.0 {
        return (0.0, 0.0, cw.max(1.0), ch.max(1.0));
    }
    let base = (cw / iw).min(ch / ih).min(1.0);
    let scaled = base * win.zoom;
    let w = iw * scaled;
    let h = ih * scaled;
    ((cw - w) / 2.0 + win.pan_x, (ch - h) / 2.0 + win.pan_y, w, h)
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    canvas: &mut Canvas,
    lines: &[String],
    spans: &[Vec<crate::syntax::Span>],
    win: &PreviewWin,
    w: f32,
    ch: f32,
    top: f32,
    s: f32,
) {
    use crate::syntax::Kind;
    let line_h = TEXT_LINE_H * s;
    let pad = TEXT_PAD * s;
    let gutter = TEXT_GUTTER * s;
    let px = TEXT_PX * s;
    let family = "Consolas";
    // 单字符测量的宽度含字形边距，按它累加会越走越偏（token 之间出现大缝）；
    // 用 10 个字符的平均步进。
    let adv = (canvas.measure_named("MMMMMMMMMM", px, family, 400) / 10.0).max(1.0);
    let first = (win.scroll / line_h).floor().max(0.0) as usize;
    let visible = (ch / line_h).ceil() as usize + 2;
    canvas.clip_rect(0.0, top, w, ch);

    let color = |k: Kind| match k {
        Kind::Comment => 0xFF6A737D,
        Kind::Str => 0xFFA31515,
        Kind::Num => 0xFF098658,
        Kind::Kw => 0xFFAF00DB,
        Kind::Type => 0xFF267F99,
        Kind::Func => 0xFF795E26,
        Kind::Plain => TEXT_MAIN,
    };

    for (i, line) in lines.iter().enumerate().skip(first).take(visible) {
        let y = (top + pad + (i - first) as f32 * line_h - win.scroll % line_h).round();
        if y > top + ch {
            break;
        }
        canvas.text(
            &format!("{}", i + 1),
            pad * 0.4,
            y,
            gutter - pad * 0.4,
            line_h,
            11.0 * s,
            0xFFB4B8BE,
            TextAlign::Far,
            VAlign::Center,
        );

        // 选区高亮：画在文字下面，用半透明蓝，不遮挡字符
        if let Some((a, b)) = win.sel {
            let (sel_start, sel_end) = if a <= b { (a, b) } else { (b, a) };
            if i >= sel_start.0 && i <= sel_end.0 {
                let n = line.chars().count();
                let c0 = if i == sel_start.0 { sel_start.1.min(n) } else { 0 };
                let c1 = if i == sel_end.0 { sel_end.1.min(n) } else { n };
                if c0 < c1 {
                    let x0 = gutter + line.chars().take(c0).map(char_cells).sum::<f32>() * adv;
                    let x1 = gutter + line.chars().take(c1).map(char_cells).sum::<f32>() * adv;
                    canvas.fill_rect(x0, y, (x1 - x0).max(2.0), line_h, 0x3325_63EB);
                }
            }
        }

        let line_spans = spans.get(i).filter(|sp| !sp.is_empty());
        match line_spans {
            None => {
                canvas.text_named(line, gutter, y, w - gutter - pad, line_h, px, TEXT_MAIN, TextAlign::Near, VAlign::Center, family, 400);
            }
            Some(sp) => {
                // 等宽字体按字符步进画，token 之间不会因为测量误差漂移。
                let cs: Vec<char> = line.chars().collect();
                for sp in sp {
                    let start = sp.start.min(cs.len());
                    let end = sp.end.min(cs.len());
                    if start >= end {
                        continue;
                    }
                    let text: String = cs[start..end].iter().collect();
                    // 必须落在整数像素上：分数坐标会让 ClearType 放弃网格对齐、
                    // 退回灰度渲染，token 看起来比整行渲染淡一档。
                    let x = (gutter + start as f32 * adv).round();
                    canvas.text_named(&text, x, y, (w - x).max(1.0), line_h, px, color(sp.kind), TextAlign::Near, VAlign::Center, family, 400);
                }
            }
        }
    }
    canvas.reset_clip();
}

// 文本预览的排版参数：**命中测试和绘制必须用同一套**，改一处就得改另一处，
// 所以提成常量而不是各写一遍。
const TEXT_LINE_H: f32 = 22.0;
const TEXT_PAD: f32 = 16.0;
const TEXT_GUTTER: f32 = 50.0;
const TEXT_PX: f32 = 13.0;

/// 按 (行, 列) 区间从文本行里切出内容，跨行时补换行。
///
/// 抽成自由函数是为了能单测：`PreviewWin` 依赖窗口句柄，没法在测试里构造。
fn slice_lines(lines: &[String], a: (usize, usize), b: (usize, usize)) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    let last = end.0.min(lines.len() - 1);
    let first = start.0.min(last);

    let mut out = String::new();
    for (i, line) in lines.iter().enumerate().take(last + 1).skip(first) {
        let cs: Vec<char> = line.chars().collect();
        let c0 = if i == start.0 { start.1.min(cs.len()) } else { 0 };
        let c1 = if i == end.0 { end.1.min(cs.len()) } else { cs.len() };
        if c0 < c1 {
            out.extend(&cs[c0..c1]);
        }
        // 行之间补换行，末行不加
        if i != last {
            out.push('\n');
        }
    }
    out
}

/// 一个字符占几个「等宽格」：ASCII 1 格，中文等全角 2 格，制表符 4 格。
///
/// 文本预览用的是 Consolas，ASCII 严格等宽；中文由 GDI 字体链接回退，宽度约双倍。
/// 选字只需要视觉上大致对得上，不需要逐像素精确。
fn char_cells(ch: char) -> f32 {
    match ch {
        '\u{9}' => 4.0,
        c if c.is_ascii() => 1.0,
        _ => 2.0,
    }
}

/// (x, y, w, h)
type Rect4 = (f32, f32, f32, f32);

#[allow(clippy::too_many_arguments)]
fn draw_list(
    canvas: &mut Canvas,
    rows: &[(&str, String, bool)],
    win: &PreviewWin,
    w: f32,
    ch: f32,
    top: f32,
    s: f32,
    heads: (&str, &str),
) {
    let row_h = 25.0 * s;
    let pad = 14.0 * s;
    let size_w = 90.0 * s;
    let first = (win.scroll / row_h).floor().max(0.0) as usize;
    let visible = (ch / row_h).ceil() as usize + 2;
    canvas.clip_rect(0.0, top, w, ch);

    // 表头
    canvas.fill_rect(0.0, top, w, row_h, 0x0A000000);
    canvas.text(heads.0, pad, top, w - size_w - pad * 2.0, row_h, 11.0 * s, TEXT_DIM, TextAlign::Near, VAlign::Center);
    canvas.text(heads.1, w - size_w - pad, top, size_w, row_h, 11.0 * s, TEXT_DIM, TextAlign::Far, VAlign::Center);

    for (i, (name, size, is_dir)) in rows.iter().enumerate().skip(first).take(visible) {
        // 表头占第一行，数据从第二行开始
        let y = top + row_h + (i - first) as f32 * row_h - win.scroll % row_h;
        if y > top + ch {
            break;
        }
        if i % 2 == 1 {
            canvas.fill_rect(0.0, y, w, row_h, 0x06000000);
        }
        let label = if *is_dir { format!("{name}/") } else { (*name).to_string() };
        canvas.text(
            &label,
            pad,
            y,
            w - size_w - pad * 2.0,
            row_h,
            12.0 * s,
            if *is_dir { TEXT_ACCENT } else { TEXT_MAIN },
            TextAlign::Near,
            VAlign::Center,
        );
        canvas.text(size, w - size_w - pad, y, size_w, row_h, 11.5 * s, TEXT_DIM, TextAlign::Far, VAlign::Center);
    }
    canvas.reset_clip();
}

fn draw_media_controls(canvas: &mut Canvas, win: &PreviewWin, w: f32, ch: f32, s: f32) {
    let Some((play, track)) = win.media_bar_rects(w, ch) else { return };
    let y = ch;

    // 播放/暂停图标
    let playing = win.media.as_ref().map(|p| p.is_playing()).unwrap_or(false);
    // 按钮与进度条一律用矩形 + 字形画：GDI+ 的 FillEllipse / FillPath 在这块
    // 离屏画布上不出像素（同一条 canvas 上 FillRectangle 正常），不值得为两个
    // 小装饰去查 GDI+ 状态机，矩形反而更利落。
    canvas.fill_rect(play.0, play.1, play.2, play.3, 0x14000000);
    let glyph = if playing { "II" } else { "▶" };
    canvas.text(glyph, play.0, play.1, play.2, play.3, 11.0 * s, TEXT_MAIN, TextAlign::Center, VAlign::Center);

    let bar_h = 4.0f32.max(3.0 * s);
    canvas.fill_rect(track.0, track.1, track.2, bar_h, TRACK_BG);
    let frac = if win.media_dur > 0.0 {
        (win.media_pos / win.media_dur).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    if frac > 0.0 {
        canvas.fill_rect(track.0, track.1, track.2 * frac, bar_h, TRACK_FG);
    }

    // 时间（静音时前面加标记）
    let time = if win.muted {
        format!("静音 · {} / {}", fmt_time(win.media_pos), fmt_time(win.media_dur))
    } else {
        format!("{} / {}", fmt_time(win.media_pos), fmt_time(win.media_dur))
    };
    canvas.text(
        &time,
        w - 190.0 * s,
        y,
        170.0 * s,
        34.0 * s,
        10.5 * s,
        TEXT_DIM,
        TextAlign::Far,
        VAlign::Center,
    );
}

fn draw_audio_card(canvas: &mut Canvas, win: &PreviewWin, w: f32, ch: f32, top: f32, s: f32) {
    let name = win
        .files
        .get(win.idx)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_default();
    let cy = top + ch * 0.42;
    canvas.fill_ellipse(w / 2.0 - 34.0 * s, cy - 34.0 * s, 68.0 * s, 68.0 * s, 0x14000000);
    canvas.fill_polygon(
        &[
            (w / 2.0 - 8.0 * s, cy - 18.0 * s),
            (w / 2.0 + 18.0 * s, cy),
            (w / 2.0 - 8.0 * s, cy + 18.0 * s),
        ],
        TEXT_ACCENT,
    );
    canvas.text(&name, 20.0 * s, cy + 50.0 * s, w - 40.0 * s, 26.0 * s, 14.0 * s, TEXT_MAIN, TextAlign::Center, VAlign::Center);
    canvas.text(
        "音频",
        20.0 * s,
        cy + 76.0 * s,
        w - 40.0 * s,
        20.0 * s,
        11.0 * s,
        TEXT_DIM,
        TextAlign::Center,
        VAlign::Center,
    );
}

fn draw_info_card(canvas: &mut Canvas, card: &crate::info::InfoCard, w: f32, ch: f32, top: f32, s: f32) {
    let mut y = top + if card.icon != 0 { ch * 0.14 } else { ch * 0.24 };

    if card.icon != 0 {
        unsafe {
            let mut bmp: *mut windows::Win32::Graphics::GdiPlus::GpBitmap = std::ptr::null_mut();
            let hicon = HICON(card.icon as *mut core::ffi::c_void);
            if windows::Win32::Graphics::GdiPlus::GdipCreateBitmapFromHICON(hicon, &mut bmp).0 == 0
                && !bmp.is_null()
            {
                let size = 72.0 * s;
                canvas.draw_image(
                    bmp as *mut windows::Win32::Graphics::GdiPlus::GpImage,
                    (w - size) / 2.0,
                    y,
                    size,
                    size,
                );
                windows::Win32::Graphics::GdiPlus::GdipDisposeImage(
                    bmp as *mut windows::Win32::Graphics::GdiPlus::GpImage,
                );
            }
        }
        y += 88.0 * s;
    }

    let center = |c: &mut Canvas, text: &str, y: f32, px: f32, color: u32, bold: bool| {
        c.text_ex(text, 24.0 * s, y, w - 48.0 * s, px + 8.0 * s, px, color, TextAlign::Center, VAlign::Top, bold, true);
    };
    center(canvas, &card.name, y, 17.0 * s, TEXT_MAIN, true);
    y += 30.0 * s;
    if !card.type_desc.is_empty() {
        center(canvas, &card.type_desc, y, 13.0 * s, TEXT_DIM, false);
        y += 24.0 * s;
    }
    center(canvas, &card.size_line, y, 12.5 * s, TEXT_MAIN, false);
    y += 22.0 * s;
    if !card.modified.is_empty() {
        center(canvas, &format!("修改于 {}", card.modified), y, 12.0 * s, TEXT_DIM, false);
        y += 22.0 * s;
    }
    if !card.note.is_empty() {
        center(canvas, &card.note, y + 8.0 * s, 12.0 * s, TEXT_ACCENT, false);
    }
}

/// 底部信息条：文件名 + 位置计数 + 缩放/页码 + 快捷键提示。
fn draw_header(canvas: &mut Canvas, win: &PreviewWin, w: f32, y: f32, s: f32) {
    let h = HEADER_H * s;
    canvas.fill_rect(0.0, y, w, h, 0x59FFFFFF);
    canvas.fill_rect(0.0, y, w, s, HAIRLINE);
    if win.media.is_some() {
        return; // 播放控件占满这一条（见 draw_media_controls）
    }
    // 左：文件大小 / 分辨率 / 时长 / 编码……一眼能看清的规格
    let info = win.info_line();
    let hint = if w < 560.0 * s { "" } else { "空格 / Esc 关闭" };
    let hint_w = if hint.is_empty() { 0.0 } else { 92.0 * s };
    canvas.text(
        &info,
        16.0 * s,
        y,
        (w - 32.0 * s - hint_w).max(60.0),
        h,
        10.5 * s,
        TEXT_DIM,
        TextAlign::Near,
        VAlign::Center,
    );
    if !hint.is_empty() {
        canvas.text(hint, w - 16.0 * s - hint_w, y, hint_w, h, 10.0 * s, 0xFF9A9AA0, TextAlign::Far, VAlign::Center);
    }
}

fn fmt_time(secs: f64) -> String {
    let secs = secs.max(0.0) as u64;
    let m = secs / 60;
    let s = secs % 60;
    if m >= 60 {
        format!("{}:{:02}:{:02}", m / 60, m % 60, s)
    } else {
        format!("{m}:{s:02}")
    }
}

/// PNG/JPEG 字节 → GpImage（窗口线程，GDI+ 流式加载）。
fn decode_gp_from_bytes(bytes: &[u8]) -> usize {    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    unsafe {
        let Ok(stream) =
            CreateStreamOnHGlobal(HGLOBAL(std::ptr::null_mut()), windows::Win32::Foundation::TRUE)
        else {
            return 0;
        };
        for chunk in bytes.chunks(1 << 20) {
            let mut written = 0u32;
            if stream
                .Write(chunk.as_ptr().cast(), chunk.len() as u32, Some(&mut written))
                .is_err()
            {
                return 0;
            }
        }
        let mut img: *mut windows::Win32::Graphics::GdiPlus::GpImage = std::ptr::null_mut();
        if windows::Win32::Graphics::GdiPlus::GdipLoadImageFromStream(&stream, &mut img).0 != 0 {
            return 0;
        }
        img as usize
    }
}

/// 写纯文本到剪贴板（工作线程调用）。Clipboard 被占用时返回 false，由调用方重试。
fn set_clipboard_text(text: &str) -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = windows::Win32::Foundation::GlobalFree(hmem);
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        let ok = SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hmem.0)).is_ok();
        if !ok {
            let _ = windows::Win32::Foundation::GlobalFree(hmem);
        }
        let _ = CloseClipboard();
        ok
    }
}

/// 内容类型名（日志用）。
fn content_kind(c: &Content) -> &'static str {
    match c {
        Content::Image { .. } => "图片",
        Content::Page { .. } => "PDF",
        Content::Pages { .. } => "文档",
        Content::Text { .. } => "文本",
        Content::Archive { .. } => "压缩包",
        Content::Folder { .. } => "文件夹",
        Content::Media { is_video: true } => "视频",
        Content::Media { .. } => "音频",
        Content::Info(_) => "信息卡",
        Content::Busy { .. } => "加载中",
    }
}

fn now_ms() -> usize {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as usize)
        .unwrap_or(0)
}

/// GDI+ 图片的像素尺寸（失败按 1×1，避免除零）。
fn gp_dimensions(ptr: usize) -> (i32, i32) {
    if ptr == 0 {
        return (1, 1);
    }
    unsafe {
        use windows::Win32::Graphics::GdiPlus::{GdipGetImageHeight, GdipGetImageWidth, GpImage};
        let img = ptr as *mut GpImage;
        let (mut w, mut h) = (0u32, 0u32);
        let _ = GdipGetImageWidth(img, &mut w);
        let _ = GdipGetImageHeight(img, &mut h);
        ((w.max(1)) as i32, (h.max(1)) as i32)
    }
}

/// 把 GDI+ 位图缩到最长边 ≤ `max`。已经够小就原样返回（同一指针）。
fn scale_gp_down(img: usize, w: i32, h: i32, max: i32) -> usize {
    use windows::Win32::Graphics::GdiPlus::*;
    if img == 0 || w <= 0 || h <= 0 || w.max(h) <= max {
        return img;
    }
    let s = max as f32 / w.max(h) as f32;
    let nw = (w as f32 * s).round().max(1.0) as i32;
    let nh = (h as f32 * s).round().max(1.0) as i32;
    unsafe {
        let mut bmp: *mut GpBitmap = std::ptr::null_mut();
        // PixelFormat32bppPARGB：画布同款，缩放后直接给 Graphics 用
        if GdipCreateBitmapFromScan0(nw, nh, 0, 0x000E_200B, None, &mut bmp).0 != 0 || bmp.is_null() {
            return img;
        }
        let mut g: *mut GpGraphics = std::ptr::null_mut();
        if GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut g).0 != 0 || g.is_null() {
            GdipDisposeImage(bmp as *mut GpImage);
            return img;
        }
        // HighQualityBicubic 在 12MP 上要 160 ms（实测），而这一步只是把原图
        // 缩到 1920 做缓存；HighQualityBilinear 视觉几乎无差，快 3 倍。
        GdipSetInterpolationMode(g, InterpolationModeBilinear);
        GdipSetPixelOffsetMode(g, PixelOffsetModeNone);
        GdipDrawImageRectI(g, img as *mut GpImage, 0, 0, nw, nh);
        GdipDeleteGraphics(g);
        bmp as usize
    }
}

/// 窗口外观：Win11 走 DWM 圆角 + 系统阴影 + 深色边框；Win10 回落到 SetWindowRgn。
///
/// 阴影来自 `DwmExtendFrameIntoClientArea(1px)`：DWM 会为「有边框」的顶层窗
/// 画系统阴影，再把边框颜色设成 NONE，视觉上只剩一圈柔和投影。
fn apply_window_chrome(hwnd: HWND, w: i32, h: i32, s: f32) {
    use windows::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_BORDER_COLOR,
        DWMWA_COLOR_NONE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_ROUND,
    };
    use windows::Win32::UI::Controls::MARGINS;

    unsafe {
        let dark: i32 = 0; // 浅色 chrome
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let rounded = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&corner) as u32,
        )
        .is_ok();
        let none = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &none as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if rounded {
            // 1px 边框扩展让 DWM 参与合成，从而拿到系统投影；圆角由 DWM 裁。
            let margins = MARGINS { cxLeftWidth: 1, cxRightWidth: 1, cyTopHeight: 1, cyBottomHeight: 1 };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            zx_ui::painter::set_round_region(hwnd, 0, 0, 0);
        } else {
            zx_ui::painter::set_round_region(hwnd, w, h, (RADIUS as f32 * s) as i32);
        }
    }
}

/// 顶部标题栏：文件名 + 缩放/页码 + 钉住 / 关闭。
fn draw_title(canvas: &mut Canvas, win: &PreviewWin, w: f32, ch: f32, s: f32) {
    let h = TITLE_H * s;
    // 整窗外圈 1px 发丝边（暗底上的轮廓，避免和背景糊在一起）
    let full_h = ch + (TITLE_H + HEADER_H) * s;
    canvas.stroke_round(0.5 * s, 0.5 * s, w - s, full_h - s, RADIUS as f32 * s, s, 0x26000000);
    canvas.fill_rect(0.0, 0.0, w, h, 0x59FFFFFF);
    canvas.fill_rect(0.0, h - s, w, s, HAIRLINE);

    let b = win.btn_rects(w);
    let name_w = (b[0].0 - 28.0 * s).max(60.0);
    let name = win
        .files
        .get(win.idx)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_default();
    canvas.text_ex(&name, 16.0 * s, 2.0 * s, name_w, 18.0 * s, 13.0 * s, TEXT_MAIN, TextAlign::Near, VAlign::Center, true, true);

    let mut meta = if matches!(win.content, Some(Content::Media { .. })) {
        // 媒体底栏被播放控件占满，规格信息放标题栏第二行
        win.info_line()
    } else {
        win.zoom_percent(w, ch).map(|p| format!("{p:.0}%")).unwrap_or_default()
    };
    if let Some(Content::Page { page, total, .. }) = &win.content {
        if *total > 1 {
            if !meta.is_empty() {
                meta.push_str(" · ");
            }
            meta.push_str(&format!("第 {} / {} 页", page + 1, total));
        }
    }
    if win.files.len() > 1 {
        if !meta.is_empty() {
            meta.push_str(" · ");
        }
        meta.push_str(&format!("{} / {}", win.idx + 1, win.files.len()));
    }
    if !meta.is_empty() {
        canvas.text(&meta, 16.0 * s, 20.0 * s, name_w, 13.0 * s, 10.0 * s, TEXT_DIM, TextAlign::Near, VAlign::Center);
    }

    // 四个导航/动作按钮：上一个、下一个、全屏、用默认程序打开
    let multi = win.files.len() > 1;
    let icon = |hover: bool| if hover { 0xFF1D1D1F } else { 0xFF86868B };
    let dim = 0xFFC9C9CE;
    for (i, r) in b.iter().enumerate().take(4) {
        let hv = win.hover == i as u8 + 1;
        if hv {
            canvas.fill_round(r.0, r.1, r.2, r.3, 7.0 * s, 0x14000000);
        }
        let (cx, cy) = (r.0 + r.2 / 2.0, r.1 + r.3 / 2.0);
        let enabled = if i < 2 { multi } else { true };
        // 全屏时按钮转成强调色，一眼知道现在是全屏态
        let c = if i == 2 && win.fullscreen {
            TEXT_ACCENT
        } else if !enabled {
            dim
        } else {
            icon(hv)
        };
        match i {
            // ‹
            0 => {
                canvas.line(cx + 2.5 * s, cy - 5.0 * s, cx - 2.5 * s, cy, 1.7 * s, c);
                canvas.line(cx - 2.5 * s, cy, cx + 2.5 * s, cy + 5.0 * s, 1.7 * s, c);
            }
            // ›
            1 => {
                canvas.line(cx - 2.5 * s, cy - 5.0 * s, cx + 2.5 * s, cy, 1.7 * s, c);
                canvas.line(cx + 2.5 * s, cy, cx - 2.5 * s, cy + 5.0 * s, 1.7 * s, c);
            }
            // 全屏：四个角框
            2 => {
                let (e, l) = (5.5 * s, 3.2 * s);
                for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                    let (px, py) = (cx + dx * e, cy + dy * e);
                    canvas.line(px, py, px - dx * l, py, 1.5 * s, c);
                    canvas.line(px, py, px, py - dy * l, 1.5 * s, c);
                }
            }
            // 打开：右上指的箭头
            _ => {
                canvas.line(cx - 4.0 * s, cy + 4.0 * s, cx + 4.5 * s, cy - 4.5 * s, 1.7 * s, c);
                canvas.line(cx + 4.5 * s, cy - 4.5 * s, cx - 0.5 * s, cy - 4.5 * s, 1.7 * s, c);
                canvas.line(cx + 4.5 * s, cy - 4.5 * s, cx + 4.5 * s, cy + 0.5 * s, 1.7 * s, c);
            }
        }
    }

    // 置顶
    let pin = b[4];
    let pin_hover = win.hover == 5;
    if pin_hover {
        canvas.fill_round(pin.0, pin.1, pin.2, pin.3, 7.0 * s, 0x1A000000);
    }
    let pc = if win.pinned { TEXT_ACCENT } else { 0xFF86868B };
    let (cx, cy) = (pin.0 + pin.2 / 2.0, pin.1 + pin.3 / 2.0);
    canvas.line(cx, cy - 6.0 * s, cx, cy + 4.0 * s, 1.8 * s, pc);
    canvas.line(cx - 4.0 * s, cy - 2.0 * s, cx, cy - 6.0 * s, 1.8 * s, pc);
    canvas.line(cx + 4.0 * s, cy - 2.0 * s, cx, cy - 6.0 * s, 1.8 * s, pc);
    canvas.line(cx - 5.5 * s, cy + 6.0 * s, cx + 5.5 * s, cy + 6.0 * s, 1.8 * s, pc);

    // 关闭
    let close = b[5];
    let close_hover = win.hover == 6;
    if close_hover {
        canvas.fill_round(close.0, close.1, close.2, close.3, 7.0 * s, 0xFFE5484D);
    }
    let cc = if close_hover { 0xFFFFFFFF } else { 0xFF86868B };
    let (x0, y0) = (close.0 + close.2 / 2.0, close.1 + close.3 / 2.0);
    let d = 4.2 * s;
    canvas.line(x0 - d, y0 - d, x0 + d, y0 + d, 1.7 * s, cc);
    canvas.line(x0 - d, y0 + d, x0 + d, y0 - d, 1.7 * s, cc);
}

#[cfg(test)]
mod selection_tests {
    use super::{char_cells, slice_lines};

    fn lines() -> Vec<String> {
        vec![
            "hello world".to_string(),
            "第二行中文".to_string(),
            "abcdef".to_string(),
        ]
    }

    #[test]
    fn picks_single_line_range() {
        assert_eq!(slice_lines(&lines(), (0, 0), (0, 5)), "hello");
        assert_eq!(slice_lines(&lines(), (0, 6), (0, 11)), "world");
    }

    #[test]
    fn joins_multiple_lines() {
        let out = slice_lines(&lines(), (0, 6), (2, 3));
        assert_eq!(out.lines().collect::<Vec<_>>(), vec!["world", "第二行中文", "abc"]);
    }

    #[test]
    fn reverse_selection_works() {
        // 从下往上拖：结果应与从上往下一致
        let out = slice_lines(&lines(), (2, 3), (0, 6));
        assert_eq!(out.lines().collect::<Vec<_>>(), vec!["world", "第二行中文", "abc"]);
    }

    #[test]
    fn clamps_out_of_range() {
        // 行号越界 → 贴到最后一行；列越界 → 截到行尾
        let out = slice_lines(&lines(), (1, 0), (99, 99));
        assert_eq!(out.lines().collect::<Vec<_>>(), vec!["第二行中文", "abcdef"]);
    }

    #[test]
    fn empty_cases() {
        assert_eq!(slice_lines(&[], (0, 0), (1, 1)), "");
        let l = lines();
        // 起止相同 → 空
        assert_eq!(slice_lines(&l, (1, 2), (1, 2)), "");
    }

    #[test]
    fn char_width_model() {
        assert_eq!(char_cells('a'), 1.0);
        assert_eq!(char_cells('中'), 2.0);
        assert_eq!(char_cells(char::from(9)), 4.0, "制表符按 4 格");
    }
}
