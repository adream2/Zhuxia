//! 探针：内置 Office 渲染器出图，写成 PPM 便于目视检查。

use std::io::Write;
use std::path::Path;
use std::time::Instant;

use quicklook::office;
use quicklook::render::{Content, ImageData};

fn main() {
    for arg in std::env::args().skip(1) {
        let path = Path::new(&arg);
        // 跑两次：第二次是"字体已加载、缓存已热"的真实体验
        let _ = office::load(path);
        let t0 = Instant::now();
        match office::load(path) {
            Some(Content::Image { w, h, data }) => {
                let _w_ = w;
                let rgba = match data {
                    ImageData::Rgba(v) => v,
                    _ => { println!("非 RGBA"); continue; }
                };
                let out = format!("{}.ppm", path.file_stem().unwrap_or_default().to_string_lossy());
                let mut f = std::fs::File::create(&out).unwrap();
                write!(f, "P6\n{w} {h}\n255\n").unwrap();
                for px in rgba.as_chunks::<4>().0 { f.write_all(&px[..3]).unwrap(); }
                println!("{} -> ok {}ms {w}x{h} -> {out}", path.display(), t0.elapsed().as_millis());
            }
            Some(Content::Pages { pages, .. }) => {
                let total: usize = pages.len();
                let Some(p) = pages.get(pages.len().saturating_sub(1)) else {
                    println!("{} -> 空页", path.display());
                    continue;
                };
                // 现在 pages 里存的就是 PNG，直接落盘
                let out = format!("{}-p{}.png", path.file_stem().unwrap_or_default().to_string_lossy(), total);
                std::fs::write(&out, p.png.as_slice()).unwrap();
                println!(
                    "{} -> ok {}ms {}页 {}x{} -> {out}",
                    path.display(),
                    t0.elapsed().as_millis(),
                    total,
                    p.w,
                    p.h
                );
            }
            Some(_) => println!("{} -> 非图片内容", path.display()),
            None => println!("{} -> 渲染失败", path.display()),
        }
    }
}
