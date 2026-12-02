//! 快速预览探针：实机验证高风险环节。
//!
//! 用法：
//! - `cargo run --example ql_probe -- <文件或目录>` —— 验证渲染调度（图片/文本/PDF/压缩包/文件夹/媒体/信息卡）
//! - `cargo run --example ql_probe -- --explorer` —— 打开一个资源管理器窗口并程序化选中，
//!   验证 COM 选中项查询链路（IShellWindows → IFolderView2）

#![allow(unused_must_use)]

fn main() {
    // GDI+ 解码（BMP/GIF/TIFF/ICO）依赖进程级 startup；宿主在 start() 里做，探针这里补上。
    zx_ui::painter::init_gdiplus();
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s == "--explorer").unwrap_or(false) {
        let dir = args.get(2).cloned().unwrap_or_else(|| r"C:\Windows".into());
        let file = args.get(3).cloned().unwrap_or_else(|| r"C:\Windows\notepad.exe".into());
        explorer_probe(&dir, &file);
        return;
    }
    if args.get(1).map(|s| s == "--pdf").unwrap_or(false) {
        let p = args.get(2).map(|s| s.as_str()).unwrap_or("");
        match quicklook::pdf::load_page(std::path::Path::new(p), 0) {
            quicklook::render::Content::Page { bytes, w, h, page, total, note } => {
                println!("✓ PDF 第 {} / {} 页，{}x{}，{} 字节（{}）", page + 1, total, w, h, bytes.len(), note);
            }
            quicklook::render::Content::Info(card) => println!("✗ PDF 渲染失败：{}", card.note),
            _ => println!("✗ 非预期内容"),
        }
        return;
    }
    match args.get(1) {
        Some(p) => render_probe(p),
        None => {
            println!("用法：ql_probe <文件或目录> | ql_probe --explorer | ql_probe --pdf <文件>");
            std::process::exit(2);
        }
    }
}

fn render_probe(path: &str) {
    let p = std::path::PathBuf::from(path);
    println!("== 渲染探针：{}", p.display());
    let t0 = std::time::Instant::now();
    let content = quicklook::render::load(&p);
    println!("   耗时 {} ms", t0.elapsed().as_millis());
    match &content {
        quicklook::render::Content::Image { w, h, data } => match data {
            quicklook::render::ImageData::Encoded(bytes) => {
                println!("   ✓ Image {}x{}（编码 {} 字节，交 GDI+ 解码）", w, h, bytes.len());
            }
            quicklook::render::ImageData::Rgba(rgba) => {
                println!("   ✓ Image(RGBA) {}x{}（{} 字节）", w, h, rgba.len());
            }
        },
        quicklook::render::Content::Page { bytes, w, h, page, total, note } => {
            println!(
                "   ✓ Page 第 {}/{} 页 {}x{}（{} 字节，{}）头 8 字节 {:02x?}",
                page + 1, total, w, h, bytes.len(), note,
                &bytes[..8.min(bytes.len())]
            );
        }
        quicklook::render::Content::Text { lines, note, .. } => {
            println!("   ✓ Text {} 行（{}）", lines.len(), note);
            println!("   首行：{}", lines.first().cloned().unwrap_or_default());
        }
        quicklook::render::Content::Media { is_video } => {
            println!("   ✓ Media（{}）", if *is_video { "视频" } else { "音频" });
        }
        quicklook::render::Content::Archive { entries, note } => {
            println!("   ✓ Archive {} 项（{}）", entries.len(), note);
            for e in entries.iter().take(3) {
                println!("      {}{}  {} → {}", e.name, if e.is_dir { "/" } else { "" }, e.packed, e.size);
            }
        }
        quicklook::render::Content::Folder { entries, note } => {
            println!("   ✓ Folder {} 项（{}）", entries.len(), note);
            for e in entries.iter().take(3) {
                println!("      {}{}  {}", e.name, if e.is_dir { "/" } else { "" }, e.size);
            }
        }
        quicklook::render::Content::Info(card) => {
            println!(
                "   ✓ Info：{} | {} | {} | {} | 图标={} | 备注={}",
                card.name, card.type_desc, card.size_line, card.modified, card.icon != 0, card.note
            );
        }
        quicklook::render::Content::Busy { label } => println!("   … Busy：{label}"),
        quicklook::render::Content::Pages { pages, note, .. } => {
            println!("   ✓ 多页：{} 页 | {note}", pages.len());
        }
    }
}

fn explorer_probe(dir_path: &str, file_path: &str) {
    println!("== Explorer 选中项探针 ==");
    unsafe {
        let _ = windows::Win32::System::Com::CoInitialize(None);
    }
    // 打开 C:\Windows 并程序化选中 notepad.exe（SHOpenFolderAndSelectItems），
    // 不用人手点选就能验证「有选中项」的读取路径。
    use windows::Win32::UI::Shell::{ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName};
    unsafe {
        let dir: Vec<u16> = dir_path.encode_utf16().chain([0]).collect();
        let mut pidl_dir: *mut windows::Win32::UI::Shell::Common::ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(windows::core::PCWSTR(dir.as_ptr()), None, &mut pidl_dir, 0, None);
        let file: Vec<u16> = file_path.encode_utf16().chain([0]).collect();
        let mut pidl_file: *mut windows::Win32::UI::Shell::Common::ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(windows::core::PCWSTR(file.as_ptr()), None, &mut pidl_file, 0, None);
        let hr = SHOpenFolderAndSelectItems(pidl_dir, Some(&[pidl_file as *const _]), 0);
        ILFree(Some(pidl_dir));
        ILFree(Some(pidl_file));
        println!(
            "SHOpenFolderAndSelectItems hr={}",
            match &hr {
                Ok(_) => "OK".into(),
                Err(e) => e.message(),
            }
        );
    }
    std::thread::sleep(std::time::Duration::from_millis(2500));

    unsafe {
        use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW};
        struct Ctx {
            found: Vec<isize>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, l: LPARAM) -> BOOL {
            let ctx = &mut *(l.0 as *mut Ctx);
            let mut buf = [0u16; 64];
            let n = GetClassNameW(hwnd, &mut buf);
            let cls = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
            if cls == "CabinetWClass" {
                ctx.found.push(hwnd.0 as isize);
            }
            true.into()
        }
        let mut ctx = Ctx { found: Vec::new() };
        let _ = EnumWindows(Some(cb), LPARAM((&mut ctx as *mut Ctx) as isize));
        println!("找到 {} 个 Explorer 文件夹窗口", ctx.found.len());
        for h in &ctx.found {
            let paths = quicklook::selection::selected_in(HWND(*h as *mut core::ffi::c_void));
            if paths.is_empty() {
                println!("  窗口 {h:#x}：当前没有选中文件");
            } else {
                for p in &paths {
                    println!("  窗口 {h:#x} 选中：{}", p.display());
                }
            }
        }
    }
}
