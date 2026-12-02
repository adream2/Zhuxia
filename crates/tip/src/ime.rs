//! 输入法状态读取。
//!
//! 难点在**跨进程**：`ImmGetContext` 的窗口必须属于调用线程，直接拿前台窗口
//! 的句柄去问，十有八九拿到空上下文。所以按可靠性排了两条路：
//!
//! 1. `ImmGetDefaultIMEWnd(hwnd)` + `WM_IME_CONTROL / IMC_GETCONVERSIONMODE`：
//!    目标线程的默认 IME 窗口会把当前转换模式回给我们，**跨进程合法**，
//!    且带 40ms 超时 + `SMTO_ABORTIFHUNG`，目标卡死也不会拖住我们。
//! 2. 临时 `AttachThreadInput` 到自己线程再 `ImmGetContext`：第 1 条拿不到时兜底；
//!    只在目标没挂起时附加，附完立刻脱开。
//!
//! 全失败返回 None —— 调用方只显示锁定键，不猜中/英。
//! 任何一步都不 panic：目标可能是 32 位、提权、无 IME 的控制台或游戏。

use windows::Win32::Foundation::{
    GetLastError, SetLastError, BOOL, ERROR_SUCCESS, HWND, LPARAM, WPARAM,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::Ime::{
    ImmGetContext, ImmGetConversionStatus, ImmGetDefaultIMEWnd, ImmReleaseContext,
    IME_CMODE_FULLSHAPE, IME_CMODE_NATIVE, IME_CMODE_SYMBOL, IME_CONVERSION_MODE, IME_SENTENCE_MODE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, IsHungAppWindow, SendMessageTimeoutW, SMTO_ABORTIFHUNG,
    WM_IME_CONTROL,
};

/// `WM_IME_CONTROL` 的 `IMC_GETCONVERSIONMODE`（windows crate 没导出这些常量）。
const IMC_GETCONVERSIONMODE: usize = 0x0001;
/// IME 是否"打开"。**中/英看的是它**，不是转换模式里的 NATIVE 位——
/// 实测（微软拼音 + Edge）：切到英文时转换模式仍是 0x1，只有打开状态从 1 变 0。
const IMC_GETOPENSTATUS: usize = 0x0005;

/// 一份最小可用的输入法状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImeState {
    /// 中文（日文假名也算 native，但对中文用户来说就是"中"）
    pub native: bool,
    /// 全角
    pub full_shape: bool,
    /// 中文标点（IME_CMODE_SYMBOL）
    pub punct: bool,
}

/// 查前台窗口的输入法状态。两条路都失败才返回 None。
pub fn query(fg: HWND) -> Option<ImeState> {
    if fg.is_invalid() {
        return None;
    }
    if let Some(s) = via_ime_window(fg) {
        return Some(s);
    }
    via_attached_context(fg)
}

fn state_from_mode(bits: u32) -> ImeState {
    ImeState {
        native: bits & IME_CMODE_NATIVE.0 != 0,
        full_shape: bits & IME_CMODE_FULLSHAPE.0 != 0,
        punct: bits & IME_CMODE_SYMBOL.0 != 0,
    }
}

/// 给 IME 窗口发一条 `WM_IME_CONTROL`，带超时。`None` = 问不到。
fn ime_msg(w: HWND, what: usize) -> Option<usize> {
    unsafe {
        let mut out: usize = 0;
        // 清掉上一次的错误码：SendMessageTimeout 成功时不会主动清零
        SetLastError(ERROR_SUCCESS);
        let r = SendMessageTimeoutW(
            w,
            WM_IME_CONTROL,
            WPARAM(what),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            40,
            Some(&mut out),
        );
        // 返回 0 也可能是合法答案（英文/关闭），所以用错误码区分"回来了"与"超时"
        if r.0 != 0 || GetLastError() == ERROR_SUCCESS {
            Some(out)
        } else {
            None
        }
    }
}

/// 路 1：问目标线程的默认 IME 窗口。
///
/// 中/英取 `IMC_GETOPENSTATUS`（1=中文，0=英文）；全角/标点仍看转换模式。
/// 两者都问不到才返回 None。
fn via_ime_window(fg: HWND) -> Option<ImeState> {
    unsafe {
        let w = ImmGetDefaultIMEWnd(fg);
        if w.is_invalid() {
            return None;
        }
        let open = ime_msg(w, IMC_GETOPENSTATUS);
        // 打开状态都问不到（多半是目标卡住/超时），就别再等第二条消息了
        let mode = if open.is_some() { ime_msg(w, IMC_GETCONVERSIONMODE) } else { None };
        if open.is_none() && mode.is_none() {
            return None;
        }
        let mode = mode.unwrap_or(0) as u32;
        // 没有打开状态时退回 NATIVE 位（老式 IMM 输入法只有这一个信号）
        let native = match open {
            Some(v) => v != 0,
            None => mode & IME_CMODE_NATIVE.0 != 0,
        };
        Some(ImeState {
            native,
            // 英文状态下全角/标点没有意义，别把上一轮的中文状态挂出来
            full_shape: native && mode & IME_CMODE_FULLSHAPE.0 != 0,
            punct: native && mode & IME_CMODE_SYMBOL.0 != 0,
        })
    }
}

/// 路 2：临时把输入队列附加到前台线程，再取它窗口的 IME 上下文。
fn via_attached_context(fg: HWND) -> Option<ImeState> {
    unsafe {
        // 目标不响应消息时绝不附加：AttachThreadInput 会把我们的队列一起挂死
        if IsHungAppWindow(fg).as_bool() {
            return None;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        if tid == 0 {
            return None;
        }
        let me = GetCurrentThreadId();
        if tid == me {
            return context_state(fg);
        }
        let attached = AttachThreadInput(me, tid, BOOL(1)).as_bool();
        let state = context_state(fg);
        if attached {
            let _ = AttachThreadInput(me, tid, BOOL(0));
        }
        state
    }
}

fn context_state(fg: HWND) -> Option<ImeState> {
    unsafe {
        let himc = ImmGetContext(fg);
        if himc.is_invalid() {
            return None;
        }
        let mut conv = IME_CONVERSION_MODE(0);
        let mut sentence = IME_SENTENCE_MODE(0);
        let ok = ImmGetConversionStatus(himc, Some(&mut conv), Some(&mut sentence)).as_bool();
        // 无论成功与否都要还回去：漏一次就是目标进程里泄漏一个上下文引用
        let _ = ImmReleaseContext(fg, himc);
        if !ok {
            return None;
        }
        Some(state_from_mode(conv.0))
    }
}

/// 诊断用：把每条路的结果都摊开（`--tip-probe` 输出）。
pub fn probe_report(fg: HWND) -> String {
    if fg.is_invalid() {
        return "前台窗口无效".into();
    }
    unsafe {
        let ime_wnd = ImmGetDefaultIMEWnd(fg);
        let mut out: usize = 0;
        SetLastError(ERROR_SUCCESS);
        let r = SendMessageTimeoutW(
            ime_wnd,
            WM_IME_CONTROL,
            WPARAM(IMC_GETCONVERSIONMODE),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            40,
            Some(&mut out),
        );
        let err = GetLastError();
        let open = ime_msg(ime_wnd, IMC_GETOPENSTATUS);
        let _ = &open;
        let tid = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        // tid == 0 / 等于自己时不该附加（AttachThreadInput 拿线程 0 是无效调用）
        let attached = tid != 0 && tid != me && AttachThreadInput(me, tid, BOOL(1)).as_bool();
        let raw = context_state(fg);
        if attached {
            let _ = AttachThreadInput(me, tid, BOOL(0));
        }
        format!(
            "默认IME窗={:?} IME控制 返回={} 模式=0x{:X} 错误={:?} 打开状态={:?} | 附加线程={} 上下文模式={:?} | 结论={:?}",
            ime_wnd,
            r.0,
            out,
            err,
            open,
            attached,
            raw,
            query(fg)
        )
    }
}
