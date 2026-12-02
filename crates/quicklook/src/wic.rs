//! WIC（Windows Imaging Component）解码：系统注册的编解码器。
//!
//! 两个用武之地：
//! 1. **HEIC / HEIF / AVIF / JXR / DDS** 这类 GDI+ 不认的格式（装了扩展才能解，没有就返回 None）；
//! 2. **Office 文档里内嵌的图片**（`word/media/*`），需要从内存字节解出来再画到文档画布上。
//!
//! WIC 的 32bppRGBA 是**非预乘**的，正好对上 `ImageData::Rgba` 的约定。

use std::path::Path;

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    IWICBitmapDecoder, IWICBitmapFrameEncode, IWICBitmapSource, IWICImagingFactory,
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeHighQualityCubic, WICBitmapEncoderNoCache, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::SHCreateMemStream;

use crate::render::{Content, ImageData};

/// 超过这个边长先用 WIC 缩放，避免一张 12000×9000 的 HEIC 把内存吃掉。
const MAX_SIDE: u32 = 2400;

/// 解码一个文件，包成窗口能显示的内容。系统没有解码器时返回 None。
pub fn decode(path: &Path) -> Option<Content> {
    let (w, h, rgba) = decode_path(path)?;
    Some(Content::Image {
        w,
        h,
        data: ImageData::Rgba(rgba),
    })
}

/// 解码一个文件到 RGBA。
pub fn decode_path(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;

        let wide = zx_core::win::wide(&path.to_string_lossy());
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;

        decode_decoder(&factory, &decoder)
    }
}

/// 从内存字节解码（Office 包里内嵌的图片走这里）。
///
/// `flatten_to_white` 把半透明像素按白底合成：文档画布是白的，而 GDI 的
/// `StretchDIBits` 不处理 alpha，不合成的话透明区域会变成黑色。
pub fn decode_bytes(bytes: &[u8], flatten_to_white: bool) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;

        let stream = SHCreateMemStream(Some(bytes))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;

        let (w, h, mut rgba) = decode_decoder(&factory, &decoder)?;
        if flatten_to_white {
            for px in rgba.as_chunks_mut::<4>().0 {
                let a = px[3] as u32;
                if a < 255 {
                    let bg = 255u32;
                    px[0] = ((px[0] as u32 * a + bg * (255 - a)) / 255) as u8;
                    px[1] = ((px[1] as u32 * a + bg * (255 - a)) / 255) as u8;
                    px[2] = ((px[2] as u32 * a + bg * (255 - a)) / 255) as u8;
                    px[3] = 255;
                }
            }
        }
        Some((w, h, rgba))
    }
}

/// 解码器 → (宽, 高, RGBA)，超大图先缩到 `MAX_SIDE`。
unsafe fn decode_decoder(
    factory: &IWICImagingFactory,
    decoder: &IWICBitmapDecoder,
) -> Option<(u32, u32, Vec<u8>)> {
    let frame = decoder.GetFrame(0).ok()?;

    let mut w = 0u32;
    let mut h = 0u32;
    frame.GetSize(&mut w, &mut h).ok()?;
    if w == 0 || h == 0 {
        return None;
    }

    let source: IWICBitmapSource = if w.max(h) > MAX_SIDE {
        let scale = MAX_SIDE as f32 / w.max(h) as f32;
        w = ((w as f32 * scale).round() as u32).max(1);
        h = ((h as f32 * scale).round() as u32).max(1);

        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&frame, w, h, WICBitmapInterpolationModeHighQualityCubic)
            .ok()?;
        scaler.cast().ok()?
    } else {
        frame.cast().ok()?
    };

    let converter = factory.CreateFormatConverter().ok()?;
    converter
        .Initialize(
            &source,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;

    let stride = w * 4;
    let mut buf = vec![0u8; (stride as usize) * (h as usize)];
    converter
        .CopyPixels(std::ptr::null(), stride, &mut buf)
        .ok()?;

    Some((w, h, buf))
}

/// 把 **BGRA** 编码成 PNG（画布原生顺序，省一次通道转换）。
///
/// 内置渲染出来的页面按 794×1123 算，一页 RGBA 就是 3.5 MB；8 页常驻 28 MB 不划算。
/// 编码成 PNG 后一页约 200 KB，翻页时再解一页出来，内存降一个数量级。
pub fn encode_png_bgra(w: u32, h: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;

        let stream = SHCreateMemStream(None)?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
            .ok()?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache).ok()?;

        let mut frame: Option<IWICBitmapFrameEncode> = None;
        encoder
            .CreateNewFrame(&mut frame, std::ptr::null_mut())
            .ok()?;
        let frame = frame?;
        frame.Initialize(None).ok()?;
        frame.SetSize(w, h).ok()?;

        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format).ok()?;
        // WIC 可能把格式降级（比如丢掉 alpha），那写进去的像素会被误解，宁可失败
        if format != GUID_WICPixelFormat32bppBGRA {
            return None;
        }
        frame.WritePixels(h, w * 4, bgra).ok()?;

        frame.Commit().ok()?;
        encoder.Commit().ok()?;

        // 从内存流里把 PNG 读出来
        use windows::Win32::System::Com::STREAM_SEEK_SET;
        let _ = stream.Seek(0, STREAM_SEEK_SET, None);
        let mut out = Vec::new();
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let mut read = 0u32;
            if stream
                .Read(chunk.as_mut_ptr() as *mut _, chunk.len() as u32, Some(&mut read))
                .is_err()
            {
                break;
            }
            if read == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..read as usize]);
        }
        if out.is_empty() {
            return None;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_bytes, encode_png_bgra};

    /// 编解码往返：PNG 是无损的，颜色通道必须原样回来（B/R 不能颠倒）。
    #[test]
    fn png_roundtrip() {
        let (w, h) = (32u32, 16u32);
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        for (i, px) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i % 256) as u8; // B
            px[1] = 64; // G
            px[2] = 200; // R
            px[3] = 255; // A
        }

        let png = encode_png_bgra(w, h, &bgra).expect("PNG 编码应成功");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "应该是 PNG 魔数");

        let (dw, dh, rgba) = decode_bytes(&png, false).expect("PNG 解码应成功");
        assert_eq!((dw, dh), (w, h));
        // 解码给的是 RGBA：R 对应原来的 B 通道位置上的 R 值
        assert_eq!(rgba[0], bgra[2], "R 通道错位");
        assert_eq!(rgba[1], bgra[1], "G 通道错位");
        assert_eq!(rgba[2], bgra[0], "B 通道错位");
        assert_eq!(rgba[3], 255);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(encode_png_bgra(0, 10, &[]).is_none());
        assert!(encode_png_bgra(10, 10, &[0; 8]).is_none(), "像素不够应拒绝");
    }
}
