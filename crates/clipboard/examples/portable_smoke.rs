//! 导入导出冒烟测试：造几条历史（含一条图片附件）→ 导出 → 清空 → 导入 → 比对。
//!
//! 用法：cargo run --example portable_smoke -p clipboard
//!
//! 会读写 `target/debug/examples/clipboard/`（exe 同目录），不碰用户真实数据。

use clipboard::model::{Entry, Kind};
use clipboard::portable;
use clipboard::rules;
use clipboard::store;

fn entry(kind: Kind, content: &str) -> Entry {
    let now = clipboard::model::now_ms();
    Entry {
        kind,
        content: content.into(),
        source_app: "冒烟测试".into(),
        created_at: now,
        sort_at: now,
        preview: rules::build_preview(kind, content, None),
        hash: rules::text_hash(content),
        ..Default::default()
    }
}

fn count() -> usize {
    store::store().lock().unwrap_or_else(|p| p.into_inner()).list(&store::Query::default()).len()
}

fn main() {
    let pass = "冒烟-口令-123";
    let path = std::env::temp_dir().join("zhuxia-portable-smoke.zxcb");

    // 造数据：两条文本 + 一条带附件的图片
    {
        let mut s = store::store().lock().unwrap_or_else(|p| p.into_inner());
        s.add(entry(Kind::Text, "第一条：hello"));
        s.add(entry(Kind::Text, "第二条：world"));
    }
    let png = {
        // 1×1 透明 PNG
        let b: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let mut v = b.to_vec();
        v.extend_from_slice(&[0u8; 4]);
        let handle = store::store().lock().unwrap_or_else(|p| p.into_inner());
        handle.save_attachment(&v, "png").expect("写附件")
    };
    {
        let mut e = entry(Kind::Image, &png);
        e.ext = Some("png".into());
        e.hash = rules::bytes_hash(png.as_bytes());
        store::store().lock().unwrap_or_else(|p| p.into_inner()).add(e);
    }
    println!("准备：{} 条历史", count());

    match portable::export_to(&path, pass, false) {
        Ok((n, skipped)) => println!("导出 {n} 条（跳过 {skipped}）→ {}", path.display()),
        Err(e) => { println!("导出失败：{e}"); return; }
    }

    store::store().lock().unwrap_or_else(|p| p.into_inner()).clear(false);
    println!("清空后：{} 条", count());

    match portable::import_from(&path, pass) {
        Ok((n, skipped)) => println!("导入 {n} 条（跳过 {skipped}）"),
        Err(e) => { println!("导入失败：{e}"); return; }
    }

    let list = store::store().lock().unwrap_or_else(|p| p.into_inner()).list(&store::Query::default());
    println!("导入后：{} 条", list.len());
    for e in &list {
        println!("  [{}] {} → {}", e.kind.label(), e.preview, e.content);
    }

    // 图片附件必须能读回来（DPAPI 重新加密过一次）
    if let Some(img) = list.iter().find(|e| e.kind == Kind::Image) {
        let ok = store::Store::read_attachment(&img.content).is_some();
        println!("附件可读：{ok}");
    }

    // 错口令必须被拒
    match portable::import_from(&path, "错口令") {
        Ok(_) => println!("错口令竟然打开了——不对"),
        Err(e) => println!("错口令被拒：{e}"),
    }
    let _ = std::fs::remove_file(&path);
}
