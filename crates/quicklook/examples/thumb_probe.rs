//! 探针：走 Shell 缩略图（ThumbnailOnly），把结果写成 PPM 便于目视检查。
//!
//!   thumb_probe <file> [out.ppm]

use std::io::Write;
use std::path::Path;
use std::time::Instant;

use quicklook::render::Content;
use quicklook::thumbnail;

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(file) = args.next() else {
        println!("用法：thumb_probe <file> [out.ppm]");
        return;
    };
    let out = args.next().unwrap_or_else(|| "thumb.ppm".into());

    let path = Path::new(&file);
    let t0 = Instant::now();
    match thumbnail::of(path) {
        Some(Content::Image { w, h, data }) => {
            let rgba = match data {
                quicklook::render::ImageData::Rgba(v) => v,
                _ => {
                    println!("非 RGBA");
                    return;
                }
            };
            let mut f = std::fs::File::create(&out).unwrap();
            write!(f, "P6\n{w} {h}\n255\n").unwrap();
            for px in rgba.as_chunks::<4>().0 {
                f.write_all(&px[..3]).unwrap();
            }
            println!("{} -> ok {}ms {w}x{h} -> {out}", path.display(), t0.elapsed().as_millis());
        }
        _ => println!("{} -> 没有缩略图（{}ms）", path.display(), t0.elapsed().as_millis()),
    }
}
