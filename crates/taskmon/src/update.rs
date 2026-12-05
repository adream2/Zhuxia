//! 启动时检查更新：读 GitHub Releases，与编译版本比较。
//!
//! 发布与更新只有**一个**来源（GitHub，写死在 `zx_core::cfg::UPDATE_API`）。
//! 曾经的"镜像前缀"已移除：镜像能同时替换安装包与哈希文件，而更新结果是提权执行，
//! 详见 `zx_core::update` 模块注释。
//!
//! 这里只做**后台检查 + 提醒**：找到新版本就弹一次卡片，真正的下载 / 校验 / 安装
//! 在设置面板里做（那里能显示进度、失败原因与重试）。检查失败写日志，
//! 不打扰用户——启动时弹一个"检查更新失败"只会让人烦；手动检查在设置页有完整错误。
//!
//! `updateCheckEnabled: false` 仍然可以整体关掉检查。

use std::sync::Mutex;

/// 待提醒的新版本。UI 线程取走后弹卡片。
#[derive(Clone, Debug)]
pub struct Ready {
    /// 去掉 `v` 的版本号（`0.0.6`）
    pub version: String,
    /// 原始 tag（`v0.0.6`），用于"不再提醒"
    pub tag: String,
    /// Release 页面
    pub page: String,
}

static PENDING: Mutex<Option<Ready>> = Mutex::new(None);

/// 在后台线程查一次；有新版本时把版本信息放进 PENDING，由 UI 线程弹提醒。
pub fn check_async(notify_hwnd: isize) {
    if !zx_core::cfg::cfg().update_check() {
        return;
    }
    std::thread::Builder::new()
        .name("zx-update".into())
        .spawn(move || {
            let rel = match zx_core::update::check() {
                Ok(r) => r,
                Err(e) => {
                    // 启动检查失败不弹窗：网络不通是常态（机场没开、公司网墙）。
                    // 用户想确认时到「设置 → 通用 → 检查更新」能看到完整原因。
                    zx_core::log::warn(format!("启动检查更新失败：{e}"));
                    return;
                }
            };
            if !zx_core::update::is_newer(&rel.tag, env!("CARGO_PKG_VERSION")) {
                zx_core::log::info(format!("已是最新版本（{}）", rel.tag));
                return;
            }
            if zx_core::cfg::cfg().ignored_update_version.as_deref() == Some(rel.tag.as_str()) {
                zx_core::log::info(format!("{} 已被用户忽略", rel.tag));
                return;
            }
            let ready = Ready {
                version: rel.version.clone(),
                tag: rel.tag.clone(),
                page: zx_core::update::page_url(Some(&rel)),
            };
            zx_core::log::info(format!(
                "发现新版本 {}（当前 {}）",
                rel.tag,
                env!("CARGO_PKG_VERSION")
            ));
            if let Ok(mut g) = PENDING.lock() {
                *g = Some(ready);
            }
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    windows::Win32::Foundation::HWND(notify_hwnd as *mut _),
                    zx_ui::window::WM_APP_UPDATE_READY,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
        })
        .ok();
}

/// UI 线程：取走待提醒的版本。
pub fn take() -> Option<Ready> {
    PENDING.lock().ok().and_then(|mut g| g.take())
}
