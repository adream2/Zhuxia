//! Shell 缩略图（`IShellItemImageFactory`）：给"没有预览处理器、但有缩略图提供者"的格式出图。
//!
//! 这是 QuickLook 的 `ThumbnailViewer` 用的同一套 API，也是资源管理器缩略图的来源。
//! 对 Office 特别有用：只装 WPS 的机器没有 `IPreviewHandler`，但 WPS 注册了缩略图提供者，
//! 于是能 100 ms 左右拿到首页缩略图——不用启动 WPS 进程，也不会有 2 秒的等待。
//!
//! 代价：只有**首页缩略图**（通常 256–1024 像素），不能翻页、不能选中文字。

use std::path::Path;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HBITMAP,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};

use crate::render::{Content, ImageData};

/// 向缩略图提供者索取的尺寸。提供者可能给更小的图（256/512 很常见），按实际返回处理。
const WANT: i32 = 1024;

pub fn of(path: &Path) -> Option<Content> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let wide = zx_core::win::wide(&path.to_string_lossy());
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(windows::core::PCWSTR(wide.as_ptr()), None).ok()?;
        // THUMBNAILONLY：没有缩略图就失败，**不要**回落到文件类型大图标
        //（否则信息卡就变成一张放大的图标，反而更差）
        let hbm = factory
            .GetImage(
                SIZE { cx: WANT, cy: WANT },
                SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY,
            )
            .ok()?;

        let rgba = hbitmap_rgba(hbm);
        let _ = DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(hbm.0));

        let (w, h, pixels) = rgba?;
        Some(Content::Image {
            w,
            h,
            data: ImageData::Rgba(pixels),
        })
    }
}

/// HBITMAP → (宽, 高, RGBA)。用 `GetDIBits` 直接取 32bpp 顶朝下的像素。
unsafe fn hbitmap_rgba(hbm: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut bm = windows::Win32::Graphics::Gdi::BITMAP::default();
    let n = windows::Win32::Graphics::Gdi::GetObjectW(
        windows::Win32::Graphics::Gdi::HGDIOBJ(hbm.0),
        std::mem::size_of::<windows::Win32::Graphics::Gdi::BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut _),
    );
    if n == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }

    let w = bm.bmWidth as u32;
    let h = bm.bmHeight as u32;

    // GetDIBits 会回写 biSizeImage 等字段，必须是 mut
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bm.bmWidth,
            biHeight: -bm.bmHeight, // 负高度 = 顶朝下，省一次翻转
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    let hdc = GetDC(None);
    let lines = GetDIBits(
        hdc,
        hbm,
        0,
        h,
        Some(buf.as_mut_ptr() as *mut _),
        &mut info,
        DIB_RGB_COLORS,
    );
    ReleaseDC(None, hdc);
    if lines == 0 {
        return None;
    }

    // BGRA → RGBA；缩略图经常不给 alpha（全 0），那就按不透明处理
    let has_alpha = buf.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    for px in buf.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        if !has_alpha {
            px[3] = 255;
        }
    }

    Some((w, h, buf))
}
