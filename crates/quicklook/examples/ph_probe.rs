//! 探针：查扩展名对应的预览处理器，并尝试创建 + 初始化。
//!
//!   ph_probe <file>...
//!
//! 输出每行一个结果，给排查"为什么 Office 预览不出来"用。

use std::path::Path;

use quicklook::preview_handler::{self, Handler};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

fn main() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let mut fail = 0;
    for arg in std::env::args().skip(1) {
        let path = Path::new(&arg);
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        println!("--- {} (.{ext})", path.display());

        let Some(clsid) = preview_handler::clsid_for(&ext) else {
            println!("  clsid: 未注册预览处理器");
            fail += 1;
            continue;
        };
        println!("  clsid: {clsid:?}");

        match Handler::open(path) {
            Some(h) => {
                let ok = h.init_file(path);
                println!("  create: ok, init_file: {ok}");
                if !ok {
                    fail += 1;
                }
            }
            None => {
                println!("  create: 失败（常见原因：死链 CLSID、32 位预览器装在 64 位进程、未安装对应 Office）");
                fail += 1;
            }
        }
    }

    std::process::exit(if fail == 0 { 0 } else { 1 });
}
