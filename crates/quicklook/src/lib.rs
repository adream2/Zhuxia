//! 快速预览（第九模块）：资源管理器里选中文件按空格 → 弹原生预览浮窗。
//!
//! 交互对齐 QuickLook：
//! - 空格开关；Esc 关；`←→↑↓` 同目录切换；Enter 用默认程序打开；
//! - 滚轮：图片缩放 / 文本与目录滚动 / PDF 翻页 / 媒体调音量；
//! - 拖动平移图片，双击回适配，F11 全屏；
//! - Ctrl+C 复制路径，Ctrl+E 在资源管理器定位，M 静音，Shift+←→ 快进退；
//! - 点窗外任意处收起（鼠标钩子只看预览窗开着的那段时间）。
//!
//! 技术路线（全部走系统自带组件，零第三方渲染库，Win10 / Win11 通用）：
//!
//! | 环节 | 实现 |
//! |---|---|
//! | 触发 | 独立 `WH_KEYBOARD_LL`（纪律同按键回显：回调里只取键 + 查前台类名/焦点 + PostMessage） |
//! | 选中项 | `IShellWindows → IWebBrowser2 → IShellBrowser → IFolderView2`（COM，STA 工作线程） |
//! | 绘制 | `zx-ui` Canvas（GDI+ 离屏 + `blit`），窗口非分层，视频由 EVR 画进子窗口 |
//! | 图片 | `zx-media` 解码（PNG/JPEG/WebP），BMP/GIF/TIFF/ICO 走 GDI+ |
//! | PDF | WinRT `Windows.Data.Pdf`（Win10 自带），逐页渲染，PgUp/PgDn 翻页 |
//! | 音视频 | MFPlay：`MFPCreateMediaPlayer`，视频进子窗口，音频只出声 |
//! | 压缩包 | `zip` 列目录（zip/jar/apk/ipa…），rar/7z 不支持 |
//! | 文件夹 | 目录项列表（目录在前，最多 800 项） |
//! | 兜底 | 图标 + 名称 + 类型 + 大小 + 修改时间的元信息卡 |
//!
//! 模块边界沿用宿主约定：只暴露 `start()`，不 `use` 其它业务模块。

pub mod hook;
pub mod info;
pub mod media;
pub mod mouse_hook;
pub mod office;
pub mod pdf;
pub mod render;
pub mod preview_handler;
pub mod props;
pub mod selection;
pub mod syntax;
pub mod svg;
pub mod text;
pub mod thumbnail;
pub mod wic;
pub mod window;

/// 窗口线程与钩子线程之间的消息。挂在 `WM_APP`（0x8000）段，与宿主其它模块错开。
const WM_APP: u32 = 0x8000;
pub const WM_QL_OPEN: u32 = WM_APP + 300; // wparam = Explorer 前台 HWND，打开并预览选中项
pub const WM_QL_CLOSE: u32 = WM_APP + 301; // 收起浮窗
pub const WM_QL_NAV: u32 = WM_APP + 302; // lparam = ±1，同目录上一个 / 下一个
pub const WM_QL_CONTENT: u32 = WM_APP + 303; // wparam = 代次，lparam = Box<Content>
pub const WM_QL_RESIZE: u32 = WM_APP + 304; // lparam = Box<(w, h)>，视频理想尺寸
pub const WM_QL_ACTION: u32 = WM_APP + 305; // wparam = 1，Enter：用默认程序打开当前文件
pub const WM_QL_OPENED: u32 = WM_APP + 306; // wparam = 代次，lparam = Box<OpenResult>（选区+首帧）
pub const WM_QL_ABORT: u32 = WM_APP + 307; // 工作线程没取到选中项：静默收起
pub const WM_QL_MEDIA: u32 = WM_APP + 308; // wparam = 代次，lparam = Box<(is_video, Arc<Player>)>
pub const WM_QL_KEY: u32 = WM_APP + 309; // wparam = vk，lparam = 修饰键位（bit0 Ctrl / bit1 Shift）

/// 宿主启动时调用。关掉配置就什么都不装（不占线程、不占钩子）。
pub fn start() {
    if !zx_core::cfg::cfg().quicklook().enabled {
        zx_core::log::info("快速预览模块已关闭（设置 → 快速预览）");
        return;
    }
    install();
}

/// 设置页开关切换：开着就补装（幂等），关掉就把浮窗收起来、钩子静默。
pub fn set_enabled(on: bool) {
    if on {
        install();
        hook::refresh_enabled();
    } else {
        window::post_close();
        hook::refresh_enabled();
    }
}

fn install() {
    zx_ui::painter::init_gdiplus();
    window::start();
    hook::start();
    mouse_hook::start();
    zx_core::log::info("快速预览模块已就绪（资源管理器按空格预览）");
}
