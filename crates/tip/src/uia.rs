//! UI Automation 取插入点：给**没有 Win32 光标**的窗口兜底。
//!
//! Chromium / Electron / WinUI（WorkBuddy、VS Code、Chrome、Edge、新版微信…）的
//! 文本光标是应用自己画的，`GetGUIThreadInfo` 只会返回 `hwndCaret = 0`。
//! 对这类窗口只能问 UI Automation：
//!
//! 1. 焦点元素支持 `TextPattern` → `GetSelection()` 拿到选区（空选区就是插入点）
//!    的屏幕矩形，最准；
//! 2. 不支持就把焦点元素（输入框）自己的矩形当锚点，贴在**框内右上角**。
//!
//! 代价：UIA 是跨进程 COM 调用，比 `GetGUIThreadInfo` 重得多（冷启动约 19ms），
//! 所以结果按窗口缓存，只在 Win32 那条路拿不到光标时才走这里；
//! 插入点缓存 150ms，输入框矩形缓存 300ms（它只在窗口移动/缩放时才变，
//! 每次都重问没有意义）；按键触发的那次查询会绕过缓存，避免卡片落后光标。

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTextPattern2, IUIAutomationTextRange, TextUnit_Character, UIA_TextPattern2Id,
    UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

/// UIA 的 Edit 控件类型。
const UIA_EDIT: i32 = 50004;

thread_local! {
    static UIA: RefCell<Option<IUIAutomation>> = const { RefCell::new(None) };
    static COM_READY: RefCell<bool> = const { RefCell::new(false) };
    static CACHE: RefCell<Cache> = const { RefCell::new(Cache::new()) };
    static FRESH_AT: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

struct Cache {
    hwnd: isize,
    at: Option<Instant>,
    rect: Option<InputPoint>,
}

impl Cache {
    const fn new() -> Cache {
        Cache { hwnd: 0, at: None, rect: None }
    }
}

/// 每个使用 UIA 的线程调一次（COM 按线程初始化）。
pub fn init() {
    COM_READY.with(|f| {
        if !*f.borrow() {
            // 返回 S_FALSE（已初始化）或 RPC_E_CHANGED_MODE 都不影响后续调用
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            *f.borrow_mut() = true;
        }
    });
}

fn automation() -> Option<IUIAutomation> {
    init();
    UIA.with(|slot| {
        let mut b = slot.borrow_mut();
        if b.is_none() {
            let created: Option<IUIAutomation> =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
            *b = created;
        }
        b.clone()
    })
}

/// UIA 能给出的输入位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputPoint {
    /// 真正的插入点（屏幕坐标矩形）
    Caret((i32, i32, i32, i32)),
    /// 只知道输入框在哪、不知道光标在哪（Chromium contenteditable 就这德行）
    Field(windows::Win32::Foundation::RECT),
}

impl InputPoint {
    /// 这个结果能缓存多久。
    ///
    /// 输入框矩形只在窗口移动/缩放时才变，300ms 一问足够；插入点则要跟着光标走，
    /// 保持 150ms（与轮询同频）。Chromium 类窗口全都走 Field，没这一档的话
    /// 每秒要做六七次跨进程 COM 查询。
    fn cache_ttl(self) -> Duration {
        match self {
            InputPoint::Caret(_) => Duration::from_millis(150),
            InputPoint::Field(_) => Duration::from_millis(300),
        }
    }
}

/// 前台窗口的输入位置。拿不到返回 None。
///
/// `use_cache = false` 用于**按键触发**的那次查询：缓存（插入点 150ms / 输入框 300ms）
/// 虽然省 CPU，但连续打字时会让卡片落后真实光标一到两个字（用户看到的就是
/// "压在已输入的字上"）。按键是用户驱动的、频率有限，强制刷新一次不心疼；
/// 但两次强制查询之间仍限 60ms，避免快打时把线程占满。
pub fn input_point(fg: HWND, use_cache: bool) -> Option<InputPoint> {
    if fg.is_invalid() {
        return None;
    }
    let key = fg.0 as isize;
    let now = Instant::now();
    // 连续快打时限一下强制查询的频率：每次按键都跨进程问一遍会把线程占满
    let mut use_cache = use_cache;
    if !use_cache {
        let too_soon = FRESH_AT.with(|f| {
            f.borrow()
                .map(|t| now.duration_since(t) < Duration::from_millis(60))
                .unwrap_or(false)
        });
        if too_soon {
            use_cache = true;
        } else {
            FRESH_AT.with(|f| *f.borrow_mut() = Some(now));
        }
    }
    if use_cache {
        let hit = CACHE.with(|c| {
            let c = c.borrow();
            if c.hwnd != key {
                return None;
            }
            // 缓存多久取决于上次拿到的是什么：插入点 150ms、输入框 300ms
            let ttl = c.rect.map(InputPoint::cache_ttl).unwrap_or(Duration::from_millis(150));
            match c.at {
                Some(t) if now.duration_since(t) < ttl => Some(c.rect),
                _ => None,
            }
        });
        if let Some(hit) = hit {
            return hit;
        }
    }
    let rect = query(fg);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.hwnd = key;
        c.at = Some(now);
        c.rect = rect;
    });
    rect
}

fn query(fg: HWND) -> Option<InputPoint> {
    let uia = automation()?;
    unsafe {
        // 目标挂起时 UIA 的跨进程调用可能卡好几秒，把我们整个提示线程拖住
        if windows::Win32::UI::WindowsAndMessaging::IsHungAppWindow(fg).as_bool() {
            return None;
        }
        let focused = uia.GetFocusedElement().ok()?;
        // 焦点可能还在别的窗口（比如右上角的输入法面板）：进程对不上就别用
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid != 0 && focused.CurrentProcessId().unwrap_or(0) as u32 != pid {
            return None;
        }
        // 只认 Edit 控件。页面 Document 上的"选区/光标"是焦点伪影
        // （实测 WorkBuddy 未进输入框时会给出窗口左上角的 (104,7)），
        // 拿它当插入点会把卡片甩到角落里。
        if focused.CurrentControlType().map(|c| c.0).unwrap_or(-1) != UIA_EDIT {
            return None;
        }
        if let Some(r) = caret_from_text(&focused) {
            return Some(InputPoint::Caret(r));
        }
        if let Ok(rc) = focused.CurrentBoundingRectangle() {
            if field_is_sane(rc) {
                return Some(InputPoint::Field(rc));
            }
        }
        None
    }
}

/// 文本选区 → 插入点矩形。
///
/// 只接受**像光标**的矩形（宽 ≤ 4px、高 6–80、且落在控件矩形内）：
/// 宽矩形是"选中的文字"甚至"整行"——拿它当光标，卡片会跑到行尾，
/// 表现出来就是"贴在右下角，还不跟随"。宁可判不出光标，也不要瞎放。
unsafe fn caret_from_text(el: &IUIAutomationElement) -> Option<(i32, i32, i32, i32)> {
    let field = el.CurrentBoundingRectangle().ok();
    let accept = |r: Option<(i32, i32, i32, i32)>| -> Option<(i32, i32, i32, i32)> {
        let r = r?;
        if let Some(f) = field {
            if !inside_field(f, r) {
                return None;
            }
        }
        Some(r)
    };

    // 1. TextPattern2 的插入点范围（最准）
    if let Ok(p2) = el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) {
        let mut active = windows::Win32::Foundation::BOOL(0);
        if let Ok(range) = p2.GetCaretRange(&mut active) {
            if let Some(r) = accept(caret_rect_of_range(&range)) {
                return Some(r);
            }
        }
    }
    // 2. TextPattern1 的选区（只有"空选区"才是光标）
    let pat = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?;
    let sel = pat.GetSelection().ok()?;
    let n = sel.Length().unwrap_or(0).clamp(0, 8);
    for i in 0..n {
        let Ok(range) = sel.GetElement(i) else { continue };
        if let Some(r) = accept(caret_rect_of_range(&range)) {
            return Some(r);
        }
    }
    // 刻意**不做** ExpandToEnclosingUnit 兜底：Chromium 的 contenteditable 会把
    // 文档第一个字符的矩形当成光标返回。这种"假光标"只能制造错位。
    None
}

/// 只认宽度 ≤ 4px 的矩形：那是插入点，不是选区。
unsafe fn caret_rect_of_range(range: &IUIAutomationTextRange) -> Option<(i32, i32, i32, i32)> {
    let sa = range.GetBoundingRectangles().ok()?;
    for (x, y, w, h) in read_rects(sa) {
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
            continue;
        }
        // 宽 > 4 = 选中了一段文字（或整行），不是光标
        if w < 0.0 || w > 4.0 || !(6.0..=80.0).contains(&h) {
            continue;
        }
        let (l, t) = (x.round() as i32, y.round() as i32);
        let (r, b) = (l + 1, (y + h).round() as i32);
        if sane(l, t, r, b) {
            return Some((l, t, r, b));
        }
    }
    None
}

/// 光标必须落在控件自己的矩形里（允许 8px 误差），否则是别处来的脏数据。
fn inside_field(field: windows::Win32::Foundation::RECT, r: (i32, i32, i32, i32)) -> bool {
    let m = 8;
    r.0 >= field.left - m && r.1 >= field.top - m && r.2 <= field.right + m && r.3 <= field.bottom + m
}

/// 这个矩形像不像"一个输入框"：整页、整个编辑器、整块文档都拒绝。
fn field_is_sane(rc: windows::Win32::Foundation::RECT) -> bool {
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    (60..=2400).contains(&w) && (12..=400).contains(&h)
}

fn sane(l: i32, t: i32, r: i32, b: i32) -> bool {
    let (w, h) = (r - l, b - t);
    (0..=8).contains(&w) && (6..=200).contains(&h)
        && l > -20_000 && t > -20_000 && l < 40_000 && t < 40_000
}

/// 读 `GetBoundingRectangles` 返回的 SAFEARRAY（每 4 个 double 一个矩形）。
unsafe fn read_rects(sa: *mut windows::Win32::System::Com::SAFEARRAY) -> Vec<(f64, f64, f64, f64)> {
    if sa.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
    if SafeArrayAccessData(sa, &mut data).is_ok() {
        let lb = SafeArrayGetLBound(sa, 1).unwrap_or(0);
        let ub = SafeArrayGetUBound(sa, 1).unwrap_or(-1);
        let n = (ub - lb + 1).max(0) as usize;
        if !data.is_null() && n >= 4 {
            let vals = std::slice::from_raw_parts(data as *const f64, n);
            // 不足 4 个 double 的尾巴由 as_chunks 的余数切片接住，和 chunks_exact 一样丢掉
            for c in vals.as_chunks::<4>().0 {
                out.push((c[0], c[1], c[2], c[3]));
            }
        }
        let _ = SafeArrayUnaccessData(sa);
    }
    let _ = SafeArrayDestroy(sa);
    out
}

/// 诊断：把 UIA 每一步的结果摊开（`--tip-probe` 用）。
pub fn probe(fg: HWND) -> String {
    let Some(uia) = automation() else {
        return "UIA 创建失败".into();
    };
    let mut fg_pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut fg_pid)) };
    let mut out = String::new();
    unsafe {
        match uia.ElementFromHandle(fg) {
            Ok(el) => {
                out.push_str(&describe(&el));
            }
            Err(e) => out.push_str(&format!("ElementFromHandle 失败({e}); ")),
        }
        match uia.GetFocusedElement() {
            Ok(el) => {
                out.push_str("焦点 ");
                out.push_str(&describe(&el));
                // 探针从终端启动时，焦点会被终端抢走：这时"无 TextPattern / type=Document"
                // 是探针自己的假象，不代表目标应用里也没有光标。说出来，免得误判。
                let pid = el.CurrentProcessId().unwrap_or(-1) as u32;
                if fg_pid != 0 && pid != fg_pid {
                    out.push_str("【焦点不在此窗口（探针抢走了焦点）：请回到目标窗口按 Ctrl+Alt+I，或用 --tip-run 观察】 ");
                }
                let pat = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId);
                match pat {
                    Ok(p) => match p.GetSelection() {
                        Ok(sel) => {
                            let n = sel.Length().unwrap_or(0);
                            out.push_str(&format!("选区数={n}; "));
                            for i in 0..n.min(2) {
                                if let Ok(r) = sel.GetElement(i) {
                                    if let Ok(sa) = r.GetBoundingRectangles() {
                                        out.push_str(&format!("矩形={:?}; ", read_rects(sa)));
                                    }
                                    let _ = r.ExpandToEnclosingUnit(TextUnit_Character);
                                    if let Ok(sa) = r.GetBoundingRectangles() {
                                        out.push_str(&format!("扩展单字矩形={:?}; ", read_rects(sa)));
                                    }
                                }
                            }
                        }
                        Err(e) => out.push_str(&format!("GetSelection 失败({e}); ")),
                    },
                    Err(e) => out.push_str(&format!("无 TextPattern({e}); ")),
                }
            }
            Err(e) => out.push_str(&format!("GetFocusedElement 失败({e}); ")),
        }
    }
    out
}

unsafe fn describe(el: &IUIAutomationElement) -> String {
    let name = el.CurrentName().map(|s| s.to_string()).unwrap_or_default();
    let pid = el.CurrentProcessId().unwrap_or(-1);
    let ctype = el.CurrentControlType().map(|c| c.0).unwrap_or(-1);
    let rc = el.CurrentBoundingRectangle();
    format!("name={name:?} pid={pid} type={ctype} rc={rc:?}; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::RECT;

    #[test]
    fn a_real_input_box_is_accepted_but_a_whole_page_is_not() {
        // 聊天输入框、单行搜索框：都是"像一个输入框"的尺寸
        assert!(field_is_sane(RECT { left: 881, top: 1237, right: 2010, bottom: 1301 }));
        assert!(field_is_sane(RECT { left: 100, top: 500, right: 700, bottom: 528 }));
        // 整页 / 整个编辑器 / 太小的装饰元素一律拒绝
        assert!(!field_is_sane(RECT { left: -8, top: -8, right: 2568, bottom: 1400 }));
        assert!(!field_is_sane(RECT { left: 0, top: 0, right: 20, bottom: 10 }));
    }

    #[test]
    fn input_box_cache_is_longer_than_caret_cache() {
        // 输入框矩形只在窗口移动/缩放时变，没必要每 150ms 跨进程问一次
        let caret = InputPoint::Caret((10, 10, 11, 30));
        let field = InputPoint::Field(RECT { left: 0, top: 0, right: 600, bottom: 60 });
        assert!(field.cache_ttl() > caret.cache_ttl());
        assert_eq!(caret.cache_ttl(), Duration::from_millis(150));
        assert_eq!(field.cache_ttl(), Duration::from_millis(300));
    }
}
