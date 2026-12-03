//! 不依赖 Office / WPS 的办公文档渲染。
//!
//! 思路：OOXML（docx/xlsx/pptx）本质是 ZIP + XML，直接解析出"段落 / 表格 / 幻灯片"
//! 再用 GDI 画到 DIB 上。全程内存操作，几十毫秒出图——比启动 Office 快两个数量级，
//! 而且不需要用户装任何东西。
//!
//! 只做**只读预览**：不追求与 Word 完全一致的排版（浮动图、文本框、分栏、域代码都不管），
//! 目标是"一眼看清内容"。
//!
//! 老的二进制格式（doc / xls / ppt）不在这里：它们是 OLE 复合文档 + 私有二进制结构，
//! 自研解析不现实，走信息卡。

mod docx;
mod pptx;
mod xlsx;

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW, GetDC,
    ReleaseDC, SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_RIGHT, DT_WORDBREAK, FW_BOLD,
    FW_NORMAL, HDC, HGDIOBJ, OUT_TT_PRECIS, TRANSPARENT,
};

/// quick-xml 0.42 起，`&amp;` 这类引用不再是 Text 里的一段，而是单独的
/// `Event::GeneralRef`。预览只要纯文本，这里把字符引用和预定义实体还原；
/// 认不出的实体按原文保留，免得把内容吞掉。
fn push_ref(out: &mut String, r: &quick_xml::events::BytesRef<'_>) {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        out.push(c);
    } else if let Some(s) = quick_xml::escape::resolve_predefined_entity(r.as_ref()) {
        out.push_str(s);
    } else {
        out.push('&');
        out.push_str(r.as_ref());
        out.push(';');
    }
}

use crate::render::Content;

/// 目标渲染宽度（A4 竖直，96 dpi ≈ 794 px）。
pub(crate) const PAGE_W: i32 = 794;
/// 左右页边距。
pub(crate) const MARGIN: i32 = 64;
/// 内容最大高度，超过就截断（避免超长文档吃内存）。
const MAX_H: i32 = 12000;
/// A4 页面高度（96 dpi）。
pub(crate) const PAGE_H: i32 = 1123;

pub fn load(path: &Path) -> Option<Content> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "docx" | "docm" => docx::load(path),
        "xlsx" | "xlsm" => xlsx::load(path),
        "pptx" | "pptm" => pptx::load(path),
        _ => None,
    }
}

/// 能否由内置渲染器处理（决定走"内置"还是信息卡）。
pub fn supports(path: &Path) -> bool {
    matches!(
        path.extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
            .as_str(),
        "docx" | "docm" | "xlsx" | "xlsm" | "pptx" | "pptm"
    )
}

/// 单个包内条目的大小上限：`document.xml` 正常几百 KB，超过就是异常文件。
///
/// ZIP 头里的 `size` 可以撒谎（压缩比极高），所以既看声明值、也用 `take` 兜住实际读取量，
/// 否则一个 1 KB → 1 GB 的条目会把进程撑爆。
const MAX_ENTRY: u64 = 64 * 1024 * 1024;

/// 从 OOXML 包里取一个条目（`word/document.xml` 之类）。
pub(crate) fn read_entry(path: &Path, name: &str) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut zip = zip::ZipArchive::new(file).ok()?;
    let entry = zip.by_name(name).ok()?;

    let declared = entry.size();
    if declared > MAX_ENTRY {
        return None;
    }

    let mut buf = Vec::with_capacity(declared.min(MAX_ENTRY) as usize);
    entry.take(MAX_ENTRY + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_ENTRY {
        return None;
    }
    Some(buf)
}

/// 列出包里以某前缀开头的条目名（幻灯片要用）。
pub(crate) fn list_entries(path: &Path, prefix: &str) -> Vec<String> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(zip) = zip::ZipArchive::new(file) else {
        return Vec::new();
    };
    let mut out: Vec<String> = zip
        .file_names()
        .filter_map(|n| n.ok())
        .filter(|n| n.starts_with(prefix))
        .map(|n| n.to_string())
        .collect();
    out.sort();
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Center,
    Right,
}

/// 一段文字的绘制参数。
pub(crate) struct Font {
    pub px: i32,
    pub bold: bool,
    pub color: u32,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            px: 16,
            bold: false,
            color: 0x1D1D1F,
        }
    }
}

/// 离屏画布：DIB + GDI，最后转成非预乘 RGBA。
pub(crate) struct Canvas {
    hdc: HDC,
    hbmp: windows::Win32::Graphics::Gdi::HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub w: u32,
    pub h: u32,
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Option<Self> {
        unsafe {
            let screen = GetDC(None);
            let hdc = CreateCompatibleDC(screen);
            ReleaseDC(None, screen);

            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // 顶朝下
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(hdc, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                return None;
            }
            let old = SelectObject(hdc, HGDIOBJ(hbmp.0));

            let canvas = Self {
                hdc,
                hbmp,
                old,
                bits: bits as *mut u8,
                w,
                h,
            };
            canvas.fill(0xFFFFFF);
            SetBkMode(hdc, TRANSPARENT);
            Some(canvas)
        }
    }

    /// 用 BGRA 值填满整块。纯白（0xFFFFFF）走 memset，比逐像素快一个量级。
    pub fn fill(&self, rgb: u32) {
        let len = self.w as usize * self.h as usize * 4;
        unsafe {
            if rgb == 0xFFFFFF {
                std::ptr::write_bytes(self.bits, 0xFF, len);
                return;
            }
            let b = (rgb & 0xFF) as u8;
            let g = ((rgb >> 8) & 0xFF) as u8;
            let r = ((rgb >> 16) & 0xFF) as u8;
            let ptr = self.bits;
            for i in 0..(self.w as usize * self.h as usize) {
                *ptr.add(i * 4) = b;
                *ptr.add(i * 4 + 1) = g;
                *ptr.add(i * 4 + 2) = r;
                *ptr.add(i * 4 + 3) = 255;
            }
        }
    }

    /// 测量一段文字在给定宽度内的高度（自动换行）。
    pub fn measure(&self, text: &str, width: i32) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let mut wide = to_wide(text);
        let mut rc = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: MAX_H,
        };
        unsafe {
            DrawTextW(
                self.hdc,
                &mut wide,
                &mut rc,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
            );
        }
        (rc.bottom - rc.top).max(0)
    }

    pub fn draw_text(&self, text: &str, x: i32, y: i32, width: i32, font: &Font, align: Align) {
        if text.is_empty() {
            return;
        }
        let hfont = cached_font(font.px, font.bold);
        if hfont.0.is_null() {
            return;
        }
        unsafe {
            let old_font = SelectObject(self.hdc, HGDIOBJ(hfont.0));
            // GDI 的 COLORREF 是 0x00BBGGRR，我们内部存的是 0xRRGGBB
            SetTextColor(
                self.hdc,
                windows::Win32::Foundation::COLORREF(rgb_to_colorref(font.color)),
            );

            let mut wide = to_wide(text);
            let mut rc = windows::Win32::Foundation::RECT {
                left: x,
                top: y,
                right: x + width,
                bottom: y + MAX_H,
            };
            let fmt: DRAW_TEXT_FORMAT = DT_WORDBREAK
                | DT_NOPREFIX
                | match align {
                    Align::Center => DT_CENTER,
                    Align::Right => DT_RIGHT,
                    Align::Left => DRAW_TEXT_FORMAT(0),
                };
            DrawTextW(self.hdc, &mut wide, &mut rc, fmt);

            SelectObject(self.hdc, old_font);
        }
    }

    /// 画一条 1px 线（表格网格用）。
    pub fn line(&self, x1: i32, y1: i32, x2: i32, y2: i32, rgb: u32) {
        use windows::Win32::Foundation::COLORREF;
        use windows::Win32::Graphics::Gdi::{CreatePen, LineTo, MoveToEx, PS_SOLID};
        unsafe {
            let pen = CreatePen(PS_SOLID, 1, COLORREF(rgb_to_colorref(rgb)));
            if pen.0.is_null() {
                return;
            }
            let old = SelectObject(self.hdc, HGDIOBJ(pen.0));
            let _ = MoveToEx(self.hdc, x1, y1, None);
            let _ = LineTo(self.hdc, x2, y2);
            SelectObject(self.hdc, old);
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }

    /// 把一段 **BGRA** 位图缩放着画到画布上（文档里内嵌的图片）。
    ///
    /// 要求调用方事先排成 BGRA：`StretchDIBits` 直接从这块内存采样，
    /// 每张图再拷一份 3 MB 的 buffer 纯属浪费。GDI 不管 alpha，透明像素也应由调用方
    /// 合成到白底（`wic::decode_bytes(bytes, true)` 做了）。
    #[allow(clippy::too_many_arguments)]
    pub fn draw_bgra(&self, buf: &[u8], sw: u32, sh: u32, x: i32, y: i32, w: i32, h: i32) -> bool {
        use windows::Win32::Graphics::Gdi::{StretchDIBits, BI_RGB, DIB_RGB_COLORS, SRCCOPY};

        if sw == 0 || sh == 0 || w <= 0 || h <= 0 || buf.len() < (sw as usize) * (sh as usize) * 4 {
            return false;
        }

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: sw as i32,
                biHeight: -(sh as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        unsafe {
            StretchDIBits(
                self.hdc,
                x,
                y,
                w,
                h,
                0,
                0,
                sw as i32,
                sh as i32,
                Some(buf.as_ptr() as *const _),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            ) != 0
        }
    }

    /// 收尾：把 DIB 的像素直接拷出来（**BGRA**，GDI 原生顺序）。
    ///
    /// 不转 RGBA：调用方是 PNG 编码器，它同样吃 BGRA。之前这里逐像素转 RGBA、
    /// 编码器再转回 BGRA，一页 3.5 MB 白跑两遍。
    pub fn finish_bgra(mut self) -> (u32, u32, Vec<u8>) {
        let len = (self.w as usize) * (self.h as usize) * 4;
        let mut out = vec![0u8; len];
        unsafe {
            std::ptr::copy_nonoverlapping(self.bits, out.as_mut_ptr(), len);
            SelectObject(self.hdc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            let _ = DeleteDC(self.hdc);
        }
        // GDI 画字时**不写 alpha 通道**，文字像素的 A 会是 0；
        // 页面本身是不透明的，统一置 255，否则 PNG 里字是透明的，预览会发虚。
        for a in out.as_chunks_mut::<4>().0.iter_mut() {
            a[3] = 255;
        }
        // 标记已释放，避免 Drop 再收一次
        self.hdc = HDC::default();
        self.hbmp = windows::Win32::Graphics::Gdi::HBITMAP::default();
        (self.w, self.h, out)
    }
}

impl Drop for Canvas {
    /// 中途返回（`?` 出错）时也必须把 DC / 位图还回去，否则每次失败泄漏一对 GDI 对象。
    fn drop(&mut self) {
        if self.hdc.is_invalid() {
            return;
        }
        unsafe {
            SelectObject(self.hdc, self.old);
            if !self.hbmp.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            }
            let _ = DeleteDC(self.hdc);
        }
    }
}

/// `0xRRGGBB` → GDI 的 `0x00BBGGRR`。
pub(crate) fn rgb_to_colorref(rgb: u32) -> u32 {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    (b << 16) | (g << 8) | r
}

/// 字体对象很贵（一次渲染十几个段落就是十几次 CreateFontW），按字号/粗细缓存。
/// HFONT 是进程级 GDI 对象，可以跨 HDC 复用；进程退出时系统统一回收。
fn cached_font(px: i32, bold: bool) -> windows::Win32::Graphics::Gdi::HFONT {
    static CACHE: OnceLock<Mutex<HashMap<(i32, bool), isize>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = guard.get(&(px, bold)) {
        return windows::Win32::Graphics::Gdi::HFONT(*h as *mut core::ffi::c_void);
    }
    // 上限：文档里的字号种类正常只有几种，恶意文件可以声明上千种，不能让 GDI 对象表被塞满
    const MAX_FONTS: usize = 48;
    if guard.len() >= MAX_FONTS {
        for (_, h) in guard.drain() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(h as *mut core::ffi::c_void));
            }
        }
    }
    let face = zx_core::win::wide("Microsoft YaHei");
    let hfont = unsafe {
        CreateFontW(
            -px, // 负值 = 字符高度
            0,
            0,
            0,
            if bold { FW_BOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_TT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            DEFAULT_PITCH.0 as u32,
            PCWSTR(face.as_ptr()),
        )
    };
    guard.insert((px, bold), hfont.0 as isize);
    hfont
}

pub(crate) fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

