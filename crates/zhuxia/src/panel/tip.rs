//! 设置面板：输入法提示（ImTip 式）。
//!
//! 只改 `settings.yaml → tip` 那一段；常驻进程 1 秒内轮询到 mtime 变化后自己生效，
//! 不需要重启，也不需要面板认识提示窗。

use serde_json::{json, Value};

use super::*;

#[tauri::command]
pub(crate) fn tip_patch(patch: Value) -> Value {
    patch_section(|s| &mut s.tip, patch, tip_view, || {})
}

/// 让常驻进程立刻显示一次：面板是独立进程，用运行目录里的请求文件当信号
/// （与 `panel-page.txt` 同一套路；常驻侧只认 10 秒内的新请求）。
#[tauri::command]
pub(crate) fn tip_preview() -> bool {
    if !taskmon::runtime::instance_alive() {
        return false;
    }
    let path = zx_core::cfg::run_dir().join("tip-show.txt");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    match std::fs::write(&path, stamp.to_string()) {
        Ok(()) => true,
        Err(e) => {
            zx_core::log::warn(format!("输入法提示：写入显示请求失败（{e}）"));
            false
        }
    }
}

/// 常驻进程每 5 秒写的运行状态（面板看不到钩子/窗口）。
fn tip_runtime() -> (bool, bool) {
    let path = zx_core::cfg::run_dir().join("tip-status.txt");
    let Ok(text) = std::fs::read_to_string(path) else { return (false, false) };
    let mut window = false;
    let mut hook = false;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("window=") {
            window = v.trim() == "true";
        } else if let Some(v) = line.strip_prefix("hook=") {
            hook = v.trim() == "true";
        }
    }
    (window, hook)
}

pub(crate) fn tip_view() -> Value {
    let c = zx_core::cfg::cfg().tip();
    let (window, hook) = tip_runtime();
    let hk = zx_core::hotkey::read("tip");
    let hk = zx_core::hotkey::find(&hk, 1);
    json!({
        "enabled": c.enabled,
        "showIme": c.show_ime,
        "showShape": c.show_shape,
        "showPunct": c.show_punct,
        "showLocks": c.show_locks,
        // 显示方式：sticky = 贴光标常驻；flash = 变化时闪一下
        "mode": if c.sticky { "sticky" } else { "flash" },
        "cornerFallback": c.corner_fallback,
        "anchor": c.anchor,
        "follow": c.follow,
        "position": c.position,
        "durationMs": c.duration_ms,
        "fontSize": c.font_size,
        "hotkey": c.hotkey,
        "hotkeyActive": hk.map(|s| s.active.clone()).unwrap_or_default(),
        "hotkeyError": hk.map(|s| s.error.clone()).unwrap_or_default(),
        "hotkeyWarning": zx_core::hotkey::conflict_hint(&c.hotkey).unwrap_or(""),
        "runtime": {
            "alive": taskmon::runtime::instance_alive(),
            "window": window,
            "hook": hook,
        },
    })
}
