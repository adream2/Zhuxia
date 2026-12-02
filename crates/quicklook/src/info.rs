//! 元信息卡：渲染不支持 / 失败时的兜底视图。
//!
//! 图标与类型描述用 `SHGetFileInfoW`（`SHGFI_USEFILEATTRIBUTES`：文件不存在也
//! 按扩展名给系统默认图标与类型名）。文件夹预览也走这里（附子项计数）。

use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Shell::{
    SHGFI_ICON, SHGFI_LARGEICON, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
    SHFILEINFOW,
};

use crate::render::Content;

/// 信息卡的静态内容。icon 是 HICON（原始句柄，窗口线程画完由 Drop 兜底销毁）。
pub struct InfoCard {
    pub name: String,
    pub type_desc: String,
    pub size_line: String,
    pub modified: String,
    pub items: Option<usize>, // 文件夹：子项数
    pub icon: isize,
    pub note: String, // 失败原因（图片解码失败之类）；空 = 正常兜底
}

impl Drop for InfoCard {
    fn drop(&mut self) {
        if self.icon != 0 {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(
                    windows::Win32::UI::WindowsAndMessaging::HICON(self.icon as *mut core::ffi::c_void),
                );
            }
        }
    }
}

/// 兜底入口。`note` 非空时会在卡上显示失败原因。
pub fn of_path(path: &Path, note: &str) -> Content {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());

    let meta = std::fs::metadata(path);
    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);

    let (mut size_line, modified) = match &meta {
        Ok(m) => (fmt_size(m.len()), fmt_modified(m)),
        Err(_) => ("大小未知".into(), String::new()),
    };
    let mut items: Option<usize> = None;
    if is_dir {
        items = std::fs::read_dir(path).ok().map(|rd| rd.filter_map(|e| e.ok()).count());
        size_line = format!("文件夹 · {} 项", items.unwrap_or(0));
    }

    // 图标与类型名（按扩展名兜底：文件刚被占用/不存在也能给默认图标）
    let wpath: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    let mut shfi = SHFILEINFOW::default();
    let flags = SHGFI_ICON | SHGFI_LARGEICON | SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES;
    let attr = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    let (mut icon, mut type_desc) = (0isize, String::new());
    unsafe {
        if SHGetFileInfoW(
            PCWSTR(wpath.as_ptr()), attr, Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32, flags,
        ) != 0
        {
            icon = shfi.hIcon.0 as isize;
            let len = shfi.szTypeName.iter().position(|&c| c == 0).unwrap_or(0);
            type_desc = String::from_utf16_lossy(&shfi.szTypeName[..len]);
        }
    }

    Content::Info(InfoCard {
        name,
        type_desc,
        size_line,
        modified,
        items,
        icon,
        note: note.to_string(),
    })
}

/// 字节数 → 可读大小。
pub fn fmt_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// 修改时间 → 本地时间字符串（FileTime → SYSTEMTIME → 本地时区）。
fn fmt_modified(m: &std::fs::Metadata) -> String {
    use std::time::UNIX_EPOCH;
    use windows::Win32::Foundation::SYSTEMTIME;

    let sys = match m.modified() {
        Ok(t) => t,
        Err(_) => return String::new(),
    };
    let secs = match sys.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs(),
        Err(_) => return String::new(),
    };
    // Unix 秒 → FILETIME（1601 起的 100ns 间隔）
    const EPOCH_DIFF: u64 = 11_644_473_600;
    let ft = FILETIME {
        dwLowDateTime: ((secs + EPOCH_DIFF).saturating_mul(10_000_000) & 0xFFFF_FFFF) as u32,
        dwHighDateTime: ((secs + EPOCH_DIFF).saturating_mul(10_000_000) >> 32) as u32,
    };
    unsafe {
        let mut st_utc = SYSTEMTIME::default();
        if FileTimeToSystemTime(&ft, &mut st_utc).is_err() {
            return String::new();
        }
        let mut st_local = SYSTEMTIME::default();
        if SystemTimeToTzSpecificLocalTime(None, &st_utc, &mut st_local).is_err() {
            return String::new();
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            st_local.wYear, st_local.wMonth, st_local.wDay, st_local.wHour, st_local.wMinute
        )
    }
}

#[cfg(test)]
mod tests {
    use super::fmt_size;

    #[test]
    fn sizes_are_human() {
        assert_eq!(fmt_size(0), "0 B");
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(2048), "2.0 KB");
        assert_eq!(fmt_size(5 * 1024 * 1024), "5.0 MB");
    }
}
