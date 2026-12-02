//! 探针：走 WIC 解码，打印结果（验证 HEIC/AVIF 这类 GDI+ 不认的格式）。

use std::path::Path;

use quicklook::wic;

fn main() {
    for arg in std::env::args().skip(1) {
        let path = Path::new(&arg);
        match wic::decode(path) {
            Some(quicklook::render::Content::Image { w, h, .. }) => {
                println!("{} -> ok {w}x{h}", path.display());
            }
            Some(_) => println!("{} -> 非图片内容", path.display()),
            None => println!("{} -> 解码失败（系统缺解码器？）", path.display()),
        }
    }
}
