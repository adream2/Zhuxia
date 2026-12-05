//! 用**真实截图**跑 OCR，检查拼接结果的空格与换行。
//!
//! `cargo run --release --example ocr_png_probe -p capture -- site/shots/ocr.png`
//!
//! 比合成图更接近实际：小字号、真实排版、det 真实碎框。

use windows::core::PCWSTR;
use windows::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromFile, GdipDisposeImage, GdipGetImageHeight, GdipGetImageWidth, GpBitmap, GpImage,
};
use zx_ui::Canvas;

fn load(path: &str) -> Option<Canvas> {
    // GDI+ 是按进程初始化一次的，Canvas::new 负责那一步；先建一个 1x1 把它叫起来
    let _ = Canvas::new(1, 1, 96);
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut bmp: *mut GpBitmap = std::ptr::null_mut();
    let st = unsafe { GdipCreateBitmapFromFile(PCWSTR(wide.as_ptr()), &mut bmp) };
    let img = bmp as *mut GpImage;
    if st.0 != 0 || img.is_null() {
        println!("加载图片失败：{path}（Status {:#x}）", st.0);
        return None;
    }
    let (mut w, mut h) = (0u32, 0u32);
    unsafe {
        let _ = GdipGetImageWidth(img, &mut w);
        let _ = GdipGetImageHeight(img, &mut h);
    }
    let mut c = Canvas::new(w as i32, h as i32, 96);
    c.draw_image(img, 0.0, 0.0, w as f32, h as f32);
    unsafe {
        let _ = GdipDisposeImage(img);
    }
    Some(c)
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "site/shots/ocr.png".to_string());
    let Some(canvas) = load(&path) else { return };
    println!("图片：{path}（{}x{}）", canvas.w, canvas.h);
    println!("引擎：{}", capture::ocr::engine_name());
    match capture::ocr::recognize(&canvas) {
        Ok(t) => {
            println!("---- 识别结果开始 ----");
            println!("{t}");
            println!("---- 识别结果结束 ----");
            println!(
                "{} 字 / {} 行 / {} 个空格",
                t.chars().count(),
                t.lines().count(),
                t.matches(' ').count()
            );
        }
        Err(e) => println!("识别失败：{e}"),
    }
}
