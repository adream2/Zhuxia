//! 原始格式保真探针：验证「读全格式 → 打包 → 解包 → 原样写回」这条链真的通。
//!
//! 用法：cargo run --example raw_fmt_probe -p clipboard
//!
//! 会占用剪贴板几秒（写入几个假格式再读回），不碰历史文件。

use clipboard::win_clip::{self, RawFmt};

fn main() {
    let biff: Vec<u8> = b"\x0C\x00Biff12-fake-excel-range-payload".to_vec();
    let rtf: Vec<u8> = b"{\\rtf1\\ansi test}".to_vec();
    let frag: Vec<u8> = b"<table><tr><td>1</td></tr></table>".to_vec();
    let text = "1\t2\t3\n4\t5\t6";

    println!("== 1. 写一组带私有格式的「复制」 ==");
    let raw = vec![
        RawFmt { id: 0xC001, name: Some("Biff12".into()), bytes: biff.clone() },
        RawFmt { id: 0xC002, name: Some("Rich Text Format".into()), bytes: rtf.clone() },
        RawFmt { id: 0xC003, name: Some("ZhuxiaProbeFragment".into()), bytes: frag.clone() },
    ];
    println!("写剪贴板 ok={}", win_clip::write_text(&raw, text));

    println!("== 2. 读回全部格式 ==");
    let back = win_clip::read_all_formats(1 << 20, 4 << 20);
    for f in &back {
        println!("  id=0x{:04X} name={:?} {} 字节", f.id, f.name, f.bytes.len());
    }

    println!("== 3. 打包 → 解包 → 再写回 ==");
    let blob = win_clip::encode_formats(&back);
    let decoded = win_clip::decode_formats(&blob);
    println!("包 {} 字节，解出 {} 条", blob.len(), decoded.len());
    println!("再写回 ok={}", win_clip::write_text(&decoded, text));

    let after = win_clip::read_all_formats(1 << 20, 4 << 20);
    let mut all_ok = true;
    for (name, want) in [
        ("Biff12", &biff),
        ("Rich Text Format", &rtf),
        ("ZhuxiaProbeFragment", &frag),
    ] {
        let hit = after.iter().any(|f| f.name.as_deref() == Some(name) && f.bytes == *want);
        println!("  {name}: {}", if hit { "字节一致" } else { "缺失或不一致" });
        all_ok &= hit;
    }
    // CF_UNICODETEXT 不在 read_all_formats 的输出里（我们能自己重造，故意跳过），
    // 所以这里用 read_text 单独确认正文没丢。
    let has_text = win_clip::read_text().as_deref() == Some(text);
    println!("  CF_UNICODETEXT: {}", if has_text { "在，内容一致" } else { "丢了" });
    println!("\n结论：{}", if all_ok && has_text { "私有格式可以原样往返" } else { "有东西没保住" });
}
