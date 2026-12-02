//! SVG 渲染：`usvg` 解析 + `resvg` 光栅化（纯 Rust，无 WebView）。
//!
//! 之前 SVG 是当文本显示的（能看到源码但看不到图）。这里把它按矢量图画出来：
//! - 尺寸取 `viewBox` / width / height，缺失时按 SVG 规范的 300×150；
//! - 长边超过 `MAX_SIDE` 先按比例缩放，避免超大的矢量图占满内存；
//! - tiny-skia 输出的是**预乘 alpha**，而我们的 `ImageData::Rgba` 约定非预乘，要还原；
//! - 文本元素需要字体库：首次用时加载一次系统字体（几百毫秒），之后复用。
//!
//! 渲染失败（文件损坏、超限）返回 None，调用方回落信息卡。

use std::path::Path;
use std::sync::{Arc, OnceLock};

use resvg::{tiny_skia, usvg};

use crate::render::{Content, ImageData};

/// 长边上限（与位图预览保持一致）。
const MAX_SIDE: u32 = 2400;
/// SVG 是文本文件，超过这个大小基本不是给人看的图。
const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// 系统字体库只加载一次：SVG 里的 `<text>` 要用。
fn fontdb() -> Arc<usvg::fontdb::Database> {
    static DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    })
    .clone()
}

pub fn load(path: &Path) -> Option<Content> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_BYTES {
        return None;
    }
    let data = std::fs::read(path).ok()?;

    // 相对路径（引用的外部图片）按 SVG 所在目录解析；字体库共用同一个
    let opt = usvg::Options {
        resources_dir: path.parent().map(|p| p.to_path_buf()),
        fontdb: fontdb(),
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(&data, &opt).ok()?;

    let size = tree.size();
    let (w0, h0) = (size.width(), size.height());
    if !(w0.is_finite() && h0.is_finite()) || w0 <= 0.0 || h0 <= 0.0 {
        return None;
    }

    let scale = (MAX_SIDE as f32 / w0.max(h0)).min(1.0);
    let w = ((w0 * scale).round() as u32).max(1);
    let h = ((h0 * scale).round() as u32).max(1);

    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );

    // tiny-skia 是预乘 alpha，转回非预乘
    let mut rgba = pixmap.take();
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3] as u32;
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let f = 255.0 / a as f32;
            px[0] = (px[0] as f32 * f).min(255.0) as u8;
            px[1] = (px[1] as f32 * f).min(255.0) as u8;
            px[2] = (px[2] as f32 * f).min(255.0) as u8;
        }
    }

    Some(Content::Image {
        w,
        h,
        data: ImageData::Rgba(rgba),
    })
}
