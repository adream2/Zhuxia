//! 设置面板：快速预览（开关 + 窗口尺寸上限）。

use serde_json::{json, Value};

// 本模块与外部队同名：显式指向 crate，否则 `use super::*` 会把它导成自己
use ::quicklook;

use super::*;

/// 快速预览那一段的视图。
pub(crate) fn quicklook_view() -> Value {
    let c = zx_core::cfg::cfg().quicklook();
    json!({
        "enabled": c.enabled,
        "maxWidth": c.max_width,
        "maxHeight": c.max_height,
    })
}

/// 只改 `quicklook` 段；开关翻转时即时装/停钩子与浮窗。
#[tauri::command]
pub(crate) fn quicklook_patch(patch: Value) -> Value {
    patch_section(|s| &mut s.quicklook, patch, quicklook_view, || {
        let on = zx_core::cfg::cfg().quicklook().enabled;
        quicklook::set_enabled(on);
    })
}
